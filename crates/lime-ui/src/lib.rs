//! Lime's cross-platform UI layer: windows and the event loop (winit), GPU
//! presentation (wgpu), a 2D canvas with the drawing operations Lime's
//! painters use (tiny-skia), and text (cosmic-text).
//!
//! The API mirrors the Win32 build on purpose (panels for child windows,
//! `invalidate`, `set_rect`, `set_timer`, `DrawText` flags, COLORREF
//! colours, virtual-key codes) so the existing window code ports over with
//! small, mechanical changes. See `docs/plan-ui-move.md`.

pub mod canvas;
pub mod color;
pub mod event;
pub mod geom;
mod gpu;
pub mod host;
pub mod sys;
pub mod text;

pub use canvas::{fit, flatten, Canvas, Fill, Image};
/// The wgpu version lime-ui draws with (for GPU panels).
pub use wgpu;
/// The 2D rasterizer behind [`Canvas`] (offscreen pixmaps).
pub use tiny_skia;
pub use color::{argb, ca, ka, mix, rgb, wa, ColorRef};
pub use event::{vk, Button, Event, Mods, UserEvent, Wheel};
pub use geom::Rect;
pub use host::{
    add_panel, animate, capture_next, gpu_handles, sim, Render, capture, client_rect, close_window, create_window, drag_window, focus, invalidate, invalidate_everything, invalidate_rect, is_maximized, is_visible, kill_timer,
    minimize, proxy, px, quit, rect, release_capture, remove_panel, run, scale, set_capture, set_cursor, set_flat, set_focus, set_handler, set_opacity, set_rect, set_scale, set_timer,
    set_title, show, stats, toggle_maximize, window_size, set_window_visible, is_window_visible, focus_window, set_window_blocked, set_window_size, capture_window, set_always_on_top, window_position, set_window_position, work_area, Cursor, Panel, PanelId, Proxy, WinId, WindowDesc, WindowHandler,
};
#[cfg(target_os = "macos")]
pub use host::ns_view;
pub use text::{add_font, add_font_data, dt, font_px, line_height, measure, measure_wrapped, set_dpi, FontDesc, FontId};
