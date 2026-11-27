//! Disc insert / removal support.
//!
//! The GUI receives `WM_DEVICECHANGE` itself; [`parse_device_change`] turns
//! the message into the drive letters involved, and [`quick_disc`] reads
//! just enough to show the disc (TEST UNIT READY + READ TOC → disc ids,
//! track count, length) in well under a second. Non-GUI hosts (batch
//! mode) can poll with [`wait_for_media`].

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::drive::{CdDrive, DriveError, DriveInfo};
use crate::engine::CancelToken;
use crate::session::DiscIds;
use crate::toc::Toc;
use crate::RipError;

/// `WM_DEVICECHANGE`.
pub const WM_DEVICECHANGE: u32 = 0x0219;
/// `DBT_DEVICEARRIVAL` (wParam).
pub const DBT_DEVICEARRIVAL: usize = 0x8000;
/// `DBT_DEVICEREMOVECOMPLETE` (wParam).
pub const DBT_DEVICEREMOVECOMPLETE: usize = 0x8004;
/// `DBT_DEVTYP_VOLUME`.
pub const DBT_DEVTYP_VOLUME: u32 = 2;
/// `DBTF_MEDIA`: the change concerns media in a drive (not the drive).
pub const DBTF_MEDIA: u16 = 1;

/// Inserted or removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaChangeKind {
    Arrival,
    Removal,
}

/// A decoded `WM_DEVICECHANGE` for volumes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaChange {
    pub kind: MediaChangeKind,
    /// Drive letters (`'F'`) from the unit mask.
    pub letters: Vec<char>,
    /// Media changed (disc inserted / ejected) rather than a device.
    pub media: bool,
}

/// Drive letters of a `dbcv_unitmask` (bit 0 = A:).
pub fn letters_from_unitmask(mask: u32) -> Vec<char> {
    (0..26u8).filter(|i| mask & (1 << i) != 0).map(|i| (b'A' + i) as char).collect()
}

/// Decode the `DEV_BROADCAST_VOLUME` header fields:
/// `(devicetype, unitmask, flags)` from the raw structure bytes.
pub fn parse_broadcast_volume(bytes: &[u8]) -> Option<(u32, u32, u16)> {
    if bytes.len() < 18 {
        return None;
    }
    let u32_at = |o: usize| u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
    Some((u32_at(4), u32_at(12), u16::from_le_bytes([bytes[16], bytes[17]])))
}

/// Interpret a `WM_DEVICECHANGE` message. Returns `None` for anything but
/// volume arrival / removal.
///
/// # Safety
/// `lparam` must be the `lParam` of a `WM_DEVICECHANGE` message received by
/// the window procedure (a pointer to a `DEV_BROADCAST_HDR`, or null), and
/// it must only be used during that call.
pub unsafe fn parse_device_change(wparam: usize, lparam: isize) -> Option<MediaChange> {
    let kind = match wparam {
        DBT_DEVICEARRIVAL => MediaChangeKind::Arrival,
        DBT_DEVICEREMOVECOMPLETE => MediaChangeKind::Removal,
        _ => return None,
    };
    if lparam == 0 {
        return None;
    }
    let p = lparam as *const u8;
    // SAFETY: the caller guarantees a valid DEV_BROADCAST_HDR; dbch_size is
    // its first field and bounds the read.
    let size = unsafe { std::ptr::read_unaligned(p as *const u32) } as usize;
    if size < 18 {
        return None;
    }
    // SAFETY: `size` bytes are valid per the header.
    let bytes = unsafe { std::slice::from_raw_parts(p, size.min(64)) };
    let (ty, mask, flags) = parse_broadcast_volume(bytes)?;
    (ty == DBT_DEVTYP_VOLUME).then(|| MediaChange { kind, letters: letters_from_unitmask(mask), media: flags & DBTF_MEDIA != 0 })
}

/// What [`quick_disc`] learns: enough for a "disc inserted" card.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuickDisc {
    pub drive: DriveInfo,
    pub toc: Toc,
    pub ids: DiscIds,
    pub audio_tracks: usize,
    /// Audio length in CD frames (1/75 s).
    pub audio_frames: i64,
    /// Has a data track (Enhanced CD / mixed mode).
    pub has_data: bool,
}

/// TEST UNIT READY + READ TOC on an open drive. `Ok(None)` = no disc.
pub fn quick_disc_from<D: CdDrive + ?Sized>(drive: &mut D) -> Result<Option<QuickDisc>, RipError> {
    match drive.media_ready() {
        Ok(false) => return Ok(None),
        Ok(true) => {}
        Err(DriveError::NoDisc) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let toc = match drive.read_toc() {
        Ok(t) => t,
        Err(DriveError::NoDisc) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let first = toc.first_audio().map(|t| t.start).unwrap_or(0);
    Ok(Some(QuickDisc {
        drive: drive.info(),
        ids: DiscIds::from_toc(&toc),
        audio_tracks: toc.audio_track_count(),
        audio_frames: (toc.audio_leadout() - first).max(0) as i64,
        has_data: toc.tracks.iter().any(|t| !t.audio),
        toc,
    }))
}

/// Open drive `letter` and run [`quick_disc_from`] (read-only, fast).
#[cfg(windows)]
pub fn quick_disc(letter: char) -> Result<Option<QuickDisc>, RipError> {
    let mut d = crate::win::WinCdDrive::open(&letter.to_string())?;
    quick_disc_from(&mut d)
}

/// TEST UNIT READY on drive `letter`.
#[cfg(windows)]
pub fn media_present(letter: char) -> Result<bool, RipError> {
    let mut d = crate::win::WinCdDrive::open(&letter.to_string())?;
    Ok(d.media_ready()?)
}

/// Whether `letter` is an optical drive.
#[cfg(windows)]
pub fn is_optical(letter: char) -> bool {
    crate::win::list_drives().iter().any(|p| p.trim_end_matches(':').ends_with(letter.to_ascii_uppercase()))
}

/// Letters of all optical drives.
#[cfg(windows)]
pub fn optical_letters() -> Vec<char> {
    crate::win::list_drives().iter().filter_map(|p| p.trim_end_matches(':').chars().last()).collect()
}

/// Poll `ready` until it returns `want` (or cancel / `timeout`). Returns
/// whether the state was reached.
pub fn wait_for_media(
    ready: &mut dyn FnMut() -> Result<bool, RipError>,
    want: bool,
    poll: Duration,
    timeout: Option<Duration>,
    cancel: &CancelToken,
) -> Result<bool, RipError> {
    let start = Instant::now();
    loop {
        if cancel.is_cancelled() {
            return Err(RipError::Cancelled);
        }
        // Transient errors while a disc spins up count as "not ready".
        if ready().unwrap_or(false) == want {
            return Ok(true);
        }
        if timeout.is_some_and(|t| start.elapsed() >= t) {
            return Ok(false);
        }
        std::thread::sleep(poll);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::{SimConfig, SimDisc, SimulatedDrive};
    use crate::toc::TocTrack;

    #[test]
    fn unitmask_and_broadcast() {
        assert_eq!(letters_from_unitmask(1 << 5), vec!['F']);
        assert_eq!(letters_from_unitmask(0b101), vec!['A', 'C']);
        // DEV_BROADCAST_VOLUME: size, type, reserved, unitmask, flags.
        let mut b = Vec::new();
        b.extend_from_slice(&20u32.to_le_bytes());
        b.extend_from_slice(&DBT_DEVTYP_VOLUME.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&(1u32 << 5).to_le_bytes());
        b.extend_from_slice(&DBTF_MEDIA.to_le_bytes());
        b.extend_from_slice(&[0, 0]);
        let c = unsafe { parse_device_change(DBT_DEVICEARRIVAL, b.as_ptr() as isize) }.unwrap();
        assert_eq!(c, MediaChange { kind: MediaChangeKind::Arrival, letters: vec!['F'], media: true });
        assert_eq!(unsafe { parse_device_change(0x0007, b.as_ptr() as isize) }, None);
        assert_eq!(unsafe { parse_device_change(DBT_DEVICEARRIVAL, 0) }, None);
    }

    #[test]
    fn quick_disc_reads_toc_only() {
        let toc = Toc::new(vec![TocTrack::audio(1, 0), TocTrack::audio(2, 750)], 1500).unwrap();
        let mut d = SimulatedDrive::new(SimDisc::generated(toc, 1), SimConfig::default());
        let q = quick_disc_from(&mut d).unwrap().unwrap();
        assert_eq!(q.audio_tracks, 2);
        assert_eq!(q.audio_frames, 1500);
        assert_eq!(d.stats.read_calls + d.stats.q_reads, 0, "no sector reads");
        d.disc = None;
        assert_eq!(quick_disc_from(&mut d).unwrap(), None);
        let mut n = 0;
        let r = wait_for_media(
            &mut || {
                n += 1;
                Ok(n >= 3)
            },
            true,
            Duration::from_millis(1),
            None,
            &CancelToken::new(),
        );
        assert!(r.unwrap());
    }
}
