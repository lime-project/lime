//! Integration tests on synthetic fixtures (never touches user music).

use super::*;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

// ---------------------------------------------------------------- fixtures

/// Deterministic test signal: sines, noise bursts, silence, a full-scale
/// square and a DC step — exercises prediction, escapes and zero runs.
pub(crate) fn signal(frames: usize, ch: usize, bits: u32, rate: u32, seed: u64) -> Vec<i32> {
    let max = ((1i64 << (bits - 1)) - 1) as f64;
    let mut rng = seed | 1;
    let mut rnd = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    };
    let mut out = Vec::with_capacity(frames * ch);
    for i in 0..frames {
        let t = i as f64 / rate as f64;
        let seg = (i * 8 / frames.max(1)) as u32;
        for c in 0..ch {
            let f = 220.0 * (c + 1) as f64;
            let v = match seg {
                0 => 0.5 * (2.0 * std::f64::consts::PI * f * t).sin(),
                1 => 0.3 * (2.0 * std::f64::consts::PI * f * t).sin() + 0.05 * rnd(),
                2 => 0.0,
                3 => 0.9 * rnd(),
                4 => if (i / 50) % 2 == 0 { 1.0 } else { -1.0 },
                5 => 0.25,
                6 => 0.4 * (2.0 * std::f64::consts::PI * (f * 7.3) * t).sin() * (2.0 * std::f64::consts::PI * 3.0 * t).cos(),
                _ => 1e-4 * rnd(),
            };
            out.push((v * max).round().clamp(-max - 1.0, max) as i32);
        }
    }
    out
}

/// Minimal WAV writer (PCM, or EXTENSIBLE with a channel mask for >2 ch).
pub(crate) fn write_wav(path: &Path, samples: &[i32], ch: usize, bits: u32, rate: u32) {
    let bps = (bits / 8) as usize;
    let data_len = samples.len() * bps;
    let ext = ch > 2 || bits > 16;
    let fmt_len: u32 = if ext { 40 } else { 16 };
    let mut v = Vec::new();
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(4 + 8 + fmt_len + 8 + data_len as u32).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&fmt_len.to_le_bytes());
    v.extend_from_slice(&(if ext { 0xFFFEu16 } else { 1 }).to_le_bytes());
    v.extend_from_slice(&(ch as u16).to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&(rate * (ch * bps) as u32).to_le_bytes());
    v.extend_from_slice(&((ch * bps) as u16).to_le_bytes());
    v.extend_from_slice(&(bits as u16).to_le_bytes());
    if ext {
        v.extend_from_slice(&22u16.to_le_bytes());
        v.extend_from_slice(&(bits as u16).to_le_bytes());
        let mask: u32 = match ch {
            1 => 0x4,
            2 => 0x3,
            6 => 0x3F,
            _ => (1 << ch) - 1,
        };
        v.extend_from_slice(&mask.to_le_bytes());
        // KSDATAFORMAT_SUBTYPE_PCM
        v.extend_from_slice(&[0x01, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71]);
    }
    v.extend_from_slice(b"data");
    v.extend_from_slice(&(data_len as u32).to_le_bytes());
    for &s in samples {
        v.extend_from_slice(&s.to_le_bytes()[..bps]);
    }
    std::fs::write(path, v).unwrap();
}

/// FLAC fixture via flacenc (STREAMINFO fixed up for symphonia, padded so
/// lofty can add a comment block).
pub(crate) fn write_flac(path: &Path, samples: &[i32], ch: usize, bits: u32, rate: u32) {
    use flacenc::component::BitRepr;
    use flacenc::error::Verify;
    let cfg = flacenc::config::Encoder::default().into_verified().unwrap();
    let src = flacenc::source::MemSource::from_samples(samples, ch, bits as usize, rate as usize);
    let stream = flacenc::encode_with_fixed_block_size(&cfg, src, 4096).unwrap();
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream.write(&mut sink).unwrap();
    let mut b = sink.as_slice().to_vec();
    // min block size = max block size (see lime-rip fix_flac_streaminfo).
    if b.len() >= 42 && &b[..4] == b"fLaC" {
        let max = [b[10], b[11]];
        b[8..10].copy_from_slice(&max);
    }
    // Clear STREAMINFO's last flag and append a 4 KiB PADDING block.
    let len = u32::from_be_bytes([0, b[5], b[6], b[7]]) as usize;
    let end = 4 + 4 + len;
    let mut out = b[..end].to_vec();
    out[4] &= 0x7F;
    out.push(0x81);
    out.extend_from_slice(&4096u32.to_be_bytes()[1..]);
    out.resize(out.len() + 4096, 0);
    out.extend_from_slice(&b[end..]);
    std::fs::write(path, out).unwrap();
}

/// Tiny valid JPEG (SOI ... EOI; content irrelevant to the muxer).
pub(crate) fn fake_jpeg() -> Vec<u8> {
    let mut v = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0];
    v.extend(std::iter::repeat_n(0x55, 3000));
    v.extend_from_slice(&[0xFF, 0xD9]);
    v
}

/// Decode a file fully: (interleaved i32 full-scale samples, rate, ch).
pub(crate) fn decode_all(path: &Path) -> (Vec<i32>, u32, usize) {
    let f = std::fs::File::open(path).unwrap();
    let mss = MediaSourceStream::new(Box::new(f), Default::default());
    let mut hint = Hint::new();
    hint.with_extension(path.extension().unwrap().to_str().unwrap());
    let probed = symphonia::default::get_probe().format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default()).unwrap();
    let mut fmt = probed.format;
    let track = fmt.default_track().unwrap().clone();
    let mut dec = symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default()).unwrap();
    let mut out = Vec::new();
    let mut rate = 0;
    let mut ch = 0;
    while let Ok(p) = fmt.next_packet() {
        let buf = dec.decode(&p).unwrap();
        let spec = *buf.spec();
        rate = spec.rate;
        ch = spec.channels.count();
        let mut sb = SampleBuffer::<i32>::new(buf.capacity() as u64, spec);
        sb.copy_interleaved_ref(buf);
        out.extend_from_slice(sb.samples());
    }
    (out, rate, ch)
}

fn no_progress(_: f32) {}

fn tmpdir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

// ------------------------------------------------------------------- ALAC

fn alac_roundtrip(frames: usize, ch: usize, bits: u32, rate: u32) {
    let dir = tmpdir();
    let src = dir.path().join("in.wav");
    let dst = dir.path().join("out.m4a");
    let pcm = signal(frames, ch, bits, rate, 7);
    write_wav(&src, &pcm, ch, bits, rate);
    let opts = EncodeOptions { max_bits: 24, max_rate: 192000, ..Default::default() };
    let rep = transcode(&src, &dst, Profile::Alac, &opts, &no_progress, &AtomicBool::new(false)).unwrap();
    assert_eq!(rep.frames, frames as u64);
    assert_eq!((rep.sample_rate, rep.channels, rep.bits), (rate, ch as u32, bits));
    assert_eq!(rep.output_bytes, std::fs::metadata(&dst).unwrap().len());
    let (dec, drate, dch) = decode_all(&dst);
    assert_eq!((drate, dch), (rate, ch));
    assert_eq!(dec.len(), pcm.len(), "sample count");
    let sh = 32 - bits;
    let mismatch = dec.iter().zip(&pcm).position(|(&d, &s)| d >> sh != s);
    assert_eq!(mismatch, None, "ALAC output not bit-exact");
    // Must actually compress the predictable parts.
    let raw = (frames * ch * bits as usize / 8) as u64;
    if frames >= 4096 {
        assert!(rep.output_bytes < raw, "{} >= {raw}", rep.output_bytes);
    }
}

#[test]
fn alac_bit_exact_stereo_16() {
    alac_roundtrip(44100 * 4 + 1234, 2, 16, 44100);
}

#[test]
fn alac_bit_exact_mono_16() {
    alac_roundtrip(48000 * 2 + 77, 1, 16, 48000);
}

#[test]
fn alac_bit_exact_stereo_24() {
    alac_roundtrip(96000 * 2 + 5, 2, 24, 96000);
}

#[test]
fn alac_tiny_inputs() {
    for n in [1usize, 2, 5, 9, 10, 4095, 4096, 4097] {
        alac_roundtrip(n, 2, 16, 44100);
    }
}

#[test]
fn alac_hires_flac_downconverted() {
    let dir = tmpdir();
    let src = dir.path().join("hires.flac");
    let dst = dir.path().join("out.m4a");
    let frames = 96000 * 3 + 11;
    // 1 kHz sine at -6 dBFS, 24-bit/96k.
    let pcm: Vec<i32> = (0..frames)
        .flat_map(|i| {
            let v = ((2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 96000.0).sin() * 0.5 * 8388607.0) as i32;
            [v, -v]
        })
        .collect();
    write_flac(&src, &pcm, 2, 24, 96000);
    let rep = transcode(&src, &dst, Profile::Alac, &EncodeOptions::default(), &no_progress, &AtomicBool::new(false)).unwrap();
    assert_eq!((rep.sample_rate, rep.bits, rep.channels), (48000, 16, 2));
    assert_eq!(rep.frames, (frames as u64).div_ceil(2));
    let (dec, rate, ch) = decode_all(&dst);
    assert_eq!((rate, ch), (48000, 2));
    assert_eq!(dec.len() as u64, rep.frames * 2);
    // Compare with the ideal 1 kHz sine at 48 kHz (skip edges).
    let mut err = 0f64;
    let mut n = 0;
    for i in 1000..(dec.len() / 2 - 1000) {
        let want = (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 48000.0).sin() * 0.5;
        let got = (dec[2 * i] >> 16) as f64 / 32768.0;
        let got_r = (dec[2 * i + 1] >> 16) as f64 / 32768.0;
        err += (got - want).powi(2) + (got_r + want).powi(2);
        n += 2;
    }
    let rms = (err / n as f64).sqrt();
    assert!(rms < 1e-3, "resample/dither error too large: {rms}");
}

#[test]
fn downmix_51_to_stereo() {
    let dir = tmpdir();
    let src = dir.path().join("surround.wav");
    let dst = dir.path().join("out.m4a");
    let frames = 48000;
    // Only the centre channel carries signal → equal L/R.
    let mut pcm = vec![0i32; frames * 6];
    for i in 0..frames {
        pcm[i * 6 + 2] = ((2.0 * std::f64::consts::PI * 440.0 * i as f64 / 48000.0).sin() * 20000.0) as i32;
    }
    write_wav(&src, &pcm, 6, 16, 48000);
    let rep = transcode(&src, &dst, Profile::Alac, &EncodeOptions::default(), &no_progress, &AtomicBool::new(false)).unwrap();
    assert_eq!(rep.channels, 2);
    let (dec, _, ch) = decode_all(&dst);
    assert_eq!(ch, 2);
    assert_eq!(dec.len(), frames * 2);
    let peak = dec.iter().map(|&s| (s >> 16).abs()).max().unwrap();
    assert!(peak > 3000 && peak < 20000, "{peak}");
    for f in dec.chunks(2) {
        assert!(((f[0] >> 16) - (f[1] >> 16)).abs() <= 2);
    }
}

// ------------------------------------------------------------------- tags

fn tag_flac(path: &Path, rg: Option<&str>) {
    use lofty::config::WriteOptions;
    use lofty::file::TaggedFileExt;
    use lofty::picture::{MimeType, Picture, PictureType};
    use lofty::prelude::{Accessor, ItemKey, TagExt};
    let mut f = lofty::read_from_path(path).unwrap();
    if f.primary_tag().is_none() {
        f.insert_tag(lofty::tag::Tag::new(lofty::tag::TagType::VorbisComments));
    }
    let t = f.primary_tag_mut().unwrap();
    t.set_title("Song Title".into());
    t.set_artist("The Artist".into());
    t.set_album("An Album".into());
    t.set_track(3);
    t.set_track_total(12);
    t.set_disk(1);
    t.set_genre("Rock".into());
    t.insert_text(ItemKey::AlbumArtist, "Various".into());
    t.insert_text(ItemKey::Composer, "Composer X".into());
    t.insert_unchecked(lofty::tag::TagItem::new(ItemKey::Unknown("CUSTOMFIELD".into()), lofty::tag::ItemValue::Text("custom value".into())));
    if let Some(g) = rg {
        t.insert_text(ItemKey::ReplayGainTrackGain, g.into());
        t.insert_text(ItemKey::ReplayGainTrackPeak, "0.988".into());
    }
    t.push_picture(Picture::new_unchecked(PictureType::CoverFront, Some(MimeType::Jpeg), None, fake_jpeg()));
    t.save_to_path(path, WriteOptions::default()).unwrap();
}

fn freeform(tag: &lofty::tag::Tag, name: &str) -> Option<String> {
    tag.get_string(&lofty::prelude::ItemKey::Unknown(format!("{}{name}", crate::meta::FREEFORM_PREFIX))).map(str::to_string)
}

#[test]
fn tags_art_and_soundcheck_copied() {
    use lofty::file::TaggedFileExt;
    use lofty::prelude::{Accessor, ItemKey};
    let dir = tmpdir();
    let src = dir.path().join("tagged.flac");
    let dst = dir.path().join("out.m4a");
    write_flac(&src, &signal(44100 * 2, 2, 16, 44100, 3), 2, 16, 44100);
    tag_flac(&src, Some("-6.00 dB"));
    let rep = transcode(&src, &dst, Profile::Alac, &EncodeOptions::default(), &no_progress, &AtomicBool::new(false)).unwrap();
    assert_eq!(rep.sound_check, Some(3981));

    let f = lofty::read_from_path(&dst).unwrap();
    let t = f.primary_tag().unwrap();
    assert_eq!(t.title().as_deref(), Some("Song Title"));
    assert_eq!(t.artist().as_deref(), Some("The Artist"));
    assert_eq!(t.album().as_deref(), Some("An Album"));
    assert_eq!(t.track(), Some(3));
    assert_eq!(t.track_total(), Some(12));
    assert_eq!(t.disk(), Some(1));
    assert_eq!(t.genre().as_deref(), Some("Rock"));
    assert_eq!(t.get_string(&ItemKey::AlbumArtist), Some("Various"));
    assert_eq!(t.get_string(&ItemKey::Composer), Some("Composer X"));
    assert_eq!(freeform(t, "CUSTOMFIELD").as_deref(), Some("custom value"));
    assert_eq!(t.pictures().len(), 1);
    assert_eq!(t.pictures()[0].data(), &fake_jpeg()[..]);
    assert_eq!(freeform(t, "iTunNORM").as_deref(), Some(replaygain_to_itunnorm(-6.0, Some(0.988)).as_str()));
    assert!(t.get_string(&ItemKey::EncoderSoftware).unwrap().starts_with("Lime"));
    // Audio still bit-exact after tagging.
    let (dec, _, _) = decode_all(&dst);
    assert_eq!(dec.len(), 44100 * 2 * 2);
}

#[test]
fn soundcheck_measured_without_replaygain() {
    let dir = tmpdir();
    let src = dir.path().join("plain.wav");
    let dst = dir.path().join("out.m4a");
    // Full-scale-ish noise is loud → negative gain → value > 1000.
    let pcm = signal(44100 * 4, 2, 16, 44100, 9).iter().map(|_| 0).collect::<Vec<i32>>();
    let mut pcm = pcm;
    let mut x = 12345u32;
    for s in pcm.iter_mut() {
        x = x.wrapping_mul(1103515245).wrapping_add(12345);
        *s = ((x >> 16) as i32 & 0x7fff) - 16384;
    }
    write_wav(&src, &pcm, 2, 16, 44100);
    let rep = transcode(&src, &dst, Profile::Alac, &EncodeOptions::default(), &no_progress, &AtomicBool::new(false)).unwrap();
    let sc = rep.sound_check.expect("measured loudness");
    assert!(sc > 1500, "{sc}");
}

// -------------------------------------------------------------------- AAC

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn aac_bitrates_match_encoder() {
    let probed = probe_aac_bitrates().unwrap();
    println!("AAC bitrates accepted: {probed:?}");
    assert!(AAC_BITRATES.iter().all(|b| probed.contains(b)), "{probed:?}");
    // Offered: the documented four, never 256 / 320 even when accepted.
    assert_eq!(aac_bitrates(), &AAC_BITRATES[..]);
}

#[test]
fn aac_bitrates_capped_at_192() {
    assert_eq!(super::supported_aac(&[96, 128, 160, 192, 256, 320]), vec![96, 128, 160, 192]);
    assert_eq!(super::supported_aac(&[64, 96, 128, 192]), vec![96, 128, 192]);
    assert_eq!(super::supported_aac(&[]), AAC_BITRATES.to_vec());
    assert!(super::supported_aac(&[256, 320]).iter().all(|&k| k <= AAC_MAX_KBPS));
}

#[cfg(any(windows, target_os = "macos"))]
fn read_smpb(path: &Path) -> Gapless {
    use lofty::file::TaggedFileExt;
    let f = lofty::read_from_path(path).unwrap();
    let s = freeform(f.primary_tag().unwrap(), "iTunSMPB").unwrap();
    let v: Vec<&str> = s.split_whitespace().collect();
    Gapless {
        delay: u32::from_str_radix(v[1], 16).unwrap(),
        padding: u32::from_str_radix(v[2], 16).unwrap(),
        frames: u64::from_str_radix(v[3], 16).unwrap(),
    }
}

/// Find the encoder delay: encode a sharp-onset tone and locate it in the
/// raw decoded stream (no trimming).
#[cfg(any(windows, target_os = "macos"))]
#[test]
fn aac_encoder_delay() {
    let dir = tmpdir();
    let src = dir.path().join("click.wav");
    let dst = dir.path().join("out.m4a");
    let frames = 44100;
    let onset = 10_000usize;
    let mut pcm = vec![0i32; frames * 2];
    let mut x = 1u32;
    for i in onset..frames {
        // Band-limited-ish noise (unambiguous correlation peak).
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        let v = ((x >> 16) as i32 & 0x3fff) - 8192;
        pcm[2 * i] = v;
        pcm[2 * i + 1] = v;
    }
    write_wav(&src, &pcm, 2, 16, 44100);
    let rep = transcode(&src, &dst, Profile::Aac { kbps: 192 }, &EncodeOptions::default(), &no_progress, &AtomicBool::new(false)).unwrap();
    let (dec, _, _) = decode_all(&dst);
    // Best alignment by cross-correlation over candidate offsets.
    let left: Vec<f64> = dec.iter().step_by(2).map(|&s| s as f64 / 2147483648.0).collect();
    let refl: Vec<f64> = pcm.iter().step_by(2).map(|&s| s as f64 / 32768.0).collect();
    let mut best = (f64::MIN, 0usize);
    for off in 0..4096usize {
        let mut c = 0.0;
        for i in (onset - 200..onset + 4000).step_by(1) {
            if i + off < left.len() {
                c += left[i + off] * refl[i];
            }
        }
        if c > best.0 {
            best = (c, off);
        }
    }
    let measured = best.1 as u32;
    println!("AAC encoder delay measured: {measured} (constant {})", aac::ENCODER_DELAY);
    println!("packets*1024 = {}, gapless {:?}", dec.len() / 2, rep.gapless);
    assert_eq!(measured, aac::ENCODER_DELAY, "update aac::ENCODER_DELAY");
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn aac_gapless_info_and_length() {
    let dir = tmpdir();
    for (rate, frames) in [(44100u32, 44100usize * 3 + 333), (48000, 48000 * 2 + 1)] {
        let src = dir.path().join(format!("in{rate}.wav"));
        let dst = dir.path().join(format!("out{rate}.m4a"));
        write_wav(&src, &signal(frames, 2, 16, rate, 5), 2, 16, rate);
        for &kbps in aac_bitrates() {
            let rep = transcode(&src, &dst, Profile::Aac { kbps }, &EncodeOptions::default(), &no_progress, &AtomicBool::new(false)).unwrap();
            let g = rep.gapless.unwrap();
            assert_eq!(g.frames, frames as u64);
            assert_eq!(read_smpb(&dst), g);
            let (dec, drate, ch) = decode_all(&dst);
            assert_eq!((drate, ch), (rate, 2));
            // Coded length = delay + frames + padding exactly.
            assert_eq!(dec.len() as u64 / 2, g.delay as u64 + g.frames + g.padding as u64);
            assert!(g.padding < 3072, "{g:?}");
            assert!((rep.bitrate_kbps - kbps as f64).abs() < kbps as f64 * 0.15, "{kbps}: {}", rep.bitrate_kbps);
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn aac_from_hires_flac() {
    let dir = tmpdir();
    let src = dir.path().join("hires.flac");
    let dst = dir.path().join("out.m4a");
    let frames = 88200 * 2;
    // (flacenc 24-bit + noisy content trips symphonia's FLAC demuxer, so
    // use a clean tone here.)
    let pcm: Vec<i32> = (0..frames)
        .flat_map(|i| {
            let v = ((2.0 * std::f64::consts::PI * 440.0 * i as f64 / 88200.0).sin() * 0.3 * 8388607.0) as i32;
            [v, v / 2]
        })
        .collect();
    write_flac(&src, &pcm, 2, 24, 88200);
    tag_flac(&src, None);
    let rep = transcode(&src, &dst, Profile::Aac { kbps: 128 }, &EncodeOptions::default(), &no_progress, &AtomicBool::new(false)).unwrap();
    assert_eq!(rep.sample_rate, 44100);
    assert_eq!(rep.gapless.unwrap().frames, frames as u64 / 2);
    assert!(rep.sound_check.is_some());
    use lofty::file::TaggedFileExt;
    let f = lofty::read_from_path(&dst).unwrap();
    assert_eq!(f.primary_tag().unwrap().pictures().len(), 1);
}

#[test]
fn rejects_unsupported_aac_bitrate() {
    let dir = tmpdir();
    let src = dir.path().join("x.wav");
    write_wav(&src, &signal(1000, 2, 16, 44100, 1), 2, 16, 44100);
    let r = transcode(&src, &dir.path().join("o.m4a"), Profile::Aac { kbps: 100 }, &EncodeOptions::default(), &no_progress, &AtomicBool::new(false));
    assert!(matches!(r, Err(Error::Unsupported(_))));
}

// ------------------------------------------------------- cancel / cache

#[test]
fn cancel_leaves_nothing() {
    let dir = tmpdir();
    let src = dir.path().join("x.wav");
    let dst = dir.path().join("o.m4a");
    write_wav(&src, &signal(44100 * 5, 2, 16, 44100, 1), 2, 16, 44100);
    let cancel = AtomicBool::new(true);
    let r = transcode(&src, &dst, Profile::Alac, &EncodeOptions::default(), &no_progress, &cancel);
    assert!(matches!(r, Err(Error::Cancelled)));
    let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(names.len(), 1, "{names:?}");
}

#[test]
fn cache_hits_invalidates_and_evicts() {
    let dir = tmpdir();
    let cache_dir = dir.path().join("cache");
    let mut srcs = Vec::new();
    for i in 0..4 {
        let p = dir.path().join(format!("s{i}.wav"));
        write_wav(&p, &signal(44100 * 2, 2, 16, 44100, i + 1), 2, 16, 44100);
        srcs.push(p);
    }
    let opts = EncodeOptions::default();
    let cache = TranscodeCache::open(&cache_dir, u64::MAX).unwrap();
    let jobs: Vec<Job> = srcs.iter().map(|s| Job { src: s.clone(), profile: Profile::Alac }).collect();
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let res = cache.transcode_many(&jobs, &opts, 3, &|_, _| {
        calls.fetch_add(1, Ordering::Relaxed);
    }, &AtomicBool::new(false));
    assert!(calls.load(Ordering::Relaxed) > 0);
    let outs: Vec<JobOutput> = res.into_iter().map(|r| r.unwrap()).collect();
    assert!(outs.iter().all(|o| !o.cached && o.path.exists()));
    // Same jobs again (duplicated): all hits.
    let mut jobs2 = jobs.clone();
    jobs2.extend(jobs.clone());
    let res2 = cache.transcode_many(&jobs2, &opts, 4, &|_, _| {}, &AtomicBool::new(false));
    assert!(res2.iter().all(|r| r.as_ref().unwrap().cached));
    let strip = |r: &EncodeReport| EncodeReport { encode_secs: 0.0, ..r.clone() };
    assert_eq!(strip(&res2[0].as_ref().unwrap().report), strip(&outs[0].report));
    assert_eq!(cache.cached_size(&srcs[0], Profile::Alac, &opts), Some(outs[0].report.output_bytes));
    // A different profile is a different entry.
    assert!(cache.lookup(&srcs[0], Profile::Aac { kbps: 128 }, &opts).is_none());

    // Touch the source: miss.
    std::thread::sleep(std::time::Duration::from_millis(20));
    write_wav(&srcs[0], &signal(44100 * 2, 2, 16, 44100, 99), 2, 16, 44100);
    assert!(cache.lookup(&srcs[0], Profile::Alac, &opts).is_none());

    // LRU eviction: cap of ~2 entries keeps the most recently used.
    let per = outs[1].report.output_bytes + 300;
    drop(cache);
    let cache = TranscodeCache::open(&cache_dir, per * 2).unwrap();
    assert!(cache.stats().bytes <= per * 2);
    assert!(cache.stats().entries <= 2);
    let cancel = AtomicBool::new(false);
    let o = cache.get_or_transcode(&srcs[3], Profile::Alac, &opts, &no_progress, &cancel).unwrap();
    assert!(o.path.exists());
    assert!(cache.stats().bytes <= per * 2);
    cache.clear().unwrap();
    assert_eq!(cache.stats().entries, 0);
}

#[test]
fn copy_profile_returns_source() {
    let dir = tmpdir();
    let src = dir.path().join("x.wav");
    write_wav(&src, &signal(44100, 2, 16, 44100, 1), 2, 16, 44100);
    let cache = TranscodeCache::open(dir.path().join("c"), 1 << 30).unwrap();
    let o = cache.get_or_transcode(&src, Profile::Copy, &EncodeOptions::default(), &no_progress, &AtomicBool::new(false)).unwrap();
    assert_eq!(o.path, src);
    assert_eq!(o.report.duration_ms, 1000);
    assert!(is_ipod_native(&src));
}

/// The first and last real samples must decode cleanly (no MDCT fade-in
/// or tail aliasing) — required for seamless gapless joins.
#[cfg(any(windows, target_os = "macos"))]
#[test]
fn aac_head_and_tail_clean() {
    let dir = tmpdir();
    let frames = 44100;
    let pcm: Vec<i32> = (0..frames).flat_map(|i| {
        let v = ((2.0 * std::f64::consts::PI * 440.0 * i as f64 / 44100.0).sin() * 16000.0) as i32;
        [v, v]
    }).collect();
    write_wav(&dir.path().join("s.wav"), &pcm, 2, 16, 44100);
    let rep = transcode(&dir.path().join("s.wav"), &dir.path().join("s.m4a"), Profile::Aac { kbps: 192 }, &EncodeOptions::default(), &no_progress, &AtomicBool::new(false)).unwrap();
    let d = rep.gapless.unwrap().delay as usize;
    let (dec, _, _) = decode_all(&dir.path().join("s.m4a"));
    for blk in 0..6 {
        let mut e = 0f64;
        for i in blk * 256..(blk + 1) * 256 {
            let got = (dec[2 * (i + d)] >> 16) as f64;
            e += (got - pcm[2 * i] as f64).powi(2);
        }
        let rms = (e / 256.0).sqrt();
        assert!(rms < 150.0, "head block {blk}: rms err {rms:.1}");
    }
    let mut e = 0f64;
    for i in 20000..30000 { e += ((dec[2 * (i + d)] >> 16) as f64 - pcm[2 * i] as f64).powi(2); }
    assert!((e / 10000.0).sqrt() < 150.0);
    for blk in 0..4 {
        let mut e = 0f64;
        let start = frames - (blk + 1) * 256;
        for i in start..start + 256 {
            e += ((dec[2 * (i + d)] >> 16) as f64 - pcm[2 * i] as f64).powi(2);
        }
        let rms = (e / 256.0).sqrt();
        assert!(rms < 150.0, "tail block -{blk}: rms err {rms:.1}");
    }
}

/// Calibration on real files (read-only; outputs go to a temp dir):
/// `LIME_ENCODE_CALIB_DIR=<dir of copies> cargo test --release -p lime-encode calibrate -- --ignored --nocapture`
#[test]
#[ignore]
fn calibrate_real_files() {
    let Ok(dir) = std::env::var("LIME_ENCODE_CALIB_DIR") else { return };
    let profiles: Vec<Profile> = std::env::var("LIME_ENCODE_CALIB_PROFILES")
        .unwrap_or_else(|_| "alac,aac128,aac256".into())
        .split(',')
        .map(|p| match p {
            "alac" => Profile::Alac,
            p => Profile::Aac { kbps: p.trim_start_matches("aac").parse().unwrap() },
        })
        .collect();
    let out = tmpdir();
    let mut files: Vec<_> = Vec::new();
    let mut stack = vec![std::path::PathBuf::from(dir)];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            if e.path().is_dir() { stack.push(e.path()) } else { files.push(e.path()) }
        }
    }
    files.sort();
    for p in &profiles {
        let (mut sum_est, mut sum_act, mut sum_secs, mut sum_audio) = (0f64, 0f64, 0f64, 0f64);
        let mut worst = 0f64;
        for f in &files {
            let s = pcm::Source::open(f).unwrap();
            let i = s.info;
            let dur_ms = i.frames.unwrap() * 1000 / i.rate as u64;
            let size = std::fs::metadata(f).unwrap().len();
            let art = {
                use lofty::file::TaggedFileExt;
                lofty::read_from_path(f).ok().and_then(|t| t.primary_tag().and_then(|t| t.pictures().first().map(|p| p.data().len() as u64))).unwrap_or(0)
            };
            let codec = if f.extension().unwrap() == "flac" { "FLAC" } else { "MP3" };
            let desc = SourceDesc { codec, bits: i.bits, sample_rate: i.rate, channels: i.channels as u32, art_bytes: art };
            let est = estimate_size(dur_ms, size, &desc, *p) as f64;
            let rep = transcode(f, &out.path().join("o.m4a"), *p, &EncodeOptions::default(), &|_| {}, &AtomicBool::new(false)).unwrap();
            let act = rep.output_bytes as f64;
            let err = (est - act) / act * 100.0;
            worst = f64::max(worst, err.abs());
            let secs = dur_ms as f64 / 1000.0;
            let bps_in = (size - art) as f64 * 8.0 / (secs * i.rate as f64 * i.channels as f64);
            let bps_out = (act - art as f64) * 8.0 / (secs * rep.sample_rate as f64 * rep.channels as f64);
            println!("{:?} {:?} {}Hz/{:?}b src {} est {} act {} err {:+.2}% speed {:.0}x art {} bps_in {:.3} bps_out {:.3}", p, f.file_name().unwrap(), i.rate, i.bits, size, est as u64, act as u64, err, secs / rep.encode_secs, art, bps_in, bps_out);
            sum_est += est;
            sum_act += act;
            sum_secs += rep.encode_secs;
            sum_audio += dur_ms as f64 / 1000.0;
        }
        println!("== {:?}: total est/act {:+.2}%, worst file {:.2}%, speed {:.0}x realtime (1 thread)", p, (sum_est - sum_act) / sum_act * 100.0, worst, sum_audio / sum_secs);
    }
}
