//! Interactive live Theme Customizer modal (`File > Customize Theme…`,
//! `Manage Addons > Appearance > Customize Theme…`, and `Studio Settings`).
//!
//! Lets users tweak both the **UI Theme** and **Script Editor** syntax/chrome
//! theme live — either in one click via Quick Palette / Match UI Surfaces or
//! token-by-token — and save the result as a first-class user theme addon
//! (`custom.<slug>`) that works across Desktop and Web.

use std::collections::HashMap;

use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Pos2, Rect, RichText, Sense,
    Stroke, StrokeKind, Vec2,
};
use rustudio_addons::{
    AddonSource, Appearance, Rgba, STUDIO_SETTINGS_SCRIPT_THEME_ID, ScriptTheme, TokenStyle,
    UiTheme, contrast_ratio,
};
use rustudio_engine::{theme, ti};

use super::rgba_to_color32;

const QUICK_ACCENTS: &[(&str, [u8; 3])] = &[
    ("Studio Blue", [51, 95, 255]),
    ("Sky", [14, 165, 233]),
    ("Cyan", [6, 182, 212]),
    ("Emerald", [16, 185, 129]),
    ("Amber", [245, 158, 11]),
    ("Orange", [249, 115, 22]),
    ("Rose", [244, 63, 94]),
    ("Pink", [236, 72, 153]),
    ("Violet", [139, 92, 246]),
    ("Crimson", [220, 38, 38]),
];

const LUAU_PREVIEW_SNIPPET: &str = "\
-- Live Luau syntax preview
local Players = game:GetService(\"Players\")
type Stats = { score: number, alive: boolean }

function greet(name: string, count: number): string
    return `Hello, {name}! #{count}\\n`
end";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum CustomizerTab {
    #[default]
    Ui,
    Script,
}

pub struct ThemeCustomizerDialog {
    pub open: bool,
    initialized: bool,
    active_tab: CustomizerTab,
    draft: UiTheme,
    baseline: UiTheme,
    base_preset_id: String,
    script_draft: ScriptTheme,
    script_baseline: ScriptTheme,
    script_base_preset_id: String,
    /// Whether the Script Editor theme has been customized (or existed on the
    /// user addon being edited) and should be bundled into the saved addon.
    script_customized: bool,
    /// When editing an existing user-installed theme addon, holds its addon ID
    /// so "Update Theme" writes in place. `None` when starting from a built-in.
    editing_addon_id: Option<String>,
    /// In-progress hex text edits keyed by token key so typing is smooth.
    hex_edits: HashMap<&'static str, String>,
    status: Option<(bool, String)>,
    dirty: bool,
}

impl Default for ThemeCustomizerDialog {
    fn default() -> Self {
        let base = UiTheme::base_dark();
        let script_base = ScriptTheme::base_dark();
        Self {
            open: false,
            initialized: false,
            active_tab: CustomizerTab::Ui,
            base_preset_id: base.id.clone(),
            baseline: base.clone(),
            draft: base,
            script_base_preset_id: STUDIO_SETTINGS_SCRIPT_THEME_ID.to_string(),
            script_baseline: script_base.clone(),
            script_draft: script_base,
            script_customized: false,
            editing_addon_id: None,
            hex_edits: HashMap::new(),
            status: None,
            dirty: false,
        }
    }
}

impl ThemeCustomizerDialog {
    /// Opens the customizer seeded from the currently active UI & Script themes.
    pub fn open_for_active(&mut self) {
        let (theme_data, source, addon_id) = super::active_ui_theme_entry();
        self.load_seed(theme_data, source, addon_id);
        self.open = true;
    }

    /// Opens the customizer seeded from a specific UI theme ID (falling back to active).
    pub fn open_for_theme_id(&mut self, theme_id: &str) {
        if let Some((theme_data, source, addon_id)) = super::ui_theme_entry(theme_id) {
            self.load_seed(theme_data, source, addon_id);
            self.open = true;
        } else {
            self.open_for_active();
        }
    }

    fn load_seed(&mut self, mut seed: UiTheme, source: AddonSource, addon_id: String) {
        let is_user = !matches!(source, AddonSource::BuiltIn);
        self.base_preset_id = seed.id.clone();

        // If editing an existing user addon that already bundles a script theme,
        // seed from that companion script theme; otherwise seed from the active one.
        let companion_script = if is_user {
            super::script_theme_by_id(&addon_id)
        } else {
            None
        };
        let (script_seed, script_preset_id, has_companion) = match companion_script {
            Some(st) => {
                let id = st.id.clone();
                (st, id, true)
            }
            None => {
                let (st, id) = super::active_script_theme_seed(seed.appearance);
                (st, id, false)
            }
        };

        if is_user && super::can_update_theme(&addon_id) {
            self.editing_addon_id = Some(addon_id);
        } else {
            self.editing_addon_id = None;
            seed.name = format!("Custom {}", seed.name);
        }
        self.baseline = seed.clone();
        self.draft = seed;
        self.script_baseline = script_seed.clone();
        self.script_draft = script_seed;
        self.script_base_preset_id = script_preset_id;
        self.script_customized = has_companion;
        self.hex_edits.clear();
        self.status = None;
        self.dirty = false;
        self.initialized = true;
    }

    fn switch_base_preset(&mut self, theme_id: &str) {
        if let Some((mut preset, _source, _addon_id)) = super::ui_theme_entry(theme_id) {
            self.base_preset_id = preset.id.clone();
            let keep_name = !self.draft.name.trim().is_empty()
                && (self.editing_addon_id.is_some() || self.draft.name != self.baseline.name);
            if keep_name {
                preset.name = self.draft.name.clone();
            } else {
                preset.name = format!("Custom {}", preset.name);
            }
            self.baseline = preset.clone();
            self.draft = preset;
            self.hex_edits.clear();
            self.dirty = true;
            super::preview_ui_theme(&self.draft);
        }
    }

    fn switch_script_preset(&mut self, theme_id: &str) {
        let preset = if theme_id == STUDIO_SETTINGS_SCRIPT_THEME_ID {
            match self.draft.appearance {
                Appearance::Dark => ScriptTheme::base_dark(),
                Appearance::Light => ScriptTheme::base_light(),
            }
        } else if let Some(st) = super::script_theme_by_id(theme_id) {
            st
        } else {
            return;
        };
        self.script_base_preset_id = theme_id.to_string();
        self.script_baseline = preset.clone();
        self.script_draft = preset;
        self.hex_edits.clear();
        self.script_customized = true;
        self.dirty = true;
        super::preview_script_theme(&self.script_draft);
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        if !self.initialized {
            self.open_for_active();
        }

        let mut open = self.open;
        let mut ui_changed = false;
        let mut script_changed = false;
        let mut save_overwrite: Option<bool> = None;
        let mut cancel_requested = false;
        let mut reset_requested = false;
        let mut copy_toml_requested = false;
        let mut switch_preset: Option<String> = None;
        let mut switch_script_preset: Option<String> = None;

        let screen = ctx.content_rect();
        let max_w = (screen.width() - 24.0).max(320.0);
        let max_h = (screen.height() - 32.0).max(300.0);
        let default_w = max_w.clamp(430.0_f32.min(max_w), 488.0_f32.min(max_w));
        let default_h = max_h.clamp(540.0_f32.min(max_h), 700.0_f32.min(max_h));
        let default_pos = Pos2::new(
            (screen.max.x - default_w - 20.0).max(screen.min.x + 8.0),
            (screen.center().y - default_h * 0.5).max(screen.min.y + 8.0),
        );

        egui::Window::new("Customize Theme")
            .id(egui::Id::new("theme_customizer_modal"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_pos(default_pos)
            .default_size(Vec2::new(default_w, default_h))
            .min_size(Vec2::new(370.0_f32.min(max_w), 400.0_f32.min(max_h)))
            .show(ctx, |ui| {
                // --- Status banner ---
                if let Some((is_err, msg)) = &self.status.clone() {
                    let bg = if *is_err {
                        theme::error().gamma_multiply(0.18)
                    } else {
                        theme::success().gamma_multiply(0.18)
                    };
                    let fg = if *is_err { theme::error() } else { theme::success() };
                    egui::Frame::new()
                        .fill(bg)
                        .stroke(Stroke::new(1.0, fg.gamma_multiply(0.55)))
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(Margin::symmetric(8, 5))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(msg).small().color(theme::text()));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .add(egui::Button::new(RichText::new("Dismiss").small()).frame(false))
                                        .clicked()
                                    {
                                        self.status = None;
                                    }
                                });
                            });
                        });
                    ui.add_space(6.0);
                }

                // --- Top Header: Name + Tab Switcher ---
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Name").small().strong().color(theme::text_dim()));
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.draft.name)
                            .hint_text("My Custom Theme")
                            .desired_width((ui.available_width() - 4.0).max(120.0)),
                    );
                    if resp.changed() {
                        self.dirty = true;
                    }
                });
                ui.add_space(5.0);

                // Segmented tab bar: UI Theme | Script Editor
                ui.horizontal(|ui| {
                    let is_ui = self.active_tab == CustomizerTab::Ui;
                    let is_script = self.active_tab == CustomizerTab::Script;
                    if ui
                        .selectable_label(is_ui, RichText::new("UI Theme").strong())
                        .clicked()
                        && !is_ui
                    {
                        self.active_tab = CustomizerTab::Ui;
                        self.hex_edits.clear();
                    }
                    let script_label = if self.script_customized {
                        "Script Editor ●"
                    } else {
                        "Script Editor"
                    };
                    if ui
                        .selectable_label(is_script, RichText::new(script_label).strong())
                        .clicked()
                        && !is_script
                    {
                        self.active_tab = CustomizerTab::Script;
                        self.hex_edits.clear();
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let is_light = self.draft.appearance == Appearance::Light;
                        if ui.selectable_label(is_light, "Light").clicked() && !is_light {
                            self.draft.appearance = Appearance::Light;
                            self.script_draft.appearance = Appearance::Light;
                            ui_changed = true;
                        }
                        if ui.selectable_label(!is_light, "Dark").clicked() && is_light {
                            self.draft.appearance = Appearance::Dark;
                            self.script_draft.appearance = Appearance::Dark;
                            ui_changed = true;
                        }
                    });
                });

                ui.add_space(4.0);

                // Per-tab Base Preset row + Live Preview
                match self.active_tab {
                    CustomizerTab::Ui => {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Base").small().strong().color(theme::text_dim()));
                            let choices = super::ui_theme_choices();
                            let cur_label = choices
                                .iter()
                                .find(|(id, _, _)| *id == self.base_preset_id)
                                .map(|(_, name, _)| name.clone())
                                .unwrap_or_else(|| self.base_preset_id.clone());
                            egui::ComboBox::from_id_salt("theme_customizer_base_preset")
                                .width(200.0)
                                .selected_text(cur_label)
                                .show_ui(ui, |ui| {
                                    for (id, name, app) in &choices {
                                        let selected = *id == self.base_preset_id;
                                        let label = format!("{name} ({})", app.label());
                                        if ui.selectable_label(selected, label).clicked() && !selected {
                                            switch_preset = Some(id.clone());
                                        }
                                    }
                                });
                        });
                        ui.add_space(5.0);
                        draw_mini_preview(ui, &self.draft);
                    }
                    CustomizerTab::Script => {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Base").small().strong().color(theme::text_dim()));
                            let choices = super::script_theme_choices();
                            let cur_label = choices
                                .iter()
                                .find(|(id, _)| *id == self.script_base_preset_id)
                                .map(|(_, label)| label.clone())
                                .unwrap_or_else(|| self.script_base_preset_id.clone());
                            egui::ComboBox::from_id_salt("theme_customizer_script_preset")
                                .width(195.0)
                                .selected_text(cur_label)
                                .show_ui(ui, |ui| {
                                    for (id, label) in &choices {
                                        let selected = *id == self.script_base_preset_id;
                                        if ui.selectable_label(selected, label).clicked() && !selected {
                                            switch_script_preset = Some(id.clone());
                                        }
                                    }
                                });

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .small_button("Match UI Surfaces")
                                    .on_hover_text(
                                        "Sync editor background, gutter, selection, and autocomplete surfaces from your UI Theme",
                                    )
                                    .clicked()
                                {
                                    sync_script_chrome_from_ui(&mut self.script_draft, &self.draft);
                                    self.hex_edits.clear();
                                    script_changed = true;
                                }
                            });
                        });
                        ui.add_space(5.0);
                        draw_script_preview(ui, &self.script_draft);
                    }
                }

                ui.add_space(6.0);
                ui.separator();

                // Reserve space at bottom for the fixed footer bar.
                let footer_h = 34.0;
                let scroll_h = (ui.available_height() - footer_h - 6.0).max(120.0);

                egui::ScrollArea::vertical()
                    .id_salt(("theme_customizer_scroll", self.active_tab as u8))
                    .max_height(scroll_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let content_w = (ui.available_width() - 12.0).max(260.0);
                        ui.set_width(content_w);
                        ui.add_space(4.0);

                        match self.active_tab {
                            CustomizerTab::Ui => {
                                if self.draw_ui_tab_body(ui) {
                                    ui_changed = true;
                                }
                            }
                            CustomizerTab::Script => {
                                if self.draw_script_tab_body(ui) {
                                    script_changed = true;
                                }
                            }
                        }
                        ui.add_space(6.0);
                    });

                ui.separator();
                ui.add_space(4.0);

                // --- Footer Bar ---
                ui.horizontal(|ui| {
                    let save_label = if self.editing_addon_id.is_some() {
                        "Update Theme"
                    } else {
                        "Save Theme"
                    };
                    let accent = theme::accent();
                    let save_btn = egui::Button::new(
                        RichText::new(save_label).strong().color(theme::text_on(accent)),
                    )
                    .fill(accent);
                    if ui.add(save_btn).clicked() {
                        save_overwrite = Some(self.editing_addon_id.is_some());
                    }

                    if self.editing_addon_id.is_some()
                        && ui
                            .button("Save Copy")
                            .on_hover_text("Save as a new separate custom theme")
                            .clicked()
                    {
                        save_overwrite = Some(false);
                    }

                    let copy_tip = match self.active_tab {
                        CustomizerTab::Ui => "Copy the UI theme TOML definition to the clipboard",
                        CustomizerTab::Script => "Copy the Script Editor theme TOML definition to the clipboard",
                    };
                    if ui.button("Copy TOML").on_hover_text(copy_tip).clicked() {
                        copy_toml_requested = true;
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Cancel").clicked() {
                            cancel_requested = true;
                        }
                        if ui
                            .add_enabled(self.dirty, egui::Button::new("Reset"))
                            .on_hover_text("Revert unsaved tweaks back to the starting preset")
                            .clicked()
                        {
                            reset_requested = true;
                        }
                    });
                });
            });

        // Apply deferred actions outside window closure.
        if let Some(preset_id) = switch_preset {
            self.switch_base_preset(&preset_id);
            ctx.request_repaint();
        } else if ui_changed {
            self.dirty = true;
            super::preview_ui_theme(&self.draft);
            ctx.request_repaint();
        }

        if let Some(preset_id) = switch_script_preset {
            self.switch_script_preset(&preset_id);
            ctx.request_repaint();
        } else if script_changed {
            self.script_customized = true;
            self.dirty = true;
            super::preview_script_theme(&self.script_draft);
            ctx.request_repaint();
        }

        if copy_toml_requested {
            match self.active_tab {
                CustomizerTab::Ui => {
                    ctx.copy_text(self.draft.to_toml());
                    self.status = Some((false, "Copied UI theme TOML to clipboard.".into()));
                }
                CustomizerTab::Script => {
                    ctx.copy_text(self.script_draft.to_toml());
                    self.status = Some((false, "Copied Script Editor theme TOML to clipboard.".into()));
                }
            }
        }

        if reset_requested {
            match self.active_tab {
                CustomizerTab::Ui => {
                    self.draft = self.baseline.clone();
                    super::preview_ui_theme(&self.draft);
                }
                CustomizerTab::Script => {
                    self.script_draft = self.script_baseline.clone();
                    super::preview_script_theme(&self.script_draft);
                }
            }
            self.hex_edits.clear();
            self.dirty = self.draft != self.baseline || self.script_draft != self.script_baseline;
            self.status = Some((false, "Reset current tab changes to starting preset.".into()));
            ctx.request_repaint();
        }

        if let Some(overwrite) = save_overwrite {
            let target_id = if overwrite {
                self.editing_addon_id.as_deref()
            } else {
                None
            };
            let script_opt = self.script_customized.then_some(&self.script_draft);
            match super::save_custom_ui_theme(&self.draft, script_opt, target_id) {
                Ok((addon_id, theme_id)) => {
                    self.draft.id = theme_id.clone();
                    self.baseline = self.draft.clone();
                    self.base_preset_id = theme_id.clone();
                    if self.script_customized {
                        self.script_draft.id = theme_id.clone();
                        self.script_draft.name = self.draft.name.trim().to_string();
                        self.script_baseline = self.script_draft.clone();
                        self.script_base_preset_id = theme_id;
                    }
                    self.editing_addon_id = Some(addon_id);
                    self.dirty = false;
                    let scope = if self.script_customized {
                        "UI & Script Editor theme"
                    } else {
                        "UI theme"
                    };
                    self.status = Some((
                        false,
                        format!("Saved and activated {scope} \"{}\".", self.draft.name.trim()),
                    ));
                    ctx.request_repaint();
                }
                Err(err) => {
                    self.status = Some((true, err));
                }
            }
        }

        if cancel_requested || !open {
            if self.dirty {
                super::restore_active_ui_theme();
                ctx.request_repaint();
            }
            self.open = false;
            self.initialized = false;
        } else {
            self.open = open;
        }
    }

    // ------------------------------------------------------------------ Tab 1: UI Theme

    fn draw_ui_tab_body(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;

        ui.collapsing("Surface finishes", |ui| {
            changed |= edit_finishes(ui, &mut self.draft);
        });
        if self.draw_quick_palette(ui) {
            changed = true;
        }

        ui.add_space(8.0);
        egui::CollapsingHeader::new(RichText::new("Surfaces & Chrome").strong())
            .id_salt("tc_sec_surfaces")
            .default_open(true)
            .show(ui, |ui| {
                if self.ui_color_row(ui, "bg", "Window Background", "Outer viewport & dock background", |t| &mut t.bg, |t| t.bg) { changed = true; }
                if self.ui_color_row(ui, "panel", "Panel Surface", "Main panel & modal background", |t| &mut t.panel, |t| t.panel) { changed = true; }
                if self.ui_color_row(ui, "panel_dark", "Panel Header / Recessed", "Section headers, rails, and recessed wells", |t| &mut t.panel_dark, |t| t.panel_dark) { changed = true; }
                if self.ui_color_row(ui, "panel_alt", "Input & Button Fill", "Text fields, buttons, and secondary surfaces", |t| &mut t.panel_alt, |t| t.panel_alt) { changed = true; }
                if self.ui_color_row(ui, "menu_bar", "Menu & Toolbar", "Top menu bar and ribbon chrome", |t| &mut t.menu_bar, |t| t.menu_bar) { changed = true; }
                if self.ui_color_row(ui, "active_tab", "Active Tab / Toggled", "Selected dock tab and pressed toolbar buttons", |t| &mut t.active_tab, |t| t.active_tab) { changed = true; }
                if self.ui_color_row(ui, "faint_bg", "Striped Row Fill", "Alternating table and tree rows", |t| &mut t.faint_bg, |t| t.faint_bg) { changed = true; }
                if self.ui_color_row(ui, "hover_bg", "Hover Highlight", "Hovered rows, tabs, and menu items", |t| &mut t.hover_bg, |t| t.hover_bg) { changed = true; }
                if self.ui_color_row(ui, "divider", "Borders & Dividers", "Panel borders, strokes, and separators", |t| &mut t.divider, |t| t.divider) { changed = true; }
            });

        egui::CollapsingHeader::new(RichText::new("Text & Accents").strong())
            .id_salt("tc_sec_text_accents")
            .default_open(true)
            .show(ui, |ui| {
                if self.ui_color_row(ui, "text", "Primary Text", "Main UI text, icons, and Output prints", |t| &mut t.text, |t| t.text) { changed = true; }
                if self.ui_color_row(ui, "text_dim", "Secondary Text", "Hints, captions, and subtle icons", |t| &mut t.text_dim, |t| t.text_dim) { changed = true; }
                if self.ui_color_row(ui, "accent", "Primary Accent", "Primary action buttons and highlights", |t| &mut t.accent, |t| t.accent) { changed = true; }
                if self.ui_color_row(ui, "on_accent", "Text on Accent", "Text/icons painted over accent fills", |t| &mut t.on_accent, |t| t.on_accent) { changed = true; }
                if self.ui_color_row(ui, "select", "Selection Accent", "Focus rings, toggles, and active indicators", |t| &mut t.select, |t| t.select) { changed = true; }
                if self.ui_color_row(ui, "select_bg", "Selection Fill", "Selected Explorer rows and list items", |t| &mut t.select_bg, |t| t.select_bg) { changed = true; }
                if self.ui_color_row(ui, "selection_text", "Selection Text", "Text inside selected rows", |t| &mut t.selection_text, |t| t.selection_text) { changed = true; }
                if self.ui_color_row(ui, "hover_3d", "3D Hover Outline", "Viewport hover highlight color", |t| &mut t.hover_3d, |t| t.hover_3d) { changed = true; }
            });

        egui::CollapsingHeader::new(RichText::new("Status & Semantic").strong())
            .id_salt("tc_sec_semantic")
            .default_open(false)
            .show(ui, |ui| {
                if self.ui_color_row(ui, "info", "Info", "Output info lines and informational status", |t| &mut t.info, |t| t.info) { changed = true; }
                if self.ui_color_row(ui, "success", "Success", "Saved indicators and positive status", |t| &mut t.success, |t| t.success) { changed = true; }
                if self.ui_color_row(ui, "warn", "Warning", "Output warnings, script squiggles, and caution badges", |t| &mut t.warn, |t| t.warn) { changed = true; }
                if self.ui_color_row(ui, "error", "Error", "Output errors, script squiggles, and destructive actions", |t| &mut t.error, |t| t.error) { changed = true; }
            });

        egui::CollapsingHeader::new(RichText::new("Toasts").strong())
            .id_salt("tc_sec_toasts")
            .default_open(false)
            .show(ui, |ui| {
                if self.ui_color_row(ui, "toast_bg", "Toast Background", "Floating notification background", |t| &mut t.toast_bg, |t| t.toast_bg) { changed = true; }
                if self.ui_color_row(ui, "toast_text", "Toast Text", "Floating notification text", |t| &mut t.toast_text, |t| t.toast_text) { changed = true; }
                if self.ui_color_row(ui, "toast_action", "Toast Action", "Notification link/action color", |t| &mut t.toast_action, |t| t.toast_action) { changed = true; }
                if self.ui_color_row(ui, "toast_border", "Toast Border", "Notification outline color", |t| &mut t.toast_border, |t| t.toast_border) { changed = true; }
            });

        egui::CollapsingHeader::new(RichText::new("Device Simulator").strong())
            .id_salt("tc_sec_device")
            .default_open(false)
            .show(ui, |ui| {
                if self.ui_color_row(ui, "device_bar_bg", "Simulator Bar", "Top device bar background", |t| &mut t.device_bar_bg, |t| t.device_bar_bg) { changed = true; }
                if self.ui_color_row(ui, "device_pill_bg", "Device Pill", "Device selector pill fill", |t| &mut t.device_pill_bg, |t| t.device_pill_bg) { changed = true; }
                if self.ui_color_row(ui, "device_pill_open_bg", "Open Pill Fill", "Open device selector pill fill", |t| &mut t.device_pill_open_bg, |t| t.device_pill_open_bg) { changed = true; }
                if self.ui_color_row(ui, "device_chip_bg", "Size Chip", "Resolution chip background", |t| &mut t.device_chip_bg, |t| t.device_chip_bg) { changed = true; }
                if self.ui_color_row(ui, "device_frame_body", "Frame Body", "Device bezel black body", |t| &mut t.device_frame_body, |t| t.device_frame_body) { changed = true; }
                if self.ui_color_row(ui, "device_frame_body_grey", "Frame Body (Grey)", "Device bezel dark grey body", |t| &mut t.device_frame_body_grey, |t| t.device_frame_body_grey) { changed = true; }
                if self.ui_color_row(ui, "device_side_button", "Side Button", "Hardware side button color", |t| &mut t.device_side_button, |t| t.device_side_button) { changed = true; }
                if self.ui_color_row(ui, "device_bezel_feature", "Bezel Feature", "Camera/speaker notch details", |t| &mut t.device_bezel_feature, |t| t.device_bezel_feature) { changed = true; }
            });

        egui::CollapsingHeader::new(RichText::new("Layout & Shape").strong())
            .id_salt("tc_sec_metrics")
            .default_open(false)
            .show(ui, |ui| {
                if self.draw_metrics(ui) {
                    changed = true;
                }
            });

        changed
    }

    // ------------------------------------------------------------------ Tab 2: Script Editor

    fn draw_script_tab_body(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;

        egui::CollapsingHeader::new(RichText::new("Syntax Tokens").strong())
            .id_salt("tc_sc_tokens")
            .default_open(true)
            .show(ui, |ui| {
                if self.token_row(ui, "st_plain", "Plain Text", "Identifiers and default code text", |s| &mut s.tokens.plain, |s| s.tokens.plain) { changed = true; }
                if self.token_row(ui, "st_keyword", "Keywords", "local, function, if, then, return, end", |s| &mut s.tokens.keyword, |s| s.tokens.keyword) { changed = true; }
                if self.token_row(ui, "st_bool_nil", "Booleans & nil", "true, false, nil", |s| &mut s.tokens.bool_nil, |s| s.tokens.bool_nil) { changed = true; }
                if self.token_row(ui, "st_type_kw", "Type Keywords", "type, export, typeof", |s| &mut s.tokens.type_keyword, |s| s.tokens.type_keyword) { changed = true; }
                if self.token_row(ui, "st_type_ann", "Type Annotations", "string, number, boolean, custom types", |s| &mut s.tokens.type_annotation, |s| s.tokens.type_annotation) { changed = true; }
                if self.token_row(ui, "st_global", "Globals", "game, workspace, script, math, task", |s| &mut s.tokens.global, |s| s.tokens.global) { changed = true; }
                if self.token_row(ui, "st_fn_call", "Function Calls", "Function declarations and calls", |s| &mut s.tokens.function_call, |s| s.tokens.function_call) { changed = true; }
                if self.token_row(ui, "st_method", "Method Calls", "Colon method calls like :GetService()", |s| &mut s.tokens.method_call, |s| s.tokens.method_call) { changed = true; }
                if self.token_row(ui, "st_prop", "Properties", "Dot-accessed fields and properties", |s| &mut s.tokens.property, |s| s.tokens.property) { changed = true; }
                if self.token_row(ui, "st_self", "self", "The self parameter", |s| &mut s.tokens.self_var, |s| s.tokens.self_var) { changed = true; }
                if self.token_row(ui, "st_string", "Strings", "Quoted and interpolated strings", |s| &mut s.tokens.string, |s| s.tokens.string) { changed = true; }
                if self.token_row(ui, "st_str_esc", "String Escapes", "Escape sequences like \\n and \\t", |s| &mut s.tokens.string_escape, |s| s.tokens.string_escape) { changed = true; }
                if self.token_row(ui, "st_number", "Numbers", "Numeric literals", |s| &mut s.tokens.number, |s| s.tokens.number) { changed = true; }
                if self.token_row(ui, "st_comment", "Comments", "Line and block comments", |s| &mut s.tokens.comment, |s| s.tokens.comment) { changed = true; }
                if self.token_row(ui, "st_operator", "Operators", "+, -, ==, ~=, .., ::", |s| &mut s.tokens.operator, |s| s.tokens.operator) { changed = true; }
                if self.token_row(ui, "st_bracket", "Brackets", "(), {}, []", |s| &mut s.tokens.bracket, |s| s.tokens.bracket) { changed = true; }
            });

        egui::CollapsingHeader::new(RichText::new("Editor Surface & Chrome").strong())
            .id_salt("tc_sc_chrome")
            .default_open(true)
            .show(ui, |ui| {
                if self.script_color_row(ui, "sc_bg", "Editor Background", "Main code canvas background", |s| &mut s.chrome.background, |s| s.chrome.background) { changed = true; }
                if self.script_color_row(ui, "sc_gbg", "Gutter Background", "Line number gutter background", |s| &mut s.chrome.gutter_bg, |s| s.chrome.gutter_bg) { changed = true; }
                if self.script_color_row(ui, "sc_gfg", "Line Numbers", "Inactive line number text", |s| &mut s.chrome.gutter_fg, |s| s.chrome.gutter_fg) { changed = true; }
                if self.script_color_row(ui, "sc_gact", "Active Line Number", "Current line number text", |s| &mut s.chrome.gutter_active_fg, |s| s.chrome.gutter_active_fg) { changed = true; }
                if self.script_color_row(ui, "sc_line", "Active Line Fill", "Highlight behind the cursor line", |s| &mut s.chrome.active_line_bg, |s| s.chrome.active_line_bg) { changed = true; }
                if self.script_color_row(ui, "sc_ind", "Indent Guide", "Vertical indentation guides", |s| &mut s.chrome.indent_guide, |s| s.chrome.indent_guide) { changed = true; }
                if self.script_color_row(ui, "sc_inda", "Active Indent Guide", "Current scope indentation guide", |s| &mut s.chrome.indent_guide_active, |s| s.chrome.indent_guide_active) { changed = true; }
                if self.script_color_row(ui, "sc_brk", "Bracket Match", "Matching bracket highlight", |s| &mut s.chrome.bracket_match_bg, |s| s.chrome.bracket_match_bg) { changed = true; }
                if self.script_color_row(ui, "sc_find", "Search Match", "Find-in-script match highlight", |s| &mut s.chrome.search_match_bg, |s| s.chrome.search_match_bg) { changed = true; }
                if self.script_color_row(ui, "sc_finda", "Active Search Match", "Current selected search match", |s| &mut s.chrome.search_active_bg, |s| s.chrome.search_active_bg) { changed = true; }
                if self.script_color_row(ui, "sc_derr", "Error Highlight", "Background tint on error spans", |s| &mut s.chrome.diag_error_bg, |s| s.chrome.diag_error_bg) { changed = true; }
                if self.script_color_row(ui, "sc_dwrn", "Warning Highlight", "Background tint on warning spans", |s| &mut s.chrome.diag_warn_bg, |s| s.chrome.diag_warn_bg) { changed = true; }
                if self.script_color_row(ui, "sc_dadd", "Diff Added", "Gutter marker for added lines", |s| &mut s.chrome.diff_added, |s| s.chrome.diff_added) { changed = true; }
                if self.script_color_row(ui, "sc_dmod", "Diff Modified", "Gutter marker for modified lines", |s| &mut s.chrome.diff_modified, |s| s.chrome.diff_modified) { changed = true; }
                if self.script_color_row(ui, "sc_drem", "Diff Removed", "Gutter marker for removed lines", |s| &mut s.chrome.diff_removed, |s| s.chrome.diff_removed) { changed = true; }
                if self.script_color_row(ui, "sc_thmb", "Overview Thumb", "Minimap / overview scrollbar thumb", |s| &mut s.chrome.overview_thumb, |s| s.chrome.overview_thumb) { changed = true; }
                if self.script_color_row(ui, "sc_cr", "Overview Caret", "Minimap / overview caret marker", |s| &mut s.chrome.overview_caret, |s| s.chrome.overview_caret) { changed = true; }
            });

        egui::CollapsingHeader::new(RichText::new("Autocomplete Popup").strong())
            .id_salt("tc_sc_ac")
            .default_open(false)
            .show(ui, |ui| {
                if self.script_color_row(ui, "ac_bg", "Menu Background", "Autocomplete popup surface", |s| &mut s.autocomplete.menu_bg, |s| s.autocomplete.menu_bg) { changed = true; }
                if self.script_color_row(ui, "ac_sel", "Selected Row", "Highlighted completion row fill", |s| &mut s.autocomplete.selected_bg, |s| s.autocomplete.selected_bg) { changed = true; }
                if self.script_color_row(ui, "ac_pri", "Primary Text", "Completion label text", |s| &mut s.autocomplete.primary_text, |s| s.autocomplete.primary_text) { changed = true; }
                if self.script_color_row(ui, "ac_sec", "Secondary Text", "Completion detail/type text", |s| &mut s.autocomplete.secondary_text, |s| s.autocomplete.secondary_text) { changed = true; }
                if self.script_color_row(ui, "ac_selt", "Selected Text", "Text on the selected completion row", |s| &mut s.autocomplete.selected_text, |s| s.autocomplete.selected_text) { changed = true; }
                if self.script_color_row(ui, "ac_kw", "Badge: Keyword", "Keyword item icon color", |s| &mut s.autocomplete.kind_keyword, |s| s.autocomplete.kind_keyword) { changed = true; }
                if self.script_color_row(ui, "ac_loc", "Badge: Local", "Local variable icon color", |s| &mut s.autocomplete.kind_local, |s| s.autocomplete.kind_local) { changed = true; }
                if self.script_color_row(ui, "ac_fn", "Badge: Function", "Function icon color", |s| &mut s.autocomplete.kind_function, |s| s.autocomplete.kind_function) { changed = true; }
                if self.script_color_row(ui, "ac_mth", "Badge: Method", "Method icon color", |s| &mut s.autocomplete.kind_method, |s| s.autocomplete.kind_method) { changed = true; }
                if self.script_color_row(ui, "ac_prp", "Badge: Property", "Property icon color", |s| &mut s.autocomplete.kind_property, |s| s.autocomplete.kind_property) { changed = true; }
                if self.script_color_row(ui, "ac_evt", "Badge: Event", "Event icon color", |s| &mut s.autocomplete.kind_event, |s| s.autocomplete.kind_event) { changed = true; }
                if self.script_color_row(ui, "ac_svc", "Badge: Service", "Service icon color", |s| &mut s.autocomplete.kind_service, |s| s.autocomplete.kind_service) { changed = true; }
                if self.script_color_row(ui, "ac_cls", "Badge: Class", "Class icon color", |s| &mut s.autocomplete.kind_class, |s| s.autocomplete.kind_class) { changed = true; }
                if self.script_color_row(ui, "ac_enm", "Badge: Enum", "Enum icon color", |s| &mut s.autocomplete.kind_enum, |s| s.autocomplete.kind_enum) { changed = true; }
                if self.script_color_row(ui, "ac_typ", "Badge: Type", "Type icon color", |s| &mut s.autocomplete.kind_type, |s| s.autocomplete.kind_type) { changed = true; }
                if self.script_color_row(ui, "ac_snp", "Badge: Snippet", "Snippet icon color", |s| &mut s.autocomplete.kind_snippet, |s| s.autocomplete.kind_snippet) { changed = true; }
            });

        changed
    }

    // ------------------------------------------------------------------ Shared row helpers

    fn draw_quick_palette(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        egui::Frame::new()
            .fill(theme::panel_dark())
            .stroke(Stroke::new(1.0, theme::divider()))
            .corner_radius(CornerRadius::same(5))
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Quick Palette").strong().size(12.5));
                ui.label(
                    RichText::new("Pick an accent or base surface to harmonize the whole theme in one click.")
                        .small()
                        .color(theme::text_dim()),
                );
                ui.add_space(6.0);

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
                    ui.label(RichText::new("Accents").small().color(theme::text_dim()));
                    for (name, [r, g, b]) in QUICK_ACCENTS {
                        let col = Color32::from_rgb(*r, *g, *b);
                        let is_cur = self.draft.accent == Rgba::rgb(*r, *g, *b);
                        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
                        ui.painter().rect_filled(rect, 9.0, col);
                        if is_cur {
                            ui.painter().rect_stroke(
                                rect.expand(1.5),
                                10.5,
                                Stroke::new(1.5, theme::text()),
                                StrokeKind::Outside,
                            );
                        } else if resp.hovered() {
                            ui.painter().rect_stroke(
                                rect.expand(1.0),
                                10.0,
                                Stroke::new(1.0, theme::text_dim()),
                                StrokeKind::Outside,
                            );
                        }
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if resp.on_hover_text(*name).clicked() {
                            apply_harmonized_accent(&mut self.draft, Rgba::rgb(*r, *g, *b));
                            self.hex_edits.clear();
                            changed = true;
                        }
                    }
                });

                ui.add_space(6.0);

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(10.0, 4.0);

                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let mut c = rgba_to_color32(self.draft.accent);
                        if ui.color_edit_button_srgba(&mut c).changed() {
                            apply_harmonized_accent(&mut self.draft, color32_to_rgba(c));
                            self.hex_edits.clear();
                            changed = true;
                        }
                        ui.label(RichText::new("Accent").small())
                            .on_hover_text("Automatically updates accent, selection, focus, and contrast text");
                    });

                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let mut c = rgba_to_color32(self.draft.panel);
                        if ui.color_edit_button_srgba(&mut c).changed() {
                            apply_harmonized_surfaces(&mut self.draft, color32_to_rgba(c));
                            self.hex_edits.clear();
                            changed = true;
                        }
                        ui.label(RichText::new("Surface").small())
                            .on_hover_text("Automatically derives panels, headers, tabs, hover, and dividers");
                    });

                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let mut c = rgba_to_color32(self.draft.text);
                        if ui.color_edit_button_srgba(&mut c).changed() {
                            apply_harmonized_text(&mut self.draft, color32_to_rgba(c));
                            self.hex_edits.clear();
                            changed = true;
                        }
                        ui.label(RichText::new("Text").small())
                            .on_hover_text("Automatically updates primary text, muted text, and toast text");
                    });
                });
            });
        changed
    }

    fn ui_color_row(
        &mut self,
        ui: &mut egui::Ui,
        key: &'static str,
        label: &str,
        hint: &str,
        get_mut: impl Fn(&mut UiTheme) -> &mut Rgba,
        get_base: impl Fn(&UiTheme) -> Rgba,
    ) -> bool {
        let base_val = get_base(&self.baseline);
        let cur_val = *get_mut(&mut self.draft);
        let mut next = cur_val;
        let changed = draw_rgba_row(ui, &mut self.hex_edits, key, label, hint, &mut next, base_val);
        if changed {
            *get_mut(&mut self.draft) = next;
        }
        changed
    }

    fn script_color_row(
        &mut self,
        ui: &mut egui::Ui,
        key: &'static str,
        label: &str,
        hint: &str,
        get_mut: impl Fn(&mut ScriptTheme) -> &mut Rgba,
        get_base: impl Fn(&ScriptTheme) -> Rgba,
    ) -> bool {
        let base_val = get_base(&self.script_baseline);
        let cur_val = *get_mut(&mut self.script_draft);
        let mut next = cur_val;
        let changed = draw_rgba_row(ui, &mut self.hex_edits, key, label, hint, &mut next, base_val);
        if changed {
            *get_mut(&mut self.script_draft) = next;
        }
        changed
    }

    fn token_row(
        &mut self,
        ui: &mut egui::Ui,
        key: &'static str,
        label: &str,
        hint: &str,
        get_mut: impl Fn(&mut ScriptTheme) -> &mut TokenStyle,
        get_base: impl Fn(&ScriptTheme) -> TokenStyle,
    ) -> bool {
        let mut changed = false;
        let base_val = get_base(&self.script_baseline);
        let cur_val = *get_mut(&mut self.script_draft);
        let is_modified = cur_val != base_val;

        ui.horizontal(|ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(label).small()).on_hover_text(hint);

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // Reset button
                if is_modified {
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(16.0, 16.0), Sense::click());
                    let icon_col = if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        theme::text()
                    } else {
                        theme::text_dim()
                    };
                    ti::paint(ui.painter(), r.shrink(1.5), "rotate-2", icon_col);
                    if resp
                        .on_hover_text(format!("Reset to {}", base_val.color.to_hex()))
                        .clicked()
                    {
                        *get_mut(&mut self.script_draft) = base_val;
                        self.hex_edits.remove(key);
                        changed = true;
                    }
                } else {
                    ui.allocate_exact_size(Vec2::new(16.0, 16.0), Sense::hover());
                }

                // Italic / Bold toggles
                let st = get_mut(&mut self.script_draft);
                if ui
                    .selectable_label(st.italic, RichText::new("I").small().italics())
                    .on_hover_text("Italic")
                    .clicked()
                {
                    st.italic = !st.italic;
                    changed = true;
                }
                if ui
                    .selectable_label(st.bold, RichText::new("B").small().strong())
                    .on_hover_text("Bold")
                    .clicked()
                {
                    st.bold = !st.bold;
                    changed = true;
                }

                // Hex input
                let hex_str = self
                    .hex_edits
                    .entry(key)
                    .or_insert_with(|| st.color.to_hex());
                let hex_resp = ui.add(
                    egui::TextEdit::singleline(hex_str)
                        .font(FontId::monospace(11.0))
                        .desired_width(68.0),
                );
                if hex_resp.changed() {
                    if let Ok(parsed) = Rgba::parse_hex(hex_str) {
                        st.color = parsed;
                        changed = true;
                    }
                } else if hex_resp.lost_focus() {
                    *hex_str = st.color.to_hex();
                }

                // Swatch picker
                let mut col = rgba_to_color32(st.color);
                if ui.color_edit_button_srgba(&mut col).changed() {
                    let next = color32_to_rgba(col);
                    st.color = next;
                    self.hex_edits.insert(key, next.to_hex());
                    changed = true;
                }
            });
        });

        changed
    }

    fn draw_metrics(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        egui::Grid::new("tc_metrics_grid")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label(RichText::new("Window Radius").small());
                if ui
                    .add(egui::Slider::new(&mut self.draft.corner_radius_window, 0..=24).suffix(" px"))
                    .changed()
                {
                    changed = true;
                }
                ui.end_row();

                ui.label(RichText::new("Widget Radius").small());
                if ui
                    .add(egui::Slider::new(&mut self.draft.corner_radius_widget, 0..=16).suffix(" px"))
                    .changed()
                {
                    changed = true;
                }
                ui.end_row();

                ui.label(RichText::new("Item Spacing X").small());
                if ui
                    .add(egui::Slider::new(&mut self.draft.item_spacing[0], 0.0..=20.0).step_by(0.5).suffix(" px"))
                    .changed()
                {
                    changed = true;
                }
                ui.end_row();

                ui.label(RichText::new("Item Spacing Y").small());
                if ui
                    .add(egui::Slider::new(&mut self.draft.item_spacing[1], 0.0..=20.0).step_by(0.5).suffix(" px"))
                    .changed()
                {
                    changed = true;
                }
                ui.end_row();

                ui.label(RichText::new("Button Padding X").small());
                if ui
                    .add(egui::Slider::new(&mut self.draft.button_padding[0], 0.0..=20.0).step_by(0.5).suffix(" px"))
                    .changed()
                {
                    changed = true;
                }
                ui.end_row();

                ui.label(RichText::new("Button Padding Y").small());
                if ui
                    .add(egui::Slider::new(&mut self.draft.button_padding[1], 0.0..=14.0).step_by(0.5).suffix(" px"))
                    .changed()
                {
                    changed = true;
                }
                ui.end_row();

                ui.label(RichText::new("Tab Bar Height").small());
                if ui
                    .add(egui::Slider::new(&mut self.draft.tab_bar_height, 16.0..=40.0).step_by(1.0).suffix(" px"))
                    .changed()
                {
                    changed = true;
                }
                ui.end_row();

                ui.label(RichText::new("Dock Separator").small());
                if ui
                    .add(egui::Slider::new(&mut self.draft.dock_separator_width, 1.0..=8.0).step_by(0.5).suffix(" px"))
                    .changed()
                {
                    changed = true;
                }
                ui.end_row();
            });
        changed
    }
}

fn draw_rgba_row(
    ui: &mut egui::Ui,
    hex_edits: &mut HashMap<&'static str, String>,
    key: &'static str,
    label: &str,
    hint: &str,
    val: &mut Rgba,
    base_val: Rgba,
) -> bool {
    let mut changed = false;
    let is_modified = *val != base_val;

    ui.horizontal(|ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(label).small()).on_hover_text(hint);

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if is_modified {
                let (r, resp) = ui.allocate_exact_size(Vec2::new(16.0, 16.0), Sense::click());
                let icon_col = if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    theme::text()
                } else {
                    theme::text_dim()
                };
                ti::paint(ui.painter(), r.shrink(1.5), "rotate-2", icon_col);
                if resp
                    .on_hover_text(format!("Reset to {}", base_val.to_hex()))
                    .clicked()
                {
                    *val = base_val;
                    hex_edits.remove(key);
                    changed = true;
                }
            } else {
                ui.allocate_exact_size(Vec2::new(16.0, 16.0), Sense::hover());
            }

            let hex_str = hex_edits.entry(key).or_insert_with(|| val.to_hex());
            let hex_resp = ui.add(
                egui::TextEdit::singleline(hex_str)
                    .font(FontId::monospace(11.0))
                    .desired_width(68.0),
            );
            if hex_resp.changed() {
                if let Ok(parsed) = Rgba::parse_hex(hex_str) {
                    *val = parsed;
                    changed = true;
                }
            } else if hex_resp.lost_focus() {
                *hex_str = val.to_hex();
            }

            let mut col = rgba_to_color32(*val);
            if ui.color_edit_button_srgba(&mut col).changed() {
                let next = color32_to_rgba(col);
                *val = next;
                hex_edits.insert(key, next.to_hex());
                changed = true;
            }
        });
    });

    changed
}

/// Compact multi-surface live preview inside the UI Theme tab header.
fn draw_mini_preview(ui: &mut egui::Ui, t: &UiTheme) {
    let w = ui.available_width().max(220.0);
    let h = 64.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let p = ui.painter();

    let win_r = (t.corner_radius_window as f32).min(12.0);
    let wid_r = (t.corner_radius_widget as f32).min(8.0);
    let bg = rgba_to_color32(t.bg);
    let panel = rgba_to_color32(t.panel);
    let panel_dark = rgba_to_color32(t.panel_dark);
    let panel_alt = rgba_to_color32(t.panel_alt);
    let menu_bar = rgba_to_color32(t.menu_bar);
    let active_tab = rgba_to_color32(t.active_tab);
    let divider = rgba_to_color32(t.divider);
    let text = rgba_to_color32(t.text);
    let text_dim = rgba_to_color32(t.text_dim);
    let accent = rgba_to_color32(t.accent);
    let on_accent = rgba_to_color32(t.on_accent);
    let select = rgba_to_color32(t.select);
    let select_bg = rgba_to_color32(t.select_bg);
    let sel_text = rgba_to_color32(t.selection_text);

    p.rect_filled(rect, win_r, bg);
    p.rect_stroke(rect, win_r, Stroke::new(1.0, divider), StrokeKind::Inside);

    let bar = Rect::from_min_max(rect.min, Pos2::new(rect.max.x, rect.min.y + 18.0));
    p.rect_filled(
        bar,
        CornerRadius {
            nw: win_r as u8,
            ne: win_r as u8,
            sw: 0,
            se: 0,
        },
        menu_bar,
    );
    let tab_r = Rect::from_min_size(Pos2::new(bar.min.x + 8.0, bar.min.y + 3.0), Vec2::new(56.0, 15.0));
    p.rect_filled(tab_r, wid_r, active_tab);
    p.text(tab_r.center(), Align2::CENTER_CENTER, "Home", FontId::proportional(9.5), text);
    p.text(
        Pos2::new(tab_r.max.x + 12.0, bar.center().y),
        Align2::LEFT_CENTER,
        "Model",
        FontId::proportional(9.5),
        text_dim,
    );

    for (i, c) in [t.info, t.success, t.warn, t.error].iter().enumerate() {
        p.circle_filled(
            Pos2::new(bar.max.x - 10.0 - i as f32 * 10.0, bar.center().y),
            3.0,
            rgba_to_color32(*c),
        );
    }

    let body = Rect::from_min_max(Pos2::new(rect.min.x + 1.0, bar.max.y), Pos2::new(rect.max.x - 1.0, rect.max.y - 1.0));
    let side_w = (w * 0.34).min(130.0);
    let side = Rect::from_min_max(body.min, Pos2::new(body.min.x + side_w, body.max.y));
    let main = Rect::from_min_max(Pos2::new(side.max.x + 1.0, body.min.y), body.max);
    p.rect_filled(side, 0.0, panel_dark);
    p.rect_filled(main, 0.0, panel);
    p.line_segment([Pos2::new(side.max.x + 0.5, body.min.y), Pos2::new(side.max.x + 0.5, body.max.y)], Stroke::new(1.0, divider));

    let sel_row = Rect::from_min_size(Pos2::new(side.min.x + 4.0, side.min.y + 5.0), Vec2::new(side.width() - 8.0, 15.0));
    p.rect_filled(sel_row, wid_r, select_bg);
    p.rect_filled(Rect::from_min_size(sel_row.min, Vec2::new(2.0, sel_row.height())), 1.0, select);
    p.text(
        Pos2::new(sel_row.min.x + 6.0, sel_row.center().y),
        Align2::LEFT_CENTER,
        "Workspace",
        FontId::proportional(9.5),
        sel_text,
    );
    p.text(
        Pos2::new(side.min.x + 10.0, sel_row.max.y + 9.0),
        Align2::LEFT_CENTER,
        "Lighting",
        FontId::proportional(9.5),
        text_dim,
    );

    let field = Rect::from_min_size(Pos2::new(main.min.x + 8.0, main.min.y + 10.0), Vec2::new((main.width() - 78.0).max(50.0), 22.0));
    p.rect_filled(field, wid_r, panel_alt);
    p.rect_stroke(field, wid_r, Stroke::new(1.0, divider), StrokeKind::Inside);
    p.text(
        Pos2::new(field.min.x + 6.0, field.center().y),
        Align2::LEFT_CENTER,
        "Preview",
        FontId::proportional(10.0),
        text,
    );

    let btn = Rect::from_min_size(Pos2::new(field.max.x + 6.0, field.min.y), Vec2::new(56.0, 22.0));
    p.rect_filled(btn, wid_r, accent);
    p.text(btn.center(), Align2::CENTER_CENTER, "Play", FontId::proportional(10.0), on_accent);
}

/// Live tokenized Luau syntax preview inside the Script Editor tab header.
fn draw_script_preview(ui: &mut egui::Ui, st: &ScriptTheme) {
    let resolved = crate::script_editor::ResolvedScriptTheme::from_addon(st);
    let font = FontId::monospace(11.0);
    let line_h = ui.fonts_mut(|f| f.row_height(&font)).max(14.0);
    let lines: Vec<&str> = LUAU_PREVIEW_SNIPPET.lines().collect();
    let pad_y = 6.0;
    let h = lines.len() as f32 * line_h + pad_y * 2.0;
    let w = ui.available_width().max(240.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let p = ui.painter_at(rect);

    let gutter_w = 28.0;
    let gutter_rect = Rect::from_min_max(rect.min, Pos2::new(rect.min.x + gutter_w, rect.max.y));
    let code_rect = Rect::from_min_max(Pos2::new(gutter_rect.max.x, rect.min.y), rect.max);

    p.rect_filled(rect, 4.0, resolved.background);
    p.rect_filled(
        gutter_rect,
        CornerRadius { nw: 4, sw: 4, ne: 0, se: 0 },
        resolved.gutter_bg,
    );

    // Active line highlight on line 5 (0-indexed: 4)
    let active_idx = 4usize;
    let active_y = rect.min.y + pad_y + active_idx as f32 * line_h;
    p.rect_filled(
        Rect::from_min_size(Pos2::new(code_rect.min.x, active_y), Vec2::new(code_rect.width() - 1.0, line_h)),
        0.0,
        resolved.decor.active_line_bg,
    );

    // Line numbers
    for i in 0..lines.len() {
        let y = rect.min.y + pad_y + i as f32 * line_h;
        let col = if i == active_idx {
            resolved.gutter_active_fg
        } else {
            resolved.gutter_fg
        };
        p.text(
            Pos2::new(gutter_rect.max.x - 6.0, y + line_h * 0.5),
            Align2::RIGHT_CENTER,
            (i + 1).to_string(),
            font.clone(),
            col,
        );
    }

    // Highlighted Luau code
    let job = crate::script_editor::highlight_with_theme(
        LUAU_PREVIEW_SNIPPET,
        &[],
        None,
        &[],
        None,
        font,
        &resolved,
    );
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    p.galley(Pos2::new(code_rect.min.x + 8.0, rect.min.y + pad_y), galley, Color32::TRANSPARENT);

    p.rect_stroke(rect, 4.0, Stroke::new(1.0, theme::divider()), StrokeKind::Inside);
}

// ------------------------------------------------------------------ Color harmony helpers

fn color32_to_rgba(c: Color32) -> Rgba {
    Rgba(c.to_srgba_unmultiplied())
}

fn mix_rgba(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| -> u8 { ((x as f32) * (1.0 - t) + (y as f32) * t).round().clamp(0.0, 255.0) as u8 };
    Rgba::rgba(
        lerp(a.0[0], b.0[0]),
        lerp(a.0[1], b.0[1]),
        lerp(a.0[2], b.0[2]),
        lerp(a.0[3], b.0[3]),
    )
}

fn best_text_on(bg: Rgba) -> Rgba {
    let white = Rgba::rgb(255, 255, 255);
    let dark = Rgba::rgb(18, 20, 24);
    if contrast_ratio(white, bg) >= contrast_ratio(dark, bg) {
        white
    } else {
        dark
    }
}

/// Syncs Script Editor chrome & autocomplete surfaces from the current UI Theme draft.
fn sync_script_chrome_from_ui(script: &mut ScriptTheme, ui: &UiTheme) {
    script.appearance = ui.appearance;
    script.chrome.background = ui.panel;
    script.chrome.gutter_bg = ui.panel_dark;
    script.chrome.gutter_fg = ui.text_dim;
    script.chrome.gutter_active_fg = ui.text;
    script.chrome.active_line_bg = Rgba::rgba(ui.hover_bg.0[0], ui.hover_bg.0[1], ui.hover_bg.0[2], 96);
    script.chrome.indent_guide = Rgba::rgba(ui.divider.0[0], ui.divider.0[1], ui.divider.0[2], 128);
    script.chrome.indent_guide_active = Rgba::rgba(ui.select.0[0], ui.select.0[1], ui.select.0[2], 140);
    script.chrome.bracket_match_bg = Rgba::rgba(ui.select_bg.0[0], ui.select_bg.0[1], ui.select_bg.0[2], 150);
    script.chrome.search_match_bg = Rgba::rgba(ui.warn.0[0], ui.warn.0[1], ui.warn.0[2], 70);
    script.chrome.search_active_bg = Rgba::rgba(ui.accent.0[0], ui.accent.0[1], ui.accent.0[2], 120);
    script.chrome.diag_error_bg = Rgba::rgba(ui.error.0[0], ui.error.0[1], ui.error.0[2], 48);
    script.chrome.diag_warn_bg = Rgba::rgba(ui.warn.0[0], ui.warn.0[1], ui.warn.0[2], 44);
    script.chrome.diff_added = ui.success;
    script.chrome.diff_modified = ui.select;
    script.chrome.diff_removed = ui.error;
    script.chrome.overview_thumb = Rgba::rgba(ui.text_dim.0[0], ui.text_dim.0[1], ui.text_dim.0[2], 120);
    script.chrome.overview_caret = ui.select;

    script.autocomplete.menu_bg = ui.panel_dark;
    script.autocomplete.selected_bg = ui.select_bg;
    script.autocomplete.primary_text = ui.text;
    script.autocomplete.secondary_text = ui.text_dim;
    script.autocomplete.selected_text = ui.selection_text;
}

/// Harmoniously updates accent, selection, focus, 3D hover, toast action, and
/// contrasting text colors from a single chosen accent color.
fn apply_harmonized_accent(draft: &mut UiTheme, accent: Rgba) {
    draft.accent = accent;
    draft.select = match draft.appearance {
        Appearance::Dark => mix_rgba(accent, Rgba::rgb(255, 255, 255), 0.14),
        Appearance::Light => mix_rgba(accent, Rgba::rgb(0, 0, 0), 0.08),
    };
    draft.select_bg = match draft.appearance {
        Appearance::Dark => mix_rgba(draft.panel, accent, 0.34),
        Appearance::Light => mix_rgba(draft.panel, accent, 0.22),
    };
    draft.hover_3d = mix_rgba(accent, Rgba::rgb(255, 255, 255), 0.45);
    draft.on_accent = best_text_on(accent);
    draft.selection_text = best_text_on(draft.select_bg);
    draft.toast_action = if contrast_ratio(draft.select, draft.toast_bg)
        >= contrast_ratio(draft.accent, draft.toast_bg)
    {
        draft.select
    } else {
        draft.accent
    };
}

/// Harmoniously derives all surface, chrome, divider, hover, and toast surface
/// tokens from a single base panel color and the current Dark/Light appearance.
fn apply_harmonized_surfaces(draft: &mut UiTheme, base: Rgba) {
    let white = Rgba::rgb(255, 255, 255);
    let black = Rgba::rgb(0, 0, 0);
    match draft.appearance {
        Appearance::Dark => {
            draft.panel = base;
            draft.bg = mix_rgba(base, black, 0.18);
            draft.panel_dark = mix_rgba(base, white, 0.04);
            draft.faint_bg = mix_rgba(base, white, 0.025);
            draft.menu_bar = mix_rgba(base, white, 0.065);
            draft.panel_alt = mix_rgba(base, white, 0.09);
            draft.hover_bg = mix_rgba(base, white, 0.10);
            draft.active_tab = mix_rgba(base, white, 0.13);
            draft.divider = mix_rgba(base, white, 0.16);
        }
        Appearance::Light => {
            draft.panel = base;
            draft.bg = mix_rgba(base, black, 0.045);
            draft.faint_bg = mix_rgba(base, black, 0.025);
            draft.menu_bar = mix_rgba(base, black, 0.05);
            draft.panel_alt = mix_rgba(base, black, 0.075);
            draft.panel_dark = mix_rgba(base, black, 0.09);
            draft.hover_bg = mix_rgba(base, black, 0.105);
            draft.active_tab = mix_rgba(base, draft.accent, 0.14);
            draft.divider = mix_rgba(base, black, 0.18);
        }
    }
    draft.toast_bg = draft.panel;
    draft.toast_border = draft.divider;
    draft.select_bg = match draft.appearance {
        Appearance::Dark => mix_rgba(draft.panel, draft.accent, 0.34),
        Appearance::Light => mix_rgba(draft.panel, draft.accent, 0.22),
    };
    draft.selection_text = best_text_on(draft.select_bg);
}

/// Updates primary text, muted text, and toast text from a single text color.
fn apply_harmonized_text(draft: &mut UiTheme, text: Rgba) {
    draft.text = text;
    draft.text_dim = mix_rgba(text, draft.panel, 0.44);
    draft.toast_text = text;
}

/// Edit a solid or gradient without requiring an external TOML editor.
/// Keep custom stop positions, borders and trails intact when recoloring.
fn edit_finishes(ui: &mut egui::Ui, theme: &mut UiTheme) -> bool {
    use rustudio_addons::chrome::{Brush, Ink, Role::*};
    let mut changed = false;
    let chrome = &mut theme.chrome;
    if cfg!(any(windows, target_os = "linux")) {
        if crate::editor_chrome::system_caption_available() {
            changed |= ui.checkbox(&mut chrome.native_frame, "Use system title bar").changed();
        } else {
            ui.weak("Hyprland uses Rustudio’s built-in title bar.");
        }
    }
    changed |= ui.checkbox(&mut chrome.cover_thumbnails, "Fill template thumbnails").changed();
    let seed = [Ink(theme.panel_alt), Ink(theme.panel_dark)];
    for (role, label) in [
        (Menu, "Menu bar"), (Rail, "Test strip"), (Ribbon, "Ribbon"), (Status, "Status bar"),
        (Caption, "Active tab"), (Band, "Property group"), (Field, "Search field"),
        (Control, "Button"), (Selection, "Selected"), (Hover, "Hover"), (Pressed, "Pressed"),
        (Gutter, "Menu gutter"), (Welcome, "Welcome page"), (Nav, "Navigation"),
        (Card, "Template"), (CardHover, "Template hover"),
    ] {
        ui.push_id(role as u8, |ui| {
            ui.horizontal_wrapped(|ui| {
                let mut enabled = chrome.surfaces.contains_key(&role);
                if ui.checkbox(&mut enabled, label).changed() {
                    changed = true;
                    if enabled {
                        chrome.surfaces.insert(role, Brush { colors: seed.to_vec(), ..Default::default() });
                    } else {
                        chrome.surfaces.remove(&role);
                    }
                }
                let Some(brush) = chrome.surfaces.get_mut(&role) else { return };
                let (rect, _) = ui.allocate_exact_size(Vec2::new(64., 18.), Sense::hover());
                ui.painter().with_clip_rect(rect).add(crate::editor_chrome::finish(rect, brush));
                for Ink(rgba) in &mut brush.colors {
                    changed |= ui.color_edit_button_srgba_unmultiplied(&mut rgba.0).changed();
                }
                let n = brush.colors.len();
                if ui.add_enabled(n > 1, egui::Button::new("−")).on_hover_text("Remove last stop and space stops evenly").clicked() {
                    brush.colors.pop();
                    brush.stops.clear();
                    changed = true;
                }
                if ui.add_enabled(n < 16, egui::Button::new("+")).on_hover_text("Add a stop and space stops evenly").clicked() {
                    brush.colors.push(*brush.colors.last().unwrap_or(&seed[0]));
                    brush.stops.clear();
                    changed = true;
                }
                if brush.colors.len() > 1 {
                    changed |= ui.checkbox(&mut brush.horizontal, "Horizontal").changed();
                }
            });
        });
    }
    changed
}
