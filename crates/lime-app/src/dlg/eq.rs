//! Equalizer (Controls > Equalizer): on / off, a preset, the pre-amp and
//! ten bands (±12 dB). Changes are heard at once; Cancel puts the old
//! settings back. Ported from the Win32 build's dialogs/eq.rs.

use super::{Dialog, Ui};
use crate::app;
use crate::settings::Settings;
use lime_audio::{eq_presets, EQ_BANDS};

/// Slider steps are tenths of a dB.
fn pos(db: f32) -> i32 {
    (db * 10.0).round().clamp(-120.0, 120.0) as i32
}

fn gain(pos: i32) -> f32 {
    pos as f32 / 10.0
}

fn freq_label(f: f32) -> String {
    if f >= 1000.0 {
        format!("{}K", (f / 1000.0) as u32)
    } else {
        format!("{}", f as u32)
    }
}

fn db_text(p: i32) -> String {
    let g = gain(p);
    if g.abs() < 0.05 {
        "0".into()
    } else {
        format!("{g:+.1}")
    }
}

pub struct Eq {
    on: bool,
    /// 0 = Manual, else preset index + 1.
    preset: usize,
    preamp: i32,
    bands: [i32; 10],
    before: Settings,
}

pub fn open() {
    let s = app::settings();
    let preset = eq_presets().iter().position(|p| p.name == s.eq_preset).map_or(0, |i| i + 1);
    let d = Eq { on: s.eq_enabled, preset, preamp: pos(s.eq_preamp), bands: s.eq_gains.map(pos), before: s };
    super::open("eq", d, false);
}

impl Eq {
    fn apply(&self) {
        let (on, preamp, gains, preset) = (self.on, gain(self.preamp), self.bands.map(gain), self.preset);
        app::update_settings(|st| {
            st.eq_enabled = on;
            st.eq_preamp = preamp;
            st.eq_gains = gains;
            st.eq_preset = if preset > 0 { eq_presets()[preset - 1].name.to_string() } else { "Manual".into() };
        });
        app::apply_audio_settings();
    }

    fn load_preset(&mut self) {
        if let Some(p) = self.preset.checked_sub(1).and_then(|i| eq_presets().get(i)) {
            self.preamp = pos(p.preamp_db);
            self.bands = p.gains_db.map(pos);
            self.on = true;
        }
    }

    fn restore(&self) {
        let b = self.before.clone();
        app::update_settings(|st| {
            st.eq_enabled = b.eq_enabled;
            st.eq_preamp = b.eq_preamp;
            st.eq_gains = b.eq_gains;
            st.eq_preset = b.eq_preset.clone();
        });
        app::apply_audio_settings();
    }
}

const W: f32 = 540.0;
const H: f32 = 346.0;
/// Slider column tops / height.
const SY: f32 = 66.0;
const SH: f32 = 196.0;

impl Dialog for Eq {
    fn title(&self) -> String {
        "Equalizer".into()
    }

    fn size(&self) -> (f32, f32) {
        (W, H)
    }

    fn cancel(&mut self) -> bool {
        self.restore();
        true
    }

    fn ui(&mut self, u: &mut Ui) {
        let mut changed = false;
        changed |= u.check((18.0, 16.0, 120.0, 22.0), "Equalizer on", &mut self.on);
        u.label_right((238.0, 16.0, 70.0, 22.0), "Preset");
        let mut names: Vec<&str> = vec!["Manual"];
        names.extend(eq_presets().iter().map(|p| p.name));
        if u.combo((316.0, 14.0, 206.0, 26.0), &names, &mut self.preset) {
            self.load_preset();
            changed = true;
        }

        // The dB scale.
        let dim = u.dim();
        let font = crate::skin::font(crate::skin::Font::Normal);
        let scale = [(SY, "+12 dB"), (SY + SH / 2.0, "0 dB"), (SY + SH, "\u{2212}12 dB")];
        for (y, t) in scale {
            u.text((10.0, y - 9.0, 50.0, 18.0), t, dim, font, lime_ui::dt::RIGHT | lime_ui::dt::VCENTER | lime_ui::dt::SINGLELINE);
        }
        let mut moved = false;
        // Pre-amp, set apart from the bands.
        let ink = u.ink();
        u.text((62.0, SY - 26.0, 44.0, 16.0), &db_text(self.preamp), ink, font, lime_ui::dt::CENTER | lime_ui::dt::SINGLELINE);
        moved |= u.vslider((70.0, SY - 6.0, 28.0, SH + 12.0), -120, 120, &mut self.preamp);
        u.text((56.0, SY + SH + 12.0, 56.0, 16.0), "Preamp", dim, font, lime_ui::dt::CENTER | lime_ui::dt::SINGLELINE);
        u.paint((122.0, SY - 6.0, 1.0, SH + 12.0), |c, r| {
            let sk = crate::skin::cur();
            c.fill(&lime_ui::Rect::new(r.left, r.top, r.left + lime_ui::px(1.0).max(1), r.bottom), crate::skin::mix(sk.dialog_bg, sk.dialog_text, 0.15));
        });
        for (i, f) in EQ_BANDS.iter().enumerate() {
            let x = 138.0 + i as f32 * 38.5;
            u.text((x - 8.0, SY - 26.0, 44.0, 16.0), &db_text(self.bands[i]), ink, font, lime_ui::dt::CENTER | lime_ui::dt::SINGLELINE);
            moved |= u.vslider((x, SY - 6.0, 28.0, SH + 12.0), -120, 120, &mut self.bands[i]);
            u.text((x - 8.0, SY + SH + 12.0, 44.0, 16.0), &freq_label(*f), dim, font, lime_ui::dt::CENTER | lime_ui::dt::SINGLELINE);
        }
        if moved {
            // A slider moved: the curve is the user's own now.
            self.preset = 0;
            changed = true;
        }

        let by = H - 42.0;
        if u.button((18.0, by, 90.0, 26.0), "Flat") {
            self.preamp = 0;
            self.bands = [0; 10];
            self.preset = 0;
            changed = true;
        }
        if u.default_button((W - 196.0, by, 86.0, 26.0), "OK") {
            self.apply();
            app::save_settings();
            u.close();
        }
        if u.button((W - 102.0, by, 86.0, 26.0), "Cancel") {
            self.restore();
            u.close();
        }
        if changed {
            self.apply();
            u.changed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_mapping() {
        for g in [-12.0f32, -3.5, 0.0, 4.5, 12.0] {
            assert!((gain(pos(g)) - g).abs() < 1e-4);
        }
        assert_eq!(pos(20.0), 120, "clamped to the slider");
        assert_eq!(freq_label(16000.0), "16K");
        assert_eq!(freq_label(125.0), "125");
        assert_eq!(db_text(0), "0");
        assert_eq!(db_text(35), "+3.5");
        assert_eq!(db_text(-120), "-12.0");
    }
}
