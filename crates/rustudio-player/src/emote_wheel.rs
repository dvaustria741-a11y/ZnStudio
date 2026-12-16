//! Roblox-style radial Emotes wheel and error toast in Play.
//!
//! "." (or the TopBar Emotes menu item) toggles the 8-slot radial wheel:
//! the avatar's equipped emotes around the ring with their thumbnails (or
//! Roblox's built-in Animate emotes with pose silhouettes when none are
//! equipped). Click a wedge or press 1–8 to play; ".", Esc, clicking the
//! center hub, or clicking outside closes it. Picking sends "/e <name>"
//! through the chat path (players_chat.luau), which plays it via
//! Humanoid:PlayEmote and reports failures back as the top-left toast
//! ("You can't use Emotes right now.").

use std::collections::{HashMap, HashSet};
use std::f32::consts::{FRAC_PI_2, TAU};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, OnceLock};

use egui::{Color32, FontId, Mesh, Pos2, Rect, Shape, Stroke, Vec2};

use crate::game::Game;

/// Animate's own emotes, for avatars with none equipped.
const BUILT_IN: &[&str] = &["wave", "point", "cheer", "laugh", "dance", "dance2", "dance3"];

const SLOT_COUNT: usize = 8;
const WEDGE_ANGLE: f32 = TAU / SLOT_COUNT as f32;

const TOAST_FADE_IN: f64 = 0.15;
const TOAST_HOLD: f64 = 3.4;
const TOAST_FADE_OUT: f64 = 0.45;
const TOAST_TOTAL: f64 = TOAST_FADE_IN + TOAST_HOLD + TOAST_FADE_OUT;

struct Toast {
    text: String,
    started_at: f64,
}

struct Wheel {
    open: bool,
    thumbs: HashMap<u64, egui::TextureHandle>,
    asked: HashSet<u64>,
    tx: Sender<(u64, egui::ColorImage)>,
    rx: Receiver<(u64, egui::ColorImage)>,
    toast: Option<Toast>,
}

fn wheel() -> &'static Mutex<Wheel> {
    static W: OnceLock<Mutex<Wheel>> = OnceLock::new();
    W.get_or_init(|| {
        let (tx, rx) = channel();
        Mutex::new(Wheel {
            open: false,
            thumbs: HashMap::new(),
            asked: HashSet::new(),
            tx,
            rx,
            toast: None,
        })
    })
}

/// "." pressed in Play or TopBar Emotes clicked.
pub fn toggle() {
    if let Ok(mut w) = wheel().lock() {
        w.open = !w.open;
    }
}

/// Explicitly closes the emote wheel (e.g. on Escape or when EmotesMenu is disabled).
pub fn close() {
    if let Ok(mut w) = wheel().lock() {
        w.open = false;
    }
}

pub fn is_open() -> bool {
    wheel().lock().map(|w| w.open).unwrap_or(false)
}

/// Center angle (radians, egui screen coords where -PI/2 is up) for 0-based slot `k`.
fn slot_center_angle(k: usize) -> f32 {
    -FRAC_PI_2 + (k % SLOT_COUNT) as f32 * WEDGE_ANGLE
}

/// Polar hit-test: returns the 0-based wedge index (0..8, 0 = top slot "1")
/// if `pos` lies inside the annular ring `[r_inner, r_outer]`.
fn hit_wedge(pos: Pos2, center: Pos2, r_inner: f32, r_outer: f32) -> Option<usize> {
    let d = pos - center;
    let dist = d.length();
    if dist < r_inner || dist > r_outer {
        return None;
    }
    let a = d.y.atan2(d.x);
    let start = -FRAC_PI_2 - WEDGE_ANGLE * 0.5;
    let rel = (a - start).rem_euclid(TAU);
    Some(((rel / WEDGE_ANGLE).floor() as usize) % SLOT_COUNT)
}

/// Builds a smooth annular sector mesh from `r_inner` to `r_outer` spanning `[a0, a1]`,
/// with per-ring colors so we can render both the base dark disc and the radial hover glow.
fn annular_sector_mesh(
    center: Pos2,
    r_inner: f32,
    r_outer: f32,
    a0: f32,
    a1: f32,
    angular_steps: usize,
    ring_colors: &[(f32, Color32)],
) -> Mesh {
    let mut mesh = Mesh::default();
    let rings = ring_colors.len();
    if rings < 2 || angular_steps == 0 {
        return mesh;
    }
    let cols = angular_steps + 1;
    for &(t, color) in ring_colors {
        let r = r_inner + (r_outer - r_inner) * t;
        for j in 0..=angular_steps {
            let u = j as f32 / angular_steps as f32;
            let a = a0 + (a1 - a0) * u;
            let pos = center + Vec2::new(a.cos(), a.sin()) * r;
            mesh.colored_vertex(pos, color);
        }
    }
    for i in 0..(rings - 1) {
        let row0 = (i * cols) as u32;
        let row1 = ((i + 1) * cols) as u32;
        for j in 0..angular_steps as u32 {
            mesh.add_triangle(row0 + j, row0 + j + 1, row1 + j);
            mesh.add_triangle(row0 + j + 1, row1 + j + 1, row1 + j);
        }
    }
    mesh
}

/// Draws a pill-capped arc hugging the inner edge of the center hub for the hovered wedge.
fn paint_selection_arc(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    mid_angle: f32,
    half_span: f32,
    thickness: f32,
    color: Color32,
) {
    let steps = 16usize;
    let a0 = mid_angle - half_span;
    let a1 = mid_angle + half_span;
    let mut pts = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let a = a0 + (a1 - a0) * (i as f32 / steps as f32);
        pts.push(center + Vec2::new(a.cos(), a.sin()) * radius);
    }
    if let (Some(&first), Some(&last)) = (pts.first(), pts.last()) {
        painter.add(Shape::line(pts, Stroke::new(thickness, color)));
        painter.circle_filled(first, thickness * 0.5, color);
        painter.circle_filled(last, thickness * 0.5, color);
    }
}

/// Draws a clean stylized humanoid pose silhouette for built-in emotes (or while thumbnails load).
fn paint_emote_silhouette(
    painter: &egui::Painter,
    center: Pos2,
    size: f32,
    emote_name: &str,
    color: Color32,
) {
    let s = size * 0.5;
    let p = |x: f32, y: f32| center + Vec2::new(x * s, y * s);
    let limb = |a: Pos2, b: Pos2, w: f32| {
        painter.line_segment([a, b], Stroke::new(w, color));
        painter.circle_filled(a, w * 0.45, color);
        painter.circle_filled(b, w * 0.45, color);
    };

    let lw = (size * 0.105).clamp(2.2, 5.5);
    let tw = (size * 0.22).clamp(4.5, 11.0);
    let head_r = (size * 0.115).clamp(2.6, 6.2);

    match emote_name.to_ascii_lowercase().as_str() {
        "wave" => {
            // Right arm raised high waving, left arm relaxed down.
            painter.circle_filled(p(-0.04, -0.66), head_r, color);
            limb(p(-0.02, -0.44), p(0.0, 0.08), tw);
            limb(p(0.14, -0.38), p(0.36, -0.60), lw);
            limb(p(0.36, -0.60), p(0.42, -0.84), lw);
            limb(p(-0.16, -0.36), p(-0.34, -0.02), lw);
            limb(p(-0.08, 0.14), p(-0.20, 0.78), lw);
            limb(p(0.08, 0.14), p(0.18, 0.78), lw);
        }
        "point" => {
            // Arm extended horizontally pointing right.
            painter.circle_filled(p(-0.10, -0.64), head_r, color);
            limb(p(-0.08, -0.42), p(-0.04, 0.10), tw);
            limb(p(0.08, -0.36), p(0.68, -0.40), lw);
            limb(p(-0.22, -0.36), p(-0.34, 0.04), lw);
            limb(p(-0.12, 0.14), p(-0.24, 0.78), lw);
            limb(p(0.06, 0.14), p(0.22, 0.78), lw);
        }
        "cheer" => {
            // Both arms raised high in a celebratory V, legs slightly apart.
            painter.circle_filled(p(0.0, -0.64), head_r, color);
            limb(p(0.0, -0.42), p(0.0, 0.10), tw);
            limb(p(-0.14, -0.38), p(-0.46, -0.80), lw);
            limb(p(0.14, -0.38), p(0.46, -0.80), lw);
            limb(p(-0.10, 0.14), p(-0.26, 0.78), lw);
            limb(p(0.10, 0.14), p(0.26, 0.78), lw);
        }
        "laugh" => {
            // Leaned back slightly, arms tucked near torso.
            painter.circle_filled(p(-0.14, -0.60), head_r, color);
            limb(p(-0.06, -0.38), p(0.04, 0.12), tw);
            limb(p(-0.16, -0.30), p(-0.38, -0.06), lw);
            limb(p(-0.38, -0.06), p(-0.10, -0.04), lw);
            limb(p(0.12, -0.30), p(0.34, -0.10), lw);
            limb(p(0.34, -0.10), p(0.12, -0.02), lw);
            limb(p(-0.06, 0.16), p(-0.22, 0.78), lw);
            limb(p(0.12, 0.16), p(0.26, 0.78), lw);
        }
        "dance" => {
            // Disco/groovy diagonal arms, dynamic stance.
            painter.circle_filled(p(0.04, -0.66), head_r, color);
            limb(p(0.02, -0.44), p(-0.04, 0.08), tw);
            limb(p(0.16, -0.38), p(0.50, -0.78), lw);
            limb(p(-0.14, -0.34), p(-0.50, 0.04), lw);
            limb(p(-0.12, 0.14), p(-0.32, 0.78), lw);
            limb(p(0.08, 0.14), p(0.22, 0.50), lw);
            limb(p(0.22, 0.50), p(0.34, 0.78), lw);
        }
        "dance2" => {
            // Side sway with hands out at waist/shoulders.
            painter.circle_filled(p(-0.06, -0.64), head_r, color);
            limb(p(-0.04, -0.42), p(0.06, 0.10), tw);
            limb(p(-0.18, -0.34), p(-0.54, -0.22), lw);
            limb(p(-0.54, -0.22), p(-0.46, -0.52), lw);
            limb(p(0.14, -0.34), p(0.52, -0.26), lw);
            limb(p(0.52, -0.26), p(0.46, 0.06), lw);
            limb(p(-0.06, 0.14), p(-0.26, 0.78), lw);
            limb(p(0.14, 0.14), p(0.28, 0.78), lw);
        }
        "dance3" => {
            // Energetic jump/hip-hop pose with elbows bent out.
            painter.circle_filled(p(0.0, -0.66), head_r, color);
            limb(p(0.0, -0.44), p(0.0, 0.06), tw);
            limb(p(-0.16, -0.36), p(-0.46, -0.14), lw);
            limb(p(-0.46, -0.14), p(-0.28, -0.48), lw);
            limb(p(0.16, -0.36), p(0.46, -0.14), lw);
            limb(p(0.46, -0.14), p(0.28, -0.48), lw);
            limb(p(-0.10, 0.12), p(-0.34, 0.48), lw);
            limb(p(-0.34, 0.48), p(-0.18, 0.80), lw);
            limb(p(0.10, 0.12), p(0.34, 0.48), lw);
            limb(p(0.34, 0.48), p(0.18, 0.80), lw);
        }
        _ => {
            // Neutral standing silhouette fallback.
            painter.circle_filled(p(0.0, -0.64), head_r, color);
            limb(p(0.0, -0.42), p(0.0, 0.10), tw);
            limb(p(-0.16, -0.36), p(-0.32, 0.06), lw);
            limb(p(0.16, -0.36), p(0.32, 0.06), lw);
            limb(p(-0.10, 0.14), p(-0.18, 0.78), lw);
            limb(p(0.10, 0.14), p(0.18, 0.78), lw);
        }
    }
}

/// Renders the Roblox-style top-left error banner ("You can't use Emotes right now.").
fn paint_emote_toast(painter: &egui::Painter, rect: Rect, text: &str, alpha: f32) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.01 {
        return;
    }
    let font = FontId::proportional(16.0);
    let text_color = Color32::from_rgba_unmultiplied(245, 247, 250, (245.0 * a) as u8);
    let galley = painter.layout_no_wrap(text.to_string(), font, text_color);

    let top_y = rect.min.y + 44.0;
    let pad_x = 16.0;
    let icon_box = 22.0;
    let gap = 14.0;
    let banner_h = 46.0;
    let banner_w = (pad_x + icon_box + gap + galley.size().x + pad_x + 8.0)
        .max(280.0)
        .min(rect.width());
    let banner = Rect::from_min_size(Pos2::new(rect.min.x, top_y), Vec2::new(banner_w, banner_h));

    painter.rect_filled(
        banner,
        0.0,
        Color32::from_rgba_unmultiplied(24, 28, 33, (214.0 * a) as u8),
    );

    // Tilted Roblox-style white square badge with dark "!" inside.
    let badge_center = Pos2::new(banner.min.x + pad_x + icon_box * 0.5, banner.center().y);
    let half = icon_box * 0.46;
    let tilt = -0.22f32; // ~-12.6 degrees
    let (sin_t, cos_t) = tilt.sin_cos();
    let rot = |x: f32, y: f32| {
        badge_center + Vec2::new(x * cos_t - y * sin_t, x * sin_t + y * cos_t)
    };
    let corners = vec![
        rot(-half, -half),
        rot(half, -half),
        rot(half, half),
        rot(-half, half),
    ];
    let badge_col = Color32::from_rgba_unmultiplied(245, 247, 250, (245.0 * a) as u8);
    painter.add(Shape::convex_polygon(corners, badge_col, Stroke::NONE));

    // Bold "!" inside the tilted badge.
    let bang_col = Color32::from_rgba_unmultiplied(24, 28, 33, (250.0 * a) as u8);
    painter.line_segment(
        [rot(0.0, -half * 0.56), rot(0.0, half * 0.14)],
        Stroke::new(2.8, bang_col),
    );
    painter.circle_filled(rot(0.0, half * 0.46), 1.7, bang_col);

    // Message text.
    let text_pos = Pos2::new(
        banner.min.x + pad_x + icon_box + gap,
        banner.center().y - galley.size().y * 0.5,
    );
    painter.galley(text_pos, galley, text_color);
}

impl Game {
    /// Draws the Roblox-style radial Emotes wheel (when open) and any active
    /// emote error toast over the game view. Number keys 1–8 pick from the
    /// wheel while it's open. Returns `true` when the open wheel consumed
    /// pointer input so world clicks don't pass through.
    pub fn emote_wheel(&mut self, ui: &mut egui::Ui, rect: Rect, slots: &mut Vec<usize>) -> bool {
        let Ok(mut w) = wheel().lock() else { return false };
        if self.play.is_none() {
            w.open = false;
            w.toast = None;
            return false;
        }

        let ctx = ui.ctx().clone();
        let now = ctx.input(|i| i.time);

        // Drain any emote error notice emitted by Lua (e.g. "You can't use Emotes right now.").
        if let Some(msg) = rustudio_engine::gui::share().emote_notice.take() {
            w.toast = Some(Toast { text: msg, started_at: now });
        }

        let painter = ui.painter_at(rect).with_layer_id(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("emote_wheel"),
        ));

        // Always render active error toast even after the wheel closes.
        if let Some(toast) = &w.toast {
            let elapsed = (now - toast.started_at).max(0.0);
            if elapsed >= TOAST_TOTAL {
                w.toast = None;
            } else {
                let alpha = if elapsed < TOAST_FADE_IN {
                    (elapsed / TOAST_FADE_IN) as f32
                } else if elapsed < TOAST_FADE_IN + TOAST_HOLD {
                    1.0
                } else {
                    (1.0 - (elapsed - TOAST_FADE_IN - TOAST_HOLD) / TOAST_FADE_OUT) as f32
                };
                paint_emote_toast(&painter, rect, &toast.text, alpha);
                ctx.request_repaint();
            }
        }

        if !w.open {
            return false;
        }

        while let Ok((id, img)) = w.rx.try_recv() {
            let t = ctx.load_texture(format!("emote-{id}"), img, egui::TextureOptions::LINEAR);
            w.thumbs.insert(id, t);
        }

        // Build the 8-slot array: Option<(display_label, emote_name_for_/e, asset_id)>.
        let mut slot_items: [Option<(String, String, Option<u64>)>; SLOT_COUNT] = Default::default();
        let mut any_equipped = false;
        if let Some(look) = self.account.avatar() {
            let mut eq: Vec<_> = look.emotes.iter().filter(|e| e.2 > 0).cloned().collect();
            eq.sort_by_key(|e| e.2);
            for (name, id, slot) in eq.into_iter().take(SLOT_COUNT) {
                let idx = (slot as usize).saturating_sub(1) % SLOT_COUNT;
                slot_items[idx] = Some((name.clone(), name, Some(id)));
                any_equipped = true;
            }
        }
        if !any_equipped {
            for (idx, name) in BUILT_IN.iter().enumerate().take(SLOT_COUNT) {
                let mut label = name.to_string();
                label[..1].make_ascii_uppercase();
                slot_items[idx] = Some((label, name.to_string(), None));
            }
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let want: Vec<u64> = slot_items
                .iter()
                .filter_map(|it| it.as_ref().and_then(|i| i.2))
                .filter(|id| !w.asked.contains(id))
                .collect();
            if !want.is_empty() {
                w.asked.extend(want.iter().copied());
                let tx = w.tx.clone();
                std::thread::spawn(move || {
                    let got = rustudio_account::characters::thumbnails(
                        rustudio_account::characters::Thumb::Asset,
                        &want,
                    )
                    .unwrap_or_default();
                    for (id, bytes) in got {
                        if let Ok(img) = image::load_from_memory(&bytes) {
                            let img = img.thumbnail(150, 150).to_rgba8();
                            let size = [img.width() as usize, img.height() as usize];
                            let _ = tx.send((
                                id,
                                egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()),
                            ));
                        }
                    }
                });
            }
        }

        let center = rect.center();
        let r_outer = (rect.height().min(rect.width()) * 0.36).clamp(130.0, 220.0);
        let r_inner = r_outer * 0.45;
        let ring_thickness = r_outer - r_inner;

        let pointer_pos = ctx.input(|i| i.pointer.latest_pos());
        let primary_clicked = ctx.input(|i| i.pointer.primary_clicked());
        let any_pressed = ctx.input(|i| i.pointer.any_pressed());

        let hovered_slot = pointer_pos.and_then(|p| hit_wedge(p, center, r_inner, r_outer));
        let pointer_in_wheel = pointer_pos.is_some_and(|p| p.distance(center) <= r_outer);
        let pointer_in_hub = pointer_pos.is_some_and(|p| p.distance(center) < r_inner);

        // 1. Outer translucent dark wheel disc (annular ring r_inner..r_outer).
        let disc_col = Color32::from_rgba_unmultiplied(24, 27, 30, 178);
        painter.add(Shape::mesh(annular_sector_mesh(
            center,
            r_inner,
            r_outer,
            0.0,
            TAU,
            96,
            &[(0.0, disc_col), (1.0, disc_col)],
        )));

        // 2. Radial spotlight glow inside the hovered wedge.
        if let Some(k) = hovered_slot {
            let mid = slot_center_angle(k);
            let a0 = mid - WEDGE_ANGLE * 0.5;
            let a1 = mid + WEDGE_ANGLE * 0.5;
            let glow_rings = [
                (0.00, Color32::from_rgba_unmultiplied(255, 255, 255, 118)),
                (0.28, Color32::from_rgba_unmultiplied(255, 255, 255, 86)),
                (0.58, Color32::from_rgba_unmultiplied(255, 255, 255, 48)),
                (0.84, Color32::from_rgba_unmultiplied(255, 255, 255, 22)),
                (1.00, Color32::from_rgba_unmultiplied(255, 255, 255, 8)),
            ];
            painter.add(Shape::mesh(annular_sector_mesh(
                center,
                r_inner,
                r_outer,
                a0,
                a1,
                12,
                &glow_rings,
            )));
        }

        // 3. Eight radial divider lines separating the pie wedges.
        let divider_stroke = Stroke::new(1.25, Color32::from_rgba_unmultiplied(255, 255, 255, 76));
        for k in 0..SLOT_COUNT {
            let a = -FRAC_PI_2 + (k as f32 - 0.5) * WEDGE_ANGLE;
            let dir = Vec2::new(a.cos(), a.sin());
            painter.line_segment(
                [center + dir * (r_inner + 1.0), center + dir * (r_outer - 1.0)],
                divider_stroke,
            );
        }

        // 4. Inner center hub circle.
        painter.circle_filled(center, r_inner, Color32::from_rgba_unmultiplied(18, 20, 23, 236));
        painter.circle_stroke(
            center,
            r_inner,
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 22)),
        );

        // 5. Crisp white curved selection arc just inside the center hub rim.
        if let Some(k) = hovered_slot {
            paint_selection_arc(
                &painter,
                center,
                r_inner - 7.5,
                slot_center_angle(k),
                0.26, // ~15 degrees each side
                3.8,
                Color32::from_rgba_unmultiplied(255, 255, 255, 240),
            );
        }

        // 6 & 7. Slot numbers (1..8) and emote thumbnails / pose silhouettes.
        let r_num = r_inner + ring_thickness * 0.19;
        let r_icon = r_inner + ring_thickness * 0.63;
        let num_font = FontId::proportional((r_outer * 0.075).clamp(12.0, 16.0));
        let icon_base = ring_thickness * 0.58;

        for k in 0..SLOT_COUNT {
            let a = slot_center_angle(k);
            let dir = Vec2::new(a.cos(), a.sin());
            let hot = hovered_slot == Some(k);

            let num_pos = center + dir * r_num;
            let num_col = if hot {
                Color32::WHITE
            } else if slot_items[k].is_some() {
                Color32::from_rgba_unmultiplied(235, 238, 242, 225)
            } else {
                Color32::from_rgba_unmultiplied(200, 205, 212, 165)
            };
            painter.text(
                num_pos,
                egui::Align2::CENTER_CENTER,
                (k + 1).to_string(),
                num_font.clone(),
                num_col,
            );

            if let Some((_, emote_name, asset_id)) = &slot_items[k] {
                let icon_pos = center + dir * r_icon;
                let icon_size = if hot { icon_base * 1.07 } else { icon_base };
                match asset_id.and_then(|id| w.thumbs.get(&id)) {
                    Some(tex) => {
                        let r = Rect::from_center_size(icon_pos, Vec2::splat(icon_size));
                        painter.image(
                            tex.id(),
                            r,
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    }
                    None => {
                        let sil_col = if hot {
                            Color32::from_rgba_unmultiplied(245, 248, 252, 245)
                        } else {
                            Color32::from_rgba_unmultiplied(206, 212, 218, 215)
                        };
                        paint_emote_silhouette(&painter, icon_pos, icon_size, emote_name, sil_col);
                    }
                }
            }
        }

        // 8. Center hub label (cleanly word-wrapped and centered).
        let (hub_text, hub_col) = match hovered_slot {
            Some(k) => match &slot_items[k] {
                Some((label, _, _)) => (label.clone(), Color32::WHITE),
                None => ("Empty".to_string(), Color32::from_rgba_unmultiplied(190, 196, 204, 175)),
            },
            None => ("Emotes".to_string(), Color32::from_rgba_unmultiplied(240, 243, 247, 235)),
        };
        let hub_font = FontId::proportional((r_inner * 0.21).clamp(14.0, 20.0));
        let mut job = egui::text::LayoutJob::simple(hub_text, hub_font, hub_col, r_inner * 1.52);
        job.halign = egui::Align::Center;
        let galley = painter.layout_job(job);
        let galley_pos = Pos2::new(center.x, center.y - galley.size().y * 0.5);
        painter.galley(galley_pos, galley, hub_col);

        if pointer_in_wheel && hovered_slot.and_then(|k| slot_items[k].as_ref()).is_some() {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        // Selection via click or number keys 1..8.
        let mut picked: Option<String> = None;
        if primary_clicked {
            if let Some(k) = hovered_slot {
                if let Some((_, name, _)) = &slot_items[k] {
                    picked = Some(name.clone());
                }
            }
        }
        for s in std::mem::take(slots) {
            if s < SLOT_COUNT {
                if let Some((_, name, _)) = &slot_items[s] {
                    picked = Some(name.clone());
                }
            }
        }

        let clicked_outside = any_pressed
            && pointer_pos.is_some_and(|p| p.distance(center) > r_outer && rect.contains(p));
        let clicked_hub = primary_clicked && pointer_in_hub;

        if picked.is_some() || clicked_outside || clicked_hub {
            w.open = false;
        }
        drop(w);

        if let (Some(name), Some(s)) = (picked, self.play.as_mut()) {
            s.game.input.chat.push(format!("/e {name}"));
        }

        pointer_in_wheel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polar_hit_test_maps_slots_clockwise_from_top() {
        let center = Pos2::new(200.0, 200.0);
        let r_inner = 80.0;
        let r_outer = 180.0;
        let mid = (r_inner + r_outer) * 0.5;

        // Inside hub or outside wheel -> None.
        assert_eq!(hit_wedge(center, center, r_inner, r_outer), None);
        assert_eq!(hit_wedge(center + Vec2::new(0.0, -50.0), center, r_inner, r_outer), None);
        assert_eq!(hit_wedge(center + Vec2::new(0.0, -200.0), center, r_inner, r_outer), None);

        // Slot 1 (idx 0) = top, Slot 3 (idx 2) = right, Slot 5 (idx 4) = bottom, Slot 7 (idx 6) = left.
        assert_eq!(hit_wedge(center + Vec2::new(0.0, -mid), center, r_inner, r_outer), Some(0));
        assert_eq!(hit_wedge(center + Vec2::new(mid, 0.0), center, r_inner, r_outer), Some(2));
        assert_eq!(hit_wedge(center + Vec2::new(0.0, mid), center, r_inner, r_outer), Some(4));
        assert_eq!(hit_wedge(center + Vec2::new(-mid, 0.0), center, r_inner, r_outer), Some(6));

        // Diagonals: Slot 2 (top-right), Slot 4 (bottom-right), Slot 6 (bottom-left), Slot 8 (top-left).
        let diag = mid * std::f32::consts::FRAC_1_SQRT_2;
        assert_eq!(hit_wedge(center + Vec2::new(diag, -diag), center, r_inner, r_outer), Some(1));
        assert_eq!(hit_wedge(center + Vec2::new(diag, diag), center, r_inner, r_outer), Some(3));
        assert_eq!(hit_wedge(center + Vec2::new(-diag, diag), center, r_inner, r_outer), Some(5));
        assert_eq!(hit_wedge(center + Vec2::new(-diag, -diag), center, r_inner, r_outer), Some(7));
    }
}
