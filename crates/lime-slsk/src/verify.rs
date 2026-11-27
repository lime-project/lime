//! Checking a downloaded file before it goes anywhere near the library.
//!
//! A peer controls a file's name, its advertised attributes and its bytes,
//! so after a download Lime checks:
//! * the content against the name: the magic bytes must match the claimed
//!   type ([`sniff`] / [`claimed`]), e.g. no MP3 renamed to `.flac`;
//! * the stream the decoder found ([`Measured`], filled by the UI from its
//!   decoders) against the search filter (lossless only, minimum bitrate,
//!   bit depth, sample rate) and against what the peer advertised (length,
//!   size, quality);
//! * integrity: it decodes to the end, FLAC's MD5 matches;
//! * text sidecars are really text ([`check_text`]).
//!
//! [`judge_audio`] turns that into a plain reason for the user plus
//! technical details. Everything here is pure (no I/O except
//! [`sniff_path`]), so the decisions are unit-tested.

use crate::model::FileEntry;
use crate::search::{is_lossless_ext, Filter};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// What the first bytes of a file say it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    Flac,
    /// MPEG audio (Layer III, also I/II) frames, possibly after an ID3v2 tag.
    Mp3,
    /// Raw AAC (ADTS frames).
    Adts,
    /// ISO base media (`ftyp`): M4A/MP4 (AAC or ALAC).
    Mp4,
    OggVorbis,
    OggOpus,
    OggFlac,
    /// An Ogg stream with another codec.
    Ogg,
    Wav,
    Aiff,
    WavPack,
    Ape,
    /// ASF (WMA).
    Asf,
    Tta,
    Dsf,
    Dff,
    Mpc,
    Unknown,
}

impl Container {
    /// Plain name ("an MP3 inside a .flac file").
    pub fn name(self) -> &'static str {
        match self {
            Container::Flac => "FLAC",
            Container::Mp3 => "MP3",
            Container::Adts => "AAC",
            Container::Mp4 => "MP4/M4A",
            Container::OggVorbis => "Ogg Vorbis",
            Container::OggOpus => "Opus",
            Container::OggFlac => "Ogg FLAC",
            Container::Ogg => "Ogg",
            Container::Wav => "WAV",
            Container::Aiff => "AIFF",
            Container::WavPack => "WavPack",
            Container::Ape => "Monkey\u{2019}s Audio",
            Container::Asf => "WMA",
            Container::Tta => "TTA",
            Container::Dsf => "DSF",
            Container::Dff => "DSDIFF",
            Container::Mpc => "Musepack",
            Container::Unknown => "unknown data",
        }
    }
    /// Formats that can never be lossless.
    pub fn always_lossy(self) -> bool {
        matches!(self, Container::Mp3 | Container::Adts | Container::OggVorbis | Container::OggOpus | Container::Mpc)
    }
}

/// Size of an ID3v2 tag at the start of `head` (header + body + footer).
pub fn id3_len(head: &[u8]) -> Option<usize> {
    if head.len() < 10 || &head[..3] != b"ID3" || head[6..10].iter().any(|b| b & 0x80 != 0) {
        return None;
    }
    let body = head[6..10].iter().fold(0usize, |a, b| (a << 7) | *b as usize);
    let footer = if head[5] & 0x10 != 0 { 10 } else { 0 };
    Some(10 + body + footer)
}

fn mpeg_frame(h: &[u8]) -> Option<Container> {
    if h.len() < 4 || h[0] != 0xFF || h[1] & 0xE0 != 0xE0 {
        return None;
    }
    let layer = (h[1] >> 1) & 3;
    if layer == 0 {
        // ADTS: 12-bit sync, layer 0.
        return (h[1] & 0xF0 == 0xF0).then_some(Container::Adts);
    }
    let version = (h[1] >> 3) & 3;
    let bitrate = h[2] >> 4;
    let rate = (h[2] >> 2) & 3;
    (version != 1 && bitrate != 0xF && rate != 3).then_some(Container::Mp3)
}

/// Identify the container from the first bytes (ID3v2 tags are skipped
/// when the tag ends inside `head`).
pub fn sniff(head: &[u8]) -> Container {
    if let Some(n) = id3_len(head) {
        return match head.get(n..) {
            Some(rest) if rest.len() >= 4 => match sniff(rest) {
                Container::Unknown => Container::Mp3,
                c => c,
            },
            // The tag is longer than what we have: ID3v2 means MPEG audio
            // in practice (the caller may look further, see `sniff_path`).
            _ => Container::Mp3,
        };
    }
    let at = |i: usize, m: &[u8]| head.get(i..i + m.len()) == Some(m);
    if at(0, b"fLaC") {
        return Container::Flac;
    }
    if at(0, b"OggS") {
        let nseg = head.get(26).copied().unwrap_or(0) as usize;
        let p = 27 + nseg;
        return if at(p, b"\x01vorbis") {
            Container::OggVorbis
        } else if at(p, b"OpusHead") {
            Container::OggOpus
        } else if at(p, b"\x7FFLAC") {
            Container::OggFlac
        } else {
            Container::Ogg
        };
    }
    if (at(0, b"RIFF") || at(0, b"RF64")) && at(8, b"WAVE") {
        return Container::Wav;
    }
    if at(0, b"FORM") && (at(8, b"AIFF") || at(8, b"AIFC")) {
        return Container::Aiff;
    }
    if at(0, b"wvpk") {
        return Container::WavPack;
    }
    if at(0, b"MAC ") {
        return Container::Ape;
    }
    if at(4, b"ftyp") {
        return Container::Mp4;
    }
    if at(0, &[0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11]) {
        return Container::Asf;
    }
    if at(0, b"TTA1") {
        return Container::Tta;
    }
    if at(0, b"DSD ") {
        return Container::Dsf;
    }
    if at(0, b"FRM8") {
        return Container::Dff;
    }
    if at(0, b"MPCK") || at(0, b"MP+") {
        return Container::Mpc;
    }
    mpeg_frame(head).unwrap_or(Container::Unknown)
}

/// [`sniff`] on a file: reads the start (and past a long ID3v2 tag).
pub fn sniff_path(p: &Path) -> std::io::Result<Container> {
    let mut f = std::fs::File::open(p)?;
    let mut head = vec![0u8; 64 * 1024];
    let n = read_up_to(&mut f, &mut head)?;
    head.truncate(n);
    if let Some(len) = id3_len(&head).filter(|l| *l + 4 > head.len()) {
        f.seek(SeekFrom::Start(len as u64))?;
        let mut rest = vec![0u8; 4096];
        let n = read_up_to(&mut f, &mut rest)?;
        rest.truncate(n);
        return Ok(match sniff(&rest) {
            Container::Unknown => Container::Mp3,
            c => c,
        });
    }
    Ok(sniff(&head))
}

fn read_up_to(r: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// Containers a file with extension `ext` may contain (empty: Lime can't
/// check this type by its bytes).
pub fn claimed(ext: &str) -> &'static [Container] {
    use Container::*;
    match ext {
        "flac" => &[Flac, OggFlac],
        "mp3" => &[Mp3],
        "m4a" | "mp4" | "alac" => &[Mp4],
        "aac" => &[Adts, Mp4],
        "ogg" | "oga" => &[OggVorbis, OggOpus, OggFlac, Ogg],
        "opus" => &[OggOpus],
        "wav" => &[Wav],
        "aif" | "aiff" => &[Aiff],
        "wv" => &[WavPack],
        "ape" => &[Ape],
        "wma" => &[Asf],
        "tta" => &[Tta],
        "dsf" => &[Dsf],
        "dff" => &[Dff],
        "mpc" => &[Mpc],
        _ => &[],
    }
}


/// MPEG audio frame header facts (first frame of an MP3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MpegInfo {
    /// "MPEG-1", "MPEG-2", "MPEG-2.5".
    pub version: &'static str,
    /// 1, 2 or 3.
    pub layer: u8,
    /// Bitrate of the first frame.
    pub kbps: u32,
    pub rate: u32,
    /// "stereo", "joint stereo", "dual channel", "mono".
    pub mode: &'static str,
    /// Xing/VBRI header → Some(true), "Info" → Some(false).
    pub vbr: Option<bool>,
}

/// Parse the MPEG frame header at the start of `h` (after any ID3 tag).
pub fn mpeg_info(h: &[u8]) -> Option<MpegInfo> {
    if mpeg_frame(h)? != Container::Mp3 {
        return None;
    }
    let v = (h[1] >> 3) & 3;
    let layer = 4 - ((h[1] >> 1) & 3);
    let bi = (h[2] >> 4) as usize;
    let ri = ((h[2] >> 2) & 3) as usize;
    const V1: [[u32; 15]; 3] = [
        [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
        [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
        [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
    ];
    const V2: [[u32; 15]; 2] = [[0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256], [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160]];
    let kbps = if v == 3 { V1[layer as usize - 1][bi] } else { V2[if layer == 1 { 0 } else { 1 }][bi] };
    let base = [44_100, 48_000, 32_000][ri];
    let rate = match v {
        3 => base,
        2 => base / 2,
        _ => base / 4,
    };
    let mode = ["stereo", "joint stereo", "dual channel", "mono"][(h[3] >> 6) as usize];
    let first = &h[..h.len().min(200)];
    let has = |m: &[u8]| first.windows(m.len()).any(|w| w == m);
    let vbr = if has(b"Xing") || has(b"VBRI") {
        Some(true)
    } else if has(b"Info") {
        Some(false)
    } else {
        None
    };
    Some(MpegInfo { version: match v { 3 => "MPEG-1", 2 => "MPEG-2", _ => "MPEG-2.5" }, layer, kbps, rate, mode, vbr })
}

/// [`sniff_path`] plus the MPEG frame facts when the file is MP3.
pub fn sniff_path_detail(p: &Path) -> std::io::Result<(Container, Option<MpegInfo>)> {
    let c = sniff_path(p)?;
    if c != Container::Mp3 {
        return Ok((c, None));
    }
    let mut f = std::fs::File::open(p)?;
    let mut head = vec![0u8; 16 * 1024];
    let n = read_up_to(&mut f, &mut head)?;
    head.truncate(n);
    let at = id3_len(&head).unwrap_or(0) as u64;
    f.seek(SeekFrom::Start(at))?;
    let mut fr = vec![0u8; 512];
    let n = read_up_to(&mut f, &mut fr)?;
    fr.truncate(n);
    Ok((c, mpeg_info(&fr)))
}

/// The stream as Lime's decoders measured it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Measured {
    /// "FLAC", "MP3", "AAC", "ALAC", "Vorbis", "PCM" …
    pub codec: String,
    pub lossless: Option<bool>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u32>,
    pub channels: Option<u32>,
    /// Length the stream header promises.
    pub expected_secs: Option<f64>,
    /// Audio decoded (`None`: the codec can't be decoded here; properties
    /// come from the tag reader).
    pub decoded_secs: Option<f64>,
    pub decode_errors: u32,
    /// Where the first bad frame was.
    pub first_error_at: Option<f64>,
    /// Reading failed from here on.
    pub broken_at: Option<f64>,
    /// Average bitrate (file size / length).
    pub bitrate_kbps: Option<u32>,
    pub md5_ok: Option<bool>,
    /// MP3 frame header facts.
    pub mpeg: Option<MpegInfo>,
}

impl Measured {
    /// Best known length.
    pub fn secs(&self) -> Option<f64> {
        self.decoded_secs.filter(|s| *s > 0.0).or(self.expected_secs)
    }
    /// "FLAC 16-bit / 44.1 kHz", "320 kbps MP3".
    pub fn describe(&self) -> String {
        let codec = if self.codec.is_empty() { "audio".to_string() } else { self.codec.clone() };
        if self.lossless == Some(true) {
            match (self.bit_depth, self.sample_rate) {
                (Some(b), Some(r)) => format!("{codec} {b}-bit / {}", fmt_khz(r)),
                (None, Some(r)) => format!("{codec} {}", fmt_khz(r)),
                _ => codec,
            }
        } else {
            match self.bitrate_kbps {
                Some(b) => format!("{b} kbps {codec}"),
                None => codec,
            }
        }
    }
    /// Full description of a stream's format: "MP3 (MPEG-1 Layer III,
    /// 320 kbps CBR, 44.1 kHz, joint stereo)".
    pub fn content(&self, sniffed: Container) -> String {
        let name = if self.codec.is_empty() { sniffed.name().to_string() } else { self.codec.clone() };
        let mut parts = Vec::new();
        if let Some(m) = &self.mpeg {
            parts.push(format!("{} Layer {}", m.version, ["I", "II", "III"][(m.layer as usize).clamp(1, 3) - 1]));
            match m.vbr {
                Some(true) => parts.push(format!("{} kbps VBR", self.bitrate_kbps.unwrap_or(m.kbps))),
                _ => parts.push(format!("{} kbps CBR", m.kbps)),
            }
            parts.push(fmt_khz(m.rate));
            parts.push(m.mode.to_string());
        } else {
            if let Some(b) = self.bit_depth.filter(|_| self.lossless == Some(true)) {
                parts.push(format!("{b}-bit"));
            } else if let Some(b) = self.bitrate_kbps {
                parts.push(format!("{b} kbps"));
            }
            if let Some(r) = self.sample_rate {
                parts.push(fmt_khz(r));
            }
            match self.channels {
                Some(1) => parts.push("mono".into()),
                Some(2) => parts.push("stereo".into()),
                Some(c) => parts.push(format!("{c} channels")),
                None => {}
            }
        }
        if parts.is_empty() {
            name
        } else {
            format!("{name} ({})", parts.join(", "))
        }
    }
}

/// Why a file was turned away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// The bytes are not what the name says.
    Disguised,
    /// Fine file, but not what the search filter asked for.
    Filter,
    /// Doesn't decode to the end / checksum mismatch / unreadable.
    Damaged,
    /// Not what the peer advertised (length, size, quality).
    Mismatch,
    /// A sidecar that isn't plain text.
    NotText,
    /// A folder picture that isn't a picture, or one Lime won't decode
    /// (never kept: only re-encoded pictures reach the album).
    NotImage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    pub problem: Problem,
    /// Concrete facts, follows "<file name>: ": "rejected. The content is
    /// MP3 (MPEG-1 Layer III, 320 kbps CBR, 44.1 kHz, joint stereo) with a
    /// .flac name. Your filter requires lossless."
    pub reason: String,
    /// A few words for summaries: "MP3 content, not lossless".
    pub short: String,
    /// Raw data for "Details" (sizes in bytes, decoder errors, …).
    pub details: String,
}

/// 72.4 → "1:12".
pub fn fmt_secs(s: f64) -> String {
    let s = s.max(0.0).round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn fmt_khz(r: u32) -> String {
    if r % 1000 == 0 {
        format!("{} kHz", r / 1000)
    } else {
        format!("{:.1} kHz", r as f64 / 1000.0)
    }
}

fn fmt_mb(b: u64) -> String {
    if b >= 1_000_000 {
        format!("{:.1} MB", b as f64 / 1e6)
    } else {
        format!("{:.0} KB", (b as f64 / 1e3).max(1.0))
    }
}

/// Length differences up to this are fine (encoder padding, rounding).
fn length_slack(listed: f64) -> f64 {
    (listed * 0.02).max(4.0)
}

/// Judge a downloaded audio file. `measured` is the decoder's view (`Err`
/// = it couldn't be opened at all). Ok carries a one-line summary.
pub fn judge_audio(adv: &FileEntry, actual_size: u64, sniffed: Container, measured: Result<&Measured, &str>, filter: &Filter) -> Result<String, Rejection> {
    let ext = adv.ext();
    let mut details = vec![format!("File: {}", adv.path)];
    let mut listed = vec![format!("{} bytes", adv.size)];
    for (code, v) in &adv.attrs {
        listed.push(match *code {
            crate::model::attr::BITRATE => format!("bitrate {v}"),
            crate::model::attr::DURATION => format!("duration {v} s"),
            crate::model::attr::VBR => format!("vbr {v}"),
            crate::model::attr::SAMPLE_RATE => format!("sample rate {v}"),
            crate::model::attr::BIT_DEPTH => format!("bit depth {v}"),
            c => format!("attr {c} = {v}"),
        });
    }
    details.push(format!("Peer listing: {}", listed.join(", ")));
    details.push(format!("Received: {actual_size} bytes"));
    details.push(format!("Magic bytes: {:?}", sniffed));
    let reject = |problem, reason: String, short: String, details: &[String]| Rejection { problem, reason, short, details: details.join("\n") };
    // The rule a file broke goes to Details; the message states the facts.
    let why = |details: &mut Vec<String>, w: String| details.insert(0, format!("Why: {w}"));

    let m_ok = measured.ok();
    let content = m_ok.map(|m| m.content(sniffed)).unwrap_or_else(|| sniffed.name().to_string());

    // 1. The bytes against the name.
    let allowed = claimed(&ext);
    if !allowed.is_empty() && !allowed.contains(&sniffed) {
        if sniffed == Container::Unknown {
            why(&mut details, format!("The name ends in .{ext} but the bytes are no known audio format."));
            return Err(reject(Problem::Disguised, "rejected. The content isn\u{2019}t any audio format Lime recognises.".into(), "not audio".into(), &details));
        }
        let reason = format!("rejected. The content is {content}.");
        let short = if is_lossless_ext(&ext) && sniffed.always_lossy() {
            why(&mut details, format!("The name ends in .{ext} (lossless) but the content is {}, a lossy format{}.", sniffed.name(), if filter.lossless_only { "; your filter requires lossless" } else { "" }));
            format!("{} content, not lossless", sniffed.name())
        } else {
            why(&mut details, format!("The name ends in .{ext} but the content is {}.", sniffed.name()));
            format!("{} content, not .{ext}", sniffed.name())
        };
        return Err(reject(Problem::Disguised, reason, short, &details));
    }

    // 2. Readable at all.
    let m = match measured {
        Ok(m) => m,
        Err(e) => {
            details.push(format!("Decoder: {e}"));
            return Err(reject(Problem::Damaged, format!("rejected. The {} stream can\u{2019}t be decoded at all.", sniffed.name()), "can\u{2019}t be decoded".into(), &details));
        }
    };
    details.push(format!(
        "Decoder: codec {}, lossless {:?}, {:?} Hz, {:?} bit, {:?} ch, header length {:?} s, decoded {:?} s, {} bad packets (first at {:?} s), stopped at {:?} s, average {:?} kbps",
        m.codec, m.lossless, m.sample_rate, m.bit_depth, m.channels, m.expected_secs, m.decoded_secs, m.decode_errors, m.first_error_at, m.broken_at, m.bitrate_kbps
    ));
    if let Some(mp) = &m.mpeg {
        details.push(format!("MPEG frame header: {mp:?}"));
    }
    details.push(format!(
        "FLAC MD5: {}",
        match m.md5_ok {
            Some(true) => "matches STREAMINFO",
            Some(false) => "does NOT match STREAMINFO",
            None => "not checked",
        }
    ));
    let what = m.describe();

    // A lossy codec inside a lossless name (an MP4 claiming ALAC, say).
    if is_lossless_ext(&ext) && m.lossless == Some(false) {
        why(&mut details, format!("The name ends in .{ext} (lossless) but the stream is {}, a lossy codec{}.", m.codec, if filter.lossless_only { "; your filter requires lossless" } else { "" }));
        return Err(reject(Problem::Disguised, format!("rejected. The content is {content}."), format!("{} content, not lossless", m.codec), &details));
    }

    // 3. Integrity.
    let total = m.expected_secs.or(adv.duration().map(f64::from));
    let of_total = |t: f64| match total {
        Some(e) => format!("{} of {}", fmt_secs(t), fmt_secs(e)),
        None => fmt_secs(t),
    };
    if let (Some(d), Some(e)) = (m.decoded_secs, m.expected_secs) {
        if d + 1.0 < e && m.broken_at.is_none() {
            return Err(reject(
                Problem::Damaged,
                format!("rejected. {what}, but it ends at {} of {} (the stream is truncated: {} missing).", fmt_secs(d), fmt_secs(e), fmt_secs(e - d)),
                format!("truncated at {}", fmt_secs(d)),
                &details,
            ));
        }
    }
    if let Some(at) = m.broken_at {
        return Err(reject(Problem::Damaged, format!("rejected. {what}, but decoding fails at {} (the rest of the stream is unreadable).", of_total(at)), format!("unreadable from {}", fmt_secs(at)), &details));
    }
    if m.decoded_secs == Some(0.0) {
        return Err(reject(Problem::Damaged, format!("rejected. {what}, but it contains no decodable audio."), "no decodable audio".into(), &details));
    }
    if m.md5_ok == Some(false) {
        let mut reason = "FLAC checksum mismatch. The audio doesn\u{2019}t match its built-in MD5, so the file is corrupted".to_string();
        match (m.decode_errors, m.first_error_at) {
            (0, _) => {}
            (_, Some(t)) => reason.push_str(&format!(" (decoding found bad frames around {})", fmt_secs(t))),
            (n, None) => reason.push_str(&format!(" (decoding found {n} bad frames)")),
        }
        reason.push('.');
        return Err(reject(Problem::Damaged, reason, "FLAC MD5 mismatch".into(), &details));
    }
    if m.decode_errors > 5 {
        let at = m.first_error_at.map(|t| format!(", the first around {}", fmt_secs(t))).unwrap_or_default();
        return Err(reject(Problem::Damaged, format!("rejected. {what}, but {} frames are corrupt{at}.", m.decode_errors), format!("{} corrupt frames", m.decode_errors), &details));
    }

    // 4. The search filter.
    if !filter.extensions.is_empty() && !filter.extensions.contains(&ext) {
        let want = filter.extensions.iter().map(|e| format!(".{e}")).collect::<Vec<_>>().join(" / ");
        why(&mut details, format!("Your filter allows only {want}."));
        return Err(reject(Problem::Filter, format!("rejected. {what} (.{ext})."), format!(".{ext}, filter allows {want}"), &details));
    }
    if filter.lossless_only && m.lossless == Some(false) {
        why(&mut details, "Your filter requires lossless.".into());
        return Err(reject(Problem::Filter, format!("rejected. {what}."), format!("{what}, not lossless"), &details));
    }
    if let (Some(min), Some(br), Some(false)) = (filter.min_bitrate, m.bitrate_kbps, m.lossless) {
        // VBR averages sit a little under the nominal rate.
        if (br as f64) * 1.1 < min as f64 {
            why(&mut details, format!("Your filter\u{2019}s minimum is {min} kbps (measured average {br} kbps)."));
            return Err(reject(Problem::Filter, format!("rejected. {what}."), format!("{br} kbps, minimum {min}"), &details));
        }
    }
    if let (Some(min), Some(b), Some(true)) = (filter.min_bit_depth, m.bit_depth, m.lossless) {
        if b < min {
            why(&mut details, format!("Your filter\u{2019}s minimum is {min}-bit."));
            return Err(reject(Problem::Filter, format!("rejected. {what}."), format!("{b}-bit, minimum {min}-bit"), &details));
        }
    }
    if let (Some(min), Some(r)) = (filter.min_sample_rate, m.sample_rate) {
        if r < min {
            why(&mut details, format!("Your filter\u{2019}s minimum is {}.", fmt_khz(min)));
            return Err(reject(Problem::Filter, format!("rejected. {what}."), format!("{}, minimum {}", fmt_khz(r), fmt_khz(min)), &details));
        }
    }

    // 5. What the peer advertised.
    if adv.size > 0 && actual_size != adv.size {
        why(&mut details, format!("The peer listed {} ({} bytes).", fmt_mb(adv.size), adv.size));
        return Err(reject(Problem::Mismatch, format!("rejected. {what}, {} ({actual_size} bytes received).", fmt_mb(actual_size)), "size differs from the listing".into(), &details));
    }
    if let (Some(listed), Some(s)) = (adv.duration(), m.secs()) {
        let l = listed as f64;
        if (s - l).abs() > length_slack(l) {
            why(&mut details, format!("The peer listed it as {} long.", fmt_secs(l)));
            return Err(reject(Problem::Mismatch, format!("rejected. {what}, {} long.", fmt_secs(s)), format!("{} long, listed {}", fmt_secs(s), fmt_secs(l)), &details));
        }
    }
    if let (Some(listed), Some(b), Some(true)) = (adv.bit_depth(), m.bit_depth, m.lossless) {
        if b < listed {
            why(&mut details, format!("The peer listed it as {listed}-bit."));
            return Err(reject(Problem::Mismatch, format!("rejected. {what}."), format!("{b}-bit, listed {listed}-bit"), &details));
        }
    }
    if let (Some(listed), Some(r)) = (adv.sample_rate(), m.sample_rate) {
        if r < listed {
            why(&mut details, format!("The peer listed it as {}.", fmt_khz(listed)));
            return Err(reject(Problem::Mismatch, format!("rejected. {what}."), format!("{}, listed {}", fmt_khz(r), fmt_khz(listed)), &details));
        }
    }
    let mut ok = vec![what];
    if let Some(s) = m.secs() {
        ok.push(fmt_secs(s));
    }
    if m.md5_ok == Some(true) {
        ok.push("MD5 OK".into());
    }
    Ok(ok.join(" \u{b7} "))
}

/// Picture formats a folder download keeps (after re-encoding).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageType {
    Jpeg,
    Png,
    Webp,
    Gif,
    Bmp,
}

impl ImageType {
    pub fn name(self) -> &'static str {
        match self {
            ImageType::Jpeg => "JPEG",
            ImageType::Png => "PNG",
            ImageType::Webp => "WebP",
            ImageType::Gif => "GIF",
            ImageType::Bmp => "BMP",
        }
    }
    /// The type a picture extension claims.
    pub fn from_ext(ext: &str) -> Option<ImageType> {
        match ext.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" => Some(ImageType::Jpeg),
            "png" => Some(ImageType::Png),
            "webp" => Some(ImageType::Webp),
            "gif" => Some(ImageType::Gif),
            "bmp" => Some(ImageType::Bmp),
            _ => None,
        }
    }
}

/// The picture type of the first bytes (JPEG, PNG, WebP, GIF, BMP with a
/// known header), else `None`.
pub fn sniff_image(head: &[u8]) -> Option<ImageType> {
    let at = |i: usize, m: &[u8]| head.get(i..i + m.len()) == Some(m);
    if at(0, &[0xFF, 0xD8, 0xFF]) {
        Some(ImageType::Jpeg)
    } else if at(0, &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some(ImageType::Png)
    } else if at(0, b"RIFF") && at(8, b"WEBP") {
        Some(ImageType::Webp)
    } else if at(0, b"GIF87a") || at(0, b"GIF89a") {
        Some(ImageType::Gif)
    } else if at(0, b"BM") && head.len() >= 26 && matches!(u32::from_le_bytes([head[14], head[15], head[16], head[17]]), 12 | 40 | 52 | 56 | 64 | 108 | 124) {
        Some(ImageType::Bmp)
    } else {
        None
    }
}

/// What bytes that are not an accepted picture are, in words ("a Windows
/// program (MZ header)", "a ZIP archive", "FLAC audio", …).
pub fn describe_content(head: &[u8]) -> String {
    let at = |i: usize, m: &[u8]| head.get(i..i + m.len()) == Some(m);
    let s = if head.is_empty() {
        "no data"
    } else if at(0, b"MZ") {
        "a Windows program (MZ header)"
    } else if at(0, b"\x7FELF") {
        "a Linux program (ELF)"
    } else if at(0, &[0xCF, 0xFA, 0xED, 0xFE]) || at(0, &[0xCE, 0xFA, 0xED, 0xFE]) || at(0, &[0xCA, 0xFE, 0xBA, 0xBE]) {
        "a macOS program (Mach-O)"
    } else if at(0, b"PK\x03\x04") || at(0, b"PK\x05\x06") {
        "a ZIP archive"
    } else if at(0, b"Rar!\x1A\x07") {
        "a RAR archive"
    } else if at(0, &[b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C]) {
        "a 7-Zip archive"
    } else if at(0, &[0x1F, 0x8B]) {
        "gzip-compressed data"
    } else if at(0, b"%PDF") {
        "a PDF document"
    } else if at(0, &[0xD0, 0xCF, 0x11, 0xE0]) {
        "an Office document (OLE)"
    } else if at(0, b"II*\0") || at(0, b"MM\0*") {
        "a TIFF picture (not a format Lime keeps)"
    } else if at(4, b"ftypheic") || at(4, b"ftypheix") || at(4, b"ftypmif1") {
        "a HEIC picture (not a format Lime keeps)"
    } else if at(4, b"ftypavif") {
        "an AVIF picture (not a format Lime keeps)"
    } else if at(0, &[0, 0, 1, 0]) {
        "a Windows icon (not a format Lime keeps)"
    } else if at(0, b"#!") {
        "a script (#!)"
    } else {
        let t = String::from_utf8_lossy(&head[..head.len().min(256)]).trim_start_matches('\u{feff}').trim_start().to_ascii_lowercase();
        if t.starts_with("<svg") || (t.starts_with("<?xml") && t.contains("<svg")) {
            "an SVG drawing (text, may hold scripts)"
        } else if t.starts_with("<!doctype html") || t.starts_with("<html") || t.starts_with("<script") {
            "an HTML page"
        } else if t.starts_with('<') {
            "XML/HTML text"
        } else {
            match sniff(head) {
                Container::Unknown => {
                    if check_text(head, u64::MAX).is_ok() {
                        "plain text"
                    } else {
                        "unrecognised binary data"
                    }
                }
                c => return format!("{} audio", c.name()),
            }
        }
    };
    s.to_string()
}

fn hex16(b: &[u8]) -> String {
    b.iter().take(16).map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

/// Facts for "Details" of a folder picture.
fn image_details(adv: &FileEntry, size: u64, head: &[u8], extra: &str) -> String {
    let mut d = format!("File: {}\nListed size: {} bytes\nDownloaded size: {size} bytes\nFirst bytes: {}\nContent: {}", adv.path, adv.size, hex16(head), sniff_image(head).map(|t| format!("{} picture", t.name())).unwrap_or_else(|| describe_content(head)));
    if !extra.is_empty() {
        d.push('\n');
        d.push_str(extra);
    }
    d.push_str("\nPictures from a folder are decoded with strict limits and re-encoded from their pixels; only the re-encoded copy is saved, nothing else of the file.");
    d
}

/// Judge a downloaded folder picture before it is decoded: a plain picture
/// name ([`crate::cover::is_safe_folder_image_name`]), not empty, at most
/// `max` bytes, and content that really is a picture (JPEG, PNG, WebP,
/// GIF, BMP). Ok is the real type, which may differ from the name's (a PNG
/// named `.jpg` is still accepted: it is re-encoded and saved under the
/// real type's extension). `head`: the file's first bytes (≥ 32).
pub fn judge_image(adv: &FileEntry, size: u64, head: &[u8], max: u64) -> Result<ImageType, Rejection> {
    let name = crate::model::base_name(&adv.path);
    let r = |reason: String, short: &str, extra: &str| Rejection { problem: Problem::NotImage, reason, short: short.into(), details: image_details(adv, size, head, extra) };
    if !crate::cover::is_safe_folder_image_name(name) {
        return Err(r("rejected. The name is not a plain picture name.".into(), "unsafe name", ""));
    }
    if size == 0 {
        return Err(r("rejected. The file is empty (0 bytes).".into(), "empty file", ""));
    }
    if size > max {
        return Err(r(format!("rejected. Too large for a picture ({}; the limit is {}).", fmt_mb(size), fmt_mb(max)), "too large for a picture", ""));
    }
    let claimed = name.rsplit_once('.').and_then(|(_, e)| ImageType::from_ext(e));
    match sniff_image(head) {
        Some(t) => Ok(t),
        None => {
            let what = describe_content(head);
            let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
            let short = format!("{}, not a picture", what.trim_start_matches("a ").trim_start_matches("an ").split(" (").next().unwrap_or(&what));
            let named = claimed.map(|c| format!(" with a .{ext} name ({} expected)", c.name())).unwrap_or_default();
            Err(r(format!("rejected. The content is {what}{named}, not a picture."), &short, ""))
        }
    }
}

/// A picture that sniffed fine but failed to decode within the limits
/// (decompression bomb, damaged data, animation…). `err`: the decoder's
/// words.
pub fn image_decode_rejection(adv: &FileEntry, size: u64, head: &[u8], t: ImageType, err: &str) -> Rejection {
    let e = err.trim_start_matches("cannot decode image: ");
    let big = e.contains("too large") || e.contains("memory") || e.contains("limit") || e.contains("Limit");
    let (reason, short) = if big {
        (format!("rejected. The {} is too large to decode safely: {e}.", t.name()), format!("{} too large to decode", t.name()))
    } else if e.contains("too long") {
        (format!("rejected. Decoding the {} took too long.", t.name()), format!("{} too slow to decode", t.name()))
    } else if e.contains("animated") {
        (format!("rejected. The {} is an animation ({e}).", t.name()), format!("animated {}", t.name()))
    } else {
        (format!("rejected. The {} does not decode: {e}.", t.name()), format!("damaged {}", t.name()))
    };
    Rejection { problem: Problem::NotImage, reason, short, details: image_details(adv, size, head, &format!("Decoder: {err}")) }
}

/// A text sidecar (`.cue`, `.log`, `.txt`, `.nfo`, `.sfv`, `.md5`,
/// `.m3u`): small and really text (UTF-8, a legacy code page, or UTF-16
/// with a BOM, as EAC writes its logs). Err is (reason after "<name>: ",
/// short).
pub fn check_text(bytes: &[u8], max: u64) -> Result<(), (String, String)> {
    let size = fmt_mb(bytes.len() as u64);
    if bytes.len() as u64 > max {
        return Err((format!("skipped. Too large for a text file ({size}; the limit is {}).", fmt_mb(max)), "too large for text".into()));
    }
    let kind = if bytes.starts_with(b"MZ") {
        Some("A Windows program (MZ header)")
    } else if bytes.starts_with(b"PK\x03\x04") {
        Some("A ZIP archive")
    } else if bytes.starts_with(b"\x7FELF") {
        Some("A Linux program (ELF)")
    } else if bytes.starts_with(b"%PDF") {
        Some("A PDF document")
    } else {
        None
    };
    if let Some(k) = kind {
        return Err((format!("skipped. {k}, not text ({size})."), format!("{}, not text", k.trim_start_matches("A ").trim_start_matches("a "))));
    }
    let units: Vec<u32> = if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let le = bytes[0] == 0xFF;
        bytes[2..].chunks(2).map(|c| if c.len() < 2 { 0 } else if le { u16::from_le_bytes([c[0], c[1]]) as u32 } else { u16::from_be_bytes([c[0], c[1]]) as u32 }).collect()
    } else {
        let b = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        b.iter().map(|x| *x as u32).collect()
    };
    let controls = units.iter().filter(|&&u| u < 0x20 && !matches!(u, 0x09 | 0x0A | 0x0C | 0x0D | 0x1A)).count();
    if units.contains(&0) || controls * 100 > units.len().max(1) {
        return Err((format!("skipped. Binary data, not text ({size})."), "binary data, not text".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::attr;

    fn adv(name: &str, size: u64, attrs: &[(u32, u32)]) -> FileEntry {
        FileEntry { path: format!("Music\\Album\\{name}"), size, extension: String::new(), attrs: attrs.to_vec() }
    }

    fn flac_m(secs: f64) -> Measured {
        Measured { codec: "FLAC".into(), lossless: Some(true), sample_rate: Some(44_100), bit_depth: Some(16), channels: Some(2), expected_secs: Some(secs), decoded_secs: Some(secs), bitrate_kbps: Some(900), md5_ok: Some(true), ..Default::default() }
    }

    fn mp3_m(secs: f64, kbps: u32) -> Measured {
        Measured { codec: "MP3".into(), lossless: Some(false), sample_rate: Some(44_100), channels: Some(2), decoded_secs: Some(secs), bitrate_kbps: Some(kbps), ..Default::default() }
    }

    /// Folder pictures: the content decides, factual reasons for the rest.
    #[test]
    fn folder_pictures_by_content() {
        let img = |name: &str, size: u64| adv(name, size, &[]);
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x10\0\0\0\x10\x08\x02\0\0\0";
        let jpg = b"\xFF\xD8\xFF\xE0\0\x10JFIF\0\x01\x01\0\0\x01\0\x01\0\0\xFF\xDB\0C\0\x08\x06\x06";
        assert_eq!(judge_image(&img("front.jpg", 30), 30, jpg, 1 << 20), Ok(ImageType::Jpeg));
        // A PNG named .jpg is accepted as what it is.
        assert_eq!(judge_image(&img("art.jpg", 30), 30, png, 1 << 20), Ok(ImageType::Png));
        assert_eq!(sniff_image(b"GIF89a\x01\0\x01\0"), Some(ImageType::Gif));
        let mut bmp = b"BM".to_vec();
        bmp.extend_from_slice(&[0; 12]);
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&[0; 12]);
        assert_eq!(sniff_image(&bmp), Some(ImageType::Bmp));
        let r = judge_image(&img("cover.jpg", 30), 30, b"MZ\x90\0\x03\0\0\0\x04\0\0\0\xFF\xFF\0\0", 1 << 20).unwrap_err();
        assert_eq!(r.problem, Problem::NotImage);
        assert_eq!(r.reason, "rejected. The content is a Windows program (MZ header) with a .jpg name (JPEG expected), not a picture.");
        assert_eq!(r.short, "Windows program, not a picture");
        assert!(r.details.contains("First bytes: 4D 5A 90 00") && r.details.contains("Listed size: 30 bytes"), "{}", r.details);
        let r = judge_image(&img("art.jpg", 30), 30, b"PK\x03\x04\x14\0\0\0\x08\0", 1 << 20).unwrap_err();
        assert!(r.reason.starts_with("rejected. The content is a ZIP archive with a .jpg name"), "{}", r.reason);
        assert_eq!(r.short, "ZIP archive, not a picture");
        let r = judge_image(&img("x.png", 30), 30, b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>", 1 << 20).unwrap_err();
        assert!(r.reason.contains("an SVG drawing"), "{}", r.reason);
        assert!(judge_image(&img("x.png", 30), 30, b"fLaC\0\0\0\x22", 1 << 20).unwrap_err().reason.contains("FLAC audio"));
        assert_eq!(judge_image(&img("x.png", 0), 0, b"", 1 << 20).unwrap_err().short, "empty file");
        assert_eq!(judge_image(&img("x.png", 9), (1 << 20) + 1, png, 1 << 20).unwrap_err().short, "too large for a picture");
        for bad in ["cover.jpg.exe", "cover.exe.jpg", "con.png", "a\u{202E}gpj.exe", ".hidden.jpg", "x.tiff"] {
            assert_eq!(judge_image(&img(bad, 30), 30, jpg, 1 << 20).unwrap_err().short, "unsafe name", "{bad}");
        }
        let r = image_decode_rejection(&img("bomb.png", 30), 30, png, ImageType::Png, "cannot decode image: image too large (100000\u{d7}100000)");
        assert_eq!(r.reason, "rejected. The PNG is too large to decode safely: image too large (100000\u{d7}100000).");
        assert_eq!((r.problem, r.short.as_str()), (Problem::NotImage, "PNG too large to decode"));
        assert!(r.details.contains("Decoder: cannot decode image"));
    }

    #[test]
    fn sniffs_magic_bytes() {
        assert_eq!(sniff(b"fLaC\0\0\0\x22"), Container::Flac);
        assert_eq!(sniff(&[0xFF, 0xFB, 0x90, 0x00]), Container::Mp3);
        assert_eq!(sniff(&[0xFF, 0xF1, 0x50, 0x80]), Container::Adts);
        // ID3v2 (10 + 5 bytes) then a frame; or then FLAC.
        let mut id3 = b"ID3\x04\x00\x00\x00\x00\x00\x05xxxxx".to_vec();
        let mut with_flac = id3.clone();
        id3.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        assert_eq!(sniff(&id3), Container::Mp3);
        with_flac.extend_from_slice(b"fLaC");
        assert_eq!(sniff(&with_flac), Container::Flac);
        assert_eq!(sniff(b"RIFF\0\0\0\0WAVEfmt "), Container::Wav);
        assert_eq!(sniff(b"FORM\0\0\0\0AIFFCOMM"), Container::Aiff);
        assert_eq!(sniff(b"\0\0\0\x20ftypM4A "), Container::Mp4);
        assert_eq!(sniff(b"wvpk...."), Container::WavPack);
        assert_eq!(sniff(b"MAC \x96\x0f"), Container::Ape);
        let ogg = |id: &[u8]| {
            let mut v = b"OggS\0\x02".to_vec();
            v.extend_from_slice(&[0; 20]);
            v.push(1); // one segment
            v.push(id.len() as u8);
            v.extend_from_slice(id);
            v
        };
        assert_eq!(sniff(&ogg(b"\x01vorbis")), Container::OggVorbis);
        assert_eq!(sniff(&ogg(b"OpusHead")), Container::OggOpus);
        assert_eq!(sniff(&ogg(b"\x7FFLAC\x01")), Container::OggFlac);
        assert_eq!(sniff(b"MZ\x90\0\x03"), Container::Unknown);
        assert_eq!(sniff(b""), Container::Unknown);
        // A reserved bitrate index is not MPEG audio.
        assert_eq!(sniff(&[0xFF, 0xFB, 0xF0, 0x00]), Container::Unknown);
        assert!(claimed("flac").contains(&Container::Flac) && claimed("xyz").is_empty());
        // MPEG-1 Layer III, 320 kbps (index 14), 44.1 kHz, joint stereo.
        let mi = mpeg_info(&[0xFF, 0xFB, 0xE0, 0x40]).unwrap();
        assert_eq!((mi.version, mi.layer, mi.kbps, mi.rate, mi.mode), ("MPEG-1", 3, 320, 44_100, "joint stereo"));
    }

    #[test]
    fn mp3_renamed_flac_is_not_lossless() {
        let f = adv("02 - Song.flac", 9_000_000, &[]);
        let mut m = mp3_m(200.0, 320);
        m.mpeg = mpeg_info(&[0xFF, 0xFB, 0xE0, 0x40]);
        let lossless = Filter { lossless_only: true, ..Default::default() };
        let r = judge_audio(&f, 9_000_000, Container::Mp3, Ok(&m), &lossless).unwrap_err();
        assert_eq!(r.problem, Problem::Disguised);
        assert_eq!(r.reason, "rejected. The content is MP3 (MPEG-1 Layer III, 320 kbps CBR, 44.1 kHz, joint stereo).");
        assert_eq!(r.short, "MP3 content, not lossless");
        assert!(r.details.contains("Magic bytes: Mp3") && r.details.contains("your filter requires lossless"), "{}", r.details);
        let r = judge_audio(&f, 9_000_000, Container::Mp3, Ok(&mp3_m(200.0, 320)), &Filter::default()).unwrap_err();
        assert_eq!(r.reason, "rejected. The content is MP3 (320 kbps, 44.1 kHz, stereo).");
        // Renamed between two lossy types: still not what it says.
        let r = judge_audio(&adv("x.m4a", 5, &[]), 5, Container::Mp3, Ok(&mp3_m(10.0, 128)), &Filter::default()).unwrap_err();
        assert_eq!(r.reason, "rejected. The content is MP3 (128 kbps, 44.1 kHz, stereo).");
        // Garbage.
        let r = judge_audio(&adv("x.flac", 5, &[]), 5, Container::Unknown, Err("nope"), &Filter::default()).unwrap_err();
        assert_eq!(r.problem, Problem::Disguised);
        // An MP4 named .alac that holds AAC.
        let aac = Measured { codec: "AAC".into(), lossless: Some(false), decoded_secs: Some(10.0), bitrate_kbps: Some(256), ..Default::default() };
        let r = judge_audio(&adv("x.alac", 5, &[]), 5, Container::Mp4, Ok(&aac), &Filter::default()).unwrap_err();
        assert_eq!((r.problem, r.short.as_str()), (Problem::Disguised, "AAC content, not lossless"));
    }

    #[test]
    fn damaged_files() {
        let f = adv("05 - Track.flac", 30_000_000, &[(attr::DURATION, 225)]);
        let mut m = flac_m(225.0);
        m.decoded_secs = Some(72.3);
        m.md5_ok = None;
        let r = judge_audio(&f, 30_000_000, Container::Flac, Ok(&m), &Filter::default()).unwrap_err();
        assert_eq!(r.problem, Problem::Damaged);
        assert_eq!(r.reason, "rejected. FLAC 16-bit / 44.1 kHz, but it ends at 1:12 of 3:45 (the stream is truncated: 2:33 missing).");
        let mut m = flac_m(225.0);
        m.md5_ok = Some(false);
        m.decode_errors = 2;
        m.first_error_at = Some(134.0);
        let r = judge_audio(&f, 30_000_000, Container::Flac, Ok(&m), &Filter::default()).unwrap_err();
        assert_eq!(r.reason, "FLAC checksum mismatch. The audio doesn\u{2019}t match its built-in MD5, so the file is corrupted (decoding found bad frames around 2:14).");
        assert!(r.details.contains("does NOT match"));
        let mut m = flac_m(225.0);
        m.broken_at = Some(95.0);
        assert_eq!(judge_audio(&f, 30_000_000, Container::Flac, Ok(&m), &Filter::default()).unwrap_err().reason, "rejected. FLAC 16-bit / 44.1 kHz, but decoding fails at 1:35 of 3:45 (the rest of the stream is unreadable).");
        let r = judge_audio(&f, 30_000_000, Container::Flac, Err("bad header"), &Filter::default()).unwrap_err();
        assert_eq!(r.reason, "rejected. The FLAC stream can\u{2019}t be decoded at all.");
        assert!(r.details.contains("bad header"));
    }

    #[test]
    fn filter_checks_the_real_stream() {
        let lossless = Filter { lossless_only: true, ..Default::default() };
        let f = adv("03 - Track.mp3", 8_000_000, &[(attr::BITRATE, 320), (attr::DURATION, 200)]);
        let r = judge_audio(&f, 8_000_000, Container::Mp3, Ok(&mp3_m(200.0, 320)), &lossless).unwrap_err();
        assert_eq!((r.problem, r.reason.as_str()), (Problem::Filter, "rejected. 320 kbps MP3."));
        // A "320" that is really 192.
        let min = Filter { min_bitrate: Some(256), ..Default::default() };
        let r = judge_audio(&f, 8_000_000, Container::Mp3, Ok(&mp3_m(200.0, 192)), &min).unwrap_err();
        assert_eq!(r.reason, "rejected. 192 kbps MP3.");
        assert!(r.details.starts_with("Why: Your filter\u{2019}s minimum is 256 kbps"), "{}", r.details);
        // VBR slightly under the minimum is fine.
        assert!(judge_audio(&f, 8_000_000, Container::Mp3, Ok(&mp3_m(200.0, 240)), &min).is_ok());
        let hires = Filter { min_bit_depth: Some(24), min_sample_rate: Some(96_000), ..Default::default() };
        let g = adv("01 - Song.flac", 30_000_000, &[]);
        let r = judge_audio(&g, 30_000_000, Container::Flac, Ok(&flac_m(200.0)), &hires).unwrap_err();
        assert_eq!(r.reason, "rejected. FLAC 16-bit / 44.1 kHz.");
        let exts = Filter { extensions: vec!["flac".into()], ..Default::default() };
        assert_eq!(judge_audio(&f, 8_000_000, Container::Mp3, Ok(&mp3_m(200.0, 320)), &exts).unwrap_err().problem, Problem::Filter);
    }

    #[test]
    fn advertised_mismatch_and_pass() {
        let f = adv("05 - Song.flac", 30_000_000, &[(attr::DURATION, 245), (attr::BIT_DEPTH, 24), (attr::SAMPLE_RATE, 96_000)]);
        let r = judge_audio(&f, 30_000_000, Container::Flac, Ok(&flac_m(192.0)), &Filter::default()).unwrap_err();
        assert_eq!((r.problem, r.reason.as_str()), (Problem::Mismatch, "rejected. FLAC 16-bit / 44.1 kHz, 3:12 long."));
        let r = judge_audio(&f, 30_000_000, Container::Flac, Ok(&flac_m(245.0)), &Filter::default()).unwrap_err();
        assert_eq!(r.reason, "rejected. FLAC 16-bit / 44.1 kHz.");
        assert!(r.details.contains("The peer listed it as 24-bit."));
        let r = judge_audio(&adv("a.flac", 100, &[]), 90, Container::Flac, Ok(&flac_m(10.0)), &Filter::default()).unwrap_err();
        assert_eq!(r.problem, Problem::Mismatch);
        // Within a few seconds: fine.
        let ok = adv("06 - Song.flac", 30_000_000, &[(attr::DURATION, 200), (attr::BIT_DEPTH, 16), (attr::SAMPLE_RATE, 44_100)]);
        let s = judge_audio(&ok, 30_000_000, Container::Flac, Ok(&flac_m(202.5)), &Filter { lossless_only: true, ..Default::default() }).unwrap();
        assert_eq!(s, "FLAC 16-bit / 44.1 kHz \u{b7} 3:23 \u{b7} MD5 OK");
        assert_eq!(fmt_secs(3725.0), "1:02:05");
    }

    #[test]
    fn text_sidecars() {
        assert!(check_text(b"REM GENRE Ambient\r\nFILE \"01.flac\" WAVE\r\n", 1 << 20).is_ok());
        assert!(check_text("Caf\u{e9} \u{2014} notes".as_bytes(), 1 << 20).is_ok());
        assert!(check_text(b"Caf\xe9 latin-1", 1 << 20).is_ok());
        // EAC logs are UTF-16 LE with a BOM (NUL high bytes are fine there).
        let mut eac = vec![0xFF, 0xFE];
        for u in "Exact Audio Copy V1.6\r\n".encode_utf16() {
            eac.extend_from_slice(&u.to_le_bytes());
        }
        assert!(check_text(&eac, 1 << 20).is_ok());
        assert_eq!(check_text(b"MZ\x90\0\x03\0\0\0", 1 << 20).unwrap_err().0, "skipped. A Windows program (MZ header), not text (1 KB).");
        let mut bin = vec![0u8; 12_000];
        bin[0] = b'a';
        assert_eq!(check_text(&bin, 1 << 20).unwrap_err(), ("skipped. Binary data, not text (12 KB).".to_string(), "binary data, not text".to_string()));
        assert!(check_text(&[1, 2, 3, 4, 5, 6, 7, 8, b'a'], 1 << 20).is_err());
        assert!(check_text(&[b'a'; 100], 10).unwrap_err().0.contains("Too large"));
    }
}
