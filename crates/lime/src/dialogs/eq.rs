//! Equalizer: on/off, preset, pre-amp and ten band sliders (±12 dB).
//! Changes apply live; Cancel restores the previous settings.

use super::*;
use crate::app;
use lime_audio::{eq_presets, EQ_BANDS};

struct St {
    on: HWND,
    preset: HWND,
    preamp: HWND,
    bands: Vec<HWND>,
    values: Vec<HWND>,
    before: crate::settings::Settings,
    building: bool,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

const ID_ON: usize = 100;
const ID_PRESET: usize = 101;
const ID_PREAMP: usize = 102;
const ID_BAND0: usize = 110;

/// Slider position (top = +12 dB) for a gain.
fn pos(db: f32) -> i32 {
    (-db * 10.0).round() as i32
}
fn gain(pos: i32) -> f32 {
    -(pos as f32) / 10.0
}

fn freq_label(f: f32) -> String {
    if f >= 1000.0 { format!("{}K", (f / 1000.0) as u32) } else { format!("{}", f as u32) }
}

pub fn open() {
    let s = app::settings();
    let h = create("LimeEq", "Equalizer", 560, 330, proc_);
    let on = check(h, "On", 14, 12, 60, ID_ON);
    set_checked(on, s.eq_enabled);
    let mut names: Vec<&str> = vec!["Manual"];
    names.extend(eq_presets().iter().map(|p| p.name));
    let preset = combo(h, &names, 360, 10, 186, ID_PRESET);
    let sel = eq_presets().iter().position(|p| p.name == s.eq_preset).map_or(0, |i| i + 1);
    combo_set(preset, sel);
    label(h, "+12 dB", 46, 48, 50, 16);
    label(h, "0 dB", 46, 148, 50, 16);
    label(h, "\u{2212}12 dB", 46, 248, 50, 16);
    let preamp = trackbar(h, true, 14, 44, 30, 220, -120, 120, ID_PREAMP);
    tb_set(preamp, pos(s.eq_preamp));
    label(h, "Preamp", 6, 270, 50, 16);
    let mut bands = Vec::new();
    let mut values = Vec::new();
    for (i, f) in EQ_BANDS.iter().enumerate() {
        let x = 100 + i as i32 * 45;
        let tb = trackbar(h, true, x, 44, 30, 220, -120, 120, ID_BAND0 + i);
        tb_set(tb, pos(s.eq_gains[i]));
        bands.push(tb);
        label(h, &freq_label(*f), x, 270, 40, 16);
        values.push(label(h, &format!("{:+.1}", s.eq_gains[i]), x - 4, 26, 44, 16));
    }
    default_button(h, "OK", 380, 294, 80, IDOK as usize);
    button(h, "Cancel", 466, 294, 80, IDCANCEL as usize);
    ST.with(|st| *st.borrow_mut() = Some(St { on, preset, preamp, bands, values, before: s, building: false }));
    run_modal(h, Some(on));
    ST.with(|st| st.borrow_mut().take());
}

/// Read the controls into the settings and apply them to the engine.
fn apply_from_controls(preset_changed: bool) {
    let Some((on, preamp, gains, preset_idx)) = with(|s| {
        if s.building {
            return None;
        }
        let preset_idx = combo_sel(s.preset).unwrap_or(0);
        if preset_changed && preset_idx > 0 {
            let p = &eq_presets()[preset_idx - 1];
            s.building = true;
            tb_set(s.preamp, pos(p.preamp_db));
            for (tb, g) in s.bands.iter().zip(p.gains_db) {
                tb_set(*tb, pos(g));
            }
            set_checked(s.on, true);
            s.building = false;
        }
        let gains: Vec<f32> = s.bands.iter().map(|b| gain(tb_pos(*b))).collect();
        for (l, g) in s.values.iter().zip(&gains) {
            set_text(*l, &format!("{g:+.1}"));
        }
        Some((checked(s.on), gain(tb_pos(s.preamp)), gains, preset_idx))
    })
    .flatten() else {
        return;
    };
    app::update_settings(|st| {
        st.eq_enabled = on;
        st.eq_preamp = preamp;
        for (i, g) in gains.iter().enumerate() {
            st.eq_gains[i] = *g;
        }
        st.eq_preset = if preset_idx > 0 { eq_presets()[preset_idx - 1].name.to_string() } else { "Manual".into() };
    });
    app::apply_audio_settings();
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let (id, code) = (loword(wp), hiword(wp));
            match id as i32 {
                IDOK => {
                    apply_from_controls(false);
                    app::save_settings();
                    close(h);
                }
                IDCANCEL => {
                    if let Some(before) = with(|s| s.before.clone()) {
                        app::update_settings(|st| {
                            st.eq_enabled = before.eq_enabled;
                            st.eq_preamp = before.eq_preamp;
                            st.eq_gains = before.eq_gains;
                            st.eq_preset = before.eq_preset.clone();
                        });
                        app::apply_audio_settings();
                    }
                    close(h);
                }
                _ => {
                    if id == ID_ON && code == BN_CLICKED as usize {
                        apply_from_controls(false);
                    } else if id == ID_PRESET && code == CBN_SELCHANGE as usize {
                        apply_from_controls(true);
                    }
                }
            }
            0
        }
        WM_VSCROLL => {
            // A slider moved: switch the preset to Manual.
            let ctl = lp as HWND;
            let id = ctl_id(ctl);
            if id == ID_PREAMP || (ID_BAND0..ID_BAND0 + 10).contains(&id) {
                with(|s| {
                    if !s.building {
                        combo_set(s.preset, 0);
                    }
                });
                apply_from_controls(false);
            }
            0
        }
        WM_CLOSE => {
            SendMessageW(h, WM_COMMAND, IDCANCEL as usize, 0);
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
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
        assert!(pos(12.0) < pos(-12.0), "top of a vertical slider is +12 dB");
        assert_eq!(freq_label(16000.0), "16K");
        assert_eq!(freq_label(125.0), "125");
    }
}
