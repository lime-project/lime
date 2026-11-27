//! Verification services and disc identifiers (spec 03).
//!
//! Network access is never performed directly: lookups take an injected
//! [`HttpGet`] closure so the host application decides on the HTTP stack,
//! caching and offline mode. Failures are "not checked", never "inaccurate".

pub mod accuraterip;
pub mod ctdb;
pub mod musicbrainz;

use crate::toc::{Toc, LEAD_IN_FRAMES};

/// Minimal HTTP response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Injected HTTP GET: URL → response, or a transport error string.
pub type HttpGet<'a> = &'a dyn Fn(&str) -> Result<HttpResponse, String>;

/// Classic freedb/CDDB disc id over all tracks (including data tracks).
pub fn freedb_id(toc: &Toc) -> u32 {
    let digit_sum = |mut n: i32| {
        let mut s = 0;
        while n > 0 {
            s += n % 10;
            n /= 10;
        }
        s
    };
    let secs = |lba: i32| (lba + LEAD_IN_FRAMES) / 75;
    let n: i32 = toc.tracks.iter().map(|t| digit_sum(secs(t.start))).sum();
    let t = secs(toc.leadout) - secs(toc.tracks[0].start);
    (((n % 0xFF) as u32) << 24) | ((t as u32) << 8) | toc.tracks.len() as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::toc::TocTrack;

    #[test]
    fn freedb_formula() {
        // Offsets (incl. 150) 150, 15363, 32314, 46592, 63414, 80489; lead-out 95462.
        let starts = [0, 15213, 32164, 46442, 63264, 80339];
        let toc = Toc::new(
            starts.iter().enumerate().map(|(i, &s)| TocTrack::audio(i as u8 + 1, s)).collect(),
            95312,
        )
        .unwrap();
        // seconds: 2, 204, 430, 621, 845, 1073 → digit sums 2+6+7+9+17+11 = 52
        // total = 1272 - 2 = 1270 = 0x4F6
        assert_eq!(freedb_id(&toc), (52 << 24) | (0x4F6 << 8) | 6);
    }
}
