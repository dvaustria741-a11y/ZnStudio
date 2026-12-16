//! Terrain water drawn like Studio's high-quality water shader (the
//! SmoothWater FS with GBufferColor / GBufferDepth; see
//! ): the scene behind the surface shows
//! through, bent by the ripples and blended toward the lit WaterColor by
//! depth; the sky reflects by the Fresnel term; the sun glints off the
//! animated normal maps (PlatformContent textures/water/normal_01..25.dds);
//! two crossing sine waves move the surface.
//!
//! The pass runs after the opaque scene, reading a copy of its colour and
//! its (multisampled) depth, so it tests depth itself and has no depth
//! attachment shared with that snapshot. A separate depth attachment orders
//! overlapping water surfaces. See-through parts are drawn after it.

use egui_wgpu::wgpu;
use wgpu::util::DeviceExt;

/// The pass's uniforms (`WaterParams` in shader.wgsl).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct WaterRaw {
    /// x wave number (rad / stud), y phase (rad), z amplitude (studs), w frame blend.
    pub wave: [f32; 4],
    /// x frame a, y frame b (array layers), z depth scale (/ stud), w depth offset.
    pub frames: [f32; 4],
    /// xy target size (pixels), z wave fade (/ stud), w the near plane.
    pub view: [f32; 4],
}

/// What a frame's water needs from the place (Terrain and time).
#[derive(Clone, Copy, Debug, Default)]
pub struct WaterLook {
    /// Seconds since the view started (animation).
    pub time: f32,
    pub wave_size: f32,
    pub wave_speed: f32,
    pub transparency: f32,
}

pub const FRAMES: u32 = 25;
const SIZE: u32 = 256;

/// Studio advances the phase by the distance travelled since the last
/// frame, so changing WaterWaveSpeed never restarts or jumps the animation.
#[derive(Default)]
pub(crate) struct WaterClock {
    last_time: f32,
    travel: f64,
}

impl WaterClock {
    pub(crate) fn advance(&mut self, look: WaterLook) -> f64 {
        if look.time < self.last_time {
            *self = Self::default();
        }
        self.travel += f64::from((look.time - self.last_time) * look.wave_speed.max(0.0));
        self.last_time = look.time;
        self.travel
    }
}

fn wave_params(size: f32, travel: f64) -> (f32, f32, f64) {
    use rustudio_core::mech;
    let wavelength = (size.max(0.0).sqrt() * mech::WATER_WAVELENGTH_SCALE).max(mech::WATER_MIN_WAVELENGTH);
    let k = std::f32::consts::TAU / wavelength;
    let phase = (travel as f32 * k) % std::f32::consts::TAU;
    // normal_25 is the endpoint of the last blend. Loop back to normal_01.
    let frame = (travel / mech::WATER_NORMAL_PERIOD).fract() * f64::from(FRAMES - 1);
    (k, phase, frame)
}

#[test]
fn wave_speed_changes_preserve_phase_and_wrap_all_normal_intervals() {
    let mut clock = WaterClock::default();
    let mut w = WaterLook { time: 1.0, wave_speed: 10.0, ..Default::default() };
    let travel = clock.advance(w);
    assert_eq!(wave_params(0.0, travel).2, 12.0);
    w.time = 3.0;
    w.wave_speed = 0.0;
    assert_eq!(clock.advance(w), travel);
    w.time = 5.0;
    w.wave_speed = 5.0;
    assert_eq!(wave_params(1.0, clock.advance(w)).2, 0.0);
    assert_eq!(wave_params(0.25, 0.0).0, 2.0 * wave_params(1.0, 0.0).0);
    w.time = 0.0;
    assert_eq!(clock.advance(w), 0.0);
}

pub struct WaterPass {
    pipeline: std::sync::OnceLock<wgpu::RenderPipeline>,
    layout: wgpu::PipelineLayout,
    hdr: wgpu::TextureFormat,
    samples: u32,
    pub bgl: wgpu::BindGroupLayout,
    pub buf: wgpu::Buffer,
    normals: wgpu::TextureView,
    sampler: wgpu::Sampler,
    layers: u32,
}

impl WaterPass {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        globals: &wgpu::BindGroupLayout,
        textures: &wgpu::BindGroupLayout,
        probe: Option<&wgpu::BindGroupLayout>,
        hdr: wgpu::TextureFormat,
        samples: u32,
    ) -> Self {
        let frag = |binding: u32, ty: wgpu::BindingType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT | wgpu::ShaderStages::VERTEX,
            ty,
            count: None,
        };
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("water"),
            entries: &[
                frag(
                    0,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
                frag(
                    1,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                ),
                frag(2, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
                frag(
                    3,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                frag(
                    4,
                    wgpu::BindingType::Texture {
                        sample_type: crate::gpu_caps::depth_sample_type(device),
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: samples > 1,
                    },
                ),
            ],
        });
        let layout = if let Some(probe_bgl) = probe {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("water probe"),
                bind_group_layouts: &[Some(globals), Some(textures), Some(&bgl), Some(probe_bgl)],
                immediate_size: 0,
            })
        } else {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("water"),
                bind_group_layouts: &[Some(globals), Some(textures), Some(&bgl)],
                immediate_size: 0,
            })
        };
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("water"),
            size: std::mem::size_of::<WaterRaw>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let (normals, layers) = load_normals(device, queue);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("water normals"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            // Mipmapped: far ripples average out instead of shimmering.
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: rustudio_core::mech::TEXTURE_ANISOTROPY,
            ..Default::default()
        });
        WaterPass {
            pipeline: std::sync::OnceLock::new(),
            layout,
            hdr,
            samples,
            bgl,
            buf,
            normals,
            sampler,
            layers,
        }
    }

    pub fn pipeline(
        &self,
        device: &wgpu::Device,
        shader: &wgpu::ShaderModule,
        buffers: &[Option<wgpu::VertexBufferLayout>],
    ) -> &wgpu::RenderPipeline {
        self.pipeline.get_or_init(|| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("water"),
                layout: Some(&self.layout),
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some("vs_water"),
                    compilation_options: Default::default(),
                    buffers,
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth32Float,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::Greater),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState {
                    count: self.samples,
                    mask: !0,
                    alpha_to_coverage_enabled: false,
                },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some("fs_water"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: self.hdr,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: crate::pipeline_cache::current(),
            })
        })
    }

    /// Reloads the 25 animated normal map frames once Studio content finishes
    /// loading in the background (e.g. `studio-extra.pack.gz` on `wasm32`).
    /// Returns `true` if real normal maps replaced the flat fallback.
    pub fn try_reload_normals(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> bool {
        if self.layers >= FRAMES {
            return false;
        }
        if rustudio_core::assets::read_local_bytes("rbxasset://textures/water/normal_01.dds", None).is_none() {
            return false;
        }
        let (normals, layers) = load_normals(device, queue);
        if layers >= FRAMES {
            self.normals = normals;
            self.layers = layers;
            return true;
        }
        false
    }

    /// The bind group for one render target (its scene copy and depth).
    pub fn bind(
        &self,
        device: &wgpu::Device,
        scene: &wgpu::TextureView,
        depth: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        use wgpu::BindingResource as B;
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("water"),
            layout: &self.bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: B::TextureView(&self.normals) },
                wgpu::BindGroupEntry { binding: 2, resource: B::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 3, resource: B::TextureView(scene) },
                wgpu::BindGroupEntry { binding: 4, resource: B::TextureView(depth) },
            ],
        })
    }

    /// This frame's uniforms.
    pub fn uniforms(&self, look: &WaterLook, size: [u32; 2], travel: f64) -> WaterRaw {
        let (k, phase, t) = wave_params(look.wave_size, travel);
        let a = t.floor() as u32 % self.layers;
        let b = (a + 1) % self.layers;
        // Depth blend toward the water colour (Studio's CB3[2], updateWater
        // Studio): cover = clamp(depth × T / (1990 T + 10) + 1 − T), T
        // the transparency: at 0.3 a 50-stud bottom shows 28 %, the sky
        // under 500 studs of water 6 %.
        let clear = look.transparency.clamp(0.0, 1.0);
        let scale = clear / (1990.0 * clear + 10.0);
        WaterRaw {
            wave: [k, phase, look.wave_size.max(0.0), t.fract() as f32],
            frames: [a as f32, b as f32, scale, 1.0 - clear],
            view: [size[0] as f32, size[1] as f32, rustudio_core::mech::WATER_WAVE_FADE, rustudio_core::mech::NEAR],
        }
    }
}

/// Preserve the authored roughness and normal channels at each distance.
/// Generate only the tail when a content pack omits smaller mip levels.
fn append_normal_frame(data: &mut Vec<u8>, mut size: u32, mut levels: impl Iterator<Item = Vec<u8>>) {
    let mut level = levels.next().expect("water frame has a base level");
    loop {
        data.extend_from_slice(&level);
        if size == 1 {
            break;
        }
        level = levels.next().unwrap_or_else(|| halve(&level, size));
        size /= 2;
    }
}

#[test]
fn water_preserves_authored_roughness_and_completes_partial_mip_chains() {
    let mut data = Vec::new();
    let base = [0, 130, 0, 126].repeat(16);
    let authored = [51, 120, 0, 121].repeat(4);
    append_normal_frame(&mut data, 4, [base.clone(), authored.clone()].into_iter());
    assert_eq!(&data[..64], base);
    assert_eq!(&data[64..80], authored);
    assert_eq!(&data[80..], &authored[..4]);
}

/// The 25 normal map frames as one mipmapped array (a flat map if missing).
fn load_normals(device: &wgpu::Device, queue: &wgpu::Queue) -> (wgpu::TextureView, u32) {
    let mips = 32 - SIZE.leading_zeros();
    let mut data = Vec::new();
    let mut layers = 0;
    for i in 1..=FRAMES {
        let id = format!("rbxasset://textures/water/normal_{i:02}.dds");
        let Some(levels) = rustudio_core::assets::read_local_bytes(&id, None)
            .and_then(|b| rustudio_core::texture::decode_dds_mips(&b).ok())
            .filter(|levels| levels.first().is_some_and(|img| img.width == SIZE && img.height == SIZE))
        else {
            break;
        };
        append_normal_frame(&mut data, SIZE, levels.into_iter().map(|img| img.pixels));
        layers += 1;
    }
    if layers != FRAMES {
        // Flat: x, y at 0.5 (.wy), smooth.
        layers = if crate::gpu_caps::single_layer_arrays_break(device) { 2 } else { 1 };
        data.clear();
        for _ in 0..layers {
            let flat = [0, 128, 128, 128].repeat((SIZE * SIZE) as usize);
            append_normal_frame(&mut data, SIZE, std::iter::once(flat));
        }
    }
    let tex = device.create_texture_with_data(
        queue,
        &wgpu::TextureDescriptor {
            label: Some("water normals"),
            size: wgpu::Extent3d {
                width: SIZE,
                height: SIZE,
                depth_or_array_layers: layers,
            },
            mip_level_count: mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        },
        wgpu::util::TextureDataOrder::LayerMajor,
        &data,
    );
    let view = tex.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..Default::default()
    });
    (view, layers)
}

/// A 2× box-filtered mip of a square RGBA8 image (linear: normal data).
fn halve(src: &[u8], s: u32) -> Vec<u8> {
    let h = s / 2;
    let mut out = vec![0u8; (h * h * 4) as usize];
    for y in 0..h {
        for x in 0..h {
            for c in 0..4 {
                let at = |xx: u32, yy: u32| src[((yy * s + xx) * 4 + c) as usize] as u32;
                let v = at(2 * x, 2 * y) + at(2 * x + 1, 2 * y) + at(2 * x, 2 * y + 1) + at(2 * x + 1, 2 * y + 1);
                out[((y * h + x) * 4 + c) as usize] = ((v + 2) / 4) as u8;
            }
        }
    }
    out
}
