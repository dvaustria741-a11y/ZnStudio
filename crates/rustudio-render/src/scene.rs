//! Turns the document into renderable parts and lighting.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use glam::{Mat3, Vec3, Vec4};
use rbx_dom_weak::types::{BrickColor, Ref, Variant};
use rbx_dom_weak::{Instance, Ustr};

use rustudio_core::doc::{self, DocKind, Document};
use rustudio_core::math::Xform;
use rustudio_core::mech;
use crate::render::{LineVertex, MeshKind, PartDraw};

pub use rustudio_core::doc::{content_string, enum_u32, use_2022_materials};

/// A CharacterMesh's scale on a limb of `size`: the part's Size over the
/// standard R6 limb (`standard`), per axis.
pub fn character_mesh_scale(size: Vec3, standard: Vec3) -> Vec3 {
    size / standard
}

// Unions are solved in core (`mesh::union_mesh`): physics collides them.
pub use rustudio_core::mesh::{union_mesh, MeshAsset};

/// Classic clothing on a character body part (Shirt / Pants templates + Color3 tints).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassicClothing {
    pub part: String,
    pub shirt: Option<String>,
    pub pants: Option<String>,
    pub shirt_color: [u8; 3],
    pub pants_color: [u8; 3],
}

/// A part in the scene, with the ref it came from.
#[derive(Debug, Clone)]
pub struct ScenePart {
    pub r: Ref,
    pub draw: PartDraw,
    /// The part's own Size (picking and gizmos use it, not the drawn shape).
    pub size: Vec3,
    /// Mesh geometry this part would like drawn, if it can be loaded.
    pub mesh_asset: Option<MeshAsset>,
    /// MeshPart TextureID, SurfaceAppearance ColorMap or SpecialMesh TextureId.
    pub texture_id: Option<String>,
    /// How that texture covers the part (Opaque, Over, Cutout).
    pub tex_kind: crate::render::TexMode,
    /// SurfaceAppearance emission: mask id and EmissiveTint² × EmissiveStrength.
    pub emissive: Option<(String, [f32; 3])>,
    /// Decal / Texture children (and a T-shirt graphic on the torso).
    pub decals: Vec<DecalDesc>,
    /// Classic clothing on a character body part (part name, shirt/pants templates and Color3 tints).
    pub clothing: Option<ClassicClothing>,
    /// An R15 body MeshPart under that clothing: its character's atlas
    /// colours (assets::r15_composite).
    pub r15_look: Option<rustudio_core::assets::R15Look>,
    /// Locked parts can't be clicked in the viewport.
    pub locked: bool,
    /// A MaterialVariant replaces the material's own texture pack.
    pub variant: bool,
    /// That variant as a registered material pack (matpack.rs) and its
    /// StudsPerTile. The viewport draws it through the part material shader
    /// (Studio: uvScale = Size / StudsPerTile, uvOffset 0, face UVs from the
    /// primitive's own faces, including wedge slopes); the six ColorMap
    /// decals in `decals` are only the fallback while it can't load.
    pub variant_pack: Option<(u64, f32)>,
    /// The box decals sit on: the part's Size, or a Head mesh's drawn size.
    pub decal_size: Vec3,
    /// Where that box sits in the part (a legacy mesh's Offset), part space.
    pub decal_offset: Vec3,
    /// Children / siblings whose changes alter this part's look (meshes,
    /// decals, clothing).
    pub deps: Vec<Ref>,
    /// The deps whose CFrame changes this part's drawing (Bones skinning
    /// it, body parts its fitted garments are skinned to); a move of any
    /// other dep leaves it alone.
    pub motion_deps: Vec<Ref>,
    /// A MeshPart with Bones / FaceControls (deps from skin.rs): redone
    /// when the rig changes.
    pub skinned: bool,
    /// Offset of the drawn shape from the part (mesh Offset), in part space.
    pub draw_offset: Vec3,
    /// Extra rotation of the drawn shape (vertical cylinder meshes).
    pub draw_rot: Mat3,
    /// The part's own CFrame (picking, boxes and gizmos use it with `size`).
    pub xf: Xform,
    /// The part as Studio's light grid voxelizes it (lightgrid.rs); None
    /// when it doesn't (CastShadow off, fully transparent, file meshes).
    pub light: Option<crate::lightgrid::Prim>,
    /// The ViewportFrame it is drawn in (`Scene::viewport_frames`), None
    /// in the 3D world.
    pub layer: Option<Ref>,
}

pub(crate) fn glass_alpha(alpha: f32) -> bool {
    alpha > mech::FX_GLASS_MIN_ALPHA && alpha < 0.999
}

/// A Decal or Texture on a part: on one face, or over its whole mesh
/// (`mesh_uvs`).
#[derive(Debug, Clone)]
pub struct DecalDesc {
    /// Enum.NormalId: Right 0, Top 1, Back 2, Left 3, Bottom 4, Front 5.
    pub face: u32,
    pub id: String,
    /// Linear RGB tint (Color3).
    pub color: [f32; 3],
    pub transparency: f32,
    /// Generated base material layers inherit the host opacity; authored decals do not.
    pub base_surface: bool,
    /// Texture tiling: studs per tile (u, v) and offset studs (u, v).
    pub tiling: Option<[f32; 4]>,
    /// Drawn over the whole mesh through its own UVs (`file_mesh_child`),
    /// whatever `face` says.
    pub mesh_uvs: bool,
}

/// Whether a part draws a SpecialMesh's mesh file (MeshType FileMesh or Head).
/// Studio puts such a part's Decals and Textures on the mesh's own UVs, over
/// all of it and whatever their Face (a UV gradient image on torso.mesh and on
/// a Head). A MeshPart's take one face (`decal_face_of`), as do Brick's and
/// Sphere's.
fn file_mesh_child(doc: &Document, inst: &Instance) -> bool {
    !(inst.class == "MeshPart" || inst.class.ends_with("Operation"))
        && inst.children().iter().any(|c| {
            doc.class_of(*c).is_some_and(|k| matches!(k.as_str(), "SpecialMesh" | "FileMesh"))
                && matches!(enum_u32(doc.prop(*c, "MeshType")).unwrap_or(5), 0 | 5)
        })
}

/// A SurfaceAppearance saved with a TexturePack (newer Studio packs its maps
/// into one asset) draws as if absent while material packs are off: the
/// offline Studio reads the pack instead of ColorMap, can't fetch it
/// ("Failed to fetch TexturePack in …") and draws the part's plain Color
/// (round 26: Place B Newer's sky domes, orange and pale in Studio, clouds in
/// rustudio). With packs on rustudio keeps the ColorMap, the online look.
fn sa_unloaded(doc: &Document, sa: Ref) -> bool {
    !crate::matpack::enabled()
        && (content_string(doc.prop(sa, "TexturePack")).is_some()
            || content_string(doc.prop(sa, "TexturePackContent")).is_some())
}

/// Separate PBR maps, read as linear data (never sRGB).
pub fn surface_maps(doc: &Document, r: Ref) -> Option<[Option<String>; 3]> {
    let inst = doc.dom.get_by_ref(r)?;
    let sa = inst.children().iter().copied().find(|c| doc.class_of(*c).is_some_and(|k| k == "SurfaceAppearance"))?;
    if sa_unloaded(doc, sa) { return None; }
    let maps = ["NormalMap", "RoughnessMap", "MetalnessMap"].map(|n|
        content_string(doc.prop(sa, &format!("{n}Content"))).or_else(|| content_string(doc.prop(sa, n))));
    maps.iter().any(Option::is_some).then_some(maps)
}

fn sa_pack_id(doc: &Document, sa: Ref) -> Option<u64> {
    if !crate::matpack::enabled() {
        return None;
    }
    let uri = content_string(doc.prop(sa, "TexturePack"))
        .or_else(|| content_string(doc.prop(sa, "TexturePackContent")))?;
    rustudio_core::assets::asset_ref(&uri)
        .filter(|asset| asset.id != 0 && asset.version.is_none())
        .map(|asset| asset.id)
}

/// The saved texture-pack asset, when this part has a SurfaceAppearance.
pub fn surface_appearance_pack(doc: &Document, part: Ref) -> Option<u64> {
    if !crate::matpack::enabled() {
        return None;
    }
    let mut pack = None;
    for c in doc.dom.get_by_ref(part)?.children() {
        if doc.class_of(*c).is_some_and(|k| k == "SurfaceAppearance") {
            let has_color = content_string(doc.prop(*c, "ColorMap")).is_some()
                || content_string(doc.prop(*c, "ColorMapContent")).is_some();
            let p = sa_pack_id(doc, *c);
            if has_color || p.is_some() {
                pack = p;
            }
        }
    }
    pack
}

fn sa_emissive_factor(doc: &Document, sa: Ref) -> Option<[f32; 3]> {
    let raw = f32_of(doc.prop(sa, "EmissiveStrength")).unwrap_or(1.0);
    let strength = if raw.is_nan() {
        0.0
    } else {
        raw.clamp(0.0, mech::SURFACE_EMISSIVE_STRENGTH_MAX)
    };
    if strength <= 0.0 {
        return None;
    }
    let tint = match doc.prop(sa, "EmissiveTint") {
        Some(Variant::Color3(c)) => [c.r, c.g, c.b].map(|v| {
            let s = if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
            s * s
        }),
        Some(Variant::Color3uint8(c)) => [
            srgb_to_linear(c.r),
            srgb_to_linear(c.g),
            srgb_to_linear(c.b),
        ],
        _ => [1.0; 3],
    };
    Some([tint[0] * strength, tint[1] * strength, tint[2] * strength])
}

/// Linear emission factor (`EmissiveTint² × clamp(EmissiveStrength, 0, 255)`)
/// for a part's SurfaceAppearance, used when a TexturePack supplies `<emissive>`.
pub fn surface_emissive_factor(doc: &Document, part: Ref) -> Option<[f32; 3]> {
    let inst = doc.dom.get_by_ref(part)?;
    let sa = inst
        .children()
        .iter()
        .copied()
        .find(|c| doc.class_of(*c).is_some_and(|k| k == "SurfaceAppearance"))?;
    if sa_unloaded(doc, sa) {
        return None;
    }
    sa_emissive_factor(doc, sa)
}

/// A SurfaceAppearance's emission: EmissiveMaskContent with
/// EmissiveTint (squared) × EmissiveStrength.
fn surface_emissive(doc: &Document, inst: &Instance) -> Option<(String, [f32; 3])> {
    let sa = inst
        .children()
        .iter()
        .copied()
        .find(|c| doc.class_of(*c).is_some_and(|k| k == "SurfaceAppearance"))?;
    if sa_unloaded(doc, sa) {
        return None;
    }
    let mask = content_string(doc.prop(sa, "EmissiveMaskContent"))
        .or_else(|| content_string(doc.prop(sa, "EmissiveMask")))?;
    let factor = sa_emissive_factor(doc, sa)?;
    Some((mask, factor))
}

/// Whether a part's active SurfaceAppearance uses `ResampleMode = Pixelated`.
fn surface_pixelated(doc: &Document, inst: &Instance) -> bool {
    let mut pixelated = false;
    for c in inst.children() {
        if doc.class_of(*c).is_some_and(|k| k == "SurfaceAppearance") && !sa_unloaded(doc, *c) {
            pixelated = enum_u32(doc.prop(*c, "ResampleMode")) == Some(1);
        }
    }
    pixelated
}

/// A SurfaceAppearance's Color as its shader takes it: sRGB, each channel
/// clamped to 0..1 (Studio 0.747: Color 2 or 3 draws as 1, -1 as 0; default
/// white).
fn surface_tint(doc: &Document, sa: Ref) -> [f32; 3] {
    match doc.prop(sa, "Color") {
        Some(Variant::Color3(c)) => [c.r, c.g, c.b].map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 1.0 }),
        Some(Variant::Color3uint8(c)) => [c.r, c.g, c.b].map(|v| v as f32 / 255.0),
        _ => [1.0; 3],
    }
}

/// The Color of the SurfaceAppearance a part is drawn with (the last one
/// with a ColorMap or enabled TexturePack, as [`surface_details`] picks it);
/// None without one.
fn part_surface_tint(doc: &Document, part: Ref) -> Option<[f32; 3]> {
    let mut tint = None;
    for c in doc.dom.get_by_ref(part)?.children() {
        if doc.class_of(*c).is_some_and(|k| k == "SurfaceAppearance") && !sa_unloaded(doc, *c) {
            let has_color = content_string(doc.prop(*c, "ColorMapContent")).is_some()
                || content_string(doc.prop(*c, "ColorMap")).is_some();
            let has_pack = sa_pack_id(doc, *c).is_some();
            tint = (has_color || has_pack).then(|| surface_tint(doc, *c));
        }
    }
    tint
}

/// Decals, Textures and SurfaceAppearance of a part: the SurfaceAppearance's
/// ColorMap (optional when it only carries a TexturePack), how it covers the
/// part, its Color, and the decals.
fn surface_details(
    doc: &Document,
    inst: &Instance,
) -> (Option<(Option<String>, crate::render::TexMode, [f32; 3])>, Vec<DecalDesc>) {
    let mut texture = None;
    let mut decals = Vec::new();
    let mesh_uvs = file_mesh_child(doc, inst);
    for c in inst.children() {
        let Some(child) = doc.dom.get_by_ref(*c) else {
            continue;
        };
        match child.class.as_str() {
            "SurfaceAppearance" if sa_unloaded(doc, *c) => {}
            "SurfaceAppearance" => {
                // AlphaMode: Overlay 0 (alpha blends over Color), Transparency 1,
                // TintMask 2 (alpha says where Color tints), Opaque 3 (alpha ignored).
                let kind = match enum_u32(doc.prop(*c, "AlphaMode")) {
                    Some(1) => crate::render::TexMode::Cutout,
                    Some(2) => crate::render::TexMode::TintMask,
                    Some(3) => crate::render::TexMode::Opaque,
                    _ => crate::render::TexMode::Over,
                };
                // Without a ColorMap or TexturePack the SurfaceAppearance
                // changes nothing: its Color tints neither TextureID nor the
                // part .
                let color_map = content_string(doc.prop(*c, "ColorMapContent"))
                    .or_else(|| content_string(doc.prop(*c, "ColorMap")));
                let has_pack = sa_pack_id(doc, *c).is_some();
                texture = (color_map.is_some() || has_pack)
                    .then(|| (color_map, kind, surface_tint(doc, *c)));
            }
            "Decal" | "Texture" => {
                let Some(id) = content_string(doc.prop(*c, "Texture"))
                    .or_else(|| content_string(doc.prop(*c, "TextureContent")))
                else {
                    continue;
                };
                let tint = match doc.prop(*c, "Color3") {
                    Some(Variant::Color3(col)) => [col.r * col.r, col.g * col.g, col.b * col.b],
                    _ => [1.0, 1.0, 1.0],
                };
                let tiling = (child.class == "Texture").then(|| {
                    [
                        f32_of(doc.prop(*c, "StudsPerTileU")).unwrap_or(2.0),
                        f32_of(doc.prop(*c, "StudsPerTileV")).unwrap_or(2.0),
                        f32_of(doc.prop(*c, "OffsetStudsU")).unwrap_or(0.0),
                        f32_of(doc.prop(*c, "OffsetStudsV")).unwrap_or(0.0),
                    ]
                });
                decals.push(DecalDesc {
                    face: enum_u32(doc.prop(*c, "Face")).unwrap_or(5),
                    id,
                    color: tint,
                    transparency: f32_of(doc.prop(*c, "Transparency")).unwrap_or(0.0),
                    base_surface: false,
                    tiling,
                    mesh_uvs,
                });
            }
            _ => {}
        }
    }
    (texture, decals)
}

/// Shirt / Pants templates (with `Color3` tints) and the T-shirt graphic on the part's character model.
fn character_clothing(
    doc: &Document,
    inst: &Instance,
) -> (
    Option<ClassicClothing>,
    Option<(String, [f32; 3])>,
) {
    if rustudio_core::assets::clothing_role(&inst.name).is_none() {
        return (None, None);
    }
    let Some(model) = doc.dom.get_by_ref(inst.parent()) else {
        return (None, None);
    };
    let tint_u8 = |r: Ref| -> [u8; 3] {
        color_of(doc.prop(r, "Color3")).unwrap_or([255, 255, 255])
    };
    let tint_f32 = |r: Ref| -> [f32; 3] {
        let c = tint_u8(r);
        [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0]
    };
    let mut shirt = None;
    let mut shirt_color = [255u8; 3];
    let mut pants = None;
    let mut pants_color = [255u8; 3];
    let mut graphic = None;
    for c in model.children() {
        match doc.class_of(*c).map(|s| s.to_string()).as_deref() {
            Some("Shirt") => {
                shirt = content_string(doc.prop(*c, "ShirtTemplate"))
                    .or_else(|| content_string(doc.prop(*c, "ShirtTemplateContent")));
                shirt_color = tint_u8(*c);
            }
            Some("Pants") => {
                pants = content_string(doc.prop(*c, "PantsTemplate"))
                    .or_else(|| content_string(doc.prop(*c, "PantsTemplateContent")));
                pants_color = tint_u8(*c);
            }
            Some("ShirtGraphic") => {
                if let Some(id) = content_string(doc.prop(*c, "Graphic"))
                    .or_else(|| content_string(doc.prop(*c, "TextureContent")))
                {
                    graphic = Some((id, tint_f32(*c)));
                }
            }
            _ => {}
        }
    }
    let torso = inst.name == "Torso" || inst.name == "UpperTorso";
    let clothing = (shirt.is_some() || pants.is_some()).then(|| ClassicClothing {
        part: inst.name.clone(),
        shirt,
        pants,
        shirt_color,
        pants_color,
    });
    (clothing, if torso { graphic } else { None })
}

/// An R15 body MeshPart's character as Studio composites its atlas
///: each cell's colour from the first part of its group that
/// is a MeshPart with a TextureID, else the group's first
/// part present; the Shirt / Pants Color3.
fn r15_look(doc: &Document, inst: &Instance) -> Option<rustudio_core::assets::R15Look> {
    if inst.class != "MeshPart" || rustudio_core::assets::r15_cell(&inst.name).is_none() {
        return None;
    }
    let model = doc.dom.get_by_ref(inst.parent())?;
    let child = |name: &str| {
        model.children().iter().copied().find(|c| {
            doc.dom.get_by_ref(*c).is_some_and(|i| i.name == name && doc::is_a(&i.class, "BasePart"))
        })
    };
    let colour = |r: Ref| color_of(doc.prop(r, "Color")).or_else(|| color_of(doc.prop(r, "BrickColor")));
    let mut cell_colors = [[0u8; 3]; 5];
    for (k, group) in rustudio_core::assets::R15_CELL_GROUPS.iter().enumerate() {
        let parts: Vec<Ref> = group.iter().filter_map(|n| child(n)).collect();
        let textured = parts.iter().copied().find(|p| {
            doc.class_of(*p).is_some_and(|c| c == "MeshPart")
                && (content_string(doc.prop(*p, "TextureID")).is_some()
                    || content_string(doc.prop(*p, "TextureContent")).is_some())
        });
        let pick = textured.or_else(|| parts.first().copied());
        cell_colors[k] = pick.and_then(colour).unwrap_or([255, 255, 255]);
    }
    let cloth = |class: &str| {
        model
            .children()
            .iter()
            .copied()
            .find(|c| doc.class_of(*c).is_some_and(|k| k == class))
            .and_then(|c| match doc.prop(c, "Color3") {
                Some(Variant::Color3(c)) => Some([c.r, c.g, c.b]),
                Some(Variant::Color3uint8(c)) => Some([c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0]),
                _ => None,
            })
            .unwrap_or([1.0, 1.0, 1.0])
    };
    Some(rustudio_core::assets::R15Look { cell_colors, shirt_color: cloth("Shirt"), pants_color: cloth("Pants") })
}

/// Precomputed snapshot of `MaterialService` for a scene rebuild / diff pass,
/// avoiding O(parts) `find_child("MaterialService")`, `enum_item_name`,
/// `format!("{mat}Name")` allocations, and `descendants_of(ms)` scans.
struct MaterialServiceCache {
    use_2022: bool,
    /// `Material` enum id -> default `MaterialVariant` name on `MaterialService`.
    overrides: rustc_hash::FxHashMap<u32, String>,
    /// `(BaseMaterial enum id, MaterialVariant.Name)` -> `MaterialVariant` `Ref`.
    variants: rustc_hash::FxHashMap<(u32, String), Ref>,
}

impl MaterialServiceCache {
    fn build(doc: &Document) -> Self {
        let use_2022 = use_2022_materials(doc);
        let mut overrides = rustc_hash::FxHashMap::default();
        let mut variants = rustc_hash::FxHashMap::default();
        let Some(ms) = doc.find_child(doc.dom.root_ref(), "MaterialService") else {
            return Self { use_2022, overrides, variants };
        };
        // Collect all MaterialVariant descendants once.
        for inst in doc.dom.descendants_of(ms) {
            if inst.class == "MaterialVariant" {
                let base = enum_u32(doc.prop(inst.referent(), "BaseMaterial")).unwrap_or(256);
                variants.entry((base, inst.name.clone())).or_insert(inst.referent());
            }
        }
        // Only look up `{Mat}Name` overrides if MaterialService actually has variants.
        if !variants.is_empty() {
            if let Some(ms_inst) = doc.dom.get_by_ref(ms) {
                for &(base, _) in variants.keys() {
                    if overrides.contains_key(&base) {
                        continue;
                    }
                    if let Some(mat_name) = rustudio_core::doc::enum_item_name("Material", base) {
                        let key = rbx_dom_weak::ustr(&format!("{mat_name}Name"));
                        if let Some(Variant::String(s)) = ms_inst.properties.get(&key) {
                            if !s.is_empty() {
                                overrides.insert(base, s.clone());
                            }
                        }
                    }
                }
            }
        }
        Self { use_2022, overrides, variants }
    }

    #[inline]
    fn variant_ref(&self, part_inst: &Instance, material: u32) -> Option<Ref> {
        if self.variants.is_empty() {
            return None;
        }
        static MV_KEY: std::sync::OnceLock<Ustr> = std::sync::OnceLock::new();
        let key = *MV_KEY.get_or_init(|| rbx_dom_weak::ustr("MaterialVariant"));
        let name: &str = match part_inst.properties.get(&key) {
            Some(Variant::String(s)) if !s.is_empty() => s.as_str(),
            _ => self.overrides.get(&material)?.as_str(),
        };
        // Lookup without allocating a String when checking the common override case.
        self.variants
            .iter()
            .find(|((m, n), _)| *m == material && n == name)
            .map(|(_, &r)| r)
    }
}

fn material_variant_from_ref(doc: &Document, v: Ref) -> Option<(String, f32)> {
    let map = content_string(doc.prop(v, "ColorMap"))
        .or_else(|| content_string(doc.prop(v, "ColorMapContent")))?;
    Some((map, variant_studs(doc, v)))
}

fn material_variant(doc: &Document, part: Ref, material: u32) -> Option<(String, f32)> {
    let v = material_variant_ref(doc, part, material)?;
    material_variant_from_ref(doc, v)
}

fn variant_studs(doc: &Document, v: Ref) -> f32 {
    f32_of(doc.prop(v, "StudsPerTile")).unwrap_or(10.0).max(0.01)
}

/// The part's MaterialVariant as a material pack (its four maps), registered
/// with matpack like terrain variants, and its StudsPerTile.
fn material_variant_pack_from_ref(doc: &Document, v: Ref) -> Option<(u64, f32)> {
    let id = |key: &str| {
        let uri = content_string(doc.prop(v, key))
            .or_else(|| content_string(doc.prop(v, &format!("{key}Content"))))?;
        uri.strip_prefix("rbxassetid://").unwrap_or(&uri).trim().parse::<u64>().ok()
    };
    let pack = rustudio_core::texture_pack::Pack {
        color: Some(id("ColorMap")?),
        normal: id("NormalMap"),
        roughness: id("RoughnessMap"),
        metalness: id("MetalnessMap"),
        tiling: 1.0,
        ..Default::default()
    };
    Some((rustudio_core::texture_pack::register_terrain_variant(pack), variant_studs(doc, v)))
}

fn material_variant_pack(doc: &Document, part: Ref, material: u32) -> Option<(u64, f32)> {
    let v = material_variant_ref(doc, part, material)?;
    material_variant_pack_from_ref(doc, v)
}

fn material_variant_ref(doc: &Document, part: Ref, material: u32) -> Option<Ref> {
    let ms = doc.find_child(doc.dom.root_ref(), "MaterialService")?;
    let mat_name = rustudio_core::doc::enum_item_name("Material", material)?;
    let name = match doc.prop(part, "MaterialVariant") {
        Some(Variant::String(s)) if !s.is_empty() => s,
        _ => match doc.prop(ms, &format!("{mat_name}Name")) {
            Some(Variant::String(s)) if !s.is_empty() => s,
            _ => return None,
        },
    };
    let v = doc
        .dom
        .descendants_of(ms)
        .find(|i| {
            i.class == "MaterialVariant"
                && i.name == name
                && enum_u32(doc.prop(i.referent(), "BaseMaterial")).unwrap_or(256) == material
        })?
        .referent();
    Some(v)
}

/// What changed in the scene since the viewport last asked.
#[derive(Default)]
pub struct SceneChanges {
    /// Everything was rebuilt.
    pub full: bool,
    /// Parts added or updated.
    pub changed: Vec<Ref>,
    /// Parts that only moved (CFrame changed).
    pub moved: Vec<Ref>,
    /// Parts whose only changes were to how they're tinted (Transparency,
    /// Color, Reflectance, CastShadow …): re-read here, and their draws
    /// patched in place by the viewport rather than rebuilt.
    pub restyled: Vec<Ref>,
    /// Parts whose drawing follows something that moved (the Bones or
    /// jointed body parts their mesh is skinned to, the body parts their
    /// fitted garments are skinned to, their FaceControls): only their
    /// skinned copies are posed again, by the viewport.
    pub reposed: Vec<Ref>,
    pub removed: Vec<Ref>,
}

/// A property whose change only moves what is skinned to the instance
/// (`ScenePart::motion_deps`): a CFrame, a Bone's or Attachment's frame,
/// or a FaceControls pose.
fn pose_prop(doc: &Document, r: Ref, name: &str) -> bool {
    name == "CFrame"
        || doc.class_any(r).is_some_and(|c| match c.as_str() {
            "Bone" | "Attachment" => matches!(name, "Transform" | "Position" | "Orientation" | "Axis" | "SecondaryAxis"),
            "Model" | "Actor" => matches!(name, "WorldPivotData" | "WorldPivot" | "PrimaryPart"),
            "FaceControls" => true,
            _ => false,
        })
}

/// Part properties that only change a part's colour, opacity, reflectance
/// or shadow casting: the drawn instance keeps its shape, mesh, textures and
/// batch (Studio's renderer updates them in the instance data).
fn style_prop(name: &str) -> bool {
    matches!(
        name,
        "Transparency" | "LocalTransparencyModifier" | "Color" | "Color3uint8" | "BrickColor" | "Reflectance" | "CastShadow"
    )
}

/// Properties that never change how a part looks (physics and replication
/// state the server streams for moving assemblies): a mark of one re-reads
/// nothing. With many moving characters NetworkIsSleeping, Velocity,
/// numExpectedDirectChildren and CanCollide marks were ~2% of the parts
/// re-read per frame (a count of re-read reasons).
fn inert_prop(name: &str) -> bool {
    matches!(
        name,
        "NetworkIsSleeping"
            | "Velocity"
            | "RotVelocity"
            | "AssemblyLinearVelocity"
            | "AssemblyAngularVelocity"
            | "numExpectedDirectChildren"
            | "CanCollide"
            | "CanTouch"
            | "CanQuery"
            | "Massless"
            | "CollisionGroup"
            | "CollisionGroupId"
    )
}

/// `Scene::rig_relevant`'s answers within one `apply`: the models holding
/// a skinned part (worked out on the first joint asked about) and each
/// model found rigged or not.
#[derive(Default)]
struct RiggedModels {
    skinned: Option<HashSet<Ref>>,
    verdicts: HashMap<Ref, bool>,
}
const BVH_LEAF_MAX: usize = 8;
const BVH_SAH_BINS: usize = 8;
const BVH_DYNAMIC_MINI_THRESHOLD: usize = 32;
/// Sentinel bounds for non-finite parts (`lo.x > hi.x`, no NaN/Inf).
const INVALID_AABB: (Vec3, Vec3) = (Vec3::ONE, Vec3::NEG_ONE);

#[derive(Clone, Copy, Debug)]
struct BvhNode {
    min: Vec3,
    /// Leaf (`count > 0`): start index in `order`;
    /// internal (`count == 0`): right child index in `nodes` (left child is `node_idx + 1`).
    first_or_right: u32,
    max: Vec3,
    /// Number of part indices in this leaf, or 0 for an internal node.
    count: u32,
}

#[derive(Default)]
struct PartBvhCache {
    /// True once the static BVH and `part_bounds` / `dynamic_pos` mirror `Scene::parts`.
    built: bool,
    /// Static SAH BVH over parts present at the last full build. Leaves may still
    /// reference indices that have since moved to `dynamic` (`dynamic_pos[i] != u32::MAX`)
    /// or been removed (`i >= part_bounds.len()`).
    nodes: Vec<BvhNode>,
    order: Vec<u32>,
    /// Current padded AABB for every part `0..scene.parts.len()`.
    part_bounds: Vec<(Vec3, Vec3)>,
    /// Parallel to `part_bounds`: `u32::MAX` if part `i` is accurately indexed in the
    /// static BVH, else its slot inside `dynamic`.
    dynamic_pos: Vec<u32>,
    /// Compact list of part indices served by the dynamic overlay instead of static leaves.
    dynamic: Vec<u32>,
    /// True when `dynamic` or any dynamic part's bounds changed since `dynamic_aabb` /
    /// `dynamic_nodes` were last refreshed.
    dynamic_dirty: bool,
    /// Conservative AABB over `dynamic` when `dynamic.len() <= BVH_DYNAMIC_MINI_THRESHOLD`.
    dynamic_aabb: Option<(Vec3, Vec3)>,
    /// Mini-BVH over `dynamic` when `dynamic.len() > BVH_DYNAMIC_MINI_THRESHOLD`.
    dynamic_nodes: Vec<BvhNode>,
    dynamic_order: Vec<u32>,
    /// Surface area cost at the last partition, for detecting a poor refit.
    dynamic_build_cost: f32,
    /// Count of removals since the last full build (caps stale leaf accumulation).
    removed_since_build: usize,
    /// Number of full static BVH rebuilds performed (for diagnostics/tests).
    rebuild_count: u64,
}

fn obb_aabb(xf: &Xform, size: Vec3) -> (Vec3, Vec3) {
    let h = size.abs() * 0.5;
    let ext = xf.rot.x_axis.abs() * h.x + xf.rot.y_axis.abs() * h.y + xf.rot.z_axis.abs() * h.z;
    (xf.pos - ext, xf.pos + ext)
}

fn part_aabb(p: &ScenePart) -> (Vec3, Vec3) {
    let (lo, hi) = obb_aabb(&p.xf, p.size);
    if p.draw_offset == Vec3::ZERO && p.draw.size == p.size && p.draw_rot == Mat3::IDENTITY {
        (lo, hi)
    } else {
        let (dlo, dhi) = obb_aabb(&p.draw.xf, p.draw.size);
        (lo.min(dlo), hi.max(dhi))
    }
}

#[inline]
fn padded_part_aabb(p: &ScenePart) -> (Vec3, Vec3) {
    let (lo, hi) = part_aabb(p);
    if lo.is_finite() && hi.is_finite() {
        // Scale padding with coordinate magnitude so it stays > 1 ULP
        // even far from the origin (fixed 1e-4 vanishes above 2,048 studs).
        let mag = lo.abs().max(hi.abs()).max_element();
        let pad = Vec3::splat(1e-4_f32.max(mag * 4e-6));
        (lo - pad, hi + pad)
    } else {
        INVALID_AABB
    }
}

#[inline]
fn aabb_valid(lo: Vec3, hi: Vec3) -> bool {
    lo.x <= hi.x
}

#[inline]
fn aabb_overlaps(a_min: Vec3, a_max: Vec3, b_min: Vec3, b_max: Vec3) -> bool {
    a_min.x <= b_max.x
        && a_max.x >= b_min.x
        && a_min.y <= b_max.y
        && a_max.y >= b_min.y
        && a_min.z <= b_max.z
        && a_max.z >= b_min.z
}

#[inline]
fn aabb_half_area(min: Vec3, max: Vec3) -> f32 {
    let e = (max - min).max(Vec3::ZERO);
    e.x * e.y + e.y * e.z + e.z * e.x
}

#[inline]
fn ray_aabb_t(origin: Vec3, inv_dir: Vec3, min: Vec3, max: Vec3, max_t: f32) -> Option<f32> {
    // Ize (2013) robust BVH slab factor `1 + 2 * gamma_3` avoids false ray
    // misses on grazing edges and large-coordinate AABBs.
    const ROBUST_MAX: f32 = 1.0 + 6.0 * f32::EPSILON;
    let mut tmin = 0.0f32;
    let mut tmax = max_t;
    for axis in 0..3 {
        let inv = inv_dir[axis];
        if inv.is_finite() {
            let t0 = (min[axis] - origin[axis]) * inv;
            let t1 = (max[axis] - origin[axis]) * inv;
            let near = t0.min(t1);
            let far = t0.max(t1) * ROBUST_MAX;
            tmin = tmin.max(near);
            tmax = tmax.min(far);
        } else if origin[axis] < min[axis] || origin[axis] > max[axis] {
            return None;
        }
    }
    (tmin <= tmax && tmax >= 0.0).then_some(tmin)
}

impl PartBvhCache {
    fn mark_dirty(&mut self) {
        self.built = false;
    }

    fn remove_from_dynamic(&mut self, slot: usize) {
        let pos = self.dynamic_pos[slot];
        if pos != u32::MAX {
            self.dynamic_pos[slot] = u32::MAX;
            let pos = pos as usize;
            self.dynamic.swap_remove(pos);
            if let Some(&moved_slot) = self.dynamic.get(pos) {
                self.dynamic_pos[moved_slot as usize] = pos as u32;
            }
            self.dynamic_dirty = true;
        }
    }

    fn mark_updated(&mut self, idx: usize, p: &ScenePart) {
        if !self.built {
            return;
        }
        if idx >= self.part_bounds.len() {
            self.built = false;
            return;
        }
        let new_bounds = padded_part_aabb(p);
        if self.part_bounds[idx] == new_bounds {
            return;
        }
        self.part_bounds[idx] = new_bounds;
        if self.dynamic_pos[idx] == u32::MAX {
            self.dynamic_pos[idx] = self.dynamic.len() as u32;
            self.dynamic.push(idx as u32);
        }
        self.dynamic_dirty = true;
    }

    fn mark_pushed(&mut self, idx: usize, p: &ScenePart) {
        if !self.built {
            return;
        }
        if idx != self.part_bounds.len() {
            self.built = false;
            return;
        }
        self.part_bounds.push(padded_part_aabb(p));
        self.dynamic_pos.push(self.dynamic.len() as u32);
        self.dynamic.push(idx as u32);
        self.dynamic_dirty = true;
    }

    fn mark_swap_removed(&mut self, idx: usize) {
        if !self.built {
            return;
        }
        let old_len = self.part_bounds.len();
        if idx >= old_len {
            self.built = false;
            return;
        }
        let old_last = old_len - 1;
        self.remove_from_dynamic(old_last);
        let last_bounds = self.part_bounds.pop().unwrap();
        self.dynamic_pos.pop().unwrap();
        if idx < old_last {
            self.part_bounds[idx] = last_bounds;
            if self.dynamic_pos[idx] == u32::MAX {
                self.dynamic_pos[idx] = self.dynamic.len() as u32;
                self.dynamic.push(idx as u32);
            }
            self.dynamic_dirty = true;
        }
        self.removed_since_build += 1;
    }

    fn rebuild(&mut self, parts: &[ScenePart]) {
        self.built = true;
        self.rebuild_count = self.rebuild_count.wrapping_add(1);
        self.nodes.clear();
        self.order.clear();
        self.part_bounds.clear();
        self.dynamic_pos.clear();
        self.dynamic.clear();
        self.dynamic_nodes.clear();
        self.dynamic_order.clear();
        self.dynamic_aabb = None;
        self.dynamic_dirty = false;
        self.removed_since_build = 0;
        if parts.is_empty() {
            return;
        }
        self.part_bounds.reserve(parts.len());
        self.dynamic_pos.resize(parts.len(), u32::MAX);
        self.order.reserve(parts.len());
        for (i, p) in parts.iter().enumerate() {
            let b = padded_part_aabb(p);
            self.part_bounds.push(b);
            if aabb_valid(b.0, b.1) {
                self.order.push(i as u32);
            }
        }
        let n = self.order.len();
        if n == 0 {
            return;
        }
        self.nodes.reserve(n * 2);
        Self::build_node(&mut self.nodes, &mut self.order, &self.part_bounds, 0, n);
    }

    /// Moving characters repeatedly touch the same subset of a scene.
    /// Refit the old partition bottom-up while membership and quality hold.
    /// A swap removal can change the index set without changing its size.
    fn refit_dynamic(&mut self) -> bool {
        if self.dynamic_nodes.is_empty() || self.dynamic_order.len() != self.dynamic.len() {
            return false;
        }
        let nodes = &mut self.dynamic_nodes;
        let mut cost = 0.0;
        for i in (0..nodes.len()).rev() {
            let node = nodes[i];
            let start = node.first_or_right as usize;
            let (min, max) = if node.count == 0 {
                let left = nodes[i + 1];
                let right = nodes[start];
                (left.min.min(right.min), left.max.max(right.max))
            } else {
                let mut min = Vec3::splat(f32::INFINITY);
                let mut max = Vec3::splat(f32::NEG_INFINITY);
                for &slot in &self.dynamic_order[start..start + node.count as usize] {
                    let slot = slot as usize;
                    if self.dynamic_pos.get(slot).is_none_or(|&pos| pos == u32::MAX) {
                        return false;
                    }
                    let (lo, hi) = self.part_bounds[slot];
                    if !aabb_valid(lo, hi) {
                        return false;
                    }
                    min = min.min(lo);
                    max = max.max(hi);
                }
                (min, max)
            };
            nodes[i].min = min;
            nodes[i].max = max;
            cost += aabb_half_area(min, max);
        }
        // Repartition after large relative motion instead of accepting
        // progressively more overlapping nodes and slower ray queries.
        cost <= self.dynamic_build_cost * 1.5
    }

    fn refresh_dynamic(&mut self) {
        self.dynamic_dirty = false;
        if self.dynamic.len() > BVH_DYNAMIC_MINI_THRESHOLD && self.refit_dynamic() {
            return;
        }
        self.dynamic_nodes.clear();
        self.dynamic_order.clear();
        self.dynamic_aabb = None;
        if self.dynamic.is_empty() {
            return;
        }
        if self.dynamic.len() <= BVH_DYNAMIC_MINI_THRESHOLD {
            let mut dmin = Vec3::splat(f32::INFINITY);
            let mut dmax = Vec3::splat(f32::NEG_INFINITY);
            let mut any = false;
            for &idx in &self.dynamic {
                let (lo, hi) = self.part_bounds[idx as usize];
                if aabb_valid(lo, hi) {
                    dmin = dmin.min(lo);
                    dmax = dmax.max(hi);
                    any = true;
                }
            }
            if any {
                self.dynamic_aabb = Some((dmin, dmax));
            }
        } else {
            self.dynamic_order.reserve(self.dynamic.len());
            for &idx in &self.dynamic {
                let (lo, hi) = self.part_bounds[idx as usize];
                if aabb_valid(lo, hi) {
                    self.dynamic_order.push(idx);
                }
            }
            let n = self.dynamic_order.len();
            if n > 0 {
                self.dynamic_nodes.reserve(n * 2);
                Self::build_node(&mut self.dynamic_nodes, &mut self.dynamic_order, &self.part_bounds, 0, n);
                self.dynamic_build_cost = self.dynamic_nodes.iter().map(|n| aabb_half_area(n.min, n.max)).sum();
            }
        }
    }

    fn build_node(
        nodes: &mut Vec<BvhNode>,
        order: &mut [u32],
        part_bounds: &[(Vec3, Vec3)],
        start: usize,
        end: usize,
    ) -> usize {
        let node_idx = nodes.len();
        let count = end - start;
        let mut bmin = Vec3::splat(f32::INFINITY);
        let mut bmax = Vec3::splat(f32::NEG_INFINITY);
        let mut cmin = Vec3::splat(f32::INFINITY);
        let mut cmax = Vec3::splat(f32::NEG_INFINITY);
        for &idx in &order[start..end] {
            let (lo, hi) = part_bounds[idx as usize];
            bmin = bmin.min(lo);
            bmax = bmax.max(hi);
            let c = (lo + hi) * 0.5;
            cmin = cmin.min(c);
            cmax = cmax.max(c);
        }
        nodes.push(BvhNode {
            min: bmin,
            first_or_right: start as u32,
            max: bmax,
            count: count as u32,
        });
        if count <= BVH_LEAF_MAX {
            return node_idx;
        }

        // Single-pass binned SAH across all three axes simultaneously (avoids
        // 3x random passes over `part_bounds` at every tree level).
        let span = cmax - cmin;
        let active = [span.x > 1e-6, span.y > 1e-6, span.z > 1e-6];
        let scales = Vec3::new(
            if active[0] { BVH_SAH_BINS as f32 / span.x } else { 0.0 },
            if active[1] { BVH_SAH_BINS as f32 / span.y } else { 0.0 },
            if active[2] { BVH_SAH_BINS as f32 / span.z } else { 0.0 },
        );
        let mut best_cost = f32::INFINITY;
        let mut best_axis = None;
        let mut best_split = 0usize;
        if active[0] || active[1] || active[2] {
            let mut bin_min = [[Vec3::splat(f32::INFINITY); BVH_SAH_BINS]; 3];
            let mut bin_max = [[Vec3::splat(f32::NEG_INFINITY); BVH_SAH_BINS]; 3];
            let mut bin_cnt = [[0u32; BVH_SAH_BINS]; 3];
            for &idx in &order[start..end] {
                let (lo, hi) = part_bounds[idx as usize];
                let c = (lo + hi) * 0.5;
                let norm = (c - cmin) * scales;
                if active[0] {
                    let b = (norm.x as usize).min(BVH_SAH_BINS - 1);
                    bin_min[0][b] = bin_min[0][b].min(lo);
                    bin_max[0][b] = bin_max[0][b].max(hi);
                    bin_cnt[0][b] += 1;
                }
                if active[1] {
                    let b = (norm.y as usize).min(BVH_SAH_BINS - 1);
                    bin_min[1][b] = bin_min[1][b].min(lo);
                    bin_max[1][b] = bin_max[1][b].max(hi);
                    bin_cnt[1][b] += 1;
                }
                if active[2] {
                    let b = (norm.z as usize).min(BVH_SAH_BINS - 1);
                    bin_min[2][b] = bin_min[2][b].min(lo);
                    bin_max[2][b] = bin_max[2][b].max(hi);
                    bin_cnt[2][b] += 1;
                }
            }
            for axis in 0..3 {
                if !active[axis] {
                    continue;
                }
                let mut left_area = [0.0f32; BVH_SAH_BINS - 1];
                let mut left_cnt = [0u32; BVH_SAH_BINS - 1];
                let (mut lmin, mut lmax, mut lsum) =
                    (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY), 0u32);
                for i in 0..BVH_SAH_BINS - 1 {
                    if bin_cnt[axis][i] > 0 {
                        lmin = lmin.min(bin_min[axis][i]);
                        lmax = lmax.max(bin_max[axis][i]);
                        lsum += bin_cnt[axis][i];
                    }
                    left_area[i] = if lsum > 0 { aabb_half_area(lmin, lmax) } else { 0.0 };
                    left_cnt[i] = lsum;
                }
                let (mut rmin, mut rmax, mut rsum) =
                    (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY), 0u32);
                for i in (0..BVH_SAH_BINS - 1).rev() {
                    let j = i + 1;
                    if bin_cnt[axis][j] > 0 {
                        rmin = rmin.min(bin_min[axis][j]);
                        rmax = rmax.max(bin_max[axis][j]);
                        rsum += bin_cnt[axis][j];
                    }
                    if left_cnt[i] > 0 && rsum > 0 {
                        let cost = left_area[i] * left_cnt[i] as f32
                            + aabb_half_area(rmin, rmax) * rsum as f32;
                        if cost < best_cost {
                            best_cost = cost;
                            best_axis = Some(axis);
                            best_split = i + 1;
                        }
                    }
                }
            }
        }

        let mid = if let Some(axis) = best_axis {
            let span = cmax[axis] - cmin[axis];
            let scale = BVH_SAH_BINS as f32 / span;
            let mut i = start;
            let mut j = end;
            while i < j {
                let (lo, hi) = part_bounds[order[i] as usize];
                let c = 0.5 * (lo[axis] + hi[axis]);
                let b = (((c - cmin[axis]) * scale) as usize).min(BVH_SAH_BINS - 1);
                if b < best_split {
                    i += 1;
                } else {
                    j -= 1;
                    order.swap(i, j);
                }
            }
            if i == start || i == end {
                let mid = start + count / 2;
                order[start..end].select_nth_unstable_by(mid - start, |&a, &b| {
                    let ca = part_bounds[a as usize].0[axis] + part_bounds[a as usize].1[axis];
                    let cb = part_bounds[b as usize].0[axis] + part_bounds[b as usize].1[axis];
                    ca.total_cmp(&cb)
                });
                mid
            } else {
                i
            }
        } else {
            // All centroids coincide.
            if count <= 32 {
                return node_idx;
            }
            start + count / 2
        };

        nodes[node_idx].count = 0;
        let _left = Self::build_node(nodes, order, part_bounds, start, mid);
        let right = Self::build_node(nodes, order, part_bounds, mid, end);
        nodes[node_idx].first_or_right = right as u32;
        node_idx
    }
}

/// The parts to draw, kept up to date from the document's change journal so
/// only changed parts are re-read each frame.
#[derive(Default)]
pub struct Scene {
    /// Document the parts came from (0 = none yet).
    pub doc_id: u64,
    pub(crate) glass_generation: u64,
    pub parts: Vec<ScenePart>,
    /// Part → its slot in `parts` (Fx hashing: looked up per part per
    /// frame by the editor's outlines and picking; never iterated).
    pub index: rustc_hash::FxHashMap<Ref, usize>,
    /// Bounding sphere per part (centre, radius), parallel to `parts`.
    pub bounds: Vec<Vec4>,
    /// Lazily built flat AABB BVH over `parts`, invalidated on rebuild /
    /// insert / remove / transform updates.
    bvh: RefCell<PartBvhCache>,
    /// Cached conservative `(min_y, max_y)` across finite `bounds` entries,
    /// computed without triggering a full BVH rebuild.
    y_bounds: std::cell::Cell<Option<(f32, f32)>>,
    y_bounds_valid: std::cell::Cell<bool>,
    is_part: rustc_hash::FxHashMap<Ustr, bool>,
    /// Instance → parts whose look depends on it.
    owners: rustc_hash::FxHashMap<Ref, Vec<Ref>>,
    /// Instance → parts whose drawing also follows its CFrame (a subset
    /// of `owners`, `ScenePart::motion_deps`): only these are re-read when
    /// it moves.
    motion_owners: rustc_hash::FxHashMap<Ref, Vec<Ref>>,
    changes: SceneChanges,
    /// The voxel terrain needs re-meshing.
    pub terrain_dirty: bool,
    /// Some: this is the parts inside these drawn ViewportFrames (each part
    /// in its nearest ViewportFrame's layer), not the 3D world. The world
    /// leaves out everything inside a ViewportFrame: Studio draws a
    /// ViewportFrame's parts only in the frame, wherever it is (a SurfaceGui
    /// on a Workspace part too).
    vf_roots: Option<HashSet<Ref>>,
    /// Reusable scratch sets for `Scene::apply`.
    scratch_full: rustc_hash::FxHashSet<Ref>,
    scratch_moved: rustc_hash::FxHashSet<Ref>,
    scratch_restyled: rustc_hash::FxHashSet<Ref>,
    scratch_retinted: rustc_hash::FxHashSet<Ref>,
    /// Newly arriving parts whose draw extraction was deferred to stay within
    /// the per-frame `ss_part_draw` budget; drained on the next `sync`.
    deferred_full: Vec<Ref>,
    /// Last `Document::visual_pose_revision` synced into `parts` / `changes`.
    visual_pose_rev: u64,
}

/// A colour channel in linear light the way Studio's shaders take it:
/// squared (gamma 2.0).
pub fn srgb_to_linear(c: u8) -> f32 {
    (c as f32 / 255.0).powi(2)
}

fn color_of(v: Option<Variant>) -> Option<[u8; 3]> {
    match v? {
        Variant::Color3uint8(c) => Some([c.r, c.g, c.b]),
        Variant::Color3(c) => {
            let c: rbx_dom_weak::types::Color3uint8 = c.into();
            Some([c.r, c.g, c.b])
        }
        Variant::BrickColor(b) => {
            let c = b.to_color3uint8();
            Some([c.r, c.g, c.b])
        }
        _ => None,
    }
}

// The property readers are core's (`doc`): physics reads them too.
pub use rustudio_core::doc::{f32_of, vec3_of, xform_of};

impl Scene {
    pub fn is_part_class(&mut self, class: Ustr) -> bool {
        *self
            .is_part
            .entry(class)
            .or_insert_with(|| doc::is_a(&class, "BasePart") && class != "Terrain")
    }

    fn root(doc: &Document) -> Option<Ref> {
        match doc.kind {
            DocKind::Place => doc.workspace(),
            DocKind::Model => Some(doc.dom.root_ref()),
        }
    }

    /// A scene of the parts inside the given ViewportFrames (see `vf_roots`).
    pub fn viewport_frames() -> Self {
        Scene { vf_roots: Some(HashSet::new()), ..Default::default() }
    }

    /// The ViewportFrames drawn (a ViewportFrame scene only): parts of
    /// frames no longer drawn go, those of new ones come in.
    pub fn has_viewport_frames(&self) -> bool {
        self.vf_roots.as_ref().is_some_and(|r| !r.is_empty()) || !self.parts.is_empty()
    }

    pub fn set_viewport_frames(&mut self, doc: &Document, roots: &HashSet<Ref>) {
        let Some(old) = self.vf_roots.as_ref() else { return };
        if old == roots {
            return;
        }
        let gone: Vec<Ref> = old.difference(roots).copied().collect();
        let added: Vec<Ref> = roots.difference(old).copied().collect();
        self.vf_roots = Some(roots.clone());
        if self.doc_id != doc.id {
            // (the next sync rebuilds)
            return;
        }
        let drop: Vec<Ref> = self.parts.iter().filter(|p| p.layer.is_some_and(|l| gone.contains(&l))).map(|p| p.r).collect();
        for r in drop {
            if self.remove(r) {
                self.changes.removed.push(r);
            }
        }
        for vf in added {
            // GUI roots come from the previous frame. A frame may already
            // have been deleted or moved out of this document.
            if !doc.exists(vf) {
                continue;
            }
            let refs: Vec<Ref> = doc.dom.descendants_of(vf).map(|i| i.referent()).collect();
            for r in refs {
                self.add(doc, r);
            }
        }
    }

    /// Whether a part whose parent is `parent` belongs in this scene.
    fn membership_of_parent(&self, doc: &Document, root: Option<Ref>, parent: Ref) -> Option<Option<Ref>> {
        let mut vf = None;
        let mut in_root = false;
        let mut cur = parent;
        while let Some(i) = doc.dom.get_by_ref(cur) {
            if vf.is_none() && i.class == "ViewportFrame" {
                vf = Some(cur);
                if self.vf_roots.is_some() {
                    break;
                }
            }
            if Some(cur) == root {
                in_root = true;
                break;
            }
            cur = i.parent();
        }
        match (&self.vf_roots, vf) {
            (Some(roots), Some(v)) if roots.contains(&v) => Some(Some(v)),
            (None, None) if in_root => Some(None),
            _ => None,
        }
    }

    /// Whether `r` (a part) is in this scene: Some(layer) (None = the 3D
    /// world, Some(frame) = in that ViewportFrame), or None.
    fn membership(&self, doc: &Document, root: Option<Ref>, r: Ref) -> Option<Option<Ref>> {
        let parent = doc.dom.get_by_ref(r)?.parent();
        self.membership_of_parent(doc, root, parent)
    }

    /// Reads part `r` in if it belongs here (rebuild / new frame).
    fn add(&mut self, doc: &Document, r: Ref) {
        let Some(inst) = doc.dom.get_by_ref(r) else { return };
        if !self.is_part_class(inst.class) {
            return;
        }
        let root = Self::root(doc);
        let Some(layer) = self.membership(doc, root, r) else { return };
        if let Some(mut p) = part_draw(doc, inst) {
            p.layer = layer;
            self.insert(p);
            self.changes.changed.push(r);
        }
    }

    /// Brings the part list up to date with the document.
    pub fn sync(&mut self, doc: &mut Document) {
        // A ViewportFrame scene with no frame drawn reads no marks (it
        // rebuilds from scratch when a frame comes back).
        if self.vf_roots.as_ref().is_some_and(|r| r.is_empty()) && self.parts.is_empty() {
            self.doc_id = 0;
            return;
        }
        let marks = doc.marks_for(if self.vf_roots.is_some() { doc::Reader::VfScene } else { doc::Reader::Scene });
        let marks = if self.doc_id != doc.id {
            doc::Marks::All
        } else {
            marks
        };
        match marks {
            doc::Marks::All => self.rebuild(doc),
            doc::Marks::Some(m) if m.is_empty() && self.deferred_full.is_empty() => {}
            doc::Marks::Some(m) => self.apply(doc, &m),
        }
        if self.visual_pose_rev != doc.visual_pose_revision {
            self.apply_visual_poses(doc);
        }
    }

    /// Applies transient Edit-mode visual pose updates (`Document::visual_part_cframes`
    /// and `visual_facs`) directly to local render transforms without touching
    /// serialized DOM `BasePart.CFrame` or Team Create.
    fn apply_visual_poses(&mut self, doc: &Document) {
        let mut moved = std::mem::take(&mut self.scratch_moved);
        moved.clear();
        let mut reposed: rustc_hash::FxHashSet<Ref> = Default::default();
        match doc.visual_pose_dirty_since(self.visual_pose_rev) {
            Some(refs) => {
                for r in refs {
                    if self.index.contains_key(&r) {
                        moved.insert(r);
                    }
                    if let Some(owners) = self.motion_owners.get(&r) {
                        reposed.extend(owners.iter().copied());
                    } else if let Some(owners) = self.owners.get(&r) {
                        if doc.class_of(r).is_some_and(|c| c == "FaceControls") {
                            reposed.extend(owners.iter().copied());
                        }
                    }
                }
            }
            None => {
                for p in &self.parts {
                    if let Some(xf) = xform_of(doc, p.r) {
                        if !p.xf.pos.abs_diff_eq(xf.pos, 1e-6)
                            || !p.xf.rot.abs_diff_eq(xf.rot, 1e-5)
                        {
                            moved.insert(p.r);
                        }
                    }
                    if p.skinned {
                        reposed.insert(p.r);
                    }
                }
            }
        }
        for r in moved.drain() {
            let (Some(&i), Some(xf)) = (self.index.get(&r), xform_of(doc, r)) else {
                continue;
            };
            let p = &mut self.parts[i];
            p.xf = xf;
            p.draw.xf = Xform {
                pos: xf.pos + xf.rot * p.draw_offset,
                rot: xf.rot * p.draw_rot,
            };
            if let Some(lp) = &mut p.light {
                *lp = crate::lightgrid::Prim::new(lp.kind, lp.size, &xf, lp.transparency);
            }
            if p.skinned {
                reposed.insert(r);
            }
            let old_b = self.bounds[i];
            let new_b = bound_of(p);
            self.bounds[i] = new_b;
            self.update_y_bounds(old_b, new_b);
            self.bvh.get_mut().mark_updated(i, &self.parts[i]);
            self.changes.moved.push(r);
        }
        for r in reposed {
            if self.index.contains_key(&r) {
                self.changes.reposed.push(r);
            }
        }
        self.scratch_moved = moved;
        self.visual_pose_rev = doc.visual_pose_revision;
    }

    /// Updates a part's resolved draw bounds (e.g. after a live EditableMesh
    /// vertex edit changes its bounding box) so picking and culling BVHs stay
    /// aligned with the rendered geometry.
    pub fn update_draw_bounds(&mut self, r: Ref, draw_offset: Vec3, draw_size: Vec3) {
        let Some(&i) = self.index.get(&r) else {
            return;
        };
        let p = &mut self.parts[i];
        if p.draw_offset.abs_diff_eq(draw_offset, 1e-5) && p.draw.size.abs_diff_eq(draw_size, 1e-5) {
            return;
        }
        p.draw_offset = draw_offset;
        p.draw.size = draw_size;
        p.draw.xf = Xform {
            pos: p.xf.pos + p.xf.rot * draw_offset,
            rot: p.xf.rot * p.draw_rot,
        };
        let old_b = self.bounds[i];
        let new_b = bound_of(p);
        self.bounds[i] = new_b;
        self.update_y_bounds(old_b, new_b);
        self.bvh.get_mut().mark_updated(i, &self.parts[i]);
    }

    /// Parts removed since `take_changes`, without taking them.
    pub fn peek_removed(&self) -> Vec<Ref> {
        self.changes.removed.clone()
    }

    /// Changes since the last call.
    pub fn take_changes(&mut self) -> SceneChanges {
        std::mem::take(&mut self.changes)
    }

    /// True when a streaming burst deferred new part builds to the next frame.
    pub fn has_deferred_sync(&self) -> bool {
        !self.deferred_full.is_empty()
    }

    fn invalidate_bvh(&mut self) {
        self.bvh.get_mut().mark_dirty();
    }

    #[cfg(test)]
    pub fn bvh_rebuild_count(&self) -> u64 {
        self.bvh.borrow().rebuild_count
    }

    fn ensure_bvh(&self) {
        let mut bvh = self.bvh.borrow_mut();
        if bvh.built && bvh.part_bounds.len() < self.parts.len() {
            for idx in bvh.part_bounds.len()..self.parts.len() {
                bvh.mark_pushed(idx, &self.parts[idx]);
            }
        }
        let full_rebuild = !bvh.built
            || bvh.part_bounds.len() != self.parts.len()
            || bvh.dynamic.len() > (self.parts.len() / 2).max(8192)
            || bvh.removed_since_build > (self.parts.len() / 2).max(4096);
        if full_rebuild {
            let _scope = rustudio_core::bench::scope("scene_bvh_rebuild");
            bvh.rebuild(&self.parts);
        } else if bvh.dynamic_dirty {
            bvh.refresh_dynamic();
        }
    }

    fn traverse_ray_tree(
        &self,
        nodes: &[BvhNode],
        order: &[u32],
        part_bounds: &[(Vec3, Vec3)],
        dynamic_pos: Option<&[u32]>,
        origin: Vec3,
        inv_dir: Vec3,
        cur_max_t: &mut f32,
        visit: &mut impl FnMut(usize, &ScenePart, f32) -> f32,
    ) {
        if nodes.is_empty() {
            return;
        }
        let Some(root_t) = ray_aabb_t(origin, inv_dir, nodes[0].min, nodes[0].max, *cur_max_t) else {
            return;
        };
        let mut stack = [(0u32, 0.0f32); 128];
        let mut sp = 0usize;
        let mut overflow: Vec<(u32, f32)> = Vec::new();
        stack[sp] = (0, root_t);
        sp += 1;

        while sp > 0 || !overflow.is_empty() {
            let (node_idx, node_t) = if let Some(item) = overflow.pop() {
                item
            } else {
                sp -= 1;
                stack[sp]
            };
            if node_t > *cur_max_t {
                continue;
            }
            let node = nodes[node_idx as usize];
            if node.count > 0 {
                let start = node.first_or_right as usize;
                let end = start + node.count as usize;
                for &part_idx in &order[start..end] {
                    let i = part_idx as usize;
                    if let Some(dpos) = dynamic_pos {
                        if i >= part_bounds.len() || dpos[i] != u32::MAX {
                            continue;
                        }
                    }
                    let (lo, hi) = part_bounds[i];
                    if ray_aabb_t(origin, inv_dir, lo, hi, *cur_max_t).is_some() {
                        let next = visit(i, &self.parts[i], *cur_max_t);
                        if next < *cur_max_t {
                            *cur_max_t = next;
                        }
                    }
                }
            } else {
                let left_idx = node_idx + 1;
                let right_idx = node.first_or_right;
                let left = nodes[left_idx as usize];
                let right = nodes[right_idx as usize];
                let lt = ray_aabb_t(origin, inv_dir, left.min, left.max, *cur_max_t);
                let rt = ray_aabb_t(origin, inv_dir, right.min, right.max, *cur_max_t);
                let mut push = |item: (u32, f32)| {
                    if sp < stack.len() {
                        stack[sp] = item;
                        sp += 1;
                    } else {
                        overflow.push(item);
                    }
                };
                match (lt, rt) {
                    (Some(lt), Some(rt)) => {
                        if lt <= rt {
                            push((right_idx, rt));
                            push((left_idx, lt));
                        } else {
                            push((left_idx, lt));
                            push((right_idx, rt));
                        }
                    }
                    (Some(lt), None) => push((left_idx, lt)),
                    (None, Some(rt)) => push((right_idx, rt)),
                    (None, None) => {}
                }
            }
        }
    }

    fn traverse_aabb_tree(
        &self,
        nodes: &[BvhNode],
        order: &[u32],
        part_bounds: &[(Vec3, Vec3)],
        dynamic_pos: Option<&[u32]>,
        aabb_hits: &mut impl FnMut(Vec3, Vec3) -> bool,
        visit: &mut impl FnMut(usize, &ScenePart) -> bool,
    ) -> bool {
        if nodes.is_empty() || !aabb_hits(nodes[0].min, nodes[0].max) {
            return true;
        }
        let mut stack = [0u32; 128];
        let mut sp = 0usize;
        let mut overflow: Vec<u32> = Vec::new();
        stack[sp] = 0;
        sp += 1;

        while sp > 0 || !overflow.is_empty() {
            let node_idx = if let Some(item) = overflow.pop() {
                item
            } else {
                sp -= 1;
                stack[sp]
            };
            let node = nodes[node_idx as usize];
            if node.count > 0 {
                let start = node.first_or_right as usize;
                let end = start + node.count as usize;
                for &part_idx in &order[start..end] {
                    let i = part_idx as usize;
                    if let Some(dpos) = dynamic_pos {
                        if i >= part_bounds.len() || dpos[i] != u32::MAX {
                            continue;
                        }
                    }
                    let (lo, hi) = part_bounds[i];
                    if aabb_hits(lo, hi) && !visit(i, &self.parts[i]) {
                        return false;
                    }
                }
            } else {
                let left_idx = node_idx + 1;
                let right_idx = node.first_or_right;
                let left = nodes[left_idx as usize];
                let right = nodes[right_idx as usize];
                let mut push = |item: u32| {
                    if sp < stack.len() {
                        stack[sp] = item;
                        sp += 1;
                    } else {
                        overflow.push(item);
                    }
                };
                if aabb_hits(right.min, right.max) {
                    push(right_idx);
                }
                if aabb_hits(left.min, left.max) {
                    push(left_idx);
                }
            }
        }
        true
    }

    /// Visits parts whose world-space AABB intersects the ray `origin + dir * t`
    /// for `t in [0, max_t]`, traversing BVH children front-to-back and pruning
    /// nodes beyond the tightest `max_t` returned by `visit`.
    pub fn raycast_candidates(
        &self,
        origin: Vec3,
        dir: Vec3,
        max_t: f32,
        mut visit: impl FnMut(usize, &ScenePart, f32) -> f32,
    ) {
        if self.parts.is_empty()
            || !origin.is_finite()
            || !dir.is_finite()
            || dir == Vec3::ZERO
            || !(max_t >= 0.0)
        {
            return;
        }
        self.ensure_bvh();
        let bvh = self.bvh.borrow();
        let inv_dir = Vec3::new(1.0 / dir.x, 1.0 / dir.y, 1.0 / dir.z);
        let mut cur_max_t = max_t;

        // 1. Dynamic overlay (moved / inserted / swapped parts since last full build).
        if !bvh.dynamic_nodes.is_empty() {
            self.traverse_ray_tree(
                &bvh.dynamic_nodes,
                &bvh.dynamic_order,
                &bvh.part_bounds,
                None,
                origin,
                inv_dir,
                &mut cur_max_t,
                &mut visit,
            );
        } else if let Some((dmin, dmax)) = bvh.dynamic_aabb {
            if ray_aabb_t(origin, inv_dir, dmin, dmax, cur_max_t).is_some() {
                for &part_idx in &bvh.dynamic {
                    let i = part_idx as usize;
                    let (lo, hi) = bvh.part_bounds[i];
                    if aabb_valid(lo, hi) && ray_aabb_t(origin, inv_dir, lo, hi, cur_max_t).is_some() {
                        let next = visit(i, &self.parts[i], cur_max_t);
                        if next < cur_max_t {
                            cur_max_t = next;
                        }
                    }
                }
            }
        }

        // 2. Static BVH (skipping any parts currently served by `dynamic` or removed).
        self.traverse_ray_tree(
            &bvh.nodes,
            &bvh.order,
            &bvh.part_bounds,
            Some(&bvh.dynamic_pos),
            origin,
            inv_dir,
            &mut cur_max_t,
            &mut visit,
        );
    }

    /// Visits every finite part whose world-space AABB satisfies `aabb_hits(lo, hi)`,
    /// pruning any BVH subtree whose node AABB fails `aabb_hits`. Returning `false`
    /// from `visit` stops traversal early.
    ///
    /// Note: `aabb_hits` must be monotone with respect to AABB containment (if it is
    /// true for a box `B`, it must also be true for any box `A` containing `B`).
    pub fn query_aabb_pred(
        &self,
        mut aabb_hits: impl FnMut(Vec3, Vec3) -> bool,
        mut visit: impl FnMut(usize, &ScenePart) -> bool,
    ) {
        if self.parts.is_empty() {
            return;
        }
        self.ensure_bvh();
        let bvh = self.bvh.borrow();

        if !bvh.dynamic_nodes.is_empty() {
            if !self.traverse_aabb_tree(
                &bvh.dynamic_nodes,
                &bvh.dynamic_order,
                &bvh.part_bounds,
                None,
                &mut aabb_hits,
                &mut visit,
            ) {
                return;
            }
        } else if let Some((dmin, dmax)) = bvh.dynamic_aabb {
            if aabb_hits(dmin, dmax) {
                for &part_idx in &bvh.dynamic {
                    let i = part_idx as usize;
                    let (lo, hi) = bvh.part_bounds[i];
                    if aabb_valid(lo, hi) && aabb_hits(lo, hi) && !visit(i, &self.parts[i]) {
                        return;
                    }
                }
            }
        }

        self.traverse_aabb_tree(
            &bvh.nodes,
            &bvh.order,
            &bvh.part_bounds,
            Some(&bvh.dynamic_pos),
            &mut aabb_hits,
            &mut visit,
        );
    }

    /// Visits every finite part whose world-space AABB overlaps `[min, max]`.
    /// Returning `false` from `visit` stops traversal early.
    pub fn query_aabb(
        &self,
        min: Vec3,
        max: Vec3,
        visit: impl FnMut(usize, &ScenePart) -> bool,
    ) {
        if self.parts.is_empty()
            || !min.is_finite()
            || !max.is_finite()
            || min.x > max.x
            || min.y > max.y
            || min.z > max.z
        {
            return;
        }
        self.query_aabb_pred(|lo, hi| aabb_overlaps(min, max, lo, hi), visit);
    }

    /// Conservative world-space vertical span `(min_y, max_y)` of all finite
    /// parts in `self`, cached directly from `bounds` without triggering a
    /// full BVH rebuild on streaming insertions/removals.
    pub fn world_y_bounds(&self) -> Option<(f32, f32)> {
        if self.parts.is_empty() {
            return None;
        }
        if self.y_bounds_valid.get() {
            return self.y_bounds.get();
        }
        let (mut lo_y, mut hi_y) = (f32::INFINITY, f32::NEG_INFINITY);
        for &b in &self.bounds {
            if b.y.is_finite() && b.w.is_finite() && b.w >= 0.0 {
                lo_y = lo_y.min(b.y - b.w);
                hi_y = hi_y.max(b.y + b.w);
            }
        }
        let res = (lo_y <= hi_y).then_some((lo_y, hi_y));
        self.y_bounds.set(res);
        self.y_bounds_valid.set(true);
        res
    }

    #[inline]
    fn extend_y_bounds(&self, b: Vec4) {
        if !self.y_bounds_valid.get() {
            return;
        }
        if b.y.is_finite() && b.w.is_finite() && b.w >= 0.0 {
            let (lo, hi) = (b.y - b.w, b.y + b.w);
            let next = match self.y_bounds.get() {
                Some((cur_lo, cur_hi)) => Some((cur_lo.min(lo), cur_hi.max(hi))),
                None => Some((lo, hi)),
            };
            self.y_bounds.set(next);
        }
    }

    #[inline]
    fn update_y_bounds(&self, old: Vec4, new: Vec4) {
        if !self.y_bounds_valid.get() {
            return;
        }
        if let Some((cur_lo, cur_hi)) = self.y_bounds.get() {
            if old.y.is_finite() && old.w.is_finite() && old.w >= 0.0 {
                if old.y - old.w <= cur_lo + 1e-3 || old.y + old.w >= cur_hi - 1e-3 {
                    self.y_bounds_valid.set(false);
                    return;
                }
            }
        }
        self.extend_y_bounds(new);
    }

    fn rebuild(&mut self, doc: &Document) {
        crate::skin::rig_changed();
        self.doc_id = doc.id;
        self.visual_pose_rev = doc.visual_pose_revision;
        self.glass_generation = self.glass_generation.wrapping_add(1);
        self.parts.clear();
        self.index.clear();
        self.bounds.clear();
        self.deferred_full.clear();
        self.y_bounds_valid.set(false);
        self.invalidate_bvh();
        self.owners.clear();
        self.motion_owners.clear();
        self.changes = SceneChanges {
            full: true,
            ..Default::default()
        };
        self.terrain_dirty = self.vf_roots.is_none();
        let ms_cache = MaterialServiceCache::build(doc);
        let is_vf_scene = self.vf_roots.is_some();
        let roots: Vec<(Ref, Option<Ref>)> = match &self.vf_roots {
            Some(v) => v.iter().copied().filter(|r| doc.exists(*r)).map(|r| (r, Some(r))).collect(),
            None => Self::root(doc).into_iter().map(|r| (r, None)).collect(),
        };
        // Single top-down DFS: prunes ViewportFrame subtrees (for the world scene)
        // and computes `parent_has_humanoid` once per container instead of
        // scanning sibling lists per part (O(N^2) on large folders).
        let mut stack: Vec<(Ref, Option<Ref>, bool)> = Vec::with_capacity(256);
        for (root, layer) in roots {
            let root_has_hum = doc.dom.get_by_ref(root).is_some_and(|i| {
                i.children()
                    .iter()
                    .any(|c| doc.dom.get_by_ref(*c).is_some_and(|ch| ch.class == "Humanoid"))
            });
            if let Some(inst) = doc.dom.get_by_ref(root) {
                for &child in inst.children().iter().rev() {
                    stack.push((child, layer, root_has_hum));
                }
            }
            while let Some((r, cur_layer, parent_has_hum)) = stack.pop() {
                let Some(inst) = doc.dom.get_by_ref(r) else { continue };
                if inst.class == "ViewportFrame" {
                    if !is_vf_scene {
                        continue;
                    }
                    // Nested ViewportFrames belong to their own layer if tracked.
                    if cur_layer != Some(r) {
                        continue;
                    }
                }
                if self.is_part_class(inst.class) {
                    if let Some(mut p) = part_draw_with_ctx(doc, inst, Some(parent_has_hum), Some(&ms_cache)) {
                        p.layer = cur_layer;
                        self.insert_rebuild(p);
                    }
                }
                let kids = inst.children();
                if !kids.is_empty() {
                    let has_hum = kids
                        .iter()
                        .any(|c| doc.dom.get_by_ref(*c).is_some_and(|ch| ch.class == "Humanoid"));
                    for &c in kids.iter().rev() {
                        stack.push((c, cur_layer, has_hum));
                    }
                }
            }
        }
        // (a rebuild hands over everything as `full`)
        self.changes.changed.clear();
    }

    /// Fast-path insertion during `rebuild` (no duplicate checks needed in `index`
    /// and skips per-part `invalidate_bvh` since `rebuild` invalidates once).
    fn insert_rebuild(&mut self, p: ScenePart) {
        for (deps, owners) in [(&p.deps, &mut self.owners), (&p.motion_deps, &mut self.motion_owners)] {
            for d in deps {
                let o = owners.entry(*d).or_default();
                if !o.contains(&p.r) {
                    o.push(p.r);
                }
            }
        }
        let b = bound_of(&p);
        let idx = self.parts.len();
        self.index.insert(p.r, idx);
        self.parts.push(p);
        self.bounds.push(b);
    }
}

/// Output of [`Scene::rekey_and_diff`]: surviving `old_ref -> new_ref` map for
/// `Renderer::rekey_items` / `DrawCache::rekey`, plus live world lights and
/// effects collected in the same single DFS pass.
pub struct RekeyResult {
    pub surviving: rustc_hash::FxHashMap<Ref, Ref>,
    pub lights: Vec<Ref>,
    pub effects: Vec<Ref>,
    pub removed_any: bool,
    pub changed_any: bool,
    pub moved_any: bool,
}

impl Scene {
    /// Seamlessly transitions this world `Scene` from `old_doc` to `new_doc`
    /// using `old_to_new` (`old_ref -> new_ref`), preserving unchanged
    /// `ScenePart`s in place and emitting only incremental `SceneChanges`
    /// (`changed` / `moved`) for parts that were added or actually modified.
    ///
    /// Returns `Some(RekeyResult)` on success, or `None` if the caller should
    /// fall back to a normal full rebuild.
    pub fn rekey_and_diff(
        &mut self,
        old_doc: &Document,
        new_doc: &mut Document,
        old_to_new: &rustc_hash::FxHashMap<Ref, Ref>,
    ) -> Option<RekeyResult> {
        if self.vf_roots.is_some() || self.parts.is_empty() || old_to_new.is_empty() {
            return None;
        }
        let old_root = Self::root(old_doc)?;
        let new_root = Self::root(new_doc)?;
        // If MaterialService changed between old_doc and new_doc, fall back to full rebuild.
        let old_ms = old_doc.find_child(old_doc.dom.root_ref(), "MaterialService");
        let new_ms = new_doc.find_child(new_doc.dom.root_ref(), "MaterialService");
        let ms_unchanged = match (old_ms, new_ms) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                old_doc.dom.get_by_ref(a).zip(new_doc.dom.get_by_ref(b)).is_some_and(|(ia, ib)| {
                    ia.properties.ptr_eq(&ib.properties) && ia.children().len() == ib.children().len()
                })
            }
            _ => false,
        };
        if !ms_unchanged && use_2022_materials(old_doc) != use_2022_materials(new_doc) {
            return None;
        }

        let _ = new_doc.marks_for(doc::Reader::Scene);
        self.doc_id = new_doc.id;
        self.visual_pose_rev = new_doc.visual_pose_revision;
        crate::skin::rig_changed();

        // Check whether Terrain changed; avoid re-hashing SmoothGrid if untouched.
        let old_terrain = old_doc.find_child(old_root, "Terrain");
        let new_terrain = new_doc.find_child(new_root, "Terrain");
        self.terrain_dirty = match (old_terrain, new_terrain) {
            (None, None) => false,
            (Some(a), Some(b)) => !old_doc
                .dom
                .get_by_ref(a)
                .zip(new_doc.dom.get_by_ref(b))
                .is_some_and(|(ia, ib)| ia.properties.ptr_eq(&ib.properties)),
            _ => true,
        };

        // 1. Single top-down DFS of `new_root` to collect all live world parts,
        //    lights, and effects (skipping ViewportFrames).
        let mut new_parts_info: rustc_hash::FxHashMap<Ref, bool> =
            rustc_hash::FxHashMap::with_capacity_and_hasher(self.parts.len() + 64, Default::default());
        let mut new_order: Vec<(Ref, bool)> = Vec::with_capacity(self.parts.len() + 64);
        let mut live_lights: Vec<Ref> = Vec::new();
        let mut live_effects: Vec<Ref> = Vec::new();
        {
            let mut stack: Vec<(Ref, bool)> = Vec::with_capacity(256);
            let root_has_hum = new_doc.dom.get_by_ref(new_root).is_some_and(|i| {
                i.children()
                    .iter()
                    .any(|c| new_doc.dom.get_by_ref(*c).is_some_and(|ch| ch.class == "Humanoid"))
            });
            if let Some(inst) = new_doc.dom.get_by_ref(new_root) {
                for &c in inst.children().iter().rev() {
                    stack.push((c, root_has_hum));
                }
            }
            while let Some((r, parent_has_hum)) = stack.pop() {
                let Some(inst) = new_doc.dom.get_by_ref(r) else { continue };
                let cls = inst.class.as_str();
                if cls == "ViewportFrame" {
                    continue;
                }
                if self.is_part_class(inst.class) {
                    new_parts_info.insert(r, parent_has_hum);
                    new_order.push((r, parent_has_hum));
                } else if matches!(cls, "PointLight" | "SpotLight" | "SurfaceLight") {
                    live_lights.push(r);
                } else if crate::effects::is_effect_class(cls) {
                    live_effects.push(r);
                }
                let kids = inst.children();
                if !kids.is_empty() {
                    let has_hum = kids
                        .iter()
                        .any(|c| new_doc.dom.get_by_ref(*c).is_some_and(|ch| ch.class == "Humanoid"));
                    for &c in kids.iter().rev() {
                        stack.push((c, has_hum));
                    }
                }
            }
        }

        let ms_cache = MaterialServiceCache::build(new_doc);
        let old_parts = std::mem::take(&mut self.parts);
        let old_bounds = std::mem::take(&mut self.bounds);
        self.y_bounds_valid.set(false);
        self.index.clear();
        self.owners.clear();
        self.motion_owners.clear();
        self.changes = SceneChanges::default();
        self.parts.reserve(new_parts_info.len());
        self.bounds.reserve(new_parts_info.len());
        self.index.reserve(new_parts_info.len());

        let old_part_count = old_parts.len();
        let mut surviving: rustc_hash::FxHashMap<Ref, Ref> =
            rustc_hash::FxHashMap::with_capacity_and_hasher(old_part_count, Default::default());
        let mut seen_new: rustc_hash::FxHashSet<Ref> =
            rustc_hash::FxHashSet::with_capacity_and_hasher(new_parts_info.len(), Default::default());

        let children_unchanged = |oi: &Instance, ni: &Instance| -> bool {
            let oc = oi.children();
            let nc = ni.children();
            if oc.len() != nc.len() {
                return false;
            }
            for (&a, &b) in oc.iter().zip(nc.iter()) {
                if old_to_new.get(&a) != Some(&b) {
                    return false;
                }
                let Some(ia) = old_doc.dom.get_by_ref(a) else { return false };
                if Self::affects_parent_draw(ia.class.as_str()) {
                    let Some(ib) = new_doc.dom.get_by_ref(b) else { return false };
                    if ia.class != ib.class || !ia.properties.ptr_eq(&ib.properties) {
                        return false;
                    }
                }
            }
            true
        };

        let deps_unchanged = |deps: &[Ref]| -> bool {
            for &d in deps {
                let Some(&nd) = old_to_new.get(&d) else { return false };
                let (Some(ia), Some(ib)) = (old_doc.dom.get_by_ref(d), new_doc.dom.get_by_ref(nd)) else {
                    return false;
                };
                if ia.class != ib.class || !ia.properties.ptr_eq(&ib.properties) {
                    return false;
                }
            }
            true
        };

        let cframe_key = rustudio_core::ukey!("CFrame");
        for (mut sp, old_bound) in old_parts.into_iter().zip(old_bounds) {
            let old_r = sp.r;
            let Some(&new_r) = old_to_new.get(&old_r) else {
                continue;
            };
            let Some(&parent_has_hum) = new_parts_info.get(&new_r) else {
                continue;
            };
            let (Some(oi), Some(ni)) = (old_doc.dom.get_by_ref(old_r), new_doc.dom.get_by_ref(new_r)) else {
                continue;
            };

            let humanoid_unchanged = if is_humanoid_affected_part(new_doc, ni) {
                let old_had_hum = sp
                    .deps
                    .iter()
                    .any(|d| old_doc.class_of(*d).is_some_and(|c| c == "Humanoid"));
                old_had_hum == parent_has_hum
            } else {
                true
            };
            let same_identity = oi.class == ni.class
                && oi.name == ni.name
                && humanoid_unchanged
                && children_unchanged(oi, ni)
                && deps_unchanged(&sp.deps);
            let fast_identical = same_identity
                && (oi.properties.ptr_eq(&ni.properties)
                    || (oi.properties.same_except_key(&ni.properties, cframe_key)
                        && match ni.properties.get(&cframe_key) {
                            Some(Variant::CFrame(cf)) => {
                                let new_xf = Xform::from_cframe(cf).orthonormalized();
                                sp.xf.pos.abs_diff_eq(new_xf.pos, 1e-3)
                                    && sp.xf.rot.abs_diff_eq(new_xf.rot, 1e-3)
                            }
                            _ => false,
                        }));

            if fast_identical {
                if !sp.motion_deps.is_empty() && !deps_unchanged(&sp.motion_deps) {
                    self.changes.reposed.push(new_r);
                }
                sp.r = new_r;
                for d in &mut sp.deps {
                    if let Some(&nd) = old_to_new.get(d) {
                        *d = nd;
                    }
                }
                for d in &mut sp.motion_deps {
                    if let Some(&nd) = old_to_new.get(d) {
                        *d = nd;
                    }
                }
                surviving.insert(old_r, new_r);
                seen_new.insert(new_r);
                let idx = self.parts.len();
                self.index.insert(new_r, idx);
                self.parts.push(sp);
                self.bounds.push(old_bound);
                continue;
            }

            // Re-read the part from `new_doc` and check if it is visually identical
            // (e.g. rotated part with wire CFrame quantization or non-visual prop diff).
            let Some(mut fresh) = part_draw_with_ctx(new_doc, ni, Some(parent_has_hum), Some(&ms_cache)) else {
                continue;
            };
            fresh.layer = None;
            let same_look = scene_part_same_visual(&sp, &fresh);
            surviving.insert(old_r, new_r);
            seen_new.insert(new_r);
            if same_look {
                let pos_same = sp.xf.pos.abs_diff_eq(fresh.xf.pos, 1e-3);
                let rot_same = sp.xf.rot.abs_diff_eq(fresh.xf.rot, 1e-3);
                if !pos_same || !rot_same {
                    self.changes.moved.push(new_r);
                }
            } else {
                self.changes.changed.push(new_r);
            }
            let b = bound_of(&fresh);
            let idx = self.parts.len();
            self.index.insert(new_r, idx);
            self.parts.push(fresh);
            self.bounds.push(b);
        }

        // 2. Add any brand-new parts in `new_doc` that weren't in `old_doc`.
        for (nr, parent_has_hum) in new_order {
            if seen_new.contains(&nr) {
                continue;
            }
            let Some(ni) = new_doc.dom.get_by_ref(nr) else { continue };
            if let Some(mut p) = part_draw_with_ctx(new_doc, ni, Some(parent_has_hum), Some(&ms_cache)) {
                p.layer = None;
                self.changes.changed.push(nr);
                let b = bound_of(&p);
                let idx = self.parts.len();
                self.index.insert(nr, idx);
                self.parts.push(p);
                self.bounds.push(b);
            }
        }

        // 3. Rebuild dependency reverse-maps (98%+ of parts have empty deps).
        for p in &self.parts {
            for d in &p.deps {
                let o = self.owners.entry(*d).or_default();
                if !o.contains(&p.r) {
                    o.push(p.r);
                }
            }
            for d in &p.motion_deps {
                let o = self.motion_owners.entry(*d).or_default();
                if !o.contains(&p.r) {
                    o.push(p.r);
                }
            }
        }
        self.deferred_full.clear();
        self.glass_generation = self.glass_generation.wrapping_add(1);
        self.invalidate_bvh();
        let removed_any = surviving.len() < old_part_count;
        let changed_any = !self.changes.changed.is_empty()
            || !self.changes.removed.is_empty()
            || !self.changes.reposed.is_empty();
        let moved_any = !self.changes.moved.is_empty();
        if std::env::var_os("RUSTUDIO_ITEMS_DIAG").is_some() {
            eprintln!(
                "REKEY old={} new={} surviving={} changed={} moved={} reposed={}",
                old_part_count,
                self.parts.len(),
                surviving.len(),
                self.changes.changed.len(),
                self.changes.moved.len(),
                self.changes.reposed.len(),
            );
        }
        Some(RekeyResult {
            surviving,
            lights: live_lights,
            effects: live_effects,
            removed_any,
            changed_any,
            moved_any,
        })
    }
}

impl Scene {

    fn insert(&mut self, p: ScenePart) {
        let r = p.r;
        let b = bound_of(&p);
        match self.index.get(&r).copied() {
            Some(i) => {
                if glass_alpha(self.parts[i].draw.alpha) != glass_alpha(p.draw.alpha) {
                    self.glass_generation = self.glass_generation.wrapping_add(1);
                }
                let old = std::mem::replace(&mut self.parts[i], p);
                for &d in &old.deps {
                    if !self.parts[i].deps.contains(&d) {
                        detach_owner(&mut self.owners, d, r);
                    }
                }
                for &d in &old.motion_deps {
                    if !self.parts[i].motion_deps.contains(&d) {
                        detach_owner(&mut self.motion_owners, d, r);
                    }
                }
                for (deps, owners) in [
                    (&self.parts[i].deps, &mut self.owners),
                    (&self.parts[i].motion_deps, &mut self.motion_owners),
                ] {
                    for &d in deps {
                        let o = owners.entry(d).or_default();
                        if !o.contains(&r) {
                            o.push(r);
                        }
                    }
                }
                let old_b = self.bounds[i];
                self.bounds[i] = b;
                self.update_y_bounds(old_b, b);
                self.bvh.get_mut().mark_updated(i, &self.parts[i]);
            }
            None => {
                for (deps, owners) in [(&p.deps, &mut self.owners), (&p.motion_deps, &mut self.motion_owners)] {
                    for &d in deps {
                        let o = owners.entry(d).or_default();
                        if !o.contains(&r) {
                            o.push(r);
                        }
                    }
                }
                let i = self.parts.len();
                self.index.insert(r, i);
                self.parts.push(p);
                self.bounds.push(b);
                self.extend_y_bounds(b);
                self.bvh.get_mut().mark_pushed(i, &self.parts[i]);
            }
        }
    }

    fn remove(&mut self, r: Ref) -> bool {
        let Some(i) = self.index.remove(&r) else {
            return false;
        };
        // A swap changes the indices held by the effects glass list.
        self.glass_generation = self.glass_generation.wrapping_add(1);
        let removed = self.parts.swap_remove(i);
        for &d in &removed.deps {
            detach_owner(&mut self.owners, d, r);
        }
        for &d in &removed.motion_deps {
            detach_owner(&mut self.motion_owners, d, r);
        }
        let old_b = self.bounds.swap_remove(i);
        if let Some((cur_lo, cur_hi)) = self.y_bounds.get() {
            if self.y_bounds_valid.get()
                && (self.parts.is_empty()
                    || (old_b.y.is_finite()
                        && old_b.w.is_finite()
                        && (old_b.y - old_b.w <= cur_lo + 1e-3 || old_b.y + old_b.w >= cur_hi - 1e-3)))
            {
                self.y_bounds_valid.set(false);
            }
        }
        if let Some(moved) = self.parts.get(i) {
            self.index.insert(moved.r, i);
        }
        self.bvh.get_mut().mark_swap_removed(i);
        true
    }

/// BasePart properties that never affect rendering (`part_draw` does not read
/// them): skipping them avoids rebuilding draws on physics velocity/seat writes.
fn non_visual_part_prop(name: &str) -> bool {
    matches!(
        name,
        "AssemblyLinearVelocity"
            | "AssemblyAngularVelocity"
            | "Velocity"
            | "RotVelocity"
            | "Anchored"
            | "CanCollide"
            | "CanTouch"
            | "CanQuery"
            | "CollisionGroup"
            | "CollisionGroupId"
            | "Massless"
            | "CustomPhysicalProperties"
            | "RootPriority"
            | "AudioCanCollide"
            | "EnableFluidForces"
            | "Locked"
            | "Archivable"
            | "Tags"
            | "Attributes"
            | "AttributesSerialize"
            | "Throttle"
            | "Steer"
            | "ThrottleFloat"
            | "SteerFloat"
            | "MaxSpeed"
            | "Torque"
            | "TurnSpeed"
            | "Disabled"
            | "Occupant"
            | "HeadsUpDisplay"
            | "NetworkOwner"
            | "Transform"
            | "Text"
            | "Value"
            | "Health"
            | "MaxHealth"
            | "WalkSpeed"
            | "JumpPower"
            | "MoveDirection"
            | "TimePosition"
    )
}

/// Child classes whose addition/reparenting can change how their parent BasePart
/// is drawn (`part_draw`).
fn affects_parent_draw(class: &str) -> bool {
    matches!(
        class,
        "Decal"
            | "Texture"
            | "SurfaceAppearance"
            | "SpecialMesh"
            | "BlockMesh"
            | "CylinderMesh"
            | "FileMesh"
            | "DataModelMesh"
            | "CharacterMesh"
            | "WrapLayer"
            | "WrapTarget"
            | "Shirt"
            | "Pants"
            | "ShirtGraphic"
            | "BodyColors"
            | "Bone"
            | "FaceControls"
            | "Humanoid"
            | "Highlight"
    )
}

/// Applies journal marks: re-reads only the parts they touch.
    fn apply(&mut self, doc: &Document, marks: &[doc::Mark]) {
        let root = Self::root(doc);
        if root.is_none() && self.vf_roots.is_none() {
            return;
        }
        // Toggling MaterialService.Use2022Materials (or editing Material Overrides
        // / MaterialVariant children) changes resolved part material packs and the
        // terrain material palette globally, so trigger a full scene + terrain sync.
        if marks.iter().any(|m| {
            let r = match *m {
                doc::Mark::Prop(r, _) | doc::Mark::Tree(r) => r,
            };
            doc.class_of(r).is_some_and(|c| c == "MaterialService" || c == "MaterialVariant")
        }) {
            self.rebuild(doc);
            self.terrain_dirty = true;
            return;
        }
        let mut full = std::mem::take(&mut self.scratch_full);
        let mut moved = std::mem::take(&mut self.scratch_moved);
        let mut restyled = std::mem::take(&mut self.scratch_restyled);
        // Parts whose SurfaceAppearance Color, EmissiveStrength or EmissiveTint
        // changed: only the tint and the glow are re-read.
        let mut retinted = std::mem::take(&mut self.scratch_retinted);
        full.clear();
        moved.clear();
        restyled.clear();
        retinted.clear();
        // Parts skinned to (or wearing garments fitted over) something that
        // moved: only their skinned copies are posed again (`reposed`).
        let mut reposed: std::collections::HashSet<Ref> = Default::default();
        static CFRAME_KEY: std::sync::OnceLock<rbx_dom_weak::Ustr> = std::sync::OnceLock::new();
        let cframe = *CFRAME_KEY.get_or_init(|| rbx_dom_weak::ustr("CFrame"));
        // A Bone / joint / FaceControls added, removed, renamed or re-pointed
        // in a rigged model: skinned parts look their Bones up again and are
        // redrawn (`rigged`: models found rigged or not, this call).
        let mut rig = false;
        // Models whose joints' C0 / C1 changed: their skinned parts' rest
        // poses (skin.rs `assembly_rest_poses`) are worked out again and
        // they are posed again, not re-read.
        let mut rig_posed: std::collections::HashSet<Ref> = Default::default();
        // Re-reads by cause (bench): the part's own property, an instance
        // it depends on, an added / removed subtree, a new rig.
        let mut why = [0u64; 4];
        let mut rigged = RiggedModels::default();
        let marks_scope = rustudio_core::bench::scope("ss_marks");
        for m in marks {
            match *m {
                doc::Mark::Prop(r, name)
                    if matches!(
                        name.as_str(),
                        "SmoothGrid" | "MaterialColors" | "WaterColor" | "WaterTransparency" | "WaterReflectance"
                    ) =>
                {
                    if doc.class_of(r).is_some_and(|c| c == "Terrain") {
                        self.terrain_dirty = true;
                    }
                }
                doc::Mark::Tree(r) if doc.class_of(r).is_some_and(|c| c == "Terrain") => {
                    self.terrain_dirty = true;
                }
                doc::Mark::Prop(r, name) => {
                    let ns = name.as_str();
                    if matches!(ns, "Name" | "Part0" | "Part1" | "Enabled" | "C0" | "C1" | "Attachment0" | "Attachment1")
                        && doc.class_of(r).is_some_and(|c| crate::skin::rig_class(&c))
                    {
                        if matches!(ns, "C0" | "C1") {
                            if let Some(model) = doc.dom.get_by_ref(r).and_then(|j| doc.dom.get_by_ref(j.parent())).map(|p| p.parent()) {
                                rig_posed.insert(model);
                            }
                        } else if !rig {
                            rig = self.rig_relevant(doc, r, &mut rigged);
                        }
                    }
                    // A rigid joint's Transform (the Animator's pose, every
                    // frame of an animated character) moves only the parts it
                    // joins, and their CFrame marks move and re-pose what
                    // follows them; the skinned body parts that list the joint
                    // (skin.rs `lookup`) need it for its C0 / C1 alone. Read as a
                    // dependency's change, each animated skinned R15 character
                    // re-read all of its body parts every frame, and those the
                    // draw budget left for later were drawn where they were
                    // [measured: a walking R15 avatar, 15 joints re-reading its
                    // 14 skinned body parts each frame; with a streamed region
                    // arriving its limbs were drawn up to 1.25 studs off their
                    // CFrames, none after].
                    if inert_prop(ns) || (ns == "Transform" && doc.class_of(r).is_some_and(|c| rustudio_core::body::is_rigid_joint(&c))) {
                        continue;
                    }
                    if let Some(&idx) = self.index.get(&r) {
                        if name == cframe {
                            moved.insert(r);
                        } else if ns == "Locked" {
                            self.parts[idx].locked = matches!(doc.prop(r, "Locked"), Some(Variant::Bool(true)));
                        } else if style_prop(ns) {
                            restyled.insert(r);
                        } else if !Self::non_visual_part_prop(ns) {
                            why[0] += 1;
                            full.insert(r);
                        }
                    } else if name != cframe
                        && !Self::non_visual_part_prop(ns)
                        && doc.class_of(r).is_some_and(|c| self.is_part_class(c))
                    {
                        why[0] += 1;
                        full.insert(r);
                    }
                    // A move redraws only the parts that follow it (skinned
                    // to its Bones, garments fitted over it): an R15 body
                    // part's atlas colours come from its siblings, but not
                    // their CFrames (every clothed R15 body part was
                    // re-read whenever a sibling moved). And those that
                    // follow it are posed again rather than re-read: their
                    // skinned copies are all a move changes (every skinned
                    // R15 body part was re-read, textures, clothing and
                    // garments, each time a sibling moved).
                    let posed = pose_prop(doc, r, name.as_str());
                    let motion = posed.then(|| self.motion_owners.get(&r)).flatten();
                    if let Some(o) = motion {
                        reposed.extend(o.iter().copied());
                    }
                    if let Some(o) = self.owners.get(&r).filter(|_| name != cframe) {
                        // A SurfaceAppearance's Color is instance data in Studio
                        // (a per-frame tint re-reads no textures or meshes).
                        if ns == "Color" && doc.class_of(r).is_some_and(|c| c == "SurfaceAppearance") {
                            retinted.extend(o.iter().copied());
                        } else if matches!(ns, "EmissiveStrength" | "EmissiveTint")
                            && doc.class_of(r).is_some_and(|c| c == "SurfaceAppearance")
                        {
                            // A glow that stays lit keeps its images: only its
                            // factor changes. One that lights up or goes out is
                            // drawn from another composite (`surface_emissive`),
                            // and a TexturePack's own glow isn't in `emissive`.
                            // [measured: effects that write it on ~100 parts a
                            // frame rebuilt each of them, 35-45 µs a part]
                            let lit = sa_emissive_factor(doc, r).is_some_and(|f| f != [0.0; 3]);
                            for &p in o {
                                let was = self.index.get(&p).and_then(|&i| self.parts[i].emissive.as_ref());
                                if lit && was.is_some_and(|(_, f)| *f != [0.0; 3]) {
                                    retinted.insert(p);
                                } else {
                                    why[1] += 1;
                                    full.insert(p);
                                }
                            }
                        } else if doc.class_of(r).is_some_and(|c| c == "Humanoid") {
                            // Humanoid properties (Health, MoveDirection, FloorMaterial,
                            // Jump, WalkSpeed, …) change every frame in Play and do not
                            // affect part_draw_with_ctx; only Humanoid presence/parenting
                            // (Mark::Tree) changes limb meshes and character material.
                        } else {
                            why[1] += o.len() as u64;
                            full.extend(o.iter().copied().filter(|p| !motion.is_some_and(|m| m.contains(p))));
                        }
                    }
                }
                doc::Mark::Tree(r) => {
                    for d in doc.subtree(r) {
                        if !rig && doc.class_any(d).is_some_and(|c| crate::skin::rig_class(&c)) {
                            rig = self.rig_relevant(doc, d, &mut rigged);
                        }
                        if self.index.contains_key(&d)
                            || doc.class_of(d).is_some_and(|c| self.is_part_class(c))
                        {
                            why[2] += 1;
                            full.insert(d);
                        }
                        if let Some(o) = self.owners.get(&d) {
                            why[2] += o.len() as u64;
                            full.extend(o.iter().copied());
                        }
                    }
                    // A new decal / mesh / clothing / humanoid / character-mesh
                    // changes its parent part or the body parts beside it.
                    if let Some(inst) = doc.dom.get_by_ref(r) {
                        let parent = inst.parent();
                        let cls = inst.class.as_str();
                        if self.index.contains_key(&parent) && Self::affects_parent_draw(cls) {
                            full.insert(parent);
                        }
                        let sibling_kind = match cls {
                            "Humanoid" => 1u8,
                            "CharacterMesh" => 2u8,
                            "Shirt" | "Pants" | "ShirtGraphic" => 3u8,
                            _ => 0u8,
                        };
                        if sibling_kind != 0 {
                            if let Some(parent_inst) = doc.dom.get_by_ref(parent) {
                                for &c in parent_inst.children() {
                                    if !self.index.contains_key(&c) {
                                        continue;
                                    }
                                    let affected = doc.dom.get_by_ref(c).is_some_and(|ch| match sibling_kind {
                                        1 => is_humanoid_affected_part(doc, ch),
                                        2 => ch.class == "Part" && is_r6_limb_name(&ch.name),
                                        _ => rustudio_core::assets::clothing_role(&ch.name).is_some(),
                                    });
                                    if affected {
                                        full.insert(c);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        drop(marks_scope);
        if rig || !rig_posed.is_empty() {
            crate::skin::rig_changed();
            for p in &self.parts {
                if !p.skinned {
                    continue;
                }
                if rig {
                    why[3] += 1;
                    full.insert(p.r);
                } else if doc.dom.get_by_ref(p.r).is_some_and(|i| rig_posed.contains(&i.parent())) {
                    reposed.insert(p.r);
                }
            }
        }
        let mut deferred = std::mem::take(&mut self.deferred_full);
        if !deferred.is_empty() {
            full.extend(deferred.drain(..));
        }
        let _draws_scope = rustudio_core::bench::scope("ss_part_draw");
        rustudio_core::bench::add("ss_full_count", 0.0, full.len() as u64);
        for (name, n) in ["count: ss_reread_own", "count: ss_reread_dep", "count: ss_reread_tree", "count: ss_reread_rig"].into_iter().zip(why) {
            if n > 0 {
                rustudio_core::bench::add(name, n as f64, 1);
            }
        }
        let ms_cache = (!full.is_empty() || !restyled.is_empty()).then(|| MaterialServiceCache::build(doc));
        let mut parent_membership: Option<rustc_hash::FxHashMap<Ref, Option<Option<Ref>>>> =
            (full.len() >= 16).then(Default::default);
        // Time-budget huge realtime bursts of newly arriving parts so a single
        // streaming wave cannot push Main past a VSync deadline. Existing part
        // updates/removals and deterministic fixed-dt runs never defer.
        let budget_active = !rustudio_core::sim_clock::on() && full.len() > 256;
        let draw_t0 = budget_active.then(rustudio_core::time::Instant::now);
        let mut budget_hit = false;
        let mut built_new = 0usize;
        for r in full.iter().copied() {
            if budget_active && !self.index.contains_key(&r) {
                if budget_hit {
                    deferred.push(r);
                    continue;
                }
                if built_new >= 128
                    && (built_new & 31) == 0
                    && draw_t0.is_some_and(|t| t.elapsed() >= std::time::Duration::from_micros(2500))
                {
                    budget_hit = true;
                    deferred.push(r);
                    continue;
                }
            }
            let was_present = self.index.contains_key(&r);
            let inst = doc.dom.get_by_ref(r);
            let layer = inst
                .filter(|i| self.is_part_class(i.class))
                .and_then(|i| {
                    let parent = i.parent();
                    if let Some(cache) = parent_membership.as_mut() {
                        *cache
                            .entry(parent)
                            .or_insert_with(|| self.membership_of_parent(doc, root, parent))
                    } else {
                        self.membership_of_parent(doc, root, parent)
                    }
                });
            let p = layer.and_then(|l| {
                part_draw_with_ctx(doc, inst?, None, ms_cache.as_ref()).map(|mut p| {
                    p.layer = l;
                    p
                })
            });
            match p {
                Some(p) => {
                    self.insert(p);
                    self.changes.changed.push(r);
                    if !was_present {
                        built_new += 1;
                    }
                }
                None => {
                    if self.remove(r) {
                        self.changes.removed.push(r);
                    }
                }
            }
        }
        self.deferred_full = deferred;
        for r in restyled.iter().copied() {
            if full.contains(&r) {
                continue;
            }
            // (still a part under the root: a removal comes as a Tree mark)
            let layer = self.get(r).and_then(|p| p.layer);
            let p = doc
                .dom
                .get_by_ref(r)
                .and_then(|inst| part_draw_with_ctx(doc, inst, None, ms_cache.as_ref()))
                .map(|mut p| {
                    p.layer = layer;
                    p
                });
            match p {
                Some(p) => {
                    self.insert(p);
                    self.changes.restyled.push(r);
                }
                None => {
                    if self.remove(r) {
                        self.changes.removed.push(r);
                    }
                }
            }
        }
        for r in retinted.drain() {
            if full.contains(&r) || restyled.contains(&r) {
                continue;
            }
            let Some(&i) = self.index.get(&r) else { continue };
            let tint = part_surface_tint(doc, r);
            let glow = surface_emissive_factor(doc, r);
            let p = &mut self.parts[i];
            let mut changed = p.draw.surface_tint != tint;
            p.draw.surface_tint = tint;
            if let (Some((_, old)), Some(new)) = (&mut p.emissive, glow) {
                changed |= *old != new;
                *old = new;
            }
            if changed {
                self.changes.restyled.push(r);
            }
        }
        for r in moved.drain() {
            if full.contains(&r) {
                continue;
            }
            let (Some(&i), Some(xf)) = (self.index.get(&r), xform_of(doc, r)) else {
                continue;
            };
            let p = &mut self.parts[i];
            p.xf = xf;
            p.draw.xf = Xform {
                pos: xf.pos + xf.rot * p.draw_offset,
                rot: xf.rot * p.draw_rot,
            };
            if let Some(lp) = &mut p.light {
                *lp = crate::lightgrid::Prim::new(lp.kind, lp.size, &xf, lp.transparency);
            }
            let old_b = self.bounds[i];
            let new_b = bound_of(p);
            self.bounds[i] = new_b;
            self.update_y_bounds(old_b, new_b);
            self.bvh.get_mut().mark_updated(i, &self.parts[i]);
            self.changes.moved.push(r);
        }
        for r in reposed {
            if !full.contains(&r) && self.index.contains_key(&r) {
                self.changes.reposed.push(r);
            }
        }
        full.clear();
        restyled.clear();
        self.scratch_full = full;
        self.scratch_moved = moved;
        self.scratch_restyled = restyled;
        self.scratch_retinted = retinted;
    }

    /// Whether a change to rig-class instance `x` can change any skinned
    /// part's bone lookup: a Bone or FaceControls always; a rigid joint only
    /// in or joining a rigged model (one holding a skinned part, or a
    /// Humanoid / AnimationController's model, whose parts may not be
    /// skinned yet). A map's welds breaking every frame redrew every
    /// skinned body part around (measured: ~130 bone lookups a second,
    /// 0.5 s of skin_lookup in 240 s's slowest frames, with a few dozen
    /// avatars about).
    fn rig_relevant(&self, doc: &Document, x: Ref, rigged: &mut RiggedModels) -> bool {
        let Some(inst) = doc.instance_any(x) else { return false };
        if !rustudio_core::body::is_rigid_joint(inst.class.as_str()) {
            return true;
        }
        let skinned = rigged.skinned.get_or_insert_with(|| {
            self.parts.iter().filter(|p| p.skinned).filter_map(|p| doc.dom.get_by_ref(p.r).map(|i| i.parent())).collect()
        });
        let verdicts = &mut rigged.verdicts;
        let mut is_rigged = |m: Ref| -> bool {
            if m.is_none() {
                return false;
            }
            *verdicts.entry(m).or_insert_with(|| {
                skinned.contains(&m)
                    || doc.dom.get_by_ref(m).is_some_and(|i| {
                        doc::is_a(&i.class, "Model")
                            && i.children().iter().any(|c| {
                                doc.class_of(*c).is_some_and(|c| c == "Humanoid" || c == "AnimationController")
                            })
                    })
            })
        };
        let parent = |r: Ref| doc.instance_any(r).map_or(Ref::none(), |i| i.parent());
        let joined = |key: &str| match inst.properties.get(&rbx_dom_weak::ustr(key)) {
            Some(Variant::Ref(r)) => *r,
            _ => Ref::none(),
        };
        let joined2 = |a: &str, b: &str| {
            let r = joined(a);
            if r.is_some() { r } else { joined(b) }
        };
        for p in [
            joined2("Part0", "Part0Internal"),
            joined2("Part1", "Part1Internal"),
            parent(joined("Attachment0")),
            parent(joined("Attachment1")),
        ] {
            if p.is_some() && is_rigged(parent(p)) {
                return true;
            }
        }
        // (a Motor6D under a body part: the character above it)
        let mut cur = inst.parent();
        while let Some(i) = doc.dom.get_by_ref(cur) {
            if is_rigged(cur) {
                return true;
            }
            cur = i.parent();
        }
        false
    }

    pub fn get(&self, r: Ref) -> Option<&ScenePart> {
        self.index.get(&r).map(|&i| &self.parts[i])
    }

    /// Recomputes a MeshPart's skinning and layered-garment motion dependencies
    /// after its skinned mesh base has been parsed or a fitted layered garment
    /// arrives (so BasePart / Bone / sibling WrapTarget deps are registered in
    /// `owners` and `motion_owners`: they move its drawing, as `motion_deps`
    /// built with the part).
    pub fn refresh_skin_deps(&mut self, doc: &Document, r: Ref) {
        let Some(&i) = self.index.get(&r) else { return };
        let mesh_id = self.parts[i].mesh_asset.as_ref().map(|a| a.id.as_str());
        let mut skin_deps = crate::skin::deps_of(doc, r, mesh_id);
        let has_skin = !skin_deps.is_empty();
        if let Some(inst) = doc.dom.get_by_ref(r) {
            if inst.class == "MeshPart" && crate::wrap::draws_garment(doc, inst.parent(), r) {
                if let Some(m) = doc.dom.get_by_ref(inst.parent()) {
                    for c in m.children() {
                        if *c != r
                            && doc.dom.get_by_ref(*c).is_some_and(|child| {
                                child
                                    .children()
                                    .iter()
                                    .any(|k| doc.class_of(*k).is_some_and(|x| x == "WrapTarget"))
                            })
                        {
                            skin_deps.push(*c);
                        }
                    }
                }
            }
        }
        if skin_deps.is_empty() {
            return;
        }
        let p = &mut self.parts[i];
        if has_skin {
            p.skinned = true;
        }
        for d in skin_deps {
            for (deps, owners) in [(&mut p.deps, &mut self.owners), (&mut p.motion_deps, &mut self.motion_owners)] {
                if !deps.contains(&d) {
                    deps.push(d);
                }
                let o = owners.entry(d).or_default();
                if !o.contains(&r) {
                    o.push(r);
                }
            }
        }
    }
}

fn bound_of(p: &ScenePart) -> Vec4 {
    let r = p.size.max(p.draw.size).length() * 0.5 + p.draw_offset.length();
    p.xf.pos.extend(r)
}

/// The six SurfaceTypes packed 3 bits per face (Enum.NormalId order) as
/// bands of the studs atlas: Studs 1, Weld and Glue 2, Inlet 3, Universal 4.
fn surfaces_of(inst: &Instance) -> u32 {
    static KEYS: std::sync::OnceLock<[Ustr; 6]> = std::sync::OnceLock::new();
    let keys = KEYS.get_or_init(|| {
        [
            rbx_dom_weak::ustr("RightSurface"),
            rbx_dom_weak::ustr("TopSurface"),
            rbx_dom_weak::ustr("BackSurface"),
            rbx_dom_weak::ustr("LeftSurface"),
            rbx_dom_weak::ustr("BottomSurface"),
            rbx_dom_weak::ustr("FrontSurface"),
        ]
    });
    let mut out = 0;
    for (i, key) in keys.iter().enumerate() {
        // Enum.SurfaceType: Smooth 0, Glue 1, Weld 2, Studs 3, Inlet 4, Universal 5.
        // Script-created Parts omit the constructor's Studs and Inlet.
        // Insert Part writes explicit Smooth faces, which must win here.
        let surface = enum_u32_ref(inst.properties.get(key)).or_else(|| {
            if !matches!(i, 1 | 4) {
                return None;
            }
            let default = doc::constructor_default(inst.class.as_str(), key.as_str())?;
            enum_u32_ref(Some(&default))
        });
        let band = match surface {
            Some(3) => 1,
            Some(1 | 2) => 2,
            Some(4) => 3,
            Some(5) => 4,
            _ => 0,
        };
        out |= band << (3 * i);
    }
    out
}

/// Checks whether two `ScenePart`s produce the exact same visual draws (ignoring
/// `r`, `xf`, `deps`, `motion_deps`, `locked`, `light`), so rekeyed parts whose
/// `PropMap` differed only in non-visual properties or wire-quantized `CFrame`
/// do not trigger unnecessary GPU static-cell or draw rebuilds.
fn scene_part_same_visual(a: &ScenePart, b: &ScenePart) -> bool {
    let ma = a.mesh_asset.as_ref().map(|m| (&m.id, m.fit_to_part, m.scale.to_array().map(f32::to_bits), m.offset.to_array().map(f32::to_bits), m.vertex_colors, m.origin));
    let mb = b.mesh_asset.as_ref().map(|m| (&m.id, m.fit_to_part, m.scale.to_array().map(f32::to_bits), m.offset.to_array().map(f32::to_bits), m.vertex_colors, m.origin));
    if a.size != b.size
        || ma != mb
        || a.texture_id != b.texture_id
        || a.tex_kind != b.tex_kind
        || a.emissive != b.emissive
        || a.clothing != b.clothing
        || a.variant != b.variant
        || a.variant_pack != b.variant_pack
        || a.decal_size != b.decal_size
        || a.decal_offset != b.decal_offset
        || a.skinned != b.skinned
        || a.draw_offset != b.draw_offset
        || a.draw_rot != b.draw_rot
        || a.decals.len() != b.decals.len()
        || a.draw.size != b.draw.size
        || a.draw.color != b.draw.color
        || a.draw.alpha != b.draw.alpha
        || a.draw.mesh != b.draw.mesh
        || a.draw.material != b.draw.material
        || a.draw.placeholder != b.draw.placeholder
        || a.draw.reflectance != b.draw.reflectance
        || a.draw.surfaces != b.draw.surfaces
        || a.draw.material_id != b.draw.material_id
        || a.draw.surface_tint != b.draw.surface_tint
        || a.draw.cast_shadow != b.draw.cast_shadow
    {
        return false;
    }
    if a.r15_look.is_some() != b.r15_look.is_some() {
        return false;
    }
    if let (Some(la), Some(lb)) = (&a.r15_look, &b.r15_look) {
        if la.cell_colors != lb.cell_colors
            || la.shirt_color != lb.shirt_color
            || la.pants_color != lb.pants_color
        {
            return false;
        }
    }
    a.decals.iter().zip(&b.decals).all(|(da, db)| {
        da.face == db.face
            && da.id == db.id
            && da.color == db.color
            && da.transparency == db.transparency
            && da.base_surface == db.base_surface
            && da.tiling == db.tiling
            && da.mesh_uvs == db.mesh_uvs
    })
}

#[inline]
fn f32_ref(v: Option<&Variant>) -> Option<f32> {
    match v? {
        Variant::Float32(f) => Some(*f),
        Variant::Float64(f) => Some(*f as f32),
        Variant::Int32(n) => Some(*n as f32),
        Variant::Int64(n) => Some(*n as f32),
        _ => None,
    }
}

#[inline]
fn enum_u32_ref(v: Option<&Variant>) -> Option<u32> {
    match v? {
        Variant::Enum(e) => Some(e.to_u32()),
        Variant::Int32(n) if *n >= 0 => Some(*n as u32),
        Variant::Int64(n) if *n >= 0 => Some(*n as u32),
        _ => None,
    }
}

#[inline]
fn color_of_ref(v: Option<&Variant>) -> Option<[u8; 3]> {
    match v? {
        Variant::Color3uint8(c) => Some([c.r, c.g, c.b]),
        Variant::Color3(c) => {
            let c: rbx_dom_weak::types::Color3uint8 = (*c).into();
            Some([c.r, c.g, c.b])
        }
        Variant::BrickColor(b) => {
            let c = b.to_color3uint8();
            Some([c.r, c.g, c.b])
        }
        _ => None,
    }
}

fn detach_owner(owners: &mut rustc_hash::FxHashMap<Ref, Vec<Ref>>, dep: Ref, part: Ref) {
    if let Some(list) = owners.get_mut(&dep) {
        if let Some(pos) = list.iter().position(|&x| x == part) {
            list.swap_remove(pos);
        }
        if list.is_empty() {
            owners.remove(&dep);
        }
    }
}

#[inline]
fn is_r6_limb_name(name: &str) -> bool {
    matches!(name, "Torso" | "Left Arm" | "Right Arm" | "Left Leg" | "Right Leg")
}

#[inline]
fn is_humanoid_affected_part(doc: &Document, inst: &Instance) -> bool {
    rustudio_core::assets::clothing_role(&inst.name).is_some()
        || inst.name == "Head"
        || (inst.class == "MeshPart"
            && inst
                .children()
                .iter()
                .any(|c| doc.dom.get_by_ref(*c).is_some_and(|ch| ch.class == "FaceControls")))
}

pub fn part_draw(doc: &Document, inst: &Instance) -> Option<ScenePart> {
    part_draw_with_ctx(doc, inst, None, None)
}

fn part_draw_with_ctx(
    doc: &Document,
    inst: &Instance,
    parent_has_humanoid: Option<bool>,
    ms_cache: Option<&MaterialServiceCache>,
) -> Option<ScenePart> {
    struct PartKeys {
        size: Ustr,
        color: Ustr,
        brick_color: Ustr,
        local_transparency: Ustr,
        transparency: Ustr,
        reflectance: Ustr,
        material: Ustr,
        shape: Ustr,
        cast_shadow: Ustr,
        locked: Ustr,
    }
    static KEYS: std::sync::OnceLock<PartKeys> = std::sync::OnceLock::new();
    let k = KEYS.get_or_init(|| PartKeys {
        size: rbx_dom_weak::ustr("Size"),
        color: rbx_dom_weak::ustr("Color"),
        brick_color: rbx_dom_weak::ustr("BrickColor"),
        local_transparency: rbx_dom_weak::ustr("LocalTransparencyModifier"),
        transparency: rbx_dom_weak::ustr("Transparency"),
        reflectance: rbx_dom_weak::ustr("Reflectance"),
        material: rbx_dom_weak::ustr("Material"),
        shape: rbx_dom_weak::ustr("Shape"),
        cast_shadow: rbx_dom_weak::ustr("CastShadow"),
        locked: rbx_dom_weak::ustr("Locked"),
    });
    let r = inst.referent();
    let xf = xform_of(doc, r)?;
    let props = &inst.properties;
    let size = match props.get(&k.size) {
        Some(Variant::Vector3(v)) => Vec3::new(v.x, v.y, v.z),
        _ => Vec3::new(4.0, 1.0, 2.0),
    };
    let mut rgb = color_of_ref(props.get(&k.color))
        .or_else(|| color_of_ref(props.get(&k.brick_color)))
        .unwrap_or(mech::NEW_PART_COLOR);
    // LocalTransparencyModifier (client-side) fades the part further:
    // shown transparency = 1 - (1 - Transparency) × (1 - modifier).
    let modifier = f32_ref(props.get(&k.local_transparency))
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    let raw_transparency = f32_ref(props.get(&k.transparency)).unwrap_or(0.0);
    let neg_inf_transparency = raw_transparency.is_infinite() && raw_transparency.is_sign_negative();
    let raw_alpha = (1.0 - raw_transparency) * (1.0 - modifier);
    let transparency = 1.0 - (1.0 - raw_transparency.clamp(0.0, 1.0)) * (1.0 - modifier);
    let mut alpha = raw_alpha.clamp(0.0, 1.0);
    // The light grid takes Transparency itself (the physics primitive's).
    let light_transparency = if raw_transparency.is_nan() { 0.0 } else { raw_transparency.clamp(0.0, 1.0) };
    // Reflectance mixes in the sky's reflection (fs_part, round 26); preserve unclamped finite values.
    let reflectance = f32_ref(props.get(&k.reflectance))
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let raw_material_id = enum_u32_ref(props.get(&k.material)).unwrap_or(256);
    let class = inst.class.as_str();
    // When a Part has a SpecialMesh with MeshType == FileMesh (5) and empty
    // TextureId, or MeshType == Head (0), force SmoothPlastic (272) and skip
    // MaterialVariant and textured material packs (Grass, Wood, etc.), while
    // keeping Neon/Glass/ForceField intact.
    let special_mesh_smooth_plastic = class != "MeshPart"
        && inst.children().iter().any(|c| {
            let Some(ch) = doc.dom.get_by_ref(*c) else {
                return false;
            };
            if !matches!(ch.class.as_str(), "SpecialMesh" | "FileMesh") {
                return false;
            }
            let mesh_type = enum_u32(doc.prop(*c, "MeshType")).unwrap_or(5);
            if mesh_type == 0 {
                return true;
            }
            if mesh_type == 5 {
                let has_tex = content_string(doc.prop(*c, "TextureId"))
                    .or_else(|| content_string(doc.prop(*c, "TextureContent")))
                    .is_some();
                return !has_tex;
            }
            false
        });
    // Mesh textures cover the part outright, except on characters, where
    // transparent texels show the body Color (skin). Humanoid character body
    // parts with default Plastic (256) also render smooth (SmoothPlastic 272)
    // in Roblox rather than showing the 2022 Plastic stipple normal map.
    //
    // Guard the parent sibling scan behind character-part name/FaceControls
    // checks (and reuse `parent_has_humanoid` from `Scene::rebuild` when
    // available) so plain Parts in large 10k-part Folders never go O(N^2).
    let mut deps = Vec::new();
    let has_clothing_role = rustudio_core::assets::clothing_role(&inst.name).is_some();
    let is_head_name = inst.name == "Head";
    let has_face_controls = class == "MeshPart"
        && inst
            .children()
            .iter()
            .any(|c| doc.dom.get_by_ref(*c).is_some_and(|ch| ch.class == "FaceControls"));
    let mut in_r6_humanoid = false;
    let in_humanoid = if (has_clothing_role || is_head_name || has_face_controls)
        && parent_has_humanoid != Some(false)
    {
        let mut found = false;
        if let Some(m) = doc.dom.get_by_ref(inst.parent()) {
            for &c in m.children() {
                if doc.dom.get_by_ref(c).is_some_and(|ch| ch.class == "Humanoid") {
                    deps.push(c);
                    found = true;
                    if enum_u32(doc.prop(c, "RigType")).unwrap_or(0) == 0 {
                        in_r6_humanoid = true;
                    }
                }
            }
        }
        found
    } else {
        false
    };
    let character_part = has_clothing_role || (is_head_name && in_humanoid) || has_face_controls;
    let material_id =
        if (special_mesh_smooth_plastic && !matches!(raw_material_id, 288 | 1568 | 1584))
            || (character_part && in_humanoid && raw_material_id == 256)
        {
            272
        } else {
            raw_material_id
        };
    let part_class = doc::is_a(class, "Part");
    let mut mesh = match class {
        "WedgePart" => MeshKind::Wedge,
        "CornerWedgePart" => MeshKind::CornerWedge,
        // Part.Shape (Part and its subclasses such as SpawnLocation, Seat).
        _ if part_class => match enum_u32_ref(props.get(&k.shape)) {
            Some(0) => MeshKind::Ball,
            Some(2) => MeshKind::Cylinder,
            Some(3) => MeshKind::Wedge,
            Some(4) => MeshKind::CornerWedge,
            _ => MeshKind::Block,
        },
        _ => MeshKind::Block,
    };
    let mut placeholder = matches!(
        class,
        "MeshPart" | "UnionOperation" | "IntersectOperation" | "NegateOperation" | "PartOperation"
    );
    let mut draw_size = size;
    // Extra rotation of the drawn shape (vertical cylinders) and mesh Offset.
    let mut draw_rot = Mat3::IDENTITY;
    let mut draw_offset = Vec3::ZERO;
    let mut ellipsoid = false;
    let mut head_mesh = false;
    // Legacy shape meshes (Brick, Wedge, Sphere, … SpecialMesh; BlockMesh,
    // CylinderMesh) carry their part's Decals on the stretched shape: Pirate
    // Island's rear sail is a 0.47-stud part whose Brick mesh is scaled to 37 studs.
    let mut legacy_shape = false;

    // A SpecialMesh child changes the drawn shape; file meshes become placeholders.
    let (sa_texture, mut decals) = surface_details(doc, inst);
    let sa_emissive = surface_emissive(doc, inst);
    let has_active_sa = sa_texture.is_some() || sa_emissive.is_some() || surface_maps(doc, r).is_some();
    let tex_pixelated = has_active_sa && surface_pixelated(doc, inst);
    // Studio's shader dispatch picks SurfaceAppearanceFS whenever a MeshPart
    // has an active SurfaceAppearance, overriding Material (Neon / Glass /
    // ForceField) and using the part's raw Color in VARYING2 without the
    // untextured material table's fallback_albedo darkening.
    let use_2022 = ms_cache.map_or_else(|| use_2022_materials(doc), |c| c.use_2022);
    let albedo = if has_active_sa {
        [1.0; 3]
    } else {
        crate::matpack::fallback_albedo(material_id, use_2022)
    };
    let mesh_kind = if character_part {
        crate::render::TexMode::Over
    } else {
        crate::render::TexMode::Opaque
    };
    let has_sa_texture = sa_texture.is_some();
    let mut tex_kind = sa_texture.as_ref().map(|t| t.1).unwrap_or(mesh_kind);
    let surface_tint = sa_texture.as_ref().map(|t| t.2);
    let mut texture_id = sa_texture.and_then(|t| t.0);
    let mut texture_tint = None;
    if class == "MeshPart" && !has_sa_texture {
        texture_id = content_string(doc.prop(r, "TextureID"))
            .or_else(|| content_string(doc.prop(r, "TextureContent")));
        tex_kind = mesh_kind;
    }
    // A MaterialVariant's ColorMap covers every face, tiled every StudsPerTile,
    // except when a SurfaceAppearance or MeshPart TextureID owns the surface.
    let mv_ref = match ms_cache {
        Some(c) => c.variant_ref(inst, material_id),
        None => material_variant_ref(doc, r, material_id),
    };
    let variant = if has_active_sa || texture_id.is_some() || special_mesh_smooth_plastic {
        None
    } else {
        mv_ref.and_then(|v| material_variant_from_ref(doc, v))
    };
    let has_variant = variant.is_some();
    if let Some((map, studs)) = variant {
        let tint = [
            srgb_to_linear(rgb[0]),
            srgb_to_linear(rgb[1]),
            srgb_to_linear(rgb[2]),
        ];
        // The variant is the base surface. Authored Decals/Textures must
        // follow it in the decal pass (e.g. SpawnLocation's star over Grid).
        for face in 0..6 {
            decals.insert(face as usize, DecalDesc {
                face,
                id: map.clone(),
                color: tint,
                transparency: 0.0,
                base_surface: true,
                tiling: Some([studs, studs, 0.0, 0.0]),
                mesh_uvs: false,
            });
        }
    }
    let (clothing, tshirt) = character_clothing(doc, inst);
    let r15_look = clothing.as_ref().and_then(|_| r15_look(doc, inst));
    if let Some((g, color)) = tshirt {
        decals.push(DecalDesc {
            face: 5,
            id: g,
            color,
            transparency: 0.0,
            base_surface: false,
            tiling: None,
            mesh_uvs: false,
        });
    }
    let mut mesh_asset = if class == "MeshPart" {
        content_string(doc.prop(r, "MeshId"))
            .or_else(|| content_string(doc.prop(r, "MeshContent")))
            .map(|id| MeshAsset {
                id,
                fit_to_part: true,
                scale: Vec3::ONE,
                offset: Vec3::ZERO,
                vertex_colors: true, origin: false,
            })
    } else if matches!(class, "UnionOperation" | "IntersectOperation" | "NegateOperation" | "PartOperation") {
        union_mesh(doc, r)
    } else {
        None
    };
    if mesh_asset.is_some() && class.ends_with("Operation") {
        placeholder = false;
        // GeometryService unions keep the main part's CFrame: their geometry
        // sits off-centre in the Size box (mesh_bvh::union_offset).
        if let Some(a) = &mesh_asset {
            draw_offset = rustudio_core::mesh_bvh::union_offset_for_initial(&a.id, crate::skin::initial_size_of(doc, r), true) * size;
        }
    }
    // GeometryService's MeshParts (fragments) and EditableMesh MeshParts keep
    // raw mesh coordinates in part space.
    if class == "MeshPart" {
        if let Some(a) = &mesh_asset {
            let initial = crate::skin::initial_size_of(doc, r);
            if rustudio_core::editable_source::is_raw_local_mesh(&a.id) {
                if let Some((lo, hi)) = rustudio_core::editable_source::live_bounds(&a.id).or_else(|| {
                    rustudio_core::assets::generated(&a.id)
                        .and_then(|b| rustudio_core::mesh::parse(&b).ok())
                        .map(|m| (m.min, m.max))
                }) {
                    let center = (lo + hi) * 0.5;
                    let denom = initial.unwrap_or_else(|| (hi - lo).max(Vec3::splat(1e-4)));
                    draw_offset = center * (size / denom);
                }
            } else {
                draw_offset = rustudio_core::mesh_bvh::union_offset_for_initial(&a.id, initial, false) * size;
            }
        }
    }
    // CharacterMesh (R6 package bodies): the model's CharacterMesh for this
    // limb replaces its box (BodyPart Torso 1, LeftArm 2, RightArm 3,
    // LeftLeg 4, RightLeg 5), scaled by the part's Size over the standard
    // limb (Torso 2×2×1, arms and legs 1×2×1) and placed by the mesh's own
    // origin. Studio 0.747: the Boy torso on Torso
    // boxes of 2×2×1, 2.93×2.93×1.46, 4×2×1 and 2×4×1 follows the box each
    // time; a game's 1.46× rig drew the package at 1× with floating hands.
    if class == "Part" && in_humanoid {
        let body_part = match inst.name.as_str() {
            "Torso" => Some(1),
            "Left Arm" => Some(2),
            "Right Arm" => Some(3),
            "Left Leg" => Some(4),
            "Right Leg" => Some(5),
            _ => None,
        };
        if let (Some(want), Some(model)) = (body_part, doc.dom.get_by_ref(inst.parent())) {
            for c in model.children() {
                if doc.class_of(*c).is_none_or(|k| k != "CharacterMesh") {
                    continue;
                }
                deps.push(*c);
                if enum_u32(doc.prop(*c, "BodyPart")) != Some(want) {
                    continue;
                }
                let id = character_mesh_asset_id(doc, *c);
                if let Some(id) = id {
                    let standard = if want == 1 { Vec3::new(2.0, 2.0, 1.0) } else { Vec3::new(1.0, 2.0, 1.0) };
                    let scale = character_mesh_scale(size, standard);
                    mesh_asset = Some(MeshAsset { id, fit_to_part: false, scale, offset: Vec3::ZERO, vertex_colors: true, origin: true });
                    placeholder = true;
                }
            }
        }
    }
    if class == "TrussPart" {
        mesh_asset = Some(MeshAsset {
            id: format!("rustudio-truss:{:08x}:{:08x}:{:08x}:{}", size.x.to_bits(), size.y.to_bits(), size.z.to_bits(), enum_u32(doc.prop(r, "Style").or_else(|| doc.prop(r, "style"))).unwrap_or(0)),
            fit_to_part: true,
            scale: Vec3::ONE,
            offset: Vec3::ZERO,
            vertex_colors: true, origin: false,
        });
    }
    // Default R6 body geometry comes from Studio's shipped avatar meshes.
    // Explicit CharacterMesh and DataModelMesh children take precedence.
    // (The limb name is checked first: the Humanoid look scans the parent's
    // children, which for a plain Part in a 10k-part Folder made map loads
    // quadratic.)
    let builtin = match inst.name.as_str() {
        "Torso" => Some("torso"),
        "Left Arm" => Some("leftarm"),
        "Right Arm" => Some("rightarm"),
        "Left Leg" => Some("leftleg"),
        "Right Leg" => Some("rightleg"),
        _ => None,
    };
    if class == "Part" && in_humanoid && mesh_asset.is_none() && builtin.is_some()
        && !inst.children().iter().any(|c| {
            doc.class_of(*c).is_some_and(|k| matches!(k.as_str(), "SpecialMesh" | "FileMesh" | "BlockMesh" | "CylinderMesh"))
        })
    {
        if let Some(id) = builtin.and_then(|name| studio_avatar_mesh(&format!("meshes/{name}.mesh"))) {
            mesh_asset = Some(MeshAsset {
                id,
                fit_to_part: true,
                scale: Vec3::ONE,
                offset: Vec3::ZERO,
                vertex_colors: true, origin: false,
            });
            placeholder = true;
        }
    }
    // A vertical (Y-axis) cylinder: the X-axis cylinder turned onto Y.
    let vertical = |s: Vec3| {
        (
            Mat3::from_rotation_z(std::f32::consts::FRAC_PI_2),
            Vec3::new(s.y, s.x, s.z),
        )
    };
    // The light grid's view of the mesh children (FUN_Studio): the
    // SpecialMesh type, or a BlockMesh / CylinderMesh.
    let mut light_special: Option<u32> = None;
    let mut light_legacy: Option<bool> = None;
    for c in inst.children() {
        let Some(child) = doc.dom.get_by_ref(*c) else {
            continue;
        };
        if !(class == "MeshPart" || class.ends_with("Operation")) {
            match child.class.as_str() {
                "SpecialMesh" | "FileMesh" => light_special = Some(enum_u32(doc.prop(*c, "MeshType")).unwrap_or(5)),
                "BlockMesh" => light_legacy = Some(false),
                "CylinderMesh" => light_legacy = Some(true),
                _ => {}
            }
        }
        if matches!(
            child.class.as_str(),
            "Decal"
                | "Texture"
                | "SurfaceAppearance"
                | "SpecialMesh"
                | "FileMesh"
                | "BlockMesh"
                | "CylinderMesh"
        ) {
            deps.push(*c);
        }
        // A MeshPart (or union) keeps its own shape: Roblox ignores
        // SpecialMesh / BlockMesh / CylinderMesh under it (Place B has a
        // MeshPart whose empty SpecialMesh hid its mesh).
        if class == "MeshPart" || class.ends_with("Operation") {
            continue;
        }
        if matches!(child.class.as_str(), "BlockMesh" | "CylinderMesh") {
            // Legacy meshes: stretch with Scale, shift by Offset.
            let scale = vec3_of(doc.prop(*c, "Scale")).unwrap_or(Vec3::ONE);
            draw_offset = vec3_of(doc.prop(*c, "Offset")).unwrap_or(Vec3::ZERO);
            draw_size = size * scale;
            legacy_shape = true;
            if child.class == "CylinderMesh" {
                (draw_rot, draw_size) = vertical(draw_size);
                mesh = MeshKind::Cylinder;
                ellipsoid = true;
            } else {
                mesh = MeshKind::Block;
            }
        } else if matches!(child.class.as_str(), "SpecialMesh" | "FileMesh") {
            let scale = vec3_of(doc.prop(*c, "Scale")).unwrap_or(Vec3::ONE);
            let mesh_type = enum_u32(doc.prop(*c, "MeshType")).unwrap_or(5);
            if mesh_type != 5 {
                draw_offset = vec3_of(doc.prop(*c, "Offset")).unwrap_or(Vec3::ZERO);
                draw_size = size * scale;
                legacy_shape = mesh_type != 0;
            }
            match mesh_type {
                // Head: Studio's own head mesh (content/avatar/heads/head.mesh),
                // round across the part's smaller horizontal side.
                // Studio's head.mesh has raw extent (1.197849, 1.202425, 1.197849) =
                // headK.mesh (0.958279, 0.961940, 0.958279) * 1.25, so a (2, 1, 1)
                // Head with Scale (1.25, 1.25, 1.25) draws at ~1.198 x 1.202 x 1.198,
                // allowing tight-fitting head accessories (1.22-1.23) to wrap outside it.
                0 => {
                    const HEAD_UNIT_EXTENT: Vec3 = Vec3::new(0.9582792, 0.9619397, 0.9582792);
                    head_mesh = true;
                    let m = size.x.min(size.z);
                    draw_size = Vec3::new(m, size.y, m) * scale * HEAD_UNIT_EXTENT;
                    if let Some(head) = studio_avatar_mesh("heads/head.mesh") {
                        mesh_asset = Some(MeshAsset {
                            id: head,
                            fit_to_part: true,
                            scale: Vec3::ONE,
                            offset: Vec3::ZERO,
                            vertex_colors: true, origin: false,
                        });
                        placeholder = true;
                    } else {
                        (draw_rot, draw_size) = vertical(draw_size);
                        mesh = MeshKind::Cylinder;
                        ellipsoid = true;
                    }
                }
                1 | 6 => mesh = MeshKind::Block,
                2 => mesh = MeshKind::Wedge,
                3 => {
                    mesh = MeshKind::Ball;
                    ellipsoid = true;
                }
                4 => {
                    mesh = MeshKind::Cylinder;
                    ellipsoid = true;
                }
                11 => mesh = MeshKind::CornerWedge,
                5 => {
                    placeholder = true;
                    if texture_id.is_none() {
                        texture_id = content_string(doc.prop(*c, "TextureId"))
                            .or_else(|| content_string(doc.prop(*c, "TextureContent")));
                        tex_kind = mesh_kind;
                        if texture_id.is_some() && mesh_kind == crate::render::TexMode::Opaque {
                            // DefaultUnifiedFlatOpaqueFS multiplies diffuse texels by
                            // vertex colour before squaring into linear light.
                            let tint = vec3_of(doc.prop(*c, "VertexColor")).unwrap_or(Vec3::ONE);
                            texture_tint = Some(tint * tint);
                            tex_kind = crate::render::TexMode::OpaqueTinted;
                        }
                    }
                    mesh_asset = content_string(doc.prop(*c, "MeshId"))
                        .or_else(|| content_string(doc.prop(*c, "MeshContent")))
                        .map(|id| MeshAsset {
                            id,
                            fit_to_part: false,
                            scale: vec3_of(doc.prop(*c, "Scale")).unwrap_or(Vec3::ONE),
                            offset: vec3_of(doc.prop(*c, "Offset")).unwrap_or(Vec3::ZERO),
                            // Studio draws a SpecialMesh without its mesh's vertex
                            // colours. TEMPORARY EXCEPTION (MeshCache::get_colored):
                            // a local mesh file in a format Studio can't load as a
                            // MeshId at all (OBJ) keeps them, for a port that uses
                            // local OBJ scenery with light baked into the colours;
                            // remove it once that port has moved to MeshParts.
                            vertex_colors: false,
                            // Placed by the mesh file's own origin, not its
                            // bounds' centre: Studio converting hair 16627529
                            // to an R15 MeshPart moves its HairAttachment by
                            // exactly the mesh's bounds centre × Scale 1.05 ×
                            // HeadScale 0.95, (-0.157, -0.018, 0.021), so the
                            // SpecialMesh drew it off-centre; centred, the
                            // "Black and Red" hair 13070796 (bounds centre
                            // (0, 0.173, 0.149)) sat low and forward.
                            origin: true,
                        });
                }
                // Prism, Pyramid, ramps: no shape of their own yet.
                _ => mesh = MeshKind::Block,
            }
        }
    }
    // On an R6 Humanoid Head with a custom textured mesh (SpecialMesh/FileMesh
    // supplying its own TextureId), child decals such as the default face are
    // suppressed; standard untextured R6 Head meshes keep their face decal.
    if is_head_name && in_r6_humanoid && class != "MeshPart" && texture_id.is_some() {
        decals.clear();
    }
    // A nonempty MeshPart or
    // file mesh texture selects FlatOpaque/FlatTransparent before the base
    // material. Resolve this after SpecialMesh, even while the image loads.
    // ForceField uses its texture as a pulse mask instead.
    let flat_texture = !has_active_sa && texture_id.is_some() && material_id != 1584;
    // Studio's opaque threshold applies to vertex alpha even without
    // a texture. Do not fold glass or force-field opacity into this rule.
    let plain_mesh = class == "MeshPart" && !character_part && !has_active_sa
        && !matches!(material_id, 1568 | 1584);
    if (flat_texture || plain_mesh) && transparency < mech::MESH_TEXTURE_BLEND_THRESHOLD {
        alpha = 1.0;
    }
    let material = if has_active_sa || flat_texture {
        0.0
    } else {
        match material_id {
            288 => 1.0,  // Neon
            272 => 2.0,  // SmoothPlastic
            1568 => {
                // Preserve unclamped finite alpha (<= 0 when Transparency >= 1) so
                // highlighted Glass lenses evaluate eta = mix(0.66, 1.0, (1 - alpha)^2).
                alpha = if raw_alpha.is_finite() { raw_alpha.min(1.0) } else { 0.0 };
                3.0 // Glass
            }
            1584 => {
                if neg_inf_transparency {
                    // Finite sentinel (> 1.5): casts full shadows while ForceField FS discards color.
                    alpha = 2.0;
                } else {
                    alpha *= 0.5; // ForceField
                }
                3.0
            }
            _ => 0.0,
        }
    };
    if rustudio_core::assets::clothing_role(&inst.name).is_some() {
        if let Some(model) = doc.dom.get_by_ref(inst.parent()) {
            deps.extend(model.children().iter().copied().filter(|c| {
                doc.class_of(*c)
                    .is_some_and(|k| matches!(k.as_str(), "Shirt" | "Pants" | "ShirtGraphic"))
            }));
            // The R15 atlas takes its cell colours from the other body parts.
            if r15_look.is_some() {
                deps.extend(model.children().iter().copied().filter(|c| {
                    *c != r && doc.dom.get_by_ref(*c).is_some_and(|i| rustudio_core::assets::r15_cell(&i.name).is_some())
                }));
            }
        }
    }
    if class == "NegateOperation" {
        // Studio draws NegateOperations as translucent pinkish-red cutters
        // regardless of the source part's own Color / vertex colors.
        rgb = [242, 64, 64];
        alpha = alpha.min(0.5);
        if let Some(a) = &mut mesh_asset {
            a.vertex_colors = false;
        }
    }
    // Part balls and cylinders keep round ends (the shortest side wins);
    // mesh ellipsoids stretch to the size.
    match mesh {
        MeshKind::Ball if !ellipsoid => draw_size = Vec3::splat(draw_size.min_element()),
        MeshKind::Cylinder if !ellipsoid => {
            let m = draw_size.y.min(draw_size.z);
            draw_size = Vec3::new(draw_size.x, m, m);
        }
        _ => {}
    }
    if placeholder {
        mesh = MeshKind::Block;
    }
    let cast_shadow = !matches!(props.get(&k.cast_shadow), Some(Variant::Bool(false)));
    // MeshParts and unions: Studio fills a blob per convex piece of their
    // physics (record type 9); the viewport supplies cached convex-piece
    // bounds, with the part box as a fallback (lightgrid.rs Kind::Mesh).
    let mesh_like = class == "MeshPart" || class.ends_with("Operation");
    let light = (cast_shadow && light_transparency < 1.0 && class != "NegateOperation")
        .then(|| {
            if mesh_like {
                return Some(crate::lightgrid::Kind::Mesh);
            }
            let shape = match class {
                "WedgePart" => MeshKind::Wedge,
                "CornerWedgePart" => MeshKind::CornerWedge,
                _ if part_class => match enum_u32_ref(props.get(&k.shape)) {
                    Some(0) => MeshKind::Ball,
                    Some(2) => MeshKind::Cylinder,
                    Some(3) => MeshKind::Wedge,
                    Some(4) => MeshKind::CornerWedge,
                    _ => MeshKind::Block,
                },
                _ => MeshKind::Block,
            };
            crate::lightgrid::kind_of(light_special, light_legacy, shape)
        })
        .flatten()
        // A truss lets most light through (geometry 3: Transparency × 0.25 + 0.75).
        .map(|kind| {
            let t = if class == "TrussPart" { light_transparency * 0.25 + 0.75 } else { light_transparency };
            crate::lightgrid::Prim::new(kind, size, &xf, t)
        });
    let locked = matches!(props.get(&k.locked), Some(Variant::Bool(true)));
    // Only the Plastic shader samples StudsMapTexture. SmoothPlastic and
    // textured material shaders do not (DefaultUnifiedPlasticFS vs Flat/Detiled).
    // This applies to both built-in material tables.
    let surfaces = if part_class
        && mesh == MeshKind::Block
        && material_id == 256
        && mv_ref.and_then(|v| material_variant_from_ref(doc, v)).is_none()
        && !placeholder
        && mesh_asset.is_none()
        && draw_size == size
    {
        surfaces_of(inst)
    } else {
        0
    };
    // Instances whose CFrame moves this part's drawing: the Bones skinning
    // it (skin.rs) and, for the body part that draws a fitted garment, the
    // other body parts (the garment is skinned to them, wrap.rs).
    let mut motion_deps = if class == "MeshPart" {
        crate::skin::deps_of(doc, r, mesh_asset.as_ref().map(|a| a.id.as_str()))
    } else {
        Vec::new()
    };
    let skinned = !motion_deps.is_empty();
    if class == "MeshPart" && crate::wrap::draws_garment(doc, inst.parent(), r) {
        if let Some(m) = doc.dom.get_by_ref(inst.parent()) {
            for c in m.children() {
                if *c != r && doc.dom.get_by_ref(*c).is_some_and(|i| i.children().iter().any(|k| doc.class_of(*k).is_some_and(|x| x == "WrapTarget"))) {
                    motion_deps.push(*c);
                }
            }
        }
    }
    deps.extend(motion_deps.iter().copied());
    Some(ScenePart {
        layer: None,
        r,
        xf,
        size,
        mesh_asset,
        texture_id,
        tex_kind,
        emissive: sa_emissive,
        decals,
        clothing,
        r15_look,
        locked,
        variant: has_variant,
        variant_pack: if has_variant {
            mv_ref.and_then(|v| material_variant_pack_from_ref(doc, v))
        } else {
            None
        },
        decal_size: if head_mesh || legacy_shape { draw_size } else { size },
        decal_offset: if legacy_shape { draw_offset } else { Vec3::ZERO },
        // A skinned MeshPart redraws when a Bone or its FaceControls changes (skin.rs).
        skinned,
        deps,
        motion_deps,
        draw_offset,
        draw_rot,
        light,
        draw: PartDraw {
            xf: Xform {
                pos: xf.pos + xf.rot * draw_offset,
                rot: xf.rot * draw_rot,
            },
            size: draw_size,
            // Textured meshes: Studio's mesh shaders square texel × vertex /
            // instance colour only; the per-Material darkening (measured on
            // untextured cubes) doesn't apply (Map 2 in an offline Studio: a
            // CorrodedMetal MeshPart reads exactly mean(texel²), 2026-11-08).
            color: texture_tint.map(|t| t.to_array()).unwrap_or([
                srgb_to_linear(rgb[0]) * albedo[0],
                srgb_to_linear(rgb[1]) * albedo[1],
                srgb_to_linear(rgb[2]) * albedo[2],
            ]),
            alpha,
            mesh,
            material,
            placeholder,
            reflectance: if flat_texture { 0.0 } else { reflectance },
            custom_mesh: None,
            texture: None,
            tex_mode: crate::render::TexMode::None,
            uvt: PartDraw::NO_UVT,
            emissive: [0.0; 3],
            tex_albedo: 1.0,
            surfaces,
            material_id,
            mat_layer: -1,
            surface_tint,
            tex_pixelated,
            cast_shadow,
        },
    })
}

/// The ground grid, drawn just above the baseplate top.
// ---------------------------------------------------------------- decals
// (drawn by the viewport's parts and by skin.rs's skinned meshes)

/// Where a face's Decal / Texture image lands on a part, in its unit box
/// (Enum.NormalId: Right 0, Top 1, Back 2, Left 3, Bottom 4, Front 5),
/// as Studio 0.747 maps it: seen from outside, the image upright and not
/// mirrored (checks/mesh-deform/tools/decalprobe.py, a grid image on all
/// six faces of a Part: Front u runs toward −X, Back toward +X, Top's u
/// toward −X and v toward −Z).
pub fn decal_face_uv(face: u32, v: Vec3) -> glam::Vec2 {
    match face {
        0 => glam::Vec2::new(0.5 - v.z, 0.5 - v.y),
        1 => glam::Vec2::new(0.5 - v.x, 0.5 - v.z),
        2 => glam::Vec2::new(v.x + 0.5, 0.5 - v.y),
        3 => glam::Vec2::new(v.z + 0.5, 0.5 - v.y),
        4 => glam::Vec2::new(v.x + 0.5, 0.5 - v.z),
        _ => glam::Vec2::new(0.5 - v.x, 0.5 - v.y),
    }
}

/// The face whose Decal a mesh triangle takes, unless the decal goes through
/// the mesh's own UVs (`DecalDesc::mesh_uvs`): its geometric normal's
/// largest axis (mesh space). Studio 0.747: a quad turned 44° from Front
/// takes the Front image, 46° doesn't (about either axis, skinned or not,
/// Size × (1, 1, 3) the same); a triangle's vertex normals don't count.
pub fn decal_face_of(n: Vec3) -> Option<u32> {
    let a = n.abs();
    if a.max_element() <= 0.0 || !n.is_finite() {
        return None;
    }
    Some(if a.x >= a.y && a.x >= a.z {
        if n.x > 0.0 { 0 } else { 3 }
    } else if a.y >= a.z {
        if n.y > 0.0 { 1 } else { 4 }
    } else if n.z > 0.0 {
        2
    } else {
        5
    })
}

pub fn grid_lines(out: &mut Vec<LineVertex>, step: f32) {
    grid_lines_at(out, step, [0.0, 0.0]);
}

/// Editor ground grid centered near `center_xz` (snapped to the 4-step major
/// interval) so the grid remains visible when flying far from the origin.
pub fn grid_lines_at(out: &mut Vec<LineVertex>, step: f32, center_xz: [f32; 2]) {
    let ext = mech::GRID_EXTENT as f64;
    let step_d = if step > 0.0 { step as f64 } else { mech::GRID_SPACING as f64 };
    let n = (ext / step_d) as i32;
    let major_step = 4.0 * step_d;
    let cx = if center_xz[0].is_finite() {
        (center_xz[0] as f64 / major_step).round() * major_step
    } else {
        0.0
    };
    let cz = if center_xz[1].is_finite() {
        (center_xz[1] as f64 / major_step).round() * major_step
    } else {
        0.0
    };
    let y = 0.1;
    let min_x = (cx - ext) as f32;
    let max_x = (cx + ext) as f32;
    let min_z = (cz - ext) as f32;
    let max_z = (cz + ext) as f32;
    for i in -n..=n {
        let tx = (cx + i as f64 * step_d) as f32;
        let tz = (cz + i as f64 * step_d) as f32;
        let major = i % 4 == 0;
        let c = if major {
            Vec4::new(1.0, 1.0, 1.0, 0.32)
        } else {
            Vec4::new(1.0, 1.0, 1.0, 0.14)
        };
        for (a, b) in [
            (Vec3::new(tx, y, min_z), Vec3::new(tx, y, max_z)),
            (Vec3::new(min_x, y, tz), Vec3::new(max_x, y, tz)),
        ] {
            out.push(LineVertex {
                pos: a.to_array(),
                color: c.to_array(),
            });
            out.push(LineVertex {
                pos: b.to_array(),
                color: c.to_array(),
            });
        }
    }
}

/// BrickColor lookup for the properties panel swatch.
pub fn brick_rgb(b: BrickColor) -> [u8; 3] {
    let c = b.to_color3uint8();
    [c.r, c.g, c.b]
}

#[cfg(test)]
mod tint_tests {
    use super::*;
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    #[test]
    fn serialized_material_generation_precedes_api_default() {
        for (property, value) in [("Use2022MaterialsXml", true), ("Use2022MaterialsXml", false), ("Use2022Materials", true)] {
            let service = InstanceBuilder::new("MaterialService").with_property(property, value);
            let doc = Document::from_play_dom(WeakDom::new(
                InstanceBuilder::new("DataModel").with_child(service)), "materials".into());
            assert_eq!(use_2022_materials(&doc), value, "{property}");
        }
    }

    #[test]
    fn toggling_material_service_use2022_triggers_full_and_terrain_sync() {
        let ms = InstanceBuilder::new("MaterialService").with_property("Use2022MaterialsXml", false);
        let ms_ref = ms.referent();
        let part = InstanceBuilder::new("Part")
            .with_property("Material", rbx_dom_weak::types::Enum::from_u32(1280)); // Grass
        let ws = InstanceBuilder::new("Workspace").with_child(part);
        let mut doc = Document::from_play_dom(
            WeakDom::new(InstanceBuilder::new("DataModel").with_child(ws).with_child(ms)),
            "materials".into(),
        );
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        let _ = scene.take_changes();
        scene.terrain_dirty = false;

        doc.set_props(
            "Toggle 2022 Materials",
            vec![
                (ms_ref, rbx_dom_weak::ustr("Use2022Materials"), rbx_dom_weak::types::Variant::Bool(true)),
                (ms_ref, rbx_dom_weak::ustr("Use2022MaterialsXml"), rbx_dom_weak::types::Variant::Bool(true)),
            ],
            None,
        );
        assert!(use_2022_materials(&doc));
        scene.sync(&mut doc);
        let changes = scene.take_changes();
        assert!(changes.full, "toggling MaterialService.Use2022Materials must trigger full scene rebuild");
        assert!(scene.terrain_dirty, "toggling MaterialService.Use2022Materials must mark terrain dirty");
    }

    #[test]
    fn mesh_texture_selects_flat_shader_before_base_material() {
        use rbx_dom_weak::types::{Content, ContentId, Enum};
        let mesh = |material| InstanceBuilder::new("MeshPart")
            .with_property("MeshId", ContentId::from("rbxassetid://1"))
            .with_property("Material", Enum::from_u32(material))
            .with_property("Reflectance", 1.0f32);
        let draw = |part: InstanceBuilder| {
            let r = part.referent();
            let doc = Document::from_play_dom(WeakDom::new(
                InstanceBuilder::new("DataModel").with_child(part)), "texture".into());
            part_draw(&doc, doc.dom.get_by_ref(r).unwrap()).unwrap().draw
        };

        for id in [288, 1568, 272, 256] {
            let p = draw(mesh(id).with_property("TextureContent", Content::from_uri("rbxassetid://2")));
            assert_eq!(p.material_id, id);
            assert_eq!(p.material, 0.0);
            assert_eq!(p.reflectance, 0.0);
        }
        let textured = |id| mesh(id).with_property("TextureID", ContentId::from("rbxassetid://2"));
        assert_eq!(draw(textured(288)).material, 0.0);
        assert_eq!(draw(textured(1584)).alpha, 0.5);
        assert_eq!(draw(mesh(1568)).material, 3.0);
        let decal = InstanceBuilder::new("Decal").with_property("Texture", ContentId::from("rbxassetid://3"));
        let plain = mesh(288).with_property("TextureID", ContentId::from("")).with_child(decal);
        assert_eq!(draw(plain).material, 1.0);

        // Studio 0.750 rounds the effective f32 value for 0.01 just below 0.01.
        for (t, local, opaque) in [(0.01f32, 0.0f32, true), (0.010001, 0.0, false),
                                   (0.0, 0.01, true), (0.005, 0.005, true), (0.005, 0.01, false)] {
            let p = draw(textured(288).with_property("Transparency", t)
                .with_property("LocalTransparencyModifier", local));
            assert_eq!(p.alpha == 1.0, opaque, "T={t}, LTM={local}");
            assert_eq!(p.material, 0.0);
        }
        // Vertex alpha alone uses the same boundary as a texture. A
        // translucent overlay sharing the mesh must still use its alpha.
        for (t, opaque) in [(0.01f32, true), (0.0101, false), (0.02, false)] {
            let p = draw(mesh(272).with_property("Transparency", t));
            assert_eq!(p.alpha == 1.0, opaque, "untextured mesh at {t}");
        }
    }

    #[test]
    fn unclamped_reflectance_and_neg_inf_forcefield_and_near_invisible_glass() {
        use rbx_dom_weak::types::Enum;
        let eval = |b: InstanceBuilder| {
            let r = b.referent();
            let doc = Document::from_play_dom(
                WeakDom::new(InstanceBuilder::new("DataModel").with_child(b)),
                "ws3".into(),
            );
            part_draw(&doc, doc.dom.get_by_ref(r).unwrap()).unwrap()
        };
        let p_refl = eval(
            InstanceBuilder::new("Part")
                .with_property("Material", Enum::from_u32(256))
                .with_property("Reflectance", 666.0f32),
        );
        assert_eq!(p_refl.draw.reflectance, 666.0);

        let p_glass = eval(
            InstanceBuilder::new("Part")
                .with_property("Material", Enum::from_u32(1568))
                .with_property("Transparency", 0.99999994f32),
        );
        assert!(p_glass.draw.alpha > 0.0 && p_glass.draw.alpha < 1e-6);

        let p_ff = eval(
            InstanceBuilder::new("Part")
                .with_property("Material", Enum::from_u32(1584))
                .with_property("Transparency", f32::NEG_INFINITY)
                .with_property("CastShadow", true),
        );
        assert!(p_ff.draw.alpha > 1.5);
        assert!(p_ff.draw.cast_shadow);
        assert!(p_ff.light.is_some());

        // Glass preserves unclamped Transparency >= 1 (alpha = 0, -1, -9 -> eta = 1.0, 2.02, 34.66)
        // and MagnifyingLense Transparency = 0.45 (alpha = 0.55 -> eta = 0.72885).
        let eta = |alpha: f32| {
            let t = 1.0 - alpha;
            0.66 + (1.0 - 0.66) * t * t
        };
        for (trans, want_alpha, want_eta) in [
            (0.45f32, 0.55f32, 0.72885f32),
            (1.0, 0.0, 1.0),
            (2.0, -1.0, 2.02),
            (10.0, -9.0, 34.66),
        ] {
            let g = eval(
                InstanceBuilder::new("Part")
                    .with_property("Material", Enum::from_u32(1568))
                    .with_property("Transparency", trans),
            );
            assert!((g.draw.alpha - want_alpha).abs() < 1e-5, "T={trans} alpha={}", g.draw.alpha);
            assert!((eta(g.draw.alpha) - want_eta).abs() < 1e-4, "T={trans} eta={}", eta(g.draw.alpha));
        }
    }

    #[test]
    fn legacy_file_mesh_texture_suppresses_neon_emission() {
        use rbx_dom_weak::types::{ContentId, Enum};
        for class in ["SpecialMesh", "FileMesh"] {
            let mut mesh = InstanceBuilder::new(class)
                .with_property("MeshId", ContentId::from("rbxassetid://1"))
                .with_property("TextureId", ContentId::from("rbxassetid://2"));
            if class == "SpecialMesh" {
                mesh = mesh.with_property("MeshType", Enum::from_u32(5));
            }
            let part = InstanceBuilder::new("Part").with_property("Material", Enum::from_u32(288)).with_child(mesh);
            let r = part.referent();
            let doc = Document::from_play_dom(WeakDom::new(
                InstanceBuilder::new("DataModel").with_child(part)), "texture".into());
            let p = part_draw(&doc, doc.dom.get_by_ref(r).unwrap()).unwrap();
            assert_eq!(p.texture_id.as_deref(), Some("rbxassetid://2"));
            assert_eq!(p.draw.material, 0.0);
        }
    }

    #[test]
    fn r6_custom_textured_head_suppresses_face_decal_while_standard_head_keeps_it() {
        use rbx_dom_weak::types::{ContentId, Enum};
        let build_rig = |rig_type: u32, mesh_type: u32, mesh_id: &str, tex_id: &str| {
            let mut mesh = InstanceBuilder::new("SpecialMesh")
                .with_property("MeshType", Enum::from_u32(mesh_type));
            if !mesh_id.is_empty() {
                mesh = mesh.with_property("MeshId", ContentId::from(mesh_id));
            }
            if !tex_id.is_empty() {
                mesh = mesh.with_property("TextureId", ContentId::from(tex_id));
            }
            let face = InstanceBuilder::new("Decal")
                .with_name("face")
                .with_property("Face", Enum::from_u32(5))
                .with_property("Texture", ContentId::from("rbxasset://textures/face.png"));
            let head = InstanceBuilder::new("Part")
                .with_name("Head")
                .with_child(mesh)
                .with_child(face);
            let head_ref = head.referent();
            let hum = InstanceBuilder::new("Humanoid")
                .with_property("RigType", Enum::from_u32(rig_type));
            let rig = InstanceBuilder::new("Model").with_child(hum).with_child(head);
            let doc = Document::from_play_dom(
                WeakDom::new(InstanceBuilder::new("DataModel").with_child(rig)),
                "r6-head".into(),
            );
            part_draw(&doc, doc.dom.get_by_ref(head_ref).unwrap()).unwrap()
        };

        // Standard R6 Head (MeshType=Head, no TextureId) keeps its face decal.
        let std_head = build_rig(0, 0, "", "");
        assert_eq!(std_head.decals.len(), 1);
        assert_eq!(std_head.decals[0].id, "rbxasset://textures/face.png");

        // Untextured FileMesh R6 Head (classic head shapes) keeps its face decal.
        let untex_head = build_rig(0, 5, "rbxassetid://101399032196301", "");
        assert_eq!(untex_head.decals.len(), 1);

        // Custom textured FileMesh R6 Head suppresses its face decal.
        let custom_head = build_rig(0, 5, "rbxassetid://101399032196301", "rbxassetid://80326249811329");
        assert!(custom_head.decals.is_empty());
        assert_eq!(custom_head.texture_id.as_deref(), Some("rbxassetid://80326249811329"));
    }

    #[test]
    fn file_mesh_texture_uses_vertex_color() {
        let mesh = InstanceBuilder::new("SpecialMesh")
            .with_property("MeshType", rbx_dom_weak::types::Enum::from_u32(5))
            .with_property("MeshId", rbx_dom_weak::types::ContentId::from("rbxassetid://1"))
            .with_property("TextureId", rbx_dom_weak::types::ContentId::from("rbxassetid://2"))
            .with_property("VertexColor", rbx_dom_weak::types::Vector3::new(0.5, 1.0, 0.25));
        let part = InstanceBuilder::new("Part").with_child(mesh);
        let r = part.referent();
        let doc = Document::from_play_dom(WeakDom::new(
            InstanceBuilder::new("DataModel").with_child(part)), "tint".into());
        let p = part_draw(&doc, doc.dom.get_by_ref(r).unwrap()).unwrap();
        assert_eq!(p.tex_kind, crate::render::TexMode::OpaqueTinted);
        assert!((p.draw.color[0] / p.draw.color[1] - 0.25).abs() < 1e-6);
        assert!((p.draw.color[2] / p.draw.color[1] - 0.0625).abs() < 1e-6);
    }

    /// A CharacterMesh scales with its limb over the standard R6 size and
    /// sits by its own origin (Studio 0.747: the Boy
    /// package on a game's 1.46× rig fills the limbs; rustudio drew it at 1×).
    #[test]
    fn character_mesh_scales_with_its_limb() {
        let size = |x: f32, y: f32, z: f32| rbx_dom_weak::types::Vector3::new(x, y, z);
        let cm = |part: u32, id: i64| InstanceBuilder::new("CharacterMesh")
            .with_property("BodyPart", rbx_dom_weak::types::Enum::from_u32(part))
            .with_property("MeshId", id);
        let torso = InstanceBuilder::new("Part").with_name("Torso").with_property("Size", size(2.93, 2.93, 1.46));
        let arm = InstanceBuilder::new("Part").with_name("Left Arm").with_property("Size", size(1.46, 2.93, 1.46));
        let (tr, ar) = (torso.referent(), arm.referent());
        let model = InstanceBuilder::new("Model")
            .with_child(InstanceBuilder::new("Humanoid"))
            .with_child(torso)
            .with_child(arm)
            .with_child(cm(1, 376169183))
            .with_child(cm(2, 279174949));
        let doc = Document::from_play_dom(WeakDom::new(
            InstanceBuilder::new("DataModel").with_child(model)), "charmesh".into());
        for (r, id, scale) in [(tr, "rbxassetid://376169183", Vec3::new(1.465, 1.465, 1.46)), (ar, "rbxassetid://279174949", Vec3::new(1.46, 1.465, 1.46))] {
            let p = part_draw(&doc, doc.dom.get_by_ref(r).unwrap()).unwrap();
            let a = p.mesh_asset.expect("the CharacterMesh");
            assert_eq!(a.id, id);
            assert!(!a.fit_to_part && a.origin);
            assert!((a.scale - scale).length() < 1e-5, "{:?}", a.scale);
        }
    }

    /// Studio puts a Decal or Texture on a SpecialMesh's mesh file (FileMesh
    /// or Head) through the mesh's own UVs, whatever its Face. Brick and
    /// Sphere keep it to the face, and a MeshPart ignores its SpecialMesh.
    #[test]
    fn decals_on_a_file_mesh_take_the_meshs_uvs() {
        use rbx_dom_weak::types::{ContentId, Enum};
        let on_mesh = |class: &str, mesh_type: Option<u32>| {
            let mut part = InstanceBuilder::new(class);
            for (decal, face) in [("Decal", 5), ("Texture", 1)] {
                part.add_child(
                    InstanceBuilder::new(decal)
                        .with_property("Texture", ContentId::from("rbxassetid://3"))
                        .with_property("Face", Enum::from_u32(face)),
                );
            }
            if let Some(kind) = mesh_type {
                part.add_child(
                    InstanceBuilder::new("SpecialMesh")
                        .with_property("MeshType", Enum::from_u32(kind))
                        .with_property("MeshId", ContentId::from("rbxassetid://1")),
                );
            }
            let r = part.referent();
            let doc = Document::from_play_dom(WeakDom::new(InstanceBuilder::new("DataModel").with_child(part)), "decals".into());
            let p = part_draw(&doc, doc.dom.get_by_ref(r).unwrap()).unwrap();
            assert_eq!(p.decals.len(), 2, "{class} {mesh_type:?}");
            p.decals.iter().map(|d| d.mesh_uvs).collect::<Vec<_>>()
        };
        for kind in [0, 5] {
            assert_eq!(on_mesh("Part", Some(kind)), [true, true], "MeshType {kind}");
        }
        for (class, kind) in [("Part", None), ("Part", Some(3)), ("Part", Some(6)), ("MeshPart", None), ("MeshPart", Some(5))] {
            assert_eq!(on_mesh(class, kind), [false, false], "{class} {kind:?}");
        }
    }

    /// A SpecialMesh file mesh is placed by its own origin, as Studio does.
    #[test]
    fn file_mesh_is_placed_by_its_origin() {
        let sm = InstanceBuilder::new("SpecialMesh")
            .with_property("MeshType", rbx_dom_weak::types::Enum::from_u32(5))
            .with_property("MeshId", rbx_dom_weak::types::ContentId::from("rbxassetid://13070796"));
        let part = InstanceBuilder::new("Part").with_name("Handle").with_child(sm);
        let r = part.referent();
        let doc = Document::from_play_dom(WeakDom::new(InstanceBuilder::new("DataModel").with_child(part)), "filemesh".into());
        let p = part_draw(&doc, doc.dom.get_by_ref(r).unwrap()).unwrap();
        let a = p.mesh_asset.expect("the file mesh");
        assert_eq!(a.id, "rbxassetid://13070796");
        assert!(a.origin && !a.fit_to_part);
    }

    #[test]
    fn character_mesh_negative_i32_id_unwraps_to_u32() {
        let size = |x: f32, y: f32, z: f32| rbx_dom_weak::types::Vector3::new(x, y, z);
        let cm = InstanceBuilder::new("CharacterMesh")
            .with_property("BodyPart", rbx_dom_weak::types::Enum::from_u32(3))
            .with_property("MeshId", -1709562747i64);
        let arm = InstanceBuilder::new("Part")
            .with_name("Right Arm")
            .with_property("Size", size(1.0, 2.0, 1.0));
        let ar = arm.referent();
        let model = InstanceBuilder::new("Model")
            .with_child(InstanceBuilder::new("Humanoid"))
            .with_child(arm)
            .with_child(cm);
        let doc = Document::from_play_dom(
            WeakDom::new(InstanceBuilder::new("DataModel").with_child(model)),
            "charmesh-neg".into(),
        );
        let p = part_draw(&doc, doc.dom.get_by_ref(ar).unwrap()).unwrap();
        let a = p.mesh_asset.expect("the unwrapped CharacterMesh");
        assert_eq!(a.id, "rbxassetid://2585404549");
    }
}

/// Resolves a CharacterMesh's asset URI. Legacy XML files serialized MeshId
/// as a signed 32-bit `<int>`, wrapping asset IDs above `i32::MAX` into
/// negative numbers (`-1709562747` → `2585404549`); reinterpret those as u32.
fn character_mesh_asset_id(doc: &Document, r: Ref) -> Option<String> {
    let from_signed = |n: i64| -> Option<String> {
        if n > 0 {
            Some(format!("rbxassetid://{n}"))
        } else if n < 0 && n >= i32::MIN as i64 {
            Some(format!("rbxassetid://{}", (n as i32) as u32))
        } else {
            None
        }
    };
    match doc.prop(r, "MeshId") {
        Some(Variant::Int64(n)) if n != 0 => {
            if let Some(id) = from_signed(n) {
                return Some(id);
            }
        }
        Some(Variant::Int32(n)) if n != 0 => {
            return Some(format!("rbxassetid://{}", n as u32));
        }
        _ => {}
    }
    let content = content_string(doc.prop(r, "MeshContent"))?;
    if let Some(rest) = content.trim().strip_prefix("rbxassetid://") {
        if let Ok(n) = rest.parse::<i64>() {
            if let Some(id) = from_signed(n) {
                return Some(id);
            }
        }
    }
    Some(content)
}

/// A mesh of the Studio install's content/avatar (the classic head, R6
/// limbs) as an engine-generated id: the engine picks these files, not the
/// place, so they still draw while scripts run, when local paths aren't
/// place content (assets::place_content_allowed). Read once per file.
fn studio_avatar_mesh(rel: &str) -> Option<String> {
    static IDS: std::sync::Mutex<Option<std::collections::HashMap<String, Option<String>>>> =
        std::sync::Mutex::new(None);
    let mut g = IDS.lock().ok()?;
    g.get_or_insert_with(Default::default)
        .entry(rel.to_string())
        .or_insert_with(|| {
            let bytes = rustudio_core::assets::read_studio_file(&format!("content/avatar/{rel}"))?.as_ref().clone();
            let id = format!("rbxtemp://rustudio/avatar/{rel}");
            rustudio_core::assets::register_generated(&id, bytes);
            Some(id)
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;

    #[test]
    fn scripted_part_uses_constructor_surfaces_until_overridden() {
        let mut doc = Document::new_place();
        let root = doc.default_parent();
        let part = doc.insert(root, InstanceBuilder::new("Part"));
        assert_eq!(surfaces_of(doc.dom.get_by_ref(part).unwrap()), (1 << 3) | (3 << 12));
        let smooth = doc.insert(root, InstanceBuilder::new("Part")
            .with_property("TopSurface", rbx_dom_weak::types::Enum::from_u32(0))
            .with_property("BottomSurface", rbx_dom_weak::types::Enum::from_u32(0)));
        assert_eq!(surfaces_of(doc.dom.get_by_ref(smooth).unwrap()), 0);
    }

    #[test]
    fn viewport_scene_handles_a_frame_removed_since_gui_draw() {
        let mut doc = Document::new_place();
        let root = doc.default_parent();
        let removed = doc.insert(root, InstanceBuilder::new("ViewportFrame"));
        let live = doc.insert(root, InstanceBuilder::new("ViewportFrame"));
        let part = doc.insert(live, InstanceBuilder::new("Part"));

        let mut scene = Scene::viewport_frames();
        scene.set_viewport_frames(&doc, &HashSet::from([live]));
        scene.sync(&mut doc);
        let last_drawn = HashSet::from([removed, live]);
        assert_eq!(doc.remove(&[removed]), 1);
        scene.set_viewport_frames(&doc, &last_drawn);
        scene.sync(&mut doc);

        assert_eq!(scene.parts.len(), 1);
        assert_eq!(scene.parts[0].r, part);
        assert_eq!(scene.parts[0].layer, Some(live));
    }

    /// An R15 body part's clothing atlas takes its cell colours from its
    /// siblings, not their CFrames: a moving sibling is a transform write
    /// (`moved`), its Color redraws the atlas, physics state nothing.
    #[test]
    fn a_moving_body_part_leaves_its_siblings_alone() {
        use rbx_dom_weak::types::{CFrame, Color3uint8, Matrix3, Vector3};
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let at = |y: f32| Variant::CFrame(CFrame::new(Vector3::new(0.0, y, 0.0), Matrix3::identity()));
        let model = doc.insert(ws, InstanceBuilder::new("Model").with_name("Avatar"));
        doc.insert(model, InstanceBuilder::new("Humanoid"));
        doc.insert(model, InstanceBuilder::new("Shirt").with_property("ShirtTemplate", Variant::String("rbxassetid://1".into())));
        let part = |name: &str, mesh: &str, y: f32| {
            InstanceBuilder::new("MeshPart")
                .with_name(name)
                .with_property("MeshId", Variant::String(mesh.into()))
                .with_property("CFrame", at(y))
        };
        let upper = doc.insert(model, part("UpperTorso", "rbxassetid://2", 4.0));
        let lower = doc.insert(model, part("LowerTorso", "rbxassetid://3", 3.0));
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        scene.take_changes();
        assert!(scene.get(upper).is_some_and(|p| p.deps.contains(&lower) && !p.motion_deps.contains(&lower)));

        doc.set_prop_live(lower, rbx_dom_weak::ustr("CFrame"), at(2.0));
        scene.sync(&mut doc);
        let c = scene.take_changes();
        assert_eq!(c.moved, vec![lower]);
        assert!(c.changed.is_empty() && c.restyled.is_empty(), "a move re-read {:?} {:?}", c.changed, c.restyled);

        doc.set_prop_live(lower, rbx_dom_weak::ustr("Color"), Variant::Color3uint8(Color3uint8::new(10, 20, 30)));
        scene.sync(&mut doc);
        let c = scene.take_changes();
        assert_eq!(c.restyled, vec![lower]);
        assert_eq!(c.changed, vec![upper]);

        doc.set_prop_live(lower, rbx_dom_weak::ustr("NetworkIsSleeping"), Variant::Bool(true));
        doc.set_prop_live(lower, rbx_dom_weak::ustr("AssemblyLinearVelocity"), Variant::Vector3(Vector3::new(1.0, 0.0, 0.0)));
        scene.sync(&mut doc);
        let c = scene.take_changes();
        assert!(c.changed.is_empty() && c.moved.is_empty() && c.restyled.is_empty() && c.removed.is_empty());
    }

    /// The light grid keeps each mesh part's CollisionFidelity until the
    /// scene re-reads the part (game_view `lightgrid_fids`): a change of it
    /// must re-read the part.
    #[test]
    fn a_collision_fidelity_change_rereads_the_part() {
        use rbx_dom_weak::types::{CFrame, Enum, Matrix3, Vector3};
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let part = doc.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_property("MeshId", Variant::String("rbxassetid://2".into()))
                .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(0.0, 1.0, 0.0), Matrix3::identity()))),
        );
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        scene.take_changes();
        doc.set_prop_live(part, rbx_dom_weak::ustr("CollisionFidelity"), Variant::Enum(Enum::from_u32(1)));
        scene.sync(&mut doc);
        assert_eq!(scene.take_changes().changed, vec![part]);
    }

    /// A SurfaceAppearance whose glow changes and stays lit keeps its images:
    /// the part is restyled. Lighting up or going out picks another
    /// composite: re-read. Either way the scene holds what a fresh read does.
    #[test]
    fn a_glow_that_stays_lit_restyles_the_part() {
        use rbx_dom_weak::types::Color3;
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let part = doc.insert(ws, InstanceBuilder::new("MeshPart").with_property("MeshId", Variant::String("rbxassetid://2".into())));
        let sa = doc.insert(
            part,
            InstanceBuilder::new("SurfaceAppearance")
                .with_property("ColorMap", Variant::String("rbxassetid://3".into()))
                .with_property("EmissiveMask", Variant::String("rbxassetid://4".into()))
                .with_property("EmissiveStrength", Variant::Float32(1.0)),
        );
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        scene.take_changes();
        let strength = |v: f32| ("EmissiveStrength", Variant::Float32(v));
        let tint = |v: f32| ("EmissiveTint", Variant::Color3(Color3::new(v, v, v)));
        let steps = [
            (strength(2.5), true),
            (tint(0.5), true),
            (strength(0.0), false),
            (strength(3.0), false),
            (tint(0.0), false),
            (tint(1.0), false),
            (strength(0.001), true),
        ];
        for ((name, v), light) in steps {
            doc.set_prop_live(sa, rbx_dom_weak::ustr(name), v.clone());
            scene.sync(&mut doc);
            let c = scene.take_changes();
            let (restyled, changed) = if light { (vec![part], vec![]) } else { (vec![], vec![part]) };
            assert_eq!((c.restyled, c.changed), (restyled, changed), "{name} = {v:?}");
            let mut fresh = Scene::default();
            fresh.sync(&mut doc);
            assert!(scene_part_same_visual(scene.get(part).unwrap(), fresh.get(part).unwrap()), "{name} = {v:?}");
        }
        // Written with the value it already had.
        doc.set_prop_live(sa, rbx_dom_weak::ustr("EmissiveStrength"), Variant::Float32(0.001));
        scene.sync(&mut doc);
        let c = scene.take_changes();
        assert!(c.restyled.is_empty() && c.changed.is_empty());
    }

    #[test]
    fn what_a_mesh_is_skinned_to_moving_reposes_it() {
        use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let at = |y: f32| Variant::CFrame(CFrame::new(Vector3::new(0.0, y, 0.0), Matrix3::identity()));
        let model = doc.insert(ws, InstanceBuilder::new("Model").with_name("Avatar"));
        let head = doc.insert(
            model,
            InstanceBuilder::new("MeshPart")
                .with_name("Head")
                .with_property("MeshId", Variant::String("rbxassetid://4".into()))
                .with_property("CFrame", at(5.0)),
        );
        let torso = doc.insert(model, InstanceBuilder::new("Part").with_name("Torso").with_property("CFrame", at(3.0)));
        let bone = doc.insert(head, InstanceBuilder::new("Bone").with_name("Jaw").with_property("CFrame", at(0.0)));
        let neck = doc.insert(
            head,
            InstanceBuilder::new("Motor6D")
                .with_name("Neck")
                .with_property("Part0", Variant::Ref(torso))
                .with_property("Part1", Variant::Ref(head)),
        );
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        scene.take_changes();
        assert!(scene.get(head).is_some_and(|p| p.skinned && p.motion_deps.contains(&bone)));

        // The Bone animating or moving: the mesh is posed again, not re-read.
        for (name, v) in [("Transform", at(0.1)), ("CFrame", at(0.2))] {
            doc.set_prop_live(bone, rbx_dom_weak::ustr(name), v);
            scene.sync(&mut doc);
            let c = scene.take_changes();
            assert_eq!(c.reposed, vec![head], "{name}");
            assert!(c.changed.is_empty() && c.restyled.is_empty(), "{name} re-read {:?}", c.changed);
        }

        // A joint's C0 moves the rest pose of its model's skinned parts:
        // posed again too. Re-pointing it is a new rig: re-read.
        doc.set_prop_live(neck, rbx_dom_weak::ustr("C0"), at(1.0));
        scene.sync(&mut doc);
        let c = scene.take_changes();
        assert_eq!(c.reposed, vec![head]);
        assert!(c.changed.is_empty());
        doc.set_prop_live(neck, rbx_dom_weak::ustr("Part0"), Variant::Ref(Ref::none()));
        scene.sync(&mut doc);
        let c = scene.take_changes();
        assert_eq!(c.changed, vec![head]);
        assert!(c.reposed.is_empty());
    }

    /// A skinned R15 body animating: the Animator's Transform on its Waist
    /// and the CFrame it gives UpperTorso move and re-pose the body parts
    /// the joint is listed by; none is re-read. Re-read every frame, the
    /// ones the viewport's draw budget left for later were drawn where they
    /// had been (a walking avatar's limbs left behind its body).
    #[test]
    fn an_animated_joint_reposes_skinned_body_parts_without_rereading_them() {
        use crate::skin::{cache_base, Base};
        use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
        use rustudio_core::mesh::{Skin, SkinBone};
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let at = |y: f32| Variant::CFrame(CFrame::new(Vector3::new(0.0, y, 0.0), Matrix3::identity()));
        let model = doc.insert(ws, InstanceBuilder::new("Model").with_name("Avatar"));
        let part = |doc: &mut Document, name: &str, mesh: &str, y: f32| {
            doc.insert(
                model,
                InstanceBuilder::new("MeshPart")
                    .with_name(name)
                    .with_property("MeshId", Variant::String(mesh.into()))
                    .with_property("Size", Vector3::new(1.0, 1.0, 1.0))
                    .with_property("InitialSize", Vector3::new(1.0, 1.0, 1.0))
                    .with_property("CFrame", at(y)),
            )
        };
        let lower = part(&mut doc, "LowerTorso", "rbxassetid://9000001", 2.0);
        let upper = part(&mut doc, "UpperTorso", "rbxassetid://9000002", 3.0);
        let waist = doc.insert(
            upper,
            InstanceBuilder::new("Motor6D")
                .with_name("Waist")
                .with_property("Part0", Variant::Ref(lower))
                .with_property("Part1", Variant::Ref(upper))
                .with_property("C0", at(0.5))
                .with_property("C1", at(-0.5)),
        );
        // Each mesh skinned to both body parts across the Waist (S15 / R15).
        for id in ["rbxassetid://9000001", "rbxassetid://9000002"] {
            cache_base(id, Base {
                positions: vec![Vec3::ZERO],
                normals: vec![Vec3::Z],
                uvs: vec![glam::Vec2::ZERO],
                colors: Vec::new(),
                extent: Vec3::ONE,
                center: Vec3::ZERO,
                facs: None,
                whole: true,
                firsts: vec![0],
                corner_unique: vec![0],
                skin: Skin {
                    bones: vec![
                        SkinBone { name: "Root".into(), parent: None, rot: Mat3::IDENTITY, pos: Vec3::ZERO },
                        SkinBone { name: "LowerTorso".into(), parent: Some(0), rot: Mat3::IDENTITY, pos: Vec3::new(0.0, 2.0, 0.0) },
                        SkinBone { name: "UpperTorso".into(), parent: Some(1), rot: Mat3::IDENTITY, pos: Vec3::new(0.0, 1.0, 0.0) },
                    ],
                    corner_bones: vec![[1, 2, 0, 0]],
                    corner_weights: vec![[0.5, 0.5, 0.0, 0.0]],
                    corner_vertex: vec![0],
                    vertex_bones: Vec::new(),
                    vertex_weights: Vec::new(),
                },
            });
        }
        crate::skin::rig_changed();
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        scene.take_changes();
        assert!(
            scene.get(upper).is_some_and(|p| p.skinned && p.deps.contains(&waist)),
            "the Waist is one of UpperTorso's skinning dependencies"
        );

        // One animation frame: the Waist turns and UpperTorso follows.
        let turned = Xform { pos: Vec3::ZERO, rot: Mat3::from_rotation_x(0.3) }.to_cframe();
        doc.set_prop_live(waist, rbx_dom_weak::ustr("Transform"), Variant::CFrame(turned));
        doc.set_prop_live(upper, rbx_dom_weak::ustr("CFrame"), at(3.1));
        scene.sync(&mut doc);
        let c = scene.take_changes();
        assert!(c.changed.is_empty(), "re-read {:?}", c.changed);
        assert_eq!(c.moved, vec![upper]);
        let reposed: std::collections::HashSet<Ref> = c.reposed.iter().copied().collect();
        assert_eq!(reposed, [lower, upper].into_iter().collect());
    }

    /// A weld of a map breaking (removed, disabled) is no rig change for
    /// the skinned parts around: they keep their lookups and are not
    /// re-read. A joint of their own model still is.
    #[test]
    fn a_map_weld_breaking_leaves_skinned_parts_alone() {
        use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let at = |y: f32| Variant::CFrame(CFrame::new(Vector3::new(0.0, y, 0.0), Matrix3::identity()));
        let avatar = doc.insert(ws, InstanceBuilder::new("Model").with_name("Avatar"));
        doc.insert(avatar, InstanceBuilder::new("Humanoid"));
        let head = doc.insert(
            avatar,
            InstanceBuilder::new("MeshPart")
                .with_name("Head")
                .with_property("MeshId", Variant::String("rbxassetid://4".into()))
                .with_property("CFrame", at(5.0)),
        );
        let torso = doc.insert(avatar, InstanceBuilder::new("Part").with_name("Torso").with_property("CFrame", at(3.0)));
        doc.insert(head, InstanceBuilder::new("Bone").with_name("Jaw").with_property("CFrame", at(0.0)));
        let neck = doc.insert(
            head,
            InstanceBuilder::new("Motor6D")
                .with_property("Part0", Variant::Ref(torso))
                .with_property("Part1", Variant::Ref(head)),
        );
        let map = doc.insert(ws, InstanceBuilder::new("Model").with_name("Map"));
        let wall = doc.insert(map, InstanceBuilder::new("Part").with_property("CFrame", at(0.0)));
        let roof = doc.insert(map, InstanceBuilder::new("Part").with_property("CFrame", at(10.0)));
        let weld = |doc: &mut Document| {
            doc.insert(
                wall,
                InstanceBuilder::new("WeldConstraint")
                    .with_property("Part0", Variant::Ref(wall))
                    .with_property("Part1", Variant::Ref(roof)),
            )
        };
        let w1 = weld(&mut doc);
        let w2 = weld(&mut doc);
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        scene.take_changes();
        assert!(scene.get(head).is_some_and(|p| p.skinned));

        doc.remove(&[w1]);
        doc.set_prop_live(w2, rbx_dom_weak::ustr("Enabled"), Variant::Bool(false));
        scene.sync(&mut doc);
        let c = scene.take_changes();
        assert!(!c.changed.contains(&head), "a map weld re-read the skinned head: {:?}", c.changed);

        doc.set_prop_live(neck, rbx_dom_weak::ustr("Enabled"), Variant::Bool(false));
        scene.sync(&mut doc);
        let c = scene.take_changes();
        assert_eq!(c.changed, vec![head]);
    }

    #[test]
    fn surface_appearance_resample_opaque_and_emissive_clamp() {
        use rbx_dom_weak::types::{Color3, Content, ContentId, Enum};
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let host = doc.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_name("SAHost")
                .with_property("MeshId", ContentId::from("rbxassetid://111")),
        );
        let sa = doc.insert(
            host,
            InstanceBuilder::new("SurfaceAppearance")
                .with_property("ColorMapContent", Variant::Content(Content::from_uri("rbxassetid://222")))
                .with_property("ResampleMode", Variant::Enum(Enum::from_u32(1)))
                .with_property("AlphaMode", Variant::Enum(Enum::from_u32(3)))
                .with_property("Color", Variant::Color3(Color3::new(0.5, 0.25, 0.75)))
                .with_property("EmissiveMaskContent", Variant::Content(Content::from_uri("rbxassetid://333")))
                .with_property("EmissiveStrength", Variant::Float32(500.0))
                .with_property("EmissiveTint", Variant::Color3(Color3::new(0.5, 1.0, 2.0))),
        );
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        let p = scene.get(host).expect("host in scene");
        assert!(p.draw.tex_pixelated, "ResampleMode=Pixelated must set tex_pixelated");
        assert_eq!(p.tex_kind, crate::render::TexMode::Opaque, "AlphaMode=Opaque must map to TexMode::Opaque");
        assert_eq!(p.draw.surface_tint, Some([0.5, 0.25, 0.75]));
        let (mask, em) = p.emissive.as_ref().expect("emissive active");
        assert_eq!(mask, "rbxassetid://333");
        // EmissiveStrength clamped to 255.0; EmissiveTint clamped to 0..1 and squared.
        assert!((em[0] - 0.25 * 255.0).abs() < 1e-3, "em={em:?}");
        assert!((em[1] - 1.0 * 255.0).abs() < 1e-3, "em={em:?}");
        assert!((em[2] - 1.0 * 255.0).abs() < 1e-3, "em={em:?}");

        // Live toggle back to ResampleMode=Default updates the part.
        doc.set_prop_live(sa, rbx_dom_weak::ustr("ResampleMode"), Variant::Enum(Enum::from_u32(0)));
        scene.sync(&mut doc);
        assert!(!scene.get(host).unwrap().draw.tex_pixelated);
    }

    #[test]
    fn surface_appearance_texture_pack_and_face_controls_dynamic_head() {
        use rbx_dom_weak::types::{Color3, ContentId, Enum};
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        // SurfaceAppearance with TexturePack only (empty ColorMap): must keep
        // surface_tint + AlphaMode (Cutout) and leave texture_id as None so
        // game_view loads directly from the pack.
        let sa = InstanceBuilder::new("SurfaceAppearance")
            .with_property("TexturePack", ContentId::from("rbxassetid://987654321"))
            .with_property("AlphaMode", Enum::from_u32(1))
            .with_property("Color", Variant::Color3(Color3::new(0.5, 0.25, 0.75)));
        let packed_head = doc.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_name("Head")
                .with_property("MeshId", ContentId::from("rbxassetid://111"))
                .with_property("TextureID", ContentId::from("rbxassetid://222"))
                .with_child(sa),
        );
        // Standalone MeshPart with FaceControls (no Humanoid): treated as
        // character_part so TextureID composites as TexMode::Over.
        let dyn_head = doc.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_name("DynamicHead")
                .with_property("MeshId", ContentId::from("rbxassetid://333"))
                .with_property("TextureID", ContentId::from("rbxassetid://444"))
                .with_child(InstanceBuilder::new("FaceControls")),
        );

        let mut scene = Scene::default();
        scene.sync(&mut doc);

        let p = scene.get(packed_head).expect("packed_head in scene");
        assert_eq!(p.texture_id, None);
        assert_eq!(p.tex_kind, crate::render::TexMode::Cutout);
        assert_eq!(p.draw.surface_tint, Some([0.5, 0.25, 0.75]));

        let d = scene.get(dyn_head).expect("dyn_head in scene");
        assert_eq!(d.texture_id.as_deref(), Some("rbxassetid://444"));
        assert_eq!(d.tex_kind, crate::render::TexMode::Over);
    }

    #[test]
    fn raycast_candidates_matches_linear_scan_across_random_boxes() {
        use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
        use rustudio_core::math::Ray;

        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut next_u32 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 32) as u32
        };
        let mut next_f32 = || next_u32() as f32 / (u32::MAX as f32);
        let mut range = |lo: f32, hi: f32| lo + (hi - lo) * next_f32();

        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        // Add 250 random oriented boxes around the origin.
        for _ in 0..250 {
            let pos = Vec3::new(range(-80.0, 80.0), range(-40.0, 40.0), range(-80.0, 80.0));
            let size = Vec3::new(range(0.5, 12.0), range(0.5, 12.0), range(0.5, 12.0));
            let rot = Mat3::from_euler(
                glam::EulerRot::YXZ,
                range(0.0, std::f32::consts::TAU),
                range(-1.5, 1.5),
                range(0.0, std::f32::consts::TAU),
            );
            let cf = CFrame::new(
                Vector3::new(pos.x, pos.y, pos.z),
                Matrix3::new(
                    Vector3::new(rot.x_axis.x, rot.y_axis.x, rot.z_axis.x),
                    Vector3::new(rot.x_axis.y, rot.y_axis.y, rot.z_axis.y),
                    Vector3::new(rot.x_axis.z, rot.y_axis.z, rot.z_axis.z),
                ),
            );
            doc.insert(
                ws,
                InstanceBuilder::new("Part")
                    .with_property("Size", Vector3::new(size.x, size.y, size.z))
                    .with_property("CFrame", Variant::CFrame(cf)),
            );
        }

        let mut scene = Scene::default();
        scene.sync(&mut doc);
        assert!(scene.parts.len() >= 250);

        let mut total_visited = 0usize;
        let mut rays: Vec<(Vec3, Vec3, f32)> = Vec::new();
        for _ in 0..180 {
            let origin = Vec3::new(range(-100.0, 100.0), range(-50.0, 50.0), range(-100.0, 100.0));
            let target = Vec3::new(range(-60.0, 60.0), range(-30.0, 30.0), range(-60.0, 60.0));
            let dir = (target - origin).normalize_or(Vec3::Z);
            let max_t = if range(0.0, 1.0) < 0.25 { range(5.0, 120.0) } else { f32::INFINITY };
            rays.push((origin, dir, max_t));
        }
        // Axis-aligned rays with zero components, and rays originating inside parts.
        rays.push((Vec3::new(-120.0, 0.0, 0.0), Vec3::X, 300.0));
        rays.push((Vec3::new(0.0, 120.0, 0.0), Vec3::NEG_Y, 300.0));
        rays.push((Vec3::new(0.0, 0.0, -120.0), Vec3::Z, 300.0));
        for sp in scene.parts.iter().take(10) {
            rays.push((sp.xf.pos, Vec3::X, 50.0));
            rays.push((sp.xf.pos, Vec3::new(0.3, -0.7, 0.6).normalize(), 100.0));
        }

        for (origin, dir, max_t) in &rays {
            let ray = Ray { origin: *origin, dir: *dir };
            let mut linear_best: Option<(f32, Ref)> = None;
            for sp in &scene.parts {
                if let Some(t) = ray.hit_obb(&sp.xf, sp.size) {
                    if t >= 0.0 && t <= *max_t && linear_best.is_none_or(|(bt, _)| t < bt) {
                        linear_best = Some((t, sp.r));
                    }
                }
            }

            let mut bvh_best: Option<(f32, Ref)> = None;
            scene.raycast_candidates(*origin, *dir, *max_t, |idx, sp, cur_max| {
                total_visited += 1;
                assert_eq!(scene.parts[idx].r, sp.r);
                if let Some(t) = ray.hit_obb(&sp.xf, sp.size) {
                    if t >= 0.0 && t <= cur_max && bvh_best.is_none_or(|(bt, _)| t < bt) {
                        bvh_best = Some((t, sp.r));
                        return t;
                    }
                }
                cur_max
            });

            match (linear_best, bvh_best) {
                (None, None) => {}
                (Some((lt, lr)), Some((bt, br))) => {
                    assert!((lt - bt).abs() < 1e-4, "t mismatch: linear={lt} ({lr:?}) bvh={bt} ({br:?})");
                    if (lt - bt).abs() == 0.0 {
                        assert_eq!(lr, br);
                    }
                }
                (l, b) => panic!("hit mismatch for ray origin={origin:?} dir={dir:?} max_t={max_t}: linear={l:?} bvh={b:?}"),
            }
        }
        assert!(
            total_visited < rays.len() * scene.parts.len() / 3,
            "BVH failed to prune effectively: visited {total_visited} of {}",
            rays.len() * scene.parts.len()
        );
    }

    #[test]
    fn raycast_candidates_invalidates_after_insert_move_remove_and_rebuild() {
        use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
        use rustudio_core::math::Ray;

        let cf_at = |x: f32, y: f32, z: f32| {
            Variant::CFrame(CFrame::new(Vector3::new(x, y, z), Matrix3::identity()))
        };
        let pick_bvh = |scene: &Scene, origin: Vec3, dir: Vec3| -> Option<(Ref, f32)> {
            let ray = Ray { origin, dir };
            let mut best: Option<(Ref, f32)> = None;
            scene.raycast_candidates(origin, dir, 500.0, |_idx, sp, cur_max| {
                if let Some(t) = ray.hit_obb(&sp.xf, sp.size) {
                    if t >= 0.0 && t <= cur_max && best.is_none_or(|(_, bt)| t < bt) {
                        best = Some((sp.r, t));
                        return t;
                    }
                }
                cur_max
            });
            best
        };

        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let far = doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_property("Size", Vector3::new(4.0, 4.0, 4.0))
                .with_property("CFrame", cf_at(0.0, 20.0, -30.0)),
        );
        let mut scene = Scene::default();
        scene.sync(&mut doc);

        let origin = Vec3::new(0.0, 20.0, 0.0);
        let dir = Vec3::NEG_Z;
        let hit = pick_bvh(&scene, origin, dir).expect("hits far part");
        assert_eq!(hit.0, far);

        // Insert a closer part directly in front of `far`.
        let near = doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_property("Size", Vector3::new(4.0, 4.0, 4.0))
                .with_property("CFrame", cf_at(0.0, 20.0, -10.0)),
        );
        scene.sync(&mut doc);
        let hit = pick_bvh(&scene, origin, dir).expect("hits newly inserted near part");
        assert_eq!(hit.0, near);

        // Move `near` out of the ray path: must hit `far` again.
        doc.set_prop_live(near, rbx_dom_weak::ustr("CFrame"), cf_at(50.0, 20.0, -10.0));
        scene.sync(&mut doc);
        let hit = pick_bvh(&scene, origin, dir).expect("hits far part after moving near away");
        assert_eq!(hit.0, far);

        // Move `near` back into the ray path: must hit `near`.
        doc.set_prop_live(near, rbx_dom_weak::ustr("CFrame"), cf_at(0.0, 20.0, -12.0));
        scene.sync(&mut doc);
        let hit = pick_bvh(&scene, origin, dir).expect("hits near part after moving it back");
        assert_eq!(hit.0, near);

        // Remove `near`: must hit `far` again.
        assert_eq!(doc.remove(&[near]), 1);
        scene.sync(&mut doc);
        let hit = pick_bvh(&scene, origin, dir).expect("hits far part after removing near");
        assert_eq!(hit.0, far);

        // Full rebuild from a fresh document without `far`.
        let mut doc2 = Document::new_place();
        let ws2 = doc2.default_parent();
        let other = doc2.insert(
            ws2,
            InstanceBuilder::new("Part")
                .with_property("Size", Vector3::new(4.0, 4.0, 4.0))
                .with_property("CFrame", cf_at(0.0, 20.0, -25.0)),
        );
        scene.sync(&mut doc2);
        let hit = pick_bvh(&scene, origin, dir).expect("hits part from rebuilt document");
        assert_eq!(hit.0, other);
    }

    #[test]
    fn move_updates_lightgrid_prim_transform() {
        use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let part = doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_property("Size", Vector3::new(12.0, 8.0, 12.0))
                .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(0.0, 4.0, 0.0), Matrix3::identity()))),
        );
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        let lp0 = scene.get(part).unwrap().light.unwrap();
        assert_eq!(lp0.pos, Vec3::new(0.0, 4.0, 0.0));

        // Move and rotate the part via live CFrame update (fast `moved` path).
        let rot = glam::Mat3::from_rotation_y(std::f32::consts::FRAC_PI_2);
        let moved_xf = Xform { pos: Vec3::new(24.0, 6.0, -16.0), rot };
        doc.set_prop_live(part, rbx_dom_weak::ustr("CFrame"), Variant::CFrame(moved_xf.to_cframe()));
        scene.sync(&mut doc);
        let lp1 = scene.get(part).unwrap().light.unwrap();
        let want = crate::lightgrid::Prim::new(lp0.kind, lp0.size, &moved_xf, lp0.transparency);
        assert!((lp1.pos - want.pos).length() < 1e-4, "light prim pos stayed stale: {:?} vs {:?}", lp1.pos, want.pos);
        for (a, b) in lp1.rot.iter().zip(&want.rot) {
            assert!((a - b).abs() < 1e-4, "light prim rot stayed stale: {:?} vs {:?}", lp1.rot, want.rot);
        }
    }

    #[test]
    fn dynamic_bvh_refits_only_valid_unchanged_membership() {
        let mut bvh = PartBvhCache::default();
        let count = BVH_DYNAMIC_MINI_THRESHOLD as u32 + 10;
        for i in 0..=count {
            let lo = Vec3::X * i as f32;
            bvh.part_bounds.push((lo, lo + Vec3::ONE));
            bvh.dynamic_pos.push(u32::MAX);
        }
        for i in 0..count {
            bvh.dynamic.push(i);
            bvh.dynamic_pos[i as usize] = i;
        }
        bvh.refresh_dynamic();
        for (lo, hi) in &mut bvh.part_bounds {
            *lo += Vec3::Y;
            *hi += Vec3::Y;
        }
        assert!(bvh.refit_dynamic());
        assert_eq!(bvh.dynamic_nodes[0].min, Vec3::Y);
        // Replace a member without changing the length. Reusing this
        // partition would miss the new part and double-visit the old one.
        bvh.remove_from_dynamic(0);
        bvh.dynamic_pos[count as usize] = bvh.dynamic.len() as u32;
        bvh.dynamic.push(count);
        bvh.refresh_dynamic();
        assert!(!bvh.dynamic_order.contains(&0));
        assert!(bvh.dynamic_order.contains(&count));
        let former = bvh.part_bounds[1];
        bvh.part_bounds[1] = INVALID_AABB;
        bvh.refresh_dynamic();
        assert!(!bvh.dynamic_order.contains(&1));
        bvh.part_bounds[1] = former;
        bvh.refresh_dynamic();
        assert!(bvh.dynamic_order.contains(&1));
        bvh.part_bounds[1] = (Vec3::splat(2000.0), Vec3::splat(2001.0));
        assert!(!bvh.refit_dynamic(), "large motion should trigger repartitioning");
        bvh.refresh_dynamic();
        assert_eq!(bvh.dynamic_nodes[0].max, Vec3::splat(2001.0));
    }

    #[test]
    fn incremental_bvh_avoids_rebuild_and_matches_linear_scan_under_moves_inserts_and_removes() {
        use rbx_dom_weak::types::{CFrame, Color3, Matrix3, Vector3};
        use rustudio_core::math::Ray;

        let mut seed = 0xfeed_face_cafe_babeu64;
        let mut next_u32 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 32) as u32
        };
        let mut next_f32 = || next_u32() as f32 / (u32::MAX as f32);
        let mut range = |lo: f32, hi: f32| lo + (hi - lo) * next_f32();
        let make_cf = |pos: Vec3, yaw: f32, pitch: f32, roll: f32| {
            let rot = Mat3::from_euler(glam::EulerRot::YXZ, yaw, pitch, roll);
            Variant::CFrame(CFrame::new(
                Vector3::new(pos.x, pos.y, pos.z),
                Matrix3::new(
                    Vector3::new(rot.x_axis.x, rot.y_axis.x, rot.z_axis.x),
                    Vector3::new(rot.x_axis.y, rot.y_axis.y, rot.z_axis.y),
                    Vector3::new(rot.x_axis.z, rot.y_axis.z, rot.z_axis.z),
                ),
            ))
        };

        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let mut refs: Vec<Ref> = Vec::with_capacity(400);
        for _ in 0..400 {
            let pos = Vec3::new(range(-80.0, 80.0), range(-40.0, 40.0), range(-80.0, 80.0));
            let size = Vec3::new(range(0.5, 10.0), range(0.5, 10.0), range(0.5, 10.0));
            let r = doc.insert(
                ws,
                InstanceBuilder::new("Part")
                    .with_property("Size", Vector3::new(size.x, size.y, size.z))
                    .with_property("CFrame", make_cf(pos, range(0.0, 6.28), range(-1.4, 1.4), range(0.0, 6.28))),
            );
            refs.push(r);
        }

        let mut scene = Scene::default();
        scene.sync(&mut doc);

        let verify = |scene: &Scene, tag: &str, seed_val: u64| {
            let mut s = seed_val;
            let mut nu = || {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                (s >> 32) as u32
            };
            let mut rf = |lo: f32, hi: f32| lo + (hi - lo) * (nu() as f32 / u32::MAX as f32);

            // 1. Verify raycast_candidates against linear scan + no duplicate visits.
            for _ in 0..80 {
                let origin = Vec3::new(rf(-95.0, 95.0), rf(-45.0, 45.0), rf(-95.0, 95.0));
                let target = Vec3::new(rf(-55.0, 55.0), rf(-25.0, 25.0), rf(-55.0, 55.0));
                let dir = (target - origin).normalize_or(Vec3::Z);
                let ray = Ray { origin, dir };
                let mut lin_best: Option<(f32, Ref)> = None;
                for sp in &scene.parts {
                    if let Some(t) = ray.hit_obb(&sp.xf, sp.size) {
                        if t >= 0.0 && lin_best.is_none_or(|(bt, _)| t < bt) {
                            lin_best = Some((t, sp.r));
                        }
                    }
                }
                let mut bvh_best: Option<(f32, Ref)> = None;
                let mut seen: HashSet<usize> = HashSet::new();
                scene.raycast_candidates(origin, dir, f32::INFINITY, |idx, sp, cur_max| {
                    assert!(seen.insert(idx), "{tag}: duplicate ray visit idx={idx}");
                    assert_eq!(scene.parts[idx].r, sp.r);
                    if let Some(t) = ray.hit_obb(&sp.xf, sp.size) {
                        if t >= 0.0 && t <= cur_max && bvh_best.is_none_or(|(bt, _)| t < bt) {
                            bvh_best = Some((t, sp.r));
                            return t;
                        }
                    }
                    cur_max
                });
                match (lin_best, bvh_best) {
                    (None, None) => {}
                    (Some((lt, _)), Some((bt, _))) => {
                        assert!((lt - bt).abs() < 1e-4, "{tag}: ray t mismatch linear={lt} bvh={bt}");
                    }
                    (l, b) => panic!("{tag}: ray hit mismatch linear={l:?} bvh={b:?}"),
                }
            }

            // 2. Verify query_aabb against linear scan + no duplicate visits.
            for _ in 0..60 {
                let c = Vec3::new(rf(-70.0, 70.0), rf(-35.0, 35.0), rf(-70.0, 70.0));
                let h = Vec3::new(rf(1.0, 20.0), rf(1.0, 15.0), rf(1.0, 20.0));
                let (qmin, qmax) = (c - h, c + h);
                let mut linear_hits: HashSet<Ref> = HashSet::new();
                for sp in &scene.parts {
                    let (lo, hi) = padded_part_aabb(sp);
                    if aabb_valid(lo, hi) && aabb_overlaps(qmin, qmax, lo, hi) {
                        linear_hits.insert(sp.r);
                    }
                }
                let mut bvh_hits: HashSet<Ref> = HashSet::new();
                scene.query_aabb(qmin, qmax, |idx, sp| {
                    assert_eq!(scene.parts[idx].r, sp.r);
                    assert!(bvh_hits.insert(sp.r), "{tag}: duplicate aabb visit {:?}", sp.r);
                    true
                });
                assert_eq!(bvh_hits, linear_hits, "{tag}: query_aabb mismatch");
            }
        };

        // Initial build.
        verify(&scene, "initial", 1);
        assert_eq!(scene.bvh_rebuild_count(), 1);

        // Phase 1: Repeatedly move 12 parts (<= BVH_DYNAMIC_MINI_THRESHOLD) — like dragging a rig!
        for step in 0..5 {
            for &r in &refs[..12] {
                let pos = Vec3::new(range(-70.0, 70.0), range(-30.0, 30.0), range(-70.0, 70.0));
                doc.set_prop_live(r, rbx_dom_weak::ustr("CFrame"), make_cf(pos, range(0.0, 6.28), 0.0, 0.0));
            }
            scene.sync(&mut doc);
            verify(&scene, "small_drag", 100 + step);
            assert_eq!(scene.bvh_rebuild_count(), 1, "dragging 12 parts must not rebuild static BVH");
        }

        // Phase 2: Move 60 parts (> BVH_DYNAMIC_MINI_THRESHOLD) to exercise the mini-BVH overlay.
        for &r in &refs[..60] {
            let pos = Vec3::new(range(-70.0, 70.0), range(-30.0, 30.0), range(-70.0, 70.0));
            doc.set_prop_live(r, rbx_dom_weak::ustr("CFrame"), make_cf(pos, 0.5, 0.2, 0.1));
        }
        scene.sync(&mut doc);
        verify(&scene, "large_drag_mini_bvh", 200);
        assert_eq!(scene.bvh_rebuild_count(), 1, "moving 60 parts must not rebuild static BVH");

        // A coherent move should refit the existing partition. Compare
        // traversal against the live parts, including the new bounds.
        let order = scene.bvh.borrow().dynamic_order.clone();
        assert!(order.len() > BVH_DYNAMIC_MINI_THRESHOLD);
        for &r in &refs[..60] {
            let pos = doc::xform_of(&doc, r).unwrap().pos + Vec3::new(3.0, -5.0, 8.0);
            doc.set_prop_live(r, rbx_dom_weak::ustr("CFrame"), make_cf(pos, 0.5, 0.2, 0.1));
        }
        scene.sync(&mut doc);
        verify(&scene, "refit_mini_bvh", 201);
        assert_eq!(scene.bvh.borrow().dynamic_order, order);

        // Phase 3: Color-only update (no AABB change), size update, swap-removes (middle + last + dynamic),
        // and inserting brand-new parts into freed tail slots.
        doc.set_prop_live(refs[200], rbx_dom_weak::ustr("Color"), Variant::Color3(Color3::new(1.0, 0.2, 0.3)));
        doc.set_prop_live(refs[201], rbx_dom_weak::ustr("Size"), Variant::Vector3(Vector3::new(18.0, 3.0, 9.0)));
        let to_remove = vec![refs[5], refs[150], refs[399], refs[398], refs[10]];
        assert_eq!(doc.remove(&to_remove), to_remove.len());
        scene.sync(&mut doc);
        verify(&scene, "after_mixed_removes", 300);
        assert_eq!(scene.bvh_rebuild_count(), 1);

        // Push brand-new parts (reusing indices that previously belonged to removed static parts).
        for _ in 0..10 {
            let pos = Vec3::new(range(-60.0, 60.0), range(-20.0, 20.0), range(-60.0, 60.0));
            doc.insert(
                ws,
                InstanceBuilder::new("Part")
                    .with_property("Size", Vector3::new(4.0, 4.0, 4.0))
                    .with_property("CFrame", make_cf(pos, 0.0, 0.0, 0.0)),
            );
        }
        scene.sync(&mut doc);
        verify(&scene, "after_repush", 400);
        assert_eq!(scene.bvh_rebuild_count(), 1);
    }

    #[test]
    fn bvh_incremental_growth_avoids_full_rebuild_and_matches_brute_force() {
        use rbx_dom_weak::types::Vector3;
        use rustudio_core::math::Ray;
        let mut doc = Document::empty();
        let ws = doc.insert(doc.dom.root_ref(), InstanceBuilder::new("Workspace"));
        let make_cf = |p: Vec3| Variant::CFrame(Xform { pos: p, rot: glam::Mat3::IDENTITY }.to_cframe());
        let mut refs = Vec::new();
        for i in 0..300 {
            let p = Vec3::new((i % 20) as f32 * 5.0, 2.0, (i / 20) as f32 * 5.0);
            refs.push(doc.insert(
                ws,
                InstanceBuilder::new("Part")
                    .with_property("Size", Vector3::new(3.0, 3.0, 3.0))
                    .with_property("CFrame", make_cf(p)),
            ));
        }
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        let mut initial_hits = 0usize;
        scene.query_aabb(Vec3::new(-10.0, -5.0, -10.0), Vec3::new(200.0, 10.0, 200.0), |_, _| {
            initial_hits += 1;
            true
        });
        assert_eq!(initial_hits, 300);
        assert_eq!(scene.bvh_rebuild_count(), 1);

        // Stream in 2,500 new parts (past the old 2,048 dynamic cap) and verify
        // incremental BVH growth avoids a full rebuild while queries stay exact.
        for i in 300..2800 {
            let p = Vec3::new((i % 50) as f32 * 5.0, 2.0, (i / 50) as f32 * 5.0);
            refs.push(doc.insert(
                ws,
                InstanceBuilder::new("Part")
                    .with_property("Size", Vector3::new(3.0, 3.0, 3.0))
                    .with_property("CFrame", make_cf(p)),
            ));
        }
        scene.sync(&mut doc);
        while scene.has_deferred_sync() {
            scene.sync(&mut doc);
        }
        let mut all_hits = 0usize;
        scene.query_aabb(Vec3::new(-10.0, -5.0, -10.0), Vec3::new(300.0, 10.0, 300.0), |_, _| {
            all_hits += 1;
            true
        });
        assert_eq!(all_hits, 2800);
        assert_eq!(
            scene.bvh_rebuild_count(),
            1,
            "streaming 2,500 new parts must use incremental dynamic BVH without full rebuild"
        );
        // Ray hit against a newly appended part.
        let target = doc::xform_of(&doc, refs[2799]).unwrap().pos;
        let origin = target + Vec3::new(0.0, 20.0, 0.0);
        let dir = Vec3::new(0.0, -1.0, 0.0);
        let ray = Ray { origin, dir };
        let mut best: Option<(f32, Ref)> = None;
        scene.raycast_candidates(origin, dir, 50.0, |_, sp, cur_max| {
            if let Some(t) = ray.hit_obb(&sp.xf, sp.size) {
                if t >= 0.0 && t <= cur_max && best.is_none_or(|(bt, _)| t < bt) {
                    best = Some((t, sp.r));
                    return t;
                }
            }
            cur_max
        });
        assert_eq!(best.map(|(_, r)| r), Some(refs[2799]));
    }

    #[test]
    fn visual_pose_moves_scene_without_mutating_dom_or_team_create() {
        let mut doc = Document::empty();
        let ws = doc.insert(doc.dom.root_ref(), InstanceBuilder::new("Workspace"));
        let rest_xf = Xform {
            pos: Vec3::new(1.0, 2.0, 3.0),
            rot: Mat3::IDENTITY,
        };
        let part = doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_property("Size", rbx_dom_weak::types::Vector3::new(2.0, 2.0, 2.0))
                .with_property("CFrame", Variant::CFrame(rest_xf.to_cframe())),
        );
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        let _ = scene.take_changes();
        let _ = doc.marks_for(doc::Reader::TeamCreate);
        let place_rev_before = doc.place_revision;

        // Pose visually (matching Studio's Animator::stepAnimations + BasePart::notifyVisuallyMoved).
        let posed_xf = Xform {
            pos: Vec3::new(10.0, 20.0, 30.0),
            rot: Mat3::from_rotation_y(0.75),
        };
        doc.set_visual_part_cframe(part, posed_xf);

        // Serialized DOM CFrame, place_revision, and Team Create journal stay untouched!
        assert_eq!(doc.place_revision, place_rev_before);
        match doc.marks_for(doc::Reader::TeamCreate) {
            doc::Marks::Some(m) => assert!(m.is_empty(), "visual pose must not emit Team Create marks: {m:?}"),
            doc::Marks::All => panic!("unexpected Marks::All"),
        }
        let dom_cf = match doc.prop(part, "CFrame") {
            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
            other => panic!("unexpected DOM CFrame: {other:?}"),
        };
        assert!(dom_cf.pos.abs_diff_eq(rest_xf.pos, 1e-5));

        // Local viewport Scene & xform_of immediately reflect the posed transform!
        scene.sync(&mut doc);
        let changes = scene.take_changes();
        assert!(changes.moved.contains(&part));
        assert!(scene.get(part).unwrap().xf.pos.abs_diff_eq(posed_xf.pos, 1e-4));

        // Clearing visual pose immediately snaps Scene back to untouched DOM rest pose!
        doc.clear_all_visual_poses();
        assert_eq!(doc.place_revision, place_rev_before);
        scene.sync(&mut doc);
        let changes = scene.take_changes();
        assert!(changes.moved.contains(&part));
        assert!(scene.get(part).unwrap().xf.pos.abs_diff_eq(rest_xf.pos, 1e-4));
    }

    #[test]
    fn world_y_bounds_tracks_streaming_mutations_without_building_bvh() {
        use rbx_dom_weak::types::Vector3;
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let make = |doc: &mut Document, y: f32| {
            let r = doc.dom.insert(
                ws,
                InstanceBuilder::new("Part")
                    .with_property("Size", Vector3::new(2.0, 4.0, 2.0))
                    .with_property("CFrame", Xform { pos: Vec3::new(0.0, y, 0.0), rot: Mat3::IDENTITY }.to_cframe()),
            );
            doc.mark_tree(r);
            r
        };
        let p_low = make(&mut doc, -10.0);
        let p_mid = make(&mut doc, 5.0);
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        let (lo, hi) = scene.world_y_bounds().expect("initial bounds");
        assert!(lo <= -11.0 && hi >= 6.0);
        assert_eq!(scene.bvh_rebuild_count(), 0, "world_y_bounds must not trigger BVH build");

        // Adding a higher part (above Baseplate's bounding sphere top ~352) expands hi_y in O(1) without touching BVH.
        let p_high = make(&mut doc, 500.0);
        scene.sync(&mut doc);
        let (lo2, hi2) = scene.world_y_bounds().expect("expanded bounds");
        assert!(lo2 <= -11.0 && hi2 >= 501.0);
        assert_eq!(scene.bvh_rebuild_count(), 0);

        // Removing the highest part shrinks hi_y back down without touching BVH.
        doc.dom.destroy(p_high);
        doc.mark_tree(p_high);
        scene.sync(&mut doc);
        let (lo3, hi3) = scene.world_y_bounds().expect("shrunk bounds");
        assert!(lo3 <= -11.0 && hi3 < 400.0, "expected hi3 < 400, got {hi3}");
        assert_eq!(scene.bvh_rebuild_count(), 0);
        let _ = (p_low, p_mid);
    }

    /// Helper: builds an R6 character model with the 5 limb Parts and Head
    /// (with default Plastic material so SmoothPlastic override + surfaces
    /// are also exercised) plus optional Humanoid and CharacterMesh children.
    fn build_r6_model(doc: &mut Document, parent: Ref, with_humanoid: bool, with_char_meshes: bool) -> (Ref, Option<Ref>, [Ref; 5], Ref) {
        use rbx_dom_weak::types::{Enum, Vector3};
        let model = doc.insert(parent, InstanceBuilder::new("Model").with_name("R6Rig"));
        let hum = with_humanoid.then(|| doc.insert(model, InstanceBuilder::new("Humanoid")));
        let limb_names = ["Torso", "Left Arm", "Right Arm", "Left Leg", "Right Leg"];
        let mut limbs = [Ref::none(); 5];
        for (i, name) in limb_names.iter().enumerate() {
            let sz = if i == 0 { Vector3::new(2.0, 2.0, 1.0) } else { Vector3::new(1.0, 2.0, 1.0) };
            limbs[i] = doc.insert(
                model,
                InstanceBuilder::new("Part")
                    .with_name(*name)
                    .with_property("Size", sz)
                    .with_property("Material", Enum::from_u32(256)),
            );
        }
        let head = doc.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("Head")
                .with_property("Size", Vector3::new(2.0, 1.0, 1.0))
                .with_property("Material", Enum::from_u32(256)),
        );
        if with_char_meshes {
            for (bp, id) in [(1u32, 376169183i64), (2, 279174949), (3, 279174886), (4, 376169298), (5, 376169374)] {
                doc.insert(
                    model,
                    InstanceBuilder::new("CharacterMesh")
                        .with_property("BodyPart", Enum::from_u32(bp))
                        .with_property("MeshId", id),
                );
            }
        }
        (model, hum, limbs, head)
    }

    #[test]
    fn removing_and_restoring_humanoid_updates_r6_limb_meshes_and_materials() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let has_builtin_meshes = studio_avatar_mesh("meshes/torso.mesh").is_some();

        // 1. Default R6 rig (studio avatar meshes when available + SmoothPlastic/surfaces).
        let (_model, hum, limbs, head) = build_r6_model(&mut doc, ws, true, false);
        let hum = hum.unwrap();
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        scene.take_changes();

        for &r in &limbs {
            let p = scene.get(r).unwrap();
            assert_eq!(p.draw.material_id, 272);
            assert_eq!(p.draw.surfaces, 0);
            assert!(p.deps.contains(&hum));
            if has_builtin_meshes {
                assert!(p.mesh_asset.is_some(), "expected R6 avatar mesh while Humanoid present");
                assert!(p.draw.placeholder);
            }
        }
        assert_eq!(scene.get(head).unwrap().draw.material_id, 272);

        // Removing the Humanoid must restore all limbs to plain parts.
        assert_eq!(doc.remove(&[hum]), 1);
        scene.sync(&mut doc);
        let c = scene.take_changes();
        for &r in &limbs {
            assert!(c.changed.contains(&r), "limb {r:?} missing from changes.changed on Humanoid remove");
            let p = scene.get(r).unwrap();
            assert!(p.mesh_asset.is_none());
            assert!(!p.draw.placeholder);
            assert_eq!(p.draw.material_id, 256);
            assert_ne!(p.draw.surfaces, 0);
            assert!(!p.deps.contains(&hum));
        }
        assert!(c.changed.contains(&head));
        assert_eq!(scene.get(head).unwrap().draw.material_id, 256);
        assert!(!scene.owners.contains_key(&hum), "stale Humanoid owners must be cleaned up");

        // Undo restores the Humanoid and must restore R6 limb meshes + SmoothPlastic.
        assert!(doc.undo().is_some());
        scene.sync(&mut doc);
        let c = scene.take_changes();
        for &r in &limbs {
            assert!(c.changed.contains(&r), "limb {r:?} missing from changes.changed on Humanoid undo");
            let p = scene.get(r).unwrap();
            assert_eq!(p.draw.material_id, 272);
            assert_eq!(p.draw.surfaces, 0);
            assert!(p.deps.contains(&hum));
            if has_builtin_meshes {
                assert!(p.mesh_asset.is_some());
                assert!(p.draw.placeholder);
            }
        }
        assert!(c.changed.contains(&head));

        // Redo removes the Humanoid again and restores regular parts.
        assert!(doc.redo().is_some());
        scene.sync(&mut doc);
        let c = scene.take_changes();
        for &r in &limbs {
            assert!(c.changed.contains(&r));
            let p = scene.get(r).unwrap();
            assert!(p.mesh_asset.is_none());
            assert_eq!(p.draw.material_id, 256);
            assert_ne!(p.draw.surfaces, 0);
        }
    }

    #[test]
    fn removing_and_adding_humanoid_toggles_character_mesh_r6_limbs() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let (model, hum, limbs, _head) = build_r6_model(&mut doc, ws, true, true);
        let hum = hum.unwrap();
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        scene.take_changes();

        for &r in &limbs {
            let p = scene.get(r).unwrap();
            assert!(p.mesh_asset.is_some(), "expected CharacterMesh while Humanoid present");
            assert!(p.draw.placeholder);
            assert_eq!(p.draw.material_id, 272);
        }

        // Destroying Humanoid permanently (Play-style removal, not in limbo either)
        // must revert CharacterMesh limbs to plain parts.
        doc.dom.destroy(hum);
        doc.mark_tree(hum);
        scene.sync(&mut doc);
        let c = scene.take_changes();
        for &r in &limbs {
            assert!(c.changed.contains(&r));
            let p = scene.get(r).unwrap();
            assert!(p.mesh_asset.is_none(), "CharacterMesh must not apply without Humanoid");
            assert!(!p.draw.placeholder);
            assert_eq!(p.draw.material_id, 256);
            assert_ne!(p.draw.surfaces, 0);
        }

        // Inserting a brand-new Humanoid into the Model restores the CharacterMeshes.
        let hum2 = doc.insert(model, InstanceBuilder::new("Humanoid"));
        scene.sync(&mut doc);
        let c = scene.take_changes();
        for &r in &limbs {
            assert!(c.changed.contains(&r));
            let p = scene.get(r).unwrap();
            assert!(p.mesh_asset.is_some(), "expected CharacterMesh restored after Humanoid insert");
            assert!(p.draw.placeholder);
            assert_eq!(p.draw.material_id, 272);
            assert!(p.deps.contains(&hum2));
        }
    }

    #[test]
    fn reparenting_humanoid_between_r6_models_updates_both_and_cleans_old_owners() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let (_model_a, hum, limbs_a, _head_a) = build_r6_model(&mut doc, ws, true, true);
        let (model_b, _, limbs_b, _head_b) = build_r6_model(&mut doc, ws, false, true);
        let hum = hum.unwrap();
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        scene.take_changes();

        for &r in &limbs_a {
            assert!(scene.get(r).unwrap().mesh_asset.is_some());
        }
        for &r in &limbs_b {
            assert!(scene.get(r).unwrap().mesh_asset.is_none());
        }

        // Reparent Humanoid from Model A to Model B in one operation.
        assert_eq!(doc.reparent(&[hum], model_b), 1);
        scene.sync(&mut doc);
        let c = scene.take_changes();
        for &r in &limbs_a {
            assert!(c.changed.contains(&r), "Model A limb {r:?} must revert on reparent out");
            let p = scene.get(r).unwrap();
            assert!(p.mesh_asset.is_none());
            assert_eq!(p.draw.material_id, 256);
            assert!(!p.deps.contains(&hum));
        }
        for &r in &limbs_b {
            assert!(c.changed.contains(&r), "Model B limb {r:?} must upgrade on reparent in");
            let p = scene.get(r).unwrap();
            assert!(p.mesh_asset.is_some());
            assert_eq!(p.draw.material_id, 272);
            assert!(p.deps.contains(&hum));
        }

        // Subsequent removal of Humanoid from Model B must NOT touch Model A's limbs
        // (verifying stale `owners` entries were cleaned up).
        assert_eq!(doc.remove(&[hum]), 1);
        scene.sync(&mut doc);
        let c = scene.take_changes();
        for &r in &limbs_b {
            assert!(c.changed.contains(&r));
            assert!(scene.get(r).unwrap().mesh_asset.is_none());
        }
        for &r in &limbs_a {
            assert!(!c.changed.contains(&r), "stale Model A limb {r:?} was needlessly re-read");
        }
    }

    #[test]
    fn humanoid_runtime_property_writes_do_not_reread_limbs() {
        use rbx_dom_weak::types::{Enum, Vector3};
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let (_model, hum, limbs, _head) = build_r6_model(&mut doc, ws, true, true);
        let hum = hum.unwrap();
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        scene.take_changes();

        doc.set_prop_live(hum, rbx_dom_weak::ustr("MoveDirection"), Variant::Vector3(Vector3::new(1.0, 0.0, 0.0)));
        doc.set_prop_live(hum, rbx_dom_weak::ustr("Health"), Variant::Float32(75.0));
        doc.set_prop_live(hum, rbx_dom_weak::ustr("Jump"), Variant::Bool(true));
        doc.set_prop_live(hum, rbx_dom_weak::ustr("WalkSpeed"), Variant::Float32(20.0));
        doc.set_prop_live(hum, rbx_dom_weak::ustr("FloorMaterial"), Variant::Enum(Enum::from_u32(256)));
        scene.sync(&mut doc);
        let c = scene.take_changes();
        assert!(
            c.changed.is_empty() && c.restyled.is_empty(),
            "Humanoid prop writes must not re-read limbs: changed={:?} restyled={:?}",
            c.changed,
            c.restyled,
        );
        for &r in &limbs {
            assert!(scene.get(r).unwrap().mesh_asset.is_some());
        }
    }

    #[test]
    fn inserting_character_mesh_into_humanoid_model_updates_sibling_limb() {
        use rbx_dom_weak::types::Enum;
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let (model, _hum, limbs, _head) = build_r6_model(&mut doc, ws, true, false);
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        scene.take_changes();

        let cm = doc.insert(
            model,
            InstanceBuilder::new("CharacterMesh")
                .with_property("BodyPart", Enum::from_u32(1))
                .with_property("MeshId", 376169183i64),
        );
        scene.sync(&mut doc);
        let c = scene.take_changes();
        assert!(c.changed.contains(&limbs[0]));
        assert_eq!(
            scene.get(limbs[0]).unwrap().mesh_asset.as_ref().map(|m| m.id.as_str()),
            Some("rbxassetid://376169183"),
        );

        assert_eq!(doc.remove(&[cm]), 1);
        scene.sync(&mut doc);
        let c = scene.take_changes();
        assert!(c.changed.contains(&limbs[0]));
        assert_ne!(
            scene.get(limbs[0]).unwrap().mesh_asset.as_ref().map(|m| m.id.as_str()),
            Some("rbxassetid://376169183"),
        );
    }

    #[test]
    fn rekey_and_diff_detects_added_and_removed_humanoid() {
        let mut old_doc = Document::new_place();
        let ws = old_doc.workspace().unwrap();
        let (model, _hum, limbs, _head) = build_r6_model(&mut old_doc, ws, false, true);
        let mut scene = Scene::default();
        scene.sync(&mut old_doc);
        scene.take_changes();
        assert!(scene.get(limbs[0]).unwrap().mesh_asset.is_none());

        // Clone old_doc -> new_doc and add a Humanoid in new_doc.
        let (mut new_doc, old_to_new) = old_doc.clone_for_play_mapped("play".into());
        let new_model = old_to_new[&model];
        let new_torso = old_to_new[&limbs[0]];
        let new_hum = new_doc.insert(new_model, InstanceBuilder::new("Humanoid"));

        let res = scene.rekey_and_diff(&old_doc, &mut new_doc, &old_to_new).expect("rekey succeeded");
        assert!(res.changed_any);
        let c = scene.take_changes();
        assert!(c.changed.contains(&new_torso), "added Humanoid must mark torso changed in rekey_and_diff");
        assert!(scene.get(new_torso).unwrap().mesh_asset.is_some());

        // Now clone new_doc -> third_doc and reparent the Humanoid out to Workspace.
        let (mut third_doc, map2) = new_doc.clone_for_play_mapped("edit".into());
        let third_ws = third_doc.workspace().unwrap();
        let third_hum = map2[&new_hum];
        let third_torso = map2[&new_torso];
        assert_eq!(third_doc.reparent(&[third_hum], third_ws), 1);

        let res2 = scene.rekey_and_diff(&new_doc, &mut third_doc, &map2).expect("rekey succeeded");
        assert!(res2.changed_any);
        let c2 = scene.take_changes();
        assert!(c2.changed.contains(&third_torso), "reparented-out Humanoid must mark torso changed in rekey_and_diff");
        assert!(scene.get(third_torso).unwrap().mesh_asset.is_none());
    }

    #[test]
    fn head_special_mesh_uses_native_head_extent_and_r6_clothing_keeps_color3() {
        use rbx_dom_weak::types::{Color3, Enum, Vector3};
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let model = doc.insert(ws, InstanceBuilder::new("Model").with_name("Char"));
        doc.insert(model, InstanceBuilder::new("Humanoid"));
        let head = doc.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("Head")
                .with_property("Size", Vector3::new(2.0, 1.0, 1.0)),
        );
        doc.insert(
            head,
            InstanceBuilder::new("SpecialMesh")
                .with_property("MeshType", Enum::from_u32(0))
                .with_property("Scale", Vector3::new(1.25, 1.25, 1.25)),
        );
        let torso = doc.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("Torso")
                .with_property("Size", Vector3::new(2.0, 2.0, 1.0)),
        );
        let pants = doc.insert(
            model,
            InstanceBuilder::new("Pants")
                .with_property("PantsTemplate", Variant::String("rbxassetid://17651639830".into()))
                .with_property("Color3", Variant::Color3(Color3::new(0.0, 0.0, 0.0))),
        );
        let mut scene = Scene::default();
        scene.sync(&mut doc);
        scene.take_changes();

        let head_sp = scene.get(head).unwrap();
        // At (2, 1, 1) with Scale (1.25, 1.25, 1.25), Head renders at Studio's
        // head.mesh native extent (~1.1978 x 1.2024 x 1.1978), not 1.25, so
        // tight-fitting head accessories (~1.222) wrap cleanly outside it.
        let hs = head_sp.draw.size;
        let (hx, hy, hz) = if head_sp.draw_rot.x_axis.y.abs() > 0.5 {
            (hs.y, hs.x, hs.z)
        } else {
            (hs.x, hs.y, hs.z)
        };
        assert!((hx - 1.197849).abs() < 1e-3, "head width {hx}");
        assert!((hy - 1.202425).abs() < 1e-3, "head height {hy}");
        assert!((hz - 1.197849).abs() < 1e-3, "head depth {hz}");

        let torso_sp = scene.get(torso).unwrap();
        let cloth = torso_sp.clothing.as_ref().expect("torso clothing");
        assert_eq!(cloth.pants_color, [0, 0, 0]);
        assert_eq!(cloth.shirt_color, [255, 255, 255]);

        // Changing Pants.Color3 must invalidate the torso part.
        doc.set_prop_live(pants, rbx_dom_weak::ustr("Color3"), Variant::Color3(Color3::new(0.5, 0.25, 0.75)));
        scene.sync(&mut doc);
        let c = scene.take_changes();
        assert!(c.changed.contains(&torso));
        assert_eq!(scene.get(torso).unwrap().clothing.as_ref().unwrap().pants_color, [128, 64, 191]);
    }
}
