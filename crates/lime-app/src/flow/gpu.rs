//! Album Flow's renderer on wgpu (the Win32 build's Direct3D 11 back end,
//! `gpu/mod.rs`, with the same vertex format, passes and constants).
//!
//! Covers are textured quads with real perspective (clip-space `w` =
//! depth), sampled anisotropically from full mip chains so turned covers
//! stay sharp without shimmering; 4x MSAA anti-aliases their edges. A frame
//! is one vertex buffer and a short list of draw commands ([`Cmd`]),
//! resolved into the panel's texture.

use lime_ui::wgpu;
use std::sync::{Arc, OnceLock};

pub const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const SAMPLES: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Vtx {
    /// Clip-space position (x·w, y·w, 0, w).
    pub p: [f32; 4],
    pub uv: [f32; 2],
    /// Cover: (brightness, —); reflection: (brightness, distance below the
    /// floor line in cover heights).
    pub aux: [f32; 2],
    /// Colour / opacity.
    pub c: [f32; 4],
    /// Extra parameters (shape, art glint).
    pub e: [f32; 4],
}

/// How a draw command is shaded and blended.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Pass {
    /// Floor / backdrop gradient (opaque, no texture).
    Bg,
    /// Cover face (edge fade × brightness).
    Cover,
    /// Floor reflection (fading; clipped at the floor line).
    Refl,
    /// Premultiplied-alpha texture.
    Premul,
    /// Vertex-colour quad (premultiplied).
    Solid,
    /// Signed-distance rounded box (fills, rings, soft shadows, glows).
    Shape,
    /// Cover art with brightness, a moving glint and a gloss.
    Art,
    /// Now Playing visualizer (full strip, additive, no texture).
    Viz,
    /// Now Playing disc (texture = album art), its reflection and its
    /// progress ring.
    Disc,
    /// White text coverage (premultiplied) tinted with the vertex colour.
    Tint,
}

const PASSES: [Pass; 10] = [Pass::Bg, Pass::Cover, Pass::Refl, Pass::Premul, Pass::Solid, Pass::Shape, Pass::Art, Pass::Viz, Pass::Disc, Pass::Tint];

pub struct Cmd {
    pub pass: Pass,
    pub tex: Option<Arc<Tex>>,
    pub first: u32,
    pub count: u32,
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub struct Consts {
    pub g0: [f32; 4],
    pub g1: [f32; 4],
    pub g2: [f32; 4],
    pub g3: [f32; 4],
}

/// Now Playing constants (`Vz` in `shaders.wgsl`).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub struct VizConsts {
    pub v: [[f32; 4]; 8],
    /// Disc constants, then the skin's light-end and third colours;
    /// `d[3][3]` = disc angular speed (rad/s, motion blur; 0 = none),
    /// `d[4][3]` = label radius (0 = default).
    pub d: [[f32; 4]; 5],
}

/// Visualizer data texels: bands, peak caps, waveform, track starts,
/// spectrum envelope.
pub const VIZ_DATA: usize = 320;

/// A texture ready to draw (bind group made with it).
pub struct Tex {
    tex: wgpu::Texture,
    bind: wgpu::BindGroup,
    pub w: u32,
    pub h: u32,
}

/// Layouts shared with worker threads (cover textures are made there).
struct Shared {
    tex_layout: wgpu::BindGroupLayout,
}

static SHARED: OnceLock<Shared> = OnceLock::new();

fn shared(device: &wgpu::Device) -> &'static Shared {
    SHARED.get_or_init(|| Shared {
        tex_layout: device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("flow tex"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                count: None,
            }],
        }),
    })
}

/// Box-filtered mip chain of 4-byte pixels, level 1 first.
pub fn mip_chain(w: u32, h: u32, px: &[u8]) -> Vec<(u32, u32, Vec<u8>)> {
    let mut out: Vec<(u32, u32, Vec<u8>)> = Vec::new();
    let (mut cw, mut ch) = (w as usize, h as usize);
    while cw > 1 || ch > 1 {
        let (nw, nh) = ((cw / 2).max(1), (ch / 2).max(1));
        let src: &[u8] = out.last().map_or(px, |l| &l.2);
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

/// A cover texture with a full mip chain (any thread). `bgra`: the pixels
/// are BGRA (lime-art thumbnails), else RGBA.
pub fn cover(device: &wgpu::Device, queue: &wgpu::Queue, w: u32, h: u32, px: &[u8], bgra: bool) -> Tex {
    let mips = mip_chain(w, h, px);
    let format = if bgra { wgpu::TextureFormat::Bgra8Unorm } else { wgpu::TextureFormat::Rgba8Unorm };
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("cover"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1 + mips.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let write = |level: u32, lw: u32, lh: u32, data: &[u8]| {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: level, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(lw * 4), rows_per_image: None },
            wgpu::Extent3d { width: lw, height: lh, depth_or_array_layers: 1 },
        );
    };
    write(0, w, h, px);
    for (i, (mw, mh, d)) in mips.iter().enumerate() {
        write(i as u32 + 1, *mw, *mh, d);
    }
    let view = tex.create_view(&Default::default());
    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("cover"),
        layout: &shared(device).tex_layout,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
    });
    Tex { tex, bind, w, h }
}

/// A texture without mips (text layers, pages: drawn 1:1), RGBA
/// premultiplied; rewrite it with [`Tex::update`].
pub fn plain(device: &wgpu::Device, queue: &wgpu::Queue, w: u32, h: u32, rgba: &[u8]) -> Tex {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("plain"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = tex.create_view(&Default::default());
    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("plain"),
        layout: &shared(device).tex_layout,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
    });
    let t = Tex { tex, bind, w, h };
    t.update(queue, rgba);
    t
}

impl Tex {
    /// Rewrite level 0 (same size, 4 bytes a pixel).
    pub fn update(&self, queue: &wgpu::Queue, px: &[u8]) {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &self.tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            px,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(self.w * 4), rows_per_image: None },
            wgpu::Extent3d { width: self.w, height: self.h, depth_or_array_layers: 1 },
        );
    }
}

pub struct Renderer {
    pipelines: Vec<(Pass, wgpu::RenderPipeline)>,
    consts: wgpu::Buffer,
    viz: wgpu::Buffer,
    vdata: wgpu::Texture,
    viz_last: Option<VizConsts>,
    consts_bind: wgpu::BindGroup,
    s_aniso: wgpu::BindGroup,
    s_lin: wgpu::BindGroup,
    vb: Option<wgpu::Buffer>,
    vb_cap: usize,
    msaa: Option<(wgpu::TextureView, u32, u32)>,
    blank: Tex,
}

fn blend(pass: Pass) -> Option<wgpu::BlendState> {
    match pass {
        Pass::Bg => None,
        Pass::Viz => {
            let add = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add };
            Some(wgpu::BlendState { color: add, alpha: add })
        }
        _ => Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
    }
}

impl Renderer {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Renderer {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("flow"), source: wgpu::ShaderSource::Wgsl(include_str!("shaders.wgsl").into()) });
        let consts_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("flow consts"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
            ],
        });
        let sampler_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("flow sampler"),
            entries: &[wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None }],
        });
        let tex_layout = &shared(device).tex_layout;
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("flow"), bind_group_layouts: &[Some(&consts_layout), Some(tex_layout), Some(&sampler_layout)], immediate_size: 0 });
        let attrs = wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x2, 2 => Float32x2, 3 => Float32x4, 4 => Float32x4];
        let vlayout = wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<Vtx>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &attrs };
        let pipelines = PASSES
            .iter()
            .map(|&pass| {
                let entry = match pass {
                    Pass::Bg => "ps_bg",
                    Pass::Cover => "ps_cover",
                    Pass::Refl => "ps_refl",
                    Pass::Premul => "ps_tex",
                    Pass::Solid => "ps_solid",
                    Pass::Shape => "ps_shape",
                    Pass::Art => "ps_art",
                    Pass::Viz => "ps_viz",
                    Pass::Disc => "ps_disc",
                    Pass::Tint => "ps_tint",
                };
                let p = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(entry),
                    layout: Some(&layout),
                    vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[Some(vlayout.clone())] },
                    primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState { count: SAMPLES, ..Default::default() },
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some(entry),
                        compilation_options: Default::default(),
                        targets: &[Some(wgpu::ColorTargetState { format: FORMAT, blend: blend(pass), write_mask: wgpu::ColorWrites::ALL })],
                    }),
                    multiview_mask: None,
                    cache: None,
                });
                (pass, p)
            })
            .collect();
        let consts = device.create_buffer(&wgpu::BufferDescriptor { label: Some("flow consts"), size: std::mem::size_of::<Consts>() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let viz = device.create_buffer(&wgpu::BufferDescriptor { label: Some("flow viz"), size: std::mem::size_of::<VizConsts>() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let vdata = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("flow viz data"),
            size: wgpu::Extent3d { width: VIZ_DATA as u32, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let vview = vdata.create_view(&Default::default());
        let consts_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("flow consts"),
            layout: &consts_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: consts.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: viz.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&vview) },
            ],
        });
        let sampler = |aniso: u16| {
            let s = device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("flow"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                anisotropy_clamp: aniso,
                ..Default::default()
            });
            device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("flow sampler"), layout: &sampler_layout, entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Sampler(&s) }] })
        };
        let blank = cover(device, queue, 1, 1, &[0, 0, 0, 255], false);
        Renderer { pipelines, consts, viz, vdata, viz_last: None, consts_bind, s_aniso: sampler(16), s_lin: sampler(1), vb: None, vb_cap: 0, msaa: None, blank }
    }

    /// Now Playing constants and visualizer data for the next frame.
    pub fn set_viz(&mut self, queue: &wgpu::Queue, c: &VizConsts, data: &[f32; VIZ_DATA]) {
        if self.viz_last != Some(*c) {
            queue.write_buffer(&self.viz, 0, as_bytes(std::slice::from_ref(c)));
            self.viz_last = Some(*c);
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &self.vdata, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            as_bytes(&data[..]),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(VIZ_DATA as u32 * 4), rows_per_image: None },
            wgpu::Extent3d { width: VIZ_DATA as u32, height: 1, depth_or_array_layers: 1 },
        );
    }

    /// Draw `verts` / `cmds` into `target` (cleared to black first).
    #[allow(clippy::too_many_arguments)]
    pub fn render(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, w: u32, h: u32, verts: &[Vtx], cmds: &[Cmd], consts: &Consts) {
        if verts.is_empty() || w == 0 || h == 0 {
            return;
        }
        if self.msaa.as_ref().is_none_or(|m| (m.1, m.2) != (w, h)) {
            let t = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("flow msaa"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: SAMPLES,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            self.msaa = Some((t.create_view(&Default::default()), w, h));
        }
        if self.vb_cap < verts.len() {
            let cap = verts.len().next_power_of_two().max(1024);
            self.vb = Some(device.create_buffer(&wgpu::BufferDescriptor { label: Some("flow verts"), size: (cap * std::mem::size_of::<Vtx>()) as u64, usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false }));
            self.vb_cap = cap;
        }
        let Some(vb) = &self.vb else { return };
        queue.write_buffer(vb, 0, as_bytes(verts));
        queue.write_buffer(&self.consts, 0, as_bytes(std::slice::from_ref(consts)));
        let Some((msaa, ..)) = &self.msaa else { return };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("flow"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: msaa,
                depth_slice: None,
                resolve_target: Some(target),
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Discard },
            })],
            ..Default::default()
        });
        pass.set_vertex_buffer(0, vb.slice(..));
        pass.set_bind_group(0, &self.consts_bind, &[]);
        let mut last: Option<Pass> = None;
        for cmd in cmds {
            if last != Some(cmd.pass) {
                if let Some((_, p)) = self.pipelines.iter().find(|(k, _)| *k == cmd.pass) {
                    pass.set_pipeline(p);
                }
                let smp = match cmd.pass {
                    Pass::Cover | Pass::Refl | Pass::Art | Pass::Disc => &self.s_aniso,
                    _ => &self.s_lin,
                };
                pass.set_bind_group(2, smp, &[]);
                last = Some(cmd.pass);
            }
            pass.set_bind_group(1, &cmd.tex.as_deref().unwrap_or(&self.blank).bind, &[]);
            pass.draw(cmd.first..cmd.first + cmd.count, 0..1);
        }
    }
}

/// The bytes of plain `#[repr(C)]` float data.
fn as_bytes<T: Copy>(v: &[T]) -> &[u8] {
    // SAFETY: Vtx and Consts are #[repr(C)] structs of f32 (no padding, no
    // invalid bit patterns); the slice lives as long as the result.
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mip_chain_halves_to_one_pixel_and_averages() {
        let px: Vec<u8> = (0..4 * 4 * 4).map(|i| if (i / 4) % 2 == 0 { 0 } else { 200 }).collect();
        let m = mip_chain(4, 4, &px);
        assert_eq!(m.iter().map(|l| (l.0, l.1)).collect::<Vec<_>>(), [(2, 2), (1, 1)]);
        assert_eq!(m[1].2[0], 100);
    }

    #[test]
    fn vertex_is_tightly_packed() {
        assert_eq!(std::mem::size_of::<Vtx>(), 64);
        assert_eq!(std::mem::size_of::<Consts>(), 64);
        assert_eq!(std::mem::size_of::<VizConsts>(), 13 * 16);
    }

    #[test]
    fn shaders_parse_and_validate() {
        let m = naga::front::wgsl::parse_str(include_str!("shaders.wgsl")).unwrap_or_else(|e| panic!("{}", e.emit_to_string(include_str!("shaders.wgsl"))));
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty()).validate(&m).unwrap_or_else(|e| panic!("{e:?}"));
        for e in ["ps_viz", "ps_disc", "ps_cover"] {
            assert!(m.entry_points.iter().any(|p| p.name == e), "{e}");
        }
    }
}
