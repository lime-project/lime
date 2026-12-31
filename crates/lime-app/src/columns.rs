//! Song-list columns: identity, header text, width, alignment, sort key and
//! cell text. The visible set and order is a user setting.

use lime_db::{SortBy, TrackDetail, TrackRow};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Col {
    Playing,
    Name,
    Time,
    Artist,
    Album,
    Genre,
    Rating,
    Plays,
    Year,
    AlbumArtist,
    Composer,
    Grouping,
    Bpm,
    BitRate,
    SampleRate,
    Kind,
    Size,
    DateAdded,
    LastPlayed,
    Skips,
    TrackNo,
    DiscNo,
    Comments,
}

pub const DEFAULT_COLUMNS: [&str; 8] = ["playing", "name", "time", "artist", "album", "genre", "rating", "plays"];

/// Columns offered in the header context menu (all but the playing mark).
pub const CHOOSABLE: [Col; 22] = [
    Col::Name,
    Col::Time,
    Col::Artist,
    Col::Album,
    Col::AlbumArtist,
    Col::Genre,
    Col::Composer,
    Col::Grouping,
    Col::Year,
    Col::TrackNo,
    Col::DiscNo,
    Col::Rating,
    Col::Plays,
    Col::Skips,
    Col::LastPlayed,
    Col::DateAdded,
    Col::Bpm,
    Col::BitRate,
    Col::SampleRate,
    Col::Kind,
    Col::Size,
    Col::Comments,
];

impl Col {
    pub const ALL: [Col; 23] = [
        Col::Playing,
        Col::Name,
        Col::Time,
        Col::Artist,
        Col::Album,
        Col::Genre,
        Col::Rating,
        Col::Plays,
        Col::Year,
        Col::AlbumArtist,
        Col::Composer,
        Col::Grouping,
        Col::Bpm,
        Col::BitRate,
        Col::SampleRate,
        Col::Kind,
        Col::Size,
        Col::DateAdded,
        Col::LastPlayed,
        Col::Skips,
        Col::TrackNo,
        Col::DiscNo,
        Col::Comments,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Col::Playing => "playing",
            Col::Name => "name",
            Col::Time => "time",
            Col::Artist => "artist",
            Col::Album => "album",
            Col::Genre => "genre",
            Col::Rating => "rating",
            Col::Plays => "plays",
            Col::Year => "year",
            Col::AlbumArtist => "album_artist",
            Col::Composer => "composer",
            Col::Grouping => "grouping",
            Col::Bpm => "bpm",
            Col::BitRate => "bit_rate",
            Col::SampleRate => "sample_rate",
            Col::Kind => "kind",
            Col::Size => "size",
            Col::DateAdded => "date_added",
            Col::LastPlayed => "last_played",
            Col::Skips => "skips",
            Col::TrackNo => "track_no",
            Col::DiscNo => "disc_no",
            Col::Comments => "comments",
        }
    }

    pub fn from_key(k: &str) -> Option<Col> {
        Col::ALL.into_iter().find(|c| c.key() == k)
    }

    pub fn title(self) -> &'static str {
        match self {
            Col::Playing => "",
            Col::Name => "Name",
            Col::Time => "Time",
            Col::Artist => "Artist",
            Col::Album => "Album",
            Col::Genre => "Genre",
            Col::Rating => "Rating",
            Col::Plays => "Plays",
            Col::Year => "Year",
            Col::AlbumArtist => "Album Artist",
            Col::Composer => "Composer",
            Col::Grouping => "Grouping",
            Col::Bpm => "BPM",
            Col::BitRate => "Bit Rate",
            Col::SampleRate => "Sample Rate",
            Col::Kind => "Kind",
            Col::Size => "Size",
            Col::DateAdded => "Date Added",
            Col::LastPlayed => "Last Played",
            Col::Skips => "Skips",
            Col::TrackNo => "Track #",
            Col::DiscNo => "Disc #",
            Col::Comments => "Comments",
        }
    }

    /// Default width at 96 dpi.
    pub fn width(self) -> i32 {
        match self {
            Col::Playing => 22,
            Col::Name => 260,
            Col::Time => 54,
            Col::Artist | Col::AlbumArtist | Col::Composer => 170,
            Col::Album => 200,
            Col::Genre | Col::Grouping => 110,
            Col::Rating => 76,
            Col::Plays | Col::Skips | Col::Bpm | Col::Year => 50,
            Col::BitRate | Col::SampleRate | Col::Size => 76,
            Col::Kind => 60,
            Col::DateAdded | Col::LastPlayed => 120,
            Col::TrackNo | Col::DiscNo => 60,
            Col::Comments => 180,
        }
    }

    pub fn right(self) -> bool {
        matches!(
            self,
            Col::Time | Col::Plays | Col::Year | Col::Bpm | Col::BitRate | Col::SampleRate | Col::Size | Col::Skips | Col::TrackNo | Col::DiscNo
        )
    }

    pub fn sort(self) -> Option<SortBy> {
        Some(match self {
            Col::Name => SortBy::Title,
            Col::Time => SortBy::Duration,
            Col::Artist => SortBy::Artist,
            Col::Album | Col::AlbumArtist | Col::TrackNo | Col::DiscNo => SortBy::Album,
            Col::Genre => SortBy::Genre,
            Col::Rating => SortBy::Rating,
            Col::Plays => SortBy::PlayCount,
            Col::Year => SortBy::Year,
            Col::DateAdded => SortBy::DateAdded,
            Col::LastPlayed => SortBy::LastPlayed,
            _ => return None,
        })
    }

    /// Needs fields not in [`TrackRow`] (fetched per row via `Db::track`).
    pub fn needs_detail(self) -> bool {
        matches!(self, Col::Composer | Col::Grouping | Col::Bpm | Col::SampleRate | Col::Skips | Col::Comments | Col::TrackNo | Col::DiscNo)
    }

    /// Text of a cell (not used for Playing / Rating).
    pub fn text(self, r: &TrackRow, d: Option<&TrackDetail>) -> String {
        let opt = |v: Option<String>| v.unwrap_or_default();
        match self {
            Col::Playing | Col::Rating => String::new(),
            Col::Name => r.title.clone(),
            Col::Time => crate::app::fmt_time(r.duration_ms / 1000),
            Col::Artist => r.artist.clone(),
            Col::Album => r.album.clone(),
            Col::Genre => r.genre.clone(),
            Col::Plays => nz(r.play_count as u64),
            Col::Year => r.year.map(|y| y.to_string()).unwrap_or_default(),
            Col::AlbumArtist => r.album_artist.clone(),
            Col::BitRate => r.bitrate.map(|b| format!("{b} kbps")).unwrap_or_default(),
            Col::Kind => r.codec.clone(),
            Col::Size => fmt_size(r.size),
            Col::DateAdded => fmt_date(Some(r.date_added)),
            Col::LastPlayed => fmt_date(r.last_played),
            Col::Composer => opt(d.and_then(|d| d.composer.clone())),
            Col::Grouping => opt(d.and_then(|d| d.grouping.clone())),
            Col::Comments => opt(d.and_then(|d| d.comments.clone())).lines().next().unwrap_or_default().to_string(),
            Col::Bpm => d.and_then(|d| d.bpm).map(|b| b.to_string()).unwrap_or_default(),
            Col::SampleRate => d.and_then(|d| d.sample_rate).map(|s| format!("{:.1} kHz", s as f64 / 1000.0)).unwrap_or_default(),
            Col::Skips => d.map(|d| nz(d.skip_count as u64)).unwrap_or_default(),
            Col::TrackNo => of(d.and_then(|d| d.track_no), d.and_then(|d| d.track_total)),
            Col::DiscNo => of(d.and_then(|d| d.disc_no), d.and_then(|d| d.disc_total)),
        }
    }
}

fn nz(n: u64) -> String {
    if n > 0 { n.to_string() } else { String::new() }
}

fn of(n: Option<u16>, total: Option<u16>) -> String {
    match (n, total) {
        (Some(n), Some(t)) => format!("{n} of {t}"),
        (Some(n), None) => n.to_string(),
        _ => String::new(),
    }
}

pub fn fmt_size(bytes: i64) -> String {
    let b = bytes.max(0) as f64;
    if b >= 1_073_741_824.0 {
        format!("{:.2} GB", b / 1_073_741_824.0)
    } else if b >= 1_048_576.0 {
        format!("{:.1} MB", b / 1_048_576.0)
    } else {
        format!("{:.0} KB", b / 1024.0)
    }
}

/// Local date and time "YYYY-MM-DD HH:MM" for a unix timestamp.
pub fn fmt_date(t: Option<i64>) -> String {
    let Some(t) = t.filter(|t| *t > 0) else { return String::new() };
    let local = t + local_offset();
    let day = lime_smart::Day::from_days(local.div_euclid(86_400));
    let secs = local.rem_euclid(86_400);
    format!("{:04}-{:02}-{:02} {:02}:{:02}", day.year, day.month, day.day, secs / 3600, secs / 60 % 60)
}

/// Local UTC offset in seconds (Windows time zone, without DST nuance for
/// display purposes — uses the current bias).
pub fn local_offset() -> i64 {
    thread_local! {
        static OFF: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
    }
    OFF.with(|o| {
        if let Some(v) = o.get() {
            return v;
        }
        let v = os_offset();
        o.set(Some(v));
        v
    })
}

#[cfg(windows)]
fn os_offset() -> i64 {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    use windows_sys::Win32::System::SystemInformation::GetSystemTime;
    unsafe {
        let mut l: SYSTEMTIME = std::mem::zeroed();
        let mut u: SYSTEMTIME = std::mem::zeroed();
        GetLocalTime(&mut l);
        GetSystemTime(&mut u);
        let secs = |s: &SYSTEMTIME| {
            let d = lime_smart::Day { year: s.wYear as i32, month: s.wMonth as u8, day: s.wDay as u8 }.to_days();
            d * 86_400 + s.wHour as i64 * 3600 + s.wMinute as i64 * 60
        };
        let diff = secs(&l) - secs(&u);
        // Round to the quarter hour.
        (diff as f64 / 900.0).round() as i64 * 900
    }
}

#[cfg(not(windows))]
fn os_offset() -> i64 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_roundtrip() {
        for c in Col::ALL {
            assert_eq!(Col::from_key(c.key()), Some(c));
        }
        for k in DEFAULT_COLUMNS {
            assert!(Col::from_key(k).is_some());
        }
    }

    #[test]
    fn sizes() {
        assert_eq!(fmt_size(2048), "2 KB");
        assert_eq!(fmt_size(5 * 1_048_576), "5.0 MB");
    }
}
