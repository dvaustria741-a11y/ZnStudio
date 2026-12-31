//! Optional motion, camera, scene and pose controls alongside the clip tools.

use egui::{
    Align2, Color32, CornerRadius, FontId, Order, Pos2, Rect, Response, RichText, Sense, Stroke,
    Ui, Vec2,
};
use glam::{EulerRot, Mat3, Quat};
use rustudio_core::doc::Document;
use rustudio_core::math::Xform;
use rustudio_engine::{theme as st, ti};
use rustudio_render::camera::Camera;

use super::timeline::group;
use crate::anim_editor::constants::{
    SCROLL_BAR_SIZE, TICK_FREQUENCY, TIMELINE_MIN_WIDTH, TRACK_LIST_MIN_WIDTH,
};
use crate::anim_editor::ops as ace_ops;
use crate::anim_editor::playback;
use crate::anim_editor::state::{is_selection_empty, EditorState, PlayState, RigTypeKind};
use crate::anim_editor::theme::AceTheme;
use crate::anim_editor::{history, surfaces as form};
use crate::bee_animate::extras::{
    sample_rig_world_at, AnimatedProp, CameraFxState, ImpactEvent, ImpactStyle, MotionPathConfig,
    OnionSkinConfig, ShakeEvent,
};
use crate::bee_animate::ops::{self as bee_ops, EasingPreset, PhysicsBakeConfig, PoseLibrary};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CollapseMode {
    #[default]
    Standard,
    MiniBar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProToolTab {
    #[default]
    RetimePhysics,
    PropsCamera,
    PosesExport,
    Track,
    Rig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MobileStrip {
    #[default]
    Root,
    Pose,
    Camera,
    Motion,
    Rig,
}

/// Extension UI state owned by `BeeAnimatePlugin` alongside its embedded `AnimationEditorPlugin`.
pub struct BeeExtrasState {
    pub collapse_mode: CollapseMode,
    pub show_precision_dial: bool,
    pub show_bodymap_window: bool,
    pub inspector_open: bool,
    pub pro_tab: ProToolTab,
    pub mobile_strip: MobileStrip,
    pub mobile_feedback: Option<(String, f64)>,
    pub last_easing: EasingPreset,
    pub breakdown_bias: f32,
    pub precision_snap_deg: f32,
    pub multi_select_bodymap: bool,
    pub onion_skin: OnionSkinConfig,
    pub motion_paths: MotionPathConfig,
    pub props: Vec<AnimatedProp>,
    pub camera_fx: CameraFxState,
    pub physics_cfg: PhysicsBakeConfig,
    pub pose_library: PoseLibrary,
    pub pose_blend: f32,
    pub pose_selected_only: bool,
    pub pose_clipboard: Option<bee_ops::SavedPose>,
    pub new_pose_name: String,
    pub export_status: Option<String>,
    pub rig_ui: super::rig_ui::RigSetupUiState,
}

impl Default for BeeExtrasState {
    fn default() -> Self {
        Self {
            collapse_mode: CollapseMode::Standard,
            show_precision_dial: false,
            show_bodymap_window: false,
            inspector_open: false,
            pro_tab: ProToolTab::RetimePhysics,
            mobile_strip: MobileStrip::Root,
            mobile_feedback: None,
            last_easing: EasingPreset::Smooth,
            breakdown_bias: 0.5,
            precision_snap_deg: 5.0,
            multi_select_bodymap: false,
            onion_skin: OnionSkinConfig::default(),
            motion_paths: MotionPathConfig::default(),
            props: Vec::new(),
            camera_fx: CameraFxState::default(),
            physics_cfg: PhysicsBakeConfig::default(),
            pose_library: PoseLibrary::load_with_builtins(),
            pose_blend: 1.0,
            pose_selected_only: false,
            pose_clipboard: None,
            new_pose_name: String::new(),
            export_status: None,
            rig_ui: super::rig_ui::RigSetupUiState::default(),
        }
    }
}

#[derive(Default)]
pub struct BeeExtrasAction {
    pub framed_path: bool,
    pub pause_path: bool,
    pub needs_rig_step: bool,
    pub open_module: bool,
    pub add_selected_prop: bool,
}

/// Flat native Studio vector icon button matching `AceTheme` (zero pills, zero text icons).
pub(super) fn ace_icon_btn(
    ui: &mut Ui,
    icon: &str,
    active: bool,
    enabled: bool,
    size: f32,
    tooltip: &str,
) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), sense);
    let bg = if !enabled {
        Color32::TRANSPARENT
    } else if active {
        st::select_bg()
    } else if resp.hovered() {
        st::hover_bg()
    } else {
        Color32::TRANSPARENT
    };
    let fg = if !enabled {
        st::text_dim().gamma_multiply(0.45)
    } else if active {
        st::selection_text()
    } else {
        st::text()
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(2), bg);
    }
    let ir = Rect::from_center_size(rect.center(), Vec2::splat((size - 8.0).clamp(12.0, 16.0)));
    ti::paint(ui.painter(), ir, icon, fg);
    if tooltip.is_empty() {
        resp
    } else {
        resp.on_hover_text_at_pointer(tooltip)
    }
}

fn ace_vsep_w(ui: &mut Ui, w: f32, h: f32) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    ui.painter().line_segment(
        [
            Pos2::new(r.center().x, r.min.y + 4.0),
            Pos2::new(r.center().x, r.max.y - 4.0),
        ],
        Stroke::new(1.0, st::divider()),
    );
}

fn ace_vsep(ui: &mut Ui, h: f32) {
    ace_vsep_w(ui, 6.0, h);
}

/// Renders the collapsed **Mini-Timeline Bar** (30px) so rig legs & viewport gizmos stay 100% open.
pub fn show_mini_bar(
    ui: &mut Ui,
    state: &mut EditorState,
    extras: &mut BeeExtrasState,
) -> BeeExtrasAction {
    let mut act = BeeExtrasAction::default();
    let theme = AceTheme::from_egui(ui.visuals());
    let fps = state.frame_rate.max(1);
    let end_tick = state
        .animation_data
        .as_ref()
        .map(|a| a.metadata.end_tick)
        .unwrap_or(0)
        .max(state.playback.editing_length)
        .max(1);

    let full_w = ui.available_width();
    egui::Frame::new()
        .fill(theme.background)
        .inner_margin(egui::Margin::symmetric(6, 3))
        .show(ui, |ui| {
            ui.set_min_width((full_w - 12.0).max(0.0));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(3.0, 0.0);
                let playing = state.playback.play_state == PlayState::Play;
                let play_icon = if playing {
                    "player-pause-filled"
                } else {
                    "player-play-filled"
                };
                if ace_icon_btn(ui, play_icon, playing, true, 24.0, "Play / Pause (Space)")
                    .clicked()
                {
                    if playing {
                        state.playback.set_play_state(PlayState::Pause);
                    } else {
                        if state.playback.playhead >= end_tick {
                            state.playback.playhead = 0;
                        }
                        state.playback.set_play_state(PlayState::Play);
                    }
                }
                if ace_icon_btn(ui, "chevron-left", false, true, 24.0, "Step Back 1 Frame")
                    .clicked()
                {
                    bee_ops::step_frame(state, -1);
                    act.needs_rig_step = true;
                }
                if ace_icon_btn(
                    ui,
                    "chevron-right",
                    false,
                    true,
                    24.0,
                    "Step Forward 1 Frame",
                )
                .clicked()
                {
                    bee_ops::step_frame(state, 1);
                    act.needs_rig_step = true;
                }

                ace_vsep(ui, 22.0);

                let mut ph = state.playback.playhead;
                let scrub_w = (ui.available_width() - 145.0).max(60.0);
                ui.spacing_mut().slider_width = scrub_w;
                if ui
                    .add(egui::Slider::new(&mut ph, 0..=end_tick).show_value(false))
                    .changed()
                {
                    if let Some(p) = &mut state.event_preview {
                        p.scrub(state.playback.playhead, ph);
                    }
                    state.playback.playhead = ph;
                    state.playback.set_play_state(PlayState::Pause);
                    act.needs_rig_step = true;
                }

                let cur_str = playback::format_time(
                    state.playback.playhead,
                    fps,
                    state.settings.timeline_unit,
                );
                let end_str = playback::format_time(end_tick, fps, state.settings.timeline_unit);
                ui.label(
                    RichText::new(format!("{cur_str} / {end_str}"))
                        .size(11.0)
                        .monospace()
                        .color(theme.text),
                );

                ace_vsep(ui, 22.0);

                if ace_icon_btn(
                    ui,
                    "flip-horizontal",
                    false,
                    true,
                    24.0,
                    "Mirror Pose L <-> R",
                )
                .clicked()
                {
                    if bee_ops::mirror_pose_lr(state) > 0 {
                        act.needs_rig_step = true;
                    }
                }
                if ace_icon_btn(
                    ui,
                    "layout-bottombar-expand",
                    false,
                    true,
                    24.0,
                    "Expand Timeline",
                )
                .clicked()
                {
                    extras.collapse_mode = CollapseMode::Standard;
                }
            });
        });

    act
}

/// Keep the project commands below the track names and the quick tools below the graph.
pub(super) fn footer_width(state: &EditorState, width: f32) -> f32 {
    let total_w = width.max(1.0);
    let splitter_w = 2.0;
    let right_strip_w = SCROLL_BAR_SIZE.min((total_w * 0.25).max(1.0));
    let avail_for_split = (total_w - splitter_w - right_strip_w).max(2.0);
    let compact_left = total_w < 560.0;
    let min_timeline_w = if compact_left {
        avail_for_split * 0.54
    } else {
        TIMELINE_MIN_WIDTH.min(avail_for_split * 0.45)
    };
    let max_left_w = (avail_for_split - min_timeline_w).max(1.0);
    let min_left_w = if compact_left {
        148.0_f32.min(max_left_w)
    } else {
        TRACK_LIST_MIN_WIDTH.min(max_left_w * 0.6).min(max_left_w)
    };
    if compact_left {
        state
            .track_list_width
            .min((total_w * 0.39).clamp(156.0, 186.0))
            .clamp(min_left_w, max_left_w)
    } else {
        state.track_list_width.clamp(min_left_w, max_left_w)
    }
}

/// Renders the compact native bottom **Touch / Quick Action Bar** aligned directly
/// underneath the DopeSheet / Curves graph column.
pub fn show_extension_bar(
    ui: &mut Ui,
    state: &mut EditorState,
    extras: &mut BeeExtrasState,
) -> BeeExtrasAction {
    let mut act = BeeExtrasAction::default();
    let theme = AceTheme::from_egui(ui.visuals());
    let full_rect = ui.available_rect_before_wrap();
    let has_clip = state.animation_data.is_some();

    let bar_rect = if has_clip {
        let left_w = footer_width(state, full_rect.width());
        let splitter_w = 2.0;
        let left_rect = Rect::from_min_max(
            full_rect.min,
            Pos2::new(full_rect.min.x + left_w, full_rect.max.y),
        );
        let splitter_rect = Rect::from_min_max(
            Pos2::new(left_rect.max.x, full_rect.min.y),
            Pos2::new(left_rect.max.x + splitter_w, full_rect.max.y),
        );
        ui.painter().rect_filled(left_rect, 0.0, theme.background);
        ui.painter().rect_filled(splitter_rect, 0.0, theme.border);

        Rect::from_min_max(
            Pos2::new(splitter_rect.max.x, full_rect.min.y),
            full_rect.max,
        )
    } else {
        full_rect
    };

    let bar_w = bar_rect.width();
    let mobile = rustudio_core::rustudio_settings::mobile_ui();
    let tight = !mobile && bar_w < 460.0 && full_rect.width() >= 600.0;
    let sz = if mobile {
        32.
    } else if full_rect.width() < 600.0 {
        24.0
    } else if tight {
        18.0
    } else {
        22.0
    };
    let sep_w = if tight { 3.0 } else { 6.0 };
    let pad_x = if tight { 3.0 } else { 6.0 };
    let gap_x = if tight { 1.0 } else { 2.0 };
    let ease_w = if tight { 44.0 } else { 54.0 };

    ui.painter().rect_filled(bar_rect, 0.0, st::menu_bar());
    ui.painter().line_segment(
        [
            Pos2::new(bar_rect.min.x, bar_rect.min.y + 0.5),
            Pos2::new(bar_rect.max.x, bar_rect.min.y + 0.5),
        ],
        Stroke::new(1.0, theme.border),
    );

    let inner_rect = Rect::from_min_max(
        Pos2::new(bar_rect.min.x + pad_x, bar_rect.min.y + 1.0),
        Pos2::new(
            (bar_rect.max.x - pad_x).max(bar_rect.min.x + pad_x),
            bar_rect.max.y,
        ),
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(inner_rect), |ui| {
        ui.set_clip_rect(inner_rect);
        egui::ScrollArea::horizontal()
            .id_salt("bee_ace_ext_bar_scroll")
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                ui.set_min_height(inner_rect.height());
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(gap_x, 0.0);

                    // Undo / Redo
                    if ace_icon_btn(
                        ui,
                        "arrow-back-up",
                        false,
                        state.history.can_undo(),
                        sz,
                        "Undo (Ctrl+Z)",
                    )
                    .clicked()
                    {
                        if history::undo(state) {
                            act.needs_rig_step = true;
                        }
                    }
                    if ace_icon_btn(
                        ui,
                        "arrow-forward-up",
                        false,
                        state.history.can_redo(),
                        sz,
                        "Redo (Ctrl+Y)",
                    )
                    .clicked()
                    {
                        if history::redo(state) {
                            act.needs_rig_step = true;
                        }
                    }

                    ace_vsep_w(ui, sep_w, sz);

                    // Frame-accurate -1f / +1f stepping
                    if ace_icon_btn(ui, "chevron-left", false, has_clip, sz, "-1 Frame").clicked() {
                        bee_ops::step_frame(state, -1);
                        act.needs_rig_step = true;
                    }
                    if ace_icon_btn(ui, "chevron-right", false, has_clip, sz, "+1 Frame").clicked()
                    {
                        bee_ops::step_frame(state, 1);
                        act.needs_rig_step = true;
                    }

                    ace_vsep_w(ui, sep_w, sz);

                    // Copy / Paste / Mirror / Delete
                    let has_sel_keys = !is_selection_empty(&state.selected_keyframes);
                    if ace_icon_btn(
                        ui,
                        "copy",
                        false,
                        has_clip && has_sel_keys,
                        sz,
                        "Copy Selected Keyframes",
                    )
                    .clicked()
                    {
                        ace_ops::copy_selected_keyframes(state);
                    }
                    let can_paste =
                        !matches!(state.clipboard, crate::anim_editor::state::Clipboard::Empty);
                    if ace_icon_btn(
                        ui,
                        "clipboard",
                        false,
                        has_clip && can_paste,
                        sz,
                        "Paste Keyframes at Playhead",
                    )
                    .clicked()
                    {
                        let t = state.playback.playhead;
                        ace_ops::paste_keyframes(state, t);
                        act.needs_rig_step = true;
                    }
                    if ace_icon_btn(
                        ui,
                        "flip-horizontal",
                        false,
                        has_clip,
                        sz,
                        "Mirror Pose Left <-> Right",
                    )
                    .clicked()
                    {
                        if bee_ops::mirror_pose_lr(state) > 0 {
                            act.needs_rig_step = true;
                        }
                    }
                    if ace_icon_btn(
                        ui,
                        "trash",
                        false,
                        has_clip && has_sel_keys,
                        sz,
                        "Delete Selected Keyframes",
                    )
                    .clicked()
                    {
                        ace_ops::delete_selected_keyframes(state);
                        act.needs_rig_step = true;
                    }

                    ace_vsep_w(ui, sep_w, sz);

                    // Anchored Easing Presets Dropdown
                    let ease_resp = ui
                        .add_enabled(
                            has_clip,
                            egui::Button::new(
                                RichText::new(format!("{} ▾", extras.last_easing.short()))
                                    .size(11.0)
                                    .color(st::text()),
                            )
                            .frame(false)
                            .min_size(Vec2::new(ease_w, sz)),
                        )
                        .on_hover_text_at_pointer(
                            "Apply Easing Preset to selected/current keyframes",
                        );
                    egui::Popup::menu(&ease_resp).show(|ui| {
                        ui.set_min_width(155.0);
                        for &preset in EasingPreset::ALL {
                            if ui
                                .selectable_label(extras.last_easing == preset, preset.label())
                                .clicked()
                            {
                                extras.last_easing = preset;
                                if bee_ops::apply_easing_preset(state, preset) > 0 {
                                    act.needs_rig_step = true;
                                }
                                ui.close();
                            }
                        }
                    });

                    // Anchored Breakdown Machine Popup
                    let blend_resp = ace_icon_btn(
                        ui,
                        "adjustments",
                        false,
                        has_clip,
                        sz,
                        "Breakdown Machine (In-Between Pose Blender)",
                    );
                    egui::Popup::menu(&blend_resp).show(|ui| {
                        ui.set_min_width(195.0);
                        ui.label(
                            RichText::new("Breakdown Blend")
                                .size(11.0)
                                .strong()
                                .color(st::text()),
                        );
                        ui.horizontal(|ui| {
                            for &(lbl, b) in &[("25%", 0.25f32), ("50%", 0.50), ("75%", 0.75)] {
                                if ui.small_button(lbl).clicked() {
                                    extras.breakdown_bias = b;
                                    if bee_ops::apply_breakdown(state, b) > 0 {
                                        act.needs_rig_step = true;
                                    }
                                }
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::Slider::new(&mut extras.breakdown_bias, -0.25..=1.25)
                                    .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                            );
                            if ui.small_button("Apply").clicked() {
                                let b = extras.breakdown_bias;
                                if bee_ops::apply_breakdown(state, b) > 0 {
                                    act.needs_rig_step = true;
                                }
                            }
                        });
                    });

                    ace_vsep_w(ui, sep_w, sz);

                    // Toggle native add-on tools: Precision Dial, 2D Body-Map, Onion Skin, Motion Paths, Pro Tools, Mini-Timeline
                    if ace_icon_btn(
                        ui,
                        "compass",
                        extras.show_precision_dial,
                        has_clip,
                        sz,
                        "Precision Dial (Fine-Tune Joint)",
                    )
                    .clicked()
                    {
                        extras.show_precision_dial = !extras.show_precision_dial;
                    }
                    if ace_icon_btn(
                        ui,
                        "user",
                        extras.show_bodymap_window,
                        has_clip,
                        sz,
                        "2D Body-Map (Limb Picker)",
                    )
                    .clicked()
                    {
                        extras.show_bodymap_window = !extras.show_bodymap_window;
                    }
                    if ace_icon_btn(
                        ui,
                        "ghost",
                        extras.onion_skin.enabled,
                        has_clip,
                        sz,
                        "3D Onion Skinning (Ghost Frames)",
                    )
                    .clicked()
                    {
                        extras.onion_skin.enabled = !extras.onion_skin.enabled;
                    }
                    if ace_icon_btn(
                        ui,
                        "route",
                        extras.motion_paths.enabled,
                        has_clip,
                        sz,
                        "3D Motion Paths",
                    )
                    .clicked()
                    {
                        extras.motion_paths.enabled = !extras.motion_paths.enabled;
                    }
                    if ace_icon_btn(
                        ui,
                        "link",
                        extras.inspector_open && extras.pro_tab == ProToolTab::Rig,
                        true,
                        sz,
                        "Rig & Accessories (Animate Accessories, Models & Custom Joints)",
                    )
                    .clicked()
                    {
                        if extras.inspector_open && extras.pro_tab == ProToolTab::Rig {
                            extras.inspector_open = false;
                        } else {
                            extras.pro_tab = ProToolTab::Rig;
                            extras.inspector_open = true;
                        }
                    }
                    if ace_icon_btn(
                        ui,
                        "stack-2",
                        extras.inspector_open && extras.pro_tab != ProToolTab::Rig,
                        has_clip,
                        sz,
                        "Retiming, Physics Bake, Props, Camera FX, Poses & Event Scripts",
                    )
                    .clicked()
                    {
                        if extras.inspector_open && extras.pro_tab != ProToolTab::Rig {
                            extras.inspector_open = false;
                        } else {
                            if extras.pro_tab == ProToolTab::Rig {
                                extras.pro_tab = ProToolTab::RetimePhysics;
                            }
                            extras.inspector_open = true;
                        }
                    }

                    ace_vsep_w(ui, sep_w, sz);

                    if ace_icon_btn(
                        ui,
                        "layout-bottombar-collapse",
                        false,
                        true,
                        sz,
                        "Collapse to Mini-Timeline Bar",
                    )
                    .clicked()
                    {
                        extras.collapse_mode = CollapseMode::MiniBar;
                    }
                });
            });
    });

    act
}

/// Renders the optional native Studio-styled `Order::Foreground` windows for
/// **Precision Dial**, **2D Body-Map**, and **Pro Tools** (matching `ui_ik.rs` style).
pub fn show_extension_windows(
    ctx: &egui::Context,
    state: &mut EditorState,
    extras: &mut BeeExtrasState,
    _doc: &Document,
    _cam: &Camera,
) -> BeeExtrasAction {
    let mut act = BeeExtrasAction::default();
    let safe = ctx.content_rect().shrink(8.0);

    // 1. Standalone Precision Dial Window (compact, fast access for any selected joint)
    if extras.show_precision_dial && state.animation_data.is_some() {
        let mut open = true;
        let dial_title = state
            .selected_tracks
            .last()
            .and_then(|p| p.first())
            .map(|p| format!("Precision Dial — {p}"))
            .unwrap_or_else(|| "Precision Dial".to_string());
        egui::Window::new(dial_title)
            .frame(crate::anim_editor::surfaces::window(ctx))
            .id(egui::Id::new("bee_ace_precision_dial_window"))
            .default_pos(safe.min + Vec2::new(286., 142.))
            .order(Order::Foreground)
            .constrain_to(safe)
            .open(&mut open)
            .default_size([324.0, 268.0])
            .min_size([305.0, 215.0])
            .resizable(true)
            .collapsible(false)
            .show(ctx, |ui| {
                crate::anim_editor::surfaces::style(ui);
                act.needs_rig_step |= show_precision_dial_contents(ui, state, extras);
            });
        if !open {
            extras.show_precision_dial = false;
        }
    }

    // 2. Standalone 2D Body-Map Window (compact limb picker only)
    if extras.show_bodymap_window && state.animation_data.is_some() {
        let mut open = true;
        egui::Window::new("2D Body-Map")
            .frame(crate::anim_editor::surfaces::window(ctx))
            .id(egui::Id::new("bee_ace_bodymap_window"))
            .default_pos(safe.min + Vec2::new(14., 142.))
            .order(Order::Foreground)
            .constrain_to(safe)
            .open(&mut open)
            .default_size([252.0, 296.0])
            .min_size([229.0, 245.0])
            .resizable(true)
            .collapsible(false)
            .show(ctx, |ui| {
                crate::anim_editor::surfaces::style(ui);
                act.needs_rig_step |= show_bodymap_contents(ui, state, extras);
            });
        if !open {
            extras.show_bodymap_window = false;
        }
    }

    // 2. Eclipse Pro Tools Window (Retime + Physics, Props + Camera FX, Poses + Event Scripts)

    act
}

struct BodyBox {
    part: &'static str,
    label: &'static str,
    norm: [f32; 4],
}

const R15_BOXES: &[BodyBox] = &[
    BodyBox {
        part: "Head",
        label: "Head",
        norm: [0.39, 0.03, 0.22, 0.14],
    },
    BodyBox {
        part: "UpperTorso",
        label: "Chest",
        norm: [0.32, 0.19, 0.36, 0.18],
    },
    BodyBox {
        part: "LowerTorso",
        label: "Hips",
        norm: [0.34, 0.39, 0.32, 0.12],
    },
    BodyBox {
        part: "RightUpperArm",
        label: "R.UA",
        norm: [0.12, 0.19, 0.16, 0.15],
    },
    BodyBox {
        part: "RightLowerArm",
        label: "R.LA",
        norm: [0.10, 0.36, 0.16, 0.14],
    },
    BodyBox {
        part: "RightHand",
        label: "R.H",
        norm: [0.10, 0.52, 0.15, 0.09],
    },
    BodyBox {
        part: "LeftUpperArm",
        label: "L.UA",
        norm: [0.72, 0.19, 0.16, 0.15],
    },
    BodyBox {
        part: "LeftLowerArm",
        label: "L.LA",
        norm: [0.74, 0.36, 0.16, 0.14],
    },
    BodyBox {
        part: "LeftHand",
        label: "L.H",
        norm: [0.75, 0.52, 0.15, 0.09],
    },
    BodyBox {
        part: "RightUpperLeg",
        label: "R.UL",
        norm: [0.33, 0.53, 0.15, 0.17],
    },
    BodyBox {
        part: "RightLowerLeg",
        label: "R.LL",
        norm: [0.33, 0.72, 0.15, 0.15],
    },
    BodyBox {
        part: "RightFoot",
        label: "R.F",
        norm: [0.31, 0.89, 0.17, 0.08],
    },
    BodyBox {
        part: "LeftUpperLeg",
        label: "L.UL",
        norm: [0.52, 0.53, 0.15, 0.17],
    },
    BodyBox {
        part: "LeftLowerLeg",
        label: "L.LL",
        norm: [0.52, 0.72, 0.15, 0.15],
    },
    BodyBox {
        part: "LeftFoot",
        label: "L.F",
        norm: [0.52, 0.89, 0.17, 0.08],
    },
];

const R6_BOXES: &[BodyBox] = &[
    BodyBox {
        part: "Head",
        label: "Head",
        norm: [0.38, 0.04, 0.24, 0.16],
    },
    BodyBox {
        part: "Torso",
        label: "Torso",
        norm: [0.31, 0.23, 0.38, 0.32],
    },
    BodyBox {
        part: "Right Arm",
        label: "R Arm",
        norm: [0.10, 0.23, 0.18, 0.34],
    },
    BodyBox {
        part: "Left Arm",
        label: "L Arm",
        norm: [0.72, 0.23, 0.18, 0.34],
    },
    BodyBox {
        part: "Right Leg",
        label: "R Leg",
        norm: [0.31, 0.58, 0.17, 0.36],
    },
    BodyBox {
        part: "Left Leg",
        label: "L Leg",
        norm: [0.52, 0.58, 0.17, 0.36],
    },
];

fn select_joint_in_ace(state: &mut EditorState, part: &str, additive: bool) {
    let path = vec![part.to_string()];
    if !additive {
        state.selected_tracks.clear();
    }
    if !state.selected_tracks.contains(&path) {
        state.selected_tracks.push(path.clone());
    }
    state.last_selected_path = Some(path);
    state.sync_selected_track_instances();
}

pub(super) fn show_bodymap_contents(
    ui: &mut Ui,
    state: &mut EditorState,
    extras: &mut BeeExtrasState,
) -> bool {
    let mut changed = false;
    let boxes = match state.rig_cache.rig_type {
        RigTypeKind::R6 => R6_BOXES,
        _ => R15_BOXES,
    };

    ui.horizontal(|ui| {
        form::toggle(ui, &mut extras.multi_select_bodymap, "Multi-select");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Mirror").clicked() && bee_ops::mirror_pose_lr(state) > 0 {
                changed = true;
            }
        });
    });

    let cw = ui.available_width().clamp(155.0, 280.0);
    let ch = (cw * 0.92).clamp(145.0, 200.0);
    ui.vertical_centered(|ui| {
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(cw, ch), Sense::click());
        let p = ui.painter_at(rect);
        p.rect_filled(rect, CornerRadius::same(3), st::panel_dark());
        p.rect_stroke(
            rect,
            CornerRadius::same(3),
            Stroke::new(1.0, st::divider()),
            egui::StrokeKind::Inside,
        );

        let hover = ui.ctx().input(|i| i.pointer.hover_pos());
        let mut clicked_part = None;
        for b in boxes {
            let r = Rect::from_min_size(
                Pos2::new(
                    rect.min.x + b.norm[0] * rect.width(),
                    rect.min.y + b.norm[1] * rect.height(),
                ),
                Vec2::new(b.norm[2] * rect.width(), b.norm[3] * rect.height()),
            );
            let is_sel = state
                .selected_tracks
                .iter()
                .any(|p| p.first().map(String::as_str) == Some(b.part));
            let is_hov = hover.is_some_and(|hp| r.contains(hp));
            let is_pin = state.ik.pinned_parts.contains(b.part);
            let fill = if is_sel {
                st::select()
            } else if is_hov {
                st::hover_bg()
            } else {
                st::panel_alt()
            };
            let stroke = if is_pin {
                Stroke::new(1.4, Color32::from_rgb(64, 188, 218))
            } else {
                Stroke::new(1.0, st::divider())
            };
            p.rect_filled(r, CornerRadius::same(3), fill);
            p.rect_stroke(r, CornerRadius::same(3), stroke, egui::StrokeKind::Inside);
            p.text(
                r.center(),
                Align2::CENTER_CENTER,
                b.label,
                FontId::proportional(10.5),
                if is_sel { Color32::WHITE } else { st::text() },
            );
            if resp.clicked() && is_hov {
                clicked_part = Some(b.part);
            }
        }
        if let Some(part) = clicked_part {
            let add = extras.multi_select_bodymap
                || ui.ctx().input(|i| i.modifiers.ctrl || i.modifiers.shift);
            select_joint_in_ace(state, part, add);
        }
    });

    changed
}

pub(super) fn show_precision_dial_contents(
    ui: &mut Ui,
    state: &mut EditorState,
    extras: &mut BeeExtrasState,
) -> bool {
    let mut changed = false;
    let active_part = state
        .selected_tracks
        .last()
        .and_then(|p| p.first())
        .cloned();
    let Some(part) = active_part else {
        group(ui, "focus", "Select a joint", |ui| {
            ui.weak(
                "Pick a joint in the viewport or track list to adjust its rotation and position.",
            );
            if ui.button("Open body map").clicked() {
                extras.show_bodymap_window = true;
            }
        });
        return false;
    };

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().button_padding.x = 5.;
        ui.label("Snap");
        for &(lbl, v) in &[("Free", 0.0f32), ("1°", 1.0), ("5°", 5.0), ("15°", 15.0)] {
            if ui
                .selectable_label((extras.precision_snap_deg - v).abs() < 0.01, lbl)
                .clicked()
            {
                extras.precision_snap_deg = v;
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Reset").clicked() {
                history::add_waypoint(state);
                let tick = state.playback.playhead;
                bee_ops::write_joint_cframe(
                    state,
                    &part,
                    tick,
                    Xform {
                        pos: glam::Vec3::ZERO,
                        rot: Mat3::IDENTITY,
                    },
                );
                state.is_dirty = true;
                changed = true;
            }
        });
    });

    let tick = state.playback.playhead;
    let xf = bee_ops::evaluate_joint_cframe(state, &part, tick);
    let q = Quat::from_mat3(&xf.rot).normalize();
    let (rx, ry, rz) = q.to_euler(EulerRot::XYZ);
    let mut rot_deg = [
        rx.to_degrees().clamp(-180.0, 180.0),
        ry.to_degrees().clamp(-180.0, 180.0),
        rz.to_degrees().clamp(-180.0, 180.0),
    ];
    let mut pos = xf.pos.to_array();
    let mut edited = false;

    let step = if extras.precision_snap_deg > 0.01 {
        extras.precision_snap_deg
    } else {
        5.0
    };
    ui.separator();
    let mobile = rustudio_core::rustudio_settings::mobile_ui();
    if mobile {
        super::timeline::section(ui, "rotate-3d", &format!("Rotation · {part}"));
        ui.spacing_mut().slider_width = (ui.available_width() - 175.).max(76.);
    } else {
        super::timeline::section(ui, "rotate-3d", "Rotation");
        ui.spacing_mut().slider_width = (ui.available_width() - 160.).max(90.);
    }
    let nudge = |ui: &mut Ui, label| {
        if mobile {
            ui.add_sized([36.; 2], egui::Button::new(label))
        } else {
            ui.small_button(label)
        }
    };
    for (ax, lbl) in ["X", "Y", "Z"].iter().enumerate() {
        ui.horizontal(|ui| {
            let axis = [
                Color32::from_rgb(239, 106, 108),
                Color32::from_rgb(89, 195, 137),
                Color32::from_rgb(86, 161, 252),
            ][ax];
            ui.label(RichText::new(*lbl).size(13.).strong().color(axis));
            if nudge(ui, "−").clicked() {
                history::add_waypoint(state);
                rot_deg[ax] = (rot_deg[ax] - step).clamp(-180.0, 180.0);
                edited = true;
            }
            let orig = rot_deg[ax];
            let mut v = orig;
            let resp = ui.add(
                egui::Slider::new(&mut v, -180.0..=180.0)
                    .suffix("°")
                    .max_decimals(1),
            );
            if resp.drag_started() {
                history::add_waypoint(state);
            }
            let user_active = resp.dragged()
                || resp.drag_started()
                || resp.drag_stopped()
                || resp.clicked()
                || resp.has_focus()
                || resp.lost_focus();
            if resp.changed() && user_active && (v - orig).abs() > 1e-3 {
                if extras.precision_snap_deg > 0.01 {
                    v = (v / extras.precision_snap_deg).round() * extras.precision_snap_deg;
                }
                rot_deg[ax] = v.clamp(-180.0, 180.0);
                edited = true;
            }
            if nudge(ui, "+").clicked() {
                history::add_waypoint(state);
                rot_deg[ax] = (rot_deg[ax] + step).clamp(-180.0, 180.0);
                edited = true;
            }
        });
    }
    ui.separator();
    super::timeline::section(ui, "arrows-move", "Position");
    ui.horizontal(|ui| {
        for (ax, lbl) in ["X", "Y", "Z"].iter().enumerate() {
            let orig = pos[ax];
            let mut v = orig;
            let resp = ui.add_sized(
                [ui.max_rect().width() / 3. - 6., 26.],
                egui::DragValue::new(&mut v)
                    .prefix(format!("{lbl}   "))
                    .speed(0.02)
                    .max_decimals(2),
            );
            if resp.drag_started() {
                history::add_waypoint(state);
            }
            let user_active = resp.dragged()
                || resp.drag_started()
                || resp.drag_stopped()
                || resp.has_focus()
                || resp.lost_focus();
            if resp.changed() && user_active && (v - orig).abs() > 1e-4 {
                pos[ax] = v;
                edited = true;
            }
        }
    });
    if edited {
        let nq = Quat::from_euler(
            EulerRot::XYZ,
            rot_deg[0].to_radians(),
            rot_deg[1].to_radians(),
            rot_deg[2].to_radians(),
        )
        .normalize();
        bee_ops::write_joint_cframe(
            state,
            &part,
            tick,
            Xform {
                pos: glam::Vec3::from_array(pos),
                rot: Mat3::from_quat(nq),
            },
        );
        state.is_dirty = true;
        changed = true;
    }

    changed
}

pub(super) fn show_retime_physics_tab(
    ui: &mut Ui,
    state: &mut EditorState,
    extras: &mut BeeExtrasState,
    act: &mut BeeExtrasAction,
) {
    let mobile = rustudio_core::rustudio_settings::mobile_ui();
    let wide_two_col = mobile && ui.available_width() >= 520.0;

    let draw_guides = |ui: &mut Ui, extras: &mut BeeExtrasState| {
        group(ui, "ghost", "Viewport guides", |ui| {
            let skin = &mut extras.onion_skin;
            form::toggle(ui, &mut skin.enabled, "Onion skin (ghost frames)");
            if skin.enabled {
                ui.indent("onion_opts", |ui| {
                    ui.horizontal_wrapped(|ui| {
                        form::toggle(ui, &mut skin.solid, "Solid");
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
                    ui.horizontal_wrapped(|ui| {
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
            }

            ui.add_space(2.0);
            form::toggle(ui, &mut extras.motion_paths.enabled, "Motion trails (arcs)");
            if extras.motion_paths.enabled {
                ui.indent("trail_opts", |ui| {
                    form::toggle(
                        ui,
                        &mut extras.motion_paths.show_all_effectors,
                        "Show all effectors",
                    );
                });
            }
        });
    };

    let draw_retime_and_physics =
        |ui: &mut Ui, state: &mut EditorState, extras: &mut BeeExtrasState, act: &mut BeeExtrasAction| {
            group(ui, "clock", "Retiming", |ui| {
                let gap = 4.0;
                let w5 = ((ui.available_width() - gap * 4.0) / 5.0).max(38.0);
                let h = if mobile { 26.0 } else { 24.0 };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for (lbl, f) in [
                        ("0.5×", 0.5),
                        ("0.75×", 0.75),
                        ("1.25×", 1.25),
                        ("1.5×", 1.5),
                        ("2×", 2.0),
                    ] {
                        if ui.add_sized([w5, h], egui::Button::new(lbl)).clicked()
                            && bee_ops::retime_scale(state, f) > 0
                        {
                            act.needs_rig_step = true;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for (lbl, df) in [("−5f", -5), ("−1f", -1), ("+1f", 1), ("+5f", 5)] {
                        if ui.add_sized([w5, h], egui::Button::new(lbl)).clicked()
                            && bee_ops::retime_shift(state, df) > 0
                        {
                            act.needs_rig_step = true;
                        }
                    }
                    if ui.add_sized([w5, h], egui::Button::new("Rev")).clicked()
                        && bee_ops::retime_reverse(state) > 0
                    {
                        act.needs_rig_step = true;
                    }
                });
            });

            group(ui, "bolt", "Spring physics bake", |ui| {
                egui::CollapsingHeader::new(RichText::new("Configure & bake").size(11.5))
                    .default_open(!mobile)
                    .show(ui, |ui| {
                        let cfg = &mut extras.physics_cfg;
                        egui::Grid::new("bee_physics_settings")
                            .num_columns(2)
                            .spacing([12.0, 6.0])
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
                        if form::primary(ui, "Bake to selected tracks").clicked()
                            && bee_ops::bake_physics_to_keyframes(state, cfg) > 0
                        {
                            act.needs_rig_step = true;
                        }
                    });
            });
        };

    if wide_two_col {
        ui.columns(2, |cols| {
            draw_guides(&mut cols[0], extras);
            draw_retime_and_physics(&mut cols[1], state, extras, act);
        });
    } else {
        draw_guides(ui, extras);
        draw_retime_and_physics(ui, state, extras, act);
    }
}

/// Prop attachments (now displayed inside the Rig tab where props & accessories belong).
pub(super) fn show_prop_attachments_group(
    ui: &mut Ui,
    state: &mut EditorState,
    extras: &mut BeeExtrasState,
    doc: &Document,
    act: &mut BeeExtrasAction,
) {
    group(ui, "cube", "Prop attachments", |ui| {
        show_prop_attachments_contents(ui, state, extras, doc, act);
    });
}

/// Flat prop attachments list (used directly inside mobile popups with zero nested box).
pub(super) fn show_prop_attachments_contents(
    ui: &mut Ui,
    state: &mut EditorState,
    extras: &mut BeeExtrasState,
    doc: &Document,
    act: &mut BeeExtrasAction,
) {
    let tick = state.playback.playhead;
    if extras.props.is_empty() {
        ui.weak("Select a Part in Explorer to attach it to a limb.");
    }
    if ui.button("+ Attach selected part").clicked() {
        act.add_selected_prop = true;
    }
    let targets = [
        (
            "R Hand",
            Some(if state.rig_cache.part_refs.contains_key("RightHand") {
                "RightHand"
            } else {
                "Right Arm"
            }),
        ),
        (
            "L Hand",
            Some(if state.rig_cache.part_refs.contains_key("LeftHand") {
                "LeftHand"
            } else {
                "Left Arm"
            }),
        ),
        (
            "Torso",
            Some(if state.rig_cache.part_refs.contains_key("UpperTorso") {
                "UpperTorso"
            } else {
                "Torso"
            }),
        ),
        ("Head", Some("Head")),
        ("World", None),
    ];
    let mut switch_req: Option<(usize, Option<&'static str>)> = None;
    for (idx, prop) in extras.props.iter().enumerate() {
        ui.label(RichText::new(&prop.name).strong().size(11.5));
        ui.horizontal_wrapped(|ui| {
            for &(lbl, tp) in &targets {
                if ui.button(lbl).clicked() {
                    switch_req = Some((idx, tp));
                }
            }
        });
    }
    if let Some((idx, tp)) = switch_req {
        let rig_world = sample_rig_world_at(state, doc, tick);
        extras.props[idx].switch_parent(&rig_world, tick, tp.map(str::to_string));
        act.needs_rig_step = true;
    }
}

/// Camera Shake & Impact Frame effects wrapped in a section card (desktop / wide panels).
pub(super) fn show_camera_effects_group(
    ui: &mut Ui,
    state: &mut EditorState,
    extras: &mut BeeExtrasState,
    act: &mut BeeExtrasAction,
) {
    group(ui, "sparkles", "Camera effects", |ui| {
        show_camera_effects_contents(ui, state, extras, act);
    });
}

/// Flat Camera Shake & Impact Frame editor (used inside mobile's `FX ▾` popup with
/// ZERO nested inner card background, rich per-effect customization, and color-coded
/// jump badges matching the amber/violet timeline markers).
pub(super) fn show_camera_effects_contents(
    ui: &mut Ui,
    state: &mut EditorState,
    extras: &mut BeeExtrasState,
    act: &mut BeeExtrasAction,
) {
    use crate::bee_animate::extras::ShakeDecay;
    let tick = state.playback.playhead;
    let fps = state.frame_rate.max(1);
    let tpf = bee_ops::ticks_per_frame(fps).max(1);
    let cur_frame = ((tick as f64) * (fps as f64) / (TICK_FREQUENCY as f64)).round() as i32;
    let amber = Color32::from_rgb(245, 158, 11);
    let violet = Color32::from_rgb(217, 70, 239);

    // Quick Shake presets + Impact Flash at current playhead
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Add at f{cur_frame}"))
                .size(11.0)
                .strong()
                .color(st::text_dim()),
        );
    });
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
        for (lbl, intensity, dur, freq, decay, roll) in [
            ("Subtle", 0.5_f32, 8_u32, 16.0_f32, ShakeDecay::FadeOut, 0.2_f32),
            ("Hit", 1.6, 6, 32.0, ShakeDecay::Punch, 0.55),
            ("Heavy", 3.2, 14, 24.0, ShakeDecay::FadeOut, 0.75),
            ("Quake", 4.5, 24, 18.0, ShakeDecay::Constant, 0.9),
        ] {
            if ui
                .add(
                    egui::Button::new(RichText::new(format!("+ {lbl}")).size(11.0))
                        .min_size(Vec2::new(0.0, 24.0)),
                )
                .on_hover_text(format!("Add {lbl} camera shake at f{cur_frame}"))
                .clicked()
            {
                extras.camera_fx.enabled = true;
                let seed = (extras.camera_fx.shakes.len() as u32) + 1;
                extras.camera_fx.shakes.push(ShakeEvent {
                    tick,
                    duration_frames: dur,
                    intensity,
                    frequency: freq,
                    seed,
                    decay,
                    roll,
                });
                act.needs_rig_step = true;
            }
        }
        if ui
            .add(
                egui::Button::new(
                    RichText::new("+ Impact")
                        .size(11.0)
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(violet.gamma_multiply(0.75))
                .stroke(Stroke::NONE)
                .min_size(Vec2::new(0.0, 24.0)),
            )
            .on_hover_text(format!("Add impact flash frame at f{cur_frame}"))
            .clicked()
        {
            extras.camera_fx.enabled = true;
            extras.camera_fx.impacts.push(ImpactEvent {
                tick,
                duration_frames: 2,
                style: ImpactStyle::WhiteFlash,
                intensity: 0.85,
                fade_out: true,
                tint: [255, 214, 92],
            });
            act.needs_rig_step = true;
        }
    });

    if extras.camera_fx.shakes.is_empty() && extras.camera_fx.impacts.is_empty() {
        ui.add_space(4.0);
        ui.weak("Added effects appear directly on the timeline (amber = Shake, violet = Impact).");
        return;
    }

    ui.add_space(4.0);
    let sep_col = crate::mobile_ui::glass_ink(20);
    let mut jump_tick: Option<i32> = None;
    let mut del_s = None;

    for (i, sh) in extras.camera_fx.shakes.iter_mut().enumerate() {
        ui.painter().hline(
            ui.max_rect().x_range(),
            ui.cursor().top(),
            Stroke::new(1.0, sep_col),
        );
        ui.add_space(5.0);
        let mut f = ((sh.tick as f64) * (fps as f64) / (TICK_FREQUENCY as f64)).round() as i32;
        ui.horizontal(|ui| {
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(format!("f{f}"))
                            .monospace()
                            .size(10.5)
                            .strong()
                            .color(Color32::from_rgb(28, 18, 4)),
                    )
                    .fill(amber)
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(6))
                    .min_size(Vec2::new(36.0, 22.0)),
                )
                .on_hover_text("Jump playhead to this shake")
                .clicked()
            {
                jump_tick = Some(sh.tick);
            }
            ui.label(RichText::new("Shake").size(12.0).strong());
            if ui
                .add(
                    egui::Button::new(RichText::new(sh.decay.label()).size(10.5))
                        .min_size(Vec2::new(0.0, 22.0)),
                )
                .on_hover_text("Cycle falloff curve (Fade Out / Punch / Constant)")
                .clicked()
            {
                let pos = ShakeDecay::ALL
                    .iter()
                    .position(|&d| d == sh.decay)
                    .unwrap_or(0);
                sh.decay = ShakeDecay::ALL[(pos + 1) % ShakeDecay::ALL.len()];
                act.needs_rig_step = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("×").size(13.0).color(st::text_dim()))
                            .frame(false)
                            .min_size(Vec2::new(22.0, 22.0)),
                    )
                    .on_hover_text("Remove shake")
                    .clicked()
                {
                    del_s = Some(i);
                }
            });
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(5.0, 4.0);
            if ui
                .add(
                    egui::DragValue::new(&mut f)
                        .prefix("Start f")
                        .range(0..=3600),
                )
                .changed()
            {
                sh.tick = (f * tpf).max(0);
                act.needs_rig_step = true;
            }
            if ui
                .add(
                    egui::DragValue::new(&mut sh.duration_frames)
                        .prefix("Dur ")
                        .suffix("f")
                        .range(1..=120),
                )
                .changed()
            {
                act.needs_rig_step = true;
            }
            if ui
                .add(
                    egui::DragValue::new(&mut sh.intensity)
                        .prefix("Int ")
                        .speed(0.1)
                        .range(0.1..=10.0),
                )
                .changed()
            {
                act.needs_rig_step = true;
            }
            if ui
                .add(
                    egui::DragValue::new(&mut sh.frequency)
                        .prefix("Freq ")
                        .suffix("Hz")
                        .speed(0.5)
                        .range(4.0..=60.0),
                )
                .changed()
            {
                act.needs_rig_step = true;
            }
            if ui
                .add(
                    egui::DragValue::new(&mut sh.roll)
                        .prefix("Roll ")
                        .speed(0.05)
                        .range(0.0..=1.5),
                )
                .changed()
            {
                act.needs_rig_step = true;
            }
        });
        ui.add_space(3.0);
    }
    if let Some(i) = del_s {
        extras.camera_fx.shakes.remove(i);
        act.needs_rig_step = true;
    }

    let mut del_i = None;
    for (i, imp) in extras.camera_fx.impacts.iter_mut().enumerate() {
        ui.painter().hline(
            ui.max_rect().x_range(),
            ui.cursor().top(),
            Stroke::new(1.0, sep_col),
        );
        ui.add_space(5.0);
        let mut f = ((imp.tick as f64) * (fps as f64) / (TICK_FREQUENCY as f64)).round() as i32;
        ui.horizontal(|ui| {
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(format!("f{f}"))
                            .monospace()
                            .size(10.5)
                            .strong()
                            .color(Color32::WHITE),
                    )
                    .fill(violet)
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(6))
                    .min_size(Vec2::new(36.0, 22.0)),
                )
                .on_hover_text("Jump playhead to this impact frame")
                .clicked()
            {
                jump_tick = Some(imp.tick);
            }
            ui.label(RichText::new("Impact").size(12.0).strong());
            if ui
                .add(
                    egui::Button::new(RichText::new(imp.style.label()).size(10.5))
                        .min_size(Vec2::new(0.0, 22.0)),
                )
                .on_hover_text("Cycle impact style")
                .clicked()
            {
                let pos = ImpactStyle::ALL
                    .iter()
                    .position(|&s| s == imp.style)
                    .unwrap_or(0);
                imp.style = ImpactStyle::ALL[(pos + 1) % ImpactStyle::ALL.len()];
                act.needs_rig_step = true;
            }
            if imp.style == ImpactStyle::CustomTint {
                if ui.color_edit_button_srgb(&mut imp.tint).changed() {
                    act.needs_rig_step = true;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("×").size(13.0).color(st::text_dim()))
                            .frame(false)
                            .min_size(Vec2::new(22.0, 22.0)),
                    )
                    .on_hover_text("Remove impact")
                    .clicked()
                {
                    del_i = Some(i);
                }
            });
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(5.0, 4.0);
            if ui
                .add(
                    egui::DragValue::new(&mut f)
                        .prefix("Start f")
                        .range(0..=3600),
                )
                .changed()
            {
                imp.tick = (f * tpf).max(0);
                act.needs_rig_step = true;
            }
            if ui
                .add(
                    egui::DragValue::new(&mut imp.duration_frames)
                        .prefix("Dur ")
                        .suffix("f")
                        .range(1..=30),
                )
                .changed()
            {
                act.needs_rig_step = true;
            }
            let mut pct = (imp.intensity * 100.0).round();
            if ui
                .add(
                    egui::DragValue::new(&mut pct)
                        .prefix("Str ")
                        .suffix("%")
                        .speed(2.0)
                        .range(15.0..=100.0),
                )
                .changed()
            {
                imp.intensity = (pct / 100.0).clamp(0.15, 1.0);
                act.needs_rig_step = true;
            }
            if form::toggle(ui, &mut imp.fade_out, "Fade").changed() {
                act.needs_rig_step = true;
            }
        });
        ui.add_space(3.0);
    }
    if let Some(i) = del_i {
        extras.camera_fx.impacts.remove(i);
        act.needs_rig_step = true;
    }
    if let Some(jt) = jump_tick {
        state.playback.set_play_state(PlayState::Pause);
        state.playback.playhead = jt;
        act.needs_rig_step = true;
    }
}

pub(super) fn show_poses_export_tab(
    ui: &mut Ui,
    state: &mut EditorState,
    extras: &mut BeeExtrasState,
    act: &mut BeeExtrasAction,
) {
    let has_clip = state.animation_data.is_some();
    let mobile = rustudio_core::rustudio_settings::mobile_ui();
    let accent = if mobile {
        st::accent()
    } else {
        AceTheme::from_egui(ui.visuals()).accent
    };
    let row_h = if mobile { 28.0 } else { 24.0 };
    let wide_two_col = mobile && ui.available_width() >= 540.0;

    let draw_quick_and_breakdown = |ui: &mut Ui,
                                        state: &mut EditorState,
                                        extras: &mut BeeExtrasState,
                                        act: &mut BeeExtrasAction| {
        // 1. Quick Pose actions (Reset / Mirror / Copy / Paste) with Selected-only scope
        group(ui, "body-scan", "Quick pose", |ui| {
            ui.horizontal(|ui| {
                let sel_count = state.selected_tracks.len();
                let scope_label = if sel_count > 0 {
                    format!("Selected joints only ({sel_count})")
                } else {
                    "Selected joints only".to_string()
                };
                form::toggle(ui, &mut extras.pose_selected_only, &scope_label);
            });
            let gap = 5.0;
            let btn_w = ((ui.available_width() - gap * 3.0) / 4.0).max(44.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                if ui
                    .add_enabled(
                        has_clip,
                        egui::Button::new("Reset").min_size(Vec2::new(btn_w, row_h)),
                    )
                    .on_hover_text("Reset pose at playhead to rest (0, 0, 0)")
                    .clicked()
                    && bee_ops::reset_pose_at_playhead(state, extras.pose_selected_only) > 0
                {
                    act.needs_rig_step = true;
                }
                if ui
                    .add_enabled(
                        has_clip,
                        egui::Button::new("Mirror").min_size(Vec2::new(btn_w, row_h)),
                    )
                    .on_hover_text("Mirror pose Left <-> Right")
                    .clicked()
                    && bee_ops::mirror_pose_lr(state) > 0
                {
                    act.needs_rig_step = true;
                }
                if ui
                    .add_enabled(
                        has_clip,
                        egui::Button::new("Copy").min_size(Vec2::new(btn_w, row_h)),
                    )
                    .on_hover_text("Copy current pose at playhead")
                    .clicked()
                {
                    let snap = bee_ops::capture_pose_snapshot(
                        state,
                        "Clipboard".to_string(),
                        extras.pose_selected_only,
                    );
                    if !snap.joints.is_empty() {
                        extras.pose_clipboard = Some(snap);
                    }
                }
                let can_paste = has_clip && extras.pose_clipboard.is_some();
                if ui
                    .add_enabled(
                        can_paste,
                        egui::Button::new("Paste").min_size(Vec2::new(btn_w, row_h)),
                    )
                    .on_hover_text("Paste copied pose at playhead")
                    .clicked()
                {
                    if let Some(clip_pose) = extras.pose_clipboard.clone() {
                        if bee_ops::apply_pose_blended_scoped(
                            state,
                            &clip_pose,
                            1.0,
                            extras.pose_selected_only,
                        ) > 0
                        {
                            act.needs_rig_step = true;
                        }
                    }
                }
            });
        });

        // 2. Breakdown Machine (Prev <-> Next in-between blender + overshoot ticks)
        group(ui, "adjustments", "Breakdown (Prev ↔ Next)", |ui| {
            ui.horizontal(|ui| {
                ui.weak("Blend between surrounding keys");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{:.0}%", extras.breakdown_bias * 100.0))
                            .monospace()
                            .strong()
                            .color(accent),
                    );
                });
            });
            let prev_bias = extras.breakdown_bias;
            let slider = ui.add_enabled(
                has_clip,
                egui::Slider::new(&mut extras.breakdown_bias, -0.20..=1.20)
                    .show_value(false)
                    .trailing_fill(true),
            );
            if (slider.dragged() || slider.changed())
                && (extras.breakdown_bias - prev_bias).abs() > 1e-3
                && bee_ops::apply_breakdown(state, extras.breakdown_bias) > 0
            {
                act.needs_rig_step = true;
            }
            let ticks = [
                ("-15%", -0.15_f32),
                ("25%", 0.25),
                ("50%", 0.50),
                ("75%", 0.75),
                ("115%", 1.15),
            ];
            let gap = 4.0;
            let tw = ((ui.available_width() - gap * (ticks.len() as f32 - 1.0))
                / ticks.len() as f32)
                .max(36.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (lbl, bias) in ticks {
                    let active = (extras.breakdown_bias - bias).abs() < 0.015;
                    let btn = egui::Button::new(
                        RichText::new(lbl)
                            .size(11.0)
                            .monospace()
                            .color(if active { st::text_on(accent) } else { st::text() }),
                    )
                    .fill(if active {
                        accent
                    } else {
                        ui.visuals().widgets.inactive.bg_fill
                    })
                    .min_size(Vec2::new(tw, 24.0));
                    if ui.add_enabled(has_clip, btn).clicked() {
                        extras.breakdown_bias = bias;
                        if bee_ops::apply_breakdown(state, bias) > 0 {
                            act.needs_rig_step = true;
                        }
                    }
                }
            });
        });
    };

    if wide_two_col {
        ui.columns(2, |cols| {
            draw_quick_and_breakdown(&mut cols[0], state, extras, act);
            show_saved_poses_section(&mut cols[1], state, extras, act);
        });
    } else {
        draw_quick_and_breakdown(ui, state, extras, act);
        show_saved_poses_section(ui, state, extras, act);
    }
}

pub(super) fn show_saved_poses_section(
    ui: &mut Ui,
    state: &mut EditorState,
    extras: &mut BeeExtrasState,
    act: &mut BeeExtrasAction,
) {
    group(ui, "bookmark", "Saved poses", |ui| {
        show_saved_poses_contents(ui, state, extras, act);
    });
}

/// Flat Saved Poses + Events content (used directly inside mobile's `Saved Poses ▾`
/// popup with ZERO nested card background).
pub(super) fn show_saved_poses_contents(
    ui: &mut Ui,
    state: &mut EditorState,
    extras: &mut BeeExtrasState,
    act: &mut BeeExtrasAction,
) {
    let has_clip = state.animation_data.is_some();
    let mobile = rustudio_core::rustudio_settings::mobile_ui();
    let accent = if mobile {
        st::accent()
    } else {
        AceTheme::from_egui(ui.visuals()).accent
    };
    let mut do_save = false;
    ui.horizontal(|ui| {
        let input_w = (ui.available_width() - 74.0).max(90.0);
        let edit = ui.add_enabled(
            has_clip,
            egui::TextEdit::singleline(&mut extras.new_pose_name)
                .hint_text("Name current pose…")
                .desired_width(input_w),
        );
        if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            do_save = true;
        }
        if ui
            .add_enabled(
                has_clip,
                egui::Button::new(RichText::new("+ Save").color(st::text_on(accent)))
                    .fill(accent)
                    .stroke(Stroke::NONE),
            )
            .clicked()
        {
            do_save = true;
        }
    });
    if do_save {
        let name = std::mem::take(&mut extras.new_pose_name);
        extras
            .pose_library
            .capture_scoped(state, name, extras.pose_selected_only);
    }

    let poses = extras.pose_library.poses.clone();
    if poses.is_empty() {
        ui.weak("Pose your rig, then tap + Save to reuse it here.");
    } else {
        let mut del_name: Option<String> = None;
        for p in &poses {
            let row_bg = if mobile {
                crate::mobile_ui::glass_ink(10)
            } else {
                ui.visuals().widgets.inactive.bg_fill.gamma_multiply(0.55)
            };
            let row_stroke = if mobile {
                Stroke::new(1.0, crate::mobile_ui::glass_ink(18))
            } else {
                Stroke::new(1.0, st::divider().gamma_multiply(0.5))
            };
            egui::Frame::new()
                .fill(row_bg)
                .stroke(row_stroke)
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label(RichText::new(&p.name).size(12.0).strong());
                            ui.label(
                                RichText::new(format!(
                                    "{} joint{}",
                                    p.joints.len(),
                                    if p.joints.len() == 1 { "" } else { "s" }
                                ))
                                .size(10.0)
                                .color(st::text_dim()),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("×").size(12.0).color(st::text_dim()),
                                    )
                                    .frame(false)
                                    .min_size(Vec2::new(22.0, 24.0)),
                                )
                                .on_hover_text("Delete pose")
                                .clicked()
                            {
                                del_name = Some(p.name.clone());
                            }
                            if ui
                                .add_enabled(
                                    has_clip,
                                    egui::Button::new(RichText::new("50%").size(11.0))
                                        .min_size(Vec2::new(36.0, 24.0)),
                                )
                                .on_hover_text("Blend 50% toward this pose")
                                .clicked()
                                && bee_ops::apply_pose_blended_scoped(
                                    state,
                                    p,
                                    0.5,
                                    extras.pose_selected_only,
                                ) > 0
                            {
                                act.needs_rig_step = true;
                            }
                            if ui
                                .add_enabled(
                                    has_clip,
                                    egui::Button::new(RichText::new("Apply").size(11.0))
                                        .min_size(Vec2::new(46.0, 24.0)),
                                )
                                .on_hover_text("Apply full pose at playhead")
                                .clicked()
                                && bee_ops::apply_pose_blended_scoped(
                                    state,
                                    p,
                                    1.0,
                                    extras.pose_selected_only,
                                ) > 0
                            {
                                act.needs_rig_step = true;
                            }
                        });
                    });
                });
        }
        if let Some(dn) = del_name {
            extras.pose_library.delete(&dn);
        }
    }

    // Compact Animation Events export footer
    ui.add_space(4.0);
    egui::CollapsingHeader::new(RichText::new("Animation events & export").size(11.5))
        .default_open(false)
        .show(ui, |ui| {
            let count = bee_ops::clip_fragments(state).count();
            ui.weak(format!(
                "{count} fragments • Linked in ReplicatedStorage (Clip.Bind)"
            ));
            ui.horizontal_wrapped(|ui| {
                if ui.button("Open event script").clicked() {
                    act.open_module = true;
                }
                if ui.button("Copy Luau module").clicked() {
                    extras.export_status = Some(match bee_ops::generate_luau_modulescript(state) {
                        Ok(source) => {
                            ui.ctx().copy_text(source);
                            "Copied clip module".into()
                        }
                        Err(error) => format!("Export failed: {error}"),
                    });
                }
            });
            if let Some(msg) = &extras.export_status {
                ui.label(
                    RichText::new(msg)
                        .size(11.5)
                        .color(if msg.starts_with("Export failed") {
                            st::error()
                        } else {
                            st::success()
                        }),
                );
            }
        });
}
