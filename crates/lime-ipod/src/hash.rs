//! device database header signatures (spec 04 §8).
//!
//! * hash58 (iPod classic, nano 3G/4G): HMAC-SHA1 over the whole file with
//!   three header ranges zeroed, keyed with a value derived from the device
//!   FireWire GUID (spec 04 §8.1). The derivation is built in
//!   ([`GuidKeyDerivation`]); callers may still supply their own
//!   [`Hash58KeyProvider`] (e.g. [`FixedKey`] in tests).
//! * hash72 (nano 5G) / hashAB (nano 6G): device-bound material, unsupported.

use crate::bytes::*;
use crate::device::{Capabilities, HashScheme};
use crate::sha1::{hmac_sha1, Sha1};
use crate::Error;

/// Supplies the hash58 HMAC key for a device's FireWire GUID.
pub trait Hash58KeyProvider: Send + Sync {
    fn key_for_guid(&self, firewire_guid: &[u8]) -> Option<Vec<u8>>;
}

/// A fixed key (useful for tests or for a key obtained elsewhere).
pub struct FixedKey(pub Vec<u8>);

impl Hash58KeyProvider for FixedKey {
    fn key_for_guid(&self, _guid: &[u8]) -> Option<Vec<u8>> {
        Some(self.0.clone())
    }
}

/// The built-in GUID → key derivation (spec 04 §8.1). Used automatically by
/// [`sign_for_device`] when no other provider is given.
#[derive(Debug, Clone, Copy, Default)]
pub struct GuidKeyDerivation;

impl Hash58KeyProvider for GuidKeyDerivation {
    fn key_for_guid(&self, firewire_guid: &[u8]) -> Option<Vec<u8>> {
        derive_hash58_key(firewire_guid).map(|k| k.to_vec())
    }
}

/// The built-in provider as a `'static` trait object.
pub static BUILTIN_HASH58: GuidKeyDerivation = GuidKeyDerivation;

/// 18-byte constant prefixed to the GUID-derived bytes before hashing (§8.1).
///
/// Interoperability data: the device only accepts a database whose hash58
/// was derived with this value, so it is a fixed fact of the on-device
/// format, not creative expression. The algorithm and this constant are
/// publicly documented by the libgpod project (credit to its authors for
/// that documentation); this implementation is our own and contains no
/// libgpod code. The two substitution tables are computed below rather
/// than copied.
const HASH58_SALT: [u8; 18] =
    [0x67, 0x23, 0xFE, 0x30, 0x45, 0x33, 0xF8, 0x90, 0x99, 0x21, 0x07, 0xC1, 0xD0, 0x12, 0xB2, 0xA1, 0x07, 0x81];

/// Multiply in GF(2^8) modulo x^8 + x^4 + x^3 + x + 1.
fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut r = 0u8;
    while b != 0 {
        if b & 1 != 0 {
            r ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0x1B;
        }
        b >>= 1;
    }
    r
}

/// The two byte-substitution tables used by the derivation: the AES (Rijndael)
/// S-box and its inverse (FIPS-197 §5.1.1), computed rather than transcribed.
fn substitution_tables() -> ([u8; 256], [u8; 256]) {
    // Multiplicative inverses via exp/log tables with generator 3.
    let mut exp = [0u8; 256];
    let mut log = [0u8; 256];
    let mut x = 1u8;
    for (i, e) in exp.iter_mut().take(255).enumerate() {
        *e = x;
        log[x as usize] = i as u8;
        x = gf_mul(x, 3);
    }
    let mut sbox = [0u8; 256];
    let mut inv = [0u8; 256];
    for v in 0..256usize {
        let b = if v == 0 { 0 } else { exp[(255 - log[v] as usize) % 255] };
        let s = b ^ b.rotate_left(1) ^ b.rotate_left(2) ^ b.rotate_left(3) ^ b.rotate_left(4) ^ 0x63;
        sbox[v] = s;
        inv[s as usize] = v as u8;
    }
    (sbox, inv)
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Least common multiple of two GUID bytes; 1 when either is zero (§8.1).
fn pair_lcm(a: u8, b: u8) -> u16 {
    let (a, b) = (a as u32, b as u32);
    if a == 0 || b == 0 {
        return 1;
    }
    (a * b / gcd(a, b)) as u16 // ≤ 255 × 254, fits
}

/// Derive the 20-byte hash58 key from a FireWire GUID (spec 04 §8.1).
/// Only the first 8 GUID bytes are used; `None` if fewer are given.
pub fn derive_hash58_key(guid: &[u8]) -> Option<[u8; 20]> {
    if guid.len() < 8 {
        return None;
    }
    let (s, inv) = substitution_tables();
    let mut mixed = [0u8; 16];
    for i in 0..4 {
        let l = pair_lcm(guid[2 * i], guid[2 * i + 1]);
        let [hi, lo] = l.to_be_bytes();
        mixed[4 * i..4 * i + 4].copy_from_slice(&[s[hi as usize], inv[hi as usize], s[lo as usize], inv[lo as usize]]);
    }
    let mut h = Sha1::new();
    h.update(&HASH58_SALT);
    h.update(&mixed);
    Some(h.finish())
}

/// Header ranges zeroed in the hash58 input.
pub const HASH58_ZEROED: [(usize, usize); 3] = [(0x18, 0x20), (0x32, 0x46), (0x58, 0x6C)];

/// Compute hash58 over a serialized device database with the given key.
pub fn compute_hash58(db: &[u8], key: &[u8]) -> [u8; 20] {
    let hlen = (u32_at(db, 4) as usize).min(db.len());
    let mut header = db[..hlen].to_vec();
    for (a, b) in HASH58_ZEROED {
        if b <= header.len() {
            header[a..b].fill(0);
        }
    }
    hmac_sha1(key, &[&header, &db[hlen..]])
}

/// Set the scheme fields and store hash58 at mhbd+0x58.
pub fn apply_hash58(db: &mut Vec<u8>, key: &[u8]) {
    put_u16(db, 0x30, 1);
    let present = u16_at(db, 0x70) | 1;
    put_u16(db, 0x70, present);
    let h = compute_hash58(db, key);
    put_bytes(db, 0x58, &h);
}

/// Check a stored hash58 against a key.
pub fn verify_hash58(db: &[u8], key: &[u8]) -> bool {
    db.get(0x58..0x6C).is_some_and(|stored| stored == compute_hash58(db, key))
}

/// Check a stored hash58 against the key derived from `guid`.
pub fn verify_hash58_for_guid(db: &[u8], guid: &[u8]) -> bool {
    derive_hash58_key(guid).is_some_and(|k| verify_hash58(db, &k))
}

/// Apply whatever the device requires, or fail if we cannot. With no
/// `provider`, hash58 uses the built-in [`GuidKeyDerivation`].
pub fn sign_for_device(
    db: &mut Vec<u8>,
    caps: &Capabilities,
    firewire_guid: Option<&[u8]>,
    provider: Option<&dyn Hash58KeyProvider>,
) -> Result<(), Error> {
    match caps.hash {
        HashScheme::None => Ok(()),
        HashScheme::Hash58 => {
            let guid = firewire_guid.ok_or(Error::Unsupported("hash58 needs the device FireWire GUID".into()))?;
            let provider = provider.unwrap_or(&BUILTIN_HASH58);
            let key = provider.key_for_guid(guid).ok_or(Error::Unsupported(
                "hash58 key derivation failed (FireWire GUID shorter than 8 bytes?)".into(),
            ))?;
            apply_hash58(db, &key);
            Ok(())
        }
        HashScheme::Hash72 => Err(Error::Unsupported("hash72 (nano 5G) requires device material".into())),
        HashScheme::HashAB => Err(Error::Unsupported("hashAB (nano 6G) is read-only".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn hash58_ignores_zeroed_ranges() {
        let mut db = vec![0u8; 0x200];
        db[0..4].copy_from_slice(b"mhbd");
        put_u32(&mut db, 4, 0xF4);
        put_u32(&mut db, 8, 0x200);
        db[0x150] = 7;
        apply_hash58(&mut db, b"key");
        assert!(verify_hash58(&db, b"key"));
        assert!(!verify_hash58(&db, b"other"));
        assert_eq!(u16_at(&db, 0x30), 1);
        assert_eq!(u16_at(&db, 0x70) & 1, 1);
        // changing the db id (zeroed range) keeps it valid
        db[0x18] = 0xAA;
        assert!(verify_hash58(&db, b"key"));
        // changing body breaks it
        db[0x150] = 8;
        assert!(!verify_hash58(&db, b"key"));
    }

    #[test]
    fn substitution_tables_are_rijndael_sboxes() {
        let (s, inv) = substitution_tables();
        // FIPS-197 Figure 7 / Figure 14 spot values.
        assert_eq!(&s[..8], &[0x63, 0x7C, 0x77, 0x7B, 0xF2, 0x6B, 0x6F, 0xC5]);
        assert_eq!(s[0x53], 0xED);
        assert_eq!(s[0xFF], 0x16);
        assert_eq!(&inv[..8], &[0x52, 0x09, 0x6A, 0xD5, 0x30, 0x36, 0xA5, 0x38]);
        assert_eq!(inv[0xFF], 0x7D);
        for v in 0..256 {
            assert_eq!(inv[s[v] as usize] as usize, v);
        }
    }

    #[test]
    fn lcm_rule() {
        assert_eq!(pair_lcm(0, 5), 1);
        assert_eq!(pair_lcm(7, 0), 1);
        assert_eq!(pair_lcm(4, 6), 12);
        assert_eq!(pair_lcm(255, 254), 64770);
    }

    /// Known-answer vectors produced by an independent reference (a Python
    /// script written from the long-deployed open-source hash58 code, using
    /// its literal tables), not by this implementation.
    #[test]
    fn key_known_answers() {
        for (g, k) in [
            ("000A27001A2B3C4D", "ba6daea16d8210c1c5bfedc48cb66393a97c5ac5"),
            ("000A2700156E1F2A", "c8cb7afcaaf39e75d0fa8355c0f0b4b5622bff52"),
            ("0000000000000000", "7eb88d2a6ece73f0976c4454658455f7c757e874"),
            ("FFFFFFFFFFFFFFFF", "c57e767ea4f1bc02af0872219759625a95f913cd"),
            ("00A0270012345678", "3731e4392413766b9ebda282aa45c50775668ab7"),
        ] {
            assert_eq!(derive_hash58_key(&hex(g)).unwrap().to_vec(), hex(k), "guid {g}");
        }
        // Only the first 8 bytes matter; shorter GUIDs are refused.
        let mut long = hex("000A27001A2B3C4D");
        long.extend_from_slice(&[1, 2, 3, 4]);
        assert_eq!(derive_hash58_key(&long), derive_hash58_key(&hex("000A27001A2B3C4D")));
        assert!(derive_hash58_key(&[0; 7]).is_none());
    }

    #[test]
    fn whole_db_known_answer() {
        let mut db = vec![0u8; 0x200];
        db[0..4].copy_from_slice(b"mhbd");
        put_u32(&mut db, 4, 0xF4);
        put_u32(&mut db, 8, 0x200);
        for (i, b) in db.iter_mut().enumerate().skip(0xF4) {
            *b = (i * 7) as u8;
        }
        db[0x18..0x20].copy_from_slice(&[9; 8]); // zeroed for hashing
        let guid = hex("000A27001A2B3C4D");
        let key = derive_hash58_key(&guid).unwrap();
        apply_hash58(&mut db, &key);
        assert_eq!(db[0x58..0x6C].to_vec(), hex("8f3b085cddab067a9409591bc756cda21c6125f4"));
        assert!(verify_hash58_for_guid(&db, &guid));
        assert!(!verify_hash58_for_guid(&db, &hex("000A27001A2B3C4E")));
    }

    #[test]
    fn sign_uses_builtin_when_no_provider() {
        let caps = crate::device::derive_capabilities(
            crate::device::DeviceFamily::Classic,
            None,
            std::path::Path::new("."),
        );
        let mut db = vec![0u8; 0x100];
        db[0..4].copy_from_slice(b"mhbd");
        put_u32(&mut db, 4, 0xF4);
        put_u32(&mut db, 8, 0x100);
        let guid = hex("000A2700156E1F2A");
        sign_for_device(&mut db, &caps, Some(&guid), None).unwrap();
        assert!(verify_hash58_for_guid(&db, &guid));
        assert!(sign_for_device(&mut db, &caps, None, None).is_err());
    }
}
