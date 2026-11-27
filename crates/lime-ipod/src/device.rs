//! Device detection and identification (spec 04 §1, §2).

use crate::names::{CONTROL_DIR, DB_DIR, DB_FILE, IOS_CONTROL_DIR, SHUFFLE_DB_FILE};
use crate::artwork::{builtin_cover_art_ids, builtin_formats, ArtworkFormat, PixelFormat};
use crate::plist::{self, Plist};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Control-folder names tried, in order (spec 04 §2.2).
pub const CONTROL_DIR_NAMES: &[&str] = &[CONTROL_DIR, IOS_CONTROL_DIR];

/// Model family as far as database handling is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceFamily {
    /// 1G–4G / mini / anything with a family id below the colour models.
    Early,
    Photo,
    /// 5G / 5.5G video.
    Video,
    Nano(u8),
    Classic,
    /// Shuffle; generation when known (1/2 = old shuffle database, 3/4 = new).
    Shuffle(Option<u8>),
    /// A device using the iOS control folder (iPhone / iPod touch) — not supported.
    IosDevice,
    Unknown,
}

impl DeviceFamily {
    /// Map an `iPodFamily` / `FamilyID` value (spec 04 §2.3, [I] numbering).
    pub fn from_family_id(id: u32) -> Self {
        match id {
            5 => Self::Photo,
            6 => Self::Video,
            7 => Self::Nano(1),
            9 => Self::Nano(2),
            11 => Self::Classic,
            12 => Self::Nano(3),
            15 => Self::Nano(4),
            16 => Self::Nano(5),
            17 => Self::Nano(6),
            1..=4 => Self::Early,
            _ => Self::Unknown,
        }
    }

    /// Default `DBVersion` / hash-type when the device did not publish one.
    pub fn default_db_version(self) -> u32 {
        match self {
            Self::Classic | Self::Nano(3) | Self::Nano(4) => 2,
            Self::Nano(5) => 4,
            Self::Nano(6) => 5,
            _ => 1,
        }
    }
}

/// Integrity scheme required by the device (spec 04 §1, §8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashScheme {
    None,
    /// Keyed SHA-1 at mhbd+0x58 (classic, nano 3G/4G).
    Hash58,
    /// Needs device-bound material (nano 5G) — unsupported.
    Hash72,
    /// Device-bound signature (nano 6G) — read-only.
    HashAB,
}

impl HashScheme {
    pub fn from_db_version(v: u32) -> Self {
        match v {
            0 | 1 => Self::None,
            2 | 3 => Self::Hash58,
            4 => Self::Hash72,
            _ => Self::HashAB,
        }
    }
}

/// shuffle database flavour for shuffles (spec 04 §12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShuffleDbFormat {
    /// Big-endian 24-bit records (shuffle 1G/2G).
    Old,
    /// `bdhs` little-endian (shuffle 3G/4G).
    New,
}

/// Parsed `iPod_Control/Device/SysInfo` (`key: value` lines).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SysInfo {
    pub entries: BTreeMap<String, String>,
}

impl SysInfo {
    pub fn parse(text: &str) -> Self {
        let mut entries = BTreeMap::new();
        for line in text.lines().take(64) {
            if let Some((k, v)) = line.split_once(':') {
                let k = k.trim();
                if !k.is_empty() {
                    entries.insert(k.to_string(), v.trim().to_string());
                }
            }
        }
        SysInfo { entries }
    }
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.as_str())
    }
    /// First numeric word of a value (`"11 (0xB)"` → 11; hex `0x..` accepted).
    pub fn get_num(&self, key: &str) -> Option<u64> {
        let w = self.get(key)?.split_whitespace().next()?;
        if let Some(h) = w.strip_prefix("0x").or_else(|| w.strip_prefix("0X")) {
            u64::from_str_radix(h, 16).ok()
        } else {
            w.parse().ok()
        }
    }
}

/// Parse a hex GUID string (`0x000A27...` or `000A27...`) into bytes.
pub fn parse_hex_guid(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    let s = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    if s.is_empty() || !s.len().is_multiple_of(2) || s.len() > 40 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// What Lime may do with the device's database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Writability {
    ReadWrite,
    /// The model signs its device database with hash58 but its FireWire GUID is not
    /// known (no `SysInfoExtended`, no GUID in `SysInfo`, SCSI INQUIRY
    /// unavailable), so no key can be derived. A caller-supplied
    /// [`crate::hash::Hash58KeyProvider`] plus a GUID still makes it writable.
    NeedsHash58Key,
    ReadOnly(String),
}

/// Capabilities derived from the identification data.
#[derive(Debug, Clone, PartialEq)]
pub struct Capabilities {
    pub family: DeviceFamily,
    pub db_version: u32,
    pub hash: HashScheme,
    pub writability: Writability,
    pub utf8_db: bool,
    pub big_endian_db: bool,
    pub sqlite_db: bool,
    pub compressed_db: bool,
    pub albums_in_db: bool,
    pub artists_in_db: bool,
    pub podcasts: bool,
    pub video: bool,
    /// All thumbnail formats (photo + cover art); see `cover_art_formats`.
    pub artwork_formats: Vec<ArtworkFormat>,
    /// Ids of the album-art formats among `artwork_formats` (from the
    /// device's `AlbumArt`/`AlbumArt2` lists, or the built-in table). Empty =
    /// unknown, then square formats are assumed to be album art.
    pub cover_art_ids: Vec<u32>,
    pub max_thumb_file_size: u64,
    pub shuffle_db: Option<ShuffleDbFormat>,
    pub max_tracks: Option<u32>,
}

impl Capabilities {
    pub fn cover_art_formats(&self) -> Vec<ArtworkFormat> {
        self.artwork_formats
            .iter()
            .copied()
            .filter(|f| if self.cover_art_ids.is_empty() { f.is_cover_art() } else { self.cover_art_ids.contains(&f.id) })
            .collect()
    }
}

/// A detected disk-mode device.
#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub root: PathBuf,
    pub control_dir: PathBuf,
    pub sysinfo: SysInfo,
    /// SysInfoExtended plist: the cached copy on the volume, else the one
    /// read from the device with SCSI INQUIRY (see [`crate::vpd`]).
    pub extended: Option<Plist>,
    pub family_id: Option<u32>,
    pub serial: Option<String>,
    pub firewire_guid: Option<Vec<u8>>,
    pub build_id: Option<String>,
    pub model_number: Option<String>,
    pub capacity_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
    pub capabilities: Capabilities,
}

impl DeviceInfo {
    pub fn db_dir(&self) -> PathBuf {
        self.control_dir.join(DB_DIR)
    }
    pub fn music_dir(&self) -> PathBuf {
        self.control_dir.join("Music")
    }
    pub fn artwork_dir(&self) -> PathBuf {
        self.control_dir.join("Artwork")
    }
    pub fn db_path(&self) -> PathBuf {
        self.db_dir().join(DB_FILE)
    }
    pub fn display_name(&self) -> String {
        let fam = match self.capabilities.family {
            DeviceFamily::Early => "iPod".to_string(),
            DeviceFamily::Photo => "iPod photo".into(),
            DeviceFamily::Video => "iPod (video)".into(),
            DeviceFamily::Nano(g) => format!("iPod nano ({g}G)"),
            DeviceFamily::Classic => "iPod classic".into(),
            DeviceFamily::Shuffle(Some(g)) => format!("iPod shuffle ({g}G)"),
            DeviceFamily::Shuffle(None) => "iPod shuffle".into(),
            DeviceFamily::IosDevice => "iOS device".into(),
            DeviceFamily::Unknown => "iPod".into(),
        };
        fam
    }

    /// Re-derive capabilities after the caller overrides `family_id` (e.g. a
    /// user choice in the UI when the device publishes nothing).
    pub fn set_family_override(&mut self, family: DeviceFamily) {
        self.capabilities = derive_capabilities(family, self.extended.as_ref(), &self.control_dir);
        resolve_hash58_writability(&mut self.capabilities, self.firewire_guid.as_deref());
    }
}

fn find_control_dir(root: &Path) -> Option<(PathBuf, bool)> {
    for (i, n) in CONTROL_DIR_NAMES.iter().enumerate() {
        let p = root.join(n);
        if p.is_dir() {
            return Some((p, i == 1));
        }
    }
    None
}

fn plist_formats(list: &Plist) -> Vec<ArtworkFormat> {
    let mut out = Vec::new();
    for d in list.as_array().unwrap_or(&[]) {
        let Some(id) = d.get("FormatId").and_then(Plist::as_int) else { continue };
        let w = d.get("RenderWidth").or_else(|| d.get("DisplayWidth")).and_then(Plist::as_int).unwrap_or(0);
        let h = d.get("RenderHeight").or_else(|| d.get("DisplayHeight")).and_then(Plist::as_int).unwrap_or(0);
        let pixel = match d.get("PixelFormat") {
            Some(Plist::String(s)) => {
                if s.len() == 8 {
                    // hex-encoded four-cc, e.g. "4C353635"
                    let bytes: Option<Vec<u8>> =
                        (0..8).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect();
                    bytes.and_then(|b| String::from_utf8(b).ok()).and_then(|s| PixelFormat::from_fourcc(&s))
                } else {
                    PixelFormat::from_fourcc(s)
                }
            }
            Some(Plist::Integer(i)) => {
                let b = (*i as u32).to_be_bytes();
                std::str::from_utf8(&b).ok().and_then(PixelFormat::from_fourcc)
            }
            _ => None,
        }
        .unwrap_or(PixelFormat::Rgb565Le);
        let align = d.get("RowBytesAlignment").or_else(|| d.get("AlignRowBytes")).and_then(Plist::as_int).unwrap_or(1);
        if w > 0 && h > 0 && w <= u16::MAX as i64 && h <= u16::MAX as i64 {
            out.push(ArtworkFormat {
                id: id as u32,
                width: w as u16,
                height: h as u16,
                pixel,
                row_align: (align.max(1) as u32).min(64),
            });
        }
    }
    out
}

/// Derive capabilities from the family and the (optional) extended plist.
/// hash58 models come out as [`Writability::NeedsHash58Key`]; use
/// [`resolve_hash58_writability`] once the FireWire GUID is known.
pub fn derive_capabilities(family: DeviceFamily, ext: Option<&Plist>, control_dir: &Path) -> Capabilities {
    let gb = |k: &str| ext.and_then(|p| p.get(k)).and_then(Plist::as_bool);
    let gi = |k: &str| ext.and_then(|p| p.get(k)).and_then(Plist::as_int);
    let db_version = gi("DBVersion").map(|v| v as u32).unwrap_or_else(|| family.default_db_version());
    let hash = HashScheme::from_db_version(db_version);
    let sqlite_db = gb("SQLiteDB").unwrap_or(matches!(family, DeviceFamily::Nano(5) | DeviceFamily::Nano(6)));
    let big_endian_db = gb("BigEndianDB").unwrap_or(false);
    let writability = if family == DeviceFamily::IosDevice {
        Writability::ReadOnly("iPhone/iPod touch sync is not supported (spec 05)".into())
    } else if big_endian_db {
        Writability::ReadOnly("big-endian device database not supported".into())
    } else {
        match hash {
            HashScheme::None => Writability::ReadWrite,
            HashScheme::Hash58 => Writability::NeedsHash58Key,
            HashScheme::Hash72 => Writability::ReadOnly("needs hash72 device material (nano 5G)".into()),
            HashScheme::HashAB => Writability::ReadOnly("needs hashAB signature (nano 6G)".into()),
        }
    };
    let fam_id = match family {
        DeviceFamily::Photo => 5,
        DeviceFamily::Video => 6,
        DeviceFamily::Nano(1) => 7,
        DeviceFamily::Nano(2) => 9,
        DeviceFamily::Classic => 11,
        DeviceFamily::Nano(3) => 12,
        DeviceFamily::Nano(4) => 15,
        DeviceFamily::Nano(5) => 16,
        DeviceFamily::Nano(6) => 17,
        _ => 0,
    };
    let mut artwork_formats = Vec::new();
    let mut cover_art_ids = Vec::new();
    if let Some(p) = ext {
        for k in ["AlbumArt2", "AlbumArt", "ImageSpecifications2", "ImageSpecifications"] {
            if let Some(l) = p.get(k) {
                for f in plist_formats(l) {
                    if k.starts_with("AlbumArt") && !cover_art_ids.contains(&f.id) {
                        cover_art_ids.push(f.id);
                    }
                    if !artwork_formats.iter().any(|x: &ArtworkFormat| x.id == f.id) {
                        artwork_formats.push(f);
                    }
                }
            }
        }
    }
    if artwork_formats.is_empty() {
        artwork_formats = builtin_formats(fam_id);
        cover_art_ids = builtin_cover_art_ids(fam_id).to_vec();
    }
    let shuffle_db = match family {
        DeviceFamily::Shuffle(Some(g)) if g <= 2 => Some(ShuffleDbFormat::Old),
        DeviceFamily::Shuffle(Some(_)) => Some(ShuffleDbFormat::New),
        DeviceFamily::Shuffle(None) => {
            // Guess from an existing shuffle database.
            let sd = control_dir.join(DB_DIR).join(SHUFFLE_DB_FILE);
            match std::fs::read(&sd) {
                Ok(b) if b.starts_with(b"bdhs") => Some(ShuffleDbFormat::New),
                Ok(_) => Some(ShuffleDbFormat::Old),
                Err(_) => Some(ShuffleDbFormat::New),
            }
        }
        _ => None,
    };
    let video = matches!(family, DeviceFamily::Video | DeviceFamily::Classic | DeviceFamily::Nano(3..=6))
        || ext.and_then(|p| p.get("VideoCodecs")).is_some();
    Capabilities {
        family,
        db_version,
        hash,
        writability,
        utf8_db: gb("UTF8DB").unwrap_or(false),
        big_endian_db,
        sqlite_db,
        compressed_db: sqlite_db,
        albums_in_db: gb("AlbumsInDB").unwrap_or(false),
        artists_in_db: gb("ArtistsInDB").unwrap_or(false),
        podcasts: gb("PodcastsSupported").unwrap_or(!matches!(family, DeviceFamily::Shuffle(Some(1)))),
        video,
        artwork_formats,
        cover_art_ids,
        max_thumb_file_size: gi("MaxThumbFileSize").map(|v| v.max(0) as u64).unwrap_or(0),
        shuffle_db,
        max_tracks: gi("MaxTracks").or_else(|| gi("MaximumTracks")).map(|v| v as u32),
    }
}

/// hash58 models become writable once the FireWire GUID is known, because
/// the key is derived from it by [`crate::hash::GuidKeyDerivation`].
pub fn resolve_hash58_writability(caps: &mut Capabilities, firewire_guid: Option<&[u8]>) {
    if caps.writability == Writability::NeedsHash58Key && firewire_guid.is_some_and(|g| g.len() >= 8) {
        caps.writability = Writability::ReadWrite;
    }
}

/// Probe one volume root (read-only). Returns `None` if no control folder.
/// When the volume holds no cached `SysInfoExtended`, the plist is requested
/// from the device itself with SCSI INQUIRY (read-only, see [`crate::vpd`]).
pub fn probe(root: &Path) -> Option<DeviceInfo> {
    probe_with(root, true)
}

/// [`probe`] with the SCSI INQUIRY step optional (`false` = volume files only).
pub fn probe_with(root: &Path, query_device: bool) -> Option<DeviceInfo> {
    let (control_dir, ios) = find_control_dir(root)?;
    let dev = control_dir.join("Device");
    let sysinfo = std::fs::read(dev.join("SysInfo"))
        .map(|b| SysInfo::parse(&String::from_utf8_lossy(&b)))
        .unwrap_or_default();
    let extended = std::fs::read(dev.join("SysInfoExtended"))
        .ok()
        .and_then(|b| plist::parse(&String::from_utf8_lossy(&b)))
        .or_else(|| {
            if query_device && !ios {
                crate::vpd::read_sysinfo_extended(root).and_then(|x| plist::parse(&x))
            } else {
                None
            }
        });
    let ext = extended.as_ref();
    let ps = |k: &str| ext.and_then(|p| p.get(k)).and_then(Plist::as_str).map(str::to_string);
    let pi = |k: &str| ext.and_then(|p| p.get(k)).and_then(Plist::as_int);

    let family_id = pi("FamilyID")
        .map(|v| v as u32)
        .or_else(|| sysinfo.get_num("iPodFamily").map(|v| v as u32))
        .or_else(|| sysinfo.get_num("updaterFamily").map(|v| v as u32));
    let serial = ps("SerialNumber").or_else(|| sysinfo.get("pszSerialNumber").map(str::to_string));
    let firewire_guid = ps("FireWireGUID")
        .or_else(|| ps("GUID"))
        .or_else(|| sysinfo.get("FirewireGuid").map(str::to_string))
        .and_then(|s| parse_hex_guid(&s));
    let build_id = ps("BuildID").or_else(|| sysinfo.get("buildID").map(str::to_string));
    let model_number = sysinfo.get("ModelNumStr").map(str::to_string).or_else(|| ps("ModelNumStr"));

    let family = if ios {
        DeviceFamily::IosDevice
    } else {
        match family_id.map(DeviceFamily::from_family_id) {
            Some(f) if f != DeviceFamily::Unknown => f,
            _ if control_dir.join(DB_DIR).join(SHUFFLE_DB_FILE).exists() => DeviceFamily::Shuffle(None),
            _ => DeviceFamily::Unknown,
        }
    };
    let mut capabilities = derive_capabilities(family, ext, &control_dir);
    resolve_hash58_writability(&mut capabilities, firewire_guid.as_deref());
    let space = crate::fsutil::disk_space(root);
    Some(DeviceInfo {
        root: root.to_path_buf(),
        control_dir,
        sysinfo,
        extended,
        family_id,
        serial,
        firewire_guid,
        build_id,
        model_number,
        capacity_bytes: space.map(|s| s.1),
        free_bytes: space.map(|s| s.0),
        capabilities,
    })
}

/// Enumerate mounted volumes and return every one that looks like a
/// disk-mode iPod. Read-only: directory existence checks, small file reads
/// under the control folder and (for iPods without a cached
/// `SysInfoExtended`) SCSI INQUIRY.
pub fn detect_devices() -> Vec<DeviceInfo> {
    crate::fsutil::candidate_volume_roots().iter().filter_map(|r| probe(r)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sysinfo_parse() {
        let s = SysInfo::parse("buildID: 0x02518000 (2.0.1)\niPodFamily: 11\npszSerialNumber: 8K1234ABCDE\nFirewireGuid: 0x000A2700156E1F2A\n");
        assert_eq!(s.get_num("iPodFamily"), Some(11));
        assert_eq!(s.get_num("buildID"), Some(0x02518000));
        assert_eq!(parse_hex_guid(s.get("FirewireGuid").unwrap()).unwrap(), vec![0x00, 0x0A, 0x27, 0x00, 0x15, 0x6E, 0x1F, 0x2A]);
    }

    #[test]
    fn hash_mapping() {
        assert_eq!(HashScheme::from_db_version(1), HashScheme::None);
        assert_eq!(HashScheme::from_db_version(3), HashScheme::Hash58);
        assert_eq!(HashScheme::from_db_version(4), HashScheme::Hash72);
        assert_eq!(HashScheme::from_db_version(5), HashScheme::HashAB);
    }

    #[test]
    fn probe_fake_tree() {
        let t = tempfile::tempdir().unwrap();
        let dev = t.path().join("iPod_Control").join("Device");
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::write(dev.join("SysInfo"), "iPodFamily: 11\npszSerialNumber: XYZ\n").unwrap();
        std::fs::write(
            dev.join("SysInfoExtended"),
            r#"<plist><dict><key>FireWireGUID</key><string>000A270012345678</string>
            <key>DBVersion</key><integer>2</integer>
            <key>AlbumArt</key><array><dict><key>FormatId</key><integer>1055</integer>
            <key>RenderWidth</key><integer>128</integer><key>RenderHeight</key><integer>128</integer>
            <key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#,
        )
        .unwrap();
        let d = probe(t.path()).unwrap();
        assert_eq!(d.capabilities.family, DeviceFamily::Classic);
        assert_eq!(d.capabilities.hash, HashScheme::Hash58);
        // GUID known -> key derivable -> writable.
        assert_eq!(d.capabilities.writability, Writability::ReadWrite);
        assert_eq!(d.firewire_guid.as_ref().unwrap().len(), 8);
        assert_eq!(d.serial.as_deref(), Some("XYZ"));
        assert_eq!(d.capabilities.artwork_formats.len(), 1);
        assert_eq!(d.capabilities.artwork_formats[0].pixel, PixelFormat::Rgb565Le);
        assert!(probe(&t.path().join("nope")).is_none());
    }

    #[test]
    fn classic_without_guid_needs_key() {
        let t = tempfile::tempdir().unwrap();
        let dev = t.path().join("iPod_Control").join("Device");
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::write(dev.join("SysInfo"), "iPodFamily: 11\n").unwrap();
        let mut d = probe_with(t.path(), false).unwrap();
        assert_eq!(d.capabilities.family, DeviceFamily::Classic);
        assert_eq!(d.capabilities.writability, Writability::NeedsHash58Key);
        // classic and nano 3G/4G become writable once a GUID is known
        d.firewire_guid = Some(vec![0, 0x0A, 0x27, 0, 1, 2, 3, 4]);
        for fam in [DeviceFamily::Nano(3), DeviceFamily::Nano(4), DeviceFamily::Classic] {
            d.set_family_override(fam);
            assert_eq!(d.capabilities.hash, HashScheme::Hash58);
            assert_eq!(d.capabilities.writability, Writability::ReadWrite, "{fam:?}");
        }
        d.set_family_override(DeviceFamily::Nano(5));
        assert!(matches!(d.capabilities.writability, Writability::ReadOnly(_)));
    }

    #[test]
    fn probe_classic_sysinfo_guid_and_builtin_art() {
        let t = tempfile::tempdir().unwrap();
        let dev = t.path().join("iPod_Control").join("Device");
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::write(dev.join("SysInfo"), "iPodFamily: 11\nFirewireGuid: 0x000A2700156E1F2A\n").unwrap();
        let d = probe_with(t.path(), false).unwrap();
        assert_eq!(d.capabilities.writability, Writability::ReadWrite);
        let cover: Vec<u32> = d.capabilities.cover_art_formats().iter().map(|f| f.id).collect();
        assert_eq!(cover, vec![1055, 1060, 1061], "classic album-art formats");
        let f1061 = d.capabilities.artwork_formats.iter().find(|f| f.id == 1061).unwrap();
        assert_eq!((f1061.width, f1061.height, f1061.row_bytes()), (56, 56, 112));
    }

    #[test]
    fn probe_shuffle_by_shuffle_db() {
        let t = tempfile::tempdir().unwrap();
        let it = t.path().join(CONTROL_DIR).join(DB_DIR);
        std::fs::create_dir_all(&it).unwrap();
        std::fs::write(it.join(SHUFFLE_DB_FILE), b"bdhs").unwrap();
        let d = probe(t.path()).unwrap();
        assert_eq!(d.capabilities.family, DeviceFamily::Shuffle(None));
        assert_eq!(d.capabilities.shuffle_db, Some(ShuffleDbFormat::New));
        assert_eq!(d.capabilities.writability, Writability::ReadWrite);
    }
}
