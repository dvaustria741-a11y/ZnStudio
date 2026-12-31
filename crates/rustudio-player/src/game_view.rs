//! Shared drawing and input for the player and Studio's 3D view.

use egui::{Color32, PointerButton, Pos2, Rect, Vec2};
use glam::{Mat3, Vec3};
use rbx_dom_weak::types::{Ref, Variant};
use rustudio_core::{math::Xform, mech};
use rustudio_engine::theme;
use rustudio_render::{render::{Frame, LineVertex, PartDraw, vf::Request}, scene};

use crate::game::Game;

fn terrain_grass_enabled(detail: usize, decoration: bool, length: f32) -> bool {
    detail != 2 && decoration && length.is_finite() && length > 0.0
}

// Glass has a dedicated render kind, but GlassTransparentFS still needs
// its built-in colour alpha, normal and roughness maps. ForceField shares
// kind 3 until instance upload and must keep its separate pulse texture.
fn uses_part_pack(kind: f32, material_id: u32) -> bool {
    kind < 0.5 || (kind == 3.0 && material_id == 1568)
}

impl Game {
    /// This frame's Highlight instances (highlight.rs): enabled, adorning
    /// (Adornee, else the parent) something in the Workspace; the parts
    /// they cover are the adornee and its descendant parts. The list of
    /// Highlights is kept by a class index fed from the change journal (a
    /// full walk only when the document is new), not by walking the place.
    fn highlight_draws(&mut self) -> Vec<rustudio_render::highlight::HighlightDraw> {
        use rbx_dom_weak::types::Variant as V;
        let refs = {
            let index = self
                .highlight_index
                .get_or_insert_with(|| rustudio_core::doc::ClassIndex::new(rustudio_core::doc::Reader::Highlights));
            index.update(&mut self.doc, |c| c == "Highlight");
            if index.list().is_empty() {
                return Vec::new();
            }
            index.list().to_vec()
        };
        let d = &self.doc;
        let Some(ws) = d.workspace() else { return Vec::new() };
        let color = |r: Ref, k: &str, dflt: [f32; 3]| match d.prop(r, k) {
            Some(V::Color3(c)) => [c.r, c.g, c.b],
            Some(V::Color3uint8(c)) => [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0],
            _ => dflt,
        };
        let num = |r: Ref, k: &str, dflt: f32| match d.prop(r, k) {
            Some(V::Float32(v)) => v,
            Some(V::Float64(v)) => v as f32,
            _ => dflt,
        };
        let mut out = Vec::new();
        for h in refs {
            if !d.exists(h) || matches!(d.prop(h, "Enabled"), Some(V::Bool(false))) {
                continue;
            }
            let adornee = match d.prop(h, "Adornee") {
                Some(V::Ref(a)) if d.exists(a) => a,
                _ => match d.dom.get_by_ref(h) {
                    Some(i) => i.parent(),
                    None => continue,
                },
            };
            if adornee.is_none() || !d.is_ancestor(ws, adornee) {
                continue;
            }
            let items: Vec<Ref> = std::iter::once(adornee)
                .chain(d.dom.descendants_of(adornee).map(|i| i.referent()))
                .filter(|r| self.scene.get(*r).is_some())
                .collect();
            if items.is_empty() {
                continue;
            }
            let fill = color(h, "FillColor", [1.0, 0.0, 0.0]);
            let outline = color(h, "OutlineColor", [1.0, 1.0, 1.0]);
            let fa = (1.0 - num(h, "FillTransparency", 0.5)).clamp(0.0, 1.0);
            let oa = (1.0 - num(h, "OutlineTransparency", 0.0)).clamp(0.0, 1.0);
            if fa <= 0.0 && oa <= 0.0 {
                continue;
            }
            let on_top = !matches!(d.prop(h, "DepthMode"), Some(V::Enum(e)) if e.to_u32() == 1);
            out.push(rustudio_render::highlight::HighlightDraw {
                items,
                fill: [fill[0], fill[1], fill[2], fa],
                outline: [outline[0], outline[1], outline[2], oa],
                on_top,
                outline_px: 0.0,
                include_invisible: false,
            });
            if out.len() >= rustudio_render::highlight::MAX {
                break;
            }
        }
        out
    }

    /// Collects invisible (`Transparency >= 1`) Glass parts targeted by any
    /// enabled `Highlight` under Workspace so they stay in the Glass refraction
    /// pass even when the Highlight composite itself has zero fill/outline alpha.
    fn highlighted_glass_refs(&mut self) -> rustc_hash::FxHashSet<Ref> {
        use rbx_dom_weak::types::Variant as V;
        let refs = {
            let index = self
                .highlight_index
                .get_or_insert_with(|| rustudio_core::doc::ClassIndex::new(rustudio_core::doc::Reader::Highlights));
            index.update(&mut self.doc, |c| c == "Highlight");
            if index.list().is_empty() {
                return rustc_hash::FxHashSet::default();
            }
            index.list().to_vec()
        };
        let d = &self.doc;
        let Some(ws) = d.workspace() else { return rustc_hash::FxHashSet::default() };
        let mut out = rustc_hash::FxHashSet::default();
        for h in refs {
            if !d.exists(h) || matches!(d.prop(h, "Enabled"), Some(V::Bool(false))) {
                continue;
            }
            let adornee = match d.prop(h, "Adornee") {
                Some(V::Ref(a)) if d.exists(a) => a,
                _ => match d.dom.get_by_ref(h) {
                    Some(i) => i.parent(),
                    None => continue,
                },
            };
            if adornee.is_none() || !d.is_ancestor(ws, adornee) {
                continue;
            }
            for r in std::iter::once(adornee).chain(d.dom.descendants_of(adornee).map(|i| i.referent())) {
                if self.scene.get(r).is_some_and(|sp| {
                    sp.draw.material_id == 1568 && sp.draw.material == 3.0 && sp.draw.alpha <= 0.0
                }) {
                    out.insert(r);
                }
            }
        }
        out
    }

    /// This frame's visible `ForceField` instances under Workspace, maintained
    /// incrementally from the document change journal so adding, removing, or
    /// toggling `ForceField.Visible` updates live in both Edit and Play modes.
    ///
    /// Only collects draws when [`rustudio_render::forcefield::ForceFieldStyle::Enhanced`]
    /// is active; the default [`ForceFieldStyle::Studio`] renders solely through
    /// the particle pipeline in `effects.rs`.
    fn forcefield_draws(&mut self) -> Vec<rustudio_render::forcefield::ForceFieldDraw> {
        if rustudio_render::forcefield::style() != rustudio_render::forcefield::ForceFieldStyle::Enhanced {
            return Vec::new();
        }
        let refs = {
            let index = self
                .forcefield_index
                .get_or_insert_with(|| rustudio_core::doc::ClassIndex::new(rustudio_core::doc::Reader::ForceFields));
            index.update(&mut self.doc, |c| c == "ForceField");
            if index.list().is_empty() {
                return Vec::new();
            }
            index.list().to_vec()
        };
        rustudio_render::forcefield::collect_forcefields(&self.doc, &refs)
    }
}

/// The corners of a box face's Decal / Texture quad in the part's unit box,
/// for the face (Enum.NormalId) and its outward normal `n`: the face's own
/// corners (±0.5 on every axis) in the image's order, top-left, top-right,
/// bottom-right, bottom-left.
fn decal_face_corners(face: u32, n: Vec3) -> [Vec3; 4] {
    // (as decal_face_uv: the directions u and v grow in)
    let (u, v) = match face {
        0 => (-Vec3::Z, -Vec3::Y),
        1 => (-Vec3::X, -Vec3::Z),
        2 => (Vec3::X, -Vec3::Y),
        3 => (Vec3::Z, -Vec3::Y),
        4 => (Vec3::X, -Vec3::Z),
        _ => (-Vec3::X, -Vec3::Y),
    };
    [(-u - v) * 0.5, (u - v) * 0.5, (u + v) * 0.5, (-u + v) * 0.5].map(|c| c + n * 0.5)
}

/// The decal quad's two triangles over `decal_face_corners`, wound
/// counter-clockwise seen from outside the face. The image's u × v points
/// into the part, so the corner order 0-1-2 faced inward: every Decal /
/// Texture plane drew as a back face, fs_part turned its normal into the part
/// (no sun, and the light grid read inside the part's own voxels: dark in the
/// middle, lighter toward the edges).
const DECAL_QUAD: [usize; 6] = [0, 2, 1, 0, 3, 2];

/// A Texture's tiling on a MeshPart (uv scale and offset over the face's
/// 0..1 image coordinates): Studio 0.747 anchors the tiles at the face's
/// centre, u = (x from the centre + OffsetStudsU) / StudsPerTileU (v the
/// same, downward), where a plain Part anchors them at the face's top-left
/// corner (tools/decalprobe.py, two tilings: 1.5 / 0.25, 0.5 and
/// 1.2, 0.9 / 0.4, 0.3, on a MeshPart and a Part side by side).
fn mesh_texture_uvt(tiling: Option<[f32; 4]>, w: f32, h: f32) -> [f32; 4] {
    match tiling {
        Some([su, sv, ou, ov]) => {
            let (su, sv) = (su.max(0.01), sv.max(0.01));
            [w / su, h / sv, ((ou - w * 0.5) / su).rem_euclid(1.0), ((ov - h * 0.5) / sv).rem_euclid(1.0)]
        }
        None => rustudio_render::render::PartDraw::NO_UVT,
    }
}

/// The same for a Decal or Texture drawn through a SpecialMesh's own UVs
/// (DecalDesc::mesh_uvs), as Studio does: past 0..1 a Decal holds the image's
/// edge and a Texture repeats. A FileMesh's Texture ignores StudsPerTile and
/// OffsetStuds; a Head's (`head`: the scale its mesh is drawn at) repeats
/// scale / StudsPerTile times, shifted by OffsetStuds / StudsPerTile.
fn mesh_uv_uvt(tiling: Option<[f32; 4]>, head: Option<Vec3>) -> [f32; 4] {
    let Some([su, sv, ou, ov]) = tiling else {
        return rustudio_render::render::PartDraw::NO_UVT;
    };
    // (one whole tile over: the shader takes an unshifted 1:1 image for a
    // Decal and clamps it)
    match head {
        Some(scale) => {
            let (su, sv) = (su.max(0.01), sv.max(0.01));
            [scale.x / su, scale.y / sv, 1.0 + (ou / su).rem_euclid(1.0), (ov / sv).rem_euclid(1.0)]
        }
        None => [1.0, 1.0, 1.0, 0.0],
    }
}

/// A SurfaceAppearance's composite, made on an asset worker
/// (TextureCache::composite) for reduced/tight adapters without separate PBR
/// texture bindings: its colour map `base`; NormalMap xy, RoughnessMap and
/// MetalnessMap (`maps` 0..3, absent ones flat) packed into one `w` × `h` map
/// (`pack_surface_maps`) with bilinear resampling when dimensions differ;
/// and the emissive mask (`maps` 3).
fn surface_composite(
    base: rustudio_core::texture::Rgba,
    maps: &[Option<std::sync::Arc<rustudio_core::texture::Rgba>>],
    w: u32,
    h: u32,
) -> rustudio_core::assets::Composite {
    let packed = pack_surface_maps(w, h, maps);
    let mut c = rustudio_core::assets::Composite::new(base);
    c.mask = maps.get(3).cloned().flatten();
    c.packed = Some((w, h, packed));
    c
}

fn is_editable_uri(id: &str) -> bool {
    id.starts_with(rustudio_core::editable_source::IMG_PREFIX)
}

/// Resolves a loose / EditableImage SurfaceAppearance texture slot (with or
/// without ColorMap) for both main parts and layered garments.
///
/// On full-binding adapters (`renderer.supports_separate_surface_maps()`),
/// ColorMap, EmissiveMask, NormalMap, RoughnessMap, and MetalnessMap stay at
/// their own native GPU texture resolutions (matching Roblox Studio's
/// `DefaultUnifiedSurfaceAppearanceEditableImageFS`) with in-place per-channel
/// updates when EditableImage maps mutate. On reduced/tight adapters, falls
/// back to bilinearly resampled `pack_surface_maps`.
#[allow(clippy::too_many_arguments)]
fn resolve_surface_appearance(
    color_id: Option<&str>,
    ids: &[Option<String>],
    key: &str,
    tex_kind: rustudio_render::render::TexMode,
    textures: &mut rustudio_core::assets::TextureCache,
    dir: Option<&std::path::Path>,
    assets: &mut rustudio_core::assets::AssetStore,
    renderer: &mut rustudio_render::render::Renderer,
    device: &egui_wgpu::wgpu::Device,
    queue: &egui_wgpu::wgpu::Queue,
    tex_wait: &mut Vec<String>,
) -> (Option<u32>, bool) {
    use rustudio_core::assets::{Composite, SeparateSurfaceMaps};
    use rustudio_render::render::{SeparateMapInput, SeparateSurfaceUpdates, SurfaceChannel, TexMode};

    if let Some(index) = textures.composite_index(key) {
        return (Some(index), false);
    }

    let normal_id = ids.first().and_then(|o| o.as_deref());
    let roughness_id = ids.get(1).and_then(|o| o.as_deref());
    let metalness_id = ids.get(2).and_then(|o| o.as_deref());
    let emissive_id = ids.get(3).and_then(|o| o.as_deref());

    if renderer.supports_separate_surface_maps() {
        // Fast path: existing EditableImage slot -> only fetch and upload the
        // channel(s) whose key actually changed (in-place `write_texture` when
        // dimensions match; zero re-reads or re-uploads of unchanged maps).
        if let Some(slot) = textures
            .editable_composite_slot(key)
            .filter(|&s| renderer.has_surface_slot(s))
        {
            let mut waiting = false;
            let mut fetched_keys: Vec<String> = Vec::new();
            let color_upd = if renderer.surface_slot_key_matches(slot, SurfaceChannel::Color, color_id) {
                None
            } else if let Some(cid) = color_id {
                textures.want_pixels(cid);
                let p = textures.fetch_pixels(cid, dir, assets);
                if p.is_none() && !textures.failed(cid) {
                    tex_wait.push(cid.to_string());
                    waiting = true;
                }
                if !is_editable_uri(cid) {
                    fetched_keys.push(cid.to_string());
                }
                p.map(|img| (Some(cid), img))
            } else {
                Some((
                    None,
                    std::sync::Arc::new(rustudio_core::texture::Rgba {
                        width: 1,
                        height: 1,
                        pixels: vec![0, 0, 0, 0],
                    }),
                ))
            };
            let mut fetch_opt = |ch: SurfaceChannel, id: Option<&str>| -> Option<Option<std::sync::Arc<rustudio_core::texture::Rgba>>> {
                if renderer.surface_slot_key_matches(slot, ch, id) {
                    return None;
                }
                let Some(id) = id else {
                    return Some(None);
                };
                textures.want_pixels(id);
                let p = textures.fetch_pixels(id, dir, assets);
                if p.is_none() && !textures.failed(id) {
                    tex_wait.push(id.to_string());
                    waiting = true;
                }
                if !is_editable_uri(id) {
                    fetched_keys.push(id.to_string());
                }
                Some(p)
            };
            let normal_upd = fetch_opt(SurfaceChannel::Normal, normal_id);
            let roughness_upd = fetch_opt(SurfaceChannel::Roughness, roughness_id);
            let metalness_upd = fetch_opt(SurfaceChannel::Metalness, metalness_id);
            let emissive_upd = fetch_opt(SurfaceChannel::Emissive, emissive_id);
            drop(fetch_opt);

            if waiting {
                return (Some(slot), true);
            }
            fn make_inp<'a>(
                key: Option<&'a str>,
                img: &'a rustudio_core::texture::Rgba,
            ) -> SeparateMapInput<'a> {
                SeparateMapInput {
                    key,
                    width: img.width,
                    height: img.height,
                    rgba: &img.pixels,
                    editable: key.is_some_and(is_editable_uri),
                }
            }
            let updates = SeparateSurfaceUpdates {
                color: color_upd.as_ref().map(|(id, img)| make_inp(*id, img)),
                emissive: emissive_upd
                    .as_ref()
                    .map(|o| o.as_ref().map(|img| make_inp(emissive_id, img))),
                normal: normal_upd
                    .as_ref()
                    .map(|o| o.as_ref().map(|img| make_inp(normal_id, img))),
                roughness: roughness_upd
                    .as_ref()
                    .map(|o| o.as_ref().map(|img| make_inp(roughness_id, img))),
                metalness: metalness_upd
                    .as_ref()
                    .map(|o| o.as_ref().map(|img| make_inp(metalness_id, img))),
            };
            if renderer.update_separate_surface_slot(
                device,
                queue,
                slot,
                updates,
                tex_kind == TexMode::TintMask,
            ) {
                if !fetched_keys.is_empty() {
                    textures.release_pixels(fetched_keys.iter().map(|s| s.as_str()));
                }
                textures.record_editable_composite(key, slot);
                return (Some(slot), false);
            }
        }

        // First-time separate-map upload (zero CPU packing/resampling).
        if let Some(cid) = color_id {
            textures.want_pixels(cid);
        }
        for id in ids.iter().flatten() {
            textures.want_pixels(id);
        }
        let base = if let Some(cid) = color_id {
            let b = textures.fetch_pixels(cid, dir, assets);
            if b.is_none() && !textures.failed(cid) {
                tex_wait.push(cid.to_string());
            }
            b
        } else {
            Some(std::sync::Arc::new(rustudio_core::texture::Rgba {
                width: 1,
                height: 1,
                pixels: vec![0, 0, 0, 0],
            }))
        };
        let mut px: Vec<Option<std::sync::Arc<rustudio_core::texture::Rgba>>> =
            Vec::with_capacity(ids.len());
        let mut maps_waiting = false;
        for id in ids {
            if let Some(id) = id {
                let p = textures.fetch_pixels(id, dir, assets);
                if p.is_none() && !textures.failed(id) {
                    tex_wait.push(id.clone());
                    maps_waiting = true;
                }
                px.push(p);
            } else {
                px.push(None);
            }
        }
        let Some(base) = base else {
            return (None, false);
        };
        if maps_waiting || (color_id.is_none() && px.iter().all(Option::is_none)) {
            return (None, false);
        }
        let has_editable = color_id.is_some_and(is_editable_uri)
            || ids.iter().flatten().any(|id| is_editable_uri(id));
        let color_key = color_id.map(str::to_string);
        let emissive_key = emissive_id.map(str::to_string);
        let normal_key = normal_id.map(str::to_string);
        let roughness_key = roughness_id.map(str::to_string);
        let metalness_key = metalness_id.map(str::to_string);
        let inputs: Vec<&str> = color_id
            .into_iter()
            .chain(ids.iter().flatten().map(|i| i.as_str()))
            .collect();
        let composed = textures.composite(
            key,
            &inputs,
            move || {
                let mut c = Composite::new(std::sync::Arc::unwrap_or_clone(base));
                c.mask = px.get(3).cloned().flatten();
                c.separate = Some(SeparateSurfaceMaps {
                    color_key,
                    emissive_key,
                    normal_key,
                    normal: px.first().cloned().flatten(),
                    roughness_key,
                    roughness: px.get(1).cloned().flatten(),
                    metalness_key,
                    metalness: px.get(2).cloned().flatten(),
                    has_editable,
                });
                Some(c)
            },
            &mut |c, slot| {
                rustudio_render::render::reuse_texture_slot(slot);
                rustudio_render::render::tint_mask_texture(tex_kind == TexMode::TintMask);
                let sep = c.separate.as_ref().expect("separate maps");
                fn make_inp<'a>(
                    key: Option<&'a str>,
                    img: &'a rustudio_core::texture::Rgba,
                ) -> SeparateMapInput<'a> {
                    SeparateMapInput {
                        key,
                        width: img.width,
                        height: img.height,
                        rgba: &img.pixels,
                        editable: key.is_some_and(is_editable_uri),
                    }
                }
                renderer.add_texture_separate_surface(
                    device,
                    queue,
                    make_inp(sep.color_key.as_deref(), &c.image),
                    c.mask
                        .as_ref()
                        .map(|m| make_inp(sep.emissive_key.as_deref(), m)),
                    sep.normal
                        .as_ref()
                        .map(|m| make_inp(sep.normal_key.as_deref(), m)),
                    sep.roughness
                        .as_ref()
                        .map(|m| make_inp(sep.roughness_key.as_deref(), m)),
                    sep.metalness
                        .as_ref()
                        .map(|m| make_inp(sep.metalness_key.as_deref(), m)),
                    sep.has_editable,
                )
            },
        );
        if !composed.pending() {
            textures.release_pixels(inputs);
        }
        return (composed.index(), composed.pending());
    }

    // Reduced/tight binding fallback (OpenGL / WebGL2 / PowerVR): bilinearly
    // packed into a single RGBA8 surface_tex.
    if let Some(cid) = color_id {
        textures.want_pixels(cid);
    }
    for id in ids.iter().flatten() {
        textures.want_pixels(id);
    }
    let base = if let Some(cid) = color_id {
        let b = textures.fetch_pixels(cid, dir, assets);
        if b.is_none() && !textures.failed(cid) {
            tex_wait.push(cid.to_string());
        }
        b
    } else {
        Some(std::sync::Arc::new(rustudio_core::texture::Rgba {
            width: 1,
            height: 1,
            pixels: vec![0, 0, 0, 0],
        }))
    };
    let mut px: Vec<Option<std::sync::Arc<rustudio_core::texture::Rgba>>> =
        Vec::with_capacity(ids.len());
    let mut maps_waiting = false;
    for id in ids {
        if let Some(id) = id {
            let p = textures.fetch_pixels(id, dir, assets);
            if p.is_none() && !textures.failed(id) {
                tex_wait.push(id.clone());
                maps_waiting = true;
            }
            px.push(p);
        } else {
            px.push(None);
        }
    }
    let Some(base) = base else {
        return (None, false);
    };
    if maps_waiting || (color_id.is_none() && px.iter().all(Option::is_none)) {
        return (None, false);
    }
    let (w, h) = if color_id.is_some() && base.width >= 64 && base.height >= 64 {
        (base.width, base.height)
    } else {
        let (mw, mh) = px
            .iter()
            .take(3)
            .flatten()
            .fold((base.width.max(2), base.height.max(2)), |(w, h), im| {
                (w.max(im.width), h.max(im.height))
            });
        (mw.min(1024), mh.min(1024))
    };
    let inputs: Vec<&str> = color_id
        .into_iter()
        .chain(ids.iter().flatten().map(|i| i.as_str()))
        .collect();
    let composed = textures.composite(
        key,
        &inputs,
        move || Some(surface_composite(std::sync::Arc::unwrap_or_clone(base), &px, w, h)),
        &mut |c, slot| {
            rustudio_render::render::reuse_texture_slot(slot);
            rustudio_render::render::tint_mask_texture(tex_kind == TexMode::TintMask);
            renderer.add_texture_surface(
                device,
                queue,
                c.image.width,
                c.image.height,
                &c.image.pixels,
                c.mask.as_ref().map(|m| (m.width, m.height, m.pixels.as_slice())),
                c.packed.as_ref().map(|(w, h, p)| (*w, *h, p.as_slice())),
            )
        },
    );
    if !composed.pending() {
        textures.release_pixels(inputs);
    }
    (composed.index(), composed.pending())
}

/// A right-drag camera look in progress: the cursor is hidden and grabbed.
#[derive(Debug, Clone)]
pub struct LookGrab {
    /// Where the cursor was when the drag began; it is put back on release.
    pub start: Pos2,
    pub confined: bool,
    frames: u32,
    /// Consecutive frames the pointer still moved while supposedly locked.
    moving: u32,
}

#[cfg(target_arch = "wasm32")]
static WEB_POINTER_LOCK_WANT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// Which viewport owns HTML5 Pointer Lock on web: `0` for the main viewport
/// (or unlocked), or `win.client_id` for a `PlayClient` tab/window. Prevents
/// an unfocused client tab from cancelling the focused client's active lock.
#[cfg(target_arch = "wasm32")]
static WEB_POINTER_LOCK_OWNER: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(target_arch = "wasm32")]
fn web_set_pointer_lock(owner: u64, on: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    if on {
        WEB_POINTER_LOCK_OWNER.store(owner, Relaxed);
        let prev = WEB_POINTER_LOCK_WANT.swap(true, Relaxed);
        if !prev {
            rustudio_core::studio_vfs::set_pointer_lock(true);
        }
    } else {
        let cur = WEB_POINTER_LOCK_OWNER.load(Relaxed);
        if cur == owner || cur == 0 {
            WEB_POINTER_LOCK_OWNER.store(0, Relaxed);
            if WEB_POINTER_LOCK_WANT.swap(false, Relaxed) {
                rustudio_core::studio_vfs::set_pointer_lock(false);
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn web_release_any_pointer_lock() {
    use std::sync::atomic::Ordering::Relaxed;
    WEB_POINTER_LOCK_OWNER.store(0, Relaxed);
    WEB_POINTER_LOCK_WANT.store(false, Relaxed);
    rustudio_core::studio_vfs::set_pointer_lock(false);
    rustudio_core::studio_vfs::set_cursor_visible(true);
}

// Alt-Tab out and back can arrive in one redraw. The native grab was lost
// even if the window has focus again by the end of the frame.
fn cursor_focused(ctx: &egui::Context) -> bool {
    let (focused, lost) = ctx.input(|i| (i.focused, i.raw.events.contains(&egui::Event::WindowFocused(false))));
    if !focused || (!lost && ctx.current_pass_index() == 0) {
        return focused;
    }
    // egui drains events on the first pass, but a layout retry is still the same redraw.
    let id = ctx.viewport_id().0.with("cursor_focus_lost");
    let frame = ctx.cumulative_frame_nr();
    if lost {
        ctx.data_mut(|d| d.insert_temp(id, frame));
        return false;
    }
    ctx.data(|d| d.get_temp::<u64>(id) != Some(frame))
}

// Keep fresh presses after Alt-Tab, not taps queued before the window lost focus.
fn client_events(events: &[egui::Event], cursor_ready: bool) -> &[egui::Event] {
    if cursor_ready {
        return events;
    }
    events.rsplit(|e| matches!(e, egui::Event::WindowFocused(_))).next().unwrap_or_default()
}

fn release_client_buttons(win: &mut crate::play::ClientWindowState) {
    for b in [1u8, 2u8] {
        if win.world_mouse.event(b, false, false) {
            win.pending_input.buttons.push((b, false));
            win.pending_uis_mouse.push((b, false, true));
        }
    }
}

// Touch generates a synthetic pointer jump to the new finger. Touch look
// already receives that finger's motion, so never feed it to mouse look.
fn locked_mouse_motion(events: &[egui::Event], pointer_delta: Vec2) -> Vec2 {
    let mut raw = None;
    let mut moved = false;
    let mut touch = false;
    for event in events {
        match event {
            egui::Event::MouseMoved(delta) => *raw.get_or_insert(Vec2::ZERO) += *delta,
            egui::Event::PointerMoved(_) => moved = true,
            egui::Event::Touch { .. } => touch = true,
            _ => {}
        }
    }
    raw.unwrap_or(if moved && !touch { pointer_delta } else { Vec2::ZERO })
}

#[test]
fn first_person_tap_cannot_rotate_the_mouse_camera() {
    use egui::Event;
    let jump = Vec2::new(500., 300.);
    let mut events = vec![Event::PointerMoved(jump.to_pos2())];
    assert_eq!(locked_mouse_motion(&events, jump), jump);
    events.push(Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
        phase: egui::TouchPhase::Start, pos: jump.to_pos2(), force: None });
    assert_eq!(locked_mouse_motion(&events, jump), Vec2::ZERO);
    events.push(Event::MouseMoved(Vec2::X));
    assert_eq!(locked_mouse_motion(&events, jump), Vec2::X);
}

#[test]
fn release_game_mouse_releases_main_window_play_client_grab_and_cursor() {
    let mut game = Game::new(None);
    assert!(
        !game.keep_game_settings,
        "unit tests must default keep_game_settings=false so they never clobber user game-settings.json"
    );
    let ctx = egui::Context::default();
    game.client_main_grab = Some((
        1,
        LookGrab {
            start: Pos2::new(100.0, 100.0),
            confined: false,
            frames: 5,
            moving: 0,
        },
    ));
    game.client_main_cursor_hidden = Some(1);
    game.release_game_mouse(&ctx);
    assert!(game.client_main_grab.is_none());
    assert!(game.client_main_cursor_hidden.is_none());
    assert!(game.cursor_log.iter().any(|s| s == "client-main-grab:none"));
    assert!(game.cursor_log.iter().any(|s| s == "client-main-cursor:show"));
}

#[test]
fn play_focus_switch_releases_without_warping_or_regrabbing_in_the_same_frame() {
    use egui::{Event, ViewportCommand as V, viewport::CursorGrab};
    let mut game = Game::new(None);
    game.start_play_joined();
    game.show_core_gui = false;
    let ctx = egui::Context::default();
    let at = Pos2::new(120.0, 100.0);
    let frame = |game: &mut Game, focused, events| {
        let mut out = ctx.run_ui(egui::RawInput { focused, events, ..Default::default() }, |ui| {
            let resp = ui.allocate_rect(ui.max_rect(), egui::Sense::click_and_drag());
            game.update_game_mouse(&ctx, &resp, Vec2::ZERO, &[]);
            if ctx.input(|i| i.raw.events.contains(&Event::WindowFocused(false))) {
                ctx.request_discard("retry layout after a focus change");
            }
        });
        out.textures_delta.clear();
        out.viewport_output.remove(&egui::ViewportId::ROOT).unwrap().commands
    };
    let play = game.play.as_mut().unwrap();
    play.mouse_behavior = 1;
    play.mouse_icon = false;
    let cmds = frame(&mut game, false, vec![Event::WindowFocused(false), Event::PointerMoved(at)]);
    assert!(!cmds.iter().any(|c| matches!(c, V::CursorGrab(_) | V::CursorVisible(false) | V::CursorPosition(_))));
    for confined in [false, true] {
        game.grab_use_confined = confined;
        frame(&mut game, true, vec![Event::WindowFocused(true), Event::PointerMoved(at)]);
        assert!(game.lock_center_held());
        let cmds = frame(&mut game, true, vec![
            Event::WindowFocused(false), Event::WindowFocused(true), Event::PointerMoved(at),
        ]);
        assert!(cmds.iter().any(|c| matches!(c, V::CursorGrab(CursorGrab::None))));
        assert!(cmds.iter().any(|c| matches!(c, V::CursorVisible(true))));
        assert!(!cmds.iter().any(|c| matches!(c, V::CursorPosition(_))));
        assert!(!game.lock_center_held());
    }
}

/// Sum of raw (unaccelerated, unclamped) mouse motion this frame.
fn raw_mouse_delta(ctx: &egui::Context) -> Option<Vec2> {
    ctx.input(|i| {
        let mut sum = Vec2::ZERO;
        let mut any = false;
        for e in &i.raw.events {
            if let egui::Event::MouseMoved(d) = e {
                sum += *d;
                any = true;
            }
        }
        any.then_some(sum)
    })
}

fn env_cursor_log() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_CURSOR_LOG").is_some())
}

fn env_mesh_density_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_MESH_DENSITY_TRACE").is_some())
}

fn env_union_density_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_UNION_DENSITY_TRACE").is_some())
}

fn env_grass_job_length() -> Option<f32> {
    static VAL: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *VAL.get_or_init(|| {
        std::env::var("RUSTUDIO_GRASS_JOB_LENGTH")
            .ok()
            .and_then(|s| s.parse::<f32>().ok())
            .filter(|v| v.is_finite())
    })
}

fn env_grass_job_density() -> f32 {
    static VAL: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *VAL.get_or_init(|| {
        std::env::var("RUSTUDIO_GRASS_JOB_DENSITY")
            .ok()
            .and_then(|s| s.parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(1.0)
            .clamp(0.0, 1.0)
    })
}

fn env_grass_sync() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_GRASS_SYNC").is_some())
}

fn env_no_env_probe() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_NO_ENV_PROBE").is_some())
}

fn env_no_fx() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_NO_FX").is_some())
}

fn env_capture_water_time() -> Option<f32> {
    static VAL: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *VAL.get_or_init(|| {
        std::env::var("RUSTUDIO_CAPTURE_WATER_TIME")
            .ok()
            .and_then(|s| s.parse::<f32>().ok())
    })
}

fn env_no_gui() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_NO_GUI").is_some())
}

impl Game {
    fn cursor_cmd(&mut self, ctx: &egui::Context, cmd: egui::ViewportCommand, label: &str) {
        self.cursor_log.push(label.to_string());
        if self.cursor_log.len() > 64 {
            self.cursor_log.remove(0);
        }
        if env_cursor_log() {
            eprintln!("[cursor] {label} {cmd:?}");
        }
        #[cfg(target_os = "android")]
        {
            let _ = ctx;
            match cmd {
                egui::ViewportCommand::CursorGrab(mode) => {
                    let want = !matches!(mode, egui::viewport::CursorGrab::None);
                    rustudio_engine::mouse_lock::set_captured(want);
                }
                egui::ViewportCommand::CursorVisible(visible) => {
                    rustudio_engine::mouse_lock::set_cursor_visible(visible);
                }
                _ => {}
            }
            return;
        }
        #[cfg(all(not(target_arch = "wasm32"), not(target_os = "android")))]
        {
            if let egui::ViewportCommand::CursorVisible(visible) = cmd {
                rustudio_engine::mouse_lock::set_cursor_visible(visible);
            }
            ctx.send_viewport_cmd(cmd);
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = ctx;
            match cmd {
                egui::ViewportCommand::CursorGrab(egui::viewport::CursorGrab::None) => {
                    web_set_pointer_lock(0, false);
                }
                egui::ViewportCommand::CursorGrab(_) => {
                    let want = rustudio_core::rustudio_settings::pointer_lock();
                    web_set_pointer_lock(0, want);
                }
                egui::ViewportCommand::CursorVisible(vis) => {
                    rustudio_engine::mouse_lock::set_cursor_visible(vis);
                    if vis || rustudio_core::rustudio_settings::pointer_lock() || label.starts_with("game-cursor:") {
                        rustudio_core::studio_vfs::set_cursor_visible(vis);
                    }
                }
                _ => {}
            }
        }
    }

    /// Lets a game grab go (mouse_lock::release): the cursor stays where it
    /// is held, never jumping to the middle of the view.
    fn release_game_grab(&mut self, ctx: &egui::Context, g: &LookGrab, label: &str) {
        use egui::viewport::CursorGrab;
        use egui::ViewportCommand as V;
        for c in rustudio_engine::mouse_lock::release(g.start, g.confined && cursor_focused(ctx)) {
            match c {
                rustudio_engine::mouse_lock::Cmd::Release => self.cursor_cmd(ctx, V::CursorGrab(CursorGrab::None), label),
                rustudio_engine::mouse_lock::Cmd::MoveTo(p) => {
                    self.cursor_cmd(ctx, V::CursorPosition(p), &format!("game-grab:restore {:.0},{:.0}", p.x, p.y))
                }
            }
        }
    }

    /// Right-drag look: grabs and hides the cursor while the button is held
    /// (Locked, falling back to Confined when the platform can't lock), reads
    /// raw mouse motion, and puts the cursor back where it was on release.
    /// Returns the look delta in pixels for this frame.
    pub fn update_look_grab(
        &mut self,
        ctx: &egui::Context,
        resp: &egui::Response,
        pointer_delta: Vec2,
    ) -> Option<Vec2> {
        use egui::viewport::CursorGrab;
        use egui::ViewportCommand as V;
        self.look_grab_ended = false;
        if !cursor_focused(ctx) {
            self.release_look_grab(ctx);
            return None;
        }
        let modal_open = ctx.memory(|m| m.top_modal_layer()).is_some()
            || egui::Popup::is_any_open(ctx)
            || ctx.data(|d| d.get_temp::<bool>(egui::Id::new("rustudio_modal_open")).unwrap_or(false));
        let (secondary_down, secondary_pressed, primary_down, interact_pos, press_origin) = ctx.input(|i| {
            (
                i.pointer.secondary_down(),
                i.pointer.secondary_pressed(),
                i.pointer.primary_down(),
                i.pointer.interact_pos(),
                i.pointer.press_origin(),
            )
        });
        let origin_on_overlay = press_origin.is_some_and(|p| {
            !resp.rect.contains(p)
                || ctx
                    .layer_id_at(p)
                    .is_some_and(|l| l != resp.layer_id && l.order != egui::Order::Background)
        });
        let raw_delta = raw_mouse_delta(ctx);
        // When the virtual cursor locks RMB position over the viewport and emits only
        // Event::MouseMoved(delta), egui would otherwise wait for `max_click_duration`
        // before firing `drag_started_by`. Start look_grab immediately on first motion.
        let raw_drag_started = !modal_open
            && !origin_on_overlay
            && secondary_down
            && raw_delta.is_some_and(|d| d.length_sq() > 0.0)
            && press_origin.is_some_and(|p| resp.rect.contains(p));
        // Start look-grab on a normal secondary drag, OR immediately when RMB is
        // pressed while LMB is already dragging a gizmo/part (egui only tracks one
        // dragged pointer button per widget, so `drag_started_by(Secondary)` never
        // fires while LMB owns the widget drag).
        let chord_start = !modal_open
            && !origin_on_overlay
            && secondary_pressed
            && primary_down
            && (resp.hovered()
                || resp.is_pointer_button_down_on()
                || interact_pos.is_some_and(|p| resp.rect.contains(p)));
        if !modal_open
            && !origin_on_overlay
            && (resp.drag_started_by(PointerButton::Secondary) || chord_start || raw_drag_started)
            && self.look_grab.is_none()
        {
            let start = if chord_start {
                interact_pos
                    .or(resp.hover_pos())
                    .unwrap_or(resp.rect.center())
            } else {
                press_origin
                    .or(resp.hover_pos())
                    .unwrap_or(resp.rect.center())
            };
            let confined = self.grab_use_confined;
            self.look_grab = Some(LookGrab {
                start,
                confined,
                frames: 0,
                moving: 0,
            });
            let mode = if confined {
                CursorGrab::Confined
            } else {
                CursorGrab::Locked
            };
            self.cursor_cmd(
                ctx,
                V::CursorGrab(mode),
                if confined {
                    "grab:confined"
                } else {
                    "grab:locked"
                },
            );
            self.cursor_cmd(ctx, V::CursorVisible(false), "hide");
        }
        let Some(grab) = self.look_grab.as_mut() else {
            return None;
        };
        if !secondary_down || modal_open {
            self.release_look_grab(ctx);
            return None;
        }
        grab.frames += 1;
        // A locked cursor never moves. If it still does after a couple of
        // frames, locking isn't supported here: confine it instead.
        if !grab.confined && grab.frames > 3 && rustudio_engine::mouse_lock::may_fall_back(rustudio_engine::mouse_lock::platform_locks()) {
            let moved = ctx
                .input(|i| i.pointer.latest_pos())
                .is_some_and(|p| (p - grab.start).length() > 24.0);
            if moved {
                grab.confined = true;
                self.grab_use_confined = true;
                self.cursor_cmd(
                    ctx,
                    V::CursorGrab(CursorGrab::Confined),
                    "grab:confined-fallback",
                );
            }
        }
        Some(raw_delta.unwrap_or(pointer_delta))
    }

    /// Whether the left button over a client's view (Client window `client`,
    /// or the single view) is a Studio tool's: one is selected, and nothing of
    /// Roblox's own that takes the mouse (the in-game menu, InspectMenu, the
    /// emote wheel, a kick notice) is up over the game. The keyboard, the
    /// wheel and the right button stay the game's.
    pub fn studio_tool_active(&self, client: Option<usize>) -> bool {
        if !self.studio_tool {
            return false;
        }
        let Some(s) = self.play.as_ref() else { return false };
        let kicked = match client {
            Some(idx) => s.client_windows.get(idx).is_none_or(|w| w.kicked.is_some()),
            None => s.game.kicked.is_some(),
        };
        if kicked || !self.show_core_gui {
            return !kicked;
        }
        if s.game.menu_open || crate::emote_wheel::is_open() {
            return false;
        }
        let share = rustudio_engine::gui::share();
        !share.core_menu_open && share.inspect.is_none()
    }

    /// True while either the legacy fallback menu or Roblox CoreScripts' menu
    /// (`GuiService:SetMenuIsOpen` / inspect menu / kick ErrorPrompt) is open.
    pub fn any_menu_open(&self) -> bool {
        self.play.as_ref().is_some_and(|s| s.game.kicked.is_some())
            || (self.show_core_gui
                && (self.play.as_ref().is_some_and(|s| s.game.menu_open)
                    || rustudio_engine::gui::share().core_menu_open))
    }

    /// Mouse over the game view while playing: motion and wheel go to the
    /// game (InputChanged / PointerAction); the cursor is grabbed while the
    /// game's UserInputService.MouseBehavior isn't Default (LockCurrentPosition
    /// during a right-drag orbit, LockCenter for shift-lock and first person),
    /// as Roblox does, and comes back where it was.
    pub fn update_game_mouse(
        &mut self,
        ctx: &egui::Context,
        resp: &egui::Response,
        pointer_delta: Vec2,
        wheel: &[f32],
    ) {
        use egui::viewport::CursorGrab;
        use egui::ViewportCommand as V;
        if let Some(on) = rustudio_engine::gui::share().fullscreen_req.take() {
            if on != self.fullscreen {
                self.fullscreen = on;
                ctx.send_viewport_cmd(V::Fullscreen(on));
            }
        }
        if !cursor_focused(ctx) {
            self.right_pan = false;
            self.grab_use_confined = !rustudio_engine::mouse_lock::platform_locks();
            self.release_game_mouse(ctx);
            return;
        }
        let Some((behavior, icon, menu, kicked)) = self
            .play
            .as_ref()
            .map(|s| (s.mouse_behavior, s.mouse_icon, s.game.menu_open, s.game.kicked.is_some()))
        else {
            return;
        };
        // The in-game menu frees the cursor (SettingsHub's Modal button and
        // ForceShow icon override): no grab, the arrow shows, no mouse-look.
        // MouseBehavior itself keeps the game's value and applies again on
        // Resume.
        // An editor dialog (egui Modal: "Discard unsaved changes?", …) or
        // ErrorPrompt (Player:Kick, MouseIconOverrideService ForceShow) frees
        // it the same way, so its buttons can be clicked during first person
        // or shift lock; the game's grab comes back when the dialog closes.
        let core_menu = self.show_core_gui && rustudio_engine::gui::share().core_menu_open;
        let menu = (self.show_core_gui && menu) || core_menu || kicked || ctx.memory(|m| m.top_modal_layer()).is_some();
        let (behavior, icon) = if menu { (0, true) } else { (behavior, icon) };
        // The engine's right-mouse pan: a right press over the game view
        // that no GUI took holds the mouse (its motion reported as Delta)
        // until the button comes up, whatever MouseBehavior says, unless the
        // camera is Scriptable. Cameras that keep MouseBehavior at Default
        // while they turn (older PlayerModule copies) rely on it [verified:
        // matches Roblox; the right-button lock is read ahead of
        // MouseBehavior and of a shown Modal button].
        let (rmb_pressed, rmb_down) =
            ctx.input(|i| (i.pointer.button_pressed(egui::PointerButton::Secondary), i.pointer.secondary_down()));
        // A Studio tool needs the pointer: LockCenter (first person, shift
        // lock) holds it only while the right button turns the camera.
        let studio = !menu && self.studio_tool_active(None);
        let (behavior, icon) = if studio { (if rmb_down { behavior } else { 0 }, true) } else { (behavior, icon) };
        let scriptable = self.play.as_ref().is_some_and(|s| s.camera_scriptable);
        if !rmb_down || menu {
            self.right_pan = false;
        }
        if rmb_pressed && rmb_down && !menu && !scriptable && resp.hovered() && !self.gui.pointer_over_sink() {
            self.right_pan = true;
        }
        let behavior = if behavior == 0 && self.right_pan { 2 } else { behavior };
        // A simulated touch device never takes the cursor (the bar and the
        // frame stay reachable): touch has no mouse lock.
        let touch = self.touch_mode();
        let vm_active = rustudio_engine::mouse_lock::virtual_mouse_active();
        let allow_mouse = !touch || vm_active;
        let behavior = if !allow_mouse { 0 } else { behavior };
        // A shown GuiButton.Modal lets go of the cursor too, unless the
        // right button is down (gui_modal.rs; asked only while the game
        // wants a lock).
        let behavior = if behavior != 0
            && !ctx.input(|i| i.pointer.secondary_down())
            && self.play.as_ref().is_some_and(|s| s.showing == rustudio_engine::runtime::Side::Client)
            && rustudio_engine::gui_modal::modal_shown(&self.doc, &self.gui.layout)
        {
            0
        } else {
            behavior
        };
        if menu {
            self.free_cursor_for_menu(ctx);
        } else if let Some(s) = self.play.as_mut() {
            s.game.menu.cursor_freed = false;
        }
        // LockCenter holds whatever the pointer is over, as Roblox does; it
        // only needs the pointer inside the game view to begin. A window that
        // lost focus has lost its grab too, so take it again on return.
        let inside = ctx.input(|i| i.pointer.latest_pos().is_some_and(|p| resp.rect.contains(p)));
        let begin = if behavior == 1 { inside } else { resp.hovered() };
        let want = behavior != 0 && (begin || self.game_grab.is_some());
        if want && self.game_grab.is_none() {
            let start = ctx
                .input(|i| i.pointer.latest_pos())
                .or(resp.hover_pos())
                .unwrap_or(resp.rect.center());
            let confined = self.grab_use_confined;
            self.game_grab = Some(LookGrab {
                start,
                confined,
                frames: 0,
                moving: 0,
            });
            self.cursor_cmd(
                ctx,
                V::CursorGrab(if confined {
                    CursorGrab::Confined
                } else {
                    CursorGrab::Locked
                }),
                "game-grab",
            );
        }
        if !want {
            // (an open menu already let go: free_cursor_for_menu)
            if let Some(g) = self.game_grab.take() {
                self.release_game_grab(ctx, &g, "game-grab:none");
            }
        }
        let grabbed = self.game_grab.is_some();
        #[cfg(target_arch = "wasm32")]
        {
            let want_lock = grabbed && rustudio_core::rustudio_settings::pointer_lock();
            web_set_pointer_lock(0, want_lock);
        }
        let mut fallback = false;
        if let Some(g) = self.game_grab.as_mut() {
            g.frames += 1;
            // A locked cursor never moves. If it keeps moving for several
            // frames in a row, locking isn't supported here: confine it
            // instead. One jump isn't enough: coming back to the window
            // (alt-tab) reports the pointer's travel as a single big delta,
            // and taking that for "can't lock" left the cursor free.
            // (Never on Wayland: see mouse_lock::may_fall_back.)
            if !g.confined && g.frames > 3 && rustudio_engine::mouse_lock::may_fall_back(rustudio_engine::mouse_lock::platform_locks()) {
                g.moving = if pointer_delta.length() > 24.0 { g.moving + 1 } else { 0 };
                if g.moving >= 3 {
                    g.confined = true;
                    fallback = true;
                }
            }
            // The OS cursor stays where it was when the lock began (Roblox's
            // LockCenter mouse is the middle of the view, but that is the
            // game's mouse: mouse_lock::game_pointer, and the icon drawn
            // there). Nothing moves a Locked cursor: a position sent then is a
            // Wayland hint that Hyprland jumps the cursor to on release.
            if let Some(at) = rustudio_engine::mouse_lock::hold_at(g.start, g.confined) {
                ctx.send_viewport_cmd(V::CursorPosition(at));
            }
        }
        if fallback {
            self.grab_use_confined = true;
            self.cursor_cmd(
                ctx,
                V::CursorGrab(CursorGrab::Confined),
                "game-grab:confined-fallback",
            );
        }
        // While LockCenter holds the mouse the system cursor hides: Roblox
        // draws the game's icon in the middle of the view instead (viewport
        // draw, mouse_lock::locked_icon).
        let hidden = !icon || (grabbed && behavior == 1);
        if hidden != self.game_cursor_hidden {
            self.game_cursor_hidden = hidden;
            self.cursor_cmd(
                ctx,
                V::CursorVisible(!hidden),
                if hidden {
                    "game-cursor:hide"
                } else {
                    "game-cursor:show"
                },
            );
        }
        // Roblox reports mouse motion deltas only while the cursor is locked;
        // otherwise InputChanged carries the new position with a zero Delta.
        // (Without raw motion, egui's pointer delta stands in, but only for
        // frames where the pointer really moved: a button press alone can
        // carry the first known position, which would read as one huge
        // flick and throw a first-person camera at the floor.)
        // The frame the grab begins carries the pointer's travel into the
        // view (or, with no position known before, its whole position): no
        // look motion from that either.
        let first = self.game_grab.as_ref().is_some_and(|g| g.frames <= 1);
        // A mobile tap can move the compatibility pointer a frame before
        // TouchStarted. Only the virtual/captured mouse supplies relative
        // motion here. Never turn the distance between taps into mouse look.
        let raw_only = touch && grabbed && behavior == 1;
        let d = if !grabbed || first {
            Vec2::ZERO
        } else if raw_only {
            raw_mouse_delta(ctx).unwrap_or(Vec2::ZERO)
        } else {
            ctx.input(|i| locked_mouse_motion(&i.raw.events, pointer_delta))
        };
        // With the virtual mouse enabled a finger also moves egui's
        // compatibility pointer. Sending MouseMovement after Touch would
        // flip LastInputType back to mouse on every drag sample.
        let moved = !raw_only && resp.hovered() && pointer_delta != Vec2::ZERO
            && (!touch || !vm_active || ctx.input(|i| {
                !i.raw.events.iter().any(|e| matches!(e, egui::Event::Touch { .. }))
                    || i.raw.events.iter().any(|e| matches!(e, egui::Event::MouseMoved(_)))
            }));
        let hover_pos = resp.hover_pos();
        let wheel_sunk = menu || (!studio && hover_pos.is_some_and(|p| self.gui.sinks_wheel_at(p)));
        let move_sunk = menu || self.gui.sinks_mouse_move();
        let already_captured_mouse = self.pre_captured_mouse_frame == self.frame_no;
        if let Some(s) = self.play.as_mut().filter(|_| allow_mouse) {
            if !menu && !already_captured_mouse {
                let scale = rustudio_core::rustudio_settings::play_mouse_sensitivity();
                s.mouse_delta += glam::Vec2::new(d.x * scale, d.y * scale);
            }
            if moved || (!menu && !already_captured_mouse && d != Vec2::ZERO) {
                s.mouse_moved = true;
                s.mouse_move_processed |= move_sunk;
            }
            if (resp.hovered() || grabbed) && !wheel.is_empty() {
                s.wheel.extend_from_slice(wheel);
                s.wheel_processed |= wheel_sunk;
            }
        }
    }

    /// Captures the focused Play client's keyboard and already-grabbed mouse
    /// deltas at the start of the frame *before* `play_tick` dispatches input
    /// to `LocalClientWorker` / `PlayWorker`. Eliminates the 1-frame delay
    /// caused by `render_client_window_opts` / `viewport_ui` running after
    /// `play_tick`, while guarding against double-consumption when those draw
    /// passes execute later in the same frame.
    pub fn pre_capture_focused_client_input(&mut self, ctx: &egui::Context) {
        self.note_window_screen_size(ctx.content_rect().size());
        if self.play.is_none() {
            return;
        }
        let cursor_ready = cursor_focused(ctx);
        let modal_open = ctx.memory(|m| m.top_modal_layer()).is_some()
            || egui::Popup::is_any_open(ctx)
            || ctx.data(|d| d.get_temp::<bool>(egui::Id::new("rustudio_modal_open")).unwrap_or(false));
        let core_menu = self.show_core_gui && rustudio_engine::gui::share().core_menu_open;
        let touch = if self.is_multi_window() {
            self.client_touch_mode()
        } else {
            self.touch_mode()
        };
        let vm_active = rustudio_engine::mouse_lock::virtual_mouse_active();
        let allow_mouse = !touch || vm_active;
        let scale = rustudio_core::rustudio_settings::play_mouse_sensitivity();
        let frame_no = self.frame_no;

        if self.is_multi_window() {
            let studio = self
                .play
                .as_ref()
                .and_then(|s| s.focused_client)
                .is_some_and(|idx| self.studio_tool_active(Some(idx)));
            let egui_wants_kb = ctx.egui_wants_keyboard_input();
            let Some(s) = self.play.as_mut() else { return };
            let Some(idx) = s.focused_client else { return };
            let menu_here = s.focused_client.or_else(|| (!s.multi_client).then_some(0)) == Some(idx);
            let menu_shown = menu_here && self.show_core_gui && s.game.menu_open;
            let Some(win) = s.client_windows.get_mut(idx) else { return };
            if !win.on_root_window || !win.open {
                return;
            }
            win.pre_captured_taps.clear();
            if !cursor_ready && ctx.current_pass_index() == 0 {
                win.phys.clear();
                win.pending_keyboard = None;
                win.pending_key_taps.clear();
                release_client_buttons(win);
            }
            if !ctx.input(|i| i.focused) {
                return;
            }
            let pointer_delta = ctx.input(|i| i.pointer.delta());
            // Keep keyboard ingestion active while CoreGui's SettingsHub (`core_menu`)
            // is open: SettingsHub runs inside the Client Luau VM and needs L/R/Esc/Enter
            // (while its own RbxSettingsHubStopCharacter sinks game movement).
            let allow_kb = !modal_open && !menu_shown;
            if allow_kb {
                ctx.input(|i| {
                    let events = client_events(&i.raw.events, cursor_ready);
                    win.phys.ingest_events(events);
                    if !i.events.is_empty() || i.pointer.delta() != egui::Vec2::ZERO {
                        win.pending_active = true;
                    }
                    if !egui_wants_kb && win.gui.focus.is_none() {
                        for e in events {
                            if let egui::Event::Key {
                                key,
                                physical_key,
                                pressed: true,
                                repeat: false,
                                modifiers,
                                ..
                            } = e
                            {
                                if !modifiers.ctrl && !modifiers.command && !modifiers.alt {
                                    let phys = physical_key.unwrap_or(*key);
                                    win.pending_key_taps.push((phys, false));
                                    win.pre_captured_taps.push(phys);
                                }
                            }
                        }
                    }
                });
                let textbox = win.gui.focus.is_some();
                win.pending_keyboard = Some(crate::play::PlayKeyboard::read(ctx, textbox, false, false));
                if !textbox && !egui_wants_kb {
                    ctx.input_mut(|i| {
                        i.consume_key(egui::Modifiers::NONE, egui::Key::Tab);
                    });
                }
                win.pre_captured_frame = frame_no;
            }
            if !cursor_ready {
                return;
            }

            // Forward mouse motion (locked or unlocked), scroll wheel, and
            // MB1/MB2 press/release immediately BEFORE `play_tick` so all
            // input types land on Frame N instead of slipping to Frame N+1.
            let free_for_ui = menu_shown || core_menu || win.kicked.is_some() || modal_open;
            let rect = win.viewport_rect;
            let has_rect = rect != egui::Rect::NOTHING;
            let grabbed = win.game_grab.is_some();
            let grab_ready = win.game_grab.as_ref().is_some_and(|g| g.frames >= 1);
            let vp_layer = win.viewport_layer;
            let egui_using_other_pointer = ctx.egui_is_using_pointer_other_than(win.viewport_widget_id);
            let point_uncovered = |p: egui::Pos2| -> bool {
                if egui_using_other_pointer {
                    return false;
                }
                match ctx.layer_id_at(p) {
                    None => true,
                    Some(l) if Some(l) == vp_layer => true,
                    Some(l) if vp_layer.is_none() && l.order == egui::Order::Background => true,
                    Some(_) => false,
                }
            };
            if allow_mouse && !free_for_ui {
                if grab_ready && win.mouse_behavior != 0 {
                    let d = ctx.input(|i| locked_mouse_motion(&i.raw.events, pointer_delta));
                    win.pending_mouse_delta += glam::Vec2::new(d.x * scale, d.y * scale);
                    if d != Vec2::ZERO {
                        win.pending_mouse_moved = true;
                        win.pending_mouse_move_processed |= win.gui.sinks_mouse_move();
                    }
                    win.pre_captured_mouse_frame = frame_no;
                } else if has_rect && pointer_delta != egui::Vec2::ZERO {
                    let latest = ctx.input(|i| i.pointer.latest_pos());
                    if let Some(p) = latest.filter(|p| rect.contains(*p) && point_uncovered(*p)) {
                        win.pending_mouse_moved = true;
                        win.pending_mouse_move_processed |= win.gui.sinks_mouse_move_at(p);
                    }
                }
                if has_rect || grabbed {
                    let latest_pos = ctx.input(|i| i.pointer.latest_pos());
                    let pointer_in_rect = latest_pos.is_some_and(|p| rect.contains(p) && point_uncovered(p));
                    if let Some(p) = latest_pos.filter(|_| has_rect && pointer_in_rect) {
                        let ray = win.cam.ray(rect, p);
                        win.pending_input.pointer = Some(crate::play::game::Pointer {
                            origin: ray.origin,
                            dir: ray.dir,
                            hit: None,
                            click: None,
                            xy: [p.x - rect.left(), p.y - rect.top()],
                            view: [rect.width(), rect.height()],
                            side: rustudio_engine::runtime::Side::Client,
                        });
                    }
                    // Pre-capture scroll wheel events before play_tick.
                    if pointer_in_rect || grabbed {
                        let wheel_steps: Vec<f32> = ctx.input(|i| {
                            i.events
                                .iter()
                                .filter_map(|e| match e {
                                    egui::Event::MouseWheel { delta, .. } if delta.y.abs() > 1e-4 => {
                                        Some(delta.y.signum())
                                    }
                                    _ => None,
                                })
                                .collect()
                        });
                        if !wheel_steps.is_empty() {
                            let wheel_sunk = !studio && latest_pos.is_some_and(|p| win.gui.sinks_wheel_at(p));
                            win.pending_wheel.extend_from_slice(&wheel_steps);
                            win.pending_wheel_processed |= wheel_sunk;
                            win.pre_captured_wheel_frame = frame_no;
                        }
                    }
                    // Pre-capture MB1/MB2 press & release before play_tick so
                    // InputBegan / Tool / ClickDetector / RemoteEvent fire on Frame N.
                    // Extract events first so `point_uncovered` (`ctx.layer_id_at`) never
                    // nests inside `ctx.input`'s Context lock.
                    let (btn_events, input_focused, decidedly_dragging): (Vec<(egui::Pos2, u8, bool)>, bool, bool) =
                        ctx.input(|i| {
                            let evs = i
                                .events
                                .iter()
                                .filter_map(|e| match e {
                                    egui::Event::PointerButton { pos, button, pressed, .. } => {
                                        let b = match button {
                                            PointerButton::Primary => 1u8,
                                            PointerButton::Secondary => 2u8,
                                            _ => return None,
                                        };
                                        Some((*pos, b, *pressed))
                                    }
                                    _ => None,
                                })
                                .collect();
                            (evs, i.focused, i.pointer.is_decidedly_dragging())
                        });
                    let mut captured_any_btn = false;
                    for (pos, b, pressed) in btn_events {
                        let over_gui = if grabbed {
                            win.gui.pointer_over_sink()
                        } else {
                            win.gui.sinks_pointer_at(pos)
                        };
                        let was_held = win.world_mouse.is_held(b);
                        // (the tool's press; a press the game has still ends)
                        if studio && b == 1 && (pressed || !was_held) {
                            continue;
                        }
                        let in_view = grabbed || (has_rect && rect.contains(pos) && point_uncovered(pos));
                        if in_view || (!pressed && was_held) {
                            win.pending_uis_mouse.push((b, pressed, over_gui || !in_view));
                            captured_any_btn = true;
                        }
                        let press_origin = if pressed { None } else { win.world_mouse.press_pos(b) };
                        if win.world_mouse.event(b, pressed, in_view && !over_gui && input_focused) {
                            if pressed {
                                win.world_mouse.set_press_pos(b, pos);
                            }
                            win.pending_input.buttons.push((b, pressed));
                            captured_any_btn = true;
                        }
                        if has_rect && in_view {
                            let ray = win.cam.ray(rect, pos);
                            let ptr = crate::play::game::Pointer {
                                origin: ray.origin,
                                dir: ray.dir,
                                hit: None,
                                click: None,
                                xy: [pos.x - rect.left(), pos.y - rect.top()],
                                view: [rect.width(), rect.height()],
                                side: rustudio_engine::runtime::Side::Client,
                            };
                            win.pending_input.pointer = Some(if over_gui { ptr.covered() } else { ptr });
                            let dragged = decidedly_dragging
                                || press_origin.is_some_and(|orig| orig.distance(pos) > 6.0);
                            if !pressed && was_held && !over_gui && !dragged {
                                win.pending_input.ray_clicks.push((ptr, b));
                            }
                        }
                    }
                    if captured_any_btn {
                        win.pre_captured_buttons_frame = frame_no;
                    }
                }
            }
        } else if self.play_game_input() && cursor_ready && allow_mouse {
            let Some((behavior, menu, kicked)) = self
                .play
                .as_ref()
                .map(|s| (s.mouse_behavior, s.game.menu_open, s.game.kicked.is_some()))
            else {
                return;
            };
            let menu = (self.show_core_gui && menu) || core_menu || kicked || modal_open;
            let grab_ready = self.game_grab.as_ref().is_some_and(|g| g.frames >= 1);
            let active_behavior = if behavior == 0 && self.right_pan { 2 } else { behavior };
            if !menu && grab_ready && active_behavior != 0 {
                let raw_only = touch && active_behavior == 1;
                let pointer_delta = ctx.input(|i| i.pointer.delta());
                let d = if raw_only {
                    raw_mouse_delta(ctx).unwrap_or(Vec2::ZERO)
                } else {
                    ctx.input(|i| locked_mouse_motion(&i.raw.events, pointer_delta))
                };
                if let Some(s) = self.play.as_mut() {
                    s.mouse_delta += glam::Vec2::new(d.x * scale, d.y * scale);
                    if d != Vec2::ZERO {
                        s.mouse_moved = true;
                        s.mouse_move_processed |= self.gui.sinks_mouse_move();
                    }
                }
                self.pre_captured_mouse_frame = frame_no;
            }
        }
    }

    /// While the in-game menu is open nothing holds the cursor: SettingsHub
    /// frees it (Modal + ForceShow) whatever the game's MouseBehavior. On the
    /// frame it opens the window's grab is let go and the arrow shown even
    /// if no grab is on record (a right-drag look, or a grab the platform
    /// kept), so hovering any page can't find the cursor held; after that a
    /// grab of either kind is dropped the moment one appears.
    fn free_cursor_for_menu(&mut self, ctx: &egui::Context) {
        use egui::viewport::CursorGrab;
        use egui::ViewportCommand as V;
        let opened = self.play.as_mut().is_some_and(|s| !std::mem::replace(&mut s.game.menu.cursor_freed, true));
        let held = self.game_grab.take().is_some() | self.look_grab.take().is_some();
        if opened || held {
            // (the cursor stays where the lock held it, as Roblox's does)
            self.cursor_cmd(ctx, V::CursorGrab(CursorGrab::None), "game-grab:menu");
        }
        if opened {
            self.game_cursor_hidden = false;
            self.cursor_cmd(ctx, V::CursorVisible(true), "game-cursor:show");
        }
    }

    /// LockCenter holds the mouse now (shift lock, first person): the
    /// game's mouse is the middle of the view (mouse_lock::game_pointer).
    pub fn lock_center_held(&self) -> bool {
        self.game_grab.is_some()
            && !self.any_menu_open()
            && self
                .play
                .as_ref()
                .is_some_and(|s| s.mouse_behavior == 1)
    }

    /// Lets go of an editor right-drag look grab if one is active (e.g. when a
    /// popup opens, UI intercepts the pointer, or Play starts mid-drag) so
    /// cursor grab and visibility (`CursorVisible(true)`) never leak stuck.
    pub fn release_look_grab(&mut self, ctx: &egui::Context) {
        use egui::viewport::CursorGrab;
        use egui::ViewportCommand as V;
        if let Some(grab) = self.look_grab.take() {
            self.look_grab_ended = true;
            // (a Locked cursor never moved; a Confined one goes back after
            // the release: mouse_lock::release)
            self.cursor_cmd(ctx, V::CursorGrab(CursorGrab::None), "grab:none");
            if grab.confined && cursor_focused(ctx) {
                self.cursor_cmd(ctx, V::CursorPosition(grab.start), "restore-position");
            }
            self.cursor_cmd(ctx, V::CursorVisible(true), "show");
        }
    }

    /// Lets go of a game cursor grab (after Stop).
    pub fn release_game_mouse(&mut self, ctx: &egui::Context) {
        use egui::ViewportCommand as V;
        if let Some(g) = self.game_grab.take() {
            self.release_game_grab(ctx, &g, "game-grab:none");
        }
        if std::mem::take(&mut self.game_cursor_hidden) {
            self.cursor_cmd(ctx, V::CursorVisible(true), "game-cursor:show");
        }
        if !self.is_multi_window() {
            self.release_main_client_mouse(ctx);
        }
    }

    /// Lets go of a main-window cursor grab / hidden cursor held by an in-app
    /// `Tab::PlayClient` (after Stop, tab switch, tab close, or window unfocus).
    pub fn release_main_client_mouse(&mut self, ctx: &egui::Context) {
        use egui::ViewportCommand as V;
        if let Some((cid, g)) = self.client_main_grab.take() {
            self.release_game_grab(ctx, &g, "client-main-grab:none");
            if let Some(win) = self
                .play
                .as_mut()
                .and_then(|s| s.client_windows.iter_mut().find(|w| w.client_id == cid))
            {
                win.game_grab = None;
            }
        }
        if let Some(cid) = self.client_main_cursor_hidden.take() {
            rustudio_engine::mouse_lock::set_cursor_visible(true);
            self.cursor_cmd(ctx, V::CursorVisible(true), "client-main-cursor:show");
            if let Some(win) = self
                .play
                .as_mut()
                .and_then(|s| s.client_windows.iter_mut().find(|w| w.client_id == cid))
            {
                win.cursor_hidden = false;
            }
        }
    }

    /// Swaps placeholders for loaded mesh geometry where the mesh is local.
    /// Swaps placeholders for loaded meshes, adds mesh textures, classic
    /// clothing on character body parts, and Decal / Texture quads.
    /// Hands the renderer the parts that changed since last frame, with
    /// loaded meshes, textures, classic clothing and Decal / Texture quads
    /// resolved. Parts whose assets are still loading are redone when an
    /// asset arrives.
    /// EditableMesh edits since the last frame (runtime/editable.rs
    /// `sync_live`): value edits go into the loaded copy's vertex buffer in
    /// place; rebuilt ones are dropped from the mesh cache and their parts
    /// returned to be redone.
    fn sync_live_meshes(&mut self, removed: &[Ref]) -> (Vec<Ref>, bool) {
        use rustudio_engine::runtime::editable::{self, LivePatch};
        let _s = rustudio_core::bench::scope("sd_live_mesh");
        editable::live_users_gone(removed);
        let patches = editable::sync_live();
        if patches.is_empty() {
            return (Vec::new(), false);
        }
        let mut redo = Vec::new();
        let mut patched = false;
        let queue = self.render_state.as_ref().map(|rs| rs.queue.clone());
        for (id, p) in patches {
            match p {
                LivePatch::Ranges(runs) => {
                    let ok = match (self.meshes.loaded(&id), self.renderer.as_mut(), &queue) {
                        (Some(m), Some(r), Some(q)) => runs.iter().all(|(first, verts)| r.write_mesh_vertices(q, m.index, *first, verts)),
                        _ => false,
                    };
                    if !ok {
                        self.meshes.forget(&id);
                    }
                    patched = true;
                }
                LivePatch::Rebuild { users, skinned } => {
                    self.meshes.forget(&id);
                    if skinned {
                        rustudio_render::skin::forget_base(&id);
                    }
                    redo.extend(users);
                }
                LivePatch::SkinAttrs { users, colors, uvs } => {
                    // In place: the skin base, the shared rest mesh and
                    // each posed part's slot (its compute pass runs again).
                    // (a part without Bone instances never asked for the
                    // base: parse it now, the bytes are still current)
                    if rustudio_render::skin::cached_base(&id).is_none() {
                        if let Some(bytes) = rustudio_core::assets::generated(&id) {
                            rustudio_render::skin::base(&id, &bytes);
                        }
                    }
                    let done = match (rustudio_render::skin::patch_base(&id, &colors, &uvs), self.renderer.as_mut(), &queue) {
                        (Some(b), Some(r), Some(q)) if !rustudio_render::skin::cpu_skinning() => {
                            let plane = b.extent.extend(0.0).to_array();
                            let shared = self.meshes.loaded(&id).is_none_or(|m| {
                                r.rewrite_mesh(q, m.index, &b.positions, &b.normals, &b.uvs, &b.colors, plane)
                            });
                            shared
                                && users.iter().all(|u| {
                                    rustudio_render::skin::slot_of(*u, b.positions.len()).is_none_or(|slot| {
                                        r.rewrite_mesh(q, slot, &b.positions, &b.normals, &b.uvs, &b.colors, plane)
                                    })
                                })
                        }
                        _ => false,
                    };
                    if done {
                        patched = true;
                    } else {
                        let users = editable::live_resnap(&id);
                        self.meshes.forget(&id);
                        rustudio_render::skin::forget_base(&id);
                        redo.extend(users);
                    }
                }
            }
        }
        (redo, patched)
    }

    pub fn sync_draws(&mut self) {
        // EditableMeshes edited since the last frame: their parts' copies
        // patched in place (or rebuilt and the parts redone), in the world
        // and in ViewportFrames.
        let mut removed = self.scene.peek_removed();
        removed.extend(self.vf_scene.peek_removed());
        let (live_redo, patched) = self.sync_live_meshes(&removed);
        if patched {
            if let Some(r) = self.renderer.as_mut() {
                r.touch_layers();
            }
        }
        self.sync_draws_of(false, &live_redo);
        self.sync_viewport_frame_draws(&live_redo);
    }

    fn sync_viewport_frame_draws(&mut self, live_redo: &[Ref]) {
        // ViewportFrames' parts: the same resolution, their own scene,
        // cache and renderer layer.
        std::mem::swap(&mut self.scene, &mut self.vf_scene);
        std::mem::swap(&mut self.draw_cache, &mut self.vf_draw_cache);
        std::mem::swap(&mut self.draws_asset_gen, &mut self.vf_draws_asset_gen);
        let stats = self.draw_stats;
        self.sync_draws_of(true, live_redo);
        self.draw_stats = stats;
        std::mem::swap(&mut self.scene, &mut self.vf_scene);
        std::mem::swap(&mut self.draw_cache, &mut self.vf_draw_cache);
        std::mem::swap(&mut self.draws_asset_gen, &mut self.vf_draws_asset_gen);
    }

    /// `sync_draws` for one scene: the world's, or (`layered`) the parts
    /// in ViewportFrames, each in its frame's renderer layer.
    fn sync_draws_of(&mut self, layered: bool, live_redo: &[Ref]) {
        use rustudio_core::assets::{
            atlas_template_box, classic_part_atlas, clothing_role, part_atlas_slot, ClothingLayer, Composed, Composite,
        };
        use rustudio_render::render::{PartDraw, TexMode};
        let mut changes = self.scene.take_changes();
        changes.changed.extend(live_redo.iter().copied().filter(|r| self.scene.get(*r).is_some()));
        if layered {
            // (the world's light grid doesn't see these)
        } else if changes.full || !changes.changed.is_empty() || !changes.removed.is_empty() || !changes.restyled.is_empty() {
            self.lighting.lightgrid_dirty = true;
            self.lighting.lightocc_dirty = true;
            let fids = &mut self.lighting.lightgrid_fids;
            if changes.full {
                fids.clear();
            } else {
                for r in changes.changed.iter().chain(&changes.removed) {
                    fids.remove(r);
                }
            }
        } else if !changes.moved.is_empty() {
            // In Edit mode, the user is actively moving/rotating parts: mark
            // dirty for immediate incremental lightgrid refresh so big parts
            // don't leave a 1.5 s trailing skylight shadow behind them.
            // In Play mode, moving characters/physics bodies use the slower
            // `lightgrid_moves` cadence.
            if self.is_playing() {
                self.lighting.lightgrid_moves = true;
            } else {
                self.lighting.lightgrid_dirty = true;
            }
            self.lighting.lightocc_dirty = true;
        }
        let regen = self.asset_gen != self.draws_asset_gen;
        if regen && !layered && !cfg!(target_arch = "wasm32") {
            self.lighting.lightgrid_dirty = true;
        }
        // (a material layer put off by the renderer's per-frame budget: the
        // parts waiting on it try again; tracked per DrawCache so ViewportFrame
        // draw sync never clears a deferral recorded by the main scene)
        let regen = regen || self.draw_cache.material_deferred;
        if !changes.full
            && changes.changed.is_empty()
            && changes.removed.is_empty()
            && changes.moved.is_empty()
            && changes.restyled.is_empty()
            && changes.reposed.is_empty()
            && !regen
            && self.draw_cache.deferred_set.is_empty()
        {
            return;
        }
        self.draws_asset_gen = self.asset_gen;
        let cam_pos = self.cam.pos;
        let playing = self.is_playing();
        let doc_dir = self
            .doc
            .path
            .as_ref()
            .and_then(|p| p.parent())
            .map(|p| p.to_path_buf());
        let Game {
            scene,
            assets,
            render_state,
            renderer,
            meshes,
            textures,
            clothing_meshes,
            draw_cache,
            terrain_water_look,
            ..
        } = self;
        let (Some(renderer), Some(rs)) = (renderer.as_mut(), render_state.as_ref()) else {
            return;
        };
        draw_cache.material_deferred = false;
        let _ = renderer.take_material_deferred();
        let (device, queue) = (rs.device.clone(), rs.queue.clone());
        let dir = doc_dir.as_deref();
        let use2022 = scene::use_2022_materials(&self.doc);
        if changes.full {
            if layered {
                renderer.clear_layered_items();
            } else {
                renderer.clear_items();
                // Re-sync Terrain properties (water look, materials) after a full rebuild;
                // streamed solid & water terrain chunks live outside `renderer.items` and stay resident.
                *terrain_water_look = None;
                scene.terrain_dirty = true;
            }
            *draw_cache = DrawCache::default();
        }
        for r in &changes.removed {
            if layered {
                renderer.remove_layered_item(*r);
            } else {
                renderer.remove_item(*r);
            }
            draw_cache.forget(*r);
            for slot in rustudio_render::skin::forget_part(*r) {
                renderer.free_skin_slot(slot);
            }
        }
        // Moved parts: carry their resolved draws along rigidly.
        for r in &changes.moved {
            let (Some(sp), Some(old)) = (scene.get(*r), draw_cache.xf.get(r).copied()) else {
                continue;
            };
            // A CFrame written with the value it already had.
            if sp.xf.pos.abs_diff_eq(old.pos, 1e-5) && sp.xf.rot.abs_diff_eq(old.rot, 1e-6) {
                continue;
            }
            if renderer.move_item(*r, old, sp.xf) {
                draw_cache.xf.insert(*r, sp.xf);
            }
        }
        // Restyled parts (Transparency, Color, Reflectance, CastShadow, glow):
        // their one draw is patched in place, as Studio updates a part's
        // instance data; anything more involved is resolved again below.
        let mut restyle_full = Vec::new();
        if !changes.full {
            let _s = rustudio_core::bench::scope("sd_restyle");
            for r in &changes.restyled {
                let patched = match (scene.get(*r), draw_cache.style.get(r), renderer.item_draws(*r)) {
                    (Some(sp), Some(&(mul, alpha_forced)), Some([old])) => {
                        let mut d = *old;
                        d.color = [0, 1, 2].map(|c| sp.draw.color[c] * mul[c]);
                        if !alpha_forced {
                            d.alpha = sp.draw.alpha;
                        }
                        d.reflectance = sp.draw.reflectance;
                        d.cast_shadow = sp.draw.cast_shadow;
                        if d.surface_tint.is_some() {
                            d.surface_tint = sp.draw.surface_tint;
                        }
                        // (drawn with its mask: the scene re-reads a part
                        // whose glow lights up or goes out)
                        if let (true, Some((_, glow))) = (d.emissive != [0.0; 3], &sp.emissive) {
                            d.emissive = *glow;
                        }
                        Some(d)
                    }
                    _ => None,
                };
                match patched {
                    Some(d) => renderer.set_item(*r, vec![d]),
                    None => restyle_full.push(*r),
                }
            }
        }
        // Parts skinned to something that moved: their skinned copies are
        // posed again in the slots their draws already use, as nothing
        // else about the part changed. A part with no record of its
        // skinned copies, or whose copies can't stay where they are, is
        // resolved again below.
        let mut repose_full = Vec::new();
        if !changes.full {
            let _s = rustudio_core::bench::scope("sd_repose");
            for r in &changes.reposed {
                if !repose(&self.doc, *r, draw_cache.skin.get(r), renderer, &device, &queue) {
                    repose_full.push(*r);
                }
            }
            rustudio_core::bench::add("count: sd_reposed", changes.reposed.len() as f64, 1);
        }
        // (Per cause, for --bench: why parts are resolved again.)
        let redo = |name: &'static str, n: usize| {
            if n > 0 {
                rustudio_core::bench::add(name, n as f64, 1);
            }
        };
        let queue_scope = rustudio_core::bench::scope("sd_queue");
        let mut fresh: Vec<Ref> = Vec::new();
        redo("count: sd_redo_repose", repose_full.len());
        fresh.extend(repose_full);
        if changes.full {
            fresh.extend(scene.parts.iter().map(|p| p.r));
        } else {
            redo("count: sd_redo_changed", changes.changed.len());
            fresh.extend(changes.changed);
        }
        redo("count: sd_redo_restyle", restyle_full.len());
        fresh.extend(restyle_full);
        if regen {
            // A part waiting only on its mesh or textures is redone when one
            // of them can get further (downloaded, parsed, decoded or
            // failed), not each time any asset arrives: Place B's first
            // minute re-resolved ~150 parts a frame that way while its
            // textures streamed in, and a streamed map's parts waiting on
            // their meshes were redone every frame, using up the budget.
            let ready: Vec<Ref> = draw_cache
                .waiting
                .iter()
                .copied()
                .filter(|r| match draw_cache.wait_ids.get(r) {
                    Some(w) => {
                        w.mesh.as_deref().is_some_and(|id| meshes.can_progress(id, assets))
                            || w.textures.iter().any(|id| textures.can_progress(id, assets))
                    }
                    None => true,
                })
                .collect();
            for r in &ready {
                draw_cache.waiting.remove(r);
            }
            redo("count: sd_redo_ready", ready.len());
            fresh.extend(ready);
        }
        // A layered garment is drawn by a body part: what redraws the
        // garment (its SurfaceAppearance's Color, say) redraws that part.
        // If a newly added garment's background cage fit is still Pending,
        // keep the handle in `draw_cache.waiting` so `wrap_gen` wakes it up
        // once fitting finishes and triggers both drawing and motion_deps
        // refresh on the owning body part.
        let mut drawers: Vec<Ref> = Vec::new();
        let mut newly_ready_owners: Vec<Ref> = Vec::new();
        for r in &fresh {
            if !rustudio_render::wrap::is_layered_handle(&self.doc, *r) {
                continue;
            }
            let Some(model) = self
                .doc
                .dom
                .get_by_ref(*r)
                .and_then(|h| self.doc.dom.get_by_ref(h.parent()))
                .map(|a| a.parent())
            else {
                continue;
            };
            match rustudio_render::wrap::fitted(&self.doc, model) {
                rustudio_render::wrap::Lookup::Ready(fit) => {
                    if let Some(owner) = fit.garments.iter().find(|g| g.handle == *r).map(|g| g.owner) {
                        drawers.push(owner);
                        newly_ready_owners.push(owner);
                    }
                }
                rustudio_render::wrap::Lookup::Pending => {
                    draw_cache.waiting.insert(*r);
                    draw_cache.wait_ids.remove(r);
                }
                _ => {}
            }
        }
        redo("count: sd_redo_drawers", drawers.len());
        fresh.extend(drawers);
        // At most a budget's worth a frame (characters and their meshes,
        // textures and clothing arriving together took tens of ms of one
        // frame; a whole streamed scene, seconds), the rest on later
        // frames, nearest the camera first, as Roblox streams parts in
        // [verified: matches Roblox, its FIntGfxPartInvalidationBudgetMs =
        // 4]. The
        // editor still resolves a whole new scene at once (its shots wait
        // on `waiting` only); runs on the simulated clock (--fixed-dt
        // captures) resolve all.
        let budget = (!rustudio_core::sim_clock::on() && (!changes.full || playing))
            .then(|| std::time::Duration::from_secs_f32(rustudio_core::mech::DRAW_SYNC_BUDGET_MS / 1000.0));
        let (queued, waiting_turn) = draw_cache.queue(fresh, scene, cam_pos, budget.is_some());
        draw_cache.follow(&waiting_turn, scene, renderer);
        redo("count: sd_queued", queued.len());
        drop(queue_scope);
        let mut refresh_skin_deps: Vec<Ref> = newly_ready_owners;
        let mut updated_draw_bounds: Vec<(Ref, Vec3, Vec3)> = Vec::new();
        let started = rustudio_core::time::Instant::now();
        let mut todo = queued.into_iter();
        while let Some((pos, r)) = todo.next() {
            if budget.is_some_and(|b| started.elapsed() >= b) {
                let put_off: Vec<Ref> = std::iter::once((pos, r)).chain(todo).map(|(pos, r)| draw_cache.put_off(pos, r)).collect();
                draw_cache.follow(&put_off, scene, renderer);
                break;
            }
            draw_cache.deferred_set.remove(&r);
            let Some(sp) = scene.get(r) else { continue };
            renderer.set_layer(r, sp.layer);
            // Layered garments are drawn with the body parts they fit.
            if rustudio_render::wrap::is_layered_handle(&self.doc, r) {
                renderer.set_item(r, Vec::new());
                continue;
            }
            let mut d = sp.draw;
            let mut extra = Vec::new();
            let mut waiting = false;
            // How the drawn colour relates to the part's (material packs
            // divide out their fallback albedo) and whether its opacity is
            // the part's own: what a restyle patches with.
            let mut color_mul = [1.0f32; 3];
            let mut alpha_forced = false;
            // Textures and the mesh still on their way (the part is redone
            // when one can get further); `waiting` is for everything else.
            let mut tex_wait: Vec<String> = Vec::new();
            let mut mesh_wait: Option<String> = None;
            // A file mesh with no mesh id (an empty SpecialMesh FileMesh):
            // nothing to draw, as in Studio (Place B's striped ground cover, round 23).
            // An empty MeshPart draws Studio's 4×4-stud checkerboard box.
            if d.placeholder
                && sp.mesh_asset.is_none()
                && !self.doc.class_of(sp.r).is_some_and(|c| c == "MeshPart")
            {
                d.alpha = 0.0;
                d.placeholder = false;
                alpha_forced = true;
            }
            // A body part under layered clothing drops the faces its
            // garments hide (hsr.rs), drawn from a trimmed copy of its mesh.
            let mut hsr_wait = false;
            let hsr_id = match &sp.mesh_asset {
                Some(asset) if asset.fit_to_part && self.doc.class_of(sp.r).is_some_and(|c| c == "MeshPart") => {
                    match rustudio_render::hsr::body_mesh(&self.doc, sp.r, &asset.id) {
                        rustudio_render::hsr::Look::Ready(id) => Some(id),
                        rustudio_render::hsr::Look::Pending => {
                            hsr_wait = true;
                            None
                        }
                        rustudio_render::hsr::Look::None => None,
                    }
                }
                _ => None,
            };
            // A skinned mesh (its id and base) and this frame's pose (None
            // inside: at rest), for its decals.
            let mut skin_base: Option<(String, std::sync::Arc<rustudio_render::skin::Base>)> = None;
            let mut skin_pose: Option<Option<(Vec<Xform>, Vec3, Vec3)>> = None;
            // What a re-pose of this part redoes (DrawCache::skin).
            let mut recipe = SkinRecipe::default();
            // The drawn mesh has UVs of its own (MeshCache::authored_uvs).
            let mut mesh_uvs = true;
            // EditableMesh draw-space offset (mesh bounds center × visual scale).
            let mut skin_draw_offset = Vec3::ZERO;
            if let Some(asset) = &sp.mesh_asset {
                waiting = true;
                let sd = rustudio_core::bench::scope("sd_mesh_get");
                // (a WrapDeformer's result shown in place of the part's mesh)
                let shown = rustudio_engine::runtime::editable::shown_mesh(sp.r);
                let mesh_id = shown.as_deref().or(hsr_id.as_deref()).unwrap_or(&asset.id);
                rustudio_engine::runtime::editable::live_user(mesh_id, sp.r);
                let mut active_mesh_id = mesh_id.to_string();
                let mut got = meshes.live(mesh_id, &mut |v| renderer.add_mesh_vertices(&device, v)).or_else(|| {
                    meshes.get_colored(mesh_id, asset.vertex_colors, dir, assets, &mut |p| renderer.add_mesh_prepared(&device, p))
                });
                // If a PartOperation's cloud AssetId/Content failed to download
                // or parse (e.g. private/offline Studio union), fall back to
                // re-solving its embedded ChildData2 / ChildData.
                if got.is_none()
                    && matches!(meshes.state(&asset.id), Some(Err(_)))
                    && self.doc.class_of(sp.r).is_some_and(|c| rustudio_core::doc::is_a(c.as_str(), "PartOperation"))
                {
                    if let Some(fallback) = rustudio_core::mesh::union_mesh_from_child_data(&self.doc, sp.r) {
                        active_mesh_id = fallback.id;
                        got = meshes.get_colored(&active_mesh_id, fallback.vertex_colors, dir, assets, &mut |p| {
                            renderer.add_mesh_prepared(&device, p)
                        });
                    }
                }
                let mesh_id = active_mesh_id.as_str();
                drop(sd);
                if let Some(m) = got {
                    waiting = false;
                    mesh_uvs = meshes.authored_uvs(mesh_id);
                    d.custom_mesh = Some(m.index);
                    d.placeholder = false;
                    if { static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new(); *TRACE.get_or_init(|| std::env::var_os("RUSTUDIO_MESH_DENSITY_TRACE").is_some()) } && self.doc.class_of(sp.r).is_some_and(|c| c == "MeshPart") {
                        static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
                        if SEEN.get_or_init(Default::default).lock().unwrap().insert(format!("{:?}", sp.r)) {
                            eprintln!("MESHPART_SOURCE {:?} Size={:?} MeshSize={:?} InitialSize={:?} bounds_extent={:?} uv={}", sp.r, d.size, self.doc.prop(sp.r,"MeshSize"), self.doc.prop(sp.r,"InitialSize"), m.extent, if sp.texture_id.is_some() { "authored" } else { "built-in stud projection" });
                        }
                    }
                    // Studio: source mesh units
                    // scale by current Size / stored InitialSize (MeshSize).
                    // The upload normalized by extent, so restore that factor.
                    if asset.fit_to_part
                        && self.doc.class_of(sp.r).is_some_and(|c| {
                            c == "MeshPart" || rustudio_core::doc::is_a(c.as_str(), "PartOperation")
                        })
                    {
                        if let Some(initial) = rustudio_render::skin::initial_size_of(&self.doc, sp.r) {
                            let scale = sp.size / initial;
                            d.size = sp.size * (m.extent / initial);
                            if rustudio_core::editable_source::is_raw_local_mesh(mesh_id) {
                                // EditableMesh vertices stay in raw local coordinates
                                // around (0, 0, 0) rather than being centered at CFrame.
                                let off = m.center * scale;
                                d.xf.pos = sp.xf.pos + sp.xf.rot * off;
                                skin_draw_offset = off;
                                updated_draw_bounds.push((sp.r, off, d.size));
                            }
                        }
                    }
                    if !asset.fit_to_part {
                        d.size = m.extent * asset.scale;
                        d.xf.pos += d.xf.rot * asset.offset;
                        if asset.origin {
                            d.xf.pos += d.xf.rot * (m.center * asset.scale);
                        }
                    }
                    // A MeshPart with Bones, FaceControls, or S15 jointed
                    // BaseParts: its skinned mesh, deformed by current frames
                    // (skin.rs). Uses `mesh_id` so HSR-trimmed skinned bodies
                    // deform and draw with hidden faces already removed.
                    let _skin_scope = rustudio_core::bench::scope("sd_skin");
                    let try_skin = asset.fit_to_part
                        && (rustudio_render::skin::part_has_bones(&self.doc, sp.r, mesh_id)
                            || (meshes.has_skin(mesh_id)
                                && rustudio_render::skin::part_in_jointed_model(&self.doc, sp.r)));
                    if try_skin {
                        // (the parsed base once there is one: no fetch of the
                        // bytes per redo; parsed on the asset workers, the
                        // part drawn at rest until then)
                        let base = rustudio_render::skin::cached_base(mesh_id).or_else(|| match assets.content(mesh_id, dir) {
                            rustudio_core::assets::Fetch::Ready(bytes) => rustudio_render::skin::base_async(mesh_id, bytes).unwrap_or_else(|| {
                                waiting = true;
                                None
                            }),
                            _ => None,
                        });
                        {
                            if let Some(base) = base {
                                if !sp.skinned && rustudio_render::skin::lookup(&self.doc, sp.r, &base).any {
                                    refresh_skin_deps.push(sp.r);
                                }
                                skin_base = Some((mesh_id.to_string(), base.clone()));
                                recipe.base = Some(base.clone());
                                recipe.draw_offset = skin_draw_offset;
                                if rustudio_render::skin::cpu_skinning() || !renderer.can_skin_gpu() {
                                    if let Some((palette, scale, origin)) = rustudio_render::skin::pose_with_offset(&self.doc, sp.r, &base, skin_draw_offset) {
                                        skin_pose = Some(Some((palette.clone(), scale, origin)));
                                        let (p, n) = rustudio_render::skin::deform(&base, &palette, scale, origin);
                                        let have = rustudio_render::skin::slot_of(sp.r, p.len());
                                        let idx = renderer.set_mesh(&device, &queue, have, &p, &n, &base.uvs, &base.colors);
                                        rustudio_render::skin::set_slot(sp.r, idx, p.len());
                                        recipe.job((sp.r, 0), &base, mesh_id, true, idx);
                                        d.custom_mesh = Some(idx);
                                    }
                                } else if let Some((palette, scale, origin)) = rustudio_render::skin::pose_with_offset(&self.doc, sp.r, &base, skin_draw_offset) {
                                    skin_pose = Some(Some((palette.clone(), scale, origin)));
                                    // GPU skinning (skin_gpu.rs): only the palette goes up.
                                    let corners = base.positions.len();
                                    let have = rustudio_render::skin::slot_of(sp.r, corners);
                                    // Redone with the pose its slot already holds
                                    // (another reason, or a Bone it doesn't use):
                                    // no skinning pass, no upload.
                                    let idx = match have {
                                        Some(i) if rustudio_render::skin::same_pose(sp.r, 0, &base, &palette, scale, origin) => i,
                                        _ => {
                                            if have.is_none() {
                                                rustudio_render::skin::same_pose(sp.r, 0, &base, &palette, scale, origin);
                                            }
                                            let req = rustudio_render::skin_gpu::Request { key: mesh_id, base: &base, palette: &palette, scale, origin };
                                            renderer.skin_mesh(&device, &queue, have, &req)
                                        }
                                    };
                                    rustudio_render::skin::set_slot(sp.r, idx, corners);
                                    recipe.job((sp.r, 0), &base, mesh_id, true, idx);
                                    d.custom_mesh = Some(idx);
                                }
                            }
                        }
                    }
                } else {
                    // No mesh yet (downloading) or none to have (Roblox refused
                    // the download, or it doesn't parse): Studio draws such a
                    // part as nothing until its mesh is in (tools/fidelity
                    // Place B), not a striped box. A pending one is redone when
                    // its mesh can get further (`wait_ids`).
                    waiting = false;
                    if !matches!(meshes.state(mesh_id), Some(Err(_))) {
                        mesh_wait = Some(mesh_id.to_string());
                    }
                    d.alpha = 0.0;
                    d.placeholder = false;
                    alpha_forced = true;
                }
            }
            let sd_tex = rustudio_core::bench::scope("sd_texture");
            let sa_maps = rustudio_render::scene::surface_maps(&self.doc, r);
            // (the pack's composite being made: not made again from the loose maps)
            let mut pack_composing = false;
            let mut pack_pending = false;
            if let Some(pack) = (d.surface_tint.is_some() && sp.emissive.is_none())
                .then(|| rustudio_render::scene::surface_appearance_pack(&self.doc, r))
                .flatten()
            {
                let color = sp.texture_id.as_deref();
                let [normal, roughness, metalness] = sa_maps.as_ref()
                    .map(|maps| maps.each_ref().map(Option::as_deref)).unwrap_or_default();
                let sources = [color, normal, roughness, metalness];
                let key = format!("surface-pack|{pack}|{sources:?}");
                if let Some(index) = textures.composite_index(&key) {
                    d.texture = Some(index);
                    d.tex_mode = sp.tex_kind;
                } else {
                    use rustudio_render::matpack::{surface_appearance_maps, Lookup};
                    match surface_appearance_maps(pack) {
                        Lookup::Ready(maps) if color.is_some() && !maps.matches_surface_maps(sources) => {
                            maps.release_pixels();
                        }
                        Lookup::Ready(maps) => {
                            let (base, color_pending) = match color {
                                Some(color) => {
                                    textures.want_pixels(color);
                                    let base = textures.fetch_pixels(color, dir, assets);
                                    let pending = base.is_none() && !textures.failed(color);
                                    (base, pending)
                                }
                                None => (None, false),
                            };
                            if color_pending {
                                waiting = true;
                                pack_pending = true;
                            } else if let Some(pixels) = maps.pixels() {
                                let (pw, ph) = (pixels.size, pixels.size_y);
                                let inputs: Vec<&str> = color.into_iter().filter(|_| base.is_some()).collect();
                                let base_for_build = base.clone();
                                // (made on an asset worker, uploaded within the
                                // frame's texture budget: TextureCache::composite)
                                let composed = textures.composite(
                                    &key,
                                    &inputs,
                                    move || {
                                        // The loose color keeps the original coverage and
                                        // tint mask when the pack uses opaque RGB (the
                                        // pack's albedo comes with its mip chain). When
                                        // there is no loose ColorMap (or its download
                                        // failed), use the pack's own albedo directly.
                                        let mut c = match base_for_build {
                                            Some(base) if !base.pixels.chunks_exact(4).all(|p| p[3] == 255) => {
                                                Composite::new(std::sync::Arc::unwrap_or_clone(base))
                                            }
                                            _ => Composite {
                                                image: rustudio_core::texture::Rgba {
                                                    width: pw,
                                                    height: ph,
                                                    pixels: pixels.albedo.clone(),
                                                },
                                                mips: None,
                                                mask: None,
                                                packed: None,
                                                separate: None,
                                            },
                                        };
                                        c.mask = pixels.emissive.clone().map(std::sync::Arc::new);
                                        c.packed = Some((pw, ph, pixels.surface.clone()));
                                        Some(c)
                                    },
                                    &mut |c, slot| {
                                        rustudio_render::render::reuse_texture_slot(slot);
                                        rustudio_render::render::tint_mask_texture(sp.tex_kind == rustudio_render::render::TexMode::TintMask);
                                        renderer.add_texture_surface(
                                            &device,
                                            &queue,
                                            c.image.width,
                                            c.image.height,
                                            &c.image.pixels,
                                            c.mask.as_ref().map(|m| (m.width, m.height, m.pixels.as_slice())),
                                            c.packed.as_ref().map(|(w, h, p)| (*w, *h, p.as_slice())),
                                        )
                                    },
                                );
                                waiting |= composed.pending();
                                pack_composing = composed.pending();
                                if let Some(index) = composed.index() {
                                    d.texture = Some(index);
                                    d.tex_mode = sp.tex_kind;
                                    if maps.found[4] {
                                        if let Some((_, strength)) = &sp.emissive {
                                            d.emissive = *strength;
                                        } else if let Some(strength) = rustudio_render::scene::surface_emissive_factor(&self.doc, r) {
                                            d.emissive = strength;
                                        }
                                    }
                                }
                                // (held until it is made: a redo meanwhile finds it composing)
                                if !composed.pending() {
                                    maps.release_pixels();
                                    if let Some(color) = color {
                                        textures.release_pixels(std::iter::once(color));
                                    }
                                }
                            } else {
                                rustudio_render::matpack::request_pixels(&maps);
                                waiting = true;
                                pack_pending = true;
                            }
                        }
                        Lookup::Pending => {
                            waiting = true;
                            pack_pending = true;
                        }
                        Lookup::Unavailable(_) => {}
                    }
                }
            }
            if let Some(tid) = sp.texture_id.as_ref().filter(|_| d.texture.is_none() && !pack_composing) {
                // A SurfaceAppearance's composite is made from its images'
                // pixels: kept past their upload until it is made (other
                // textures' pixels go once they are on the GPU).
                let surface = sa_maps.map(|ids| {
                    let mut ids = ids.to_vec();
                    ids.push(sp.emissive.as_ref().map(|(id, _)| id.clone()));
                    let key = format!("surface|{tid}|{ids:?}");
                    (ids, key)
                });
                let emissive_key = match (&surface, &sp.emissive) {
                    (None, Some((mask_id, _))) => Some(format!("emissive|{tid}|{mask_id}")),
                    _ => None,
                };
                if let Some((ids, key)) = surface {
                    let (idx, pend) = resolve_surface_appearance(
                        Some(tid.as_str()),
                        &ids,
                        &key,
                        sp.tex_kind,
                        textures,
                        dir,
                        assets,
                        renderer,
                        &device,
                        &queue,
                        &mut tex_wait,
                    );
                    waiting |= pend;
                    if let Some(index) = idx {
                        d.texture = Some(index);
                        d.tex_mode = sp.tex_kind;
                        if let Some((_, strength)) = &sp.emissive { d.emissive = *strength; }
                    }
                } else if let (Some(key), Some((mask_id, strength))) = (emissive_key, &sp.emissive) {
                    if let Some(index) = textures.composite_index(&key) {
                        d.texture = Some(index);
                        d.tex_mode = sp.tex_kind;
                        d.emissive = *strength;
                    } else {
                        textures.want_pixels(tid);
                        textures.want_pixels(mask_id);
                        let base = textures.fetch_pixels(tid, dir, assets);
                        let mask = textures.fetch_pixels(mask_id, dir, assets);
                        if base.is_none() && !textures.failed(tid) {
                            tex_wait.push(tid.clone());
                        }
                        if mask.is_none() && !textures.failed(mask_id) {
                            tex_wait.push(mask_id.clone());
                        }
                        if let (Some(base), Some(mask)) = (base, mask) {
                            let composed = textures.composite(
                                &key,
                                &[tid.as_str(), mask_id.as_str()],
                                move || {
                                    let mut c = Composite::new(std::sync::Arc::unwrap_or_clone(base));
                                    c.mask = Some(mask);
                                    Some(c)
                                },
                                &mut |c, slot| {
                                    rustudio_render::render::reuse_texture_slot(slot);
                                    rustudio_render::render::tint_mask_texture(sp.tex_kind == rustudio_render::render::TexMode::TintMask);
                                    renderer.add_texture_emissive(
                                        &device,
                                        &queue,
                                        c.image.width,
                                        c.image.height,
                                        &c.image.pixels,
                                        c.mask.as_ref().map(|m| (m.width, m.height, m.pixels.as_slice())),
                                    )
                                },
                            );
                            waiting |= composed.pending();
                            if !composed.pending() {
                                textures.release_pixels([tid.as_str(), mask_id.as_str()]);
                            }
                            if let Some(i) = composed.index() {
                                d.texture = Some(i);
                                d.tex_mode = sp.tex_kind;
                                d.emissive = *strength;
                            }
                        }
                    }
                } else {
                    match textures.image(tid, dir, assets, &mut |img, slot| {
                        rustudio_render::render::reuse_texture_slot(slot);
                        rustudio_render::render::tint_mask_texture(sp.tex_kind == rustudio_render::render::TexMode::TintMask);
                        renderer.add_texture(&device, &queue, img.width, img.height, &img.pixels)
                    }) {
                        Some(t) => {
                            d.texture = Some(t.index);
                            d.tex_mode = sp.tex_kind;
                        }
                        None => {
                            if !textures.failed(tid) {
                                tex_wait.push(tid.clone());
                            }
                        }
                    }
                }
            } else if d.texture.is_none()
                && !pack_composing
                && !pack_pending
                && sp.texture_id.is_none()
                && (sa_maps.is_some() || sp.emissive.is_some())
            {
                // SurfaceAppearance with empty ColorMap but NormalMap / RoughnessMap /
                // MetalnessMap / EmissiveMask: Studio's SurfaceAppearanceFS binds a
                // transparent diffuse texel (Overlay -> keeps part Color) while still
                // sampling the PBR surface and emissive maps.
                let mut ids: Vec<Option<String>> = sa_maps.map(|m| m.to_vec()).unwrap_or_else(|| vec![None, None, None]);
                ids.push(sp.emissive.as_ref().map(|(id, _)| id.clone()));
                let key = format!("surface-only|{ids:?}");
                let (idx, pend) = resolve_surface_appearance(
                    None,
                    &ids,
                    &key,
                    TexMode::Over,
                    textures,
                    dir,
                    assets,
                    renderer,
                    &device,
                    &queue,
                    &mut tex_wait,
                );
                waiting |= pend;
                if let Some(index) = idx {
                    d.texture = Some(index);
                    d.tex_mode = TexMode::Over;
                    d.surface_tint = Some([1.0, 1.0, 1.0]);
                    if let Some((_, strength)) = &sp.emissive { d.emissive = *strength; }
                }
            }
            drop(sd_tex);
            let _sd_rest = rustudio_core::bench::scope("sd_rest");
            // A mesh body part keeps its mesh under clothing, its UVs
            // re-projected onto the template (assets::body_template_uvs):
            // its own UVs are for Roblox's composited clothing atlas.
            let has_mesh = sp.mesh_asset.is_some() && d.custom_mesh.is_some();
            if let Some(cloth) = &sp.clothing {
                let (name, shirt, pants) = (&cloth.part, &cloth.shirt, &cloth.pants);
                let (shirt_color, pants_color) = (cloth.shirt_color, cloth.pants_color);
                if let Some(role) = clothing_role(name) {
                    let _sc = rustudio_core::bench::scope("sd_clothing");
                    let box_mesh = *clothing_meshes.entry(format!("atlas-box|{name}")).or_insert_with(|| {
                        let (p, n, u) = atlas_template_box(&role);
                        renderer.add_mesh(&device, &p, &n, &u)
                    });
                    let mut mesh = (!has_mesh).then_some(box_mesh);
                    // R15 body MeshParts: their own UVs into their cell of
                    // the composited atlas (assets::r15_composite) when
                    // Studio's composit meshes are available; otherwise fall
                    // back to the padded 512×512 six-face atlas so R15
                    // clothing still renders without a Studio install.
                    let r15 = sp.r15_look.filter(|_| has_mesh && rustudio_core::assets::has_r15_composit_meshes());
                    // (made on the asset workers: `waiting` until uploaded,
                    // the part drawn without its clothing meanwhile)
                    if let (Some(_), Some(asset)) = (r15, &sp.mesh_asset) {
                        let key = format!("r15-clothing|{name}|{}", asset.id);
                        let part = name.clone();
                        let made = meshes.derived(&key, &asset.id, dir, assets, move |bytes| {
                            let (p, n, uv) = rustudio_core::assets::mesh_for_upload(bytes)?;
                            let uv = rustudio_core::assets::r15_atlas_uvs(&part, &uv)?;
                            Some((p, n, uv))
                        }, &mut |p, n, uv| renderer.add_mesh(&device, p, n, uv));
                        mesh = made.map(|m| m.unwrap_or(box_mesh));
                    } else if let (true, Some(asset)) = (has_mesh, &sp.mesh_asset) {
                        let key = format!("body-clothing-atlas|{name}|{}", asset.id);
                        let part = name.clone();
                        let made = meshes.derived(&key, &asset.id, dir, assets, move |bytes| {
                            let (p, n, _) = rustudio_core::assets::mesh_for_upload(bytes)?;
                            let uv = rustudio_core::assets::body_atlas_template_uvs(&part, &p)?;
                            Some((p, n, uv))
                        }, &mut |p, n, uv| renderer.add_mesh(&device, p, n, uv));
                        // Unreadable mesh: the padded template box.
                        mesh = made.map(|m| m.unwrap_or(box_mesh));
                    }
                    let mut img = |id: &Option<String>| {
                        id.as_ref().and_then(|id| {
                            textures.image(id, dir, assets, &mut |im, slot| {
                                rustudio_render::render::reuse_texture_slot(slot);
                                renderer
                                    .add_texture(&device, &queue, im.width, im.height, &im.pixels)
                            })
                        })
                    };
                    let (s, p) = (img(shirt), img(pants));
                    let inputs: Vec<&str> = shirt.iter().chain(pants.iter()).map(|i| i.as_str()).collect();
                    let mut upload = |c: &rustudio_core::assets::Composite, slot: Option<u32>| {
                        rustudio_render::render::reuse_texture_slot(slot);
                        renderer.add_texture(&device, &queue, c.image.width, c.image.height, &c.image.pixels)
                    };
                    // Composites start once both images settled (loaded, or
                    // absent/failed): one started before has no inputs, fails,
                    // and stays failed (an R6 Torso drew grey under its shirt).
                    let is_settled = |id: &Option<String>, got: Option<rustudio_core::assets::LoadedTexture>| {
                        id.as_ref().is_none_or(|id| got.is_some() || textures.failed(id))
                    };
                    let settled = is_settled(shirt, s) && is_settled(pants, p);
                    let r15_tex = r15.filter(|_| settled).and_then(|look| {
                        let key = format!("r15|{shirt:?}|{pants:?}|{}", look.key());
                        if let Some(i) = textures.composite_index(&key) {
                            return Some(Composed::Ready(i));
                        }
                        let spx = s.and(shirt.as_ref()).and_then(|id| textures.pixel_source(id, dir, assets));
                        let ppx = p.and(pants.as_ref()).and_then(|id| textures.pixel_source(id, dir, assets));
                        Some(textures.composite(
                            &key,
                            &inputs,
                            move || {
                                let (s, p) = (spx.and_then(|x| x.get()), ppx.and_then(|x| x.get()));
                                rustudio_core::assets::r15_composite(&look, s.as_deref(), p.as_deref()).map(Composite::new)
                            },
                            &mut upload,
                        ))
                    });
                    let tex = if r15.is_some() { r15_tex } else if !settled { None } else {
                        let slot = part_atlas_slot(name).unwrap_or("torso");
                        match role.layer {
                            ClothingLayer::Shirt => s.as_ref().and(shirt.as_ref()).map(|sid| {
                                let key = format!("part-atlas|{slot}|{sid}|{shirt_color:?}");
                                match textures.composite_index(&key) {
                                    Some(i) => Composed::Ready(i),
                                    None => {
                                        let spx = textures.pixel_source(sid, dir, assets);
                                        textures.composite(
                                            &key,
                                            &[sid.as_str()],
                                            move || {
                                                let s = spx.and_then(|x| x.get());
                                                classic_part_atlas(&role, None, [255; 3], s.as_deref(), shirt_color).map(Composite::new)
                                            },
                                            &mut upload,
                                        )
                                    }
                                }
                            }),
                            ClothingLayer::Pants => p.as_ref().and(pants.as_ref()).map(|pid| {
                                let key = format!("part-atlas|{slot}|{pid}|{pants_color:?}");
                                match textures.composite_index(&key) {
                                    Some(i) => Composed::Ready(i),
                                    None => {
                                        let ppx = textures.pixel_source(pid, dir, assets);
                                        textures.composite(
                                            &key,
                                            &[pid.as_str()],
                                            move || {
                                                let p = ppx.and_then(|x| x.get());
                                                classic_part_atlas(&role, p.as_deref(), pants_color, None, [255; 3]).map(Composite::new)
                                            },
                                            &mut upload,
                                        )
                                    }
                                }
                            }),
                            ClothingLayer::Torso => {
                                let key = format!("part-atlas|{slot}|{shirt:?}|{shirt_color:?}|{pants:?}|{pants_color:?}");
                                Some(match textures.composite_index(&key) {
                                    Some(i) => Composed::Ready(i),
                                    None => {
                                        let spx = s.and(shirt.as_ref()).and_then(|id| textures.pixel_source(id, dir, assets));
                                        let ppx = p.and(pants.as_ref()).and_then(|id| textures.pixel_source(id, dir, assets));
                                        textures.composite(
                                            &key,
                                            &inputs,
                                            move || {
                                                let (s, p) = (spx.and_then(|x| x.get()), ppx.and_then(|x| x.get()));
                                                classic_part_atlas(&role, p.as_deref(), pants_color, s.as_deref(), shirt_color).map(Composite::new)
                                            },
                                            &mut upload,
                                        )
                                    }
                                })
                            }
                        }
                    };
                    let tex = tex.and_then(|t| {
                        waiting |= t.pending();
                        t.index()
                    });
                    // (a mesh body part's clothing UVs come with its clothing mesh;
                    // once all inputs are settled, a limb with no clothing layer or
                    // a permanently failed image must not keep waiting every frame)
                    if (!settled && tex.is_none()) || (mesh.is_none() && has_mesh) {
                        waiting = true;
                    }
                    if let (Some(tex), true) = (tex, mesh.is_some() || !has_mesh) {
                        // A deformed skinned R15 body part (S15) wearing classic
                        // Shirt/Pants keeps its skinning deformation with the
                        // R15 clothing atlas UVs instead of reverting to the
                        // rigid clothing mesh copy.
                        let skinned_cloth = r15
                            .and_then(|_| skin_base.as_ref())
                            .and_then(|(sid, sbase)| {
                                let (palette, scale, origin) = skin_pose.as_ref()?.as_ref()?;
                                let cb = rustudio_render::skin::r15_clothing_base(sbase, sid, name)?;
                                let tag = rustudio_render::skin::R15_CLOTHING_TAG;
                                let corners = cb.positions.len();
                                let have = rustudio_render::skin::slot_of_tag(sp.r, tag, corners);
                                let idx = if rustudio_render::skin::cpu_skinning() {
                                    let (p, n) = rustudio_render::skin::deform(&cb, palette, *scale, *origin);
                                    renderer.set_mesh(&device, &queue, have, &p, &n, &cb.uvs, &cb.colors)
                                } else {
                                    match have {
                                        Some(i) if rustudio_render::skin::same_pose(sp.r, tag, &cb, palette, *scale, *origin) => i,
                                        _ => {
                                            if have.is_none() {
                                                rustudio_render::skin::same_pose(sp.r, tag, &cb, palette, *scale, *origin);
                                            }
                                            let ckey = format!("r15cloth|{name}|{sid}");
                                            let req = rustudio_render::skin_gpu::Request { key: &ckey, base: &cb, palette, scale: *scale, origin: *origin };
                                            renderer.skin_mesh(&device, &queue, have, &req)
                                        }
                                    }
                                };
                                rustudio_render::skin::set_slot_tag(sp.r, tag, idx, corners);
                                recipe.job((sp.r, tag), &cb, &format!("r15cloth|{name}|{sid}"), true, idx);
                                Some(idx)
                            });
                        if let Some(mesh) = skinned_cloth.or(mesh) {
                            d.custom_mesh = Some(mesh);
                        }
                        d.texture = Some(tex);
                        d.tex_mode = TexMode::Over;
                        d.surface_tint = None;
                        d.placeholder = false;
                    }
                }
            }
            // A MeshPart draws single-sided unless DoubleSided, as Studio:
            // the Moon Phases Waist Display's inverted-hull outline shells
            // show in Studio only as dark rims around their spheres.
            // File meshes (MeshPart, SpecialMesh FileMesh) draw single-sided,
            // as Studio, unless a MeshPart is DoubleSided: the Moon Phases
            // Waist Display's inverted-hull outline shells show in Studio only
            // as dark rims around their spheres. CSG keeps two-sided.
            if let (Some(i), Some(_)) = (d.custom_mesh, &sp.mesh_asset) {
                let class = self.doc.class_of(sp.r);
                let csg = class.as_ref().is_some_and(|c| matches!(c.as_str(), "UnionOperation" | "NegateOperation" | "IntersectOperation"));
                if !csg {
                    use rustudio_render::render::MeshFidelity;
                    let mesh_part = class.as_ref().is_some_and(|c| c == "MeshPart");
                    let double = mesh_part
                        && matches!(self.doc.prop(sp.r, "DoubleSided"), Some(rbx_dom_weak::types::Variant::Bool(true)));
                    let fidelity = if mesh_part {
                        match self.doc.prop(sp.r, "RenderFidelity") {
                            Some(rbx_dom_weak::types::Variant::Enum(value)) => MeshFidelity::from_enum(value.to_u32()),
                            _ => MeshFidelity::Automatic,
                        }
                    } else {
                        MeshFidelity::Precise
                    };
                    d.custom_mesh = Some(renderer.mesh_cull_slot(i, !double, fidelity));
                }
            }
            // A MaterialVariant draws through the part material shader, like
            // Studio (per-face UVs, slopes included; normal / roughness /
            // metalness maps). Its six ColorMap decals stay only as the
            // fallback when the pack can't be built.
            let sd_variant = rustudio_core::bench::scope("sd_variant");
            let variant_maps = match sp.variant_pack {
                Some((pack, _)) if d.texture.is_none() && !d.placeholder && d.material < 0.5 => {
                    match rustudio_render::matpack::pack_maps(pack, 0xffff_ffff) {
                        // Fall back to the ColorMap decals when array growth failed
                        // or there are no remaining shader parameter slots.
                        rustudio_render::matpack::Lookup::Ready(m) => {
                            match renderer.can_bind_variant(pack) {
                                rustudio_render::render::VariantBind::Ready => {
                                    if renderer.material_layer(&device, &queue, &m) >= 0 {
                                        Some(Some(m))
                                    } else {
                                        match renderer.can_bind_variant(pack) {
                                            rustudio_render::render::VariantBind::Ready => {
                                                waiting = true;
                                                Some(None)
                                            }
                                            rustudio_render::render::VariantBind::RetryLater => {
                                                waiting = true;
                                                None
                                            }
                                            rustudio_render::render::VariantBind::Exhausted => None,
                                        }
                                    }
                                }
                                rustudio_render::render::VariantBind::RetryLater => {
                                    waiting = true;
                                    None
                                }
                                rustudio_render::render::VariantBind::Exhausted => None,
                            }
                        }
                        // (loading, or its released maps on their way back)
                        rustudio_render::matpack::Lookup::Pending => {
                            waiting = true;
                            Some(None)
                        }
                        rustudio_render::matpack::Lookup::Unavailable(_) => None,
                    }
                }
                _ => None,
            };
            drop(sd_variant);
            // LocalTransparencyModifier fades a part's Decals and Textures too
            // (Studio: the first-person camera hides the head's face this way),
            // while the part's own Transparency leaves them showing.
            let ltm_keep = 1.0
                - scene::f32_of(self.doc.prop(sp.r, "LocalTransparencyModifier"))
                    .unwrap_or(0.0)
                    .clamp(0.0, 1.0);
            let sd_decals = rustudio_core::bench::scope("sd_decals");
            // While a mesh asset (MeshPart or FileMesh SpecialMesh) is still
            // loading, the part stays invisible (`d.alpha = 0.0`): do not emit
            // fallback box decals or MaterialVariant quads onto its bounding box.
            let mesh_missing = sp.mesh_asset.is_some() && d.custom_mesh.is_none();
            for dec in if mesh_missing { &[][..] } else { sp.decals.as_slice() } {
                if dec.base_surface && (variant_maps.is_some() || d.texture.is_some()) {
                    continue;
                }
                let Some(t) = textures.image(&dec.id, dir, assets, &mut |img, slot| {
                    rustudio_render::render::reuse_texture_slot(slot);
                    renderer.add_texture(&device, &queue, img.width, img.height, &img.pixels)
                }) else {
                    if !textures.failed(&dec.id) {
                        tex_wait.push(dec.id.clone());
                    }
                    continue;
                };
                let (axis, sign) = match dec.face {
                    0 => (0, 1.0),
                    1 => (1, 1.0),
                    2 => (2, 1.0),
                    3 => (0, -1.0),
                    4 => (1, -1.0),
                    _ => (2, -1.0),
                };
                // Project onto the actual front-facing mesh triangles rather than
                // drawing a closed slab in front of the mesh (a decal that goes
                // through the mesh's own UVs is drawn first, below). Built-in wedges
                // too: Studio clips a wedge's Front / Top Texture to its slope
                // and a Right / Left one to the triangle (Pirate Island's bow).
                let shape = (sp.mesh_asset.is_none() && d.custom_mesh.is_none())
                    .then(|| rustudio_render::render::shape_triangles(sp.draw.mesh).map(|t| (format!("{:?}", sp.draw.mesh), std::sync::Arc::new(t))))
                    .flatten();
                let is_shape = shape.is_some();
                // Textures too: Studio projects a tiled Texture on a
                // MeshPart onto the same triangles as a Decal.
                let tris = shape.or_else(|| {
                    sp.mesh_asset.as_ref().and_then(|a| rustudio_core::assets::mesh_triangles(&a.id).map(|t| (a.id.clone(), t)))
                });
                let ext = sp
                    .mesh_asset
                    .as_ref()
                    .and_then(|a| rustudio_core::assets::mesh_extent(&a.id))
                    .unwrap_or(Vec3::ONE);
                // A dynamic head (a MeshPart with FaceControls): Studio 0.747
                // draws its Front Decal through the mesh's own UVs over the
                // whole head, like a TextureID (tools/facsprobe.py: the grid
                // as a Front Decal and as TextureID give the same picture),
                // on the skinned (FACS-posed) mesh.
                let face_head = dec.face == 5
                    && dec.tiling.is_none()
                    && sp.mesh_asset.is_some()
                    && mesh_uvs
                    && self.doc.dom.get_by_ref(sp.r).is_some_and(|i| {
                        i.children().iter().any(|c| self.doc.class_of(*c).is_some_and(|k| k == "FaceControls"))
                    });
                // A SpecialMesh's mesh file too, with any Face and Textures as
                // well (scene.rs file_mesh_child). The mesh itself is drawn
                // again, so the decal keeps its vertices, normals and culling;
                // until it loads there is nothing to put the decal on. UVs that
                // are all one point count too: Studio fills such a mesh with
                // that point of the image, whatever the Face.
                let on_mesh = dec.mesh_uvs && sp.mesh_asset.is_some();
                if on_mesh && d.custom_mesh.is_none() {
                    continue;
                }
                if face_head || on_mesh {
                    // (SmoothPlastic's highlight, as on a plain face below: an estimate)
                    let smooth = on_mesh && d.material == 2.0;
                    extra.push(PartDraw {
                        texture: Some(t.index),
                        tex_mode: TexMode::Decal, color: dec.color,
                        alpha: ((1.0 - dec.transparency) * ltm_keep).clamp(0.0, 1.0),
                        material: if smooth { 2.0 } else { 0.0 },
                        material_id: if smooth { d.material_id } else { 256 },
                        mat_layer: -1,
                        surfaces: 0, cast_shadow: false, surface_tint: None, tex_pixelated: false,
                        // (fit_to_part: MeshType Head, whose Textures take their tiling)
                        uvt: mesh_uv_uvt(dec.tiling, sp.mesh_asset.as_ref().filter(|a| a.fit_to_part).map(|_| sp.decal_size / ext)),
                        emissive: [0.0; 3], reflectance: 0.0,
                        ..d
                    });
                    continue;
                }
                // A skinned MeshPart: the projected copy is skinned with it.
                let skinned = (!is_shape)
                    .then(|| skin_base.as_ref())
                    .flatten()
                    .and_then(|(id, b)| rustudio_render::skin::decal_base(b, id, dec.face).map(|db| (b.clone(), db)));
                if let Some((mesh_base, db)) = skinned {
                    let corners = db.positions.len();
                    let tag = rustudio_render::skin::DECAL_TAG + dec.face;
                    let pose = skin_pose.get_or_insert_with(|| rustudio_render::skin::pose_with_offset(&self.doc, sp.r, &mesh_base, skin_draw_offset));
                    let index = match pose {
                        Some((palette, scale, origin)) => {
                            let have = rustudio_render::skin::slot_of_tag(sp.r, tag, corners);
                            let idx = if rustudio_render::skin::cpu_skinning() {
                                let (p, n) = rustudio_render::skin::deform(&db, palette, *scale, *origin);
                                renderer.set_mesh(&device, &queue, have, &p, &n, &db.uvs, &[])
                            } else {
                                let dkey = format!("{}|decal{}", skin_base.as_ref().map(|s| s.0.as_str()).unwrap_or(""), dec.face);
                                let req = rustudio_render::skin_gpu::Request { key: &dkey, base: &db, palette, scale: *scale, origin: *origin };
                                renderer.skin_mesh(&device, &queue, have, &req)
                            };
                            rustudio_render::skin::set_slot_tag(sp.r, tag, idx, corners);
                            let dkey = format!("{}|decal{}", skin_base.as_ref().map(|s| s.0.as_str()).unwrap_or(""), dec.face);
                            recipe.job((sp.r, tag), &db, &dkey, false, idx);
                            idx
                        }
                        None => *clothing_meshes
                            .entry(format!("decal-skinned|{}|{}", skin_base.as_ref().map(|s| s.0.as_str()).unwrap_or(""), dec.face))
                            .or_insert_with(|| renderer.add_mesh(&device, &db.positions, &db.normals.iter().map(|n| *n / db.extent).collect::<Vec<_>>(), &db.uvs)),
                    };
                    let s = sp.decal_size;
                    let (w, h) = match axis {
                        0 => (s.z, s.y),
                        1 => (s.x, s.z),
                        _ => (s.x, s.y),
                    };
                    let uvt = mesh_texture_uvt(dec.tiling, w, h);
                    extra.push(PartDraw {
                        custom_mesh: Some(index), texture: Some(t.index),
                        tex_mode: TexMode::Decal, color: dec.color,
                        alpha: ((1.0 - dec.transparency) * if dec.base_surface { d.alpha } else { ltm_keep }).clamp(0.0, 1.0),
                        material: 0.0, material_id: 256, mat_layer: -1,
                        surfaces: 0, cast_shadow: false, surface_tint: None, tex_pixelated: false, uvt,
                        emissive: [0.0; 3], reflectance: 0.0,
                        ..d
                    });
                    continue;
                }
                if let Some((source, tris)) = tris {
                    let is_ball = is_shape && sp.draw.mesh == rustudio_render::render::MeshKind::Ball;
                    let is_cyl = is_shape && sp.draw.mesh == rustudio_render::render::MeshKind::Cylinder;
                    // `CylinderMesh` and fallback `Head` SpecialMeshes rotate the X-axis
                    // cylinder +90° around Z (`scene::vertical`) onto the part's Y axis.
                    let is_vertical_cyl = is_cyl && sp.draw_rot.x_axis.y.abs() > 0.5;
                    let key = if is_vertical_cyl {
                        format!("decal-projection3|{}|{}|v", source, dec.face)
                    } else {
                        format!("decal-projection3|{}|{}", source, dec.face)
                    };
                    let index = *clothing_meshes.entry(key).or_insert_with(|| {
                        let mut positions = Vec::new();
                        let mut normals = Vec::new();
                        let mut uvs = Vec::new();
                        if is_ball {
                            // Cube-projected spherical patch covering the face's full [0, 1]^2 UV domain.
                            const N: usize = 12;
                            let cube_pt = |u: f32, v: f32| match dec.face {
                                0 => Vec3::new(0.5, 0.5 - v, 0.5 - u),
                                1 => Vec3::new(0.5 - u, 0.5, 0.5 - v),
                                2 => Vec3::new(u - 0.5, 0.5 - v, 0.5),
                                3 => Vec3::new(-0.5, 0.5 - v, u - 0.5),
                                4 => Vec3::new(u - 0.5, -0.5, 0.5 - v),
                                _ => Vec3::new(0.5 - u, 0.5 - v, -0.5),
                            };
                            let sample = |iu: usize, iv: usize| {
                                let u = iu as f32 / N as f32;
                                let v = iv as f32 / N as f32;
                                let n = cube_pt(u, v).normalize();
                                (n * 0.502, n, glam::Vec2::new(u, v))
                            };
                            for iv in 0..N {
                                for iu in 0..N {
                                    let p00 = sample(iu, iv);
                                    let p10 = sample(iu + 1, iv);
                                    let p01 = sample(iu, iv + 1);
                                    let p11 = sample(iu + 1, iv + 1);
                                    for (p, n, uv) in [p00, p01, p11, p00, p11, p10] {
                                        positions.push(p);
                                        normals.push(n);
                                        uvs.push(uv);
                                    }
                                }
                            }
                        } else if is_vertical_cyl {
                            // Part-space vertical cylinder mapped back into mesh space (Rz(-90°): (x,y,z) -> (y,-x,z)).
                            let to_mesh = |v: Vec3| Vec3::new(v.y, -v.x, v.z);
                            if dec.face == 1 || dec.face == 4 {
                                const SEGS: usize = 32;
                                let sy = if dec.face == 1 { 1.0_f32 } else { -1.0_f32 };
                                let n = to_mesh(Vec3::new(0.0, sy, 0.0));
                                let center_p = Vec3::new(0.0, sy * 0.501, 0.0);
                                let c_uv = rustudio_render::scene::decal_face_uv(dec.face, center_p);
                                for i in 0..SEGS {
                                    let a0 = (i as f32 / SEGS as f32) * std::f32::consts::TAU;
                                    let a1 = ((i + 1) as f32 / SEGS as f32) * std::f32::consts::TAU;
                                    let p0 = Vec3::new(0.5 * a0.cos(), sy * 0.501, 0.5 * a0.sin());
                                    let p1 = Vec3::new(0.5 * a1.cos(), sy * 0.501, 0.5 * a1.sin());
                                    let tri = if sy > 0.0 { [center_p, p1, p0] } else { [center_p, p0, p1] };
                                    for p in tri {
                                        positions.push(to_mesh(p));
                                        normals.push(n);
                                        uvs.push(if p == center_p { c_uv } else { rustudio_render::scene::decal_face_uv(dec.face, p) });
                                    }
                                }
                            } else {
                                const N: usize = 12;
                                let cube_pt = |u: f32, v: f32| match dec.face {
                                    0 => Vec3::new(0.5, 0.5 - v, 0.5 - u),
                                    2 => Vec3::new(u - 0.5, 0.5 - v, 0.5),
                                    3 => Vec3::new(-0.5, 0.5 - v, u - 0.5),
                                    _ => Vec3::new(0.5 - u, 0.5 - v, -0.5),
                                };
                                let sample = |iu: usize, iv: usize| {
                                    let u = iu as f32 / N as f32;
                                    let v = iv as f32 / N as f32;
                                    let c = cube_pt(u, v);
                                    let radial = glam::Vec2::new(c.x, c.z).normalize();
                                    let p = to_mesh(Vec3::new(radial.x * 0.502, c.y, radial.y * 0.502));
                                    let n = to_mesh(Vec3::new(radial.x, 0.0, radial.y));
                                    (p, n, glam::Vec2::new(u, v))
                                };
                                for iv in 0..N {
                                    for iu in 0..N {
                                        let p00 = sample(iu, iv);
                                        let p10 = sample(iu + 1, iv);
                                        let p01 = sample(iu, iv + 1);
                                        let p11 = sample(iu + 1, iv + 1);
                                        for (p, n, uv) in [p00, p01, p11, p00, p11, p10] {
                                            positions.push(p);
                                            normals.push(n);
                                            uvs.push(uv);
                                        }
                                    }
                                }
                            }
                        } else if is_cyl {
                            if dec.face == 0 || dec.face == 3 {
                                // Circular end cap at x = ±0.501.
                                const SEGS: usize = 32;
                                let sx = if dec.face == 0 { 1.0_f32 } else { -1.0_f32 };
                                let n = Vec3::new(sx, 0.0, 0.0);
                                let center = Vec3::new(sx * 0.501, 0.0, 0.0);
                                let c_uv = rustudio_render::scene::decal_face_uv(dec.face, center);
                                for i in 0..SEGS {
                                    let a0 = (i as f32 / SEGS as f32) * std::f32::consts::TAU;
                                    let a1 = ((i + 1) as f32 / SEGS as f32) * std::f32::consts::TAU;
                                    let p0 = Vec3::new(sx * 0.501, 0.5 * a0.cos(), 0.5 * a0.sin());
                                    let p1 = Vec3::new(sx * 0.501, 0.5 * a1.cos(), 0.5 * a1.sin());
                                    // Outward CCW winding: +X cap uses (center, p0, p1), -X cap reverses.
                                    let tri = if sx > 0.0 { [center, p0, p1] } else { [center, p1, p0] };
                                    for p in tri {
                                        positions.push(p);
                                        normals.push(n);
                                        uvs.push(if p == center { c_uv } else { rustudio_render::scene::decal_face_uv(dec.face, p) });
                                    }
                                }
                            } else {
                                // 90-degree curved cylindrical barrel quadrant covering full [0, 1]^2 UVs.
                                const N: usize = 12;
                                let cube_pt = |u: f32, v: f32| match dec.face {
                                    1 => Vec3::new(0.5 - u, 0.5, 0.5 - v),
                                    2 => Vec3::new(u - 0.5, 0.5 - v, 0.5),
                                    4 => Vec3::new(u - 0.5, -0.5, 0.5 - v),
                                    _ => Vec3::new(0.5 - u, 0.5 - v, -0.5),
                                };
                                let sample = |iu: usize, iv: usize| {
                                    let u = iu as f32 / N as f32;
                                    let v = iv as f32 / N as f32;
                                    let c = cube_pt(u, v);
                                    let radial = glam::Vec2::new(c.y, c.z).normalize();
                                    let p = Vec3::new(c.x, radial.x * 0.502, radial.y * 0.502);
                                    let n = Vec3::new(0.0, radial.x, radial.y);
                                    (p, n, glam::Vec2::new(u, v))
                                };
                                for iv in 0..N {
                                    for iu in 0..N {
                                        let p00 = sample(iu, iv);
                                        let p10 = sample(iu + 1, iv);
                                        let p01 = sample(iu, iv + 1);
                                        let p11 = sample(iu + 1, iv + 1);
                                        for (p, n, uv) in [p00, p01, p11, p00, p11, p10] {
                                            positions.push(p);
                                            normals.push(n);
                                            uvs.push(uv);
                                        }
                                    }
                                }
                            }
                        } else {
                            for tri in tris.iter() {
                                let normal = (tri[1] - tri[0]).cross(tri[2] - tri[0]).normalize_or_zero();
                                if is_shape {
                                    if normal[axis] * sign <= 0.01 { continue; }
                                } else {
                                    // A mesh: the face its normal (mesh space)
                                    // points most along (decal_face_of).
                                    let geo = (tri[1] - tri[0]).cross(tri[2] - tri[0])
                                        * Vec3::new(ext.y * ext.z, ext.x * ext.z, ext.x * ext.y);
                                    if rustudio_render::scene::decal_face_of(geo) != Some(dec.face) { continue; }
                                }
                                for v in tri {
                                    positions.push(*v + normal * 0.0005);
                                    normals.push(normal);
                                    // A wedge's slope takes its Front or Top image in
                                    // its own frame, the same for both (measured against
                                    // Studio with a Texture on each face of a WedgePart).
                                    let slope = is_shape && normal.y > 0.01 && normal.z < -0.01;
                                    let uv = if slope {
                                        glam::Vec2::new(0.5 - v.x, 0.5 - v.z)
                                    } else {
                                        rustudio_render::scene::decal_face_uv(dec.face, *v)
                                    };
                                    uvs.push(uv);
                                }
                            }
                        }
                        renderer.add_mesh(&device, &positions, &normals, &uvs)
                    });
                    let s = if is_vertical_cyl {
                        Vec3::new(sp.decal_size.y, sp.decal_size.x, sp.decal_size.z)
                    } else {
                        sp.decal_size
                    };
                    let (w, h) = match axis {
                        0 => (s.z, s.y),
                        1 => (s.x, s.z),
                        _ => (s.x, s.y),
                    };
                    let uvt = if is_shape {
                        match dec.tiling {
                            // Offsets wrapped into one tile: a negative uvt.w means
                            // mesh-projected UVs to the shader (part_out).
                            Some([su, sv, ou, ov]) => [w / su.max(0.01), h / sv.max(0.01), (ou / su.max(0.01)).rem_euclid(1.0), (ov / sv.max(0.01)).rem_euclid(1.0)],
                            None => PartDraw::NO_UVT,
                        }
                    } else {
                        mesh_texture_uvt(dec.tiling, w, h)
                    };
                    extra.push(PartDraw {
                        custom_mesh: Some(index), texture: Some(t.index),
                        tex_mode: TexMode::Decal, color: dec.color,
                        alpha: ((1.0 - dec.transparency) * if dec.base_surface { d.alpha } else { ltm_keep }).clamp(0.0, 1.0),
                        material: 0.0, material_id: 256, mat_layer: -1,
                        surfaces: 0, cast_shadow: false, surface_tint: None, tex_pixelated: false, uvt,
                        emissive: [0.0; 3], reflectance: 0.0,
                        ..d
                    });
                    continue;
                }
                // Studio builds a Decal / Texture on the face itself
                // (GeometryGenerator::addBlock takes the Decal and places
                // its quad at ±0.5 of the size: no offset) and wins the
                // face's depth test with its decal depth bias (render.rs
                // decal_bias). The plane here is the face of the part's own
                // unit box, drawn with the part's transform and size, so its
                // corners are the face's very vertices at any distance from
                // the origin, and the bias alone keeps it in front.
                let s = sp.decal_size;
                let mut n = Vec3::ZERO;
                n[axis] = sign;
                let (w, h) = match axis {
                    0 => (s.z, s.y),
                    1 => (s.x, s.z),
                    _ => (s.x, s.y),
                };
                let uvt = match dec.tiling {
                    Some([su, sv, ou, ov]) => [
                        w / su.max(0.01),
                        h / sv.max(0.01),
                        // Wrapped into one tile (the image repeats): a negative
                        // uvt.w tells the shader to project mesh UVs instead
                        // (part_out), which squeezed the bow rail's planks.
                        (ou / su.max(0.01)).rem_euclid(1.0),
                        (ov / sv.max(0.01)).rem_euclid(1.0),
                    ],
                    None => PartDraw::NO_UVT,
                };
                // A decal has one surface. A thin closed Block draws the
                // same image on both sides, visibly doubling it at oblique
                // angles because the decal pass does not write depth.
                let key = format!("decal-face|{}", dec.face);
                let index = *clothing_meshes.entry(key).or_insert_with(|| {
                    let points = decal_face_corners(dec.face, n);
                    let ids = DECAL_QUAD;
                    let uv = [glam::Vec2::ZERO, glam::Vec2::X, glam::Vec2::ONE, glam::Vec2::Y];
                    renderer.add_mesh(&device, &ids.map(|i| points[i]), &[n; 6], &ids.map(|i| uv[i]))
                });
                let xf = sp.xf;
                extra.push(PartDraw {
                    xf: Xform {
                        pos: xf.pos + xf.rot * sp.decal_offset,
                        rot: xf.rot,
                    },
                    size: s,
                    color: dec.color,
                    alpha: ((1.0 - dec.transparency) * if dec.base_surface { sp.draw.alpha } else { ltm_keep }).clamp(0.0, 1.0),
                    mesh: rustudio_render::render::MeshKind::Block,
                    // Lit as the face under it: SmoothPlastic's smoother
                    // highlight and sky reflection reach the decal too (the
                    // matched-colour disc read 131 against the face's 161
                    // without them, 161 with). Studio builds the decal
                    // material from the part's own flags (InstancedCluster2::
                    // computeFlags takes the part's render material); that
                    // it shades SmoothPlastic's highlight is an estimate.
                    material: if sp.draw.material == 2.0 { 2.0 } else { 0.0 },
                    placeholder: false,
                    reflectance: 0.0,
                    custom_mesh: Some(index),
                    texture: Some(t.index),
                    tex_mode: TexMode::Decal,
                    uvt,
                    emissive: [0.0; 3],
                    tex_albedo: 1.0,
                    surfaces: 0,
                    material_id: if sp.draw.material == 2.0 { sp.draw.material_id } else { 256 },
                    mat_layer: -1,
                    surface_tint: None,
                    tex_pixelated: false,
                    cast_shadow: false,
                });
            }
            drop(sd_decals);
            // Layered clothing fitted onto this body part (wrap.rs).
            let is_target = self.doc.dom.get_by_ref(r).is_some_and(|i| {
                i.children()
                    .iter()
                    .any(|c| self.doc.class_of(*c).is_some_and(|k| k == "WrapTarget"))
            });
            if is_target {
                let _sw = rustudio_core::bench::scope("sd_wrap");
                let model = self
                    .doc
                    .dom
                    .get_by_ref(r)
                    .map(|i| i.parent())
                    .unwrap_or_else(Ref::none);
                match rustudio_render::wrap::fitted(&self.doc, model) {
                    rustudio_render::wrap::Lookup::Ready(fit) => {
                        // Each garment skinned to the body parts (wrap.rs), drawn with its main part.
                        let mut drew_garment = false;
                        for (gi, gm) in fit.garments.iter().enumerate().filter(|(_, g)| g.owner == r) {
                            drew_garment = true;
                            let Some(palette) = rustudio_render::wrap::garment_palette(&self.doc, gm) else { continue };
                            let corners = gm.base.positions.len();
                            let slot_key = gm.handle;
                            let have = rustudio_render::skin::slot_of(slot_key, corners);
                            let mesh = if rustudio_render::skin::cpu_skinning() {
                                let (p, n) = rustudio_render::skin::deform(&gm.base, &palette, Vec3::ONE, Vec3::ZERO);
                                renderer.set_mesh(&device, &queue, have, &p, &n, &gm.base.uvs, &[])
                            } else {
                                let req = rustudio_render::skin_gpu::Request { key: &gm.key, base: &gm.base, palette: &palette, scale: Vec3::ONE, origin: Vec3::ZERO };
                                renderer.skin_mesh(&device, &queue, have, &req)
                            };
                            rustudio_render::skin::set_slot(slot_key, mesh, corners);
                            recipe.jobs.push(SkinJob {
                                slot: (slot_key, 0),
                                base: gm.base.clone(),
                                key: gm.key.clone(),
                                colors: false,
                                garment: Some((fit.clone(), gi)),
                                mesh,
                            });
                            let (centre, extent) = (gm.base.center, gm.base.extent);
                            let Some(hsp) = scene.get(gm.handle) else {
                                continue;
                            };
                            let mut g = hsp.draw;
                            g.xf = Xform {
                                pos: sp.xf.pos + sp.xf.rot * centre,
                                rot: sp.xf.rot,
                            };
                            g.size = extent;
                            let g_double = matches!(
                                self.doc.prop(gm.handle, "DoubleSided"),
                                Some(rbx_dom_weak::types::Variant::Bool(true))
                            );
                            g.custom_mesh = Some(renderer.mesh_cull_slot(
                                mesh,
                                !g_double,
                                rustudio_render::render::MeshFidelity::Precise,
                            ));
                            g.placeholder = false;
                            g.surfaces = 0;
                            g.mat_layer = -1;
                            let g_sa_maps = rustudio_render::scene::surface_maps(&self.doc, gm.handle);
                            if let Some(tid) = &hsp.texture_id {
                                let surface = g_sa_maps.map(|ids| {
                                    let mut ids = ids.to_vec();
                                    ids.push(hsp.emissive.as_ref().map(|(id, _)| id.clone()));
                                    let key = format!("surface|{tid}|{ids:?}");
                                    (ids, key)
                                });
                                let emissive_key = match (&surface, &hsp.emissive) {
                                    (None, Some((mask_id, _))) => Some(format!("emissive|{tid}|{mask_id}")),
                                    _ => None,
                                };
                                if let Some((ids, key)) = surface {
                                    let (idx, pend) = resolve_surface_appearance(
                                        Some(tid.as_str()),
                                        &ids,
                                        &key,
                                        hsp.tex_kind,
                                        textures,
                                        dir,
                                        assets,
                                        renderer,
                                        &device,
                                        &queue,
                                        &mut tex_wait,
                                    );
                                    waiting |= pend;
                                    if let Some(index) = idx {
                                        g.texture = Some(index);
                                        g.tex_mode = hsp.tex_kind;
                                        if let Some((_, strength)) = &hsp.emissive { g.emissive = *strength; }
                                    }
                                } else if let (Some(key), Some((mask_id, strength))) = (emissive_key, &hsp.emissive) {
                                    if let Some(index) = textures.composite_index(&key) {
                                        g.texture = Some(index);
                                        g.tex_mode = hsp.tex_kind;
                                        g.emissive = *strength;
                                    } else {
                                        textures.want_pixels(tid);
                                        textures.want_pixels(mask_id);
                                        let base = textures.fetch_pixels(tid, dir, assets);
                                        let mask = textures.fetch_pixels(mask_id, dir, assets);
                                        if base.is_none() && !textures.failed(tid) { tex_wait.push(tid.clone()); }
                                        if mask.is_none() && !textures.failed(mask_id) { tex_wait.push(mask_id.clone()); }
                                        if let (Some(base), Some(mask)) = (base, mask) {
                                            let composed = textures.composite(
                                                &key,
                                                &[tid.as_str(), mask_id.as_str()],
                                                move || {
                                                    let mut c = Composite::new(std::sync::Arc::unwrap_or_clone(base));
                                                    c.mask = Some(mask);
                                                    Some(c)
                                                },
                                                &mut |c, slot| {
                                                    rustudio_render::render::reuse_texture_slot(slot);
                                                    rustudio_render::render::tint_mask_texture(hsp.tex_kind == rustudio_render::render::TexMode::TintMask);
                                                    renderer.add_texture_emissive(
                                                        &device,
                                                        &queue,
                                                        c.image.width,
                                                        c.image.height,
                                                        &c.image.pixels,
                                                        c.mask.as_ref().map(|m| (m.width, m.height, m.pixels.as_slice())),
                                                    )
                                                },
                                            );
                                            waiting |= composed.pending();
                                            if !composed.pending() { textures.release_pixels([tid.as_str(), mask_id.as_str()]); }
                                            if let Some(index) = composed.index() {
                                                g.texture = Some(index);
                                                g.tex_mode = hsp.tex_kind;
                                                g.emissive = *strength;
                                            }
                                        }
                                    }
                                } else {
                                    match textures.image(tid, dir, assets, &mut |img, slot| {
                                        rustudio_render::render::reuse_texture_slot(slot);
                                        rustudio_render::render::tint_mask_texture(hsp.tex_kind == rustudio_render::render::TexMode::TintMask);
                                        renderer.add_texture(
                                            &device,
                                            &queue,
                                            img.width,
                                            img.height,
                                            &img.pixels,
                                        )
                                    }) {
                                        Some(t) => {
                                            g.texture = Some(t.index);
                                            g.tex_mode = hsp.tex_kind;
                                        }
                                        None => waiting |= !textures.failed(tid),
                                    }
                                }
                            } else if g_sa_maps.is_some() || hsp.emissive.is_some() {
                                let mut ids: Vec<Option<String>> = g_sa_maps.map(|m| m.to_vec()).unwrap_or_else(|| vec![None, None, None]);
                                ids.push(hsp.emissive.as_ref().map(|(id, _)| id.clone()));
                                let key = format!("surface-only|{ids:?}");
                                let (idx, pend) = resolve_surface_appearance(
                                    None,
                                    &ids,
                                    &key,
                                    TexMode::Over,
                                    textures,
                                    dir,
                                    assets,
                                    renderer,
                                    &device,
                                    &queue,
                                    &mut tex_wait,
                                );
                                waiting |= pend;
                                if let Some(index) = idx {
                                    g.texture = Some(index);
                                    g.tex_mode = TexMode::Over;
                                    g.surface_tint = Some([1.0, 1.0, 1.0]);
                                    if let Some((_, strength)) = &hsp.emissive { g.emissive = *strength; }
                                }
                            }
                            extra.push(g);
                        }
                        if drew_garment && sp.motion_deps.is_empty() {
                            refresh_skin_deps.push(r);
                        }
                    }
                    rustudio_render::wrap::Lookup::Pending => waiting = true,
                    rustudio_render::wrap::Lookup::Failed(e) => {
                        if self.wrap_warned.insert(e.clone()) {
                            textures
                                .messages
                                .push(format!("Layered clothing couldn't be fitted: {e}"));
                        }
                    }
                    rustudio_render::wrap::Lookup::None => {}
                }
            }
            if let (Some(Some(m)), Some((_, studs))) = (&variant_maps, sp.variant_pack) {
                d.mat_layer = renderer.material_layer(&device, &queue, m);
                // The variant's ColorMap × Color (the table albedo is not applied).
                let fb = rustudio_render::matpack::fallback_albedo(d.material_id, use2022);
                for c in 0..3 {
                    if fb[c] > 0.0 {
                        d.color[c] /= fb[c];
                        color_mul[c] /= fb[c];
                    }
                }
                d.tex_albedo = 1.0;
                // Studio: a variant's uv scale is 1 / StudsPerTile on
                // every shape; render.rs leaves its uvOffset at zero.
                let k = 1.0 / studs.max(0.01);
                let union_projection = self.doc.class_of(sp.r).is_some_and(|c|
                    matches!(c.as_str(), "UnionOperation" | "IntersectOperation" | "NegateOperation" | "PartOperation"));
                let meshpart_projection = d.custom_mesh.is_some() && self.doc.class_of(sp.r).is_some_and(|c| c == "MeshPart");
                let union_authored = union_projection && mesh_uvs && match self.doc.prop(sp.r, "InitialSize") {
                    Some(rbx_dom_weak::types::Variant::Vector3(v)) =>
                        d.size == glam::Vec3::new(v.x, v.y, v.z),
                    _ => false,
                };
                d.uvt = [k, k, 0.0, if union_authored { -3.0 } else if meshpart_projection { -2.0 } else if union_projection { -1.0 } else { 0.0 }];
                // Plain Tiled shader, textureTiling 1, no detail pack or detiling.
                renderer.set_material_params(&queue, d.mat_layer, [[-1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0, 0.0]]);
            }
            // Material texture packs (matpack.rs) on untextured parts.
            let sd_matpack = rustudio_core::bench::scope("sd_matpack");
            if d.texture.is_none() && !d.placeholder && !sp.variant && uses_part_pack(d.material, d.material_id) {
                if let Some(e) = rustudio_render::matpack::entry(d.material_id, use2022) {
                    if e.pack == 0 && e.detail != 0 {
                        // Detail-only materials (e.g. Plastic's micro-grain normal map):
                        // load the detail normal pack directly as a shader_type=0 layer,
                        // falling back to local plastic/normaldetail.dds when offline.
                        let (lookup, c_use2022) = match rustudio_render::matpack::pack_maps(e.detail, e.color) {
                            rustudio_render::matpack::Lookup::Unavailable(_)
                                if e.detail != rustudio_render::matpack::PLASTIC_LOCAL_DETAIL_PACK =>
                            {
                                (
                                    rustudio_render::matpack::pack_maps(
                                        rustudio_render::matpack::PLASTIC_LOCAL_DETAIL_PACK,
                                        e.color,
                                    ),
                                    false,
                                )
                            }
                            other => (other, use2022),
                        };
                        match lookup {
                            rustudio_render::matpack::Lookup::Ready(m)
                                if renderer.material_layer(&device, &queue, &m) < 0 =>
                            {
                                waiting = true;
                            }
                            rustudio_render::matpack::Lookup::Ready(m) => {
                                d.mat_layer = renderer.material_layer(&device, &queue, &m);
                                let c = rustudio_render::matpack::consts(d.material_id, c_use2022);
                                let union_projection = self.doc.class_of(sp.r).is_some_and(|c| {
                                    matches!(
                                        c.as_str(),
                                        "UnionOperation" | "IntersectOperation" | "NegateOperation" | "PartOperation"
                                    )
                                });
                                let meshpart_projection =
                                    d.custom_mesh.is_some() && self.doc.class_of(sp.r).is_some_and(|c| c == "MeshPart");
                                let union_authored = union_projection
                                    && mesh_uvs
                                    && match self.doc.prop(sp.r, "InitialSize") {
                                        Some(rbx_dom_weak::types::Variant::Vector3(v)) => {
                                            d.size == glam::Vec3::new(v.x, v.y, v.z)
                                        }
                                        _ => false,
                                    };
                                let stud_projection = union_projection || meshpart_projection;
                                let k = if d.custom_mesh.is_some() && !stud_projection {
                                    m.tiling
                                } else {
                                    m.tiling / c[5]
                                };
                                d.uvt = [
                                    k,
                                    k,
                                    0.0,
                                    if union_authored {
                                        -3.0
                                    } else if meshpart_projection {
                                        -2.0
                                    } else if union_projection {
                                        -1.0
                                    } else {
                                        0.0
                                    },
                                ];
                                renderer.set_material_params(
                                    &queue,
                                    d.mat_layer,
                                    [[-1.0, c[1], c[2], c[0]], [c[3], c[4], 0.0, 0.0]],
                                );
                            }
                            rustudio_render::matpack::Lookup::Pending => waiting = true,
                            rustudio_render::matpack::Lookup::Unavailable(_) => {}
                        }
                    } else {
                    match rustudio_render::matpack::maps(e) {
                        // (a pack whose maps were released comes back like a loading one)
                        rustudio_render::matpack::Lookup::Ready(m) if renderer.material_layer(&device, &queue, &m) < 0 => waiting = true,
                        rustudio_render::matpack::Lookup::Ready(m) => {
                            d.mat_layer = renderer.material_layer(&device, &queue, &m);
                            // The maps carry the material's colour now.
                            let fb = rustudio_render::matpack::fallback_albedo(d.material_id, use2022);
                            for c in 0..3 {
                                if fb[c] > 0.0 {
                                    d.color[c] /= fb[c];
                                    color_mul[c] /= fb[c];
                                }
                            }
                            d.tex_albedo = 1.0;
                            // Box faces: one repeat per the material's studs
                            // per tile (Studio's uvScale). Untextured MeshParts use studs too.
                            let c = rustudio_render::matpack::consts(d.material_id, use2022);
                            let union_projection = self.doc.class_of(sp.r).is_some_and(|c|
                                matches!(c.as_str(), "UnionOperation" | "IntersectOperation" | "NegateOperation" | "PartOperation"));
                            let meshpart_projection = d.custom_mesh.is_some() && self.doc.class_of(sp.r).is_some_and(|c| c == "MeshPart");
                            // Studio only regenerates CSG UVs when Size
                            // differs from InitialSize; unchanged unions retain authored UVs.
                            // A union with no UVs (every SolidMesh: its UV array is
                            // empty) has none to keep and takes the plane projection
                            // at any Size, as Studio draws it: a test place's Graveyard Slate
                            // rock and Ground cliff unions show their material maps in
                            // Studio 0.747 (agent Vinegar, 2026-11-15) and drew one
                            // flat texel here.
                            let union_authored = union_projection && mesh_uvs && match self.doc.prop(sp.r, "InitialSize") {
                                Some(rbx_dom_weak::types::Variant::Vector3(v)) =>
                                    d.size == glam::Vec3::new(v.x, v.y, v.z),
                                _ => false,
                            };
                            let stud_projection = union_projection || meshpart_projection;
                            let k = if d.custom_mesh.is_some() && !stud_projection {
                                m.tiling
                            } else {
                                m.tiling / c[5]
                            };
                            // Negative w selects shared mesh stud-space projection in the vertex shader.
                            d.uvt = [k, k, 0.0, if union_authored { -3.0 } else if meshpart_projection { -2.0 } else if union_projection { -1.0 } else { 0.0 }];
                            if meshpart_projection && env_mesh_density_trace() {
                                static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
                                if SEEN.get_or_init(Default::default).lock().unwrap().insert(format!("{:?}", sp.r)) {
                                    eprintln!("MESHPART_DENSITY {:?} drawn_extent={:?} MeshSize={:?} InitialSize={:?} uv=stud-projection repeats_per_stud={} map_width={} texels_per_stud={}", sp.r, d.size, self.doc.prop(sp.r,"MeshSize"), self.doc.prop(sp.r,"InitialSize"), k, rustudio_render::matpack::LAYER_SIZE, k * rustudio_render::matpack::LAYER_SIZE as f32);
                                }
                            }
                            if union_projection && env_union_density_trace() {
                                static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
                                let key = format!("{:?}:{:?}", sp.r, d.size);
                                if SEEN.get_or_init(Default::default).lock().unwrap().insert(key) {
                                    eprintln!("UNION_UV {:?} Size={:?} actual_uvt={:?} pack_tiling={} studs_per_tile={}", sp.r, d.size, d.uvt, m.tiling, c[5]);
                                }
                            }
                            // The detail normal pack, drawn once it's loaded.
                            let mut detail = -1.0;
                            if e.detail != 0 && c[1] * c[2] != 0.0 {
                                match rustudio_render::matpack::pack_maps(e.detail, 0xffff_ffff) {
                                    rustudio_render::matpack::Lookup::Ready(dm) => {
                                        detail = renderer.material_layer(&device, &queue, &dm) as f32;
                                        waiting |= detail < 0.0;
                                    }
                                    rustudio_render::matpack::Lookup::Pending => waiting = true,
                                    rustudio_render::matpack::Lookup::Unavailable(_) => {}
                                }
                            }
                            renderer.set_material_params(
                                &queue,
                                d.mat_layer,
                                [[detail, c[1], c[2], c[0]], [c[3], c[4], 0.0, 0.0]],
                            );
                        }
                        rustudio_render::matpack::Lookup::Pending => waiting = true,
                        rustudio_render::matpack::Lookup::Unavailable(_) => {}
                    }
                    }
                }
            }
            drop(sd_matpack);
            let flags = [
                (sp.mesh_asset.is_some() && d.custom_mesh.is_some()) as u32,
                matches!(
                    d.tex_mode,
                    TexMode::Over | TexMode::Opaque | TexMode::OpaqueTinted | TexMode::Cutout | TexMode::TintMask
                ) as u32,
                extra.len() as u32,
                (sp.clothing.is_some() && d.texture.is_some()) as u32,
            ];
            waiting |= hsr_wait;
            // (kept empty too: a part whose drawing follows a mover but has
            // no skinned copy of its own, such as a body part a garment is
            // fitted over and drawn by another, has nothing to pose again;
            // without a record it was resolved again in full every frame its
            // body moved: ~8 such parts a frame with a few dozen layered
            // avatars about, 0.2–0.35 ms)
            draw_cache.skin.insert(r, recipe);
            draw_cache.set(r, sp.xf, flags, waiting || !tex_wait.is_empty() || mesh_wait.is_some());
            let ids_only = !waiting && (!tex_wait.is_empty() || mesh_wait.is_some());
            if ids_only {
                draw_cache.wait_ids.insert(r, WaitIds { textures: tex_wait, mesh: mesh_wait });
            } else {
                draw_cache.wait_ids.remove(&r);
            }
            if extra.is_empty() && !waiting && !ids_only && sp.clothing.is_none() {
                draw_cache.style.insert(r, (color_mul, alpha_forced));
            } else {
                draw_cache.style.remove(&r);
            }
            let _si = rustudio_core::bench::scope("sd_set_item");
            let mut all = Vec::with_capacity(1 + extra.len());
            all.push(d);
            all.extend(extra);
            renderer.set_item(r, all);
        }
        if renderer.take_material_deferred() {
            draw_cache.material_deferred = true;
        }
        for r in refresh_skin_deps {
            scene.refresh_skin_deps(&self.doc, r);
        }
        for (r, off, sz) in updated_draw_bounds {
            scene.update_draw_bounds(r, off, sz);
        }
        redo("count: sd_deferred", draw_cache.deferred_set.len());
        self.draw_stats = self.draw_cache.totals();
        let msgs: Vec<String> = std::mem::take(&mut self.meshes.messages)
            .into_iter()
            .chain(std::mem::take(&mut self.textures.messages))
            .collect();
        for msg in msgs {
            self.warn(msg);
        }
    }

    /// Updates Workspace.Terrain's voxels (SmoothGrid) and queues solid & water
    /// chunks for camera-nearest, memory-bounded streaming in `sync_terrain_stream`.
    fn sync_terrain(&mut self) {
        let terrain = self
            .doc
            .workspace()
            .and_then(|ws| self.doc.find_child(ws, "Terrain"));
        let grid_sig = rustudio_core::terrain::Voxels::smooth_grid_bytes(&self.doc.dom)
            .and_then(Result::ok)
            .map(|bytes| {
                let mut h: u64 = 0xcbf29ce484222325;
                for &byte in bytes {
                    h ^= byte as u64;
                    h = h.wrapping_mul(0x100000001b3);
                }
                (bytes.len(), h)
            });
        // A Terrain Editor stroke hands its voxels and touched chunks over
        // (no decode, no full compare).
        let brushed = self.terrain_brushed.take();
        // Fast path across Edit ↔ Play document switches (and full scene rebuilds)
        // when Terrain.SmoothGrid is byte-for-byte identical to what is already
        // decoded & streamed on GPU: skip decoding voxels and skip re-meshing!
        let reused_same_grid = brushed.is_none()
            && terrain.is_some()
            && self.terrain_drawn.is_some()
            && grid_sig.is_some()
            && self.terrain_grid_sig == grid_sig;
        if reused_same_grid {
            let prev = self.terrain_drawn.take().unwrap();
            let (Some(renderer), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref()) else {
                self.terrain_drawn = Some(prev);
                return;
            };
            let terrain_ref = terrain.unwrap();
            let voxels = prev.2;
            let num = |name: &str, d: f32| match self.doc.prop(terrain_ref, name) {
                Some(Variant::Float32(f)) => f,
                Some(Variant::Float64(f)) => f as f32,
                _ => d,
            };
            let water_rgb = match self.doc.prop(terrain_ref, "WaterColor") {
                Some(Variant::Color3(c)) => [c.r, c.g, c.b].map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8),
                Some(Variant::Color3uint8(c)) => [c.r, c.g, c.b],
                _ => mech::WATER_COLOR_DEFAULT,
            };
            let transparency = num("WaterTransparency", mech::WATER_TRANSPARENCY_DEFAULT).clamp(0.0, 1.0);
            let reflectance = num("WaterReflectance", mech::WATER_REFLECTANCE_DEFAULT).clamp(0.0, 1.0);
            self.water_waves.wave_size = num("WaterWaveSize", mech::WATER_WAVE_SIZE_DEFAULT).max(0.0);
            self.water_waves.wave_speed = num("WaterWaveSpeed", mech::WATER_WAVE_SPEED_DEFAULT).max(0.0);
            self.water_waves.transparency = transparency;
            if self.terrain_water_look != Some((water_rgb, transparency, reflectance)) {
                renderer.set_terrain_water_look(&rs.queue, water_rgb, transparency, reflectance);
                self.terrain_water_look = Some((water_rgb, transparency, reflectance));
            }
            self.terrain_drawn = Some((self.doc.id, terrain_ref, voxels));
            return;
        }
        if self.renderer.is_none() || self.render_state.is_none() {
            if let Some(brushed) = brushed {
                self.terrain_brushed = Some(brushed);
            }
            return;
        }
        // A shared grid's stand-in (rustudio_core::terrain_store): the drawn
        // copy takes only the chunks that changed since it last looked, and
        // only their meshes are built again.
        let shared = brushed
            .is_none()
            .then(|| rustudio_core::terrain::Voxels::smooth_grid_bytes(&self.doc.dom))
            .flatten()
            .and_then(Result::ok)
            .and_then(rustudio_core::terrain_store::resolve)
            .and_then(Result::ok);
        let mut followed = None;
        if let (Some(shared), Some((id, r, drawn)), Some((held, synced))) =
            (&shared, self.terrain_drawn.as_mut(), self.terrain_shared.as_mut())
        {
            if *id == self.doc.id && Some(*r) == terrain && held.id() == shared.id() {
                let _p = rustudio_core::bench::scope("terrain_chunks");
                let update = shared.update(drawn, synced);
                followed = Some((std::mem::replace(drawn, rustudio_core::terrain::Voxels::empty()), update));
            }
        }
        let (voxels, brushed, followed) = match (followed, brushed) {
            (Some((v, update)), _) => (Some(v), None, Some(update)),
            (None, Some((v, dirty, water))) => {
                self.terrain_shared = None;
                (Some(v), Some((dirty, water)), None)
            }
            (None, None) => match &shared {
                Some(shared) => {
                    let (v, rev) = shared.snapshot();
                    self.terrain_shared = Some((shared.clone(), rev));
                    (Some(v), None, None)
                }
                None => {
                    self.terrain_shared = None;
                    match rustudio_core::terrain::Voxels::from_dom(&self.doc.dom) {
                        Some(Ok(v)) => (Some(v), None, None),
                        Some(Err(e)) => {
                            self.warn(format!("Terrain couldn't be read: {e}"));
                            return;
                        }
                        // A Terrain that was never drawn on has no SmoothGrid yet
                        // (every new place): it is empty terrain, which the Terrain
                        // Editor's brushes draw into. Without it they did nothing.
                        None if terrain.is_some() => (Some(rustudio_core::terrain::Voxels::empty()), None, None),
                        None => (None, None, None),
                    }
                }
            },
        };
        let (Some(renderer), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref())
        else {
            return;
        };
        let device = rs.device.clone();
        let queue = rs.queue.clone();
        let (Some(terrain), Some(voxels)) = (terrain, voxels) else {
            renderer.clear_terrain();
            // (no terrain, no distant terrain: its levels go with the rest)
            self.terrain_lod = Default::default();
            self.terrain_lod_meshes.clear();
            if let Some((_, old, _)) = self.terrain_drawn.take() {
                renderer.remove_item(old);
            }
            self.terrain_grass_chunks.clear();
            self.terrain_grass_built.clear();
            self.terrain_grid_sig = None;
            self.terrain_water_look = None;
            self.terrain_tris = 0;
            self.terrain_rev = self.terrain_rev.wrapping_add(1);
            return;
        };
        self.terrain_grid_sig = grid_sig;
        let _p = rustudio_core::bench::scope("terrain_remesh");
        let use2022 = scene::use_2022_materials(&self.doc);
        rustudio_core::terrain::set_use2022(use2022);
        let prev = self.terrain_drawn.take();
        let same = prev
            .as_ref()
            .is_some_and(|(id, r, _)| *id == self.doc.id && *r == terrain);
        let old = prev.map(|(_, _, v)| v);

        // Water appearance (WaterColor, WaterTransparency, WaterReflectance) updates
        // a single shared 144-byte instance buffer without remeshing any water chunk.
        let num = |name: &str, d: f32| match self.doc.prop(terrain, name) {
            Some(Variant::Float32(f)) => f,
            Some(Variant::Float64(f)) => f as f32,
            _ => d,
        };
        let water_rgb = match self.doc.prop(terrain, "WaterColor") {
            Some(Variant::Color3(c)) => [c.r, c.g, c.b].map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8),
            Some(Variant::Color3uint8(c)) => [c.r, c.g, c.b],
            _ => mech::WATER_COLOR_DEFAULT,
        };
        let transparency = num("WaterTransparency", mech::WATER_TRANSPARENCY_DEFAULT).clamp(0.0, 1.0);
        let reflectance = num("WaterReflectance", mech::WATER_REFLECTANCE_DEFAULT).clamp(0.0, 1.0);
        self.water_waves.wave_size = num("WaterWaveSize", mech::WATER_WAVE_SIZE_DEFAULT).max(0.0);
        self.water_waves.wave_speed = num("WaterWaveSpeed", mech::WATER_WAVE_SPEED_DEFAULT).max(0.0);
        self.water_waves.transparency = transparency;
        renderer.set_terrain_water_look(&queue, water_rgb, transparency, reflectance);
        self.terrain_water_look = Some((water_rgb, transparency, reflectance));

        // The chunks whose solid and water surfaces to mesh again: those a
        // shared grid listed, a brush stroke's, or a comparison with what was
        // drawn; None to mesh it all.
        use rustudio_core::terrain_store::Update;
        // (a shared grid's chunks changed with no one waiting on them: those
        // still drawn are meshed again at the streaming rate, nearest first)
        let streamed = matches!(followed, Some(Update::Chunks(_)));
        let dirty = match (followed, &brushed, old.as_ref()) {
            (Some(Update::Same), ..) => Some((Vec::new(), Vec::new())),
            (Some(Update::Chunks(c)), ..) => Some((c.solid, c.water)),
            (Some(Update::Whole), ..) => None,
            (None, Some((dirty, _water)), _) => Some((dirty.clone(), dirty.clone())),
            (None, None, Some(old_v)) if same => Some((
                rustudio_core::terrain::dirty_solid_chunks(old_v, &voxels),
                rustudio_core::terrain::dirty_water_chunks(old_v, &voxels),
            )),
            _ => None,
        };
        let any_dirty = match dirty {
            Some((dirty_s, dirty_w)) => {
                let solid = &mut renderer.terrain_stream.solid;
                let has_solid = |k| voxels.has_solid_near(k);
                let cleared = if streamed { solid.apply_stale(&dirty_s, has_solid) } else { solid.apply_dirty(&dirty_s, has_solid) };
                for k in cleared {
                    renderer.set_terrain_chunk(&device, k, &[]);
                    self.terrain_grass_chunks.remove(&k);
                    if self.terrain_grass_built.remove(&k) {
                        renderer.set_terrain_grass(&device, k, &[]);
                    }
                }
                let cleared_ds = renderer.terrain_stream.distant_solid.apply_chunks(&dirty_s, has_solid, !streamed);
                for t in cleared_ds {
                    renderer.set_terrain_distant_chunk(&device, t, &[]);
                }
                let water = &mut renderer.terrain_stream.water;
                let has_water = |k| voxels.has_water_near(k);
                let cleared = if streamed { water.apply_stale(&dirty_w, has_water) } else { water.apply_dirty(&dirty_w, has_water) };
                for k in cleared {
                    renderer.set_terrain_water_chunk(&device, k, None);
                }
                let cleared_dw = renderer.terrain_stream.distant_water.apply_chunks(&dirty_w, has_water, !streamed);
                for t in cleared_dw {
                    renderer.set_terrain_distant_water_chunk(&device, t, None);
                }
                !dirty_s.is_empty() || !dirty_w.is_empty()
            }
            None => {
                let solid_cands = voxels.solid_surface_chunks();
                let water_cands = voxels.water_surface_chunks();
                for t in renderer.terrain_stream.distant_solid.reset_all(&solid_cands) {
                    renderer.set_terrain_distant_chunk(&device, t, &[]);
                }
                for k in renderer.terrain_stream.solid.reset_all(solid_cands) {
                    renderer.set_terrain_chunk(&device, k, &[]);
                    self.terrain_grass_chunks.remove(&k);
                    if self.terrain_grass_built.remove(&k) {
                        renderer.set_terrain_grass(&device, k, &[]);
                    }
                }
                for t in renderer.terrain_stream.distant_water.reset_all(&water_cands) {
                    renderer.set_terrain_distant_water_chunk(&device, t, None);
                }
                for k in renderer.terrain_stream.water.reset_all(water_cands) {
                    renderer.set_terrain_water_chunk(&device, k, None);
                }
                true
            }
        };
        self.terrain_present = rustudio_core::terrain::materials_present(&voxels);
        self.terrain_params_dirty = true;
        if !same && voxels.count() > 0 {
            self.info(format!(
                "Terrain: {} voxels, {} chunks",
                voxels.count(),
                voxels.chunk_count(),
            ));
        }
        if !same || any_dirty {
            self.lighting.lightgrid_dirty = true;
            self.lighting.lightgrid_terrain = None;
            self.terrain_rev = self.terrain_rev.wrapping_add(1);
        }
        self.terrain_drawn = Some((self.doc.id, terrain, voxels));
    }

    /// Streams solid terrain and water chunks nearest to the camera within
    /// bounded chunk & GPU memory budgets, evicting distant chunks as the camera
    /// moves. Returns `true` while more budgeted chunks remain for future frames.
    fn sync_terrain_stream(&mut self) -> bool {
        let Some((_, _, voxels)) = self.terrain_drawn.as_ref() else {
            return false;
        };
        let (Some(renderer), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref())
        else {
            return false;
        };
        let device = rs.device.clone();
        let cam = self.cam.pos;
        let sync_all = self.fixed_dt.is_some();
        let use2022 = scene::use_2022_materials(&self.doc);
        rustudio_core::terrain::set_use2022(use2022);
        let cube = |m: u8| rustudio_core::terrain_mat::material(m, use2022).is_some_and(|t| t.cube);

        let mut solid_more = false;
        let mut solid_touched: Vec<[i32; 3]> = Vec::new();
        for _ in 0..if sync_all { 64 } else { 1 } {
            let plan = renderer.terrain_stream.solid.plan_step(cam, sync_all);
            for k in plan.evict {
                renderer.set_terrain_chunk(&device, k, &[]);
                self.terrain_grass_chunks.remove(&k);
                if self.terrain_grass_built.remove(&k) {
                    renderer.set_terrain_grass(&device, k, &[]);
                }
                solid_touched.push(k);
            }
            if !plan.build.is_empty() {
                let _p = rustudio_core::bench::scope("terrain_stream_solid");
                let batch_size = if cfg!(target_arch = "wasm32") { 1 } else { 64 };
                for batch in plan.build.chunks(batch_size) {
                    let made = rustudio_core::terrain::chunk_triangles_many(voxels, batch, &cube);
                    for (key, verts) in batch.iter().zip(made) {
                        if rustudio_core::terrain::chunk_has_grass_top(&verts) {
                            self.terrain_grass_chunks.insert(*key);
                        } else {
                            self.terrain_grass_chunks.remove(key);
                        }
                        if self.terrain_grass_built.remove(key) {
                            renderer.set_terrain_grass(&device, *key, &[]);
                        }
                        let was_res = renderer.terrain_stream.solid.is_resident(key);
                        let bytes = renderer.set_terrain_chunk_counted(&device, *key, &verts);
                        for ev in renderer.terrain_stream.solid.record_upload(cam, *key, bytes) {
                            renderer.set_terrain_chunk(&device, ev, &[]);
                            self.terrain_grass_chunks.remove(&ev);
                            if self.terrain_grass_built.remove(&ev) {
                                renderer.set_terrain_grass(&device, ev, &[]);
                            }
                            solid_touched.push(ev);
                        }
                        if was_res != renderer.terrain_stream.solid.is_resident(key) {
                            solid_touched.push(*key);
                        }
                    }
                }
            }
            solid_more = plan.has_more || renderer.terrain_stream.solid.has_pending();
            if !sync_all || !solid_more {
                break;
            }
        }
        renderer.terrain_stream.distant_solid.mark_boundary_changed(&solid_touched);
        let distant_solid_more = {
            let (dplan, coarse_shift) = {
                let ts = &mut renderer.terrain_stream;
                (
                    ts.distant_solid.plan_step(cam, &ts.solid, sync_all),
                    ts.distant_solid.coarse_solid_shift(&ts.solid),
                )
            };
            for t in dplan.drop {
                renderer.set_terrain_distant_chunk(&device, t, &[]);
            }
            if !dplan.build.is_empty() {
                let _p = rustudio_core::bench::scope("terrain_distant_solid");
                let tile_keys: Vec<[i32; 3]> = dplan.build.iter().map(|(t, _)| *t).collect();
                let chunk_lists: Vec<Vec<[i32; 3]>> = dplan.build.into_iter().map(|(_, ks)| ks).collect();
                let made = rustudio_core::terrain::distant_solid_tiles_many(
                    voxels,
                    &chunk_lists,
                    &cube,
                    coarse_shift,
                );
                for (tile, verts) in tile_keys.into_iter().zip(made) {
                    let bytes = renderer.set_terrain_distant_chunk(&device, tile, &verts);
                    for ev in renderer.terrain_stream.distant_solid.record_upload(cam, tile, bytes) {
                        renderer.set_terrain_distant_chunk(&device, ev, &[]);
                    }
                }
            }
            dplan.has_more || renderer.terrain_stream.distant_solid.has_pending()
        };

        let mut water_more = false;
        let mut water_touched: Vec<[i32; 3]> = Vec::new();
        for _ in 0..if sync_all { 64 } else { 1 } {
            let plan = renderer.terrain_stream.water.plan_step(cam, sync_all);
            for k in plan.evict {
                renderer.set_terrain_water_chunk(&device, k, None);
                water_touched.push(k);
            }
            if !plan.build.is_empty() {
                let _p = rustudio_core::bench::scope("terrain_stream_water");
                let batch_size = if cfg!(target_arch = "wasm32") { 1 } else { 32 };
                for batch in plan.build.chunks(batch_size) {
                    let made = rustudio_core::terrain::chunk_water_meshes_many(voxels, batch);
                    for (key, mesh) in batch.iter().zip(made) {
                        let was_res = renderer.terrain_stream.water.is_resident(key);
                        let bytes = renderer.set_terrain_water_chunk(&device, *key, mesh.as_ref());
                        for ev in renderer.terrain_stream.water.record_upload(cam, *key, bytes) {
                            renderer.set_terrain_water_chunk(&device, ev, None);
                            water_touched.push(ev);
                        }
                        if was_res != renderer.terrain_stream.water.is_resident(key) {
                            water_touched.push(*key);
                        }
                    }
                }
            }
            water_more = plan.has_more || renderer.terrain_stream.water.has_pending();
            if !sync_all || !water_more {
                break;
            }
        }
        renderer.terrain_stream.distant_water.mark_boundary_changed(&water_touched);
        let distant_water_more = {
            let dplan = {
                let ts = &mut renderer.terrain_stream;
                ts.distant_water.plan_step(cam, &ts.water, sync_all)
            };
            for t in dplan.drop {
                renderer.set_terrain_distant_water_chunk(&device, t, None);
            }
            if !dplan.build.is_empty() {
                let _p = rustudio_core::bench::scope("terrain_distant_water");
                let tile_keys: Vec<[i32; 3]> = dplan.build.iter().map(|(t, _)| *t).collect();
                let chunk_lists: Vec<Vec<[i32; 3]>> = dplan.build.into_iter().map(|(_, ks)| ks).collect();
                let made = rustudio_core::terrain::distant_water_tiles_many(voxels, &chunk_lists);
                for (tile, mesh) in tile_keys.into_iter().zip(made) {
                    let bytes = renderer.set_terrain_distant_water_chunk(&device, tile, mesh.as_ref());
                    for ev in renderer.terrain_stream.distant_water.record_upload(cam, tile, bytes) {
                        renderer.set_terrain_distant_water_chunk(&device, ev, None);
                    }
                }
            }
            dplan.has_more || renderer.terrain_stream.distant_water.has_pending()
        };

        self.terrain_tris = renderer.terrain_triangles();
        solid_more || water_more || distant_solid_more || distant_water_more
    }

    /// Terrain.Decoration grass on the Grass-topped chunks near the camera:
    /// nearest chunks built with a per-frame budget interactively (all chunks
    /// synchronously in deterministic fixed-dt / capture mode), far ones dropped.
    /// Returns `true` if more pending chunks remain for the next frame.
    fn sync_terrain_grass(&mut self) -> bool {
        let Some((_, terrain, voxels)) = self.terrain_drawn.as_ref() else {
            return false;
        };
        let terrain = *terrain;
        let detail = self.quality_profile().map_or_else(
            || rustudio_core::rustudio_settings::performance_choice("grass"),
            |profile| profile.grass(),
        );
        let radius_scale = if detail == 1 { 0.5 } else { 1.0 };
        let decoration = matches!(self.doc.prop(terrain, "Decoration"), Some(Variant::Bool(true)));
        let length = match self.doc.prop(terrain, "GrassLength") {
            Some(Variant::Float32(f)) => f,
            _ => mech::GRASS_LENGTH_DEFAULT,
        };
        // Explicit generation-job diagnostics, matching the native injected
        // job boundary. These do not imply a public Terrain property route.
        let length = env_grass_job_length().unwrap_or(length);
        let on = terrain_grass_enabled(detail, decoration, length);
        let density = env_grass_job_density();
        let (Some(renderer), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref())
        else {
            return false;
        };
        let device = rs.device.clone();
        let density = density * radius_scale;
        if !on || density != self.terrain_grass_density || length.to_bits() != self.terrain_grass_length.to_bits() {
            for k in self.terrain_grass_built.drain() {
                renderer.set_terrain_grass(&device, k, &[]);
            }
            self.terrain_grass_density = density;
            self.terrain_grass_length = length;
            if !on {
                return false;
            }
        }
        if self.terrain_grass_chunks.is_empty() && self.terrain_grass_built.is_empty() {
            return false;
        }
        let chunk = rustudio_core::terrain::VOXEL * 32.0;
        let cam_pos = self.cam.pos;
        let dist_sq_to = |k: &[i32; 3]| {
            let lo = Vec3::new(k[0] as f32, k[1] as f32, k[2] as f32) * chunk;
            (cam_pos - cam_pos.clamp(lo, lo + Vec3::splat(chunk))).length_squared()
        };
        let evict_r = mech::GRASS_EVICTION_RADIUS * radius_scale;
        let evict_r_sq = evict_r * evict_r;
        let mut far = Vec::new();
        for k in &self.terrain_grass_built {
            if dist_sq_to(k) > evict_r_sq {
                far.push(*k);
            }
        }
        for k in far {
            self.terrain_grass_built.remove(&k);
            renderer.set_terrain_grass(&device, k, &[]);
        }
        let max_r = mech::GRASS_RADIUS * radius_scale;
        let max_r_sq = max_r * max_r;
        let mut pending = Vec::new();
        for k in &self.terrain_grass_chunks {
            if self.terrain_grass_built.contains(k) {
                continue;
            }
            let d_sq = dist_sq_to(k);
            if d_sq <= max_r_sq {
                pending.push((d_sq, *k));
            }
        }
        if pending.is_empty() {
            return false;
        }
        // Build nearest chunks first so foreground grass appears immediately.
        pending.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let sync_all = self.fixed_dt.is_some() || env_grass_sync();
        let budget = if sync_all { pending.len() } else { 2 };
        let remaining = pending.len() > budget;
        // (made on several threads: one chunk takes ~18 ms on one core)
        let keys: Vec<[i32; 3]> = pending.into_iter().take(budget).map(|(_, k)| k).collect();
        let made = rustudio_core::terrain::grass_geometry_many(voxels, &keys, length, density);
        for (k, blades) in keys.into_iter().zip(made) {
            renderer.set_terrain_grass_geometry(&device, k, blades);
            self.terrain_grass_built.insert(k);
        }
        remaining
    }

    /// The terrain shader's per-material parameters (textures, tiling,
    /// blending, MaterialColors recolour): rebuilt after a terrain change and
    /// while texture packs are still arriving.
    fn sync_terrain_params(&mut self) -> bool {
        let generation = rustudio_core::terrain_mat::palette_generation(&self.doc, rustudio_render::matpack::generation());
        if !self.terrain_params_dirty && generation == self.terrain_params_gen {
            return false;
        }
        let Some((_, terrain, _)) = self.terrain_drawn.as_ref() else {
            return false;
        };
        let terrain = *terrain;
        let colors = self
            .doc
            .prop(terrain, "MaterialColors")
            .as_ref()
            .and_then(rustudio_core::terrain_mat::material_colors_bytes);
        let use2022 = scene::use_2022_materials(&self.doc);
        let (Some(renderer), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref())
        else {
            return false;
        };
        let _ = renderer.take_material_deferred();
        let (device, queue) = (rs.device.clone(), rs.queue.clone());
        let mut params = vec![[0.0f32; 4]; rustudio_render::render::TERRAIN_PALETTE * 4];
        let mut waiting = false;
        for m in 0..rustudio_core::terrain::MATERIAL_SLOTS as u8 {
            let Some(t) = rustudio_core::terrain_mat::material(m, use2022) else {
                continue;
            };
            let rgb = match &colors {
                Some(c) if m >= 2 && (m as usize) * 3 + 3 <= c.len() => {
                    let i = m as usize * 3;
                    [c[i], c[i + 1], c[i + 2]]
                }
                _ if m >= 2 => t.default_color,
                _ => rustudio_core::terrain::material_color(m),
            };
            let unit = |c: [u8; 3]| c.map(|x| x as f32 / 255.0);
            // At the default MaterialColor the texture shows as it is (Studio's
            // grey Concrete and Slate pads); another colour turns its luma and
            // chroma from the default's to it.
            let [k, cs, sn] = rustudio_core::terrain_mat::recolor(unit(t.default_color), unit(rgb));
            for face in 0..3u8 {
                let i = rustudio_core::terrain::palette(m, face) as usize * 4;
                let mut layer = -1.0f32;
                // A MaterialService override's loaded ColorMap: its mean is
                // the decoration grass blade base (matpack::mean_albedo).
                let mut blade_base = None;
                let ovr = rustudio_core::terrain_mat::terrain_override(&self.doc, m, use2022);
                let is_override = ovr.is_some();
                let tex = ovr.or_else(|| t.faces[face as usize].clone()).unwrap_or_default();
                if self.terrain_present[m as usize] && tex.pack != 0 {
                    match rustudio_render::matpack::terrain_pack_maps(tex.pack, 0xff80_8080) {
                        rustudio_render::matpack::Lookup::Ready(maps) => {
                            layer = renderer.material_layer(&device, &queue, &maps) as f32;
                            waiting |= layer < 0.0;
                            if is_override {
                                blade_base = Some(rustudio_render::matpack::mean_albedo(&maps));
                            }
                        }
                        rustudio_render::matpack::Lookup::Pending => waiting = true,
                        rustudio_render::matpack::Lookup::Unavailable(_) => {}
                    }
                }
                let range = (tex.blend_max - tex.blend_min).abs().max(1e-3);
                params[i] = [tex.tiling, tex.detiling, tex.rotation, layer];
                params[i + 1] = [1.0 / range, -tex.blend_min / range, tex.blend_scale.max(1e-3), 0.0];
                params[i + 2] = [k, cs, sn, 0.0];
                // The average albedo (sRGB) a material shows without its pack.
                // (Measured at the default MaterialColors only: a place's own
                // colour recolours avgAlbedo, as nova-terrain's custom colours
                // match Studio better that way.)
                let fallback = (!use2022 && rgb == t.default_color)
                    .then(|| rustudio_core::mech::TERRAIN_FALLBACK_ALBEDO.iter().find(|f| f.0 == m).map(|f| f.1))
                    .flatten();
                let avg = if m >= 2 { unit(fallback.unwrap_or(t.avg_albedo)) } else { unit(rgb) };
                params[i + 3] = [avg[0], avg[1], avg[2], 0.0];
                if let Some(b) = blade_base {
                    // Row 3 .w = 1: the shader's tint-form blades use .rgb as
                    // their base instead of the built-in 2022 Grass base.
                    params[i + 3] = [b[0], b[1], b[2], 1.0];
                }
                rustudio_core::terrain_mat::set_emissive(&mut params, i, m);
                rustudio_core::terrain_mat::set_override_tint(&mut params, i, &self.doc, m, use2022, rgb);
            }
        }
        if std::env::var_os("RUSTUDIO_PALETTE_DEBUG").is_some() {
            eprintln!("GRASS_PALETTE| modern={use2022} rows={:?}", &params[24..28]);
        }
        renderer.set_terrain_params(&queue, &params);
        self.terrain_params_dirty = waiting;
        self.terrain_params_gen = generation;
        renderer.take_material_deferred()
    }

    /// The coarse terrain levels' changed chunks, meshed (`Game::terrain_lod`).
    pub(crate) fn mesh_terrain_lod(&mut self) -> Vec<rustudio_core::terrain::LodMesh> {
        if self.terrain_lod.dirty.is_empty() {
            return Vec::new();
        }
        let _p = rustudio_core::bench::scope("terrain_lod_mesh");
        let use2022 = scene::use_2022_materials(&self.doc);
        rustudio_core::terrain::set_use2022(use2022);
        let cube = |m: u8| rustudio_core::terrain_mat::material(m, use2022).is_some_and(|t| t.cube);
        self.terrain_lod.take_meshes(&cube)
    }

    /// Hands the coarse terrain levels' changed chunks to the renderer: this
    /// Game's, and those the gameplay worker meshed.
    fn sync_terrain_lod(&mut self) {
        let mut meshes = std::mem::take(&mut self.terrain_lod_meshes);
        meshes.extend(self.mesh_terrain_lod());
        let (Some(renderer), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref()) else {
            self.terrain_lod_meshes = meshes;
            return;
        };
        for m in meshes {
            renderer.set_terrain_lod_chunk(&rs.device, m.level, m.key, &m.solid);
            renderer.set_terrain_lod_water_chunk(&rs.device, m.level, m.key, m.water.as_ref());
        }
    }

    /// The part (resolved to its top-level Model unless Alt is held) under a point.

    pub fn sync_view_draws(&mut self, ctx: &egui::Context) {
        self.last_view_draws_frame = self.frame_no;
        // (the last frame's commands are submitted before this one writes
        // the buffers they read: egui's paint joined it already, unless
        // nothing was painted)
        rustudio_render::render_thread::wait();
        {
            let _s = rustudio_core::bench::scope("vp_sync_draws");
            self.sync_draws();
        }
        if std::mem::take(&mut self.scene.terrain_dirty) {
            self.sync_terrain();
        }
        let terrain_more = self.sync_terrain_stream();
        self.sync_terrain_lod();
        let terrain_mat_more = self.sync_terrain_params();
        let grass_more = self.sync_terrain_grass();
        let draw_more = self.draw_cache.material_deferred
            || self.vf_draw_cache.material_deferred
            || !self.draw_cache.deferred_set.is_empty()
            || !self.vf_draw_cache.deferred_set.is_empty();
        self.scene_more = terrain_more || terrain_mat_more || grass_more || draw_more;
        if self.scene_more {
            ctx.request_repaint();
        }
        // Decoration sways in Edit mode too, even when input is idle.
        if !self.terrain_grass_built.is_empty() && (rustudio_core::rustudio_settings::performance_choice("idle") == 0 || self.is_playing()) {
            #[cfg(target_arch = "wasm32")]
            ctx.request_repaint();
            #[cfg(not(target_arch = "wasm32"))]
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
    }

    /// Ensures `self.scene` and GPU scene draws/terrain are synced for the
    /// current frame even when `Tab::Viewport` is hidden behind a docked
    /// `Tab::PlayClient` tab or skipped in Mobile UI.
    pub fn ensure_view_draws_synced(&mut self, ctx: &egui::Context) {
        if self.last_view_draws_frame != self.frame_no {
            self.scene.sync(&mut self.doc);
            self.sync_view_draws(ctx);
        }
    }

    fn quality_selection(&self) -> rustudio_render::quality::QualitySelection {
        use rustudio_core::rustudio_settings as rs;
        let frm = rs::studio_enum("RenderSettings", "FrameRateManager", rustudio_render::quality::FRM_AUTOMATIC);
        let auto_frm = rs::studio_num("RenderSettings", "AutoFRMLevel", 21.0)
            .round()
            .clamp(1.0, 21.0) as u8;
        let rustudio_auto = rs::performance_value("quality") == "automatic";
        let auto_level = self.automatic_quality.profile().level();
        let platform_cap = rustudio_render::quality::max_auto_level();
        if self.is_playing() {
            rustudio_render::quality::resolve_play_quality(
                rustudio_engine::gui::share().saved_quality,
                frm,
                auto_frm,
                rustudio_auto,
                auto_level,
                platform_cap,
            )
        } else {
            let edit_q = rs::studio_enum(
                "RenderSettings",
                "EditQualityLevel",
                rustudio_render::quality::QUALITY_LEVEL_MAX,
            );
            rustudio_render::quality::resolve_editor_quality(
                edit_q,
                frm,
                auto_frm,
                rustudio_auto,
                auto_level,
                platform_cap,
            )
        }
    }

    pub(crate) fn quality_profile(&self) -> Option<rustudio_render::quality::Profile> {
        self.quality_selection().profile
    }

    pub fn preparing_editor_viewport(&mut self) -> bool {
        if self.is_playing() || self.renderer.as_ref().is_none_or(|r| r.texture_id.is_some()) {
            return false;
        }
        let quality = self.quality_profile();
        match (&mut self.renderer, &self.render_state) {
            (Some(renderer), Some(rs)) => renderer.preparing_viewport(rs, quality),
            _ => false,
        }
    }

    pub fn draw_world(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        rect: Rect,
        mut lines: Vec<LineVertex>,
        started: rustudio_core::time::Instant,
        dt: f32,
    ) {
        // Accumulate even across cached server frames. Effects must be ready
        // before the scene transparency pass, including its water snapshot.
        self.effects_accum_dt = (self.effects_accum_dt + self.fixed_dt.unwrap_or(dt)).min(mech::FX_DT_MAX);
        let playing = self.is_playing();
        // In multi-window Server & Clients mode, while a Client window has OS
        // focus the Main Server viewport renders at lightweight preview quality
        // on a time-based ~24 Hz cadence (at most one background 3D viewport per
        // frame) and reuses its cached GPU texture in between so the focused
        // Client runs at full quality & frame rate without shadow/lightgrid
        // thrashing.
        const BG_VIEWPORT_INTERVAL_S: f32 = 1.0 / 24.0;
        let server_hq = self.play.as_ref().is_some_and(|s| s.server_full_quality);
        let bg_server = self.is_multi_window() && self.focused_play_client().is_some() && !server_hq;
        if bg_server {
            if let Some(id) = self.renderer.as_ref().and_then(|r| r.texture_id) {
                let dt_wall = ctx.input(|i| i.unstable_dt).clamp(0.0, 0.25);
                let frame_no = self.frame_no;
                let render_now = self.play.as_mut().map_or(true, |s| {
                    s.bg_server_accum_s = (s.bg_server_accum_s + dt_wall).min(0.25);
                    if s.bg_server_accum_s >= BG_VIEWPORT_INTERVAL_S && s.bg_3d_rendered_frame != frame_no {
                        s.bg_server_accum_s = 0.0;
                        s.bg_3d_rendered_frame = frame_no;
                        true
                    } else {
                        false
                    }
                });
                if !render_now {
                    painter.image(
                        id,
                        rect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                    self.viewport_drawn = true;
                    return;
                }
            }
        } else if let Some(s) = self.play.as_mut() {
            s.bg_server_accum_s = 0.0;
        }
        let quality_sel = self.quality_selection();
        let observe_auto = !bg_server && quality_sel.observe_auto;
        rustudio_render::gpu_timing::set_automatic(observe_auto);
        let draw_start = (!bg_server).then(rustudio_core::time::Instant::now);
        let quality_start = draw_start.filter(|_| observe_auto);
        if let Some(now) = quality_start.map(|t| t + rustudio_core::sim_clock::skipped()) {
            let gpu_ms = rustudio_render::gpu_timing::last_scene_ms();
            if let Some((last, was_playing)) = self.quality_frame_at.replace((now, playing)) {
                if playing == was_playing {
                    let ms = now.duration_since(last).as_secs_f32() * 1_000.0;
                    let sample_ms = if playing { ms.min(500.0) } else { ms };
                    let render_ms = rustudio_render::quality::effective_render_ms(
                        sample_ms,
                        gpu_ms,
                        self.quality_cpu_ms,
                        self.quality_frame_cpu_ms,
                        cfg!(any(target_os = "ios", target_os = "android")),
                    );
                    let doc = &self.doc;
                    self.automatic_quality.enter_place(doc.id, || match &doc.cloud {
                        Some(cloud) if cloud.place_id != 0 => Some(format!("place:{}", cloud.place_id)),
                        // (canonical: the same file opened from another folder is the same place)
                        _ => doc.path.as_ref().map(|p| p.canonicalize().unwrap_or_else(|_| p.clone()).display().to_string()),
                    });
                    self.automatic_quality.observe_with_cap(sample_ms, render_ms, quality_sel.auto_cap);
                }
            }
        } else if !bg_server {
            self.quality_frame_at = None;
        }
        let quality = if bg_server {
            Some(rustudio_render::quality::Profile::at(3))
        } else {
            self.quality_profile()
        };
        // WireframeHandleAdornments (domains/world_misc.rs).
        let (wire_lines, wire_texts) = rustudio_engine::runtime::domains::world::misc::wire_geometry(&self.doc);
        lines.extend(wire_lines.into_iter().map(|(pos, color)| LineVertex { pos, color }));
        let scale = rustudio_core::rustudio_settings::performance_value("resolution")
            .parse::<f32>()
            .unwrap_or(100.0)
            / 100.0;
        let res_scale = if bg_server { (scale * 0.75).clamp(0.5, 0.75) } else { scale };
        let native_ppp = ctx.native_pixels_per_point().unwrap_or_else(|| ctx.pixels_per_point());
        let ppp = effective_render_ppp(
            ctx.pixels_per_point(),
            native_ppp,
            mobile_render_dpr_cap(),
            res_scale,
        );
        let mut size = [
            (rect.width() * ppp).round().max(1.0) as u32,
            (rect.height() * ppp).round().max(1.0) as u32,
        ];
        // (a fixed render size: the camera takes its aspect)
        let rrect = match self.view_render_size {
            Some(s) => {
                size = s.map(|n| (n as f32 * res_scale).round().max(1.0) as u32);
                Rect::from_min_size(rect.min, egui::vec2(s[0] as f32, s[1] as f32) / ctx.pixels_per_point())
            }
            None => rect,
        };
        if self.view_render_size.is_none() && self.fixed_dt.is_none() && !bg_server && self.viewport_drawn {
            let cur_size = self.renderer.as_ref().and_then(|r| r.target_size());
            let settle = if cfg!(target_os = "windows") {
                std::time::Duration::from_millis(100)
            } else {
                std::time::Duration::from_millis(75)
            };
            let (render_size, repaint_after) = debounce_viewport_resize(
                cur_size,
                size,
                &mut self.viewport_resize_pending,
                rustudio_core::time::Instant::now(),
                settle,
            );
            size = render_size;
            if let Some(delay) = repaint_after {
                ctx.request_repaint_after(delay);
            }
        } else {
            self.viewport_resize_pending = None;
        }
        let (globals, postfx, lights, shadows, sun_cascades) = {
            let _l = rustudio_core::bench::scope("lighting");
            self.frame_lighting_opts(rrect, !bg_server, quality)
        };
        // Studio's scene environment probe (env_probe.rs): the 128 px indoor
        // reflection cube. Nothing reads it at EnvironmentSpecularScale 0. Skipped on wasm32/iOS
        // where 6-face probe rendering + CPU raycasts stall frame times.
        let probe = (!bg_server
            && !self.show_wireframe
            && !cfg!(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))
            && quality.is_none_or(|p| p.detail() >= 2.0)
            && globals.sky_grad[1][3] > 0.0
            && !env_no_env_probe())
        .then(|| {
            let _p = rustudio_core::bench::scope("env_probe");
            let revision = self.renderer.as_mut().map_or(0, |r| r.probe_revision(self.cam.pos));
            let now = rustudio_core::sim_clock::since(started).as_secs_f64();
            let dt = ctx.input(|i| i.unstable_dt);
            let (doc, scene) = (&self.doc, &self.scene);
            let ray = |o: Vec3, d: Vec3, len: f32| rustudio_engine::env_probe::world_ray(doc, scene, o, d, len);
            self.env_probe.update(self.cam.pos, self.cam.forward(), dt, now, revision, &ray)
        });
        if !bg_server {
            self.maybe_begin_pixel_inspect(rect, rrect, size, &lights, &[]);
        }
        // (RUSTUDIO_NO_FX leaves them out, to measure their cost.)
        if self.renderer.is_some() && !env_no_fx() {
            let fx_dt = std::mem::take(&mut self.effects_accum_dt);
            let doc_dir = self.doc.path.as_ref().and_then(|p| p.parent()).map(|p| p.to_path_buf());
            let Game { doc, cam, assets, play, gui, effects, lighting, .. } = self;
            let server = play.as_ref().filter(|s| s.showing == rustudio_engine::runtime::Side::Client).and_then(|s| {
                let id = s.other_doc_id()?;
                Some((id, &s.map.s2c))
            });
            let s2c = server.map(|(_, m)| move |r: Ref| m.get(&r).copied());
            let live = effects.frame(
                rustudio_render::effects::FrameIn {
                    doc,
                    cam,
                    rect: rrect,
                    dt: fx_dt,
                    quality,
                    texture: &mut |id| gui.fx_texture(ctx, assets, doc_dir.as_deref(), id),
                    light: &lighting.fx,
                    glass: &[],
                    server: server.zip(s2c.as_ref()).map(|((id, _), f)| (id, f as &dyn Fn(Ref) -> Option<Ref>)),
                },
            );
            if live {
                ctx.request_repaint();
            }
        }
        let hl_glass = self.highlighted_glass_refs();
        self.collect_viewport_adornments_into();
        let vp_render = rustudio_core::bench::scope("vp_render");
        let tex = match (self.renderer.as_mut(), self.render_state.as_ref()) {
            (Some(r), Some(rs)) => {
                r.set_highlighted_glass(hl_glass);
                if bg_server {
                    r.set_preserve_shadow_cache(true);
                }
                r.render_with_effects(
                    rs,
                    size,
                    &Frame {
                        globals,
                        postfx,
                        quality,
                        cull_view_proj: self.cam.view_proj(rrect),
                        fov_y: self.cam.vertical_fov_rad(rrect.width() / rrect.height().max(1.0)),
                        lights: if self.show_wireframe { &[] } else { &lights },
                        shadows: shadows && !self.show_wireframe,
                        immediate_shadows: self.play.is_none(),
                        sun_cascades,
                        lines: &lines,
                        sky: self.cam.ortho.is_none(),
                        water: rustudio_render::water::WaterLook {
                            time: env_capture_water_time().unwrap_or_else(|| rustudio_core::sim_clock::since(started).as_secs_f32()),
                            ..self.water_waves
                        },
                        clouds: quality.is_none_or(|p| p.clouds())
                            .then(|| rustudio_render::clouds::look(&self.doc)).flatten(),
                        probe,
                        wireframe: self.show_wireframe,
                        adorn: &self.frame_adorn,
                    },
                    self.effects.drawn(),
                )
            }
            _ => None,
        };
        drop(vp_render);
        if let Some(start) = draw_start {
            self.quality_cpu_ms = start.elapsed().as_secs_f32() * 1_000.0;
        }
        rustudio_engine::gui::share().blur_detail = quality.map(|p| p.detail() as u8);
        match tex {
            Some(id) => {
                painter.image(
                    id,
                    rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
                self.viewport_drawn = true;
            }
            None => {
                painter.rect_filled(rect, 0.0, theme::bg());
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "3D viewport unavailable (no wgpu device)",
                    egui::FontId::proportional(16.0),
                    theme::text_dim(),
                );
            }
        }

        // Wireframe text: monospace, baseline-left on the point .
        for (p, text, size, c) in wire_texts {
            if let Some(at) = self.cam.project(rect, p) {
                let col = Color32::from_rgba_unmultiplied(
                    (c[0].clamp(0.0, 1.0) * 255.0) as u8,
                    (c[1].clamp(0.0, 1.0) * 255.0) as u8,
                    (c[2].clamp(0.0, 1.0) * 255.0) as u8,
                    (c[3] * 255.0) as u8,
                );
                painter.text(at, egui::Align2::LEFT_BOTTOM, text, egui::FontId::monospace(size), col);
            }
        }

    }

    pub fn draw_view_gui(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        rect: Rect,
        resp: &egui::Response,
        show_gui: bool,
    ) -> bool {
        self.note_window_screen_size(ctx.content_rect().size());
        // GUIs over the 3D view: ScreenGuis (the player's while playing,
        // StarterGui's while editing), SurfaceGuis and BillboardGuis.
        // Effects share these batches with world GUIs. Clear every frame,
        // including when Show UI / RUSTUDIO_NO_GUI skips Gui::draw; otherwise
        // live particles and beams accumulate all previous frames' geometry.
        self.gui.world_batches.clear();
        self.gui.begin_vram_frame();
        let playing = self.play.is_some();
        // A locked virtual mouse may coexist with direct touch. Don't draw
        // a second, centred cursor while PlayerMouse follows a finger.
        let direct_touch = self.play.as_ref().is_some_and(|s| s.game.world_touch.is_some());
        self.gui.pointer_override = (self.lock_center_held() && !direct_touch).then(|| rect.center());
        // A simulated device: its GUI is laid out in its own points over its
        // safe area and the shapes are moved into place on screen after.
        // On a real mobile device (iOS/Android) during Play, lay out GUIs over
        // the device's hardware safe area while keeping the full screen for
        // `ScreenInsets.None` and `FullscreenExtension` scrims.
        let device = self.device.clone();
        let native_safe = if device.is_none() && playing {
            let s = self.active_native_safe_insets(rect);
            (s[0] > 0.5 || s[1] > 0.5 || s[2] > 0.5 || s[3] > 0.5).then_some(s)
        } else {
            None
        };
        self.gui.device = match (&device, native_safe) {
            (Some(v), _) => Some(rustudio_engine::gui::DeviceFrame { screen: v.screen_rect_dev(), scale: v.k }),
            (None, Some(_)) => Some(rustudio_engine::gui::DeviceFrame { screen: rect, scale: 1.0 }),
            (None, None) => None,
        };
        self.gui.pointer_map = device.as_ref().map(|v| v.pointer_transform());
        // (mouse-as-touch: the GUI hears the pointer's finger unless the
        // unified virtual mouse cursor is active, which delivers real mouse
        // hover/buttons/wheel to game GUIs alongside direct touch.)
        let vm_active = rustudio_engine::mouse_lock::virtual_mouse_active();
        let alt = ctx.input(|i| i.modifiers.alt);
        self.gui.touch_id = (self.touch_mode() && !vm_active).then(|| self.touch.pointer_id(alt));
        let fingers = if self.touch.two_fingers() && alt { self.touch.fingers() } else { Vec::new() };
        let (gui_rect, gui_painter) = match (&device, native_safe) {
            (Some(v), _) => {
                // (device coordinates: the clip is moved with the shapes)
                let mut p = painter.clone();
                p.set_clip_rect(v.screen_rect_dev());
                (v.safe_rect_dev(), p)
            }
            (None, Some(_)) => (self.native_safe_rect(rect), painter.clone()),
            (None, None) => (rect, painter.clone()),
        };
        let layer = painter.layer_id();
        let shapes_from = ctx.graphics_mut(|g| g.entry(layer).next_idx());
        {
            let doc_dir = self
                .doc
                .path
                .as_ref()
                .and_then(|p| p.parent())
                .map(|p| p.to_path_buf());
            let (topbar_chat, topbar_inset) = self.play_topbar();
            let hide_touch_cursor =
                direct_touch || (self.touch_mode() && !vm_active && self.input_flip != crate::game::InputFlip::Mouse);
            let studio = self.play_game_input() && self.studio_tool_active(None);
            let Game { doc, scene, cam, assets, play, gui, game_grab, fixed_dt, show_core_gui, client_core_gui_drawn_pass, .. } = self;
            let show_core_gui = *show_core_gui;
            gui.hide_core_gui = !show_core_gui;
            // (RUSTUDIO_NO_GUI hides every GUI, to tell GUI from 3D in tests.)
            // Always run `gui.draw` even when an unfocused multi-window Server
            // viewport reuses its cached 3D frame (`!has_pending`): Humanoid
            // overhead nameplates and AlwaysOnTop BillboardGuis paint as 2D
            // egui overlays on top of the 3D image every frame, so skipping
            // `gui.draw` on reused frames causes them to flicker at 24 Hz.
            if !env_no_gui() && show_gui {
                if show_core_gui && play.as_ref().is_some_and(|s| s.showing == rustudio_engine::runtime::Side::Client) {
                    client_core_gui_drawn_pass.set(Some(ctx.cumulative_pass_nr()));
                }
                let _g = rustudio_core::bench::scope("gui_draw");
                gui.topbar_chat = Some(topbar_chat);
                gui.topbar_inset = topbar_inset;
                gui.sync_roots(doc);
                if playing {
                    gui.sight_names(doc, scene, cam.pos);
                }
                gui.draw(
                    &ctx,
                    &gui_painter,
                    rustudio_engine::gui::DrawIn {
                        render_state: self.render_state.as_ref(),
                        doc,
                        cam,
                        rect: gui_rect,
                        store: assets,
                        doc_dir: doc_dir.as_deref(),
                        playing,
                        fixed_step: fixed_dt.is_some(),
                        roots: rustudio_engine::gui::Roots::View,
                    },
                );
                if let Some(v) = &device {
                    // A disc per finger while LeftAlt is held (Rustudio's own
                    // look for Studio's markers: about 46 points across).
                    let o = egui::vec2(v.safe.left, v.safe.top + mech::GUI_TOP_INSET);
                    let r = mech::TOUCH_MARKER_SIZE / 2.0;
                    for f in &fingers {
                        let c = *f + o;
                        gui_painter.circle_filled(c, r, egui::Color32::from_rgba_unmultiplied(20, 20, 24, 140));
                        gui_painter.circle_stroke(c, r - 1.5, egui::Stroke::new(3.0, egui::Color32::from_rgba_unmultiplied(220, 220, 225, 170)));
                    }
                    let to = ctx.graphics_mut(|g| g.entry(layer).next_idx());
                    ctx.graphics_mut(|g| g.entry(layer).transform_range(shapes_from, to, v.gui_transform()));
                }
                // The game's cursor image over the view. While LockCenter
                // holds the mouse (shift lock, first person) Roblox draws it
                // in the middle of the view, where its mouse is, at the
                // image's own size (MouseLockedCursor for shift lock, its
                // arrow when the game set none); the system cursor is hidden
                // then (update_game_mouse). Other grabs (a right-drag look)
                // show nothing.
                let menu = show_core_gui
                    && (play.as_ref().is_some_and(|s| s.game.menu_open)
                        || rustudio_engine::gui::share().core_menu_open);
                let locked_center = gui.pointer_override.is_some();
                let (image, at) = if locked_center {
                    (
                        play.as_ref().and_then(|s| {
                            rustudio_engine::mouse_lock::locked_icon(s.mouse_icon, s.cursor_image.as_deref())
                        }),
                        Some(rect.center()),
                    )
                } else if hide_touch_cursor {
                    // Touch-only devices have no mouse pointer; don't paint a PC
                    // `Mouse.Icon` (e.g. classic Dragger gear) at the last tap.
                    (None, None)
                } else {
                    (
                        play.as_ref()
                            .filter(|s| s.mouse_icon && game_grab.is_none() && !menu && !studio)
                            .and_then(|s| s.cursor_image.clone()),
                        ctx.input(|i| i.pointer.latest_pos()).filter(|p| rect.contains(*p)),
                    )
                };
                if let (Some(id), Some(at)) = (image, at) {
                    let drawn = gui.draw_cursor(&ctx, &painter, assets, doc_dir.as_deref(), &id, at);
                    if drawn && !locked_center {
                        ctx.set_cursor_icon(egui::CursorIcon::None);
                    } else if !drawn && locked_center {
                        // (the system cursor is hidden: an image that isn't
                        // there leaves Roblox's arrow, not nothing)
                        gui.draw_cursor(&ctx, &painter, assets, doc_dir.as_deref(), rustudio_engine::mouse_lock::LOCKED_ARROW, at);
                    }
                }
            }
        }
        let studio = self.play_game_input() && self.studio_tool_active(None);
        let touch_mode = self.touch_mode();
        let mut real_touches: Vec<(egui::TouchId, egui::TouchPhase, Pos2)> = if touch_mode {
            coalesce_touch_moves(ctx.input(|i| {
                i.events
                    .iter()
                    .filter_map(|e| match e {
                        egui::Event::Touch { id, phase, pos, .. } => Some((*id, *phase, *pos)),
                        _ => None,
                    })
                    .collect()
            }))
        } else {
            Vec::new()
        };
        // Safety net: if a browser dropped `touchend` (e.g. system gesture /
        // off-canvas lift) and egui reports zero active touches and no pointer
        // held, cleanly end any orphaned fingers so inputs can never stick.
        if touch_mode
            && real_touches.is_empty()
            && self.multi_touch.has_active()
            && ctx.input(|i| !i.any_touches() && !i.pointer.any_down())
        {
            for (tid, _, gpos) in self.multi_touch.active_fingers() {
                let win_pos = self.gui_pos_to_window(gpos);
                real_touches.push((tid, egui::TouchPhase::Cancel, win_pos));
            }
        }
        let menu_open = self.play.as_ref().is_some_and(|s| s.game.menu_open);
        // On a real touchscreen (mobile web / Android), always stay on the
        // real multi-touch path so synthetic `pointerdown` / `pointerup` events
        // that browsers (and eframe) fire synchronously before `touchstart`
        // never trigger mouse-emulated `TouchEmu` ghost fingers or double-fire
        // GUI buttons.
        let use_multi_touch = touch_mode
            && !menu_open
            && !studio
            && ((self.native_touch_mode() && !vm_active)
                || !real_touches.is_empty()
                || self.multi_touch.has_active());
        self.multi_touch_active_frame = use_multi_touch;
        self.multi_touch_frame_events.clear();
        // (The open legacy egui menu covers the game's GUIs: they get no input.
        // CoreScripts' SettingsHub is drawn by `gui` itself, so `gui.input` must run.)
        if playing && !menu_open && !rustudio_core::profiler::pixel_inspect::armed() {
            let vp_layer = resp.layer_id;
            let modal_open = ctx.memory(|m| m.top_modal_layer()).is_some()
                || egui::Popup::is_any_open(ctx)
                || ctx.data(|d| {
                    d.get_temp::<bool>(egui::Id::new("rustudio_modal_open"))
                        .unwrap_or(false)
                });
            let is_game_layer = |pos: Pos2| -> bool {
                !dock_separator_claims_point(ctx, pos)
                    && touch_targets_game_viewport(rect, vp_layer, modal_open, ctx.layer_id_at(pos), pos)
            };
            let hotbar_rects = self.native_hotbar_rects(rect);
            let took = if studio {
                // The tool has the pointer: nothing under it is hovered or pressed.
                self.gui.cancel_active_touches();
                self.gui.clear_hover();
                self.multi_touch.clear();
                self.hotbar_touch_slot.clear();
                false
            } else if use_multi_touch {
                if !vm_active {
                    self.gui.clear_pointer_hover();
                }
                let t = ctx.input(|i| i.time);
                let gpos_to_win = |gpos: Pos2| -> Pos2 {
                    match &device {
                        Some(v) => v.to_window(egui::pos2(
                            gpos.x + v.safe.left,
                            gpos.y + mech::GUI_TOP_INSET + v.safe.top,
                        )),
                        None => egui::pos2(
                            gui_rect.left() + gpos.x,
                            gui_rect.top() + gpos.y + mech::GUI_TOP_INSET,
                        ),
                    }
                };
                let resolved = self
                    .multi_touch
                    .resolve_batch(&real_touches, is_game_layer, gpos_to_win);
                let mut gui_touches = Vec::with_capacity(resolved.len());
                let mut hotbar_claimed: std::collections::HashSet<u32> =
                    std::collections::HashSet::new();
                for &(_tid, phase, pos, id) in &resolved {
                    let slot_hit = hotbar_rects.iter().position(|r| r.contains(pos));
                    let claimed_by_hotbar = match phase {
                        egui::TouchPhase::Start => {
                            if let Some(slot) = slot_hit {
                                self.hotbar_touch_slot.insert(id, (slot, pos));
                                true
                            } else {
                                false
                            }
                        }
                        egui::TouchPhase::Move => {
                            if let Some(entry) = self.hotbar_touch_slot.get_mut(&id) {
                                entry.1 = pos;
                                true
                            } else {
                                false
                            }
                        }
                        egui::TouchPhase::End => {
                            if let Some((start_slot, _)) = self.hotbar_touch_slot.remove(&id) {
                                if slot_hit == Some(start_slot) {
                                    self.pending_hotbar_touch_slots.push(start_slot);
                                } else if let Some(end_slot) = slot_hit {
                                    self.pending_hotbar_slot_moves.push((start_slot, end_slot));
                                }
                                true
                            } else {
                                false
                            }
                        }
                        egui::TouchPhase::Cancel => self.hotbar_touch_slot.remove(&id).is_some(),
                    };
                    if claimed_by_hotbar {
                        hotbar_claimed.insert(id);
                    } else {
                        let phase_u8 = match phase {
                            egui::TouchPhase::Start => 0u8,
                            egui::TouchPhase::Move => 1u8,
                            egui::TouchPhase::End | egui::TouchPhase::Cancel => 2u8,
                        };
                        gui_touches.push((id, phase_u8, pos));
                    }
                }
                let gui_hits = self.gui.input_touches(&ctx, gui_rect, &gui_touches);
                let mut hit_by_id: std::collections::HashMap<u32, bool> =
                    std::collections::HashMap::with_capacity(gui_hits.len() + hotbar_claimed.len());
                let mut any_took = !hotbar_claimed.is_empty();
                for (id, hit) in gui_hits {
                    hit_by_id.insert(id, hit);
                    any_took |= hit;
                }
                for id in hotbar_claimed {
                    hit_by_id.insert(id, true);
                }
                for (tid, phase, win_pos, id) in resolved {
                    let xy = self.view_xy(win_pos);
                    let gpos = egui::pos2(xy[0], xy[1] - mech::GUI_TOP_INSET);
                    let events = self.multi_touch.feed_with_id(tid, phase, gpos, t, id);
                    let mut ended_gpe: Option<bool> = None;
                    for e in events {
                        use crate::touch::TouchEvent as T;
                        let gpe = match &e {
                            T::Began { id: eid, .. } => {
                                let hit = hit_by_id.get(eid).copied().unwrap_or(false);
                                self.touch_gpe.insert(*eid, hit);
                                self.input_flip = crate::game::InputFlip::None;
                                hit
                            }
                            T::Moved { id: eid, .. } => {
                                self.touch_gpe.get(eid).copied().unwrap_or(false)
                            }
                            T::Ended { id: eid, .. } => {
                                let was = self.touch_gpe.remove(eid).unwrap_or(false);
                                ended_gpe = Some(was);
                                was
                            }
                            _ => ended_gpe
                                .or_else(|| self.touch_gpe.get(&id).copied())
                                .unwrap_or_else(|| hit_by_id.get(&id).copied().unwrap_or(false)),
                        };
                        self.multi_touch_frame_events.push((e, gpe));
                    }
                }
                for (id, e) in self.multi_touch.tick(t) {
                    let gpe = self.touch_gpe.get(&id).copied().unwrap_or(false);
                    self.multi_touch_frame_events.push((e, gpe));
                }
                let has_touch_edge = real_touches.iter().any(|(_, ph, _)| {
                    matches!(
                        ph,
                        egui::TouchPhase::Start | egui::TouchPhase::End | egui::TouchPhase::Cancel
                    )
                });
                if vm_active
                    && !has_touch_edge
                    && !rustudio_engine::mouse_lock::virtual_mouse_frame_buttons().is_empty()
                {
                    any_took |= self.gui.input(&ctx, &resp, gui_rect);
                }
                any_took
            } else {
                let over_hotbar = resp
                    .hover_pos()
                    .or_else(|| ctx.input(|i| i.pointer.interact_pos()))
                    .is_some_and(|p| hotbar_rects.iter().any(|r| r.contains(p)));
                self.gui.input(&ctx, &resp, gui_rect) || over_hotbar
            };
            if !studio && self.gui.wheel_sunk() {
                if let Some(s) = self.play.as_mut() {
                    s.wheel_processed = true;
                }
            }
            if !self.gui.keyboard(&ctx, &self.doc) {
                self.gui.navigate(&ctx, &self.doc);
            }
            took
        } else {
            if menu_open {
                self.gui.cancel_active_touches();
                self.gui.clear_hover();
                self.multi_touch.clear();
                self.hotbar_touch_slot.clear();
                self.pending_hotbar_touch_slots.clear();
                self.pending_hotbar_slot_moves.clear();
                self.hotbar_mouse_drag = None;
            }
            false
        }
    }

    /// True when widget ViewportFrame scene entries or GPU targets are live
    /// and need cleanup if all previews disappear while the place tab is hidden.
    pub fn has_widget_vf_state(&self) -> bool {
        self.vf_scene.has_viewport_frames()
            || self.renderer.as_ref().is_some_and(|r| r.has_vf_targets())
    }

    /// Draw only the visible plugin previews when there is no world pass.
    /// Keep the world's draw cache, terrain and GUI out of this update.
    pub fn render_widget_viewport_frames(&mut self, requests: &std::collections::HashMap<Ref, Request>) {
        let roots = requests.keys().copied().collect();
        self.vf_scene.set_viewport_frames(&self.doc, &roots);
        self.vf_scene.sync(&mut self.doc);
        if self.renderer.is_none() {
            return;
        }
        rustudio_render::render_thread::wait();
        self.sync_viewport_frame_draws(&[]);
        if let (Some(r), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref()) {
            r.reset_material_uploads();
            r.render_viewport_frames(rs, requests);
        }
    }

    pub fn render_viewport_frames(&mut self, extra: &std::collections::HashMap<Ref, Request>) {
        // ViewportFrames the GUI drew: their parts through this renderer
        // (vf_render.rs), before the world GUI pass and egui composite them.
        if let (Some(r), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref()) {
            let _g = rustudio_core::bench::scope("vf_render");
            let mut reqs = self.gui.vf_requests(&self.doc);
            reqs.extend(extra.iter().map(|(k, v)| (*k, *v)));
            r.render_viewport_frames(rs, &reqs);
            self.gui.set_vf_textures(|vf| r.vf_texture(vf));
        }
    }

    /// Collects all 3D viewport adornments for the current frame into
    /// `self.frame_adorn`: editor/collaborator gizmos in `extra_adorn` plus
    /// depth-tested Workspace, CoreGui, and PlayerGui adornments
    /// (`SelectionBox`, `SelectionSphere`, `SurfaceSelection`,
    /// `HandleAdornment`) synced from `self.doc`.
    fn collect_viewport_adornments_into(&mut self) {
        self.gui.sync_roots(&mut self.doc);
        self.frame_adorn.clear();
        self.frame_adorn.extend_from_slice(&self.extra_adorn);
        self.frame_adorn
            .extend(self.gui.collect_depth_tested_adornments(&self.doc, self.cam.pos));
    }

    /// Collects the frame's viewport adornments and returns them, borrowing
    /// `self.frame_adorn` so no per-call allocation occurs beyond the buffer's growth.
    pub fn collect_viewport_adornments(&mut self) -> &[rustudio_render::adorn::AdornDraw] {
        self.collect_viewport_adornments_into();
        &self.frame_adorn
    }

    /// Collects depth-tested 3D adornments (`SelectionBox`, `SelectionSphere`,
    /// `SurfaceSelection`, `HandleAdornment`) from Client window `idx`'s
    /// document (`win.doc`) into `win.frame_adorn`, syncing `win.gui` roots
    /// first so Workspace, CoreGui, and LocalPlayer's PlayerGui adornments
    /// are all included.
    pub(crate) fn collect_client_window_adornments(&mut self, idx: usize) {
        if let Some(win) = self.play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) {
            win.gui.sync_roots(&mut win.doc);
            win.frame_adorn.clear();
            win.frame_adorn
                .extend(win.gui.collect_depth_tested_adornments(&win.doc, win.cam.pos));
        }
    }

    pub fn finish_view_gui(&mut self, ctx: &egui::Context, rect: Rect, dt: f32) {
        let has_pending = self.renderer.as_ref().is_some_and(|r| r.has_pending_frame());
        let step_dt = self.fixed_dt.unwrap_or(dt);
        // SurfaceGuis / BillboardGuis behind the world stay behind it (round 23).
        if has_pending {
            let ff = self.forcefield_draws();
            if !ff.is_empty() {
                self.forcefield_clock += step_dt.clamp(0.0, 0.1);
                ctx.request_repaint();
            }
            let mut hl = self.highlight_draws();
            let place_highlights = hl.len();
            if !self.extra_highlights.is_empty() {
                let room = rustudio_render::highlight::MAX.saturating_sub(hl.len());
                hl.extend(self.extra_highlights.iter().take(room).cloned());
            }
            if self.renderer.is_some() && self.render_state.is_some() {
                let _g = rustudio_core::bench::scope("gui_world_pass");
                if let (Some(r), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref()) {
                    // The same tone curve rule as the 3D view (lighting::tone_curve_on).
                    let curve = rustudio_render::lighting::tone_curve_on(&self.doc).then_some(mech::TONE_CURVE_DEFAULT);
                    r.draw_world_gui(rs, ctx.font_texture_update(), &self.gui.world_batches, curve);
                    // ForceField energy bubbles in linear HDR before post-processing (forcefield.rs).
                    r.draw_forcefields(
                        rs,
                        &ff,
                        self.cam.pos,
                        self.cam.right(),
                        self.cam.up(),
                        mech::NEAR,
                        self.forcefield_clock,
                    );
                    // Post chain, always-on-top adornments, and highlights combined
                    // into a single post encoder and render-thread submission.
                    #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
                    crate::reshade::Effects::point(ctx, rect, r);
                    r.finish_frame_with_overlays(rs, &self.frame_adorn, &hl, place_highlights);
                    if r.effects_need_repaint() {
                        ctx.request_repaint();
                    }
                }
            }
        }
        if let Some(s) = self
            .play
            .as_mut()
            .filter(|s| s.showing == rustudio_engine::runtime::Side::Client)
        {
            s.game.gui_events.append(&mut self.gui.events);
            // (handed over incrementally only for roots whose boxes changed)
            if let Some(delta) = self.gui.take_layout_delta() {
                s.game.gui_layout_delta.merge(delta);
            }
        } else {
            self.gui.events.clear();
        }

    }
}

impl LightingState {
    /// The skybox faces are still downloading or loading (the sky light in
    /// use is the previous one's until they arrive).
    pub fn sky_pending(&self) -> bool {
        self.sky_failed || self.sky_job.is_some()
    }

    /// Rebuild the light grid next frame, whatever the time since the last.
    pub fn refresh_lightgrid_now(&mut self) {
        self.lightgrid_dirty = true;
        self.lightgrid_at = None;
    }

    /// Parts or terrain changed since the light grid on the GPU was built.
    pub fn lightgrid_pending(&self) -> bool {
        self.lightgrid_dirty
            || self.lightgrid_moves
            || self.lightgrid_job.is_some()
            || self.lightgrid_local_dirty
            || self.lightgrid_local_job.is_some()
    }

    /// How long until the next light grid update or worker completion needs a
    /// frame (so releasing a dragged part never leaves a stale voxel shadow
    /// frozen on screen until the next mouse move).
    pub fn lightgrid_repaint_delay(&self, is_playing: bool) -> Option<std::time::Duration> {
        if self.lightgrid_job.is_some()
            || self.lightgrid_local_job.is_some()
            || self.lightocc_job.is_some()
        {
            return Some(std::time::Duration::ZERO);
        }
        let since = self
            .lightgrid_at
            .map(|t| rustudio_core::sim_clock::since(t).as_secs_f32())
            .unwrap_or(f32::INFINITY);
        let mut wait_s: Option<f32> = None;
        let mut want = |rem: f32| {
            let r = rem.max(0.0);
            wait_s = Some(match wait_s {
                Some(cur) => cur.min(r),
                None => r,
            });
        };
        if self.lightgrid_dirty {
            let cadence = if cfg!(target_arch = "wasm32") && self.lightgrid_shown.is_some() {
                6.0
            } else if !is_playing && self.lightgrid_shown.is_some() {
                0.016
            } else {
                mech::LIGHTGRID_REFRESH_S
            };
            want(cadence - since);
        }
        if self.lightgrid_moves && !cfg!(target_arch = "wasm32") {
            want(mech::LIGHTGRID_MOVES_REFRESH_S - since);
        }
        if self.lightgrid_local_dirty {
            let local_since = self
                .lightgrid_local_at
                .map(|t| rustudio_core::sim_clock::since(t).as_secs_f32())
                .unwrap_or(f32::INFINITY);
            let cadence = if cfg!(target_arch = "wasm32") { 0.25 } else { 0.0 };
            want(cadence - local_since);
        }
        if self.lightocc_dirty {
            let occ_since = self
                .lightocc_at
                .map(|t| rustudio_core::sim_clock::since(t).as_secs_f32())
                .unwrap_or(f32::INFINITY);
            let cadence = if cfg!(target_arch = "wasm32") {
                4.0
            } else if !is_playing {
                0.05
            } else {
                mech::LIGHTOCC_REFRESH_S
            };
            want(cadence - occ_since);
        }
        wait_s.map(std::time::Duration::from_secs_f32)
    }

}

/// Effective native DPR cap for the 3D scene target on mobile platforms.
/// Keeps all egui UI, HUD, and text crisp at native DPR while capping the
/// 3D HDR/depth/postfx framebuffer size so high-DPI 3x displays don't spend
/// 3x fillrate and ~130–240 MiB of unified VRAM.
pub(crate) fn mobile_render_dpr_cap() -> Option<f32> {
    #[cfg(target_arch = "wasm32")]
    if rustudio_core::rustudio_settings::mobile_ui() {
        return Some(1.25);
    }
    #[cfg(any(target_os = "ios", target_os = "android"))]
    {
        return combine_render_dpr_cap(Some(1.75), rustudio_core::thermal::render_dpr_cap());
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    None
}

pub(crate) fn combine_render_dpr_cap(base_cap: Option<f32>, thermal_cap: Option<f32>) -> Option<f32> {
    match (base_cap, thermal_cap) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// Scales egui's `pixels_per_point` (= `native_ppp * zoom_factor`) so that the
/// 3D scene framebuffer is capped against `native_ppp` rather than zoomed UI
/// points. Because `rect` is in zoomed points (`phys_size / ppp`), capping
/// `ppp` directly would inflate the 3D resolution by `1 / zoom_factor` when
/// UI zoom is < 1.0 (e.g. `zoom = 0.8` inflated a 3x iPhone from 1621×749 to
/// 2026×936, +57% pixels).
/// Combines the mobile native-DPR ceiling with the user's `3D resolution`
/// setting (`0.25..=1.0`) without compounding them into double-downscaled
/// pixels: on high-DPI mobile screens where `mobile_render_dpr_cap()` already
/// scales native pixels down (e.g. `1.25 / 2.55 = 0.49`), choosing `50%`
/// resolution stays at `0.49` instead of multiplying to `0.245`.
pub(crate) fn effective_render_ppp(
    ppp: f32,
    native_ppp: f32,
    max_native_dpr: Option<f32>,
    res_scale: f32,
) -> f32 {
    let res_scale = res_scale.clamp(0.25, 1.0);
    let cap_scale = match max_native_dpr {
        Some(cap) if native_ppp > cap && native_ppp > 0.0 => cap / native_ppp,
        _ => 1.0,
    };
    ppp * cap_scale.min(res_scale)
}

pub(crate) fn capped_render_ppp(ppp: f32, native_ppp: f32, max_native_dpr: Option<f32>) -> f32 {
    effective_render_ppp(ppp, native_ppp, max_native_dpr, 1.0)
}

/// Lighting the viewport keeps between frames.
#[derive(Default)]
pub struct LightingState {
    pub lights: rustudio_render::lighting::LightCache,
    /// Skybox face ids in use ("" = none yet) and whether one failed to load.
    sky_key: String,
    sky_failed: bool,
    /// The sky being prepared on a worker (for that face key).
    sky_job: Option<(String, std::sync::mpsc::Receiver<Option<PreparedSky>>)>,
    /// The current key's faces before SkyboxOrientation turns them, and the
    /// orientation of the sky on the GPU: a script turning the Sky a little
    /// every frame (a day-cycle script) re-turns these on a worker, one job
    /// at a time and at most every SKY_TURN_EVERY_S, instead of reading,
    /// decoding and prefiltering the whole sky again per frame (that started
    /// a ~0.3 s worker thread per frame and starved the whole process).
    sky_base: Option<std::sync::Arc<SkyFaces>>,
    sky_orient: Vec3,
    sky_turned_at: Option<rustudio_core::time::Instant>,
    /// Studio's studs.dds was loaded onto the renderer, and the last
    /// `(studio_vfs::generation(), studio_content::generation())` probed while
    /// still waiting for background Studio content installation.
    studs_loaded: bool,
    studs_tried_gen: Option<(u64, u64)>,
    /// Light grid (lightgrid.rs): where it is (chunks, Studio's camera
    /// follow), the grid last asked for (first voxel, document) and the one
    /// on the GPU, last rebuild, parts or terrain changed since, the
    /// terrain's occupancy for the current place of the grid, and the
    /// worker filling the next.
    lightgrid_place: Option<[i32; 3]>,
    lightgrid_key: Option<([i32; 3], u64)>,
    lightgrid_sun: [i32; 3],
    lightgrid_shown: Option<[i32; 3]>,
    lightgrid_at: Option<rustudio_core::time::Instant>,
    lightgrid_dirty: bool,
    /// Only parts moved since (refreshed every LIGHTGRID_MOVES_REFRESH_S).
    lightgrid_moves: bool,
    /// Hull bounds per mesh id and CollisionFidelity at unit size, with a
    /// precomputed content hash so `lg_inputs` avoids hashing every hull box
    /// and `lg_gather` avoids per-part String / Vec allocations on the main thread.
    lightgrid_hull_boxes: rustc_hash::FxHashMap<String, Vec<(u32, std::sync::Arc<[(Vec3, Vec3)]>, u64)>>,
    /// Each mesh part's CollisionFidelity as the gather last read it: a
    /// property read by name for every mesh part took most of a gather
    /// (~3 ms of a frame every few hundred ms in a 7k-part lobby).
    /// Dropped for a part the scene re-reads (any change of CollisionFidelity
    /// does that: `scene::non_visual_part_prop` leaves it out) or removes.
    lightgrid_fids: rustc_hash::FxHashMap<Ref, u32>,
    lightgrid_terrain: Option<([i32; 3], Option<std::sync::Arc<Vec<u8>>>)>,
    /// The last full build's inputs (its key and terrain plane), to skip a
    /// rebuild that would come out the same.
    lightgrid_inputs: Option<((u64, u64, usize), Option<std::sync::Arc<Vec<u8>>>)>,
    /// Reusable scratch buffer for BVH-gathered part indices in `sync_lightgrid`.
    lightgrid_gather_scratch: Vec<usize>,
    lightgrid_lights: Vec<rustudio_render::render::LightRaw>,
    #[allow(clippy::type_complexity)]
    lightgrid_job: Option<std::sync::mpsc::Receiver<(rustudio_render::lightgrid::GridBuild, Option<rustudio_render::lightgrid_gpu::GridUpload>, f64, Vec<((String, u32), std::sync::Arc<[(Vec3, Vec3)]>, u64)>, bool)>>,
    /// The last full build's state (lightgrid::GridState): the next build
    /// redoes only what changed parts touch.
    lightgrid_state: Option<rustudio_render::lightgrid::GridState>,
    /// The shown grid's voxels and its local channel as kept
    /// (lightgrid::LocalLights): a change of lights alone (a muzzle flash's
    /// PointLight flicked on for 35 ms, moving with the camera) re-lights
    /// just the boxes of the lights that changed, in the same frame, as
    /// Studio's grid shows it within a frame or two; a rebuild of the whole
    /// channel (throttled full builds, then ~30 ms re-lights on a worker)
    /// showed a flash late, kept it lit after it was off and skipped shots.
    /// `lightgrid_local_dirty`: the lights changed since `lightgrid_locals`
    /// last caught up; `lightgrid_local_job`: a whole re-light on a worker
    /// (when the lights that changed reach more than
    /// LIGHTGRID_LOCAL_PATCH_MAX voxels).
    lightgrid_occ: Option<std::sync::Arc<rustudio_render::lightgrid::Occupancy>>,
    lightgrid_locals: Option<rustudio_render::lightgrid::LocalLights>,
    lightgrid_local_dirty: bool,
    lightgrid_local_at: Option<rustudio_core::time::Instant>,
    #[allow(clippy::type_complexity)]
    lightgrid_local_job: Option<std::sync::mpsc::Receiver<(rustudio_render::lightgrid::LocalLights, Option<rustudio_render::lightgrid_gpu::GridUpload>, f64)>>,
    /// Parts blocking local lights (lightocc.rs): the grid last asked for
    /// (first voxel, studs per voxel, document) and the one on the GPU,
    /// last rebuild, parts changed since, and the worker filling the next.
    lightocc_origin: Option<([i32; 3], f32, u64)>,
    lightocc_shown: Option<([i32; 3], f32)>,
    lightocc_at: Option<rustudio_core::time::Instant>,
    lightocc_dirty: bool,
    lightocc_job: Option<std::sync::mpsc::Receiver<rustudio_render::lightocc::OccGrid>>,
    /// Lights drawn last frame (for the self-test and bench).
    pub drawn_lights: usize,
    /// Skybox irradiance per axis (+X, −X, +Y, −Y, +Z, −Z).
    pub sky_irr: [Vec3; 6],
    /// Studio's indoor environment (textures/sky/indoor512): its irradiance
    /// per axis, and whether its faces were looked for.
    pub indoor_irr: [Vec3; 6],
    indoor_tried: bool,
    /// The light particles, beams and trails take (round 26, effects.rs):
    /// this frame's terms, local lights, roof map and light grid.
    pub fx: rustudio_render::effects::SceneLight,
}

impl LightingState {
    /// Clears per-place skybox, lightgrid, and light caches when switching
    /// places while keeping one-time studio asset probes (`studs.dds` and
    /// `indoor512` irradiance) that stay resident on `Renderer`.
    pub(crate) fn reset_for_new_place(&mut self) {
        let studs_loaded = self.studs_loaded;
        let studs_tried_gen = self.studs_tried_gen;
        let indoor_tried = self.indoor_tried;
        let indoor_irr = self.indoor_irr;
        *self = Self::default();
        self.studs_loaded = studs_loaded;
        self.studs_tried_gen = studs_tried_gen;
        self.indoor_tried = indoor_tried;
        self.indoor_irr = indoor_irr;
    }

    /// Updates document-id keys and remaps per-part lightgrid fidelity entries
    /// across a seamless Edit ↔ Server ↔ Client rekey without triggering a full
    /// from-scratch lightgrid/lightocc rebuild.
    pub(crate) fn rekey_doc(
        &mut self,
        new_doc_id: u64,
        surviving: &rustc_hash::FxHashMap<Ref, Ref>,
        scene_dirty: bool,
        scene_moved: bool,
    ) {
        if let Some((_, doc_id)) = self.lightgrid_key.as_mut() {
            *doc_id = new_doc_id;
        }
        if let Some((_, _, doc_id)) = self.lightocc_origin.as_mut() {
            *doc_id = new_doc_id;
        }
        if !self.lightgrid_fids.is_empty() {
            let old = std::mem::take(&mut self.lightgrid_fids);
            self.lightgrid_fids.reserve(old.len());
            for (k, v) in old {
                if let Some(&nk) = surviving.get(&k) {
                    self.lightgrid_fids.insert(nk, v);
                }
            }
        }
        if scene_dirty {
            self.lightgrid_dirty = true;
            self.lightocc_dirty = true;
        } else if scene_moved {
            self.lightgrid_moves = true;
            self.lightocc_dirty = true;
        }
    }
}

impl Game {
    /// Seamlessly transitions the viewport's `Scene`, `Renderer`, `DrawCache`,
    /// `LightCache`, `Effects`, lightgrid, and terrain from `old_doc` to the
    /// already-installed `self.doc` using `rekey_map` (`old_ref -> new_ref`).
    ///
    /// When `keep_old` is false, `old_doc` is dropped asynchronously off the
    /// main thread via `egui_wgpu::prewarm::drop_later`. When `keep_old` is
    /// true, `old_doc` is returned so the caller can retain it (e.g. as
    /// `PlaySession::saved_doc`).
    pub(crate) fn apply_rekeyed_document(
        &mut self,
        old_doc: rustudio_core::doc::Document,
        rekey_map: Option<rustc_hash::FxHashMap<Ref, Ref>>,
        keep_old: bool,
        host: &mut dyn crate::game::GameHost,
    ) -> Option<rustudio_core::doc::Document> {
        let _p = rustudio_core::bench::scope("scene_rekey");
        let rekeyed = if let Some(map) = rekey_map.as_ref() {
            if let Some(res) = self.scene.rekey_and_diff(&old_doc, &mut self.doc, map) {
                self.draw_cache.rekey(&res.surviving, map, self.renderer.as_deref_mut());
                rustudio_render::skin::rekey_parts(map);
                if let Some(rend) = self.renderer.as_mut() {
                    rend.rekey_items(&res.surviving);
                }
                self.lighting.lights.rekey(&mut self.doc, map, res.lights);
                self.effects.rekey(&mut self.doc, map, res.effects);
                let scene_dirty = res.removed_any || res.changed_any;
                let scene_moved = res.moved_any;
                self.lighting.rekey_doc(self.doc.id, &res.surviving, scene_dirty, scene_moved);
                // Keep resident GPU terrain chunks when Terrain survived unchanged.
                if let Some((doc_id, terrain_ref, _)) = self.terrain_drawn.as_mut() {
                    if *doc_id == old_doc.id {
                        if let Some(&new_t) = map.get(terrain_ref) {
                            let same_grid = old_doc
                                .dom
                                .get_by_ref(*terrain_ref)
                                .zip(self.doc.dom.get_by_ref(new_t))
                                .is_some_and(|(a, b)| a.properties.ptr_eq(&b.properties));
                            *doc_id = self.doc.id;
                            *terrain_ref = new_t;
                            if !same_grid {
                                self.scene.terrain_dirty = true;
                            }
                        } else {
                            self.scene.terrain_dirty = true;
                        }
                    }
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        if !rekeyed {
            self.scene = Default::default();
        }
        host.document_changed(&self.doc);
        if keep_old {
            Some(old_doc)
        } else {
            egui_wgpu::prewarm::drop_later(old_doc);
            None
        }
    }
}

impl Game {
    /// Studio's indoor environment cube (PrefilteredEnvIndoorTexture) and its
    /// irradiance (AmbientCube[6..11] before EnvironmentDiffuseScale), from
    /// PlatformContent textures/sky/indoor512_*.tex, once. Same face order and
    /// mirroring as the skybox (sync_sky).
    fn sync_indoor(&mut self) {
        if self.lighting.indoor_tried {
            return;
        }
        let (Some(renderer), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref()) else {
            return;
        };
        self.lighting.indoor_tried = true;
        let mut imgs = Vec::new();
        for f in ["bk", "dn", "ft", "lf", "rt", "up"] {
            let id = format!("{}{f}.tex", mech::ENV_INDOOR_FACES);
            let Some(img) = rustudio_core::assets::read_local_bytes(&id, None)
                .and_then(|b| rustudio_core::texture::decode(&b).ok())
            else {
                return;
            };
            imgs.push(img);
        }
        let max_indoor = if cfg!(target_arch = "wasm32") { 128 } else { 2048 };
        let size = imgs.iter().map(|i| i.width.min(i.height)).min().unwrap_or(1).clamp(1, max_indoor);
        let fit = |img: &rustudio_core::texture::Rgba| -> Vec<u8> {
            if img.width == size && img.height == size {
                return img.pixels.clone();
            }
            let Some(src) = image::RgbaImage::from_raw(img.width, img.height, img.pixels.clone()) else {
                return vec![0; (size * size * 4) as usize];
            };
            image::imageops::resize(&src, size, size, image::imageops::FilterType::Triangle).into_raw()
        };
        let flip = |mut px: Vec<u8>| -> Vec<u8> {
            let s = size as usize;
            for row in px.chunks_mut(s * 4) {
                for x in 0..s / 2 {
                    for c in 0..4 {
                        row.swap(x * 4 + c, (s - 1 - x) * 4 + c);
                    }
                }
            }
            px
        };
        let cube = [
            flip(fit(&imgs[3])),
            flip(fit(&imgs[4])),
            flip(fit(&imgs[5])),
            flip(fit(&imgs[1])),
            flip(fit(&imgs[0])),
            flip(fit(&imgs[2])),
        ];
        renderer.set_indoor(&rs.device, &rs.queue, size, &cube);
        self.lighting.indoor_irr = rustudio_render::lighting::sky_irradiance(&cube, size);
    }

    /// The skybox: the Sky's six faces (or Studio's default sky), uploaded
    /// when they change.
    fn sync_sky(&mut self) {
        // A prepared sky from the worker (decode, resize, flips and the
        // irradiance took ~145 ms on the main thread when Place A swapped skies).
        if let Some((key, rx)) = &self.lighting.sky_job {
            match rustudio_core::sim_clock::job_recv(rx) {
                Ok(done) => {
                    let key = key.clone();
                    self.lighting.sky_job = None;
                    if key == self.lighting.sky_key {
                        let done = done.map(|(base, orient, sky)| {
                            self.lighting.sky_base = Some(base);
                            self.lighting.sky_orient = orient;
                            sky
                        });
                        self.apply_sky(done);
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.lighting.sky_job = None,
            }
        }
        let faces = rustudio_render::lighting::sky_faces(&self.doc);
        let orient = rustudio_render::lighting::sky_orientation(&self.doc);
        // Whether scripts run is part of the key: a local sky loaded in Edit
        // isn't place content in Play (assets::place_content_allowed).
        let key = format!("{}|{}", faces.join("|"), rustudio_core::assets::scripts_running());
        if key == self.lighting.sky_key && !self.lighting.sky_failed {
            // The same faces turned: turn the prepared ones again.
            let st = &mut self.lighting;
            if let Some(base) = st.sky_base.clone().filter(|_| {
                sky_turn_due(st.sky_orient, orient, st.sky_job.is_some(), st.sky_turned_at.map(rustudio_core::sim_clock::since))
            }) {
                st.sky_turned_at = Some(rustudio_core::sim_clock::now());
                let (tx, rx) = std::sync::mpsc::channel();
                let _ = rustudio_core::task::spawn_named("sky-turn", move || {
                    let sky = turn_sky(&base, orient);
                    let _ = tx.send(Some((base, orient, sky)));
                });
                st.sky_job = Some((key, rx));
            }
            return;
        }
        let doc_dir = self
            .doc
            .path
            .as_ref()
            .and_then(|p| p.parent())
            .map(|p| p.to_path_buf());
        // Every face's bytes first: queue all 6 downloads in parallel and wait
        // until none are pending before decoding.
        let mut bytes = Vec::new();
        let mut pending = false;
        for id in &faces {
            match self.assets.content(id, doc_dir.as_deref()) {
                rustudio_core::assets::Fetch::Ready(b) => bytes.push(b),
                rustudio_core::assets::Fetch::Pending => pending = true,
                rustudio_core::assets::Fetch::Unavailable(_) => {}
            }
        }
        if pending {
            self.lighting.sky_failed = true;
            return;
        }
        self.lighting.sky_key = key.clone();
        self.lighting.sky_failed = false;
        self.lighting.sky_base = None;
        self.lighting.sky_turned_at = Some(rustudio_core::sim_clock::now());
        if bytes.len() != 6 {
            self.lighting.sky_job = None;
            self.apply_sky(None);
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = rustudio_core::task::spawn_named("sky-prepare", move || {
            let _ = tx.send(prepare_sky(&bytes, orient));
        });
        self.lighting.sky_job = Some((key, rx));
    }

    /// Puts a prepared sky (or, with None, the gradient sky) on the GPU.
    fn apply_sky(&mut self, sky: Option<(u32, Vec<u8>, [Vec3; 6])>) {
        let (Some(renderer), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref())
        else {
            return;
        };
        let Some((size, cube, irr)) = sky else {
            renderer.set_sky(&rs.device, &rs.queue, 0, None);
            // The gradient sky: its colours, squared.
            let top = rustudio_render::lighting::sq(mech::SKY_GRADIENT_TOP);
            let hor = rustudio_render::lighting::sq(mech::SKY_GRADIENT_HORIZON);
            let side = (top + hor) * 0.5;
            self.lighting.sky_irr = [side, side, top, hor * 0.5, side, side];
            return;
        };
        renderer.set_sky(&rs.device, &rs.queue, size, Some(&cube));
        self.lighting.sky_irr = irr;
        let up = self.lighting.sky_irr[2];
        self.info(format!(
            "Sky: {size}px faces, light from above {:.3} {:.3} {:.3}",
            up.x, up.y, up.z
        ));
    }

    /// Keeps Studio's light grid (lightgrid.rs) around the camera: it moves
    /// as Studio's does (a chunk of hysteresis), and is rebuilt when it
    /// moved or parts / terrain changed (at most every LIGHTGRID_REFRESH_S):
    /// the parts in it and the terrain are gathered here, voxelized and lit
    /// on a worker, and uploaded when done; the GPU keeps the last one (with
    /// its own origin) meanwhile. Returns its globals entry (w 0 = none yet).
    fn sync_lightgrid(&mut self, lights: &[rustudio_render::render::LightRaw], sun: Vec3, shadows: bool, voxel_lights: bool) -> [f32; 4] {
        // Realistic parts use tiled lights, but lit beams sample the voxel
        // volume. Effects are submitted after lighting, so a newly visible
        // beam requests local patches on the next frame.
        let lights = if voxel_lights || self.effects.has_lit_beams() || rustudio_render::lighting::soft_style(&self.doc) { lights } else { &[] };
        let st = &mut self.lighting;
        if bytemuck::cast_slice::<_, u8>(&st.lightgrid_lights) != bytemuck::cast_slice::<_, u8>(lights) {
            st.lightgrid_lights = lights.to_vec();
            // With the voxels at hand only the local channel needs redoing
            // (a full build running brings its own lights; the ones after
            // are caught up when it lands).
            if st.lightgrid_occ.is_some() || st.lightgrid_job.is_some() {
                st.lightgrid_local_dirty = true;
            } else {
                st.lightgrid_dirty = true;
            }
        }
        if let Some(rx) = &st.lightgrid_local_job {
            match rx.try_recv() {
                Ok((locals, upload, ms)) => {
                    // (the worker's own time, in the bench as a call per job)
                    rustudio_core::bench::add("lightgrid_local_job", ms, 1);
                    // (no full build starts while this runs, so the grid it
                    // re-lit is still the one shown; if not, rebuild)
                    if st.lightgrid_shown == Some(locals.origin) {
                        if let (Some(renderer), Some(up)) = (self.renderer.as_mut(), upload) {
                            renderer.upload_lightgrid(up);
                        }
                        st.lightgrid_local_dirty = !locals.matches_lights(&st.lightgrid_lights);
                        st.lightgrid_locals = Some(locals);
                    } else {
                        st.lightgrid_dirty = true;
                    }
                    st.lightgrid_local_job = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    st.lightgrid_local_job = None;
                    st.lightgrid_dirty = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &st.lightgrid_job {
            match rustudio_core::sim_clock::job_recv(rx) {
                Ok((build, upload, ms, learnt, pending)) => {
                    // (the upload was made ready on the job's thread: taking
                    // it here only queues copies for the next frame)
                    let _apply = rustudio_core::bench::scope("lt_grid_apply");
                    rustudio_core::bench::add("lightgrid_job", ms, 1);
                    // (hulls the job worked out; one still computing on the
                    // physics workers asks for another build later)
                    for ((id, fid), unit, hash) in learnt {
                        let entry = st.lightgrid_hull_boxes.entry(id).or_default();
                        if let Some(slot) = entry.iter_mut().find(|(f, _, _)| *f == fid) {
                            slot.1 = unit;
                            slot.2 = hash;
                        } else {
                            entry.push((fid, unit, hash));
                        }
                    }
                    if pending {
                        st.lightgrid_dirty = true;
                    }
                    rustudio_core::bench::add(if build.incremental { "lightgrid_job_incremental" } else { "lightgrid_job_full" }, 0.0, 1);
                    let rustudio_render::lightgrid::GridBuild { grid, occ, locals, state, .. } = build;
                    st.lightgrid_occ = Some(occ);
                    st.lightgrid_state = Some(state);
                    if let Ok(points) = std::env::var("RUSTUDIO_LIGHTGRID_DEBUG") {
                        for point in points.split(';') {
                            let p: Vec<f32> = point.split(',').filter_map(|x| x.parse().ok()).collect();
                            if p.len() != 3 { continue; }
                            let pos = Vec3::new(p[0], p[1], p[2]);
                            let v = (pos * 0.25).floor().as_ivec3().to_array();
                            eprintln!("LIGHTGRID camera={:?} origin={:?} pos={:?} sky={:?}", self.cam.pos, grid.origin, pos, grid.sky_at(v));
                        }
                    }
                    if let (Some(renderer), Some(up)) = (self.renderer.as_mut(), upload) {
                        renderer.upload_lightgrid(up);
                        st.lightgrid_shown = Some(grid.origin);
                        // (the last grid's bytes are let go on the drop thread)
                        if let Some(old) = st.fx.grid.replace(std::sync::Arc::new(grid)) {
                            egui_wgpu::prewarm::drop_later(old);
                        }
                        st.lightgrid_local_dirty = !locals.matches_lights(&st.lightgrid_lights);
                        st.lightgrid_locals = Some(locals);
                    }
                    st.lightgrid_job = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    st.lightgrid_job = None;
                    st.lightgrid_state = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        // Anchor the 3D lightgrid over scene geometry instead of flying it into
        // empty sky when the camera zooms high above (or below) the world: keep
        // `cam.pos` unchanged when inside the world's vertical span, and clamp
        // `y` to `[world_min_y, world_max_y]` (projecting XZ along the view ray
        // toward the looked-at surface) when outside so Soft local lights stay
        // lit -comparable zoom distances.
        let mut anchor = self.cam.pos;
        let (mut wy_min, mut wy_max) = self
            .scene
            .world_y_bounds()
            .unwrap_or((f32::INFINITY, f32::NEG_INFINITY));
        for l in &st.lightgrid_lights {
            let r = l.pos_range[3].max(0.0);
            wy_min = wy_min.min(l.pos_range[1] - r);
            wy_max = wy_max.max(l.pos_range[1] + r);
        }
        if wy_min <= wy_max {
            let clamped_y = anchor.y.clamp(wy_min, wy_max);
            if (clamped_y - anchor.y).abs() > 1e-3 {
                let fwd = self.cam.forward();
                let dy = clamped_y - anchor.y;
                if dy * fwd.y > 1e-4 {
                    let [nx, _, nz] = rustudio_render::lightgrid::dims();
                    let half_xz = (nx.min(nz) as f32 * 4.0) * 0.5;
                    let max_horiz = (half_xz * 0.65).max(dy.abs() * 1.5).min(1200.0);
                    let t = dy / fwd.y;
                    let dx = fwd.x * t;
                    let dz = fwd.z * t;
                    let hlen = (dx * dx + dz * dz).sqrt();
                    let scale = if hlen > max_horiz && hlen > 1e-3 { max_horiz / hlen } else { 1.0 };
                    anchor.x += dx * scale;
                    anchor.z += dz * scale;
                }
                anchor.y = clamped_y;
            }
        }
        let place = rustudio_render::lightgrid::follow(st.lightgrid_place, anchor);
        st.lightgrid_place = Some(place);
        let ch = rustudio_render::lightgrid::CHUNK;
        let origin = [place[0] * ch[0] as i32, place[1] * ch[1] as i32, place[2] * ch[2] as i32];
        // The sun channel follows the sun: rebuilt when it turns (as Studio
        // re-dirties its chunks' sun flag), quantised so a moving clock
        // doesn't rebuild every frame. No sun (GlobalShadows off, or no
        // light): the channel stays 255.
        let sun_key = if shadows { (sun * 512.0).round().as_ivec3().to_array() } else { [0; 3] };
        if st.lightgrid_sun != sun_key {
            st.lightgrid_sun = sun_key;
            st.lightgrid_dirty = true;
        }
        // (the build takes the sun as the key holds it: a rebuild for parts
        // alone then keeps the last build's sun channel instead of sweeping
        // it again for a sun a hair away)
        let sun = if shadows { (Vec3::from_array(sun_key.map(|v| v as f32)) / 512.0).normalize_or(sun) } else { sun };
        let key = (origin, self.doc.id);
        let moved = st.lightgrid_key != Some(key);
        let since = st.lightgrid_at.map(|t| rustudio_core::sim_clock::since(t).as_secs_f32());
        // On single-threaded wasm32, lightgrid rebuilds run synchronously on
        // the main thread (~200ms); throttle ALL subsequent rebuilds (including
        // camera chunk moves) once a grid is shown, and skip move-only rebuilds
        // so flying/playing never suffers periodic 200-350ms lag spikes.
        let is_playing = self.play.is_some();
        let run_grid = if cfg!(target_arch = "wasm32") && st.lightgrid_shown.is_some() {
            let ready = since.is_none_or(|t| t >= 6.0);
            ready && (moved || st.lightgrid_dirty)
        } else {
            // In Edit mode with an existing grid at this origin, incremental
            // dirty-chunk updates run off-thread in ~1–3 ms — refresh every
            // frame (~16 ms) so moving/scaling large parts never trails a
            // stale skylight shadow behind them.
            let dirty_refresh_s = if !is_playing && st.lightgrid_shown == Some(origin) {
                0.016
            } else {
                mech::LIGHTGRID_REFRESH_S
            };
            let stale = (st.lightgrid_dirty && since.is_none_or(|t| t >= dirty_refresh_s))
                || (st.lightgrid_moves && since.is_none_or(|t| t >= mech::LIGHTGRID_MOVES_REFRESH_S));
            moved || stale
        };
        if run_grid && st.lightgrid_job.is_none() && st.lightgrid_local_job.is_none() {
            let _b = rustudio_core::bench::scope("lightgrid");
            // The terrain's share, read again only when the grid moved or
            // the terrain changed.
            let scope = rustudio_core::bench::scope("lg_terrain");
            if st.lightgrid_terrain.as_ref().is_none_or(|(o, _)| *o != origin) {
                let plane = self
                    .terrain_drawn
                    .as_ref()
                    .and_then(|(_, _, v)| rustudio_render::lightgrid::terrain_plane(v, origin))
                    .map(std::sync::Arc::new);
                st.lightgrid_terrain = Some((origin, plane));
            }
            let terrain = st.lightgrid_terrain.as_ref().and_then(|(_, p)| p.clone());
            drop(scope);
            let scope = rustudio_core::bench::scope("lg_gather");
            let [nx, ny, nz] = rustudio_render::lightgrid::dims();
            let lo = Vec3::new(origin[0] as f32, origin[1] as f32, origin[2] as f32) * 4.0;
            let hi = lo + Vec3::new(nx as f32, ny as f32, nz as f32) * 4.0;
            let pending_meshes = false;
            let hull_boxes = &st.lightgrid_hull_boxes;
            let fids = &mut st.lightgrid_fids;
            let fid_key = rustudio_core::ukey!("CollisionFidelity");
            let mut gather = std::mem::take(&mut st.lightgrid_gather_scratch);
            gather.clear();
            self.scene.query_aabb(lo, hi, |idx, _| {
                gather.push(idx);
                true
            });
            gather.sort_unstable();
            // Zero-allocation inputs check first: if nothing feeding the grid
            // changed (common during Play when non-occluding parts churn), we
            // avoid allocating prims or cloning Arcs altogether.
            let mut has_unresolved = false;
            let mut prim_count = 0usize;
            let inputs_sig = {
                use std::hash::{Hash, Hasher};
                let mut h1 = rustc_hash::FxHasher::default();
                let mut h2 = rustc_hash::FxHasher::default();
                0x9e37_79b9_7f4a_7c15u64.hash(&mut h2);
                let mut feed = |v: u32| {
                    v.hash(&mut h1);
                    (v.rotate_left(13) ^ 0x517c_c1b7).hash(&mut h2);
                };
                for v in origin {
                    feed(v as u32);
                }
                feed(u32::from(shadows));
                for v in sun_key {
                    feed(v as u32);
                }
                for &idx in &gather {
                    let sp = &self.scene.parts[idx];
                    let Some(p) = sp.light else { continue };
                    prim_count += 1;
                    let mut box_tag = u64::MAX;
                    if !cfg!(target_arch = "wasm32") && p.kind == rustudio_render::lightgrid::Kind::Mesh {
                        let fid = *fids.entry(sp.r).or_insert_with(|| {
                            rustudio_render::scene::enum_u32(self.doc.prop_key(sp.r, fid_key))
                                .unwrap_or(rustudio_physics::collision::FIDELITY_DEFAULT)
                        });
                        if fid != rustudio_physics::collision::FIDELITY_BOX {
                            if let Some(mesh) = &sp.mesh_asset {
                                if let Some((_, _, h)) = hull_boxes
                                    .get(mesh.id.as_str())
                                    .and_then(|list| list.iter().find(|(f, _, _)| *f == fid))
                                {
                                    box_tag = *h;
                                } else if self.meshes.state(&mesh.id).is_some_and(|s| s.is_ok()) {
                                    has_unresolved = true;
                                    box_tag = u64::MAX - 1;
                                }
                            }
                        }
                    }
                    feed(p.kind as u32);
                    for v in p.size.to_array() {
                        feed(v.to_bits());
                    }
                    for v in p.rot {
                        feed(v.to_bits());
                    }
                    for v in p.pos.to_array() {
                        feed(v.to_bits());
                    }
                    feed(p.transparency.to_bits());
                    feed(box_tag as u32);
                    feed((box_tag >> 32) as u32);
                }
                (h1.finish(), h2.finish(), prim_count)
            };
            let same_terrain = match (&terrain, &st.lightgrid_inputs) {
                (None, Some((_, None))) => true,
                (Some(a), Some((_, Some(b)))) => std::sync::Arc::ptr_eq(a, b),
                _ => false,
            };
            drop(scope);
            'build: {
            if !has_unresolved && same_terrain && st.lightgrid_inputs.as_ref().is_some_and(|(k, _)| *k == inputs_sig) && st.lightgrid_shown == Some(origin) {
                gather.clear();
                st.lightgrid_gather_scratch = gather;
                rustudio_core::bench::add("lightgrid_unchanged", 0.0, 1);
                st.lightgrid_key = Some(key);
                st.lightgrid_at = Some(rustudio_core::sim_clock::now());
                st.lightgrid_dirty = pending_meshes;
                st.lightgrid_moves = false;
                break 'build;
            }
            // Inputs changed (or new mesh hulls need resolving): hand unit hull
            // Arcs + sizes to the worker so per-part hull scaling stays off the
            // main thread.
            let scope = rustudio_core::bench::scope("lg_inputs");
            let mut unresolved: Vec<(usize, String, u32, Vec3)> = Vec::new();
            let mut raw_prims: Vec<(rustudio_render::lightgrid::Prim, Option<std::sync::Arc<[(Vec3, Vec3)]>>, Vec3)> = Vec::with_capacity(prim_count);
            for &idx in &gather {
                let sp = &self.scene.parts[idx];
                let Some(p) = sp.light else { continue };
                let mut unit_boxes = None;
                if !cfg!(target_arch = "wasm32") && p.kind == rustudio_render::lightgrid::Kind::Mesh {
                    let fid = fids.get(&sp.r).copied().unwrap_or(rustudio_physics::collision::FIDELITY_DEFAULT);
                    if fid != rustudio_physics::collision::FIDELITY_BOX {
                        if let Some(mesh) = &sp.mesh_asset {
                            if let Some((_, unit, _)) = hull_boxes
                                .get(mesh.id.as_str())
                                .and_then(|list| list.iter().find(|(f, _, _)| *f == fid))
                            {
                                unit_boxes = Some(std::sync::Arc::clone(unit));
                            // Don't poison the physics cache with a missing download.
                            } else if self.meshes.state(&mesh.id).is_some_and(|s| s.is_ok()) {
                                unresolved.push((raw_prims.len(), mesh.id.clone(), fid, sp.size));
                            }
                        }
                    }
                }
                raw_prims.push((p, unit_boxes, sp.size));
            }
            gather.clear();
            st.lightgrid_gather_scratch = gather;
            drop(scope);
            st.lightgrid_inputs = Some((inputs_sig, terrain.clone()));
            let local_lights = lights.to_vec();
            // The last build's state, occupancy and local lights go to the
            // job (no local job runs alongside one, so nothing else needs
            // them meanwhile); it builds on them when only parts changed.
            // When the grid moved on, drop the old multi-MB voxel state on
            // the drop thread: dropping it here stalled a teleport frame
            // for 10–12 ms.
            let kept = match (st.lightgrid_state.take(), st.lightgrid_occ.take(), st.lightgrid_locals.take()) {
                (Some(s), Some(o), Some(l)) if st.lightgrid_shown == Some(origin) => Some((s, o, l)),
                old => {
                    egui_wgpu::prewarm::drop_later(old);
                    None
                }
            };
            if kept.is_none() {
                // (why a build starts from scratch: the grid moved on, or
                // there is no last build; the job's own full builds less
                // these changed terrain or GlobalShadows)
                rustudio_core::bench::add(if st.lightgrid_shown.is_some_and(|o| o != origin) { "lightgrid_full_moved" } else { "lightgrid_full_first" }, 0.0, 1);
            }
            let (tx, rx) = std::sync::mpsc::channel();
            // (the GPU-ready bytes are written on the job's thread too; on
            // OpenGL, pack CPU bytes instead of touching wgpu::Device off-thread
            // so the worker never contends on wgpu-hal's 1 s WGL context lock)
            let staging = self.render_state.as_ref().map(|rs| {
                (!rustudio_render::gpu_caps::single_context_backend(&rs.device)).then(|| rs.device.clone())
            });
            let _ = rustudio_core::task::spawn_named("lightgrid-build", move || {
                // (no new GPU work once the process exits; render_thread::quiesce)
                let Some(_gpu) = rustudio_render::render_thread::gpu_work() else { return };
                let staging = staging;
                let t0 = rustudio_core::time::Instant::now();
                let mut prims: Vec<(rustudio_render::lightgrid::Prim, Option<Vec<(Vec3, Vec3)>>)> = raw_prims
                    .into_iter()
                    .map(|(p, unit, size)| {
                        let scaled = unit.map(|u| u.iter().map(|(lo, hi)| (*lo * size, *hi * size)).collect());
                        (p, scaled)
                    })
                    .collect();
                // The hull boxes the gather didn't know, as it worked them out.
                let mut pending = false;
                let mut learnt: Vec<((String, u32), std::sync::Arc<[(Vec3, Vec3)]>, u64)> = Vec::new();
                for (i, id, fid, size) in unresolved {
                    let unit = match learnt.iter().find(|l| l.0 .0 == id && l.0 .1 == fid) {
                        Some(l) => Some(std::sync::Arc::clone(&l.1)),
                        None => match rustudio_physics::collision::hulls(&id, fid) {
                            rustudio_physics::collision::Lookup::Ready(hulls) => {
                                use std::hash::{Hash, Hasher};
                                let unit_vec: Vec<(Vec3, Vec3)> = hulls.iter().filter_map(|h| {
                                    let first = *h.first()?;
                                    Some(h.iter().fold((first, first), |(lo, hi), v| (lo.min(*v), hi.max(*v))))
                                }).collect();
                                let mut h = rustc_hash::FxHasher::default();
                                unit_vec.len().hash(&mut h);
                                for (lo, hi) in &unit_vec {
                                    for v in lo.to_array() {
                                        v.to_bits().hash(&mut h);
                                    }
                                    for v in hi.to_array() {
                                        v.to_bits().hash(&mut h);
                                    }
                                }
                                let hash = h.finish();
                                let arc: std::sync::Arc<[(Vec3, Vec3)]> = std::sync::Arc::from(unit_vec);
                                learnt.push(((id.clone(), fid), std::sync::Arc::clone(&arc), hash));
                                Some(arc)
                            }
                            rustudio_physics::collision::Lookup::Pending => {
                                pending = true;
                                None
                            }
                            rustudio_physics::collision::Lookup::Unavailable => None,
                        },
                    };
                    if let Some(unit) = unit {
                        // Hull points scale per axis by Size, so their
                        // unit-size bounds do too (Size is positive).
                        prims[i].1 = Some(unit.iter().map(|(lo, hi)| (*lo * size, *hi * size)).collect());
                    }
                }
                let mut build = rustudio_render::lightgrid::build_grid(origin, &prims, terrain, shadows, sun, &local_lights, kept);
                let upload = staging.map(|d| rustudio_render::lightgrid_gpu::GridUpload::of_build_for(d.as_ref(), &mut build));
                let _ = tx.send((build, upload, t0.elapsed().as_secs_f64() * 1e3, learnt, pending));
            });
            st.lightgrid_job = Some(rx);
            st.lightgrid_key = Some(key);
            st.lightgrid_at = Some(rustudio_core::sim_clock::now());
            st.lightgrid_dirty = pending_meshes;
            st.lightgrid_moves = false;
            }
        }
        // Lights changed, voxels didn't: re-light the boxes of the lights
        // that changed now, or the whole channel on a worker when they're big.
        // Only one job can publish a grid at a time, including a full rebuild.
        // On single-threaded wasm32, worker jobs run synchronously on the main
        // thread, so throttle repeated local light updates to avoid per-frame
        // hitches from moving/animated lights.
        let local_ready = if cfg!(target_arch = "wasm32") {
            st.lightgrid_local_at.is_none_or(|t| rustudio_core::sim_clock::since(t).as_secs_f32() >= 0.25)
        } else {
            true
        };
        if st.lightgrid_local_dirty && local_ready && st.lightgrid_local_job.is_none() && st.lightgrid_job.is_none() {
            if let (Some(occ), Some(locals)) = (st.lightgrid_occ.clone(), st.lightgrid_locals.as_mut()) {
                if Some(locals.origin) == st.lightgrid_shown {
                    let _b = rustudio_core::bench::scope("lightgrid_local");
                    st.lightgrid_local_at = Some(rustudio_core::sim_clock::now());
                    match locals.update(&occ, &st.lightgrid_lights, mech::LIGHTGRID_LOCAL_PATCH_MAX) {
                        Ok(patches) => {
                            if let (Some(renderer), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref()) {
                                renderer.upload_lightgrid(rustudio_render::lightgrid_gpu::GridUpload::of_patches(&rs.device, &patches));
                            }
                            st.lightgrid_local_dirty = false;
                        }
                        Err(()) => {
                            // The same update on a worker (it keeps the
                            // lights' fields), handed back with its patches.
                            let lights = st.lightgrid_lights.clone();
                            let mut locals = st.lightgrid_locals.take().expect("locals");
                            let staging = self.render_state.as_ref().map(|rs| {
                                (!rustudio_render::gpu_caps::single_context_backend(&rs.device)).then(|| rs.device.clone())
                            });
                            let (tx, rx) = std::sync::mpsc::channel();
                            let _ = rustudio_core::task::spawn_named("lightgrid-build", move || {
                                let Some(_gpu) = rustudio_render::render_thread::gpu_work() else { return };
                                let staging = staging;
                                let t0 = rustudio_core::time::Instant::now();
                                let patches = locals.update(&occ, &lights, usize::MAX).unwrap_or_default();
                                let upload = staging.map(|d| rustudio_render::lightgrid_gpu::GridUpload::of_patches_for(d.as_ref(), &patches));
                                let _ = tx.send((locals, upload, t0.elapsed().as_secs_f64() * 1e3));
                            });
                            st.lightgrid_local_job = Some(rx);
                            st.lightgrid_local_dirty = false;
                        }
                    }
                }
            }
        }
        match st.lightgrid_shown {
            Some(o) => [o[0] as f32, o[1] as f32, o[2] as f32, mech::LIGHTGRID_NORMAL_OFFSET],
            None => [0.0; 4],
        }
    }

    /// Rebuilds the grid of what blocks local lights (lightocc.rs) when the
    /// camera moved it on, the LightingStyle changed its voxels, or parts
    /// changed (at most every LIGHTOCC_REFRESH_S): the parts in it are
    /// gathered here and the grid is filled on a worker; the GPU keeps the
    /// last one (with its own origin) until the new one arrives. Returns its
    /// globals entry (w 0 = no grid yet, or no shadowed light to block).
    fn sync_lightocc(&mut self, lights: &[rustudio_render::render::LightRaw]) -> [f32; 4] {
        if rustudio_render::lighting::soft_style(&self.doc) || !lights.iter().any(|l| l.extra[2] > 0.5) {
            return [0.0; 4];
        }
        let st = &mut self.lighting;
        if let Some(rx) = &st.lightocc_job {
            match rustudio_core::sim_clock::job_recv(rx) {
                Ok(grid) => {
                    let _apply = rustudio_core::bench::scope("lt_occ_apply");
                    if let (Some(renderer), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref()) {
                        renderer.set_lightocc(&rs.queue, &grid.data);
                        st.lightocc_shown = Some((grid.origin, grid.voxel));
                    }
                    st.lightocc_job = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => st.lightocc_job = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let voxel = rustudio_render::lightocc::voxel_size(rustudio_render::lighting::soft_style(&self.doc));
        let prev_origin = st
            .lightocc_origin
            .filter(|&(_, v, id)| v == voxel && id == self.doc.id)
            .map(|(o, _, _)| o);
        let origin = rustudio_render::lightocc::origin_for_with_prev(prev_origin, self.cam.pos, self.cam.forward(), voxel);
        let key = (origin, voxel, self.doc.id);
        let moved = st.lightocc_origin != Some(key);
        let occ_refresh_s = if cfg!(target_arch = "wasm32") {
            4.0
        } else if self.play.is_none() {
            0.05
        } else {
            mech::LIGHTOCC_REFRESH_S
        };
        let occ_ready = st
            .lightocc_at
            .is_none_or(|t| rustudio_core::sim_clock::since(t).as_secs_f32() >= occ_refresh_s);
        let stale = st.lightocc_dirty && occ_ready;
        let run_occ = if cfg!(target_arch = "wasm32") {
            st.lightocc_shown.is_none() || ((moved || stale) && occ_ready)
        } else {
            moved || stale
        };
        if run_occ && st.lightocc_job.is_none() {
            let _b = rustudio_core::bench::scope("lightocc");
            let hosts = st.lights.hosts(&mut self.doc);
            let (lo, hi) = rustudio_render::lightocc::Gathered::bounds(origin, voxel);
            let mut solids = Vec::new();
            let mut meshes = Vec::new();
            self.scene.query_aabb(lo, hi, |_, sp| {
                if sp.draw.alpha < mech::LIGHTOCC_MIN_ALPHA || hosts.contains(&sp.r) {
                    return true;
                }
                if let Some(a) = sp.mesh_asset.as_ref() {
                    if let Some(tris) = rustudio_core::assets::mesh_triangles(&a.id) {
                        meshes.push(rustudio_render::lightocc::SolidMesh {
                            pos: sp.draw.xf.pos,
                            rot: sp.draw.xf.rot,
                            scale: sp.draw.size,
                            tris,
                        });
                    }
                } else if sp.draw.custom_mesh.is_some() {
                    // CSG Unions: voxelize each PhysicalConfigData convex hull individually
                    // so hollow arches/doorways stay open while solid walls block local lights.
                    if let Some(geom) = rustudio_physics::physics_mesh::of_part(&self.doc, sp.r) {
                        match geom {
                            rustudio_physics::physics_mesh::Geometry::Block => {
                                solids.push(rustudio_render::lightocc::Solid {
                                    pos: sp.draw.xf.pos,
                                    rot: sp.draw.xf.rot,
                                    half: sp.draw.size * 0.5,
                                    fill: 1.0,
                                });
                            }
                            rustudio_physics::physics_mesh::Geometry::Pieces(p) => {
                                let init = rustudio_render::scene::vec3_of(self.doc.prop(sp.r, "InitialSize"))
                                    .unwrap_or(sp.draw.size);
                                let sc = rustudio_physics::physics_mesh::scale(init, sp.draw.size);
                                for h in &p.hulls {
                                    let h_lo = h.lo * sc;
                                    let h_hi = h.hi * sc;
                                    let half = ((h_hi - h_lo) * 0.5).max(Vec3::splat(0.05));
                                    let center = (h_lo + h_hi) * 0.5;
                                    solids.push(rustudio_render::lightocc::Solid {
                                        pos: sp.draw.xf.pos + sp.draw.xf.rot * center,
                                        rot: sp.draw.xf.rot,
                                        half,
                                        fill: if h.flat { 0.75 } else { 0.85 },
                                    });
                                }
                            }
                        }
                    }
                } else {
                    solids.push(rustudio_render::lightocc::Solid {
                        pos: sp.draw.xf.pos,
                        rot: sp.draw.xf.rot,
                        half: sp.draw.size * 0.5,
                        fill: rustudio_render::lightocc::fill_of(sp.draw.mesh),
                    });
                }
                true
            });
            let gathered = rustudio_render::lightocc::Gathered { origin, voxel, solids, meshes };
            let (tx, rx) = std::sync::mpsc::channel();
            let _ = rustudio_core::task::spawn_named("lightgrid-build", move || {
                let _ = tx.send(rustudio_render::lightocc::fill(gathered));
            });
            st.lightocc_job = Some(rx);
            st.lightocc_origin = Some(key);
            st.lightocc_at = Some(rustudio_core::sim_clock::now());
            st.lightocc_dirty = false;
        }
        match st.lightocc_shown {
            Some((o, v)) => [o[0] as f32, o[1] as f32, o[2] as f32, v],
            None => [0.0; 4],
        }
    }

    /// Legacy surface atlas (studs, weld, inlet, universal), packed with its
    /// pre-authored DDS mipmaps: R = plastic/diffuse AO, G/B = plastic/normal
    /// bevel xy (DXT5nm A/G), A = legacy studs.dds baked diffuse (also used as
    /// fallback when plastic/*.dds are absent). Without any atlas, surfaces
    /// draw smooth.
    fn sync_studs(&mut self) {
        if self.lighting.studs_loaded {
            return;
        }
        let gen = (
            rustudio_core::studio_vfs::generation(),
            rustudio_core::studio_content::generation(),
        );
        if self.lighting.studs_tried_gen == Some(gen) {
            return;
        }
        self.lighting.studs_tried_gen = Some(gen);
        let decode_opt = |rel: &str| {
            rustudio_core::assets::read_studio_file(rel).and_then(|bytes| {
                rustudio_core::texture::decode_dds_mips(&bytes)
                    .ok()
                    .filter(|m| !m.is_empty())
            })
        };
        let plastic_diff = decode_opt("PlatformContent/pc/textures/plastic/diffuse.dds");
        let plastic_norm = decode_opt("PlatformContent/pc/textures/plastic/normal.dds");
        let legacy_studs = decode_opt("PlatformContent/pc/textures/studs.dds");
        let Some(base_mips) = plastic_diff.as_ref().or(legacy_studs.as_ref()) else {
            return;
        };
        let mut packed = Vec::with_capacity(base_mips.len());
        for (lvl, base) in base_mips.iter().enumerate() {
            let n = (base.width * base.height) as usize;
            let norm = plastic_norm
                .as_ref()
                .and_then(|m| m.get(lvl))
                .filter(|m| m.width == base.width && m.height == base.height);
            let leg = legacy_studs
                .as_ref()
                .and_then(|m| m.get(lvl))
                .filter(|m| m.width == base.width && m.height == base.height);
            let mut pixels = vec![128u8; n * 4];
            for i in 0..n {
                let o = i * 4;
                let r = base.pixels[o];
                let (nx, ny) = match norm {
                    Some(nm) => (nm.pixels[o + 3], nm.pixels[o + 1]),
                    None => (128, 128),
                };
                let a = leg.map_or(r, |lg| lg.pixels[o]);
                pixels[o] = r;
                pixels[o + 1] = nx;
                pixels[o + 2] = ny;
                pixels[o + 3] = a;
            }
            packed.push(rustudio_core::texture::Rgba {
                width: base.width,
                height: base.height,
                pixels,
            });
        }
        if let (Some(renderer), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref()) {
            renderer.set_studs_mips(&rs.device, &rs.queue, &packed);
            self.lighting.studs_loaded = true;
        }
    }

    /// This frame's lighting: shader constants, local lights, and whether
    /// to draw the sun's shadow map.
    pub fn frame_lighting(
        &mut self,
        rect: Rect,
    ) -> (
        rustudio_render::render::Globals,
        rustudio_render::postfx::PostFxParams,
        Vec<rustudio_render::render::LightRaw>,
        bool,
        [rustudio_render::sun_shadow::Cascade; rustudio_render::sun_shadow::CASCADES],
    ) {
        let quality = self.quality_profile();
        self.frame_lighting_opts(rect, true, quality)
    }

    /// A small live edit-mode monitor. Does not advance simulation, effects or terrain.
    pub fn camera_monitor(&mut self, camera: rustudio_render::camera::Camera, slot: u64) -> Option<egui::TextureId> {
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(480.0, 270.0));
        let original = std::mem::replace(&mut self.cam, camera);
        let quality = Some(rustudio_render::quality::Profile::at(3));
        let (globals, postfx, lights, _, sun_cascades) = self.frame_lighting_opts(rect, false, quality);
        let camera = std::mem::replace(&mut self.cam, original);
        self.renderer.as_mut()?.render_monitor(self.render_state.as_ref()?, slot, [480, 270], &Frame {
            globals, postfx, quality, cull_view_proj: camera.view_proj(rect),
            fov_y: camera.fov_deg.to_radians(), lights: &lights, shadows: false,
            immediate_shadows: false, sun_cascades, lines: &[], sky: true,
            water: self.water_waves, clouds: None, probe: None, wireframe: false, adorn: &[],
        })
    }

    fn frame_lighting_opts(
        &mut self,
        rect: Rect,
        sync_grids: bool,
        quality: Option<rustudio_render::quality::Profile>,
    ) -> (
        rustudio_render::render::Globals,
        rustudio_render::postfx::PostFxParams,
        Vec<rustudio_render::render::LightRaw>,
        bool,
        [rustudio_render::sun_shadow::Cascade; rustudio_render::sun_shadow::CASCADES],
    ) {
        if sync_grids {
            {
                let _s = rustudio_core::bench::scope("lt_sky");
                self.sync_sky();
            }
            {
                let _s = rustudio_core::bench::scope("lt_indoor");
                self.sync_indoor();
            }
            self.sync_studs();
        }
        let planes = rustudio_render::render::frustum(self.cam.view_proj(rect));
        let lt_gather = rustudio_core::bench::scope("lt_gather");
        let effective_detail = quality.map_or_else(
            rustudio_render::quality::manual_detail_value,
            |profile| profile.detail(),
        );
        let voxel_lights = rustudio_render::quality::use_low_detail_path(quality, effective_detail);
        let mut lights = self.lighting.lights.gather(&mut self.doc, &self.cam, &|c, r| {
            rustudio_render::render::sphere_visible(&planes, c, r)
        }, voxel_lights);
        drop(lt_gather);
        if sync_grids {
            self.lighting.drawn_lights = lights.len();
        }
        let skybox = self.renderer.as_ref().is_some_and(|r| r.sky_size > 0);
        let mut fl = rustudio_render::lighting::globals(
            &self.doc,
            &self.cam,
            rect,
            lights.len(),
            skybox,
            &self.lighting.sky_irr,
            &self.lighting.indoor_irr,
        );
        // Blur the viewport behind the disconnect modal while kicked.
        if self.play.as_ref().is_some_and(|s| s.game.kicked.is_some()) {
            fl.postfx.blur_size = fl.postfx.blur_size.max(20.0);
        }
        if let Some(profile) = quality {
            fl.globals.perf[0] = profile.detail();
            fl.globals.perf[3] = 1.0;
            let reach = profile.reflection_reach(rustudio_render::lighting::prioritize_lighting_quality(&self.doc));
            fl.globals.env_spec[0] = 1.0 / reach.max(1e-3);
            fl.postfx.post_fx_tier = profile.post_fx_tier();
            if !profile.depth_of_field() {
                fl.globals.dof = [0.0; 4];
                fl.postfx.dof = [0.0; 4];
            }
            if !profile.sun_rays() {
                fl.postfx.sun_rays_enabled = false;
            }
        }
        let shadow_divisor = quality.map_or_else(
            || [1, 2, 0][rustudio_core::rustudio_settings::performance_choice("shadows")],
            |profile| profile.shadow_tile_divisor(),
        );
        let grid_sun = fl.shadows && (shadow_divisor != 0 || quality.is_some());
        if shadow_divisor == 0 {
            fl.shadows = false;
            fl.globals.bloom[2] = 0.0;
        }
        if shadow_divisor == 0
            || self.renderer.as_ref().is_some_and(|r| !r.has_local_light_shadows())
        {
            for light in &mut lights { light.extra[3] = -1.0; }
        }
        if quality.map_or_else(
            || rustudio_core::rustudio_settings::performance_choice("bloom") == 1,
            |profile| !profile.bloom(),
        ) {
            fl.globals.cc_tint[3] = 0.0;
            fl.globals.bloom[1] = -1.0;
            fl.postfx.bloom_allowed = false;
        }
        let skip_lightocc = voxel_lights || fl.globals.perf[0] < 1.5;
        if sync_grids {
            fl.globals.lightgrid = self.sync_lightgrid(&lights, fl.sun_true, grid_sun, voxel_lights);
            fl.globals.lightocc = if skip_lightocc { [0.0; 4] } else {
                let _s = rustudio_core::bench::scope("lt_occ");
                self.sync_lightocc(&lights)
            };
        } else {
            fl.globals.lightgrid = match self.lighting.lightgrid_shown {
                Some(o) => [o[0] as f32, o[1] as f32, o[2] as f32, mech::LIGHTGRID_NORMAL_OFFSET],
                None => [0.0; 4],
            };
            fl.globals.lightocc = if skip_lightocc {
                [0.0; 4]
            } else {
                match self.lighting.lightocc_shown {
                    Some((o, v)) => [o[0] as f32, o[1] as f32, o[2] as f32, v],
                    None => [0.0; 4],
                }
            };
        }

        // Terrain.Clouds' sun cover (clouds.rs): it softens and dims the sun
        // (shader.wgsl reads it from outdoor.w) and scales particle/beam
        // sunlight before effects::SceneLight is populated.
        let cover = rustudio_render::clouds::sun_cover(quality.is_none_or(|p| p.clouds())
            && rustudio_render::clouds::look(&self.doc).is_some());
        fl.globals.outdoor[3] = cover;
        fl.shadow_softness = rustudio_render::clouds::shadow_softness(fl.shadow_softness, cover);

        {
            // The effects' light (effects::SceneLight): the same terms.
            let g = &fl.globals;
            let v3 = |a: [f32; 4]| Vec3::new(a[0], a[1], a[2]);
            let fx = &mut self.lighting.fx;
            fx.ambient = v3(g.ambient);
            fx.outdoor = v3(g.outdoor);
            // (at night the light is the moon, which lights particles
            // brighter than parts: effects::SceneLight::sun)
            let moon = g.fog[3] < 0.5;
            fx.sun = v3(g.sun_color)
                * g.sun_dir[3]
                * cover
                * if moon { mech::FX_MOON_PER_BRIGHTNESS / mech::MOON_IRRADIANCE_PER_BRIGHTNESS } else { 1.0 };
            fx.soft = g.sun_color[3] > 0.5;
            fx.env = g.env.iter().map(|e| v3(*e)).sum::<Vec3>() / 6.0;
            fx.lights.clone_from(&lights);
        }
        // The camera in the Terrain's water: Studio fogs the view toward the
        // lit WaterColor (fog.z 2 = the underwater curve,
        // "Underwater"); the shader lights the colour.
        if let Some((_, _, v)) = self.terrain_drawn.as_ref() {
            if v.under_drawn_water(self.cam.pos.to_array()) {
                let rgb = self.terrain_water_look.map(|l| l.0).unwrap_or(mech::WATER_COLOR_DEFAULT);
                fl.globals.fog[0] = mech::UNDERWATER_FOG[0];
                fl.globals.fog[1] = mech::UNDERWATER_FOG[1];
                fl.globals.fog[2] = 2.0;
                fl.globals.fog_color = rustudio_render::lighting::sq(rgb).extend(1.0).to_array();
            }
        }
        // The sun's shadow cascades (sun_shadow.rs), around this camera.
        let aspect = (rect.width() / rect.height().max(1.0)).max(0.01);
        let tan_y = (self.cam.fov_deg.to_radians() * 0.5).tan();
        let mut cascades = rustudio_render::sun_shadow::cascades(
            self.cam.pos,
            self.cam.forward(),
            [tan_y * aspect, tan_y],
            fl.sun,
            fl.shadow_softness,
        );
        if shadow_divisor > 1 {
            for cascade in &mut cascades { cascade.scale_tile(shadow_divisor); }
        }
        (fl.globals.sun_casc, fl.globals.sun_sphere, fl.globals.sun_rect) = rustudio_render::sun_shadow::uniforms(&cascades);
        (fl.globals, fl.postfx, lights, fl.shadows, cascades)
    }
}

/// What the viewport last handed the renderer for each part.
#[derive(Default)]
pub struct DrawCache {
    /// The part's CFrame when its draws were made (moves are applied relative to it).
    pub xf: std::collections::HashMap<Ref, Xform>,
    /// Parts with a mesh or texture still loading.
    pub waiting: std::collections::HashSet<Ref>,
    /// Parts to resolve that earlier frames' budgets (`DRAW_SYNC_BUDGET_MS`)
    /// left, each with where it was when put off (what orders them nearest
    /// the camera first). Entries not in `deferred_set` are stale (resolved
    /// or removed since) and dropped as they come up.
    deferred: Vec<(Vec3, Ref)>,
    deferred_set: std::collections::HashSet<Ref>,
    /// True when `MATERIAL_LAYERS_PER_FRAME` deferred at least one material
    /// upload for a part in this cache, so waiting parts retry next frame.
    pub(crate) material_deferred: bool,
    /// Per part: (loaded mesh, textured, decals, clothed) for the self-test.
    flags: std::collections::HashMap<Ref, [u32; 4]>,
    /// Parts drawn as one instance a restyle can patch: the factor from the
    /// part's colour to the drawn one, and whether the drawn opacity is
    /// forced (0 while a mesh is missing) rather than the part's.
    style: std::collections::HashMap<Ref, ([f32; 3], bool)>,
    /// Waiting parts held up only by these assets.
    wait_ids: std::collections::HashMap<Ref, WaitIds>,
    /// How each skinned part's skinned copies were made: what a re-pose
    /// (`SceneChanges::reposed`) does again.
    skin: std::collections::HashMap<Ref, SkinRecipe>,
    totals: [usize; 4],
}

impl DrawCache {
    /// True when parts in this cache still have deferred draw or material
    /// upload work queued for a subsequent frame.
    pub fn has_deferred(&self) -> bool {
        self.material_deferred || !self.deferred_set.is_empty()
    }

    /// Releases all GPU skinned-mesh slots owned by parts tracked in this cache.
    pub fn forget_skin_slots(&mut self, renderer: &mut rustudio_render::render::Renderer) {
        for r in self.skin.keys().copied() {
            for slot in rustudio_render::skin::forget_part(r) {
                renderer.free_skin_slot(slot);
            }
        }
        self.skin.clear();
    }

    /// This frame's parts to resolve, nearest the camera first: `fresh`
    /// (changed, ready …) with, when `budgeted`, the nearest
    /// `DRAW_SYNC_WINDOW` put off by earlier frames (all of them otherwise).
    /// Choosing that window is linear in what is put off, so a streamed
    /// map's ten thousand far parts waiting their turn no longer cost a
    /// sort, a dedup and a layered-garment check each every frame. Also
    /// the fresh parts that keep their place among those put off (to
    /// `follow`).
    fn queue(&mut self, fresh: Vec<Ref>, scene: &rustudio_render::scene::Scene, cam: Vec3, budgeted: bool) -> (Vec<(Vec3, Ref)>, Vec<Ref>) {
        // (stale entries go as they come up; all at once only when they
        // outnumber the live ones)
        if self.deferred.len() > 2 * self.deferred_set.len() + 1024 {
            let deferred_set = &self.deferred_set;
            self.deferred.retain(|(_, r)| deferred_set.contains(r));
        }
        let d2 = |p: &Vec3| if cam.is_finite() { p.distance_squared(cam) } else { 0.0 };
        let window = rustudio_core::mech::DRAW_SYNC_WINDOW;
        let take = if budgeted && self.deferred.len() > window {
            self.deferred.select_nth_unstable_by(window, |a, b| d2(&a.0).total_cmp(&d2(&b.0)));
            window
        } else {
            self.deferred.len()
        };
        let deferred_set = &self.deferred_set;
        let mut queue: Vec<(Vec3, Ref)> = self.deferred.drain(..take).filter(|(_, r)| deferred_set.contains(r)).collect();
        let mut seen = std::collections::HashSet::with_capacity(fresh.len());
        let mut waiting_turn = Vec::new();
        for r in fresh {
            if !seen.insert(r) {
                continue;
            }
            // (one put off already keeps its place)
            if self.deferred_set.contains(&r) {
                waiting_turn.push(r);
                continue;
            }
            let pos = scene.get(r).map_or(Vec3::splat(f32::INFINITY), |sp| sp.xf.pos);
            queue.push((pos, r));
        }
        queue.sort_by(|a, b| d2(&a.0).total_cmp(&d2(&b.0)));
        (queue, waiting_turn)
    }

    /// Puts `r` off to a later frame (where it is now: `pos`).
    fn put_off(&mut self, pos: Vec3, r: Ref) -> Ref {
        self.deferred_set.insert(r);
        self.deferred.push((pos, r));
        r
    }

    /// Remaps all cached part entries from `old_ref` to `new_ref` using
    /// `surviving`, dropping non-surviving entries and freeing any GPU skin
    /// slots owned by removed parts.
    pub fn rekey(
        &mut self,
        surviving: &rustc_hash::FxHashMap<Ref, Ref>,
        old_to_new: &rustc_hash::FxHashMap<Ref, Ref>,
        mut renderer: Option<&mut rustudio_render::render::Renderer>,
    ) {
        fn remap_map<V>(
            m: &mut std::collections::HashMap<Ref, V>,
            surviving: &rustc_hash::FxHashMap<Ref, Ref>,
        ) {
            let old = std::mem::take(m);
            m.reserve(old.len());
            for (k, v) in old {
                if let Some(&nk) = surviving.get(&k) {
                    m.insert(nk, v);
                }
            }
        }
        remap_map(&mut self.xf, surviving);
        remap_map(&mut self.style, surviving);
        remap_map(&mut self.wait_ids, surviving);

        let old_waiting = std::mem::take(&mut self.waiting);
        self.waiting.reserve(old_waiting.len());
        for k in old_waiting {
            if let Some(&nk) = surviving.get(&k) {
                self.waiting.insert(nk);
            }
        }

        let old_def_set = std::mem::take(&mut self.deferred_set);
        self.deferred_set.reserve(old_def_set.len());
        for k in old_def_set {
            if let Some(&nk) = surviving.get(&k) {
                self.deferred_set.insert(nk);
            }
        }
        let old_def = std::mem::take(&mut self.deferred);
        self.deferred.reserve(old_def.len());
        for (pos, k) in old_def {
            if let Some(&nk) = surviving.get(&k) {
                self.deferred.push((pos, nk));
            }
        }

        let old_flags = std::mem::take(&mut self.flags);
        self.flags.reserve(old_flags.len());
        self.totals = [0; 4];
        for (k, f) in old_flags {
            if let Some(&nk) = surviving.get(&k) {
                for j in 0..4 {
                    self.totals[j] += f[j] as usize;
                }
                self.flags.insert(nk, f);
            }
        }

        let old_skin = std::mem::take(&mut self.skin);
        for (old_r, mut recipe) in old_skin {
            let survived = surviving.get(&old_r).copied().filter(|_| {
                recipe.jobs.iter().all(|j| old_to_new.contains_key(&j.slot.0))
            });
            if let Some(new_r) = survived {
                for job in &mut recipe.jobs {
                    if let Some(&ns) = old_to_new.get(&job.slot.0) {
                        job.slot.0 = ns;
                    }
                }
                self.skin.insert(new_r, recipe);
            } else if let Some(rend) = renderer.as_deref_mut() {
                for slot in rustudio_render::skin::forget_part(old_r) {
                    rend.free_skin_slot(slot);
                }
                for job in &recipe.jobs {
                    if job.slot.0 != old_r {
                        for slot in rustudio_render::skin::forget_part(job.slot.0) {
                            rend.free_skin_slot(slot);
                        }
                    }
                }
            }
        }
    }
}

/// What a waiting part waits on when nothing else holds it up (`wait_ids`):
/// it is redone when one of these can get further.
struct WaitIds {
    textures: Vec<String>,
    /// Its mesh's id (as `MeshCache::get_colored` was asked for it).
    mesh: Option<String>,
}

/// A part's skinned copies (its mesh, its R15 clothing mesh, its skinned
/// decals, the garments fitted over it) as last drawn.
#[derive(Default)]
struct SkinRecipe {
    /// The part's skinned mesh base: its pose skins every job but the garments.
    base: Option<std::sync::Arc<rustudio_render::skin::Base>>,
    /// Draw-space offset applied to the part's draw transform (non-zero for
    /// off-center EditableMesh MeshParts).
    draw_offset: Vec3,
    jobs: Vec<SkinJob>,
}

struct SkinJob {
    /// The skin slot (skin.rs `slot_of_tag`): the part (a garment: its
    /// Handle) and the tag.
    slot: (Ref, u32),
    base: std::sync::Arc<rustudio_render::skin::Base>,
    /// The GPU skinning source's key.
    key: String,
    /// The base's vertex colours go up with it (CPU skinning).
    colors: bool,
    /// A fitted garment, posed by the body parts it is skinned to (wrap.rs);
    /// else the part's pose.
    garment: Option<(std::sync::Arc<rustudio_render::wrap::Fitted>, usize)>,
    /// The mesh the part's draws use.
    mesh: u32,
}

impl SkinRecipe {
    fn job(&mut self, slot: (Ref, u32), base: &std::sync::Arc<rustudio_render::skin::Base>, key: &str, colors: bool, mesh: u32) {
        self.jobs.push(SkinJob { slot, base: base.clone(), key: key.to_string(), colors, garment: None, mesh });
    }
}

/// Poses a part's skinned copies again (`recipe`, as its last resolve made
/// them) in the mesh slots its draws use. False when the part has to be
/// resolved again instead: no record, its pose appeared or went, a garment
/// lost its fitting, or a copy had to move to another slot.
fn repose(
    doc: &rustudio_core::doc::Document,
    r: Ref,
    recipe: Option<&SkinRecipe>,
    renderer: &mut rustudio_render::render::Renderer,
    device: &egui_wgpu::wgpu::Device,
    queue: &egui_wgpu::wgpu::Queue,
) -> bool {
    use rustudio_render::skin;
    let Some(recipe) = recipe else { return false };
    // (a device without compute skinning draws the mesh skinned on the CPU
    // and its other copies as `sync_draws_of` picks: resolved again there)
    if !skin::cpu_skinning() && !renderer.can_skin_gpu() {
        return false;
    }
    let pose = recipe.base.as_ref().and_then(|b| skin::pose_with_offset(doc, r, b, recipe.draw_offset));
    // (drawn at rest, or skinned, last time: the other now is a new draw)
    let skinned_main = recipe.jobs.iter().any(|j| j.slot == (r, 0) && j.garment.is_none());
    if recipe.base.is_some() && pose.is_some() != skinned_main {
        return false;
    }
    for job in &recipe.jobs {
        let garment;
        let (palette, scale, origin) = match &job.garment {
            Some((fit, i)) => {
                let Some(p) = fit.garments.get(*i).and_then(|g| rustudio_render::wrap::garment_palette(doc, g)) else {
                    return false;
                };
                garment = p;
                (garment.as_slice(), Vec3::ONE, Vec3::ZERO)
            }
            None => match &pose {
                Some((p, s, o)) => (p.as_slice(), *s, *o),
                None => return false,
            },
        };
        let (part, tag) = job.slot;
        let corners = job.base.positions.len();
        let have = skin::slot_of_tag(part, tag, corners);
        if have != Some(job.mesh) {
            return false;
        }
        // (the slots whose resolve records the pose it skinned with: the
        // mesh and its R15 clothing, GPU skinned)
        let recorded = !skin::cpu_skinning() && job.garment.is_none() && (tag == 0 || tag == skin::R15_CLOTHING_TAG);
        if recorded && skin::same_pose(part, tag, &job.base, palette, scale, origin) {
            continue;
        }
        let idx = if skin::cpu_skinning() {
            let (p, n) = skin::deform(&job.base, palette, scale, origin);
            let colors: &[glam::Vec4] = if job.colors { &job.base.colors } else { &[] };
            renderer.set_mesh(device, queue, have, &p, &n, &job.base.uvs, colors)
        } else {
            let req = rustudio_render::skin_gpu::Request { key: &job.key, base: &job.base, palette, scale, origin };
            renderer.skin_mesh(device, queue, have, &req)
        };
        skin::set_slot_tag(part, tag, idx, corners);
        if idx != job.mesh {
            return false;
        }
    }
    true
}

impl DrawCache {
    /// What waits for a later frame's budget keeps its last draws until
    /// then, but where its part is now: a part re-read as it moved (an
    /// animated limb) was otherwise drawn where it last was, apart from the
    /// parts moved beside it, for as long as the budget kept it waiting.
    fn follow(&mut self, put_off: &[Ref], scene: &rustudio_render::scene::Scene, renderer: &mut rustudio_render::render::Renderer) {
        for &r in put_off {
            let (Some(sp), Some(old)) = (scene.get(r), self.xf.get(&r).copied()) else { continue };
            if (sp.xf.pos.abs_diff_eq(old.pos, 1e-5) && sp.xf.rot.abs_diff_eq(old.rot, 1e-6)) || !renderer.move_item(r, old, sp.xf) {
                continue;
            }
            self.xf.insert(r, sp.xf);
        }
    }

    fn set(&mut self, r: Ref, xf: Xform, flags: [u32; 4], waiting: bool) {
        if let Some(old) = self.flags.insert(r, flags) {
            for i in 0..4 {
                self.totals[i] -= old[i] as usize;
            }
        }
        for i in 0..4 {
            self.totals[i] += flags[i] as usize;
        }
        self.xf.insert(r, xf);
        if waiting {
            self.waiting.insert(r);
        } else {
            self.waiting.remove(&r);
        }
    }

    fn forget(&mut self, r: Ref) {
        if let Some(old) = self.flags.remove(&r) {
            for i in 0..4 {
                self.totals[i] -= old[i] as usize;
            }
        }
        self.xf.remove(&r);
        self.waiting.remove(&r);
        self.style.remove(&r);
        self.wait_ids.remove(&r);
        self.deferred_set.remove(&r);
        self.skin.remove(&r);
    }

    pub fn totals(&self) -> [usize; 4] {
        self.totals
    }
}

/// A sky ready for the GPU: face size, the mipped cube, its irradiance.
type SkyCube = (u32, Vec<u8>, [Vec3; 6]);
/// What a sky job sends back: the unturned faces (kept for re-turning),
/// the orientation it was turned by, and the sky.
type PreparedSky = (std::sync::Arc<SkyFaces>, Vec3, SkyCube);

/// A skybox's faces before Sky.SkyboxOrientation turns them: square at one
/// size, in the cube layout rustudio draws (+X, −X, +Y, −Y, +Z, −Z).
#[derive(Debug, PartialEq)]
struct SkyFaces {
    size: u32,
    cube: [Vec<u8>; 6],
}

/// The shortest time between two re-turns of an unchanged sky whose
/// SkyboxOrientation keeps changing (seconds of the sim clock). A turn
/// redoes the cube's mips, GGX prefilter and irradiance (~0.1–0.3 s of one
/// worker) and uploads ~30 MB at 1024 px faces; a day-cycle script turning
/// the Sky by 0.3°/s moves it 0.15° (under two texels) between turns.
const SKY_TURN_EVERY_S: f32 = 0.5;

/// Whether to start turning the prepared faces to `want`: the orientation
/// differs from the one drawn, no sky job is running (one at a time, the
/// newest orientation when it starts), and the last turn started at least
/// SKY_TURN_EVERY_S ago.
fn sky_turn_due(shown: Vec3, want: Vec3, job_running: bool, since_last: Option<std::time::Duration>) -> bool {
    want != shown
        && !job_running
        && since_last.is_none_or(|t| t.as_secs_f32() >= SKY_TURN_EVERY_S)
}

/// The prepared faces turned by `orient`, mipped, with their irradiance.
fn turn_sky(base: &SkyFaces, orient: Vec3) -> SkyCube {
    let cube = orient_sky(base.cube.clone(), base.size, orient);
    let irr = rustudio_render::lighting::sky_irradiance(&cube, base.size);
    (base.size, rustudio_render::render::cube_mips(base.size, &cube), irr)
}

/// Decodes the six skybox faces (Bk, Dn, Ft, Lf, Rt, Up) into the cube
/// rustudio draws, with its irradiance; None if any face doesn't decode.
fn prepare_sky(bytes: &[std::sync::Arc<Vec<u8>>], orient: Vec3) -> Option<PreparedSky> {
    let base = std::sync::Arc::new(sky_faces_of(bytes)?);
    let sky = turn_sky(&base, orient);
    Some((base, orient, sky))
}

/// The six faces decoded, squared and laid out as a cube (unturned).
fn sky_faces_of(bytes: &[std::sync::Arc<Vec<u8>>]) -> Option<SkyFaces> {
    let mut imgs = Vec::new();
    for b in bytes {
        imgs.push(rustudio_core::texture::decode(b).ok()?);
    }
        // All faces square at the smallest face's size.
        // Cap on mobile/wasm32 to keep cubemap VRAM bounded on unified-memory devices.
        let max_sky = if cfg!(target_arch = "wasm32") {
            if rustudio_core::rustudio_settings::mobile_ui() { 256 } else { 512 }
        } else if cfg!(target_os = "android") {
            if rustudio_render::gpu_caps::android_is_low_ram() { 256 } else { 512 }
        } else if cfg!(target_os = "ios") {
            if rustudio_render::gpu_caps::ios_is_low_ram() { 256 } else { 512 }
        } else {
            2048
        };
        let size = imgs
            .iter()
            .map(|i| i.width.min(i.height))
            .min()
            .unwrap_or(1)
            .clamp(1, max_sky);
        let fit = |img: &rustudio_core::texture::Rgba| -> Vec<u8> {
            if img.width == size && img.height == size {
                return img.pixels.clone();
            }
            let Some(src) = image::RgbaImage::from_raw(img.width, img.height, img.pixels.clone())
            else {
                return vec![255; (size * size * 4) as usize];
            };
            image::imageops::resize(&src, size, size, image::imageops::FilterType::Triangle)
                .into_raw()
        };
        // Sky order Bk, Dn, Ft, Lf, Rt, Up → cube +X Lf, −X Rt, +Y Up, −Y Dn, +Z Bk, −Z Ft.
        // Round 26: Studio's sky is this cube mirrored left to right (x → −x):
        // looking down its SkyboxDn shows flipped side to side, looking at
        // SkyboxFt too (tools/fidelity skydown), and at 45° between faces it
        // matches with Lf and Rt swapped as well. Unmirrored, the Dn face's
        // brighter edge met the side faces at 45° down as a lighter band
        // (terrain T9). So each face is flipped horizontally, Rt goes to −X
        // and Lf to +X.
        let flip = |mut px: Vec<u8>| -> Vec<u8> {
            let s = size as usize;
            for row in px.chunks_mut(s * 4) {
                for x in 0..s / 2 {
                    for c in 0..4 {
                        row.swap(x * 4 + c, (s - 1 - x) * 4 + c);
                    }
                }
            }
            px
        };
        // The top face turned 90° clockwise and the bottom 90° counter-clockwise
        // (2026-11-05, user: both were a quarter turn off Studio's).
        let rot_cw = |px: Vec<u8>| -> Vec<u8> {
            let s = size as usize;
            let mut out = vec![0u8; px.len()];
            for y in 0..s {
                for x in 0..s {
                    let (nx, ny) = (s - 1 - y, x);
                    out[(ny * s + nx) * 4..(ny * s + nx) * 4 + 4].copy_from_slice(&px[(y * s + x) * 4..(y * s + x) * 4 + 4]);
                }
            }
            out
        };
        let rot_ccw = |px: Vec<u8>| -> Vec<u8> {
            let s = size as usize;
            let mut out = vec![0u8; px.len()];
            for y in 0..s {
                for x in 0..s {
                    let (nx, ny) = (y, s - 1 - x);
                    out[(ny * s + nx) * 4..(ny * s + nx) * 4 + 4].copy_from_slice(&px[(y * s + x) * 4..(y * s + x) * 4 + 4]);
                }
            }
            out
        };
        let cube = [
            flip(fit(&imgs[3])),
            flip(fit(&imgs[4])),
            rot_cw(flip(fit(&imgs[5]))),
            rot_ccw(flip(fit(&imgs[1]))),
            flip(fit(&imgs[0])),
            flip(fit(&imgs[2])),
        ];
    Some(SkyFaces { size, cube })
}

/// Turns a sky cube (+X, −X, +Y, −Y, +Z, −Z faces, wgpu's layout) by
/// Sky.SkyboxOrientation (degrees), as Studio does: each texel toward d takes
/// the unturned sky toward R⁻¹·d, R = Rz·Rx·Ry (Roblox's axis rotations),
/// bilinear within a face. Quarter turns land on texel centres, so they are
/// an exact reshuffle. Done here once, so the drawn sky, its reflections and
/// its irradiance all turn together.
fn orient_sky(cube: [Vec<u8>; 6], size: u32, orient: Vec3) -> [Vec<u8>; 6] {
    if orient == Vec3::ZERO {
        return cube;
    }
    // Measured : one axis at a time
    // turns the sky by that axis's Roblox rotation; (30, 60, 20) matches only
    // with Z·X·Y (Y·X·Z, CFrame.fromOrientation's order, is 50 levels off).
    let r = glam::Mat3::from_rotation_z(orient.z.to_radians())
        * glam::Mat3::from_rotation_x(orient.x.to_radians())
        * glam::Mat3::from_rotation_y(orient.y.to_radians());
    let inv = r.transpose();
    let s = size as usize;
    let fetch = |f: usize, x: usize, y: usize| -> [f32; 4] {
        let o = (y * s + x) * 4;
        let p = &cube[f][o..o + 4];
        [p[0] as f32, p[1] as f32, p[2] as f32, p[3] as f32]
    };
    let sample = |d: Vec3| -> [u8; 4] {
        let a = d.abs();
        // Direction → face and (u, v) in −1..1: the inverse of
        // lighting::sky_irradiance's texel → direction table.
        let (f, u, v) = if a.x >= a.y && a.x >= a.z {
            if d.x > 0.0 { (0, -d.z / a.x, -d.y / a.x) } else { (1, d.z / a.x, -d.y / a.x) }
        } else if a.y >= a.z {
            if d.y > 0.0 { (2, d.x / a.y, d.z / a.y) } else { (3, d.x / a.y, -d.z / a.y) }
        } else if d.z > 0.0 {
            (4, d.x / a.z, -d.y / a.z)
        } else {
            (5, -d.x / a.z, -d.y / a.z)
        };
        let fx = ((u + 1.0) * 0.5 * size as f32 - 0.5).clamp(0.0, size as f32 - 1.0);
        let fy = ((v + 1.0) * 0.5 * size as f32 - 0.5).clamp(0.0, size as f32 - 1.0);
        let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(s - 1), (y0 + 1).min(s - 1));
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let (p00, p10, p01, p11) = (fetch(f, x0, y0), fetch(f, x1, y0), fetch(f, x0, y1), fetch(f, x1, y1));
        let mut out = [0u8; 4];
        for c in 0..4 {
            let top = p00[c] + (p10[c] - p00[c]) * tx;
            let bot = p01[c] + (p11[c] - p01[c]) * tx;
            out[c] = (top + (bot - top) * ty).round().clamp(0.0, 255.0) as u8;
        }
        out
    };
    std::array::from_fn(|f| {
        let mut px = vec![0u8; s * s * 4];
        for y in 0..s {
            for x in 0..s {
                let u = (x as f32 + 0.5) / size as f32 * 2.0 - 1.0;
                let v = (y as f32 + 0.5) / size as f32 * 2.0 - 1.0;
                let d = match f {
                    0 => Vec3::new(1.0, -v, -u),
                    1 => Vec3::new(-1.0, -v, u),
                    2 => Vec3::new(u, 1.0, v),
                    3 => Vec3::new(u, -1.0, -v),
                    4 => Vec3::new(u, -v, 1.0),
                    _ => Vec3::new(-u, -v, -1.0),
                };
                let o = (y * s + x) * 4;
                px[o..o + 4].copy_from_slice(&sample(inv * d));
            }
        }
        px
    })
}


/// The frame's wheel events, in notches each (raw, not egui's smoothed
/// scroll, so each click moves at once); vertical only.
pub fn wheel_events(ctx: &egui::Context) -> Vec<f32> {
    ctx.input(|i| {
        i.raw
            .events
            .iter()
            .filter_map(|e| match e {
                egui::Event::MouseWheel { unit, delta, .. } => Some(match unit {
                    egui::MouseWheelUnit::Line => delta.y,
                    egui::MouseWheelUnit::Point => delta.y / mech::WHEEL_POINTS_PER_NOTCH,
                    egui::MouseWheelUnit::Page => delta.y * 3.0,
                }),
                _ => None,
            })
            .filter(|n| *n != 0.0)
            .collect()
    })
}

/// The frame's wheel notches, summed.
pub fn wheel_notches(ctx: &egui::Context) -> f32 {
    wheel_events(ctx).iter().sum()
}

impl Game {
    pub fn player_viewport(&mut self, ui: &mut egui::Ui, started: rustudio_core::time::Instant) {
        let rect = ui.available_rect_before_wrap();
        self.viewport_rect = rect;
        let ctx = ui.ctx().clone();
        self.note_window_screen_size(ctx.content_rect().size());
        rustudio_render::grass_temporal::tick(&mut self.cam, &ctx);
        let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
        let inspecting_pixel = rustudio_core::profiler::pixel_inspect::armed();
        if inspecting_pixel && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            rustudio_core::profiler::pixel_inspect::set_armed(false);
            ctx.request_repaint();
        }
        let inspecting_pixel = rustudio_core::profiler::pixel_inspect::armed();
        if self.play_game_input() && !inspecting_pixel {
            let delta = ctx.input(|i| i.pointer.delta());
            self.update_game_mouse(&ctx, &resp, delta, &wheel_events(&ctx));
        } else {
            self.release_game_mouse(&ctx);
        }
        if inspecting_pixel && resp.clicked_by(egui::PointerButton::Primary) {
            if let Some(p) = resp.interact_pointer_pos().or_else(|| resp.hover_pos()) {
                if rect.contains(p) && rect.width() > 0.0 && rect.height() > 0.0 {
                    let u = ((p.x - rect.min.x) / rect.width()).clamp(0.0, 1.0);
                    let v = ((p.y - rect.min.y) / rect.height()).clamp(0.0, 1.0);
                    rustudio_core::profiler::pixel_inspect::request_pick(
                        rustudio_core::profiler::pixel_inspect::PixelPickRequest {
                            uv: [u, v],
                            include_shader_probe: rustudio_core::profiler::pixel_inspect::include_shader_probe(),
                        },
                    );
                    ctx.request_repaint();
                }
            }
        }
        {
            let _scope = rustudio_core::bench::scope("vp_scene_sync");
            self.scene.sync(&mut self.doc);
            if self.scene.has_deferred_sync() {
                ctx.request_repaint();
            }
            self.vf_scene.set_viewport_frames(&self.doc, self.gui.viewport_frames());
            self.vf_scene.sync(&mut self.doc);
        }
        let painter = ui.painter_at(rect);
        self.sync_view_draws(&ctx);
        let dt = self.fixed_dt.unwrap_or_else(|| ctx.input(|i| i.stable_dt).min(0.1));
        self.draw_world(&ctx, &painter, rect, Vec::new(), started, dt);
        let shapes_before_gui = ctx.graphics_mut(|g| g.entry(painter.layer_id()).next_idx());
        let mut gui_took = self.draw_view_gui(&ctx, &painter, rect, &resp, true);
        if self.gui.has_unrendered_vfs() && self.renderer.is_some() && self.render_state.is_some() {
            self.vf_scene.set_viewport_frames(&self.doc, self.gui.viewport_frames());
            self.vf_scene.sync(&mut self.doc);
            self.sync_view_draws(&ctx);
            self.render_viewport_frames(&Default::default());
            if !self.gui.has_unrendered_vfs() {
                ctx.graphics_mut(|g| {
                    let list = g.entry(painter.layer_id());
                    let end = list.next_idx();
                    for i in shapes_before_gui.0..end.0 {
                        list.reset_shape(egui::layers::ShapeIdx(i));
                    }
                });
                gui_took = self.draw_view_gui(&ctx, &painter, rect, &resp, true);
            }
        } else {
            self.render_viewport_frames(&Default::default());
        }
        self.finish_view_gui(&ctx, rect, dt);
        self.finish_pixel_inspect();
        self.poll_pixel_inspect(&ctx);
        self.game_viewport(ui, rect, &resp, gui_took);
        self.draw_pixel_inspect_overlay(&ctx, &painter, rect, resp.hover_pos());
    }

    /// Renders one Client window (native OS viewport or in-app floating window)
    /// in multi-window "Server & Clients" mode: its own 3D perspective (from
    /// `win.cam`), its own `PlayerGui` / `CoreGui` (from `win.doc`), and its
    /// own focus-gated mouse/keyboard input routed to the gameplay worker.
    /// Swaps `Game`'s active 3D scene fields (`doc`, `scene`, `draw_cache`,
    /// `draws_asset_gen`, `lighting.lights`, `highlight_index`, `forcefield_index`)
    /// with `play.client_windows[idx]` so `sync_draws`, lighting, clouds,
    /// highlights, and forcefields operate on that Client's own replicated +
    /// local-script DataModel (`win.doc`) rather than the Server DataModel.
    fn swap_client_window_scene(&mut self, idx: usize) -> bool {
        let Game {
            doc,
            scene,
            draw_cache,
            draws_asset_gen,
            vf_scene,
            vf_draw_cache,
            vf_draws_asset_gen,
            lighting,
            highlight_index,
            forcefield_index,
            play,
            ..
        } = self;
        let Some(win) = play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) else {
            return false;
        };
        if win.doc.path.is_none() && doc.path.is_some() {
            win.doc.path = doc.path.clone();
        }
        std::mem::swap(doc, &mut win.doc);
        std::mem::swap(scene, &mut win.scene);
        std::mem::swap(draw_cache, &mut win.draw_cache);
        std::mem::swap(draws_asset_gen, &mut win.draws_asset_gen);
        std::mem::swap(vf_scene, &mut win.vf_scene);
        std::mem::swap(vf_draw_cache, &mut win.vf_draw_cache);
        std::mem::swap(vf_draws_asset_gen, &mut win.vf_draws_asset_gen);
        std::mem::swap(&mut lighting.lights, &mut win.lights);
        std::mem::swap(highlight_index, &mut win.highlight_index);
        std::mem::swap(forcefield_index, &mut win.forcefield_index);
        true
    }

    pub fn render_client_window(
        &mut self,
        ui: &mut egui::Ui,
        idx: usize,
        started: rustudio_core::time::Instant,
        dt: f32,
    ) {
        self.render_client_window_opts(ui, idx, started, dt, true, false);
    }

    /// Whether Client window `idx` should render at full quality & resolution
    /// rather than lightweight background preview quality (`Profile::at(3)` at
    /// 0.75x scale / 24 Hz). Keeping the active Play client (`focused_client`)
    /// at full quality when OS focus leaves the window (e.g. OS screenshot
    /// overlays) avoids dropping the viewport to low quality while capturing.
    pub(crate) fn client_window_high_quality(&self, idx: usize, focused: bool, full_quality: bool) -> bool {
        focused
            || full_quality
            || self.play.as_ref().is_some_and(|s| s.focused_client == Some(idx))
    }

    /// Renders one Client window with explicit `window_focused` and `in_app`
    /// flags. In `in_app` mode, focus is tracked per `egui::Window` inside the
    /// main app and root viewport presents are never skipped. Returns what the
    /// editor's tools over the view need, or None when nothing was drawn.
    pub fn render_client_window_opts(
        &mut self,
        ui: &mut egui::Ui,
        idx: usize,
        started: rustudio_core::time::Instant,
        dt: f32,
        window_focused: bool,
        in_app: bool,
    ) -> Option<ClientView> {
        use egui::viewport::CursorGrab;
        use egui::ViewportCommand as V;

        let rect = ui.available_rect_before_wrap();
        if rect.width() < 2.0 || rect.height() < 2.0 {
            return None;
        }
        // Drain parallel LocalClientWorker frames right before rendering this
        // 3D client viewport so frame N's step (dispatched at the start of
        // play_tick and overlapped with Main's UI pass) lands on frame N.
        self.drain_play_clients_for_render(Some(idx));
        let ctx = ui.ctx().clone();
        self.note_window_screen_size(ctx.content_rect().size());
        let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        let cursor_ready = cursor_focused(&ctx);
        let lost_focus = !cursor_ready && ctx.current_pass_index() == 0;
        let focused = window_focused && ctx.input(|i| i.focused);
        let pointer_delta = ctx.input(|i| i.pointer.delta());
        let wheel = wheel_events(&ctx);
        // The in-game menu belongs to the focused Client (Play Solo: its only
        // one), the Client `dispatch_and_drain_local_clients` hands it to.
        let menu_here = self.play.as_ref().is_some_and(|s| {
            s.focused_client.or_else(|| (!s.multi_client).then_some(0)) == Some(idx)
        });
        let menu_shown = menu_here
            && self.show_core_gui
            && self.play.as_ref().is_some_and(|s| s.game.menu_open);
        let core_menu = self.show_core_gui && rustudio_engine::gui::share().core_menu_open;
        let studio = self.studio_tool_active(Some(idx));
        let modal_open = ctx.memory(|m| m.top_modal_layer()).is_some()
            || egui::Popup::is_any_open(&ctx)
            || ctx.data(|d| d.get_temp::<bool>(egui::Id::new("rustudio_modal_open")).unwrap_or(false));
        let allow_mouse = !self.client_touch_mode() || rustudio_engine::mouse_lock::virtual_mouse_active();
        let on_main_window = ctx.viewport_id() == egui::ViewportId::ROOT;
        // This frame's key presses (not the ones still queued for the client).
        let mut taps: Vec<egui::Key> = Vec::new();

        // 1. Capture window keyboard, mouse lock, and scroll wheel for this Client.
        let (
            slot,
            client_cam,
            lock_center_held,
            now,
            core_scripts,
            flashes,
            kicked,
            full_quality,
            main_grab_snap,
            main_hidden_snap,
        ) = {
            let frame_no = self.frame_no;
            let s = self.play.as_mut()?;
            let now = s.time;
            let win = s.client_windows.get_mut(idx)?;
            win.viewport_rect = rect;
            win.viewport_layer = Some(ui.layer_id());
            win.viewport_widget_id = Some(resp.id);
            win.on_root_window = on_main_window;
            if lost_focus && win.pre_captured_frame != frame_no {
                win.phys.clear();
                win.pending_key_taps.clear();
            }

            if focused {
                let allow_kb = !modal_open && !menu_shown;
                if win.pre_captured_frame == frame_no {
                    // Keyboard was already ingested before `play_tick` this
                    // frame; reuse recorded taps for Escape/menu/hotbar without
                    // double-ingesting into `win.phys` or `win.pending_key_taps`.
                    taps = std::mem::take(&mut win.pre_captured_taps);
                } else if allow_kb {
                    // Read egui_wants_keyboard_input() BEFORE ctx.input() —
                    // ctx.input() holds the Context write lock and calling another
                    // Context reader inside its closure deadlocks on parking_lot::RwLock!
                    let egui_wants_kb = ctx.egui_wants_keyboard_input();
                    ctx.input(|i| {
                        let events = client_events(&i.raw.events, cursor_ready);
                        win.phys.ingest_events(events);
                        if !i.events.is_empty() || i.pointer.delta() != egui::Vec2::ZERO {
                            win.pending_active = true;
                        }
                        if !egui_wants_kb && win.gui.focus.is_none() {
                            for e in events {
                                if let egui::Event::Key {
                                    key,
                                    physical_key,
                                    pressed: true,
                                    repeat: false,
                                    modifiers,
                                    ..
                                } = e
                                {
                                    if !modifiers.ctrl && !modifiers.command && !modifiers.alt {
                                        let phys = physical_key.unwrap_or(*key);
                                        win.pending_key_taps.push((phys, false));
                                        taps.push(phys);
                                    }
                                }
                            }
                        }
                    });
                    let textbox = win.gui.focus.is_some();
                    win.pending_keyboard = Some(crate::play::PlayKeyboard::read(&ctx, textbox, false, false));
                    // Keep Tab for the game (leaderboard) unless a TextBox or egui widget owns keyboard.
                    if !textbox && !egui_wants_kb {
                        ctx.input_mut(|i| {
                            i.consume_key(egui::Modifiers::NONE, egui::Key::Tab);
                        });
                    }
                } else {
                    win.phys.clear();
                    win.pending_keyboard = None;
                    win.pre_captured_taps.clear();
                    // When the native in-game menu is open (without an editor modal),
                    // still collect local taps so Escape/R/L/Enter drive the menu
                    // without leaking keyboard input into the game.
                    if menu_shown && !modal_open {
                        let egui_wants_kb = ctx.egui_wants_keyboard_input();
                        if !egui_wants_kb {
                            ctx.input(|i| {
                                for e in client_events(&i.raw.events, cursor_ready) {
                                    if let egui::Event::Key {
                                        key,
                                        physical_key,
                                        pressed: true,
                                        repeat: false,
                                        modifiers,
                                        ..
                                    } = e
                                    {
                                        if !modifiers.ctrl && !modifiers.command && !modifiers.alt {
                                            taps.push(physical_key.unwrap_or(*key));
                                        }
                                    }
                                }
                            });
                        }
                    }
                }
            } else {
                win.phys.clear();
                win.pending_keyboard = None;
                win.pre_captured_taps.clear();
            }

            // Mouse grab & cursor visibility scoped to THIS Client window.
            let mut behavior = win.mouse_behavior;
            let mut icon = win.mouse_icon;
            if behavior != 0
                && !ctx.input(|i| i.pointer.secondary_down())
                && rustudio_engine::gui_modal::modal_shown(&win.doc, &win.gui.layout)
            {
                behavior = 0;
            }
            // The open in-game menu (native or CoreGui), ErrorPrompt (Kick), or
            // an editor modal/popup frees the mouse, as in a single window.
            let free_for_ui = menu_shown || core_menu || win.kicked.is_some() || modal_open;
            if free_for_ui {
                behavior = 0;
                icon = true;
            } else if !allow_mouse {
                behavior = 0;
            } else if studio {
                // A Studio tool needs the pointer: LockCenter (first person,
                // shift lock) holds it only while the right button turns the
                // camera.
                icon = true;
                if !ctx.input(|i| i.pointer.secondary_down()) {
                    behavior = 0;
                }
            }
            let inside = ctx.input(|i| i.pointer.latest_pos().is_some_and(|p| rect.contains(p)));
            if !window_focused || !cursor_ready {
                win.grab_use_confined = !rustudio_engine::mouse_lock::platform_locks();
                if let Some(g) = win.game_grab.take() {
                    #[cfg(not(target_arch = "wasm32"))]
                    for c in rustudio_engine::mouse_lock::release(g.start, g.confined && cursor_ready) {
                        match c {
                            rustudio_engine::mouse_lock::Cmd::Release => ctx.send_viewport_cmd(V::CursorGrab(CursorGrab::None)),
                            rustudio_engine::mouse_lock::Cmd::MoveTo(p) => ctx.send_viewport_cmd(V::CursorPosition(p)),
                        }
                    }
                    #[cfg(target_arch = "wasm32")]
                    {
                        let _ = g;
                        web_set_pointer_lock(win.client_id, false);
                    }
                }
                if std::mem::take(&mut win.cursor_hidden) {
                    rustudio_engine::mouse_lock::set_cursor_visible(true);
                    #[cfg(not(target_arch = "wasm32"))]
                    ctx.send_viewport_cmd(V::CursorVisible(true));
                    #[cfg(target_arch = "wasm32")]
                    rustudio_core::studio_vfs::set_cursor_visible(true);
                }
            } else {
                // In-app windows only initiate cursor grab while the pointer is
                // hovering this window's 3D viewport (never over title bars,
                // other windows, or the Studio top bar). Allow an active RMB
                // drag on this viewport so fast drags don't miss the 1-frame
                // MouseBehavior round-trip.
                let begin = if !in_app && behavior == 1 {
                    inside
                } else {
                    resp.hovered() || (behavior == 2 && resp.dragged_by(PointerButton::Secondary))
                };
                let want = behavior != 0 && (begin || win.game_grab.is_some());
                if want && win.game_grab.is_none() {
                    let start = ctx
                        .input(|i| i.pointer.latest_pos())
                        .or(resp.hover_pos())
                        .unwrap_or(rect.center());
                    let confined = win.grab_use_confined;
                    win.game_grab = Some(LookGrab { start, confined, frames: 0, moving: 0 });
                    #[cfg(not(target_arch = "wasm32"))]
                    ctx.send_viewport_cmd(V::CursorGrab(if confined {
                        CursorGrab::Confined
                    } else {
                        CursorGrab::Locked
                    }));
                } else if !want {
                    if let Some(g) = win.game_grab.take() {
                        #[cfg(not(target_arch = "wasm32"))]
                        for c in rustudio_engine::mouse_lock::release(g.start, g.confined) {
                            match c {
                                rustudio_engine::mouse_lock::Cmd::Release => ctx.send_viewport_cmd(V::CursorGrab(CursorGrab::None)),
                                rustudio_engine::mouse_lock::Cmd::MoveTo(p) => ctx.send_viewport_cmd(V::CursorPosition(p)),
                            }
                        }
                        #[cfg(target_arch = "wasm32")]
                        {
                            let _ = g;
                            web_set_pointer_lock(win.client_id, false);
                        }
                    }
                }
                let grabbed = win.game_grab.is_some();
                #[cfg(target_arch = "wasm32")]
                {
                    let want_lock = grabbed && rustudio_core::rustudio_settings::pointer_lock();
                    web_set_pointer_lock(win.client_id, want_lock);
                }
                let mut fallback = false;
                if let Some(g) = win.game_grab.as_mut() {
                    g.frames += 1;
                    if !g.confined
                        && g.frames > 3
                        && rustudio_engine::mouse_lock::may_fall_back(rustudio_engine::mouse_lock::platform_locks())
                    {
                        g.moving = if pointer_delta.length() > 24.0 { g.moving + 1 } else { 0 };
                        if g.moving >= 3 {
                            g.confined = true;
                            fallback = true;
                        }
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    if let Some(at) = rustudio_engine::mouse_lock::hold_at(g.start, g.confined) {
                        ctx.send_viewport_cmd(V::CursorPosition(at));
                    }
                }
                if fallback {
                    win.grab_use_confined = true;
                    #[cfg(not(target_arch = "wasm32"))]
                    ctx.send_viewport_cmd(V::CursorGrab(CursorGrab::Confined));
                }
                let hidden = !icon || (grabbed && behavior == 1);
                if hidden != win.cursor_hidden {
                    win.cursor_hidden = hidden;
                    rustudio_engine::mouse_lock::set_cursor_visible(!hidden);
                    #[cfg(not(target_arch = "wasm32"))]
                    ctx.send_viewport_cmd(V::CursorVisible(!hidden));
                    #[cfg(target_arch = "wasm32")]
                    if !hidden || rustudio_core::rustudio_settings::pointer_lock() || !icon {
                        rustudio_core::studio_vfs::set_cursor_visible(!hidden);
                    }
                }
                let first = win.game_grab.as_ref().is_some_and(|g| g.frames <= 1);
                let already_captured_mouse = win.pre_captured_mouse_frame == frame_no;
                let d = if grabbed && first {
                    Vec2::ZERO
                } else if grabbed && !already_captured_mouse {
                    ctx.input(|i| locked_mouse_motion(&i.raw.events, pointer_delta))
                } else {
                    Vec2::ZERO
                };
                let moved = resp.hovered() && pointer_delta != Vec2::ZERO;
                let hover_pos = resp.hover_pos();
                let wheel_sunk = !studio && hover_pos.is_some_and(|p| win.gui.sinks_wheel_at(p));
                let move_sunk = win.gui.sinks_mouse_move();
                let scale = rustudio_core::rustudio_settings::play_mouse_sensitivity();
                if !already_captured_mouse {
                    win.pending_mouse_delta += glam::Vec2::new(d.x * scale, d.y * scale);
                }
                if moved || (!already_captured_mouse && d != Vec2::ZERO) {
                    win.pending_mouse_moved = true;
                    win.pending_mouse_move_processed |= move_sunk;
                }
                if (resp.hovered() || grabbed) && !wheel.is_empty() && win.pre_captured_wheel_frame != frame_no {
                    win.pending_wheel.extend_from_slice(&wheel);
                    win.pending_wheel_processed |= wheel_sunk;
                }
            }

            let lock_center_held = win.game_grab.is_some() && win.mouse_behavior == 1;
            (
                win.client_id,
                win.cam.clone(),
                lock_center_held,
                now,
                win.core_scripts_active,
                win.flashes.clone(),
                win.kicked.clone(),
                win.full_quality,
                win.game_grab.clone(),
                win.cursor_hidden,
            )
        };
        if on_main_window {
            if let Some(g) = main_grab_snap {
                self.client_main_grab = Some((slot, g));
            } else if self.client_main_grab.as_ref().is_some_and(|(id, _)| *id == slot) {
                self.client_main_grab = None;
            }
            if main_hidden_snap {
                self.client_main_cursor_hidden = Some(slot);
            } else if self.client_main_cursor_hidden == Some(slot) {
                self.client_main_cursor_hidden = None;
            }
            rustudio_engine::mouse_lock::set_captured(
                self.client_main_grab.is_some() || self.game_grab.is_some() || self.look_grab.is_some(),
            );
        }

        // 2. Render 3D scene from this Client's camera into its own display slot.
        // The active/focused Client window (or any Client pinned to Full Quality)
        // renders every frame at full quality — including while OS focus
        // temporarily leaves the window (e.g. an OS screenshot overlay or
        // Alt-Tab), whereas keyboard/mouse capture stays gated on `focused`.
        // Background Client windows render at lightweight preview quality on a
        // time-based ~24 Hz cadence (at most one background 3D viewport per
        // frame) and skip both GUI rebuild and swapchain present on unchanged
        // in-between frames (in dedicated single-tab OS windows) so multi-client
        // sessions stay smooth at 60–144+ FPS.
        const BG_VIEWPORT_INTERVAL_S: f32 = 1.0 / 24.0;
        let hi_q = self.client_window_high_quality(idx, focused, full_quality);
        let saved_cam = std::mem::replace(&mut self.cam, client_cam);
        let cached_tex = self.renderer.as_ref().and_then(|r| r.extra_viewport_texture(slot));
        let frame_no = self.frame_no;
        let render_3d = if hi_q || cached_tex.is_none() {
            if let Some(win) = self.play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) {
                win.bg_render_accum_s = 0.0;
            }
            true
        } else {
            self.play.as_mut().map_or(false, |s| {
                let Some(win) = s.client_windows.get_mut(idx) else { return false };
                win.bg_render_accum_s = (win.bg_render_accum_s + dt.clamp(0.0, 0.25)).min(0.25);
                if win.bg_render_accum_s >= BG_VIEWPORT_INTERVAL_S && s.bg_3d_rendered_frame != frame_no {
                    win.bg_render_accum_s = 0.0;
                    s.bg_3d_rendered_frame = frame_no;
                    true
                } else {
                    false
                }
            })
        };
        let ppp = ctx.pixels_per_point();
        let px_size = [
            (rect.width() * ppp).round().max(1.0) as u32,
            (rect.height() * ppp).round().max(1.0) as u32,
        ];
        let has_pointer_or_events = resp.hovered()
            || ctx.input(|i| !i.raw.events.is_empty());
        let inspect_open = self.show_core_gui && rustudio_engine::gui::share().inspect.is_some();
        let can_skip_present = !in_app
            && !hi_q
            && !render_3d
            && cached_tex.is_some()
            && flashes.is_empty()
            && kicked.is_none()
            && !inspect_open
            && !has_pointer_or_events
            && self
                .play
                .as_ref()
                .and_then(|s| s.client_windows.get(idx))
                .is_some_and(|w| {
                    w.painted_frames >= 3
                        && w.last_paint_size == px_size
                        && (w.last_paint_ppp - ppp).abs() < 1e-4
                        && w.game_grab.is_none()
                });
        if can_skip_present {
            if let Some(win) = self.play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) {
                win.effects_accum_dt = (win.effects_accum_dt + self.fixed_dt.unwrap_or(dt))
                    .min(rustudio_core::mech::FX_DT_MAX);
            }
            self.cam = saved_cam;
            #[cfg(not(target_arch = "wasm32"))]
            egui_wgpu::prewarm::skip_viewport_present(ctx.viewport_id());
            return None;
        }
        if let Some(win) = self.play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) {
            if win.last_paint_size != px_size || (win.last_paint_ppp - ppp).abs() >= 1e-4 {
                win.last_paint_size = px_size;
                win.last_paint_ppp = ppp;
                win.painted_frames = 1;
            } else {
                win.painted_frames = win.painted_frames.saturating_add(1);
            }
        }
        let quality = if hi_q {
            self.quality_profile()
        } else {
            Some(rustudio_render::quality::Profile::at(3))
        };
        let mut extra_active = false;
        let mut synced_vf_roots: std::collections::HashSet<Ref> = std::collections::HashSet::new();
        let mut client_vf_snaps: Vec<(u64, Ref)> = Vec::new();
        let fx_step_dt = self.fixed_dt.unwrap_or(dt);
        if let Some(win) = self.play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) {
            win.effects_accum_dt = (win.effects_accum_dt + fx_step_dt).min(rustudio_core::mech::FX_DT_MAX);
        }
        let (tex, wire_texts) = if render_3d {
            let _s3d = rustudio_core::bench::scope("client_win_3d");
            // Keep shared Terrain chunks streaming around this Client's camera
            // even when Server's Tab::Viewport is hidden behind a docked Client tab.
            if self.terrain_drawn.is_none() || self.scene.terrain_dirty {
                self.scene.sync(&mut self.doc);
                if std::mem::take(&mut self.scene.terrain_dirty) {
                    self.sync_terrain();
                }
            }
            let terrain_more = self.sync_terrain_stream();
            self.sync_terrain_params();
            let grass_more = self.sync_terrain_grass();
            if terrain_more || grass_more {
                ctx.request_repaint();
            }
            // Flush any in-flight render-thread submit from the previous window
            // before swapping scene buffers or updating GPU uniforms.
            rustudio_render::render_thread::wait();
            if let (Some(r), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref()) {
                // Swap in this Client window's persistent Target/TextureId/PostFxTargets
                // AND its own per-Client 3D scene items/StaticLayout.
                r.begin_extra_viewport(&rs.device, slot);
                extra_active = true;
            }
            self.collect_client_window_adornments(idx);
            let swapped = self.swap_client_window_scene(idx);
            if swapped {
                // Sync this Client's own Document (`win.doc`) so client-only parts,
                // LocalScript visibility/movement (`Transparency = 1`, `LocalTransparencyModifier`,
                // `ClientParts`, moving client objects), and per-client Lighting/Clouds render
                // accurately instead of showing the Server DataModel's 3D scene.
                self.scene.sync(&mut self.doc);
                if self.scene.has_deferred_sync() {
                    ctx.request_repaint();
                }
                // Sync parts inside the ViewportFrames this Client's GUI drew last
                // frame (plus any pending ViewportFrame:CaptureSnapshotAsync requests
                // targeting this Client's Document).
                let mut vf_roots = self
                    .play
                    .as_ref()
                    .and_then(|s| s.client_windows.get(idx))
                    .map(|w| w.gui.viewport_frames().clone())
                    .unwrap_or_default();
                for (snap_id, vf) in rustudio_engine::gui::vf_snap_pending() {
                    if self.doc.dom.get_by_ref(vf).is_some_and(|i| i.class == "ViewportFrame") {
                        vf_roots.insert(vf);
                        client_vf_snaps.push((snap_id, vf));
                    }
                }
                self.vf_scene.set_viewport_frames(&self.doc, &vf_roots);
                self.vf_scene.sync(&mut self.doc);
                if self.vf_scene.has_deferred_sync() {
                    ctx.request_repaint();
                }
                synced_vf_roots = vf_roots;
                self.sync_draws();
                self.scene.terrain_dirty = false;
            }
            let (wire_lines, wire_texts) = rustudio_engine::runtime::domains::world::misc::wire_geometry(&self.doc);
            let lines: Vec<LineVertex> = wire_lines.into_iter().map(|(pos, color)| LineVertex { pos, color }).collect();
            let scale = rustudio_core::rustudio_settings::performance_value("resolution")
                .parse::<f32>()
                .unwrap_or(100.0)
                / 100.0;
            let res_scale = if hi_q { scale } else { (scale * 0.75).clamp(0.5, 0.75) };
            let ppp = effective_render_ppp(
                ctx.pixels_per_point(),
                ctx.native_pixels_per_point().unwrap_or_else(|| ctx.pixels_per_point()),
                mobile_render_dpr_cap(),
                res_scale,
            );
            let size = [
                (rect.width() * ppp).round().max(1.0) as u32,
                (rect.height() * ppp).round().max(1.0) as u32,
            ];
            let (globals, postfx, lights, shadows, sun_cascades) = self.frame_lighting_opts(rect, hi_q, quality);
            let clouds = quality
                .is_none_or(|p| p.clouds())
                .then(|| rustudio_render::clouds::look(&self.doc))
                .flatten();
            let _sfx = rustudio_core::bench::scope("client_win_fx");
            if self.renderer.is_some() && !env_no_fx() {
                let Game { doc, cam, assets, play, gui, lighting, .. } = self;
                if let Some(win) = play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) {
                    let fx_dt = std::mem::take(&mut win.effects_accum_dt);
                    let doc_dir = doc.path.as_ref().and_then(|p| p.parent()).map(|p| p.to_path_buf());
                    let _ = win.effects.frame(rustudio_render::effects::FrameIn {
                        doc,
                        cam,
                        rect,
                        dt: fx_dt,
                        quality,
                        texture: &mut |id| gui.fx_texture(&ctx, assets, doc_dir.as_deref(), id),
                        light: &lighting.fx,
                        glass: &[],
                        server: None,
                    });
                }
            }
            drop(_sfx);
            let tex = {
                let Game { renderer, render_state, play, cam, water_waves, show_wireframe, .. } = self;
                let (fx, adorn) = match play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) {
                    Some(w) => (w.effects.drawn(), w.frame_adorn.as_slice()),
                    None => (None, &[][..]),
                };
                match (renderer.as_mut(), render_state.as_ref()) {
                    (Some(r), Some(rs)) => {
                        if !hi_q {
                            r.set_preserve_shadow_cache(true);
                        }
                        r.render_with_effects(
                            rs,
                            size,
                            &Frame {
                                globals,
                                postfx,
                                quality,
                                cull_view_proj: cam.view_proj(rect),
                                fov_y: cam.fov_deg.to_radians(),
                                lights: &lights,
                                shadows,
                                immediate_shadows: false,
                                sun_cascades,
                                lines: &lines,
                                sky: cam.ortho.is_none(),
                                water: rustudio_render::water::WaterLook {
                                    time: rustudio_core::sim_clock::since(started).as_secs_f32(),
                                    ..*water_waves
                                },
                                clouds,
                                probe: None,
                                wireframe: *show_wireframe,
                                adorn,
                            },
                            fx,
                        )
                    }
                    _ => None,
                }
            };
            if swapped {
                self.swap_client_window_scene(idx);
            }
            (tex, wire_texts)
        } else {
            (cached_tex, Vec::new())
        };
        match tex {
            Some(id) => {
                painter.image(
                    id,
                    rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            None => {
                painter.rect_filled(rect, 0.0, theme::bg());
            }
        }
        for (p, text, font_size, c) in wire_texts {
            if let Some(at) = self.cam.project(rect, p) {
                let col = Color32::from_rgba_unmultiplied(
                    (c[0].clamp(0.0, 1.0) * 255.0) as u8,
                    (c[1].clamp(0.0, 1.0) * 255.0) as u8,
                    (c[2].clamp(0.0, 1.0) * 255.0) as u8,
                    (c[3] * 255.0) as u8,
                );
                painter.text(at, egui::Align2::LEFT_BOTTOM, text, egui::FontId::monospace(font_size), col);
            }
        }

        // 3. Draw this Client's ScreenGuis / CoreGui / BillboardGuis / SurfaceGuis & handle GUI input.
        // Client windows always render a Client view even while `s.showing == Side::Server`
        // in multi-window Play Solo / multi-client sessions.
        let touch_mode = self.client_touch_mode();
        let native_touch = self.native_touch_mode();
        let vm_active = rustudio_engine::mouse_lock::virtual_mouse_active();
        let vm_holding_lmb = vm_active && ctx.input(|i| i.pointer.primary_down());
        let device = self.device.clone();
        let native_safe = if device.is_none() {
            let s = self.active_native_safe_insets(rect);
            (s[0] > 0.5 || s[1] > 0.5 || s[2] > 0.5 || s[3] > 0.5).then_some(s)
        } else {
            None
        };
        let (gui_rect, gui_painter) = match (&device, native_safe) {
            (Some(v), _) => {
                let mut p = painter.clone();
                p.set_clip_rect(v.screen_rect_dev());
                (v.safe_rect_dev(), p)
            }
            (None, Some(_)) => (self.native_safe_rect(rect), painter.clone()),
            (None, None) => (rect, painter.clone()),
        };
        let client_id = self
            .play
            .as_ref()
            .and_then(|s| s.client_windows.get(idx))
            .map(|w| w.client_id);
        // If another client window held active touches when focus moved away
        // (or this window just lost focus), cancel those fingers on the owning
        // client before clearing shared touch state so Lua CameraInput /
        // thumbstick never keep a ghost finger held down.
        let stale_owner = self.touch_window_owner.filter(|&owner| {
            let has_held = self.multi_touch.has_active() || !self.touch.fingers().is_empty();
            has_held && if Some(owner) == client_id { !focused || lost_focus } else { focused }
        });
        if let Some(owner_id) = stale_owner {
            let t = ctx.input(|i| i.time);
            let mut canceled: Vec<(crate::touch::TouchEvent, bool)> = Vec::new();
            let active_mt = self.multi_touch.active_fingers();
            for (_, eid, gpos) in active_mt {
                let gpe = self.touch_gpe.remove(&eid).unwrap_or(false);
                canceled.push((crate::touch::TouchEvent::Ended { id: eid, pos: gpos }, gpe));
            }
            if !self.touch.fingers().is_empty() {
                let screen = Rect::from_min_size(Pos2::new(0.0, -mech::GUI_TOP_INSET), rect.size());
                let flush = self.touch.step(crate::touch::PointerSample {
                    t,
                    pos: None,
                    down: false,
                    alt: false,
                    shift: false,
                    centre: screen.center(),
                    screen,
                });
                for e in flush {
                    let gpe = match &e {
                        crate::touch::TouchEvent::Ended { id, .. } => {
                            self.touch_gpe.remove(id).unwrap_or(false)
                        }
                        _ => false,
                    };
                    canceled.push((e, gpe));
                }
            }
            self.multi_touch.clear();
            self.touch = Default::default();
            self.touch_gpe.clear();
            self.hotbar_touch_slot.clear();
            self.touch_window_owner = None;
            if let Some(prev_win) = self
                .play
                .as_mut()
                .and_then(|s| s.client_windows.iter_mut().find(|w| w.client_id == owner_id))
            {
                prev_win.gui.cancel_active_touches();
                if !prev_win.gui.events.is_empty() {
                    prev_win.pending_gui_events.append(&mut prev_win.gui.events);
                    prev_win.pending_active = true;
                }
                if !canceled.is_empty() {
                    prev_win.pending_touch_input.extend(canceled);
                    prev_win.pending_active = true;
                }
                if prev_win.touch_tool_latched {
                    prev_win.touch_tool_latched = false;
                    prev_win.pending_input.buttons.push((1, false));
                    prev_win.pending_active = true;
                }
            }
        }
        let mut real_touches: Vec<(egui::TouchId, egui::TouchPhase, Pos2)> = if touch_mode && focused {
            coalesce_touch_moves(ctx.input(|i| {
                client_events(&i.events, cursor_ready)
                    .iter()
                    .filter_map(|e| match e {
                        egui::Event::Touch { id, phase, pos, .. } => Some((*id, *phase, *pos)),
                        _ => None,
                    })
                    .collect()
            }))
        } else {
            Vec::new()
        };
        if touch_mode
            && focused
            && real_touches.is_empty()
            && self.multi_touch.has_active()
            && ctx.input(|i| !i.any_touches() && !i.pointer.any_down())
        {
            for (tid, _, gpos) in self.multi_touch.active_fingers() {
                let win_pos = egui::pos2(gui_rect.left() + gpos.x, gui_rect.top() + gpos.y + mech::GUI_TOP_INSET);
                real_touches.push((tid, egui::TouchPhase::Cancel, win_pos));
            }
        }
        let use_multi_touch = touch_mode
            && focused
            && !menu_shown
            && !studio
            && ((native_touch && !vm_active)
                || !real_touches.is_empty()
                || self.multi_touch.has_active());
        let mut client_touch_events: Vec<(crate::touch::TouchEvent, bool)> = Vec::new();
        let mut touch_hotbar_slots: Vec<usize> = Vec::new();
        let mut touch_hotbar_moves: Vec<(usize, usize)> = Vec::new();

        let emu_touch_id = (touch_mode && !vm_active && !use_multi_touch)
            .then(|| self.touch.pointer_id(ctx.input(|i| i.modifiers.alt)));
        let prev_detail = {
            let mut sh = rustudio_engine::gui::share();
            std::mem::replace(&mut sh.blur_detail, quality.map(|p| p.detail() as u8))
        };
        let doc_dir = self.doc.path.as_ref().and_then(|p| p.parent()).map(|p| p.to_path_buf());
        let client_shapes_before_gui = ctx.graphics_mut(|g| g.entry(painter.layer_id()).next_idx());
        let no_gui = env_no_gui();
        let need_first_vf = {
            let _sgui = rustudio_core::bench::scope("client_win_gui");
            let Game { assets, play, render_state, fixed_dt, show_core_gui, client_core_gui_drawn_pass, .. } = self;
            if let Some(win) = play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) {
                win.gui.world_batches.clear();
                win.gui.begin_vram_frame();
                win.gui.pointer_override = lock_center_held.then(|| rect.center());
                win.gui.device = match (&device, native_safe) {
                    (Some(v), _) => Some(rustudio_engine::gui::DeviceFrame {
                        screen: v.screen_rect_dev(),
                        scale: v.k,
                    }),
                    (None, Some(_)) => Some(rustudio_engine::gui::DeviceFrame {
                        screen: rect,
                        scale: 1.0,
                    }),
                    (None, None) => None,
                };
                win.gui.pointer_map = device.as_ref().map(|v| v.pointer_transform());
                win.gui.touch_id = emu_touch_id;
                win.gui.hide_core_gui = !*show_core_gui;
                win.gui.topbar_chat = Some(win.chat_on);
                win.gui.topbar_inset = win.topbar_inset;
                if !no_gui {
                    if on_main_window && *show_core_gui {
                        client_core_gui_drawn_pass.set(Some(ctx.cumulative_pass_nr()));
                    }
                    let layer = painter.layer_id();
                    let shapes_from = ctx.graphics_mut(|g| g.entry(layer).next_idx());
                    win.gui.sync_roots(&mut win.doc);
                    win.gui.sight_names(&win.doc, &win.scene, win.cam.pos);
                    win.gui.draw(
                        &ctx,
                        &gui_painter,
                        rustudio_engine::gui::DrawIn {
                            render_state: render_state.as_ref(),
                            doc: &win.doc,
                            cam: &win.cam,
                            rect: gui_rect,
                            store: assets,
                            doc_dir: doc_dir.as_deref(),
                            playing: true,
                            fixed_step: fixed_dt.is_some(),
                            roots: rustudio_engine::gui::Roots::View,
                        },
                    );
                    if let Some(v) = &device {
                        let to = ctx.graphics_mut(|g| g.entry(layer).next_idx());
                        ctx.graphics_mut(|g| g.entry(layer).transform_range(shapes_from, to, v.gui_transform()));
                    }
                    win.gui.has_unrendered_vfs()
                } else {
                    false
                }
            } else {
                false
            }
        };
        if !no_gui {
            if need_first_vf && self.renderer.is_some() && self.render_state.is_some() {
                if self.swap_client_window_scene(idx) {
                    let vf_roots = self
                        .play
                        .as_ref()
                        .and_then(|s| s.client_windows.get(idx))
                        .map(|w| w.gui.viewport_frames().clone())
                        .unwrap_or_default();
                    self.vf_scene.set_viewport_frames(&self.doc, &vf_roots);
                    self.vf_scene.sync(&mut self.doc);
                    synced_vf_roots = vf_roots;
                    self.sync_draws();
                    self.swap_client_window_scene(idx);
                }
                let Game { renderer, render_state, play, assets, fixed_dt, .. } = self;
                if let (Some(r), Some(rs), Some(win)) = (
                    renderer.as_mut(),
                    render_state.as_ref(),
                    play.as_mut().and_then(|s| s.client_windows.get_mut(idx)),
                ) {
                    let reqs = win.gui.vf_requests(&win.doc);
                    r.render_viewport_frames(rs, &reqs);
                    win.gui.set_vf_textures(|vf| r.vf_texture(vf));
                    if !win.gui.has_unrendered_vfs() {
                        let layer = painter.layer_id();
                        ctx.graphics_mut(|g| {
                            let list = g.entry(layer);
                            let end = list.next_idx();
                            for i in client_shapes_before_gui.0..end.0 {
                                list.reset_shape(egui::layers::ShapeIdx(i));
                            }
                        });
                        let shapes_from = ctx.graphics_mut(|g| g.entry(layer).next_idx());
                        win.gui.world_batches.clear();
                        win.gui.draw(
                            &ctx,
                            &gui_painter,
                            rustudio_engine::gui::DrawIn {
                                render_state: Some(rs),
                                doc: &win.doc,
                                cam: &win.cam,
                                rect: gui_rect,
                                store: assets,
                                doc_dir: doc_dir.as_deref(),
                                playing: true,
                                fixed_step: fixed_dt.is_some(),
                                roots: rustudio_engine::gui::Roots::View,
                            },
                        );
                        if let Some(v) = &device {
                            let to = ctx.graphics_mut(|g| g.entry(layer).next_idx());
                            ctx.graphics_mut(|g| g.entry(layer).transform_range(shapes_from, to, v.gui_transform()));
                        }
                    }
                }
            }
        }
        let gui_took = {
            let _sgui = rustudio_core::bench::scope("client_win_gui");
            let Game {
                assets,
                play,
                render_state: _,
                fixed_dt: _,
                show_core_gui,
                multi_touch,
                touch_gpe,
                hotbar_touch_slot,
                input_flip,
                ..
            } = self;
            let show_core_gui = *show_core_gui;
            let mut took = false;
            if let Some(win) = play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) {
                if !no_gui {
                    let (image, at) = if lock_center_held {
                        (
                            rustudio_engine::mouse_lock::locked_icon(win.mouse_icon, win.cursor_image.as_deref()),
                            Some(rect.center()),
                        )
                    } else {
                        (
                            (win.mouse_icon && win.game_grab.is_none() && !studio)
                                .then(|| win.cursor_image.clone())
                                .flatten(),
                            ctx.input(|i| i.pointer.latest_pos()).filter(|p| rect.contains(*p)),
                        )
                    };
                    if let (Some(id), Some(at)) = (image, at) {
                        let drawn = win.gui.draw_cursor(&ctx, &painter, assets, doc_dir.as_deref(), &id, at);
                        if drawn && !lock_center_held {
                            ctx.set_cursor_icon(egui::CursorIcon::None);
                        } else if !drawn && lock_center_held {
                            win.gui.draw_cursor(&ctx, &painter, assets, doc_dir.as_deref(), rustudio_engine::mouse_lock::LOCKED_ARROW, at);
                        }
                    }
                }
                if focused && !menu_shown && !rustudio_core::profiler::pixel_inspect::armed() {
                    let native_hotbar_count = if !core_scripts && show_core_gui && !core_menu {
                        win.view
                            .as_ref()
                            .filter(|v| v.backpack_on)
                            .map_or(0, |v| v.hotbar.len())
                    } else {
                        0
                    };
                    let hotbar_rects = rustudio_engine::gui::Gui::hotbar_rects(gui_rect, native_hotbar_count);
                    if studio {
                        // The tool has the pointer: nothing under it is hovered or pressed.
                        win.gui.cancel_active_touches();
                        win.gui.clear_hover();
                        multi_touch.clear();
                        hotbar_touch_slot.clear();
                    } else if use_multi_touch {
                        if !vm_active {
                            win.gui.clear_pointer_hover();
                        }
                        let vp_layer = resp.layer_id;
                        let is_game_layer = |pos: Pos2| -> bool {
                            !dock_separator_claims_point(&ctx, pos)
                                && touch_targets_game_viewport(rect, vp_layer, modal_open, ctx.layer_id_at(pos), pos)
                        };
                        let t = ctx.input(|i| i.time);
                        let gpos_to_win = |gpos: Pos2| {
                            egui::pos2(gui_rect.left() + gpos.x, gui_rect.top() + gpos.y + mech::GUI_TOP_INSET)
                        };
                        let resolved = multi_touch.resolve_batch(&real_touches, is_game_layer, gpos_to_win);
                        let mut gui_touches = Vec::with_capacity(resolved.len());
                        let mut hotbar_claimed: std::collections::HashSet<u32> = std::collections::HashSet::new();
                        for &(_tid, phase, pos, id) in &resolved {
                            let slot_hit = hotbar_rects.iter().position(|r| r.contains(pos));
                            let claimed_by_hotbar = match phase {
                                egui::TouchPhase::Start => {
                                    if let Some(slot) = slot_hit {
                                        hotbar_touch_slot.insert(id, (slot, pos));
                                        true
                                    } else {
                                        false
                                    }
                                }
                                egui::TouchPhase::Move => {
                                    if let Some(entry) = hotbar_touch_slot.get_mut(&id) {
                                        entry.1 = pos;
                                        true
                                    } else {
                                        false
                                    }
                                }
                                egui::TouchPhase::End => {
                                    if let Some((start_slot, _)) = hotbar_touch_slot.remove(&id) {
                                        if slot_hit == Some(start_slot) {
                                            touch_hotbar_slots.push(start_slot);
                                        } else if let Some(end_slot) = slot_hit {
                                            touch_hotbar_moves.push((start_slot, end_slot));
                                        }
                                        true
                                    } else {
                                        false
                                    }
                                }
                                egui::TouchPhase::Cancel => hotbar_touch_slot.remove(&id).is_some(),
                            };
                            if claimed_by_hotbar {
                                hotbar_claimed.insert(id);
                            } else {
                                let phase_u8 = match phase {
                                    egui::TouchPhase::Start => 0u8,
                                    egui::TouchPhase::Move => 1u8,
                                    egui::TouchPhase::End | egui::TouchPhase::Cancel => 2u8,
                                };
                                gui_touches.push((id, phase_u8, pos));
                            }
                        }
                        let gui_hits = win.gui.input_touches(&ctx, gui_rect, &gui_touches);
                        let mut hit_by_id: std::collections::HashMap<u32, bool> =
                            std::collections::HashMap::with_capacity(gui_hits.len() + hotbar_claimed.len());
                        let mut any_took = !hotbar_claimed.is_empty();
                        for (id, hit) in gui_hits {
                            hit_by_id.insert(id, hit);
                            any_took |= hit;
                        }
                        for id in hotbar_claimed {
                            hit_by_id.insert(id, true);
                        }
                        for (tid, phase, win_pos, id) in resolved {
                            let gpos = egui::pos2(
                                win_pos.x - gui_rect.left(),
                                win_pos.y - gui_rect.top() - mech::GUI_TOP_INSET,
                            );
                            let events = multi_touch.feed_with_id(tid, phase, gpos, t, id);
                            let mut ended_gpe: Option<bool> = None;
                            for e in events {
                                use crate::touch::TouchEvent as T;
                                let gpe = match &e {
                                    T::Began { id: eid, .. } => {
                                        let hit = hit_by_id.get(eid).copied().unwrap_or(false);
                                        touch_gpe.insert(*eid, hit);
                                        *input_flip = crate::game::InputFlip::None;
                                        hit
                                    }
                                    T::Moved { id: eid, .. } => touch_gpe.get(eid).copied().unwrap_or(false),
                                    T::Ended { id: eid, .. } => {
                                        let was = touch_gpe.remove(eid).unwrap_or(false);
                                        ended_gpe = Some(was);
                                        was
                                    }
                                    _ => ended_gpe
                                        .or_else(|| touch_gpe.get(&id).copied())
                                        .unwrap_or_else(|| hit_by_id.get(&id).copied().unwrap_or(false)),
                                };
                                client_touch_events.push((e, gpe));
                            }
                        }
                        for (id, e) in multi_touch.tick(t) {
                            let gpe = touch_gpe.get(&id).copied().unwrap_or(false);
                            client_touch_events.push((e, gpe));
                        }
                        let has_touch_edge = real_touches.iter().any(|(_, ph, _)| {
                            matches!(
                                ph,
                                egui::TouchPhase::Start | egui::TouchPhase::End | egui::TouchPhase::Cancel
                            )
                        });
                        if vm_active
                            && !has_touch_edge
                            && !rustudio_engine::mouse_lock::virtual_mouse_frame_buttons().is_empty()
                        {
                            any_took |= win.gui.input(&ctx, &resp, gui_rect);
                        }
                        took = any_took;
                    } else {
                        let over_hotbar = resp
                            .hover_pos()
                            .or_else(|| ctx.input(|i| i.pointer.interact_pos()))
                            .is_some_and(|p| hotbar_rects.iter().any(|r| r.contains(p)));
                        took = win.gui.input(&ctx, &resp, gui_rect) || over_hotbar;
                    }
                    if !studio && win.gui.wheel_sunk() {
                        win.pending_wheel_processed = true;
                    }
                    if !win.gui.keyboard(&ctx, &win.doc) {
                        win.gui.navigate(&ctx, &win.doc);
                    }
                } else if menu_shown {
                    win.gui.cancel_active_touches();
                    win.gui.clear_hover();
                    multi_touch.clear();
                    hotbar_touch_slot.clear();
                }
                win.pending_gui_events.append(&mut win.gui.events);
                if let Some(delta) = win.gui.take_layout_delta() {
                    win.pending_gui_layout_delta.merge(delta);
                }
            }
            took
        };
        rustudio_engine::gui::share().blur_detail = prev_detail;

        // 4. Finish this Client's 3D pass (world GUIs + per-window particles +
        //    postfx, plus forcefields/highlights on the focused Client) and
        //    restore the Main window's render target.
        if render_3d {
            let swapped_fx = self.swap_client_window_scene(idx);
            let ff = if hi_q { self.forcefield_draws() } else { Vec::new() };
            if hi_q && !ff.is_empty() {
                self.forcefield_clock += fx_step_dt.clamp(0.0, 0.1);
            }
            let hl = if hi_q { self.highlight_draws() } else { Vec::new() };
            let curve = rustudio_render::lighting::tone_curve_on(&self.doc).then_some(mech::TONE_CURVE_DEFAULT);
            if swapped_fx {
                self.swap_client_window_scene(idx);
            }
            let Game { renderer, render_state, play, cam, forcefield_clock, .. } = self;
            if let (Some(r), Some(rs)) = (renderer.as_mut(), render_state.as_ref()) {
                if let Some(win) = play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) {
                    let _g = rustudio_core::bench::scope("client_win_vf_render");
                    let mut reqs = win.gui.vf_requests(&win.doc);
                    for &(_, vf) in &client_vf_snaps {
                        let laid = win.gui.vf_size_of(vf);
                        let size = rustudio_engine::gui::vf_snapshot_size(&win.doc, vf, laid);
                        if let Some(req) = rustudio_engine::gui::vf_request_for(&win.doc, vf, size) {
                            reqs.insert(vf, req);
                        }
                    }
                    let had_new_vf_tex = reqs.keys().any(|&vf| r.vf_texture(vf).is_none());
                    r.render_viewport_frames(rs, &reqs);
                    win.gui.set_vf_textures(|vf| r.vf_texture(vf));
                    if had_new_vf_tex || win.gui.viewport_frames().iter().any(|vf| !synced_vf_roots.contains(vf)) {
                        ctx.request_repaint();
                    }
                    for &(snap_id, vf) in &client_vf_snaps {
                        if !reqs.contains_key(&vf) {
                            rustudio_engine::gui::vf_snap_complete(snap_id, String::new());
                        } else if let Some(png) = r.readback_vf_png(rs, vf) {
                            let uri = format!("rbxtemp://rustudio/vf_snap_{snap_id}.png");
                            rustudio_core::assets::register_generated(&uri, png);
                            rustudio_engine::gui::vf_snap_complete(snap_id, uri);
                        }
                    }
                }
                let (world_batches, adorn_list) = match play.as_ref().and_then(|s| s.client_windows.get(idx)) {
                    Some(w) => (w.gui.world_batches.as_slice(), w.frame_adorn.as_slice()),
                    None => (&[][..], &[][..]),
                };
                r.draw_world_gui(rs, ctx.font_texture_update(), world_batches, curve);
                if !ff.is_empty() {
                    r.draw_forcefields(
                        rs,
                        &ff,
                        cam.pos,
                        cam.right(),
                        cam.up(),
                        mech::NEAR,
                        *forcefield_clock,
                    );
                }
                #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
                crate::reshade::Effects::point(&ctx, rect, r);
                r.finish_frame_with_overlays(rs, adorn_list, &hl, hl.len());
                if r.effects_need_repaint() {
                    ctx.request_repaint();
                }
                if extra_active {
                    r.end_extra_viewport(slot);
                }
            }
        }

        // 5. Native fallback chrome while CoreScripts are missing, as
        //    `game_viewport` draws it in a single window: Escape and "." open
        //    the focused Client's in-game menu and emote wheel, then this
        //    Client's own hotbar and the kick banner. (3D Explosion visuals
        //    render in effects.rs.)
        let _ = (flashes, now);
        let native = !core_scripts && self.show_core_gui;
        // Without CoreScripts (or while Core UI is hidden) no script hears
        // Escape: it is the menu's key, and hidden Core UI must not open
        // SettingsHub unseen and hold the character.
        if focused && (!core_scripts || !self.show_core_gui) && taps.contains(&egui::Key::Escape) {
            if let Some(win) = self.play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) {
                win.pending_key_taps.retain(|&(k, _)| k != egui::Key::Escape);
            }
            if !core_scripts && self.show_core_gui && menu_here {
                if crate::emote_wheel::is_open() {
                    crate::emote_wheel::close();
                } else {
                    self.toggle_game_menu();
                }
            }
        }

        if focused && menu_here && self.show_core_gui && taps.contains(&egui::Key::Period) {
            crate::emote_wheel::toggle();
        }
        if menu_here {
            // The fallback TopBar's Pause Menu / Emotes buttons (players_chat_ui.luau).
            let (want_pause_menu, want_emotes) = {
                let mut sh = rustudio_engine::gui::share();
                (
                    std::mem::take(&mut sh.toggle_pause_menu_req),
                    std::mem::take(&mut sh.toggle_emotes_req),
                )
            };
            if want_pause_menu {
                if let Some(s) = self.play.as_mut() {
                    s.game.chat_open = false;
                    if let Some(win) = s.client_windows.get_mut(idx) {
                        if win.gui.focus.take().is_some() {
                            rustudio_engine::gui::share().focus = None;
                        }
                    }
                }
                if !core_scripts {
                    self.toggle_game_menu();
                }
            }
            if want_emotes && self.show_core_gui {
                crate::emote_wheel::toggle();
            }
        }
        let menu = menu_here
            && self.show_core_gui
            && self.play.as_ref().is_some_and(|s| s.game.menu_open);
        // The open menu takes the keys (R, L): the game hears none.
        if focused && menu_here && !core_scripts && self.game_menu_keys(&taps) {
            if let Some(win) = self.play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) {
                win.pending_key_taps.clear();
            }
        }
        let backpack_on = self
            .play
            .as_ref()
            .and_then(|s| s.client_windows.get(idx))
            .and_then(|w| w.view.as_ref())
            .is_none_or(|v| v.backpack_on);
        let mut slots: Vec<usize> = Vec::new();
        let mut slot_moves: Vec<(usize, usize)> = Vec::new();
        let mut drop_tool = false;
        let mut hotbar_drawn = false;
        if native && backpack_on && !menu {
            let Game { play, assets, hotbar_mouse_drag, .. } = self;
            if let Some(win) = play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) {
                let info = win.view.as_ref().map_or(&[][..], |v| &v.hotbar[..]);
                if !info.is_empty() {
                    hotbar_drawn = true;
                    let rects = win.gui.draw_hotbar(&ctx, &painter, assets, doc_dir.as_deref(), rect, info);
                    if focused {
                        let drag = hotbar_mouse_drag
                            .and_then(|from| ctx.input(|i| i.pointer.interact_pos()).map(|pos| (from, pos)));
                        if let Some((from, cur_pos)) = drag {
                            if let Some(&src_r) = rects.get(from) {
                                painter.rect_stroke(
                                    src_r,
                                    2.0,
                                    egui::Stroke::new(2.0, Color32::from_rgba_unmultiplied(255, 255, 255, 160)),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            if let Some(target) = rects.iter().position(|r| r.contains(cur_pos)) {
                                if target != from {
                                    painter.rect_stroke(
                                        rects[target],
                                        2.0,
                                        egui::Stroke::new(2.5, Color32::from_rgb(90, 180, 255)),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                            }
                        }
                        for (n, &r) in rects.iter().enumerate() {
                            let interact =
                                ui.interact(r, ui.id().with(("client_slot", idx, n)), egui::Sense::click_and_drag());
                            if studio {
                                continue;
                            }
                            if interact.drag_started() {
                                *hotbar_mouse_drag = Some(n);
                            }
                            if interact.clicked() && hotbar_mouse_drag.is_none() {
                                slots.push(n);
                            }
                            if interact.hovered() && hotbar_mouse_drag.is_none() && !use_multi_touch {
                                win.gui.draw_hotbar_tip(&ctx, &painter, assets, r, &info[n].tip);
                            }
                        }
                        if let Some(from) = *hotbar_mouse_drag {
                            if ctx.input(|i| !i.pointer.primary_down()) {
                                *hotbar_mouse_drag = None;
                                if let Some(pos) = ctx.input(|i| i.pointer.interact_pos()) {
                                    if let Some(to) = rects.iter().position(|r| r.contains(pos)) {
                                        if to != from {
                                            slot_moves.push((from, to));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if focused && !hotbar_drawn {
            self.hotbar_mouse_drag = None;
        }
        if let Some(msg) = kicked {
            crate::play::game::draw_kicked(&painter, rect, &msg);
        }

        // 6. Pointer ray, ClickDetector clicks, touch events, world mouse buttons, and hotbar keys for this Client.
        let mut slots = slots;
        let mut slot_moves = slot_moves;
        slots.extend(touch_hotbar_slots);
        slot_moves.extend(touch_hotbar_moves);
        let mut pointer = rustudio_engine::mouse_lock::game_pointer(lock_center_held, rect, resp.hover_pos()).map(|p| {
            let ray = self.cam.ray(rect, p);
            let (xy, view) = if let Some(v) = &device {
                let dp = v.to_device(p);
                ([dp.x - v.safe.left, dp.y - v.safe.top], v.safe_size())
            } else {
                ([p.x - rect.left(), p.y - rect.top()], [rect.width(), rect.height()])
            };
            crate::play::game::Pointer {
                origin: ray.origin,
                dir: ray.dir,
                hit: None,
                click: None,
                xy,
                view,
                side: rustudio_engine::runtime::Side::Client,
            }
        });
        let mut touch_events: Vec<(crate::touch::TouchEvent, bool)> = Vec::new();
        let mut touch_ray_clicks: Vec<(crate::play::game::Pointer, u8)> = Vec::new();
        let mut touch_buttons: Vec<(u8, bool)> = Vec::new();
        let over_gui = gui_took
            || menu
            || self
                .play
                .as_ref()
                .and_then(|s| s.client_windows.get(idx))
                .is_some_and(|w| {
                    w.gui.pointer_over_sink()
                        || (studio && resp.hover_pos().is_some_and(|p| w.gui.sinks_pointer_at(p)))
                });
        if focused && touch_mode {
            let screen = if let Some(v) = &device {
                Rect::from_min_size(Pos2::new(0.0, -mech::GUI_TOP_INSET), Vec2::from(v.safe_size()))
            } else {
                Rect::from_min_size(Pos2::new(0.0, -mech::GUI_TOP_INSET), rect.size())
            };
            let centre = screen.center();
            if use_multi_touch {
                if !self.touch.fingers().is_empty() {
                    let t = ctx.input(|i| i.time);
                    let flush = self.touch.step(crate::touch::PointerSample {
                        t,
                        pos: None,
                        down: false,
                        alt: false,
                        shift: false,
                        centre,
                        screen,
                    });
                    for e in flush {
                        let gpe = match &e {
                            crate::touch::TouchEvent::Ended { id, .. } => {
                                self.touch_gpe.remove(id).unwrap_or(false)
                            }
                            _ => false,
                        };
                        touch_events.push((e, gpe));
                    }
                    self.touch = Default::default();
                }
                touch_events.extend(client_touch_events);
                let mut tool_latched = self
                    .play
                    .as_ref()
                    .and_then(|s| s.client_windows.get(idx))
                    .is_some_and(|w| w.touch_tool_latched);
                if !menu {
                    let make_touch_ptr = |gpos: egui::Pos2| -> crate::play::game::Pointer {
                        let win_pos = egui::pos2(gui_rect.left() + gpos.x, gui_rect.top() + gpos.y + mech::GUI_TOP_INSET);
                        let ray = self.cam.ray(rect, win_pos);
                        crate::play::game::Pointer {
                            origin: ray.origin,
                            dir: ray.dir,
                            hit: None,
                            click: None,
                            xy: [win_pos.x - rect.left(), win_pos.y - rect.top()],
                            view: [rect.width(), rect.height()],
                            side: rustudio_engine::runtime::Side::Client,
                        }
                    };
                    for (ev, gpe) in &touch_events {
                        if *gpe {
                            // Even if an End arrives over GUI, release a latched touch tool hold
                            // (without injecting spurious Button1Up on ordinary GUI/hotbar taps).
                            if (tool_latched || touch_buttons.iter().any(|(b, down)| *b == 1 && *down))
                                && !vm_holding_lmb
                                && matches!(
                                    ev,
                                    crate::touch::TouchEvent::LongPress { state: crate::touch::GestureState::End, .. }
                                        | crate::touch::TouchEvent::Ended { .. }
                                )
                            {
                                touch_buttons.push((1, false));
                                tool_latched = false;
                            }
                            continue;
                        }
                        match ev {
                            crate::touch::TouchEvent::Tap { positions } => {
                                if let Some(&gpos) = positions.first() {
                                    let p = make_touch_ptr(gpos);
                                    pointer = Some(p);
                                    touch_ray_clicks.push((p, 1));
                                }
                                touch_buttons.push((1, true));
                                touch_buttons.push((1, false));
                                tool_latched = false;
                            }
                            crate::touch::TouchEvent::LongPress { positions, state } => match state {
                                crate::touch::GestureState::Begin => {
                                    if let Some(&gpos) = positions.first() {
                                        pointer = Some(make_touch_ptr(gpos));
                                    }
                                    touch_buttons.push((1, true));
                                    tool_latched = true;
                                }
                                crate::touch::GestureState::End => {
                                    touch_buttons.push((1, false));
                                    tool_latched = false;
                                }
                                crate::touch::GestureState::Change => {}
                            },
                            _ => {}
                        }
                    }
                }
                // Safety valve: if no fingers are active (or menu opened), release any latched
                // tool activation so a dropped touchcancel never locks tools pressed.
                if (menu || (!self.multi_touch.has_active() && !vm_holding_lmb))
                    && tool_latched
                    && !touch_buttons.iter().any(|(b, down)| *b == 1 && !*down)
                {
                    touch_buttons.push((1, false));
                    tool_latched = false;
                }
                if let Some(win) = self.play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) {
                    win.touch_tool_latched = tool_latched;
                }
            } else if vm_active {
                if !self.touch.fingers().is_empty() {
                    let t = ctx.input(|i| i.time);
                    let flush = self.touch.step(crate::touch::PointerSample {
                        t,
                        pos: None,
                        down: false,
                        alt: false,
                        shift: false,
                        centre,
                        screen,
                    });
                    for e in flush {
                        let gpe = match &e {
                            crate::touch::TouchEvent::Ended { id, .. } => {
                                self.touch_gpe.remove(id).unwrap_or(false)
                            }
                            _ => false,
                        };
                        touch_events.push((e, gpe));
                    }
                    self.touch = Default::default();
                }
            } else if screen.width() > 0.0 && screen.height() > 0.0 {
                let (alt, shift, down, t) =
                    ctx.input(|i| (i.modifiers.alt, i.modifiers.shift, i.pointer.primary_down(), i.time));
                let pos = ctx
                    .input(|i| i.pointer.latest_pos())
                    .filter(|p| rect.contains(*p) || !self.touch.fingers().is_empty())
                    .map(|p| {
                        if let Some(v) = &device {
                            let dp = v.to_device(p);
                            egui::pos2(dp.x - v.safe.left, dp.y - v.safe.top - mech::GUI_TOP_INSET)
                        } else {
                            egui::pos2(p.x - gui_rect.left(), p.y - gui_rect.top() - mech::GUI_TOP_INSET)
                        }
                    });
                let (pressed, released) =
                    ctx.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_released()));
                let touches = !menu && !studio;
                let mut samples = Vec::new();
                if pressed && released && !down && touches {
                    samples.push(crate::touch::PointerSample { t, pos, down: true, alt, shift, centre, screen });
                }
                samples.push(crate::touch::PointerSample { t, pos, down: down && touches, alt, shift, centre, screen });
                let pointer_id = self.touch.pointer_id(alt);
                let stepped: Vec<_> = samples.into_iter().flat_map(|s| self.touch.step(s)).collect();
                for e in stepped {
                    use crate::touch::TouchEvent as T;
                    let gpe = match &e {
                        T::Began { id, .. } => {
                            *self.touch_gpe.entry(*id).or_default() = over_gui;
                            self.input_flip = crate::game::InputFlip::None;
                            over_gui
                        }
                        T::Moved { id, .. } => self.touch_gpe.get(id).copied().unwrap_or(false),
                        T::Ended { id, .. } => self.touch_gpe.remove(id).unwrap_or(false),
                        _ => self.touch_gpe.get(&pointer_id).copied().unwrap_or(over_gui),
                    };
                    touch_events.push((e, gpe));
                }
            }
            if self.multi_touch.has_active() || !self.touch.fingers().is_empty() {
                self.touch_window_owner = client_id;
            } else if self.touch_window_owner == client_id {
                self.touch_window_owner = None;
            }
        } else if !touch_mode && (!self.touch.fingers().is_empty() || self.multi_touch.has_active()) {
            self.touch = Default::default();
            self.multi_touch.clear();
            self.touch_gpe.clear();
            self.hotbar_touch_slot.clear();
            self.touch_window_owner = None;
        }
        if let Some(win) = self.play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) {
            if !focused || lost_focus {
                release_client_buttons(win);
            }
            if focused {
                win.pending_input.pointer = if over_gui {
                    pointer.map(crate::play::game::Pointer::covered)
                } else {
                    pointer
                };
                let suppress_raw_mouse = use_multi_touch && !vm_active;
                let already_captured_buttons = win.pre_captured_buttons_frame == self.frame_no;
                if !suppress_raw_mouse && !already_captured_buttons {
                    if let Some(p) = pointer.filter(|_| !over_gui && cursor_ready) {
                        for (btn, id) in [(PointerButton::Primary, 1u8), (PointerButton::Secondary, 2u8)] {
                            if resp.clicked_by(btn) && !(studio && id == 1) {
                                win.pending_input.ray_clicks.push((p, id));
                            }
                        }
                    }
                    ctx.input(|i| {
                        for e in client_events(&i.events, cursor_ready) {
                            if let egui::Event::PointerButton { pos, button, pressed, .. } = e {
                                let b = match button {
                                    PointerButton::Primary => 1u8,
                                    PointerButton::Secondary => 2u8,
                                    _ => continue,
                                };
                                let was_held = win.world_mouse.is_held(b);
                                if studio && b == 1 && (*pressed || !was_held) {
                                    continue;
                                }
                                let grabbed_here = win.game_grab.is_some();
                                let in_view = grabbed_here || (rect.contains(*pos) && resp.hovered());
                                if resp.hovered() || grabbed_here || (!*pressed && was_held) {
                                    win.pending_uis_mouse.push((b, *pressed, over_gui || !in_view));
                                }
                                if win.world_mouse.event(b, *pressed, in_view && !over_gui && i.focused) {
                                    if *pressed {
                                        win.world_mouse.set_press_pos(b, *pos);
                                    }
                                    win.pending_input.buttons.push((b, *pressed));
                                }
                            }
                        }
                        for (button, b) in [(PointerButton::Primary, 1u8), (PointerButton::Secondary, 2u8)] {
                            if (!i.focused || !i.pointer.button_down(button))
                                && win.world_mouse.event(b, false, false)
                            {
                                win.pending_input.buttons.push((b, false));
                                win.pending_uis_mouse.push((b, false, true));
                            }
                        }
                    });
                } else if suppress_raw_mouse {
                    for b in [1u8, 2u8] {
                        if win.world_mouse.event(b, false, false) {
                            win.pending_input.buttons.push((b, false));
                        }
                    }
                }
                if touch_mode && !vm_active {
                    win.pending_uis_mouse.clear();
                    win.pending_input.buttons.retain(|(b, down)| *b == 1 || !*down);
                }
                win.pending_input.ray_clicks.extend(touch_ray_clicks);
                win.pending_input.buttons.extend(touch_buttons);
                if !touch_events.is_empty() {
                    win.pending_active = true;
                    win.pending_touch_input.extend(touch_events);
                }
                if menu {
                    release_client_buttons(win);
                }
                if !core_scripts
                    && backpack_on
                    && !menu
                    && !ctx.egui_wants_keyboard_input()
                    && win.gui.focus.is_none()
                {
                    use egui::Key::*;
                    let keys = [Num1, Num2, Num3, Num4, Num5, Num6, Num7, Num8, Num9];
                    for k in &taps {
                        if let Some(slot_idx) = keys.iter().position(|cand| cand == k) {
                            slots.push(slot_idx);
                        } else if *k == Backspace {
                            drop_tool = true;
                        }
                    }
                }
                let image_drawn = ctx.output(|o| o.cursor_icon == egui::CursorIcon::None);
                if win.clickable && !over_gui && !lock_center_held && !studio && !image_drawn {
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                }
            }
        }

        // 7. The focused Client's in-game menu (with the InspectMenu) and
        //    emote wheel; the open wheel picks with 1–8 (taking them from the
        //    hotbar) and its "/e" chat goes to this Client.
        if menu_here && !on_main_window {
            self.show_microphone_at(&ctx, rect, !no_gui && self.show_core_gui);
        }
        if native && menu_here {
            self.game_menu(ui, rect);
            if !menu {
                let from = self.play.as_ref().map_or(0, |s| s.game.input.chat.len());
                self.emote_wheel(ui, rect, &mut slots);
                if let Some(s) = self.play.as_mut() {
                    if let Some(win) = s.client_windows.get_mut(idx) {
                        let from = from.min(s.game.input.chat.len());
                        win.pending_input.chat.extend(s.game.input.chat.drain(from..));
                    }
                }
            }
        } else if inspect_open {
            self.inspect_menu(ui, rect);
        }
        if focused && (!slots.is_empty() || !slot_moves.is_empty() || drop_tool) {
            if let Some(win) = self.play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) {
                win.pending_input.slots.append(&mut slots);
                win.pending_input.slot_moves.append(&mut slot_moves);
                win.pending_input.drop_tool |= drop_tool;
            }
        }

        // Restore Main (Server) window camera.
        self.cam = saved_cam;
        Some(ClientView { resp, drawn: render_3d })
    }

    /// Puts Client window `idx`'s document, scene, camera and GUI in place of
    /// the main view's, so the editor's tools work on that client alone; the
    /// same call puts them back. False when there is no such window.
    pub fn swap_client_window_view(&mut self, idx: usize) -> bool {
        if !self.swap_client_window_scene(idx) {
            return false;
        }
        if let Some(win) = self.play.as_mut().and_then(|s| s.client_windows.get_mut(idx)) {
            std::mem::swap(&mut self.cam, &mut win.cam);
            std::mem::swap(&mut self.gui, &mut win.gui);
        }
        true
    }
}

/// One Client window as `render_client_window_opts` drew it.
pub struct ClientView {
    pub resp: egui::Response,
    /// The 3D picture is this frame's (a background window may show the one
    /// it kept).
    pub drawn: bool,
}

/// Packs SurfaceAppearance NormalMap (RG), RoughnessMap (B), and MetalnessMap (A)
/// into a single `w x h` RGBA8 buffer for reduced/tight binding adapters, with a
/// direct copy fast path when dimensions match and texel-center-aligned bilinear
/// resampling (wrap addressing matching `AddressMode::Repeat`) when dimensions differ.
fn pack_surface_maps(
    w: u32,
    h: u32,
    maps: &[Option<std::sync::Arc<rustudio_core::texture::Rgba>>],
) -> Vec<u8> {
    let n = (w as usize) * (h as usize);
    let mut packed = vec![0u8; n * 4];
    for p in packed.chunks_exact_mut(4) {
        p.copy_from_slice(&[128, 128, 255, 0]);
    }
    for (k, map) in maps.iter().take(3).enumerate() {
        let Some(im) = map else { continue };
        let (iw, ih) = (im.width as usize, im.height as usize);
        if iw == 0 || ih == 0 || im.pixels.len() < iw * ih * 4 {
            continue;
        }
        if iw == w as usize && ih == h as usize {
            if k == 0 {
                for (dst, src) in packed.chunks_exact_mut(4).zip(im.pixels.chunks_exact(4)) {
                    dst[0] = src[0];
                    dst[1] = src[1];
                }
            } else {
                let ch = 1 + k;
                for (dst, src) in packed.chunks_exact_mut(4).zip(im.pixels.chunks_exact(4)) {
                    dst[ch] = src[0];
                }
            }
        } else {
            let (wu, hu) = (w as usize, h as usize);
            let iwi = iw as isize;
            let ihi = ih as isize;
            let scale_x = iw as f32 / wu as f32;
            let scale_y = ih as f32 / hu as f32;
            let x_lut: Vec<(usize, usize, f32)> = (0..wu)
                .map(|x| {
                    let sx = (x as f32 + 0.5) * scale_x - 0.5;
                    let x0 = sx.floor() as isize;
                    let fx = sx - x0 as f32;
                    let ix0 = x0.rem_euclid(iwi) as usize * 4;
                    let ix1 = (x0 + 1).rem_euclid(iwi) as usize * 4;
                    (ix0, ix1, fx)
                })
                .collect();
            let row_stride = iw * 4;
            let bilerp = |p00: u8, p10: u8, p01: u8, p11: u8, fx: f32, fy: f32| -> u8 {
                let top = p00 as f32 + (p10 as f32 - p00 as f32) * fx;
                let bot = p01 as f32 + (p11 as f32 - p01 as f32) * fx;
                (top + (bot - top) * fy + 0.5).clamp(0.0, 255.0) as u8
            };
            for y in 0..hu {
                let sy = (y as f32 + 0.5) * scale_y - 0.5;
                let y0 = sy.floor() as isize;
                let fy = sy - y0 as f32;
                let row0 = y0.rem_euclid(ihi) as usize * row_stride;
                let row1 = (y0 + 1).rem_euclid(ihi) as usize * row_stride;
                let row_dst = y * wu * 4;
                if k == 0 {
                    for (x, &(ix0, ix1, fx)) in x_lut.iter().enumerate() {
                        let at = row_dst + x * 4;
                        packed[at] = bilerp(
                            im.pixels[row0 + ix0],
                            im.pixels[row0 + ix1],
                            im.pixels[row1 + ix0],
                            im.pixels[row1 + ix1],
                            fx,
                            fy,
                        );
                        packed[at + 1] = bilerp(
                            im.pixels[row0 + ix0 + 1],
                            im.pixels[row0 + ix1 + 1],
                            im.pixels[row1 + ix0 + 1],
                            im.pixels[row1 + ix1 + 1],
                            fx,
                            fy,
                        );
                    }
                } else {
                    let ch = 1 + k;
                    for (x, &(ix0, ix1, fx)) in x_lut.iter().enumerate() {
                        packed[row_dst + x * 4 + ch] = bilerp(
                            im.pixels[row0 + ix0],
                            im.pixels[row0 + ix1],
                            im.pixels[row1 + ix0],
                            im.pixels[row1 + ix1],
                            fx,
                            fy,
                        );
                    }
                }
            }
        }
    }
    packed
}

#[cfg(test)]
#[test]
fn glass_binds_coverage_maps_in_both_material_tables() {
    assert!(uses_part_pack(3.0, 1568));
    assert!(!uses_part_pack(3.0, 1584));
    for modern in [false, true] {
        let pack = rustudio_render::matpack::entry(1568, modern).unwrap().pack;
        let constants = rustudio_render::matpack::full_consts(pack).unwrap();
        assert_eq!(constants[0], 10.0, "expected Glass shader parameters");
    }
}

#[cfg(test)]
#[test]
fn terrain_grass_requires_decoration_and_positive_length() {
    assert!(terrain_grass_enabled(0, true, 0.7));
    assert!(!terrain_grass_enabled(0, false, 0.7));
    assert!(!terrain_grass_enabled(0, true, 0.0));
    assert!(!terrain_grass_enabled(0, true, -0.1));
    assert!(!terrain_grass_enabled(2, true, 0.7));
}

#[cfg(test)]
mod sky_turn_tests {
    use super::*;
    use std::time::Duration;

    fn png(rgb: [u8; 3]) -> std::sync::Arc<Vec<u8>> {
        let img = image::RgbaImage::from_fn(16, 16, |x, y| {
            image::Rgba([rgb[0].wrapping_add(x as u8 * 8), rgb[1].wrapping_add(y as u8 * 8), rgb[2], 255])
        });
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        std::sync::Arc::new(out.into_inner())
    }

    fn faces() -> Vec<std::sync::Arc<Vec<u8>>> {
        [[200, 0, 0], [0, 200, 0], [0, 0, 200], [200, 200, 0], [0, 200, 200], [200, 0, 200]]
            .into_iter()
            .map(png)
            .collect()
    }

    /// A sky re-turned from the kept faces is the sky prepared from the
    /// files at that orientation (the kept faces stay unturned).
    #[test]
    fn re_turning_the_kept_faces_matches_a_fresh_sky() {
        let bytes = faces();
        let (base, at, first) = prepare_sky(&bytes, Vec3::new(0.0, 10.0, 0.0)).unwrap();
        assert_eq!(at, Vec3::new(0.0, 10.0, 0.0));
        let to = Vec3::new(0.0, 37.5, 5.0);
        let (_, _, fresh) = prepare_sky(&bytes, to).unwrap();
        let again = turn_sky(&base, to);
        assert_eq!(again.0, fresh.0);
        assert!(again.1 == fresh.1, "re-turned cube differs from a fresh one");
        assert_eq!(again.2, fresh.2);
        assert!(first.1 != again.1, "the orientation changed nothing");
        assert_eq!(*base, sky_faces_of(&bytes).unwrap());
    }

    /// One turn at a time, none while the orientation is the drawn one, and
    /// a sky turning every frame re-turns at most every SKY_TURN_EVERY_S.
    #[test]
    fn a_turning_sky_is_re_turned_at_a_bounded_rate() {
        let a = Vec3::ZERO;
        let b = Vec3::new(0.0, 0.005, 0.0);
        let long = Some(Duration::from_secs_f32(SKY_TURN_EVERY_S));
        assert!(!sky_turn_due(a, a, false, long));
        assert!(sky_turn_due(a, b, false, long));
        assert!(sky_turn_due(a, b, false, None));
        assert!(!sky_turn_due(a, b, true, long));
        assert!(!sky_turn_due(a, b, false, Some(Duration::from_millis(16))));
        // 60 frames a second for 10 s, a turn taking 0.2 s.
        let (mut shown, mut job_end, mut last, mut turns) = (Vec3::ZERO, None::<f32>, None::<f32>, 0);
        for frame in 0..600 {
            let t = frame as f32 / 60.0;
            if job_end.is_some_and(|e| t >= e) {
                job_end = None;
            }
            let want = Vec3::new(0.0, 0.3 * t, 0.0);
            if sky_turn_due(shown, want, job_end.is_some(), last.map(|l| Duration::from_secs_f32(t - l))) {
                shown = want;
                last = Some(t);
                job_end = Some(t + 0.2);
                turns += 1;
            }
        }
        assert!((18..=21).contains(&turns), "{turns} turns in 10 s");
    }

    /// Flat water's mesh and the camera fog must cross the same level,
    /// including a partially filled top voxel at a negative elevation.
    #[test]
    fn terrain_water_surface_matches_camera_fog() {
        use rustudio_core::terrain::{self, Voxels};
        for (row, occupancy) in [(0, 1.0), (-2, 0.5), (0, 0.62)] {
            let mut voxels = Voxels::empty();
            for x in 0..4 {
                for z in 0..4 {
                    voxels.set([x, row - 1, z], terrain::WATER, 1.0);
                    voxels.set([x, row, z], terrain::WATER, occupancy);
                }
            }
            let expected = (row as f32 + voxels.water(1, row, 1)) * terrain::VOXEL;
            let top = terrain::build_water_meshes(&voxels).iter()
                .flat_map(|m| m.positions.iter().map(|p| p[1]))
                .fold(f32::NEG_INFINITY, f32::max);
            assert!((top - expected).abs() < 1e-4, "mesh={top}, water={expected}");
            assert!(voxels.under_drawn_water([8.0, top - 0.1, 8.0]));
            assert!(!voxels.under_drawn_water([8.0, top + 0.1, 8.0]));
        }
    }

    /// A full scene rebuild on the same `Document` (e.g. `mark_all()` or
    /// `Reader::Scene` falling behind while hidden on another workspace) calls
    /// `renderer.clear_items()`, which wipes the terrain water item. `sync_terrain`
    /// must re-upload water even though `doc.id`, `terrain`, and voxels match.
    #[test]
    fn terrain_water_survives_full_scene_rebuild_on_same_doc() {
        let instance = egui_wgpu::wgpu::Instance::default();
        let Some(adapter) = rustudio_render::gpu_caps::block_on(
            instance.request_adapter(&egui_wgpu::wgpu::RequestAdapterOptions::default()),
        )
        .ok() else {
            return;
        };
        let limits = rustudio_render::gpu_caps::required_limits(&adapter.limits());
        let desc = egui_wgpu::wgpu::DeviceDescriptor {
            required_limits: limits,
            required_features: adapter.features()
                & egui_wgpu::wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES,
            ..Default::default()
        };
        let (device, queue) =
            rustudio_render::gpu_caps::block_on(adapter.request_device(&desc)).expect("gpu device");
        let caps = rustudio_render::gpu_caps::GpuCaps::of_adapter(&adapter, &device);
        let renderer = rustudio_render::render::Renderer::with_caps(&device, &queue, &caps);
        let rs = egui_wgpu::RenderState {
            adapter,
            available_adapters: Vec::new(),
            instance,
            device: device.clone(),
            queue,
            target_format: egui_wgpu::wgpu::TextureFormat::Rgba8Unorm,
            renderer: std::sync::Arc::new(egui::mutex::RwLock::new(egui_wgpu::Renderer::new(
                &device,
                egui_wgpu::wgpu::TextureFormat::Rgba8Unorm,
                Default::default(),
            ))),
            surface_config: egui_wgpu::SurfaceConfig::LOW_LATENCY,
        };

        let mut doc = rustudio_core::doc::Document::new_place();
        let ws = doc.workspace().expect("Workspace");
        let terrain = doc
            .find_child(ws, "Terrain")
            .unwrap_or_else(|| doc.dom.insert(ws, rbx_dom_weak::InstanceBuilder::new("Terrain")));
        let mut voxels = rustudio_core::terrain::Voxels::empty();
        for x in 0..4 {
            for z in 0..4 {
                voxels.set([x, 0, z], rustudio_core::terrain::WATER, 1.0);
            }
        }
        doc.dom.get_by_ref_mut(terrain).unwrap().properties.insert(
            rbx_dom_weak::ustr("SmoothGrid"),
            Variant::BinaryString(rbx_dom_weak::types::BinaryString::from(voxels.encode())),
        );

        let mut game = Game::new(Some(rs));
        game.doc = doc;
        game.renderer = Some(Box::new(renderer));
        let ctx = egui::Context::default();

        game.scene.sync(&mut game.doc);
        game.sync_view_draws(&ctx);
        assert!(
            game.renderer
                .as_ref()
                .unwrap()
                .terrain_water_chunk_count()
                > 0,
            "initial sync should upload chunked terrain water"
        );

        // A full water voxel row ends at y=4. The uploaded chunked water mesh
        // must retain that world-space top, not y=2 (a second WATER_RAY_DROP).
        let assert_water_height = |game: &Game| {
            let renderer = game.renderer.as_ref().unwrap();
            assert!(renderer.terrain_water_chunk_count() > 0);
            let (_, hi) = renderer.terrain_water_bounds().expect("water bounds");
            let top = hi.y;
            assert!((top - 4.0).abs() < 1e-4, "uploaded water top: {top}");
            assert!(voxels.under_drawn_water([8.0, top - 0.1, 8.0]));
            assert!(!voxels.under_drawn_water([8.0, top + 0.1, 8.0]));
        };
        assert_water_height(&game);

        // Simulate Reader::Scene falling behind JOURNAL_READER_LAG while hidden.
        game.doc.mark_all();
        game.scene.sync(&mut game.doc);
        game.sync_view_draws(&ctx);
        assert!(
            game.renderer
                .as_ref()
                .unwrap()
                .terrain_water_chunk_count()
                > 0,
            "terrain water must survive a full scene rebuild on the same document"
        );
        assert_water_height(&game);
    }

    /// A part whose redraw the frame's draw budget put off
    /// (`DrawCache::put_off`) is drawn where its part is now: a walking
    /// character's limbs, re-read as they moved, were drawn where they had
    /// been while the rest of the body went on.
    #[test]
    fn a_part_waiting_for_its_redraw_is_drawn_where_it_is() {
        let instance = egui_wgpu::wgpu::Instance::default();
        let Some(adapter) = rustudio_render::gpu_caps::block_on(
            instance.request_adapter(&egui_wgpu::wgpu::RequestAdapterOptions::default()),
        )
        .ok() else {
            return;
        };
        let limits = rustudio_render::gpu_caps::required_limits(&adapter.limits());
        let desc = egui_wgpu::wgpu::DeviceDescriptor {
            required_limits: limits,
            required_features: adapter.features()
                & egui_wgpu::wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES,
            ..Default::default()
        };
        let (device, queue) =
            rustudio_render::gpu_caps::block_on(adapter.request_device(&desc)).expect("gpu device");
        let caps = rustudio_render::gpu_caps::GpuCaps::of_adapter(&adapter, &device);
        let renderer = rustudio_render::render::Renderer::with_caps(&device, &queue, &caps);
        let rs = egui_wgpu::RenderState {
            adapter,
            available_adapters: Vec::new(),
            instance,
            device: device.clone(),
            queue,
            target_format: egui_wgpu::wgpu::TextureFormat::Rgba8Unorm,
            renderer: std::sync::Arc::new(egui::mutex::RwLock::new(egui_wgpu::Renderer::new(
                &device,
                egui_wgpu::wgpu::TextureFormat::Rgba8Unorm,
                Default::default(),
            ))),
            surface_config: egui_wgpu::SurfaceConfig::LOW_LATENCY,
        };
        let at = |x: f32| {
            Variant::CFrame(Xform { pos: glam::Vec3::new(x, 5.0, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe())
        };
        let mut doc = rustudio_core::doc::Document::new_place();
        let ws = doc.workspace().expect("Workspace");
        let limb = doc.dom.insert(ws, rbx_dom_weak::InstanceBuilder::new("Part").with_name("LeftLowerLeg").with_property("CFrame", at(0.0)));
        let mut game = Game::new(Some(rs));
        game.doc = doc;
        game.renderer = Some(Box::new(renderer));
        let ctx = egui::Context::default();
        game.scene.sync(&mut game.doc);
        game.sync_view_draws(&ctx);
        let drawn_x = |game: &Game| {
            game.renderer.as_ref().unwrap().item_draws(limb).and_then(|d| d.first()).map(|d| d.xf.pos.x).expect("drawn")
        };
        assert!(drawn_x(&game).abs() < 1e-4);

        // A frame re-reads the limb (a property besides its CFrame changed)
        // as it moves 4 studs, and the budget puts its redraw off.
        game.doc.set_prop_live(limb, rbx_dom_weak::ustr("Size"), Variant::Vector3(rbx_dom_weak::types::Vector3::new(1.0, 2.0, 1.0)));
        game.doc.set_prop_live(limb, rbx_dom_weak::ustr("CFrame"), at(4.0));
        game.scene.sync(&mut game.doc);
        assert!(game.scene.take_changes().changed.contains(&limb));
        let put_off = game.draw_cache.put_off(glam::Vec3::new(4.0, 5.0, 0.0), limb);
        game.draw_cache.follow(&[put_off], &game.scene, game.renderer.as_mut().unwrap());
        assert!((drawn_x(&game) - 4.0).abs() < 1e-4, "drawn at x {}", drawn_x(&game));
    }

    /// Solid terrain and water chunks must stream only the chunks nearest to the
    /// camera within the configured chunk/byte budget and evict distant chunks
    /// when the camera moves across a multi-chunk world.
    #[test]
    fn terrain_solid_and_water_stream_nearest_chunks_within_budget() {
        let instance = egui_wgpu::wgpu::Instance::default();
        let Some(adapter) = rustudio_render::gpu_caps::block_on(
            instance.request_adapter(&egui_wgpu::wgpu::RequestAdapterOptions::default()),
        )
        .ok() else {
            return;
        };
        let limits = rustudio_render::gpu_caps::required_limits(&adapter.limits());
        let desc = egui_wgpu::wgpu::DeviceDescriptor {
            required_limits: limits,
            required_features: adapter.features()
                & egui_wgpu::wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES,
            ..Default::default()
        };
        let (device, queue) =
            rustudio_render::gpu_caps::block_on(adapter.request_device(&desc)).expect("gpu device");
        let caps = rustudio_render::gpu_caps::GpuCaps::of_adapter(&adapter, &device);
        let mut renderer = rustudio_render::render::Renderer::with_caps(&device, &queue, &caps);
        let tiny_budget = rustudio_render::terrain_stream::StreamBudget {
            max_chunks: 4,
            max_bytes: 64 * 1024 * 1024,
            first_frame_batch: 4,
            per_frame_batch: 4,
            eager_small_limit: 2,
        };
        renderer.terrain_stream.solid.set_budget(tiny_budget);
        renderer.terrain_stream.water.set_budget(tiny_budget);

        let rs = egui_wgpu::RenderState {
            adapter,
            available_adapters: Vec::new(),
            instance,
            device: device.clone(),
            queue,
            target_format: egui_wgpu::wgpu::TextureFormat::Rgba8Unorm,
            renderer: std::sync::Arc::new(egui::mutex::RwLock::new(egui_wgpu::Renderer::new(
                &device,
                egui_wgpu::wgpu::TextureFormat::Rgba8Unorm,
                Default::default(),
            ))),
            surface_config: egui_wgpu::SurfaceConfig::LOW_LATENCY,
        };

        let mut doc = rustudio_core::doc::Document::new_place();
        let ws = doc.workspace().expect("Workspace");
        let terrain = doc
            .find_child(ws, "Terrain")
            .unwrap_or_else(|| doc.dom.insert(ws, rbx_dom_weak::InstanceBuilder::new("Terrain")));

        // 10 separated chunks along +X (each with both solid grass and water).
        let mut voxels = rustudio_core::terrain::Voxels::empty();
        for cx in 0..10i32 {
            let bx = cx * 32 + 4;
            for dx in 0..4 {
                for dz in 0..4 {
                    voxels.set([bx + dx, 0, 4 + dz], 2, 1.0);
                    voxels.set([bx + dx, 0, 12 + dz], rustudio_core::terrain::WATER, 1.0);
                }
            }
        }
        doc.dom.get_by_ref_mut(terrain).unwrap().properties.insert(
            rbx_dom_weak::ustr("SmoothGrid"),
            Variant::BinaryString(rbx_dom_weak::types::BinaryString::from(voxels.encode())),
        );

        let mut game = Game::new(Some(rs));
        game.doc = doc;
        game.renderer = Some(Box::new(renderer));
        game.fixed_dt = Some(1.0 / 60.0);
        game.cam.pos = Vec3::new(32.0, 20.0, 32.0);
        let ctx = egui::Context::default();

        game.scene.sync(&mut game.doc);
        game.sync_view_draws(&ctx);
        {
            let r = game.renderer.as_ref().unwrap();
            assert!(r.terrain_chunk_count() <= 4 && r.terrain_chunk_count() > 0);
            assert!(r.terrain_water_chunk_count() <= 4 && r.terrain_water_chunk_count() > 0);
            assert!(r.terrain_stream.solid.is_resident(&[0, 0, 0]));
            assert!(!r.terrain_stream.solid.is_resident(&[9, 0, 0]));
            assert!(r.terrain_stream.water.is_resident(&[0, 0, 0]));
            assert!(!r.terrain_stream.water.is_resident(&[9, 0, 0]));
            // Distant macro-tiles must cover out-of-budget far chunks (no circular cutoff).
            let far_tile = rustudio_render::terrain_stream::distant_tile_key([9, 0, 0]);
            assert!(r.terrain_distant_chunk_count() > 0);
            assert!(r.terrain_distant_water_chunk_count() > 0);
            assert!(r.terrain_stream.distant_solid.is_resident(&far_tile));
            assert!(r.terrain_stream.distant_water.is_resident(&far_tile));
            let (_, hi) = r.terrain_water_bounds().expect("water bounds near origin");
            assert!((hi.y - 4.0).abs() < 1e-4, "WATER_RAY_DROP parity: {hi:?}");
        }

        // Move camera to chunk [9, 0, 0]: origin chunks evict and far chunks stream in.
        game.cam.pos = Vec3::new(9.0 * 128.0 + 32.0, 20.0, 32.0);
        game.sync_view_draws(&ctx);
        {
            let r = game.renderer.as_ref().unwrap();
            assert!(r.terrain_chunk_count() <= 4 && r.terrain_chunk_count() > 0);
            assert!(r.terrain_water_chunk_count() <= 4 && r.terrain_water_chunk_count() > 0);
            assert!(r.terrain_stream.solid.is_resident(&[9, 0, 0]));
            assert!(!r.terrain_stream.solid.is_resident(&[0, 0, 0]));
            assert!(r.terrain_stream.water.is_resident(&[9, 0, 0]));
            assert!(!r.terrain_stream.water.is_resident(&[0, 0, 0]));
            // Evicted origin chunks seamlessly fall back to distant macro-tiles.
            let orig_tile = rustudio_render::terrain_stream::distant_tile_key([0, 0, 0]);
            assert!(r.terrain_stream.distant_solid.is_resident(&orig_tile));
            assert!(r.terrain_stream.distant_water.is_resident(&orig_tile));
        }
    }
}

/// Whether an `egui_dock` separator hit strip, touch grab notch, or active
/// separator drag claims `pos` on the current `egui` pass (stored in shared
/// `ctx.data` by `egui_dock` before leaf tabs render).
pub(crate) fn dock_separator_claims_point(ctx: &egui::Context, pos: Pos2) -> bool {
    let pass_nr = ctx.cumulative_pass_nr();
    ctx.data(|d| {
        let dragging = d
            .get_temp::<(u64, bool, bool)>(egui::Id::new("egui_dock_separator_drag_state"))
            .is_some_and(|(p, cur, prev)| p == pass_nr && (cur || prev));
        if dragging {
            return true;
        }
        d.get_temp::<(u64, Vec<Rect>)>(egui::Id::new("egui_dock_separator_hit_rects"))
            .is_some_and(|(p, rects)| p == pass_nr && rects.iter().any(|r| r.contains(pos)))
    })
}

/// Whether a `TouchPhase::Start` at `pos` targets the active Play viewport
/// rather than a sibling docked panel (Explorer, Properties, Output, Ribbon in
/// Desktop UI), an overlying window/popup, or a modal dialog.
pub(crate) fn touch_targets_game_viewport(
    rect: Rect,
    vp_layer: egui::LayerId,
    modal_open: bool,
    top_layer_at_pos: Option<egui::LayerId>,
    pos: Pos2,
) -> bool {
    if modal_open || !rect.contains(pos) {
        return false;
    }
    match top_layer_at_pos {
        None => true,
        Some(l) => l == vp_layer,
    }
}

/// Collapse multiple `TouchPhase::Move` samples for the same finger within a
/// single UI frame (e.g. 120Hz iOS touch digitizer vs 44-60 FPS frames) into a
/// single `Move` at the finger's latest position, preserving `Start`/`End`/`Cancel`
/// ordering and interleaved multi-touch fingers.
fn coalesce_touch_moves(
    touches: Vec<(egui::TouchId, egui::TouchPhase, Pos2)>,
) -> Vec<(egui::TouchId, egui::TouchPhase, Pos2)> {
    let mut out: Vec<(egui::TouchId, egui::TouchPhase, Pos2)> = Vec::with_capacity(touches.len());
    let mut last_move: std::collections::HashMap<u64, usize> =
        std::collections::HashMap::new();
    for (id, phase, pos) in touches {
        if matches!(phase, egui::TouchPhase::Move) {
            if let Some(&idx) = last_move.get(&id.0) {
                out[idx].2 = pos;
                continue;
            }
            last_move.insert(id.0, out.len());
        } else {
            last_move.remove(&id.0);
        }
        out.push((id, phase, pos));
    }
    out
}

/// Coalesces rapid viewport pixel size changes during interactive window/dock
/// resizing so the 3D renderer keeps using its existing GPU render targets
/// while dragging, then reallocates once when the size settles for `settle`.
fn debounce_viewport_resize(
    cur: Option<[u32; 2]>,
    desired: [u32; 2],
    pending: &mut Option<([u32; 2], rustudio_core::time::Instant)>,
    now: rustudio_core::time::Instant,
    settle: std::time::Duration,
) -> ([u32; 2], Option<std::time::Duration>) {
    let Some(cur) = cur else {
        *pending = None;
        return (desired, None);
    };
    if cur == desired {
        *pending = None;
        return (desired, None);
    }
    // Snap immediately on large discrete jumps (e.g. maximize/restore).
    let large_jump = desired[0] > cur[0].saturating_mul(2)
        || cur[0] > desired[0].saturating_mul(2)
        || desired[1] > cur[1].saturating_mul(2)
        || cur[1] > desired[1].saturating_mul(2);
    if large_jump {
        *pending = None;
        return (desired, None);
    }
    if let Some((prev_desired, since)) = *pending {
        if prev_desired == desired {
            let elapsed = now.saturating_duration_since(since);
            if elapsed >= settle {
                *pending = None;
                return (desired, None);
            }
            return (cur, Some(settle - elapsed));
        }
    }
    *pending = Some((desired, now));
    (cur, Some(settle))
}

#[cfg(test)]
mod decal_tests {
    use super::*;

    /// Through a SpecialMesh's own UVs a Decal shows its image once and a
    /// Texture repeats it. Only on a Head do the tiling's numbers count: a
    /// Head whose mesh is drawn at 0.8 (Size 2, 1, 1) shows a Texture with
    /// StudsPerTile 0.8 at the size of a Decal in Studio.
    #[test]
    fn mesh_uv_tiling_counts_only_on_a_head() {
        let head = |x: f32, y: f32| Some(Vec3::new(x, y, x));
        assert_eq!(mesh_uv_uvt(None, None), PartDraw::NO_UVT);
        assert_eq!(mesh_uv_uvt(None, head(0.8, 0.8)), PartDraw::NO_UVT);
        // (a whole tile over, the shader repeats it; unshifted, it clamps)
        for tiling in [[1.0, 1.0, 0.0, 0.0], [4.0, 0.5, 0.25, 2.0]] {
            assert_eq!(mesh_uv_uvt(Some(tiling), None), [1.0, 1.0, 1.0, 0.0]);
        }
        assert_eq!(mesh_uv_uvt(Some([0.8, 0.8, 0.0, 0.0]), head(0.8, 0.8)), [1.0, 1.0, 1.0, 0.0]);
        assert_eq!(mesh_uv_uvt(Some([1.0, 1.0, 0.25, 0.0]), head(0.8, 1.6)), [0.8, 1.6, 1.25, 0.0]);
        assert_eq!(mesh_uv_uvt(Some([2.0, 2.0, 0.5, -0.5]), head(0.8, 0.8)), [0.4, 0.4, 1.25, 0.75]);
    }

    /// A face's Decal / Texture quad is that face of the part's unit box,
    /// corner for corner (so drawn with the part's transform it has the
    /// face's own vertices and only the depth bias puts it in front, at any
    /// distance from the origin), with the image where Studio puts it.
    #[test]
    fn decal_quad_is_the_face_itself() {
        let normals = [Vec3::X, Vec3::Y, Vec3::Z, -Vec3::X, -Vec3::Y, -Vec3::Z];
        let uv = [glam::Vec2::ZERO, glam::Vec2::X, glam::Vec2::ONE, glam::Vec2::Y];
        for (face, n) in normals.into_iter().enumerate() {
            let corners = decal_face_corners(face as u32, n);
            for (k, c) in corners.iter().enumerate() {
                assert!(c.to_array().iter().all(|e| e.abs() == 0.5), "face {face}: {c} is not a box corner");
                assert_eq!(c.dot(n), 0.5, "face {face}: {c} is off the face");
                assert_eq!(rustudio_render::scene::decal_face_uv(face as u32, *c), uv[k], "face {face} corner {k}");
            }
            for i in 0..4 {
                for j in i + 1..4 {
                    assert_ne!(corners[i], corners[j], "face {face}: corners {i} and {j} meet");
                }
            }
            // Front faces (wgpu's counter-clockwise) seen from outside: lit
            // with the face's normal, not turned into the part.
            for t in DECAL_QUAD.chunks(3) {
                let [a, b, c] = [corners[t[0]], corners[t[1]], corners[t[2]]];
                assert!((b - a).cross(c - a).dot(n) > 0.0, "face {face}: triangle {t:?} faces into the part");
            }
        }
    }

    #[test]
    fn coalesce_touch_moves_merges_same_finger_and_preserves_phases() {
        let f1 = egui::TouchId(1);
        let f2 = egui::TouchId(2);
        let input = vec![
            (f1, egui::TouchPhase::Start, egui::pos2(10.0, 10.0)),
            (f1, egui::TouchPhase::Move, egui::pos2(15.0, 10.0)),
            (f2, egui::TouchPhase::Move, egui::pos2(100.0, 20.0)),
            (f1, egui::TouchPhase::Move, egui::pos2(25.0, 12.0)),
            (f2, egui::TouchPhase::Move, egui::pos2(110.0, 25.0)),
            (f1, egui::TouchPhase::End, egui::pos2(25.0, 12.0)),
        ];
        let got = coalesce_touch_moves(input);
        assert_eq!(
            got,
            vec![
                (f1, egui::TouchPhase::Start, egui::pos2(10.0, 10.0)),
                (f1, egui::TouchPhase::Move, egui::pos2(25.0, 12.0)),
                (f2, egui::TouchPhase::Move, egui::pos2(110.0, 25.0)),
                (f1, egui::TouchPhase::End, egui::pos2(25.0, 12.0)),
            ]
        );
    }

    #[test]
    fn capped_render_ppp_is_invariant_under_ui_zoom() {
        // iPhone 13 Pro Max: 2778×1284 physical pixels at 3.0 native DPR.
        let phys_w = 2778.0_f32;
        let phys_h = 1284.0_f32;
        let native_ppp = 3.0_f32;
        let cap = Some(1.75_f32);
        let expected_w = (phys_w * (1.75 / native_ppp)).round() as u32;
        let expected_h = (phys_h * (1.75 / native_ppp)).round() as u32;
        assert_eq!((expected_w, expected_h), (1621, 749));

        for zoom in [0.5_f32, 0.8, 1.0, 1.25] {
            let ppp = native_ppp * zoom;
            let rect_w = phys_w / ppp;
            let rect_h = phys_h / ppp;
            let render_ppp = capped_render_ppp(ppp, native_ppp, cap);
            let w = (rect_w * render_ppp).round() as u32;
            let h = (rect_h * render_ppp).round() as u32;
            assert_eq!((w, h), (expected_w, expected_h), "zoom={zoom} must not change 3D size");
        }

        // Below the cap (e.g. 1.5x display) or uncapped desktop: unchanged.
        assert!((capped_render_ppp(1.2, 1.5, cap) - 1.2).abs() < 1e-6);
        assert!((capped_render_ppp(2.4, 3.0, None) - 2.4).abs() < 1e-6);

        // Thermal DPR scaling tightens the 3D scene cap without ever exceeding 1.75.
        assert_eq!(combine_render_dpr_cap(Some(1.75), None), Some(1.75));
        assert_eq!(combine_render_dpr_cap(Some(1.75), Some(1.5)), Some(1.5));
        assert_eq!(combine_render_dpr_cap(Some(1.75), Some(1.25)), Some(1.25));
        assert_eq!(combine_render_dpr_cap(Some(1.75), Some(1.0)), Some(1.0));
        assert_eq!(combine_render_dpr_cap(Some(1.25), Some(1.5)), Some(1.25));

        // 3D resolution setting must not compound with mobile DPR cap into quarter-res pixels:
        // on a 2.55x phone under thermal DPR cap 1.25 (0.49x) with 50% resolution, effective
        // scale stays 0.49x rather than 0.49 * 0.50 = 0.245x.
        let eff = effective_render_ppp(2.55, 2.55, Some(1.25), 0.50);
        assert!((eff - 1.25).abs() < 1e-4, "expected 1.25, got {eff}");
        // Desktop (no DPR cap) still honors resolution scale directly.
        assert!((effective_render_ppp(2.0, 2.0, None, 0.50) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn desktop_ui_panels_never_clickthrough_to_play_touch_camera() {
        let vp_rect = Rect::from_min_max(egui::pos2(0.0, 80.0), egui::pos2(700.0, 600.0));
        let vp_layer = egui::LayerId::new(egui::Order::Background, egui::Id::new("central_panel"));
        let explorer_pos = egui::pos2(820.0, 260.0); // Explorer docked beside viewport on same Order::Background layer
        let ribbon_pos = egui::pos2(200.0, 30.0); // Top ribbon panel
        let in_vp_pos = egui::pos2(300.0, 300.0);
        let floating_win = egui::LayerId::new(egui::Order::Middle, egui::Id::new("floating_explorer"));
        let sibling_bg = egui::LayerId::new(egui::Order::Background, egui::Id::new("side_panel"));

        // Docked Explorer & Ribbon outside viewport rect must be rejected even on same layer.
        assert!(!touch_targets_game_viewport(vp_rect, vp_layer, false, Some(vp_layer), explorer_pos));
        assert!(!touch_targets_game_viewport(vp_rect, vp_layer, false, Some(sibling_bg), ribbon_pos));
        // Touch inside viewport on viewport layer is accepted.
        assert!(touch_targets_game_viewport(vp_rect, vp_layer, false, Some(vp_layer), in_vp_pos));
        // Floating window, popup, or modal over viewport is rejected.
        assert!(!touch_targets_game_viewport(vp_rect, vp_layer, false, Some(floating_win), in_vp_pos));
        assert!(!touch_targets_game_viewport(vp_rect, vp_layer, false, Some(sibling_bg), in_vp_pos));
        assert!(!touch_targets_game_viewport(vp_rect, vp_layer, true, Some(vp_layer), in_vp_pos));
    }

    #[test]
    fn dock_separator_claims_point_blocks_play_touch_inside_notch() {
        let ctx = egui::Context::default();
        let notch = Rect::from_min_max(egui::pos2(234.0, 200.0), egui::pos2(266.0, 252.0));
        let inside_notch = egui::pos2(258.0, 226.0);
        let vp_center = egui::pos2(450.0, 226.0);

        let pass = ctx.cumulative_pass_nr();
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::new("egui_dock_separator_hit_rects"),
                (pass, vec![notch]),
            );
        });
        assert!(dock_separator_claims_point(&ctx, inside_notch));
        assert!(!dock_separator_claims_point(&ctx, vp_center));

        // Active separator drag blocks all viewport points for this pass.
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::new("egui_dock_separator_drag_state"),
                (pass, true, false),
            );
        });
        assert!(dock_separator_claims_point(&ctx, vp_center));

        // Stale pass numbers must not block viewport input.
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::new("egui_dock_separator_hit_rects"),
                (pass.wrapping_add(1), vec![notch]),
            );
            d.insert_temp(
                egui::Id::new("egui_dock_separator_drag_state"),
                (pass.wrapping_add(1), true, true),
            );
        });
        assert!(!dock_separator_claims_point(&ctx, inside_notch));
        assert!(!dock_separator_claims_point(&ctx, vp_center));
    }

    #[test]
    fn multi_window_client_viewport_forwards_touch_input() {
        let mut game = crate::game::Game::new(None);
        game.fixed_dt = Some(1.0 / 60.0);
        game.force_native_touch = true;
        game.start_play_joined();
        {
            let s = game.play.as_mut().expect("play session");
            s.multi_window = true;
            // Real multi-window Play Solo keeps `s.showing == Side::Server` on
            // the main viewport while the Client renders in `client_windows[0]`.
            s.showing = rustudio_engine::runtime::Side::Server;
            s.focused_client = Some(0);
            s.client_windows = vec![crate::play::ClientWindowState::new(1, "Client".to_string())];
        }
        let ctx = egui::Context::default();
        let started = rustudio_core::time::Instant::now();
        let mut step_touch = |phase: egui::TouchPhase, pos: Pos2, time: f64| {
            let raw = egui::RawInput {
                focused: true,
                time: Some(time),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 400.0))),
                events: vec![egui::Event::Touch {
                    device_id: egui::TouchDeviceId(1),
                    id: egui::TouchId(7),
                    phase,
                    pos,
                    force: None,
                }],
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    game.render_client_window_opts(ui, 0, started, 1.0 / 60.0, true, true);
                });
            });
            out.textures_delta.clear();
        };

        step_touch(egui::TouchPhase::Start, Pos2::new(120.0, 300.0), 1.0);
        step_touch(egui::TouchPhase::Move, Pos2::new(160.0, 260.0), 1.02);
        step_touch(egui::TouchPhase::End, Pos2::new(160.0, 260.0), 1.04);

        let win = &game.play.as_ref().unwrap().client_windows[0];
        assert!(
            win.pending_touch_input.iter().any(|(e, _)| matches!(e, crate::touch::TouchEvent::Began { .. })),
            "expected TouchEvent::Began in pending_touch_input, got {:?}",
            win.pending_touch_input
        );
        assert!(
            win.pending_touch_input.iter().any(|(e, _)| matches!(e, crate::touch::TouchEvent::Moved { .. })),
            "expected TouchEvent::Moved in pending_touch_input, got {:?}",
            win.pending_touch_input
        );
        assert!(
            win.pending_touch_input.iter().any(|(e, _)| matches!(e, crate::touch::TouchEvent::Ended { .. })),
            "expected TouchEvent::Ended in pending_touch_input, got {:?}",
            win.pending_touch_input
        );
    }

    #[test]
    fn multi_window_client_viewport_syncs_viewport_frame_parts() {
        use rbx_dom_weak::{
            types::{CFrame, Matrix3, UDim, UDim2, Variant, Vector3},
            InstanceBuilder,
        };
        let mut game = crate::game::Game::new(None);
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_joined();

        let mut win = crate::play::ClientWindowState::new(1, "Client".to_string());
        let root = win.doc.dom.root_ref();
        let players = win.doc.insert(root, InstanceBuilder::new("Players").with_name("Players"));
        let player = win.doc.insert(players, InstanceBuilder::new("Player").with_name("LocalPlayer"));
        win.doc.set_prop_live(players, "LocalPlayer".into(), Variant::Ref(player));
        let pg = win.doc.insert(player, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let sg = win.doc.insert(pg, InstanceBuilder::new("ScreenGui").with_name("SilkMarket"));
        let vf = win.doc.insert(
            sg,
            InstanceBuilder::new("ViewportFrame")
                .with_name("Lens")
                .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 200))),
        );
        let cam = win.doc.insert(
            vf,
            InstanceBuilder::new("Camera").with_property(
                "CFrame",
                CFrame::new(Vector3::new(0.0, 0.0, 10.0), Matrix3::identity()),
            ),
        );
        win.doc.set_prop_live(vf, "CurrentCamera".into(), Variant::Ref(cam));
        let model = win.doc.insert(vf, InstanceBuilder::new("Model").with_name("Fitting"));
        let part = win.doc.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("Armor")
                .with_property("Size", Vector3::new(2.0, 2.0, 2.0)),
        );

        {
            let s = game.play.as_mut().expect("play session");
            s.multi_window = true;
            s.focused_client = Some(0);
            s.client_windows = vec![win];
        }

        let ctx = egui::Context::default();
        let started = rustudio_core::time::Instant::now();
        for t in [1.0, 1.02] {
            let raw = egui::RawInput {
                focused: true,
                time: Some(t),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    game.render_client_window_opts(ui, 0, started, 1.0 / 60.0, true, true);
                });
            });
            out.textures_delta.clear();
        }

        let win = &game.play.as_ref().unwrap().client_windows[0];
        assert!(
            win.gui.viewport_frames().contains(&vf),
            "ClientWindow GUI should track live ViewportFrame {vf:?}"
        );
        let synced = win
            .vf_scene
            .get(part)
            .expect("ClientWindow vf_scene should sync Part inside ViewportFrame");
        assert_eq!(synced.layer, Some(vf), "Part should be assigned to its ViewportFrame layer");
        assert!(
            game.vf_scene.get(part).is_none(),
            "Main viewport vf_scene must stay isolated from ClientWindow ViewportFrames"
        );
    }

    #[test]
    fn debounce_viewport_resize_reuses_target_while_dragging_and_settles_once() {
        let t0 = rustudio_core::time::Instant::now();
        let settle = std::time::Duration::from_millis(100);
        let mut pending = None;

        // First allocation when no target exists happens immediately.
        assert_eq!(
            super::debounce_viewport_resize(None, [1280, 720], &mut pending, t0, settle),
            ([1280, 720], None)
        );
        // Active drag changes size slightly: reuse existing target and schedule settle repaint.
        let (sz, delay) = super::debounce_viewport_resize(
            Some([1280, 720]),
            [1292, 720],
            &mut pending,
            t0,
            settle,
        );
        assert_eq!(sz, [1280, 720]);
        assert_eq!(delay, Some(settle));

        // Another drag tick resets the settle window and still avoids reallocating.
        let t1 = t0 + std::time::Duration::from_millis(40);
        let (sz, delay) = super::debounce_viewport_resize(
            Some([1280, 720]),
            [1310, 730],
            &mut pending,
            t1,
            settle,
        );
        assert_eq!(sz, [1280, 720]);
        assert_eq!(delay, Some(settle));

        // After the settle interval with the same desired size, snap to the exact target.
        let t2 = t1 + std::time::Duration::from_millis(100);
        let (sz, delay) = super::debounce_viewport_resize(
            Some([1280, 720]),
            [1310, 730],
            &mut pending,
            t2,
            settle,
        );
        assert_eq!(sz, [1310, 730]);
        assert_eq!(delay, None);
        assert!(pending.is_none());

        // Large discrete jump (>2x) snaps immediately without waiting.
        let (sz, delay) = super::debounce_viewport_resize(
            Some([500, 400]),
            [1600, 900],
            &mut pending,
            t2,
            settle,
        );
        assert_eq!(sz, [1600, 900]);
        assert_eq!(delay, None);
    }

    /// P2: `pre_capture_focused_client_input` captures physical keys (AZERTY
    /// included) and grabbed mouse deltas BEFORE `play_tick` on frame N, and
    /// sets `pre_captured_frame` / `pre_captured_mouse_frame` so the later
    /// `render_client_window_opts` pass does not double-count them.
    #[test]
    fn pre_capture_focused_client_input_populates_before_play_tick_without_double_consume() {
        let mut game = crate::game::Game::new(None);
        game.default_player_scripts = false;
        game.allow_multi_window = true;
        game.start_play(rustudio_engine::runtime::RunMode::Play, &mut (), false, None);
        {
            let s = game.play.as_mut().unwrap();
            s.multi_window = true;
            let mut win = crate::play::ClientWindowState::new(1, "Client".into());
            win.mouse_behavior = 1;
            win.game_grab = Some(super::LookGrab {
                start: egui::pos2(100.0, 100.0),
                confined: false,
                frames: 2,
                moving: 0,
            });
            s.client_windows.push(win);
            s.focused_client = Some(0);
        }
        game.frame_no = 42;

        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            focused: true,
            events: vec![
                // AZERTY Z at physical W position: must capture physical W.
                egui::Event::Key {
                    key: egui::Key::Z,
                    physical_key: Some(egui::Key::W),
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::MouseMoved(egui::vec2(12.0, -4.0)),
            ],
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |_ui| {
            game.pre_capture_focused_client_input(&ctx);
        });
        out.textures_delta.clear();

        let win = &game.play.as_ref().unwrap().client_windows[0];
        assert_eq!(win.pre_captured_frame, 42);
        assert_eq!(win.pre_captured_mouse_frame, 42);
        assert!(win.phys.down(egui::Key::W), "AZERTY physical W must be ingested pre-play_tick");
        assert_eq!(win.pending_key_taps, vec![(egui::Key::W, false)]);
        assert_eq!(win.pre_captured_taps, vec![egui::Key::W]);
        assert!(win.pending_keyboard.is_some());
        assert!(win.pending_mouse_delta.x > 0.0 && win.pending_mouse_delta.y < 0.0);
        assert!(win.pending_mouse_moved);
    }

    #[test]
    fn pre_capture_multi_window_gates_menu_keyboard_overlapping_panels_and_drag_ray_clicks() {
        let mut game = crate::game::Game::new(None);
        game.default_player_scripts = false;
        game.allow_multi_window = true;
        game.start_play(rustudio_engine::runtime::RunMode::Play, &mut (), false, None);
        let vp_rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(640.0, 480.0));
        {
            let s = game.play.as_mut().unwrap();
            s.multi_window = true;
            let mut win = crate::play::ClientWindowState::new(1, "Client".into());
            win.viewport_rect = vp_rect;
            s.client_windows.push(win);
            s.focused_client = Some(0);
        }

        // 1. Open menu must suppress keyboard pre-capture.
        let ctx = egui::Context::default();
        game.frame_no = 10;
        game.play.as_mut().unwrap().game.menu_open = true;
        let raw_kb = egui::RawInput {
            focused: true,
            events: vec![egui::Event::Key {
                key: egui::Key::W,
                physical_key: Some(egui::Key::W),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw_kb, |_ui| {
            game.pre_capture_focused_client_input(&ctx);
        });
        out.textures_delta.clear();
        {
            let win = &game.play.as_ref().unwrap().client_windows[0];
            assert_ne!(win.pre_captured_frame, 10, "menu_open must block keyboard pre-capture");
            assert!(!win.phys.down(egui::Key::W));
            assert!(win.pending_key_taps.is_empty());
        }

        // 2. Drag release (> 6px travel) must not emit ray_clicks; stationary click must emit ray_clicks.
        game.play.as_mut().unwrap().game.menu_open = false;
        game.frame_no = 11;
        let raw_drag = egui::RawInput {
            focused: true,
            events: vec![
                egui::Event::PointerMoved(egui::pos2(100.0, 100.0)),
                egui::Event::PointerButton {
                    pos: egui::pos2(100.0, 100.0),
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerMoved(egui::pos2(160.0, 100.0)),
                egui::Event::PointerButton {
                    pos: egui::pos2(160.0, 100.0),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw_drag, |_ui| {
            game.pre_capture_focused_client_input(&ctx);
        });
        out.textures_delta.clear();
        assert!(
            game.play.as_ref().unwrap().client_windows[0].pending_input.ray_clicks.is_empty(),
            "drag release must not emit ray_clicks"
        );

        game.frame_no = 12;
        let raw_click = egui::RawInput {
            focused: true,
            events: vec![
                egui::Event::PointerMoved(egui::pos2(200.0, 200.0)),
                egui::Event::PointerButton {
                    pos: egui::pos2(200.0, 200.0),
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: egui::pos2(201.0, 201.0),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw_click, |_ui| {
            game.pre_capture_focused_client_input(&ctx);
        });
        out.textures_delta.clear();
        assert_eq!(
            game.play.as_ref().unwrap().client_windows[0].pending_input.ray_clicks.len(),
            1,
            "stationary click release must emit ray_clicks"
        );

        // 3. Overlapping egui Area must block unlocked click and scroll wheel pre-capture.
        {
            let win = &mut game.play.as_mut().unwrap().client_windows[0];
            win.pending_input.ray_clicks.clear();
            win.pending_wheel.clear();
        }
        // Warm up two passes so egui finishes the Area sizing pass and marks it interactable.
        for _ in 0..2 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    focused: true,
                    events: vec![egui::Event::PointerMoved(egui::pos2(120.0, 120.0))],
                    ..Default::default()
                },
                |_ui| {
                    egui::Area::new(egui::Id::new("overlapping_panel_test"))
                        .fixed_pos(egui::pos2(50.0, 50.0))
                        .default_size(egui::vec2(200.0, 200.0))
                        .show(&ctx, |ui| {
                            ui.allocate_exact_size(egui::vec2(200.0, 200.0), egui::Sense::click());
                        });
                },
            );
            out.textures_delta.clear();
        }
        assert!(
            ctx.layer_id_at(egui::pos2(120.0, 120.0))
                .is_some_and(|l| l.order == egui::Order::Middle),
            "floating Area must own the pointer layer before pre_capture"
        );
        game.frame_no = 13;
        let mut out = ctx.run_ui(
            egui::RawInput {
                focused: true,
                events: vec![
                    egui::Event::PointerMoved(egui::pos2(120.0, 120.0)),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Line,
                        delta: egui::vec2(0.0, 1.0),
                        modifiers: egui::Modifiers::NONE,
                        phase: egui::TouchPhase::Move,
                    },
                    egui::Event::PointerButton {
                        pos: egui::pos2(120.0, 120.0),
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerButton {
                        pos: egui::pos2(120.0, 120.0),
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |_ui| {
                game.pre_capture_focused_client_input(&ctx);
                egui::Area::new(egui::Id::new("overlapping_panel_test"))
                    .fixed_pos(egui::pos2(50.0, 50.0))
                    .show(&ctx, |ui| {
                        ui.allocate_exact_size(egui::vec2(200.0, 200.0), egui::Sense::click());
                    });
            },
        );
        out.textures_delta.clear();
        let win = &game.play.as_ref().unwrap().client_windows[0];
        assert!(win.pending_wheel.is_empty(), "overlapping egui Area must block unlocked scroll wheel");
        assert!(win.pending_input.ray_clicks.is_empty(), "overlapping egui Area must block unlocked clicks");

        // 4. Pressing MB1 on the viewport's own click_and_drag widget must still pre-capture
        //    even though egui sets potential_click_id / potential_drag_id to that viewport widget.
        let vp_ctx = egui::Context::default();
        let mut vp_id = None;
        let mut vp_layer = None;
        for _ in 0..2 {
            let mut out = vp_ctx.run_ui(
                egui::RawInput {
                    focused: true,
                    screen_rect: Some(vp_rect),
                    events: vec![egui::Event::PointerMoved(egui::pos2(300.0, 200.0))],
                    ..Default::default()
                },
                |ui| {
                    let resp = ui.allocate_rect(vp_rect, egui::Sense::click_and_drag());
                    vp_id = Some(resp.id);
                    vp_layer = Some(ui.layer_id());
                },
            );
            out.textures_delta.clear();
        }
        {
            let win = &mut game.play.as_mut().unwrap().client_windows[0];
            win.viewport_rect = vp_rect;
            win.viewport_layer = vp_layer;
            win.viewport_widget_id = vp_id;
            win.pending_input.buttons.clear();
            win.pending_input.ray_clicks.clear();
            win.pre_captured_buttons_frame = 0;
        }
        game.frame_no = 14;
        let mut out = vp_ctx.run_ui(
            egui::RawInput {
                focused: true,
                screen_rect: Some(vp_rect),
                events: vec![
                    egui::Event::PointerMoved(egui::pos2(300.0, 200.0)),
                    egui::Event::PointerButton {
                        pos: egui::pos2(300.0, 200.0),
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |ui| {
                assert!(
                    vp_ctx.egui_is_using_pointer(),
                    "egui must report pointer in use by the viewport widget"
                );
                game.pre_capture_focused_client_input(&vp_ctx);
                let _ = ui.allocate_rect(vp_rect, egui::Sense::click_and_drag());
            },
        );
        out.textures_delta.clear();
        {
            let win = &game.play.as_ref().unwrap().client_windows[0];
            assert_eq!(
                win.pre_captured_buttons_frame, 14,
                "viewport's own click_and_drag widget must not block pre-capture"
            );
            assert_eq!(win.pending_input.buttons, vec![(1, true)]);
        }

        // 5. CoreGui pause menu (`core_menu_open = true`, native `menu_open = false`) must still
        //    deliver keyboard taps (L/R/Esc/Enter) to the Client Luau VM so SettingsHub hotkeys work.
        {
            let win = &mut game.play.as_mut().unwrap().client_windows[0];
            win.pending_key_taps.clear();
            win.pre_captured_taps.clear();
            win.pre_captured_frame = 0;
            win.viewport_widget_id = None;
        }
        rustudio_engine::gui::share().core_menu_open = true;
        game.frame_no = 15;
        let mut out = ctx.run_ui(
            egui::RawInput {
                focused: true,
                events: vec![egui::Event::Key {
                    key: egui::Key::R,
                    physical_key: Some(egui::Key::R),
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |_ui| {
                game.pre_capture_focused_client_input(&ctx);
            },
        );
        out.textures_delta.clear();
        rustudio_engine::gui::share().core_menu_open = false;
        {
            let win = &game.play.as_ref().unwrap().client_windows[0];
            assert_eq!(win.pre_captured_frame, 15, "core_menu_open must still allow CoreGui hotkeys");
            assert_eq!(win.pending_key_taps, vec![(egui::Key::R, false)]);
        }

        game.stop_play(&mut ());
    }

    #[test]
    fn pack_surface_maps_bilinear_upsamples_mismatched_dimensions_smoothly() {
        use std::sync::Arc;
        use rustudio_core::texture::Rgba;

        // 4×1 horizontal normal gradient (R: 0, 85, 170, 255; G: 128) upsampled to 16×4.
        let normal = Arc::new(Rgba {
            width: 4,
            height: 1,
            pixels: vec![
                0, 128, 255, 255,
                85, 128, 255, 255,
                170, 128, 255, 255,
                255, 128, 255, 255,
            ],
        });
        // 2×2 roughness map (top 0, bottom 200) upsampled to 16×4.
        let rough = Arc::new(Rgba {
            width: 2,
            height: 2,
            pixels: vec![
                0, 0, 0, 255, 0, 0, 0, 255,
                200, 200, 200, 255, 200, 200, 200, 255,
            ],
        });
        // Equal-size metalness map (16×4 constant 220).
        let metal = Arc::new(Rgba {
            width: 16,
            height: 4,
            pixels: vec![220u8; 16 * 4 * 4],
        });
        let packed = pack_surface_maps(16, 4, &[Some(normal.clone()), Some(rough), Some(metal)]);

        // Between source texel centers x=2 (u=2.5/16 -> sx=0.125) and x=13 (sx=2.875),
        // bilinear filtering must produce strictly intermediate values rather than
        // 4-pixel-wide constant nearest-neighbor steps.
        let row0_r: Vec<u8> = (0..16).map(|x| packed[x * 4]).collect();
        for w in row0_r[2..14].windows(2) {
            assert!(
                w[1] > w[0],
                "expected smooth monotonic bilinear ramp across mismatched normal map, got {row0_r:?}"
            );
        }
        // Green channel stays constant 128; metalness (A) exact fast-path 220.
        for x in 0..16 {
            assert_eq!(packed[x * 4 + 1], 128);
            assert_eq!(packed[x * 4 + 3], 220);
        }
        // Roughness (B) interpolates smoothly vertically between rows 0..3.
        let col0_rough: Vec<u8> = (0..4).map(|y| packed[(y * 16) * 4 + 2]).collect();
        assert!(
            col0_rough[1] < col0_rough[2] && col0_rough[1] > 0 && col0_rough[2] < 200,
            "expected bilinear vertical interpolation for mismatched roughness map, got {col0_rough:?}"
        );

        // Equal-size fast path preserves exact bytes and defaults for absent maps.
        let eq = pack_surface_maps(4, 1, &[Some(normal), None, None]);
        assert_eq!(eq[0..4], [0, 128, 255, 0]);
        assert_eq!(eq[4..8], [85, 128, 255, 0]);
        assert_eq!(eq[8..12], [170, 128, 255, 0]);
        assert_eq!(eq[12..16], [255, 128, 255, 0]);
    }

    #[test]
    fn client_window_collects_play_selection_and_handle_adornments() {
        use rbx_dom_weak::{
            types::{CFrame, Color3, Matrix3, Variant, Vector3},
            InstanceBuilder,
        };
        use rustudio_render::adorn::AdornShape;

        let mut game = crate::game::Game::new(None);
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_joined();

        let mut win = crate::play::ClientWindowState::new(1, "Client".to_string());
        win.cam.pos = Vec3::new(0.0, 2.0, 12.0);
        let root = win.doc.dom.root_ref();
        let ws = win.doc.insert(root, InstanceBuilder::new("Workspace").with_name("Workspace"));
        let cg = win.doc.insert(root, InstanceBuilder::new("CoreGui").with_name("CoreGui"));
        let players = win.doc.insert(root, InstanceBuilder::new("Players").with_name("Players"));
        let lp = win.doc.insert(players, InstanceBuilder::new("Player").with_name("LocalPlayer"));
        win.doc.set_prop_live(players, "LocalPlayer".into(), Variant::Ref(lp));
        let pg = win.doc.insert(lp, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let part = win.doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Target")
                .with_property("Size", Vector3::new(2.0, 2.0, 2.0))
                .with_property(
                    "CFrame",
                    CFrame::new(Vector3::new(0.0, 2.0, 0.0), Matrix3::identity()),
                ),
        );

        // 1. Workspace SelectionBox (1 surface + 12 edge bars = 13 draws).
        win.doc.insert(
            ws,
            InstanceBuilder::new("SelectionBox")
                .with_property("Adornee", Variant::Ref(part))
                .with_property("Color3", Variant::Color3(Color3::new(1.0, 0.0, 1.0)))
                .with_property("Transparency", Variant::Float32(0.0))
                .with_property("SurfaceTransparency", Variant::Float32(0.5))
                .with_property("LineThickness", Variant::Float32(0.15)),
        );
        // 2. PlayerGui SelectionBox (12 edge bars, no surface = 12 draws).
        win.doc.insert(
            pg,
            InstanceBuilder::new("SelectionBox")
                .with_property("Adornee", Variant::Ref(part))
                .with_property("Transparency", Variant::Float32(0.0))
                .with_property("SurfaceTransparency", Variant::Float32(1.0))
                .with_property("LineThickness", Variant::Float32(0.15)),
        );
        // 3. CoreGui SelectionSphere (1 surface + 1 outline = 2 draws) + Workspace SurfaceSelection (4 bars).
        win.doc.insert(
            cg,
            InstanceBuilder::new("SelectionSphere")
                .with_property("Adornee", Variant::Ref(part))
                .with_property("Transparency", Variant::Float32(0.0))
                .with_property("SurfaceTransparency", Variant::Float32(0.5)),
        );
        win.doc.insert(
            ws,
            InstanceBuilder::new("SurfaceSelection")
                .with_property("Adornee", Variant::Ref(part)),
        );
        // 4. Depth-tested BoxHandleAdornment (AlwaysOnTop = false -> 1 GPU draw).
        win.doc.insert(
            ws,
            InstanceBuilder::new("BoxHandleAdornment")
                .with_property("Adornee", Variant::Ref(part))
                .with_property("Size", Vector3::new(1.0, 1.0, 1.0))
                .with_property("AlwaysOnTop", Variant::Bool(false)),
        );
        // 5. AlwaysOnTop BoxHandleAdornment (AlwaysOnTop = true -> 2D overlay, NOT in depth-tested list).
        win.doc.insert(
            pg,
            InstanceBuilder::new("BoxHandleAdornment")
                .with_property("Adornee", Variant::Ref(part))
                .with_property("Size", Vector3::new(1.0, 1.0, 1.0))
                .with_property("AlwaysOnTop", Variant::Bool(true)),
        );

        {
            let s = game.play.as_mut().expect("play session");
            s.multi_window = true;
            s.focused_client = Some(0);
            s.client_windows = vec![win];
        }
        game.frame_adorn.clear();

        let ctx = egui::Context::default();
        let started = rustudio_core::time::Instant::now();
        let mut out = ctx.run_ui(
            egui::RawInput {
                focused: true,
                time: Some(1.0),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0))),
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    game.render_client_window_opts(ui, 0, started, 1.0 / 60.0, true, true);
                });
            },
        );
        out.textures_delta.clear();

        let win = &game.play.as_ref().unwrap().client_windows[0];
        // 13 (Workspace SelectionBox) + 12 (PlayerGui SelectionBox) + 2 (CoreGui SelectionSphere)
        // + 4 (Workspace SurfaceSelection) + 1 (depth-tested BoxHandleAdornment) = 32 draws.
        assert_eq!(
            win.frame_adorn.len(),
            32,
            "ClientWindow must collect Workspace, PlayerGui, and CoreGui depth-tested adornments"
        );
        assert_eq!(win.frame_adorn.iter().filter(|d| d.shape == AdornShape::Box).count(), 30);
        assert_eq!(win.frame_adorn.iter().filter(|d| d.shape == AdornShape::Sphere).count(), 1);
        assert_eq!(win.frame_adorn.iter().filter(|d| d.shape == AdornShape::OutlineSphere).count(), 1);
        assert!(
            win.frame_adorn.iter().all(|d| !d.always_on_top),
            "AlwaysOnTop HandleAdornments stay on the 2D overlay pass"
        );
        assert!(
            game.frame_adorn.is_empty(),
            "ClientWindow adornments must not leak into main/Server frame_adorn"
        );

        game.stop_play(&mut ());
    }

    #[test]
    fn client_play_replicates_workspace_startergui_server_and_local_selection_boxes() {
        use rbx_dom_weak::{
            types::{CFrame, Color3, Matrix3, Variant, Vector3},
            InstanceBuilder,
        };

        let mut game = crate::game::Game::new(None);
        game.allow_multi_window = true;
        game.fixed_dt = Some(1.0 / 60.0);

        let root = game.doc.dom.root_ref();
        let ws = game.doc.workspace().expect("Workspace");
        let sg = game
            .doc
            .find_child(root, "StarterGui")
            .unwrap_or_else(|| game.doc.insert(root, InstanceBuilder::new("StarterGui")));
        let sss = game
            .doc
            .find_child(root, "ServerScriptService")
            .unwrap_or_else(|| game.doc.insert(root, InstanceBuilder::new("ServerScriptService")));

        let part_ws = game.doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("PartWs")
                .with_property("Anchored", Variant::Bool(true))
                .with_property("Size", Vector3::new(2.0, 2.0, 2.0))
                .with_property("CFrame", CFrame::new(Vector3::new(-4.0, 2.0, 0.0), Matrix3::identity())),
        );
        let part_sg = game.doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("PartSg")
                .with_property("Anchored", Variant::Bool(true))
                .with_property("Size", Vector3::new(2.0, 2.0, 2.0))
                .with_property("CFrame", CFrame::new(Vector3::new(0.0, 2.0, 0.0), Matrix3::identity())),
        );
        game.doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("PartServer")
                .with_property("Anchored", Variant::Bool(true))
                .with_property("Size", Vector3::new(2.0, 2.0, 2.0))
                .with_property("CFrame", CFrame::new(Vector3::new(4.0, 2.0, 0.0), Matrix3::identity())),
        );
        game.doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("PartLocal")
                .with_property("Anchored", Variant::Bool(true))
                .with_property("Size", Vector3::new(2.0, 2.0, 2.0))
                .with_property("CFrame", CFrame::new(Vector3::new(8.0, 2.0, 0.0), Matrix3::identity())),
        );

        // Case 1: SelectionBox placed in Workspace before Play.
        game.doc.insert(
            ws,
            InstanceBuilder::new("SelectionBox")
                .with_name("PrePlayWsBox")
                .with_property("Adornee", Variant::Ref(part_ws))
                .with_property("Color3", Variant::Color3(Color3::new(1.0, 0.0, 0.0)))
                .with_property("LineThickness", Variant::Float32(0.15)),
        );
        // Case 2: SelectionBox placed in StarterGui before Play (clones to PlayerGui on spawn).
        game.doc.insert(
            sg,
            InstanceBuilder::new("SelectionBox")
                .with_name("PrePlaySgBox")
                .with_property("Adornee", Variant::Ref(part_sg))
                .with_property("Color3", Variant::Color3(Color3::new(0.0, 1.0, 0.0)))
                .with_property("LineThickness", Variant::Float32(0.15)),
        );
        // Case 3: SelectionBox created dynamically by a server Script during Play.
        game.doc.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("MakeServerBox")
                .with_property(
                    "Source",
                    r#"
                        local part = workspace:WaitForChild("PartServer")
                        local sb = Instance.new("SelectionBox")
                        sb.Name = "ServerScriptBox"
                        sb.Color3 = Color3.new(0, 0, 1)
                        sb.LineThickness = 0.15
                        sb.Adornee = part
                        sb.Parent = workspace
                    "#,
                ),
        );
        // Case 4: SelectionBox created dynamically by a LocalScript (in PlayerGui) + WireframeHandleAdornment.
        game.doc.insert(
            sg,
            InstanceBuilder::new("LocalScript")
                .with_name("MakeLocalBox")
                .with_property(
                    "Source",
                    r#"
                        local Players = game:GetService("Players")
                        local pg = Players.LocalPlayer:WaitForChild("PlayerGui")
                        local part = workspace:WaitForChild("PartLocal")
                        local sb = Instance.new("SelectionBox")
                        sb.Name = "LocalScriptBox"
                        sb.Color3 = Color3.new(1, 1, 0)
                        sb.LineThickness = 0.15
                        sb.Adornee = part
                        sb.Parent = pg

                        local wf = Instance.new("WireframeHandleAdornment")
                        wf.Name = "LocalWire"
                        wf.Adornee = part
                        wf:AddLine(Vector3.new(-1, 0, 0), Vector3.new(1, 0, 0))
                        wf.Parent = pg
                    "#,
                ),
        );

        let ctx = egui::Context::default();
        game.start_play_threaded(rustudio_engine::runtime::RunMode::Play, &mut (), false, None);
        let _ = game.on_play_worker(|g| {
            g.play_shows_client = false;
            g.server_front();
            if let Some(s) = g.play.as_mut() {
                s.multi_window = true;
                s.showing = rustudio_engine::runtime::Side::Server;
                s.focused_client = Some(0);
            }
            g.sync_audio_mutes();
            g.shown_front();
        });
        let started = rustudio_core::time::Instant::now();
        for _ in 0..30 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        game.drain_play_clients_for_render(Some(0));
        let mut out = ctx.run_ui(
            egui::RawInput {
                focused: true,
                time: Some(1.0),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0))),
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    game.render_client_window_opts(ui, 0, started, 1.0 / 60.0, true, true);
                });
            },
        );
        out.textures_delta.clear();

        let win = &game.play.as_ref().expect("play session").client_windows[0];
        let win_ws = win.doc.workspace().expect("client Workspace");
        let win_players = win.doc.find_child(win.doc.dom.root_ref(), "Players").expect("client Players");
        let win_lp = match win.doc.prop(win_players, "LocalPlayer") {
            Some(Variant::Ref(r)) if win.doc.exists(r) => r,
            other => panic!("expected client LocalPlayer, got {other:?}"),
        };
        let win_pg = win.doc.find_child(win_lp, "PlayerGui").expect("client PlayerGui");

        // Verify all 4 SelectionBoxes exist in the Client presentation DOM with valid remapped Adornee Refs.
        for (container, name, expected_part) in [
            (win_ws, "PrePlayWsBox", "PartWs"),
            (win_pg, "PrePlaySgBox", "PartSg"),
            (win_ws, "ServerScriptBox", "PartServer"),
            (win_pg, "LocalScriptBox", "PartLocal"),
        ] {
            let sb = win
                .doc
                .find_named(container, name)
                .unwrap_or_else(|| panic!("Client DOM missing SelectionBox {name}"));
            let adornee = match win.doc.prop(sb, "Adornee") {
                Some(Variant::Ref(r)) if win.doc.exists(r) => r,
                other => panic!("SelectionBox {name} has unresolved Adornee {other:?}"),
            };
            assert_eq!(
                win.doc.dom.get_by_ref(adornee).map(|i| i.name.as_str()),
                Some(expected_part),
                "SelectionBox {name} Adornee should resolve to {expected_part}"
            );
        }

        // All 4 SelectionBoxes (each 12 edge bars at LineThickness=0.15 -> 48 draws) must be collected!
        assert_eq!(
            win.frame_adorn.len(),
            48,
            "expected all 4 SelectionBoxes (12 edge bars each) collected into win.frame_adorn"
        );
        // Verify WireframeHandleAdornment lines resolve through the snapshot doc alias.
        let (wire_lines, _) = rustudio_engine::runtime::domains::world::misc::wire_geometry(&win.doc);
        assert_eq!(
            wire_lines.len(),
            2,
            "WireframeHandleAdornment added by LocalScript must resolve on ClientWindow mirror doc"
        );

        game.stop_play(&mut ());
    }

    #[test]
    fn client_window_gpu_renders_selection_box_and_respects_transparent_decal() {
        use rbx_dom_weak::{
            types::{CFrame, Color3, ContentId, Enum, Matrix3, Variant, Vector3},
            InstanceBuilder,
        };

        let instance = egui_wgpu::wgpu::Instance::default();
        let Some(adapter) = rustudio_render::gpu_caps::block_on(
            instance.request_adapter(&egui_wgpu::wgpu::RequestAdapterOptions::default()),
        )
        .ok() else {
            return;
        };
        let limits = rustudio_render::gpu_caps::required_limits(&adapter.limits());
        let desc = egui_wgpu::wgpu::DeviceDescriptor {
            required_limits: limits,
            required_features: adapter.features()
                & egui_wgpu::wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES,
            ..Default::default()
        };
        let (device, queue) =
            rustudio_render::gpu_caps::block_on(adapter.request_device(&desc)).expect("gpu device");
        let caps = rustudio_render::gpu_caps::GpuCaps::of_adapter(&adapter, &device);
        let renderer = rustudio_render::render::Renderer::with_caps(&device, &queue, &caps);
        let rs = egui_wgpu::RenderState {
            adapter,
            available_adapters: Vec::new(),
            instance,
            device: device.clone(),
            queue,
            target_format: egui_wgpu::wgpu::TextureFormat::Rgba8Unorm,
            renderer: std::sync::Arc::new(egui::mutex::RwLock::new(egui_wgpu::Renderer::new(
                &device,
                egui_wgpu::wgpu::TextureFormat::Rgba8Unorm,
                Default::default(),
            ))),
            surface_config: egui_wgpu::SurfaceConfig::LOW_LATENCY,
        };

        // Register a solid bright-green 2x2 PNG for the foreground Decal.
        let mut green_png = Vec::new();
        {
            let enc = image::codecs::png::PngEncoder::new(&mut green_png);
            let px = [20u8, 240, 40, 255].repeat(4);
            use image::ImageEncoder;
            enc.write_image(&px, 2, 2, image::ExtendedColorType::Rgba8)
                .expect("encode green png");
        }
        let green_uri = "rbxtemp://rustudio/test/client_selbox_green_decal.png";
        rustudio_core::assets::register_generated(green_uri, green_png);

        let mut game = Game::new(Some(rs.clone()));
        game.renderer = Some(Box::new(renderer));
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_joined();

        let mut win = crate::play::ClientWindowState::new(7, "Client".to_string());
        win.cam.pos = Vec3::ZERO;
        win.cam.yaw = 0.0;
        win.cam.pitch = 0.0;
        win.cam.fov_deg = 70.0;

        let root = win.doc.dom.root_ref();
        let ws = win.doc.insert(root, InstanceBuilder::new("Workspace").with_name("Workspace"));
        let lighting = win.doc.insert(root, InstanceBuilder::new("Lighting").with_name("Lighting"));
        win.doc.set_prop_live(lighting, "Brightness".into(), Variant::Float32(2.0));

        // Target part at z = -10 with a bright magenta SelectionBox (solid surface + thick edges).
        let target = win.doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Target")
                .with_property("Size", Vector3::new(6.0, 4.0, 1.0))
                .with_property("Color", Variant::Color3(Color3::new(0.4, 0.4, 0.4)))
                .with_property("CFrame", CFrame::new(Vector3::new(0.0, 0.0, -10.0), Matrix3::identity())),
        );
        win.doc.insert(
            ws,
            InstanceBuilder::new("SelectionBox")
                .with_name("ClientSelBox")
                .with_property("Adornee", Variant::Ref(target))
                .with_property("Color3", Variant::Color3(Color3::new(1.0, 0.0, 1.0)))
                .with_property("SurfaceColor3", Variant::Color3(Color3::new(1.0, 0.0, 1.0)))
                .with_property("Transparency", Variant::Float32(0.0))
                .with_property("SurfaceTransparency", Variant::Float32(0.0))
                .with_property("LineThickness", Variant::Float32(0.25)),
        );
        // Foreground transparent host part (Transparency = 1) with an opaque bright-green Decal
        // covering ONLY the left half of Target (x in [-4, 0], z = -6).
        let decal_host = win.doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("DecalHost")
                .with_property("Transparency", Variant::Float32(1.0))
                .with_property("Size", Vector3::new(4.0, 4.0, 0.2))
                .with_property("CFrame", CFrame::new(Vector3::new(-2.0, 0.0, -6.0), Matrix3::identity())),
        );
        win.doc.insert(
            decal_host,
            InstanceBuilder::new("Decal")
                .with_name("FrontGreen")
                .with_property("Face", Variant::Enum(Enum::from_u32(2))) // Back (+Z facing camera)
                .with_property("Texture", Variant::ContentId(ContentId::from(green_uri))),
        );

        {
            let s = game.play.as_mut().expect("play session");
            s.multi_window = true;
            s.focused_client = Some(0);
            s.client_windows = vec![win];
        }

        let ctx = egui::Context::default();
        let started = rustudio_core::time::Instant::now();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(256.0, 256.0));
        // Run frames with asset/texture decode polling so the generated Decal PNG finishes uploading.
        for step in 0..10 {
            let t = 1.0 + step as f64 * 0.02;
            game.assets.wait_pending(std::time::Duration::from_secs(2));
            game.poll_assets();
            let mut out = ctx.run_ui(
                egui::RawInput {
                    focused: true,
                    time: Some(t),
                    screen_rect: Some(rect),
                    ..Default::default()
                },
                |ui| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ui, |ui| {
                            game.render_client_window_opts(ui, 0, started, 1.0 / 60.0, true, true);
                        });
                },
            );
            out.textures_delta.clear();
            if game.textures.counts().0 > 0 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }

        let (w, h, img) = {
            let r = game.renderer.as_mut().expect("renderer");
            r.begin_extra_viewport(&rs.device, 7);
            let read = r.read_frame(&rs).expect("client extra viewport frame");
            r.end_extra_viewport(7);
            read
        };
        if let Ok(path) = std::env::var("RUSTUDIO_SAVE_CLIENT_SELBOX_PNG") {
            if let Some(parent) = std::path::Path::new(&path).parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = image::save_buffer(&path, &img, w, h, image::ColorType::Rgba8);
        }
        let sample = |u: f32, v: f32| -> [u8; 3] {
            let x = ((u * w as f32).round() as usize).min(w as usize - 1);
            let y = ((v * h as f32).round() as usize).min(h as usize - 1);
            let i = (y * w as usize + x) * 4;
            [img[i], img[i + 1], img[i + 2]]
        };

        // Right half of Target (u=0.62, v=0.50): unobstructed magenta SelectionBox must be visible!
        let right_px = sample(0.62, 0.50);
        assert!(
            right_px[0] > 160 && right_px[2] > 160 && right_px[1] < 80,
            "Client viewport must render magenta SelectionBox on unobstructed right half: rgb={right_px:?}"
        );
        // Left half of Target (u=0.38, v=0.50): foreground green Decal must occlude back SelectionBox!
        let left_px = sample(0.38, 0.50);
        assert!(
            left_px[1] > left_px[0].saturating_add(50) && left_px[1] > left_px[2].saturating_add(50),
            "Foreground green Decal must still occlude depth-tested SelectionBox in Client viewport: rgb={left_px:?}"
        );

        game.stop_play(&mut ());
    }



    #[test]
    fn deferred_materials_finish_loading_across_frames_without_playtest() {
        let instance = egui_wgpu::wgpu::Instance::default();
        let Some(adapter) = rustudio_render::gpu_caps::block_on(
            instance.request_adapter(&egui_wgpu::wgpu::RequestAdapterOptions::default()),
        )
        .ok() else {
            return;
        };
        let limits = rustudio_render::gpu_caps::required_limits(&adapter.limits());
        let desc = egui_wgpu::wgpu::DeviceDescriptor {
            required_limits: limits,
            required_features: adapter.features()
                & egui_wgpu::wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES,
            ..Default::default()
        };
        let Ok((device, queue)) =
            rustudio_render::gpu_caps::block_on(adapter.request_device(&desc))
        else {
            return;
        };
        let caps = rustudio_render::gpu_caps::GpuCaps::of_adapter(&adapter, &device);
        let renderer = rustudio_render::render::Renderer::with_caps(&device, &queue, &caps);
        let rs = egui_wgpu::RenderState {
            adapter,
            available_adapters: Vec::new(),
            instance,
            device: device.clone(),
            queue,
            target_format: egui_wgpu::wgpu::TextureFormat::Rgba8Unorm,
            renderer: std::sync::Arc::new(egui::mutex::RwLock::new(egui_wgpu::Renderer::new(
                &device,
                egui_wgpu::wgpu::TextureFormat::Rgba8Unorm,
                Default::default(),
            ))),
            surface_config: egui_wgpu::SurfaceConfig::LOW_LATENCY,
        };

        // The template's Baseplate and SpawnLocation request an unseeded Plastic detail pack.
        let mut doc = rustudio_core::doc::Document::empty();
        let root = doc.dom.root_ref();
        let ws = doc.dom.insert(root, rbx_dom_weak::InstanceBuilder::new("Workspace"));
        doc.dom.insert(
            root,
            rbx_dom_weak::InstanceBuilder::new("MaterialService")
                .with_property("Use2022MaterialsXml", false),
        );
        // Three distinct materials, more than MATERIAL_LAYERS_PER_FRAME.
        let materials = [848u32, 528u32, 816u32]; // Brick, WoodPlanks, Concrete
        let mut parts = Vec::new();
        for (idx, &mat) in materials.iter().enumerate() {
            let entry = rustudio_render::matpack::entry(mat, false).expect("material entry");
            rustudio_render::matpack::seed_ready_pack_for_test(entry.pack, entry.color);
            if entry.detail != 0 {
                rustudio_render::matpack::seed_ready_pack_for_test(entry.detail, 0xffff_ffff);
            }
            let r = doc.dom.insert(
                ws,
                rbx_dom_weak::InstanceBuilder::new("Part")
                    .with_name(format!("MatPart{idx}"))
                    .with_property("Material", rbx_dom_weak::types::Enum::from_u32(mat))
                    .with_property("Size", rbx_dom_weak::types::Vector3::new(4.0, 4.0, 4.0))
                    .with_property(
                        "CFrame",
                        rbx_dom_weak::types::CFrame::new(
                            rbx_dom_weak::types::Vector3::new(idx as f32 * 8.0, 2.0, 0.0),
                            rbx_dom_weak::types::Matrix3::identity(),
                        ),
                    ),
            );
            parts.push(r);
        }

        let mut game = Game::new(Some(rs));
        game.doc = doc;
        game.renderer = Some(Box::new(renderer));
        // Pin material_gen to current generation so no asset_gen bump helps later frames.
        game.poll_assets();
        let ctx = egui::Context::default();
        let started = rustudio_core::time::Instant::now();

        let run_edit_frame = |game: &mut Game, t: f64| -> bool {
            game.frame_no += 1;
            let raw = egui::RawInput {
                focused: true,
                time: Some(t),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(320.0, 240.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let rect = ui.available_rect_before_wrap();
                    game.scene.sync(&mut game.doc);
                    game.sync_view_draws(ui.ctx());
                    let painter = ui.painter_at(rect);
                    game.draw_world(ui.ctx(), &painter, rect, Vec::new(), started, 1.0 / 60.0);
                });
            });
            out.textures_delta.clear();
            out.viewport_output
                .get(&egui::ViewportId::ROOT)
                .is_some_and(|v| v.repaint_delay.is_zero())
        };

        // Frame 1: uploads at most MATERIAL_LAYERS_PER_FRAME packs and must keep
        // material_deferred set on the main draw_cache (not cleared by vf_scene)
        // and request a follow-up repaint.
        let repainted_frame1 = run_edit_frame(&mut game, 1.0);
        assert!(
            game.draw_cache.material_deferred,
            "main scene must retain material_deferred after vf_scene sync on frame 1"
        );
        assert!(
            repainted_frame1,
            "sync_view_draws must request a repaint while material layers are deferred"
        );

        // Subsequent idle Edit frames (no playtest, no asset_gen changes) must
        // finish uploading all remaining material layers.
        for step in 2..=12 {
            run_edit_frame(&mut game, 1.0 + step as f64 * 0.016);
            if !game.draw_cache.has_deferred() && game.draw_cache.waiting.is_empty() {
                break;
            }
        }

        assert!(
            !game.draw_cache.has_deferred(),
            "all deferred material layers should have finished uploading"
        );
        assert!(
            game.draw_cache.waiting.is_empty(),
            "no parts should remain waiting for material layers, still waiting: {:?}",
            game.draw_cache.waiting
        );
        let renderer = game.renderer.as_ref().unwrap();
        for (idx, r) in parts.iter().enumerate() {
            let draw = renderer
                .item_draws(*r)
                .and_then(|d| d.first())
                .copied()
                .expect("part draw");
            assert!(
                draw.mat_layer >= 0,
                "part {idx} ({r:?}) never received its material layer (mat_layer={})",
                draw.mat_layer
            );
        }
    }
}
