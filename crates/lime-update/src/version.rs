//! Semantic versions (`MAJOR.MINOR.PATCH[-PRE][+BUILD]`) with SemVer 2.0
//! precedence: pre-releases sort before their release, identifiers compare
//! numerically when both are numbers, numbers sort before words, and a
//! longer pre-release list wins when the shared prefix is equal
//! (`alpha < alpha.1 < alpha.2 < alpha.10 < beta < rc.1 < (release)`).
//! Build metadata is kept but ignored for ordering.

use std::cmp::Ordering;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Ident {
    Num(u64),
    Text(String),
}

#[derive(Debug, Clone, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<Ident>,
    pub build: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(pub String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid version {:?}", self.0)
    }
}

impl std::error::Error for ParseError {}

impl Version {
    pub fn parse(s: &str) -> Result<Version, ParseError> {
        let err = || ParseError(s.to_string());
        let t = s.trim();
        let t = t.strip_prefix('v').unwrap_or(t);
        let (rest, build) = match t.split_once('+') {
            Some((a, b)) => {
                if b.is_empty() || !b.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) {
                    return Err(err());
                }
                (a, b.to_string())
            }
            None => (t, String::new()),
        };
        let (core, pre) = match rest.split_once('-') {
            Some((a, b)) => (a, Some(b)),
            None => (rest, None),
        };
        let nums: Vec<&str> = core.split('.').collect();
        if nums.len() != 3 {
            return Err(err());
        }
        let num = |p: &str| -> Result<u64, ParseError> {
            if p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) || (p.len() > 1 && p.starts_with('0')) {
                return Err(err());
            }
            p.parse().map_err(|_| err())
        };
        let mut v = Version { major: num(nums[0])?, minor: num(nums[1])?, patch: num(nums[2])?, pre: Vec::new(), build };
        if let Some(pre) = pre {
            for p in pre.split('.') {
                if p.is_empty() || !p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                    return Err(err());
                }
                if p.chars().all(|c| c.is_ascii_digit()) {
                    v.pre.push(Ident::Num(num(p)?));
                } else {
                    v.pre.push(Ident::Text(p.to_string()));
                }
            }
        }
        Ok(v)
    }

    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }

    /// First pre-release word ("alpha", "beta", "rc"), if any.
    pub fn stage(&self) -> Option<&str> {
        self.pre.iter().find_map(|i| match i {
            Ident::Text(t) => Some(t.as_str()),
            Ident::Num(_) => None,
        })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        for (i, p) in self.pre.iter().enumerate() {
            f.write_str(if i == 0 { "-" } else { "." })?;
            match p {
                Ident::Num(n) => write!(f, "{n}")?,
                Ident::Text(t) => f.write_str(t)?,
            }
        }
        if !self.build.is_empty() {
            write!(f, "+{}", self.build)?;
        }
        Ok(())
    }
}

impl std::str::FromStr for Version {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Version::parse(s)
    }
}

impl PartialEq for Version {
    fn eq(&self, o: &Self) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for Ident {
    fn cmp(&self, o: &Self) -> Ordering {
        match (self, o) {
            (Ident::Num(a), Ident::Num(b)) => a.cmp(b),
            (Ident::Num(_), Ident::Text(_)) => Ordering::Less,
            (Ident::Text(_), Ident::Num(_)) => Ordering::Greater,
            (Ident::Text(a), Ident::Text(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for Ident {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for Version {
    fn cmp(&self, o: &Self) -> Ordering {
        (self.major, self.minor, self.patch).cmp(&(o.major, o.minor, o.patch)).then_with(|| match (self.pre.is_empty(), o.pre.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => self.pre.cmp(&o.pre),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn parse_and_display() {
        for s in ["0.1.0", "0.1.0-alpha", "0.1.0-alpha.1", "1.2.3-rc.1+build.7", "10.20.30-x-y.0a"] {
            assert_eq!(v(s).to_string(), s);
        }
        assert_eq!(v("v1.0.0").to_string(), "1.0.0");
        assert_eq!(v("0.1.0-alpha.1").stage(), Some("alpha"));
        assert!(v("0.1.0-alpha.1").is_prerelease() && !v("0.1.0").is_prerelease());
        for bad in ["", "1", "1.2", "1.2.3.4", "01.2.3", "1.2.3-", "1.2.3-a..b", "1.2.3-01", "1.2.x", "1.2.3+", "1.2.3-a b"] {
            assert!(Version::parse(bad).is_err(), "{bad:?} should not parse");
        }
    }

    #[test]
    fn semver_precedence() {
        // The SemVer 2.0 spec example chain, plus our alpha numbering.
        let chain = [
            "0.1.0-alpha",
            "0.1.0-alpha.1",
            "0.1.0-alpha.2",
            "0.1.0-alpha.10",
            "0.1.0-alpha.beta",
            "0.1.0-beta",
            "0.1.0-beta.2",
            "0.1.0-beta.11",
            "0.1.0-rc.1",
            "0.1.0",
            "0.1.1-alpha.1",
            "0.1.1",
            "0.2.0",
            "1.0.0-alpha.1",
            "1.0.0",
            "1.10.0",
        ];
        for w in chain.windows(2) {
            assert!(v(w[0]) < v(w[1]), "{} < {}", w[0], w[1]);
            assert!(v(w[1]) > v(w[0]));
        }
        // Build metadata does not affect ordering.
        assert_eq!(v("1.0.0+a"), v("1.0.0+b"));
        assert!(v("0.1.0-alpha.1+zzz") < v("0.1.0-alpha.2"));
    }
}
