//! The Blender button in the top bar and the fullscreen Blender viewer it opens:
//! a movable 3D view of the Blender scene on a baseplate, drawn by
//! [`super::blender_view`] from the geometry the add-on pushes.
//!
//! Controls: drag to orbit, two fingers (or right/middle drag, or Shift+drag)
//! to pan, pinch or scroll to zoom, double-tap to frame everything. A joystick
//! (touch) or W A S D Q E (keyboard) flies the camera, like Roblox Studio.

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Color32, CornerRadius, Key, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use glam::{Vec2 as GVec2, Vec3};
use rustudio_engine::theme;

use super::blender;
use super::blender_view as bv;
use crate::app::Editor;

/// Everything the viewer remembers between frames.
pub(crate) struct Viewer {
    pub open: bool,
    cam: bv::Camera,
    scene: Option<Arc<bv::Scene>>,
    scene_seq: u64,
    label: String,
    framed: bool,
    tex: Option<egui::TextureHandle>,
    /// What the last picture was made from: camera, size, scene, quality.
    key: [f32; 12],
    draft: bool,
    last_input: Instant,
    render_ms: f32,
    joy: Vec2,
    fly_up: f32,
    /// Blender's own render of the view ("Render shot"), shown instead of the 3D view.
    shot: Option<egui::TextureHandle>,
    shot_seen: u64,
    shot_label: String,
    show_shot: bool,
    shot_asked: Option<Instant>,
}

impl Default for Viewer {
    fn default() -> Self {
        Viewer {
            open: false,
            cam: bv::Camera::default(),
            scene: None,
            scene_seq: 0,
            label: String::new(),
            framed: false,
            tex: None,
            key: [f32::NAN; 12],
            draft: false,
            last_input: Instant::now(),
            render_ms: 0.0,
            joy: Vec2::ZERO,
            fly_up: 0.0,
            shot: None,
            shot_seen: 0,
            shot_label: String::new(),
            show_shot: false,
            shot_asked: None,
        }
    }
}

const BAR_H: f32 = 46.0;
const DRAFT_PIXELS: f32 = 0.35e6;
const FINAL_PIXELS: f32 = 2.4e6;
const SS_SAMPLES: f32 = 6.0e6;

fn fit(w: usize, h: usize, max_px: f32) -> (usize, usize) {
    let px = (w * h) as f32;
    if px <= max_px {
        return (w.max(8), h.max(8));
    }
    let k = (max_px / px).sqrt();
    (((w as f32 * k) as usize).max(8), ((h as f32 * k) as usize).max(8))
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8)
}

impl Editor {
    /// Measured width of [`Self::blender_top_button`]; 0 while the Blender tool group is off.
    pub fn blender_top_button_width(&self, ui: &egui::Ui, compact: bool) -> f32 {
        if !self.mcp.settings.groups.blender {
            return 0.0;
        }
        if compact {
            return 24.0;
        }
        let g = ui.painter().layout_no_wrap("Blender".into(), egui::FontId::proportional(13.0), theme::text());
        g.size().x + 26.0
    }

    /// The top bar's own Blender button (left of MCP): opens the fullscreen viewer.
    pub fn blender_top_button(&mut self, ui: &mut egui::Ui, compact: bool) {
        let w = self.blender_top_button_width(ui, compact);
        if w == 0.0 {
            return;
        }
        let (connected, line) = blender::panel_line();
        let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 24.0), Sense::click());
        let open = self.mcp.blender_view.viewer.open;
        let bg = if open {
            theme::active_tab()
        } else if resp.hovered() {
            theme::hover_bg()
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(r, 4.0, bg);
        ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0, theme::divider()), egui::StrokeKind::Inside);
        let icon_cx = if compact { r.center().x } else { r.min.x + 12.0 };
        let icon_r = Rect::from_center_size(Pos2::new(icon_cx, r.center().y), Vec2::splat(14.0));
        rustudio_engine::ti::paint(ui.painter(), icon_r, "cube", theme::text());
        let dot = if connected { Color32::from_rgb(90, 200, 120) } else { Color32::from_gray(130) };
        ui.painter().circle_filled(Pos2::new(icon_r.max.x + 1.0, r.min.y + 5.0), 3.0, dot);
        if !compact {
            let g = ui.painter().layout_no_wrap("Blender".into(), egui::FontId::proportional(13.0), theme::text());
            ui.painter().galley(Pos2::new(r.min.x + 23.0, r.center().y - g.size().y / 2.0), g, theme::text());
        }
        self.ui_rects.insert("blender.button", r);
        if resp.on_hover_text(format!("Blender viewer: {line}")).clicked() {
            self.blender_viewer_toggle();
        }
    }

    pub fn blender_viewer_toggle(&mut self) {
        let v = &mut self.mcp.blender_view.viewer;
        v.open = !v.open;
        if v.open {
            v.last_input = Instant::now();
            v.key = [f32::NAN; 12];
            let _ = blender::request_scene();
        }
    }

    /// The fullscreen viewer. Called with the MCP windows every frame.
    pub fn blender_viewer_window(&mut self, ctx: &egui::Context) {
        if !self.mcp.blender_view.viewer.open {
            return;
        }
        let screen = ctx.content_rect();
        let [il, it, ir, ib] = crate::android_bridge::safe_insets_for(ctx);
        let safe = Rect::from_min_max(
            Pos2::new(screen.min.x + il, screen.min.y + it),
            Pos2::new((screen.max.x - ir).max(screen.min.x + il + 200.0), (screen.max.y - ib).max(screen.min.y + it + 200.0)),
        );
        let touch = rustudio_core::rustudio_settings::touch_device() || rustudio_core::rustudio_settings::mobile_ui();
        let mut close = false;
        let mut open_setup = false;
        egui::Area::new(egui::Id::new("blender-viewer"))
            .order(egui::Order::Foreground)
            .fixed_pos(safe.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_clip_rect(safe);
                let (rect, _) = ui.allocate_exact_size(safe.size(), Sense::hover());
                let v = &mut self.mcp.blender_view.viewer;
                Self::viewer_body(ui, ctx, v, rect, touch, &mut close, &mut open_setup);
            });
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            close = true;
        }
        if open_setup {
            self.mcp.panel_open = true;
            self.mcp.tab = super::ui::Tab::Blender;
        }
        if close {
            self.mcp.blender_view.viewer.open = false;
        }
    }

    fn viewer_body(ui: &mut egui::Ui, ctx: &egui::Context, v: &mut Viewer, rect: Rect, touch: bool, close: &mut bool, open_setup: &mut bool) {
        let dt = ctx.input(|i| i.stable_dt).clamp(0.001, 0.05);
        let (connected, line) = blender::panel_line();

        // ---- what Blender pushed since the last frame
        if let Some((seq, scene, label)) = blender::scene_since(v.scene_seq) {
            if !v.framed && scene.tris() > 0 {
                let (c, r) = scene.center_radius();
                v.cam.frame_now(c, r);
                v.framed = true;
            }
            v.scene = Some(scene);
            v.scene_seq = seq;
            v.label = label;
        }
        if let Some((seq, jpeg, label)) = blender::frame_since(v.shot_seen) {
            if let Ok(img) = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg) {
                let rgba = img.to_rgba8();
                let size = [rgba.width() as usize, rgba.height() as usize];
                let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                v.shot = Some(ctx.load_texture("blender-shot", color, egui::TextureOptions::LINEAR));
                v.shot_label = label;
                if v.shot_asked.take().is_some() {
                    v.show_shot = true;
                }
            }
            v.shot_seen = seq;
        }

        // ---- the canvas and the camera controls
        let canvas = ui.interact(rect, egui::Id::new("blender-viewer-canvas"), Sense::click_and_drag());
        let mut moving = v.cam.animating();
        if !v.show_shot {
            let mt = ctx.input(|i| i.multi_touch());
            let shift = ctx.input(|i| i.modifiers.shift);
            if let Some(mt) = mt {
                if mt.zoom_delta != 1.0 {
                    v.cam.zoom(1.0 / mt.zoom_delta.clamp(0.5, 2.0));
                }
                let t = mt.translation_delta;
                v.cam.pan(GVec2::new(t.x, t.y), rect.height());
                moving = true;
            } else if canvas.dragged() {
                let d = canvas.drag_delta();
                let pan = shift
                    || canvas.dragged_by(egui::PointerButton::Secondary)
                    || canvas.dragged_by(egui::PointerButton::Middle);
                if pan {
                    v.cam.pan(GVec2::new(d.x, d.y), rect.height());
                } else {
                    v.cam.orbit(GVec2::new(d.x, d.y));
                }
                moving = true;
            }
            if canvas.hovered() {
                let s = ctx.input(|i| i.smooth_scroll_delta.y);
                if s != 0.0 {
                    v.cam.zoom((-s * 0.0022).exp());
                    moving = true;
                }
            }
            if canvas.double_clicked() {
                if let Some(sc) = &v.scene {
                    let (c, r) = sc.center_radius();
                    v.cam.frame(c, r);
                }
            }
            let mut fly = Vec3::ZERO;
            if !ctx.egui_wants_keyboard_input() {
                // (the editor's own W/E/R tool keys must not fire under the viewer)
                ctx.input_mut(|i| {
                    for k in [Key::W, Key::A, Key::S, Key::D, Key::Q, Key::E] {
                        i.consume_key(egui::Modifiers::NONE, k);
                    }
                });
                ctx.input(|i| {
                    let k = |a: Key| i.key_down(a) as i32 as f32;
                    fly.y += k(Key::W) - k(Key::S);
                    fly.x += k(Key::D) - k(Key::A);
                    fly.z += k(Key::E) - k(Key::Q);
                });
            }
            fly += Vec3::new(v.joy.x, -v.joy.y, v.fly_up);
            if fly != Vec3::ZERO {
                v.cam.fly(fly, dt);
                moving = true;
            }
            if v.cam.step(dt) {
                moving = true;
            }
        }
        if moving {
            v.last_input = Instant::now();
        }

        // ---- the picture
        let ppp = ctx.pixels_per_point();
        let (nw, nh) = ((rect.width() * ppp) as usize, (rect.height() * ppp) as usize);
        if v.show_shot {
            ui.painter().rect_filled(rect, 0.0, Color32::from_rgb(20, 21, 24));
            if let Some(t) = &v.shot {
                let sz = t.size_vec2();
                let k = (rect.width() / sz.x.max(1.0)).min((rect.height() / sz.y.max(1.0)).max(0.01));
                let r = Rect::from_center_size(rect.center(), sz * k);
                ui.painter().image(t.id(), r, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
            }
        } else {
            let interacting = v.last_input.elapsed() < Duration::from_millis(160);
            let quality_final = !interacting;
            let empty = bv::Scene::empty();
            let scene: &bv::Scene = v.scene.as_deref().unwrap_or(&empty);
            let (w, h, ss) = if quality_final {
                // Smooth edges beat raw pixel count: supersample a slightly smaller picture,
                // unless the scene is too heavy for that.
                if scene.tris() < 150_000 {
                    let (w, h) = fit(nw, nh, SS_SAMPLES / 4.0);
                    (w, h, 2)
                } else {
                    let (w, h) = fit(nw, nh, FINAL_PIXELS);
                    (w, h, 1)
                }
            } else {
                let (w, h) = fit(nw, nh, DRAFT_PIXELS);
                (w, h, 1)
            };
            let c = &v.cam;
            let key = [
                c.target.x, c.target.y, c.target.z, c.dist, c.yaw, c.pitch, c.ortho as u8 as f32, w as f32, h as f32,
                v.scene_seq as f32, ss as f32, v.scene.as_ref().map_or(0.0, |s| s.tris() as f32),
            ];
            let stale = key.iter().zip(&v.key).any(|(a, b)| a != b || a.is_nan() || b.is_nan());
            if (stale || (v.draft && quality_final)) && w > 8 && h > 8 {
                let t0 = Instant::now();
                let img = bv::render(scene, &v.cam, &bv::Opts { w, h, ss, threads: threads(), ground: true });
                v.render_ms = t0.elapsed().as_secs_f32() * 1000.0;
                let color = egui::ColorImage::from_rgba_unmultiplied([img.w, img.h], &img.rgba);
                match &mut v.tex {
                    Some(t) => t.set(color, egui::TextureOptions::LINEAR),
                    None => v.tex = Some(ctx.load_texture("blender-3d", color, egui::TextureOptions::LINEAR)),
                }
                v.key = key;
                v.draft = !quality_final;
            }
            if let Some(t) = &v.tex {
                ui.painter().image(t.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
            }
            if interacting || v.draft {
                ctx.request_repaint_after(Duration::from_millis(40));
            }
        }

        // ---- overlays: status, joystick, top bar
        let status = if v.show_shot {
            format!("Blender render: {}", v.shot_label)
        } else if !connected {
            "Blender not connected".to_string()
        } else if v.scene.is_none() {
            format!("{line}. Waiting for the scene...")
        } else {
            format!("{line}. {}", v.label)
        };
        let g = ui.painter().layout_no_wrap(status, egui::FontId::proportional(12.0), Color32::from_gray(235));
        let pill = Rect::from_min_size(Pos2::new(rect.min.x + 10.0, rect.max.y - 30.0), g.size() + Vec2::new(16.0, 10.0));
        ui.painter().rect_filled(pill, CornerRadius::same(10), Color32::from_black_alpha(140));
        ui.painter().galley(pill.min + Vec2::new(8.0, 5.0), g, Color32::from_gray(235));
        if !connected {
            let setup = Rect::from_center_size(rect.center(), Vec2::new(300.0, 74.0));
            ui.painter().rect_filled(setup, CornerRadius::same(10), Color32::from_black_alpha(170));
            let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(setup.shrink(10.0)));
            cui.vertical_centered(|ui| {
                ui.label(RichText::new("Blender is not connected").color(Color32::WHITE));
                if ui.button("Open Blender setup").clicked() {
                    *open_setup = true;
                }
            });
        }

        if touch && !v.show_shot {
            let c = Pos2::new(rect.min.x + 84.0, rect.max.y - 96.0);
            let r = 52.0;
            let jr = Rect::from_center_size(c, Vec2::splat(r * 2.0));
            let resp = ui.interact(jr, egui::Id::new("blender-joy"), Sense::drag());
            v.joy = match (resp.dragged(), resp.interact_pointer_pos()) {
                (true, Some(p)) => ((p - c) / r).clamp(Vec2::splat(-1.0), Vec2::splat(1.0)),
                _ => Vec2::ZERO,
            };
            let knob = c + v.joy * (r * 0.6);
            ui.painter().circle_filled(c, r, Color32::from_white_alpha(26));
            ui.painter().circle_stroke(c, r, Stroke::new(1.5, Color32::from_white_alpha(90)));
            ui.painter().circle_filled(knob, 22.0, Color32::from_white_alpha(if resp.dragged() { 150 } else { 80 }));
            // up / down
            let mut up = 0.0;
            for (i, (icon, dir)) in [("chevron-up", 1.0), ("chevron-down", -1.0)].into_iter().enumerate() {
                let br = Rect::from_center_size(Pos2::new(rect.max.x - 52.0, rect.max.y - 120.0 + i as f32 * 62.0), Vec2::splat(48.0));
                let resp = ui.interact(br, egui::Id::new(("blender-fly", i)), Sense::drag());
                let on = resp.is_pointer_button_down_on();
                ui.painter().circle_filled(br.center(), 24.0, Color32::from_white_alpha(if on { 150 } else { 40 }));
                rustudio_engine::ti::paint(ui.painter(), Rect::from_center_size(br.center(), Vec2::splat(22.0)), icon, Color32::WHITE);
                if on {
                    up += dir;
                }
            }
            v.fly_up = up;
        } else {
            v.joy = Vec2::ZERO;
            v.fly_up = 0.0;
        }

        // top bar over the picture
        let bar = Rect::from_min_size(rect.min, Vec2::new(rect.width(), BAR_H));
        ui.painter().rect_filled(bar, 0.0, Color32::from_black_alpha(150));
        let mut bui = ui.new_child(egui::UiBuilder::new().max_rect(bar.shrink2(Vec2::new(8.0, 6.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
        bui.spacing_mut().item_spacing.x = 6.0;
        if bui.button(RichText::new("Close").strong()).on_hover_text("Close the viewer (Esc)").clicked() {
            *close = true;
        }
        if v.show_shot {
            if bui.button("3D view").on_hover_text("Back to the movable view").clicked() {
                v.show_shot = false;
                v.last_input = Instant::now();
            }
        } else {
            if bui.button("Frame").on_hover_text("Fit the whole scene (double-tap)").clicked() {
                if let Some(sc) = &v.scene {
                    let (c, r) = sc.center_radius();
                    v.cam.frame(c, r);
                }
            }
            let proj = if v.cam.ortho { "Ortho" } else { "Persp" };
            if bui.button(proj).on_hover_text("Perspective or orthographic").clicked() {
                v.cam.ortho = !v.cam.ortho;
            }
            bui.menu_button("Views", |ui| {
                for (name, yaw, pitch) in [
                    ("Front", -std::f32::consts::FRAC_PI_2, 0.0),
                    ("Back", std::f32::consts::FRAC_PI_2, 0.0),
                    ("Right", 0.0, 0.0),
                    ("Left", std::f32::consts::PI, 0.0),
                    ("Top", -std::f32::consts::FRAC_PI_2, 1.5),
                    ("Bottom", -std::f32::consts::FRAC_PI_2, -1.5),
                    ("Perspective", -0.9, 0.42),
                ] {
                    if ui.button(name).clicked() {
                        v.cam.look_from(yaw, pitch);
                        v.last_input = Instant::now();
                        ui.close();
                    }
                }
            });
        }
        if bui.add_enabled(connected, egui::Button::new("Refresh")).on_hover_text("Pull the scene from Blender again").clicked() {
            let _ = blender::request_scene();
        }
        let asked = v.shot_asked.is_some_and(|t| t.elapsed() < Duration::from_secs(60));
        let shot_label = if asked { "Rendering..." } else { "Render shot" };
        if bui
            .add_enabled(connected && !asked, egui::Button::new(shot_label))
            .on_hover_text("Blender's own high quality picture of its view (needs a moment)")
            .clicked()
            && blender::request_shot(1920).is_ok()
        {
            v.shot_asked = Some(Instant::now());
        }
        if !v.show_shot && v.render_ms > 0.0 {
            bui.label(RichText::new(format!("{:.0} ms", v.render_ms)).size(11.0).color(Color32::from_gray(160)));
        }
        if asked {
            ctx.request_repaint_after(Duration::from_millis(300));
        }
        ctx.request_repaint_after(Duration::from_millis(400));
    }
}
