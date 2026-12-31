//! One view's pictures (the editor's viewport or a client window's) and the
//! commands that run a chain on it.

use std::sync::Arc;

use egui_wgpu::wgpu;
use rustudio_reshade_fx::{Dim, Elem, Preset};

use super::build::{self, Chain, ChainPass, Content, Read, Work, PICTURE, PICTURE_SRGB};
use super::sources::{self, Clock, Inputs};

/// How the scene's depth is to be read.
#[derive(Clone, Copy, Debug)]
pub struct Lens {
    /// The near plane, in studs.
    pub near: f32,
    /// An orthographic camera's far distance.
    pub ortho_far: Option<f32>,
}

struct PassGroups {
    /// Uniforms, textures, samplers and storages, where it has any.
    groups: [Option<wgpu::BindGroup>; 4],
    /// Empty: the picture.
    targets: Vec<wgpu::TextureView>,
    reads_color: bool,
}

/// The mip levels of a texture: where each is drawn, and what from.
type Mips = Vec<(wgpu::TextureView, wgpu::BindGroup)>;

pub struct View {
    chain: Arc<Chain>,
    /// The picture as the effects leave it.
    work: wgpu::Texture,
    work_view: wgpu::TextureView,
    work_srgb: Option<wgpu::TextureView>,
    /// The picture as a pass finds it.
    color: wgpu::Texture,
    depth: Option<wgpu::TextureView>,
    stencil: Option<wgpu::TextureView>,
    lens: wgpu::Buffer,
    /// The scene's depth, bound; made again when that is another texture.
    depth_group: Option<(wgpu::TextureView, wgpu::BindGroup)>,
    /// The picture to copy in, bound, when the sizes differ.
    show: wgpu::BindGroup,
    techniques: Vec<Vec<PassGroups>>,
    mips: Vec<Option<Mips>>,
    blocks: Vec<Vec<u8>>,
    buffers: Vec<Option<wgpu::Buffer>>,
    states: Vec<Vec<[f64; 2]>>,
    /// The preset whose values are in `blocks`.
    values: Option<Arc<Preset>>,
    clock: Clock,
}

fn texture(
    device: &wgpu::Device,
    label: &str,
    size: [u32; 2],
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
    view_formats: &[wgpu::TextureFormat],
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats,
    })
}

fn group(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, entries: &[(u32, wgpu::BindingResource<'_>)]) -> wgpu::BindGroup {
    let entries: Vec<_> =
        entries.iter().map(|(binding, resource)| wgpu::BindGroupEntry { binding: *binding, resource: resource.clone() }).collect();
    device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("reshade"), layout, entries: &entries })
}

impl View {
    /// Makes the textures of a view. Fails when they don't fit.
    pub fn new(device: &wgpu::Device, chain: Arc<Chain>) -> Result<View, String> {
        let kit = chain.kit.clone().ok_or("the effects were not built")?;
        let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let view = Self::make(device, chain, &kit);
        let validation = crate::gpu_caps::pop_error_scope(validation);
        let memory = crate::gpu_caps::pop_error_scope(memory);
        match memory.or(validation) {
            Some(e) => Err(e.to_string().lines().map(str::trim).collect::<Vec<_>>().join(" ")),
            None => Ok(view),
        }
    }

    fn make(device: &wgpu::Device, chain: Arc<Chain>, kit: &build::Kit) -> View {
        use wgpu::TextureUsages as U;
        let c = &*chain;
        let srgb: &[wgpu::TextureFormat] = if c.srgb_picture { &[PICTURE_SRGB] } else { &[] };
        let work = texture(
            device,
            "reshade picture",
            c.size,
            PICTURE,
            U::COPY_SRC | U::COPY_DST | U::RENDER_ATTACHMENT | U::TEXTURE_BINDING,
            srgb,
        );
        let color = texture(device, "reshade color", c.size, PICTURE, U::COPY_DST | U::TEXTURE_BINDING, srgb);
        let depth = c.uses_depth.then(|| {
            let t = texture(device, "reshade depth", c.size, c.depth_format, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING, &[]);
            t.create_view(&Default::default())
        });
        let needs_stencil =
            c.techniques.iter().flat_map(|t| &t.passes).any(|p| matches!(p.work, Work::Draw { stencil: Some(_), .. }));
        let stencil = needs_stencil.then(|| {
            let t = texture(device, "reshade stencil", c.size, wgpu::TextureFormat::Stencil8, U::RENDER_ATTACHMENT, &[]);
            t.create_view(&Default::default())
        });
        let own: Vec<Option<wgpu::Texture>> = c
            .textures
            .iter()
            .map(|t| match t.content {
                Content::Own => Some(device.create_texture(&build::descriptor(t))),
                Content::Shared => t.shared.clone(),
                Content::Color => Some(color.clone()),
                Content::Depth => None,
            })
            .collect();
        let buffers: Vec<Option<wgpu::Buffer>> = c
            .effects
            .iter()
            .map(|e| {
                (!e.uniforms.is_empty()).then(|| {
                    device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some(&e.file),
                        size: e.uniforms.len() as u64,
                        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    })
                })
            })
            .collect();
        let mut black = Black::default();
        let mut techniques = Vec::with_capacity(c.techniques.len());
        for t in &c.techniques {
            let e = &c.effects[t.effect];
            let uniforms = buffers[t.effect].as_ref().map(|b| group(device, &e.uniform_layout, &[(0, b.as_entire_binding())]));
            let one = |p| pass_groups(device, c, p, &own, depth.as_ref(), uniforms.clone(), &mut black);
            techniques.push(t.passes.iter().map(one).collect());
        }
        let mips = c.textures.iter().zip(&own).map(|(t, texture)| {
            let texture = texture.as_ref().filter(|_| t.levels > 1 && kit.mips.contains_key(&t.format))?;
            Some(mip_groups(device, kit, texture, t.levels))
        });
        let mips = mips.collect();
        let work_view = work.create_view(&Default::default());
        let show = group(device, &kit.layout, &[
            (0, wgpu::BindingResource::TextureView(&work_view)),
            (1, wgpu::BindingResource::Sampler(&kit.smooth)),
        ]);
        View {
            work_srgb: c.srgb_picture.then(|| srgb_view(&work)),
            lens: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("reshade lens"),
                size: 16,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            depth_group: None,
            blocks: c.effects.iter().map(|e| e.uniforms.clone()).collect(),
            states: c.effects.iter().map(|e| vec![[0.0; 2]; e.sources.len()]).collect(),
            values: None,
            clock: Clock::new(),
            work,
            work_view,
            color,
            depth,
            stencil,
            show,
            techniques,
            mips,
            buffers,
            chain,
        }
    }

    pub fn chain(&self) -> &Arc<Chain> {
        &self.chain
    }

    /// Runs the chain on `picture`, which it reads and draws over.
    #[allow(clippy::too_many_arguments)]
    pub fn encode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        picture: &wgpu::Texture,
        picture_view: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        lens: Lens,
        inputs: &Inputs,
        values: &Arc<Preset>,
        runs: impl Fn(usize) -> bool,
    ) {
        let chain = self.chain.clone();
        self.clock.next_frame();
        let new_values = self.values.as_ref().is_none_or(|v| !Arc::ptr_eq(v, values));
        if new_values {
            self.values = Some(values.clone());
        }
        for (i, e) in chain.effects.iter().enumerate() {
            let Some(buffer) = &self.buffers[i] else { continue };
            if new_values {
                build::write_values(e, values, &mut self.blocks[i]);
            }
            sources::update(&e.effect, &e.sources, &mut self.states[i], &mut self.blocks[i], &mut self.clock, inputs);
            queue.write_buffer(buffer, 0, &self.blocks[i]);
        }
        if self.depth.is_some() {
            let values = [lens.near, chain.far_plane, lens.ortho_far.unwrap_or(0.0), 0.0];
            queue.write_buffer(&self.lens, 0, bytemuck::cast_slice(&values));
        }
        if self.clock.is_first_frame() {
            self.image_mips(encoder);
        }
        self.record(device, encoder, picture, picture_view, depth, runs);
    }

    /// The mip levels of loaded images, which no pass makes.
    fn image_mips(&self, encoder: &mut wgpu::CommandEncoder) {
        let Some(kit) = &self.chain.kit else { return };
        for (t, levels) in self.chain.textures.iter().zip(&self.mips).filter(|(t, _)| t.shared.is_some()) {
            let (Some(levels), Some(pipeline)) = (levels, kit.mips.get(&t.format)) else { continue };
            for (to, from) in levels {
                full_screen(encoder, "reshade mip", pipeline, from, to);
            }
        }
    }

    /// The commands of a frame, with the techniques `runs` says.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        picture: &wgpu::Texture,
        picture_view: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        runs: impl Fn(usize) -> bool,
    ) {
        let chain = self.chain.clone();
        let Some(kit) = &chain.kit else { return };
        let same_size = [picture.width(), picture.height()] == chain.size;
        if same_size {
            encoder.copy_texture_to_texture(picture.as_image_copy(), self.work.as_image_copy(), self.work.size());
        } else {
            let from = group(device, &kit.layout, &[
                (0, wgpu::BindingResource::TextureView(picture_view)),
                (1, wgpu::BindingResource::Sampler(&kit.smooth)),
            ]);
            full_screen(encoder, "reshade scale", &kit.copy, &from, &self.work_view);
        }
        if let Some(target) = &self.depth {
            let samples = depth.texture().sample_count();
            let i = usize::from(samples > 1);
            if self.depth_group.as_ref().is_none_or(|(v, _)| v != depth) {
                let g = group(device, &kit.depth_layouts[i], &[
                    (0, self.lens.as_entire_binding()),
                    (1, wgpu::BindingResource::TextureView(depth)),
                ]);
                self.depth_group = Some((depth.clone(), g));
            }
            if let Some((_, g)) = &self.depth_group {
                full_screen(encoder, "reshade depth", &kit.depth[i], g, target);
            }
        }
        // `color` is brought up to date when a pass is about to read it.
        let mut color_is_old = true;
        for (t, technique) in chain.techniques.iter().enumerate().filter(|(t, _)| runs(*t)) {
            let mut stencil_is_clear = false;
            for (pass, groups) in technique.passes.iter().zip(&self.techniques[t]) {
                if groups.reads_color && color_is_old {
                    encoder.copy_texture_to_texture(
                        self.work.as_image_copy(),
                        self.color.as_image_copy(),
                        self.color.size(),
                    );
                    color_is_old = false;
                }
                color_is_old |= self.pass(encoder, pass, groups, &mut stencil_is_clear);
                for m in &pass.mips {
                    let format = chain.textures[*m].format;
                    let (Some(levels), Some(pipeline)) = (&self.mips[*m], kit.mips.get(&format)) else { continue };
                    for (to, from) in levels {
                        full_screen(encoder, "reshade mip", pipeline, from, to);
                    }
                }
            }
        }
        full_screen(encoder, "reshade show", &kit.show, &self.show, picture_view);
    }

    /// Records a pass; true when it drew on the picture.
    fn pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        pass: &ChainPass,
        groups: &PassGroups,
        stencil_is_clear: &mut bool,
    ) -> bool {
        let bound = || groups.groups.iter().enumerate().filter_map(|(i, g)| Some((i as u32, g.as_ref()?)));
        match &pass.work {
            Work::Compute { pipeline, groups: [x, y, z] } => {
                let mut p = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some(&pass.label),
                    timestamp_writes: None,
                });
                p.set_pipeline(pipeline);
                bound().for_each(|(i, g)| p.set_bind_group(i, g, &[]));
                p.dispatch_workgroups(*x, *y, *z);
                false
            }
            Work::Draw { pipeline, targets, srgb, clear, stencil, vertices } => {
                let picture = if *srgb { self.work_srgb.as_ref().unwrap_or(&self.work_view) } else { &self.work_view };
                let views: Vec<&wgpu::TextureView> =
                    if targets.is_empty() { vec![picture] } else { groups.targets.iter().collect() };
                let load = if *clear { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) } else { wgpu::LoadOp::Load };
                let color: Vec<_> = views
                    .into_iter()
                    .map(|view| {
                        Some(wgpu::RenderPassColorAttachment {
                            view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
                        })
                    })
                    .collect();
                let stencil = stencil.and_then(|reference| Some((reference, self.stencil.as_ref()?)));
                let mut p = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some(&pass.label),
                    color_attachments: &color,
                    depth_stencil_attachment: stencil.map(|(_, view)| wgpu::RenderPassDepthStencilAttachment {
                        view,
                        depth_ops: None,
                        stencil_ops: Some(wgpu::Operations {
                            // (a technique starts with a clear one)
                            load: if std::mem::replace(stencil_is_clear, true) {
                                wgpu::LoadOp::Load
                            } else {
                                wgpu::LoadOp::Clear(0)
                            },
                            store: wgpu::StoreOp::Store,
                        }),
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                p.set_pipeline(pipeline);
                bound().for_each(|(i, g)| p.set_bind_group(i, g, &[]));
                if let Some((reference, _)) = stencil {
                    p.set_stencil_reference(reference);
                }
                p.draw(0..*vertices, 0..1);
                targets.is_empty()
            }
        }
    }
}

fn srgb_view(t: &wgpu::Texture) -> wgpu::TextureView {
    t.create_view(&wgpu::TextureViewDescriptor { format: Some(PICTURE_SRGB), ..Default::default() })
}

fn full_screen(
    encoder: &mut wgpu::CommandEncoder,
    label: &str,
    pipeline: &wgpu::RenderPipeline,
    group: &wgpu::BindGroup,
    to: &wgpu::TextureView,
) {
    let mut p = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: to,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    p.set_pipeline(pipeline);
    p.set_bind_group(0, group, &[]);
    p.draw(0..3, 0..1);
}

/// Stand-ins of one texel, zero as wgpu makes them.
#[derive(Default)]
struct Black(std::collections::HashMap<(Elem, Dim), wgpu::TextureView>);

impl Black {
    fn view(&mut self, device: &wgpu::Device, elem: Elem, dim: Dim) -> wgpu::TextureView {
        let make = || {
            let dimension = if dim == Dim::D3 { wgpu::TextureDimension::D3 } else { wgpu::TextureDimension::D2 };
            let t = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("reshade black"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension,
                format: match elem {
                    Elem::Int => wgpu::TextureFormat::Rgba32Sint,
                    Elem::Uint => wgpu::TextureFormat::Rgba32Uint,
                    Elem::Float => PICTURE,
                },
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            t.create_view(&Default::default())
        };
        self.0.entry((elem, dim)).or_insert_with(make).clone()
    }
}

fn pass_groups(
    device: &wgpu::Device,
    c: &Chain,
    p: &ChainPass,
    own: &[Option<wgpu::Texture>],
    depth: Option<&wgpu::TextureView>,
    uniforms: Option<wgpu::BindGroup>,
    black: &mut Black,
) -> PassGroups {
    let mut view = |r: &Read| {
        let Some(i) = r.texture else { return black.view(device, r.elem, r.dim) };
        match (&own[i], c.textures[i].content) {
            (_, Content::Depth) => depth.cloned().unwrap_or_else(|| black.view(device, r.elem, r.dim)),
            (Some(t), _) if r.srgb => srgb_view(t),
            (Some(t), _) => t.create_view(&Default::default()),
            (None, _) => black.view(device, r.elem, r.dim),
        }
    };
    let reads: Vec<_> = p.reads.iter().map(|r| (r.binding, view(r))).collect();
    let level = |level: u32| wgpu::TextureViewDescriptor {
        base_mip_level: level,
        mip_level_count: Some(1),
        ..Default::default()
    };
    let storages: Vec<_> =
        p.storages.iter().filter_map(|(b, t, l)| Some((*b, own[*t].as_ref()?.create_view(&level(*l))))).collect();
    let bind = |layout: &Option<wgpu::BindGroupLayout>, views: &[(u32, wgpu::TextureView)]| {
        let entries: Vec<_> = views.iter().map(|(b, v)| (*b, wgpu::BindingResource::TextureView(v))).collect();
        layout.as_ref().map(|l| group(device, l, &entries))
    };
    let targets = match &p.work {
        Work::Draw { targets, srgb, .. } => targets
            .iter()
            .filter_map(|t| {
                let mut d = level(0);
                if *srgb {
                    d.format = Some(PICTURE_SRGB);
                }
                Some(own[*t].as_ref()?.create_view(&d))
            })
            .collect(),
        Work::Compute { .. } => Vec::new(),
    };
    PassGroups {
        groups: [
            uniforms.filter(|_| p.uses_uniforms),
            bind(&p.layouts[0], &reads),
            p.samplers.clone(),
            bind(&p.layouts[1], &storages),
        ],
        targets,
        reads_color: p.reads.iter().any(|r| r.texture.is_some_and(|t| c.textures[t].content == Content::Color)),
    }
}

fn mip_groups(device: &wgpu::Device, kit: &build::Kit, t: &wgpu::Texture, levels: u32) -> Mips {
    let view = |level| {
        t.create_view(&wgpu::TextureViewDescriptor {
            base_mip_level: level,
            mip_level_count: Some(1),
            ..Default::default()
        })
    };
    let one = |level: u32| {
        let from = group(device, &kit.layout, &[
            (0, wgpu::BindingResource::TextureView(&view(level - 1))),
            (1, wgpu::BindingResource::Sampler(&kit.smooth)),
        ]);
        (view(level), from)
    };
    (1..levels).map(one).collect()
}
