//! Minimal, structurally valid audio files built in code, for tests.
//!
//! The "audio" payloads are deterministic byte patterns (never `0xFF`, so
//! they can't fake MPEG/FLAC sync codes); they are not decodable sound but
//! every container is well-formed enough for tag readers and writers.
//! [`Fixture::payload`] lets tests check the audio bytes survive a rewrite.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// A generated file's bytes plus the audio payload embedded in it.
pub struct Fixture {
    pub bytes: Vec<u8>,
    pub payload: Vec<u8>,
    pub ext: &'static str,
}

impl Fixture {
    /// Write to `dir/name.ext` and return the path.
    pub fn write_to(&self, dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(format!("{name}.{}", self.ext));
        std::fs::write(&p, &self.bytes).expect("write fixture");
        p
    }
}

/// Supported fixture kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Wav,
    Aiff,
    Mp3,
    Flac,
    Opus,
    M4a,
    WavPack,
}

pub const ALL: &[Kind] = &[Kind::Wav, Kind::Aiff, Kind::Mp3, Kind::Flac, Kind::Opus, Kind::M4a, Kind::WavPack];

pub fn make(kind: Kind) -> Fixture {
    match kind {
        Kind::Wav => wav(),
        Kind::Aiff => aiff(),
        Kind::Mp3 => mp3(),
        Kind::Flac => flac(),
        Kind::Opus => opus(),
        Kind::M4a => m4a(),
        Kind::WavPack => wavpack(),
    }
}

fn pattern(n: usize, seed: u32) -> Vec<u8> {
    let mut x = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x % 251) as u8
        })
        .collect()
}

/// 16-bit stereo 44.1 kHz PCM, 100 ms.
pub fn wav() -> Fixture {
    let data = pattern(4410 * 4, 1);
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&((4 + 8 + 16 + 8 + data.len()) as u32).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&44100u32.to_le_bytes());
    b.extend_from_slice(&(44100u32 * 4).to_le_bytes());
    b.extend_from_slice(&4u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(data.len() as u32).to_le_bytes());
    b.extend_from_slice(&data);
    Fixture { bytes: b, payload: data, ext: "wav" }
}

/// 16-bit stereo 44.1 kHz AIFF, 100 ms.
pub fn aiff() -> Fixture {
    let frames = 4410u32;
    let data = pattern(frames as usize * 4, 2);
    let mut comm = Vec::new();
    comm.extend_from_slice(&2u16.to_be_bytes());
    comm.extend_from_slice(&frames.to_be_bytes());
    comm.extend_from_slice(&16u16.to_be_bytes());
    // 44100 as 80-bit IEEE extended.
    comm.extend_from_slice(&[0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]);
    let mut b = Vec::new();
    b.extend_from_slice(b"FORM");
    b.extend_from_slice(&((4 + 8 + comm.len() + 8 + 8 + data.len()) as u32).to_be_bytes());
    b.extend_from_slice(b"AIFFCOMM");
    b.extend_from_slice(&(comm.len() as u32).to_be_bytes());
    b.extend_from_slice(&comm);
    b.extend_from_slice(b"SSND");
    b.extend_from_slice(&((8 + data.len()) as u32).to_be_bytes());
    b.extend_from_slice(&[0; 8]);
    b.extend_from_slice(&data);
    Fixture { bytes: b, payload: data, ext: "aiff" }
}

/// 40 MPEG-1 Layer III frames, 128 kbit/s, 44.1 kHz, stereo (~1 s).
pub fn mp3() -> Fixture {
    let frame_len = 417; // 144 * 128000 / 44100
    let mut b = Vec::new();
    for i in 0..40 {
        b.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        b.extend_from_slice(&[0; 32]); // side info
        b.extend_from_slice(&pattern(frame_len - 36, 100 + i));
    }
    Fixture { payload: b.clone(), bytes: b, ext: "mp3" }
}

/// FLAC: STREAMINFO (16-bit stereo 44.1 kHz, 1 s), an empty
/// VORBIS_COMMENT and PADDING, followed by opaque frame bytes.
pub fn flac() -> Fixture {
    let data = pattern(8000, 3);
    let mut b = Vec::new();
    b.extend_from_slice(b"fLaC");
    b.push(0x00); // STREAMINFO (not last)
    b.extend_from_slice(&[0, 0, 34]);
    b.extend_from_slice(&4096u16.to_be_bytes());
    b.extend_from_slice(&4096u16.to_be_bytes());
    b.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // min/max frame size unknown
    let packed: u64 = (44100u64 << 44) | (1u64 << 41) | (15u64 << 36) | 44100u64;
    b.extend_from_slice(&packed.to_be_bytes());
    b.extend_from_slice(&[0; 16]); // MD5
    // VORBIS_COMMENT with only a vendor string, then PADDING (last), the
    // way encoders lay files out.
    let vendor = b"lime-fixture";
    let vc_len = 4 + vendor.len() + 4;
    b.push(0x04);
    b.extend_from_slice(&(vc_len as u32).to_be_bytes()[1..]);
    b.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    b.extend_from_slice(vendor);
    b.extend_from_slice(&0u32.to_le_bytes());
    b.push(0x81);
    b.extend_from_slice(&256u32.to_be_bytes()[1..]);
    b.extend_from_slice(&[0; 256]);
    b.extend_from_slice(&data);
    Fixture { bytes: b, payload: data, ext: "flac" }
}

fn ogg_crc(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &byte in data {
        crc ^= (byte as u32) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04C1_1DB7 } else { crc << 1 };
        }
    }
    crc
}

fn ogg_page(header_type: u8, granule: u64, seq: u32, packet: &[u8]) -> Vec<u8> {
    let mut lacing = vec![255u8; packet.len() / 255];
    lacing.push((packet.len() % 255) as u8);
    let mut p = Vec::new();
    p.extend_from_slice(b"OggS");
    p.push(0);
    p.push(header_type);
    p.extend_from_slice(&granule.to_le_bytes());
    p.extend_from_slice(&0x1234_5678u32.to_le_bytes());
    p.extend_from_slice(&seq.to_le_bytes());
    p.extend_from_slice(&[0; 4]);
    p.push(lacing.len() as u8);
    p.extend_from_slice(&lacing);
    p.extend_from_slice(packet);
    let crc = ogg_crc(&p);
    p[22..26].copy_from_slice(&crc.to_le_bytes());
    p
}

/// Ogg Opus, stereo, 1 s.
pub fn opus() -> Fixture {
    let mut head = Vec::new();
    head.extend_from_slice(b"OpusHead");
    head.push(1);
    head.push(2);
    head.extend_from_slice(&312u16.to_le_bytes());
    head.extend_from_slice(&48000u32.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes());
    head.push(0);
    let vendor = b"lime-fixture";
    let mut tags = Vec::new();
    tags.extend_from_slice(b"OpusTags");
    tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    tags.extend_from_slice(vendor);
    tags.extend_from_slice(&0u32.to_le_bytes());
    let audio = pattern(200, 4);
    let mut b = ogg_page(0x02, 0, 0, &head);
    b.extend(ogg_page(0x00, 0, 1, &tags));
    b.extend(ogg_page(0x04, 48000 + 312, 2, &audio));
    Fixture { bytes: b, payload: audio, ext: "opus" }
}

fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut a = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    a.extend_from_slice(kind);
    a.extend_from_slice(body);
    a
}

fn full_atom(kind: &[u8; 4], version_flags: u32, body: &[u8]) -> Vec<u8> {
    let mut v = version_flags.to_be_bytes().to_vec();
    v.extend_from_slice(body);
    atom(kind, &v)
}

const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

fn be32(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_be_bytes()).collect()
}

/// M4A (`mp4a` sample entry, no esds), 44.1 kHz stereo, 1 s, mdat after
/// moov so a tag write has to fix the `stco` offset.
pub fn m4a() -> Fixture {
    let data = pattern(3000, 5);
    let ftyp = atom(b"ftyp", b"M4A \0\0\0\0M4A mp42isom");
    let build_moov = |chunk_off: u32| -> Vec<u8> {
        let mut mvhd = be32(&[0, 0, 1000, 1000, 0x0001_0000]);
        mvhd.extend_from_slice(&0x0100u16.to_be_bytes());
        mvhd.extend_from_slice(&[0; 10]);
        mvhd.extend(be32(&MATRIX));
        mvhd.extend_from_slice(&[0; 24]);
        mvhd.extend(be32(&[2]));
        let mvhd = full_atom(b"mvhd", 0, &mvhd);

        let mut tkhd = be32(&[0, 0, 1, 0, 1000, 0, 0]);
        tkhd.extend_from_slice(&[0, 0, 0, 0, 0x01, 0x00, 0, 0]); // layer, group, volume, reserved
        tkhd.extend(be32(&MATRIX));
        tkhd.extend(be32(&[0, 0]));
        let tkhd = full_atom(b"tkhd", 7, &tkhd);

        let mut mdhd = be32(&[0, 0, 44100, 44100]);
        mdhd.extend_from_slice(&[0x55, 0xC4, 0, 0]);
        let mdhd = full_atom(b"mdhd", 0, &mdhd);
        let mut hdlr = be32(&[0]);
        hdlr.extend_from_slice(b"soun");
        hdlr.extend_from_slice(&[0; 12]);
        hdlr.extend_from_slice(b"SoundHandler\0");
        let hdlr = full_atom(b"hdlr", 0, &hdlr);

        let smhd = full_atom(b"smhd", 0, &[0; 4]);
        let url = full_atom(b"url ", 1, &[]);
        let mut dref = be32(&[1]);
        dref.extend(url);
        let dinf = atom(b"dinf", &full_atom(b"dref", 0, &dref));

        let mut mp4a = vec![0u8; 6];
        mp4a.extend_from_slice(&1u16.to_be_bytes()); // data reference index
        mp4a.extend_from_slice(&[0; 8]); // version, revision, vendor
        mp4a.extend_from_slice(&2u16.to_be_bytes()); // channels
        mp4a.extend_from_slice(&16u16.to_be_bytes()); // sample size
        mp4a.extend_from_slice(&[0; 4]); // compression id, packet size
        mp4a.extend_from_slice(&(44100u32 << 16).to_be_bytes());
        let mut stsd = be32(&[1]);
        stsd.extend(atom(b"mp4a", &mp4a));
        let stsd = full_atom(b"stsd", 0, &stsd);
        let stts = full_atom(b"stts", 0, &be32(&[1, 1, 44100]));
        let stsc = full_atom(b"stsc", 0, &be32(&[1, 1, 1, 1]));
        let stsz = full_atom(b"stsz", 0, &be32(&[0, 1, data.len() as u32]));
        let stco = full_atom(b"stco", 0, &be32(&[1, chunk_off]));
        let stbl = atom(b"stbl", &[stsd, stts, stsc, stsz, stco].concat());
        let minf = atom(b"minf", &[smhd, dinf, stbl].concat());
        let mdia = atom(b"mdia", &[mdhd, hdlr, minf].concat());
        let trak = atom(b"trak", &[tkhd, mdia].concat());
        atom(b"moov", &[mvhd, trak].concat())
    };
    let moov_len = build_moov(0).len();
    let moov = build_moov((ftyp.len() + moov_len + 8) as u32);
    let mut b = ftyp;
    b.extend(moov);
    b.extend(atom(b"mdat", &data));
    Fixture { bytes: b, payload: data, ext: "m4a" }
}

/// WavPack: one block header (16-bit stereo 44.1 kHz, 1 s) plus opaque
/// block data.
pub fn wavpack() -> Fixture {
    let data = pattern(2000, 6);
    let flags: u32 = 1 // 2 bytes per sample
        | 0x800 | 0x1000 // initial + final block
        | (9 << 23); // 44100 Hz
    let mut b = Vec::new();
    b.extend_from_slice(b"wvpk");
    b.extend_from_slice(&((24 + data.len()) as u32).to_le_bytes());
    b.extend_from_slice(&0x410u16.to_le_bytes());
    b.extend_from_slice(&[0, 0]);
    b.extend_from_slice(&44100u32.to_le_bytes()); // total samples
    b.extend_from_slice(&0u32.to_le_bytes()); // block index
    b.extend_from_slice(&44100u32.to_le_bytes()); // block samples
    b.extend_from_slice(&flags.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes()); // crc
    b.extend_from_slice(&data);
    Fixture { bytes: b, payload: data, ext: "wv" }
}

/// A tiny valid PNG (1×1, opaque red).
pub fn png() -> Vec<u8> {
    fn crc32(d: &[u8]) -> u32 {
        let mut c = !0u32;
        for &b in d {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
            }
        }
        !c
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        let mut c = kind.to_vec();
        c.extend_from_slice(body);
        out.extend_from_slice(&c);
        out.extend_from_slice(&crc32(&c).to_be_bytes());
    }
    fn adler(d: &[u8]) -> u32 {
        let (mut a, mut b) = (1u32, 0u32);
        for &x in d {
            a = (a + x as u32) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }
    let raw = [0u8, 255, 0, 0]; // filter byte + RGB
    let mut z = vec![0x78, 0x01, 0x01];
    z.extend_from_slice(&(raw.len() as u16).to_le_bytes());
    z.extend_from_slice(&(!(raw.len() as u16)).to_le_bytes());
    z.extend_from_slice(&raw);
    z.extend_from_slice(&adler(&raw).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = be32(&[1, 1]);
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

/// A minimal baseline-JPEG-looking blob (SOI, APP0/JFIF, SOF0, EOI). Enough
/// for type sniffing and lofty's dimension probe; not a decodable image.
pub fn jpeg() -> Vec<u8> {
    let mut j = vec![0xFF, 0xD8];
    j.extend_from_slice(&[0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0]);
    j.extend_from_slice(&[0xFF, 0xC0, 0, 11, 8, 0, 2, 0, 2, 1, 1, 0x11, 0]);
    j.extend_from_slice(&[0xFF, 0xD9]);
    j
}

/// True if `needle` occurs in `hay` as a contiguous run.
pub fn contains(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}
