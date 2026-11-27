//! Frame pump: while active, a thread waits for the monitor's vertical blank
//! (or, where that wait does not block, as on variable-refresh displays, for
//! the compositor / DWM's predicted next vblank) and posts one frame message
//! to its window (one in flight at most). Idle: the thread sleeps and
//! nothing is drawn.

use super::Output;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

/// Nominal frame time (no vblank timing available).
pub const FRAME: Duration = Duration::from_micros(16_667);

pub struct Pump {
    m: Mutex<PumpSt>,
    cv: Condvar,
    inflight: AtomicBool,
}

#[derive(Default)]
struct PumpSt {
    active: bool,
    quit: bool,
    out: Option<Output>,
    hwnd: isize,
    msg: u32,
}

impl Pump {
    pub const fn new() -> Pump {
        Pump {
            m: Mutex::new(PumpSt { active: false, quit: false, out: None, hwnd: 0, msg: 0 }),
            cv: Condvar::new(),
            inflight: AtomicBool::new(false),
        }
    }

    fn st(&self) -> std::sync::MutexGuard<'_, PumpSt> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Start the pump thread posting `msg` to `hwnd` (call once).
    pub fn start(&'static self, name: &str, hwnd: isize, msg: u32) {
        {
            let mut g = self.st();
            g.hwnd = hwnd;
            g.msg = msg;
            g.quit = false;
        }
        let _ = std::thread::Builder::new().name(name.into()).spawn(move || self.main());
    }

    /// Run (`on`) or idle. `out`: the monitor to pace by (taken when
    /// switching on).
    pub fn set(&self, on: bool, out: impl FnOnce() -> Option<Output>) {
        let mut g = self.st();
        if g.active == on {
            return;
        }
        g.active = on;
        if on {
            g.out = out();
            self.cv.notify_one();
        }
    }

    pub fn active(&self) -> bool {
        self.st().active
    }

    /// The posted frame message arrived (allow the next one).
    pub fn arrived(&self) {
        self.inflight.store(false, Ordering::Release);
    }

    pub fn quit(&self) {
        self.st().quit = true;
        self.cv.notify_all();
    }

    fn main(&self) {
        use windows_sys::Win32::System::Threading::{CreateWaitableTimerExW, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS};
        // Pacing: the output's vblank if waiting on it really blocks; else the
        // compositor (DwmFlush); else sleep to the next vblank predicted from
        // DWM's timing (variable-refresh displays return from both at once).
        let (mut vb_ok, mut dwm_ok) = (true, true);
        let (mut vb_miss, mut dwm_miss) = (0u32, 0u32);
        let timer = unsafe { CreateWaitableTimerExW(null(), null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS) };
        let blocked = |t: Instant| t.elapsed() >= Duration::from_micros(1500);
        loop {
            let (out, hwnd, msg) = {
                let mut g = self.st();
                while !g.active && !g.quit {
                    g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
                }
                if g.quit {
                    unsafe { CloseHandle(timer) };
                    return;
                }
                (g.out.clone(), g.hwnd, g.msg)
            };
            let mut waited = false;
            if vb_ok {
                let t = Instant::now();
                if out.as_ref().is_some_and(|o| o.wait_vblank()) && blocked(t) {
                    waited = true;
                    vb_miss = 0;
                } else {
                    vb_miss += 1;
                    vb_ok = vb_miss < 8;
                }
            }
            if !waited && dwm_ok {
                let t = Instant::now();
                if unsafe { windows_sys::Win32::Graphics::Dwm::DwmFlush() } >= 0 && blocked(t) {
                    waited = true;
                    dwm_miss = 0;
                } else {
                    dwm_miss += 1;
                    dwm_ok = dwm_miss < 8;
                }
            }
            if !waited {
                sleep_to_vblank(timer);
            }
            if !self.inflight.swap(true, Ordering::AcqRel) {
                unsafe { PostMessageW(hwnd as HWND, msg, 0, 0) };
            }
        }
    }
}

/// Sleep until just after the next vblank as DWM predicts it (a frame when
/// there is no timing).
fn sleep_to_vblank(timer: HANDLE) {
    use windows_sys::Win32::Graphics::Dwm::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
    use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    use windows_sys::Win32::System::Threading::{SetWaitableTimer, WaitForSingleObject};
    unsafe {
        let mut ti: DWM_TIMING_INFO = zeroed();
        ti.cbSize = size_of::<DWM_TIMING_INFO>() as u32;
        let (mut now, mut freq) = (0i64, 0i64);
        let ok = DwmGetCompositionTimingInfo(null_mut(), &mut ti) >= 0
            && QueryPerformanceCounter(&mut now) != 0
            && QueryPerformanceFrequency(&mut freq) != 0
            && ti.qpcRefreshPeriod > 0
            && freq > 0;
        let wait_100ns = if ok {
            let (period, last) = (ti.qpcRefreshPeriod as i64, ti.qpcVBlank as i64);
            let k = (now - last).div_euclid(period) + 1;
            let next = last + k * period;
            // Just after the vblank: the frame is drawn for the one after.
            ((next - now) as f64 * 1e7 / freq as f64) as i64 + 5_000
        } else {
            FRAME.as_micros() as i64 * 10
        };
        let due = -wait_100ns.clamp(10_000, 500_000);
        if timer.is_null() || SetWaitableTimer(timer, &due, 0, None, null(), 0) == 0 {
            std::thread::sleep(Duration::from_micros((wait_100ns / 10).clamp(1_000, 50_000) as u64));
        } else {
            WaitForSingleObject(timer, 100);
        }
    }
}
