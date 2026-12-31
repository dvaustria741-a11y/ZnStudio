//! Viewport/Game-level Pixel Path Inspector glue:
//! - Multi-hit 3D raycast (`Scene::raycast_candidates` + exact shapes/meshes + Terrain/Water)
//! - Exact coordinate mapping from viewport logical points/UV to GPU texels
//! - Synchronous CPU attribution + one-shot GPU capture arming, finish, and non-blocking poll
//! - Clean crosshair / status banner overlay while armed

use std::collections::HashSet;

use egui::{Color32, CornerRadius, FontId, Pos2, Rect, Stroke, StrokeKind, Vec2};
use glam::Vec3;
use rbx_dom_weak::types::{Ref, Variant};
use rustudio_core::doc::Document;
use rustudio_core::math::{Ray, Xform};
use rustudio_core::profiler::pixel_inspect::{self, GuiLayerHit, WorldHit};
use rustudio_render::pixel_probe::CaptureMeta;
use rustudio_render::render::{LightRaw, TexMode};
use rustudio_render::scene::{Scene, ScenePart};

use crate::game::Game;

impl Game {
    /// Checks if a Pixel Path Inspector capture has been requested and, if the
    /// renderer is idle, performs synchronous CPU attribution (3D multi-hit
    /// raycast, lighting/lightgrid/local lights, 2D GUI stack) and arms the
    /// one-shot GPU capture before `Renderer::render` runs.
    pub fn maybe_begin_pixel_inspect(
        &mut self,
        rect: Rect,
        rrect: Rect,
        size: [u32; 2],
        lights: &[LightRaw],
        extra_gui_layers: &[GuiLayerHit],
    ) {
        if size[0] == 0 || size[1] == 0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let Some(r) = self.renderer.as_mut() else {
            return;
        };
        if r.pixel_probe_busy() {
            return;
        }
        let Some(req) = pixel_inspect::take_pick_request() else {
            return;
        };
        let Some(rs) = self.render_state.as_ref() else {
            pixel_inspect::set_pending(false);
            return;
        };

        let u = req.uv[0].clamp(0.0, 1.0);
        let v = req.uv[1].clamp(0.0, 1.0);
        let screen_p = Pos2::new(rect.min.x + u * rect.width(), rect.min.y + v * rect.height());
        let tx = ((u * size[0] as f32).floor() as i32).clamp(0, size[0] as i32 - 1) as u32;
        let ty = ((v * size[1] as f32).floor() as i32).clamp(0, size[1] as i32 - 1) as u32;

        let ray = self.cam.ray(rrect, screen_p);
        let terrain = self.terrain_drawn.as_ref().map(|(_, tr, vox)| (*tr, vox));
        let world_hits = multi_hit_world(&self.doc, &self.scene, terrain, &ray);

        let primary_pos = world_hits
            .iter()
            .find(|h| !h.occluded_by_opaque)
            .map(|h| Vec3::from_array(h.world_pos));
        let lighting = primary_pos.map(|wp| {
            r.attribute_lighting(
                &self.doc,
                wp,
                lights,
                self.lighting.lights.last_light_refs(),
                self.lighting.fx.grid.as_deref(),
            )
        });

        let mut gui_layers = Vec::with_capacity(extra_gui_layers.len() + 8);
        gui_layers.extend_from_slice(extra_gui_layers);
        gui_layers.extend(self.gui.inspect_hits_at(&self.doc, screen_p, None, true));

        let (backend, binding_tier, msaa_samples) = r.pixel_inspect_env_info();
        let meta = CaptureMeta {
            seq: pixel_inspect::next_seq(),
            viewport_pos: [screen_p.x - rect.min.x, screen_p.y - rect.min.y],
            viewport_rect: [rect.min.x, rect.min.y, rect.width(), rect.height()],
            uv: [u, v],
            texel: [tx, ty],
            display_size: size,
            include_shader_probe: req.include_shader_probe,
            backend,
            binding_tier,
            msaa_samples,
            lighting_style: String::new(),
            tonemap: String::new(),
            exposure: 1.0,
            world_hits,
            lighting,
            gui_layers,
        };
        if !r.begin_pixel_capture(rs, meta) {
            pixel_inspect::set_pending(false);
        }
    }

    /// Finalizes a recording pixel capture after all display-target passes
    /// (`draw_adorn`, `draw_highlights`) have finished.
    pub fn finish_pixel_inspect(&mut self) {
        if let (Some(r), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref()) {
            r.finish_pixel_capture(rs);
        }
    }

    /// Polls for a completed GPU pixel capture and publishes it to the
    /// Profiler UI mailbox (non-blocking, WASM/mobile safe).
    pub fn poll_pixel_inspect(&mut self, ctx: &egui::Context) {
        let Some(r) = self.renderer.as_mut() else {
            return;
        };
        let Some(rs) = self.render_state.as_ref() else {
            return;
        };
        if let Some(res) = r.poll_pixel_capture(rs) {
            pixel_inspect::publish_result(res);
            ctx.request_repaint();
        } else if r.pixel_probe_busy() || pixel_inspect::is_pending() {
            ctx.request_repaint();
        }
    }

    /// Paints the Pixel Inspector crosshair, target marker, and top banner over
    /// the viewport without modifying the 3D GPU render target.
    pub fn draw_pixel_inspect_overlay(
        &self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        rect: Rect,
        hover_pos: Option<Pos2>,
    ) {
        let armed = pixel_inspect::armed();
        let accent = rustudio_engine::theme::select();
        let pill_bg = Color32::from_rgba_unmultiplied(15, 18, 25, 232);
        let pill_border = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 150);

        if armed {
            // Top floating HUD pill with Tabler icon + Esc keycap
            let title = if pixel_inspect::freeze_frame() {
                "Pixel Inspector · Frozen"
            } else {
                "Pixel Inspector · Click any pixel"
            };
            let title_g = painter.layout_no_wrap(
                title.to_string(),
                FontId::proportional(12.5),
                Color32::from_rgb(238, 241, 247),
            );
            let esc_g = painter.layout_no_wrap(
                "Esc".to_string(),
                FontId::monospace(10.5),
                Color32::from_rgb(175, 184, 198),
            );
            let icon_w = 16.0;
            let key_w = esc_g.size().x + 10.0;
            let total_w = 12.0 + icon_w + 7.0 + title_g.size().x + 10.0 + key_w + 10.0;
            let pill_r = Rect::from_center_size(
                Pos2::new(rect.center().x, rect.top() + 26.0),
                Vec2::new(total_w, 30.0),
            );
            painter.rect_filled(
                pill_r.translate(Vec2::new(0.0, 2.0)),
                CornerRadius::same(15),
                Color32::from_rgba_unmultiplied(0, 0, 0, 80),
            );
            painter.rect_filled(pill_r, CornerRadius::same(15), pill_bg);
            painter.rect_stroke(pill_r, CornerRadius::same(15), Stroke::new(1.0, pill_border), StrokeKind::Inside);

            let icon_r = Rect::from_center_size(
                Pos2::new(pill_r.left() + 12.0 + icon_w * 0.5, pill_r.center().y),
                Vec2::splat(14.0),
            );
            rustudio_engine::ti::paint(painter, icon_r, "color-picker", accent);

            let tx_x = pill_r.left() + 12.0 + icon_w + 7.0;
            painter.galley(
                Pos2::new(tx_x, pill_r.center().y - title_g.size().y * 0.5),
                title_g.clone(),
                Color32::WHITE,
            );
            let key_r = Rect::from_min_size(
                Pos2::new(tx_x + title_g.size().x + 10.0, pill_r.center().y - 9.0),
                Vec2::new(key_w, 18.0),
            );
            painter.rect_filled(key_r, CornerRadius::same(4), Color32::from_rgba_unmultiplied(255, 255, 255, 18));
            painter.rect_stroke(key_r, CornerRadius::same(4), Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 36)), StrokeKind::Inside);
            painter.galley(
                Pos2::new(key_r.center().x - esc_g.size().x * 0.5, key_r.center().y - esc_g.size().y * 0.5),
                esc_g,
                Color32::WHITE,
            );

            if let Some(p) = hover_pos.filter(|p| rect.contains(*p)) {
                ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
                let halo = Stroke::new(2.5, Color32::from_rgba_unmultiplied(0, 0, 0, 140));
                let fg = Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 230));
                for seg in [
                    [Pos2::new(p.x - 14.0, p.y), Pos2::new(p.x - 5.0, p.y)],
                    [Pos2::new(p.x + 5.0, p.y), Pos2::new(p.x + 14.0, p.y)],
                    [Pos2::new(p.x, p.y - 14.0), Pos2::new(p.x, p.y - 5.0)],
                    [Pos2::new(p.x, p.y + 5.0), Pos2::new(p.x, p.y + 14.0)],
                ] {
                    painter.line_segment(seg, halo);
                    painter.line_segment(seg, fg);
                }
                painter.rect_stroke(
                    Rect::from_center_size(p, Vec2::splat(6.0)),
                    1.0,
                    Stroke::new(1.2, accent),
                    StrokeKind::Outside,
                );
                if let Some([tw, th]) = self.renderer.as_ref().and_then(|r| r.display_size()) {
                    let u = ((p.x - rect.min.x) / rect.width().max(1.0)).clamp(0.0, 1.0);
                    let v = ((p.y - rect.min.y) / rect.height().max(1.0)).clamp(0.0, 1.0);
                    let tx = ((u * tw as f32).floor() as i32).clamp(0, tw as i32 - 1);
                    let ty = ((v * th as f32).floor() as i32).clamp(0, th as i32 - 1);
                    let tag = format!("{tx}, {ty}");
                    let g = painter.layout_no_wrap(tag, FontId::monospace(11.0), Color32::from_rgb(230, 235, 245));
                    let lp = Pos2::new(
                        (p.x + 14.0).min(rect.right() - g.size().x - 14.0),
                        (p.y + 14.0).min(rect.bottom() - g.size().y - 12.0),
                    );
                    let lr = Rect::from_min_size(lp - Vec2::new(6.0, 3.0), g.size() + Vec2::new(12.0, 6.0));
                    painter.rect_filled(lr, CornerRadius::same(4), pill_bg);
                    painter.rect_stroke(lr, CornerRadius::same(4), Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 34)), StrokeKind::Inside);
                    painter.galley(lp, g, Color32::WHITE);
                }
            }
        }

        // Draw crisp target reticle + colour badge only while actively inspecting
        // or hovering the Pixel Inspector loupe (so closing/disarming hides it cleanly).
        if !pixel_inspect::show_reticle() {
            return;
        }
        pixel_inspect::with_latest_result(|opt| {
            let Some(res) = opt else { return };
            let p = Pos2::new(
                rect.min.x + res.uv[0] * rect.width(),
                rect.min.y + res.uv[1] * rect.height(),
            );
            if !rect.contains(p) {
                return;
            }
            painter.circle_stroke(p, 8.0, Stroke::new(2.5, Color32::from_rgba_unmultiplied(0, 0, 0, 175)));
            painter.circle_stroke(p, 7.5, Stroke::new(1.5, accent));
            painter.circle_filled(p, 1.8, Color32::WHITE);

            let hex = format!("#{:02X}{:02X}{:02X}", res.final_srgb[0], res.final_srgb[1], res.final_srgb[2]);
            let g = painter.layout_no_wrap(hex, FontId::monospace(10.5), Color32::from_rgb(238, 241, 247));
            let bx = (p.x + 12.0).min(rect.right() - g.size().x - 28.0);
            let by = (p.y - 22.0).max(rect.top() + 6.0);
            let br = Rect::from_min_size(Pos2::new(bx, by), Vec2::new(g.size().x + 24.0, 20.0));
            painter.rect_filled(br, CornerRadius::same(4), pill_bg);
            painter.rect_stroke(br, CornerRadius::same(4), Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 36)), StrokeKind::Inside);
            let sw = Rect::from_min_size(Pos2::new(br.left() + 5.0, br.center().y - 5.0), Vec2::splat(10.0));
            painter.rect_filled(
                sw,
                CornerRadius::same(2),
                Color32::from_rgb(res.final_srgb[0], res.final_srgb[1], res.final_srgb[2]),
            );
            painter.rect_stroke(sw, CornerRadius::same(2), Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 60)), StrokeKind::Inside);
            painter.galley(
                Pos2::new(sw.right() + 5.0, br.center().y - g.size().y * 0.5),
                g,
                Color32::WHITE,
            );
        });
    }
}

/// Multi-hit 3D raycast collecting every `ScenePart` (opaque, transparent,
/// glass, decal host, skinned, locked, `CanQuery == false`) plus solid Terrain
/// and Terrain Water intersected by `ray`, sorted front-to-back.
pub fn multi_hit_world(
    doc: &Document,
    scene: &Scene,
    terrain: Option<(Ref, &rustudio_core::terrain::Voxels)>,
    ray: &Ray,
) -> Vec<WorldHit> {
    let mut hits: Vec<WorldHit> = Vec::new();

    // 1. All SceneParts via the SAH BVH (returning f32::INFINITY disables pruning).
    scene.raycast_candidates(ray.origin, ray.dir, f32::INFINITY, |_, sp, _| {
        if let Some((t, normal)) = ray_scene_part_exact(doc, ray, sp) {
            hits.push(build_part_hit(doc, sp, ray, t, normal));
        }
        f32::INFINITY
    });

    // 2. Terrain solid + water chunks (Terrain is excluded from Scene::parts).
    if let Some((tr, vox)) = terrain {
        collect_terrain_hits(doc, tr, vox, ray, &mut hits);
    }

    hits.sort_by(|a, b| a.distance.total_cmp(&b.distance));

    // Mark hits strictly behind the first fully opaque non-glass surface.
    let mut first_opaque_dist: Option<f32> = None;
    for h in &mut hits {
        if let Some(od) = first_opaque_dist {
            if h.distance > od + 0.02 {
                h.occluded_by_opaque = true;
            }
        }
        if !h.occluded_by_opaque && h.transparency <= 0.001 && !h.render_path.contains("Glass") && !h.render_path.contains("Water") {
            first_opaque_dist = Some(h.distance);
        }
    }

    hits
}

fn build_part_hit(doc: &Document, sp: &ScenePart, ray: &Ray, t: f32, normal: Vec3) -> WorldHit {
    let world_pos = ray.origin + ray.dir * t;
    let path = pixel_inspect::instance_path(doc, sp.r);
    let class_name = doc
        .class_of(sp.r)
        .map(|c| c.to_string())
        .unwrap_or_else(|| "BasePart".to_string());
    let transparency = (1.0 - sp.draw.alpha).clamp(0.0, 1.0);
    let material = part_material_name(doc, sp);
    let color = pixel_inspect::linear_to_srgb_u8(sp.draw.color);

    let kind_code = sp.draw.material.round() as u32 & 7;
    let render_path = if sp.skinned {
        if transparency > 0.001 {
            "Skinned Transparent (Split)"
        } else {
            "Skinned Opaque (GPU Skinning)"
        }
    } else if kind_code == 3 {
        if transparency > 0.001 {
            "Glass Transparent (Split + Refraction)"
        } else {
            "Glass Opaque"
        }
    } else if kind_code == 1 {
        if transparency > 0.001 {
            "Neon Transparent (Split)"
        } else {
            "Neon Opaque (Emissive)"
        }
    } else if transparency > 0.001 {
        "Transparent (Split See-Through)"
    } else if sp.tex_kind == TexMode::Cutout {
        "Cutout Alpha-Test (Scene)"
    } else {
        "Opaque (Scene)"
    }
    .to_string();

    let mut assets = Vec::new();
    if let Some(m) = &sp.mesh_asset {
        if !m.id.is_empty() {
            assets.push(format!("Mesh: {}", m.id));
        }
    }
    if let Some(tex) = &sp.texture_id {
        if !tex.is_empty() {
            assets.push(format!("Texture: {tex}"));
        }
    }
    if let Some((em, _)) = &sp.emissive {
        if !em.is_empty() {
            assets.push(format!("Emissive: {em}"));
        }
    }
    // Check decals matching the hit face normal in part local space, and
    // those over the whole mesh.
    let local_n = (sp.xf.rot.transpose() * normal).normalize_or_zero();
    let hit_face = normal_id_of(local_n);
    for d in &sp.decals {
        let whole_mesh = d.mesh_uvs && sp.mesh_asset.is_some();
        if (whole_mesh || d.face == hit_face) && !d.id.is_empty() && d.transparency < 0.999 {
            let kind = if d.tiling.is_some() { "Texture" } else { "Decal" };
            let on = if whole_mesh { "whole mesh".to_string() } else { format!("face {hit_face}") };
            assets.push(format!("{kind} ({on}): {}", d.id));
        }
    }

    WorldHit {
        distance: t,
        world_pos: world_pos.to_array(),
        normal: normal.to_array(),
        instance_ref: Some(sp.r),
        path,
        class_name,
        material,
        color,
        transparency,
        reflectance: sp.draw.reflectance,
        render_path,
        assets,
        occluded_by_opaque: false,
    }
}

fn normal_id_of(n: Vec3) -> u32 {
    let ax = n.x.abs();
    let ay = n.y.abs();
    let az = n.z.abs();
    if ax >= ay && ax >= az {
        if n.x >= 0.0 { 0 } else { 3 } // Right / Left
    } else if ay >= ax && ay >= az {
        if n.y >= 0.0 { 1 } else { 4 } // Top / Bottom
    } else if n.z >= 0.0 {
        2 // Back (+Z)
    } else {
        5 // Front (-Z)
    }
}

fn part_material_name(doc: &Document, sp: &ScenePart) -> String {
    if let Some(Variant::Enum(e)) = doc.prop(sp.r, "Material") {
        return material_enum_name(e.to_u32()).to_string();
    }
    match sp.draw.material.round() as u32 & 7 {
        1 => "Neon",
        2 => "SmoothPlastic",
        3 => "Glass",
        4 => "Metal",
        _ => "Plastic",
    }
    .to_string()
}

fn material_enum_name(v: u32) -> &'static str {
    match v {
        256 => "Plastic",
        272 => "SmoothPlastic",
        288 => "Neon",
        512 => "Wood",
        528 => "WoodPlanks",
        784 => "Marble",
        800 => "Slate",
        816 => "Concrete",
        832 => "Granite",
        848 => "Brick",
        864 => "Pebble",
        880 => "Cobblestone",
        896 => "Rock",
        912 => "Sandstone",
        928 => "Basalt",
        944 => "CrackedLava",
        960 => "Limestone",
        976 => "Pavement",
        1040 => "CorrodedMetal",
        1056 => "DiamondPlate",
        1072 => "Foil",
        1088 => "Metal",
        1280 => "Grass",
        1284 => "LeafyGrass",
        1296 => "Sand",
        1312 => "Fabric",
        1328 => "Snow",
        1344 => "Mud",
        1360 => "Ground",
        1376 => "Asphalt",
        1392 => "Salt",
        1536 => "Ice",
        1552 => "Glacier",
        1568 => "Glass",
        1584 => "ForceField",
        2048 => "Water",
        _ => "Plastic",
    }
}

fn ray_scene_part_exact(doc: &Document, ray: &Ray, sp: &ScenePart) -> Option<(f32, Vec3)> {
    let class = doc.class_of(sp.r);
    if let Some(cls) = class.as_deref() {
        if cls == "MeshPart" || cls.ends_with("Operation") {
            let gxf = Xform {
                pos: sp.xf.pos + sp.xf.rot * sp.draw_offset,
                rot: sp.xf.rot,
            };
            ray.hit_obb(&gxf, sp.size)?;
            if let Some(bvh) = sp
                .mesh_asset
                .as_ref()
                .filter(|a| !a.id.is_empty())
                .and_then(|a| rustudio_core::mesh_bvh::for_mesh(&a.id))
            {
                let inv = gxf.rot.transpose();
                let size = sp.size.max(Vec3::splat(1e-4));
                let o = (inv * (ray.origin - gxf.pos)) / size;
                let dl = (inv * ray.dir) / size;
                if let Some((t, n)) = bvh.ray_normal(o, dl) {
                    let wn = (gxf.rot * (n / size)).normalize_or_zero();
                    return Some((t, wn));
                }
            }
            return enter_obb_normal(ray, &gxf, sp.size);
        }
        let kind = rustudio_physics::query_shapes::kind_of(doc, sp.r, cls);
        if kind != rustudio_physics::query_shapes::BOX {
            return rustudio_physics::query_shapes::ray_part(
                &sp.xf,
                sp.size,
                kind,
                ray.origin,
                ray.dir,
            );
        }
    }
    enter_obb_normal(ray, &sp.xf, sp.size)
}

fn enter_obb_normal(ray: &Ray, xf: &Xform, size: Vec3) -> Option<(f32, Vec3)> {
    let inv = xf.rot.transpose();
    let o = inv * (ray.origin - xf.pos);
    let d = inv * ray.dir;
    let h = size * 0.5;
    let mut tmin = f32::NEG_INFINITY;
    let mut tmax = f32::INFINITY;
    let mut hit_axis = 0usize;
    let mut hit_sign = 1.0f32;
    for a in 0..3 {
        if d[a].abs() < 1e-8 {
            if o[a] < -h[a] || o[a] > h[a] {
                return None;
            }
        } else {
            let mut t1 = (-h[a] - o[a]) / d[a];
            let mut t2 = (h[a] - o[a]) / d[a];
            let mut s = -1.0f32;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
                s = 1.0;
            }
            if t1 > tmin {
                tmin = t1;
                hit_axis = a;
                hit_sign = s;
            }
            tmax = tmax.min(t2);
            if tmin > tmax {
                return None;
            }
        }
    }
    if tmax < 0.0 {
        return None;
    }
    let t = if tmin >= 0.0 { tmin } else { 0.0 };
    let mut ln = Vec3::ZERO;
    ln[hit_axis] = hit_sign;
    Some((t, (xf.rot * ln).normalize_or_zero()))
}

fn collect_terrain_hits(
    doc: &Document,
    terrain_ref: Ref,
    v: &rustudio_core::terrain::Voxels,
    ray: &Ray,
    out: &mut Vec<WorldHit>,
) {
    let dir = ray.dir.normalize_or_zero();
    if dir.length_squared() < 1e-6 {
        return;
    }
    let Some((vlo, vhi)) = v.bounds() else { return };
    let vox = rustudio_core::terrain::VOXEL;
    let pad = vox * 2.0;
    let lo = Vec3::new(vlo[0] as f32, vlo[1] as f32, vlo[2] as f32) * vox - Vec3::splat(pad);
    let hi = Vec3::new((vhi[0] + 1) as f32, (vhi[1] + 1) as f32, (vhi[2] + 1) as f32) * vox + Vec3::splat(pad);

    let (mut t0, mut t1) = (0.0f32, 2000.0f32);
    for k in 0..3 {
        if dir[k].abs() < 1e-9 {
            if ray.origin[k] < lo[k] || ray.origin[k] > hi[k] {
                return;
            }
            continue;
        }
        let (a, b) = ((lo[k] - ray.origin[k]) / dir[k], (hi[k] - ray.origin[k]) / dir[k]);
        t0 = t0.max(a.min(b));
        t1 = t1.min(a.max(b));
    }
    if t0 > t1 {
        return;
    }

    let step = vox * 16.0;
    let mut seen: HashSet<[i32; 3]> = HashSet::new();
    let mut best_solid: Option<(f32, Vec3)> = None;
    let mut t = t0;
    let mut iters = 0usize;
    while t < t1 && iters < 64 {
        iters += 1;
        let seg_end = (t + step).min(t1);
        let a = ray.origin + dir * t;
        let b = ray.origin + dir * seg_end;
        let mn = a.min(b);
        let mx = a.max(b);
        let chunk_span = vox * 32.0;
        let c0 = [
            (mn.x / chunk_span).floor() as i32,
            (mn.y / chunk_span).floor() as i32,
            (mn.z / chunk_span).floor() as i32,
        ];
        let c1 = [
            (mx.x / chunk_span).floor() as i32,
            (mx.y / chunk_span).floor() as i32,
            (mx.z / chunk_span).floor() as i32,
        ];
        for cx in c0[0]..=c1[0] {
            for cy in c0[1]..=c1[1] {
                for cz in c0[2]..=c1[2] {
                    let key = [cx, cy, cz];
                    if !seen.insert(key) || !v.chunk_near(key) {
                        continue;
                    }
                    let verts = rustudio_core::terrain::chunk_triangles(v, key, &|_| false);
                    for tri in verts.chunks_exact(3) {
                        let p0 = Vec3::from(tri[0].pos);
                        let p1 = Vec3::from(tri[1].pos);
                        let p2 = Vec3::from(tri[2].pos);
                        if let Some((d, n)) = ray_tri(ray.origin, dir, p0, p1, p2) {
                            if d >= t0 && d <= t1 && best_solid.is_none_or(|(bt, _)| d < bt) {
                                best_solid = Some((d, n));
                            }
                        }
                    }
                }
            }
        }
        if best_solid.is_some_and(|(bt, _)| bt <= seg_end) {
            break;
        }
        t = seg_end;
    }

    if let Some((d, n)) = best_solid {
        let wp = ray.origin + dir * d;
        out.push(WorldHit {
            distance: d,
            world_pos: wp.to_array(),
            normal: n.to_array(),
            instance_ref: Some(terrain_ref),
            path: pixel_inspect::instance_path(doc, terrain_ref),
            class_name: "Terrain".into(),
            material: "SmoothTerrain".into(),
            color: [110, 145, 95],
            transparency: 0.0,
            reflectance: 0.0,
            render_path: "Terrain Solid (SmoothCluster)".into(),
            assets: Vec::new(),
            occluded_by_opaque: false,
        });
    }
}

fn ray_tri(o: Vec3, d: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Option<(f32, Vec3)> {
    let e1 = b - a;
    let e2 = c - a;
    let p = d.cross(e2);
    let det = e1.dot(p);
    if det <= 1e-7 {
        return None;
    }
    let inv = 1.0 / det;
    let tvec = o - a;
    let u = tvec.dot(p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = tvec.cross(e1);
    let v = d.dot(q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = e2.dot(q) * inv;
    if t < 0.0 {
        return None;
    }
    Some((t, e1.cross(e2).normalize_or_zero()))
}
