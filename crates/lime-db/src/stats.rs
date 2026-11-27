//! When a play or a skip counts (spec 01 §3).

/// Facts about how playback of one track ended.
#[derive(Debug, Clone, Copy)]
pub struct PlaybackEnd {
    /// Start of the playable range (0 unless the track has a start time).
    pub start_ms: u64,
    /// End of the playable range (track duration unless a stop time is set).
    pub stop_ms: u64,
    /// Position at which playback ended or was left.
    pub pos_ms: u64,
    pub is_video: bool,
    /// The user moved on (Next, picked another track). Automatic advance and
    /// stop do not record skips.
    pub user_initiated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Play,
    Skip,
    Nothing,
}

const MIN: u64 = 60_000;

pub fn classify(e: PlaybackEnd) -> Outcome {
    let length = e.stop_ms.saturating_sub(e.start_ms);
    let margin = if e.is_video && length >= 65 * MIN {
        6 * MIN
    } else if length >= 20 * MIN {
        2 * MIN
    } else {
        10_000
    };
    if e.pos_ms >= e.stop_ms.saturating_sub(margin) {
        return Outcome::Play;
    }
    let skip_window = e.start_ms + 2_000..=e.start_ms + 20_000;
    if e.user_initiated && length > 20_000 && skip_window.contains(&e.pos_ms) {
        return Outcome::Skip;
    }
    Outcome::Nothing
}

#[cfg(test)]
mod tests {
    use super::*;

    fn end(stop: u64, pos: u64, user: bool) -> PlaybackEnd {
        PlaybackEnd {
            start_ms: 0,
            stop_ms: stop,
            pos_ms: pos,
            is_video: false,
            user_initiated: user,
        }
    }

    #[test]
    fn plays() {
        assert_eq!(classify(end(200_000, 190_000, false)), Outcome::Play); // within last 10 s
        assert_eq!(classify(end(200_000, 189_999, false)), Outcome::Nothing);
        assert_eq!(classify(end(25 * MIN, 23 * MIN, true)), Outcome::Play); // 2-minute margin
        let video = PlaybackEnd {
            is_video: true,
            ..end(70 * MIN, 64 * MIN, false)
        };
        assert_eq!(classify(video), Outcome::Play); // 6-minute margin
    }

    #[test]
    fn skips() {
        assert_eq!(classify(end(200_000, 2_000, true)), Outcome::Skip);
        assert_eq!(classify(end(200_000, 20_000, true)), Outcome::Skip);
        assert_eq!(classify(end(200_000, 20_001, true)), Outcome::Nothing);
        assert_eq!(classify(end(200_000, 1_999, true)), Outcome::Nothing);
        assert_eq!(classify(end(200_000, 5_000, false)), Outcome::Nothing); // auto-advance/stop
        assert_eq!(classify(end(20_000, 5_000, true)), Outcome::Nothing); // too short
    }
}
