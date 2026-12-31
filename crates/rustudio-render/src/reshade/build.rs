//! From effect files to pipelines, off the main thread.
//!
//! Everything wgpu may refuse is tried here inside error scopes: the
//! pipelines are made, and each technique's commands are recorded once on
//! pictures of its own. What fails is left out with its message, so the
//! frame's own commands never carry an error of an effect.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use egui_wgpu::wgpu;
use rustudio_core::mech;
use rustudio_reshade_fx as fx;
use rustudio_reshade_fx::{Annotations, Effect, FileId, Pass, Stage};

use super::sources::Source;
use super::view::View;
use super::Config;

/// The picture's format: 8 bits each, as a game's window has.
pub const PICTURE: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
pub const PICTURE_SRGB: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const STENCIL: wgpu::TextureFormat = wgpu::TextureFormat::Stencil8;

/// ReShade.fxh's own default (studs here).
const FAR_PLANE: f32 = 1000.0;

/// How the depth picture is laid out (reshade.wgsl `encode_depth`): not the
/// preset's to say, which may be made for another program.
const DEPTH_DEFINITIONS: [(&str, &str); 4] = [
    ("RESHADE_DEPTH_INPUT_IS_REVERSED", "1"),
    ("RESHADE_DEPTH_INPUT_IS_UPSIDE_DOWN", "0"),
    ("RESHADE_DEPTH_INPUT_IS_MIRRORED", "0"),
    ("RESHADE_DEPTH_INPUT_IS_LOGARITHMIC", "0"),
];

/// Whether rustudio sets a definition itself, whatever the preset says.
pub fn is_fixed_definition(name: &str) -> bool {
    DEPTH_DEFINITIONS.iter().any(|d| d.0 == name)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// The effect file, empty for all of them.
    pub file: String,
    pub technique: String,
    pub message: String,
    pub error: bool,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.file.as_str(), self.technique.as_str()) {
            ("", _) => write!(f, "{}", self.message),
            (file, "") => write!(f, "{file}: {}", self.message),
            (file, technique) => write!(f, "{file}, {technique}: {}", self.message),
        }
    }
}

/// The device and what it can do.
pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter: wgpu::Adapter,
    limits: wgpu::Limits,
    /// 32-bit floats can be filtered.
    float32: bool,
    /// 16-bit normalized formats.
    norm16: bool,
    border: bool,
    /// Bytes effects may take in textures.
    budget: u64,
}

impl Gpu {
    pub fn new(rs: &egui_wgpu::RenderState, vram: Option<u64>) -> Self {
        let has = |f| rs.device.features().contains(f);
        Gpu {
            float32: has(wgpu::Features::FLOAT32_FILTERABLE),
            norm16: has(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM),
            border: has(wgpu::Features::ADDRESS_MODE_CLAMP_TO_BORDER),
            budget: vram.map_or(u64::MAX, |v| v / mech::RESHADE_VRAM_SHARE).min(mech::RESHADE_TEXTURE_BYTES),
            device: rs.device.clone(),
            queue: rs.queue.clone(),
            adapter: rs.adapter.clone(),
            limits: rs.device.limits(),
        }
    }

    /// The format a texture gets; not the one named where the GPU lacks it.
    fn format(&self, f: fx::Format) -> wgpu::TextureFormat {
        use fx::Format as F;
        use wgpu::TextureFormat as T;
        match f {
            F::R8 => T::R8Unorm,
            F::R16 if self.norm16 => T::R16Unorm,
            F::R16 | F::R16F => T::R16Float,
            F::R32F if self.float32 => T::R32Float,
            F::R32F => T::R16Float,
            F::R32U => T::R32Uint,
            F::R32I => T::R32Sint,
            F::Rg8 => T::Rg8Unorm,
            F::Rg16 if self.norm16 => T::Rg16Unorm,
            F::Rg16 | F::Rg16F => T::Rg16Float,
            F::Rg32F if self.float32 => T::Rg32Float,
            F::Rg32F => T::Rg16Float,
            F::Rgba8 => T::Rgba8Unorm,
            F::Rgba16 if self.norm16 => T::Rgba16Unorm,
            F::Rgba16 | F::Rgba16F => T::Rgba16Float,
            F::Rgba32F if self.float32 => T::Rgba32Float,
            F::Rgba32F => T::Rgba16Float,
            F::Rgba32U => T::Rgba32Uint,
            F::Rgba32I => T::Rgba32Sint,
            F::Rgb10A2 => T::Rgb10a2Unorm,
            // (as a render target it needs a feature of its own)
            F::Rg11B10F => T::Rgba16Float,
        }
    }

    pub fn budget(&self) -> u64 {
        self.budget
    }

    pub fn depth_format(&self) -> wgpu::TextureFormat {
        self.format(fx::Format::R32F)
    }
}

/// Pipelines and textures every chain uses.
pub struct Kit {
    pub layout: wgpu::BindGroupLayout,
    pub smooth: wgpu::Sampler,
    pub copy: wgpu::RenderPipeline,
    pub show: wgpu::RenderPipeline,
    /// By whether the scene's depth is multisampled.
    pub depth: [wgpu::RenderPipeline; 2],
    pub depth_layouts: [wgpu::BindGroupLayout; 2],
    /// Makes a mip level from the one above, by format.
    pub mips: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    module: wgpu::ShaderModule,
}

impl Kit {
    fn new(gpu: &Gpu) -> Kit {
        let device = &gpu.device;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("reshade"),
            source: wgpu::ShaderSource::Wgsl(include_str!("reshade.wgsl").into()),
        });
        let layout = layout(device, &[
            (0, wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            }),
            (1, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
        ], wgpu::ShaderStages::FRAGMENT);
        let depth_layouts = [false, true].map(|multisampled| {
            self::layout(device, &[
                (0, UNIFORM),
                (1, wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled,
                }),
            ], wgpu::ShaderStages::FRAGMENT)
        });
        let full = |entry, layout, format| full_screen(device, &module, entry, layout, format);
        Kit {
            smooth: device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            copy: full("fs_copy", &layout, PICTURE),
            show: full("fs_show", &layout, PICTURE),
            depth: [
                full("fs_depth_1x", &depth_layouts[0], gpu.depth_format()),
                full("fs_depth_ms", &depth_layouts[1], gpu.depth_format()),
            ],
            mips: HashMap::new(),
            layout,
            depth_layouts,
            module,
        }
    }
}

const UNIFORM: wgpu::BindingType =
    wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None };

fn layout(device: &wgpu::Device, entries: &[(u32, wgpu::BindingType)], visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayout {
    let entries: Vec<_> = entries
        .iter()
        .map(|(binding, ty)| wgpu::BindGroupLayoutEntry { binding: *binding, visibility, ty: *ty, count: None })
        .collect();
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("reshade"), entries: &entries })
}

fn full_screen(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    entry: &str,
    layout: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(entry),
        bind_group_layouts: &[Some(layout)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(entry),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs_full"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(entry),
            targets: &[Some(format.into())],
            compilation_options: Default::default(),
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    })
}

/// Where a texture an effect names comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Content {
    /// The picture so far (`COLOR`).
    Color,
    Depth,
    /// Drawn or computed by effects: each view has its own.
    Own,
    /// The same in every view: an image file, or nothing at all.
    Shared,
}

pub struct ChainTexture {
    pub name: String,
    pub content: Content,
    pub size: wgpu::Extent3d,
    pub format: wgpu::TextureFormat,
    pub dimension: wgpu::TextureDimension,
    pub levels: u32,
    pub usage: wgpu::TextureUsages,
    pub srgb: bool,
    pub shared: Option<wgpu::Texture>,
}

/// A texture as a shader reads it.
#[derive(Clone, Debug)]
pub struct Read {
    pub binding: u32,
    /// None: black, for what the pass itself writes or nobody provides.
    pub texture: Option<usize>,
    pub srgb: bool,
    pub elem: fx::Elem,
    pub dim: fx::Dim,
}

pub enum Work {
    Draw {
        pipeline: wgpu::RenderPipeline,
        /// Empty: the picture itself.
        targets: Vec<usize>,
        srgb: bool,
        clear: bool,
        /// The reference value, for passes with a stencil test.
        stencil: Option<u32>,
        vertices: u32,
    },
    Compute {
        pipeline: wgpu::ComputePipeline,
        groups: [u32; 3],
    },
}

pub struct ChainPass {
    pub label: String,
    pub work: Work,
    pub reads: Vec<Read>,
    /// (binding, texture, mip level)
    pub storages: Vec<(u32, usize, u32)>,
    pub uses_uniforms: bool,
    /// Texture and storage groups' layouts, where the pass has any.
    pub layouts: [Option<wgpu::BindGroupLayout>; 2],
    pub samplers: Option<wgpu::BindGroup>,
    /// Textures whose mip levels follow what the pass wrote.
    pub mips: Vec<usize>,
}

pub struct ChainEffect {
    pub file: String,
    pub effect: Effect,
    pub sources: Vec<Source>,
    /// The uniform block as the effect starts out.
    pub uniforms: Vec<u8>,
    pub uniform_layout: wgpu::BindGroupLayout,
}

pub struct ChainTechnique {
    pub name: String,
    pub effect: usize,
    /// Milliseconds until it switches itself off.
    pub timeout: Option<u64>,
    pub passes: Vec<ChainPass>,
}

/// The techniques of a preset, ready to run on a picture of one size.
pub struct Chain {
    pub generation: u64,
    pub size: [u32; 2],
    pub kit: Option<Arc<Kit>>,
    pub textures: Vec<ChainTexture>,
    pub effects: Vec<ChainEffect>,
    pub techniques: Vec<ChainTechnique>,
    pub far_plane: f32,
    pub uses_depth: bool,
    pub depth_format: wgpu::TextureFormat,
    /// The picture is read or written with sRGB conversion somewhere.
    pub srgb_picture: bool,
    /// GPU memory of a view with these effects.
    pub bytes: u64,
    /// It looks different in the next frame though nothing moves.
    pub animated: bool,
    pub problems: Vec<Problem>,
}

impl Chain {
    pub fn failed(size: [u32; 2], generation: u64, message: &str) -> Chain {
        let mut c = Chain::empty(size, generation, wgpu::TextureFormat::R32Float);
        c.problems.push(Problem {
            file: String::new(),
            technique: String::new(),
            message: message.to_owned(),
            error: true,
        });
        c
    }

    fn empty(size: [u32; 2], generation: u64, depth_format: wgpu::TextureFormat) -> Chain {
        Chain {
            generation,
            size,
            kit: None,
            textures: Vec::new(),
            effects: Vec::new(),
            techniques: Vec::new(),
            far_plane: FAR_PLANE,
            uses_depth: false,
            depth_format,
            srgb_picture: false,
            bytes: 0,
            animated: false,
            problems: Vec::new(),
        }
    }

    pub fn runs(&self) -> bool {
        !self.techniques.is_empty()
    }

    fn problem(&mut self, file: &str, technique: &str, error: bool, message: impl Into<String>) {
        let (file, technique) = (file.to_owned(), technique.to_owned());
        self.problems.push(Problem { file, technique, message: message.into(), error });
    }
}

const SLOPES_IN_LOOP: &str = "DirectX can't compile this: a loop whose length differs between pixels uses ddx, ddy, \
    fwidth or a texture with several mip levels.";

/// Runs `f` and gives the error wgpu had with it, if any.
fn scoped<T>(device: &wgpu::Device, f: impl FnOnce() -> T) -> Result<T, String> {
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let result = f();
    let errors = [validation, memory, internal].map(crate::gpu_caps::pop_error_scope);
    match errors.into_iter().flatten().next() {
        None => Ok(result),
        Some(wgpu::Error::OutOfMemory { .. }) => Err("the GPU is out of memory".into()),
        Some(e) => {
            // (the innermost cause says what is wrong)
            let text = e.to_string().replace('\0', "");
            let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            let text: String = lines.iter().skip(1).copied().collect::<Vec<_>>().join(" ").chars().take(600).collect();
            // (DirectX's compiler: "gradient instruction used in a loop")
            Err(if text.contains("X3570") { format!("{SLOPES_IN_LOOP} {text}") } else { text })
        }
    }
}

/// How a config's effect is compiled for a picture of `size`.
pub fn options(library: &fx::Library, preset: &fx::Preset, id: FileId, size: [u32; 2]) -> fx::Options {
    let mut options = fx::Options::new(size[0], size[1]);
    let own = |(n, v): &(&str, &str)| (n.to_string(), v.to_string());
    options.definitions = DEPTH_DEFINITIONS.iter().map(own).collect();
    options.definitions.extend(preset.definitions(library.file_name(id)));
    options.definitions.extend(preset.definitions(""));
    options
}

/// Whether a preset turns a technique on. One that asks to be on by itself
/// (`enabled`) is until the preset knows it.
pub fn is_on(preset: &fx::Preset, t: &fx::Technique, file: &str) -> bool {
    preset.is_enabled(&t.name, file) || (t.annotations.flag("enabled") && !preset.knows(&t.name, file))
}

/// The uniform block with the values a preset has.
pub fn write_values(e: &ChainEffect, preset: &fx::Preset, block: &mut Vec<u8>) {
    block.clone_from(&e.uniforms);
    for u in e.effect.uniforms.iter().filter(|u| u.source().is_empty()) {
        if let Some(saved) = preset.uniform(&e.file, &u.name, &u.ty) {
            let or_first = |(i, v): (usize, &Option<u32>)| v.unwrap_or(u.initial.v[i.min(15)]);
            let bits: Vec<u32> = saved.iter().enumerate().map(or_first).collect();
            u.write(block, 0, &bits);
        }
    }
}

/// Builds the chain of a config's techniques for a picture of `size`.
pub fn chain(
    gpu: &Gpu,
    kit: &mut Option<Arc<Kit>>,
    config: &Config,
    size: [u32; 2],
    generation: u64,
    cancelled: &Arc<AtomicBool>,
) -> Chain {
    let mut c = Chain::empty(size, generation, gpu.depth_format());
    let info = gpu.adapter.get_info();
    let mut on: Vec<(Option<usize>, usize, String)> = Vec::new();
    let mut failed = HashSet::new();
    let mut images = Vec::new();
    for id in config.files() {
        let file = config.library.file_name(id).to_owned();
        let mut options = options(&config.library, &config.preset, id, size);
        (options.vendor, options.device) = (info.vendor, info.device);
        options.cancelled = cancelled.clone();
        let compiled = fx::compile(&config.library, id, &options);
        if cancelled.load(Ordering::Relaxed) {
            return c;
        }
        for d in &compiled.diagnostics {
            // (warnings about style are for the effect's author)
            if d.severity == fx::Severity::Error {
                c.problem(&file, "", true, d.to_string());
            }
        }
        let Some(effect) = compiled.effect else {
            failed.insert(file);
            continue;
        };
        if effect.reads_depth() && !c.uses_depth {
            c.uses_depth = true;
            let far = compiled.definitions.iter().find(|d| d.0 == "RESHADE_DEPTH_LINEARIZATION_FAR_PLANE");
            let far = far.and_then(|d| d.1.trim().trim_end_matches(['f', 'F']).parse::<f32>().ok());
            c.far_plane = far.filter(|f| *f > 1.0 && f.is_finite()).unwrap_or(FAR_PLANE);
        }
        let (sources, unknown) = Source::of(&effect);
        for name in unknown {
            c.problem(&file, "", false, format!("the uniform source '{name}' is not supported: it stays zero"));
        }
        let index = c.effects.len();
        for t in &effect.techniques {
            if is_on(&config.preset, t, &file) {
                on.push((config.preset.order(&t.name, &file), index, t.name.clone()));
            }
        }
        add_textures(gpu, &mut c, id, &file, &effect, &mut images);
        let uniforms = effect.uniform_block();
        let uniform_layout =
            layout(&gpu.device, &[(0, UNIFORM)], wgpu::ShaderStages::VERTEX_FRAGMENT | wgpu::ShaderStages::COMPUTE);
        c.effects.push(ChainEffect { file, effect, sources, uniforms, uniform_layout });
    }
    // Ones the preset turns on that nothing defines.
    for t in config.preset.get("", "Techniques").unwrap_or_default().iter().filter(|t| !t.is_empty()) {
        let (name, file) = t.split_once('@').unwrap_or((t, ""));
        if !failed.contains(file) && !on.iter().any(|o| o.2 == name) {
            c.problem(file, name, false, "this technique was not found");
        }
    }
    on.sort_by_key(|t| (t.0.is_none(), t.0));

    let kit = match kit {
        Some(k) => k.clone(),
        None => match scoped(&gpu.device, || Kit::new(gpu)) {
            Ok(k) => kit.insert(Arc::new(k)).clone(),
            Err(e) => {
                c.problem("", "", true, e);
                return c;
            }
        },
    };
    if !check_memory(gpu, &mut c) {
        return c;
    }
    for i in images {
        if cancelled.load(Ordering::Relaxed) {
            return c;
        }
        // (another effect may draw into a texture of that name)
        if c.textures[i.texture].content != Content::Shared {
            continue;
        }
        let made = load_image(config, &i).and_then(|pixels| scoped(&gpu.device, || upload(gpu, &c.textures[i.texture], &pixels)));
        match made {
            Ok(t) => c.textures[i.texture].shared = Some(t),
            Err(e) => c.problem(&i.file, "", false, format!("the image '{}' is missing: {e}", i.source)),
        }
    }
    let mut modules: HashMap<(usize, Stage), Result<wgpu::ShaderModule, String>> = HashMap::new();
    for (_, effect, name) in on {
        if cancelled.load(Ordering::Relaxed) {
            return c;
        }
        let file = c.effects[effect].file.clone();
        match scoped(&gpu.device, || technique(gpu, &mut c, effect, &name, &mut modules)).and_then(|t| t) {
            Ok(t) => c.techniques.push(t),
            Err(e) => c.problem(&file, &name, true, e),
        }
    }
    let reads = c.techniques.iter().flat_map(|t| &t.passes).flat_map(|p| &p.reads);
    c.uses_depth = reads.filter_map(|r| r.texture).any(|t| c.textures[t].content == Content::Depth);
    c.kit = Some(with_mips(gpu, kit, &c));
    try_out(gpu, &mut c);
    c.animated = is_animated(&c);
    c
}

/// An image to load once every effect has said how its texture is used and
/// all of them fit.
struct Image {
    texture: usize,
    id: FileId,
    file: String,
    source: String,
    size: [u32; 2],
    format: fx::Format,
}

/// Adds the textures an effect declares; ones of the same name are shared.
fn add_textures(gpu: &Gpu, c: &mut Chain, id: FileId, file: &str, effect: &Effect, images: &mut Vec<Image>) {
    use wgpu::TextureUsages as U;
    let srgb: HashSet<&str> = effect.samplers.iter().filter(|s| s.srgb).map(|s| s.texture.as_str()).collect();
    for t in &effect.textures {
        let wants_srgb = srgb.contains(t.unique_name.as_str());
        let content = match t.semantic.as_str() {
            "COLOR" => Content::Color,
            "DEPTH" => Content::Depth,
            "" if t.render_target || t.storage_access => Content::Own,
            _ => Content::Shared,
        };
        if content == Content::Color && wants_srgb {
            c.srgb_picture = true;
        }
        let mut usage = U::TEXTURE_BINDING | U::COPY_DST;
        if t.render_target || t.levels > 1 {
            usage |= U::RENDER_ATTACHMENT;
        }
        if t.storage_access {
            usage |= U::STORAGE_BINDING;
        }
        if let Some(old) = c.textures.iter_mut().find(|o| o.name == t.unique_name) {
            old.usage |= usage;
            old.srgb |= wants_srgb;
            if content == Content::Own {
                old.content = Content::Own;
                old.shared = None;
            }
            continue;
        }
        let is_3d = t.dim == Some(fx::Dim::D3);
        let texture = ChainTexture {
            name: t.unique_name.clone(),
            content,
            size: wgpu::Extent3d { width: t.width, height: t.height, depth_or_array_layers: t.depth },
            format: gpu.format(t.format),
            dimension: if is_3d { wgpu::TextureDimension::D3 } else { wgpu::TextureDimension::D2 },
            levels: t.levels,
            usage,
            srgb: wants_srgb,
            shared: None,
        };
        let source = t.annotations.text("source");
        if !t.semantic.is_empty() {
            if content == Content::Shared {
                c.problem(file, "", false, format!("nothing provides the texture {}: it is black", t.semantic));
            }
        } else if !source.is_empty() {
            images.push(Image {
                texture: c.textures.len(),
                id,
                file: file.to_owned(),
                source: source.to_owned(),
                size: [t.width, t.height],
                format: t.format,
            });
        }
        c.textures.push(texture);
    }
}

/// An image file in the size and format a texture is declared with.
fn load_image(config: &Config, i: &Image) -> Result<Vec<u8>, String> {
    let file = config.library.resolve(i.id, &i.source).ok_or("it is not in the effect folders")?;
    let image = rustudio_core::texture::decode(&config.library.read(file)?)?;
    let pixels = image::RgbaImage::from_raw(image.width, image.height, image.pixels).ok_or("it is damaged")?;
    let [width, height] = i.size;
    let pixels = if (pixels.width(), pixels.height()) == (width, height) {
        pixels
    } else {
        image::imageops::resize(&pixels, width, height, image::imageops::FilterType::Triangle)
    };
    let channels = |n: usize| pixels.pixels().flat_map(|p| p.0.into_iter().take(n)).collect::<Vec<u8>>();
    // (8-bit images are read as linear light into float textures, as
    // ReShade's loader does)
    let floats = |n: usize| {
        let one = |v: u8| (f32::from(v) / 255.0).powf(2.2).to_ne_bytes();
        let color = |(i, v): (usize, u8)| if i == 3 { (f32::from(v) / 255.0).to_ne_bytes() } else { one(v) };
        pixels.pixels().flat_map(|p| p.0.into_iter().enumerate().take(n).flat_map(color)).collect::<Vec<u8>>()
    };
    Ok(match i.format {
        fx::Format::R8 => channels(1),
        fx::Format::Rg8 => channels(2),
        fx::Format::Rgba8 => pixels.into_raw(),
        fx::Format::R32F => floats(1),
        fx::Format::Rg32F => floats(2),
        fx::Format::Rgba32F => floats(4),
        _ => return Err("images can't be loaded into a texture of this format".into()),
    })
}

fn upload(gpu: &Gpu, t: &ChainTexture, pixels: &[u8]) -> wgpu::Texture {
    let texture = gpu.device.create_texture(&descriptor(t));
    let row = pixels.len() as u32 / t.size.height;
    if t.format.block_copy_size(None) == Some(row / t.size.width) {
        gpu.queue.write_texture(
            texture.as_image_copy(),
            pixels,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None },
            wgpu::Extent3d { depth_or_array_layers: 1, ..t.size },
        );
    }
    texture
}

pub fn descriptor(t: &ChainTexture) -> wgpu::TextureDescriptor<'_> {
    const SRGB: &[wgpu::TextureFormat] = &[PICTURE_SRGB];
    wgpu::TextureDescriptor {
        label: Some(&t.name),
        size: t.size,
        mip_level_count: t.levels,
        sample_count: 1,
        dimension: t.dimension,
        format: t.format,
        usage: t.usage,
        view_formats: if t.srgb && t.format == PICTURE { SRGB } else { &[] },
    }
}

/// Checks the declared textures against the device and the budget. False:
/// there is no room for these effects.
fn check_memory(gpu: &Gpu, c: &mut Chain) -> bool {
    let mut total = 0u64;
    let mut too_large = None;
    for t in &c.textures {
        let s = t.size;
        let is_3d = t.dimension == wgpu::TextureDimension::D3;
        let most = if is_3d { gpu.limits.max_texture_dimension_3d } else { gpu.limits.max_texture_dimension_2d };
        if s.width.max(s.height).max(s.depth_or_array_layers) > most {
            too_large = Some(format!("the texture '{}' is {}x{}, the GPU takes up to {most}", t.name, s.width, s.height));
        }
        let texels = u64::from(s.width) * u64::from(s.height) * u64::from(s.depth_or_array_layers);
        let bytes = texels.saturating_mul(t.format.block_copy_size(None).unwrap_or(4).into());
        total = total.saturating_add(if t.levels > 1 { bytes.saturating_add(bytes / 3) } else { bytes });
    }
    // (the picture itself twice, depth and stencil)
    total = total.saturating_add(u64::from(c.size[0]) * u64::from(c.size[1]) * 13);
    c.bytes = total;
    let message = too_large.or_else(|| {
        let mib = |b: u64| b >> 20;
        (total > gpu.budget).then(|| {
            format!("the effects need {} MiB of GPU memory, {} MiB is the most they may take", mib(total), mib(gpu.budget))
        })
    });
    match message {
        Some(m) => {
            c.problem("", "", true, m);
            false
        }
        None => true,
    }
}

/// Makes the pipelines of a technique.
fn technique(
    gpu: &Gpu,
    c: &mut Chain,
    effect: usize,
    name: &str,
    modules: &mut HashMap<(usize, Stage), Result<wgpu::ShaderModule, String>>,
) -> Result<ChainTechnique, String> {
    let index = c.effects[effect].effect.techniques.iter().position(|t| t.name == name).ok_or("it is not there")?;
    let of = &c.effects[effect].effect.techniques[index];
    let timeout = of.annotations.int("timeout").filter(|ms| *ms > 0).map(|ms| ms as u64);
    let list = of.passes.clone();
    if list.len() > mech::RESHADE_MAX_PASSES {
        return Err(format!("it has {} passes, {} is the most", list.len(), mech::RESHADE_MAX_PASSES));
    }
    let mut passes = Vec::new();
    for (i, p) in list.iter().enumerate() {
        let label = format!("{name} pass {}{}", i + 1, if p.name.is_empty() { String::new() } else { format!(" ({})", p.name) });
        if p.compute.is_empty() && p.pixel.is_empty() {
            let file = c.effects[effect].file.clone();
            c.problem(&file, name, false, format!("{label} has no pixel shader: it is skipped"));
            continue;
        }
        // (naga recurses as deep as the shader is nested: enough stack here)
        let mut module = |stage: Stage| -> Result<wgpu::ShaderModule, String> {
            let e = &c.effects[effect].effect;
            let entry = modules.entry((effect, stage)).or_insert_with(|| {
                let wgsl = match stage {
                    Stage::Vertex => &e.vertex_wgsl,
                    Stage::Pixel => &e.pixel_wgsl,
                    Stage::Compute => &e.compute_wgsl,
                };
                let source = wgpu::ShaderSource::Wgsl(wgsl.as_str().into());
                scoped(&gpu.device, || {
                    gpu.device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(name), source })
                })
            });
            entry.clone().map_err(|e| format!("the generated shader was refused: {e}"))
        };
        let shaders = if p.compute.is_empty() {
            vec![module(Stage::Vertex)?, module(Stage::Pixel)?]
        } else {
            vec![module(Stage::Compute)?]
        };
        passes.push(pass(gpu, c, effect, p, label, &shaders)?);
    }
    Ok(ChainTechnique { name: name.to_owned(), effect, timeout, passes })
}

fn pass(
    gpu: &Gpu,
    c: &mut Chain,
    effect: usize,
    p: &Pass,
    label: String,
    shaders: &[wgpu::ShaderModule],
) -> Result<ChainPass, String> {
    let find = |name: &str| c.textures.iter().position(|t| t.name == name);
    let ce = &c.effects[effect];
    let e = &ce.effect;
    let is_compute = !p.compute.is_empty();
    let visibility =
        if is_compute { wgpu::ShaderStages::COMPUTE } else { wgpu::ShaderStages::VERTEX_FRAGMENT };
    let points: Vec<_> = [&p.vertex, &p.pixel, &p.compute].into_iter().filter_map(|n| e.entry_point(n)).collect();
    let used = |list: fn(&fx::EntryPoint) -> &Vec<usize>| {
        let mut all: Vec<usize> = points.iter().flat_map(|p| list(p).iter().copied()).collect();
        all.sort_unstable();
        all.dedup();
        all
    };
    // What the pass writes, it can't read as well.
    let mut written: Vec<usize> = Vec::new();
    let mut targets = Vec::new();
    for name in p.targets.iter().take_while(|n| !n.is_empty()) {
        targets.push(find(name).ok_or("a render target is missing")?);
    }
    written.extend(&targets);
    let mut storages = Vec::new();
    let mut storage_entries = Vec::new();
    for i in used(|p| &p.storages) {
        let s = &e.storages[i];
        let texture = find(&s.texture).ok_or("a storage texture is missing")?;
        let format = check_storage(gpu, &c.textures[texture], s)?;
        written.push(texture);
        storages.push((i as u32, texture, s.level));
        storage_entries.push((i as u32, wgpu::BindingType::StorageTexture {
            access: if s.reads { wgpu::StorageTextureAccess::ReadWrite } else { wgpu::StorageTextureAccess::WriteOnly },
            format,
            view_dimension: dimension(s.dim),
        }));
    }
    let mut reads = Vec::new();
    let mut read_entries = Vec::new();
    let mut skipped = Vec::new();
    for i in used(|p| &p.views) {
        let v = &e.views[i];
        let mut texture = find(&v.texture);
        if texture.is_some_and(|t| written.contains(&t)) {
            skipped.push(v.texture.clone());
            texture = None;
        }
        // (nothing was loaded or provided)
        texture = texture.filter(|t| c.textures[*t].content != Content::Shared || c.textures[*t].shared.is_some());
        reads.push(Read { binding: i as u32, texture, srgb: v.srgb, elem: v.elem, dim: v.dim });
        let sample_type = match v.elem {
            fx::Elem::Int => wgpu::TextureSampleType::Sint,
            fx::Elem::Uint => wgpu::TextureSampleType::Uint,
            fx::Elem::Float => wgpu::TextureSampleType::Float { filterable: true },
        };
        read_entries.push((i as u32, wgpu::BindingType::Texture {
            sample_type,
            view_dimension: dimension(v.dim),
            multisampled: false,
        }));
    }
    let states = used(|p| &p.states);
    let group = |entries: &[(u32, wgpu::BindingType)]| (!entries.is_empty()).then(|| layout(&gpu.device, entries, visibility));
    let sampler_entries: Vec<_> =
        states.iter().map(|s| (*s as u32, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering))).collect();
    let sampler_layout = group(&sampler_entries);
    let samplers = sampler_layout.as_ref().map(|layout| {
        let list: Vec<_> = states.iter().map(|s| (*s as u32, sampler(gpu, &e.states[*s]))).collect();
        let entries: Vec<_> = list
            .iter()
            .map(|(binding, s)| wgpu::BindGroupEntry { binding: *binding, resource: wgpu::BindingResource::Sampler(s) })
            .collect();
        gpu.device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some(&label), layout, entries: &entries })
    });
    let layouts = [group(&read_entries), group(&storage_entries)];
    let uses_uniforms = e.uniform_size > 0;
    let pipeline_layout = gpu.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(&label),
        bind_group_layouts: &[
            uses_uniforms.then_some(&ce.uniform_layout),
            layouts[0].as_ref(),
            sampler_layout.as_ref(),
            layouts[1].as_ref(),
        ],
        immediate_size: 0,
    });
    let compilation_options = wgpu::PipelineCompilationOptions::default();
    let work = if is_compute {
        let groups = p.size.map(|n| n.max(1));
        let total = groups.iter().map(|n| u64::from(*n)).product::<u64>();
        if total > mech::RESHADE_MAX_GROUPS {
            return Err(format!("{label} runs {total} groups, {} is the most", mech::RESHADE_MAX_GROUPS));
        }
        let pipeline = gpu.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(&label),
            layout: Some(&pipeline_layout),
            module: &shaders[0],
            entry_point: Some(&p.compute),
            compilation_options,
            cache: None,
        });
        Work::Compute { pipeline, groups }
    } else {
        if p.vertices > mech::RESHADE_MAX_VERTICES {
            return Err(format!("{label} draws {} vertices, {} is the most", p.vertices, mech::RESHADE_MAX_VERTICES));
        }
        let outputs = e.entry_point(&p.pixel).map_or(0, |p| p.outputs);
        let formats: Vec<_> = if targets.is_empty() {
            vec![if p.srgb_write { PICTURE_SRGB } else { PICTURE }]
        } else {
            let of = |t: &usize| if p.srgb_write { PICTURE_SRGB } else { c.textures[*t].format };
            targets.iter().map(of).collect()
        };
        let color: Vec<_> = formats
            .iter()
            .enumerate()
            .map(|(i, format)| {
                let b = &p.blend[i];
                let mut write_mask = wgpu::ColorWrites::from_bits_truncate(b.write_mask.into());
                // (what the shader doesn't write stays as it is)
                if outputs & (1 << i) == 0 {
                    write_mask = wgpu::ColorWrites::empty();
                }
                let blend = b.enabled.then(|| wgpu::BlendState { color: blend(b.color), alpha: blend(b.alpha) });
                Some(wgpu::ColorTargetState { format: *format, blend, write_mask })
            })
            .collect();
        let full_size = p.size[0] == 0 || [p.size[0], p.size[1]] == c.size;
        let stencil = p.stencil.filter(|_| full_size);
        let pipeline = gpu.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(&label),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shaders[0],
                entry_point: Some(&p.vertex),
                buffers: &[],
                compilation_options: compilation_options.clone(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shaders[1],
                entry_point: Some(&p.pixel),
                targets: &color,
                compilation_options,
            }),
            primitive: wgpu::PrimitiveState {
                topology: match p.topology {
                    fx::Topology::PointList => wgpu::PrimitiveTopology::PointList,
                    fx::Topology::LineList => wgpu::PrimitiveTopology::LineList,
                    fx::Topology::LineStrip => wgpu::PrimitiveTopology::LineStrip,
                    fx::Topology::TriangleList => wgpu::PrimitiveTopology::TriangleList,
                    fx::Topology::TriangleStrip => wgpu::PrimitiveTopology::TriangleStrip,
                },
                ..Default::default()
            },
            depth_stencil: stencil.map(|s| {
                let face = wgpu::StencilFaceState {
                    compare: compare(s.compare),
                    fail_op: stencil_op(s.fail),
                    depth_fail_op: stencil_op(s.depth_fail),
                    pass_op: stencil_op(s.pass),
                };
                wgpu::DepthStencilState::stencil(STENCIL, wgpu::StencilState {
                    front: face,
                    back: face,
                    read_mask: s.read_mask.into(),
                    write_mask: s.write_mask.into(),
                })
            }),
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        Work::Draw {
            pipeline,
            targets: targets.clone(),
            srgb: p.srgb_write,
            clear: p.clear,
            stencil: stencil.map(|s| s.reference.into()),
            vertices: p.vertices,
        }
    };
    let filtered = |t: &&usize| {
        let t = &c.textures[**t];
        t.levels > 1 && t.dimension == wgpu::TextureDimension::D2 && t.format.is_filterable_float()
    };
    let first_level = |t: &&usize| !storages.iter().any(|s| s.1 == **t && s.2 != 0);
    let mips = written.iter().filter(|_| p.generate_mipmaps).filter(filtered).filter(first_level).copied().collect();
    let srgb = p.srgb_write && targets.is_empty();
    let result = ChainPass { label, work, reads, storages, uses_uniforms, layouts, samplers, mips };
    c.srgb_picture |= srgb;
    if p.srgb_write {
        for t in &targets {
            c.textures[*t].srgb = true;
        }
    }
    let file = c.effects[effect].file.clone();
    for t in skipped {
        let label = result.label.clone();
        c.problem(&file, "", false, format!("{label} reads '{t}', which it writes: it reads black"));
    }
    Ok(result)
}

trait Filterable {
    fn is_filterable_float(&self) -> bool;
}

impl Filterable for wgpu::TextureFormat {
    fn is_filterable_float(&self) -> bool {
        use wgpu::TextureFormat as T;
        !matches!(self, T::R32Uint | T::R32Sint | T::Rgba32Uint | T::Rgba32Sint)
    }
}

fn check_storage(gpu: &Gpu, t: &ChainTexture, s: &fx::Storage) -> Result<wgpu::TextureFormat, String> {
    use wgpu::TextureFormat as T;
    let wanted = match s.format {
        fx::Format::R16 => T::R16Unorm,
        fx::Format::Rg16 => T::Rg16Unorm,
        fx::Format::Rgba16 => T::Rgba16Unorm,
        fx::Format::R32F => T::R32Float,
        fx::Format::Rg32F => T::Rg32Float,
        fx::Format::Rgba32F => T::Rgba32Float,
        fx::Format::Rg11B10F => T::Rg11b10Ufloat,
        _ => t.format,
    };
    let can = gpu.adapter.get_texture_format_features(wanted);
    let need = if s.reads {
        wgpu::TextureFormatFeatureFlags::STORAGE_READ_WRITE
    } else {
        wgpu::TextureFormatFeatureFlags::STORAGE_WRITE_ONLY
    };
    if wanted != t.format || !can.allowed_usages.contains(wgpu::TextureUsages::STORAGE_BINDING) || !can.flags.contains(need) {
        return Err(format!("this GPU can't write '{}' in a compute shader ({wanted:?})", s.name));
    }
    Ok(wanted)
}

pub fn dimension(d: fx::Dim) -> wgpu::TextureViewDimension {
    if d == fx::Dim::D3 { wgpu::TextureViewDimension::D3 } else { wgpu::TextureViewDimension::D2 }
}

fn sampler(gpu: &Gpu, s: &fx::SamplerState) -> wgpu::Sampler {
    let filter = |linear| if linear { wgpu::FilterMode::Linear } else { wgpu::FilterMode::Nearest };
    let address = |a| match a {
        fx::Address::Wrap => wgpu::AddressMode::Repeat,
        fx::Address::Mirror => wgpu::AddressMode::MirrorRepeat,
        fx::Address::Clamp => wgpu::AddressMode::ClampToEdge,
        fx::Address::Border if gpu.border => wgpu::AddressMode::ClampToBorder,
        fx::Address::Border => wgpu::AddressMode::ClampToEdge,
    };
    let all_linear = s.min_linear && s.mag_linear && s.mip_linear;
    let min_lod = s.min_lod.max(0.0);
    let border = s.address.contains(&fx::Address::Border) && gpu.border;
    gpu.device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("reshade"),
        address_mode_u: address(s.address[0]),
        address_mode_v: address(s.address[1]),
        address_mode_w: address(s.address[2]),
        mag_filter: filter(s.mag_linear),
        min_filter: filter(s.min_linear),
        mipmap_filter: if s.mip_linear { wgpu::MipmapFilterMode::Linear } else { wgpu::MipmapFilterMode::Nearest },
        lod_min_clamp: min_lod,
        lod_max_clamp: s.max_lod.max(min_lod),
        anisotropy_clamp: if s.anisotropic && all_linear { 16 } else { 1 },
        border_color: border.then_some(wgpu::SamplerBorderColor::TransparentBlack),
        ..Default::default()
    })
}

fn blend((src, op, dst): (fx::BlendFactor, fx::BlendOp, fx::BlendFactor)) -> wgpu::BlendComponent {
    let factor = |f| match f {
        fx::BlendFactor::Zero => wgpu::BlendFactor::Zero,
        fx::BlendFactor::One => wgpu::BlendFactor::One,
        fx::BlendFactor::SrcColor => wgpu::BlendFactor::Src,
        fx::BlendFactor::InvSrcColor => wgpu::BlendFactor::OneMinusSrc,
        fx::BlendFactor::DstColor => wgpu::BlendFactor::Dst,
        fx::BlendFactor::InvDstColor => wgpu::BlendFactor::OneMinusDst,
        fx::BlendFactor::SrcAlpha => wgpu::BlendFactor::SrcAlpha,
        fx::BlendFactor::InvSrcAlpha => wgpu::BlendFactor::OneMinusSrcAlpha,
        fx::BlendFactor::DstAlpha => wgpu::BlendFactor::DstAlpha,
        fx::BlendFactor::InvDstAlpha => wgpu::BlendFactor::OneMinusDstAlpha,
    };
    let operation = match op {
        fx::BlendOp::Add => wgpu::BlendOperation::Add,
        fx::BlendOp::Subtract => wgpu::BlendOperation::Subtract,
        fx::BlendOp::ReverseSubtract => wgpu::BlendOperation::ReverseSubtract,
        fx::BlendOp::Min => wgpu::BlendOperation::Min,
        fx::BlendOp::Max => wgpu::BlendOperation::Max,
    };
    // (the smaller or larger of the two, whatever the factors: wgpu insists
    // on ones)
    if matches!(op, fx::BlendOp::Min | fx::BlendOp::Max) {
        let one = wgpu::BlendFactor::One;
        return wgpu::BlendComponent { src_factor: one, dst_factor: one, operation };
    }
    wgpu::BlendComponent { src_factor: factor(src), dst_factor: factor(dst), operation }
}

fn compare(c: fx::Compare) -> wgpu::CompareFunction {
    match c {
        fx::Compare::Never => wgpu::CompareFunction::Never,
        fx::Compare::Less => wgpu::CompareFunction::Less,
        fx::Compare::Equal => wgpu::CompareFunction::Equal,
        fx::Compare::LessEqual => wgpu::CompareFunction::LessEqual,
        fx::Compare::Greater => wgpu::CompareFunction::Greater,
        fx::Compare::NotEqual => wgpu::CompareFunction::NotEqual,
        fx::Compare::GreaterEqual => wgpu::CompareFunction::GreaterEqual,
        fx::Compare::Always => wgpu::CompareFunction::Always,
    }
}

fn stencil_op(o: fx::StencilOp) -> wgpu::StencilOperation {
    match o {
        fx::StencilOp::Zero => wgpu::StencilOperation::Zero,
        fx::StencilOp::Keep => wgpu::StencilOperation::Keep,
        fx::StencilOp::Replace => wgpu::StencilOperation::Replace,
        fx::StencilOp::IncrementClamp => wgpu::StencilOperation::IncrementClamp,
        fx::StencilOp::DecrementClamp => wgpu::StencilOperation::DecrementClamp,
        fx::StencilOp::Invert => wgpu::StencilOperation::Invert,
        fx::StencilOp::IncrementWrap => wgpu::StencilOperation::IncrementWrap,
        fx::StencilOp::DecrementWrap => wgpu::StencilOperation::DecrementWrap,
    }
}

/// The kit with a mip pipeline for each format the chain needs.
fn with_mips(gpu: &Gpu, kit: Arc<Kit>, c: &Chain) -> Arc<Kit> {
    let formats: HashSet<_> = c
        .textures
        .iter()
        .filter(|t| t.levels > 1 && t.dimension == wgpu::TextureDimension::D2 && t.format.is_filterable_float())
        .map(|t| t.format)
        .filter(|f| !kit.mips.contains_key(f))
        .collect();
    if formats.is_empty() {
        return kit;
    }
    let mut mips = kit.mips.clone();
    for f in formats {
        if let Ok(p) = scoped(&gpu.device, || full_screen(&gpu.device, &kit.module, "fs_copy", &kit.layout, f)) {
            mips.insert(f, p);
        }
    }
    Arc::new(Kit {
        layout: kit.layout.clone(),
        smooth: kit.smooth.clone(),
        copy: kit.copy.clone(),
        show: kit.show.clone(),
        depth: kit.depth.clone(),
        depth_layouts: kit.depth_layouts.clone(),
        mips,
        module: kit.module.clone(),
    })
}

/// Records every technique once, and leaves out those wgpu refuses.
fn try_out(gpu: &Gpu, c: &mut Chain) {
    let device = &gpu.device;
    let (size, generation, depth_format) = (c.size, c.generation, c.depth_format);
    let picture = |format, usage| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("reshade trial"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };
    let chain = Arc::new(std::mem::replace(c, Chain::empty(size, generation, depth_format)));
    let mut refused = Vec::new();
    let mut whole = None;
    match scoped(device, || {
        use wgpu::TextureUsages as U;
        let color = picture(PICTURE, U::COPY_SRC | U::RENDER_ATTACHMENT | U::TEXTURE_BINDING);
        let depth = picture(crate::render::DEPTH_FORMAT, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING);
        let views = [color.create_view(&Default::default()), depth.create_view(&Default::default())];
        (color, views, View::new(device, chain.clone()))
    }) {
        Err(e) | Ok((_, _, Err(e))) => whole = Some(e),
        Ok((color, [color_view, depth_view], Ok(mut view))) => {
            for t in 0..chain.techniques.len() {
                let result = scoped(device, || {
                    let mut encoder = device.create_command_encoder(&Default::default());
                    view.record(device, &mut encoder, &color, &color_view, &depth_view, |i| i == t);
                    // (never submitted: only whether it is valid counts)
                    drop(encoder.finish());
                });
                if let Err(e) = result {
                    refused.push((t, e));
                }
            }
        }
    }
    *c = Arc::into_inner(chain).unwrap_or_else(|| Chain::failed(size, generation, "internal error"));
    if let Some(e) = whole {
        c.techniques.clear();
        return c.problem("", "", true, e);
    }
    for (t, e) in refused.into_iter().rev() {
        let t = c.techniques.remove(t);
        let file = c.effects[t.effect].file.clone();
        c.problem(&file, &t.name, true, e);
    }
}

/// A source that changes with time, or a texture that is read before this
/// frame writes it.
fn is_animated(c: &Chain) -> bool {
    let running: HashSet<usize> = c.techniques.iter().map(|t| t.effect).collect();
    if running.iter().any(|e| c.effects[*e].sources.iter().any(Source::animates)) {
        return true;
    }
    let mut written = HashSet::new();
    for p in c.techniques.iter().flat_map(|t| &t.passes) {
        let own = |r: &Read| r.texture.filter(|t| c.textures[*t].content == Content::Own);
        if p.reads.iter().filter_map(own).any(|t| !written.contains(&t)) {
            return true;
        }
        if let Work::Draw { targets, .. } = &p.work {
            written.extend(targets);
        }
        written.extend(p.storages.iter().map(|s| s.1));
    }
    false
}
