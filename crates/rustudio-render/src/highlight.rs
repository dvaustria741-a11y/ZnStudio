//! Highlight instances, as Studio 0.747 draws them (checks/mesh-deform/
//! AUDIT.md (g), tools/highlight.py): over the finished image, per
//! Highlight,
//! - the fill: FillColor over every pixel of the adornee's silhouette,
//!   alpha 1 − FillTransparency, a plain blend of display values (green at
//!   0.5 over a 198 grey part: 99, 226, 99);
//! - the outline: 2 px along the silhouette's edge, one each side of it,
//!   OutlineColor at 1 − OutlineTransparency over what is there;
//! - DepthMode AlwaysOnTop: the whole silhouette, through anything in front
//!   (fill and outline drawn over a wall hiding half the part); Occluded:
//!   only where the adornee is the nearest surface, the outline also along
//!   the edge of what hides it.
//! The silhouette is the adornee's drawn geometry (skinned meshes deformed,
//! layered clothing on), rendered into a mask with and without the scene's
//! depth.

use bytemuck::{Pod, Zeroable};
use egui_wgpu::wgpu;
use glam::Mat4;

/// One Highlight's geometry and look for the frame.
#[derive(Clone)]
pub struct HighlightDraw {
    /// The parts it covers (the renderer's items).
    pub items: Vec<rbx_dom_weak::types::Ref>,
    /// Display-value colours, alpha = 1 − transparency.
    pub fill: [f32; 4],
    pub outline: [f32; 4],
    /// DepthMode AlwaysOnTop.
    pub on_top: bool,
    /// Outline width in display pixels; 0.0 uses Roblox Highlight's 2 px 4-neighbor edge.
    pub outline_px: f32,
    /// Also include completely transparent (`Transparency >= 1`) parts (editor outlines).
    pub include_invisible: bool,
}

/// Borrowed view of a [`HighlightDraw`] to avoid cloning large item lists per frame.
#[derive(Clone, Copy)]
pub struct HighlightDrawRef<'a> {
    pub items: &'a [rbx_dom_weak::types::Ref],
    pub fill: [f32; 4],
    pub outline: [f32; 4],
    pub on_top: bool,
    pub outline_px: f32,
    pub include_invisible: bool,
}

impl HighlightDraw {
    #[inline]
    pub fn as_ref(&self) -> HighlightDrawRef<'_> {
        HighlightDrawRef {
            items: &self.items,
            fill: self.fill,
            outline: self.outline,
            on_top: self.on_top,
            outline_px: self.outline_px,
            include_invisible: self.include_invisible,
        }
    }
}

/// Prepared per-highlight batch ready for [`HighlightPass::draw`].
pub(crate) struct PreparedHighlight<'a> {
    pub draw: HighlightDrawRef<'a>,
    /// `(mesh_slot, range)` slices into `flat_insts` (indices relative to the start of `flat_insts`).
    pub runs: std::ops::Range<usize>,
    /// Precomputed world AABB `(min, max)` across all instances, or `None` for full-screen scissor.
    pub world_bounds: Option<(glam::Vec3, glam::Vec3)>,
}

/// Studio draws at most this many Highlights at once.
pub const MAX: usize = 31;
/// Extra uniform slots reserved so editor selection/hover outlines can be drawn
/// in a follow-up `draw_highlights` call in the same frame without overwriting
/// Highlight instance uniforms already queued for submission.
const MAX_SLOTS: usize = MAX + 8;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Inst {
    pub r0: [f32; 4],
    pub r1: [f32; 4],
    pub r2: [f32; 4],
    pub size: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Params {
    view_proj: [[f32; 4]; 4],
    fill: [f32; 4],
    outline: [f32; 4],
    /// x: 1 AlwaysOnTop, 0 Occluded; y: outline width in display pixels (0 = Highlight default).
    mode: [f32; 4],
    cam_pos: [f32; 4],
    _pad: [f32; 32],
}

const SHADER: &str = r#"
struct Params { view_proj: mat4x4<f32>, fill: vec4<f32>, outline: vec4<f32>, mode: vec4<f32>, cam_pos: vec4<f32> };
@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var mask: texture_2d<f32>;
@group(0) @binding(2) var mask_h: texture_2d<f32>;

struct In {
    @location(0) pos: vec3<f32>,
    @location(2) r0: vec4<f32>,
    @location(3) r1: vec4<f32>,
    @location(4) r2: vec4<f32>,
    @location(5) size: vec4<f32>,
};

struct MaskOut {
    // Match `PartOut.clip` (`@invariant`) so the depth-tested visible mask
    // pass computes identical clip positions to the main scene depth pass.
    @builtin(position) @invariant clip: vec4<f32>,
};

@vertex
fn vs_mask(v: In) -> MaskOut {
    // (as the part shader: camera-relative position, so the adornee's own
    // surfaces pass the GreaterEqual depth test against the scene)
    let l = v.pos * v.size.xyz;
    let origin = vec3<f32>(v.r0.w, v.r1.w, v.r2.w);
    let rel = (origin - p.cam_pos.xyz) + (v.r0.xyz * l.x + v.r1.xyz * l.y + v.r2.xyz * l.z);
    return MaskOut(p.view_proj * vec4<f32>(rel, 1.0));
}

@fragment
fn fs_mask() -> @location(0) vec4<f32> {
    return vec4<f32>(1.0);
}

@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let x = f32(i32(i & 1u) * 4 - 1);
    let y = f32(i32(i >> 1u) * 4 - 1);
    return vec4<f32>(x, y, 0.0, 1.0);
}

fn mask_cov(q: vec2<i32>, dims: vec2<i32>, clamp_edge: bool) -> f32 {
    if (clamp_edge) {
        let cq = clamp(q, vec2<i32>(0), dims - vec2<i32>(1));
        let m = textureLoad(mask, cq, 0);
        return select(m.g, m.r, p.mode.x > 0.5);
    }
    if (q.x < 0 || q.y < 0 || q.x >= dims.x || q.y >= dims.y) { return 0.0; }
    let m = textureLoad(mask, q, 0);
    return select(m.g, m.r, p.mode.x > 0.5);
}

fn inside(q: vec2<i32>, dims: vec2<i32>) -> bool {
    return mask_cov(q, dims, false) > 0.5;
}

// Separable Pass 1 (horizontal): for each pixel, store exact horizontal distance
// (0..lim, 255 = none) to the nearest outside pixel (R) and nearest inside pixel (G).
@fragment
fn fs_dist_h(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(mask));
    let q = vec2<i32>(pos.xy);
    let r = clamp(p.mode.y * 0.5, 0.5, 32.0);
    let lim = i32(ceil(r + 1.0));
    var d_out = 255;
    var d_in = 255;
    let c0 = mask_cov(q, dims, true) > 0.5;
    if (c0) { d_in = 0; } else { d_out = 0; }
    for (var dx = 1; dx <= lim; dx++) {
        let l = mask_cov(q - vec2<i32>(dx, 0), dims, true) > 0.5;
        let ri = mask_cov(q + vec2<i32>(dx, 0), dims, true) > 0.5;
        if (d_out == 255 && (!l || !ri)) { d_out = dx; }
        if (d_in == 255 && (l || ri)) { d_in = dx; }
        if (d_out != 255 && d_in != 255) { break; }
    }
    return vec4<f32>(f32(d_out) * (1.0 / 255.0), f32(d_in) * (1.0 / 255.0), 0.0, 1.0);
}

// Separable Pass 2 (vertical) + composite: combines vertical offset dy with the
// precomputed horizontal distance dx from mask_h for exact Euclidean distance in O(R).
@fragment
fn fs_comp(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(mask));
    let q = vec2<i32>(pos.xy);
    let me = inside(q, dims);
    let af = select(0.0, p.fill.a, me);
    var ao = 0.0;
    if (p.mode.y <= 0.0) {
        // Roblox Highlight default: exact 2 px 4-neighbor silhouette edge.
        let edge = inside(q + vec2<i32>(1, 0), dims) != me || inside(q - vec2<i32>(1, 0), dims) != me
            || inside(q + vec2<i32>(0, 1), dims) != me || inside(q - vec2<i32>(0, 1), dims) != me;
        ao = select(0.0, p.outline.a, edge);
    } else if (p.outline.a > 0.0) {
        let r = clamp(p.mode.y * 0.5, 0.5, 32.0);
        let lim = i32(ceil(r + 1.0));
        var min_d2 = 1e9;
        let h0 = textureLoad(mask_h, q, 0);
        let dx0 = round(select(h0.g, h0.r, me) * 255.0);
        if (dx0 < 254.5) { min_d2 = dx0 * dx0; }
        let full_d2 = r * r;
        if (min_d2 > full_d2) {
            for (var dy = 1; dy <= lim; dy++) {
                let dyf = f32(dy);
                let dy2 = dyf * dyf;
                if (dy2 >= min_d2) { break; }
                let y_lo = clamp(q.y - dy, 0, dims.y - 1);
                let y_hi = clamp(q.y + dy, 0, dims.y - 1);
                let h_lo = textureLoad(mask_h, vec2<i32>(q.x, y_lo), 0);
                let h_hi = textureLoad(mask_h, vec2<i32>(q.x, y_hi), 0);
                let dx_lo = round(select(h_lo.g, h_lo.r, me) * 255.0);
                let dx_hi = round(select(h_hi.g, h_hi.r, me) * 255.0);
                let dx = min(dx_lo, dx_hi);
                if (dx < 254.5) {
                    min_d2 = min(min_d2, dx * dx + dy2);
                    if (min_d2 <= full_d2) { break; }
                }
            }
        }
        ao = clamp(r + 1.0 - sqrt(min_d2), 0.0, 1.0) * p.outline.a;
    }
    if (af <= 0.0 && ao <= 0.0) { discard; }
    // fill over the image, then the outline over that (premultiplied)
    let rgb = p.fill.rgb * af * (1.0 - ao) + p.outline.rgb * ao;
    let a = 1.0 - (1.0 - af) * (1.0 - ao);
    return vec4<f32>(rgb, a);
}
"#;

struct HighlightTarget {
    size: [u32; 2],
    ms: wgpu::TextureView,
    one: wgpu::TextureView,
    mask_h: wgpu::TextureView,
    dist_h_bg: wgpu::BindGroup,
    comp_bg: wgpu::BindGroup,
}

pub struct HighlightPass {
    all: wgpu::RenderPipeline,
    all_1x: wgpu::RenderPipeline,
    visible: wgpu::RenderPipeline,
    dist_h: wgpu::RenderPipeline,
    comp: wgpu::RenderPipeline,
    dist_h_layout: wgpu::BindGroupLayout,
    layout: wgpu::BindGroupLayout,
    params_layout: wgpu::BindGroupLayout,
    params: wgpu::Buffer,
    params_bg: wgpu::BindGroup,
    param_cursor: usize,
    insts: wgpu::Buffer,
    inst_cap: usize,
    inst_cursor: usize,
    target: Option<HighlightTarget>,
    /// Reusable per-frame scratch buffers to avoid heap churn on large selections.
    pub(crate) scratch_entries: Vec<(usize, Inst)>,
    pub(crate) scratch_insts: Vec<Inst>,
    pub(crate) scratch_runs: Vec<(usize, std::ops::Range<u32>)>,
}

pub(crate) const MASK_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg8Unorm;
const PARAMS_STRIDE: u64 = std::mem::size_of::<Params>() as u64;

impl HighlightPass {
    pub fn new(
        device: &wgpu::Device,
        display: wgpu::TextureFormat,
        depth: wgpu::TextureFormat,
        samples: u32,
        vertex_stride: u64,
    ) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("highlight"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let tex_entry = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let params_entry = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size: wgpu::BufferSize::new(PARAMS_STRIDE),
            },
            count: None,
        };
        let dist_h_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("highlight dist h"),
            entries: &[params_entry, tex_entry(1)],
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("highlight"),
            entries: &[params_entry, tex_entry(1), tex_entry(2)],
        });
        let params_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("highlight params"),
            entries: &[params_entry],
        });
        let dist_h_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("highlight dist h"),
            bind_group_layouts: &[Some(&dist_h_layout)],
            immediate_size: 0,
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("highlight"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let mask_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("highlight mask"),
            bind_group_layouts: &[Some(&params_layout)],
            immediate_size: 0,
        });
        let vbuf = [
            Some(wgpu::VertexBufferLayout {
                array_stride: vertex_stride,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![0 => Float32x3],
            }),
            Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<Inst>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &wgpu::vertex_attr_array![2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4],
            }),
        ];
        let mask_pipe = |label: &str, writes: wgpu::ColorWrites, depth_test: bool, count: u32| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&mask_pl),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_mask"),
                    compilation_options: Default::default(),
                    buffers: &vbuf,
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: depth_test.then(|| wgpu::DepthStencilState {
                    format: depth,
                    depth_write_enabled: Some(false),
                    // reverse-Z: nearer is greater; the adornee's own
                    // surfaces are equal
                    depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState { count, mask: !0, alpha_to_coverage_enabled: false },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs_mask"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format: MASK_FORMAT, blend: None, write_mask: writes })],
                }),
                multiview_mask: None,
                cache: crate::pipeline_cache::current(),
            })
        };
        let all = mask_pipe("highlight mask", wgpu::ColorWrites::RED, false, samples);
        let all_1x = if samples == 1 {
            all.clone()
        } else {
            mask_pipe("highlight mask 1x", wgpu::ColorWrites::RED, false, 1)
        };
        let visible = mask_pipe("highlight visible mask", wgpu::ColorWrites::GREEN, true, samples);
        let dist_h = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("highlight dist h"),
            layout: Some(&dist_h_pl),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs_full"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_dist_h"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: MASK_FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        });
        let premul = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        };
        let comp = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("highlight composite"),
            layout: Some(&pl),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs_full"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_comp"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: display,
                    blend: Some(wgpu::BlendState { color: premul, alpha: premul }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        });
        let params = Self::params_buf(device);
        let insts = Self::inst_buf(device, 64);
        let params_bg = Self::make_params_bg(device, &params_layout, &params);
        HighlightPass {
            all,
            all_1x,
            visible,
            dist_h,
            comp,
            dist_h_layout,
            layout,
            params_layout,
            params,
            params_bg,
            param_cursor: 0,
            insts,
            inst_cap: 64,
            inst_cursor: 0,
            target: None,
            scratch_entries: Vec::new(),
            scratch_insts: Vec::new(),
            scratch_runs: Vec::new(),
        }
    }

    fn params_buf(device: &wgpu::Device) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("highlight params"),
            size: PARAMS_STRIDE * MAX_SLOTS as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn make_params_bg(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, params: &wgpu::Buffer) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("highlight params"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: params,
                    offset: 0,
                    size: wgpu::BufferSize::new(PARAMS_STRIDE),
                }),
            }],
        })
    }

    fn inst_buf(device: &wgpu::Device, n: usize) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("highlight instances"),
            size: (n * std::mem::size_of::<Inst>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Resets per-frame uniform/instance cursors at the start of a new frame.
    pub(crate) fn begin_frame(&mut self) {
        self.param_cursor = 0;
        self.inst_cursor = 0;
    }

    /// Draws the highlights over `display` from the shared flat `scratch_insts`
    /// and `scratch_runs` buffers already populated by the renderer.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        size: [u32; 2],
        samples: u32,
        depth: &wgpu::TextureView,
        display: &wgpu::TextureView,
        view_proj: Mat4,
        cam_pos: glam::Vec3,
        meshes: &[crate::render::Mesh],
        list: &[PreparedHighlight<'_>],
    ) {
        if list.is_empty() {
            return;
        }
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("highlights") });
        if self.encode(device, queue, &mut encoder, size, samples, depth, display, view_proj, cam_pos, meshes, list) {
            crate::gpu_timing::submit(device, queue, "gpu: highlight", [encoder]);
        }
    }

    /// Encodes the highlight passes into `encoder`. Returns `true` if any highlight drew.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn encode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        size: [u32; 2],
        samples: u32,
        depth: &wgpu::TextureView,
        display: &wgpu::TextureView,
        view_proj: Mat4,
        cam_pos: glam::Vec3,
        meshes: &[crate::render::Mesh],
        list: &[PreparedHighlight<'_>],
    ) -> bool {
        if list.is_empty() {
            return false;
        }
        let n_draws = list.len().min(MAX);
        // If multiple draw_highlights calls happen in one frame (e.g. game Highlights
        // followed by editor outlines), keep writing to non-overlapping uniform/instance
        // slices so queued encoders never race on queue.write_buffer.
        if self.param_cursor + n_draws > MAX_SLOTS {
            self.params = Self::params_buf(device);
            self.params_bg = Self::make_params_bg(device, &self.params_layout, &self.params);
            self.param_cursor = 0;
            self.target = None;
        }
        if self.target.as_ref().is_none_or(|t| t.size != size) {
            self.target = None;
            let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
            let val = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let tex = |label: &str, n: u32, usage: wgpu::TextureUsages| {
                device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some(label),
                        size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: n,
                        dimension: wgpu::TextureDimension::D2,
                        format: MASK_FORMAT,
                        usage,
                        view_formats: &[],
                    })
                    .create_view(&Default::default())
            };
            let one = tex("highlight mask", 1, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING);
            let ms = if samples == 1 { one.clone() } else { tex("highlight mask msaa", samples, wgpu::TextureUsages::RENDER_ATTACHMENT) };
            let mask_h = tex("highlight dist h", 1, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING);
            let params_binding = wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &self.params,
                    offset: 0,
                    size: wgpu::BufferSize::new(PARAMS_STRIDE),
                }),
            };
            let dist_h_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("highlight dist h"),
                layout: &self.dist_h_layout,
                entries: &[
                    params_binding.clone(),
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&one) },
                ],
            });
            let comp_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("highlight"),
                layout: &self.layout,
                entries: &[
                    params_binding,
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&one) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&mask_h) },
                ],
            });
            let val_err = crate::gpu_caps::pop_error_scope(val);
            let oom_err = crate::gpu_caps::pop_error_scope(oom);
            if let Some(err) = oom_err {
                crate::gpu_health::mark_oom("highlight mask", &err.to_string());
                return false;
            }
            if let Some(err) = val_err {
                log::warn!(target: "rustudio::gpu", "highlight mask creation failed: {err}");
                return false;
            }
            self.target = Some(HighlightTarget { size, ms, one, mask_h, dist_h_bg, comp_bg });
        }
        let n_inst = self.scratch_insts.len();
        if self.inst_cursor + n_inst > self.inst_cap {
            self.inst_cap = (self.inst_cursor + n_inst).max(64).next_power_of_two();
            self.insts = Self::inst_buf(device, self.inst_cap);
            self.inst_cursor = 0;
        }
        let inst_base = self.inst_cursor;
        if n_inst > 0 {
            let byte_off = (inst_base * std::mem::size_of::<Inst>()) as u64;
            queue.write_buffer(&self.insts, byte_off, bytemuck::cast_slice(&self.scratch_insts));
            self.inst_cursor += n_inst;
        }
        let param_base = self.param_cursor;
        for (i, item) in list.iter().take(n_draws).enumerate() {
            let h = &item.draw;
            let p = Params {
                view_proj: view_proj.to_cols_array_2d(),
                fill: h.fill,
                outline: h.outline,
                mode: [if h.on_top { 1.0 } else { 0.0 }, h.outline_px.max(0.0), 0.0, 0.0],
                cam_pos: [cam_pos.x, cam_pos.y, cam_pos.z, 0.0],
                _pad: [0.0; 32],
            };
            queue.write_buffer(&self.params, (param_base + i) as u64 * PARAMS_STRIDE, bytemuck::bytes_of(&p));
        }
        self.param_cursor += n_draws;
        let Some(tgt) = self.target.as_ref() else { return false };
        // Project the precomputed world AABB (8 corners, O(1)) to a tight
        // screen-space scissor rect; fall back to full screen if a box crosses
        // behind the camera or any mesh is skinned (`world_bounds` is `None`).
        let rect_of = |world_bounds: Option<(glam::Vec3, glam::Vec3)>, outline_px: f32| -> [u32; 4] {
            let full = [0, 0, size[0], size[1]];
            let Some((wlo, whi)) = world_bounds else { return full };
            if !(wlo.is_finite() && whi.is_finite()) {
                return full;
            }
            let (mut lo, mut hi) = (glam::Vec2::splat(f32::INFINITY), glam::Vec2::splat(f32::NEG_INFINITY));
            for c in 0..8 {
                let world = glam::Vec3::new(
                    if c & 1 == 0 { wlo.x } else { whi.x },
                    if c & 2 == 0 { wlo.y } else { whi.y },
                    if c & 4 == 0 { wlo.z } else { whi.z },
                );
                let clip = view_proj * (world - cam_pos).extend(1.0);
                if clip.w <= 1e-3 {
                    return full;
                }
                let ndc = glam::Vec2::new(clip.x, clip.y) / clip.w;
                let px = glam::Vec2::new((ndc.x + 1.0) * 0.5 * size[0] as f32, (1.0 - ndc.y) * 0.5 * size[1] as f32);
                lo = lo.min(px);
                hi = hi.max(px);
            }
            let margin = if outline_px > 0.0 {
                (outline_px * 0.5).ceil() + 4.0
            } else {
                4.0
            };
            let x0 = (lo.x.floor() - margin).clamp(0.0, size[0] as f32) as u32;
            let y0 = (lo.y.floor() - margin).clamp(0.0, size[1] as f32) as u32;
            let x1 = (hi.x.ceil() + margin).clamp(0.0, size[0] as f32) as u32;
            let y1 = (hi.y.ceil() + margin).clamp(0.0, size[1] as f32) as u32;
            [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
        };
        let inst_stride = std::mem::size_of::<Inst>() as u64;
        let base = inst_base as u32;
        for (i, item) in list.iter().take(n_draws).enumerate() {
            let h = &item.draw;
            let runs = &self.scratch_runs[item.runs.clone()];
            let off = [((param_base + i) as u64 * PARAMS_STRIDE) as u32];
            let [x, y, w, h_rect] = rect_of(item.world_bounds, h.outline_px);
            if w == 0 || h_rect == 0 {
                continue;
            }
            let draw_meshes = |pass: &mut wgpu::RenderPass| {
                pass.set_bind_group(0, &self.params_bg, &off);
                #[cfg(not(target_arch = "wasm32"))]
                {
                    pass.set_vertex_buffer(1, self.insts.slice(..));
                    for &(mesh_slot, ref range) in runs {
                        let start = base + range.start;
                        let end = base + range.end;
                        if end > start {
                            meshes[mesh_slot].draw(pass, start..end);
                        }
                    }
                }
                #[cfg(target_arch = "wasm32")]
                {
                    for &(mesh_slot, ref range) in runs {
                        let count = range.end - range.start;
                        if count == 0 {
                            continue;
                        }
                        let start_bytes = (base + range.start) as u64 * inst_stride;
                        pass.set_vertex_buffer(1, self.insts.slice(start_bytes..));
                        meshes[mesh_slot].draw(pass, 0..count);
                    }
                }
            };
            let _ = inst_stride;
            if h.on_top {
                // AlwaysOnTop only needs a 1x single-sample mask directly into `one`:
                // skips MSAA clear, 4x fill, MSAA resolve, and the depth-tested pass.
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("highlight mask 1x"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &tgt.one,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.all_1x);
                draw_meshes(&mut pass);
            } else {
                {
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("highlight mask"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &tgt.ms,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    pass.set_pipeline(&self.all);
                    draw_meshes(&mut pass);
                }
                {
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("highlight visible mask"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &tgt.ms,
                            depth_slice: None,
                            resolve_target: (samples > 1).then_some(&tgt.one),
                            ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                        })],
                        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                            view: depth,
                            depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }),
                            stencil_ops: None,
                        }),
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    pass.set_pipeline(&self.visible);
                    draw_meshes(&mut pass);
                }
            }
            if h.outline_px > 0.0 && h.outline[3] > 0.0 {
                // Horizontal pass of the separable Euclidean distance transform,
                // expanded vertically by `lim` so Pass 2's vertical reads stay in bounds.
                let lim = ((h.outline_px * 0.5).clamp(0.5, 32.0) + 1.0).ceil() as u32;
                let yh0 = y.saturating_sub(lim);
                let yh1 = (y + h_rect + lim).min(size[1]);
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("highlight dist h"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &tgt.mask_h,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_scissor_rect(x, yh0, w, yh1.saturating_sub(yh0));
                pass.set_pipeline(&self.dist_h);
                pass.set_bind_group(0, &tgt.dist_h_bg, &off);
                pass.draw(0..3, 0..1);
            }
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("highlight composite"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: display,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_scissor_rect(x, y, w, h_rect);
                pass.set_pipeline(&self.comp);
                pass.set_bind_group(0, &tgt.comp_bg, &off);
                pass.draw(0..3, 0..1);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::SHADER;
    use egui_wgpu::wgpu::naga;

    #[test]
    fn vs_mask_position_output_is_invariant() {
        let module = naga::front::wgsl::parse_str(SHADER)
            .unwrap_or_else(|e| panic!("highlight WGSL parse failed: {}", e.emit_to_string(SHADER)));
        let _info = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("highlight WGSL must validate");

        let ep = module
            .entry_points
            .iter()
            .find(|e| e.name == "vs_mask" && e.stage == naga::ShaderStage::Vertex)
            .expect("vs_mask vertex entry point");
        let res = ep.function.result.as_ref().expect("vs_mask result");
        let invariant = match &res.binding {
            Some(naga::Binding::BuiltIn(naga::BuiltIn::Position { invariant })) => *invariant,
            None => match &module.types[res.ty].inner {
                naga::TypeInner::Struct { members, .. } => members.iter().any(|m| {
                    matches!(
                        m.binding,
                        Some(naga::Binding::BuiltIn(naga::BuiltIn::Position { invariant: true }))
                    )
                }),
                other => panic!("unexpected vs_mask return type: {other:?}"),
            },
            other => panic!("unexpected vs_mask binding: {other:?}"),
        };
        assert!(
            invariant,
            "vs_mask @builtin(position) must be @invariant to match PartOut.clip"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn highlight_shader_compiles_for_gles_without_fragment_invariant() {
        let module = naga::front::wgsl::parse_str(SHADER)
            .unwrap_or_else(|e| panic!("highlight WGSL parse failed: {}", e.emit_to_string(SHADER)));
        let info = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("highlight WGSL must validate");

        for gles_ver in [300u16, 320u16] {
            for (stage, entry) in [
                (naga::ShaderStage::Vertex, "vs_mask"),
                (naga::ShaderStage::Fragment, "fs_mask"),
                (naga::ShaderStage::Vertex, "vs_full"),
                (naga::ShaderStage::Fragment, "fs_dist_h"),
                (naga::ShaderStage::Fragment, "fs_comp"),
            ] {
                let mut glsl = String::new();
                let opts = naga::back::glsl::Options {
                    version: naga::back::glsl::Version::new_gles(gles_ver),
                    ..Default::default()
                };
                let pipe = naga::back::glsl::PipelineOptions {
                    shader_stage: stage,
                    entry_point: entry.to_string(),
                    multiview: None,
                };
                let mut writer = naga::back::glsl::Writer::new(
                    &mut glsl,
                    &module,
                    &info,
                    &opts,
                    &pipe,
                    naga::proc::BoundsCheckPolicies::default(),
                )
                .unwrap_or_else(|e| panic!("GLSL ES {gles_ver} init failed for {entry}: {e:?}"));
                writer
                    .write()
                    .unwrap_or_else(|e| panic!("GLSL ES {gles_ver} write failed for {entry}: {e:?}"));
                if stage == naga::ShaderStage::Vertex && entry == "vs_mask" {
                    assert!(
                        glsl.contains("invariant gl_Position;"),
                        "vs_mask GLSL ES {gles_ver} should mark gl_Position invariant:\n{glsl}"
                    );
                }
                if stage == naga::ShaderStage::Fragment {
                    for line in glsl.lines() {
                        assert!(
                            !line.trim().starts_with("invariant "),
                            "fragment shader {entry} emitted illegal GLES invariant qualifier: {line}"
                        );
                    }
                }
            }
        }
    }
}
