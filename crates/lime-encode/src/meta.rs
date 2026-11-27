//! Tag + artwork transfer into the output's `moov/udta/meta/ilst`, plus
//! Sound Check (`iTunNORM`) and gapless (`iTunSMPB`) atoms.
//!
//! Tags are read with lofty (any source format), converted to an MP4
//! `ilst`, and serialised by lofty into a tiny in-memory skeleton file from
//! which we lift the finished `udta` box, so the real output is written in
//! one pass with `moov` before `mdat`.

use crate::Error;
use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::TaggedFileExt;
use lofty::mp4::Ilst;
use lofty::picture::{MimeType, PictureType};
use lofty::prelude::{ItemKey, TagExt};
use lofty::probe::Probe;
use lofty::tag::{ItemValue, Tag, TagItem, TagType};
use std::io::Cursor;
use std::path::Path;

/// What we keep from the source's tags.
pub struct SourceTags {
    pub tag: Tag,
    pub rg_track_gain: Option<f32>,
    pub rg_track_peak: Option<f32>,
    pub rg_album_gain: Option<f32>,
}

/// Freeform keys we always regenerate (never copied from the source).
/// Key prefix of MP4 freeform (`----`) items in the namespace players read
/// (the namespace string is fixed by the format).
pub(crate) const FREEFORM_PREFIX: &str = "----:com.apple.iTunes:";

const DROP_FREEFORM: &[&str] = &["itunsmpb", "itunnorm", "itunpgap", "encoding params"];

fn parse_db(v: &str) -> Option<f32> {
    v.trim().trim_end_matches(|c: char| c.is_alphabetic() || c.is_whitespace()).trim().parse().ok().filter(|g: &f32| g.is_finite())
}

/// Read the source's tags (empty tag when the file has none or they
/// cannot be parsed — tags must never fail a transcode).
pub fn read_source(src: &Path, copy_art: bool) -> SourceTags {
    let tag = Probe::open(src)
        .ok()
        .and_then(|p| p.options(ParseOptions::new().read_properties(false)).guess_file_type().ok())
        .and_then(|p| p.read().ok())
        .and_then(|f| f.primary_tag().or_else(|| f.first_tag()).cloned())
        .unwrap_or_else(|| Tag::new(TagType::Mp4Ilst));

    let text = |k: &ItemKey| tag.get_string(k).map(str::to_string);
    let rg_track_gain = text(&ItemKey::ReplayGainTrackGain).as_deref().and_then(parse_db);
    let rg_track_peak = text(&ItemKey::ReplayGainTrackPeak).and_then(|v| v.trim().parse::<f32>().ok()).filter(|p| p.is_finite() && *p > 0.0);
    let rg_album_gain = text(&ItemKey::ReplayGainAlbumGain).as_deref().and_then(parse_db);

    // Rebuild: coalesce multi-valued text items, make unknown keys
    // freeform (`----`) atoms, drop regenerated ones.
    let mut out = Tag::new(TagType::Mp4Ilst);
    let mut seen: Vec<ItemKey> = Vec::new();
    for item in tag.items() {
        let key = item.key().clone();
        if seen.contains(&key) {
            continue;
        }
        seen.push(key.clone());
        let values: Vec<String> = tag.get_strings(&key).map(str::to_string).collect();
        if values.is_empty() {
            continue; // binary items (e.g. ID3 PRIV) have no MP4 equivalent
        }
        let key = match key {
            ItemKey::Unknown(k) => {
                let lower = k.to_ascii_lowercase();
                let name = lower.rsplit(':').next().unwrap_or("");
                if DROP_FREEFORM.contains(&name) {
                    continue;
                }
                if k.starts_with("----:") || (k.len() == 4 && k.chars().all(|c| c.is_ascii_graphic() || c == '\u{a9}')) {
                    ItemKey::Unknown(k)
                } else {
                    ItemKey::Unknown(format!("{FREEFORM_PREFIX}{k}"))
                }
            }
            ItemKey::EncoderSoftware | ItemKey::EncoderSettings => continue,
            k => k,
        };
        let joined = if matches!(key, ItemKey::TrackNumber | ItemKey::TrackTotal | ItemKey::DiscNumber | ItemKey::DiscTotal) {
            values[0].clone()
        } else {
            values.join("; ")
        };
        out.push_unchecked(TagItem::new(key, ItemValue::Text(joined)));
    }
    out.push_unchecked(TagItem::new(ItemKey::EncoderSoftware, ItemValue::Text(format!("Lime {}", env!("CARGO_PKG_VERSION")))));

    if copy_art {
        let pics = tag.pictures();
        let pick = pics.iter().find(|p| p.pic_type() == PictureType::CoverFront).or_else(|| pics.first());
        if let Some(p) = pick {
            let data = p.data();
            let ok = data.starts_with(&[0xFF, 0xD8, 0xFF]) || data.starts_with(b"\x89PNG");
            if ok {
                let mime = if data.starts_with(b"\x89PNG") { MimeType::Png } else { MimeType::Jpeg };
                out.push_picture(lofty::picture::Picture::new_unchecked(PictureType::CoverFront, Some(mime), None, data.to_vec()));
            }
        }
    }
    SourceTags { tag: out, rg_track_gain, rg_track_peak, rg_album_gain }
}

/// ReplayGain gain (dB) → device database / `iTunNORM` Sound Check value
/// (`1000 · 10^(−gain/10)`, clamped to the format's 0..=65534 range).
///
/// Players apply `−10·log10(value/1000)` dB on playback, so this is an
/// exact inverse of the ReplayGain adjustment.
pub fn replaygain_to_soundcheck(gain_db: f32) -> u32 {
    soundcheck_base(gain_db, 1000.0)
}

fn soundcheck_base(gain_db: f32, base: f64) -> u32 {
    let v = base * 10f64.powf(-(gain_db as f64) / 10.0);
    v.round().clamp(1.0, 65534.0) as u32
}

/// ReplayGain track gain (dB) and optional peak (linear, 1.0 = full scale)
/// → the `iTunNORM` string as players write it (ten 8-digit hex fields).
pub fn replaygain_to_itunnorm(gain_db: f32, peak: Option<f32>) -> String {
    let g1000 = soundcheck_base(gain_db, 1000.0);
    let g2500 = soundcheck_base(gain_db, 2500.0);
    let pk = peak.map_or(0x7FFF, |p| (p as f64 * 32768.0).round().clamp(0.0, 0x7FFF_FFFF as f64) as u32);
    format!(" {g1000:08X} {g1000:08X} {g2500:08X} {g2500:08X} 00024CA8 00024CA8 {pk:08X} {pk:08X} 00024CA8 00024CA8")
}

/// The `iTunSMPB` string for encoder `delay`, `padding` and the original
/// (valid) sample count.
pub fn itunsmpb(delay: u32, padding: u32, frames: u64) -> String {
    format!(" 00000000 {delay:08X} {padding:08X} {frames:016X} 00000000 00000000 00000000 00000000 00000000 00000000 00000000 00000000")
}

/// Serialise `tag` (+ freeform extras) as a complete `udta` box.
pub fn udta_box(tag: Tag, extras: &[(&str, String)]) -> Result<Vec<u8>, Error> {
    let mut tag = tag;
    for (name, value) in extras {
        tag.push_unchecked(TagItem::new(ItemKey::Unknown(format!("{FREEFORM_PREFIX}{name}")), ItemValue::Text(value.clone())));
    }
    let ilst: Ilst = tag.into();

    // Skeleton: ftyp + moov(mvhd) — enough for lofty's MP4 writer.
    let mut sk = Vec::new();
    crate::mp4::bx(&mut sk, b"ftyp", b"M4A \0\0\0\0M4A mp42isom\0\0\0\0");
    let mut mvhd = vec![0u8; 100];
    mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
    let mut moov = Vec::new();
    crate::mp4::bx(&mut moov, b"mvhd", &mvhd);
    crate::mp4::bx(&mut sk, b"moov", &moov);
    let mut cur = Cursor::new(sk);
    ilst.save_to(&mut cur, WriteOptions::default().preferred_padding(512))
        .map_err(|e| Error::Tags(e.to_string()))?;
    let bytes = cur.into_inner();
    find_child(&bytes, b"moov")
        .and_then(|moov| find_child(&moov[8..], b"udta"))
        .map(|u| u.to_vec())
        .ok_or_else(|| Error::Tags("tag writer produced no udta".into()))
}

/// First box `fourcc` among the boxes laid out in `data` (header included).
pub(crate) fn find_child<'a>(data: &'a [u8], fourcc: &[u8; 4]) -> Option<&'a [u8]> {
    let mut p = 0usize;
    while p + 8 <= data.len() {
        let size = u32::from_be_bytes(data[p..p + 4].try_into().ok()?) as usize;
        if size < 8 || p + size > data.len() {
            return None;
        }
        if &data[p + 4..p + 8] == fourcc {
            return Some(&data[p..p + size]);
        }
        p += size;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soundcheck_values() {
        assert_eq!(replaygain_to_soundcheck(0.0), 1000);
        assert_eq!(replaygain_to_soundcheck(-10.0), 10000);
        assert_eq!(replaygain_to_soundcheck(10.0), 100);
        assert_eq!(replaygain_to_soundcheck(-6.0), 3981);
        assert_eq!(replaygain_to_soundcheck(-30.0), 65534); // clamped
        assert_eq!(replaygain_to_soundcheck(60.0), 1);
    }

    #[test]
    fn itunnorm_format() {
        let s = replaygain_to_itunnorm(-6.0, Some(1.0));
        assert_eq!(s, " 00000F8D 00000F8D 000026E1 000026E1 00024CA8 00024CA8 00008000 00008000 00024CA8 00024CA8");
        let f: Vec<&str> = s.split_whitespace().collect();
        assert_eq!(f.len(), 10);
        assert!(f.iter().all(|x| x.len() == 8));
        // Inverse: the player's adjustment equals the ReplayGain gain.
        let v = u32::from_str_radix(f[0], 16).unwrap() as f64;
        assert!((-10.0 * (v / 1000.0).log10() - -6.0).abs() < 0.01);
    }

    #[test]
    fn itunsmpb_format() {
        assert_eq!(
            itunsmpb(2112, 0x1CA, 0x3F31F6),
            " 00000000 00000840 000001CA 00000000003F31F6 00000000 00000000 00000000 00000000 00000000 00000000 00000000 00000000"
        );
    }

    #[test]
    fn db_parse() {
        assert_eq!(parse_db("-6.52 dB"), Some(-6.52));
        assert_eq!(parse_db("+1.00 dB"), Some(1.0));
        assert_eq!(parse_db("x"), None);
    }
}
