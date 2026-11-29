//! Direct3D 11 back end shared by the Album Flow strip and the album grid.
//!
//! Originally the Album Flow renderer; the grid (Gatefold panel) reuses the
//! device, swap chain, shaders, frame pump ([`pump`]) and GDI layers ([`util`]).
//!
//! A hardware device (WARP when there is none, or with
//! `LIME_FLOW_WARP=1`) renders into an MSAA target that is resolved into a
//! flip-model swap chain on the strip's child window. Covers are textured
//! quads with real perspective (clip-space `w` = depth), sampled
//! anisotropically from full mip chains, so turned covers stay sharp
//! without shimmering; MSAA anti-aliases their edges. Everything the strip
//! shows is one vertex buffer and a short list of draw commands per frame
//! (see [`Pass`]).

use std::mem::size_of;
use windows::core::{s, Interface, PCSTR};
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL3};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

const FORMAT: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;
/// `Present`: the window is not visible (success code).
const DXGI_STATUS_OCCLUDED: windows::core::HRESULT = windows::core::HRESULT(0x087A_0001);

const HLSL: &str = include_str!("shaders.hlsl");

pub mod pump;
pub mod util;

/// A texture ready to draw.
pub struct Tex {
    tex: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    pub w: u32,
    pub h: u32,
}

impl Tex {
    pub fn srv(&self) -> ID3D11ShaderResourceView {
        self.srv.clone()
    }
}

// D3D11 resources are free-threaded reference-counted objects: textures are
// made on worker threads and handed to the UI thread.
unsafe impl Send for Tex {}

/// Device handle for creating cover textures on worker threads
/// (`ID3D11Device` is thread-safe; the context is not used).
#[derive(Clone)]
pub struct Uploader {
    dev: ID3D11Device,
    /// Which device (bumped on every re-creation after a loss).
    pub epoch: u64,
}
unsafe impl Send for Uploader {}
unsafe impl Sync for Uploader {}

static EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Box-filtered mip chain of a BGRA image, level 0 first.
fn mip_chain(w: u32, h: u32, bgra: &[u8]) -> Vec<(u32, u32, Vec<u8>)> {
    let mut out: Vec<(u32, u32, Vec<u8>)> = Vec::new();
    let (mut cw, mut ch) = (w as usize, h as usize);
    while cw > 1 || ch > 1 {
        let (nw, nh) = ((cw / 2).max(1), (ch / 2).max(1));
        let src: &[u8] = out.last().map_or(bgra, |l| &l.2);
        let mut dst = vec![0u8; nw * nh * 4];
        for y in 0..nh {
            let (y0, y1) = ((y * 2).min(ch - 1), (y * 2 + 1).min(ch - 1));
            for x in 0..nw {
                let (x0, x1) = ((x * 2).min(cw - 1), (x * 2 + 1).min(cw - 1));
                let (a, b, c, d) = ((y0 * cw + x0) * 4, (y0 * cw + x1) * 4, (y1 * cw + x0) * 4, (y1 * cw + x1) * 4);
                let o = (y * nw + x) * 4;
                for k in 0..4 {
                    dst[o + k] = ((src[a + k] as u32 + src[b + k] as u32 + src[c + k] as u32 + src[d + k] as u32 + 2) / 4) as u8;
                }
            }
        }
        out.push((nw as u32, nh as u32, dst));
        cw = nw;
        ch = nh;
    }
    out
}

impl Uploader {
    /// Cover art: `w`Ã—`h` BGRA (top-down, stride `wÂ·4`) as an immutable
    /// texture with a full mip chain built here (on the calling thread).
    pub fn cover(&self, w: u32, h: u32, bgra: &[u8]) -> Result<Tex, Error> {
        unsafe {
            let mips = mip_chain(w, h, bgra);
            let mut init = vec![D3D11_SUBRESOURCE_DATA {
                pSysMem: bgra.as_ptr() as *const _,
                SysMemPitch: w * 4,
                SysMemSlicePitch: 0,
            }];
            init.extend(mips.iter().map(|(mw, _, b)| D3D11_SUBRESOURCE_DATA {
                pSysMem: b.as_ptr() as *const _,
                SysMemPitch: mw * 4,
                SysMemSlicePitch: 0,
            }));
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: init.len() as u32,
                ArraySize: 1,
                Format: FORMAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut t = None;
            self.dev.CreateTexture2D(&desc, Some(init.as_ptr()), Some(&mut t))?;
            let tex = some(t)?;
            let mut srv = None;
            self.dev.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
            Ok(Tex { tex, srv: some(srv)?, w, h })
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Vtx {
    /// Clip-space position (xÂ·w, yÂ·w, 0, w).
    pub p: [f32; 4],
    pub uv: [f32; 2],
    /// Cover: (brightness, â€”); reflection: (brightness, distance below the
    /// floor line in cover heights).
    pub aux: [f32; 2],
    /// Colour / opacity (`a` fades covers, overlays and the disc; disc:
    /// `r` = reflection, `g` = progress ring only, `b` = hide the ring).
    pub c: [f32; 4],
    /// Extra parameters: shape (radius, softness, ring width, —), art
    /// (glint position, glint strength, gloss, —).
    pub e: [f32; 4],
}

/// How a draw command is shaded and blended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pass {
    /// Floor/backdrop gradient (opaque, no texture).
    Bg,
    /// Cover face (opaque, edge fade Ã— brightness).
    Cover,
    /// Floor reflection (opaque, fading; clipped at the floor line).
    Refl,
    /// Premultiplied-alpha overlay (slider).
    Premul,
    /// Text coverage (white-on-black ClearType) tinted with `factor`.
    Text,
    /// Now Playing visualizer (full strip, additive, no texture).
    Viz,
    /// Now Playing disc (texture = album art), its reflection and its
    /// progress ring.
    Disc,
    /// Vertex-colour quad (premultiplied).
    Solid,
    /// Signed-distance rounded box (uv = px from its centre, aux = half
    /// size): fills, rings, soft shadows and glows (premultiplied).
    Shape,
    /// Cover art with brightness (`aux.x`), a moving glint and a gloss
    /// (premultiplied by the vertex alpha).
    Art,
}

/// Now Playing constants (`cbuffer V` in `shaders.hlsl`).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Default)]
pub struct VizConsts {
    pub v: [[f32; 4]; 8],
    /// Disc constants, then the skin's light-end and third colours
    /// ([`util::viz_colors`]); `d[3][3]` = disc angular speed (rad/s, motion
    /// blur; 0 = none), `d[4][3]` = label radius (0 = default).
    pub d: [[f32; 4]; 5],
}

/// Visualizer data texels: bands, peak caps, waveform, track starts.
pub const VIZ_DATA: usize = 320;

/// What became of a presented frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shown {
    Yes,
    /// The queue was full: nothing presented (draw again next vblank).
    Busy,
    /// The window is not visible (minimized / covered): stop drawing.
    Occluded,
}

pub struct Cmd {
    pub pass: Pass,
    pub srv: Option<ID3D11ShaderResourceView>,
    pub first: u32,
    pub count: u32,
    pub factor: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Default)]
pub struct Consts {
    pub g0: [f32; 4],
    pub g1: [f32; 4],
    pub g2: [f32; 4],
    pub g3: [f32; 4],
}

pub enum Error {
    /// The device was removed/reset: drop everything and start over.
    Lost,
    /// The device is still being made (background thread): try again later.
    Pending,
    Other(windows::core::Error),
}

impl Error {
    pub fn text(&self) -> String {
        match self {
            Error::Lost => "device lost".into(),
            Error::Pending => "device not ready".into(),
            Error::Other(e) => e.message().to_string(),
        }
    }
}

impl From<windows::core::Error> for Error {
    fn from(e: windows::core::Error) -> Self {
        let c = e.code();
        if c == DXGI_ERROR_DEVICE_REMOVED || c == DXGI_ERROR_DEVICE_RESET {
            Error::Lost
        } else {
            Error::Other(e)
        }
    }
}

/// The output (monitor) to pace frames by; waited on from the frame-pump
/// thread. DXGI objects are free-threaded.
#[derive(Clone)]
pub struct Output(IDXGIOutput);
unsafe impl Send for Output {}
unsafe impl Sync for Output {}

impl Output {
    /// Block until the next vertical blank.
    pub fn wait_vblank(&self) -> bool {
        unsafe { self.0.WaitForVBlank().is_ok() }
    }
}

pub struct Gpu {
    /// Creation time stamps (ms): device, swap chain, all.
    pub timing: [f32; 3],
    pub epoch: u64,
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    swap: IDXGISwapChain1,
    pub warp: bool,
    pub samples: u32,
    pub w: u32,
    pub h: u32,
    back: Option<(ID3D11Texture2D, ID3D11RenderTargetView)>,
    msaa: Option<(ID3D11Texture2D, ID3D11RenderTargetView)>,
    vs: ID3D11VertexShader,
    layout: ID3D11InputLayout,
    ps_bg: ID3D11PixelShader,
    ps_cover: ID3D11PixelShader,
    ps_refl: ID3D11PixelShader,
    ps_tex: ID3D11PixelShader,
    ps_viz: ID3D11PixelShader,
    ps_disc: ID3D11PixelShader,
    ps_solid: ID3D11PixelShader,
    ps_shape: ID3D11PixelShader,
    ps_art: ID3D11PixelShader,
    cb: ID3D11Buffer,
    cb_viz: ID3D11Buffer,
    viz: Option<VizConsts>,
    /// Visualizer data texture (dynamic, `VIZ_DATA`Ã—1 R32F) and the data
    /// waiting to go into it.
    vdata: (ID3D11Texture2D, ID3D11ShaderResourceView),
    vdata_new: Box<[f32; VIZ_DATA]>,
    vdata_dirty: bool,
    /// Draw through the MSAA target (off: straight into the back buffer).
    pub use_msaa: bool,
    consts: Option<Consts>,
    vb: Option<ID3D11Buffer>,
    vb_cap: usize,
    s_aniso: ID3D11SamplerState,
    s_lin: ID3D11SamplerState,
    b_opaque: ID3D11BlendState,
    b_premul: ID3D11BlendState,
    b_text: ID3D11BlendState,
    b_add: ID3D11BlendState,
    rs: ID3D11RasterizerState,
}

fn some<T>(o: Option<T>) -> windows::core::Result<T> {
    o.ok_or_else(windows::core::Error::from_win32)
}

unsafe fn compile(entry: PCSTR, target: PCSTR) -> windows::core::Result<Vec<u8>> {
    let mut code = None;
    let mut errs = None;
    let r = D3DCompile(
        HLSL.as_ptr() as *const _,
        HLSL.len(),
        s!("albumflow"),
        None,
        None::<&ID3DInclude>,
        entry,
        target,
        D3DCOMPILE_OPTIMIZATION_LEVEL3,
        0,
        &mut code,
        Some(&mut errs),
    );
    if let Err(e) = r {
        if let Some(b) = errs {
            let msg = std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize());
            eprintln!("albumflow shader: {}", String::from_utf8_lossy(msg));
        }
        return Err(e);
    }
    let b = code.ok_or_else(windows::core::Error::from_win32)?;
    Ok(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec())
}

/// Compiled shaders (vs, ps_bg, ps_cover, ps_refl, ps_tex, ps_viz, ps_disc,
/// ps_solid, ps_shape, ps_art), compiled once per process; [`warm_up`] does
/// it on a worker thread at start-up.
static SHADERS: std::sync::OnceLock<Option<[Vec<u8>; 10]>> = std::sync::OnceLock::new();

fn shaders() -> Option<&'static [Vec<u8>; 10]> {
    SHADERS
        .get_or_init(|| unsafe {
            Some([
                compile(s!("vs"), s!("vs_4_0")).ok()?,
                compile(s!("ps_bg"), s!("ps_4_0")).ok()?,
                compile(s!("ps_cover"), s!("ps_4_0")).ok()?,
                compile(s!("ps_refl"), s!("ps_4_0")).ok()?,
                compile(s!("ps_tex"), s!("ps_4_0")).ok()?,
                compile(s!("ps_viz"), s!("ps_4_0")).ok()?,
                compile(s!("ps_disc"), s!("ps_4_0")).ok()?,
                compile(s!("ps_solid"), s!("ps_4_0")).ok()?,
                compile(s!("ps_shape"), s!("ps_4_0")).ok()?,
                compile(s!("ps_art"), s!("ps_4_0")).ok()?,
            ])
        })
        .as_ref()
}


fn blend(enable: bool, src: D3D11_BLEND, dst: D3D11_BLEND) -> D3D11_BLEND_DESC {
    let rt = D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: enable.into(),
        SrcBlend: src,
        DestBlend: dst,
        BlendOp: D3D11_BLEND_OP_ADD,
        // Keep the target opaque (captures read alpha; DWM ignores it).
        SrcBlendAlpha: if enable { D3D11_BLEND_ZERO } else { D3D11_BLEND_ONE },
        DestBlendAlpha: if enable { D3D11_BLEND_ONE } else { D3D11_BLEND_ZERO },
        BlendOpAlpha: D3D11_BLEND_OP_ADD,
        RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
    };
    D3D11_BLEND_DESC {
        AlphaToCoverageEnable: false.into(),
        IndependentBlendEnable: false.into(),
        RenderTarget: [rt; 8],
    }
}

fn sampler(filter: D3D11_FILTER, aniso: u32, bias: f32) -> D3D11_SAMPLER_DESC {
    D3D11_SAMPLER_DESC {
        Filter: filter,
        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
        MipLODBias: bias,
        MaxAnisotropy: aniso,
        ComparisonFunc: D3D11_COMPARISON_NEVER,
        BorderColor: [0.0; 4],
        MinLOD: 0.0,
        MaxLOD: D3D11_FLOAT32_MAX,
    }
}

/// A device made off the UI thread (creating one takes 100â€“200 ms).
struct Parts {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    warp: bool,
    ms: f32,
}
unsafe impl Send for Parts {}

enum Slot {
    Idle,
    Busy,
    Ready(Parts),
    Failed,
}

static SLOT: std::sync::Mutex<Slot> = std::sync::Mutex::new(Slot::Idle);

fn slot() -> std::sync::MutexGuard<'static, Slot> {
    SLOT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Set once the app starts closing: no device is made after that (a repaint
/// during shutdown must not start Direct3D while the process exits).
static SHUTDOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The app is closing: make no more devices, let one being made finish
/// (up to 2 s) and drop a spare one.
pub fn shutdown() {
    SHUTDOWN.store(true, std::sync::atomic::Ordering::SeqCst);
    let t0 = std::time::Instant::now();
    while matches!(*slot(), Slot::Busy) && t0.elapsed() < std::time::Duration::from_secs(2) {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut s = slot();
    if matches!(*s, Slot::Ready(_)) {
        *s = Slot::Failed;
    }
}

fn shutting_down() -> bool {
    SHUTDOWN.load(std::sync::atomic::Ordering::SeqCst)
}

/// Start making a device (and the shaders) on a worker thread, unless one
/// is being made or waiting already.
pub fn prepare() {
    if shutting_down() {
        return;
    }
    let mut s = slot();
    if !matches!(*s, Slot::Idle) {
        return;
    }
    *s = Slot::Busy;
    drop(s);
    let r = std::thread::Builder::new().name("lime-flow-device".into()).spawn(|| {
        shaders();
        if shutting_down() {
            *slot() = Slot::Failed;
            return;
        }
        let p = unsafe { make_device() };
        *slot() = match p {
            Ok(p) => Slot::Ready(p),
            Err(_) => Slot::Failed,
        };
    });
    if r.is_err() {
        *slot() = Slot::Idle;
    }
}

/// Compile the shaders and make the device in the background (call early).
pub fn warm_up() {
    prepare();
}

unsafe fn make_device() -> Result<Parts, Error> {
            let t0 = std::time::Instant::now();
            let force_warp = std::env::var_os("LIME_FLOW_WARP").is_some() || std::env::var_os("LIME_GPU_WARP").is_some();
            let levels = [
                D3D_FEATURE_LEVEL_11_1,
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_10_0,
            ];
            let mut warp = false;
            let mut dev = None;
            let mut ctx = None;
            let make = |ty: D3D_DRIVER_TYPE, dev: &mut Option<ID3D11Device>, ctx: &mut Option<ID3D11DeviceContext>| {
                D3D11CreateDevice(
                    None::<&IDXGIAdapter>,
                    ty,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(dev),
                    None,
                    Some(ctx),
                )
            };
            if force_warp || make(D3D_DRIVER_TYPE_HARDWARE, &mut dev, &mut ctx).is_err() {
                make(D3D_DRIVER_TYPE_WARP, &mut dev, &mut ctx)?;
                warp = true;
            }
            let dev = some(dev)?;
            let ctx = some(ctx)?;
            Ok(Parts { dev, ctx, warp, ms: t0.elapsed().as_secs_f32() * 1000.0 })
}

impl Gpu {
    /// Swap chain etc. for child window `hwnd` (client `w`Ã—`h`) on the
    /// device [`prepare`] made. `Err(Pending)` while it is still coming.
    pub fn new(hwnd: isize, w: u32, h: u32) -> Result<Gpu, Error> {
        if shutting_down() {
            return Err(Error::Pending);
        }
        let parts = {
            let mut s = slot();
            match std::mem::replace(&mut *s, Slot::Idle) {
                Slot::Ready(p) => p,
                Slot::Busy => {
                    *s = Slot::Busy;
                    return Err(Error::Pending);
                }
                Slot::Idle => {
                    drop(s);
                    prepare();
                    return Err(Error::Pending);
                }
                Slot::Failed => return Err(Error::Other(windows::core::Error::from_win32())),
            }
        };
        unsafe {
            let t0 = std::time::Instant::now();
            let Parts { dev, ctx, warp, ms: t_dev } = parts;
            let dxdev: IDXGIDevice1 = dev.cast()?;
            let _ = dxdev.SetMaximumFrameLatency(2);
            // A device that was lost while waiting.
            dev.GetDeviceRemovedReason()?;
            let factory: IDXGIFactory2 = dxdev.GetAdapter()?.GetParent()?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w.max(1),
                Height: h.max(1),
                Format: FORMAT,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 3,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: 0,
            };
            let hw = HWND(hwnd);
            let swap = match factory.CreateSwapChainForHwnd(&dev, hw, &desc, None, None::<&IDXGIOutput>) {
                Ok(s) => s,
                Err(_) => {
                    // Pre-Windows 10: sequential flip.
                    let d = DXGI_SWAP_CHAIN_DESC1 { SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, ..desc };
                    factory.CreateSwapChainForHwnd(&dev, hw, &d, None, None::<&IDXGIOutput>)?
                }
            };
            let _ = factory.MakeWindowAssociation(hw, DXGI_MWA_NO_ALT_ENTER);

            let t_swap = t0.elapsed().as_secs_f32() * 1000.0;
            let sh = shaders().ok_or_else(windows::core::Error::from_win32)?;
            let vsb = &sh[0];
            let mut vs = None;
            dev.CreateVertexShader(vsb, None::<&ID3D11ClassLinkage>, Some(&mut vs))?;
            let elems = [
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: s!("POSITION"),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: s!("TEXCOORD"),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 16,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: s!("TEXCOORD"),
                    SemanticIndex: 1,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 24,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: s!("TEXCOORD"),
                    SemanticIndex: 2,
                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 32,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: s!("TEXCOORD"),
                    SemanticIndex: 3,
                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 48,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
            ];
            let mut layout = None;
            dev.CreateInputLayout(&elems, vsb, Some(&mut layout))?;
            let ps = |b: &[u8]| -> Result<ID3D11PixelShader, Error> {
                let mut p = None;
                dev.CreatePixelShader(b, None::<&ID3D11ClassLinkage>, Some(&mut p))?;
                Ok(some(p)?)
            };
            let ps_bg = ps(&sh[1])?;
            let ps_cover = ps(&sh[2])?;
            let ps_refl = ps(&sh[3])?;
            let ps_tex = ps(&sh[4])?;
            let ps_viz = ps(&sh[5])?;
            let ps_disc = ps(&sh[6])?;
            let ps_solid = ps(&sh[7])?;
            let ps_shape = ps(&sh[8])?;
            let ps_art = ps(&sh[9])?;
            let mut cb_viz = None;
            dev.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: size_of::<VizConsts>() as u32,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                    StructureByteStride: 0,
                },
                None,
                Some(&mut cb_viz),
            )?;
            let mut vt = None;
            dev.CreateTexture2D(
                &D3D11_TEXTURE2D_DESC {
                    Width: VIZ_DATA as u32,
                    Height: 1,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_R32_FLOAT,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DYNAMIC,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                    MiscFlags: 0,
                },
                None,
                Some(&mut vt),
            )?;
            let vt = some(vt)?;
            let mut vsrv = None;
            dev.CreateShaderResourceView(&vt, None, Some(&mut vsrv))?;
            let vdata = (vt, some(vsrv)?);
            let mut cb = None;
            dev.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: size_of::<Consts>() as u32,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                    StructureByteStride: 0,
                },
                None,
                Some(&mut cb),
            )?;
            // Bias âˆ’Â½: as sharp as the old software warp (level 0 until 2:1),
            // still trilinear so nothing pops or shimmers in motion.
            let mut s_aniso = None;
            dev.CreateSamplerState(&sampler(D3D11_FILTER_ANISOTROPIC, if warp { 4 } else { 16 }, -0.5), Some(&mut s_aniso))?;
            let mut s_lin = None;
            dev.CreateSamplerState(&sampler(D3D11_FILTER_MIN_MAG_MIP_LINEAR, 1, 0.0), Some(&mut s_lin))?;
            let mut b_opaque = None;
            dev.CreateBlendState(&blend(false, D3D11_BLEND_ONE, D3D11_BLEND_ZERO), Some(&mut b_opaque))?;
            let mut b_premul = None;
            dev.CreateBlendState(&blend(true, D3D11_BLEND_ONE, D3D11_BLEND_INV_SRC_ALPHA), Some(&mut b_premul))?;
            // out = coverage Â· factor + dst Â· (1 âˆ’ coverage), per channel.
            let mut b_text = None;
            dev.CreateBlendState(&blend(true, D3D11_BLEND_BLEND_FACTOR, D3D11_BLEND_INV_SRC_COLOR), Some(&mut b_text))?;
            let mut b_add = None;
            dev.CreateBlendState(&blend(true, D3D11_BLEND_ONE, D3D11_BLEND_ONE), Some(&mut b_add))?;
            let mut rs = None;
            dev.CreateRasterizerState(
                &D3D11_RASTERIZER_DESC {
                    FillMode: D3D11_FILL_SOLID,
                    CullMode: D3D11_CULL_NONE,
                    FrontCounterClockwise: false.into(),
                    DepthBias: 0,
                    DepthBiasClamp: 0.0,
                    SlopeScaledDepthBias: 0.0,
                    DepthClipEnable: true.into(),
                    ScissorEnable: false.into(),
                    MultisampleEnable: true.into(),
                    AntialiasedLineEnable: false.into(),
                },
                Some(&mut rs),
            )?;
            // 8Ã— MSAA where available (edges of the turned covers); 4Ã— on the
            // software rasterizer, which pays per sample on the CPU.
            let samples = [8u32, 4, 2]
                .into_iter()
                .filter(|&n| !warp || n <= 4)
                .find(|&n| dev.CheckMultisampleQualityLevels(FORMAT, n).is_ok_and(|q| q > 0))
                .unwrap_or(1);
            let mut g = Gpu {
                timing: [0.0; 3],
                epoch: EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1,
                dev,
                ctx,
                swap,
                warp,
                samples,
                w: 0,
                h: 0,
                back: None,
                msaa: None,
                vs: some(vs)?,
                layout: some(layout)?,
                ps_bg,
                ps_cover,
                ps_refl,
                ps_tex,
                ps_viz,
                ps_disc,
                ps_solid,
                ps_shape,
                ps_art,
                cb: some(cb)?,
                cb_viz: some(cb_viz)?,
                viz: None,
                vdata,
                vdata_new: Box::new([0.0; VIZ_DATA]),
                vdata_dirty: true,
                use_msaa: true,
                consts: None,
                vb: None,
                vb_cap: 0,
                s_aniso: some(s_aniso)?,
                s_lin: some(s_lin)?,
                b_opaque: some(b_opaque)?,
                b_premul: some(b_premul)?,
                b_text: some(b_text)?,
                b_add: some(b_add)?,
                rs: some(rs)?,
            };
            g.targets(w.max(1), h.max(1), false)?;
            g.timing = [t_dev, t_swap, t0.elapsed().as_secs_f32() * 1000.0];
            Ok(g)
        }
    }

    pub fn uploader(&self) -> Uploader {
        Uploader { dev: self.dev.clone(), epoch: self.epoch }
    }

    /// The monitor the strip is on (for vblank pacing).
    pub fn output(&self) -> Option<Output> {
        unsafe { self.swap.GetContainingOutput().ok().map(Output) }
    }

    /// (Re)create the back-buffer and MSAA targets for `w`Ã—`h`.
    unsafe fn targets(&mut self, w: u32, h: u32, resize: bool) -> Result<(), Error> {
        self.back = None;
        self.msaa = None;
        if resize {
            self.ctx.OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>);
            self.ctx.ClearState();
            self.ctx.Flush();
            self.swap.ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, 0)?;
        }
        let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
        let mut rtv = None;
        self.dev.CreateRenderTargetView(&back, None, Some(&mut rtv))?;
        self.back = Some((back, rtv.ok_or_else(windows::core::Error::from_win32)?));
        if self.samples > 1 {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: FORMAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: self.samples, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut t = None;
            self.dev.CreateTexture2D(&desc, None, Some(&mut t))?;
            let t = t.ok_or_else(windows::core::Error::from_win32)?;
            let mut rtv = None;
            self.dev.CreateRenderTargetView(&t, None, Some(&mut rtv))?;
            self.msaa = Some((t, rtv.ok_or_else(windows::core::Error::from_win32)?));
        }
        self.w = w;
        self.h = h;
        Ok(())
    }

    pub fn resize(&mut self, w: u32, h: u32) -> Result<(), Error> {
        if (w, h) == (self.w, self.h) || w == 0 || h == 0 {
            return Ok(());
        }
        unsafe { self.targets(w, h, true) }
    }

    /// Overlay (caption / slider): one level, drawn 1:1.
    pub fn plain(&self, w: u32, h: u32, bgra: &[u8]) -> Result<Tex, Error> {
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: FORMAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: bgra.as_ptr() as *const _,
                SysMemPitch: w * 4,
                SysMemSlicePitch: 0,
            };
            let mut t = None;
            self.dev.CreateTexture2D(&desc, Some(&init), Some(&mut t))?;
            let tex = some(t)?;
            let mut srv = None;
            self.dev.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
            Ok(Tex { tex, srv: some(srv)?, w, h })
        }
    }

    /// Replace the pixels of a same-size one-level texture.
    pub fn update(&self, t: &Tex, bgra: &[u8]) {
        unsafe { self.ctx.UpdateSubresource(&t.tex, 0, None, bgra.as_ptr() as *const _, t.w * 4, 0) };
    }

    /// Now Playing constants and visualizer data for the next frame.
    pub fn set_viz(&mut self, c: &VizConsts, data: &[f32; VIZ_DATA]) {
        // The software rasterizer always takes the shaders' lite paths
        // (visualizer, disc).
        let mut c = *c;
        if self.warp {
            c.v[1][3] = 1.0;
        }
        let c = &c;
        if self.viz != Some(*c) {
            unsafe { self.ctx.UpdateSubresource(&self.cb_viz, 0, None, c as *const VizConsts as *const _, 0, 0) };
            self.viz = Some(*c);
        }
        self.vdata_new.copy_from_slice(data);
        self.vdata_dirty = true;
    }

    /// Is the window visible again after an occluded present?
    pub fn visible_again(&self) -> bool {
        unsafe { self.swap.Present(0, DXGI_PRESENT_TEST) != DXGI_STATUS_OCCLUDED }
    }

    /// Draw one frame and present it (vsync). Never blocks the UI thread:
    /// a full queue skips the frame ([`Shown::Busy`]; draw again on the
    /// next vblank).
    pub fn render(&mut self, verts: &[Vtx], cmds: &[Cmd], consts: &Consts) -> Result<Shown, Error> {
        unsafe {
            if verts.is_empty() {
                return Ok(Shown::Busy);
            }
            if self.vdata_dirty {
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                self.ctx.Map(&self.vdata.0, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m))?;
                std::ptr::copy_nonoverlapping(self.vdata_new.as_ptr(), m.pData as *mut f32, VIZ_DATA);
                self.ctx.Unmap(&self.vdata.0, 0);
                self.vdata_dirty = false;
            }
            if self.vb_cap < verts.len() {
                let cap = verts.len().next_power_of_two().max(1024);
                let mut vb = None;
                self.dev.CreateBuffer(
                    &D3D11_BUFFER_DESC {
                        ByteWidth: (cap * size_of::<Vtx>()) as u32,
                        Usage: D3D11_USAGE_DYNAMIC,
                        BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
                        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                        MiscFlags: 0,
                        StructureByteStride: 0,
                    },
                    None,
                    Some(&mut vb),
                )?;
                self.vb = vb;
                self.vb_cap = cap;
            }
            let vb = self.vb.clone().ok_or_else(windows::core::Error::from_win32)?;
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&vb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m))?;
            std::ptr::copy_nonoverlapping(verts.as_ptr(), m.pData as *mut Vtx, verts.len());
            self.ctx.Unmap(&vb, 0);
            if self.consts != Some(*consts) {
                self.ctx.UpdateSubresource(&self.cb, 0, None, consts as *const Consts as *const _, 0, 0);
                self.consts = Some(*consts);
            }
            let msaa = if self.use_msaa { self.msaa.as_ref() } else { None };
            let rtv = match (msaa, &self.back) {
                (Some((_, r)), _) | (None, Some((_, r))) => r.clone(),
                _ => return Err(Error::Lost),
            };
            let c = &self.ctx;
            c.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
            c.OMSetRenderTargets(Some(&[Some(rtv)]), None::<&ID3D11DepthStencilView>);
            c.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.w as f32,
                Height: self.h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            c.RSSetState(&self.rs);
            c.IASetInputLayout(&self.layout);
            c.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            let stride = size_of::<Vtx>() as u32;
            let offset = 0u32;
            c.IASetVertexBuffers(0, 1, Some(&Some(vb)), Some(&stride), Some(&offset));
            c.VSSetShader(&self.vs, None);
            c.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone()), Some(self.cb_viz.clone())]));
            c.PSSetShaderResources(1, Some(&[Some(self.vdata.1.clone())]));
            let mut last: Option<(Pass, [f32; 4])> = None;
            for cmd in cmds {
                if last.map(|l| l.0) != Some(cmd.pass) || (cmd.pass == Pass::Text && last.map(|l| l.1) != Some(cmd.factor)) {
                    let (ps, bs, smp) = match cmd.pass {
                        Pass::Bg => (&self.ps_bg, &self.b_opaque, &self.s_lin),
                        Pass::Cover => (&self.ps_cover, &self.b_premul, &self.s_aniso),
                        Pass::Refl => (&self.ps_refl, &self.b_premul, &self.s_aniso),
                        Pass::Premul => (&self.ps_tex, &self.b_premul, &self.s_lin),
                        Pass::Text => (&self.ps_tex, &self.b_text, &self.s_lin),
                        Pass::Viz => (&self.ps_viz, &self.b_add, &self.s_lin),
                        Pass::Disc => (&self.ps_disc, &self.b_premul, &self.s_aniso),
                        Pass::Solid => (&self.ps_solid, &self.b_premul, &self.s_lin),
                        Pass::Shape => (&self.ps_shape, &self.b_premul, &self.s_lin),
                        Pass::Art => (&self.ps_art, &self.b_premul, &self.s_aniso),
                    };
                    c.PSSetShader(ps, None);
                    c.OMSetBlendState(bs, Some(&cmd.factor), 0xFFFF_FFFF);
                    c.PSSetSamplers(0, Some(&[Some(smp.clone())]));
                    last = Some((cmd.pass, cmd.factor));
                }
                if cmd.srv.is_some() {
                    c.PSSetShaderResources(0, Some(std::slice::from_ref(&cmd.srv)));
                }
                c.Draw(cmd.count, cmd.first);
            }
            if let (Some((m, _)), Some((b, _))) = (msaa, &self.back) {
                c.ResolveSubresource(b, 0, m, 0, FORMAT);
            }
            let hr = self.swap.Present(1, DXGI_PRESENT_DO_NOT_WAIT);
            if hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET {
                return Err(Error::Lost);
            }
            Ok(if hr == DXGI_ERROR_WAS_STILL_DRAWING {
                Shown::Busy
            } else if hr == DXGI_STATUS_OCCLUDED {
                Shown::Occluded
            } else {
                Shown::Yes
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mip_chain;

    #[test]
    fn shaders_compile() {
        let entries = [("vs", "vs_4_0"), ("ps_bg", "ps_4_0"), ("ps_cover", "ps_4_0"), ("ps_refl", "ps_4_0"), ("ps_tex", "ps_4_0"), ("ps_viz", "ps_4_0"), ("ps_disc", "ps_4_0"), ("ps_solid", "ps_4_0"), ("ps_shape", "ps_4_0"), ("ps_art", "ps_4_0")];
        for (e, t) in entries {
            let e0 = format!("{e} ");
            let t0 = format!("{t} ");
            let r = unsafe { super::compile(windows::core::PCSTR(e0.as_ptr()), windows::core::PCSTR(t0.as_ptr())) };
            assert!(r.is_ok(), "{e} failed to compile");
        }
    }

    #[test]
    fn mip_chain_halves_to_one_pixel_and_averages() {
        let (w, h) = (320u32, 200u32);
        let mut px = vec![0u8; (w * h * 4) as usize];
        for (i, p) in px.chunks_exact_mut(4).enumerate() {
            let v = if (i % w as usize) % 2 == 0 { 200 } else { 100 };
            p.copy_from_slice(&[v, v, v, 255]);
        }
        let m = mip_chain(w, h, &px);
        let dims: Vec<(u32, u32)> = m.iter().map(|l| (l.0, l.1)).collect();
        assert_eq!(dims.first(), Some(&(160, 100)));
        assert_eq!(dims.last(), Some(&(1, 1)));
        // Full chain below level 0: 320 â†’ 1 is 8 halvings.
        assert_eq!(dims.len(), 8);
        // Alternating columns 200/100 average to 150 at level 1.
        assert_eq!(&m[0].2[..4], &[150, 150, 150, 255]);
        for l in &m {
            assert_eq!(l.2.len(), (l.0 * l.1 * 4) as usize);
        }
    }
}