//! Easy-to-use + full-control UI for rigging Models, animating Accessories,
//! attaching props as native Motor6D joints, and editing custom joints inside
//! Clip Editor+.

use std::collections::HashSet;

use egui::{Align, RichText, Ui, Vec2};
use rbx_dom_weak::types::Ref;
use rustudio_core::doc::Document;

use super::{
    host::BeeAnimatePlugin,
    rig_setup::{
        self, AccessoryAnimStatus, JointPivotMode, ModelRigMode, ModelRigOptions, RootChoice,
        SelectionRigCandidate,
    },
    timeline::group,
    ui::BeeExtrasAction,
};
use crate::anim_editor::{rig, state::ValidationSeverity, surfaces as form, theme::AceTheme};
use crate::plugin_host::native::NativeHostCtx;

/// Persistent UI state for the Clip Editor+ Rig & Accessories tools.
#[derive(Debug, Clone)]
pub struct RigSetupUiState {
    pub last_candidate: Option<Ref>,
    pub model_mode: ModelRigMode,
    pub root_choice: RootChoice,
    pub model_pivot: JointPivotMode,
    pub unanchor_parts: bool,
    pub fix_names: bool,
    pub accessory_pivot: JointPivotMode,
    pub attach_parent: Option<Ref>,
    pub attach_rig_subparts: bool,
    pub attach_pivot: JointPivotMode,
    pub loose_parent: Option<Ref>,
    pub custom_part0: Option<Ref>,
    pub custom_part1: Option<Ref>,
    pub custom_pivot: JointPivotMode,
    pub show_all_joints: bool,
    pub copied_runtime: bool,
    pub status: Option<String>,
}

impl Default for RigSetupUiState {
    fn default() -> Self {
        Self {
            last_candidate: None,
            model_mode: ModelRigMode::AllParts,
            root_choice: RootChoice::CreateRootPart,
            model_pivot: JointPivotMode::ChildCenter,
            unanchor_parts: true,
            fix_names: true,
            accessory_pivot: JointPivotMode::AttachmentPoint,
            attach_parent: None,
            attach_rig_subparts: false,
            attach_pivot: JointPivotMode::ChildCenter,
            loose_parent: None,
            custom_part0: None,
            custom_part1: None,
            custom_pivot: JointPivotMode::ChildCenter,
            show_all_joints: false,
            copied_runtime: false,
            status: None,
        }
    }
}

impl RigSetupUiState {
    fn sync_candidate(&mut self, doc: &Document, candidate_ref: Ref) {
        if self.last_candidate != Some(candidate_ref) {
            self.last_candidate = Some(candidate_ref);
            self.model_mode = rig_setup::suggested_rig_mode(doc, candidate_ref);
            self.root_choice = RootChoice::CreateRootPart;
        }
    }

    fn model_options(&self) -> ModelRigOptions {
        ModelRigOptions {
            mode: self.model_mode,
            root: self.root_choice,
            pivot: self.model_pivot,
            unanchor_moving_parts: self.unanchor_parts,
            fix_duplicate_names: self.fix_names,
        }
    }
}

fn part_label(doc: &Document, r: Ref) -> String {
    doc.dom
        .get_by_ref(r)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Missing".into())
}

fn default_limb_for_rig(doc: &Document, rig_model: Ref) -> Option<Ref> {
    let parts = rig_setup::collect_base_parts(doc, rig_model);
    for preferred in [
        "RightHand",
        "Right Arm",
        "Head",
        "UpperTorso",
        "Torso",
        "HumanoidRootPart",
    ] {
        if let Some(&r) = parts.iter().find(|&&p| part_label(doc, p) == preferred) {
            return Some(r);
        }
    }
    parts.into_iter().next()
}

fn pivot_combo(ui: &mut Ui, id: &str, value: &mut JointPivotMode, include_attachment: bool) {
    let choices: &[JointPivotMode] = if include_attachment {
        &[
            JointPivotMode::AttachmentPoint,
            JointPivotMode::ChildCenter,
            JointPivotMode::Midpoint,
            JointPivotMode::ParentCenter,
        ]
    } else {
        &[
            JointPivotMode::ChildCenter,
            JointPivotMode::Midpoint,
            JointPivotMode::ParentCenter,
        ]
    };
    egui::ComboBox::from_id_salt(id)
        .selected_text(value.label())
        .width(156.)
        .show_ui(ui, |ui| {
            for &opt in choices {
                ui.selectable_value(value, opt, opt.label());
            }
        });
}

fn part_combo(ui: &mut Ui, id: &str, doc: &Document, parts: &[Ref], selected: &mut Option<Ref>) {
    let text = selected
        .filter(|&r| parts.contains(&r))
        .map(|r| part_label(doc, r))
        .unwrap_or_else(|| "Select part…".into());
    egui::ComboBox::from_id_salt(id)
        .selected_text(text)
        .width(156.)
        .show_ui(ui, |ui| {
            for &r in parts {
                ui.selectable_value(selected, Some(r), part_label(doc, r));
            }
        });
}

fn show_model_rig_options(
    ui: &mut Ui,
    doc: &Document,
    model_ref: Ref,
    cfg: &mut RigSetupUiState,
    id_prefix: &str,
) {
    let parts = rig_setup::collect_base_parts(doc, model_ref);
    egui::Grid::new((id_prefix, "opts_grid"))
        .num_columns(2)
        .spacing([8., 6.])
        .show(ui, |ui| {
            ui.label("Mode");
            egui::ComboBox::from_id_salt((id_prefix, "mode"))
                .selected_text(cfg.model_mode.label())
                .width(184.)
                .show_ui(ui, |ui| {
                    for mode in [
                        ModelRigMode::AllParts,
                        ModelRigMode::SubModelsAsLimbs,
                        ModelRigMode::WholeModel,
                    ] {
                        ui.selectable_value(&mut cfg.model_mode, mode, mode.label());
                    }
                });
            ui.end_row();

            if cfg.model_mode != ModelRigMode::WholeModel && parts.len() > 1 {
                ui.label("Root part");
                let root_text = match cfg.root_choice {
                    RootChoice::CreateRootPart => "Create invisible RootPart".to_string(),
                    RootChoice::UseExisting(r) if parts.contains(&r) => {
                        format!("Use '{}'", part_label(doc, r))
                    }
                    RootChoice::UseExisting(_) => "Create invisible RootPart".to_string(),
                };
                egui::ComboBox::from_id_salt((id_prefix, "root"))
                    .selected_text(root_text)
                    .width(184.)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut cfg.root_choice,
                            RootChoice::CreateRootPart,
                            "Create invisible RootPart (recommended)",
                        );
                        for &p in &parts {
                            ui.selectable_value(
                                &mut cfg.root_choice,
                                RootChoice::UseExisting(p),
                                format!("Use '{}'", part_label(doc, p)),
                            );
                        }
                    });
                ui.end_row();
            }

            ui.label("Joint pivot");
            pivot_combo(ui, &format!("{id_prefix}_pivot"), &mut cfg.model_pivot, false);
            ui.end_row();
        });

    ui.horizontal_wrapped(|ui| {
        form::toggle(ui, &mut cfg.unanchor_parts, "Unanchor moving parts");
        form::toggle(ui, &mut cfg.fix_names, "Fix duplicate names");
    });
}

impl BeeAnimatePlugin {
    /// Resets edit-mode visual overrides before mutating rig joints, runs `f`,
    /// then refreshes `RigCache` in-place while preserving any open clip.
    fn mutate_active_rig<T>(
        &mut self,
        doc: &mut Document,
        focus_part: impl Fn(&T) -> Option<&str>,
        f: impl FnOnce(&mut Document, Ref) -> Result<T, String>,
    ) -> Result<T, String> {
        let rig_model = self
            .inner
            .state
            .rig_cache
            .root_ref
            .ok_or_else(|| "No active rig.".to_string())?;
        rig::reset_rig_pose(doc, &self.inner.state.rig_cache);
        let result = f(doc, rig_model);
        let focus = result.as_ref().ok().and_then(|v| focus_part(v)).map(str::to_string);
        self.inner.refresh_rig_in_place(doc, focus.as_deref());
        result
    }

    /// Shows a one-click quick-rig card on the Clip Editor+ Start Screen when
    /// the user has selected an unrigged `Model` or standalone `Accessory`.
    /// Returns `true` when it handled rendering the Start Screen.
    pub(super) fn show_start_screen_rig_prompt(
        &mut self,
        ui: &mut Ui,
        ctx: &mut NativeHostCtx<'_>,
    ) -> bool {
        let Some(candidate) = rig_setup::selection_rig_candidate(ctx.doc) else {
            return false;
        };
        let rect = ui.available_rect_before_wrap();
        let theme = AceTheme::from_egui(ui.visuals());
        ui.painter().rect_filled(rect, 0.0, theme.background);

        let width = (rect.width() - 28.).clamp(240., 460.);
        let mut do_rig: Option<Ref> = None;
        let mut open_options_window = false;

        match &candidate {
            SelectionRigCandidate::UnriggedModel { model_ref, .. } => {
                self.extras.rig_ui.sync_candidate(ctx.doc, *model_ref);
            }
            SelectionRigCandidate::StandaloneAccessory { acc_ref, .. } => {
                self.extras.rig_ui.sync_candidate(ctx.doc, *acc_ref);
            }
        }

        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            form::style(ui);
            ui.spacing_mut().item_spacing.y = 4.;
            let top_pad = ((rect.height() - 94.) * 0.5).max(4.);
            ui.add_space(top_pad);
            ui.vertical_centered(|ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(width, 0.),
                    egui::Layout::top_down(Align::LEFT),
                    |ui| {
                        form::card(ui)
                            .inner_margin(egui::Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.set_width(width - 26.);
                                match &candidate {
                                    SelectionRigCandidate::UnriggedModel {
                                        model_ref,
                                        name,
                                        part_count,
                                        submodel_count,
                                        has_controller,
                                        has_joints,
                                    } => {
                                        ui.horizontal(|ui| {
                                            form::badge(ui, "cube", theme.accent, 24.);
                                            ui.vertical(|ui| {
                                                ui.spacing_mut().item_spacing.y = 1.;
                                                ui.label(
                                                    RichText::new(format!("Animate \"{name}\""))
                                                        .strong()
                                                        .size(13.5),
                                                );
                                                let sub = if *submodel_count > 0 {
                                                    format!(
                                                        "{part_count} parts ({submodel_count} sub-models)"
                                                    )
                                                } else {
                                                    format!(
                                                        "{part_count} {}",
                                                        if *part_count == 1 {
                                                            "part"
                                                        } else {
                                                            "parts"
                                                        }
                                                    )
                                                };
                                                let missing = match (*has_controller, *has_joints) {
                                                    (false, false) => {
                                                        "Needs AnimationController & Motor6Ds"
                                                    }
                                                    (false, true) => "Needs AnimationController",
                                                    (true, false) => "Needs Motor6D joints",
                                                    (true, true) => "Rig has validation issues",
                                                };
                                                ui.weak(format!("{sub}  ·  {missing}"));
                                            });
                                        });
                                        ui.horizontal(|ui| {
                                            if form::primary(ui, "Rig & Animate").clicked() {
                                                do_rig = Some(*model_ref);
                                            }
                                            if ui.button("Options…").clicked() {
                                                open_options_window = true;
                                            }
                                            ui.weak("1-step undo (Ctrl+Z)");
                                        });
                                    }
                                    SelectionRigCandidate::StandaloneAccessory {
                                        acc_ref,
                                        name,
                                        part_count,
                                    } => {
                                        ui.horizontal(|ui| {
                                            form::badge(ui, "hanger", theme.accent, 24.);
                                            ui.vertical(|ui| {
                                                ui.spacing_mut().item_spacing.y = 1.;
                                                ui.label(
                                                    RichText::new(format!("Animate \"{name}\""))
                                                        .strong()
                                                        .size(13.5),
                                                );
                                                ui.weak(format!(
                                                    "Standalone Accessory ({part_count} {}) · Wraps in a Model rig so Roblox Animator can run it",
                                                    if *part_count == 1 { "part" } else { "parts" }
                                                ));
                                            });
                                        });
                                        ui.horizontal(|ui| {
                                            if form::primary(ui, "Wrap & Animate").clicked() {
                                                do_rig = Some(*acc_ref);
                                            }
                                            ui.weak("Or select a character rig to animate it worn");
                                        });
                                    }
                                }
                                if let Some(msg) = &self.extras.rig_ui.status {
                                    ui.weak(msg);
                                }
                            });
                    },
                );
            });
        });

        if open_options_window {
            self.extras.pro_tab = super::ui::ProToolTab::Rig;
            self.extras.inspector_open = true;
        }

        if let Some(target) = do_rig {
            let opts = self.extras.rig_ui.model_options();
            match rig_setup::rig_model_for_animation(ctx.doc, target, &opts) {
                Ok(res) => {
                    self.extras.rig_ui.status = Some(res.summary.clone());
                    self.project.message = res.summary;
                    ctx.doc.selection = vec![res.model_ref];
                    self.add_actor(res.model_ref, ctx);
                }
                Err(err) => {
                    self.extras.rig_ui.status = Some(err.clone());
                    self.project.message = err;
                }
            }
        }
        true
    }

    /// Renders the **Rig** tab inside the `Clip Editor+ Tools` window.
    pub(super) fn rig_tools_ui(
        &mut self,
        ui: &mut Ui,
        ctx: &mut NativeHostCtx<'_>,
        act: &mut BeeExtrasAction,
    ) {
        let theme = AceTheme::from_egui(ui.visuals());

        if let Some(status) = self.extras.rig_ui.status.clone() {
            ui.horizontal(|ui| {
                ui.add(
                    egui::Label::new(RichText::new(&status).color(theme.accent).size(11.5)).wrap(),
                );
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("×").clicked() {
                        self.extras.rig_ui.status = None;
                    }
                });
            });
        }

        let active_rig = self.inner.state.rig_cache.root_ref;

        if rustudio_core::rustudio_settings::mobile_ui() {
            if self.inner.state.animation_data.is_some() {
                let gap = 6.0;
                let half_w = ((ui.available_width() - gap) * 0.5).max(80.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    if ui
                        .add(egui::Button::new("Body map").min_size(Vec2::new(half_w, 28.0)))
                        .clicked()
                    {
                        self.extras.show_bodymap_window = true;
                    }
                    if ui
                        .add(egui::Button::new("Precision dial").min_size(Vec2::new(half_w, 28.0)))
                        .clicked()
                    {
                        self.extras.show_precision_dial = true;
                    }
                });
            } else if active_rig.is_none() {
                ui.label("Tap a rig in the scene to start editing it.");
            }
        }

        // 0. Auto-Fix banner if the active rig has validation issues
        if active_rig.is_some() && !self.inner.state.rig_cache.validation_issues.is_empty() {
            let err_count = self
                .inner
                .state
                .rig_cache
                .validation_issues
                .iter()
                .filter(|i| i.severity == ValidationSeverity::Error)
                .count();
            let warn_count = self.inner.state.rig_cache.validation_issues.len() - err_count;
            group(ui, "alert-triangle", "Rig issues", |ui| {
                ui.weak(format!(
                    "{err_count} error{}, {warn_count} warning{}",
                    if err_count == 1 { "" } else { "s" },
                    if warn_count == 1 { "" } else { "s" }
                ));
                if form::primary(ui, "Auto-Fix Rig Issues").clicked() {
                    match self.mutate_active_rig(ctx.doc, |_| None, rig_setup::auto_fix_rig) {
                        Ok(fixes) => {
                            let msg = if fixes.is_empty() {
                                "No automatic fixes needed.".into()
                            } else {
                                fixes.join(" · ")
                            };
                            self.extras.rig_ui.status = Some(msg.clone());
                            self.project.message = msg;
                            act.needs_rig_step = true;
                        }
                        Err(e) => self.extras.rig_ui.status = Some(e),
                    }
                }
            });
        }

        let external = active_rig.and_then(|r| rig_setup::selection_attachable_to_rig(ctx.doc, r));
        let candidate = rig_setup::selection_rig_candidate(ctx.doc);
        let has_accessories = active_rig
            .is_some_and(|r| !rig_setup::scan_rig_accessories(ctx.doc, r).is_empty());

        if external.is_some() || candidate.is_some() || active_rig.is_none() {
            self.rig_models_card(ui, ctx, active_rig, &external, &candidate, act);
        }
        if let Some(rig_ref) = active_rig {
            if has_accessories {
                self.rig_accessories_card(ui, ctx, rig_ref, &theme, act);
            }
            super::ui::show_prop_attachments_group(
                ui,
                &mut self.inner.state,
                &mut self.extras,
                ctx.doc,
                act,
            );
        }

        // 3. Custom Joints (full-control Motor6D builder + joint list)
        if let Some(rig_ref) = active_rig {
            let all_parts = rig_setup::collect_base_parts(ctx.doc, rig_ref);
            let motors = rig_setup::list_rig_motors(ctx.doc, rig_ref);
            let driven: HashSet<Ref> = motors.iter().map(|m| m.part1_ref).collect();
            let free_children: Vec<Ref> = all_parts
                .iter()
                .copied()
                .filter(|p| {
                    !driven.contains(p) && Some(*p) != self.inner.state.rig_cache.root_part_ref
                })
                .collect();

            if self
                .extras
                .rig_ui
                .custom_part0
                .is_none_or(|p| !all_parts.contains(&p))
            {
                self.extras.rig_ui.custom_part0 = self
                    .inner
                    .state
                    .rig_cache
                    .root_part_ref
                    .or_else(|| all_parts.first().copied());
            }
            if self
                .extras
                .rig_ui
                .custom_part1
                .is_none_or(|p| !free_children.contains(&p))
            {
                self.extras.rig_ui.custom_part1 = free_children
                    .iter()
                    .copied()
                    .find(|&p| Some(p) != self.extras.rig_ui.custom_part0);
            }

            let mut do_add_motor: Option<(Ref, Ref)> = None;
            let mut do_delete_motor: Option<Ref> = None;
            let mut do_pivot_motor: Option<(Ref, JointPivotMode)> = None;
            let mut do_select_joint: Option<String> = None;

            group(ui, "link", "Motor6D joints", |ui| {
                if !free_children.is_empty() {
                    egui::Grid::new("bee_custom_motor_grid")
                        .num_columns(3)
                        .spacing([6., 5.])
                        .show(ui, |ui| {
                            ui.label("Parent");
                            part_combo(
                                ui,
                                "bee_custom_p0",
                                ctx.doc,
                                &all_parts,
                                &mut self.extras.rig_ui.custom_part0,
                            );
                            if ui
                                .small_button("Sel")
                                .on_hover_text("Use selected part in Explorer")
                                .clicked()
                            {
                                if let Some(&s) = ctx.doc.selection.first() {
                                    if all_parts.contains(&s) {
                                        self.extras.rig_ui.custom_part0 = Some(s);
                                    }
                                }
                            }
                            ui.end_row();

                            ui.label("Child");
                            part_combo(
                                ui,
                                "bee_custom_p1",
                                ctx.doc,
                                &free_children,
                                &mut self.extras.rig_ui.custom_part1,
                            );
                            if ui
                                .small_button("Sel")
                                .on_hover_text("Use selected part in Explorer")
                                .clicked()
                            {
                                if let Some(&s) = ctx.doc.selection.first() {
                                    if free_children.contains(&s) {
                                        self.extras.rig_ui.custom_part1 = Some(s);
                                    }
                                }
                            }
                            ui.end_row();

                            ui.label("Pivot");
                            pivot_combo(
                                ui,
                                "bee_custom_pivot",
                                &mut self.extras.rig_ui.custom_pivot,
                                false,
                            );
                            ui.end_row();
                        });
                    if let (Some(p0), Some(p1)) = (
                        self.extras.rig_ui.custom_part0,
                        self.extras.rig_ui.custom_part1,
                    ) {
                        if ui.button("+ Add Motor6D").clicked() {
                            do_add_motor = Some((p0, p1));
                        }
                    }
                }

                if !motors.is_empty() {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.weak(format!("{} Motor6D joints", motors.len()));
                        if motors.len() > 6 {
                            let lbl = if self.extras.rig_ui.show_all_joints {
                                "Hide list"
                            } else {
                                "Show all"
                            };
                            if ui.small_button(lbl).clicked() {
                                self.extras.rig_ui.show_all_joints ^= true;
                            }
                        }
                    });
                    let limit = if self.extras.rig_ui.show_all_joints {
                        motors.len()
                    } else {
                        motors.len().min(6)
                    };
                    for entry in &motors[..limit] {
                        ui.horizontal(|ui| {
                            let selected = self.inner.state.selected_tracks.iter()
                                .any(|p| p.first() == Some(&entry.part1_name));
                            let label = format!("{} → {}", entry.part0_name, entry.part1_name);
                            if rustudio_core::rustudio_settings::mobile_ui() {
                                let row_w = ui.available_width();
                                let edit_w = 50.0;
                                let name_w = (row_w - edit_w - 8.0).max(64.0);
                                let (rect, resp) = ui.allocate_exact_size(
                                    Vec2::new(name_w, 28.0),
                                    egui::Sense::click(),
                                );
                                let fill = if selected {
                                    rustudio_engine::theme::select_bg()
                                } else if resp.hovered() {
                                    rustudio_engine::theme::hover_bg()
                                } else {
                                    ui.visuals().widgets.inactive.bg_fill.gamma_multiply(0.45)
                                };
                                ui.painter()
                                    .rect_filled(rect, egui::CornerRadius::same(6), fill);
                                ui.painter().text(
                                    egui::pos2(rect.left() + 8.0, rect.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    &label,
                                    egui::FontId::proportional(11.5),
                                    if selected {
                                        rustudio_engine::theme::selection_text()
                                    } else {
                                        rustudio_engine::theme::text()
                                    },
                                );
                                if resp.clicked() {
                                    do_select_joint = Some(entry.part1_name.clone());
                                }
                                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                    ui.menu_button("Edit", |ui| {
                                        for (title, pivot) in [
                                            ("Pivot at child center", JointPivotMode::ChildCenter),
                                            ("Pivot at midpoint", JointPivotMode::Midpoint),
                                        ] {
                                            if ui.button(title).clicked() {
                                                do_pivot_motor = Some((entry.motor_ref, pivot));
                                                ui.close();
                                            }
                                        }
                                        if ui.button("Delete joint").clicked() {
                                            do_delete_motor = Some(entry.motor_ref);
                                            ui.close();
                                        }
                                    });
                                });
                                return;
                            }
                            if ui.selectable_label(selected, label).clicked() {
                                do_select_joint = Some(entry.part1_name.clone());
                            }
                            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .small_button("×")
                                    .on_hover_text(format!("Delete {}", entry.motor_name))
                                    .clicked()
                                {
                                    do_delete_motor = Some(entry.motor_ref);
                                }
                                if ui
                                    .small_button("Mid")
                                    .on_hover_text("Center joint pivot halfway between Parent and Child")
                                    .clicked()
                                {
                                    do_pivot_motor =
                                        Some((entry.motor_ref, JointPivotMode::Midpoint));
                                }
                                if ui
                                    .small_button("Ctr")
                                    .on_hover_text("Place joint pivot at Child center")
                                    .clicked()
                                {
                                    do_pivot_motor =
                                        Some((entry.motor_ref, JointPivotMode::ChildCenter));
                                }
                            });
                        });
                    }
                }
            });

            if let Some((p0, p1)) = do_add_motor {
                let pivot = self.extras.rig_ui.custom_pivot;
                match self.mutate_active_rig(
                    ctx.doc,
                    |r: &rig_setup::JointOpResult| Some(r.part1_name.as_str()),
                    |doc, rm| rig_setup::create_custom_motor6d(doc, rm, p0, p1, pivot),
                ) {
                    Ok(res) => {
                        self.extras.rig_ui.status = Some(res.summary.clone());
                        self.project.message = res.summary;
                        act.needs_rig_step = true;
                    }
                    Err(e) => self.extras.rig_ui.status = Some(e),
                }
            }
            if let Some(motor_ref) = do_delete_motor {
                match self.mutate_active_rig(ctx.doc, |_| None, |doc, _| {
                    rig_setup::delete_motor6d(doc, motor_ref)
                }) {
                    Ok(msg) => {
                        self.extras.rig_ui.status = Some(msg.clone());
                        self.project.message = msg;
                        act.needs_rig_step = true;
                    }
                    Err(e) => self.extras.rig_ui.status = Some(e),
                }
            }
            if let Some((motor_ref, mode)) = do_pivot_motor {
                match self.mutate_active_rig(ctx.doc, |_| None, |doc, _| {
                    rig_setup::set_motor_pivot(doc, motor_ref, mode)
                }) {
                    Ok(msg) => {
                        self.extras.rig_ui.status = Some(msg.clone());
                        self.project.message = msg;
                        act.needs_rig_step = true;
                    }
                    Err(e) => self.extras.rig_ui.status = Some(e),
                }
            }
            if let Some(part_name) = do_select_joint {
                if self.inner.state.animation_data.is_some() {
                    let _ = crate::anim_editor::ops::add_track(
                        &mut self.inner.state,
                        "Root",
                        &part_name,
                        crate::anim_editor::model::TrackType::CFrame,
                    );
                }
                self.inner.state.selected_tracks = vec![vec![part_name]];
                crate::anim_editor::selection::rebuild_track_list(&mut self.inner.state);
                act.needs_rig_step = true;
            }
        }
    }

    fn rig_accessories_card(
        &mut self,
        ui: &mut Ui,
        ctx: &mut NativeHostCtx<'_>,
        rig_ref: Ref,
        theme: &AceTheme,
        act: &mut BeeExtrasAction,
    ) {
        let accessories = rig_setup::scan_rig_accessories(ctx.doc, rig_ref);
        let rig_parts = rig_setup::collect_base_parts(ctx.doc, rig_ref);
        let mut animate_acc: Option<Ref> = None;
        let mut revert_acc: Option<Ref> = None;
        let mut reparent_acc: Option<(Ref, Ref)> = None;
        let mut select_part: Option<String> = None;
        let mut copy_runtime = false;

        group(ui, "hanger", "Accessories on rig", |ui| {
            if accessories.is_empty() {
                ui.weak(
                    "No Accessories inside this rig yet. Parent an Accessory to the character or select one in Explorer to attach it.",
                );
            } else {
                ui.horizontal(|ui| {
                    ui.weak("Pivot");
                    pivot_combo(
                        ui,
                        "bee_acc_pivot",
                        &mut self.extras.rig_ui.accessory_pivot,
                        true,
                    );
                });
                ui.add_space(2.);
                let any_animated = accessories
                    .iter()
                    .any(|a| matches!(a.status, AccessoryAnimStatus::Animated { .. }));

                for acc in &accessories {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&acc.name).strong());
                        if acc.extra_parts > 0 {
                            ui.weak(format!("+{} parts", acc.extra_parts));
                        }
                    });
                    match &acc.status {
                        AccessoryAnimStatus::Welded {
                            parent_part_name, ..
                        } => {
                            ui.horizontal_wrapped(|ui| {
                                ui.weak(format!("Welded → {parent_part_name}"));
                                if form::primary(ui, "Animate").clicked() {
                                    animate_acc = Some(acc.acc_ref);
                                }
                            });
                        }
                        AccessoryAnimStatus::Unattached => {
                            ui.horizontal_wrapped(|ui| {
                                ui.weak("Not attached");
                                if ui
                                    .add_enabled(
                                        acc.handle_ref.is_some(),
                                        egui::Button::new("Animate"),
                                    )
                                    .clicked()
                                {
                                    animate_acc = Some(acc.acc_ref);
                                }
                            });
                        }
                        AccessoryAnimStatus::Animated {
                            motor_ref,
                            parent_part_ref,
                            parent_part_name,
                        } => {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!("Animated ({})", acc.handle_name))
                                        .color(theme.accent)
                                        .size(11.5),
                                );
                                if ui.button("Select").clicked() {
                                    select_part = Some(acc.handle_name.clone());
                                }
                                if ui
                                    .button("Revert")
                                    .on_hover_text("Convert Motor6D back into AccessoryWeld")
                                    .clicked()
                                {
                                    revert_acc = Some(acc.acc_ref);
                                }
                            });
                            ui.horizontal_wrapped(|ui| {
                                ui.weak("Parent limb");
                                let mut next_parent = Some(*parent_part_ref);
                                let non_acc_parts: Vec<Ref> = rig_parts
                                    .iter()
                                    .copied()
                                    .filter(|&p| !ctx.doc.is_ancestor(acc.acc_ref, p))
                                    .collect();
                                egui::ComboBox::from_id_salt(("acc_parent", acc.acc_ref))
                                    .selected_text(parent_part_name)
                                    .width(142.)
                                    .show_ui(ui, |ui| {
                                        for &p in &non_acc_parts {
                                            ui.selectable_value(
                                                &mut next_parent,
                                                Some(p),
                                                part_label(ctx.doc, p),
                                            );
                                        }
                                    });
                                if let Some(np) = next_parent {
                                    if np != *parent_part_ref {
                                        reparent_acc = Some((*motor_ref, np));
                                    }
                                }
                            });
                        }
                    }
                }

                if any_animated {
                    ui.separator();
                    ui.horizontal_wrapped(|ui| {
                        let lbl = if self.extras.rig_ui.copied_runtime {
                            "Copied runtime helper!"
                        } else {
                            "Copy runtime helper (Luau)"
                        };
                        if ui
                            .button(lbl)
                            .on_hover_text(
                                "Copies a small Luau helper to convert AccessoryWeld -> Motor6D when players equip accessories dynamically in-game.",
                            )
                            .clicked()
                        {
                            copy_runtime = true;
                        }
                    });
                }
            }
        });

        if let Some(acc_ref) = animate_acc {
            let pivot = self.extras.rig_ui.accessory_pivot;
            match self.mutate_active_rig(
                ctx.doc,
                |r: &rig_setup::JointOpResult| Some(r.part1_name.as_str()),
                |doc, rm| rig_setup::animate_accessory(doc, rm, acc_ref, None, pivot),
            ) {
                Ok(res) => {
                    self.extras.rig_ui.copied_runtime = false;
                    self.extras.rig_ui.status = Some(res.summary.clone());
                    self.project.message = res.summary;
                    act.needs_rig_step = true;
                }
                Err(e) => self.extras.rig_ui.status = Some(e),
            }
        }
        if let Some(acc_ref) = revert_acc {
            match self.mutate_active_rig(ctx.doc, |_| None, |doc, rm| {
                rig_setup::revert_accessory_to_weld(doc, rm, acc_ref)
            }) {
                Ok(msg) => {
                    self.extras.rig_ui.status = Some(msg.clone());
                    self.project.message = msg;
                    act.needs_rig_step = true;
                }
                Err(e) => self.extras.rig_ui.status = Some(e),
            }
        }
        if let Some((motor_ref, new_p0)) = reparent_acc {
            let pivot = self.extras.rig_ui.accessory_pivot;
            match self.mutate_active_rig(ctx.doc, |_| None, |doc, rm| {
                rig_setup::reparent_motor6d(doc, rm, motor_ref, new_p0, pivot)
            }) {
                Ok(msg) => {
                    self.extras.rig_ui.status = Some(msg.clone());
                    self.project.message = msg;
                    act.needs_rig_step = true;
                }
                Err(e) => self.extras.rig_ui.status = Some(e),
            }
        }
        if let Some(part_name) = select_part {
            if self.inner.state.animation_data.is_some() {
                let _ = crate::anim_editor::ops::add_track(
                    &mut self.inner.state,
                    "Root",
                    &part_name,
                    crate::anim_editor::model::TrackType::CFrame,
                );
            }
            self.inner.state.selected_tracks = vec![vec![part_name]];
            crate::anim_editor::selection::rebuild_track_list(&mut self.inner.state);
            act.needs_rig_step = true;
        }
        if copy_runtime {
            let src = rig_setup::accessory_runtime_luau(&accessories);
            ui.ctx().copy_text(src);
            self.extras.rig_ui.copied_runtime = true;
            self.extras.rig_ui.status =
                Some("Copied accessory runtime Luau helper to clipboard.".into());
        }
    }

    fn rig_models_card(
        &mut self,
        ui: &mut Ui,
        ctx: &mut NativeHostCtx<'_>,
        active_rig: Option<Ref>,
        external: &Option<(Ref, String, String, usize)>,
        candidate: &Option<SelectionRigCandidate>,
        act: &mut BeeExtrasAction,
    ) {
        let loose_parts = active_rig
            .map(|r| {
                rig_setup::find_loose_parts(ctx.doc, r, self.inner.state.rig_cache.root_part_ref)
            })
            .unwrap_or_default();

        let mut do_attach: Option<(Ref, Ref)> = None;
        let mut do_rig_standalone: Option<Ref> = None;
        let mut do_bind_loose: Option<Ref> = None;

        group(ui, "cube", "Models & attachments", |ui| {
            let mut showed_any = false;

            if let (Some(rig_ref), Some((target_ref, name, cls, part_count))) =
                (active_rig, external.as_ref())
            {
                showed_any = true;
                let rig_parts = rig_setup::collect_base_parts(ctx.doc, rig_ref);
                if self
                    .extras
                    .rig_ui
                    .attach_parent
                    .is_none_or(|p| !rig_parts.contains(&p))
                {
                    self.extras.rig_ui.attach_parent = default_limb_for_rig(ctx.doc, rig_ref);
                }
                ui.label(RichText::new(format!("Attach {cls} \"{name}\" to rig")).strong());
                egui::Grid::new("bee_attach_grid")
                    .num_columns(2)
                    .spacing([8., 6.])
                    .show(ui, |ui| {
                        ui.label("Parent limb");
                        part_combo(
                            ui,
                            "bee_attach_parent",
                            ctx.doc,
                            &rig_parts,
                            &mut self.extras.rig_ui.attach_parent,
                        );
                        ui.end_row();
                        ui.label("Pivot");
                        pivot_combo(
                            ui,
                            "bee_attach_pivot",
                            &mut self.extras.rig_ui.attach_pivot,
                            false,
                        );
                        ui.end_row();
                    });
                if cls == "Model" && *part_count > 1 {
                    form::toggle(
                        ui,
                        &mut self.extras.rig_ui.attach_rig_subparts,
                        "Animate sub-parts separately",
                    );
                }
                if let Some(p0) = self.extras.rig_ui.attach_parent {
                    if form::primary(ui, "Attach & Animate").clicked() {
                        do_attach = Some((*target_ref, p0));
                    }
                }
            }

            if let Some(cand) = candidate {
                if showed_any {
                    ui.separator();
                }
                showed_any = true;
                match cand {
                    SelectionRigCandidate::UnriggedModel {
                        model_ref,
                        name,
                        part_count,
                        ..
                    } => {
                        self.extras.rig_ui.sync_candidate(ctx.doc, *model_ref);
                        ui.label(
                            RichText::new(format!("Rig \"{name}\" ({part_count} parts)")).strong(),
                        );
                        show_model_rig_options(
                            ui,
                            ctx.doc,
                            *model_ref,
                            &mut self.extras.rig_ui,
                            "panel_model",
                        );
                        if form::primary(ui, "Rig & Animate Model").clicked() {
                            do_rig_standalone = Some(*model_ref);
                        }
                    }
                    SelectionRigCandidate::StandaloneAccessory {
                        acc_ref,
                        name,
                        part_count,
                    } => {
                        self.extras.rig_ui.sync_candidate(ctx.doc, *acc_ref);
                        ui.label(
                            RichText::new(format!(
                                "Rig \"{name}\" as standalone ({part_count} parts)"
                            ))
                            .strong(),
                        );
                        if ui.button("Wrap in Model & Animate").clicked() {
                            do_rig_standalone = Some(*acc_ref);
                        }
                    }
                }
            }

            if let Some(rig_ref) = active_rig {
                if !loose_parts.is_empty() {
                    if showed_any {
                        ui.separator();
                    }
                    showed_any = true;
                    let connected_parts: Vec<Ref> = rig_setup::collect_base_parts(ctx.doc, rig_ref)
                        .into_iter()
                        .filter(|p| !loose_parts.contains(p))
                        .collect();
                    if self
                        .extras
                        .rig_ui
                        .loose_parent
                        .is_none_or(|p| !connected_parts.contains(&p))
                    {
                        self.extras.rig_ui.loose_parent =
                            self.inner.state.rig_cache.root_part_ref.or_else(|| {
                                connected_parts.first().copied()
                            });
                    }
                    ui.label(
                        RichText::new(format!(
                            "{} loose part{} inside rig",
                            loose_parts.len(),
                            if loose_parts.len() == 1 { "" } else { "s" }
                        ))
                        .strong(),
                    );
                    ui.horizontal_wrapped(|ui| {
                        ui.weak("Under");
                        part_combo(
                            ui,
                            "bee_loose_parent",
                            ctx.doc,
                            &connected_parts,
                            &mut self.extras.rig_ui.loose_parent,
                        );
                        if let Some(p0) = self.extras.rig_ui.loose_parent {
                            if ui.button("Bind as Motor6Ds").clicked() {
                                do_bind_loose = Some(p0);
                            }
                        }
                    });
                }
            }

            if !showed_any {
                ui.weak(
                    "Select any Model, Accessory, or Part in Explorer to rig it or attach it to the active rig.",
                );
            }
        });

        if let Some((target_ref, parent_part)) = do_attach {
            let rig_sub = self.extras.rig_ui.attach_rig_subparts;
            let pivot = self.extras.rig_ui.attach_pivot;
            match self.mutate_active_rig(
                ctx.doc,
                |r: &rig_setup::JointOpResult| Some(r.part1_name.as_str()),
                |doc, rm| {
                    rig_setup::attach_to_rig(doc, rm, target_ref, parent_part, rig_sub, pivot)
                },
            ) {
                Ok(res) => {
                    self.extras.rig_ui.status = Some(res.summary.clone());
                    self.project.message = res.summary;
                    act.needs_rig_step = true;
                }
                Err(e) => self.extras.rig_ui.status = Some(e),
            }
        }
        if let Some(target_ref) = do_rig_standalone {
            let opts = self.extras.rig_ui.model_options();
            match rig_setup::rig_model_for_animation(ctx.doc, target_ref, &opts) {
                Ok(res) => {
                    self.extras.rig_ui.status = Some(res.summary.clone());
                    self.project.message = res.summary;
                    ctx.doc.selection = vec![res.model_ref];
                    self.add_actor(res.model_ref, ctx);
                    act.needs_rig_step = true;
                }
                Err(e) => self.extras.rig_ui.status = Some(e),
            }
        }
        if let Some(parent_part) = do_bind_loose {
            let pivot = self.extras.rig_ui.model_pivot;
            match self.mutate_active_rig(ctx.doc, |_| None, |doc, rm| {
                rig_setup::bind_loose_parts(doc, rm, parent_part, pivot)
            }) {
                Ok(n) => {
                    let msg = format!(
                        "Bound {n} loose part{} to rig",
                        if n == 1 { "" } else { "s" }
                    );
                    self.extras.rig_ui.status = Some(msg.clone());
                    self.project.message = msg;
                    act.needs_rig_step = true;
                }
                Err(e) => self.extras.rig_ui.status = Some(e),
            }
        }
    }
}
