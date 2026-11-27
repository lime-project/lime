//! One-line text prompt (playlist names, rename).

use super::*;

thread_local! {
    static STATE: RefCell<(HWND, Option<String>)> = const { RefCell::new((null_mut(), None)) };
}

const ID_EDIT: usize = 100;

/// Ask for a line of text; `None` if cancelled or left empty.
pub fn ask(title: &str, prompt: &str, initial: &str) -> Option<String> {
    let h = create("LimePrompt", title, 360, 104, proc_);
    label(h, prompt, 12, 14, 336, 18);
    let e = edit(h, initial, 12, 34, 336, ID_EDIT);
    default_button(h, "OK", 186, 68, 78, IDOK as usize);
    button(h, "Cancel", 270, 68, 78, IDCANCEL as usize);
    STATE.with(|s| *s.borrow_mut() = (e, None));
    unsafe { SendMessageW(e, EM_SETSEL, 0, -1) };
    run_modal(h, Some(e));
    STATE.with(|s| s.borrow_mut().1.take()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            match loword(wp) as i32 {
                IDOK => {
                    let e = STATE.with(|s| s.borrow().0);
                    let t = text(e);
                    STATE.with(|s| s.borrow_mut().1 = Some(t));
                    close(h);
                }
                IDCANCEL => close(h),
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            close(h);
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}
