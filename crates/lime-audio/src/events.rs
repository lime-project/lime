//! Engine → app notifications, polled with `Engine::take_events`.
//!
//! Track boundaries are reported when they become *audible* (not when the
//! decoder reaches them), with the exact audible position, so play/skip
//! counting can follow the library rules precisely.

/// Identifies what is playing: an index into the play list given to
/// `set_queue`, or a queue entry by the id returned when it was added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlayItem {
    List(usize),
    UpNext(u64),
}

/// Why a track stopped being audible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    /// Played to its end (gapless/crossfade into the next item, or end of queue).
    Natural,
    /// User changed track (next / prev / play another item / new queue).
    Skipped,
    /// User pressed stop.
    Stopped,
    /// Decoding failed part-way; playback moved on.
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// `item` became audible (from its start, or from a seek target if the
    /// user started it via seek-less play — position is always reported by
    /// the following `Position` events).
    TrackStarted { item: PlayItem, length: Option<f64> },
    /// `item` stopped being audible at `position` seconds.
    TrackFinished { item: PlayItem, position: f64, length: Option<f64>, reason: EndReason },
    /// Periodic (~4 Hz) audible position while playing.
    Position { item: PlayItem, position: f64 },
    /// An item could not be opened or decoded; it is skipped and playback
    /// continues with the next one.
    TrackError { item: PlayItem, message: String },
    /// Nothing more to play (end of list, stop-after-current, or too many
    /// consecutive failures).
    QueueEnded,
    /// The output moved to another device (`fallback` = because the previous
    /// one disappeared or the system default changed).
    DeviceChanged { name: String, fallback: bool },
}
