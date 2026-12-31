//! Planner-driven device sync, shared by the iPod and the folder sync:
//! library → [`lime_fit`] plan (which songs, at which tier) →
//! [`lime_encode`] transcodes (parallel, cached) → device, with the
//! planner's [`SyncSession`] feeding real encode sizes back so the device
//! never overflows.
//!
//! * [`SyncSettings`] — per-device options (preset, quality limits, reserve,
//!   playlists, manual mode), stored in the library database
//!   ([`load_settings`] / [`save_settings`]).
//! * [`load_library`] — every library track as a planner input (one query).
//! * [`TargetState`] — what is on the device now (built by
//!   [`crate::ipod::prepare_fit`] / [`crate::folder_sync::prepare_fit`]).
//! * [`EncodeSizeModel`] — [`SizeModel`] over [`lime_encode::estimate_size_with`]
//!   (exact sizes for files already in the transcode cache).
//! * [`plan`] — run the planner for a target with settings.
//! * [`run_transfers`] — the encode → report → copy loop used by both
//!   executors.

use crate::{Error, Result};
use lime_db::Db;
use lime_encode::{EncodeOptions, JobOutput, Profile, SourceDesc, TranscodeCache};
use lime_fit::{
    album_key, Codec, DeviceProfile, FitConfig, FitError, OnDevice, Outcome, Plan, Preset, SizeEstimate, SizeModel,
    SourceFormat, SyncSession, Tier, TrackConstraints, TrackId, TrackInput,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};

// ------------------------------------------------------------ settings --

/// Per-device sync options. Strings keep the stored JSON readable and
/// independent of enum spellings (see [`tier_id`], [`preset_id`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncSettings {
    /// "most" | "balanced" | "favourites".
    pub preset: String,
    /// Lowest tier ([`tier_id`]); `None` = the preset's default.
    pub min_tier: Option<String>,
    /// Highest tier ([`tier_id`]); `None` = lossless allowed.
    pub max_tier: Option<String>,
    /// Space to keep free on the device, MB.
    pub reserve_mb: u64,
    /// Playlists whose songs are always put on the device.
    pub always_playlists: Vec<i64>,
    /// Playlists whose songs are never put on the device.
    pub exclude_playlists: Vec<i64>,
    /// Leave songs unchecked in the library off the device.
    pub exclude_unchecked: bool,
    /// Manual mode: only the songs of `manual_playlists`, no auto-fill.
    pub manual: bool,
    pub manual_playlists: Vec<i64>,
    /// Folder targets only: "ipod" (AAC/ALAC/MP3 ≤ 16/48), "universal"
    /// (also FLAC/Ogg, hi-res copied as is), "lossy" (AAC/MP3 only).
    pub folder_format: String,
    /// Space Lime may use for music, GB (overrides free + managed space).
    pub capacity_gb: Option<f64>,
}

impl Default for SyncSettings {
    fn default() -> Self {
        SyncSettings {
            preset: "balanced".into(),
            min_tier: None,
            max_tier: None,
            reserve_mb: 100,
            always_playlists: Vec::new(),
            exclude_playlists: Vec::new(),
            exclude_unchecked: true,
            manual: false,
            manual_playlists: Vec::new(),
            folder_format: "ipod".into(),
            capacity_gb: None,
        }
    }
}

pub fn preset_id(p: Preset) -> &'static str {
    match p {
        Preset::MostMusic => "most",
        Preset::Balanced => "balanced",
        Preset::BestQualityForFavourites => "favourites",
    }
}

pub fn preset_from_id(s: &str) -> Option<Preset> {
    match s.trim().to_ascii_lowercase().as_str() {
        "most" | "most-music" | "mostmusic" => Some(Preset::MostMusic),
        "balanced" => Some(Preset::Balanced),
        "favourites" | "favorites" | "best" | "quality" => Some(Preset::BestQualityForFavourites),
        _ => None,
    }
}

/// Stable id of a tier: "aac96" … "aac320", "alac", "original", "excluded".
pub fn tier_id(t: Tier) -> &'static str {
    match t {
        Tier::Excluded => "excluded",
        Tier::Aac96 => "aac96",
        Tier::Aac128 => "aac128",
        Tier::Aac160 => "aac160",
        Tier::Aac192 => "aac192",
        Tier::Aac256 => "aac256",
        Tier::Aac320 => "aac320",
        Tier::Alac => "alac",
        Tier::Original => "original",
    }
}

pub fn tier_from_id(s: &str) -> Option<Tier> {
    let s = s.trim().to_ascii_lowercase().replace([' ', '-'], "");
    Tier::ALL.into_iter().find(|t| tier_id(*t) == s || (s == "copy" && *t == Tier::Original) || (s == "lossless" && *t == Tier::Alac))
}

/// Encoder profile of a tier (`None` for `Excluded`).
pub fn tier_profile(t: Tier) -> Option<Profile> {
    match t {
        Tier::Excluded => None,
        Tier::Original => Some(Profile::Copy),
        Tier::Alac => Some(Profile::Alac),
        t => t.aac_kbps().map(|kbps| Profile::Aac { kbps }),
    }
}

/// Tier of an encoder profile.
pub fn profile_tier(p: Profile) -> Tier {
    match p {
        Profile::Copy => Tier::Original,
        Profile::Alac => Tier::Alac,
        Profile::Aac { kbps } => Tier::from_aac_kbps(kbps).unwrap_or(Tier::Aac128),
    }
}

impl SyncSettings {
    pub fn preset(&self) -> Preset {
        preset_from_id(&self.preset).unwrap_or_default()
    }

    /// Planner configuration: preset, quality limits, and only the AAC
    /// bitrates this machine's encoder supports.
    pub fn fit_config(&self) -> FitConfig {
        Self::config_with_aac(self, lime_encode::aac_bitrates())
    }

    fn config_with_aac(&self, aac: &[u32]) -> FitConfig {
        let mut c = FitConfig::preset(self.preset()).with_aac_bitrates(aac);
        // A limit saved at a bitrate no longer offered (alpha.1 offered
        // AAC 256 / 320) becomes the highest offered AAC tier.
        let offered = |t: Tier| match t.aac_kbps() {
            Some(_) if !c.aac_tiers.contains(&t) => c.aac_tiers.iter().copied().filter(|a| *a < t).max().or(Some(t)),
            _ => Some(t),
        };
        let min = self.min_tier.as_deref().and_then(tier_from_id).and_then(offered);
        let max = self.max_tier.as_deref().and_then(tier_from_id).and_then(offered);
        if let Some(t) = min {
            c.global_min_tier = Some(t);
        }
        if let Some(t) = max {
            c.global_max_tier = Some(t);
        }
        c
    }
}

fn ensure_settings_table(db: &Db) -> Result<()> {
    db.conn().execute_batch("CREATE TABLE IF NOT EXISTS sync_settings (device TEXT PRIMARY KEY, json TEXT NOT NULL);")?;
    Ok(())
}

/// Settings of a device (defaults when none are stored).
pub fn load_settings(db: &Db, device_key: &str) -> SyncSettings {
    db.conn()
        .query_row("SELECT json FROM sync_settings WHERE device = ?", [device_key], |r| r.get::<_, String>(0))
        .ok()
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default()
}

pub fn save_settings(db: &Db, device_key: &str, s: &SyncSettings) -> Result<()> {
    ensure_settings_table(db)?;
    let j = serde_json::to_string(s).map_err(|e| Error::Other(e.to_string()))?;
    db.conn().execute("INSERT OR REPLACE INTO sync_settings(device, json) VALUES (?, ?)", [device_key, j.as_str()])?;
    Ok(())
}

// ------------------------------------------------------------- library --

/// A library track as the planner and the executors see it.
#[derive(Debug, Clone)]
pub struct LibTrack {
    /// Planner input without constraints / device state.
    pub input: TrackInput,
    pub path: PathBuf,
    /// Codec name as stored by the scanner ("FLAC", "MP3", …).
    pub codec: String,
    pub bits: Option<u32>,
    pub channels: u32,
    /// Source mtime as stored in the library (change detection).
    pub mtime: i64,
    pub checked: bool,
    /// "Artist – Title" for lists and progress.
    pub label: String,
}

/// A playlist and its member track ids.
#[derive(Debug, Clone)]
pub struct LibPlaylist {
    pub id: i64,
    pub name: String,
    pub depth: usize,
    pub folder: bool,
    pub members: Vec<i64>,
}

/// The whole library, loaded once per sync dialog / command.
#[derive(Debug, Clone, Default)]
pub struct Library {
    /// In album order.
    pub tracks: Vec<LibTrack>,
    pub index: HashMap<TrackId, usize>,
    pub playlists: Vec<LibPlaylist>,
}

impl Library {
    pub fn get(&self, id: TrackId) -> Option<&LibTrack> {
        self.index.get(&id).map(|&i| &self.tracks[i])
    }
    pub fn playlist(&self, id: i64) -> Option<&LibPlaylist> {
        self.playlists.iter().find(|p| p.id == id)
    }
}

/// Load every library track (and every playlist's members) for planning.
pub fn load_library(db: &Db) -> Result<Library> {
    let mut st = db.conn().prepare(
        "SELECT id, path, size, mtime, duration_ms, codec, bitrate, sample_rate, bit_depth, channels,
                rating, play_count, skip_count, last_played, date_added,
                COALESCE(NULLIF(album_artist,''), artist, ''), COALESCE(album, ''),
                checked, COALESCE(artist, ''), COALESCE(title, '')
         FROM tracks ORDER BY k_album_artist, k_album, disc_no, track_no, id",
    )?;
    let rows = st.query_map([], |r| {
        let codec: String = r.get::<_, Option<String>>(5)?.unwrap_or_default();
        let bitrate = r.get::<_, Option<i64>>(6)?.unwrap_or(0).max(0) as u32;
        let depth = r.get::<_, Option<i64>>(8)?.unwrap_or(0).clamp(0, 64) as u8;
        let channels = r.get::<_, Option<i64>>(9)?.unwrap_or(0).clamp(0, 255) as u8;
        let path: String = r.get(1)?;
        let aa: String = r.get(15)?;
        let album: String = r.get(16)?;
        let artist: String = r.get(18)?;
        let mut title: String = r.get(19)?;
        if title.is_empty() {
            title = Path::new(&path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        }
        Ok(LibTrack {
            input: TrackInput {
                id: r.get(0)?,
                source_bytes: r.get::<_, i64>(2)?.max(0) as u64,
                duration_ms: r.get::<_, i64>(4)?.max(0) as u64,
                format: SourceFormat {
                    codec: Codec::from_name(&codec, depth, bitrate),
                    bitrate_kbps: bitrate,
                    sample_rate: r.get::<_, Option<i64>>(7)?.unwrap_or(0).max(0) as u32,
                    bit_depth: depth,
                    channels,
                },
                rating: r.get::<_, i64>(10)?.clamp(0, 100) as u8,
                play_count: r.get::<_, i64>(11)?.max(0) as u32,
                skip_count: r.get::<_, i64>(12)?.max(0) as u32,
                last_played: r.get(13)?,
                date_added: r.get(14)?,
                album_key: album_key(&aa, &album),
                on_device: None,
                constraints: TrackConstraints::default(),
            },
            path: PathBuf::from(path),
            bits: (depth > 0).then_some(depth as u32),
            codec,
            channels: channels as u32,
            mtime: r.get(3)?,
            checked: r.get::<_, i64>(17)? != 0,
            label: if artist.is_empty() { title } else { format!("{artist} - {title}") },
        })
    })?;
    let mut lib = Library::default();
    for r in rows {
        let t = r?;
        lib.index.insert(t.input.id, lib.tracks.len());
        lib.tracks.push(t);
    }
    for (depth, p) in db.playlists()? {
        let folder = p.kind == lime_db::PlaylistKind::Folder;
        let members = db.playlist_ids(p.id, None, None, false).unwrap_or_default();
        lib.playlists.push(LibPlaylist { id: p.id, name: p.name, depth, folder, members });
    }
    Ok(lib)
}

// -------------------------------------------------------------- target --

/// Where a managed track lives on the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceLoc {
    Ipod { track_id: u32, dbid: u64 },
    Folder { rel: String },
}

/// A library track that is on the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceTrack {
    pub tier: Tier,
    /// Actual file size on the device.
    pub bytes: u64,
    /// The source changed since it was written (or its tier is unknown):
    /// it must be replaced or removed.
    pub stale: bool,
    pub loc: DeviceLoc,
}

/// Library-side play statistics read from the device, not yet merged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlayDelta {
    pub plays: u32,
    pub skips: u32,
    pub last_played: i64,
    pub rating: Option<u8>,
}

/// What is on a device now, as far as Lime manages it.
#[derive(Debug, Clone)]
pub struct TargetState {
    pub name: String,
    /// Settings key ([`load_settings`]).
    pub key: String,
    /// Volume size and free space (0 when unknown).
    pub total_bytes: u64,
    pub free_bytes: u64,
    /// Managed (Lime-synced) library tracks on the device, by library id.
    pub managed: HashMap<TrackId, DeviceTrack>,
    /// What the device plays and how files are laid out (capacity unset).
    pub profile: DeviceProfile,
    pub encode: EncodeOptions,
    /// Bytes per album with cover art (iPod ArtworkDB thumbnails).
    pub art_bytes_per_album: u64,
    /// Extra bytes always kept free (database, playlists).
    pub fixed_reserve: u64,
    /// Highest tier the device format allows (folder "lossy" targets).
    pub max_tier: Option<Tier>,
    pub play_deltas: HashMap<TrackId, PlayDelta>,
    /// A folder target: the device format comes from
    /// [`SyncSettings::folder_format`].
    pub folder: bool,
}

impl TargetState {
    /// Device profile, encoder options and tier cap for `s`.
    pub fn setup(&self, s: &SyncSettings) -> (DeviceProfile, EncodeOptions, Option<Tier>) {
        if !self.folder {
            return (self.profile, self.encode.clone(), self.max_tier);
        }
        let base = DeviceProfile { cluster_bytes: self.profile.cluster_bytes, per_file_overhead_bytes: self.profile.per_file_overhead_bytes, ..DeviceProfile::ipod_classic(0) };
        match s.folder_format.as_str() {
            "universal" => (
                DeviceProfile { max_sample_rate: 192_000, max_lossless_bit_depth: 24, plays_flac: true, plays_ogg: true, ..base },
                EncodeOptions { max_bits: 24, max_rate: 192_000, ..self.encode.clone() },
                None,
            ),
            "lossy" => (base, self.encode.clone(), Some(Tier::Aac320)),
            _ => (base, self.encode.clone(), None),
        }
    }

    /// Bytes of the managed tracks on the device.
    pub fn managed_bytes(&self) -> u64 {
        self.managed.values().map(|d| d.bytes).sum()
    }
    /// Space used by everything else (other files, unmanaged songs).
    pub fn other_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.free_bytes).saturating_sub(self.managed_bytes())
    }
    /// Space Lime may plan with.
    pub fn capacity(&self, s: &SyncSettings) -> u64 {
        match s.capacity_gb {
            Some(gb) if gb > 0.0 => (gb * 1e9) as u64,
            _ => self.free_bytes + self.managed_bytes(),
        }
    }
}

/// Tier of an on-device AAC file from its bitrate (±12 %).
pub fn aac_tier_for_bitrate(kbps: u32) -> Option<Tier> {
    Tier::AAC.into_iter().find(|t| {
        let k = t.aac_kbps().unwrap_or(0) as f64;
        (kbps as f64 - k).abs() <= k * 0.12
    })
}

// ---------------------------------------------------------- size model --

/// [`SizeModel`] backed by the encoder's own size prediction, exact for
/// files already in the transcode cache ([`EncodeSizeModel::probe_cache`]).
pub struct EncodeSizeModel<'a> {
    lib: &'a Library,
    opts: EncodeOptions,
    aac: Vec<u32>,
    exact: HashMap<(TrackId, Tier), u64>,
}

impl<'a> EncodeSizeModel<'a> {
    pub fn new(lib: &'a Library, opts: &EncodeOptions) -> Self {
        Self::with_aac(lib, opts, lime_encode::aac_bitrates())
    }

    /// With an explicit list of supported AAC bitrates.
    pub fn with_aac(lib: &'a Library, opts: &EncodeOptions, aac: &[u32]) -> Self {
        EncodeSizeModel { lib, opts: opts.clone(), aac: aac.to_vec(), exact: HashMap::new() }
    }

    /// Record exact sizes of cached encodes for `(track, tier)` pairs.
    /// Returns how many were found.
    pub fn probe_cache(&mut self, cache: &TranscodeCache, items: impl IntoIterator<Item = (TrackId, Tier)>) -> usize {
        let mut n = 0;
        for (id, tier) in items {
            let (Some(t), Some(p)) = (self.lib.get(id), tier_profile(tier)) else { continue };
            if p == Profile::Copy || self.exact.contains_key(&(id, tier)) {
                continue;
            }
            if let Some(b) = cache.cached_size(&t.path, p, &self.opts) {
                self.exact.insert((id, tier), b);
                n += 1;
            }
        }
        n
    }

    /// Switch encoder options (cached exact sizes are dropped on a change).
    pub fn set_options(&mut self, opts: &EncodeOptions) {
        if self.opts != *opts {
            self.opts = opts.clone();
            self.exact.clear();
        }
    }

    pub fn exact_count(&self) -> usize {
        self.exact.len()
    }
}

impl SizeModel for EncodeSizeModel<'_> {
    fn estimate(&self, t: &TrackInput, tier: Tier, _d: &DeviceProfile) -> Option<SizeEstimate> {
        match tier {
            Tier::Excluded => return Some(SizeEstimate::exact(0)),
            Tier::Original => return (t.source_bytes > 0).then_some(SizeEstimate::exact(t.source_bytes)),
            _ => {}
        }
        if let Some(&b) = self.exact.get(&(t.id, tier)) {
            return Some(SizeEstimate::exact(b));
        }
        let lt = self.lib.get(t.id)?;
        let profile = tier_profile(tier)?;
        match profile {
            Profile::Aac { kbps } if !self.aac.contains(&kbps) => return None,
            Profile::Alac if !t.format.codec.is_lossless() => return None,
            _ => {}
        }
        if t.duration_ms == 0 {
            return None;
        }
        let src = SourceDesc {
            codec: &lt.codec,
            bits: lt.bits,
            sample_rate: t.format.sample_rate,
            channels: if lt.channels == 0 { 2 } else { lt.channels },
            art_bytes: 0,
        };
        let b = lime_encode::estimate_size_with(t.duration_ms, t.source_bytes, &src, profile, &self.opts);
        (b > 0).then_some(SizeEstimate::approx(b))
    }
}

// ---------------------------------------------------------------- plan --

/// A computed plan with everything needed to show and execute it.
#[derive(Debug, Clone)]
pub struct FitPlan {
    pub plan: Plan,
    /// The planner inputs (library order).
    pub inputs: Vec<TrackInput>,
    pub device: DeviceProfile,
    pub config: FitConfig,
    /// Encoder options the sizes were planned with (use them to encode).
    pub encode: EncodeOptions,
    /// Bytes set aside for cover-art thumbnails.
    pub art_reserve: u64,
}

impl FitPlan {
    /// Albums (≥ 2 songs) fully / partly on the device after the sync.
    pub fn album_counts(&self) -> (u32, u32) {
        (self.plan.summary.albums_complete, self.plan.summary.albums_partial)
    }
}

/// Playlist members, unioned over `ids` (folders included).
fn members(lib: &Library, ids: &[i64]) -> HashSet<TrackId> {
    ids.iter().filter_map(|id| lib.playlist(*id)).flat_map(|p| p.members.iter().copied()).collect()
}

/// Planner inputs for a target under `settings`: listening stats (plus
/// unmerged device plays), constraints from playlists / checked state, and
/// the device state. In manual mode only the chosen playlists' songs are
/// candidates and all of them must be included.
pub fn build_inputs(lib: &Library, target: &TargetState, s: &SyncSettings) -> Vec<TrackInput> {
    let max_tier = target.setup(s).2;
    let always = members(lib, &s.always_playlists);
    let exclude = members(lib, &s.exclude_playlists);
    let manual = members(lib, &s.manual_playlists);
    let mut out = Vec::with_capacity(lib.tracks.len());
    for t in &lib.tracks {
        let id = t.input.id;
        let on = target.managed.get(&id);
        if s.manual && !manual.contains(&id) && on.is_none() {
            continue;
        }
        let mut i = t.input.clone();
        if let Some(d) = target.play_deltas.get(&id) {
            i.play_count += d.plays;
            i.skip_count += d.skips;
            if d.last_played > 0 {
                i.last_played = Some(i.last_played.unwrap_or(0).max(d.last_played));
            }
            if let Some(r) = d.rating {
                i.rating = r;
            }
        }
        i.on_device = on.filter(|d| !d.stale).map(|d| OnDevice { tier: d.tier, bytes: d.bytes });
        i.constraints.excluded =
            exclude.contains(&id) || (s.exclude_unchecked && !t.checked) || (s.manual && !manual.contains(&id));
        i.constraints.must_include = if s.manual { manual.contains(&id) } else { always.contains(&id) };
        i.constraints.max_tier = max_tier;
        out.push(i);
    }
    out
}

/// Plan the sync of `lib` to `target`. Cover-art space is reserved per
/// included album (a second pass once the albums are known). `model` is
/// switched to the target's encoder options ([`TargetState::setup`]).
pub fn plan(lib: &Library, target: &TargetState, s: &SyncSettings, model: &mut EncodeSizeModel) -> std::result::Result<FitPlan, FitError> {
    let inputs = build_inputs(lib, target, s);
    let config = s.fit_config();
    let (mut device, encode, _) = target.setup(s);
    model.set_options(&encode);
    let model: &EncodeSizeModel = model;
    device.capacity_bytes = target.capacity(s);
    device.reserve_bytes = s.reserve_mb * 1_000_000 + target.fixed_reserve;
    let base_reserve = device.reserve_bytes;
    let mut plan = lime_fit::fit(&inputs, &device, &config, model)?;
    let mut art_reserve = 0;
    if target.art_bytes_per_album > 0 {
        for _ in 0..2 {
            let albums: HashSet<u64> = plan
                .items
                .iter()
                .zip(&inputs)
                .filter(|(it, _)| it.tier != Tier::Excluded)
                .map(|(it, t)| t.album_key.unwrap_or(it.id as u64 ^ 0x5A5A_0000_0000_0000))
                .collect();
            let need = albums.len() as u64 * target.art_bytes_per_album;
            if need <= art_reserve {
                break;
            }
            art_reserve = need;
            device.reserve_bytes = base_reserve + art_reserve;
            plan = lime_fit::fit(&inputs, &device, &config, model)?;
        }
    }
    Ok(FitPlan { plan, inputs, device, config, encode, art_reserve })
}

// ------------------------------------------------------------ progress --

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FitPhase {
    Removing,
    /// Encoding and copying (`done` of `total` songs written).
    Transferring,
    UpdatingInfo,
    WritingArtwork,
    WritingDatabase,
    Done,
}

impl FitPhase {
    pub fn label(self) -> &'static str {
        match self {
            FitPhase::Removing => "Removing songs",
            FitPhase::Transferring => "Converting and copying",
            FitPhase::UpdatingInfo => "Updating song info",
            FitPhase::WritingArtwork => "Writing artwork",
            FitPhase::WritingDatabase => "Writing the database",
            FitPhase::Done => "Done",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FitProgress {
    pub phase: FitPhase,
    pub done: usize,
    pub total: usize,
    pub bytes_written: u64,
    /// Songs being encoded right now.
    pub encoding: usize,
    pub current: String,
}

/// Outcome of an executed sync.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FitReport {
    pub removed: usize,
    pub added: usize,
    pub replaced: usize,
    pub updated: usize,
    /// Encodes actually run (cache misses).
    pub encoded: usize,
    pub cache_hits: usize,
    /// Encodes repeated at a lower tier because they came out too large.
    pub retried: usize,
    /// Planned songs left off because real sizes ran over the plan.
    pub dropped: usize,
    /// Pending songs lowered a tier during the sync.
    pub downgraded: usize,
    pub failed: Vec<String>,
    pub bytes_written: u64,
    pub cancelled: bool,
    pub artwork_images: usize,
    pub play_counts_merged: usize,
    /// False when nothing had to change (the device was not written).
    pub wrote_db: bool,
    pub warnings: Vec<String>,
    /// Final tier of every written song.
    pub written: Vec<(TrackId, Tier)>,
}

impl FitReport {
    pub fn summary(&self) -> String {
        let mut m = format!(
            "{} added, {} replaced, {} removed, {} updated ({:.1} MB written; {} encoded, {} from the cache)",
            self.added,
            self.replaced,
            self.removed,
            self.updated,
            self.bytes_written as f64 / 1e6,
            self.encoded,
            self.cache_hits
        );
        if self.retried + self.dropped + self.downgraded > 0 {
            m.push_str(&format!(
                "\nSize corrections: {} re-encoded smaller, {} lowered, {} left off",
                self.retried, self.downgraded, self.dropped
            ));
        }
        if self.cancelled {
            m.push_str("\nCancelled: the device holds what was written so far.");
        }
        if !self.failed.is_empty() {
            m.push_str(&format!("\n{} songs failed:\n  {}", self.failed.len(), self.failed.iter().take(8).cloned().collect::<Vec<_>>().join("\n  ")));
        }
        m
    }
}

/// Execution environment shared by the executors.
pub struct ExecCtx<'a> {
    pub cache: &'a TranscodeCache,
    /// Parallel encoders (0 = cores − 1).
    pub workers: usize,
    pub cancel: &'a AtomicBool,
    pub progress: &'a mut dyn FnMut(&FitProgress),
    /// Where iPod database backups go before anything is written
    /// ([`crate::ipod_backup`]; normally [`crate::ipod_backup::default_root`]).
    pub backups: &'a std::path::Path,
}

/// Encoder threads for `workers` (0 = cores − 1, at least 1).
pub fn worker_count(workers: usize) -> usize {
    if workers > 0 {
        workers
    } else {
        std::thread::available_parallelism().map_or(2, |n| n.get()).saturating_sub(1).max(1)
    }
}

/// Open the default transcode cache (`transcode` in Lime's cache folder, 20 GB).
pub fn default_cache() -> Result<TranscodeCache> {
    Ok(TranscodeCache::open_default(20_000_000_000)?)
}

/// Result of writing one finished file to the device.
pub enum Written {
    /// Written; bytes on the device.
    Ok(u64),
    Cancelled,
    Failed(String),
}

type JobResult = (u64, TrackId, Tier, std::result::Result<JobOutput, lime_encode::Error>);

/// The transfer loop: encode the plan's transfers at the session's current
/// tier with `ctx.workers` threads through the cache (in plan order, a few
/// ahead), report each real size to the session *before* copying, and
/// copy accepted files with `write` (on this thread, in plan order).
/// Retries at a lower tier, drops, downgrades and restored upgrades are
/// handled here.
pub fn run_transfers(
    lib: &Library,
    fp: &FitPlan,
    session: &mut SyncSession,
    ctx: &mut ExecCtx,
    report: &mut FitReport,
    write: &mut dyn FnMut(&LibTrack, Tier, &JobOutput) -> Written,
) {
    let opts = &fp.encode;
    let order: Vec<TrackId> = fp.plan.transfers().iter().map(|i| i.id).collect();
    let total = order.len();
    let workers = worker_count(ctx.workers);
    let cancel = ctx.cancel;
    let cache = ctx.cache;
    let (job_tx, job_rx) = mpsc::channel::<(u64, TrackId, Tier, PathBuf)>();
    let job_rx = Mutex::new(job_rx);
    let (res_tx, res_rx) = mpsc::channel::<JobResult>();
    let mut done = 0usize;
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let res_tx = res_tx.clone();
            let job_rx = &job_rx;
            scope.spawn(move || loop {
                let job = job_rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                let Ok((seq, id, tier, src)) = job else { break };
                let r = if cancel.load(Ordering::Relaxed) {
                    Err(lime_encode::Error::Cancelled)
                } else {
                    match tier_profile(tier) {
                        Some(p) => cache.get_or_transcode(&src, p, opts, &|_| {}, cancel),
                        None => Err(lime_encode::Error::Unsupported("excluded".into())),
                    }
                };
                if res_tx.send((seq, id, tier, r)).is_err() {
                    break;
                }
            });
        }
        drop(res_tx);
        let job_tx = job_tx; // dropped at the end of this closure: workers exit
        let mut queue: VecDeque<TrackId> = order.iter().copied().collect();
        let mut queued: HashSet<TrackId> = order.iter().copied().collect();
        let mut inflight: VecDeque<(u64, TrackId, Tier)> = VecDeque::new();
        let mut ready: HashMap<u64, JobResult> = HashMap::new();
        let mut seq = 0u64;
        loop {
            let cancelled = cancel.load(Ordering::Relaxed);
            // Keep the encoders busy, in plan order.
            while !cancelled && inflight.len() < workers * 2 {
                let Some(id) = queue.pop_front() else { break };
                queued.remove(&id);
                let (Some(t), Some(tier)) = (lib.get(id), session.tier(id)) else { continue };
                if !session.is_pending(id) || tier == Tier::Excluded {
                    continue;
                }
                seq += 1;
                if job_tx.send((seq, id, tier, t.path.clone())).is_err() {
                    break;
                }
                inflight.push_back((seq, id, tier));
            }
            let Some(&(front_seq, id, tier)) = inflight.front() else { break };
            (ctx.progress)(&FitProgress {
                phase: FitPhase::Transferring,
                done,
                total,
                bytes_written: report.bytes_written,
                encoding: inflight.len().min(workers),
                current: lib.get(id).map(|t| t.label.clone()).unwrap_or_default(),
            });
            while !ready.contains_key(&front_seq) {
                match res_rx.recv() {
                    Ok(r) => {
                        ready.insert(r.0, r);
                    }
                    Err(_) => break,
                }
            }
            inflight.pop_front();
            let Some((_, _, _, res)) = ready.remove(&front_seq) else { break };
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
                continue; // drain what is in flight, write nothing more
            }
            let Some(t) = lib.get(id) else { continue };
            if !session.is_pending(id) {
                continue;
            }
            let out = match res {
                Ok(o) => o,
                Err(lime_encode::Error::Cancelled) => {
                    report.cancelled = true;
                    continue;
                }
                Err(e) => {
                    session.report_failed(id);
                    report.failed.push(format!("{}: {e}", t.label));
                    done += 1;
                    continue;
                }
            };
            if session.tier(id) != Some(tier) {
                // Lowered while it was encoding: encode again at the new tier.
                if queued.insert(id) {
                    queue.push_front(id);
                }
                continue;
            }
            if out.cached {
                report.cache_hits += 1;
            } else if tier != Tier::Original {
                report.encoded += 1;
            }
            let estimate = fp.plan.item(id).map_or(0, |i| i.estimated_bytes);
            match session.report_done(id, out.report.output_bytes) {
                Outcome::Accepted { downgraded } => {
                    report.downgraded += downgraded.len();
                    match write(t, tier, &out) {
                        Written::Ok(b) => {
                            report.bytes_written += b;
                            report.written.push((id, tier));
                        }
                        Written::Cancelled => {
                            report.cancelled = true;
                            cancel.store(true, Ordering::Relaxed);
                        }
                        Written::Failed(e) => report.failed.push(format!("{}: {e}", t.label)),
                    }
                    done += 1;
                    if out.report.output_bytes < estimate {
                        for (rid, _) in session.absorb_slack() {
                            if queued.insert(rid) {
                                queue.push_back(rid);
                            }
                        }
                    }
                }
                Outcome::RetryAt { downgraded, .. } => {
                    report.downgraded += downgraded.len();
                    report.retried += 1;
                    if queued.insert(id) {
                        queue.push_front(id);
                    }
                }
                Outcome::Drop { downgraded } => {
                    report.downgraded += downgraded.len();
                    report.dropped += 1;
                    done += 1;
                }
            }
        }
        drop(job_tx);
    });
    if cancel.load(Ordering::Relaxed) {
        report.cancelled = true;
    }
    (ctx.progress)(&FitProgress { phase: FitPhase::Transferring, done, total, bytes_written: report.bytes_written, encoding: 0, current: String::new() });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_roundtrip() {
        for t in Tier::ALL {
            assert_eq!(tier_from_id(tier_id(t)), Some(t));
        }
        for p in Preset::ALL {
            assert_eq!(preset_from_id(preset_id(p)), Some(p));
        }
        for t in Tier::ON_DEVICE {
            assert_eq!(profile_tier(tier_profile(t).unwrap()), t);
        }
        assert_eq!(aac_tier_for_bitrate(250), Some(Tier::Aac256));
        assert_eq!(aac_tier_for_bitrate(1000), None);
    }

    #[test]
    fn aac_tiers_stop_at_192() {
        // What this machine's encoder offers: never above 192.
        assert!(lime_encode::aac_bitrates().iter().all(|&k| k <= 192), "{:?}", lime_encode::aac_bitrates());
        let s = SyncSettings { min_tier: Some("aac320".into()), max_tier: Some("aac256".into()), ..Default::default() };
        let c = s.config_with_aac(&[96, 128, 160, 192]);
        assert_eq!(c.aac_tiers, vec![Tier::Aac96, Tier::Aac128, Tier::Aac160, Tier::Aac192]);
        assert_eq!(c.global_min_tier, Some(Tier::Aac192));
        assert_eq!(c.global_max_tier, Some(Tier::Aac192));
        let c = SyncSettings::default().fit_config();
        assert!(!c.aac_tiers.contains(&Tier::Aac256) && !c.aac_tiers.contains(&Tier::Aac320));
        assert!(!lime_fit::FitConfig::default().aac_tiers.iter().any(|t| t.aac_kbps().unwrap_or(0) > 192));
    }

    #[test]
    fn settings_roundtrip() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(load_settings(&db, "x"), SyncSettings::default());
        let s = SyncSettings { preset: "favourites".into(), always_playlists: vec![3], manual: true, ..Default::default() };
        save_settings(&db, "x", &s).unwrap();
        assert_eq!(load_settings(&db, "x"), s);
        assert_eq!(s.fit_config().global_min_tier, Some(Tier::Aac128));
        // Older JSON without new fields still loads.
        db.conn().execute("UPDATE sync_settings SET json = '{\"preset\":\"most\"}'", []).unwrap();
        assert_eq!(load_settings(&db, "x").preset(), Preset::MostMusic);
    }
}

// ------------------------------------------------------------- targets --

/// A device or folder read for the planner flow.
#[derive(Debug, Clone)]
pub enum Prepared {
    Ipod(Box<crate::ipod::IpodFit>),
    Folder(crate::folder_sync::FolderFit),
}

impl Prepared {
    pub fn state(&self) -> &TargetState {
        match self {
            Prepared::Ipod(p) => &p.state,
            Prepared::Folder(p) => &p.state,
        }
    }
    pub fn state_mut(&mut self) -> &mut TargetState {
        match self {
            Prepared::Ipod(p) => &mut p.state,
            Prepared::Folder(p) => &mut p.state,
        }
    }
    pub fn is_ipod(&self) -> bool {
        matches!(self, Prepared::Ipod(_))
    }
    /// Allow (or not) the removals [`removal_preview`] marks as needing
    /// confirmation. Set only after the user has seen that list.
    pub fn set_confirm_removals(&mut self, yes: bool) {
        match self {
            Prepared::Ipod(p) => p.confirm_removals = yes,
            Prepared::Folder(p) => p.confirm_removals = yes,
        }
    }
}

/// A file a sync would delete (or replace).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    /// Relative path (folder) or device location (iPod).
    pub path: String,
    pub reason: String,
    /// Lime's local record does not confirm it wrote this file, or its song
    /// is no longer in the library: it is only deleted after the user
    /// confirms ([`Prepared::set_confirm_removals`]).
    pub needs_confirmation: bool,
}

/// Every file executing `fp` on `prep` would delete or replace, with
/// whether it needs the user's confirmation.
pub fn removal_preview(prep: &Prepared, fp: &FitPlan) -> Vec<Removal> {
    match prep {
        Prepared::Ipod(p) => crate::ipod::removal_preview(p, fp),
        Prepared::Folder(p) => crate::folder_sync::removal_preview(p, fp),
    }
}

/// Read a target: an iPod when `path` holds an `iPod_Control` folder (or
/// `dev` is given), else a destination folder.
pub fn prepare(db: &Db, path: &Path) -> Result<Prepared> {
    if lime_ipod::device::CONTROL_DIR_NAMES.iter().any(|n| path.join(n).is_dir()) {
        let dev = lime_ipod::probe(path).ok_or_else(|| Error::Other(format!("{} does not look like an iPod", path.display())))?;
        return prepare_ipod(db, &dev);
    }
    Ok(Prepared::Folder(crate::folder_sync::prepare_fit(db, path)?))
}

pub fn prepare_ipod(db: &Db, dev: &lime_ipod::DeviceInfo) -> Result<Prepared> {
    Ok(Prepared::Ipod(Box::new(crate::ipod::prepare_fit(db, dev)?)))
}

/// Execute a plan on the target it was made for.
pub fn execute(
    db: &mut Db,
    prep: Prepared,
    lib: &Library,
    fp: &FitPlan,
    settings: &SyncSettings,
    ctx: &mut ExecCtx,
) -> Result<FitReport> {
    match prep {
        Prepared::Ipod(p) => crate::ipod::execute_fit(db, *p, lib, fp, None, ctx),
        Prepared::Folder(p) => crate::folder_sync::execute_fit(db, p, lib, fp, settings, ctx),
    }
}

/// One-line plan summary for lists and logs.
pub fn describe_plan(fp: &FitPlan) -> String {
    let s = &fp.plan.summary;
    let tiers: Vec<String> = s.tiers.iter().filter(|t| t.tracks > 0).map(|t| format!("{} {}", t.tier.label(), t.tracks)).collect();
    let c = &s.changes;
    format!(
        "{} songs ({:.1} h) of {} \u{b7} {} \u{b7} albums {} complete, {} partial \u{b7} {} to add, {} to re-encode, {} to remove, {} unchanged",
        s.songs,
        s.duration_ms as f64 / 3.6e6,
        s.library_songs,
        tiers.join(", "),
        s.albums_complete,
        s.albums_partial,
        c.copy + c.encode,
        c.replace,
        c.remove,
        c.unchanged
    )
}
