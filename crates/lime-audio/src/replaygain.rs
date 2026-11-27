//! Playback-time ReplayGain (spec 06 §6).

use crate::PlaybackOrder;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RgMode {
    None,
    #[default]
    Track,
    Album,
    /// Album for ordered playback orders, track for shuffle/random.
    ByPlaybackOrder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RgProcessing {
    None,
    #[default]
    ApplyGain,
    ApplyGainPreventClipping,
    PreventClippingOnly,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RgSettings {
    pub mode: RgMode,
    pub processing: RgProcessing,
    /// dB, clamped to ±20.
    pub preamp_with_rg: f32,
    pub preamp_without_rg: f32,
}

impl Default for RgSettings {
    fn default() -> Self {
        Self {
            mode: RgMode::Track,
            processing: RgProcessing::ApplyGainPreventClipping,
            preamp_with_rg: 0.0,
            preamp_without_rg: 0.0,
        }
    }
}

/// Per-track ReplayGain values (None = not tagged).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RgInfo {
    pub track_gain: Option<f32>,
    pub album_gain: Option<f32>,
    pub track_peak: Option<f32>,
    pub album_peak: Option<f32>,
}

/// Linear scale factor to apply to samples.
pub fn scale(info: &RgInfo, s: &RgSettings, order: PlaybackOrder) -> f32 {
    let album = match s.mode {
        RgMode::None => return 1.0,
        RgMode::Track => false,
        RgMode::Album => true,
        RgMode::ByPlaybackOrder => order.is_ordered(),
    };
    let (gain, peak) = if album {
        (info.album_gain.or(info.track_gain), info.album_peak.or(info.track_peak))
    } else {
        (info.track_gain, info.track_peak)
    };
    let apply_gain = matches!(s.processing, RgProcessing::ApplyGain | RgProcessing::ApplyGainPreventClipping);
    let prevent_clip = matches!(
        s.processing,
        RgProcessing::ApplyGainPreventClipping | RgProcessing::PreventClippingOnly
    );
    let db = match gain {
        Some(g) => g + s.preamp_with_rg.clamp(-20.0, 20.0),
        None => s.preamp_without_rg.clamp(-20.0, 20.0),
    };
    let mut k = if apply_gain { 10f32.powf(db / 20.0) } else { 1.0 };
    if prevent_clip {
        if let Some(p) = peak.filter(|p| *p > 0.0) {
            if p * k > 1.0 {
                k = 1.0 / p;
            }
        }
    }
    k
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rg_rules() {
        let info = RgInfo { track_gain: Some(-6.0), track_peak: Some(0.9), album_gain: None, album_peak: None };
        let s = RgSettings::default();
        let k = scale(&info, &s, PlaybackOrder::Default);
        assert!((k - 10f32.powf(-0.3)).abs() < 1e-6);
        // album falls back to track
        let s2 = RgSettings { mode: RgMode::Album, ..s };
        assert_eq!(scale(&info, &s2, PlaybackOrder::Default), k);
        // clipping prevention caps scale to 1/peak
        let loud = RgInfo { track_gain: Some(6.0), track_peak: Some(0.9), ..info };
        assert!((scale(&loud, &s, PlaybackOrder::Default) - 1.0 / 0.9).abs() < 1e-6);
        // no RG info → preamp_without_rg only
        let s3 = RgSettings { preamp_without_rg: -20.0, processing: RgProcessing::ApplyGain, ..s };
        assert!((scale(&RgInfo::default(), &s3, PlaybackOrder::Default) - 0.1).abs() < 1e-6);
        // disabled
        let s4 = RgSettings { mode: RgMode::None, ..s };
        assert_eq!(scale(&loud, &s4, PlaybackOrder::Default), 1.0);
    }
}
