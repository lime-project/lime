//! Persistent UI/player settings (`settings.json` in the data folder, see
//! `lime_db::paths::roaming_dir`). Same file format as the Win32 build.
//!
//! Everything has a default, unknown keys are ignored and missing keys take
//! their default, so the file survives version changes in both directions.

use serde::{Deserialize, Serialize};

/// Default preamp for songs with ReplayGain (dB), and the one it replaced.
pub const DEFAULT_RG_PREAMP: f32 = 7.5;
const OLD_DEFAULT_RG_PREAMP: f32 = 4.0;
/// Current revision of the `rg_preamp` default (see `Settings::rg_preamp_rev`).
const RG_PREAMP_REV: u32 = 1;
use std::collections::HashMap;
use std::path::PathBuf;

/// Current skin-set revision (2: the legacy skins were retired, Midnight
/// Flat added).
pub const SKIN_REV: u32 = 2;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Normal window rect (left, top, right, bottom) and maximized flag.
    pub window: Option<[i32; 4]>,
    pub maximized: bool,
    /// Volume slider position 0..1.
    pub volume: f32,
    pub eq_enabled: bool,
    pub eq_preamp: f32,
    pub eq_gains: [f32; 10],
    pub eq_preset: String,
    /// Last selected sidebar source ("library", "pl:<id>", "upnext").
    pub last_view: String,
    /// Sort per view key: (sort name, descending).
    pub sorts: HashMap<String, (String, bool)>,
    /// Visible song-list columns (keys, in order).
    pub columns: Vec<String>,
    /// Column widths by key (96-dpi pixels).
    pub widths: HashMap<String, i32>,
    pub browser: bool,
    pub grid: bool,
    pub crossfade: f32,
    pub crossfade_on: bool,
    pub skip_same_album: bool,
    /// "none" | "track" | "album" | "auto"
    pub sound_check: String,
    /// dB added to ReplayGain / volume-leveling gains (0 = the ReplayGain 2.0
    /// reference of -18 LUFS; +4 = -14 LUFS, the level most streaming
    /// services and players use). Default +7.5 ("Loud"); clipping
    /// prevention and the limiter keep loud masters from distorting.
    pub rg_preamp: f32,
    /// Revision of the `rg_preamp` default the file was written under
    /// (missing = 0: the default was +4 dB; such a value moves to the new
    /// default once, see [`Settings::from_json`]).
    #[serde(default)]
    pub rg_preamp_rev: u32,
    /// ReplayGain processing: "apply" | "apply_clip" (apply gain and
    /// prevent clipping according to peak) | "clip" (only prevent clipping).
    pub rg_processing: String,
    /// dB applied to songs without any ReplayGain information.
    pub rg_preamp_norg: f32,
    /// Use Lime's own loudness measurement (ReplayGain 2.0) instead of the
    /// files' ReplayGain tags once a song has been measured. Tags written by
    /// download tools are often streaming-service or ReplayGain 1 values.
    pub rg_use_measured: bool,
    /// Measure songs in the background (low priority, resumable).
    pub rg_auto_analyze: bool,
    pub limiter: bool,
    /// Playback order index (In order, Repeat all, Repeat one, Random, Shuffle).
    pub order: u8,
    /// Output device name; `None` = system default.
    pub device: Option<String>,
    /// Expanded playlist folders.
    pub expanded: Vec<i64>,
    /// Opt-in online lookups for CD import.
    pub online: OnlineLookups,
    /// The one-time "online lookups are off" note was shown in Rip CD.
    pub online_note_shown: bool,
    /// Read offset correction (samples) per drive model ("VENDOR - PRODUCT").
    pub drive_offsets: HashMap<String, i32>,
    /// UI skin name ("midnight", "midnight-flat"; retired names such as
    /// "graphite" or "aero" load as midnight).
    pub skin: String,
    /// Skin-set revision the saved skin was chosen under (0 = before
    /// midnight became the default; such settings switch to it once;
    /// below [`SKIN_REV`] the name is re-saved after migration).
    pub skin_rev: u32,
    /// Sidebar now-playing artwork panel.
    pub art_panel: bool,
    /// Album Flow strip above the song list (key kept as "coverflow" for existing settings files).
    pub coverflow: bool,
    /// Keys this build does not use yet (CD import "rip", updater "update",
    /// ...): kept as they are and written back, so the file stays complete.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

/// CD import online lookups: a master switch (off by default) plus the
/// individual services, which only take effect while it is on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OnlineLookups {
    pub enabled: bool,
    pub accuraterip: bool,
    pub ctdb: bool,
    pub musicbrainz: bool,
    pub cover_art: bool,
    /// Library lookups (missing tracks, import tag matching): MusicBrainz
    /// and the Cover Art Archive. Independent of the CD switch; off by default.
    pub library: bool,
}

impl Default for OnlineLookups {
    fn default() -> Self {
        OnlineLookups { enabled: false, accuraterip: true, ctdb: true, musicbrainz: true, cover_art: true, library: false }
    }
}

impl OnlineLookups {
    pub fn options(&self) -> lime_rip::OnlineOptions {
        lime_rip::OnlineOptions {
            enabled: self.enabled,
            accuraterip: self.accuraterip,
            ctdb: self.ctdb,
            musicbrainz: self.musicbrainz,
            cover_art: self.cover_art,
            ..Default::default()
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            window: None,
            maximized: false,
            volume: 1.0,
            eq_enabled: false,
            eq_preamp: 0.0,
            eq_gains: [0.0; 10],
            eq_preset: "Flat".into(),
            last_view: "library".into(),
            sorts: HashMap::new(),
            columns: crate::columns::DEFAULT_COLUMNS.iter().map(|s| s.to_string()).collect(),
            widths: HashMap::new(),
            browser: false,
            grid: false,
            crossfade: 6.0,
            crossfade_on: false,
            skip_same_album: true,
            sound_check: "track".into(),
            rg_preamp: DEFAULT_RG_PREAMP,
            rg_preamp_rev: RG_PREAMP_REV,
            rg_processing: "apply_clip".into(),
            rg_preamp_norg: 0.0,
            rg_use_measured: true,
            rg_auto_analyze: true,
            limiter: true,
            order: 0,
            device: None,
            expanded: Vec::new(),
            online: OnlineLookups::default(),
            online_note_shown: false,
            drive_offsets: HashMap::new(),
            skin: "midnight".into(),
            skin_rev: 0,
            art_panel: true,
            other: Default::default(),
            coverflow: false,
        }
    }
}

impl Settings {
    pub fn dir() -> PathBuf {
        lime_db::paths::roaming_dir().unwrap_or_else(|| PathBuf::from(".").join(lime_db::paths::APP_DIR))
    }

    pub fn path() -> PathBuf {
        Self::dir().join("settings.json")
    }

    pub fn from_json(s: &str) -> Self {
        let mut s: Self = serde_json::from_str(s).unwrap_or_default();
        s.migrate();
        s
    }

    /// One-time moves to newer defaults. Files from before the +7.5 dB
    /// default that hold exactly the old default (+4 dB, never chosen on
    /// purpose) get the new one; any other saved preamp is kept.
    fn migrate(&mut self) {
        if self.rg_preamp_rev < RG_PREAMP_REV {
            if self.rg_preamp == OLD_DEFAULT_RG_PREAMP {
                self.rg_preamp = DEFAULT_RG_PREAMP;
            }
            self.rg_preamp_rev = RG_PREAMP_REV;
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    pub fn load() -> Self {
        std::fs::read_to_string(Self::path()).map(|s| Self::from_json(&s)).unwrap_or_default()
    }

    pub fn save(&self) {
        let p = Self::path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, self.to_json()).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let mut s = Settings::default();
        s.window = Some([10, 20, 900, 700]);
        s.volume = 0.5;
        s.eq_gains[3] = -4.5;
        s.sorts.insert("library".into(), ("artist".into(), true));
        s.columns = vec!["name".into(), "year".into()];
        s.device = Some("Speakers".into());
        s.expanded = vec![3, 9];
        s.skin = "midnight-flat".into();
        let back = Settings::from_json(&s.to_json());
        assert_eq!(back, s);
    }

    #[test]
    fn replaygain_preamp_default_and_migration() {
        // Fresh install and files without the key: the +7.5 dB default.
        assert_eq!(Settings::default().rg_preamp, 7.5);
        assert!(Settings::default().limiter && Settings::default().rg_processing == "apply_clip", "clipping prevention + limiter stay on");
        assert_eq!(Settings::from_json(r#"{"volume":1.0}"#).rg_preamp, 7.5);
        // Exactly the old default (+4 dB, saved by an earlier version) moves once.
        let old = Settings::from_json(r#"{"rg_preamp":4.0}"#);
        assert_eq!((old.rg_preamp, old.rg_preamp_rev), (7.5, 1));
        // Values chosen on purpose stay.
        for v in [0.0, 2.0, 3.5, 6.0, -6.0, 12.0] {
            assert_eq!(Settings::from_json(&format!(r#"{{"rg_preamp":{v}}}"#)).rg_preamp, v);
        }
        // Choosing +4 dB (-14 LUFS) after the move is kept from then on.
        let mut s = Settings::default();
        s.rg_preamp = 4.0;
        let back = Settings::from_json(&s.to_json());
        assert_eq!(back.rg_preamp, 4.0);
        assert_eq!(Settings::from_json(&back.to_json()).rg_preamp, 4.0);
    }

    #[test]
    fn missing_and_unknown_keys() {
        let s = Settings::from_json(r#"{"volume":0.25,"something_new":42}"#);
        assert_eq!(s.volume, 0.25);
        assert_eq!(s.columns, Settings::default().columns);
        assert!(s.limiter);
        assert_eq!(s.skin, "midnight");
        assert!(s.art_panel && !s.coverflow);
        // Garbage falls back to defaults.
        assert_eq!(Settings::from_json("not json"), Settings::default());
    }

    #[test]
    fn online_lookups_off_by_default_and_persist() {
        let s = Settings::default();
        assert!(!s.online.options().any(), "offline unless the user opts in");
        assert!(!s.online.library, "library lookups off by default");
        assert!(Settings::from_json(r#"{"online":{"library":true}}"#).online.library);
        let mut s = Settings::from_json(r#"{"online":{"enabled":true,"ctdb":false}}"#);
        assert!(s.online.enabled && s.online.accuraterip && !s.online.ctdb);
        assert!(s.online.options().use_musicbrainz() && !s.online.options().use_ctdb());
        s.drive_offsets.insert("HL-DT-ST - BD-RE BP60NB10".into(), 6);
        s.online_note_shown = true;
        assert_eq!(Settings::from_json(&s.to_json()), s);
    }
}
