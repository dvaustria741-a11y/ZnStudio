//! Data-driven editor finishes. Paint behind the existing widgets so that
//! hit-testing, focus, clipping and layout remain owned by the editor.
use crate::addons::rgba_to_color32;
use egui::{pos2, Color32, Mesh, Rect, Shape, Stroke, StrokeKind};
use rustudio_addons::chrome::{Brush, Chrome, Ink, Role, Trail};
use std::cell::RefCell;

thread_local! {
    // Snapshot on the UI thread at the same boundary as the egui palette.
    // No registry locks during painting or egui callbacks.
    static STYLE: RefCell<Chrome> = RefCell::default();
}

pub fn with_style<T>(f: impl FnOnce(&Chrome) -> T) -> T {
    STYLE.with_borrow(f)
}

/// A theme can request system decorations. Hyprland draws a border without
/// a caption, so the editor must keep its own title and window buttons.
pub fn system_caption_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *AVAILABLE.get_or_init(|| !crate::hypr::active())
    }
    #[cfg(not(target_os = "linux"))]
    {
        cfg!(windows)
    }
}

pub fn native_frame() -> bool {
    with_style(|s| s.native_frame) && system_caption_available()
}

fn color(c: Ink) -> Color32 {
    rgba_to_color32(c.0)
}

/// Pick the requested frame before creating the first native viewport.
pub fn load_style() {
    STYLE.set(crate::addons::active_chrome());
}

pub fn configure(ctx: &egui::Context) {
    let chrome = crate::addons::active_chrome();
    ctx.global_style_mut(|style| {
        let v = &mut style.visuals;
        if let Some(s) = &chrome.popup_shadow {
            v.popup_shadow = egui::epaint::Shadow {
                offset: s.offset,
                blur: s.blur,
                spread: s.spread,
                color: color(s.color),
            };
        }
        for (stroke, ink) in [
            (&mut v.window_stroke, chrome.window_border),
            (&mut v.widgets.inactive.bg_stroke, chrome.control_border),
            (&mut v.widgets.hovered.bg_stroke, chrome.hover_border),
            (&mut v.widgets.open.bg_stroke, chrome.open_border),
        ] {
            if let Some(c) = ink {
                *stroke = Stroke::new(1., color(c));
            }
        }
        if let Some(c) = chrome.open_fill {
            v.widgets.open.weak_bg_fill = color(c);
        }
    });
    STYLE.set(chrome);
}

pub fn has(role: Role) -> bool {
    with_style(|s| s.surfaces.contains_key(&role))
}

fn brush_for(style: &Chrome, role: Role) -> Option<&Brush> {
    style.surfaces.get(&role).or_else(|| match role {
        Role::Hover | Role::Pressed => style.surfaces.get(&Role::Selection),
        Role::CardHover => style.surfaces.get(&Role::Card),
        _ => None,
    })
}

pub fn paint(p: &egui::Painter, rect: Rect, role: Role) -> bool {
    with_style(|s| {
        let Some(brush) = brush_for(s, role) else {
            return false;
        };
        if p.is_visible() && p.clip_rect().intersects(rect) {
            p.with_clip_rect(rect).add(finish(rect, brush));
        }
        true
    })
}

// Reserve the background before the panel lays out its children. Only then
// do we know the actual height, including scaled text and frame margins.
pub fn panel<R>(
    ui: &mut egui::Ui,
    role: Role,
    base: Color32,
    show: impl FnOnce(&mut egui::Ui, Color32) -> egui::InnerResponse<R>,
) {
    if !has(role) {
        show(ui, base);
        return;
    }
    let slot = ui.painter().add(Shape::Noop);
    let rect = show(ui, Color32::TRANSPARENT).response.rect;
    with_style(|s| {
        if let Some(brush) = s.surfaces.get(&role) {
            ui.painter()
                .with_clip_rect(rect)
                .set(slot, finish(rect, brush));
        }
    });
}

pub fn card_edges(p: &egui::Painter, r: Rect, thumb: Rect) {
    with_style(|s| {
        if let Some(c) = s.card_rim {
            p.rect_stroke(r.shrink(1.), 2., (1., color(c)), StrokeKind::Inside);
        }
        if let Some(c) = s.card_divider {
            p.hline(thumb.x_range(), thumb.bottom(), (1., color(c)));
        }
    })
}

pub fn gutter(r: Rect) -> Shape {
    with_style(|s| {
        s.surfaces
            .get(&Role::Gutter)
            .map_or(Shape::Noop, |b| finish(r, b))
    })
}

pub(crate) fn finish(rect: Rect, brush: &Brush) -> Shape {
    if !rect.is_finite() || !rect.is_positive() || brush.colors.is_empty() {
        return Shape::Noop;
    }
    let inset = if brush.border.is_some() {
        0.6_f32.min(rect.size().min_elem() * 0.25)
    } else {
        0.
    };
    let r = rect.shrink(inset);
    let mut parts = Vec::new();
    if brush.colors.len() == 1 {
        parts.push(Shape::rect_filled(r, brush.radius, color(brush.colors[0])));
    } else {
        let mut mesh = Mesh::default();
        for (i, ink) in brush.colors.iter().enumerate() {
            let t = brush
                .stops
                .get(i)
                .copied()
                .unwrap_or(i as f32 / (brush.colors.len() - 1) as f32);
            let [a, b] = if brush.horizontal {
                let x = r.left() + t * r.width();
                [pos2(x, r.top()), pos2(x, r.bottom())]
            } else {
                let y = r.top() + t * r.height();
                [pos2(r.left(), y), pos2(r.right(), y)]
            };
            mesh.colored_vertex(a, color(*ink));
            mesh.colored_vertex(b, color(*ink));
            if i > 0 {
                let k = 2 * (i as u32 - 1);
                mesh.add_triangle(k, k + 1, k + 2);
                mesh.add_triangle(k + 2, k + 1, k + 3);
            }
        }
        parts.push(Shape::mesh(mesh));
    }
    if !brush.trails.is_empty() {
        parts.push(trails(r, &brush.trails));
    }
    if let Some(c) = brush.border {
        parts.push(Shape::rect_stroke(
            rect,
            brush.radius,
            (1., color(c)),
            StrokeKind::Inside,
        ));
    }
    for (y, ink) in [(r.top() + 0.7, brush.rim), (r.bottom() - 0.5, brush.bottom)] {
        if let Some(c) = ink {
            parts.push(Shape::line_segment(
                [pos2(r.left() + 1., y), pos2(r.right() - 1., y)],
                (1., color(c)),
            ));
        }
    }
    Shape::Vec(parts)
}

fn trails(r: Rect, trails: &[Trail]) -> Shape {
    let mut mesh = Mesh::default();
    for t in trails {
        let base = mesh.vertices.len() as u32;
        let [red, green, blue, alpha] = t.color.0.to_array();
        for i in 0..=96 {
            let x = i as f32 / 96.;
            let y = 1.03 + t.shift - t.slope * x.powi(3) - 0.15 * (x * 3.4).sin();
            let a = (alpha as f32 * x.sqrt()) as u8;
            for (dy, opacity) in [(-t.width, 0), (0., a), (t.width, 0)] {
                mesh.colored_vertex(
                    pos2(r.left() + x * r.width(), r.top() + (y + dy) * r.height()),
                    Color32::from_rgba_unmultiplied(red, green, blue, opacity),
                );
            }
            if i > 0 {
                for j in 0..2 {
                    let k = base + 3 * (i - 1) + j;
                    mesh.add_triangle(k, k + 3, k + 1);
                    mesh.add_triangle(k + 1, k + 3, k + 4);
                }
            }
        }
    }
    Shape::mesh(mesh)
}

pub fn field(ui: &mut egui::Ui, edit: egui::TextEdit<'_>) -> egui::Response {
    if !has(Role::Field) {
        return ui.add(edit);
    }
    let slot = ui.painter().add(Shape::Noop);
    let response = ui.add(edit.background_color(Color32::TRANSPARENT));
    with_style(|s| {
        if let Some(brush) = s.surfaces.get(&Role::Field) {
            ui.painter()
                .with_clip_rect(response.rect)
                .set(slot, finish(response.rect, brush));
        }
    });
    response
}

pub fn button(ui: &mut egui::Ui, size: [f32; 2], text: &str, role: Role) -> egui::Response {
    let slot = ui.painter().add(Shape::Noop);
    let ink = if role == Role::Selection {
        rustudio_engine::theme::selection_text()
    } else {
        rustudio_engine::theme::text()
    };
    let response = ui.add_sized(
        size,
        egui::Button::new(egui::RichText::new(text).color(ink).strong())
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE),
    );
    let current = if response.is_pointer_button_down_on() {
        Role::Pressed
    } else if response.hovered() {
        Role::Hover
    } else {
        role
    };
    with_style(|s| {
        if let Some(b) = brush_for(s, current).or_else(|| brush_for(s, role)) {
            ui.painter()
                .with_clip_rect(response.rect)
                .set(slot, finish(response.rect, b));
        }
    });
    if response.has_focus() {
        ui.painter()
            .rect_stroke(response.rect.shrink(2.), 2., (1., ink), StrokeKind::Inside);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustudio_addons::UiTheme;

    #[test]
    fn brush_meshes_and_live_switch() {
        let sample = r##"
id = "example.citrus"
appearance = "light"
[chrome]
native_frame = true
[chrome.surfaces.welcome]
colors = ["#fff", "#ffdb82", "#458789"]
stops = [0.0, 0.4, 1.0]
trails = [{ shift = 0.2, slope = -0.8, width = 0.1, color = "#ffffff77" }]
[chrome.surfaces.ribbon]
colors = ["#ffcc80", "#ffebbc", "#86cfc7"]
horizontal = true
rim = "#ffffff90"
bottom = "#194253"
[chrome.surfaces.selection]
colors = ["#ddffbc"]
border = "#387331"
radius = 3
"##;
        let (theme, warnings) = UiTheme::parse_toml(sample, "example", "Citrus").unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(theme.chrome.surfaces.len(), 3);
        for brush in theme.chrome.surfaces.values() {
            for size in [egui::vec2(16., 12.), egui::vec2(1600., 900.)] {
                let r = Rect::from_min_size(pos2(7., 3.), size);
                let Shape::Vec(parts) = finish(r, brush) else {
                    panic!("missing brush")
                };
                for part in parts {
                    if let Shape::Mesh(mesh) = part {
                        assert!(mesh.is_valid());
                        assert!(mesh.vertices.iter().all(|v| v.pos.is_finite()));
                    }
                }
            }
        }
        let _guard = crate::addons::THEME_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::addons::init(rustudio_addons::DiscoveryConfig::builtins_only());
        let ctx = egui::Context::default();
        crate::addons::preview_ui_theme(&theme);
        configure(&ctx);
        assert!(has(Role::Welcome));
        #[cfg(target_os = "linux")]
        {
            assert_eq!(native_frame(), !crate::hypr::active());
            if std::env::var_os("RUSTUDIO_NATIVE_TITLEBAR").is_none() {
                assert_eq!(crate::window_chrome::enabled(), crate::hypr::active());
            }
        }
        crate::addons::restore_active_ui_theme();
        configure(&ctx);
        assert!(!has(Role::Welcome));
        assert!(!native_frame());
    }
}
