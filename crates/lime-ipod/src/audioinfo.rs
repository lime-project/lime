//! Per-file playback data the iPod needs in `mhit` but the library rows do
//! not carry: Sound Check and gapless information (spec 04 §5.3.1).
//!
//! * Sound Check (mhit+0x4C) is a linear gain factor × 1000 (1000 = 0 dB;
//!   larger values attenuate). Sources, in order: the `iTunNORM`
//!   comment (max of its two 1/1000-W channel values), then ReplayGain track
//!   gain converted with `1000 × 10^(−gain/10)`.
//! * Gapless (MP4/M4A only): `iTunSMPB` (encoder delay, padding, audible
//!   sample count), else the first audio track's edit list (`elst`) and media
//!   duration, else — for Apple Lossless, which has no encoder delay — the
//!   media duration alone.

use crate::devicedb::Track;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Gapless playback numbers (in samples, except `gapless_data`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Gapless {
    pub pregap: u32,
    pub postgap: u32,
    pub sample_count: u64,
    /// MP3 only (bytes up to the end of the audible data); 0 here.
    pub gapless_data: u32,
}

/// What [`analyze`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AudioInfo {
    pub soundcheck: Option<u32>,
    pub gapless: Option<Gapless>,
}

/// Sound Check value for a ReplayGain-style gain in dB.
pub fn soundcheck_from_gain(gain_db: f32) -> u32 {
    let v = 1000.0 * 10f64.powf(-(gain_db as f64) / 10.0);
    v.round().clamp(1.0, u32::MAX as f64) as u32
}

/// Sound Check from an `iTunNORM` value (ten hex words; the first two are the
/// per-channel 1/1000 W adjustments).
pub fn soundcheck_from_itunnorm(s: &str) -> Option<u32> {
    let w: Vec<u32> = s.split_whitespace().filter_map(|x| u32::from_str_radix(x, 16).ok()).collect();
    match w.as_slice() {
        [a, b, ..] => Some((*a).max(*b)).filter(|v| *v != 0),
        [a] => Some(*a).filter(|v| *v != 0),
        _ => None,
    }
}

/// Gapless numbers from an `iTunSMPB` value
/// (`" 00000000 <delay> <padding> <64-bit sample count> ..."`).
pub fn gapless_from_itunsmpb(s: &str) -> Option<Gapless> {
    let w: Vec<&str> = s.split_whitespace().collect();
    if w.len() < 4 {
        return None;
    }
    let pregap = u32::from_str_radix(w[1], 16).ok()?;
    let postgap = u32::from_str_radix(w[2], 16).ok()?;
    let sample_count = u64::from_str_radix(w[3], 16).ok()?;
    (sample_count > 0).then_some(Gapless { pregap, postgap, sample_count, gapless_data: 0 })
}

/// Apply what was found to a track record.
pub fn apply(t: &mut Track, info: &AudioInfo) {
    if let Some(sc) = info.soundcheck {
        t.soundcheck = sc;
    }
    if let Some(g) = info.gapless {
        t.pregap = g.pregap;
        t.postgap = g.postgap;
        t.sample_count = g.sample_count;
        t.gapless_data = g.gapless_data;
    }
}

/// Inspect an audio file (read-only). Never fails: missing data is `None`.
pub fn analyze(path: &Path) -> AudioInfo {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let mut info = AudioInfo::default();
    let mut rg_gain = None;
    if matches!(ext.as_str(), "m4a" | "m4b" | "mp4" | "aac" | "m4v") {
        if let Some(m) = read_moov(path).as_deref().map(parse_moov) {
            info.soundcheck = m.itunnorm.as_deref().and_then(soundcheck_from_itunnorm);
            rg_gain = m.rg_track_gain;
            info.gapless = m.gapless();
        }
    }
    #[cfg(feature = "tags")]
    if info.soundcheck.is_none() && rg_gain.is_none() {
        rg_gain = lime_tags::read(path).ok().and_then(|m| m.rg_track_gain);
    }
    if info.soundcheck.is_none() {
        info.soundcheck = rg_gain.map(soundcheck_from_gain);
    }
    info
}

/// Read the top-level `moov` box (bounded at 64 MiB).
fn read_moov(path: &Path) -> Option<Vec<u8>> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut pos = 0u64;
    while pos + 8 <= len {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut h = [0u8; 16];
        f.read_exact(&mut h[..8]).ok()?;
        let mut size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
        let mut hdr = 8u64;
        if size == 1 {
            f.read_exact(&mut h[8..16]).ok()?;
            size = u64::from_be_bytes(h[8..16].try_into().ok()?);
            hdr = 16;
        } else if size == 0 {
            size = len - pos;
        }
        if size < hdr {
            return None;
        }
        if &h[4..8] == b"moov" {
            let body = size - hdr;
            if body > 64 << 20 {
                return None;
            }
            let mut v = vec![0u8; body as usize];
            f.read_exact(&mut v).ok()?;
            return Some(v);
        }
        pos += size;
    }
    None
}

/// Iterate the child boxes of `b`: (type, body).
fn boxes(b: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut p = 0usize;
    std::iter::from_fn(move || {
        if p + 8 > b.len() {
            return None;
        }
        let mut size = u32::from_be_bytes(b[p..p + 4].try_into().ok()?) as usize;
        let mut hdr = 8;
        if size == 1 {
            size = u64::from_be_bytes(b.get(p + 8..p + 16)?.try_into().ok()?) as usize;
            hdr = 16;
        } else if size == 0 {
            size = b.len() - p;
        }
        if size < hdr || p + size > b.len() {
            return None;
        }
        let r = (&b[p + 4..p + 8], &b[p + hdr..p + size]);
        p += size;
        Some(r)
    })
}

fn child<'a>(b: &'a [u8], kind: &[u8]) -> Option<&'a [u8]> {
    boxes(b).find(|(k, _)| *k == kind).map(|(_, v)| v)
}

fn be32(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
fn be64(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

/// First sound track: (timescale, duration, codec four-cc, first edit-list
/// entry as (segment duration in movie timescale, media time)).
type SoundTrack = (u32, u64, [u8; 4], Option<(u64, i64)>);

#[derive(Debug, Default)]
struct MoovInfo {
    itunnorm: Option<String>,
    itunsmpb: Option<String>,
    rg_track_gain: Option<f32>,
    movie_timescale: u32,
    sound: Option<SoundTrack>,
}

impl MoovInfo {
    fn gapless(&self) -> Option<Gapless> {
        if let Some(g) = self.itunsmpb.as_deref().and_then(gapless_from_itunsmpb) {
            return Some(g);
        }
        let (ts, dur, codec, elst) = self.sound?;
        if ts == 0 || dur == 0 {
            return None;
        }
        if let Some((seg, media_time)) = elst {
            if media_time >= 0 && seg > 0 && self.movie_timescale > 0 {
                let count = (seg as u128 * ts as u128 / self.movie_timescale as u128) as u64;
                let pre = media_time as u64;
                if count > 0 && pre + count <= dur {
                    let post = dur - pre - count;
                    return Some(Gapless {
                        pregap: pre.min(u32::MAX as u64) as u32,
                        postgap: post.min(u32::MAX as u64) as u32,
                        sample_count: count,
                        gapless_data: 0,
                    });
                }
            }
        }
        // Apple Lossless: no encoder delay or padding.
        (&codec == b"alac").then_some(Gapless { pregap: 0, postgap: 0, sample_count: dur, gapless_data: 0 })
    }
}

fn parse_moov(moov: &[u8]) -> MoovInfo {
    let mut m = MoovInfo::default();
    if let Some(mvhd) = child(moov, b"mvhd") {
        m.movie_timescale = if mvhd.first() == Some(&1) { be32(mvhd, 20) } else { be32(mvhd, 12) }.unwrap_or(0);
    }
    for (k, trak) in boxes(moov) {
        if k != b"trak" || m.sound.is_some() {
            continue;
        }
        let Some(mdia) = child(trak, b"mdia") else { continue };
        let is_sound = child(mdia, b"hdlr").is_some_and(|h| h.get(8..12) == Some(b"soun"));
        if !is_sound {
            continue;
        }
        let Some(mdhd) = child(mdia, b"mdhd") else { continue };
        let (ts, dur) = if mdhd.first() == Some(&1) {
            (be32(mdhd, 20).unwrap_or(0), be64(mdhd, 24).unwrap_or(0))
        } else {
            (be32(mdhd, 12).unwrap_or(0), be32(mdhd, 16).unwrap_or(0) as u64)
        };
        let codec = child(mdia, b"minf")
            .and_then(|x| child(x, b"stbl"))
            .and_then(|x| child(x, b"stsd"))
            .and_then(|s| s.get(12..16))
            .and_then(|c| c.try_into().ok())
            .unwrap_or([0; 4]);
        let elst = child(trak, b"edts").and_then(|e| child(e, b"elst")).and_then(|e| {
            let v1 = e.first() == Some(&1);
            if be32(e, 4)? == 0 {
                return None;
            }
            if v1 {
                Some((be64(e, 8)?, be64(e, 16)? as i64))
            } else {
                Some((be32(e, 8)? as u64, be32(e, 12)? as i32 as i64))
            }
        });
        m.sound = Some((ts, dur, codec, elst));
    }
    let ilst = child(moov, b"udta").and_then(|u| child(u, b"meta")).and_then(|meta| {
        // `meta` is a full box (4 bytes version/flags) in MP4; tolerate both.
        child(meta.get(4..).unwrap_or(&[]), b"ilst").or_else(|| child(meta, b"ilst"))
    });
    if let Some(ilst) = ilst {
        for (k, item) in boxes(ilst) {
            if k != b"----" {
                continue;
            }
            let name = child(item, b"name").and_then(|n| n.get(4..)).map(|n| String::from_utf8_lossy(n).to_string());
            let data = child(item, b"data").and_then(|d| d.get(8..)).map(|d| String::from_utf8_lossy(d).to_string());
            let (Some(name), Some(data)) = (name, data) else { continue };
            match name.to_ascii_lowercase().as_str() {
                "itunnorm" => m.itunnorm = Some(data),
                "itunsmpb" => m.itunsmpb = Some(data),
                "replaygain_track_gain" => {
                    m.rg_track_gain = data.trim().trim_end_matches("dB").trim_end_matches("db").trim().parse().ok()
                }
                _ => {}
            }
        }
    }
    m
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }
    fn freeform(name: &str, value: &str) -> Vec<u8> {
        let mut mean = vec![0; 4];
        mean.extend_from_slice(crate::names::MP4_FREEFORM_MEAN.as_bytes());
        let mut nm = vec![0; 4];
        nm.extend_from_slice(name.as_bytes());
        let mut data = vec![0, 0, 0, 1, 0, 0, 0, 0];
        data.extend_from_slice(value.as_bytes());
        bx(b"----", &[bx(b"mean", &mean), bx(b"name", &nm), bx(b"data", &data)].concat())
    }

    /// A minimal M4A: ftyp, moov (mvhd, one sound trak with mdhd/hdlr/stsd
    /// and optional elst, udta/meta/ilst with freeform items), mdat.
    pub(crate) fn fake_m4a(codec: &[u8; 4], sr: u32, dur: u32, elst: Option<(u32, i32)>, items: &[(&str, &str)]) -> Vec<u8> {
        let mut mvhd = vec![0u8; 100];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        let mut mdhd = vec![0u8; 24];
        mdhd[12..16].copy_from_slice(&sr.to_be_bytes());
        mdhd[16..20].copy_from_slice(&dur.to_be_bytes());
        let mut hdlr = vec![0u8; 24];
        hdlr[8..12].copy_from_slice(b"soun");
        let mut stsd = vec![0u8; 8];
        stsd[4..8].copy_from_slice(&1u32.to_be_bytes());
        stsd.extend_from_slice(&bx(codec, &[0u8; 28]));
        let stbl = bx(b"stbl", &bx(b"stsd", &stsd));
        let minf = bx(b"minf", &stbl);
        let mdia = bx(b"mdia", &[bx(b"mdhd", &mdhd), bx(b"hdlr", &hdlr), minf].concat());
        let mut trak_body = Vec::new();
        if let Some((seg, mt)) = elst {
            let mut e = vec![0u8; 4];
            e.extend_from_slice(&1u32.to_be_bytes());
            e.extend_from_slice(&seg.to_be_bytes());
            e.extend_from_slice(&mt.to_be_bytes());
            e.extend_from_slice(&0x0001_0000u32.to_be_bytes());
            trak_body.extend_from_slice(&bx(b"edts", &bx(b"elst", &e)));
        }
        trak_body.extend_from_slice(&mdia);
        let ilst = bx(b"ilst", &items.iter().map(|(n, v)| freeform(n, v)).collect::<Vec<_>>().concat());
        let meta = bx(b"meta", &[vec![0u8; 4], ilst].concat());
        let moov = bx(b"moov", &[bx(b"mvhd", &mvhd), bx(b"trak", &trak_body), bx(b"udta", &meta)].concat());
        [bx(b"ftyp", b"M4A \0\0\0\0M4A mp42"), moov, bx(b"mdat", &[0u8; 64])].concat()
    }

    #[test]
    fn soundcheck_conversions() {
        assert_eq!(soundcheck_from_gain(0.0), 1000);
        assert_eq!(soundcheck_from_gain(-10.0), 10000);
        assert_eq!(soundcheck_from_gain(3.0), 501);
        assert_eq!(
            soundcheck_from_itunnorm(" 000003E8 000004B0 00002710 00002710 00000000 00000000 00007FFF 00007FFF 00000000 00000000"),
            Some(0x4B0)
        );
        assert_eq!(soundcheck_from_itunnorm("zz"), None);
    }

    #[test]
    fn itunsmpb_parse() {
        let g = gapless_from_itunsmpb(" 00000000 00000840 000001CA 00000000003F31F6 00000000 00000000").unwrap();
        assert_eq!((g.pregap, g.postgap, g.sample_count), (0x840, 0x1CA, 0x3F31F6));
        assert!(gapless_from_itunsmpb("junk").is_none());
    }

    #[test]
    fn analyze_m4a_variants() {
        let dir = tempfile::tempdir().unwrap();
        // AAC with iTunSMPB + iTunNORM
        let p = dir.path().join("a.m4a");
        std::fs::write(
            &p,
            fake_m4a(
                b"mp4a",
                44100,
                441000 + 2112 + 312,
                None,
                &[
                    ("iTunSMPB", " 00000000 00000840 00000138 000000000006BAA8 00000000"),
                    ("iTunNORM", " 00000800 00000900 00000000 00000000 00000000 00000000 00000000 00000000 00000000 00000000"),
                ],
            ),
        )
        .unwrap();
        let i = analyze(&p);
        assert_eq!(i.soundcheck, Some(0x900));
        assert_eq!(i.gapless, Some(Gapless { pregap: 2112, postgap: 312, sample_count: 441000, gapless_data: 0 }));
        // AAC with an edit list (ffmpeg style) + ReplayGain freeform
        let p = dir.path().join("b.m4a");
        std::fs::write(&p, fake_m4a(b"mp4a", 48000, 48000 * 3 + 1024 + 500, Some((3000, 1024)), &[("replaygain_track_gain", "-6.00 dB")]))
            .unwrap();
        let i = analyze(&p);
        assert_eq!(i.gapless, Some(Gapless { pregap: 1024, postgap: 500, sample_count: 144000, gapless_data: 0 }));
        assert_eq!(i.soundcheck, Some(soundcheck_from_gain(-6.0)));
        // ALAC: no delay, whole media duration
        let p = dir.path().join("c.m4a");
        std::fs::write(&p, fake_m4a(b"alac", 44100, 1_000_000, None, &[])).unwrap();
        let i = analyze(&p);
        assert_eq!(i.gapless, Some(Gapless { pregap: 0, postgap: 0, sample_count: 1_000_000, gapless_data: 0 }));
        // Plain AAC without any gapless data: nothing invented
        let p = dir.path().join("d.m4a");
        std::fs::write(&p, fake_m4a(b"mp4a", 44100, 1_000_000, None, &[])).unwrap();
        assert_eq!(analyze(&p).gapless, None);
        // not an MP4
        let p = dir.path().join("e.m4a");
        std::fs::write(&p, b"garbage").unwrap();
        assert_eq!(analyze(&p).gapless, None);
    }
}
