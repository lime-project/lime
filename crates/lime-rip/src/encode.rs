//! Output encoders: WAV and FLAC (pure Rust `flacenc`), tags via `lofty`.
//!
//! The [`EncoderFactory`] / [`TrackEncoder`] traits let MP3/AAC (or external
//! encoders) be added later. Files are written to `<name>.part` and renamed
//! on success so an aborted rip never leaves a complete-looking file.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use flacenc::component::BitRepr;
use flacenc::error::Verify;
use flacenc::source::{Fill, Source};
use lofty::config::WriteOptions;
use lofty::iff::wav::RiffInfoList;
use lofty::ogg::VorbisComments;
use lofty::tag::TagExt;
use serde::{Deserialize, Serialize};

use crate::toc::SAMPLE_RATE;
use crate::RipError;

/// Tags written after encoding.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackTags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track_number: Option<u32>,
    pub track_total: Option<u32>,
    pub disc_number: Option<u32>,
    pub disc_total: Option<u32>,
    pub date: Option<String>,
    pub genre: Option<String>,
    pub composer: Option<String>,
    pub isrc: Option<String>,
    pub comment: Option<String>,
    /// Extra Vorbis-comment style fields (e.g. `MUSICBRAINZ_DISCID`).
    pub extra: Vec<(String, String)>,
}

impl TrackTags {
    /// Vorbis comment field list.
    pub fn vorbis_fields(&self) -> Vec<(String, String)> {
        let mut v = Vec::new();
        let mut put = |k: &str, val: &Option<String>| {
            if let Some(x) = val {
                if !x.is_empty() {
                    v.push((k.to_string(), x.clone()));
                }
            }
        };
        put("TITLE", &self.title);
        put("ARTIST", &self.artist);
        put("ALBUM", &self.album);
        put("ALBUMARTIST", &self.album_artist);
        put("TRACKNUMBER", &self.track_number.map(|n| n.to_string()));
        put("TRACKTOTAL", &self.track_total.map(|n| n.to_string()));
        put("DISCNUMBER", &self.disc_number.map(|n| n.to_string()));
        put("DISCTOTAL", &self.disc_total.map(|n| n.to_string()));
        put("DATE", &self.date);
        put("GENRE", &self.genre);
        put("COMPOSER", &self.composer);
        put("ISRC", &self.isrc);
        put("COMMENT", &self.comment);
        v.extend(self.extra.iter().cloned());
        v
    }
}

/// Creates per-track encoders.
pub trait EncoderFactory {
    /// Human-readable description for the log.
    fn description(&self) -> String;
    /// File extension without the dot.
    fn extension(&self) -> &'static str;
    fn create(&self, path: &Path) -> Result<Box<dyn TrackEncoder>, RipError>;
}

/// Receives 44.1 kHz / 16-bit / stereo little-endian PCM.
pub trait TrackEncoder {
    fn write_pcm(&mut self, pcm: &[u8]) -> Result<(), RipError>;
    /// Finalize the file (rename into place) and write tags.
    fn finish(self: Box<Self>, tags: &TrackTags) -> Result<PathBuf, RipError>;
    /// Discard partial output.
    fn abort(self: Box<Self>);
}

fn part_path(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Canonical 44-byte WAV header for CD audio.
pub fn wav_header(data_len: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36u32.wrapping_add(data_len)).to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&2u16.to_le_bytes());
    h[24..28].copy_from_slice(&SAMPLE_RATE.to_le_bytes());
    h[28..32].copy_from_slice(&(SAMPLE_RATE * 4).to_le_bytes());
    h[32..34].copy_from_slice(&4u16.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_len.to_le_bytes());
    h
}

/// WAV output (RIFF INFO tags).
#[derive(Clone, Debug, Default)]
pub struct WavFormat {
    pub write_tags: bool,
}

struct WavEncoder {
    path: PathBuf,
    part: PathBuf,
    out: BufWriter<File>,
    len: u64,
    write_tags: bool,
}

impl EncoderFactory for WavFormat {
    fn description(&self) -> String {
        "WAV (PCM 44.1 kHz, 16 bit, stereo)".into()
    }
    fn extension(&self) -> &'static str {
        "wav"
    }
    fn create(&self, path: &Path) -> Result<Box<dyn TrackEncoder>, RipError> {
        let part = part_path(path, ".part");
        let mut out = BufWriter::new(File::create(&part)?);
        out.write_all(&wav_header(0))?;
        Ok(Box::new(WavEncoder { path: path.to_path_buf(), part, out, len: 0, write_tags: self.write_tags }))
    }
}

impl TrackEncoder for WavEncoder {
    fn write_pcm(&mut self, pcm: &[u8]) -> Result<(), RipError> {
        self.out.write_all(pcm)?;
        self.len += pcm.len() as u64;
        Ok(())
    }
    fn finish(self: Box<Self>, tags: &TrackTags) -> Result<PathBuf, RipError> {
        let WavEncoder { path, part, out, len, write_tags } = *self;
        let len32 = u32::try_from(len).map_err(|_| RipError::Encode("WAV larger than 4 GiB".into()))?;
        let mut f = out.into_inner().map_err(|e| RipError::Io(e.into_error()))?;
        f.seek(SeekFrom::Start(0))?;
        f.write_all(&wav_header(len32))?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&part, &path)?;
        if write_tags {
            let mut info = RiffInfoList::default();
            let map = [
                ("INAM", &tags.title),
                ("IART", &tags.artist),
                ("IPRD", &tags.album),
                ("ICRD", &tags.date),
                ("IGNR", &tags.genre),
                ("ICMT", &tags.comment),
            ];
            for (k, v) in map {
                if let Some(v) = v {
                    info.insert(k.to_string(), v.clone());
                }
            }
            if let Some(n) = tags.track_number {
                info.insert("ITRK".into(), n.to_string());
            }
            info.save_to_path(&path, WriteOptions::default()).map_err(|e| RipError::Tag(e.to_string()))?;
        }
        Ok(path)
    }
    fn abort(self: Box<Self>) {
        let WavEncoder { part, out, .. } = *self;
        drop(out);
        let _ = std::fs::remove_file(part);
    }
}

/// FLAC output via `flacenc`, Vorbis comments via `lofty`.
#[derive(Clone, Debug)]
pub struct FlacFormat {
    /// FLAC block size in samples (4096 is the reference default).
    pub block_size: usize,
}

impl Default for FlacFormat {
    fn default() -> Self {
        FlacFormat { block_size: 4096 }
    }
}

struct FlacEncoder {
    path: PathBuf,
    spool_path: PathBuf,
    spool: BufWriter<File>,
    samples: u64,
    block_size: usize,
}

impl EncoderFactory for FlacFormat {
    fn description(&self) -> String {
        format!("FLAC (flacenc {}; block size {})", "0.5", self.block_size)
    }
    fn extension(&self) -> &'static str {
        "flac"
    }
    fn create(&self, path: &Path) -> Result<Box<dyn TrackEncoder>, RipError> {
        // PCM is spooled to disk so memory use stays flat while ripping.
        let spool_path = part_path(path, ".pcm.part");
        let spool = BufWriter::new(File::create(&spool_path)?);
        Ok(Box::new(FlacEncoder {
            path: path.to_path_buf(),
            spool_path,
            spool,
            samples: 0,
            block_size: self.block_size,
        }))
    }
}

/// Replace the Vorbis comment block of a FLAC file with `tags` (used to
/// add album ReplayGain once every track is known).
pub fn rewrite_flac_tags(path: &Path, tags: &TrackTags) -> Result<(), RipError> {
    rewrite_flac_tags_with_cover(path, tags, None).map(|_| ())
}

/// [`rewrite_flac_tags`] plus a front-cover PICTURE block (`(data, mime)`).
/// Returns whether the picture was embedded (an image lofty cannot parse
/// is skipped; the tags are written anyway).
pub fn rewrite_flac_tags_with_cover(path: &Path, tags: &TrackTags, cover: Option<(&[u8], &str)>) -> Result<bool, RipError> {
    use lofty::ogg::OggPictureStorage;
    use lofty::picture::{MimeType, Picture, PictureInformation, PictureType};
    let mut vc = VorbisComments::default();
    vc.set_vendor(crate::ENGINE_VERSION.to_string());
    for (k, v) in tags.vorbis_fields() {
        vc.push(k, v);
    }
    let mut embedded = false;
    if let Some((data, mime)) = cover {
        let pic = Picture::new_unchecked(PictureType::CoverFront, Some(MimeType::from_str(mime)), None, data.to_vec());
        if let Ok(info) = PictureInformation::from_picture(&pic) {
            embedded = vc.insert_picture(pic, Some(info)).is_ok();
        }
    }
    vc.save_to_path(path, WriteOptions::default()).map_err(|e| RipError::Tag(e.to_string()))?;
    Ok(embedded)
}

/// Append a PADDING metadata block after the last metadata block.
///
/// `flacenc` emits only STREAMINFO (flagged "last"); giving the file a final
/// padding block lets taggers insert/resize the Vorbis comment block in place
/// (and sidesteps a lofty 0.22 bug where the "last" flag of a lone
/// STREAMINFO is not cleared when a comment block is inserted).
pub fn add_flac_padding(flac: &[u8], padding: u32) -> Vec<u8> {
    if flac.len() < 8 || &flac[..4] != b"fLaC" {
        return flac.to_vec();
    }
    let mut pos = 4usize;
    loop {
        if pos + 4 > flac.len() {
            return flac.to_vec();
        }
        let last = flac[pos] & 0x80 != 0;
        let len = u32::from_be_bytes([0, flac[pos + 1], flac[pos + 2], flac[pos + 3]]) as usize;
        if last {
            let end = pos + 4 + len;
            if end > flac.len() {
                return flac.to_vec();
            }
            let mut out = Vec::with_capacity(flac.len() + 4 + padding as usize);
            out.extend_from_slice(&flac[..end]);
            out[pos] &= 0x7F;
            let p = padding.min(0x00FF_FFFF);
            out.push(0x80 | 1);
            out.extend_from_slice(&p.to_be_bytes()[1..]);
            out.resize(out.len() + p as usize, 0);
            out.extend_from_slice(&flac[end..]);
            return out;
        }
        pos += 4 + len;
    }
}

/// Make STREAMINFO declare a fixed block size (min = max).
///
/// `flacenc` 0.5 records the (shorter) final block as the minimum block size,
/// although the format excludes the last block from that field. Decoders
/// such as Symphonia then see a "variable" stream whose frames use the
/// fixed-blocksize numbering and refuse to synchronise. Patching the field
/// makes the output conform.
pub fn fix_flac_streaminfo(flac: &mut [u8]) {
    // "fLaC" + block header (type 0 = STREAMINFO, length 34) + min/max block size.
    if flac.len() >= 42 && &flac[..4] == b"fLaC" && flac[4] & 0x7F == 0 {
        let max = [flac[10], flac[11]];
        flac[8..10].copy_from_slice(&max);
    }
}

/// `flacenc` source streaming the spooled PCM.
struct SpoolSource {
    reader: BufReader<File>,
    buf: Vec<u8>,
    total: usize,
}

impl Source for SpoolSource {
    fn channels(&self) -> usize {
        2
    }
    fn bits_per_sample(&self) -> usize {
        16
    }
    fn sample_rate(&self) -> usize {
        SAMPLE_RATE as usize
    }
    fn read_samples<F: Fill>(&mut self, block_size: usize, dest: &mut F) -> Result<usize, flacenc::error::SourceError> {
        self.buf.resize(block_size * 4, 0);
        let mut got = 0;
        while got < self.buf.len() {
            match self.reader.read(&mut self.buf[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(flacenc::error::SourceError::from_io_error(e)),
            }
        }
        let got = got / 4 * 4;
        dest.fill_le_bytes(&self.buf[..got], 2)?;
        Ok(got / 4)
    }
    fn len_hint(&self) -> Option<usize> {
        Some(self.total)
    }
}

impl TrackEncoder for FlacEncoder {
    fn write_pcm(&mut self, pcm: &[u8]) -> Result<(), RipError> {
        self.spool.write_all(pcm)?;
        self.samples += (pcm.len() / 4) as u64;
        Ok(())
    }

    fn finish(self: Box<Self>, tags: &TrackTags) -> Result<PathBuf, RipError> {
        let FlacEncoder { path, spool_path, spool, samples, block_size } = *self;
        let result = (|| -> Result<PathBuf, RipError> {
            spool.into_inner().map_err(|e| RipError::Io(e.into_error()))?.sync_all()?;
            let mut config = flacenc::config::Encoder::default();
            config.block_size = block_size;
            let config = config.into_verified().map_err(|e| RipError::Encode(format!("{:?}", e.1)))?;
            let src = SpoolSource {
                reader: BufReader::new(File::open(&spool_path)?),
                buf: Vec::new(),
                total: samples as usize,
            };
            let stream = flacenc::encode_with_fixed_block_size(&config, src, block_size)
                .map_err(|e| RipError::Encode(format!("{e:?}")))?;
            let mut sink = flacenc::bitsink::ByteSink::new();
            stream.write(&mut sink).map_err(|e| RipError::Encode(format!("{e:?}")))?;
            let part = part_path(&path, ".part");
            let mut bytes = add_flac_padding(sink.as_slice(), 8192);
            fix_flac_streaminfo(&mut bytes);
            std::fs::write(&part, bytes)?;
            std::fs::rename(&part, &path)?;
            let mut vc = VorbisComments::default();
            vc.set_vendor(crate::ENGINE_VERSION.to_string());
            for (k, v) in tags.vorbis_fields() {
                vc.push(k, v);
            }
            vc.save_to_path(&path, WriteOptions::default()).map_err(|e| RipError::Tag(e.to_string()))?;
            Ok(path.clone())
        })();
        let _ = std::fs::remove_file(&spool_path);
        if result.is_err() {
            let _ = std::fs::remove_file(part_path(&path, ".part"));
        }
        result
    }

    fn abort(self: Box<Self>) {
        let FlacEncoder { spool_path, spool, .. } = *self;
        drop(spool);
        let _ = std::fs::remove_file(spool_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lofty::file::{AudioFile, TaggedFileExt};

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lime-rip-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn signal(n: usize) -> Vec<u8> {
        (0..n)
            .flat_map(|i| {
                let l = ((i as f64 * 0.05).sin() * 12000.0) as i16;
                let r = ((i as f64 * 0.031).cos() * 9000.0) as i16 ^ (i as i16 & 3);
                l.to_le_bytes().into_iter().chain(r.to_le_bytes())
            })
            .collect()
    }

    fn tags() -> TrackTags {
        TrackTags {
            title: Some("Song".into()),
            artist: Some("Artist".into()),
            album: Some("Album".into()),
            track_number: Some(3),
            isrc: Some("USRC17607839".into()),
            extra: vec![("MUSICBRAINZ_DISCID".into(), "abc".into())],
            ..Default::default()
        }
    }

    #[test]
    fn wav_roundtrip() {
        let dir = tmpdir("wav");
        let path = dir.join("t.wav");
        let pcm = signal(10_000);
        let mut enc = WavFormat { write_tags: true }.create(&path).unwrap();
        for ch in pcm.chunks(999) {
            enc.write_pcm(ch).unwrap();
        }
        enc.finish(&tags()).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        // RIFF size may grow by the INFO chunk; the fmt/data headers must match.
        assert_eq!(&bytes[8..44], &wav_header(pcm.len() as u32)[8..44]);
        assert_eq!(&bytes[44..44 + pcm.len()], &pcm[..]);
        let f = lofty::read_from_path(&path).unwrap();
        assert_eq!(f.properties().sample_rate(), Some(44_100));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn flac_bit_exact_with_tags() {
        let dir = tmpdir("flac");
        let path = dir.join("t.flac");
        let pcm = signal(30_001);
        let mut enc = FlacFormat::default().create(&path).unwrap();
        for ch in pcm.chunks(4321 * 4) {
            enc.write_pcm(ch).unwrap();
        }
        enc.finish(&tags()).unwrap();
        assert!(!dir.join("t.flac.pcm.part").exists());

        // Tags readable.
        let f = lofty::read_from_path(&path).unwrap();
        let t = f.primary_tag().expect("vorbis comments present");
        assert_eq!(t.get_string(&lofty::tag::ItemKey::TrackTitle), Some("Song"));
        assert_eq!(t.get_string(&lofty::tag::ItemKey::Isrc), Some("USRC17607839"));

        // Decode with an independent decoder and compare samples.
        let mut reader = claxon::FlacReader::open(&path).unwrap();
        assert_eq!(reader.streaminfo().samples, Some(30_001));
        let mut out: Vec<u8> = Vec::new();
        for s in reader.samples() {
            out.extend_from_slice(&(s.unwrap() as i16).to_le_bytes());
        }

        // Lime's playback engine (Symphonia) must be able to play our files.
        {
            use symphonia::core::audio::SampleBuffer;
            use symphonia::core::formats::FormatOptions;
            use symphonia::core::io::MediaSourceStream;
            use symphonia::core::meta::MetadataOptions;
            use symphonia::core::probe::Hint;
            let mss = MediaSourceStream::new(Box::new(File::open(&path).unwrap()), Default::default());
            let mut hint = Hint::new();
            hint.with_extension("flac");
            let mut format = symphonia::default::get_probe()
                .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
                .expect("symphonia probe")
                .format;
            let track = format.default_track().unwrap().clone();
            let mut dec = symphonia::default::get_codecs().make(&track.codec_params, &Default::default()).unwrap();
            let mut sym: Vec<u8> = Vec::new();
            while let Ok(packet) = format.next_packet() {
                let buf = dec.decode(&packet).unwrap();
                let mut sb = SampleBuffer::<i16>::new(buf.capacity() as u64, *buf.spec());
                sb.copy_interleaved_ref(buf);
                for v in sb.samples() {
                    sym.extend_from_slice(&v.to_le_bytes());
                }
            }
            assert!(sym == pcm, "symphonia decode not bit-exact");
        }
        assert_eq!(out.len(), pcm.len());
        assert!(out == pcm, "FLAC decode is not bit-exact");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn abort_removes_partial() {
        let dir = tmpdir("abort");
        let path = dir.join("t.flac");
        let mut enc = FlacFormat::default().create(&path).unwrap();
        enc.write_pcm(&signal(100)).unwrap();
        enc.abort();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
