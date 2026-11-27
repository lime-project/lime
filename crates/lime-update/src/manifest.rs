//! The update feed: one signed JSON manifest per channel.
//!
//! ```json
//! {
//!   "format": 1,
//!   "product": "Lime",
//!   "channel": "alpha",
//!   "version": "0.1.0-alpha.2",
//!   "release_date": "2026-11-28",
//!   "min_supported_version": "0.1.0-alpha.1",
//!   "notes": "Release notes (plain text / light markdown)",
//!   "page_url": "https://…/releases/tag/v0.1.0-alpha.2",
//!   "setup": { "url": "https://…/LimeSetup-0.1.0-alpha.2.exe", "size": 12345678, "sha256": "…64 hex…" },
//!   "expires": 1798156800,
//!   "key_id": "1a2b3c4d5e6f7a8b",
//!   "signature": "base64 Ed25519 signature"
//! }
//! ```
//!
//! The signature covers [`Manifest::signed_message`]: a fixed, line-based
//! text built from every field above except `key_id`/`signature`, with the
//! notes represented by their SHA-256 (so no escaping rules are involved and
//! any other tool can rebuild it byte for byte). Single-line fields may not
//! contain CR/LF. Unknown JSON fields are ignored and therefore unsigned;
//! a new signed field needs a new `format`.
//!
//! `expires` (Unix seconds, signed) bounds how long a feed is valid: an
//! attacker who can serve an old, validly signed feed cannot freeze a client
//! on an outdated release for longer than that. A feed without it, past it,
//! or valid for more than [`MAX_VALIDITY`] from now is refused.

use crate::version::Version;
use base64::Engine as _;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;

pub const FORMAT: u32 = 1;
pub const PRODUCT: &str = "Lime";
/// Upper bound for a setup download (sanity check against a bad feed).
pub const MAX_SETUP_SIZE: u64 = 1 << 30;
/// How long a freshly signed feed stays valid (`lime-pack sign`).
pub const DEFAULT_VALIDITY: u64 = 30 * 24 * 60 * 60;
/// Longest validity a client accepts, counted from its own clock.
pub const MAX_VALIDITY: u64 = 180 * 24 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupFile {
    pub url: String,
    pub size: u64,
    /// Lower-case hex SHA-256 of the setup exe.
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub product: String,
    pub channel: String,
    pub version: String,
    pub release_date: String,
    pub min_supported_version: String,
    #[serde(default)]
    pub notes: String,
    /// Release page (shown to portable installs and as "more info").
    #[serde(default)]
    pub page_url: String,
    pub setup: SetupFile,
    /// Unix time (UTC seconds) after which the feed is refused. Signed.
    #[serde(default)]
    pub expires: u64,
    #[serde(default)]
    pub key_id: String,
    #[serde(default)]
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Json(String),
    Format(u32),
    Product(String),
    Field(&'static str, String),
    Unsigned,
    UnknownKey(String),
    BadSignature,
    Channel { feed: String, ours: String },
    /// The feed's signed `expires` time has passed.
    Expired { expires: u64 },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Json(e) => write!(f, "the update feed is not valid JSON ({e})"),
            Error::Format(n) => write!(f, "the update feed uses format {n}, this Lime understands format {FORMAT}"),
            Error::Product(p) => write!(f, "the update feed is for {p:?}, not Lime"),
            Error::Field(k, why) => write!(f, "the update feed has a bad {k}: {why}"),
            Error::Unsigned => write!(f, "the update feed is not signed"),
            Error::UnknownKey(id) => write!(f, "the update feed is signed with an unknown key ({id})"),
            Error::BadSignature => write!(f, "the update feed signature is invalid (the feed was modified or not made by the Lime developers)"),
            Error::Channel { feed, ours } => write!(f, "the update feed is for the {feed:?} channel, Lime is on {ours:?}"),
            Error::Expired { expires } => {
                let (y, m, d) = crate::civil(*expires);
                write!(f, "the update feed expired on {y:04}-{m:02}-{d:02} (an outdated copy is being served, or this computer's clock is wrong)")
            }
        }
    }
}

impl std::error::Error for Error {}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn sha256_hex(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

/// Short key id: first 8 bytes of SHA-256(public key), hex.
pub fn key_id(k: &VerifyingKey) -> String {
    hex(&Sha256::digest(k.as_bytes())[..8])
}

pub fn encode_key(k: &VerifyingKey) -> String {
    base64::engine::general_purpose::STANDARD.encode(k.as_bytes())
}

pub fn decode_public_key(s: &str) -> Option<VerifyingKey> {
    let b = base64::engine::general_purpose::STANDARD.decode(s.trim()).ok()?;
    VerifyingKey::from_bytes(&b.try_into().ok()?).ok()
}

/// Private key file: base64 of the 32-byte seed (one line, `#` comments allowed).
pub fn decode_signing_key(text: &str) -> Option<SigningKey> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#'))?;
    let b = base64::engine::general_purpose::STANDARD.decode(line).ok()?;
    Some(SigningKey::from_bytes(&b.try_into().ok()?))
}

pub fn encode_signing_key(k: &SigningKey) -> String {
    base64::engine::general_purpose::STANDARD.encode(k.to_bytes())
}

/// Public keys from a key list (one base64 key per line, `#` comments).
pub fn parse_key_list(text: &str) -> Vec<VerifyingKey> {
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).filter_map(decode_public_key).collect()
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// `https://…`; in [`crate::DEV_MODE`] builds also `http://` to a loopback
/// host (local tests only; the signature and hash checks still apply).
pub fn url_allowed(url: &str) -> bool {
    url_allowed_with(url, crate::DEV_MODE)
}

/// [`url_allowed`] with the loopback exception passed in.
pub fn url_allowed_with(url: &str, allow_loopback_http: bool) -> bool {
    let u = url.trim();
    if u.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    if let Some(rest) = u.strip_prefix("https://") {
        return !rest.is_empty() && !rest.starts_with('/');
    }
    if let Some(rest) = u.strip_prefix("http://").filter(|_| allow_loopback_http) {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host = host.rsplit_once('@').map(|h| h.1).unwrap_or(host);
        let name = if host.starts_with('[') { host.split(']').next().map(|h| &h[1..]).unwrap_or("") } else { host.split(':').next().unwrap_or("") };
        return matches!(name, "127.0.0.1" | "localhost" | "::1");
    }
    false
}

impl Manifest {
    pub fn parse(json: &str) -> Result<Manifest, Error> {
        serde_json::from_str(json).map_err(|e| Error::Json(e.to_string()))
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    pub fn parsed_version(&self) -> Result<Version, Error> {
        Version::parse(&self.version).map_err(|e| Error::Field("version", e.to_string()))
    }

    pub fn parsed_min_supported(&self) -> Result<Version, Error> {
        Version::parse(&self.min_supported_version).map_err(|e| Error::Field("min_supported_version", e.to_string()))
    }

    /// Structural checks (also done before signing).
    pub fn validate(&self) -> Result<(), Error> {
        if self.format != FORMAT {
            return Err(Error::Format(self.format));
        }
        if self.product != PRODUCT {
            return Err(Error::Product(self.product.clone()));
        }
        let one_line: [(&'static str, &str); 8] = [
            ("product", &self.product),
            ("channel", &self.channel),
            ("version", &self.version),
            ("release_date", &self.release_date),
            ("min_supported_version", &self.min_supported_version),
            ("page_url", &self.page_url),
            ("setup.url", &self.setup.url),
            ("setup.sha256", &self.setup.sha256),
        ];
        for (k, v) in one_line {
            if v.contains(['\r', '\n']) {
                return Err(Error::Field(k, "contains a line break".into()));
            }
        }
        if self.channel.is_empty() || !self.channel.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(Error::Field("channel", self.channel.clone()));
        }
        self.parsed_version()?;
        self.parsed_min_supported()?;
        // Structural check only (the signing tool may sign loopback test
        // feeds); the client applies `url_allowed` before every request.
        if !url_allowed_with(&self.setup.url, true) {
            return Err(Error::Field("setup.url", format!("{:?} is not an https:// URL", self.setup.url)));
        }
        if !self.page_url.is_empty() && !url_allowed_with(&self.page_url, true) {
            return Err(Error::Field("page_url", format!("{:?} is not an https:// URL", self.page_url)));
        }
        if !is_hex64(&self.setup.sha256) {
            return Err(Error::Field("setup.sha256", "expected 64 lower-case hex digits".into()));
        }
        if self.setup.size == 0 || self.setup.size > MAX_SETUP_SIZE {
            return Err(Error::Field("setup.size", self.setup.size.to_string()));
        }
        if self.expires == 0 {
            return Err(Error::Field("expires", "missing".into()));
        }
        Ok(())
    }

    /// Is the feed still valid at `now` (Unix seconds)? Call after
    /// [`Manifest::verify`] so `expires` is known to be signed.
    pub fn check_fresh(&self, now: u64) -> Result<(), Error> {
        if self.expires == 0 {
            return Err(Error::Field("expires", "missing".into()));
        }
        if now >= self.expires {
            return Err(Error::Expired { expires: self.expires });
        }
        if self.expires - now > MAX_VALIDITY {
            return Err(Error::Field("expires", format!("{} is too far in the future", self.expires)));
        }
        Ok(())
    }

    /// The exact bytes that are signed.
    pub fn signed_message(&self) -> String {
        format!(
            "lime-update-manifest:{}\nproduct:{}\nchannel:{}\nversion:{}\nrelease_date:{}\nmin_supported_version:{}\npage_url:{}\nsetup.url:{}\nsetup.size:{}\nsetup.sha256:{}\nexpires:{}\nnotes.sha256:{}\n",
            self.format,
            self.product,
            self.channel,
            self.version,
            self.release_date,
            self.min_supported_version,
            self.page_url,
            self.setup.url,
            self.setup.size,
            self.setup.sha256,
            self.expires,
            sha256_hex(self.notes.as_bytes()),
        )
    }

    pub fn sign(&mut self, key: &SigningKey) -> Result<(), Error> {
        self.validate()?;
        let sig = key.sign(self.signed_message().as_bytes());
        self.key_id = key_id(&key.verifying_key());
        self.signature = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
        Ok(())
    }

    /// Validate and check the signature against `trusted` keys.
    pub fn verify(&self, trusted: &[VerifyingKey]) -> Result<(), Error> {
        self.validate()?;
        if self.signature.trim().is_empty() {
            return Err(Error::Unsigned);
        }
        let raw = base64::engine::general_purpose::STANDARD.decode(self.signature.trim()).map_err(|_| Error::BadSignature)?;
        let sig = Signature::from_bytes(&raw.try_into().map_err(|_| Error::BadSignature)?);
        let candidates: Vec<&VerifyingKey> = if self.key_id.is_empty() { trusted.iter().collect() } else { trusted.iter().filter(|k| key_id(k) == self.key_id).collect() };
        if candidates.is_empty() {
            return Err(Error::UnknownKey(self.key_id.clone()));
        }
        let msg = self.signed_message();
        if candidates.iter().any(|k| k.verify_strict(msg.as_bytes(), &sig).is_ok() && k.verify(msg.as_bytes(), &sig).is_ok()) {
            Ok(())
        } else {
            Err(Error::BadSignature)
        }
    }
}

/// What a verified feed means for the running Lime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Feed version ≤ ours (never offers a downgrade).
    UpToDate,
    /// Newer version; `manual` when ours is older than `min_supported_version`
    /// (the user must install it by hand from the release page).
    Available { manual: bool },
}

/// Verify `m` and decide. Errors on a bad signature, an expired feed or a
/// channel mismatch.
pub fn decide(m: &Manifest, current: &Version, channel: &str, trusted: &[VerifyingKey]) -> Result<Decision, Error> {
    decide_at(m, current, channel, trusted, crate::unix_now())
}

/// [`decide`] at Unix time `now`.
pub fn decide_at(m: &Manifest, current: &Version, channel: &str, trusted: &[VerifyingKey], now: u64) -> Result<Decision, Error> {
    m.verify(trusted)?;
    m.check_fresh(now)?;
    if !m.channel.eq_ignore_ascii_case(channel) {
        return Err(Error::Channel { feed: m.channel.clone(), ours: channel.to_string() });
    }
    let v = m.parsed_version()?;
    if v <= *current {
        return Ok(Decision::UpToDate);
    }
    Ok(Decision::Available { manual: *current < m.parsed_min_supported()? })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-11-25 00:00 UTC.
    const NOW: u64 = 1_795_564_800;

    fn key(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }

    fn sample() -> Manifest {
        Manifest {
            format: FORMAT,
            product: PRODUCT.into(),
            channel: "alpha".into(),
            version: "0.1.0-alpha.2".into(),
            release_date: "2026-11-28".into(),
            min_supported_version: "0.1.0-alpha.1".into(),
            notes: "Faster Album Flow.\n- Fixed a crash.".into(),
            page_url: "https://example.invalid/lime/releases/0.1.0-alpha.2".into(),
            setup: SetupFile { url: "https://example.invalid/lime/LimeSetup-0.1.0-alpha.2.exe".into(), size: 1234, sha256: "ab".repeat(32) },
            expires: NOW + DEFAULT_VALIDITY,
            key_id: String::new(),
            signature: String::new(),
        }
    }

    fn signed() -> (Manifest, Vec<VerifyingKey>) {
        let k = key(7);
        let mut m = sample();
        m.sign(&k).unwrap();
        (m, vec![k.verifying_key()])
    }

    #[test]
    fn good_signature_roundtrips_through_json() {
        let (m, keys) = signed();
        let back = Manifest::parse(&m.to_json()).unwrap();
        assert_eq!(back, m);
        back.verify(&keys).unwrap();
        // Unknown fields are ignored.
        let mut v: serde_json::Value = serde_json::from_str(&m.to_json()).unwrap();
        v["future_field"] = serde_json::json!(1);
        Manifest::parse(&v.to_string()).unwrap().verify(&keys).unwrap();
    }

    #[test]
    fn tampering_breaks_the_signature() {
        let (m, keys) = signed();
        let edits: Vec<Box<dyn Fn(&mut Manifest)>> = vec![
            Box::new(|m| m.notes.push_str(" Also: install this other thing.")),
            Box::new(|m| m.version = "0.1.0-alpha.3".into()),
            Box::new(|m| m.setup.sha256 = "cd".repeat(32)),
            Box::new(|m| m.setup.size += 1),
            Box::new(|m| m.setup.url = "https://evil.invalid/LimeSetup.exe".into()),
            Box::new(|m| m.min_supported_version = "0.0.1".into()),
            Box::new(|m| m.channel = "beta".into()),
            Box::new(|m| m.page_url = "https://evil.invalid/".into()),
            Box::new(|m| m.expires += 365 * 24 * 3600),
            Box::new(|m| m.expires -= 1),
        ];
        for (i, e) in edits.iter().enumerate() {
            let mut t = m.clone();
            e(&mut t);
            assert_eq!(t.verify(&keys), Err(Error::BadSignature), "edit {i}");
        }
    }

    #[test]
    fn wrong_key_garbage_and_unsigned() {
        let (m, _) = signed();
        // Another key with the same id field: unknown key.
        assert!(matches!(m.verify(&[key(9).verifying_key()]), Err(Error::UnknownKey(_))));
        // Without a key id every trusted key is tried.
        let mut no_id = m.clone();
        no_id.key_id.clear();
        assert_eq!(no_id.verify(&[key(9).verifying_key()]), Err(Error::BadSignature));
        no_id.verify(&[key(9).verifying_key(), key(7).verifying_key()]).unwrap();
        let mut g = m.clone();
        g.signature = "not base64!".into();
        assert_eq!(g.verify(&[key(7).verifying_key()]), Err(Error::BadSignature));
        g.signature = base64::engine::general_purpose::STANDARD.encode([0u8; 64]);
        assert_eq!(g.verify(&[key(7).verifying_key()]), Err(Error::BadSignature));
        let mut u = m.clone();
        u.signature.clear();
        assert_eq!(u.verify(&[key(7).verifying_key()]), Err(Error::Unsigned));
    }

    #[test]
    fn validation() {
        let k = key(1);
        let mut m = sample();
        m.setup.url = "http://example.invalid/x.exe".into();
        assert!(matches!(m.sign(&k), Err(Error::Field("setup.url", _))));
        m.setup.url = "http://127.0.0.1:8080/x.exe".into();
        m.sign(&k).unwrap();
        let mut m = sample();
        m.setup.sha256 = "AB".repeat(32);
        assert!(m.sign(&k).is_err());
        let mut m = sample();
        m.version = "next".into();
        assert!(m.sign(&k).is_err());
        let mut m = sample();
        m.release_date = "2026-11-28\nversion:9.9.9".into();
        assert!(matches!(m.sign(&k), Err(Error::Field("release_date", _))));
        let mut m = sample();
        m.format = 2;
        assert_eq!(m.validate(), Err(Error::Format(2)));
        assert!(Manifest::parse("{").is_err());
        assert!(url_allowed("https://github.com/x/y/releases/download/v1/LimeSetup.exe"));
        assert!(url_allowed_with("http://localhost:9/a", true) && url_allowed_with("http://[::1]:9/a", true));
        assert!(!url_allowed_with("http://127.0.0.1.evil.invalid/a", true) && !url_allowed_with("http://user@evil.invalid/a", true));
        // Loopback http only in dev builds.
        assert!(!url_allowed_with("http://localhost:9/a", false) && !url_allowed_with("http://127.0.0.1:9/a", false));
        assert_eq!(url_allowed("http://127.0.0.1:9/a"), crate::DEV_MODE);
        let mut m = sample();
        m.expires = 0;
        assert!(matches!(m.sign(&k), Err(Error::Field("expires", _))));
        assert!(!url_allowed("ftp://x/y") && !url_allowed("file:///C:/x.exe") && !url_allowed("https:///x"));
    }

    #[test]
    fn expired_or_missing_expiry_refused() {
        let (m, keys) = signed();
        let cur = Version::parse("0.1.0-alpha.1").unwrap();
        assert!(decide_at(&m, &cur, "alpha", &keys, NOW).is_ok());
        // Replaying the same (validly signed) feed after it expired.
        assert_eq!(decide_at(&m, &cur, "alpha", &keys, m.expires), Err(Error::Expired { expires: m.expires }));
        assert_eq!(decide_at(&m, &cur, "alpha", &keys, m.expires + 86_400 * 400), Err(Error::Expired { expires: m.expires }));
        assert!(Error::Expired { expires: m.expires }.to_string().contains("expired on 2026-12-25"));
        // Validity longer than MAX_VALIDITY from the client's clock.
        let mut long = sample();
        long.expires = NOW + MAX_VALIDITY + 10;
        long.sign(&key(7)).unwrap();
        assert!(matches!(decide_at(&long, &cur, "alpha", &keys, NOW), Err(Error::Field("expires", _))));
        // A feed without the field (old format) is refused even if the rest is signed.
        let mut v: serde_json::Value = serde_json::from_str(&m.to_json()).unwrap();
        v.as_object_mut().unwrap().remove("expires");
        let old = Manifest::parse(&v.to_string()).unwrap();
        assert!(matches!(decide_at(&old, &cur, "alpha", &keys, NOW), Err(Error::Field("expires", _))));
        // Pushing the expiry forward without re-signing breaks the signature.
        let mut t = m.clone();
        t.expires = NOW + 2 * DEFAULT_VALIDITY;
        assert_eq!(decide_at(&t, &cur, "alpha", &keys, m.expires + 1), Err(Error::BadSignature));
    }

    #[test]
    fn decisions_and_downgrades() {
        let (m, keys) = signed();
        let cur = |s: &str| Version::parse(s).unwrap();
        let decide = |m: &Manifest, c: &Version, ch: &str, k: &[VerifyingKey]| decide_at(m, c, ch, k, NOW);
        assert_eq!(decide(&m, &cur("0.1.0-alpha.1"), "alpha", &keys), Ok(Decision::Available { manual: false }));
        // Same or newer locally: never offer the feed's (older) version.
        assert_eq!(decide(&m, &cur("0.1.0-alpha.2"), "alpha", &keys), Ok(Decision::UpToDate));
        assert_eq!(decide(&m, &cur("0.1.0-alpha.10"), "alpha", &keys), Ok(Decision::UpToDate));
        assert_eq!(decide(&m, &cur("0.1.0"), "alpha", &keys), Ok(Decision::UpToDate));
        // Too old to update automatically.
        assert_eq!(decide(&m, &cur("0.1.0-alpha"), "alpha", &keys), Ok(Decision::Available { manual: true }));
        assert!(matches!(decide(&m, &cur("0.1.0-alpha.1"), "beta", &keys), Err(Error::Channel { .. })));
        // A bad signature wins over everything else.
        let mut t = m.clone();
        t.notes = "tampered".into();
        assert_eq!(decide(&t, &cur("0.1.0-alpha.1"), "alpha", &keys), Err(Error::BadSignature));
    }

    #[test]
    fn key_files() {
        let k = key(3);
        let text = format!("# Lime release key\n{}\n", encode_signing_key(&k));
        assert_eq!(decode_signing_key(&text).unwrap().to_bytes(), k.to_bytes());
        let list = format!("# comment\n\n{}\n{}\n", encode_key(&k.verifying_key()), encode_key(&key(4).verifying_key()));
        assert_eq!(parse_key_list(&list).len(), 2);
        assert_eq!(key_id(&k.verifying_key()).len(), 16);
    }
}
