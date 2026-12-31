//! GPU presentation: every panel is a texture (its painted pixels), and a
//! window frame is those textures drawn as quads in z-order with
//! premultiplied-alpha blending. Only the changed part of a panel is
//! uploaded. One device is shared by all windows.

use std::collections::HashMap;

const SHADER: &str = r#"
struct U { rect: vec4<f32>, view: vec4<f32> };
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;

struct VO { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };

@vertex fn vs(@builtin(vertex_index) i: u32) -> VO {
    var c = array<vec2<f32>, 6>(vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0), vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0));
    let p = c[i];
    let px = u.rect.xy + p * u.rect.zw;
    var o: VO;
    o.pos = vec4(px.x / u.view.x * 2.0 - 1.0, 1.0 - px.y / u.view.y * 2.0, 0.0, 1.0);
    o.uv = p;
    return o;
}

@fragment fn fs(v: VO) -> @location(0) vec4<f32> {
    return textureSample(tex, smp, v.uv) * u.view.z;
}
"#;

pub(crate) struct Gpu {
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    shader: wgpu::ShaderModule,
    layout: wgpu::PipelineLayout,
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
}

/// What became of a frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Presented {
    Yes,
    /// Not shown (surface outdated, timeout): try again.
    Retry,
    /// The window cannot be seen (hidden, minimised, covered): draw again
    /// once it can.
    Hidden,
}

/// A window's swap chain.
pub(crate) struct WinSurface {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    /// Format rendered to (the surface format without sRGB: our pixels are
    /// already sRGB-encoded).
    view_format: wgpu::TextureFormat,
}

/// A panel's texture.
pub(crate) struct Layer {
    tex: wgpu::Texture,
    /// The texture as a render target (GPU panels draw into it).
    pub view: wgpu::TextureView,
    ubuf: wgpu::Buffer,
    bind: wgpu::BindGroup,
    pub w: u32,
    pub h: u32,
}

impl Gpu {
    pub fn new(instance: wgpu::Instance, surface: &wgpu::Surface<'_>) -> Result<Gpu, String> {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(surface),
            ..Default::default()
        }))
        .map_err(|e| format!("no graphics adapter: {e}"))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("lime"),
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
            ..Default::default()
        }))
        .map_err(|e| format!("no graphics device: {e}"))?;
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("layer"),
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
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
            ],
        });
        // Layers are drawn 1:1 (pixel-exact): nearest sampling.
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor { label: Some("layer"), ..Default::default() });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("layer"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("layer"), bind_group_layouts: &[Some(&bgl)], immediate_size: 0 });
        Ok(Gpu { adapter, device, queue, bgl, sampler, shader, layout, pipelines: HashMap::new() })
    }

    fn pipeline(&mut self, format: wgpu::TextureFormat) -> &wgpu::RenderPipeline {
        let (device, shader, layout) = (&self.device, &self.shader, &self.layout);
        self.pipelines.entry(format).or_insert_with(|| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("layer"),
                layout: Some(layout),
                vertex: wgpu::VertexState { module: shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        })
    }

    /// Adapter name and backend (diagnostics).
    pub fn describe(&self) -> String {
        let i = self.adapter.get_info();
        format!("{} ({:?})", i.name, i.backend)
    }

    /// Configure a new window surface.
    pub fn attach(&self, surface: wgpu::Surface<'static>, w: u32, h: u32, transparent: bool) -> WinSurface {
        let caps = surface.get_capabilities(&self.adapter);
        let format = caps.formats.iter().copied().find(|f| !f.is_srgb()).or_else(|| caps.formats.first().copied()).unwrap_or(wgpu::TextureFormat::Bgra8Unorm);
        let view_format = format.remove_srgb_suffix();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: w.max(1),
            height: h.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: if transparent {
                // Layers are premultiplied; take that when the platform can.
                [wgpu::CompositeAlphaMode::PreMultiplied, wgpu::CompositeAlphaMode::PostMultiplied, wgpu::CompositeAlphaMode::Inherit].into_iter().find(|m| caps.alpha_modes.contains(m)).unwrap_or(caps.alpha_modes[0])
            } else {
                caps.alpha_modes.first().copied().unwrap_or(wgpu::CompositeAlphaMode::Auto)
            },
            view_formats: if view_format != format { vec![view_format] } else { vec![] },
            color_space: Default::default(),
        };
        surface.configure(&self.device, &config);
        WinSurface { surface, config, view_format }
    }

    pub fn resize(&self, s: &mut WinSurface, w: u32, h: u32) {
        if w == 0 || h == 0 || (s.config.width == w && s.config.height == h) {
            return;
        }
        s.config.width = w;
        s.config.height = h;
        s.surface.configure(&self.device, &s.config);
    }

    pub fn layer(&self, w: u32, h: u32) -> Layer {
        self.layer_with(w, h, false)
    }

    /// A layer a GPU panel renders into.
    pub fn target_layer(&self, w: u32, h: u32) -> Layer {
        self.layer_with(w, h, true)
    }

    fn layer_with(&self, w: u32, h: u32, target: bool) -> Layer {
        let (w, h) = (w.max(1), h.max(1));
        let mut usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
        if target {
            usage |= wgpu::TextureUsages::RENDER_ATTACHMENT;
        }
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("panel"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage,
            view_formats: &[],
        });
        let ubuf = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("panel"), size: 32, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let view = tex.create_view(&Default::default());
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("panel"),
            layout: &self.bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        Layer { tex, view, ubuf, bind, w, h }
    }

    /// Upload the `(x, y, w, h)` part of a premultiplied RGBA image that is
    /// `stride_px` pixels wide into the layer at the same position.
    #[allow(clippy::too_many_arguments)]
    pub fn upload(&self, layer: &Layer, data: &[u8], stride_px: u32, x: u32, y: u32, w: u32, h: u32) {
        if w == 0 || h == 0 || x + w > layer.w || y + h > layer.h {
            return;
        }
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &layer.tex, mip_level: 0, origin: wgpu::Origin3d { x, y, z: 0 }, aspect: wgpu::TextureAspect::All },
            data,
            wgpu::TexelCopyBufferLayout { offset: (y as u64 * stride_px as u64 + x as u64) * 4, bytes_per_row: Some(stride_px * 4), rows_per_image: None },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }

    /// Draw `layers` (layer, x, y, opacity) in order and present.
    pub fn present(&mut self, s: &mut WinSurface, layers: &[(&Layer, i32, i32, f32)], clear: [f64; 4]) -> Presented {
        let frame = match s.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                s.surface.configure(&self.device, &s.config);
                return Presented::Retry;
            }
            wgpu::CurrentSurfaceTexture::Occluded => return Presented::Hidden,
            _ => return Presented::Retry,
        };
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor { format: Some(s.view_format), ..Default::default() });
        let enc = self.encode(&view, s.view_format, layers, clear, s.config.width, s.config.height);
        self.queue.submit([enc.finish()]);
        self.queue.present(frame);
        Presented::Yes
    }

    /// Record drawing `layers` into `view`.
    #[allow(clippy::too_many_arguments)]
    fn encode(&mut self, view: &wgpu::TextureView, format: wgpu::TextureFormat, layers: &[(&Layer, i32, i32, f32)], clear: [f64; 4], vw: u32, vh: u32) -> wgpu::CommandEncoder {
        for (l, x, y, a) in layers {
            let u: [f32; 8] = [*x as f32, *y as f32, l.w as f32, l.h as f32, vw as f32, vh as f32, *a, 0.0];
            self.queue.write_buffer(&l.ubuf, 0, bytemuck::cast_slice(&u));
        }
        let pipeline = self.pipeline(format).clone();
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame") });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("frame"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: clear[0], g: clear[1], b: clear[2], a: clear[3] }), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&pipeline);
            for (l, ..) in layers {
                pass.set_bind_group(0, &l.bind, &[]);
                pass.draw(0..6, 0..1);
            }
        }
        enc
    }

    /// Draw `layers` into an offscreen RGBA texture and read it back
    /// (diagnostics: `LIME_UI_CAPTURE`).
    pub fn capture(&mut self, layers: &[(&Layer, i32, i32, f32)], clear: [f64; 4], w: u32, h: u32) -> Option<Vec<u8>> {
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("capture"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let mut enc = self.encode(&view, format, layers, clear, w, h);
        let row = (w * 4).div_ceil(256) * 256;
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("capture"), size: row as u64 * h as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None } },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit([enc.finish()]);
        buf.map_async(wgpu::MapMode::Read, .., |_| {});
        self.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).ok()?;
        let data = buf.get_mapped_range(..).ok()?;
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h as usize {
            out.extend_from_slice(&data[y * row as usize..y * row as usize + w as usize * 4]);
        }
        Some(out)
    }
}
