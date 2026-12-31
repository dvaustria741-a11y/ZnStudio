//! What a compiled effect is made of, for the code that runs it.
//!
//! Derived from ReShade (effect_module.hpp),
//! Copyright (C) 2014 Patrick Mours, BSD-3-Clause: see LICENSE-RESHADE.

pub use crate::types::{Base, Constant, Dim, Elem, Type};

#[derive(Clone, Debug)]
pub struct Annotation {
    pub name: String,
    pub ty: Type,
    pub value: Constant,
}

/// Looks annotations up by name, converting numbers as ReShade does.
pub trait Annotations {
    fn list(&self) -> &[Annotation];

    fn annotation(&self, name: &str) -> Option<&Annotation> {
        self.list().iter().find(|a| a.name == name)
    }
    fn text(&self, name: &str) -> &str {
        self.annotation(name).map_or("", |a| &a.value.text)
    }
    fn int(&self, name: &str) -> Option<i32> {
        self.int_at(name, 0)
    }
    fn int_at(&self, name: &str, i: usize) -> Option<i32> {
        let a = self.annotation(name).filter(|a| i < a.ty.components())?;
        Some(if a.ty.is_floating() { a.value.f(i) as i32 } else { a.value.v[i] as i32 })
    }
    fn float(&self, name: &str) -> Option<f32> {
        self.float_at(name, 0)
    }
    fn float_at(&self, name: &str, i: usize) -> Option<f32> {
        let a = self.annotation(name).filter(|a| i < a.ty.components())?;
        Some(if a.ty.is_floating() {
            a.value.f(i)
        } else if a.ty.base == Base::Uint {
            a.value.v[i] as f32
        } else {
            a.value.v[i] as i32 as f32
        })
    }
    fn flag(&self, name: &str) -> bool {
        self.int(name).is_some_and(|v| v != 0)
    }
}

impl Annotations for [Annotation] {
    fn list(&self) -> &[Annotation] {
        self
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Format {
    R8,
    R16,
    R16F,
    R32F,
    R32U,
    R32I,
    Rg8,
    Rg16,
    Rg16F,
    Rg32F,
    #[default]
    Rgba8,
    Rgba16,
    Rgba16F,
    Rgba32F,
    Rgba32U,
    Rgba32I,
    Rgb10A2,
    Rg11B10F,
}

impl Format {
    /// Bytes a texel takes.
    pub fn size(self) -> u64 {
        match self {
            Format::R8 => 1,
            Format::R16 | Format::R16F | Format::Rg8 => 2,
            Format::R32F
            | Format::R32U
            | Format::R32I
            | Format::Rg16
            | Format::Rg16F
            | Format::Rgba8
            | Format::Rgb10A2
            | Format::Rg11B10F => 4,
            Format::Rg32F | Format::Rgba16 | Format::Rgba16F => 8,
            Format::Rgba32F | Format::Rgba32U | Format::Rgba32I => 16,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Texture {
    pub name: String,
    /// The name with its namespaces: effects share textures by it.
    pub unique_name: String,
    /// `COLOR`, `DEPTH`, ...: a picture the host provides. Else empty.
    pub semantic: String,
    pub annotations: Vec<Annotation>,
    pub dim: Option<Dim>,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub levels: u32,
    pub format: Format,
    pub render_target: bool,
    pub storage_access: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Address {
    Wrap,
    Mirror,
    Clamp,
    Border,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SamplerState {
    pub min_linear: bool,
    pub mag_linear: bool,
    pub mip_linear: bool,
    pub anisotropic: bool,
    pub address: [Address; 3],
    pub min_lod: f32,
    pub max_lod: f32,
}

/// A `sampler`: a texture with how it is read.
#[derive(Clone, Debug)]
pub struct Sampler {
    pub name: String,
    pub unique_name: String,
    /// `Texture::unique_name` of what it reads.
    pub texture: String,
    pub srgb: bool,
    pub ty: Type,
    /// Index into [`Effect::views`], the texture's binding in group 1.
    pub view: usize,
    /// Index into [`Effect::states`], the sampler's binding in group 2.
    pub state: usize,
    pub lod_bias: f32,
}

/// A texture as shaders read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub texture: String,
    pub srgb: bool,
    pub elem: Elem,
    pub dim: Dim,
}

/// A `storage` object: a texture compute shaders write (binding in group 3).
#[derive(Clone, Debug)]
pub struct Storage {
    pub name: String,
    pub texture: String,
    pub level: u32,
    pub dim: Dim,
    pub format: Format,
    /// Shaders also read it.
    pub reads: bool,
}

#[derive(Clone, Debug)]
pub struct Uniform {
    pub name: String,
    pub unique_name: String,
    pub ty: Type,
    /// Bytes from the start of the uniform block. Arrays and matrices have
    /// each element and row start at a multiple of 16.
    pub offset: u32,
    pub size: u32,
    pub annotations: Vec<Annotation>,
    /// The value it starts with (zero without an initializer).
    pub initial: Constant,
}

impl Uniform {
    /// What a `source = "..."` annotation asks the host to fill in.
    pub fn source(&self) -> &str {
        self.annotations.text("source")
    }

    /// Puts components (as the bits of the uniform's type) into an effect's
    /// uniform block; for an array those of element `element`.
    pub fn write(&self, block: &mut [u8], element: u32, bits: &[u32]) {
        let (rows, cols) = (u32::from(self.ty.rows), u32::from(self.ty.cols));
        // (a matrix row and an array element start at 16 bytes each)
        let is_matrix = self.ty.is_matrix() && rows > 1;
        let start = self.offset + element * if is_matrix { rows * 16 } else { 16 };
        for (i, b) in (0..rows * cols).zip(bits) {
            let at = start + if is_matrix { i / cols * 16 + i % cols * 4 } else { i * 4 };
            let value = if self.ty.is_boolean() { u32::from(*b != 0) } else { *b };
            if let Some(to) = block.get_mut(at as usize..at as usize + 4) {
                to.copy_from_slice(&value.to_ne_bytes());
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlendOp {
    Add,
    Subtract,
    ReverseSubtract,
    Min,
    Max,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlendFactor {
    Zero,
    One,
    SrcColor,
    InvSrcColor,
    DstColor,
    InvDstColor,
    SrcAlpha,
    InvSrcAlpha,
    DstAlpha,
    InvDstAlpha,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StencilOp {
    Zero,
    Keep,
    Replace,
    IncrementClamp,
    DecrementClamp,
    Invert,
    IncrementWrap,
    DecrementWrap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Compare {
    Never,
    Less,
    Equal,
    LessEqual,
    Greater,
    NotEqual,
    GreaterEqual,
    Always,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Topology {
    PointList,
    LineList,
    LineStrip,
    TriangleList,
    TriangleStrip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Blend {
    pub enabled: bool,
    pub color: (BlendFactor, BlendOp, BlendFactor),
    pub alpha: (BlendFactor, BlendOp, BlendFactor),
    /// Red 1, green 2, blue 4, alpha 8.
    pub write_mask: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Stencil {
    pub read_mask: u8,
    pub write_mask: u8,
    pub reference: u8,
    pub compare: Compare,
    pub pass: StencilOp,
    pub fail: StencilOp,
    pub depth_fail: StencilOp,
}

#[derive(Clone, Debug)]
pub struct Pass {
    pub name: String,
    /// `Texture::unique_name` of what it draws into, by target slot; the
    /// first empty: the back buffer.
    pub targets: [String; 8],
    /// Entry points, empty when not set.
    pub vertex: String,
    pub pixel: String,
    pub compute: String,
    pub generate_mipmaps: bool,
    pub clear: bool,
    pub blend: [Blend; 8],
    pub srgb_write: bool,
    pub stencil: Option<Stencil>,
    pub topology: Topology,
    pub vertices: u32,
    /// The viewport (0: the back buffer's size), or a compute pass's groups.
    pub size: [u32; 3],
}

#[derive(Clone, Debug)]
pub struct Technique {
    pub name: String,
    pub annotations: Vec<Annotation>,
    pub passes: Vec<Pass>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stage {
    Vertex,
    Pixel,
    Compute,
}

#[derive(Clone, Debug)]
pub struct EntryPoint {
    pub name: String,
    pub stage: Stage,
    /// Bindings it reads, by index into [`Effect::views`],
    /// [`Effect::states`] and [`Effect::storages`].
    pub views: Vec<usize>,
    pub states: Vec<usize>,
    pub storages: Vec<usize>,
    /// Pixel shaders: the target slots written, as bits.
    pub outputs: u8,
}

/// A compiled effect file.
///
/// The shaders bind: group 0 binding 0 the uniform block; group 1 the
/// [`View`]s, group 2 the [`SamplerState`]s and group 3 the [`Storage`]s,
/// each at its index.
#[derive(Clone, Debug, Default)]
pub struct Effect {
    pub textures: Vec<Texture>,
    pub samplers: Vec<Sampler>,
    pub views: Vec<View>,
    pub states: Vec<SamplerState>,
    pub storages: Vec<Storage>,
    pub uniforms: Vec<Uniform>,
    /// Bytes of the uniform block, a multiple of 16 (0: no uniforms).
    pub uniform_size: u32,
    pub techniques: Vec<Technique>,
    pub entry_points: Vec<EntryPoint>,
    /// WGSL with the entry points of each stage (empty: none).
    pub vertex_wgsl: String,
    pub pixel_wgsl: String,
    pub compute_wgsl: String,
}

impl Effect {
    /// Whether a shader reads the scene's depth (most effects only declare
    /// it, in a header they share).
    pub fn reads_depth(&self) -> bool {
        let read = self.entry_points.iter().flat_map(|p| &p.views).map(|v| &self.views[*v].texture);
        read.into_iter().any(|t| self.texture(t).is_some_and(|t| t.semantic == "DEPTH"))
    }

    /// The uniform block with every uniform's first value.
    pub fn uniform_block(&self) -> Vec<u8> {
        let mut block = vec![0; self.uniform_size as usize];
        for u in &self.uniforms {
            if u.ty.is_array() {
                for (i, item) in (0..u.ty.array).zip(&u.initial.items) {
                    u.write(&mut block, i, &item.v);
                }
            } else {
                u.write(&mut block, 0, &u.initial.v);
            }
        }
        block
    }

    pub fn texture(&self, unique_name: &str) -> Option<&Texture> {
        self.textures.iter().find(|t| t.unique_name == unique_name)
    }
    pub fn entry_point(&self, name: &str) -> Option<&EntryPoint> {
        self.entry_points.iter().find(|e| e.name == name)
    }
}
