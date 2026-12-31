//! `File > Manage Addons…` modal UI (Desktop & Web).
//!
//! Organized into three clean left-rail sections:
//! - **Addons**: 2-pane package manager with uniform controls (enable/disable
//!   toggle, uninstall, reload, import `.rsaddon`/folder, open folder) and a
//!   rich right-hand details & diagnostics inspector.
//! - **Appearance**: Dedicated visual customization tab with multi-surface UI
//!   theme preview cards, live tokenized Luau syntax preview, icon pack sample
//!   strip, and live font specimen.
//! - **Keymaps & Snippets**: Active keymap preset selector with override table
//!   and searchable active snippets browser.

use std::collections::BTreeSet;
use std::sync::mpsc::{self, Receiver};

#[cfg(any(target_os = "ios", target_os = "android"))]
use rustudio_core::ios_dialog as rfd;

use egui::{
    Align, Align2, Color32, CornerRadius, FontFamily, FontId, Layout, Margin, Pos2, Rect,
    RichText, Sense, Stroke, StrokeKind, Vec2,
};
use rustudio_addons::{
    AddonSource, Capability, DEFAULT_UI_THEME_ID, DiagnosticLevel, LoadedAddon,
    UiTheme,
};
use rustudio_core::rustudio_settings as rs;
use rustudio_engine::{theme, ti};

use super::host::{AddonHost, AddonRuntimeStatus};
use super::permissions::{
    self, PendingPermissionPrompt, PermissionStatus, PromptDecision,
};
use super::{AddonsSnapshot, rgba_to_color32, source_detail};

/// Deferred editor actions requested from inside `ManageAddonsDialog`.
#[derive(Default)]
pub struct ManageAddonsRequests {
    pub open_panels: Vec<String>,
    pub run_commands: Vec<String>,
    /// When `Some(opt_id)`, opens the Theme Customizer for `opt_id` (or the active theme if `None`).
    pub open_theme_customizer: Option<Option<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Section {
    #[default]
    Addons,
    Appearance,
    KeymapsSnippets,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum AddonFilter {
    #[default]
    All,
    Enabled,
    User,
    BuiltIn,
}

#[derive(Default)]
pub struct ManageAddonsDialog {
    pub open: bool,
    section: Section,
    filter: AddonFilter,
    pub search: String,
    snippet_search: String,
    selected_addon_id: Option<String>,
    pub status: Option<(bool, String)>,
    pending_import: Option<Receiver<Option<Result<String, String>>>>,
}

impl ManageAddonsDialog {
    pub fn show(&mut self, ctx: &egui::Context, host: &mut AddonHost) -> ManageAddonsRequests {
        self.poll_import(ctx);
        if !self.open {
            return ManageAddonsRequests::default();
        }

        let mut open = self.open;
        let snap = super::snapshot();

        // Keep a valid addon selected in the 2-pane package manager.
        if self
            .selected_addon_id
            .as_deref()
            .is_none_or(|id| !snap.addons.iter().any(|a| a.manifest.id == id))
        {
            self.selected_addon_id = snap.addons.first().map(|a| a.manifest.id.clone());
        }

        let mut actions = PendingUiActions::default();

        let screen = ctx.content_rect();
        let max_w = (screen.width() - 24.0).max(320.0);
        let max_h = (screen.height() - 32.0).max(280.0);
        let default_w = max_w.clamp(720.0_f32.min(max_w), 920.0_f32.min(max_w));
        let default_h = max_h.clamp(500.0_f32.min(max_h), 680.0_f32.min(max_h));
        let default_pos = Pos2::new(
            (screen.center().x - default_w * 0.5).max(screen.min.x + 8.0),
            (screen.center().y - default_h * 0.5).max(screen.min.y + 8.0),
        );

        egui::Window::new("Manage Addons")
            .id(egui::Id::new("manage_addons_modal"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_pos(default_pos)
            .default_size(Vec2::new(default_w, default_h))
            .min_size(Vec2::new(660.0_f32.min(max_w), 440.0_f32.min(max_h)))
            .show(ctx, |ui| {
                // Status banner (when set)
                if let Some((is_err, msg)) = &self.status {
                    let banner_bg = if *is_err {
                        theme::error().gamma_multiply(0.18)
                    } else {
                        theme::select_bg().gamma_multiply(0.45)
                    };
                    let banner_fg = if *is_err { theme::error() } else { theme::text() };
                    egui::Frame::new()
                        .fill(banner_bg)
                        .stroke(Stroke::new(
                            1.0,
                            if *is_err { theme::error() } else { theme::divider() },
                        ))
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(Margin::symmetric(10, 5))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(msg).small().color(banner_fg));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(RichText::new("Dismiss").small())
                                                .frame(false),
                                        )
                                        .clicked()
                                    {
                                        actions.clear_status = true;
                                    }
                                });
                            });
                        });
                    ui.add_space(6.0);
                }

                // Main split: left navigation rail + right content pane.
                let avail = ui.available_rect_before_wrap();
                let rail_w = 186.0_f32.min((avail.width() * 0.28).max(174.0));
                let rail_rect =
                    Rect::from_min_max(avail.min, Pos2::new(avail.min.x + rail_w, avail.max.y));
                let body_rect = Rect::from_min_max(
                    Pos2::new(rail_rect.max.x + 1.0, avail.min.y),
                    avail.max,
                );

                // Paint subtle rail background & vertical separator.
                ui.painter().rect_filled(rail_rect, 3.0, theme::panel_dark());
                ui.painter().line_segment(
                    [
                        Pos2::new(rail_rect.max.x + 0.5, avail.min.y),
                        Pos2::new(rail_rect.max.x + 0.5, avail.max.y),
                    ],
                    Stroke::new(1.0, theme::divider()),
                );

                let mut rail_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(rail_rect.shrink2(Vec2::new(6.0, 6.0))),
                );
                self.draw_nav_rail(&mut rail_ui, &snap);

                let mut body_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(body_rect.shrink2(Vec2::new(10.0, 4.0))),
                );
                match self.section {
                    Section::Addons => {
                        self.draw_addons_tab(&mut body_ui, &snap, host, &mut actions)
                    }
                    Section::Appearance => {
                        self.draw_appearance_tab(&mut body_ui, &snap, &mut actions)
                    }
                    Section::KeymapsSnippets => {
                        self.draw_keymaps_snippets_tab(&mut body_ui, &snap, &mut actions)
                    }
                }
                ui.allocate_rect(avail, Sense::hover());
            });

        self.open = open;
        self.apply_actions(ctx, host, actions)
    }

    fn draw_nav_rail(&mut self, ui: &mut egui::Ui, snap: &AddonsSnapshot) {
        let user_count = snap
            .addons
            .iter()
            .filter(|a| !matches!(a.source, AddonSource::BuiltIn))
            .count();
        let enabled_count = snap
            .addons
            .iter()
            .filter(|a| snap.enabled.get(&a.manifest.id).copied().unwrap_or(true))
            .count();

        let nav_items = [
            (
                Section::Addons,
                "package",
                "Addons",
                format!("{}", snap.addons.len()),
            ),
            (Section::Appearance, "palette", "Appearance", String::new()),
            (
                Section::KeymapsSnippets,
                "keyboard",
                "Keymaps & Snippets",
                String::new(),
            ),
        ];

        ui.spacing_mut().item_spacing.y = 3.0;
        for (sec, icon, label, count) in nav_items {
            let selected = self.section == sec;
            let (rect, resp) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 30.0), Sense::click());
            let fill = if selected {
                theme::select_bg()
            } else if resp.hovered() {
                theme::hover_bg()
            } else {
                Color32::TRANSPARENT
            };
            ui.painter().rect_filled(rect, 4.0, fill);
            if selected {
                let bar = Rect::from_min_size(
                    Pos2::new(rect.min.x, rect.min.y + 5.0),
                    Vec2::new(2.5, rect.height() - 10.0),
                );
                ui.painter().rect_filled(bar, 1.5, theme::select());
            }
            let fg = if selected {
                if theme::appearance() == rustudio_engine::theme::Appearance::Dark {
                    theme::selection_text()
                } else {
                    theme::text()
                }
            } else {
                theme::text()
            };
            let icon_r = Rect::from_center_size(
                Pos2::new(rect.min.x + 16.0, rect.center().y),
                Vec2::splat(14.0),
            );
            ti::paint(ui.painter(), icon_r, icon, fg);
            let text_right = if count.is_empty() {
                rect.max.x - 6.0
            } else {
                rect.max.x - 28.0
            };
            let label_clip = Rect::from_min_max(
                Pos2::new(rect.min.x + 28.0, rect.min.y),
                Pos2::new(text_right.max(rect.min.x + 32.0), rect.max.y),
            );
            ui.painter_at(label_clip).text(
                Pos2::new(rect.min.x + 29.0, rect.center().y),
                Align2::LEFT_CENTER,
                label,
                FontId::proportional(12.5),
                fg,
            );
            if !count.is_empty() {
                ui.painter().text(
                    Pos2::new(rect.max.x - 8.0, rect.center().y),
                    Align2::RIGHT_CENTER,
                    count,
                    FontId::proportional(11.0),
                    theme::text_dim(),
                );
            }
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked() {
                self.section = sec;
            }
        }

        // Bottom summary footer inside nav rail.
        ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
            ui.add_space(4.0);
            if snap.no_addons {
                ui.label(
                    RichText::new("Safe mode (--no-addons)")
                        .small()
                        .color(theme::warn()),
                );
            }
            if !snap.diagnostics.is_empty() {
                ui.label(
                    RichText::new(format!("{} diagnostic(s)", snap.diagnostics.len()))
                        .small()
                        .color(theme::warn()),
                );
            }
            ui.label(
                RichText::new(format!(
                    "{enabled_count} enabled · {user_count} user"
                ))
                .small()
                .color(theme::text_dim()),
            );
            ui.separator();
        });
    }

    // ------------------------------------------------------------------ Tab 1: Addons (Package Manager)

    fn draw_addons_tab(
        &mut self,
        ui: &mut egui::Ui,
        snap: &AddonsSnapshot,
        host: &AddonHost,
        actions: &mut PendingUiActions,
    ) {
        // Header action bar: search + uniform package actions.
        let search_w = (ui.available_width() - 360.0).clamp(130.0, 210.0);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Search installed addons…")
                    .desired_width(search_w),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                #[cfg(not(target_arch = "wasm32"))]
                if ui
                    .button("Open Folder")
                    .on_hover_text("Open the user addons directory")
                    .clicked()
                {
                    actions.open_folder = true;
                }
                if ui
                    .button("Reload")
                    .on_hover_text("Re-scan addons from disk")
                    .clicked()
                {
                    actions.reload = true;
                }
                let busy = self.pending_import.is_some();
                #[cfg(not(target_arch = "wasm32"))]
                if ui
                    .add_enabled(!busy, egui::Button::new("Import Folder…"))
                    .on_hover_text("Copy an addon folder containing addon.toml")
                    .clicked()
                {
                    actions.import_folder = true;
                }
                if ui
                    .add_enabled(!busy, egui::Button::new("Import .rsaddon…"))
                    .on_hover_text("Install a packaged .rsaddon / .zip addon archive")
                    .clicked()
                {
                    actions.import_archive = true;
                }
            });
        });

        ui.add_space(4.0);
        // Compact filter chips row.
        ui.horizontal(|ui| {
            for (f, label) in [
                (AddonFilter::All, "All"),
                (AddonFilter::Enabled, "Enabled"),
                (AddonFilter::User, "User"),
                (AddonFilter::BuiltIn, "Built-in"),
            ] {
                if ui.selectable_label(self.filter == f, RichText::new(label).small()).clicked() {
                    self.filter = f;
                }
            }
        });

        ui.add_space(4.0);
        ui.separator();
        ui.add_space(4.0);

        let q = self.search.trim().to_ascii_lowercase();
        let matches_addon = |addon: &LoadedAddon| -> bool {
            let enabled = snap
                .enabled
                .get(&addon.manifest.id)
                .copied()
                .unwrap_or(addon.default_enabled);
            let is_builtin = matches!(addon.source, AddonSource::BuiltIn);
            let pass_filter = match self.filter {
                AddonFilter::All => true,
                AddonFilter::Enabled => enabled,
                AddonFilter::User => !is_builtin,
                AddonFilter::BuiltIn => is_builtin,
            };
            if !pass_filter {
                return false;
            }
            if q.is_empty() {
                return true;
            }
            let m = &addon.manifest;
            m.name.to_ascii_lowercase().contains(&q)
                || m.id.to_ascii_lowercase().contains(&q)
                || m.description.to_ascii_lowercase().contains(&q)
                || m.author.to_ascii_lowercase().contains(&q)
        };

        let user_addons: Vec<&LoadedAddon> = snap
            .addons
            .iter()
            .filter(|a| !matches!(a.source, AddonSource::BuiltIn) && matches_addon(a))
            .collect();
        let builtin_addons: Vec<&LoadedAddon> = snap
            .addons
            .iter()
            .filter(|a| matches!(a.source, AddonSource::BuiltIn) && matches_addon(a))
            .collect();

        // 2-pane split: Left scrollable list | Right details inspector.
        let avail = ui.available_rect_before_wrap();
        let list_w = (avail.width() * 0.43).clamp(210.0, 290.0);
        let list_rect = Rect::from_min_max(avail.min, Pos2::new(avail.min.x + list_w, avail.max.y));
        let detail_rect = Rect::from_min_max(
            Pos2::new(list_rect.max.x + 10.0, avail.min.y),
            avail.max,
        );

        ui.painter().line_segment(
            [
                Pos2::new(list_rect.max.x + 4.5, avail.min.y),
                Pos2::new(list_rect.max.x + 4.5, avail.max.y),
            ],
            Stroke::new(1.0, theme::divider()),
        );

        let mut list_ui = ui.new_child(egui::UiBuilder::new().max_rect(list_rect));
        egui::ScrollArea::vertical()
            .id_salt("addons_pkg_list")
            .auto_shrink([false, false])
            .show(&mut list_ui, |ui| {
                let mut draw_group = |ui: &mut egui::Ui, heading: &str, items: &[&LoadedAddon]| {
                    if items.is_empty() {
                        return;
                    }
                    ui.label(
                        RichText::new(heading)
                            .small()
                            .strong()
                            .color(theme::text_dim()),
                    );
                    ui.add_space(3.0);
                    for addon in items {
                        let id = &addon.manifest.id;
                        let is_selected = self.selected_addon_id.as_deref() == Some(id.as_str());
                        let is_enabled = snap
                            .enabled
                            .get(id)
                            .copied()
                            .unwrap_or(addon.default_enabled);
                        let is_core = id == DEFAULT_UI_THEME_ID;

                        let bg = if is_selected {
                            theme::select_bg()
                        } else {
                            theme::panel_dark()
                        };
                        let stroke = if is_selected {
                            Stroke::new(1.2, theme::select())
                        } else {
                            Stroke::new(1.0, theme::divider())
                        };
                        let mut toggle_rect = Rect::NOTHING;
                        let frame_resp = egui::Frame::new()
                            .fill(bg)
                            .stroke(stroke)
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let name_col = if is_enabled {
                                        theme::text()
                                    } else {
                                        theme::text_dim()
                                    };
                                    ui.label(
                                        RichText::new(&addon.manifest.name)
                                            .strong()
                                            .size(12.5)
                                            .color(name_col),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        let mut on = is_enabled;
                                        let (tr, changed) = toggle_switch(ui, &mut on, !is_core);
                                        toggle_rect = tr;
                                        if changed {
                                            actions.toggle_addon = Some((id.clone(), on));
                                        }
                                    });
                                });
                                ui.add_space(2.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(4.0, 2.0);
                                    for (pill, col) in contribution_pills(addon) {
                                        draw_pill(ui, pill, col);
                                    }
                                    if addon.manifest.is_programmable() {
                                        match host.runtime_status(id) {
                                            AddonRuntimeStatus::AwaitingPermissions(_) => {
                                                draw_pill(ui, "Review", theme::warn());
                                            }
                                            AddonRuntimeStatus::Error(_) => {
                                                draw_pill(ui, "Error", theme::error());
                                            }
                                            AddonRuntimeStatus::PermissionDenied => {
                                                draw_pill(ui, "Denied", theme::error());
                                            }
                                            _ => {}
                                        }
                                    }
                                });
                            });
                        // Select the card when clicking anywhere outside the toggle switch
                        // (interacting on the whole card rect after Frame::show would steal
                        // pointer clicks from `toggle_switch`).
                        let card_rect = frame_resp.response.rect;
                        let split_x = (toggle_rect.min.x - 4.0).clamp(card_rect.min.x, card_rect.max.x);
                        let left_zone = Rect::from_min_max(card_rect.min, Pos2::new(split_x, card_rect.max.y));
                        let below_toggle = Rect::from_min_max(
                            Pos2::new(split_x, (toggle_rect.max.y + 3.0).clamp(card_rect.min.y, card_rect.max.y)),
                            card_rect.max,
                        );
                        let left_click = ui.interact(
                            left_zone,
                            ui.id().with(("addon_card_l", id)),
                            Sense::click(),
                        );
                        let below_click = ui.interact(
                            below_toggle,
                            ui.id().with(("addon_card_b", id)),
                            Sense::click(),
                        );
                        if left_click.hovered() || below_click.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if left_click.clicked() || below_click.clicked() {
                            self.selected_addon_id = Some(id.clone());
                        }
                        ui.add_space(4.0);
                    }
                    ui.add_space(4.0);
                };

                draw_group(ui, "USER ADDONS", &user_addons);
                draw_group(ui, "BUILT-IN ADDONS", &builtin_addons);

                if user_addons.is_empty() && builtin_addons.is_empty() {
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new("No matching addons.")
                            .italics()
                            .color(theme::text_dim()),
                    );
                }
            });

        // Right pane: Selected addon inspector + global load diagnostics.
        let mut detail_ui = ui.new_child(egui::UiBuilder::new().max_rect(detail_rect));
        egui::ScrollArea::vertical()
            .id_salt("addons_pkg_detail")
            .auto_shrink([false, false])
            .show(&mut detail_ui, |ui| {
                if let Some(addon) = self
                    .selected_addon_id
                    .as_deref()
                    .and_then(|id| snap.addons.iter().find(|a| a.manifest.id == id))
                {
                    let m = &addon.manifest;
                    let is_enabled = snap
                        .enabled
                        .get(&m.id)
                        .copied()
                        .unwrap_or(addon.default_enabled);
                    let is_core = m.id == DEFAULT_UI_THEME_ID;

                    // Title + uniform controls (Enable toggle + Uninstall for user addons).
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&m.name).strong().size(15.5));
                        ui.label(
                            RichText::new(format!("v{}", m.version))
                                .small()
                                .color(theme::text_dim()),
                        );
                        let src_col = match addon.source {
                            AddonSource::BuiltIn => theme::text_dim(),
                            AddonSource::UserDir(_) | AddonSource::Memory(_) => theme::select(),
                            AddonSource::CliDir(_) => theme::warn(),
                        };
                        draw_pill(ui, addon.source.label(), src_col);
                    });
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&m.id)
                                .small()
                                .monospace()
                                .color(theme::text_dim()),
                        );
                        if !m.author.is_empty() {
                            ui.label(
                                RichText::new(format!("· by {}", m.author))
                                    .small()
                                    .color(theme::text_dim()),
                            );
                        }
                    });

                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let mut on = is_enabled;
                        if toggle_switch(ui, &mut on, !is_core).1 {
                            actions.toggle_addon = Some((m.id.clone(), on));
                        }
                        let state_text = if is_core {
                            "Core fallback (always enabled)"
                        } else if is_enabled {
                            "Enabled"
                        } else {
                            "Disabled"
                        };
                        ui.label(RichText::new(state_text).small().color(theme::text_dim()));

                        if addon.source.is_user_removable() {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Uninstall").color(theme::error()),
                                        )
                                        .small(),
                                    )
                                    .clicked()
                                {
                                    actions.uninstall_addon = Some(m.id.clone());
                                }
                            });
                        }
                    });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    if !m.description.is_empty() {
                        ui.label(RichText::new(&m.description).size(12.5));
                        ui.add_space(8.0);
                    }

                    // Programmable Luau runtime status, permissions, commands, panels & logs.
                    if m.is_programmable() {
                        draw_programmable_inspector(ui, addon, is_enabled, host, actions);
                        ui.add_space(8.0);
                    }

                    // Offer a bundle action only when each choice is unambiguous.
                    let parts = [&addon.script_theme_ids, &addon.icon_pack_ids, &addon.font_pack_ids];
                    if addon.ui_theme_ids.len() == 1 && parts.iter().all(|p| p.len() <= 1)
                        && parts.iter().any(|p| !p.is_empty())
                    {
                        if ui.add_enabled(is_enabled, egui::Button::new("Apply full theme"))
                            .on_hover_text("Use this add-on's UI, syntax, icons and fonts where provided. Keep other choices.")
                            .clicked()
                        {
                            actions.pick_ui_theme = addon.ui_theme_ids.first().cloned();
                            actions.pick_script_theme = addon.script_theme_ids.first().cloned();
                            actions.pick_icon_pack = addon.icon_pack_ids.first().cloned();
                            actions.pick_font_pack = addon.font_pack_ids.first().cloned();
                        }
                        ui.add_space(8.0);
                    }

                    ui.label(RichText::new("Contributions").strong().size(12.5));
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(theme::panel_dark())
                        .stroke(Stroke::new(1.0, theme::divider()))
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let mut any = false;
                            let mut row = |ui: &mut egui::Ui, kind: &str, col: Color32, items: Vec<String>| {
                                if items.is_empty() {
                                    return;
                                }
                                any = true;
                                ui.horizontal_wrapped(|ui| {
                                    draw_pill(ui, kind, col);
                                    ui.label(RichText::new(items.join(", ")).small());
                                });
                                ui.add_space(2.0);
                            };

                            let ui_names: Vec<String> = snap
                                .ui_themes
                                .iter()
                                .filter(|t| t.addon_id == m.id)
                                .map(|t| format!("{} ({})", t.theme.name, t.theme.appearance.label()))
                                .collect();
                            row(ui, "UI Theme", theme::select(), ui_names);

                            let st_names: Vec<String> = snap
                                .script_themes
                                .iter()
                                .filter(|t| t.addon_id == m.id)
                                .map(|t| t.theme.name.clone())
                                .collect();
                            row(ui, "Syntax", theme::accent(), st_names);

                            let ip_names: Vec<String> = snap
                                .icon_packs
                                .iter()
                                .filter(|p| p.addon_id == m.id)
                                .map(|p| {
                                    if let Some(src) = p.pack.studio_source {
                                        if p.pack.classes.is_empty() && p.pack.ui.is_empty() {
                                            format!("{} (local Studio {} icons)", p.pack.name, src.label())
                                        } else {
                                            format!(
                                                "{} (Studio {} + {} class, {} UI)",
                                                p.pack.name,
                                                src.label(),
                                                p.pack.classes.len(),
                                                p.pack.ui.len()
                                            )
                                        }
                                    } else {
                                        format!(
                                            "{} ({} class, {} UI)",
                                            p.pack.name,
                                            p.pack.classes.len(),
                                            p.pack.ui.len()
                                        )
                                    }
                                })
                                .collect();
                            row(ui, "Icons", theme::success(), ip_names);

                            let fp_names: Vec<String> = snap
                                .font_packs
                                .iter()
                                .filter(|p| p.addon_id == m.id)
                                .map(|p| format!("{} ({} font face(s))", p.pack.name, p.pack.font_count()))
                                .collect();
                            row(ui, "Font", theme::warn(), fp_names);

                            let km_names: Vec<String> = snap
                                .keymaps
                                .iter()
                                .filter(|k| k.addon_id == m.id)
                                .map(|k| format!("{} ({} binding(s))", k.preset.name, k.preset.bindings.len()))
                                .collect();
                            row(ui, "Keymap", theme::select(), km_names);

                            let sn_names: Vec<String> = snap
                                .snippet_packs
                                .iter()
                                .filter(|p| p.addon_id == m.id)
                                .map(|p| format!("{} ({} snippet(s))", p.pack.name, p.pack.snippets.len()))
                                .collect();
                            row(ui, "Snippets", theme::success(), sn_names);

                            let mut visual_names = Vec::new();
                            if let Some(style) = m.contributes.visuals.parsed_forcefield_style() {
                                visual_names.push(format!("ForceField: {}", style.label()));
                            }
                            row(ui, "Visual Effect", theme::accent(), visual_names);

                            if !any {
                                ui.label(
                                    RichText::new("No declarative contributions declared.")
                                        .small()
                                        .color(theme::text_dim()),
                                );
                            }
                        });

                    ui.add_space(6.0);
                    let visual_only = !m.contributes.visuals.is_empty()
                        && addon.ui_theme_ids.is_empty()
                        && addon.script_theme_ids.is_empty()
                        && addon.icon_pack_ids.is_empty()
                        && addon.font_pack_ids.is_empty()
                        && addon.keymap_ids.is_empty()
                        && addon.snippet_pack_ids.is_empty();
                    let hint = if visual_only {
                        "Toggle this addon on or off above to apply the viewport visual effect immediately."
                    } else {
                        "Configure active themes, packs, and keymaps in the Appearance and Keymaps & Snippets tabs."
                    };
                    ui.label(RichText::new(hint).small().color(theme::text_dim()));

                    ui.add_space(8.0);
                    ui.label(RichText::new("Location").strong().size(12.0));
                    ui.label(
                        RichText::new(source_detail(&addon.source))
                            .small()
                            .monospace()
                            .color(theme::text_dim()),
                    );
                }

                // Diagnostics section (always reachable when non-empty).
                if !snap.diagnostics.is_empty() {
                    ui.add_space(12.0);
                    ui.separator();
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!("Load Diagnostics ({})", snap.diagnostics.len()))
                            .strong()
                            .color(theme::warn()),
                    );
                    ui.add_space(4.0);
                    for diag in &snap.diagnostics {
                        let (tag, col) = match diag.level {
                            DiagnosticLevel::Warning => ("WARN", theme::warn()),
                            DiagnosticLevel::Error => ("ERROR", theme::error()),
                        };
                        egui::Frame::new()
                            .fill(theme::panel_dark())
                            .stroke(Stroke::new(1.0, theme::divider()))
                            .corner_radius(CornerRadius::same(3))
                            .inner_margin(Margin::symmetric(8, 5))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new(tag).small().strong().color(col));
                                    ui.label(
                                        RichText::new(&diag.source)
                                            .small()
                                            .monospace()
                                            .color(theme::text_dim()),
                                    );
                                });
                                ui.label(RichText::new(&diag.message).small());
                            });
                        ui.add_space(3.0);
                    }
                }

                // Footer path note.
                ui.add_space(10.0);
                #[cfg(not(target_arch = "wasm32"))]
                ui.label(
                    RichText::new(format!("Addons folder: {}", snap.addons_dir.display()))
                        .small()
                        .monospace()
                        .color(theme::text_dim()),
                );
                #[cfg(target_arch = "wasm32")]
                ui.label(
                    RichText::new(
                        "Imported .rsaddon archives are saved in browser storage and hydrated at boot.",
                    )
                    .small()
                    .color(theme::text_dim()),
                );
            });

        ui.allocate_rect(avail, Sense::hover());
    }

    // ------------------------------------------------------------------ Tab 2: Appearance

    fn draw_appearance_tab(
        &mut self,
        ui: &mut egui::Ui,
        snap: &AddonsSnapshot,
        actions: &mut PendingUiActions,
    ) {
        let viewport_w = ui.available_width();
        egui::ScrollArea::vertical()
            .id_salt("addons_appearance_tab")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // Reserve scrollbar gutter so right-aligned controls and cards never clip.
                let content_w = (viewport_w - 14.0).max(320.0);
                ui.set_width(content_w);
                ui.set_max_width(content_w);

                // --- 1. UI Theme (rich multi-surface preview cards) ---
                ui.horizontal(|ui| {
                    ui.set_width(content_w);
                    ui.vertical(|ui| {
                        ui.label(RichText::new("UI Theme").strong().size(14.0));
                        ui.label(
                            RichText::new(
                                "Choose the color palette for RusTudio's panels, menus, and toolbars. Applies immediately.",
                            )
                            .small()
                            .color(theme::text_dim()),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let accent = theme::accent();
                        let btn = egui::Button::new(
                            RichText::new("Customize Theme…")
                                .small()
                                .strong()
                                .color(theme::text_on(accent)),
                        )
                        .fill(accent);
                        if ui
                            .add(btn)
                            .on_hover_text("Customize colors and layout live, or create a new theme")
                            .clicked()
                        {
                            actions.open_theme_customizer = Some(None);
                        }
                    });
                });
                ui.add_space(6.0);

                let enabled_themes: Vec<_> = snap
                    .ui_themes
                    .iter()
                    .filter(|e| snap.enabled.get(&e.addon_id).copied().unwrap_or(true))
                    .collect();
                let gap = 10.0;
                let cols = if content_w >= 540.0 {
                    3
                } else if content_w >= 350.0 {
                    2
                } else {
                    1
                };
                let card_w = ((content_w - gap * (cols - 1) as f32) / cols as f32)
                    .floor()
                    .max(150.0);
                for (row_idx, chunk) in enabled_themes.chunks(cols).enumerate() {
                    if row_idx > 0 {
                        ui.add_space(gap);
                    }
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for entry in chunk {
                            let active = entry.theme.id == snap.active_ui_theme_id;
                            if draw_ui_theme_card(
                                ui,
                                &entry.theme,
                                entry.source.label(),
                                active,
                                card_w,
                            ) && !active
                            {
                                actions.pick_ui_theme = Some(entry.theme.id.clone());
                            }
                        }
                    });
                }

                ui.add_space(14.0);
                ui.separator();
                ui.add_space(10.0);

                let combo_w = 200.0_f32.min((content_w * 0.36).max(140.0));
                let header_left_w = (content_w - combo_w - 14.0).max(160.0);

                // --- 2. Script Syntax Theme + Live Luau Preview ---
                ui.horizontal(|ui| {
                    ui.set_width(content_w);
                    ui.vertical(|ui| {
                        ui.set_width(header_left_w);
                        ui.set_max_width(header_left_w);
                        ui.label(RichText::new("Script Syntax Theme").strong().size(14.0));
                        ui.label(
                            RichText::new(
                                "Colors tokens, gutter, guides, and autocomplete in the Script Editor.",
                            )
                            .small()
                            .color(theme::text_dim()),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let choices = super::script_theme_choices();
                        let cur_label = choices
                            .iter()
                            .find(|(id, _)| *id == snap.active_script_theme_id)
                            .map(|(_, l)| l.clone())
                            .unwrap_or_else(|| snap.active_script_theme_id.clone());
                        egui::ComboBox::from_id_salt("appearance_script_theme_combo")
                            .width(combo_w)
                            .selected_text(cur_label)
                            .show_ui(ui, |ui| {
                                for (id, label) in &choices {
                                    let sel = *id == snap.active_script_theme_id;
                                    if ui.selectable_label(sel, label).clicked() && !sel {
                                        actions.pick_script_theme = Some(id.clone());
                                    }
                                }
                            });
                    });
                });
                ui.add_space(6.0);
                draw_script_theme_preview(ui, content_w);

                ui.add_space(14.0);
                ui.separator();
                ui.add_space(10.0);

                // --- 3. Icon Pack + Live Sample Strip ---
                ui.horizontal(|ui| {
                    ui.set_width(content_w);
                    ui.vertical(|ui| {
                        ui.set_width(header_left_w);
                        ui.set_max_width(header_left_w);
                        ui.label(RichText::new("Icon Pack").strong().size(14.0));
                        ui.label(
                            RichText::new(
                                "Overrides Explorer class glyphs/bitmaps and UI icons (unmapped icons fall back to Tabler).",
                            )
                            .small()
                            .color(theme::text_dim()),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let choices = super::icon_pack_choices();
                        let cur_label = choices
                            .iter()
                            .find(|(id, _)| *id == snap.active_icon_pack_id)
                            .map(|(_, l)| l.clone())
                            .unwrap_or_else(|| snap.active_icon_pack_id.clone());
                        egui::ComboBox::from_id_salt("appearance_icon_pack_combo")
                            .width(combo_w)
                            .selected_text(cur_label)
                            .show_ui(ui, |ui| {
                                for (id, label) in &choices {
                                    let sel = *id == snap.active_icon_pack_id;
                                    if ui.selectable_label(sel, label).clicked() && !sel {
                                        actions.pick_icon_pack = Some(id.clone());
                                    }
                                }
                            });
                    });
                });
                ui.add_space(6.0);
                draw_icon_pack_preview(ui, content_w);
                if let Some(src) = super::active_studio_icon_source() {
                    if !super::studio_icons::studio_source_available(src) {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!(
                                "Local Roblox Studio {} icon files were not found on this machine — showing bundled Tabler fallback icons.",
                                src.label()
                            ))
                            .small()
                            .color(theme::warn()),
                        );
                    }
                }

                ui.add_space(14.0);
                ui.separator();
                ui.add_space(10.0);

                // --- 4. Font Pack + Live Specimen ---
                ui.horizontal(|ui| {
                    ui.set_width(content_w);
                    ui.vertical(|ui| {
                        ui.set_width(header_left_w);
                        ui.set_max_width(header_left_w);
                        ui.label(RichText::new("Font Pack").strong().size(14.0));
                        ui.label(
                            RichText::new(
                                "Hot-swaps UI and Script Editor fonts at runtime while preserving fallback glyphs.",
                            )
                            .small()
                            .color(theme::text_dim()),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let choices = super::font_pack_choices();
                        let cur_label = choices
                            .iter()
                            .find(|(id, _)| *id == snap.active_font_pack_id)
                            .map(|(_, l)| l.clone())
                            .unwrap_or_else(|| snap.active_font_pack_id.clone());
                        egui::ComboBox::from_id_salt("appearance_font_pack_combo")
                            .width(combo_w)
                            .selected_text(cur_label)
                            .show_ui(ui, |ui| {
                                for (id, label) in &choices {
                                    let sel = *id == snap.active_font_pack_id;
                                    if ui.selectable_label(sel, label).clicked() && !sel {
                                        actions.pick_font_pack = Some(id.clone());
                                    }
                                }
                            });
                    });
                });
                ui.add_space(6.0);
                draw_font_specimen(ui, content_w);
                ui.add_space(12.0);
            });
    }

    // ------------------------------------------------------------------ Tab 3: Keymaps & Snippets

    fn draw_keymaps_snippets_tab(
        &mut self,
        ui: &mut egui::Ui,
        snap: &AddonsSnapshot,
        actions: &mut PendingUiActions,
    ) {
        let viewport_w = ui.available_width();
        egui::ScrollArea::vertical()
            .id_salt("addons_keymaps_snippets_tab")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let content_w = (viewport_w - 14.0).max(320.0);
                ui.set_width(content_w);
                ui.set_max_width(content_w);
                let combo_w = 200.0_f32.min((content_w * 0.36).max(140.0));
                let header_left_w = (content_w - combo_w - 14.0).max(160.0);

                // --- Keymap Preset section ---
                ui.horizontal(|ui| {
                    ui.set_width(content_w);
                    ui.vertical(|ui| {
                        ui.set_width(header_left_w);
                        ui.set_max_width(header_left_w);
                        ui.label(RichText::new("Keymap Preset").strong().size(14.0));
                        ui.label(
                            RichText::new(
                                "Precedence: Customize Shortcuts overrides > Active Keymap Preset > Built-in Defaults.",
                            )
                            .small()
                            .color(theme::text_dim()),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let choices = super::keymap_choices();
                        let cur_label = choices
                            .iter()
                            .find(|(id, _)| *id == snap.active_keymap_id)
                            .map(|(_, l)| l.clone())
                            .unwrap_or_else(|| snap.active_keymap_id.clone());
                        egui::ComboBox::from_id_salt("keymaps_preset_combo")
                            .width(combo_w)
                            .selected_text(cur_label)
                            .show_ui(ui, |ui| {
                                for (id, label) in &choices {
                                    let sel = *id == snap.active_keymap_id;
                                    if ui.selectable_label(sel, label).clicked() && !sel {
                                        actions.pick_keymap = Some(id.clone());
                                    }
                                }
                            });
                    });
                });

                ui.add_space(6.0);
                let box_inner_w = (content_w - 20.0).max(200.0);
                egui::Frame::new()
                    .fill(theme::panel_dark())
                    .stroke(Stroke::new(1.0, theme::divider()))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(box_inner_w);
                        ui.set_max_width(box_inner_w);
                        if snap.active_keymap_id == rs::DEFAULT_KEYMAP {
                            ui.label(
                                RichText::new(
                                    "Using RusTudio's built-in defaults (workspace, menus, and Script Editor). Fine-tune individual keys in File > Customize Shortcuts.",
                                )
                                .small()
                                .color(theme::text_dim()),
                            );
                        } else if let Some(km) = snap
                            .keymaps
                            .iter()
                            .find(|k| k.preset.id == snap.active_keymap_id)
                        {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&km.preset.name).strong());
                                draw_pill(
                                    ui,
                                    &format!("{} binding(s)", km.preset.bindings.len()),
                                    theme::select(),
                                );
                            });
                            if !km.preset.description.is_empty() {
                                ui.label(
                                    RichText::new(&km.preset.description)
                                        .small()
                                        .color(theme::text_dim()),
                                );
                            }
                            ui.add_space(6.0);
                            egui::Grid::new("active_keymap_preview_grid")
                                .num_columns(2)
                                .spacing([16.0, 3.0])
                                .striped(true)
                                .show(ui, |ui| {
                                    ui.label(RichText::new("Action").small().strong().color(theme::text_dim()));
                                    ui.label(RichText::new("Preset Shortcut").small().strong().color(theme::text_dim()));
                                    ui.end_row();
                                    for (action_id, keys) in km.preset.bindings.iter().take(16) {
                                        let display_name = crate::shortcuts::lookup_builtin(action_id)
                                            .map(|a| a.name)
                                            .unwrap_or(action_id.as_str());
                                        ui.label(RichText::new(display_name).small());
                                        let key_text = if keys.is_empty() {
                                            "(unbound)".to_string()
                                        } else {
                                            keys.join(", ")
                                        };
                                        ui.label(
                                            RichText::new(key_text)
                                                .small()
                                                .monospace()
                                                .color(theme::select()),
                                        );
                                        ui.end_row();
                                    }
                                });
                            if km.preset.bindings.len() > 16 {
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(format!(
                                        "…and {} more binding(s). View or override any key in File > Customize Shortcuts.",
                                        km.preset.bindings.len() - 16
                                    ))
                                    .small()
                                    .color(theme::text_dim()),
                                );
                            }
                        }
                    });

                ui.add_space(14.0);
                ui.separator();
                ui.add_space(10.0);

                // --- Active Snippets browser ---
                let snippets = super::active_snippets();
                ui.horizontal(|ui| {
                    ui.set_width(content_w);
                    ui.label(
                        RichText::new(format!("Active Snippets ({})", snippets.len()))
                            .strong()
                            .size(14.0),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.snippet_search)
                                .hint_text("Filter prefixes or descriptions…")
                                .desired_width(combo_w),
                        );
                    });
                });
                ui.label(
                    RichText::new(
                        "Type a prefix in the Script Editor and accept with Tab/Enter; use Tab / Shift+Tab to step through placeholders and Esc to exit.",
                    )
                    .small()
                    .color(theme::text_dim()),
                );
                ui.add_space(6.0);

                if snippets.is_empty() {
                    egui::Frame::new()
                        .fill(theme::panel_dark())
                        .stroke(Stroke::new(1.0, theme::divider()))
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            let w = (content_w - 24.0).max(200.0);
                            ui.set_width(w);
                            ui.set_max_width(w);
                            ui.label(
                                RichText::new("No snippet packs are currently enabled.")
                                    .color(theme::text_dim()),
                            );
                            ui.label(
                                RichText::new(
                                    "Enable \"Core Luau Snippets\" (or import a snippet pack) in the Addons tab to activate code snippets.",
                                )
                                .small()
                                .color(theme::text_dim()),
                            );
                        });
                } else {
                    let sq = self.snippet_search.trim().to_ascii_lowercase();
                    let mut shown = 0usize;
                    for snip in &snippets {
                        if !sq.is_empty()
                            && !snip.prefix.to_ascii_lowercase().contains(&sq)
                            && !snip.name.to_ascii_lowercase().contains(&sq)
                            && !snip.description.to_ascii_lowercase().contains(&sq)
                        {
                            continue;
                        }
                        shown += 1;
                        egui::Frame::new()
                            .fill(theme::panel_dark())
                            .stroke(Stroke::new(1.0, theme::divider()))
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                ui.set_width(box_inner_w);
                                ui.set_max_width(box_inner_w);
                                ui.horizontal(|ui| {
                                    draw_pill(ui, "sn", theme::success());
                                    ui.label(
                                        RichText::new(&snip.prefix)
                                            .strong()
                                            .monospace()
                                            .color(theme::select()),
                                    );
                                    ui.label(RichText::new(&snip.name).strong().size(12.0));
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(&snip.addon_name)
                                                .small()
                                                .color(theme::text_dim()),
                                        );
                                    });
                                });
                                if !snip.description.is_empty() && snip.description != snip.name {
                                    ui.label(
                                        RichText::new(&snip.description)
                                            .small()
                                            .color(theme::text_dim()),
                                    );
                                }
                                let preview = snip.body.replace('\t', "  ");
                                ui.label(
                                    RichText::new(preview)
                                        .small()
                                        .monospace()
                                        .color(theme::text()),
                                );
                            });
                        ui.add_space(4.0);
                    }
                    if shown == 0 {
                        ui.label(
                            RichText::new("No matching snippets.")
                                .italics()
                                .color(theme::text_dim()),
                        );
                    }
                }
                ui.add_space(8.0);
            });
    }

    // ------------------------------------------------------------------ Action execution & async import

    fn apply_actions(
        &mut self,
        ctx: &egui::Context,
        host: &mut AddonHost,
        actions: PendingUiActions,
    ) -> ManageAddonsRequests {
        let mut reqs = ManageAddonsRequests::default();
        if actions.clear_status {
            self.status = None;
        }
        if let Some((addon_id, caps)) = actions.allow_permissions {
            permissions::allow_addon(&addon_id, &caps);
            ctx.request_repaint();
        }
        if let Some((addon_id, caps)) = actions.deny_permissions {
            permissions::deny_addon(&addon_id, &caps);
            ctx.request_repaint();
        }
        if let Some(addon_id) = actions.revoke_permissions {
            permissions::revoke_addon(&addon_id);
            ctx.request_repaint();
        }
        if let Some(addon_id) = actions.reload_runtime_addon {
            host.reload_addon(&addon_id);
            ctx.request_repaint();
        }
        if let Some(panel_id) = actions.open_addon_panel {
            reqs.open_panels.push(panel_id);
        }
        if let Some(cmd_id) = actions.run_addon_command {
            reqs.run_commands.push(cmd_id);
        }
        if let Some(target) = actions.open_theme_customizer {
            reqs.open_theme_customizer = Some(target);
        }
        if let Some((addon_id, on)) = actions.toggle_addon {
            if super::set_addon_enabled(&addon_id, on) {
                ctx.request_repaint();
            }
        }
        if let Some(addon_id) = actions.uninstall_addon {
            match super::uninstall_addon(&addon_id) {
                Ok(()) => {
                    ctx.request_repaint();
                }
                Err(e) => self.status = Some((true, e)),
            }
        }
        if let Some(theme_id) = actions.pick_ui_theme {
            if super::select_ui_theme(&theme_id) {
                ctx.request_repaint();
            }
        }
        if let Some(theme_id) = actions.pick_script_theme {
            if super::select_script_theme(&theme_id) {
                ctx.request_repaint();
            }
        }
        if let Some(pack_id) = actions.pick_icon_pack {
            if super::select_icon_pack(&pack_id) {
                ctx.request_repaint();
            }
        }
        if let Some(pack_id) = actions.pick_font_pack {
            if super::select_font_pack(&pack_id) {
                ctx.request_repaint();
            }
        }
        if let Some(km_id) = actions.pick_keymap {
            if super::select_keymap(&km_id) {
                ctx.request_repaint();
            }
        }
        if actions.reload {
            let _ = super::reload();
            ctx.request_repaint();
        }
        #[cfg(not(target_arch = "wasm32"))]
        if actions.open_folder {
            if let Err(e) = super::open_addons_folder() {
                self.status = Some((true, e));
            }
        }
        if actions.import_archive {
            self.start_import_archive(ctx);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if actions.import_folder {
            self.start_import_folder(ctx);
        }
        reqs
    }

    fn poll_import(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.pending_import.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok(Some(Ok(name))) => {
                self.pending_import = None;
                self.status = Some((false, format!("Installed addon: {name}")));
                ctx.request_repaint();
            }
            Ok(Some(Err(err))) => {
                self.pending_import = None;
                self.status = Some((true, format!("Import failed: {err}")));
                ctx.request_repaint();
            }
            Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                self.pending_import = None;
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn start_import_archive(&mut self, ctx: &egui::Context) {
        if self.pending_import.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx_c = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("addon-import-archive".into())
            .spawn(move || {
                let dlg = rfd::AsyncFileDialog::new()
                    .set_title("Import RusTudio Addon (.rsaddon)")
                    .add_filter("RusTudio Addon", &["rsaddon", "zip"]);
                let res = pollster::block_on(dlg.pick_file())
                    .map(|h| super::import_addon_from_path(h.path()));
                let _ = tx.send(res);
                ctx_c.request_repaint();
            });
        self.pending_import = Some(rx);
    }

    #[cfg(target_arch = "wasm32")]
    fn start_import_archive(&mut self, ctx: &egui::Context) {
        if self.pending_import.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx_c = ctx.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let dlg = rfd::AsyncFileDialog::new()
                .set_title("Import RusTudio Addon (.rsaddon)")
                .add_filter("RusTudio Addon", &["rsaddon", "zip"]);
            let res = match dlg.pick_file().await {
                Some(h) => {
                    let name = h.file_name();
                    let bytes = h.read().await;
                    Some(super::import_rsaddon_bytes(&name, &bytes))
                }
                None => None,
            };
            let _ = tx.send(res);
            ctx_c.request_repaint();
        });
        self.pending_import = Some(rx);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn start_import_folder(&mut self, ctx: &egui::Context) {
        if self.pending_import.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx_c = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("addon-import-folder".into())
            .spawn(move || {
                let dlg = rfd::AsyncFileDialog::new().set_title("Import Addon Folder");
                let res = pollster::block_on(dlg.pick_folder())
                    .map(|h| super::import_addon_from_path(h.path()));
                let _ = tx.send(res);
                ctx_c.request_repaint();
            });
        self.pending_import = Some(rx);
    }
}

#[derive(Default)]
struct PendingUiActions {
    clear_status: bool,
    toggle_addon: Option<(String, bool)>,
    uninstall_addon: Option<String>,
    pick_ui_theme: Option<String>,
    pick_script_theme: Option<String>,
    pick_icon_pack: Option<String>,
    pick_font_pack: Option<String>,
    pick_keymap: Option<String>,
    reload: bool,
    #[cfg(not(target_arch = "wasm32"))]
    open_folder: bool,
    import_archive: bool,
    #[cfg(not(target_arch = "wasm32"))]
    import_folder: bool,
    allow_permissions: Option<(String, BTreeSet<Capability>)>,
    deny_permissions: Option<(String, BTreeSet<Capability>)>,
    revoke_permissions: Option<String>,
    reload_runtime_addon: Option<String>,
    open_addon_panel: Option<String>,
    run_addon_command: Option<String>,
    open_theme_customizer: Option<Option<String>>,
}

// ------------------------------------------------------------------ Shared polished widgets

/// Crisp rounded pill toggle switch used uniformly on every addon row & detail view.
/// Returns `(allocated_rect, changed)`.
fn toggle_switch(ui: &mut egui::Ui, on: &mut bool, enabled: bool) -> (Rect, bool) {
    let size = Vec2::new(32.0, 17.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    let mut changed = false;
    if enabled && resp.clicked() {
        *on = !*on;
        changed = true;
    }
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    } else if !enabled {
        resp.on_hover_text("Core fallback addon (always enabled)");
    }
    let track_bg = if *on {
        if enabled {
            theme::select()
        } else {
            theme::select().gamma_multiply(0.5)
        }
    } else {
        theme::panel_alt()
    };
    let radius = rect.height() * 0.5;
    ui.painter().rect_filled(rect, radius, track_bg);
    ui.painter().rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, if *on { track_bg } else { theme::divider() }),
        StrokeKind::Inside,
    );
    let knob_r = radius - 2.5;
    let cx = if *on {
        rect.max.x - radius
    } else {
        rect.min.x + radius
    };
    let knob_col = if *on {
        theme::text_on(track_bg)
    } else {
        theme::text_dim()
    };
    ui.painter()
        .circle_filled(Pos2::new(cx, rect.center().y), knob_r, knob_col);
    (rect, changed)
}

fn draw_pill(ui: &mut egui::Ui, label: &str, tint: Color32) {
    let font = FontId::proportional(10.5);
    let tw = ui
        .fonts_mut(|f| f.layout_no_wrap(label.to_string(), font.clone(), tint).size().x);
    let (r, _) = ui.allocate_exact_size(Vec2::new(tw + 10.0, 16.0), Sense::hover());
    ui.painter()
        .rect_filled(r, 3.0, tint.gamma_multiply(0.18));
    ui.painter().rect_stroke(
        r,
        3.0,
        Stroke::new(0.75, tint.gamma_multiply(0.45)),
        StrokeKind::Inside,
    );
    ui.painter()
        .text(r.center(), Align2::CENTER_CENTER, label, font, tint);
}

fn contribution_pills(addon: &LoadedAddon) -> Vec<(&'static str, Color32)> {
    let mut out = Vec::new();
    if !addon.ui_theme_ids.is_empty() {
        out.push(("UI Theme", theme::select()));
    }
    if !addon.script_theme_ids.is_empty() {
        out.push(("Syntax", theme::accent()));
    }
    if !addon.icon_pack_ids.is_empty() {
        out.push(("Icons", theme::success()));
    }
    if !addon.font_pack_ids.is_empty() {
        out.push(("Font", theme::warn()));
    }
    if !addon.keymap_ids.is_empty() {
        out.push(("Keymap", theme::select()));
    }
    if !addon.snippet_pack_ids.is_empty() {
        out.push(("Snippets", theme::success()));
    }
    if !addon.manifest.contributes.visuals.is_empty() {
        out.push(("Visual Effect", theme::accent()));
    }
    if addon.manifest.is_programmable() {
        out.push(("Luau", theme::accent()));
    }
    out
}

fn draw_programmable_inspector(
    ui: &mut egui::Ui,
    addon: &LoadedAddon,
    is_enabled: bool,
    host: &AddonHost,
    actions: &mut PendingUiActions,
) {
    let m = &addon.manifest;
    let status = host.runtime_status(&m.id);
    let is_builtin = matches!(addon.source, AddonSource::BuiltIn);
    let (requested_caps, _) = m.permissions.parse_capabilities();
    let perm_status = permissions::check_addon(&m.id, is_builtin, &requested_caps);

    ui.horizontal(|ui| {
        ui.label(RichText::new("Programmable Runtime").strong().size(12.5));
        let (badge, col) = match &status {
            AddonRuntimeStatus::Running => ("Running", theme::success()),
            AddonRuntimeStatus::AwaitingPermissions(_) => ("Review Permissions", theme::warn()),
            AddonRuntimeStatus::PermissionDenied => ("Denied", theme::error()),
            AddonRuntimeStatus::Error(_) => ("Error", theme::error()),
            AddonRuntimeStatus::Inactive => ("Inactive", theme::text_dim()),
        };
        draw_pill(ui, badge, col);
        if is_enabled {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("Reload VM").clicked() {
                    actions.reload_runtime_addon = Some(m.id.clone());
                }
            });
        }
    });
    ui.add_space(4.0);

    // Inline Permission Review card when awaiting user approval.
    if is_enabled {
        if let PermissionStatus::NeedsReview {
            requested,
            newly_added,
        } = &perm_status
        {
            let prompt = PendingPermissionPrompt {
                addon_id: m.id.clone(),
                addon_name: m.name.clone(),
                version: m.version.clone(),
                author: m.author.clone(),
                source_label: addon.source.label().to_string(),
                requested: requested.clone(),
                newly_added: newly_added.clone(),
            };
            if let Some(decision) = permissions::draw_permission_review_card(ui, &prompt) {
                match decision {
                    PromptDecision::Allow => {
                        actions.allow_permissions = Some((m.id.clone(), requested.clone()));
                    }
                    PromptDecision::Deny => {
                        actions.deny_permissions = Some((m.id.clone(), requested.clone()));
                    }
                    PromptDecision::Dismiss => {}
                }
            }
            ui.add_space(6.0);
        }
    }

    // Error banner if the VM failed during load / activate / render.
    if let AddonRuntimeStatus::Error(err) = &status {
        egui::Frame::new()
            .fill(theme::error().gamma_multiply(0.14))
            .stroke(Stroke::new(1.0, theme::error().gamma_multiply(0.55)))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Runtime Error").small().strong().color(theme::error()));
                ui.label(RichText::new(err).small().monospace());
            });
        ui.add_space(6.0);
    }

    // Permissions summary & Allow/Revoke controls for user addons.
    if !requested_caps.is_empty() && !matches!(perm_status, PermissionStatus::NeedsReview { .. }) {
        egui::Frame::new()
            .fill(theme::panel_dark())
            .stroke(Stroke::new(1.0, theme::divider()))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(Margin::symmetric(10, 7))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Permissions").small().strong());
                    if is_builtin {
                        ui.label(
                            RichText::new("(Built-in · trusted)")
                                .small()
                                .color(theme::text_dim()),
                        );
                    } else {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            match &perm_status {
                                PermissionStatus::Granted(_) => {
                                    if ui.small_button("Revoke").clicked() {
                                        actions.revoke_permissions = Some(m.id.clone());
                                    }
                                }
                                PermissionStatus::Denied { requested } => {
                                    if ui.small_button("Allow").clicked() {
                                        actions.allow_permissions =
                                            Some((m.id.clone(), requested.clone()));
                                    }
                                }
                                PermissionStatus::NeedsReview { .. } => {}
                            }
                        });
                    }
                });
                ui.add_space(3.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(4.0, 3.0);
                    let tint = match perm_status {
                        PermissionStatus::Granted(_) => theme::success(),
                        PermissionStatus::Denied { .. } => theme::error(),
                        PermissionStatus::NeedsReview { .. } => theme::warn(),
                    };
                    for cap in &requested_caps {
                        draw_pill(ui, cap.id(), tint);
                    }
                });
            });
        ui.add_space(6.0);
    }

    // Registered commands & dockable panels for this addon.
    let cmds = host.commands_for_addon(&m.id);
    let panels = host.panels_for_addon(&m.id);
    if !cmds.is_empty() || !panels.is_empty() {
        egui::Frame::new()
            .fill(theme::panel_dark())
            .stroke(Stroke::new(1.0, theme::divider()))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(Margin::symmetric(10, 7))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if !panels.is_empty() {
                    ui.label(RichText::new("Registered Panels").small().strong());
                    ui.add_space(2.0);
                    for p in &panels {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&p.title).small());
                            ui.label(
                                RichText::new(&p.full_id)
                                    .small()
                                    .monospace()
                                    .color(theme::text_dim()),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("Open").clicked() {
                                    actions.open_addon_panel = Some(p.full_id.clone());
                                }
                            });
                        });
                    }
                    if !cmds.is_empty() {
                        ui.add_space(4.0);
                        ui.separator();
                        ui.add_space(4.0);
                    }
                }
                if !cmds.is_empty() {
                    ui.label(RichText::new("Registered Commands").small().strong());
                    ui.add_space(2.0);
                    for c in &cmds {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&c.title).small());
                            if !c.shortcut.is_empty() {
                                ui.label(
                                    RichText::new(&c.shortcut)
                                        .small()
                                        .monospace()
                                        .color(theme::text_dim()),
                                );
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("Run").clicked() {
                                    actions.run_addon_command = Some(c.full_id.clone());
                                }
                            });
                        });
                    }
                }
            });
        ui.add_space(6.0);
    }

    // Recent addon log ring buffer.
    let logs = host.addon_logs(&m.id);
    if !logs.is_empty() {
        ui.collapsing(format!("Runtime Output ({})", logs.len()), |ui| {
            egui::Frame::new()
                .fill(theme::panel_dark())
                .stroke(Stroke::new(1.0, theme::divider()))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for entry in logs.iter().rev().take(20).rev() {
                        let col = if entry.is_warn {
                            theme::warn()
                        } else {
                            theme::text_dim()
                        };
                        ui.label(RichText::new(&entry.message).small().monospace().color(col));
                    }
                });
        });
    }
}

/// Multi-surface UI theme preview card (mini menu bar, sidebar, canvas, accent pill, selection).
fn draw_ui_theme_card(
    ui: &mut egui::Ui,
    t: &UiTheme,
    source_label: &str,
    active: bool,
    card_w: f32,
) -> bool {
    let inner_w = (card_w - 16.0).max(120.0);
    let fill = if active {
        theme::select_bg().gamma_multiply(0.55)
    } else {
        theme::panel_dark()
    };
    let stroke = if active {
        Stroke::new(1.5, theme::select())
    } else {
        Stroke::new(1.0, theme::divider())
    };
    let resp = egui::Frame::new()
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            // Explicitly use a vertical layout because callers place cards inside `ui.horizontal`.
            ui.vertical(|ui| {
                ui.set_width(inner_w);
                ui.set_max_width(inner_w);
                ui.spacing_mut().item_spacing.y = 0.0;

                // Miniature multi-surface Studio mockup preview
                let (preview_r, _) =
                    ui.allocate_exact_size(Vec2::new(inner_w, 64.0), Sense::hover());
                let p = ui.painter();
                let c_bg = rgba_to_color32(t.bg);
                let c_menu = rgba_to_color32(t.menu_bar);
                let c_panel = rgba_to_color32(t.panel);
                let c_panel_dark = rgba_to_color32(t.panel_dark);
                let c_div = rgba_to_color32(t.divider);
                let c_accent = rgba_to_color32(t.accent);
                let c_sel_bg = rgba_to_color32(t.select_bg);
                let c_text = rgba_to_color32(t.text);
                let c_dim = rgba_to_color32(t.text_dim);

                p.rect_filled(preview_r, 4.0, c_bg);
                // Top menu bar
                let bar_r = Rect::from_min_size(preview_r.min, Vec2::new(preview_r.width(), 12.0));
                p.rect_filled(bar_r, CornerRadius { nw: 4, ne: 4, sw: 0, se: 0 }, c_menu);
                // Accent pill on menu bar
                p.rect_filled(
                    Rect::from_min_size(bar_r.min + Vec2::new(6.0, 3.5), Vec2::new(18.0, 5.0)),
                    2.0,
                    c_accent,
                );
                // Left sidebar panel
                let side_w = preview_r.width() * 0.34;
                let side_r = Rect::from_min_max(
                    Pos2::new(preview_r.min.x, bar_r.max.y),
                    Pos2::new(preview_r.min.x + side_w, preview_r.max.y),
                );
                p.rect_filled(side_r, CornerRadius { nw: 0, ne: 0, sw: 4, se: 0 }, c_panel_dark);
                // Selection row inside sidebar
                let sel_r = Rect::from_min_size(
                    side_r.min + Vec2::new(4.0, 14.0),
                    Vec2::new((side_w - 8.0).max(8.0), 10.0),
                );
                p.rect_filled(sel_r, 2.0, c_sel_bg);
                // Text bars inside sidebar
                p.rect_filled(
                    Rect::from_min_size(
                        side_r.min + Vec2::new(6.0, 6.0),
                        Vec2::new((side_w - 18.0).max(6.0), 3.0),
                    ),
                    1.0,
                    c_dim,
                );
                p.rect_filled(
                    Rect::from_min_size(
                        sel_r.min + Vec2::new(3.0, 3.5),
                        Vec2::new((side_w - 18.0).max(6.0), 3.0),
                    ),
                    1.0,
                    c_text,
                );
                p.rect_filled(
                    Rect::from_min_size(
                        side_r.min + Vec2::new(6.0, 29.0),
                        Vec2::new((side_w - 22.0).max(6.0), 3.0),
                    ),
                    1.0,
                    c_dim,
                );
                // Main workspace card inside right pane
                let main_r = Rect::from_min_max(
                    Pos2::new(side_r.max.x + 6.0, bar_r.max.y + 6.0),
                    preview_r.max - Vec2::new(6.0, 6.0),
                );
                p.rect_filled(main_r, 3.0, c_panel);
                p.rect_stroke(main_r, 3.0, Stroke::new(1.0, c_div), StrokeKind::Inside);
                p.rect_filled(
                    Rect::from_min_size(
                        main_r.min + Vec2::new(6.0, 7.0),
                        Vec2::new(main_r.width() * 0.55, 3.5),
                    ),
                    1.0,
                    c_text,
                );
                p.rect_filled(
                    Rect::from_min_size(
                        main_r.min + Vec2::new(6.0, 15.0),
                        Vec2::new(main_r.width() * 0.72, 3.0),
                    ),
                    1.0,
                    c_dim,
                );
                p.rect_filled(
                    Rect::from_min_size(main_r.min + Vec2::new(6.0, 24.0), Vec2::new(26.0, 7.0)),
                    2.0,
                    c_accent,
                );
                // Outer border of preview
                p.rect_stroke(preview_r, 4.0, Stroke::new(1.0, c_div), StrokeKind::Inside);

                ui.add_space(7.0);
                // Title row: left-aligned name (truncated if needed) + right-aligned Active badge
                let (title_row_r, _) =
                    ui.allocate_exact_size(Vec2::new(inner_w, 18.0), Sense::hover());
                let badge_reserve = if active {
                    let pill_font = FontId::proportional(10.5);
                    let tw = ui.fonts_mut(|f| {
                        f.layout_no_wrap("Active".to_string(), pill_font.clone(), theme::select())
                            .size()
                            .x
                    });
                    let pill_w = tw + 10.0;
                    let pill_r = Rect::from_min_size(
                        Pos2::new(title_row_r.max.x - pill_w, title_row_r.center().y - 8.0),
                        Vec2::new(pill_w, 16.0),
                    );
                    let tint = theme::select();
                    ui.painter()
                        .rect_filled(pill_r, 3.0, tint.gamma_multiply(0.18));
                    ui.painter().rect_stroke(
                        pill_r,
                        3.0,
                        Stroke::new(0.75, tint.gamma_multiply(0.45)),
                        StrokeKind::Inside,
                    );
                    ui.painter().text(
                        pill_r.center(),
                        Align2::CENTER_CENTER,
                        "Active",
                        pill_font,
                        tint,
                    );
                    pill_w + 6.0
                } else {
                    0.0
                };
                let name_clip = Rect::from_min_max(
                    title_row_r.min,
                    Pos2::new(
                        (title_row_r.max.x - badge_reserve).max(title_row_r.min.x + 24.0),
                        title_row_r.max.y,
                    ),
                );
                ui.painter_at(name_clip).text(
                    Pos2::new(title_row_r.min.x, title_row_r.center().y),
                    Align2::LEFT_CENTER,
                    &t.name,
                    FontId::new(12.5, FontFamily::Name("bold".into())),
                    theme::text(),
                );

                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("{} · {}", t.appearance.label(), source_label))
                            .small()
                            .color(theme::text_dim()),
                    )
                    .truncate(),
                );
            });
        })
        .response
        .interact(Sense::click());

    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

const PREVIEW_LUAU: &str = "\
-- Live syntax preview
export type PlayerInfo = { name: string, score: number }
local function greet(self, info: PlayerInfo): boolean
    local msg = \"Hello, \\n\" .. info.name
    self:Log(msg, 42, true)
    return info.score >= 100
end";

fn draw_script_theme_preview(ui: &mut egui::Ui, content_w: f32) {
    let resolved = crate::script_editor::ResolvedScriptTheme::active();

    let font = FontId::monospace(11.5);
    let job = crate::script_editor::highlight_with_theme(
        PREVIEW_LUAU,
        &[],
        None,
        &[],
        None,
        font.clone(),
        &resolved,
    );
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    let row_h = ui.fonts_mut(|f| f.row_height(&font));
    let lines = PREVIEW_LUAU.lines().count();
    let total_h = (galley.size().y + 12.0).max(lines as f32 * row_h + 12.0);
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(content_w, total_h), Sense::hover());

    let p = ui.painter();
    p.rect_filled(rect, 4.0, resolved.background);
    let gutter_w = 30.0;
    let gutter_r = Rect::from_min_max(rect.min, Pos2::new(rect.min.x + gutter_w, rect.max.y));
    p.rect_filled(
        gutter_r,
        CornerRadius { nw: 4, ne: 0, sw: 4, se: 0 },
        resolved.gutter_bg,
    );
    // Highlight line 4 as the sample active line.
    let active_line_idx = 3usize;
    let active_y = rect.min.y + 6.0 + active_line_idx as f32 * row_h;
    p.rect_filled(
        Rect::from_min_max(
            Pos2::new(gutter_r.max.x, active_y),
            Pos2::new(rect.max.x - 1.0, active_y + row_h),
        ),
        0.0,
        resolved.decor.active_line_bg,
    );
    for idx in 0..lines {
        let fg = if idx == active_line_idx {
            resolved.gutter_active_fg
        } else {
            resolved.gutter_fg
        };
        p.text(
            Pos2::new(gutter_r.max.x - 6.0, rect.min.y + 6.0 + idx as f32 * row_h),
            Align2::RIGHT_TOP,
            format!("{}", idx + 1),
            font.clone(),
            fg,
        );
    }
    p.with_clip_rect(Rect::from_min_max(
        Pos2::new(gutter_r.max.x + 2.0, rect.min.y),
        rect.max - Vec2::new(4.0, 0.0),
    ))
    .galley(
        Pos2::new(gutter_r.max.x + 8.0, rect.min.y + 6.0),
        galley,
        theme::text(),
    );
    p.rect_stroke(rect, 4.0, Stroke::new(1.0, theme::divider()), StrokeKind::Inside);
}

fn draw_icon_pack_preview(ui: &mut egui::Ui, content_w: f32) {
    const SAMPLE_CLASSES: &[&str] = &[
        "Workspace",
        "Part",
        "Model",
        "Folder",
        "Script",
        "LocalScript",
        "ModuleScript",
        "Humanoid",
        "PointLight",
        "Sound",
    ];
    let inner_w = (content_w - 20.0).max(200.0);
    egui::Frame::new()
        .fill(theme::panel_dark())
        .stroke(Stroke::new(1.0, theme::divider()))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(inner_w);
            ui.set_max_width(inner_w);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(12.0, 6.0);
                for &cls in SAMPLE_CLASSES {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        crate::icons::class_icon(ui, cls, 16.0);
                        ui.label(RichText::new(cls).small().color(theme::text_dim()));
                    });
                }
            });
        });
}

fn draw_font_specimen(ui: &mut egui::Ui, content_w: f32) {
    let inner_w = (content_w - 20.0).max(200.0);
    egui::Frame::new()
        .fill(theme::panel_dark())
        .stroke(Stroke::new(1.0, theme::divider()))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(inner_w);
            ui.set_max_width(inner_w);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                ui.label(
                    RichText::new("UI Regular · The quick brown fox")
                        .font(FontId::new(12.5, FontFamily::Proportional)),
                );
                ui.label(
                    RichText::new("UI Bold · Workspace Explorer")
                        .font(FontId::new(12.5, FontFamily::Name("bold".into()))),
                );
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Code Mono · local speed = Vector3.new(0, 16, 0)")
                        .font(FontId::new(12.0, FontFamily::Monospace))
                        .color(theme::text_dim()),
                );
            });
        });
}
