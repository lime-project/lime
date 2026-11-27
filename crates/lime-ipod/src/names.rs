//! On-device file and folder names that the iPod firmware requires (and the
//! MP4 freeform-atom namespace its audio metadata uses). The device fixes
//! their spelling, so they are kept verbatim here, under neutral names; the
//! rest of the crate refers to these constants only.

/// Control folder of classic / nano / mini / shuffle models.
pub const CONTROL_DIR: &str = "iPod_Control";
/// Control folder of iOS devices (iPhone / iPod touch; not supported).
pub const IOS_CONTROL_DIR: &str = "iTunes_Control";
/// Database folder inside the control folder.
pub const DB_DIR: &str = "iTunes";
/// Track / playlist database.
pub const DB_FILE: &str = "iTunesDB";
/// Shuffle database.
pub const SHUFFLE_DB_FILE: &str = "iTunesSD";
/// Device statistics written by the firmware.
pub const STATS_FILE: &str = "iTunesStats";
/// MP4 freeform (`----`) atom namespace of normalisation / gapless values.
pub const MP4_FREEFORM_MEAN: &str = "com.apple.iTunes";
