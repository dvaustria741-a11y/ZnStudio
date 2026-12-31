//! Studio's Home / Model ribbon quick pickers: the Material drop-down (modeled
//! after Roblox Studio's built-in Material Picker: search bar, Grid/List view
//! toggle, Recents / Applied / Custom / Default filter chips, scrollable grid
//! or list of 3D-shaded material preview spheres with strictly bounded 1–2 line
//! labels, and a Material Manager footer button) and the Color drop-down (the
//! BrickColor honeycomb from crate::color_editors). Both apply to the selected
//! parts.

use std::collections::HashSet;

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Align, Align2, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use rbx_dom_weak::types::{Color3uint8, Enum, Variant};
use rbx_dom_weak::ustr;

use crate::app::Editor;
use rustudio_engine::{theme, ti};

const GRID_COLS: usize = 4;
const TILE_W: f32 = 74.0;
const TILE_H: f32 = 86.0;
const GRID_GAP: f32 = 6.0;
const GRID_CONTENT_W: f32 = GRID_COLS as f32 * TILE_W + (GRID_COLS as f32 - 1.0) * GRID_GAP; // 314 px
const SCROLL_GUTTER: f32 = 12.0;
const POPUP_INNER_W: f32 = GRID_CONTENT_W + SCROLL_GUTTER; // 326 px
const SCROLL_MAX_H: f32 = 310.0;
const LIST_ROW_H: f32 = 36.0;
const LABEL_PAD_X: f32 = 4.0;
#[cfg(test)]
const LABEL_MAX_W: f32 = TILE_W - LABEL_PAD_X * 2.0; // 66 px
const LABEL_TOP_OFF: f32 = 55.0;
#[cfg(test)]
const LABEL_MAX_H: f32 = TILE_H - LABEL_TOP_OFF - 3.0; // 28 px
const LABEL_FONT_SIZE: f32 = 10.5;
const SPHERE_PX: usize = 76;
const MAX_RECENTS: usize = 16;

/// Part materials, in Studio's enum order (no terrain-only ones, no Air /
/// Water).
pub(crate) fn part_materials() -> Vec<(String, u32)> {
    let mut v: Vec<(String, u32)> = rustudio_core::doc::db()
        .enums
        .get("Material")
        .map(|e| e.items.iter().map(|(k, v)| (k.to_string(), *v)).collect())
        .unwrap_or_default();
    v.retain(|(k, n)| rustudio_render::matpack::entry(*n, false).is_some() && !matches!(k.as_str(), "Air" | "Water"));
    v.sort_by_key(|(_, n)| *n);
    v
}

/// Converts a Roblox `Enum.Material` identifier (e.g. `"SmoothPlastic"`,
/// `"ClayRoofTiles"`) into Roblox Studio's MaterialFramework display name
/// (`"Smooth Plastic"`, `"Clay Roof Tiles"`).
pub(crate) fn display_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    for (i, ch) in raw.chars().enumerate() {
        if i > 0 && ch.is_uppercase() {
            out.push(' ');
        }
        out.push(ch);
    }
    out
}

/// Roblox Studio's `MaterialFramework.Util.getMaterialColor` preview base color
/// for each built-in part material (defaults to Medium Stone Gray `(163, 162, 165)`).
fn studio_material_color(raw: &str) -> [u8; 3] {
    match raw {
        "Asphalt" => [55, 56, 56],
        "Basalt" => [43, 44, 35],
        "Brick" => [121, 86, 70],
        "Cardboard" => [255, 206, 152],
        "Carpet" => [163, 162, 165],
        "CeramicTiles" => [181, 173, 156],
        "ClayRoofTiles" => [255, 142, 87],
        "Cobblestone" => [101, 92, 63],
        "Concrete" => [107, 103, 98],
        "CorrodedMetal" => [147, 106, 88],
        "CrackedLava" => [67, 39, 41],
        "DiamondPlate" => [204, 203, 202],
        "Fabric" => [145, 137, 129],
        "Foil" => [236, 236, 236],
        "Glacier" => [175, 217, 228],
        "Granite" => [88, 78, 68],
        "Grass" => [71, 77, 37],
        "Ground" => [74, 67, 46],
        "Ice" => [195, 224, 239],
        "LeafyGrass" => [74, 72, 35],
        "Leather" => [110, 73, 53],
        "Limestone" => [217, 185, 142],
        "Marble" => [168, 171, 181],
        "Metal" => [192, 192, 192],
        "Mud" => [83, 73, 57],
        "Pavement" => [86, 86, 88],
        "Pebble" => [134, 134, 129],
        "Plaster" => [204, 142, 105],
        "Rock" => [62, 59, 58],
        "RoofShingles" => [66, 66, 66],
        "Rubber" => [32, 32, 32],
        "Salt" => [180, 180, 179],
        "Sand" => [122, 111, 84],
        "Sandstone" => [118, 77, 61],
        "Slate" => [118, 126, 142],
        "Snow" => [179, 185, 195],
        "Wood" => [136, 101, 71],
        "WoodPlanks" => [126, 99, 68],
        _ => [163, 162, 165], // Plastic, SmoothPlastic, Neon, Glass, ForceField
    }
}

/// Roblox Studio's `BASE_MATERIALS_WITH_METALNESS` set.
fn is_metallic_material(raw: &str) -> bool {
    matches!(raw, "CorrodedMetal" | "DiamondPlate" | "Foil" | "Metal")
}

#[derive(Clone, Copy)]
enum SurfaceProfile {
    Matte,
    Satin,
    Glossy,
    Metallic,
    Glass,
    Ice,
    Neon,
    ForceField,
    Lava,
}

fn surface_profile(raw: &str) -> SurfaceProfile {
    if is_metallic_material(raw) {
        return SurfaceProfile::Metallic;
    }
    match raw {
        "SmoothPlastic" | "Marble" | "CeramicTiles" | "Granite" => SurfaceProfile::Glossy,
        "Glass" => SurfaceProfile::Glass,
        "Ice" | "Glacier" => SurfaceProfile::Ice,
        "Neon" => SurfaceProfile::Neon,
        "ForceField" => SurfaceProfile::ForceField,
        "CrackedLava" => SurfaceProfile::Lava,
        "Plastic" | "Leather" | "Rubber" | "Wood" | "WoodPlanks" => SurfaceProfile::Satin,
        _ => SurfaceProfile::Matte,
    }
}

/// A material's tile image: its pack's colour map scaled down (cached in
/// egui's memory), or None while the pack loads / when it has none.
pub(crate) fn thumb(ctx: &egui::Context, material: u32, use2022: bool) -> Option<egui::TextureHandle> {
    let key = egui::Id::new(("mat_thumb", material, use2022, rustudio_render::matpack::generation()));
    if let Some(t) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(key)) {
        return Some(t);
    }
    let e = rustudio_render::matpack::entry(material, use2022)?;
    // (the preview only: the full maps are not kept for a tile image)
    let rustudio_render::matpack::Lookup::Ready(m) = rustudio_render::matpack::pack_preview(e.pack, e.color) else {
        return None;
    };
    let src = rustudio_render::matpack::PREVIEW_SIZE as usize;
    if m.preview.len() < src * src * 4 {
        return None;
    }
    // Box-filter the preview level down to 64×64, tinted by nothing (the
    // map's own colours, as Studio's tiles show them).
    const N: usize = 64;
    let step = src / N;
    let mut px = Vec::with_capacity(N * N * 4);
    for y in 0..N {
        for x in 0..N {
            let mut acc = [0u32; 3];
            let mut cnt = 0u32;
            for sy in 0..step {
                for sx in 0..step {
                    let i = ((y * step + sy) * src + x * step + sx) * 4;
                    acc[0] += m.preview[i] as u32;
                    acc[1] += m.preview[i + 1] as u32;
                    acc[2] += m.preview[i + 2] as u32;
                    cnt += 1;
                }
            }
            px.extend_from_slice(&[(acc[0] / cnt) as u8, (acc[1] / cnt) as u8, (acc[2] / cnt) as u8, 255]);
        }
    }
    let img = egui::ColorImage::from_rgba_unmultiplied([N, N], &px);
    let t = ctx.load_texture(format!("mat_thumb_{material}_{use2022}"), img, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(key, t.clone()));
    Some(t)
}

/// Renders a Studio-style 3D-lit material sphere into an anti-aliased RGBA
/// `ColorImage`. When `preview` is `Some`, samples the pack's `PREVIEW_SIZE`
/// colour+tint-mask map using Roblox's `albedo * mix(1, part_color, tint_mask)`
/// formula; otherwise shades a clean material sphere with `studio_material_color`.
fn render_sphere_image(raw_name: &str, preview: Option<&[u8]>, px: usize) -> egui::ColorImage {
    let base_rgb = studio_material_color(raw_name);
    let part_col = [
        base_rgb[0] as f32 / 255.0,
        base_rgb[1] as f32 / 255.0,
        base_rgb[2] as f32 / 255.0,
    ];
    let profile = surface_profile(raw_name);

    let levels = rustudio_render::matpack::preview_levels();
    let want = (px as u32).max(1);
    let (mip_off, mip_size) = levels
        .iter()
        .copied()
        .find(|(_, s)| *s <= want)
        .unwrap_or(levels[0]);
    let mip_size = mip_size as usize;

    let sample_pack = |u: f32, v: f32| -> [f32; 3] {
        let Some(albedo) = preview else {
            return part_col;
        };
        let sx = ((u.rem_euclid(1.0)) * mip_size as f32) as usize % mip_size;
        let sy = ((v.rem_euclid(1.0)) * mip_size as f32) as usize % mip_size;
        let i = mip_off + (sy * mip_size + sx) * 4;
        if let Some(p) = albedo.get(i..i + 4) {
            let mask = p[3] as f32 / 255.0;
            let tr = p[0] as f32 / 255.0;
            let tg = p[1] as f32 / 255.0;
            let tb = p[2] as f32 / 255.0;
            [
                tr * (1.0 - mask + mask * part_col[0]),
                tg * (1.0 - mask + mask * part_col[1]),
                tb * (1.0 - mask + mask * part_col[2]),
            ]
        } else {
            part_col
        }
    };

    let key_light = glam::Vec3::new(-0.46, 0.58, 0.67).normalize();
    let fill_light = glam::Vec3::new(0.55, -0.25, 0.80).normalize();
    let half_vec = (key_light + glam::Vec3::Z).normalize();

    let mut pixels = vec![Color32::TRANSPARENT; px * px];
    let ss = 2usize;
    let radius = match profile {
        SurfaceProfile::Neon => 0.84f32, // leave room for soft outer glow halo
        _ => 0.94f32,
    };

    for py in 0..px {
        for qx in 0..px {
            let mut acc = [0.0f32; 4];
            for sy in 0..ss {
                for sx in 0..ss {
                    let nx = ((qx as f32 + (sx as f32 + 0.5) / ss as f32) / px as f32) * 2.0 - 1.0;
                    let ny = ((py as f32 + (sy as f32 + 0.5) / ss as f32) / px as f32) * 2.0 - 1.0;
                    let dist = (nx * nx + ny * ny).sqrt();
                    let r_norm = dist / radius;

                    if r_norm > 1.0 {
                        if matches!(profile, SurfaceProfile::Neon) {
                            let halo = ((1.0 - (dist - radius) / (1.0 - radius)).clamp(0.0, 1.0)).powf(2.2) * 0.55;
                            if halo > 0.002 {
                                acc[0] += 0.95 * halo;
                                acc[1] += 0.97 * halo;
                                acc[2] += 1.0 * halo;
                                acc[3] += halo;
                            }
                        }
                        continue;
                    }

                    let sx_n = nx / radius;
                    let sy_n = ny / radius;
                    let sz_n = (1.0 - sx_n * sx_n - sy_n * sy_n).max(0.0).sqrt();
                    let n = glam::Vec3::new(sx_n, -sy_n, sz_n);
                    let u = n.x.atan2(n.z) / std::f32::consts::TAU + 0.5;
                    let v = n.y.clamp(-1.0, 1.0).acos() / std::f32::consts::PI;

                    let base = sample_pack(u * 2.0, v);
                    let diff_key = n.dot(key_light).max(0.0);
                    let diff_fill = n.dot(fill_light).max(0.0);
                    let ndh = n.dot(half_vec).max(0.0);
                    let fresnel = (1.0 - sz_n).powf(2.8);

                    let (rgb, alpha) = match profile {
                        SurfaceProfile::Neon => {
                            let core = 0.88 + 0.12 * sz_n;
                            ([core, (core + 0.02).min(1.0), (core + 0.05).min(1.0)], 1.0)
                        }
                        SurfaceProfile::ForceField => {
                            let band = ((v * 18.0).sin() * 0.5 + 0.5) * 0.12;
                            let rim = fresnel * 0.85;
                            let c = [
                                (0.20 + rim * 0.45 + band).min(1.0),
                                (0.62 + rim * 0.34 + band).min(1.0),
                                (0.92 + rim * 0.08).min(1.0),
                            ];
                            let a = (0.34 + fresnel * 0.62 + band * 0.35).clamp(0.0, 1.0);
                            (c, a)
                        }
                        SurfaceProfile::Glass => {
                            let spec = ndh.powf(56.0) * 0.85;
                            let env = 0.55 + 0.35 * n.y.clamp(-1.0, 1.0);
                            let c = [
                                (base[0] * 0.58 * env + 0.24 * fresnel + spec).min(1.0),
                                (base[1] * 0.64 * env + 0.30 * fresnel + spec).min(1.0),
                                (base[2] * 0.72 * env + 0.38 * fresnel + spec).min(1.0),
                            ];
                            let a = (0.58 + fresnel * 0.38 + spec * 0.35).clamp(0.0, 1.0);
                            (c, a)
                        }
                        SurfaceProfile::Metallic => {
                            let refl_y = (2.0 * n.z * n.y).clamp(-1.0, 1.0);
                            let env = if refl_y > 0.12 {
                                0.92 + 0.32 * refl_y
                            } else if refl_y > -0.15 {
                                0.50 + 0.42 * ((refl_y + 0.15) / 0.27)
                            } else {
                                0.64 + 0.16 * (refl_y + 1.0)
                            };
                            let spec = ndh.powf(32.0) * 0.55;
                            let k = (0.28 + 0.68 * diff_key + 0.18 * diff_fill) * env;
                            let c = [
                                (base[0] * k + (base[0] * 0.65 + 0.35) * spec + 0.10 * fresnel).min(1.0),
                                (base[1] * k + (base[1] * 0.65 + 0.35) * spec + 0.10 * fresnel).min(1.0),
                                (base[2] * k + (base[2] * 0.65 + 0.35) * spec + 0.10 * fresnel).min(1.0),
                            ];
                            (c, 1.0)
                        }
                        SurfaceProfile::Glossy => {
                            let spec = ndh.powf(42.0) * 0.45;
                            let k = 0.30 + 0.76 * diff_key + 0.16 * diff_fill;
                            let c = [
                                (base[0] * k + spec + 0.08 * fresnel).min(1.0),
                                (base[1] * k + spec + 0.08 * fresnel).min(1.0),
                                (base[2] * k + spec + 0.08 * fresnel).min(1.0),
                            ];
                            (c, 1.0)
                        }
                        SurfaceProfile::Ice => {
                            let spec = ndh.powf(36.0) * 0.48;
                            let k = 0.36 + 0.72 * diff_key + 0.18 * diff_fill;
                            let c = [
                                (base[0] * k + spec + 0.12 * fresnel).min(1.0),
                                (base[1] * k + spec + 0.15 * fresnel).min(1.0),
                                (base[2] * k + spec + 0.20 * fresnel).min(1.0),
                            ];
                            (c, 1.0)
                        }
                        SurfaceProfile::Lava => {
                            let k = 0.26 + 0.74 * diff_key + 0.12 * diff_fill;
                            let glow = if preview.is_some() {
                                // Emphasize warm bright cracks in the loaded lava map.
                                let warm = (base[0] - base[2]).max(0.0);
                                (warm * 1.4).clamp(0.0, 0.75)
                            } else {
                                // Subtle molten seam hint before texture pack finishes loading.
                                let vein = ((u * 9.0 + (v * 6.0).sin() * 0.4).sin().abs()).powf(14.0) * 0.65;
                                vein.clamp(0.0, 0.65)
                            };
                            let c = [
                                (base[0] * k + glow * 0.95).min(1.0),
                                (base[1] * k + glow * 0.34).min(1.0),
                                (base[2] * k + glow * 0.04).min(1.0),
                            ];
                            (c, 1.0)
                        }
                        SurfaceProfile::Satin => {
                            let spec = ndh.powf(20.0) * 0.22;
                            let k = 0.32 + 0.76 * diff_key + 0.16 * diff_fill;
                            let c = [
                                (base[0] * k + spec + 0.05 * fresnel).min(1.0),
                                (base[1] * k + spec + 0.05 * fresnel).min(1.0),
                                (base[2] * k + spec + 0.05 * fresnel).min(1.0),
                            ];
                            (c, 1.0)
                        }
                        SurfaceProfile::Matte => {
                            let spec = ndh.powf(10.0) * 0.07;
                            let k = 0.34 + 0.74 * diff_key + 0.18 * diff_fill;
                            let c = [
                                (base[0] * k + spec + 0.04 * fresnel).min(1.0),
                                (base[1] * k + spec + 0.04 * fresnel).min(1.0),
                                (base[2] * k + spec + 0.04 * fresnel).min(1.0),
                            ];
                            (c, 1.0)
                        }
                    };

                    acc[0] += rgb[0] * alpha;
                    acc[1] += rgb[1] * alpha;
                    acc[2] += rgb[2] * alpha;
                    acc[3] += alpha;
                }
            }
            let samples = (ss * ss) as f32;
            if acc[3] > 0.0 {
                let to_u8 = |v: f32| (v / samples * 255.0).round().clamp(0.0, 255.0) as u8;
                pixels[py * px + qx] = Color32::from_rgba_premultiplied(
                    to_u8(acc[0]),
                    to_u8(acc[1]),
                    to_u8(acc[2]),
                    to_u8(acc[3]),
                );
            }
        }
    }

    egui::ColorImage {
        size: [px, px],
        pixels,
        source_size: Vec2::splat(px as f32),
    }
}

/// Returns a cached 3D-shaded sphere texture for a material, upgrading
/// automatically once its `matpack` preview finishes loading. Sets `loading`
/// to `true` when the pack is still downloading in the background.
fn sphere_thumb(
    ctx: &egui::Context,
    material: u32,
    raw_name: &str,
    use2022: bool,
    loading: &mut bool,
) -> egui::TextureHandle {
    let entry = rustudio_render::matpack::entry(material, use2022);
    let pack_maps = match entry {
        Some(e) if e.pack != 0 => match rustudio_render::matpack::pack_preview(e.pack, e.color) {
            rustudio_render::matpack::Lookup::Ready(m)
                if m.preview.len() >= (rustudio_render::matpack::PREVIEW_SIZE as usize).pow(2) * 4 =>
            {
                Some(m)
            }
            rustudio_render::matpack::Lookup::Pending => {
                if rustudio_render::matpack::enabled() {
                    *loading = true;
                }
                None
            }
            _ => None,
        },
        _ => None,
    };
    let has_pack = pack_maps.is_some();
    let gen_id = if has_pack {
        rustudio_render::matpack::generation()
    } else {
        0
    };
    let key = egui::Id::new(("mat_sphere_thumb", material, use2022, has_pack, gen_id));
    if let Some(tex) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(key)) {
        return tex;
    }
    let preview_slice = pack_maps.as_ref().map(|m| m.preview.as_slice());
    let img = render_sphere_image(raw_name, preview_slice, SPHERE_PX);
    let tex = ctx.load_texture(
        format!("mat_sphere_{material}_{use2022}_{has_pack}_{gen_id}"),
        img,
        egui::TextureOptions::LINEAR,
    );
    ctx.data_mut(|d| d.insert_temp(key, tex.clone()));
    tex
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum ViewMode {
    #[default]
    Grid,
    List,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct MaterialKey {
    material: u32,
    variant: Option<String>,
}

#[derive(Clone, Debug)]
struct MaterialItem {
    key: MaterialKey,
    raw_name: String,
    display_name: String,
    base_display_name: String,
    is_custom: bool,
}

#[derive(Clone, Default)]
struct MaterialPickerState {
    search: String,
    view: ViewMode,
    filter_recents: bool,
    filter_applied: bool,
    filter_custom: bool,
    filter_default: bool,
    recents: Vec<MaterialKey>,
    was_open: bool,
    focus_search_next: bool,
}

impl MaterialPickerState {
    fn has_active_filters(&self) -> bool {
        !self.search.trim().is_empty()
            || self.filter_recents
            || self.filter_applied
            || self.filter_custom
            || self.filter_default
    }

    fn clear_filters(&mut self) {
        self.search.clear();
        self.filter_recents = false;
        self.filter_applied = false;
        self.filter_custom = false;
        self.filter_default = false;
    }

    fn record_recent(&mut self, key: MaterialKey) {
        self.recents.retain(|k| k != &key);
        self.recents.insert(0, key);
        self.recents.truncate(MAX_RECENTS);
    }
}

fn filter_and_sort_items(
    items: &[MaterialItem],
    state: &MaterialPickerState,
    applied_in_place: &HashSet<MaterialKey>,
) -> Vec<MaterialItem> {
    let query = state.search.trim().to_ascii_lowercase();
    let mut out: Vec<MaterialItem> = items
        .iter()
        .filter(|it| {
            if state.filter_custom && !it.is_custom {
                return false;
            }
            if state.filter_default && it.is_custom {
                return false;
            }
            if state.filter_applied && !applied_in_place.contains(&it.key) {
                return false;
            }
            if state.filter_recents && !state.recents.contains(&it.key) {
                return false;
            }
            if !query.is_empty() {
                let d_match = it.display_name.to_ascii_lowercase().contains(&query);
                let r_match = it.raw_name.to_ascii_lowercase().contains(&query);
                let b_match = it.is_custom && it.base_display_name.to_ascii_lowercase().contains(&query);
                if !d_match && !r_match && !b_match {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect();

    if state.filter_recents && query.is_empty() {
        out.sort_by_key(|it| state.recents.iter().position(|r| r == &it.key).unwrap_or(usize::MAX));
    } else if !query.is_empty() {
        out.sort_by(|a, b| {
            let a_prefix = a.display_name.to_ascii_lowercase().starts_with(&query)
                || a.raw_name.to_ascii_lowercase().starts_with(&query);
            let b_prefix = b.display_name.to_ascii_lowercase().starts_with(&query)
                || b.raw_name.to_ascii_lowercase().starts_with(&query);
            b_prefix
                .cmp(&a_prefix)
                .then_with(|| a.display_name.to_ascii_lowercase().cmp(&b.display_name.to_ascii_lowercase()))
        });
    } else {
        out.sort_by(|a, b| {
            a.display_name
                .to_ascii_lowercase()
                .cmp(&b.display_name.to_ascii_lowercase())
                .then_with(|| a.is_custom.cmp(&b.is_custom))
        });
    }
    out
}

/// Builds a strictly bounded 1–2 line centered `LayoutJob` for a grid tile label
/// (or 1-line left-aligned label for a list row) that truncates with `'…'` and
/// never overflows its allocated box.
fn clamped_label_job(
    text: &str,
    font_size: f32,
    color: Color32,
    max_width: f32,
    max_rows: usize,
    halign: Align,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.halign = halign;
    job.wrap = TextWrapping {
        max_width: max_width.max(1.0),
        max_rows,
        break_anywhere: !text.contains(' '),
        overflow_character: Some('…'),
    };
    job.append(
        text,
        0.0,
        TextFormat {
            font_id: FontId::proportional(font_size),
            color,
            ..Default::default()
        },
    );
    job
}

/// Draws a single Roblox Studio-style rounded filter chip and returns true if clicked.
fn filter_chip(ui: &mut egui::Ui, label: &str, active: bool, corners: CornerRadius) -> egui::Response {
    let font = FontId::proportional(11.5);
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, theme::text());
    let desired = Vec2::new(galley.size().x + 16.0, 22.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    let p = ui.painter();
    let fill = if active {
        if resp.hovered() {
            theme::select_bg().linear_multiply(1.08)
        } else {
            theme::select_bg()
        }
    } else if resp.hovered() {
        theme::hover_bg()
    } else {
        theme::panel_alt()
    };
    let border = if active {
        theme::select()
    } else {
        theme::divider()
    };
    p.rect_filled(rect, corners, fill);
    p.rect_stroke(rect, corners, Stroke::new(1.0, border), StrokeKind::Inside);
    let text_pos = Pos2::new(
        rect.center().x - galley.size().x * 0.5,
        rect.center().y - galley.size().y * 0.5,
    );
    p.galley(text_pos, galley, theme::text());
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

impl Editor {
    /// The selection's material and variant when every selected part shares one.
    fn selection_material_key(&self) -> Option<MaterialKey> {
        let parts = self.selected_parts_shared();
        if parts.is_empty() {
            return None;
        }
        let mut common: Option<MaterialKey> = None;
        for &r in parts.iter() {
            let mat = match self.game.doc.prop(r, "Material") {
                Some(Variant::Enum(e)) => e.to_u32(),
                _ => 256,
            };
            let var = match self.game.doc.prop(r, "MaterialVariant") {
                Some(Variant::String(s)) if !s.is_empty() => Some(s.clone()),
                _ => None,
            };
            let key = MaterialKey { material: mat, variant: var };
            if let Some(ref existing) = common {
                if existing != &key {
                    return None;
                }
            } else {
                common = Some(key);
            }
        }
        common
    }

    /// Collects built-in part materials plus any custom `MaterialVariant`s in
    /// `MaterialService`.
    fn collect_picker_materials(&self) -> Vec<MaterialItem> {
        let base_mats = part_materials();
        let mut items: Vec<MaterialItem> = base_mats
            .iter()
            .map(|(raw, n)| {
                let disp = display_name(raw);
                MaterialItem {
                    key: MaterialKey { material: *n, variant: None },
                    raw_name: raw.clone(),
                    display_name: disp.clone(),
                    base_display_name: disp,
                    is_custom: false,
                }
            })
            .collect();

        if let Some(ms) = self.game.doc.find_child(self.game.doc.dom.root_ref(), "MaterialService") {
            let mut seen_custom: HashSet<(u32, String)> = HashSet::new();
            for inst in self.game.doc.dom.descendants_of(ms) {
                if inst.class != "MaterialVariant" || inst.name.is_empty() {
                    continue;
                }
                let base_num = match self.game.doc.prop(inst.referent(), "BaseMaterial") {
                    Some(Variant::Enum(e)) => e.to_u32(),
                    Some(Variant::EnumItem(e)) => e.value,
                    _ => 256,
                };
                if !seen_custom.insert((base_num, inst.name.clone())) {
                    continue;
                }
                let raw_base = base_mats
                    .iter()
                    .find(|(_, n)| *n == base_num)
                    .map(|(k, _)| k.clone())
                    .unwrap_or_else(|| "Plastic".to_owned());
                let base_disp = display_name(&raw_base);
                items.push(MaterialItem {
                    key: MaterialKey {
                        material: base_num,
                        variant: Some(inst.name.clone()),
                    },
                    raw_name: raw_base,
                    display_name: inst.name.clone(),
                    base_display_name: base_disp,
                    is_custom: true,
                });
            }
        }
        items
    }

    /// Collects the set of `(Material, MaterialVariant)` keys currently applied
    /// to BaseParts in `Workspace` (for Studio's `Applied` filter chip).
    fn collect_applied_materials_in_place(&self) -> HashSet<MaterialKey> {
        let mut applied = HashSet::new();
        let Some(ws) = self.game.doc.find_child(self.game.doc.dom.root_ref(), "Workspace") else {
            return applied;
        };
        for inst in self.game.doc.dom.descendants_of(ws) {
            if !rustudio_core::doc::is_a(&inst.class, "BasePart") {
                continue;
            }
            let mat = match self.game.doc.prop(inst.referent(), "Material") {
                Some(Variant::Enum(e)) => e.to_u32(),
                _ => 256,
            };
            let var = match self.game.doc.prop(inst.referent(), "MaterialVariant") {
                Some(Variant::String(s)) if !s.is_empty() => Some(s.clone()),
                _ => None,
            };
            applied.insert(MaterialKey { material: mat, variant: var });
        }
        applied
    }

    /// Ribbon "Material": Roblox's built-in MaterialPicker plugin when chosen,
    /// otherwise rustudio's native drop-down matching Roblox Studio's Material
    /// Picker.
    pub fn material_quick_button(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        self.in_front_view(|ed| ed.material_quick_button_here(ui, act));
    }

    fn material_quick_button_here(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        if self.roblox_material_picker() {
            let active = self.action_state("material").1 == Some(true);
            let r = self.rb(ui, "texture", "Material", "material", active, act);
            self.ui_rects.insert("home.material", r);
            return;
        }
        let (enabled, _) = self.action_state("material");
        let popup_id = ui.make_persistent_id("ribbon_material_picker_popup");
        let is_open = enabled && egui::Popup::is_id_open(ui.ctx(), popup_id);
        let resp = crate::studio_ribbon::ribbon_button_for(
            ui,
            "texture",
            Some("material"),
            "Material",
            is_open,
            enabled,
        );
        self.ui_rects.insert("home.material", resp.rect);
        if !enabled {
            let tip = if !self.native_tool_loaded(crate::plugin_host::builtin_suite::MATERIAL_PICKER_ID) {
                "Material Picker is disabled in Manage Plugins"
            } else {
                "Material: select parts first"
            };
            resp.on_hover_text(tip);
            return;
        }

        let ctx = ui.ctx().clone();
        let state_id = egui::Id::new("ribbon_material_picker_state");
        let mut state = ctx.data(|d| d.get_temp::<MaterialPickerState>(state_id)).unwrap_or_default();
        if !is_open && state.was_open {
            state.was_open = false;
            ctx.data_mut(|d| d.insert_temp(state_id, state.clone()));
        }

        let mut picked: Option<MaterialKey> = None;
        let mut open_material_manager = false;
        let mut open_material_generator = false;

        egui::Popup::from_toggle_button_response(&resp)
            .id(popup_id)
            .align(egui::RectAlign::BOTTOM_START)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .frame(
                egui::Frame::popup(ui.style())
                    .fill(theme::panel())
                    .stroke(Stroke::new(1.0, theme::divider()))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::same(0)),
            )
            .show(|ui| {
                if !state.was_open {
                    state.was_open = true;
                    state.search.clear();
                    state.focus_search_next = true;
                }

                let use2022 = rustudio_render::scene::use_2022_materials(&self.game.doc);
                let cur_key = self.selection_material_key();
                let all_items = self.collect_picker_materials();
                let applied_set = if state.filter_applied {
                    self.collect_applied_materials_in_place()
                } else {
                    HashSet::new()
                };
                let visible = filter_and_sort_items(&all_items, &state, &applied_set);

                let outer_pad = 10.0;
                ui.set_width(POPUP_INNER_W + outer_pad * 2.0);
                ui.spacing_mut().item_spacing = Vec2::ZERO;

                // ── 1. PrimaryTools: Search Materials + Grid/List ViewToggle ──
                egui::Frame::NONE
                    .inner_margin(egui::Margin {
                        left: outer_pad as i8,
                        right: outer_pad as i8,
                        top: 9,
                        bottom: 6,
                    })
                    .show(ui, |ui| {
                        let toggle_size = 26.0;
                        let gap = 6.0;
                        let search_w = (POPUP_INNER_W - toggle_size - gap).max(120.0);

                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(gap, 0.0);

                            // Compact Studio SearchBar
                            let (search_rect, _) =
                                ui.allocate_exact_size(Vec2::new(search_w, toggle_size), Sense::hover());
                            let search_id = ui.make_persistent_id("mat_picker_search");
                            let has_focus = ui.memory(|m| m.has_focus(search_id));
                            let border_col = if has_focus {
                                theme::select()
                            } else {
                                theme::divider()
                            };
                            ui.painter().rect_filled(search_rect, CornerRadius::same(4), theme::panel_dark());
                            ui.painter().rect_stroke(
                                search_rect,
                                CornerRadius::same(4),
                                Stroke::new(1.0, border_col),
                                StrokeKind::Inside,
                            );

                            let icon_rect = Rect::from_center_size(
                                Pos2::new(search_rect.min.x + 13.0, search_rect.center().y),
                                Vec2::splat(13.0),
                            );
                            ti::paint(ui.painter(), icon_rect, "search", theme::text_dim());

                            let has_text = !state.search.is_empty();
                            let clear_w = if has_text { 20.0 } else { 4.0 };
                            let edit_rect = Rect::from_min_max(
                                Pos2::new(search_rect.min.x + 24.0, search_rect.min.y + 3.0),
                                Pos2::new(search_rect.max.x - clear_w, search_rect.max.y - 3.0),
                            );
                            let mut edit_ui = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(edit_rect)
                                    .layout(egui::Layout::left_to_right(Align::Center)),
                            );
                            let edit_resp = edit_ui.add_sized(
                                edit_rect.size(),
                                egui::TextEdit::singleline(&mut state.search)
                                    .id(search_id)
                                    .frame(egui::Frame::NONE)
                                    .background_color(Color32::TRANSPARENT)
                                    .font(FontId::proportional(12.0))
                                    .hint_text(
                                        egui::RichText::new("Search Materials")
                                            .size(12.0)
                                            .color(theme::text_dim()),
                                    ),
                            );
                            if state.focus_search_next {
                                edit_resp.request_focus();
                                state.focus_search_next = false;
                            }
                            if edit_resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                                if !state.search.is_empty() {
                                    state.search.clear();
                                } else {
                                    ui.close();
                                }
                            }

                            if has_text {
                                let clear_rect = Rect::from_center_size(
                                    Pos2::new(search_rect.max.x - 11.0, search_rect.center().y),
                                    Vec2::splat(16.0),
                                );
                                let clear_resp = ui
                                    .interact(clear_rect, ui.id().with("mat_search_clear"), Sense::click())
                                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                                if clear_resp.hovered() {
                                    ui.painter().rect_filled(clear_rect, CornerRadius::same(3), theme::hover_bg());
                                }
                                ti::paint(
                                    ui.painter(),
                                    Rect::from_center_size(clear_rect.center(), Vec2::splat(11.0)),
                                    "x",
                                    if clear_resp.hovered() { theme::text() } else { theme::text_dim() },
                                );
                                if clear_resp.clicked() {
                                    state.search.clear();
                                    edit_resp.request_focus();
                                }
                            }

                            // ViewToggle button (Grid <-> List)
                            let (toggle_rect, toggle_resp) =
                                ui.allocate_exact_size(Vec2::splat(toggle_size), Sense::click());
                            let toggle_bg = if toggle_resp.hovered() {
                                theme::hover_bg()
                            } else {
                                theme::panel_alt()
                            };
                            ui.painter().rect_filled(toggle_rect, CornerRadius::same(4), toggle_bg);
                            ui.painter().rect_stroke(
                                toggle_rect,
                                CornerRadius::same(4),
                                Stroke::new(1.0, theme::divider()),
                                StrokeKind::Inside,
                            );
                            let (toggle_icon, toggle_tip) = match state.view {
                                ViewMode::Grid => ("list", "List View"),
                                ViewMode::List => ("layout-grid", "Grid View"),
                            };
                            ti::paint(
                                ui.painter(),
                                Rect::from_center_size(toggle_rect.center(), Vec2::splat(15.0)),
                                toggle_icon,
                                theme::text(),
                            );
                            if toggle_resp
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(toggle_tip)
                                .clicked()
                            {
                                state.view = match state.view {
                                    ViewMode::Grid => ViewMode::List,
                                    ViewMode::List => ViewMode::Grid,
                                };
                            }
                        });
                    });

                // ── 2. Filters Row: Recents, Applied, Custom | Default ──
                egui::Frame::NONE
                    .inner_margin(egui::Margin {
                        left: outer_pad as i8,
                        right: outer_pad as i8,
                        top: 0,
                        bottom: 8,
                    })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(5.0, 0.0);
                            let pill = CornerRadius::same(11);
                            if filter_chip(ui, "Recents", state.filter_recents, pill).clicked() {
                                state.filter_recents = !state.filter_recents;
                            }
                            if filter_chip(ui, "Applied", state.filter_applied, pill).clicked() {
                                state.filter_applied = !state.filter_applied;
                            }

                            // Segmented Custom | Default FilterChipGroup
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::ZERO;
                                let left_r = CornerRadius { nw: 11, sw: 11, ne: 0, se: 0 };
                                let right_r = CornerRadius { nw: 0, sw: 0, ne: 11, se: 11 };
                                if filter_chip(ui, "Custom", state.filter_custom, left_r).clicked() {
                                    state.filter_custom = !state.filter_custom;
                                    if state.filter_custom {
                                        state.filter_default = false;
                                    }
                                }
                                if filter_chip(ui, "Default", state.filter_default, right_r).clicked() {
                                    state.filter_default = !state.filter_default;
                                    if state.filter_default {
                                        state.filter_custom = false;
                                    }
                                }
                            });
                        });
                    });

                // Top divider
                let (sep_top, _) = ui.allocate_exact_size(Vec2::new(POPUP_INNER_W + outer_pad * 2.0, 1.0), Sense::hover());
                ui.painter().rect_filled(sep_top, 0.0, theme::divider());

                // ── 3. Scrollable Material Grid / List ──
                let mut loading = false;
                egui::Frame::NONE
                    .inner_margin(egui::Margin {
                        left: outer_pad as i8,
                        right: 4,
                        top: 8,
                        bottom: 8,
                    })
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("ribbon_mat_picker_scroll")
                            .max_height(SCROLL_MAX_H)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_min_width(GRID_CONTENT_W);
                                if visible.is_empty() {
                                    ui.vertical_centered(|ui| {
                                        ui.add_space(48.0);
                                        let msg = if !state.search.trim().is_empty() {
                                            format!("No materials match \"{}\"", state.search.trim())
                                        } else if state.filter_recents {
                                            "No recently used materials yet".to_owned()
                                        } else if state.filter_custom {
                                            "No custom MaterialVariants in MaterialService".to_owned()
                                        } else if state.filter_applied {
                                            "No materials applied in Workspace".to_owned()
                                        } else {
                                            "No materials available".to_owned()
                                        };
                                        ui.label(egui::RichText::new(msg).size(12.0).color(theme::text_dim()));
                                        if state.has_active_filters() {
                                            ui.add_space(8.0);
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        egui::RichText::new("Clear filters")
                                                            .size(11.5)
                                                            .color(theme::select()),
                                                    )
                                                    .frame(false),
                                                )
                                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                .clicked()
                                            {
                                                state.clear_filters();
                                            }
                                        }
                                        ui.add_space(48.0);
                                    });
                                    return;
                                }

                                match state.view {
                                    ViewMode::Grid => {
                                        ui.spacing_mut().item_spacing = Vec2::new(GRID_GAP, GRID_GAP);
                                        for row in visible.chunks(GRID_COLS) {
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing = Vec2::new(GRID_GAP, 0.0);
                                                for item in row {
                                                    let is_selected = cur_key.as_ref() == Some(&item.key);
                                                    let (r, resp) =
                                                        ui.allocate_exact_size(Vec2::new(TILE_W, TILE_H), Sense::click());
                                                    let hovered = resp.hovered();
                                                    let p = ui.painter();

                                                    let card_r = CornerRadius::same(6);
                                                    let card_fill = if is_selected {
                                                        theme::select_bg()
                                                    } else if hovered {
                                                        theme::hover_bg()
                                                    } else {
                                                        theme::faint_bg()
                                                    };
                                                    let card_stroke = if is_selected {
                                                        Stroke::new(1.5, theme::select())
                                                    } else if hovered {
                                                        Stroke::new(1.0, theme::divider())
                                                    } else {
                                                        Stroke::new(1.0, theme::divider().gamma_multiply(0.5))
                                                    };
                                                    p.rect_filled(r, card_r, card_fill);
                                                    p.rect_stroke(r, card_r, card_stroke, StrokeKind::Inside);

                                                    // Subtle studio drop shadow beneath the sphere
                                                    let sphere_center = Pos2::new(r.center().x, r.min.y + 29.0);
                                                    let shadow_rect = Rect::from_center_size(
                                                        Pos2::new(sphere_center.x, sphere_center.y + 20.0),
                                                        Vec2::new(30.0, 6.0),
                                                    );
                                                    p.rect_filled(
                                                        shadow_rect,
                                                        CornerRadius::same(3),
                                                        Color32::from_black_alpha(if theme::is_dark() { 64 } else { 28 }),
                                                    );

                                                    // 3D-lit material sphere preview
                                                    let tex = sphere_thumb(
                                                        &ctx,
                                                        item.key.material,
                                                        &item.raw_name,
                                                        use2022,
                                                        &mut loading,
                                                    );
                                                    let sphere_rect =
                                                        Rect::from_center_size(sphere_center, Vec2::splat(44.0));
                                                    p.image(
                                                        tex.id(),
                                                        sphere_rect,
                                                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                                        Color32::WHITE,
                                                    );

                                                    // Custom MaterialVariant badge (top-left)
                                                    if item.is_custom {
                                                        let badge_c = Pos2::new(r.min.x + 9.0, r.min.y + 9.0);
                                                        p.circle_filled(badge_c, 5.0, theme::accent());
                                                        p.text(
                                                            badge_c,
                                                            Align2::CENTER_CENTER,
                                                            "V",
                                                            FontId::proportional(7.5),
                                                            theme::text_on(theme::accent()),
                                                        );
                                                    }

                                                    // Selected checkmark badge (top-right)
                                                    if is_selected {
                                                        let check_c = Pos2::new(r.max.x - 10.0, r.min.y + 10.0);
                                                        p.circle_filled(check_c, 6.5, theme::select());
                                                        ti::paint(
                                                            p,
                                                            Rect::from_center_size(check_c, Vec2::splat(9.0)),
                                                            "check",
                                                            theme::text_on(theme::select()),
                                                        );
                                                    }

                                                    // Strictly bounded 1–2 line centered label
                                                    let label_rect = Rect::from_min_max(
                                                        Pos2::new(r.min.x + LABEL_PAD_X, r.min.y + LABEL_TOP_OFF),
                                                        Pos2::new(r.max.x - LABEL_PAD_X, r.max.y - 3.0),
                                                    );
                                                    let job = clamped_label_job(
                                                        &item.display_name,
                                                        LABEL_FONT_SIZE,
                                                        theme::text(),
                                                        label_rect.width(),
                                                        2,
                                                        Align::Center,
                                                    );
                                                    let galley = p.layout_job(job);
                                                    let text_h = galley.size().y.min(label_rect.height());
                                                    let text_y = label_rect.min.y + (label_rect.height() - text_h) * 0.5;
                                                    p.with_clip_rect(label_rect).galley(
                                                        Pos2::new(label_rect.center().x, text_y),
                                                        galley,
                                                        theme::text(),
                                                    );

                                                    let tip = if item.is_custom {
                                                        format!("{} (Base: {})", item.display_name, item.base_display_name)
                                                    } else if is_selected {
                                                        format!("{} (Selected)", item.display_name)
                                                    } else {
                                                        item.display_name.clone()
                                                    };
                                                    let resp = resp
                                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                        .on_hover_text(tip);
                                                    if resp.clicked() {
                                                        picked = Some(item.key.clone());
                                                        ui.close();
                                                    }
                                                }
                                            });
                                        }
                                    }
                                    ViewMode::List => {
                                        ui.spacing_mut().item_spacing = Vec2::new(0.0, 3.0);
                                        for item in &visible {
                                            let is_selected = cur_key.as_ref() == Some(&item.key);
                                            let (r, resp) = ui.allocate_exact_size(
                                                Vec2::new(GRID_CONTENT_W, LIST_ROW_H),
                                                Sense::click(),
                                            );
                                            let hovered = resp.hovered();
                                            let p = ui.painter();

                                            let row_r = CornerRadius::same(5);
                                            let row_fill = if is_selected {
                                                theme::select_bg()
                                            } else if hovered {
                                                theme::hover_bg()
                                            } else {
                                                Color32::TRANSPARENT
                                            };
                                            if row_fill != Color32::TRANSPARENT {
                                                p.rect_filled(r, row_r, row_fill);
                                            }
                                            if is_selected {
                                                p.rect_stroke(
                                                    r,
                                                    row_r,
                                                    Stroke::new(1.25, theme::select()),
                                                    StrokeKind::Inside,
                                                );
                                            } else if hovered {
                                                p.rect_stroke(
                                                    r,
                                                    row_r,
                                                    Stroke::new(1.0, theme::divider().gamma_multiply(0.7)),
                                                    StrokeKind::Inside,
                                                );
                                            }

                                            // Left sphere swatch
                                            let tex = sphere_thumb(
                                                &ctx,
                                                item.key.material,
                                                &item.raw_name,
                                                use2022,
                                                &mut loading,
                                            );
                                            let swatch_rect = Rect::from_center_size(
                                                Pos2::new(r.min.x + 20.0, r.center().y),
                                                Vec2::splat(26.0),
                                            );
                                            p.image(
                                                tex.id(),
                                                swatch_rect,
                                                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                                Color32::WHITE,
                                            );

                                            // Material name (single line, cleanly elided)
                                            let right_reserve = if is_selected { 28.0 } else { 10.0 };
                                            let text_rect = Rect::from_min_max(
                                                Pos2::new(r.min.x + 40.0, r.min.y + 4.0),
                                                Pos2::new(r.max.x - right_reserve, r.max.y - 4.0),
                                            );
                                            let label_text = if item.is_custom {
                                                format!("{}  ({})", item.display_name, item.base_display_name)
                                            } else {
                                                item.display_name.clone()
                                            };
                                            let job = clamped_label_job(
                                                &label_text,
                                                12.0,
                                                theme::text(),
                                                text_rect.width(),
                                                1,
                                                Align::LEFT,
                                            );
                                            let galley = p.layout_job(job);
                                            let ty = text_rect.center().y - galley.size().y * 0.5;
                                            p.with_clip_rect(text_rect).galley(
                                                Pos2::new(text_rect.min.x, ty),
                                                galley,
                                                theme::text(),
                                            );

                                            if is_selected {
                                                let check_c = Pos2::new(r.max.x - 15.0, r.center().y);
                                                p.circle_filled(check_c, 7.0, theme::select());
                                                ti::paint(
                                                    p,
                                                    Rect::from_center_size(check_c, Vec2::splat(10.0)),
                                                    "check",
                                                    theme::text_on(theme::select()),
                                                );
                                            }

                                            let resp = resp
                                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                .on_hover_text(&item.display_name);
                                            if resp.clicked() {
                                                picked = Some(item.key.clone());
                                                ui.close();
                                            }
                                        }
                                    }
                                }
                            });
                    });

                if loading {
                    // Packs download in the background; redraw until they land.
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
                }

                // Bottom divider
                let (sep_bot, _) = ui.allocate_exact_size(Vec2::new(POPUP_INNER_W + outer_pad * 2.0, 1.0), Sense::hover());
                ui.painter().rect_filled(sep_bot, 0.0, theme::divider());

                // ── 4. Footer: Material Manager & Material Generator buttons ──
                egui::Frame::NONE
                    .inner_margin(egui::Margin {
                        left: outer_pad as i8,
                        right: outer_pad as i8,
                        top: 7,
                        bottom: 8,
                    })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let gap = 6.0;
                            let hide_ai = rustudio_core::rustudio_settings::hide_ai_features();
                            let button_w = if hide_ai { POPUP_INNER_W } else { (POPUP_INNER_W - gap) * 0.5 };
                            ui.spacing_mut().item_spacing.x = gap;
                            for (icon, text, tip, is_gen) in [
                                ("texture", "Material Manager", "Open Material Manager", false),
                                ("palette", "Generator", "Open AI Material Generator", true),
                            ] {
                                if is_gen && hide_ai {
                                    continue;
                                }
                                let (btn_r, btn_resp) =
                                    ui.allocate_exact_size(Vec2::new(button_w, 28.0), Sense::click());
                                let bg = if btn_resp.hovered() {
                                    theme::hover_bg()
                                } else {
                                    theme::panel_alt()
                                };
                                let p = ui.painter();
                                p.rect_filled(btn_r, CornerRadius::same(4), bg);
                                p.rect_stroke(
                                    btn_r,
                                    CornerRadius::same(4),
                                    Stroke::new(1.0, theme::divider()),
                                    StrokeKind::Inside,
                                );

                                let label = p.layout_no_wrap(
                                    text.to_owned(),
                                    FontId::proportional(11.5),
                                    theme::text(),
                                );
                                let icon_w = 14.0;
                                let icon_gap = 5.0;
                                let total_w = icon_w + icon_gap + label.size().x;
                                let start_x = btn_r.center().x - total_w * 0.5;
                                let icon_rect = Rect::from_center_size(
                                    Pos2::new(start_x + icon_w * 0.5, btn_r.center().y),
                                    Vec2::splat(icon_w),
                                );
                                ti::paint(p, icon_rect, icon, theme::text());
                                p.galley(
                                    Pos2::new(
                                        start_x + icon_w + icon_gap,
                                        btn_r.center().y - label.size().y * 0.5,
                                    ),
                                    label,
                                    theme::text(),
                                );

                                if btn_resp
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .on_hover_text(tip)
                                    .clicked()
                                {
                                    if is_gen {
                                        open_material_generator = true;
                                    } else {
                                        open_material_manager = true;
                                    }
                                    ui.close();
                                }
                            }
                        });
                    });
            });

        if let Some(picked_key) = picked {
            state.record_recent(picked_key.clone());
            let mut edits = Vec::new();
            for r in self.selected_parts() {
                edits.push((r, ustr("Material"), Variant::Enum(Enum::from_u32(picked_key.material))));
                match &picked_key.variant {
                    Some(vname) => {
                        edits.push((r, ustr("MaterialVariant"), Variant::String(vname.clone())));
                    }
                    None => {
                        let had_variant = matches!(
                            self.game.doc.prop(r, "MaterialVariant"),
                            Some(Variant::String(s)) if !s.is_empty()
                        );
                        if had_variant {
                            edits.push((r, ustr("MaterialVariant"), Variant::String(String::new())));
                        }
                    }
                }
            }
            self.game.doc.set_props("Set Material", edits, None);
        }

        if open_material_manager {
            *act = Some("material_manager".to_owned());
        } else if open_material_generator {
            *act = Some("material_generator".to_owned());
        }

        ctx.data_mut(|d| d.insert_temp(state_id, state));
    }

    /// Ribbon "Color": Studio's BrickColor honeycomb under the button.
    pub fn color_quick_button(&mut self, ui: &mut egui::Ui) {
        let (enabled, _) = self.action_state("color");
        let resp = crate::studio_ribbon::ribbon_button_for(
            ui,
            "palette",
            Some("color"),
            "Color",
            self.props.ribbon_brick.is_some(),
            enabled,
        );
        self.ui_rects.insert("home.color", resp.rect);
        if !enabled {
            resp.on_hover_text("Color: select parts first");
            return;
        }
        if resp.clicked() && self.props.ribbon_brick.is_none() {
            self.props.ribbon_brick = Some(crate::color_editors::BrickPopup {
                prop: "BrickColor".into(),
                origin: resp.rect.left_bottom() + Vec2::new(0.0, 2.0),
                opened_frame: self.game.frame_no,
                hovered: None,
            });
        }
    }

    /// Draws the ribbon's BrickColor popup when open; applies the pick.
    pub fn ribbon_color_popup(&mut self, ctx: &egui::Context) {
        if self.props.ribbon_brick.is_some() {
            self.in_front_view(|ed| ed.ribbon_color_popup_here(ctx));
        }
    }

    fn ribbon_color_popup_here(&mut self, ctx: &egui::Context) {
        use crate::color_editors::{brick_popup_ui, BrickPick};
        let Some(mut pop) = self.props.ribbon_brick.take() else {
            return;
        };
        let parts = self.selected_parts();
        if parts.is_empty() {
            return;
        }
        let current = match self.game.doc.prop(parts[0], "Color") {
            Some(Variant::Color3uint8(c)) => Some(crate::properties::nearest_brick([c.r, c.g, c.b])),
            _ => None,
        };
        match brick_popup_ui(ctx, &mut pop, current, self.game.frame_no) {
            BrickPick::None => self.props.ribbon_brick = Some(pop),
            BrickPick::Close => {}
            BrickPick::Picked(b) => {
                let rgb = rustudio_render::scene::brick_rgb(b);
                let edits = parts
                    .into_iter()
                    .map(|r| (r, ustr("Color"), Variant::Color3uint8(Color3uint8::new(rgb[0], rgb[1], rgb[2]))))
                    .collect();
                self.game.doc.set_props("Set Color", edits, None);
                self.show_mobile_toast("palette", "Color updated", crate::mobile_ui::ActionToastTone::Neutral);
            }
            BrickPick::MoreColors => {
                let rgb = current.map(rustudio_render::scene::brick_rgb).unwrap_or([163, 162, 165]);
                self.open_color_dialog("Color", rgb);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_name_splits_studio_camel_case() {
        assert_eq!(display_name("Plastic"), "Plastic");
        assert_eq!(display_name("SmoothPlastic"), "Smooth Plastic");
        assert_eq!(display_name("CorrodedMetal"), "Corroded Metal");
        assert_eq!(display_name("DiamondPlate"), "Diamond Plate");
        assert_eq!(display_name("ClayRoofTiles"), "Clay Roof Tiles");
        assert_eq!(display_name("CeramicTiles"), "Ceramic Tiles");
        assert_eq!(display_name("CrackedLava"), "Cracked Lava");
        assert_eq!(display_name("ForceField"), "Force Field");
        assert_eq!(display_name("LeafyGrass"), "Leafy Grass");
        assert_eq!(display_name("RoofShingles"), "Roof Shingles");
        assert_eq!(display_name("WoodPlanks"), "Wood Planks");
        assert_eq!(display_name("Cobblestone"), "Cobblestone");
    }

    #[test]
    fn all_material_labels_fit_inside_tile_without_overflow_or_collision() {
        let mats = part_materials();
        assert!(!mats.is_empty(), "expected part materials from reflection db");
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter();
            for (raw, _) in &mats {
                let name = display_name(raw);
                let job = clamped_label_job(&name, LABEL_FONT_SIZE, Color32::WHITE, LABEL_MAX_W, 2, Align::Center);
                let galley = painter.layout_job(job);
                assert!(
                    galley.rows.len() <= 2,
                    "material `{name}` wrapped into {} rows (max 2)",
                    galley.rows.len()
                );
                assert!(
                    galley.size().x <= LABEL_MAX_W + 0.5,
                    "material `{name}` width {:.1} exceeded LABEL_MAX_W {:.1}",
                    galley.size().x,
                    LABEL_MAX_W
                );
                assert!(
                    galley.size().y <= LABEL_MAX_H + 1.0,
                    "material `{name}` height {:.1} exceeded LABEL_MAX_H {:.1}",
                    galley.size().y,
                    LABEL_MAX_H
                );
            }
            // Also verify an ultra-long custom MaterialVariant name is strictly clamped.
            let long_job = clamped_label_job(
                "SuperLongCustomMaterialVariantNameThatWouldOtherwiseOverflow",
                LABEL_FONT_SIZE,
                Color32::WHITE,
                LABEL_MAX_W,
                2,
                Align::Center,
            );
            let long_galley = painter.layout_job(long_job);
            assert!(long_galley.rows.len() <= 2);
            assert!(long_galley.size().x <= LABEL_MAX_W + 0.5);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn filter_chips_and_search_behave_like_studio() {
        let items = vec![
            MaterialItem {
                key: MaterialKey { material: 256, variant: None },
                raw_name: "Plastic".into(),
                display_name: "Plastic".into(),
                base_display_name: "Plastic".into(),
                is_custom: false,
            },
            MaterialItem {
                key: MaterialKey { material: 272, variant: None },
                raw_name: "SmoothPlastic".into(),
                display_name: "Smooth Plastic".into(),
                base_display_name: "Smooth Plastic".into(),
                is_custom: false,
            },
            MaterialItem {
                key: MaterialKey { material: 848, variant: Some("MossyBrick".into()) },
                raw_name: "Brick".into(),
                display_name: "MossyBrick".into(),
                base_display_name: "Brick".into(),
                is_custom: true,
            },
        ];

        let mut state = MaterialPickerState::default();
        let mut applied = HashSet::new();
        applied.insert(items[1].key.clone());

        // Search matches both display name and raw CamelCase name.
        state.search = "smoothplastic".into();
        let r = filter_and_sort_items(&items, &state, &applied);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].display_name, "Smooth Plastic");

        // Custom filter shows only MaterialVariants.
        state.clear_filters();
        state.filter_custom = true;
        let r = filter_and_sort_items(&items, &state, &applied);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].display_name, "MossyBrick");

        // Applied filter shows only materials used in Workspace.
        state.clear_filters();
        state.filter_applied = true;
        let r = filter_and_sort_items(&items, &state, &applied);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].display_name, "Smooth Plastic");

        // Recents filter preserves most-recently-used ordering.
        state.clear_filters();
        state.record_recent(items[0].key.clone());
        state.record_recent(items[2].key.clone());
        state.filter_recents = true;
        let r = filter_and_sort_items(&items, &state, &applied);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].display_name, "MossyBrick");
        assert_eq!(r[1].display_name, "Plastic");
    }

    #[test]
    fn sphere_renderer_produces_valid_images_for_all_profiles() {
        for name in [
            "Plastic",
            "SmoothPlastic",
            "Neon",
            "ForceField",
            "Glass",
            "Ice",
            "Metal",
            "CorrodedMetal",
            "CrackedLava",
            "Wood",
            "Brick",
        ] {
            let img = render_sphere_image(name, None, 32);
            assert_eq!(img.size, [32, 32]);
            // Center pixel must be non-transparent.
            let center = img.pixels[16 * 32 + 16];
            assert!(center.a() > 0, "center pixel transparent for {name}");
        }
    }
}
