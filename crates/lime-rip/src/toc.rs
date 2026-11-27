//! Table of contents model and CD time helpers.

use serde::{Deserialize, Serialize};

use crate::RipError;

/// Stereo 16-bit samples (frames) per CD sector.
pub const SAMPLES_PER_SECTOR: usize = 588;
/// Bytes per stereo sample.
pub const BYTES_PER_SAMPLE: usize = 4;
/// Audio bytes per sector.
pub const BYTES_PER_SECTOR: usize = 2352;
/// C2 error-pointer bytes per sector (one bit per audio byte).
pub const C2_BYTES_PER_SECTOR: usize = 294;
/// Sectors (frames) per second.
pub const FRAMES_PER_SECOND: i64 = 75;
/// The 2-second lead-in offset between LBA and absolute MSF time.
pub const LEAD_IN_FRAMES: i32 = 150;
/// Gap between sessions on an Enhanced CD (CD-Extra): 152 s.
pub const SESSION_GAP_SECTORS: i32 = 11_400;
/// Sample rate of CD audio.
pub const SAMPLE_RATE: u32 = 44_100;

/// One TOC entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocTrack {
    pub number: u8,
    /// Index-01 LBA (0 = first sector after the 2-second lead-in gap).
    pub start: i32,
    pub audio: bool,
    pub pre_emphasis: bool,
    pub copy_permitted: bool,
    pub four_channel: bool,
    pub session: u8,
}

impl TocTrack {
    /// Plain audio track in session 1.
    pub fn audio(number: u8, start: i32) -> Self {
        TocTrack {
            number,
            start,
            audio: true,
            pre_emphasis: false,
            copy_permitted: false,
            four_channel: false,
            session: 1,
        }
    }

    /// Build from a TOC control nibble.
    pub fn from_control(number: u8, start: i32, control: u8, session: u8) -> Self {
        TocTrack {
            number,
            start,
            audio: control & 0x04 == 0,
            pre_emphasis: control & 0x01 != 0,
            copy_permitted: control & 0x02 != 0,
            four_channel: control & 0x08 != 0,
            session,
        }
    }

    /// Control nibble for this track.
    pub fn control(&self) -> u8 {
        (self.pre_emphasis as u8)
            | ((self.copy_permitted as u8) << 1)
            | ((!self.audio as u8) << 2)
            | ((self.four_channel as u8) << 3)
    }
}

/// Disc table of contents.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Toc {
    pub tracks: Vec<TocTrack>,
    /// Lead-out LBA of the last session.
    pub leadout: i32,
}

impl Toc {
    /// Validate and build a TOC.
    pub fn new(tracks: Vec<TocTrack>, leadout: i32) -> Result<Self, RipError> {
        if tracks.is_empty() || tracks.len() > 99 {
            return Err(RipError::InvalidToc(format!("{} tracks", tracks.len())));
        }
        for w in tracks.windows(2) {
            if w[1].number != w[0].number + 1 {
                return Err(RipError::InvalidToc("track numbers not consecutive".into()));
            }
            if w[1].start <= w[0].start {
                return Err(RipError::InvalidToc("track starts not increasing".into()));
            }
        }
        if tracks[0].start < 0 || leadout <= tracks[tracks.len() - 1].start {
            return Err(RipError::InvalidToc("bad lead-out / first track".into()));
        }
        Ok(Toc { tracks, leadout })
    }

    pub fn first_track(&self) -> u8 {
        self.tracks[0].number
    }

    pub fn last_track(&self) -> u8 {
        self.tracks[self.tracks.len() - 1].number
    }

    pub fn track(&self, number: u8) -> Option<&TocTrack> {
        self.tracks.iter().find(|t| t.number == number)
    }

    pub fn audio_tracks(&self) -> impl Iterator<Item = &TocTrack> {
        self.tracks.iter().filter(|t| t.audio)
    }

    pub fn audio_track_count(&self) -> usize {
        self.audio_tracks().count()
    }

    pub fn first_audio(&self) -> Option<&TocTrack> {
        self.audio_tracks().next()
    }

    pub fn last_audio(&self) -> Option<&TocTrack> {
        self.audio_tracks().last()
    }

    /// End (exclusive) of the audio area. For Enhanced CDs (audio followed by a
    /// data track in a later session) this is the data start minus the
    /// 11 400-sector session gap; otherwise the lead-out.
    pub fn audio_leadout(&self) -> i32 {
        let Some(last_audio) = self.last_audio() else {
            return self.leadout;
        };
        match self.tracks.iter().find(|t| t.number > last_audio.number && !t.audio) {
            Some(data) if data.session > last_audio.session => data.start - SESSION_GAP_SECTORS,
            Some(data) => data.start,
            None => self.leadout,
        }
    }

    /// End LBA (exclusive) of a track: next track's index 01, the audio
    /// lead-out for the last audio track, or the lead-out.
    pub fn track_end(&self, number: u8) -> Option<i32> {
        let idx = self.tracks.iter().position(|t| t.number == number)?;
        let t = &self.tracks[idx];
        Some(match self.tracks.get(idx + 1) {
            Some(next) if t.audio && !next.audio => self.audio_leadout(),
            Some(next) => next.start,
            None => self.leadout,
        })
    }

    /// Length of a track in sectors.
    pub fn track_length(&self, number: u8) -> Option<i32> {
        Some(self.track_end(number)? - self.track(number)?.start)
    }

    /// True when `number` is the first audio track.
    pub fn is_first_audio(&self, number: u8) -> bool {
        self.first_audio().map(|t| t.number) == Some(number)
    }

    /// True when `number` is the last audio track.
    pub fn is_last_audio(&self, number: u8) -> bool {
        self.last_audio().map(|t| t.number) == Some(number)
    }
}

/// Format a frame count as `mm:ss:ff` (cue sheet style).
pub fn format_msf(frames: i64) -> String {
    let f = frames.max(0);
    format!("{:02}:{:02}:{:02}", f / (60 * 75), (f / 75) % 60, f % 75)
}

/// Format a frame count as `m:ss.ff` (log style).
pub fn format_time(frames: i64) -> String {
    let f = frames.max(0);
    format!("{}:{:02}.{:02}", f / (60 * 75), (f / 75) % 60, f % 75)
}

/// Format a sample count as `m:ss.ff` with sub-frame precision dropped.
pub fn format_samples(samples: i64) -> String {
    format_time(samples / SAMPLES_PER_SECTOR as i64)
}

/// Convert binary to BCD.
pub fn to_bcd(v: u8) -> u8 {
    ((v / 10) << 4) | (v % 10)
}

/// Convert BCD to binary; `None` for invalid digits.
pub fn from_bcd(v: u8) -> Option<u8> {
    let (hi, lo) = (v >> 4, v & 0x0F);
    (hi < 10 && lo < 10).then_some(hi * 10 + lo)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msf_formatting() {
        assert_eq!(format_msf(0), "00:00:00");
        assert_eq!(format_msf(75 * 61 + 3), "01:01:03");
        assert_eq!(format_time(75 * 61 + 3), "1:01.03");
    }

    #[test]
    fn enhanced_cd_leadout() {
        let mut data = TocTrack::from_control(3, 50_000, 0x04, 2);
        data.audio = false;
        let toc = Toc::new(
            vec![TocTrack::audio(1, 0), TocTrack::audio(2, 20_000), data],
            70_000,
        )
        .unwrap();
        assert_eq!(toc.audio_leadout(), 50_000 - 11_400);
        assert_eq!(toc.track_end(2), Some(38_600));
        assert_eq!(toc.track_end(3), Some(70_000));
        assert!(toc.is_last_audio(2));
    }

    #[test]
    fn bcd() {
        assert_eq!(to_bcd(59), 0x59);
        assert_eq!(from_bcd(0x59), Some(59));
        assert_eq!(from_bcd(0x5A), None);
    }
}
