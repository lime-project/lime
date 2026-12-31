//! Scripted UI runs (`--script FILE`, debugging and tests): drives the real
//! window with simulated input, one step per tick. Lines:
//!
//! ```text
//! move X Y            pointer to (X, Y) in points
//! click X Y [right] [shift] [cmd]   press and release (dclick: double)
//! down [right] / up [right]          press / release where the pointer is
//! drag X1 Y1 X2 Y2    press, move in steps, release
//! key NAME [cmd] [shift] [alt]   return escape tab space up down left right
//!                     backspace delete home end f2, or a letter / digit
//! type TEXT           type text
//! menu ID             a menu bar command
//! wait MS
//! capture FILE        save the next frame as PNG (of the target window)
//! win dialog|main     aim input and captures at the topmost dialog / main window
//! quit
//! ```

use lime_ui::{sim, vk, Button, Mods, WinId};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
enum Step {
    Move(f32, f32),
    Button(Button, bool),
    Key(u16, Mods, Option<String>),
    Mods(Mods),
    Type(String),
    Menu(String),
    Wait(u64),
    Capture(String),
    Win(bool),
    Quit,
}

thread_local! {
    static STEPS: RefCell<VecDeque<Step>> = const { RefCell::new(VecDeque::new()) };
    static UNTIL: RefCell<Option<Instant>> = const { RefCell::new(None) };
    /// Input goes to the topmost dialog.
    static TO_DIALOG: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn key_code(name: &str) -> Option<(u16, Option<String>)> {
    Some(match name.to_ascii_lowercase().as_str() {
        "return" | "enter" => (vk::RETURN, None),
        "escape" | "esc" => (vk::ESCAPE, None),
        "tab" => (vk::TAB, None),
        "space" => (vk::SPACE, Some(" ".into())),
        "up" => (vk::UP, None),
        "down" => (vk::DOWN, None),
        "left" => (vk::LEFT, None),
        "right" => (vk::RIGHT, None),
        "backspace" => (vk::BACK, None),
        "delete" => (vk::DELETE, None),
        "home" => (vk::HOME, None),
        "end" => (vk::END, None),
        "f2" => (vk::F1 + 1, None),
        s if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() => (s.to_ascii_uppercase().as_bytes()[0] as u16, Some(s.to_string())),
        _ => return None,
    })
}

fn mods_of(words: &str) -> Mods {
    let mut m = Mods::default();
    for w in words.split_whitespace() {
        match w {
            "cmd" => m.cmd = true,
            "shift" => m.shift = true,
            "alt" => m.alt = true,
            _ => {}
        }
    }
    if cfg!(target_os = "macos") {
        m.logo = m.cmd;
    } else {
        m.ctrl = m.cmd;
    }
    m
}

/// Parse a script; errors name the line.
fn parse(text: &str) -> Result<Vec<Step>, String> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (cmd, rest) = line.split_once(' ').unwrap_or((line, ""));
        let nums: Vec<f32> = rest.split_whitespace().filter_map(|t| t.parse().ok()).collect();
        let bad = || format!("line {}: {line}", n + 1);
        let xy = |i: usize| -> Result<(f32, f32), String> { Ok((*nums.get(i).ok_or_else(bad)?, *nums.get(i + 1).ok_or_else(bad)?)) };
        match cmd {
            "move" => {
                let (x, y) = xy(0)?;
                out.push(Step::Move(x, y));
            }
            "click" | "dclick" | "rclick" => {
                let (x, y) = xy(0)?;
                let b = if cmd == "rclick" || rest.contains("right") { Button::Right } else { Button::Left };
                let m = mods_of(rest);
                out.push(Step::Move(x, y));
                out.push(Step::Mods(m));
                for _ in 0..if cmd == "dclick" { 2 } else { 1 } {
                    out.push(Step::Button(b, true));
                    out.push(Step::Button(b, false));
                }
                out.push(Step::Mods(Mods::default()));
            }
            "down" | "up" => {
                let b = if rest.contains("right") { Button::Right } else { Button::Left };
                out.push(Step::Button(b, cmd == "down"));
            }
            "drag" => {
                let (x1, y1) = xy(0)?;
                let (x2, y2) = xy(2)?;
                out.push(Step::Move(x1, y1));
                out.push(Step::Button(Button::Left, true));
                for i in 1..=8 {
                    let t = i as f32 / 8.0;
                    out.push(Step::Move(x1 + (x2 - x1) * t, y1 + (y2 - y1) * t));
                }
                out.push(Step::Button(Button::Left, false));
            }
            "key" => {
                let mut it = rest.split_whitespace();
                let name = it.next().ok_or_else(bad)?;
                let (code, text) = key_code(name).ok_or_else(bad)?;
                let mut m = Mods::default();
                for w in it {
                    match w {
                        "cmd" => m.cmd = true,
                        "shift" => m.shift = true,
                        "alt" => m.alt = true,
                        _ => return Err(bad()),
                    }
                }
                if cfg!(target_os = "macos") {
                    m.logo = m.cmd;
                } else {
                    m.ctrl = m.cmd;
                }
                out.push(Step::Key(code, m, text));
            }
            "type" => out.push(Step::Type(rest.to_string())),
            "menu" => out.push(Step::Menu(rest.trim().to_string())),
            "wait" => out.push(Step::Wait(nums.first().copied().ok_or_else(bad)? as u64)),
            "capture" => out.push(Step::Capture(rest.trim().to_string())),
            "quit" => out.push(Step::Quit),
            "win" => out.push(Step::Win(rest.trim() == "dialog")),
            _ => return Err(bad()),
        }
    }
    Ok(out)
}

/// Load `--script FILE`; true when there is one to run.
pub fn load(path: &str) -> bool {
    match std::fs::read_to_string(path).map_err(|e| e.to_string()).and_then(|t| parse(&t)) {
        Ok(steps) => {
            STEPS.with(|s| *s.borrow_mut() = steps.into());
            true
        }
        Err(e) => {
            eprintln!("script: {e}");
            false
        }
    }
}

/// Run the next step (called on a timer).
pub fn tick(win: WinId) {
    if UNTIL.with(|u| u.borrow().is_some_and(|t| Instant::now() < t)) {
        return;
    }
    let Some(step) = STEPS.with(|s| s.borrow_mut().pop_front()) else { return };
    let dialog = TO_DIALOG.with(|d| d.get());
    let win = if dialog { crate::dlg::top().unwrap_or(win) } else { win };
    let k = lime_ui::scale() as f32;
    let p = |v: f32| (v * k).round() as i32;
    match step {
        Step::Move(x, y) => sim::pointer_move(win, p(x), p(y)),
        Step::Button(b, down) => sim::button(win, b, down),
        Step::Mods(m) => sim::mods(win, m),
        Step::Key(code, m, text) => {
            sim::mods(win, m);
            sim::key(win, code, text.as_deref().filter(|_| !m.cmd));
            sim::mods(win, Mods::default());
        }
        Step::Type(t) => {
            for ch in t.chars() {
                sim::key(win, 0, Some(&ch.to_string()));
            }
        }
        Step::Menu(id) => {
            if let Some(p) = lime_ui::proxy() {
                p.post(Box::new(crate::ui::Msg::Menu(id)));
            }
        }
        Step::Wait(ms) => UNTIL.with(|u| *u.borrow_mut() = Some(Instant::now() + Duration::from_millis(ms))),
        Step::Win(d) => TO_DIALOG.with(|x| x.set(d)),
        Step::Capture(f) => {
            lime_ui::capture_window(Some(win), f);
            // Give the frame time to be drawn.
            UNTIL.with(|u| *u.borrow_mut() = Some(Instant::now() + Duration::from_millis(150)));
        }
        Step::Quit => lime_ui::quit(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_parse() {
        let s = parse("# comment\nclick 10 20\nrclick 5 5\ndrag 0 0 10 10\nkey return\nkey a cmd shift\ntype hi there\nwait 100\ncapture /tmp/x.png\nquit").unwrap();
        assert!(matches!(s[0], Step::Move(10.0, 20.0)));
        let presses: Vec<Button> = s.iter().filter_map(|x| if let Step::Button(b, true) = x { Some(*b) } else { None }).collect();
        // click, rclick, drag.
        assert_eq!(presses, [Button::Left, Button::Right, Button::Left]);
        let shifted = parse("click 1 2 shift").unwrap();
        assert!(shifted.iter().any(|x| matches!(x, Step::Mods(m) if m.shift)));
        assert!(s.iter().any(|x| matches!(x, Step::Key(vk::RETURN, _, _))));
        assert!(s.iter().any(|x| matches!(x, Step::Key(0x41, m, _) if m.cmd && m.shift)));
        assert!(s.iter().any(|x| matches!(x, Step::Type(t) if t == "hi there")));
        assert!(parse("click 10").is_err());
        assert!(parse("key nosuchkey").is_err());
        assert!(parse("frobnicate").is_err());
    }
}
