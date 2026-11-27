//! Debug only (`LIME_SLSK_MOCK=1`): an in-process, loopback-only mock
//! Soulseek server (the same behaviour as `crates/lime-slsk/tests/common`)
//! plus a few mock users sharing generated FLAC albums, so the whole flow —
//! agreement, login, search, results, download, import — runs without the
//! real network. Nothing here ever connects outside 127.0.0.1.

use lime_rip::encode::{EncoderFactory, FlacFormat, TrackTags};
use lime_slsk::proto::server::md5_hex;
use lime_slsk::proto::{DistribMessage, FromServer, ToServer};
use lime_slsk::wire::read_frame;
use lime_slsk::{Client, ClientConfig, Password, ShareConfig, SharedFolder};
use std::collections::HashMap;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub fn enabled() -> bool {
    std::env::var("LIME_SLSK_MOCK").is_ok_and(|v| v == "1")
}

struct MockUser {
    writer: TcpStream,
    wait_port: u32,
}

#[derive(Default)]
struct MockState {
    users: HashMap<String, MockUser>,
}

#[derive(Clone)]
pub(crate) struct MockServer {
    pub(crate) addr: SocketAddr,
    state: Arc<Mutex<MockState>>,
}

impl MockServer {
    pub(crate) fn start() -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let s = MockServer { addr, state: Arc::new(Mutex::new(MockState::default())) };
        let me = s.clone();
        std::thread::Builder::new().name("slsk mock server".into()).spawn(move || {
            for stream in listener.incoming().flatten() {
                let me = me.clone();
                std::thread::spawn(move || me.session(stream));
            }
        })?;
        Ok(s)
    }

    /// Tests: the listen port a logged-in user announced.
    #[cfg(test)]
    pub(crate) fn wait_port(&self, user: &str) -> Option<u32> {
        self.state.lock().unwrap().users.get(user).map(|u| u.wait_port)
    }

    fn session(&self, mut stream: TcpStream) {
        let mut me = String::new();
        while let Ok(content) = read_frame(&mut stream, 1 << 24) {
            let Ok(msg) = ToServer::decode(&content) else { continue };
            let mut st = self.state.lock().unwrap();
            match msg {
                ToServer::Login { username, password, .. } => {
                    me = username.clone();
                    let _ = stream.write_all(
                        &FromServer::LoginSuccess { greeting: "Lime mock server (loopback only)".into(), own_ip: Ipv4Addr::LOCALHOST, password_md5: md5_hex(password.as_bytes()), supporter: false }.encode(),
                    );
                    // wish: a short wishlist interval so the wishlist can be
                    // watched at work (LIME_SLSK_MOCK_WISH seconds, default 20).
                    let wish = std::env::var("LIME_SLSK_MOCK_WISH").ok().and_then(|v| v.parse().ok()).unwrap_or(20u32);
                    let _ = stream.write_all(&FromServer::WishlistInterval(wish).encode());
                    if let Ok(w) = stream.try_clone() {
                        st.users.insert(username, MockUser { writer: w, wait_port: 0 });
                    }
                }
                ToServer::SetWaitPort { port } => {
                    if let Some(u) = st.users.get_mut(&me) {
                        u.wait_port = port;
                    }
                }
                ToServer::GetPeerAddress { username } => {
                    let (ip, port) = match st.users.get(&username) {
                        Some(u) => (Ipv4Addr::LOCALHOST, u.wait_port),
                        None => (Ipv4Addr::UNSPECIFIED, 0),
                    };
                    let _ = stream.write_all(&FromServer::GetPeerAddress { username, ip, port, obfuscation_type: 0, obfuscated_port: 0 }.encode());
                }
                ToServer::ConnectToPeer { token, username, conn_type } => {
                    let my_port = st.users.get(&me).map(|u| u.wait_port).unwrap_or(0);
                    match st.users.get_mut(&username) {
                        Some(target) => {
                            let _ = target.writer.write_all(
                                &FromServer::ConnectToPeer { username: me.clone(), conn_type, ip: Ipv4Addr::LOCALHOST, port: my_port, token, privileged: false, obfuscation_type: 0, obfuscated_port: 0 }.encode(),
                            );
                        }
                        None => {
                            let _ = stream.write_all(&FromServer::CantConnectToPeer { token }.encode());
                        }
                    }
                }
                ToServer::FileSearch { token, query } | ToServer::WishlistSearch { token, query } => {
                    let d = DistribMessage::Search { unknown: 49, username: me.clone(), token, query }.encode();
                    let embedded = FromServer::EmbeddedMessage { code: d[4], message: d[5..].to_vec() }.encode();
                    for (name, u) in st.users.iter_mut() {
                        if *name != me {
                            let _ = u.writer.write_all(&embedded);
                        }
                    }
                }
                _ => {}
            }
        }
        if !me.is_empty() {
            self.state.lock().unwrap().users.remove(&me);
        }
    }
}

struct Mock {
    server: MockServer,
    _peers: Vec<Arc<Client>>,
}

static MOCK: OnceLock<Option<Mock>> = OnceLock::new();

/// Album definitions: (user, artist, album, year, tracks, speed KiB/s, slots).
struct Share {
    user: &'static str,
    albums: &'static [(&'static str, &'static str, u32, &'static [&'static str])],
    speed_kib: u32,
    slots: u32,
    /// Per-user upload queue limit ("Too many files" above it).
    max_queued: u32,
}

const HARBOUR: &[&str] = &["Tidewater", "Lanterns on the Pier", "Salt and Cedar", "Grey Morning", "The Long Swell", "Ferry Lights", "Undertow", "Home Before Dark"];
const HARBOUR_PART: &[&str] = &["Tidewater", "Lanterns on the Pier", "Salt and Cedar", "Grey Morning", "The Long Swell"];
const ATLAS: &[&str] = &["Meridian", "Paper Compass", "North of Here", "Low Orbit", "Coastlines", "Atlas"];
const WEEKEND: &[&str] = &["Saturday Static", "Open Road", "Porch Light", "Slow Return", "Sunday Drive"];
/// status: shared twice — clean by clean_rips, with planted defects by
/// flac_bazaar (see `plant_defects`) to exercise the download checks.
const LANTERNS: &[&str] = &["First Light", "Paper Boats", "Lantern Song", "Low Tide", "Night Market", "Homeward"];

const SHARES: &[Share] = &[
    Share { user: "harbourfan", albums: &[("Northern Lights Ensemble", "Quiet Harbour", 2019, HARBOUR), ("Marlowe Hart", "Glass Atlas", 2021, ATLAS)], speed_kib: 420, slots: 2, max_queued: 100 },
    Share { user: "vinyl_archive", albums: &[("Northern Lights Ensemble", "Quiet Harbour", 2019, HARBOUR), ("Copper Valley", "Long Weekend", 2016, WEEKEND)], speed_kib: 160, slots: 1, max_queued: 2 },
    Share { user: "tapehead", albums: &[("Northern Lights Ensemble", "Quiet Harbour", 2019, HARBOUR_PART)], speed_kib: 300, slots: 1, max_queued: 100 },
    Share { user: "flac_bazaar", albums: &[("Juniper Row", "Paper Lanterns", 2020, LANTERNS)], speed_kib: 900, slots: 2, max_queued: 100 },
    Share { user: "clean_rips", albums: &[("Juniper Row", "Paper Lanterns", 2020, LANTERNS)], speed_kib: 500, slots: 2, max_queued: 100 },
];

/// flac_bazaar's copy of Paper Lanterns, damaged on purpose (kept between
/// runs): 02 is an MP3 renamed .flac, 04 is cut in half, 05 has a wrong
/// MD5 in STREAMINFO, notes.txt is a program. The rest is fine.
fn plant_defects(root: &std::path::Path) {
    let dir = root.join("Music").join("Juniper Row").join("Paper Lanterns (2020) [FLAC]");
    if dir.join(".defects-v1").exists() || !dir.is_dir() {
        return;
    }
    let track = |n: usize| std::fs::read_dir(&dir).ok().and_then(|rd| rd.flatten().map(|e| e.path()).find(|p| p.file_name().is_some_and(|f| f.to_string_lossy().starts_with(&format!("{n:02} - ")))));
    if let Some(p) = track(2) {
        // ID3v2 header + MPEG-1 Layer III frames (320 kbps, 44.1 kHz, joint stereo).
        let mut b = b"ID3\x04\x00\x00\x00\x00\x00\x00".to_vec();
        let frame_len = 1044; // 144 * 320000 / 44100
        for i in 0..700u32 {
            b.extend_from_slice(&[0xFF, 0xFB, 0xE0, 0x40]);
            b.extend((4..frame_len).map(|k| ((k as u32).wrapping_mul(31).wrapping_add(i * 7) % 251) as u8));
        }
        let _ = std::fs::write(&p, b);
    }
    if let Some(p) = track(4) {
        if let Ok(b) = std::fs::read(&p) {
            let _ = std::fs::write(&p, &b[..b.len() / 2]);
        }
    }
    if let Some(p) = track(5) {
        if let Ok(mut b) = std::fs::read(&p) {
            if b.len() > 42 && &b[..4] == b"fLaC" {
                b[30] ^= 0x5A;
                let _ = std::fs::write(&p, b);
            }
        }
    }
    let _ = std::fs::write(dir.join("notes.txt"), b"MZ\x90\x00\x03\x00\x00\x00\x04\x00\x00\x00\xFF\xFF\x00\x00 mock program named .txt");
    let _ = std::fs::write(dir.join(".defects-v1"), b"");
}

// ------------------------------------------------------------ wish: demo --

/// wish: an album of the wishlist demo library: (artist, album, year,
/// tracks, index in the sharing user's list (sets the song lengths), the
/// songs the demo library has (0-based)).
pub(crate) type DemoAlbum = (&'static str, &'static str, u32, &'static [&'static str], usize, &'static [usize]);

const WINTER: &[&str] = &["Frost Line", "Pine Hollow", "Still Water", "Ice Harbour", "Lantern Walk", "Thaw", "Spring Again"];

/// wish: Quiet Harbour (3 of 8 missing; shared complete by harbourfan and
/// vinyl_archive, partly by tapehead), Glass Atlas (3 of 6 missing; shared
/// by harbourfan) and Winter Lake (not shared by anyone).
pub(crate) const DEMO_ALBUMS: &[DemoAlbum] = &[
    ("Northern Lights Ensemble", "Quiet Harbour", 2019, HARBOUR, 0, &[0, 1, 2, 3, 4]),
    ("Marlowe Hart", "Glass Atlas", 2021, ATLAS, 1, &[0, 1, 3]),
    ("Silver Pines", "Winter Lake", 2018, WINTER, 2, &[0, 1, 2, 3]),
];

/// Length of track `i` of the album at `ai` in a mock share (seconds).
pub(crate) fn track_secs(ai: usize, i: usize) -> u32 {
    14 + ((ai * 7 + i * 3) % 9) as u32
}

/// wish: write the demo library's songs of `a` into `dir` (generated like
/// the shares, tagged with `release_id`); kept between runs.
pub(crate) fn demo_album(dir: &std::path::Path, a: &DemoAlbum, release_id: &str) {
    let (artist, album, year, titles, ai, keep) = *a;
    let _ = std::fs::create_dir_all(dir);
    for &i in keep {
        let path = dir.join(format!("{:02} - {}.flac", i + 1, titles[i]));
        if path.exists() {
            continue;
        }
        let Ok(mut enc) = FlacFormat::default().create(&path) else { continue };
        if enc.write_pcm(&pcm(track_secs(ai, i) as f32, (ai * 31 + i) as u32 + 1)).is_err() {
            enc.abort();
            continue;
        }
        let tags = TrackTags {
            title: Some(titles[i].to_string()),
            artist: Some(artist.to_string()),
            album: Some(album.to_string()),
            album_artist: Some(artist.to_string()),
            track_number: Some(i as u32 + 1),
            track_total: Some(titles.len() as u32),
            date: Some(year.to_string()),
            genre: Some("Ambient".into()),
            extra: vec![("MUSICBRAINZ_ALBUMID".into(), release_id.to_string())],
            ..Default::default()
        };
        let _ = enc.finish(&tags);
    }
}

fn mock_root() -> PathBuf {
    lime_db::paths::local_dir().unwrap_or_else(std::env::temp_dir).join("slsk-mock")
}

/// 16-bit stereo CD PCM: a quiet chord plus noise (so files have size).
fn pcm(seconds: f32, seed: u32) -> Vec<u8> {
    let n = (44_100.0 * seconds) as usize;
    let mut out = Vec::with_capacity(n * 4);
    let mut x = seed.wrapping_mul(2_654_435_761).max(1);
    let f = 220.0 * (1.0 + (seed % 7) as f32 / 12.0);
    for i in 0..n {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        let t = i as f32 / 44_100.0;
        let tone = (t * f * std::f32::consts::TAU).sin() * 2500.0 + (t * f * 1.5 * std::f32::consts::TAU).sin() * 1500.0;
        let noise = ((x % 4001) as f32 - 2000.0) * 0.9;
        let v = (tone + noise) as i16;
        out.extend_from_slice(&v.to_le_bytes());
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Generate the shared albums once (kept between runs).
fn make_share(user: &str, albums: &[(&str, &str, u32, &[&str])]) -> PathBuf {
    let root = mock_root().join("shares").join(user);
    for (ai, (artist, album, year, titles)) in albums.iter().enumerate() {
        let dir = root.join("Music").join(artist).join(format!("{album} ({year}) [FLAC]"));
        if dir.join(".done").exists() {
            continue;
        }
        let _ = std::fs::create_dir_all(&dir);
        for (i, t) in titles.iter().enumerate() {
            let path = dir.join(format!("{:02} - {t}.flac", i + 1));
            let secs = 14.0 + ((ai * 7 + i * 3) % 9) as f32;
            let Ok(mut enc) = FlacFormat::default().create(&path) else { continue };
            if enc.write_pcm(&pcm(secs, (ai * 31 + i) as u32 + 1)).is_err() {
                enc.abort();
                continue;
            }
            let tags = TrackTags {
                title: Some(t.to_string()),
                artist: Some(artist.to_string()),
                album: Some(album.to_string()),
                album_artist: Some(artist.to_string()),
                track_number: Some(i as u32 + 1),
                track_total: Some(titles.len() as u32),
                date: Some(year.to_string()),
                genre: Some("Ambient".into()),
                ..Default::default()
            };
            let _ = enc.finish(&tags);
        }
        let _ = std::fs::write(dir.join("folder.txt"), format!("{artist} - {album}\r\nGenerated by Lime's Soulseek mock.\r\n"));
        let _ = std::fs::write(dir.join(".done"), b"");
    }
    make_covers(user, &root, albums);
    root
}

/// Generated album art: a diagonal gradient with rings, colours from `seed`.
fn art(w: u32, h: u32, seed: u32) -> image::RgbImage {
    let hue = |k: u32| ((seed.wrapping_mul(2_654_435_761) >> (k * 8)) & 0xFF) as f32 / 255.0;
    let (a, b, c) = (hue(0), hue(1), hue(2));
    image::RgbImage::from_fn(w, h, |x, y| {
        let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
        let d = ((fx - 0.5).powi(2) + (fy - 0.42).powi(2)).sqrt();
        let ring = if d < 0.34 { ((d * 40.0).sin() * 0.5 + 0.5) * 0.6 + 0.4 } else { 0.15 };
        let t = (fx + fy) / 2.0;
        let ch = |base: f32, k: f32| ((base * 0.7 + 0.15) * (1.0 - t * k) * 255.0 * ring + 20.0 * (1.0 - ring)).clamp(0.0, 255.0) as u8;
        image::Rgb([ch(a, 0.5), ch(b, 0.3), ch(c, 0.6)])
    })
}

fn encode(img: &image::RgbImage, fmt: image::ImageFormat) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    let _ = img.write_to(&mut out, fmt);
    out.into_inner()
}

/// Pictures in the shared album folders (kept between runs): a cover and a
/// back for most albums; harbourfan also shares a folder.png and two
/// disguised programs ("cover.jpg.exe", "front.exe.jpg") that Lime must
/// never show or fetch; tapehead shares no pictures.
fn make_covers(user: &str, root: &std::path::Path, albums: &[(&str, &str, u32, &[&str])]) {
    if user == "tapehead" {
        return;
    }
    for (ai, (artist, album, year, _)) in albums.iter().enumerate() {
        let dir = root.join("Music").join(artist).join(format!("{album} ({year}) [FLAC]"));
        if dir.join(".covers-v1").exists() || !dir.is_dir() {
            continue;
        }
        let seed = album.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) + ai as u32;
        let _ = std::fs::write(dir.join("cover.jpg"), encode(&art(600, 600, seed), image::ImageFormat::Jpeg));
        let _ = std::fs::write(dir.join("back.jpg"), encode(&art(500, 400, seed ^ 0x5A5A), image::ImageFormat::Jpeg));
        if user == "harbourfan" {
            let _ = std::fs::write(dir.join("folder.png"), encode(&art(300, 300, seed.rotate_left(7)), image::ImageFormat::Png));
            let _ = std::fs::write(dir.join("cover.jpg.exe"), b"MZ\x90\0\x03\0 mock program in disguise");
            let _ = std::fs::write(dir.join("front.exe.jpg"), b"MZ\x90\0\x03\0 mock program in disguise");
        }
        let _ = std::fs::write(dir.join(".covers-v1"), b"");
    }
    if user == "harbourfan" {
        make_folder_pictures(root, albums);
    }
}

/// harbourfan's albums also carry what a whole-folder download must sort
/// out: a front picture and a "Scans" subfolder (kept, re-encoded), a PNG
/// named .jpg (kept as .png), a ZIP named art.jpg and a decompression-bomb
/// PNG (rejected), a JPEG with a ZIP appended (kept without it); the
/// second album's "cover.jpg" is a program (rejected; front.jpg becomes
/// the cover).
fn make_folder_pictures(root: &std::path::Path, albums: &[(&str, &str, u32, &[&str])]) {
    fn crc32(data: &[u8]) -> u32 {
        let mut c = 0xFFFF_FFFFu32;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    }
    let mut bomb = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    for (ty, data) in [(&b"IHDR"[..], [&100_000u32.to_be_bytes()[..], &100_000u32.to_be_bytes(), &[8, 6, 0, 0, 0]].concat()), (&b"IDAT"[..], vec![0x78, 0x9C, 0x63, 0, 0, 0, 1, 0, 1]), (&b"IEND"[..], vec![])] {
        bomb.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let body = [ty, &data].concat();
        bomb.extend_from_slice(&body);
        bomb.extend_from_slice(&crc32(&body).to_be_bytes());
    }
    for (ai, (artist, album, year, _)) in albums.iter().enumerate() {
        let dir = root.join("Music").join(artist).join(format!("{album} ({year}) [FLAC]"));
        if dir.join(".pictures-v1").exists() || !dir.is_dir() {
            continue;
        }
        let seed = album.bytes().fold(11u32, |h, b| h.wrapping_mul(33).wrapping_add(b as u32)) + ai as u32;
        let _ = std::fs::create_dir_all(dir.join("Scans"));
        let _ = std::fs::write(dir.join("front.jpg"), encode(&art(700, 700, seed), image::ImageFormat::Jpeg));
        let _ = std::fs::write(dir.join("Scans").join("inlay.jpg"), encode(&art(900, 450, seed ^ 0x33), image::ImageFormat::Jpeg));
        let _ = std::fs::write(dir.join("Scans").join("disc.png"), encode(&art(400, 400, seed ^ 0x77), image::ImageFormat::Png));
        let _ = std::fs::write(dir.join("fake.jpg"), encode(&art(200, 200, seed ^ 0x11), image::ImageFormat::Png));
        let _ = std::fs::write(dir.join("art.jpg"), b"PK\x03\x04\x14\0\0\0\x08\0 mock archive named like a picture");
        let _ = std::fs::write(dir.join("bomb.png"), &bomb);
        let mut poly = encode(&art(300, 300, seed ^ 0x99), image::ImageFormat::Jpeg);
        poly.extend_from_slice(b"PK\x03\x04\x14\0\0\0 appended archive");
        let _ = std::fs::write(dir.join("appended.jpg"), poly);
        if ai == 1 {
            let _ = std::fs::write(dir.join("cover.jpg"), b"MZ\x90\0\x03\0 mock program named cover.jpg");
        }
        let _ = std::fs::write(dir.join(".pictures-v1"), b"");
    }
}

fn peer_config(server: &MockServer, user: &str) -> ClientConfig {
    let mut c = ClientConfig::new(user, Password::new(format!("mock-{user}")));
    c.server = server.addr.to_string();
    c.listen_addr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    c.listen_port = 0;
    c.upnp = false;
    let base = mock_root().join("peers").join(user);
    c.download_dir = base.join("complete");
    c.incomplete_dir = base.join("incomplete");
    c.retry_base = Duration::from_secs(2);
    c.connect_timeout = Duration::from_secs(2);
    c.indirect_timeout = Duration::from_secs(4);
    c
}

fn start() -> Option<Mock> {
    let server = MockServer::start().ok()?;
    let mut peers = Vec::new();
    for s in SHARES {
        let root = make_share(s.user, s.albums);
        if s.user == "flac_bazaar" {
            plant_defects(&root);
        }
        let mut cfg = peer_config(&server, s.user);
        cfg.share = ShareConfig { enabled: true, folders: vec![SharedFolder { path: root.join("Music"), virtual_name: Some(format!("@@{}", s.user)) }], upload_slots: s.slots, speed_limit_kib: s.speed_kib, max_queued_per_user: s.max_queued, ..Default::default() };
        let Ok(c) = Client::connect(cfg) else { continue };
        let c = Arc::new(c);
        // Drain the peer's events so its queue does not grow.
        let d = c.clone();
        let _ = std::thread::Builder::new().name("slsk mock peer".into()).spawn(move || loop {
            if d.next_event(Duration::from_millis(500)).is_none() && !d.is_connected() {
                break;
            }
        });
        peers.push(c);
    }
    Some(Mock { server, _peers: peers })
}

/// Start the mock (first call; blocks while albums are generated) and
/// point `cfg` at it.
pub fn apply(cfg: &mut ClientConfig) {
    let Some(m) = MOCK.get_or_init(start) else { return };
    cfg.server = m.server.addr.to_string();
    cfg.listen_addr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    cfg.listen_port = 0;
    cfg.upnp = false;
    cfg.retry_base = Duration::from_secs(3);
    cfg.connect_timeout = Duration::from_secs(2);
    cfg.indirect_timeout = Duration::from_secs(4);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_is_cd_shaped() {
        let p = pcm(0.5, 3);
        assert_eq!(p.len(), 22_050 * 4);
    }
}
