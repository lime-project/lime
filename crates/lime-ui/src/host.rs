//! Windows, panels and the event loop.
//!
//! The model follows Win32 on purpose, so window code ports over by
//! swapping handles: a window holds **panels** (the old child HWNDs), each
//! a rectangle in window pixels with its own paint and event code, stacked
//! in creation order. Global functions take a [`PanelId`] the way Win32
//! takes an HWND: [`invalidate`], [`set_rect`], [`show`], [`set_timer`],
//! [`set_capture`], [`set_focus`]. Background threads post messages to the
//! UI thread with a [`Proxy`] (the old `PostMessage`).
//!
//! Painting: a panel repaints only when invalidated, into its own pixmap
//! (only the invalid part); the pixmap goes to the GPU as a texture and the
//! window frame is the panels' textures composited in z-order
//! ([`crate::gpu`]).
//!
//! Re-entrancy: events the host generates itself (focus changes, sizes,
//! lost capture) are queued and delivered after the current handler
//! returns, so a panel is never called while it is already running.

use crate::canvas::Canvas;
use crate::color::{parts, ColorRef};
use crate::event::{to_vk, Button, Event, Mods, UserEvent, Wheel};
use crate::geom::Rect;
use crate::gpu::{Gpu, Layer, Presented, WinSurface};
use crate::text;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tiny_skia::Pixmap;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::PhysicalKey;
use winit::window::{Window, WindowId as OsWindowId};

pub use winit::window::CursorIcon as Cursor;

/// A top-level window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WinId(u32);

/// A panel (a rectangle of a window with its own paint and input code).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PanelId(u32);

/// A panel's code.
pub trait Panel {
    /// Paint the panel. The canvas covers the panel (0, 0)..(w, h); only
    /// the invalid part is kept, so painting everything is fine.
    fn paint(&mut self, c: &mut Canvas);

    /// Handle an event; return true when handled (unhandled keys go to the
    /// window's [`WindowHandler::key`]).
    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        let _ = (id, e);
        false
    }

    /// A text field: while focused, keys that type text (no Cmd / Ctrl)
    /// arrive as [`Event::Char`] and never reach window shortcuts (Space
    /// types a space instead of pausing playback).
    fn text_input(&self) -> bool {
        false
    }

    /// A GPU panel: [`Panel::render`] draws its content with wgpu into the
    /// panel's own texture, under what [`Panel::paint`] draws (a
    /// transparent 2D layer on top: captions, controls).
    fn gpu(&self) -> bool {
        false
    }

    /// Draw a GPU panel (when invalidated, and every frame while it
    /// animates, see [`animate`]).
    fn render(&mut self, r: &mut Render) {
        let _ = r;
    }
}

/// What a GPU panel draws with: the shared device, a command encoder
/// submitted after the call, and the panel's target (RGBA8, premultiplied
/// alpha, `width` × `height`).
pub struct Render<'a> {
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub encoder: &'a mut wgpu::CommandEncoder,
    pub target: &'a wgpu::TextureView,
    pub format: wgpu::TextureFormat,
    pub width: u32,
    pub height: u32,
}

/// A window's own code: layout, closing, shortcuts.
pub trait WindowHandler {
    /// The window's client area is now `w` × `h` pixels: place the panels
    /// ([`set_rect`]). Also called once before the window is first shown.
    fn layout(&mut self, win: WinId, w: i32, h: i32);

    /// The user asked to close the window; return false to keep it open.
    fn close_requested(&mut self, win: WinId) -> bool {
        let _ = win;
        true
    }

    /// A key no panel handled (accelerators). Return true when handled.
    fn key(&mut self, win: WinId, vk: u16, mods: Mods) -> bool {
        let _ = (win, vk, mods);
        false
    }
}

/// How to make a window.
#[derive(Clone, Debug)]
pub struct WindowDesc {
    pub title: String,
    /// Client size in logical pixels (96 dpi units on Windows, points on
    /// macOS).
    pub width: f64,
    pub height: f64,
    pub min_width: f64,
    pub min_height: f64,
    /// The system title bar and border (false = Lime draws its own frame).
    pub decorations: bool,
    pub resizable: bool,
    /// Shown where no panel covers the window.
    pub background: ColorRef,
    /// Lime draws the whole window, title bar included. macOS: the title
    /// bar turns transparent and the content runs under it (the traffic
    /// lights stay, over Lime's caption). Elsewhere: no system frame; Lime
    /// draws its caption buttons and the window resizes from its edges.
    pub custom_frame: bool,
    /// Per-pixel alpha: where no panel covers the window (or panels are
    /// translucent) the desktop shows through (rounded windows). Implies
    /// no system frame.
    pub transparent: bool,
    /// Above other apps' windows.
    pub always_on_top: bool,
    /// Outer top-left on screen (logical pixels); None = the system's choice.
    pub position: Option<(f64, f64)>,
    /// Opens hidden (show it with [`set_window_visible`]).
    pub hidden: bool,
    /// A dialog: only the close button (no minimize / zoom).
    pub dialog: bool,
}

impl Default for WindowDesc {
    fn default() -> Self {
        WindowDesc {
            title: "Lime".into(),
            width: 960.0,
            height: 640.0,
            min_width: 320.0,
            min_height: 200.0,
            decorations: true,
            resizable: true,
            background: 0,
            custom_frame: false,
            transparent: false,
            always_on_top: false,
            position: None,
            hidden: false,
            dialog: false,
        }
    }
}

struct Win {
    desc: WindowDesc,
    window: Option<Arc<Window>>,
    surface: Option<WinSurface>,
    /// Panels, bottom to top.
    panels: Vec<PanelId>,
    handler: Option<Rc<RefCell<dyn WindowHandler>>>,
    scale: f64,
    size: (i32, i32),
    /// Something changed: draw a frame.
    needs_frame: bool,
    shown: bool,
    /// Hidden by the app ([`set_window_visible`]): no frames.
    hidden: bool,
    /// A modal window is open over this one: input is dropped and
    /// activating this window activates that one instead.
    blocked_by: Option<WinId>,
    hover: Option<PanelId>,
    pointer: Option<(i32, i32)>,
    mods: Mods,
    /// The pointer is over a resize edge (self-drawn frames).
    on_edge: bool,
    /// A frame could not be shown (window not on screen yet): try again
    /// at this time.
    retry_at: Option<Instant>,
    /// Last button press: (time, x, y, button, click count, panel).
    click: Option<(Instant, i32, i32, Button, u8, PanelId)>,
}

struct Slot {
    win: WinId,
    rect: Rect,
    visible: bool,
    opacity: f32,
    panel: Rc<RefCell<dyn Panel>>,
    pixmap: Option<Pixmap>,
    layer: Option<Layer>,
    /// Part needing a repaint (panel coordinates).
    dirty: Option<Rect>,
    /// GPU panels: their rendered texture, and whether it needs drawing.
    gpu_layer: Option<Layer>,
    gpu_dirty: bool,
    animating: bool,
}

struct Timer {
    panel: PanelId,
    id: u32,
    every: Duration,
    next: Instant,
}

#[derive(Default)]
struct State {
    wins: HashMap<WinId, Win>,
    by_os: HashMap<OsWindowId, WinId>,
    slots: HashMap<PanelId, Slot>,
    focus: Option<PanelId>,
    capture: Option<PanelId>,
    timers: Vec<Timer>,
    gpu: Option<Gpu>,
    instance: Option<wgpu::Instance>,
    next_id: u32,
    queue: VecDeque<(PanelId, Event)>,
    flat: bool,
    scale: f64,
    quit: bool,
    proxy: Option<EventLoopProxy<UserEvent>>,
    frames: u64,
    /// Save the next presented frame here ([`capture_next`]).
    capture_next: Option<(Option<WinId>, std::path::PathBuf)>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State { scale: 1.0, ..Default::default() });
}

fn st<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

// ------------------------------------------------------------------ API ---

/// Make a window. It opens once the event loop runs (or right away when it
/// already does); give it a [`WindowHandler`] and panels before that.
pub fn create_window(desc: WindowDesc) -> WinId {
    st(|s| {
        s.next_id += 1;
        let id = WinId(s.next_id);
        let hidden = desc.hidden;
        s.wins.insert(
            id,
            Win {
                desc,
                window: None,
                surface: None,
                panels: Vec::new(),
                handler: None,
                scale: s.scale,
                size: (0, 0),
                needs_frame: true,
                shown: false,
                hidden,
                blocked_by: None,
                hover: None,
                pointer: None,
                mods: Mods::default(),
                on_edge: false,
                retry_at: None,
                click: None,
            },
        );
        id
    })
}

pub fn set_handler<H: WindowHandler + 'static>(win: WinId, h: Rc<RefCell<H>>) {
    st(|s| {
        if let Some(w) = s.wins.get_mut(&win) {
            w.handler = Some(h);
        }
    })
}

/// Add a panel on top of the window's others. Keep the `Rc` to call the
/// panel's own methods directly.
pub fn add_panel<P: Panel + 'static>(win: WinId, panel: Rc<RefCell<P>>) -> PanelId {
    st(|s| {
        s.next_id += 1;
        let id = PanelId(s.next_id);
        s.slots.insert(id, Slot { win, rect: Rect::default(), visible: true, opacity: 1.0, panel, pixmap: None, layer: None, dirty: None, gpu_layer: None, gpu_dirty: true, animating: false });
        if let Some(w) = s.wins.get_mut(&win) {
            w.panels.push(id);
        }
        id
    })
}

pub fn remove_panel(id: PanelId) {
    st(|s| {
        if let Some(slot) = s.slots.remove(&id) {
            if let Some(w) = s.wins.get_mut(&slot.win) {
                w.panels.retain(|p| *p != id);
                if w.hover == Some(id) {
                    w.hover = None;
                }
                w.needs_frame = true;
            }
        }
        if s.focus == Some(id) {
            s.focus = None;
        }
        if s.capture == Some(id) {
            s.capture = None;
        }
        s.timers.retain(|t| t.panel != id);
    })
}

/// Place a panel (window pixels). A new size repaints it and sends
/// [`Event::Size`].
pub fn set_rect(id: PanelId, r: Rect) {
    let resized = st(|s| {
        let slot = s.slots.get_mut(&id)?;
        if slot.rect == r {
            return None;
        }
        let resized = slot.rect.width() != r.width() || slot.rect.height() != r.height();
        slot.rect = r;
        if resized {
            slot.dirty = Some(Rect::xywh(0, 0, r.width(), r.height()));
        }
        let win = slot.win;
        if let Some(w) = s.wins.get_mut(&win) {
            w.needs_frame = true;
        }
        resized.then_some(())
    });
    if resized.is_some() {
        st(|s| s.queue.push_back((id, Event::Size { w: r.width(), h: r.height() })));
    }
}

/// A panel's rectangle in window pixels.
pub fn rect(id: PanelId) -> Rect {
    st(|s| s.slots.get(&id).map(|x| x.rect).unwrap_or_default())
}

/// A panel's size, as (0, 0, w, h) (Win32 `GetClientRect`).
pub fn client_rect(id: PanelId) -> Rect {
    let r = rect(id);
    Rect::xywh(0, 0, r.width(), r.height())
}

pub fn show(id: PanelId, visible: bool) {
    st(|s| {
        let Some(slot) = s.slots.get_mut(&id) else { return };
        if slot.visible == visible {
            return;
        }
        slot.visible = visible;
        if visible {
            slot.dirty = Some(Rect::xywh(0, 0, slot.rect.width(), slot.rect.height()));
        }
        let win = slot.win;
        if let Some(w) = s.wins.get_mut(&win) {
            w.needs_frame = true;
        }
    })
}

pub fn is_visible(id: PanelId) -> bool {
    st(|s| s.slots.get(&id).is_some_and(|x| x.visible))
}

/// Panel opacity (0..1) when composited.
pub fn set_opacity(id: PanelId, a: f32) {
    st(|s| {
        let Some(slot) = s.slots.get_mut(&id) else { return };
        slot.opacity = a.clamp(0.0, 1.0);
        let win = slot.win;
        if let Some(w) = s.wins.get_mut(&win) {
            w.needs_frame = true;
        }
    })
}

/// Repaint the whole panel.
pub fn invalidate(id: PanelId) {
    let full = Rect::xywh(0, 0, i32::MAX / 4, i32::MAX / 4);
    invalidate_rect(id, full);
}

/// Repaint part of a panel (panel coordinates).
pub fn invalidate_rect(id: PanelId, r: Rect) {
    st(|s| {
        let Some(slot) = s.slots.get_mut(&id) else { return };
        let bounds = Rect::xywh(0, 0, slot.rect.width(), slot.rect.height());
        slot.gpu_dirty = true;
        let Some(r) = r.intersect(&bounds) else { return };
        slot.dirty = Some(slot.dirty.map_or(r, |d| d.union(&r)));
        let win = slot.win;
        if let Some(w) = s.wins.get_mut(&win) {
            w.needs_frame = true;
        }
    })
}

/// Redraw a GPU panel every frame (paced by the display) while `on`.
pub fn animate(id: PanelId, on: bool) {
    st(|s| {
        let Some(slot) = s.slots.get_mut(&id) else { return };
        slot.animating = on;
        slot.gpu_dirty = true;
        let win = slot.win;
        if let Some(w) = s.wins.get_mut(&win) {
            w.needs_frame = true;
        }
    })
}

/// The GPU device and queue (for making textures on worker threads);
/// None until the first window is open.
pub fn gpu_handles() -> Option<(wgpu::Device, wgpu::Queue)> {
    st(|s| s.gpu.as_ref().map(|g| (g.device.clone(), g.queue.clone())))
}

/// Give a panel the keyboard focus (sends [`Event::Focus`]).
pub fn set_focus(id: PanelId) {
    st(|s| {
        if s.focus == Some(id) {
            return;
        }
        if let Some(old) = s.focus.replace(id) {
            s.queue.push_back((old, Event::Focus(false)));
        }
        s.queue.push_back((id, Event::Focus(true)));
    })
}

pub fn focus() -> Option<PanelId> {
    st(|s| s.focus)
}

/// Send all mouse input to `id` until [`release_capture`] (drags).
pub fn set_capture(id: PanelId) {
    st(|s| {
        if let Some(old) = s.capture.replace(id) {
            if old != id {
                s.queue.push_back((old, Event::CaptureLost));
            }
        }
    })
}

pub fn release_capture() {
    st(|s| s.capture = None)
}

pub fn capture() -> Option<PanelId> {
    st(|s| s.capture)
}

/// Send [`Event::Timer`]`(timer)` to `id` every `ms` milliseconds
/// (replaces the same timer).
pub fn set_timer(id: PanelId, timer: u32, ms: u32) {
    st(|s| {
        s.timers.retain(|t| !(t.panel == id && t.id == timer));
        let every = Duration::from_millis(ms.max(1) as u64);
        s.timers.push(Timer { panel: id, id: timer, every, next: Instant::now() + every });
    })
}

pub fn kill_timer(id: PanelId, timer: u32) {
    st(|s| s.timers.retain(|t| !(t.panel == id && t.id == timer)))
}

/// Mouse pointer shape for the window under the pointer.
pub fn set_cursor(c: Cursor) {
    st(|s| {
        for w in s.wins.values() {
            if w.pointer.is_some() {
                if let Some(win) = &w.window {
                    win.set_cursor(c);
                }
            }
        }
    })
}

/// Flatten fills in every following paint (flat skins).
pub fn set_flat(flat: bool) {
    st(|s| {
        if s.flat != flat {
            s.flat = flat;
            invalidate_all(s);
        }
    })
}

/// Repaint every panel of every window (skin change).
pub fn invalidate_everything() {
    st(invalidate_all)
}

fn invalidate_all(s: &mut State) {
    for slot in s.slots.values_mut() {
        slot.dirty = Some(Rect::xywh(0, 0, slot.rect.width(), slot.rect.height()));
    }
    for w in s.wins.values_mut() {
        w.needs_frame = true;
    }
}

/// Scale factor of the main window (1.0 = 96 dpi).
pub fn scale() -> f64 {
    st(|s| s.scale)
}

/// Set the UI scale before any window exists (offscreen rendering and
/// tests; windows set it from the display).
pub fn set_scale(scale: f64) {
    st(|s| s.scale = scale);
    text::set_dpi((96.0 * scale) as f32);
}

/// Logical (96 dpi) units → pixels (the Win32 build's `px`).
pub fn px(v: f32) -> i32 {
    (v as f64 * scale()).round() as i32
}

/// A window's client size in pixels.
pub fn window_size(win: WinId) -> (i32, i32) {
    st(|s| s.wins.get(&win).map_or((0, 0), |w| w.size))
}

pub fn set_title(win: WinId, title: &str) {
    st(|s| {
        if let Some(w) = s.wins.get_mut(&win) {
            w.desc.title = title.to_string();
            if let Some(x) = &w.window {
                x.set_title(title);
            }
        }
    })
}

/// The OS window behind `win` (for system dialogs' parent).
pub(crate) fn os_window_pub(win: WinId) -> Option<Arc<Window>> {
    os_window(win)
}

fn os_window(win: WinId) -> Option<Arc<Window>> {
    st(|s| s.wins.get(&win).and_then(|w| w.window.clone()))
}

/// Show or hide a window (it keeps its panels and state).
pub fn set_window_visible(win: WinId, on: bool) {
    st(|s| {
        if let Some(w) = s.wins.get_mut(&win) {
            w.hidden = !on;
            w.needs_frame = on;
            if let (Some(x), true) = (&w.window, w.shown) {
                x.set_visible(on);
                if on {
                    x.focus_window();
                }
            }
        }
    })
}

pub fn is_window_visible(win: WinId) -> bool {
    st(|s| s.wins.get(&win).is_some_and(|w| !w.hidden))
}

/// Keep a window above other apps' windows (or not).
pub fn set_always_on_top(win: WinId, on: bool) {
    st(|s| {
        if let Some(w) = s.wins.get_mut(&win) {
            w.desc.always_on_top = on;
            if let Some(x) = &w.window {
                x.set_window_level(if on { winit::window::WindowLevel::AlwaysOnTop } else { winit::window::WindowLevel::Normal });
            }
        }
    })
}

/// Bring a window to the front and give it the keyboard.
pub fn focus_window(win: WinId) {
    if let Some(w) = os_window(win) {
        w.focus_window();
    }
}

/// While `by` is Some, `win` takes no input and activating it activates
/// `by` (a modal dialog over it).
pub fn set_window_blocked(win: WinId, by: Option<WinId>) {
    let leave = st(|s| {
        let cap = s.capture;
        let w = s.wins.get_mut(&win)?;
        w.blocked_by = by;
        let hover = if by.is_some() { w.hover.take() } else { None };
        if by.is_some() && cap.is_some_and(|c| w.panels.contains(&c)) {
            s.capture = None;
        }
        hover
    });
    if let Some(h) = leave {
        deliver(h, Event::MouseLeave);
    }
}

/// Resize a window's client area (logical pixels).
pub fn set_window_size(win: WinId, w: f64, h: f64) {
    st(|s| {
        if let Some(x) = s.wins.get_mut(&win) {
            x.desc.width = w;
            x.desc.height = h;
            if let Some(o) = &x.window {
                let _ = o.request_inner_size(LogicalSize::new(w, h));
            }
        }
    })
}

/// Outer top-left of a window on screen (logical pixels).
pub fn window_position(win: WinId) -> Option<(f64, f64)> {
    let w = os_window(win)?;
    let p = w.outer_position().ok()?;
    let l = p.to_logical::<f64>(w.scale_factor());
    Some((l.x, l.y))
}

pub fn set_window_position(win: WinId, x: f64, y: f64) {
    st(|s| {
        if let Some(w) = s.wins.get_mut(&win) {
            w.desc.position = Some((x, y));
            if let Some(o) = &w.window {
                o.set_outer_position(LogicalPosition::new(x, y));
            }
        }
    })
}

/// The usable area of the screen a window is on (logical pixels: x, y,
/// width, height).
pub fn work_area(win: WinId) -> Option<(f64, f64, f64, f64)> {
    let w = os_window(win)?;
    let m = w.current_monitor()?;
    let k = m.scale_factor();
    let p = m.position().to_logical::<f64>(k);
    let z = m.size().to_logical::<f64>(k);
    Some((p.x, p.y, z.width, z.height))
}

/// The window's `NSView` (macOS; native context menus).
#[cfg(target_os = "macos")]
pub fn ns_view(win: WinId) -> Option<*mut std::ffi::c_void> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let w = os_window(win)?;
    let h = w.window_handle().ok()?;
    match h.as_raw() {
        RawWindowHandle::AppKit(a) => Some(a.ns_view.as_ptr()),
        _ => None,
    }
}

/// Start moving the window with the mouse (call on a button press in a
/// custom title bar).
pub fn drag_window(win: WinId) {
    if let Some(w) = os_window(win) {
        let _ = w.drag_window();
    }
}

pub fn minimize(win: WinId) {
    if let Some(w) = os_window(win) {
        w.set_minimized(true);
    }
}

pub fn toggle_maximize(win: WinId) {
    if let Some(w) = os_window(win) {
        w.set_maximized(!w.is_maximized());
    }
}

pub fn is_maximized(win: WinId) -> bool {
    os_window(win).is_some_and(|w| w.is_maximized())
}

/// Close a window (no [`WindowHandler::close_requested`]).
pub fn close_window(win: WinId) {
    st(|s| close(s, win))
}

fn close(s: &mut State, win: WinId) {
    if let Some(w) = s.wins.remove(&win) {
        for p in &w.panels {
            s.slots.remove(p);
        }
        s.timers.retain(|t| !w.panels.contains(&t.panel));
        if s.focus.is_some_and(|f| w.panels.contains(&f)) {
            s.focus = None;
        }
        if let Some(x) = &w.window {
            s.by_os.remove(&x.id());
        }
    }
}

/// Save the next frame (as composited on the GPU) to `path` as PNG
/// (scripted UI tests, screenshots). Repaints so a frame follows.
pub fn capture_next(path: impl Into<std::path::PathBuf>) {
    capture_window(None, path)
}

/// [`capture_next`] for one window (`None`: whichever draws first).
pub fn capture_window(win: Option<WinId>, path: impl Into<std::path::PathBuf>) {
    st(|s| {
        s.capture_next = Some((win, path.into()));
        for w in s.wins.values_mut() {
            w.needs_frame = true;
        }
    })
}

/// Simulated input for scripted UI tests and demos: the same paths as
/// real input. Coordinates are window pixels.
pub mod sim {
    use super::*;

    pub fn pointer_move(win: WinId, x: i32, y: i32) {
        input::pointer_move(win, x, y);
    }

    pub fn button(win: WinId, b: Button, pressed: bool) {
        input::button(win, b, pressed);
    }

    pub fn wheel(win: WinId, delta: Wheel) {
        input::wheel(win, delta);
    }

    pub fn mods(win: WinId, m: Mods) {
        input::mods(win, m);
    }

    /// A key press (and release): `vk` plus the text it types, if any.
    pub fn key(win: WinId, vk: u16, text: Option<&str>) {
        input::key(win, vk, true, false, text);
        input::key(win, vk, false, false, None);
    }
}

/// Diagnostics: frames presented so far and the graphics adapter.
pub fn stats() -> (u64, String) {
    st(|s| (s.frames, s.gpu.as_ref().map(|g| g.describe()).unwrap_or_default()))
}

/// Leave the event loop ([`run`] returns).
pub fn quit() {
    st(|s| s.quit = true)
}

/// Posts [`UserEvent`]s to the UI thread from any thread.
#[derive(Clone)]
pub struct Proxy(EventLoopProxy<UserEvent>);

impl Proxy {
    /// Deliver `ev` to the handler given to [`run`]. False once the UI is
    /// gone.
    pub fn post(&self, ev: UserEvent) -> bool {
        self.0.send_event(ev).is_ok()
    }
}

/// The proxy of the running loop (UI thread, inside [`run`]).
pub fn proxy() -> Option<Proxy> {
    st(|s| s.proxy.clone().map(Proxy))
}

// ------------------------------------------------------------ dispatch ---

/// Call a panel's event handler. A panel that is busy (re-entered) gets the
/// event after it returns.
fn deliver(id: PanelId, e: Event) -> bool {
    let Some(p) = st(|s| s.slots.get(&id).map(|x| x.panel.clone())) else { return false };
    let r = match p.try_borrow_mut() {
        Ok(mut p) => p.event(id, &e),
        Err(_) => {
            st(|s| s.queue.push_back((id, e)));
            false
        }
    };
    drain();
    r
}

/// Deliver queued host events.
fn drain() {
    for _ in 0..10_000 {
        let Some((id, e)) = st(|s| s.queue.pop_front()) else { return };
        let Some(p) = st(|s| s.slots.get(&id).map(|x| x.panel.clone())) else { continue };
        let busy = p.try_borrow_mut().map(|mut p| p.event(id, &e)).is_err();
        if busy {
            // Still running (re-entered): try again after it returns.
            st(|s| s.queue.push_back((id, e)));
            return;
        }
    }
}

fn hit(s: &State, win: WinId, x: i32, y: i32) -> Option<PanelId> {
    let w = s.wins.get(&win)?;
    w.panels.iter().rev().copied().find(|p| s.slots.get(p).is_some_and(|sl| sl.visible && sl.rect.contains(x, y)))
}

fn local(id: PanelId, x: i32, y: i32) -> (i32, i32) {
    let r = rect(id);
    (x - r.left, y - r.top)
}

fn map_button(b: MouseButton) -> Option<Button> {
    Some(match b {
        MouseButton::Left => Button::Left,
        MouseButton::Right => Button::Right,
        MouseButton::Middle => Button::Middle,
        MouseButton::Back => Button::Back,
        MouseButton::Forward => Button::Forward,
        MouseButton::Other(_) => return None,
    })
}

fn call_layout(win: WinId) {
    let Some((h, (w, ht))) = st(|s| s.wins.get(&win).and_then(|x| x.handler.clone().map(|h| (h, x.size)))) else { return };
    if let Ok(mut h) = h.try_borrow_mut() {
        h.layout(win, w, ht);
    }
    drain();
}

// ------------------------------------------------------------- painting ---

/// Repaint the invalid parts of a window's panels and present a frame.
fn frame(win: WinId) {
    let Some((scale, flat, todo)) = st(|s| {
        let w = s.wins.get_mut(&win)?;
        w.needs_frame = false;
        if w.hidden && w.shown {
            return None;
        }
        let scale = w.scale;
        let panels = w.panels.clone();
        let mut todo = Vec::new();
        for id in panels {
            let Some(slot) = s.slots.get_mut(&id) else { continue };
            if !slot.visible || slot.rect.is_empty() {
                continue;
            }
            let (pw, ph) = (slot.rect.width() as u32, slot.rect.height() as u32);
            if slot.pixmap.as_ref().is_none_or(|p| p.width() != pw || p.height() != ph) {
                slot.pixmap = Pixmap::new(pw, ph);
                slot.dirty = Some(Rect::xywh(0, 0, pw as i32, ph as i32));
            }
            if let Some(d) = slot.dirty.take() {
                todo.push((id, d, slot.panel.clone(), slot.pixmap.take()));
            }
        }
        Some((scale, s.flat, todo))
    }) else {
        return;
    };
    text::set_dpi((96.0 * scale) as f32);
    let mut uploads = Vec::new();
    for (id, d, panel, pm) in todo {
        let Some(mut pm) = pm else { continue };
        let (pw, ph) = (pm.width() as i32, pm.height() as i32);
        let full = d == Rect::xywh(0, 0, pw, ph);
        if let Ok(mut p) = panel.try_borrow_mut() {
            if full {
                pm.fill(tiny_skia::Color::TRANSPARENT);
                let mut c = Canvas::new(pm.as_mut(), (0, 0), (pw, ph), flat);
                p.paint(&mut c);
            } else if let Some(mut scratch) = Pixmap::new(d.width() as u32, d.height() as u32) {
                {
                    let mut c = Canvas::new(scratch.as_mut(), (d.left, d.top), (pw, ph), flat);
                    p.paint(&mut c);
                }
                let (sw, dst_w) = (d.width() as usize * 4, pw as usize * 4);
                let (src, dst) = (scratch.data(), pm.data_mut());
                for row in 0..d.height() as usize {
                    let so = row * sw;
                    let dof = (d.top as usize + row) * dst_w + d.left as usize * 4;
                    dst[dof..dof + sw].copy_from_slice(&src[so..so + sw]);
                }
            }
        } else {
            // Busy (painting from inside its own handler): try next frame.
            st(|s| {
                if let Some(slot) = s.slots.get_mut(&id) {
                    slot.dirty = Some(slot.dirty.map_or(d, |x| x.union(&d)));
                }
                if let Some(w) = s.wins.get_mut(&win) {
                    w.needs_frame = true;
                }
            });
        }
        uploads.push((id, d));
        st(|s| {
            if let Some(slot) = s.slots.get_mut(&id) {
                slot.pixmap = Some(pm);
            }
        });
    }
    drain();
    render_gpu_panels(win);
    st(|s| {
        let State { wins, slots, gpu, frames, capture_next, .. } = s;
        let Some(gpu) = gpu.as_mut() else { return };
        // Textures for new / resized panels, then the changed pixels.
        for (id, d) in &uploads {
            let Some(slot) = slots.get_mut(id) else { continue };
            let Some(pm) = &slot.pixmap else { continue };
            let mut d = *d;
            if slot.layer.as_ref().is_none_or(|l| l.w != pm.width() || l.h != pm.height()) {
                slot.layer = Some(gpu.layer(pm.width(), pm.height()));
                d = Rect::xywh(0, 0, pm.width() as i32, pm.height() as i32);
            }
            if let Some(l) = &slot.layer {
                gpu.upload(l, pm.data(), pm.width(), d.left as u32, d.top as u32, d.width() as u32, d.height() as u32);
            }
        }
        let Some(w) = wins.get_mut(&win) else { return };
        let mut layers: Vec<(&Layer, i32, i32, f32)> = Vec::new();
        for sl in w.panels.iter().filter_map(|p| slots.get(p)).filter(|sl| sl.visible && !sl.rect.is_empty()) {
            if let Some(g) = &sl.gpu_layer {
                layers.push((g, sl.rect.left, sl.rect.top, sl.opacity));
            }
            if let Some(l) = &sl.layer {
                layers.push((l, sl.rect.left, sl.rect.top, sl.opacity));
            }
        }
        let (r, g, b) = parts(w.desc.background);
        let clear = if w.desc.transparent { [0.0; 4] } else { [r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0, 1.0] };
        let result = w.surface.as_mut().map(|surf| gpu.present(surf, &layers, clear));
        // Diagnostics: LIME_UI_CAPTURE=file.png saves each frame as
        // composited on the GPU, so the file holds the last one (works
        // without screen-capture rights; slow, for debugging only).
        // Captures render offscreen, so they work even when the window
        // cannot be shown (screen asleep or locked, covered by a
        // full-screen app).
        let wanted = match capture_next {
            Some((Some(t), _)) if *t != win => None,
            _ => capture_next.take().map(|(_, p)| p),
        };
        if let Some(path) = wanted {
            let (cw, ch) = (w.size.0.max(1) as u32, w.size.1.max(1) as u32);
            if let Some(img) = gpu.capture(&layers, clear, cw, ch).and_then(|px| tiny_skia::IntSize::from_wh(cw, ch).and_then(|sz| Pixmap::from_vec(px, sz))) {
                let _ = img.save_png(&path);
            }
        }
        if result == Some(Presented::Yes) {
            if let Ok(path) = std::env::var("LIME_UI_CAPTURE") {
                let (cw, ch) = (w.size.0.max(1) as u32, w.size.1.max(1) as u32);
                if let Some(px) = gpu.capture(&layers, clear, cw, ch) {
                    if let Some(img) = tiny_skia::IntSize::from_wh(cw, ch).and_then(|sz| Pixmap::from_vec(px, sz)) {
                        let _ = img.save_png(&path);
                    }
                }
            }
        }
        match result {
            Some(Presented::Yes) => {
                *frames += 1;
                w.retry_at = None;
            }
            Some(Presented::Retry) => w.needs_frame = true,
            // Not on screen (yet, or minimised): try again shortly. macOS
            // does not always report when a new window becomes visible.
            Some(Presented::Hidden) => w.retry_at = Some(Instant::now() + Duration::from_millis(100)),
            None => {}
        }
        if !w.shown && !w.hidden {
            // Shown after its first frame was prepared (no flash of an
            // empty window). A hidden window cannot present: draw again.
            w.shown = true;
            w.needs_frame = true;
            if let Some(x) = &w.window {
                x.set_visible(true);
            }
        }
    });
}

/// Draw the GPU panels of `win` that need it into their textures.
fn render_gpu_panels(win: WinId) {
    type Job = (PanelId, Rc<RefCell<dyn Panel>>, u32, u32);
    let todo: Vec<Job> = st(|s| {
        let State { wins, slots, gpu, .. } = s;
        let (Some(w), Some(gpu)) = (wins.get(&win), gpu.as_ref()) else { return Vec::new() };
        let mut todo = Vec::new();
        for id in &w.panels {
            let Some(sl) = slots.get_mut(id) else { continue };
            if !sl.visible || sl.rect.is_empty() || !(sl.gpu_dirty || sl.animating) {
                continue;
            }
            let (pw, ph) = (sl.rect.width() as u32, sl.rect.height() as u32);
            let is_gpu = sl.panel.try_borrow().is_ok_and(|p| p.gpu());
            if !is_gpu {
                sl.gpu_dirty = false;
                continue;
            }
            if sl.gpu_layer.as_ref().is_none_or(|l| l.w != pw || l.h != ph) {
                sl.gpu_layer = Some(gpu.target_layer(pw, ph));
            }
            sl.gpu_dirty = false;
            todo.push((*id, sl.panel.clone(), pw, ph));
        }
        todo
    });
    for (id, panel, w, h) in todo {
        let Some((device, queue, view)) = st(|s| {
            let g = s.gpu.as_ref()?;
            let v = s.slots.get(&id)?.gpu_layer.as_ref()?.view.clone();
            Some((g.device.clone(), g.queue.clone(), v))
        }) else {
            continue;
        };
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gpu panel") });
        if let Ok(mut p) = panel.try_borrow_mut() {
            let mut r = Render { device: &device, queue: &queue, encoder: &mut encoder, target: &view, format: wgpu::TextureFormat::Rgba8Unorm, width: w, height: h };
            p.render(&mut r);
        }
        queue.submit([encoder.finish()]);
    }
}

// ----------------------------------------------------------- event loop ---

struct App {
    init: Option<Box<dyn FnOnce()>>,
    on_user: Box<dyn FnMut(UserEvent)>,
    error: Option<String>,
}

impl App {
    /// Open windows made with [`create_window`] that have no OS window yet.
    fn open_pending(&mut self, el: &ActiveEventLoop) {
        let pending: Vec<(WinId, WindowDesc)> = st(|s| s.wins.iter().filter(|(_, w)| w.window.is_none()).map(|(id, w)| (*id, w.desc.clone())).collect());
        for (id, d) in pending {
            let attrs = Window::default_attributes()
                .with_title(d.title.clone())
                .with_inner_size(LogicalSize::new(d.width, d.height))
                .with_min_inner_size(LogicalSize::new(d.min_width, d.min_height))
                .with_decorations(d.decorations)
                .with_resizable(d.resizable)
                .with_transparent(d.transparent)
                .with_window_level(if d.always_on_top { winit::window::WindowLevel::AlwaysOnTop } else { winit::window::WindowLevel::Normal })
                .with_visible(false);
            let attrs = match d.position {
                Some((x, y)) => attrs.with_position(LogicalPosition::new(x, y)),
                None => attrs,
            };
            let attrs = if d.transparent { attrs.with_decorations(false) } else { attrs };
            let attrs = if d.dialog { attrs.with_enabled_buttons(winit::window::WindowButtons::CLOSE) } else { attrs };
            #[cfg(target_os = "macos")]
            let attrs = if d.custom_frame && !d.transparent {
                use winit::platform::macos::WindowAttributesExtMacOS;
                attrs.with_decorations(true).with_titlebar_transparent(true).with_fullsize_content_view(true).with_title_hidden(true)
            } else {
                attrs
            };
            #[cfg(not(target_os = "macos"))]
            let attrs = if d.custom_frame { attrs.with_decorations(false) } else { attrs };
            let window = match el.create_window(attrs) {
                Ok(w) => Arc::new(w),
                Err(e) => {
                    self.error = Some(format!("could not open a window: {e}"));
                    el.exit();
                    return;
                }
            };
            let size = window.inner_size();
            let scale = window.scale_factor();
            // The GPU: one instance and device for every window.
            let instance = st(|s| {
                s.instance
                    .get_or_insert_with(|| wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle_from_env(Box::new(el.owned_display_handle()))))
                    .clone()
            });
            let surface = match instance.create_surface(window.clone()) {
                Ok(s) => s,
                Err(e) => {
                    self.error = Some(format!("could not draw into the window: {e}"));
                    el.exit();
                    return;
                }
            };
            let need_gpu = st(|s| s.gpu.is_none());
            if need_gpu {
                match Gpu::new(instance.clone(), &surface) {
                    Ok(g) => st(|s| s.gpu = Some(g)),
                    Err(e) => {
                        self.error = Some(e);
                        el.exit();
                        return;
                    }
                }
            }
            st(|s| {
                let surf = s.gpu.as_ref().map(|g| g.attach(surface, size.width, size.height, d.transparent));
                if let Some(w) = s.wins.get_mut(&id) {
                    w.surface = surf;
                    w.window = Some(window.clone());
                    w.scale = scale;
                    w.size = (size.width as i32, size.height as i32);
                    w.needs_frame = true;
                }
                s.by_os.insert(window.id(), id);
                // The first window sets the UI scale.
                if s.by_os.len() == 1 {
                    s.scale = scale;
                }
            });
            text::set_dpi((96.0 * scale) as f32);
            call_layout(id);
            frame(id);
        }
    }

    fn after(&mut self, el: &ActiveEventLoop) {
        self.open_pending(el);
        drain();
        let (quit, none_left) = st(|s| (s.quit, s.wins.is_empty() && s.by_os.is_empty()));
        if quit || (none_left && self.init.is_none()) {
            el.exit();
        }
    }
}

/// Drop every window and GPU object while the event loop (and winit's own
/// thread state) still exists.
fn teardown() {
    let taken = STATE.try_with(|s| {
        let mut s = s.borrow_mut();
        let slots = std::mem::take(&mut s.slots);
        let wins = std::mem::take(&mut s.wins);
        s.by_os.clear();
        s.timers.clear();
        s.queue.clear();
        let gpu = s.gpu.take();
        let instance = s.instance.take();
        s.proxy = None;
        (slots, wins, gpu, instance)
    });
    // Dropped here, outside the borrow: panels may call back into the host.
    drop(taken);
}

impl ApplicationHandler<UserEvent> for App {
    fn exiting(&mut self, _el: &ActiveEventLoop) {
        teardown();
    }

    fn resumed(&mut self, el: &ActiveEventLoop) {
        if let Some(init) = self.init.take() {
            init();
        }
        self.after(el);
    }

    fn user_event(&mut self, el: &ActiveEventLoop, ev: UserEvent) {
        (self.on_user)(ev);
        self.after(el);
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        // Timers.
        let now = Instant::now();
        let due: Vec<(PanelId, u32)> = st(|s| {
            let mut due = Vec::new();
            for t in &mut s.timers {
                if t.next <= now {
                    due.push((t.panel, t.id));
                    t.next = (t.next + t.every).max(now + t.every / 2);
                }
            }
            due
        });
        for (p, id) in due {
            deliver(p, Event::Timer(id));
        }
        self.after(el);
        // Animating GPU panels draw every frame (not while the window
        // cannot be shown: then the hidden-frame retry paces it).
        st(|s| {
            let State { wins, slots, .. } = s;
            for sl in slots.values().filter(|sl| sl.animating && sl.visible) {
                if let Some(w) = wins.get_mut(&sl.win) {
                    if w.retry_at.is_none() && !w.hidden {
                        w.needs_frame = true;
                    }
                }
            }
        });
        // Frames for changed windows (and hidden frames to retry).
        let now = Instant::now();
        let redraw: Vec<Arc<Window>> = st(|s| {
            s.wins
                .values_mut()
                .filter(|w| w.needs_frame || w.retry_at.is_some_and(|t| t <= now))
                .filter_map(|w| {
                    if w.retry_at.is_some_and(|t| t <= now) {
                        w.retry_at = None;
                    }
                    w.window.clone()
                })
                .collect()
        });
        for w in redraw {
            w.request_redraw();
        }
        let next = st(|s| s.timers.iter().map(|t| t.next).chain(s.wins.values().filter_map(|w| w.retry_at)).min());
        el.set_control_flow(match next {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        });
    }

    fn window_event(&mut self, el: &ActiveEventLoop, os_id: OsWindowId, event: WindowEvent) {
        let Some(win) = st(|s| s.by_os.get(&os_id).copied()) else { return };
        match event {
            WindowEvent::RedrawRequested => frame(win),
            WindowEvent::Occluded(false) => st(|s| {
                if let Some(w) = s.wins.get_mut(&win) {
                    w.needs_frame = true;
                }
            }),
            WindowEvent::Resized(size) => {
                st(|s| {
                    let State { wins, gpu, .. } = s;
                    if let Some(w) = wins.get_mut(&win) {
                        w.size = (size.width as i32, size.height as i32);
                        w.needs_frame = true;
                        if let (Some(g), Some(surf)) = (gpu.as_ref(), w.surface.as_mut()) {
                            g.resize(surf, size.width, size.height);
                        }
                    }
                });
                call_layout(win);
                // Live resizing on macOS: draw right away so the content
                // follows the frame.
                frame(win);
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                st(|s| {
                    let first = s.by_os.values().next() == Some(&win);
                    if let Some(w) = s.wins.get_mut(&win) {
                        w.scale = scale_factor;
                    }
                    if first || s.by_os.len() == 1 {
                        s.scale = scale_factor;
                    }
                    invalidate_all(s);
                });
                call_layout(win);
            }
            WindowEvent::CloseRequested => {
                let h = st(|s| s.wins.get(&win).and_then(|w| w.handler.clone()));
                let ok = h.is_none_or(|h| h.try_borrow_mut().map_or(true, |mut h| h.close_requested(win)));
                if ok {
                    st(|s| close(s, win));
                }
            }
            WindowEvent::Focused(on) => {
                // Blocked by a modal window: that one comes forward instead.
                if let Some(m) = on.then(|| st(|s| s.wins.get(&win).and_then(|w| w.blocked_by))).flatten() {
                    focus_window(m);
                }
                let (panels, lost) = st(|s| {
                    let panels = s.wins.get(&win).map(|w| w.panels.clone()).unwrap_or_default();
                    let lost = if !on { s.capture.filter(|c| panels.contains(c)) } else { None };
                    if lost.is_some() {
                        s.capture = None;
                    }
                    (panels, lost)
                });
                if let Some(c) = lost {
                    deliver(c, Event::CaptureLost);
                }
                for p in panels {
                    deliver(p, Event::Activate(on));
                }
            }
            WindowEvent::ModifiersChanged(m) => {
                let m = m.state();
                let cmd = if cfg!(target_os = "macos") { m.super_key() } else { m.control_key() };
                input::mods(win, Mods { shift: m.shift_key(), ctrl: m.control_key(), alt: m.alt_key(), logo: m.super_key(), cmd });
            }
            WindowEvent::CursorMoved { position: PhysicalPosition { x, y }, .. } => input::pointer_move(win, x as i32, y as i32),
            WindowEvent::CursorLeft { .. } => input::pointer_left(win),
            WindowEvent::MouseInput { state, button, .. } => {
                if let Some(b) = map_button(button) {
                    input::button(win, b, state == ElementState::Pressed);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => input::wheel(
                win,
                match delta {
                    MouseScrollDelta::LineDelta(dx, dy) => Wheel::Lines(dx, dy),
                    MouseScrollDelta::PixelDelta(p) => Wheel::Pixels(p.x as f32, p.y as f32),
                },
            ),
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } => {
                let vk = match event.physical_key {
                    PhysicalKey::Code(c) => to_vk(c),
                    _ => 0,
                };
                input::key(win, vk, event.state == ElementState::Pressed, event.repeat, event.text.as_deref());
            }
            _ => {}
        }
        self.after(el);
    }
}

/// Input, as plain functions of (window, input) so they can be tested
/// without an OS window.
mod input {
    use super::*;

    fn blocked(win: WinId) -> bool {
        st(|s| s.wins.get(&win).is_some_and(|w| w.blocked_by.is_some()))
    }

    pub fn mods(win: WinId, m: Mods) {
        st(|s| {
            if let Some(w) = s.wins.get_mut(&win) {
                w.mods = m;
            }
        })
    }

    /// The window edge under (x, y) of a self-drawn frame (not macOS, not
    /// maximized): where a press resizes the window.
    pub fn resize_edge(win: WinId, x: i32, y: i32) -> Option<winit::window::ResizeDirection> {
        use winit::window::ResizeDirection as D;
        if cfg!(target_os = "macos") {
            return None;
        }
        let (custom, (w, h), scale) = st(|s| s.wins.get(&win).map(|w| (w.desc.custom_frame && w.desc.resizable, w.size, w.scale)))?;
        if !custom || os_window(win).is_some_and(|w| w.is_maximized()) {
            return None;
        }
        let b = (5.0 * scale).round() as i32;
        let c = b * 3; // corners are easier to grab
        let (l, r, t, btm) = (x < b, x >= w - b, y < b, y >= h - b);
        let (lc, rc, tc, bc) = (x < c, x >= w - c, y < c, y >= h - c);
        Some(match () {
            _ if (t && lc) || (l && tc) => D::NorthWest,
            _ if (t && rc) || (r && tc) => D::NorthEast,
            _ if (btm && lc) || (l && bc) => D::SouthWest,
            _ if (btm && rc) || (r && bc) => D::SouthEast,
            _ if l => D::West,
            _ if r => D::East,
            _ if t => D::North,
            _ if btm => D::South,
            _ => return None,
        })
    }

    fn edge_cursor(d: winit::window::ResizeDirection) -> Cursor {
        use winit::window::ResizeDirection as D;
        match d {
            D::East | D::West => Cursor::EwResize,
            D::North | D::South => Cursor::NsResize,
            D::NorthEast | D::SouthWest => Cursor::NeswResize,
            D::NorthWest | D::SouthEast => Cursor::NwseResize,
        }
    }

    pub fn pointer_move(win: WinId, x: i32, y: i32) {
        if blocked(win) {
            return;
        }
        if st(|s| s.capture.is_none()) {
            let edge = resize_edge(win, x, y);
            let was = st(|s| s.wins.get_mut(&win).map(|w| std::mem::replace(&mut w.on_edge, edge.is_some())).unwrap_or(false));
            if let Some(d) = edge {
                set_cursor(edge_cursor(d));
                return;
            } else if was {
                set_cursor(Cursor::Default);
            }
        }
        let (target, leave, mods) = st(|s| {
            let over = hit(s, win, x, y);
            let target = s.capture.or(over);
            let w = s.wins.get_mut(&win)?;
            w.pointer = Some((x, y));
            let leave = if w.hover != over { std::mem::replace(&mut w.hover, over) } else { None };
            let leave = leave.filter(|l| Some(*l) != s.capture);
            Some((target, leave, w.mods))
        })
        .unwrap_or((None, None, Mods::default()));
        if let Some(l) = leave {
            deliver(l, Event::MouseLeave);
        }
        if let Some(t) = target {
            let (lx, ly) = local(t, x, y);
            deliver(t, Event::MouseMove { x: lx, y: ly, mods });
        }
    }

    pub fn pointer_left(win: WinId) {
        let leave = st(|s| {
            let cap = s.capture;
            let w = s.wins.get_mut(&win)?;
            w.pointer = None;
            w.hover.take().filter(|h| Some(*h) != cap)
        });
        if let Some(l) = leave {
            deliver(l, Event::MouseLeave);
        }
    }

    pub fn button(win: WinId, button: Button, pressed: bool) {
        if blocked(win) {
            return;
        }
        if pressed && button == Button::Left && st(|s| s.capture.is_none()) {
            let at = st(|s| s.wins.get(&win).and_then(|w| w.pointer));
            if let Some(d) = at.and_then(|(x, y)| resize_edge(win, x, y)) {
                if let Some(w) = os_window(win) {
                    let _ = w.drag_resize_window(d);
                }
                return;
            }
        }
        let Some((target, x, y, mods, clicks)) = st(|s| {
            let (x, y) = s.wins.get(&win)?.pointer?;
            let target = s.capture.or_else(|| hit(s, win, x, y))?;
            let w = s.wins.get_mut(&win)?;
            let mut clicks = 1;
            if pressed {
                let now = Instant::now();
                // A double click: same button, same panel, quick, close by.
                if let Some((t, px, py, b, n, p)) = w.click {
                    if b == button && p == target && now.duration_since(t) < Duration::from_millis(500) && (px - x).abs() <= 4 && (py - y).abs() <= 4 {
                        clicks = (n % 3) + 1;
                    }
                }
                w.click = Some((now, x, y, button, clicks, target));
            }
            Some((target, x, y, w.mods, clicks))
        }) else {
            return;
        };
        let (lx, ly) = local(target, x, y);
        let e = if pressed { Event::MouseDown { button, x: lx, y: ly, clicks, mods } } else { Event::MouseUp { button, x: lx, y: ly, mods } };
        deliver(target, e);
    }

    pub fn wheel(win: WinId, delta: Wheel) {
        if blocked(win) {
            return;
        }
        let Some((target, x, y, mods)) = st(|s| {
            let w = s.wins.get(&win)?;
            let (x, y) = w.pointer?;
            Some((s.capture.or_else(|| hit(s, win, x, y))?, x, y, w.mods))
        }) else {
            return;
        };
        let (lx, ly) = local(target, x, y);
        deliver(target, Event::Wheel { delta, x: lx, y: ly, mods });
    }

    /// A key went down (or up). Unhandled keys go to the window's handler;
    /// typed text follows unless the key was a shortcut.
    pub fn key(win: WinId, vk: u16, pressed: bool, repeat: bool, text: Option<&str>) {
        if blocked(win) {
            return;
        }
        let (focus, mods, handler) = st(|s| {
            let w = s.wins.get(&win);
            let focus = s.focus.filter(|f| s.slots.get(f).is_some_and(|sl| sl.win == win));
            (focus, w.map(|w| w.mods).unwrap_or_default(), w.and_then(|w| w.handler.clone()))
        });
        if !pressed {
            if let (Some(f), true) = (focus, vk != 0) {
                deliver(f, Event::KeyUp { vk, mods });
            }
            return;
        }
        let shortcut = mods.cmd || (mods.ctrl && !cfg!(target_os = "macos"));
        let typed: Option<String> = text.map(|t| t.chars().filter(|c| !c.is_control()).collect()).filter(|t: &String| !t.is_empty());
        // A focused text field takes typed text before any window shortcut.
        let field = focus.filter(|f| st(|s| s.slots.get(f).map(|x| x.panel.clone())).is_some_and(|p| p.try_borrow().is_ok_and(|p| p.text_input())));
        if let (Some(f), Some(t), false) = (field, typed.as_ref(), shortcut) {
            if !deliver(f, Event::KeyDown { vk, mods, repeat }) {
                deliver(f, Event::Char(t.clone()));
            }
            return;
        }
        let handled = vk != 0 && focus.is_some_and(|f| deliver(f, Event::KeyDown { vk, mods, repeat }));
        let handled = handled || (vk != 0 && handler.as_ref().is_some_and(|h| h.try_borrow_mut().is_ok_and(|mut h| h.key(win, vk, mods))));
        if handled || shortcut {
            return;
        }
        if let (Some(f), Some(t)) = (focus, text) {
            let t: String = t.chars().filter(|c| !c.is_control()).collect();
            if !t.is_empty() {
                deliver(f, Event::Char(t));
            }
        }
    }
}

/// Run the UI: `init` makes the first windows and panels; `on_user` gets
/// every [`UserEvent`] posted with a [`Proxy`]. Returns when the last
/// window closes or [`quit`] is called.
pub fn run(init: impl FnOnce() + 'static, on_user: impl FnMut(UserEvent) + 'static) -> Result<(), String> {
    let el = EventLoop::<UserEvent>::with_user_event().build().map_err(|e| format!("no event loop: {e}"))?;
    st(|s| s.proxy = Some(el.create_proxy()));
    let mut app = App { init: Some(Box::new(init)), on_user: Box::new(on_user), error: None };
    let r = el.run_app(&mut app).map_err(|e| format!("event loop: {e}"));
    teardown();
    r?;
    match app.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::rgb;
    use crate::event::vk;

    /// Records events; optionally takes the capture on a press or the focus
    /// from inside its handler (re-entrancy).
    #[derive(Default)]
    struct Rec {
        log: Vec<String>,
        grab: bool,
        focus_self: bool,
        handle_keys: bool,
        paints: u32,
        color: ColorRef,
    }

    impl Panel for Rec {
        fn paint(&mut self, c: &mut Canvas) {
            self.paints += 1;
            c.fill(&c.bounds(), self.color);
        }
        fn event(&mut self, id: PanelId, e: &Event) -> bool {
            let s = match e {
                Event::MouseMove { x, y, .. } => format!("move {x},{y}"),
                Event::MouseDown { x, y, clicks, .. } => {
                    if self.grab {
                        set_capture(id);
                    }
                    if self.focus_self {
                        set_focus(id);
                    }
                    format!("down {x},{y} x{clicks}")
                }
                Event::MouseUp { x, y, .. } => {
                    if self.grab {
                        release_capture();
                    }
                    format!("up {x},{y}")
                }
                Event::MouseLeave => "leave".into(),
                Event::Focus(f) => format!("focus {f}"),
                Event::KeyDown { vk, .. } => {
                    self.log.push(format!("key {vk:#x}"));
                    return self.handle_keys;
                }
                Event::Char(t) => format!("char {t}"),
                Event::Size { w, h } => format!("size {w}x{h}"),
                Event::Wheel { delta, .. } => format!("wheel {delta:?}"),
                other => format!("{other:?}"),
            };
            self.log.push(s);
            true
        }
    }

    struct Keys(Rc<RefCell<Vec<u16>>>);
    impl WindowHandler for Keys {
        fn layout(&mut self, _: WinId, _: i32, _: i32) {}
        fn key(&mut self, _: WinId, vk: u16, _: Mods) -> bool {
            self.0.borrow_mut().push(vk);
            true
        }
    }

    fn setup() -> (WinId, PanelId, Rc<RefCell<Rec>>, PanelId, Rc<RefCell<Rec>>) {
        let win = create_window(WindowDesc::default());
        let a = Rc::new(RefCell::new(Rec::default()));
        let b = Rc::new(RefCell::new(Rec::default()));
        let ia = add_panel(win, a.clone());
        let ib = add_panel(win, b.clone());
        set_rect(ia, Rect::xywh(0, 0, 100, 100));
        set_rect(ib, Rect::xywh(100, 0, 100, 100));
        drain();
        a.borrow_mut().log.clear();
        b.borrow_mut().log.clear();
        (win, ia, a, ib, b)
    }

    #[test]
    fn hover_moves_and_leaves_with_local_coordinates() {
        let (win, _, a, _, b) = setup();
        input::pointer_move(win, 10, 20);
        input::pointer_move(win, 150, 30);
        assert_eq!(a.borrow().log, ["move 10,20", "leave"]);
        assert_eq!(b.borrow().log, ["move 50,30"]);
        input::pointer_left(win);
        assert_eq!(b.borrow().log, ["move 50,30", "leave"]);
    }

    #[test]
    fn topmost_visible_panel_gets_the_click() {
        let (win, ia, a, _, _) = setup();
        let top = Rc::new(RefCell::new(Rec::default()));
        let it = add_panel(win, top.clone());
        set_rect(it, Rect::xywh(0, 0, 50, 50));
        input::pointer_move(win, 10, 10);
        input::button(win, Button::Left, true);
        assert_eq!(top.borrow().log.last().unwrap(), "down 10,10 x1");
        assert!(a.borrow().log.is_empty());
        show(it, false);
        input::pointer_move(win, 11, 10);
        input::button(win, Button::Left, true);
        assert_eq!(a.borrow().log.last().unwrap(), "down 11,10 x1");
        let _ = ia;
    }

    #[test]
    fn capture_keeps_the_drag_and_counts_double_clicks() {
        let (win, _, a, _, b) = setup();
        a.borrow_mut().grab = true;
        input::pointer_move(win, 10, 10);
        input::button(win, Button::Left, true);
        // Dragged over B: still A's, in A's coordinates.
        input::pointer_move(win, 150, 10);
        input::button(win, Button::Left, false);
        assert_eq!(a.borrow().log, ["move 10,10", "down 10,10 x1", "move 150,10", "up 150,10"]);
        assert!(b.borrow().log.is_empty(), "{:?}", b.borrow().log);
        // Released: B gets the pointer again.
        input::pointer_move(win, 151, 10);
        assert_eq!(b.borrow().log, ["move 51,10"]);
        // Two quick presses on one spot: a double click; a third is triple.
        input::pointer_move(win, 120, 50);
        input::button(win, Button::Left, true);
        input::button(win, Button::Left, false);
        input::button(win, Button::Left, true);
        input::button(win, Button::Left, false);
        input::button(win, Button::Left, true);
        let log = b.borrow().log.clone();
        let downs: Vec<&String> = log.iter().filter(|l| l.starts_with("down")).collect();
        assert_eq!(downs, ["down 20,50 x1", "down 20,50 x2", "down 20,50 x3"]);
    }

    #[test]
    fn focus_is_queued_so_a_panel_can_focus_itself() {
        let (win, ia, a, ib, b) = setup();
        a.borrow_mut().focus_self = true;
        input::pointer_move(win, 5, 5);
        input::button(win, Button::Left, true);
        assert_eq!(focus(), Some(ia));
        assert!(a.borrow().log.contains(&"focus true".to_string()), "{:?}", a.borrow().log);
        set_focus(ib);
        drain();
        assert!(a.borrow().log.contains(&"focus false".to_string()));
        assert_eq!(b.borrow().log, ["focus true"]);
    }

    #[test]
    fn keys_go_to_focus_then_window_and_text_follows() {
        let (win, ia, a, _, _) = setup();
        let seen = Rc::new(RefCell::new(Vec::new()));
        set_handler(win, Rc::new(RefCell::new(Keys(seen.clone()))));
        set_focus(ia);
        drain();
        a.borrow_mut().log.clear();
        // Panel ignores the key: the window gets it; no text after a handled key.
        input::key(win, 0x41, true, false, Some("a"));
        assert_eq!(a.borrow().log, ["key 0x41"]);
        assert_eq!(*seen.borrow(), [0x41]);
        // Panel handles keys but not text: Char follows.
        a.borrow_mut().handle_keys = true;
        a.borrow_mut().log.clear();
        input::key(win, 0x42, true, false, Some("b"));
        // Handled keys produce no Char either (Char is for unhandled keys).
        assert_eq!(a.borrow().log, ["key 0x42"]);
        a.borrow_mut().handle_keys = false;
        // Window does not handle: Char is delivered.
        set_handler(win, Rc::new(RefCell::new(Rec2)));
        a.borrow_mut().log.clear();
        input::key(win, 0x43, true, false, Some("c"));
        assert_eq!(a.borrow().log, ["key 0x43", "char c"]);
        // With the command modifier: a shortcut, never text.
        input::mods(win, Mods { cmd: true, ..Default::default() });
        a.borrow_mut().log.clear();
        input::key(win, 0x44, true, false, Some("d"));
        assert_eq!(a.borrow().log, ["key 0x44"]);
    }

    struct Field(Rec);
    impl Panel for Field {
        fn paint(&mut self, c: &mut Canvas) {
            self.0.paint(c)
        }
        fn event(&mut self, id: PanelId, e: &Event) -> bool {
            self.0.event(id, e)
        }
        fn text_input(&self) -> bool {
            true
        }
    }

    #[test]
    fn text_fields_get_typed_keys_before_window_shortcuts() {
        let (win, _, _, _, _) = setup();
        let seen = Rc::new(RefCell::new(Vec::new()));
        set_handler(win, Rc::new(RefCell::new(Keys(seen.clone()))));
        let f = Rc::new(RefCell::new(Field(Rec::default())));
        let id = add_panel(win, f.clone());
        set_focus(id);
        drain();
        f.borrow_mut().0.log.clear();
        // Space types a space; the window's shortcut never sees it.
        input::key(win, vk::SPACE, true, false, Some(" "));
        assert_eq!(f.borrow().0.log, ["key 0x20", "char  "]);
        assert!(seen.borrow().is_empty());
        // Cmd+F is a shortcut even in a field.
        input::mods(win, Mods { cmd: true, ..Default::default() });
        input::key(win, 0x46, true, false, Some("f"));
        assert_eq!(*seen.borrow(), [0x46]);
    }

    /// Self-drawn frames resize from their edges (macOS keeps its own).
    #[test]
    fn custom_frames_resize_from_their_edges() {
        use winit::window::ResizeDirection as D;
        let win = create_window(WindowDesc { custom_frame: true, ..Default::default() });
        st(|s| {
            let w = s.wins.get_mut(&win).unwrap();
            w.size = (800, 600);
            w.scale = 1.0;
        });
        let at = |x, y| input::resize_edge(win, x, y);
        if cfg!(target_os = "macos") {
            assert_eq!(at(0, 300), None);
            return;
        }
        assert_eq!(at(1, 300), Some(D::West));
        assert_eq!(at(798, 300), Some(D::East));
        assert_eq!(at(400, 0), Some(D::North));
        assert_eq!(at(400, 599), Some(D::South));
        assert_eq!(at(2, 10), Some(D::NorthWest));
        assert_eq!(at(797, 598), Some(D::SouthEast));
        assert_eq!(at(400, 300), None);
        // A normal window never does.
        let plain = create_window(WindowDesc::default());
        st(|s| s.wins.get_mut(&plain).unwrap().size = (800, 600));
        assert_eq!(input::resize_edge(plain, 1, 300), None);
    }

    struct Rec2;
    impl WindowHandler for Rec2 {
        fn layout(&mut self, _: WinId, _: i32, _: i32) {}
    }

    #[test]
    fn resize_sends_size_and_repaints_only_what_changed() {
        let (win, ia, a, _, b) = setup();
        a.borrow_mut().color = rgb(255, 0, 0);
        b.borrow_mut().color = rgb(0, 0, 255);
        frame(win);
        assert_eq!((a.borrow().paints, b.borrow().paints), (1, 1));
        // Nothing invalid: nothing repainted.
        frame(win);
        assert_eq!((a.borrow().paints, b.borrow().paints), (1, 1));
        // Part of A: only A, and only that part changes.
        a.borrow_mut().color = rgb(0, 255, 0);
        invalidate_rect(ia, Rect::xywh(10, 10, 5, 5));
        frame(win);
        assert_eq!((a.borrow().paints, b.borrow().paints), (2, 1));
        st(|s| {
            let pm = s.slots[&ia].pixmap.as_ref().unwrap();
            let at = |x, y| {
                let c = pm.pixel(x, y).unwrap();
                (c.red(), c.green())
            };
            assert_eq!(at(12, 12), (0, 255), "repainted part");
            assert_eq!(at(50, 50), (255, 0), "rest kept");
        });
        // New size: Size event and a full repaint.
        set_rect(ia, Rect::xywh(0, 0, 80, 60));
        drain();
        assert_eq!(a.borrow().log.last().unwrap(), "size 80x60");
        frame(win);
        st(|s| assert_eq!(s.slots[&ia].pixmap.as_ref().map(|p| (p.width(), p.height())), Some((80, 60))));
    }

    #[test]
    fn removed_panels_drop_focus_capture_and_timers() {
        let (win, ia, _, _, _) = setup();
        set_focus(ia);
        set_capture(ia);
        set_timer(ia, 1, 100);
        remove_panel(ia);
        assert_eq!(focus(), None);
        assert_eq!(capture(), None);
        assert!(st(|s| s.timers.is_empty()));
        input::pointer_move(win, 10, 10); // nothing there now: no panic
        close_window(win);
        assert!(st(|s| s.slots.is_empty() && s.wins.is_empty()));
    }
}
