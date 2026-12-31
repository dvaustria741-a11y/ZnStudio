//! Contextual bottom action strip for Clip Editor+ on Mobile.
//!
//! Replaces both the old modal/split "Tools" drawer and the 14 unlabeled footer
//! icons with a single 38px contextual bar (CapCut / Procreate Dreams style):
//! - Zero-jitter custom-painted buttons with smooth hover lift, press tactile
//!   scale, click flash pulse, and an inline fading confirmation badge.
//! - Flat native mobile glass popovers (`glass_surface(252)`) with zero double
//!   nested card backgrounds.
//! - Clear, self-explanatory Motion controls (`Speed ▾`, `Shift Keys ▾`), rich
//!   Camera FX customization, and a proper touch-sized `‹ Back` button.

use super::{
    extras::{CameraKey, ImpactEvent, ImpactStyle, ShakeDecay, ShakeEvent},
    host::BeeAnimatePlugin,
    ops::{self as bee_ops, EasingPreset},
    ui::{self, BeeExtrasAction, CollapseMode, MobileStrip},
};
use crate::{
    android_bridge::{self, HapticKind},
    anim_editor::{constants::TICK_FREQUENCY, history, state::PlayState},
    plugin_host::native::NativeHostCtx,
};
use egui::{
    vec2, Align2, Color32, CornerRadius, FontId, Popup, PopupCloseBehavior, Pos2, Rect, Response,
    RichText, Sense, Stroke, StrokeKind, Ui,
};
use rustudio_engine::{theme, ti};

const BAR_BTN_H: f32 = 28.0;

fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t.clamp(0.0, 1.0)).round() as u8
}

fn blend_color(a: Color32, b: Color32, t: f32) -> Color32 {
    Color32::from_rgba_premultiplied(
        lerp_u8(a.r(), b.r(), t),
        lerp_u8(a.g(), b.g(), t),
        lerp_u8(a.b(), b.b(), t),
        lerp_u8(a.a(), b.a(), t),
    )
}

fn apply_popup_visuals(ui: &mut Ui) {
    let s = ui.style_mut();
    s.spacing.item_spacing = vec2(6.0, 6.0);
    s.spacing.button_padding = vec2(8.0, 4.0);
    s.spacing.interact_size.y = 26.0;
    let v = &mut s.visuals;
    v.extreme_bg_color = crate::mobile_ui::glass_surface(230);
    let w = &mut v.widgets;
    w.inactive.weak_bg_fill = crate::mobile_ui::glass_ink(14);
    w.inactive.bg_fill = crate::mobile_ui::glass_ink(14);
    w.inactive.bg_stroke = Stroke::new(1.0, crate::mobile_ui::glass_ink(20));
    w.hovered.weak_bg_fill = crate::mobile_ui::glass_ink(24);
    w.hovered.bg_fill = crate::mobile_ui::glass_ink(24);
    w.hovered.bg_stroke = Stroke::new(1.0, crate::mobile_ui::glass_ink(40));
    w.active.weak_bg_fill = theme::accent();
    w.active.bg_fill = theme::accent();
    w.active.bg_stroke = Stroke::new(1.0, theme::accent());
    for st in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        st.corner_radius = CornerRadius::same(8);
        st.expansion = 0.0;
    }
}

/// Zero-jitter, custom-painted strip button with smooth hover glow, tactile
/// press inset, and a brief accent click-flash pulse. Allocates a fixed exact
/// rect so hovering or pressing NEVER shifts adjacent buttons by even 0.1px.
fn strip_btn(ui: &mut Ui, label: &str, primary: bool, active: bool, enabled: bool) -> Response {
    let font = FontId::proportional(11.5);
    let galley = ui
        .fonts_mut(|f| f.layout_no_wrap(label.to_owned(), font.clone(), Color32::WHITE));
    let width = (galley.size().x + 20.0).max(34.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(width, BAR_BTN_H), sense);

    let ctx = ui.ctx();
    let now = ctx.input(|i| i.time);
    let pulse_id = resp.id.with("click_pulse");
    if resp.clicked() {
        android_bridge::haptic(HapticKind::Tick);
        ctx.data_mut(|d| d.insert_temp(pulse_id, now));
        ctx.request_repaint();
    }
    let pulse_age = ctx
        .data(|d| d.get_temp::<f64>(pulse_id))
        .map(|t0| (now - t0) as f32)
        .unwrap_or(10.0);
    let pulse = if pulse_age < 0.28 {
        ctx.request_repaint();
        (1.0 - pulse_age / 0.28).powi(2)
    } else {
        0.0
    };

    let hover_t = ctx.animate_bool_with_time(
        resp.id.with("hov"),
        enabled && resp.hovered(),
        0.09,
    );
    let press_t = ctx.animate_bool_with_time(
        resp.id.with("prs"),
        enabled && resp.is_pointer_button_down_on(),
        0.06,
    );

    let accent = theme::accent();
    let (base_fill, hover_fill, base_stroke, text_col) = if !enabled {
        (
            crate::mobile_ui::glass_ink(8),
            crate::mobile_ui::glass_ink(8),
            Color32::TRANSPARENT,
            theme::text_dim().gamma_multiply(0.70),
        )
    } else if primary {
        (
            accent,
            blend_color(accent, Color32::WHITE, 0.14),
            Color32::from_rgba_unmultiplied(255, 255, 255, 42),
            theme::text_on(accent),
        )
    } else if active {
        (
            accent.gamma_multiply(0.24),
            accent.gamma_multiply(0.36),
            accent.gamma_multiply(0.70),
            theme::text(),
        )
    } else {
        (
            crate::mobile_ui::glass_ink(22),
            crate::mobile_ui::glass_ink(38),
            crate::mobile_ui::glass_ink(32),
            theme::text(),
        )
    };

    let mut fill = blend_color(base_fill, hover_fill, hover_t);
    if press_t > 0.01 {
        fill = blend_color(fill, Color32::from_black_alpha(90), press_t * 0.25);
    }
    if pulse > 0.01 {
        fill = blend_color(fill, accent, pulse * if primary { 0.35 } else { 0.55 });
    }

    let stroke_col = if !enabled {
        Color32::TRANSPARENT
    } else if pulse > 0.01 {
        blend_color(base_stroke, Color32::WHITE, pulse * 0.65)
    } else {
        blend_color(base_stroke, crate::mobile_ui::glass_ink(54), hover_t * 0.7)
    };

    let paint_rect = rect.shrink(press_t * 0.9);
    let p = ui.painter();
    p.rect_filled(paint_rect, CornerRadius::same(8), fill);
    if stroke_col != Color32::TRANSPARENT {
        p.rect_stroke(
            paint_rect,
            CornerRadius::same(8),
            Stroke::new(1.0, stroke_col),
            StrokeKind::Inside,
        );
    }
    p.text(
        paint_rect.center(),
        Align2::CENTER_CENTER,
        label,
        font,
        text_col,
    );
    resp
}

/// Touch-sized `‹ Back` pill with a crisp Tabler vector chevron-left icon.
fn strip_back_btn(ui: &mut Ui) -> Response {
    let font = FontId::proportional(11.5);
    let (rect, resp) = ui.allocate_exact_size(vec2(64.0, BAR_BTN_H), Sense::click());
    let ctx = ui.ctx();
    let hover_t = ctx.animate_bool_with_time(resp.id.with("hov"), resp.hovered(), 0.09);
    let press_t = ctx.animate_bool_with_time(
        resp.id.with("prs"),
        resp.is_pointer_button_down_on(),
        0.06,
    );
    if resp.clicked() {
        android_bridge::haptic(HapticKind::Tick);
    }
    let fill = blend_color(
        crate::mobile_ui::glass_ink(28),
        crate::mobile_ui::glass_ink(44),
        hover_t,
    );
    let stroke = blend_color(
        crate::mobile_ui::glass_ink(42),
        crate::mobile_ui::glass_ink(74),
        hover_t,
    );
    let pr = rect.shrink(press_t * 0.9);
    let p = ui.painter();
    p.rect_filled(pr, CornerRadius::same(8), fill);
    p.rect_stroke(pr, CornerRadius::same(8), Stroke::new(1.0, stroke), StrokeKind::Inside);
    let ico_r = Rect::from_center_size(Pos2::new(pr.left() + 13.0, pr.center().y), vec2(13.0, 13.0));
    ti::paint(p, ico_r, "chevron-left", theme::text());
    p.text(
        Pos2::new(pr.left() + 23.0, pr.center().y),
        Align2::LEFT_CENTER,
        "Back",
        font,
        theme::text(),
    );
    resp
}

fn strip_sep(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(6.0, BAR_BTN_H), Sense::hover());
    ui.painter().line_segment(
        [
            Pos2::new(r.center().x, r.top() + 6.0),
            Pos2::new(r.center().x, r.bottom() - 6.0),
        ],
        Stroke::new(1.0, crate::mobile_ui::glass_ink(26)),
    );
}

fn mobile_popup_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(crate::mobile_ui::glass_surface(252))
        .stroke(Stroke::new(1.0, crate::mobile_ui::glass_ink(34)))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin::same(11))
}

fn anchored_popup(anchor: &Response, width: f32, body: impl FnOnce(&mut Ui)) {
    Popup::menu(anchor)
        .frame(mobile_popup_frame())
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            apply_popup_visuals(ui);
            ui.set_min_width(width);
            ui.set_max_width(width.max(330.0));
            body(ui);
        });
}

impl BeeAnimatePlugin {
    pub(crate) fn tools_open(&self) -> bool {
        self.extras.mobile_strip != MobileStrip::Root
            || self.extras.inspector_open
            || (self.inner.state.animation_data.is_some()
                && (self.extras.show_bodymap_window || self.extras.show_precision_dial))
    }

    pub(crate) fn back_from_tools(&mut self) {
        if self.extras.show_bodymap_window {
            self.extras.show_bodymap_window = false;
        } else if self.extras.show_precision_dial {
            self.extras.show_precision_dial = false;
        } else if self.extras.mobile_strip != MobileStrip::Root {
            self.extras.mobile_strip = MobileStrip::Root;
        } else {
            self.extras.inspector_open = false;
        }
    }

    fn set_feedback(&mut self, ctx: &egui::Context, msg: impl Into<String>) {
        let now = ctx.input(|i| i.time);
        self.extras.mobile_feedback = Some((msg.into(), now));
        ctx.request_repaint();
    }

    /// Renders the 38px contextual bottom action strip inside the Clip Editor+
    /// drawer on mobile. Horizontally scrollable so it fits narrow Split View
    /// cards and wide Bottom Sheets identically with zero layout jump.
    pub(super) fn mobile_action_bar(
        &mut self,
        ui: &mut Ui,
        ctx: &mut NativeHostCtx<'_>,
        act: &mut BeeExtrasAction,
    ) {
        let bar_rect = ui.max_rect();
        ui.painter().hline(
            bar_rect.x_range(),
            bar_rect.top(),
            Stroke::new(1.0, crate::mobile_ui::glass_ink(22)),
        );
        ui.painter().rect_filled(
            Rect::from_min_max(Pos2::new(bar_rect.left(), bar_rect.top() + 1.0), bar_rect.max),
            CornerRadius {
                nw: 0,
                ne: 0,
                sw: 8,
                se: 8,
            },
            Color32::from_black_alpha(38),
        );

        ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
        egui::ScrollArea::horizontal()
            .id_salt(("bee_mobile_action_bar", self.extras.mobile_strip as u8))
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.add_space(4.0);
                    match self.extras.mobile_strip {
                        MobileStrip::Root => self.strip_root(ui, ctx, act),
                        MobileStrip::Camera => self.strip_camera(ui, ctx, act),
                        MobileStrip::Pose => self.strip_pose(ui, act),
                        MobileStrip::Motion => self.strip_motion(ui, act),
                        MobileStrip::Rig => self.strip_rig(ui, ctx, act),
                    }
                    // Smooth fading inline confirmation pill after any action
                    if let Some((msg, t0)) = self.extras.mobile_feedback.clone() {
                        let age = (ui.ctx().input(|i| i.time) - t0) as f32;
                        if age < 1.8 {
                            ui.ctx().request_repaint();
                            let alpha = if age > 1.3 {
                                ((1.8 - age) / 0.5).clamp(0.0, 1.0)
                            } else {
                                1.0
                            };
                            ui.add_space(6.0);
                            let accent = theme::accent();
                            let fg = theme::text().gamma_multiply(alpha);
                            let bg = accent.gamma_multiply(0.22 * alpha);
                            let br = accent.gamma_multiply(0.55 * alpha);
                            egui::Frame::new()
                                .fill(bg)
                                .stroke(Stroke::new(1.0, br))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(egui::Margin::symmetric(8, 3))
                                .show(ui, |ui| {
                                    ui.label(RichText::new(msg).size(11.0).strong().color(fg));
                                });
                        } else {
                            self.extras.mobile_feedback = None;
                        }
                    }
                    ui.add_space(4.0);
                });
            });
    }

    fn strip_root(
        &mut self,
        ui: &mut Ui,
        ctx: &mut NativeHostCtx<'_>,
        act: &mut BeeExtrasAction,
    ) {
        let has_clip = self.inner.state.animation_data.is_some();
        let has_rig = self.inner.state.rig_cache.root_ref.is_some();

        let scene_lbl = if self.project.overview { "Clip" } else { "Scene" };
        if strip_btn(ui, scene_lbl, false, self.project.overview, true).clicked() {
            self.project.overview = !self.project.overview;
            self.project.playing = false;
            self.inner.state.playback.set_play_state(PlayState::Pause);
        }

        let proj_btn = strip_btn(ui, "Project ▾", false, false, true);
        let mut import_cmd: Option<crate::anim_editor::ui_menus::MenuCommand> = None;
        Popup::menu(&proj_btn)
            .frame(mobile_popup_frame())
            .show(|ui| {
                apply_popup_visuals(ui);
                ui.set_min_width(195.0);
                ui.add_enabled_ui(has_rig, |ui| {
                    ui.menu_button("Import animation", |ui| {
                        use crate::anim_editor::ui_menus::MenuCommand;
                        if ui.button("From FBX Animation…").clicked() {
                            import_cmd = Some(MenuCommand::ImportFbx);
                            ui.close();
                        }
                        if ui.button("From File (.rbxm/.rbxmx)…").clicked() {
                            import_cmd = Some(MenuCommand::ImportRbxm);
                            ui.close();
                        }
                        if ui.button("From Roblox…").clicked() {
                            import_cmd = Some(MenuCommand::ImportFromRoblox);
                            ui.close();
                        }
                    });
                });
                ui.separator();
                if ui.button("Open project…").clicked() {
                    Self::dialog(ctx, false);
                    ui.close();
                }
                if ui.button("Save project…").clicked() {
                    Self::dialog(ctx, true);
                    ui.close();
                }
                if ui
                    .add_enabled(has_clip, egui::Button::new("Open event script"))
                    .clicked()
                {
                    act.open_module = true;
                    ui.close();
                }
                if ui.button("Export scene…").clicked() {
                    ctx.requests.push(
                        crate::plugin_host::native::NativePluginRequest::OpenFileDialog {
                            tag: super::project::EXPORT.into(),
                            title: "Export Clip Editor+ scene data".into(),
                            default_name: Some("Scene.luau".into()),
                            filters: vec![("Luau module".into(), vec!["luau".into()])],
                            save: true,
                        },
                    );
                    ui.close();
                }
                #[cfg(not(target_arch = "wasm32"))]
                self.recovery.menu(ui, &mut self.project.confirm_load);
            });
        if let Some(cmd) = import_cmd {
            self.project.overview = false;
            self.project.playing = false;
            self.inner.state.playback.set_play_state(PlayState::Pause);
            self.inner.handle_menu_cmd(cmd, ctx);
            act.needs_rig_step = true;
        }

        strip_sep(ui);

        if strip_btn(ui, "Pose", false, false, has_clip).clicked() {
            self.extras.mobile_strip = MobileStrip::Pose;
        }
        let cam_active = !self.extras.camera_fx.keys.is_empty()
            || !self.extras.camera_fx.shakes.is_empty()
            || !self.extras.camera_fx.impacts.is_empty();
        if strip_btn(ui, "Camera", false, cam_active, true).clicked() {
            self.extras.mobile_strip = MobileStrip::Camera;
        }
        let motion_active = self.extras.onion_skin.enabled || self.extras.motion_paths.enabled;
        if strip_btn(ui, "Motion", false, motion_active, has_clip).clicked() {
            self.extras.mobile_strip = MobileStrip::Motion;
        }
        if strip_btn(ui, "Rig", false, false, true).clicked() {
            self.extras.mobile_strip = MobileStrip::Rig;
        }

        strip_sep(ui);

        if ui::ace_icon_btn(
            ui,
            "arrow-back-up",
            false,
            self.inner.state.history.can_undo(),
            BAR_BTN_H,
            "Undo",
        )
        .clicked()
            && history::undo(&mut self.inner.state)
        {
            act.needs_rig_step = true;
            self.set_feedback(ui.ctx(), "Undid edit");
        }
        if ui::ace_icon_btn(
            ui,
            "arrow-forward-up",
            false,
            self.inner.state.history.can_redo(),
            BAR_BTN_H,
            "Redo",
        )
        .clicked()
            && history::redo(&mut self.inner.state)
        {
            act.needs_rig_step = true;
            self.set_feedback(ui.ctx(), "Redid edit");
        }

        let ease_lbl = format!("{} ▾", self.extras.last_easing.short());
        let ease_btn = strip_btn(ui, &ease_lbl, false, false, has_clip);
        let mut ease_applied: Option<&'static str> = None;
        Popup::menu(&ease_btn)
            .frame(mobile_popup_frame())
            .show(|ui| {
                apply_popup_visuals(ui);
                ui.set_min_width(155.0);
                for &preset in EasingPreset::ALL {
                    if ui
                        .selectable_label(self.extras.last_easing == preset, preset.label())
                        .clicked()
                    {
                        self.extras.last_easing = preset;
                        if bee_ops::apply_easing_preset(&mut self.inner.state, preset) > 0 {
                            act.needs_rig_step = true;
                            ease_applied = Some(preset.short());
                        }
                        ui.close();
                    }
                }
            });
        if let Some(name) = ease_applied {
            self.set_feedback(ui.ctx(), format!("Easing: {name}"));
        }

        if has_clip
            && ui::ace_icon_btn(
                ui,
                "layout-bottombar-collapse",
                false,
                true,
                BAR_BTN_H,
                "Collapse to Mini-Bar",
            )
            .clicked()
        {
            self.extras.collapse_mode = CollapseMode::MiniBar;
        }
    }

    fn strip_camera(
        &mut self,
        ui: &mut Ui,
        ctx: &mut NativeHostCtx<'_>,
        act: &mut BeeExtrasAction,
    ) {
        let t = self.inner.state.playback.playhead;
        let fps = self.inner.state.frame_rate.max(1);
        let cur_frame = ((t as f64) * (fps as f64) / (TICK_FREQUENCY as f64)).round() as i32;
        let on_key = self.extras.camera_fx.keys.contains_key(&t);
        let prev_key = self.extras.camera_fx.keys.range(..t).next_back().map(|(&k, _)| k);
        let next_key = self.extras.camera_fx.keys.range((t + 1)..).next().map(|(&k, _)| k);

        if strip_back_btn(ui).clicked() {
            self.extras.mobile_strip = MobileStrip::Root;
            return;
        }

        let key_lbl = if on_key {
            format!("Update f{cur_frame}")
        } else {
            format!("+ Key f{cur_frame}")
        };
        if strip_btn(ui, &key_lbl, true, false, true).clicked() {
            self.extras.camera_fx.enabled = true;
            self.extras
                .camera_fx
                .insert_key(t, CameraKey::capture(ctx.cam));
            act.needs_rig_step = true;
            self.set_feedback(
                ui.ctx(),
                if on_key {
                    format!("✔ Updated cam f{cur_frame}")
                } else {
                    format!("✔ Keyed cam f{cur_frame}")
                },
            );
        }

        if strip_btn(ui, "‹ Key", false, false, prev_key.is_some()).clicked() {
            if let Some(pk) = prev_key {
                self.inner.state.playback.set_play_state(PlayState::Pause);
                self.inner.state.playback.playhead = pk;
                self.project.clock = pk as f64;
                act.needs_rig_step = true;
            }
        }
        if strip_btn(ui, "Key ›", false, false, next_key.is_some()).clicked() {
            if let Some(nk) = next_key {
                self.inner.state.playback.set_play_state(PlayState::Pause);
                self.inner.state.playback.playhead = nk;
                self.project.clock = nk as f64;
                act.needs_rig_step = true;
            }
        }
        if on_key && strip_btn(ui, "Delete", false, false, true).clicked() {
            self.extras.camera_fx.remove_key(t);
            act.needs_rig_step = true;
            self.set_feedback(ui.ctx(), format!("Removed cam f{cur_frame}"));
        }

        strip_sep(ui);

        if strip_btn(ui, "PiP", false, self.extras.camera_fx.pip_preview, true).clicked() {
            self.extras.camera_fx.pip_preview = !self.extras.camera_fx.pip_preview;
            if self.extras.camera_fx.pip_preview {
                self.extras.camera_fx.enabled = true;
            }
            self.set_feedback(
                ui.ctx(),
                if self.extras.camera_fx.pip_preview {
                    "Preview PiP On"
                } else {
                    "Preview PiP Off"
                },
            );
        }
        if strip_btn(ui, "Follow", false, self.extras.camera_fx.lock_viewport, true).clicked() {
            self.extras.camera_fx.lock_viewport = !self.extras.camera_fx.lock_viewport;
            if self.extras.camera_fx.lock_viewport {
                self.extras.camera_fx.enabled = true;
            }
            act.needs_rig_step = true;
            self.set_feedback(
                ui.ctx(),
                if self.extras.camera_fx.lock_viewport {
                    "Following Camera"
                } else {
                    "Free Viewport"
                },
            );
        }

        strip_sep(ui);

        if strip_btn(ui, "+ Shake", false, false, true).clicked() {
            self.extras.camera_fx.enabled = true;
            let seed = (self.extras.camera_fx.shakes.len() as u32) + 1;
            self.extras.camera_fx.shakes.push(ShakeEvent {
                tick: t,
                duration_frames: 10,
                intensity: 1.4,
                frequency: 24.0,
                seed,
                decay: ShakeDecay::FadeOut,
                roll: 0.35,
            });
            act.needs_rig_step = true;
            self.set_feedback(ui.ctx(), format!("✔ Shake added at f{cur_frame}"));
        }
        if strip_btn(ui, "+ Impact", false, false, true).clicked() {
            self.extras.camera_fx.enabled = true;
            self.extras.camera_fx.impacts.push(ImpactEvent {
                tick: t,
                duration_frames: 2,
                style: ImpactStyle::WhiteFlash,
                intensity: 0.85,
                fade_out: true,
                tint: [255, 214, 92],
            });
            act.needs_rig_step = true;
            self.set_feedback(ui.ctx(), format!("✔ Impact added at f{cur_frame}"));
        }

        let fx_count = self.extras.camera_fx.shakes.len() + self.extras.camera_fx.impacts.len();
        let fx_lbl = if fx_count > 0 {
            format!("FX ({fx_count}) ▾")
        } else {
            "FX ▾".to_string()
        };
        let fx_btn = strip_btn(ui, &fx_lbl, false, fx_count > 0, true);
        anchored_popup(&fx_btn, 305.0, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Camera effects").size(12.5).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.weak("Tap f# to jump");
                });
            });
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .max_height(280.0)
                .show(ui, |ui| {
                    ui::show_camera_effects_contents(ui, &mut self.inner.state, &mut self.extras, act);
                });
        });

        let keys_n = self.extras.camera_fx.keys.len();
        let path_lbl = if keys_n > 0 {
            format!("Path ({keys_n}) ▾")
        } else {
            "Path ▾".to_string()
        };
        let path_btn = strip_btn(ui, &path_lbl, false, false, keys_n > 0);
        let mut jump_or_play: Option<(i32, bool)> = None;
        anchored_popup(&path_btn, 295.0, |ui| {
            jump_or_play = super::timeline::camera_editor(
                ui,
                &mut self.extras.camera_fx,
                &mut self.project.path_editor,
                t,
                fps,
                ctx.cam,
                act,
            );
        });
        if let Some((target_tick, play)) = jump_or_play {
            self.inner.state.playback.set_play_state(PlayState::Pause);
            self.inner.state.playback.playhead = target_tick;
            self.project.clock = target_tick as f64;
            self.project.playing = play;
            act.needs_rig_step = true;
            ui.ctx().request_repaint();
        }
    }

    fn strip_pose(&mut self, ui: &mut Ui, act: &mut BeeExtrasAction) {
        let has_clip = self.inner.state.animation_data.is_some();

        if strip_back_btn(ui).clicked() {
            self.extras.mobile_strip = MobileStrip::Root;
            return;
        }

        if strip_btn(ui, "Reset", false, false, has_clip).clicked()
            && bee_ops::reset_pose_at_playhead(&mut self.inner.state, self.extras.pose_selected_only)
                > 0
        {
            act.needs_rig_step = true;
            self.set_feedback(ui.ctx(), "✔ Reset pose");
        }
        if strip_btn(ui, "Mirror", false, false, has_clip).clicked()
            && bee_ops::mirror_pose_lr(&mut self.inner.state) > 0
        {
            act.needs_rig_step = true;
            self.set_feedback(ui.ctx(), "✔ Mirrored L↔R");
        }
        if strip_btn(ui, "Copy", false, false, has_clip).clicked() {
            let snap = bee_ops::capture_pose_snapshot(
                &self.inner.state,
                "Clipboard".to_string(),
                self.extras.pose_selected_only,
            );
            if !snap.joints.is_empty() {
                let n = snap.joints.len();
                self.extras.pose_clipboard = Some(snap);
                self.set_feedback(ui.ctx(), format!("✔ Copied {n} joints"));
            }
        }
        let can_paste = has_clip && self.extras.pose_clipboard.is_some();
        if strip_btn(ui, "Paste", false, false, can_paste).clicked() {
            if let Some(clip_pose) = self.extras.pose_clipboard.clone() {
                if bee_ops::apply_pose_blended_scoped(
                    &mut self.inner.state,
                    &clip_pose,
                    1.0,
                    self.extras.pose_selected_only,
                ) > 0
                {
                    act.needs_rig_step = true;
                    self.set_feedback(ui.ctx(), "✔ Pasted pose");
                }
            }
        }

        strip_sep(ui);

        if strip_btn(ui, "Selected only", false, self.extras.pose_selected_only, has_clip).clicked()
        {
            self.extras.pose_selected_only = !self.extras.pose_selected_only;
        }

        let bd_lbl = format!("Breakdown {:.0}% ▾", self.extras.breakdown_bias * 100.0);
        let bd_btn = strip_btn(ui, &bd_lbl, false, false, has_clip);
        let mut bd_feedback: Option<f32> = None;
        anchored_popup(&bd_btn, 265.0, |ui| {
            let accent = theme::accent();
            ui.horizontal(|ui| {
                ui.label(RichText::new("Breakdown (Prev ↔ Next)").size(12.0).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{:.0}%", self.extras.breakdown_bias * 100.0))
                            .monospace()
                            .strong()
                            .color(accent),
                    );
                });
            });
            let prev = self.extras.breakdown_bias;
            let s = ui.add(
                egui::Slider::new(&mut self.extras.breakdown_bias, -0.20..=1.20)
                    .show_value(false)
                    .trailing_fill(true),
            );
            if (s.dragged() || s.changed())
                && (self.extras.breakdown_bias - prev).abs() > 1e-3
                && bee_ops::apply_breakdown(&mut self.inner.state, self.extras.breakdown_bias) > 0
            {
                act.needs_rig_step = true;
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for (lbl, b) in [
                    ("-15%", -0.15_f32),
                    ("25%", 0.25),
                    ("50%", 0.50),
                    ("75%", 0.75),
                    ("115%", 1.15),
                ] {
                    let active = (self.extras.breakdown_bias - b).abs() < 0.015;
                    if strip_btn(ui, lbl, active, false, true).clicked() {
                        self.extras.breakdown_bias = b;
                        if bee_ops::apply_breakdown(&mut self.inner.state, b) > 0 {
                            act.needs_rig_step = true;
                            bd_feedback = Some(b);
                        }
                    }
                }
            });
        });
        if let Some(b) = bd_feedback {
            self.set_feedback(ui.ctx(), format!("✔ Breakdown {:.0}%", b * 100.0));
        }

        let saved_n = self.extras.pose_library.poses.len();
        let sp_lbl = if saved_n > 0 {
            format!("Saved ({saved_n}) ▾")
        } else {
            "Saved Poses ▾".to_string()
        };
        let sp_btn = strip_btn(ui, &sp_lbl, true, false, has_clip);
        anchored_popup(&sp_btn, 285.0, |ui| {
            ui.label(RichText::new("Saved poses").size(12.5).strong());
            ui.add_space(4.0);
            ui::show_saved_poses_contents(ui, &mut self.inner.state, &mut self.extras, act);
        });
    }

    fn strip_motion(&mut self, ui: &mut Ui, act: &mut BeeExtrasAction) {
        let has_clip = self.inner.state.animation_data.is_some();

        if strip_back_btn(ui).clicked() {
            self.extras.mobile_strip = MobileStrip::Root;
            return;
        }

        if strip_btn(
            ui,
            "Onion Skin",
            false,
            self.extras.onion_skin.enabled,
            has_clip,
        )
        .clicked()
        {
            self.extras.onion_skin.enabled = !self.extras.onion_skin.enabled;
            self.set_feedback(
                ui.ctx(),
                if self.extras.onion_skin.enabled {
                    "Onion Skin On"
                } else {
                    "Onion Skin Off"
                },
            );
        }

        let onion_cfg = strip_btn(ui, "⚙", false, false, has_clip);
        anchored_popup(&onion_cfg, 255.0, |ui| {
            let skin = &mut self.extras.onion_skin;
            ui.label(RichText::new("Onion skin settings").size(12.5).strong());
            ui.add_space(2.0);
            crate::anim_editor::surfaces::toggle(ui, &mut skin.solid, "Solid silhouettes");
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::DragValue::new(&mut skin.before_count)
                        .prefix("Before ")
                        .range(0..=5),
                );
                ui.add(
                    egui::DragValue::new(&mut skin.after_count)
                        .prefix("After ")
                        .range(0..=5),
                );
                ui.add(
                    egui::DragValue::new(&mut skin.frame_step)
                        .prefix("Step ")
                        .range(1..=8),
                );
            });
            ui.horizontal(|ui| {
                ui.color_edit_button_srgb(&mut skin.past);
                ui.label("Past");
                ui.add_space(8.0);
                ui.color_edit_button_srgb(&mut skin.future);
                ui.label("Future");
            });
            ui.add(
                egui::Slider::new(&mut skin.opacity, 0.05..=0.9)
                    .text("Opacity")
                    .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
            );
        });

        if strip_btn(
            ui,
            "Trails",
            false,
            self.extras.motion_paths.enabled,
            has_clip,
        )
        .clicked()
        {
            self.extras.motion_paths.enabled = !self.extras.motion_paths.enabled;
            self.set_feedback(
                ui.ctx(),
                if self.extras.motion_paths.enabled {
                    "Motion Trails On"
                } else {
                    "Motion Trails Off"
                },
            );
        }

        strip_sep(ui);

        // Clear, self-explanatory Speed / Duration menu (replaces cryptic 0.5x/0.75x/1.5x/2x)
        let speed_btn = strip_btn(ui, "Clip Speed ▾", false, false, has_clip);
        let mut speed_msg: Option<&'static str> = None;
        anchored_popup(&speed_btn, 235.0, |ui| {
            ui.label(RichText::new("Scale clip speed & length").size(12.0).strong());
            ui.weak("Stretches or compresses all keyframes");
            ui.add_space(3.0);
            for (label, factor, toast) in [
                ("2× Faster  (half length)", 0.5_f32, "✔ 2× Faster"),
                ("1.3× Faster  (0.75× length)", 0.75, "✔ 1.3× Faster"),
                ("0.75× Slower  (1.5× length)", 1.5, "✔ 0.75× Slower"),
                ("2× Slower  (double length)", 2.0, "✔ 2× Slower"),
            ] {
                if ui
                    .add_sized([ui.available_width(), 26.0], egui::Button::new(label))
                    .clicked()
                    && bee_ops::retime_scale(&mut self.inner.state, factor) > 0
                {
                    act.needs_rig_step = true;
                    speed_msg = Some(toast);
                }
            }
            ui.separator();
            if ui
                .add_sized(
                    [ui.available_width(), 26.0],
                    egui::Button::new("Reverse entire clip"),
                )
                .clicked()
                && bee_ops::retime_reverse(&mut self.inner.state) > 0
            {
                act.needs_rig_step = true;
                speed_msg = Some("✔ Reversed clip");
            }
        });
        if let Some(m) = speed_msg {
            self.set_feedback(ui.ctx(), m);
        }

        // Clear, self-explanatory Shift Keyframes menu (replaces cryptic -1f / +1f)
        let shift_btn = strip_btn(ui, "Shift Keys ▾", false, false, has_clip);
        let mut shift_msg: Option<&'static str> = None;
        anchored_popup(&shift_btn, 215.0, |ui| {
            ui.label(RichText::new("Nudge all keyframes").size(12.0).strong());
            ui.weak("Moves keyframes earlier or later");
            ui.add_space(3.0);
            for (label, delta, toast) in [
                ("← Earlier 5 frames", -5, "✔ Shifted −5f"),
                ("← Earlier 1 frame", -1, "✔ Shifted −1f"),
                ("→ Later 1 frame", 1, "✔ Shifted +1f"),
                ("→ Later 5 frames", 5, "✔ Shifted +5f"),
            ] {
                if ui
                    .add_sized([ui.available_width(), 26.0], egui::Button::new(label))
                    .clicked()
                    && bee_ops::retime_shift(&mut self.inner.state, delta) > 0
                {
                    act.needs_rig_step = true;
                    shift_msg = Some(toast);
                }
            }
        });
        if let Some(m) = shift_msg {
            self.set_feedback(ui.ctx(), m);
        }

        strip_sep(ui);

        let phys_btn = strip_btn(ui, "Physics Bake ▾", false, false, has_clip);
        let mut baked = false;
        anchored_popup(&phys_btn, 265.0, |ui| {
            ui.label(RichText::new("Spring physics bake").size(12.5).strong());
            ui.weak("Simulates secondary overlap on selected tracks");
            ui.add_space(3.0);
            let cfg = &mut self.extras.physics_cfg;
            egui::Grid::new("bee_mobile_phys_grid")
                .num_columns(2)
                .spacing([10.0, 5.0])
                .show(ui, |ui| {
                    for (name, v, range) in [
                        ("Gravity", &mut cfg.gravity, 0.0..=100.0),
                        ("Stiffness", &mut cfg.stiffness, 2.0..=60.0),
                        ("Damping", &mut cfg.damping, 0.2..=15.0),
                        ("Impulse Y", &mut cfg.impulse_y, -10.0..=10.0),
                    ] {
                        ui.label(name);
                        ui.add(egui::Slider::new(v, range));
                        ui.end_row();
                    }
                });
            ui.add_space(4.0);
            if strip_btn(ui, "Bake to selected tracks", true, false, has_clip).clicked()
                && bee_ops::bake_physics_to_keyframes(&mut self.inner.state, cfg) > 0
            {
                act.needs_rig_step = true;
                baked = true;
            }
        });
        if baked {
            self.set_feedback(ui.ctx(), "✔ Baked physics");
        }
    }

    fn strip_rig(&mut self, ui: &mut Ui, ctx: &mut NativeHostCtx<'_>, act: &mut BeeExtrasAction) {
        let has_clip = self.inner.state.animation_data.is_some();

        if strip_back_btn(ui).clicked() {
            self.extras.mobile_strip = MobileStrip::Root;
            return;
        }

        let bm_btn = strip_btn(ui, "Body Map ▾", false, false, has_clip);
        anchored_popup(&bm_btn, 255.0, |ui| {
            ui.label(RichText::new("Body map").size(12.5).strong());
            ui.add_space(3.0);
            if ui::show_bodymap_contents(ui, &mut self.inner.state, &mut self.extras) {
                act.needs_rig_step = true;
            }
        });

        let dial_btn = strip_btn(ui, "Precision Dial ▾", false, false, has_clip);
        anchored_popup(&dial_btn, 275.0, |ui| {
            ui.label(RichText::new("Precision dial").size(12.5).strong());
            ui.add_space(3.0);
            if ui::show_precision_dial_contents(ui, &mut self.inner.state, &mut self.extras) {
                act.needs_rig_step = true;
            }
        });

        strip_sep(ui);

        if strip_btn(ui, "+ Attach Prop", true, false, true).clicked() {
            act.add_selected_prop = true;
            self.set_feedback(ui.ctx(), "Checked Explorer selection");
        }

        let props_n = self.extras.props.len();
        if props_n > 0 {
            let p_btn = strip_btn(ui, &format!("Props ({props_n}) ▾"), false, true, true);
            anchored_popup(&p_btn, 265.0, |ui| {
                ui.label(RichText::new("Prop attachments").size(12.5).strong());
                ui.add_space(3.0);
                ui::show_prop_attachments_contents(
                    ui,
                    &mut self.inner.state,
                    &mut self.extras,
                    ctx.doc,
                    act,
                );
            });
        }

        let joints_n = self
            .inner
            .state
            .rig_cache
            .root_ref
            .map(|r| super::rig_setup::list_rig_motors(ctx.doc, r).len())
            .unwrap_or(0);
        let j_lbl = if joints_n > 0 {
            format!("Rig & Joints ({joints_n}) ▾")
        } else {
            "Rig Setup ▾".to_string()
        };
        let j_btn = strip_btn(ui, &j_lbl, false, false, true);
        anchored_popup(&j_btn, 305.0, |ui| {
            egui::ScrollArea::vertical()
                .max_height(300.0)
                .show(ui, |ui| {
                    self.rig_tools_ui(ui, ctx, act);
                });
        });
    }
}

#[test]
fn mobile_strip_navigation_and_back_unwind() {
    let mut bee = BeeAnimatePlugin::default();
    assert!(!bee.tools_open());
    assert_eq!(bee.extras.mobile_strip, MobileStrip::Root);

    bee.extras.mobile_strip = MobileStrip::Camera;
    assert!(bee.tools_open());
    bee.back_from_tools();
    assert_eq!(bee.extras.mobile_strip, MobileStrip::Root);
    assert!(!bee.tools_open());
}
