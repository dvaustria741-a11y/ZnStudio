//! Rustudio logo, bundled primitive artwork, and Tabler class glyphs.

use egui::{Painter, Rect, Sense, Vec2};

/// The same embedded artwork is used in the chrome and native window icon.
const LOGO_PNG: &[u8] = include_bytes!("../assets/icons/rustudio-256.png");
/// Compact 64x64 December logo variant (~8 KB) used for the corner logo and window icon.
const CHRISTMAS_LOGO_PNG: &[u8] = include_bytes!("../assets/icons/rustudio-christmas-64.png");

/// Recolor the regular app icon for the menu. Preserve its silhouette and
/// use the original shading as opacity so the eyes and tile edges stay visible.
pub fn paint_menu_logo(p: &Painter, badge: Rect) {
    let r = Rect::from_center_size(badge.center(), Vec2::splat(20.0));
    let tint = if rustudio_engine::theme::is_dark() {
        egui::Color32::WHITE
    } else {
        rustudio_engine::theme::text()
    };
    paint_logo_texture(p, r, "rustudio-menu-logo", tint, || {
        let mut icon = image::load_from_memory(LOGO_PNG).expect("embedded Rustudio icon").to_rgba8();
        for pixel in icon.pixels_mut() {
            let [r, g, b, a] = pixel.0;
            let value = r.max(g).max(b);
            pixel.0 = [255, 255, 255, ((a as u16 * value as u16) / 255) as u8];
        }
        image::imageops::resize(&icon, 64, 64, image::imageops::FilterType::Lanczos3).into_raw()
    });
}

pub fn paint_logo(p: &Painter, r: Rect) {
    paint_logo_texture(p, r, "rustudio-app-icon", egui::Color32::WHITE, || logo_rgba(64));
}

fn paint_logo_texture(p: &Painter, r: Rect, name: &'static str, tint: egui::Color32, rgba: impl FnOnce() -> Vec<u8>) {
    let id = egui::Id::new(name);
    let texture = p
        .ctx()
        .data_mut(|data| data.get_temp::<egui::TextureHandle>(id))
        .unwrap_or_else(|| {
            let rgba = rgba();
            let image = egui::ColorImage::from_rgba_unmultiplied([64, 64], &rgba);
            let texture =
                p.ctx()
                    .load_texture(name, image, egui::TextureOptions::LINEAR);
            p.ctx()
                .data_mut(|data| data.insert_temp(id, texture.clone()));
            texture
        });
    p.image(
        texture.id(),
        r,
        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        tint,
    );
}

pub fn logo(ui: &mut egui::Ui, size: f32) {
    let festive = crate::christmas::is_active();
    let sense = if festive { Sense::click() } else { Sense::hover() };
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(size), sense);
    paint_logo(ui.painter(), r);
    if festive {
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() {
            crate::christmas::trigger(ui.ctx());
        }
    }
}

/// RGBA pixels of the logo for the window icon.
pub fn logo_rgba(size: u32) -> Vec<u8> {
    let bytes = if crate::christmas::is_active() { CHRISTMAS_LOGO_PNG } else { LOGO_PNG };
    let image = image::load_from_memory(bytes)
        .expect("embedded Rustudio icon must be a valid PNG")
        .to_rgba8();
    if image.width() == size && image.height() == size {
        return image.into_raw();
    }
    image::imageops::resize(&image, size, size, image::imageops::FilterType::Lanczos3).into_raw()
}

/// Monotonic visual revision bumped when the active Icon Pack changes.
#[inline]
pub fn rev() -> u64 {
    rustudio_engine::ti::icon_pack_rev()
}

/// Small icon for a class in the Explorer and dialogs: checks active Icon Pack
/// overrides first (bitmap PNG, sprite-sheet atlas cell, or glyph/color remap),
/// else bundled primitive artwork or its Tabler glyph in its family's colour.
pub fn paint_class_icon(p: &Painter, r: Rect, class: &str) {
    paint_instance_icon(p, r, class, None);
}

/// Paints an instance icon in Explorer, checking active Icon Pack overrides
/// first (including runtime Modern/Classic Studio icons) before falling back to
/// RusTudio's bundled primitive shape artwork and Tabler class glyphs.
pub fn paint_instance_icon(p: &Painter, r: Rect, class: &str, shape: Option<u32>) {
    paint_instance_icon_tinted(p, r, class, shape, None);
}

/// Instance-specific color, without changing class icon or Icon Pack state.
pub fn paint_instance_icon_tinted(
    p: &Painter,
    r: Rect,
    class: &str,
    shape: Option<u32>,
    tint: Option<egui::Color32>,
) {
    let icon = crate::addons::resolve_instance_icon(class, tint.is_some());
    paint_resolved_instance_icon(p, r, class, shape, tint, icon);
}

fn paint_resolved_instance_icon(
    p: &Painter,
    r: Rect,
    class: &str,
    shape: Option<u32>,
    tint: Option<egui::Color32>,
    icon: Option<crate::addons::ClassIconOverride>,
) {
    if let Some(ov) = icon {
        match ov {
            crate::addons::ClassIconOverride::Bitmap { rev, key, bytes } => {
                let painted = match tint {
                    Some(tint) => rustudio_engine::ti::paint_cached_bitmap_recolored(
                        p, r, "addon-class-icon", rev, &key, &bytes, tint,
                    ),
                    None => rustudio_engine::ti::paint_cached_bitmap(
                        p, r, "addon-class-icon", rev, &key, &bytes,
                    ),
                };
                if painted {
                    return;
                }
            }
            crate::addons::ClassIconOverride::AtlasCell { rev, key, bytes, index } => {
                if rustudio_engine::ti::paint_cached_atlas_cell_recolored(
                    p,
                    r,
                    "addon-class-atlas",
                    rev,
                    &key,
                    &bytes,
                    index,
                    tint,
                ) {
                    return;
                }
            }
            crate::addons::ClassIconOverride::Glyph { glyph, color } => {
                let (default_name, default_color) = crate::class_icons::icon_for(class);
                let name = glyph.as_deref().unwrap_or(default_name);
                let col = color.unwrap_or(default_color);
                rustudio_engine::ti::paint_with_instance_tint(p, r.expand(1.0), name, col, tint);
                return;
            }
        }
    }
    if paint_part_icon(p, r, class, shape) { return; }
    let (default_name, color) = crate::class_icons::icon_for(class);
    // Match Studio's Explorer: Folder icons with an IconTint fill solid with
    // the tint color instead of rendering as thin outlines.
    let name = if class == "Folder" && tint.is_some() && default_name == "folder" {
        "folder-filled"
    } else {
        default_name
    };
    rustudio_engine::ti::paint_with_instance_tint(p, r.expand(1.0), name, color, tint);
}

pub fn class_icon(ui: &mut egui::Ui, class: &str, size: f32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    paint_class_icon(ui.painter(), r, class);
}

/// Shape-dependent Part artwork, also used for dedicated primitive classes.
pub fn paint_part_icon(p: &Painter, r: Rect, class: &str, shape: Option<u32>) -> bool {
    let Some((name, bytes)) = part_artwork(class, shape) else { return false; };
    let id = egui::Id::new(("primitive-icon", name));
    let texture = p.ctx().data_mut(|data| data.get_temp::<egui::TextureHandle>(id))
        .unwrap_or_else(|| {
            let rgba = image::load_from_memory(bytes).expect("embedded primitive icon").to_rgba8();
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [rgba.width() as usize, rgba.height() as usize], rgba.as_raw());
            let texture = p.ctx().load_texture(name, image, egui::TextureOptions::LINEAR);
            p.ctx().data_mut(|data| data.insert_temp(id, texture.clone()));
            texture
        });
    p.image(texture.id(), r, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
    true
}

fn part_artwork(class: &str, shape: Option<u32>) -> Option<(&'static str, &'static [u8])> {
    Some(match (class, shape) {
        ("WedgePart", _) | ("Part", Some(3)) => ("Wedge", include_bytes!("../assets/icons/parts/WedgePart.png")),
        ("CornerWedgePart", _) | ("Part", Some(4)) => ("CornerWedge", include_bytes!("../assets/icons/parts/CornerWedgePart.png")),
        ("TrussPart", _) => ("Truss", include_bytes!("../assets/icons/parts/TrussPart.png")),
        ("Part", Some(0)) => ("Sphere", include_bytes!("../assets/icons/parts/Sphere.png")),
        ("Part", Some(2)) => ("Cylinder", include_bytes!("../assets/icons/parts/Cylinder.png")),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addons::ClassIconOverride;
    use egui::Color32;
    use std::sync::Arc;

    #[test]
    fn folder_icon_tint_bitmap_and_atlas_share_mask_across_colors() {
        // Yellow artwork with a dark, partially transparent detail. The
        // neutral mask must allow blue without discarding the original alpha.
        let img = image::RgbaImage::from_fn(4, 2, |x, _| {
            if x == 2 { image::Rgba([60, 40, 10, 128]) }
            else { image::Rgba([255, 210, 80, 255]) }
        });
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let bytes: Arc<[u8]> = png.into();
        for atlas in [false, true] {
            let ctx = egui::Context::default();
            let icon = if atlas {
                ClassIconOverride::AtlasCell { rev: 1, key: "fixture".into(), bytes: bytes.clone(), index: 1 }
            } else {
                ClassIconOverride::Bitmap { rev: 1, key: "fixture".into(), bytes: bytes.clone() }
            };
            let mut previous_texture = None;
            for tint in [Color32::RED, Color32::BLUE, Color32::GREEN] {
                let mut frame = ctx.run_ui(Default::default(), |ui| {
                    let rect = Rect::from_min_size(egui::pos2(20.0, 20.0), Vec2::splat(16.0));
                    paint_resolved_instance_icon(ui.painter(), rect, "Folder", None, Some(tint), Some(icon.clone()));
                });
                let mesh = frame.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Mesh(m) if m.vertices.iter().all(|v| v.color == tint) => Some(m),
                    _ => None,
                }).expect("class artwork must use the instance tint");
                if let Some(previous) = previous_texture {
                    assert_eq!(mesh.texture_id, previous);
                    assert!(!frame.textures_delta.set.contains_key(&previous), "tint change uploaded a texture");
                } else {
                    let delta = frame.textures_delta.set[&mesh.texture_id].first().expect("initial mask upload");
                    let egui::ImageData::Color(img) = &delta.image;
                    assert_eq!(img.pixels[0], Color32::WHITE);
                    assert_eq!(img.pixels[2].a(), 128);
                    assert_eq!(img.pixels[2].r(), img.pixels[2].b());
                    previous_texture = Some(mesh.texture_id);
                }
                if atlas {
                    assert!(mesh.vertices.iter().all(|v| (0.5..=1.0).contains(&v.uv.x)));
                }
                frame.textures_delta.clear();
            }
            // Generic/unmodified folders still use the original artwork.
            let mut frame = ctx.run_ui(Default::default(), |ui| {
                let rect = Rect::from_min_size(egui::pos2(20.0, 20.0), Vec2::splat(16.0));
                paint_resolved_instance_icon(ui.painter(), rect, "Folder", None, None, Some(icon.clone()));
            });
            let original = frame.textures_delta.set.values().flatten().find(|delta| delta.image.size() == [4, 2]
                && matches!(&delta.image, egui::ImageData::Color(img) if img.pixels[0] == Color32::from_rgb(255, 210, 80)));
            assert!(original.is_some(), "untinted original artwork changed");
            frame.textures_delta.clear();
        }
    }
}
