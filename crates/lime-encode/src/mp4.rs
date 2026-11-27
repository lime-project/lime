//! Minimal single-track audio MP4 (.m4a) muxer: ftyp, moov (mvhd, trak with
//! stsd/stts/stsc/stsz/stco|co64, optional udta), mdat.
//!
//! Packets are spilled to a sidecar file while encoding, so memory stays
//! flat for long tracks; [`Mp4Writer::finish`] then writes the final file
//! with `moov` before `mdat` (fast tag reads, the usual layout).

use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Codec-specific sample description.
pub enum SampleEntry {
    /// ALAC: the 24-byte magic cookie.
    Alac { cookie: [u8; 24], bits: u16 },
    /// AAC: AudioSpecificConfig bytes.
    Aac { asc: Vec<u8>, max_bitrate: u32, avg_bitrate: u32, buffer_size: u32 },
}

pub struct TrackInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub entry: SampleEntry,
}

/// Packets per chunk (stsc).
const CHUNK_PACKETS: u32 = 32;

pub struct Mp4Writer {
    spill_path: PathBuf,
    spill: Option<BufWriter<File>>,
    sizes: Vec<u32>,
    durations: Vec<u32>,
    data_len: u64,
}

impl Mp4Writer {
    /// `spill_path` is a scratch file (deleted by `finish`/drop).
    pub fn new(spill_path: PathBuf) -> io::Result<Self> {
        let f = File::options().read(true).write(true).create(true).truncate(true).open(&spill_path)?;
        Ok(Self { spill_path, spill: Some(BufWriter::with_capacity(1 << 20, f)), sizes: Vec::new(), durations: Vec::new(), data_len: 0 })
    }

    pub fn write_packet(&mut self, data: &[u8], duration: u32) -> io::Result<()> {
        self.spill.as_mut().ok_or_else(|| io::Error::other("finished"))?.write_all(data)?;
        self.sizes.push(data.len() as u32);
        self.durations.push(duration);
        self.data_len += data.len() as u64;
        Ok(())
    }

    pub fn packet_count(&self) -> usize {
        self.sizes.len()
    }

    pub fn data_len(&self) -> u64 {
        self.data_len
    }

    pub fn max_packet(&self) -> u32 {
        self.sizes.iter().copied().max().unwrap_or(0)
    }

    pub fn total_duration(&self) -> u64 {
        self.durations.iter().map(|&d| d as u64).sum()
    }

    /// Write the final file to `dst` (with `udta` bytes, a complete box,
    /// if given). Returns the file size.
    pub fn finish(mut self, dst: &Path, track: &TrackInfo, udta: Option<&[u8]>) -> io::Result<u64> {
        let ftyp = ftyp();
        let large = self.data_len + 16 > u32::MAX as u64;
        let mdat_hdr = if large { 16 } else { 8 };
        // moov size does not depend on the offsets' values, only their
        // width, so build once with placeholder offsets to measure.
        let probe = self.moov(track, udta, 0, large);
        let data_start = ftyp.len() as u64 + probe.len() as u64 + mdat_hdr;
        let moov = self.moov(track, udta, data_start, large);
        debug_assert_eq!(moov.len(), probe.len());

        let mut out = BufWriter::with_capacity(1 << 20, File::create(dst)?);
        out.write_all(&ftyp)?;
        out.write_all(&moov)?;
        if large {
            out.write_all(&1u32.to_be_bytes())?;
            out.write_all(b"mdat")?;
            out.write_all(&(self.data_len + 16).to_be_bytes())?;
        } else {
            out.write_all(&((self.data_len + 8) as u32).to_be_bytes())?;
            out.write_all(b"mdat")?;
        }
        let spill = self.spill.take().ok_or_else(|| io::Error::other("finished"))?;
        let mut f = spill.into_inner().map_err(|e| e.into_error())?;
        f.seek(SeekFrom::Start(0))?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
        }
        out.flush()?;
        drop(f);
        let _ = std::fs::remove_file(&self.spill_path);
        Ok(ftyp.len() as u64 + moov.len() as u64 + mdat_hdr + self.data_len)
    }

    fn moov(&self, t: &TrackInfo, udta: Option<&[u8]>, data_start: u64, co64: bool) -> Vec<u8> {
        let dur = self.total_duration();
        let rate = t.sample_rate;
        let now = mac_time();
        let dur32 = dur.min(u32::MAX as u64) as u32;

        let mut mvhd = Vec::new();
        full(&mut mvhd, 0, 0);
        u32b(&mut mvhd, now);
        u32b(&mut mvhd, now);
        u32b(&mut mvhd, rate);
        u32b(&mut mvhd, dur32);
        u32b(&mut mvhd, 0x0001_0000);
        mvhd.extend_from_slice(&0x0100u16.to_be_bytes());
        mvhd.extend_from_slice(&[0; 10]);
        matrix(&mut mvhd);
        mvhd.extend_from_slice(&[0; 24]);
        u32b(&mut mvhd, 2);

        let mut tkhd = Vec::new();
        full(&mut tkhd, 0, 7);
        u32b(&mut tkhd, now);
        u32b(&mut tkhd, now);
        u32b(&mut tkhd, 1);
        u32b(&mut tkhd, 0);
        u32b(&mut tkhd, dur32);
        tkhd.extend_from_slice(&[0; 8]);
        tkhd.extend_from_slice(&[0, 0, 0, 0]); // layer, alternate group
        tkhd.extend_from_slice(&0x0100u16.to_be_bytes());
        tkhd.extend_from_slice(&[0, 0]);
        matrix(&mut tkhd);
        u32b(&mut tkhd, 0);
        u32b(&mut tkhd, 0);

        let mut mdhd = Vec::new();
        full(&mut mdhd, 0, 0);
        u32b(&mut mdhd, now);
        u32b(&mut mdhd, now);
        u32b(&mut mdhd, rate);
        u32b(&mut mdhd, dur32);
        mdhd.extend_from_slice(&0x55C4u16.to_be_bytes()); // 'und'
        mdhd.extend_from_slice(&[0, 0]);

        let mut hdlr = Vec::new();
        full(&mut hdlr, 0, 0);
        u32b(&mut hdlr, 0);
        hdlr.extend_from_slice(b"soun");
        hdlr.extend_from_slice(&[0; 12]);
        hdlr.extend_from_slice(b"SoundHandler\0");

        let mut smhd = Vec::new();
        full(&mut smhd, 0, 0);
        u32b(&mut smhd, 0);

        let mut url = Vec::new();
        full(&mut url, 0, 1);
        let mut dref = Vec::new();
        full(&mut dref, 0, 0);
        u32b(&mut dref, 1);
        bx(&mut dref, b"url ", &url);
        let mut dinf = Vec::new();
        bx(&mut dinf, b"dref", &dref);

        let stbl = self.stbl(t, data_start, co64);
        let mut minf = Vec::new();
        bx(&mut minf, b"smhd", &smhd);
        bx(&mut minf, b"dinf", &dinf);
        bx(&mut minf, b"stbl", &stbl);

        let mut mdia = Vec::new();
        bx(&mut mdia, b"mdhd", &mdhd);
        bx(&mut mdia, b"hdlr", &hdlr);
        bx(&mut mdia, b"minf", &minf);

        let mut trak = Vec::new();
        bx(&mut trak, b"tkhd", &tkhd);
        bx(&mut trak, b"mdia", &mdia);

        let mut moov = Vec::new();
        bx(&mut moov, b"mvhd", &mvhd);
        bx(&mut moov, b"trak", &trak);
        if let Some(u) = udta {
            moov.extend_from_slice(u);
        }
        let mut out = Vec::new();
        bx(&mut out, b"moov", &moov);
        out
    }

    fn stbl(&self, t: &TrackInfo, data_start: u64, co64: bool) -> Vec<u8> {
        // stsd
        let mut entry = Vec::new();
        entry.extend_from_slice(&[0; 6]);
        entry.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
        entry.extend_from_slice(&[0; 8]);
        entry.extend_from_slice(&t.channels.to_be_bytes());
        let (fourcc, sample_size) = match &t.entry {
            SampleEntry::Alac { bits, .. } => (b"alac", *bits),
            SampleEntry::Aac { .. } => (b"mp4a", 16),
        };
        entry.extend_from_slice(&sample_size.to_be_bytes());
        entry.extend_from_slice(&[0; 4]);
        let r16 = if t.sample_rate <= 0xffff { t.sample_rate << 16 } else { 0 };
        u32b(&mut entry, r16);
        match &t.entry {
            SampleEntry::Alac { cookie, .. } => {
                let mut a = Vec::new();
                full(&mut a, 0, 0);
                a.extend_from_slice(cookie);
                bx(&mut entry, b"alac", &a);
            }
            SampleEntry::Aac { asc, max_bitrate, avg_bitrate, buffer_size } => {
                let esds = esds(asc, *max_bitrate, *avg_bitrate, *buffer_size);
                bx(&mut entry, b"esds", &esds);
            }
        }
        let mut stsd = Vec::new();
        full(&mut stsd, 0, 0);
        u32b(&mut stsd, 1);
        bx(&mut stsd, fourcc, &entry);

        // stts (run-length of durations)
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for &d in &self.durations {
            match runs.last_mut() {
                Some((c, dd)) if *dd == d => *c += 1,
                _ => runs.push((1, d)),
            }
        }
        let mut stts = Vec::new();
        full(&mut stts, 0, 0);
        u32b(&mut stts, runs.len() as u32);
        for (c, d) in runs {
            u32b(&mut stts, c);
            u32b(&mut stts, d);
        }

        // chunks
        let n = self.sizes.len() as u32;
        let chunks = n.div_ceil(CHUNK_PACKETS);
        let mut stsc = Vec::new();
        full(&mut stsc, 0, 0);
        let last = n - (chunks.saturating_sub(1)) * CHUNK_PACKETS;
        let mut entries = Vec::new();
        if chunks > 0 {
            entries.push((1, if chunks == 1 { last } else { CHUNK_PACKETS }));
            if chunks > 1 && last != CHUNK_PACKETS {
                entries.push((chunks, last));
            }
        }
        u32b(&mut stsc, entries.len() as u32);
        for (first, spc) in entries {
            u32b(&mut stsc, first);
            u32b(&mut stsc, spc);
            u32b(&mut stsc, 1);
        }

        let mut stsz = Vec::new();
        full(&mut stsz, 0, 0);
        u32b(&mut stsz, 0);
        u32b(&mut stsz, n);
        for &s in &self.sizes {
            u32b(&mut stsz, s);
        }

        let mut stco = Vec::new();
        full(&mut stco, 0, 0);
        u32b(&mut stco, chunks);
        let mut off = data_start;
        for (i, &s) in self.sizes.iter().enumerate() {
            if (i as u32).is_multiple_of(CHUNK_PACKETS) {
                if co64 {
                    stco.extend_from_slice(&off.to_be_bytes());
                } else {
                    u32b(&mut stco, off as u32);
                }
            }
            off += s as u64;
        }

        let mut stbl = Vec::new();
        bx(&mut stbl, b"stsd", &stsd);
        bx(&mut stbl, b"stts", &stts);
        bx(&mut stbl, b"stsc", &stsc);
        bx(&mut stbl, b"stsz", &stsz);
        bx(&mut stbl, if co64 { b"co64" } else { b"stco" }, &stco);
        stbl
    }
}

impl Drop for Mp4Writer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.spill_path);
    }
}

fn ftyp() -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(b"M4A ");
    u32b(&mut p, 0);
    p.extend_from_slice(b"M4A mp42isom");
    p.extend_from_slice(&[0; 4]);
    let mut out = Vec::new();
    bx(&mut out, b"ftyp", &p);
    out
}

fn esds(asc: &[u8], max_br: u32, avg_br: u32, buf: u32) -> Vec<u8> {
    fn desc(out: &mut Vec<u8>, tag: u8, body: &[u8]) {
        out.push(tag);
        // 4-byte expandable length, as common encoders write it.
        let l = body.len() as u32;
        out.extend_from_slice(&[0x80 | (l >> 21) as u8 & 0x7f, 0x80 | (l >> 14) as u8 & 0x7f, 0x80 | (l >> 7) as u8 & 0x7f, l as u8 & 0x7f]);
        out.extend_from_slice(body);
    }
    let mut dsi = Vec::new();
    desc(&mut dsi, 0x05, asc);
    let mut dcd = vec![0x40, 0x15];
    dcd.extend_from_slice(&buf.min(0xff_ffff).to_be_bytes()[1..]);
    dcd.extend_from_slice(&max_br.to_be_bytes());
    dcd.extend_from_slice(&avg_br.to_be_bytes());
    dcd.extend_from_slice(&dsi);
    let mut es = vec![0, 0, 0]; // ES_ID, flags
    desc(&mut es, 0x04, &dcd);
    let mut sl = Vec::new();
    desc(&mut sl, 0x06, &[0x02]);
    es.extend_from_slice(&sl);
    let mut out = Vec::new();
    full(&mut out, 0, 0);
    desc(&mut out, 0x03, &es);
    out
}

pub(crate) fn bx(out: &mut Vec<u8>, fourcc: &[u8; 4], body: &[u8]) {
    u32b(out, (body.len() + 8) as u32);
    out.extend_from_slice(fourcc);
    out.extend_from_slice(body);
}

fn full(out: &mut Vec<u8>, version: u8, flags: u32) {
    out.push(version);
    out.extend_from_slice(&flags.to_be_bytes()[1..]);
}

fn u32b(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn matrix(out: &mut Vec<u8>) {
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        u32b(out, v);
    }
}

/// Seconds since 1904-01-01 (wraps in 2040, as every v0 MP4 does).
fn mac_time() -> u32 {
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    (unix + 2_082_844_800) as u32
}
