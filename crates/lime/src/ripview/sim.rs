//! Simulated drive for the CD import view (demo / screenshots, no real
//! drive touched): full-length showcase discs whose audio is generated on
//! the fly (nothing stored), with scratches (flaky sectors read back with
//! or without C2, unreadable sectors), a hidden track, pre-emphasis, ISRCs,
//! an MCN and CD-Text, read at a CAV-like speed that grows with the radius.
//!
//! It wraps [`lime_rip::sim::SimulatedDrive`] (sub-channel, faults, offset,
//! cache) over a disc whose stored audio is empty (silence): the generated
//! audio is XOR-ed over what the inner drive returns, so the inner drive's
//! corruption shows up on top of it. Online lookups are answered from
//! responses built here ([`http_get`]): AccurateRip (two pressings with the
//! discs' real checksums), CTDB, MusicBrainz releases with generated covers
//! and the drive offset table.

use lime_rip::checksum::TrackChecksummer;
use lime_rip::drive::{AudioRead, CdDrive, DriveCapabilities, DriveError, DriveInfo, ReadSpeed};
use lime_rip::sim::{SectorFault, SimConfig, SimDisc, SimulatedDrive};
use lime_rip::toc::{Toc, TocTrack};
use lime_rip::verify::accuraterip::{self, ArChunk, ArTrackEntry};
use lime_rip::verify::ctdb::{self, CtdbDiscCrc};
use lime_rip::verify::musicbrainz;
use lime_rip::verify::HttpResponse;
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// The simulated drive's read offset (samples).
pub const SIM_OFFSET: i32 = 6;
pub const SIM_VENDOR: &str = "LIMESIM";
pub const SIM_PRODUCT: &str = "Showcase DVD-RW";
const SPS: i64 = 588;

/// A demo album.
pub struct Album {
    pub title: &'static str,
    pub artist: &'static str,
    pub year: u32,
    pub label: &'static str,
    pub catno: &'static str,
    /// (title, artist ("" = album artist), seconds)
    pub tracks: &'static [(&'static str, &'static str, u32)],
    /// Hidden track one audio (seconds before track 1).
    pub htoa: u32,
    /// Tracks recorded with pre-emphasis.
    pub pre_emphasis: &'static [u8],
    /// (track, seconds into it, sectors, kind: 0 flaky+C2, 1 flaky, 2 unreadable)
    pub scratches: &'static [(u8, f32, i32, u8)],
    /// Cover palette (two RGB colours) and pattern.
    pub colors: [[u8; 3]; 2],
    pub pattern: u8,
    /// Extra MusicBrainz editions (disambiguation, country, year, label, disc, discs).
    pub editions: &'static [(&'static str, &'static str, u32, &'static str, u32, u32)],
}

pub static ALBUMS: [Album; 2] = [
    Album {
        title: "Midnight Static",
        artist: "The Lime Ensemble",
        year: 2026,
        label: "Lime Records",
        catno: "LIME-013",
        tracks: &[
            ("Carrier Wave", "", 214),
            ("Phosphor", "", 187),
            ("Neon Rain", "", 243),
            ("Analog Heart", "", 198),
            ("Signal / Noise", "", 226),
            ("Afterglow", "", 252),
            ("Static Bloom", "", 201),
            ("Night Bus", "", 189),
            ("Cathode Lullaby", "", 236),
            ("Lowlight", "", 174),
            ("Wavelength", "", 207),
            ("The Last Broadcast", "", 287),
        ],
        htoa: 32,
        pre_emphasis: &[4],
        scratches: &[(3, 62.0, 3, 0), (6, 134.0, 7, 1), (9, 134.0, 2, 2), (11, 41.0, 2, 0)],
        colors: [[12, 34, 46], [158, 240, 26]],
        pattern: 0,
        editions: &[("", "XE", 2026, "Lime Records", 1, 1), ("deluxe edition", "GB", 2027, "Demo Label", 1, 2), ("Japan edition", "JP", 2026, "Lime Records Japan", 1, 1)],
    },
    Album {
        title: "Glass Harbour",
        artist: "Various Artists",
        year: 2025,
        label: "Tidewater",
        catno: "TIDE-7",
        tracks: &[
            ("Harbour Lights", "Mara Quinn", 231),
            ("Paper Boats", "The Shoals", 198),
            ("Saltwater Radio", "Juno Park", 254),
            ("Low Tide", "Mara Quinn", 212),
            ("Lighthouse Keeper", "Elias Ward", 276),
            ("Glass Floats", "The Shoals", 189),
            ("Undertow", "Kestrel", 241),
            ("Fog Signal", "Juno Park", 203),
            ("Home Port", "Elias Ward", 298),
        ],
        htoa: 0,
        pre_emphasis: &[],
        scratches: &[],
        colors: [[44, 20, 8], [246, 150, 60]],
        pattern: 1,
        editions: &[("", "GB", 2025, "Tidewater", 1, 1)],
    },
];

// ---------------------------------------------------------------- tray --

struct Bay {
    loaded: Option<usize>,
    next: usize,
}

static BAY: Mutex<Bay> = Mutex::new(Bay { loaded: Some(0), next: 1 });

fn bay() -> std::sync::MutexGuard<'static, Bay> {
    BAY.lock().unwrap_or_else(|e| e.into_inner())
}

/// The album in the simulated tray.
pub fn loaded() -> Option<usize> {
    bay().loaded
}

pub fn eject() {
    bay().loaded = None;
}

/// Put demo disc `a` in (debug hooks).
pub fn load(a: usize) {
    let mut b = bay();
    b.loaded = Some(a % ALBUMS.len());
    b.next = a + 1;
}

/// Put the next demo disc in (returns it).
pub fn insert_next() -> usize {
    let mut b = bay();
    let a = b.next % ALBUMS.len();
    b.loaded = Some(a);
    b.next = a + 1;
    a
}

/// Speed-up of the simulated drive (`LIME_RIP_SIM_ACCEL`, default 2).
pub fn accel() -> f32 {
    std::env::var("LIME_RIP_SIM_ACCEL").ok().and_then(|v| v.parse::<f32>().ok()).filter(|v| *v > 0.0).unwrap_or(2.0)
}

pub fn drive_info() -> DriveInfo {
    let mut i = SimConfig::default().info;
    i.vendor = SIM_VENDOR.into();
    i.product = SIM_PRODUCT.into();
    i.revision = "1.02".into();
    i.path = "sim:showcase".into();
    i
}

// ------------------------------------------------------------------ toc --

/// TOC of an album: 2 s lead-in pre-gap, HTOA before track 1, 2 s gaps.
pub fn toc(a: &Album) -> Toc {
    let mut lba = 0i32;
    let mut tracks = Vec::new();
    lba += a.htoa as i32 * 75;
    for (i, t) in a.tracks.iter().enumerate() {
        let n = i as u8 + 1;
        let mut tt = TocTrack::audio(n, lba);
        tt.pre_emphasis = a.pre_emphasis.contains(&n);
        tracks.push(tt);
        lba += t.2 as i32 * 75 + if i + 1 < a.tracks.len() { 150 } else { 0 };
    }
    Toc::new(tracks, lba).expect("valid showcase TOC")
}

fn track_starts(toc: &Toc) -> Vec<i32> {
    toc.tracks.iter().map(|t| t.start).collect()
}

// ---------------------------------------------------------------- audio --

fn sine() -> &'static [i32; 4096] {
    static T: OnceLock<[i32; 4096]> = OnceLock::new();
    T.get_or_init(|| std::array::from_fn(|i| ((i as f64 / 4096.0 * std::f64::consts::TAU).sin() * 32767.0) as i32))
}

/// Generated audio of `album` from absolute sample `first` into `out`
/// (interleaved 16-bit stereo, little endian), XOR-ed over its contents.
fn fill(album: usize, starts: &[i32], leadout: i32, first: i64, out: &mut [u8]) {
    let tab = sine();
    let n = out.len() / 4;
    let mut i = 0usize;
    while i < n {
        let pos = first + i as i64;
        let lba = pos.div_euclid(SPS) as i32;
        let run = ((SPS - pos.rem_euclid(SPS)) as usize).min(n - i);
        if lba < 0 || lba >= leadout {
            i += run;
            continue;
        }
        // Track index (0 = hidden track / before track 1).
        let k = starts.partition_point(|&s| s <= lba);
        // Silent 2 s gaps before tracks 2.. (the last 150 sectors of the
        // previous track are its pre-gap).
        let gap = k < starts.len() && k > 0 && starts[k] - lba <= 150 && starts[k] - lba > 0;
        let seed = (album as u64 * 31 + k as u64 * 7 + 3) % 97;
        let f1 = 110 + seed * 3;
        let f2 = f1 * 3 / 2 + (k as u64 % 4) * 5;
        let amp = if gap { 0 } else { 2600 + (seed as i32 % 5) * 400 };
        for j in 0..run {
            let p = (pos + j as i64) as u64;
            let a = tab[((p * f1 * 4096 / 44_100) & 4095) as usize];
            let b = tab[((p * f2 * 4096 / 44_100) & 4095) as usize];
            let trem = tab[((p * 4096 / 88_200) & 4095) as usize];
            let h = p.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 59;
            let base = ((a * amp) >> 15) + ((b * amp) >> 16);
            let l = base + ((trem * amp) >> 18) + h as i32 - 15;
            let r = base - ((trem * amp) >> 18) - h as i32 + 15;
            let (l, r) = if amp == 0 { (0, 0) } else { (l, r) };
            let o = (i + j) * 4;
            let lb = (l as i16).to_le_bytes();
            let rb = (r as i16).to_le_bytes();
            out[o] ^= lb[0];
            out[o + 1] ^= lb[1];
            out[o + 2] ^= rb[0];
            out[o + 3] ^= rb[1];
        }
        i += run;
    }
}

// ---------------------------------------------------------------- drive --

/// The simulated drive with album `album` in it.
pub struct ShowcaseDrive {
    inner: SimulatedDrive,
    album: usize,
    starts: Vec<i32>,
    leadout: i32,
    accel: f32,
    debt: f64,
}

pub fn drive(album: usize) -> ShowcaseDrive {
    let a = &ALBUMS[album];
    let toc = toc(a);
    // A tiny generated disc stands in for the struct (its fields are pub):
    // the TOC is swapped in and the stored audio dropped (silence).
    let mut d = SimDisc::generated(Toc::new(vec![TocTrack::audio(1, 0)], 1).expect("toc"), 1);
    d.audio = Vec::new();
    d.toc = toc.clone();
    d.mcn = Some(format!("07314523456{:02}", 70 + album));
    for t in toc.tracks.iter().skip(1) {
        d.pregaps.insert(t.number, t.start - 150);
    }
    for (i, _) in a.tracks.iter().enumerate() {
        if i % 3 != 2 {
            d.isrc.insert(i as u8 + 1, format!("GBLME26{:05}", album * 100 + i + 1));
        }
    }
    let titles: Vec<&str> = std::iter::once(a.title).chain(a.tracks.iter().map(|t| t.0)).collect();
    let artists: Vec<&str> = std::iter::once(a.artist).chain(a.tracks.iter().map(|t| if t.1.is_empty() { a.artist } else { t.1 })).collect();
    d.cd_text = Some(lime_rip::cdtext::build(&[(0x80, titles), (0x81, artists)]));
    let mut faults = BTreeMap::new();
    for &(t, at, n, kind) in a.scratches {
        let Some(tt) = toc.track(t) else { continue };
        let l0 = tt.start + (at * 75.0) as i32;
        for k in 0..n {
            let f = match kind {
                0 => SectorFault::Flaky { error_probability: 0.55, c2: true },
                1 => SectorFault::Flaky { error_probability: 0.45, c2: false },
                _ => SectorFault::Unreadable,
            };
            faults.insert(l0 + k * 3, f);
        }
    }
    let cfg = SimConfig {
        info: drive_info(),
        read_offset: SIM_OFFSET,
        can_overread_leadin: false,
        can_overread_leadout: false,
        cache_sectors: 0,
        c2_supported: true,
        faults,
        seed: 7 + album as u64,
        ..Default::default()
    };
    ShowcaseDrive {
        inner: SimulatedDrive::new(d, cfg),
        album,
        starts: track_starts(&toc),
        leadout: toc.leadout,
        accel: accel(),
        debt: 0.0,
    }
}

/// Virtual read speed (× realtime) at `lba`: constant angular velocity, so
/// the speed grows with the radius (20× inside, 48× at the rim).
pub fn cav_speed(lba: i32) -> f32 {
    48.0 * super::model::lba_radius(lba) / super::model::lba_radius(74 * 60 * 75)
}

impl ShowcaseDrive {
    fn pace(&mut self, secs: f64) {
        self.debt += secs / self.accel as f64;
        if self.debt > 0.004 {
            std::thread::sleep(Duration::from_secs_f64(self.debt));
            self.debt = 0.0;
        }
    }
}

impl CdDrive for ShowcaseDrive {
    fn info(&self) -> DriveInfo {
        self.inner.info()
    }
    fn capabilities(&mut self) -> Result<DriveCapabilities, DriveError> {
        self.inner.capabilities()
    }
    fn read_toc(&mut self) -> Result<Toc, DriveError> {
        self.pace(0.35);
        self.inner.read_toc()
    }
    fn read_audio(&mut self, lba: i32, count: u32, with_c2: bool) -> Result<AudioRead, DriveError> {
        let speed = cav_speed(lba).max(1.0) as f64;
        // `LIME_RIP_SIM_FAIL=N`: the disc "disappears" at track N (failed rips).
        let fail = std::env::var("LIME_RIP_SIM_FAIL").ok().and_then(|v| v.parse::<usize>().ok());
        if let Some(t) = fail.and_then(|n| self.starts.get(n.saturating_sub(1))) {
            if lba >= *t {
                return Err(DriveError::NoDisc);
            }
        }
        match self.inner.read_audio(lba, count, with_c2) {
            Ok(mut r) => {
                fill(self.album, &self.starts, self.leadout, lba as i64 * SPS - SIM_OFFSET as i64, &mut r.data);
                self.pace(count as f64 / (75.0 * speed));
                Ok(r)
            }
            Err(e) => {
                // A drive struggling with a bad spot is slow.
                self.pace(0.03);
                Err(e)
            }
        }
    }
    fn read_q(&mut self, lba: i32) -> Result<[u8; 12], DriveError> {
        self.inner.read_q(lba)
    }
    fn read_mcn(&mut self) -> Result<Option<String>, DriveError> {
        self.inner.read_mcn()
    }
    fn read_isrc(&mut self, track: u8) -> Result<Option<String>, DriveError> {
        self.inner.read_isrc(track)
    }
    fn read_cd_text(&mut self) -> Result<Option<Vec<u8>>, DriveError> {
        self.inner.read_cd_text()
    }
    fn flush_cache(&mut self, lba: i32) -> Result<(), DriveError> {
        self.inner.flush_cache(lba)
    }
    fn set_read_speed(&mut self, speed: ReadSpeed) -> Result<(), DriveError> {
        self.inner.set_read_speed(speed)
    }
    fn eject(&mut self) -> Result<(), DriveError> {
        eject();
        self.inner.eject()
    }
}

// --------------------------------------------------------------- online --

struct Sums {
    ar: Vec<(u32, u32)>,
    ctdb: u32,
    ctdb_tracks: Vec<u32>,
}

/// True checksums of an album's tracks (computed once, ~1 s).
fn sums(album: usize) -> &'static Sums {
    static S: [OnceLock<Sums>; 2] = [OnceLock::new(), OnceLock::new()];
    S[album].get_or_init(|| {
        let a = &ALBUMS[album];
        let toc = toc(a);
        let starts = track_starts(&toc);
        let audio: Vec<_> = toc.audio_tracks().cloned().collect();
        let first = audio.first().map(|t| t.start as i64).unwrap_or(0) * SPS;
        let total = toc.leadout as i64 * SPS - first;
        let tstarts: Vec<u64> = audio.iter().map(|t| (t.start as i64 * SPS - first) as u64).collect();
        let mut cd = CtdbDiscCrc::with_tracks(total as u64, &tstarts);
        let mut ar = Vec::new();
        let mut buf = vec![0u8; 588 * 4 * 64];
        for t in &audio {
            let (s, e) = (t.start as i64 * SPS, toc.track_end(t.number).unwrap_or(toc.leadout) as i64 * SPS);
            let mut c = TrackChecksummer::new((e - s) as u64, toc.is_first_audio(t.number), toc.is_last_audio(t.number));
            let mut p = s;
            while p < e {
                let n = ((e - p) as usize).min(buf.len() / 4);
                let b = &mut buf[..n * 4];
                b.fill(0);
                fill(album, &starts, toc.leadout, p, b);
                c.update(b);
                cd.update(b);
                p += n as i64;
            }
            let f = c.finish();
            ar.push((f.accuraterip_v1, f.accuraterip_offset_crc.unwrap_or(0)));
        }
        Sums { ar, ctdb: cd.finish(), ctdb_tracks: cd.track_crcs() }
    })
}

fn release_id(album: usize, ed: usize) -> String {
    format!("5c1d0a7e-{album:04}-4e2b-9b8e-d3e0a0c0de{ed:02}")
}

/// Recorded responses for the showcase disc of `album` (`info` = its
/// inspected disc). Unknown URLs fail like an unreachable host.
pub fn http_get(album: usize, info: &lime_rip::session::DiscInfo) -> impl Fn(&str) -> Result<HttpResponse, String> {
    let a = &ALBUMS[album];
    let s = sums(album);
    let ids = &info.ids.accuraterip;
    let n = s.ar.len();
    let conf1: Vec<u8> = (0..n).map(|i| (174 - (i as i32 * 7 % 23)).clamp(1, 200) as u8).collect();
    let conf2: Vec<u8> = (0..n).map(|i| (12 - (i as i32 % 4)).max(1) as u8).collect();
    let chunk = |conf: &[u8], salt: u32| ArChunk {
        id1: ids.id1,
        id2: ids.id2,
        id3: ids.id3,
        tracks: s.ar.iter().zip(conf).map(|(c, &k)| ArTrackEntry { confidence: k, crc: c.0 ^ salt, offset_crc: c.1 ^ salt }).collect(),
    };
    let ar_body = accuraterip::encode_response(&[chunk(&conf1, 0), chunk(&conf2, 0x5a5a_0001)]);
    let toc_s = ctdb::toc_string(&info.toc);
    let tcrcs: Vec<String> = s.ctdb_tracks.iter().map(|x| format!("{x:08x}")).collect();
    let rid0 = release_id(album, 0);
    let ctdb_xml = format!(
        r#"<ctdb xmlns="http://db.cuetools.net/ns/mmd-1.0#"><entry confidence="41" crc32="{:08x}" id="9{album}01" npar="8" stride="5880" toc="{toc_s}" trackcrcs="{}" /><metadata source="musicbrainz" id="{rid0}" artist="{}" album="{}" year="{}"><label name="{}" catno="{}" /></metadata></ctdb>"#,
        s.ctdb,
        tcrcs.join(" "),
        a.artist,
        a.title,
        a.year,
        a.label,
        a.catno
    );
    let comp = a.tracks.iter().any(|t| !t.1.is_empty());
    let releases: Vec<serde_json::Value> = a
        .editions
        .iter()
        .enumerate()
        .map(|(e, ed)| {
            let suffix = if ed.0 == "deluxe edition" { " (Remastered)" } else { "" };
            let tracks: Vec<serde_json::Value> = a
                .tracks
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let mut v = serde_json::json!({"position": i + 1, "title": format!("{}{}", t.0, suffix), "length": t.2 as u64 * 1000});
                    if comp {
                        v["artist-credit"] = serde_json::json!([{"name": t.1, "joinphrase": ""}]);
                    }
                    v
                })
                .collect();
            let mut media = vec![serde_json::json!({"position": ed.4, "format": "CD", "track-count": a.tracks.len(), "discs": [{"id": info.ids.musicbrainz}], "tracks": tracks})];
            if ed.5 > 1 {
                media.push(serde_json::json!({"position": 2, "format": "CD", "track-count": 3, "tracks": [{"position":1,"title":"Live I"},{"position":2,"title":"Live II"},{"position":3,"title":"Live III"}]}));
            }
            serde_json::json!({
                "id": release_id(album, e), "title": a.title, "date": ed.2.to_string(), "country": ed.1, "status": "Official",
                "disambiguation": ed.0, "barcode": format!("0731452{:06}", album * 10 + e),
                "artist-credit": [{"name": a.artist, "joinphrase": ""}],
                "label-info": [{"catalog-number": format!("{}{}", a.catno, if e > 0 { format!("/{}", e + 1) } else { String::new() }), "label": {"name": ed.3}}],
                "release-group": {"id": format!("5c1d0a7e-{album:04}-4e2b-9b8e-d3e0a0c0de99"), "first-release-date": a.year.to_string()},
                "cover-art-archive": {"front": true},
                "media": media,
            })
        })
        .collect();
    let mb_json = serde_json::json!({ "releases": releases }).to_string();
    let offsets = {
        let mut b = Vec::new();
        for (name, off, subs) in [("HL-DT-ST - BD-RE  BP60NB10".to_string(), 6i16, 255u32), (info.drive.display_name(), SIM_OFFSET as i16, 1342)] {
            b.extend_from_slice(&off.to_le_bytes());
            let mut nm = [0u8; 33];
            for (i, c) in name.bytes().take(32).enumerate() {
                nm[i] = c;
            }
            b.extend_from_slice(&nm);
            b.extend_from_slice(&subs.to_le_bytes());
            b.extend_from_slice(&[0u8; 30]);
        }
        b
    };
    let covers: Vec<(String, usize)> = (0..a.editions.len()).map(|e| (musicbrainz::front_cover_url(&release_id(album, e)), e)).collect();
    let urls = (info.ids.accuraterip.url(), ctdb::lookup_url(&info.toc, "default", false), musicbrainz::lookup_url(&info.toc));
    let slow = std::env::var("LIME_RIP_SIM_NET_MS").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(350);
    move |u: &str| {
        std::thread::sleep(Duration::from_millis(slow));
        let ok = |b: Vec<u8>| Ok(HttpResponse { status: 200, body: b });
        if u == urls.0 {
            ok(ar_body.clone())
        } else if u == urls.1 {
            ok(ctdb_xml.clone().into_bytes())
        } else if u == urls.2 {
            ok(mb_json.clone().into_bytes())
        } else if u == accuraterip::AR_DRIVE_OFFSETS_URL {
            ok(offsets.clone())
        } else if let Some((_, e)) = covers.iter().find(|c| c.0 == u) {
            ok(cover_png(album, *e))
        } else {
            Err(format!("simulated network: no response for {u}"))
        }
    }
}

// ---------------------------------------------------------------- cover --

/// A generated cover (PNG) for album `album`, edition `ed`.
pub fn cover_png(album: usize, ed: usize) -> Vec<u8> {
    let (w, h) = (360usize, 360usize);
    let a = &ALBUMS[album];
    let mut rgb = vec![0u8; w * h * 3];
    let [c0, c1] = a.colors;
    let hue_shift = ed as f32 * 0.35;
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
            let mut v = [0f32; 3];
            match a.pattern {
                0 => {
                    // Deep gradient with glowing concentric rings off-centre
                    // and fine scanlines.
                    let (dx, dy) = (fx - 0.62, fy - 0.42);
                    let d = (dx * dx + dy * dy).sqrt();
                    let ring = ((d * 46.0).sin() * 0.5 + 0.5).powf(14.0) * (1.0 - d * 1.3).max(0.0);
                    let glow = (-d * d * 9.0).exp();
                    for (k, vk) in v.iter_mut().enumerate() {
                        let base = c0[k] as f32 * (1.0 - fy * 0.6);
                        let acc = c1[k] as f32;
                        *vk = base + acc * (ring * 0.9 + glow * 0.22);
                    }
                    if y % 3 == 0 {
                        v = v.map(|c| c * 0.86);
                    }
                    if ed > 0 {
                        v = [v[1] * (1.0 - hue_shift) + v[2] * hue_shift, v[0], v[2] * (1.0 - hue_shift) + v[1] * hue_shift];
                    }
                }
                _ => {
                    // Sunset bands over a dark sea with a reflected sun.
                    let horizon = 0.62;
                    let sun = ((fx - 0.5).powi(2) + ((fy - 0.5) * 1.1).powi(2)).sqrt();
                    for (k, vk) in v.iter_mut().enumerate() {
                        let sky = c0[k] as f32 + (c1[k] as f32 - c0[k] as f32) * (1.0 - (fy / horizon).min(1.0)).powf(0.8);
                        *vk = if fy < horizon { sky } else { c0[k] as f32 * 0.7 + 18.0 * ((fy * 90.0).sin() * 0.5 + 0.5) };
                        if sun < 0.16 && fy < horizon {
                            *vk = 255.0 * 0.96 - (c0[k] as f32) * 0.2;
                        }
                        if fy >= horizon && (fx - 0.5).abs() < 0.12 * (1.0 - (fy - horizon) * 1.5) && ((fy * 120.0).sin() > 0.2) {
                            *vk = *vk * 0.4 + c1[k] as f32 * 0.9;
                        }
                    }
                }
            }
            let o = (y * w + x) * 3;
            for k in 0..3 {
                rgb[o + k] = v[k].clamp(0.0, 255.0) as u8;
            }
        }
    }
    png(w as u32, h as u32, &rgb)
}

/// Minimal PNG encoder (RGB, stored deflate blocks).
pub fn png(w: u32, h: u32, rgb: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((w as usize * 3 + 1) * h as usize);
    for row in rgb.chunks_exact(w as usize * 3) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let mut chunks = raw.chunks(65_535).peekable();
    while let Some(c) = chunks.next() {
        z.push(if chunks.peek().is_none() { 1 } else { 0 });
        let n = c.len() as u16;
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&(!n).to_le_bytes());
        z.extend_from_slice(c);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65_521;
        b = (b + a) % 65_521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut chunk = |ty: &[u8; 4], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = ty.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&lime_rip::checksum::crc32(&body).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_decodes() {
        let p = cover_png(1, 0);
        let img = lime_art::decode(&p).expect("decodes");
        assert_eq!((img.width, img.height), (360, 360));
    }

    #[test]
    fn showcase_disc_reads_and_verifies() {
        std::env::set_var("LIME_RIP_SIM_ACCEL", "100000");
        std::env::set_var("LIME_RIP_SIM_NET_MS", "0");
        let s = lime_ops::rip::inspect(drive(1)).expect("inspect");
        let info = s.info().clone();
        assert_eq!(info.toc.audio_track_count(), 9);
        let get = http_get(1, &info);
        let r = lime_rip::online::lookup_all_with(&info, &lime_rip::OnlineOptions::all(), &get);
        assert!(lime_ops::rip::ar_chunks(&r).is_some(), "{:?}", r.accuraterip);
        assert_eq!(lime_ops::rip::mb_releases(&r).len(), 1);
        assert_eq!(lime_ops::rip::offset_suggestion(&r).map(|x| x.0), Some(SIM_OFFSET));
        assert!(r.cover_art.is_some());
    }

    #[test]
    fn geometry_of_the_showcase_toc() {
        let t = toc(&ALBUMS[0]);
        assert_eq!(t.tracks[0].start, 32 * 75, "hidden track one audio");
        assert!(t.tracks[3].pre_emphasis);
        assert!(t.leadout > 40 * 60 * 75);
    }
}
