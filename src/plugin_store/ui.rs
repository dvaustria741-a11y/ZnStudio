//! Plugins > Manage Plugins, laid out like Studio's (PluginManagement):
//! a header with Find Plugins and Update All, then one card per plugin
//! (installed first as Studio lists them, then local): icon, name, creator,
//! version / updated date, the Enabled toggle, an Update button when a
//! newer version exists, a "…" menu (Details, Remove) and the plugin's
//! permission rows (Script Injection, one row per HTTP domain). Toggling
//! takes effect at once. Find Plugins opens a Creator Store search in the
//! same window with Install buttons; permission prompts from running
//! plugins show as Studio's Allow / Deny dialogs. Also Publish as Plugin's
//! confirm dialog.

use std::path::{Path, PathBuf};

use egui::{Align, Color32, Layout, RichText, Sense, Vec2};

use super::manager::PluginManager;
use super::permissions::{self, Ask};
use super::{PluginKind, PluginSource};
use rustudio_core::assets::SharedClient;
use rustudio_engine::theme;

/// Kind of a Built-in Suite entry shown in Manage Plugins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuiteItemKind {
    NativeRust,
    BundledLuau,
}

/// One Built-in Suite plugin entry rendered in Manage Plugins.
#[derive(Clone, Debug)]
pub struct SuiteItem {
    pub id: String,
    pub name: String,
    pub description: String,
    pub kind: SuiteItemKind,
    pub enabled: bool,
    /// True when Studio Settings routes this tool to Roblox's `.rbxm` plugin.
    pub overridden_by_roblox: bool,
    pub path: Option<PathBuf>,
    pub errors: Vec<String>,
}

/// User actions triggered in the Built-in Suite section of Manage Plugins.
#[derive(Clone, Debug)]
pub enum SuiteAction {
    ToggleNative(String, bool),
    ToggleBundled(PathBuf, bool),
    ReloadBundled(PathBuf),
    OpenSuiteFolder(PathBuf),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ManageTab {
    #[default]
    Plugins,
    BuiltIn,
}

#[derive(Default)]
pub struct ManageUi {
    pub open: bool,
    pub tab: ManageTab,
    pub plugin_filter: String,
    pub suite_filter: String,
    pub find: bool,
    pub query: String,
    pub install_id: String,
    pub details: Option<String>,
    /// The permissions page of this plugin id (Studio's edit icon).
    pub perms_page: Option<String>,
    pub confirm_remove: Option<u64>,
    confirm_remove_opened_frame: Option<u64>,
    pub import_open: bool,
    pub import_report: Option<String>,
    /// Set by Manage Plugins on Web when the user clicks "Import Local Plugin…".
    pub import_local_requested: bool,
    /// Visible feedback banner in Manage Plugins after an import attempt: `(message, is_error)`.
    pub import_status: Option<(String, bool)>,
    /// Snapshot `(existing_local_ids, debug_ring_len)` taken when local import starts.
    import_local_watch: Option<(std::collections::HashSet<String>, usize)>,
    pub publish: Option<PublishDialog>,
    icons: std::collections::HashMap<u64, egui::TextureHandle>,
}

/// Publish as Plugin's dialog (name, description, creator, new or overwrite).
pub struct PublishDialog {
    pub name: String,
    pub description: String,
    pub creator: String,
    /// "" = a new plugin; else the asset id to overwrite.
    pub overwrite: String,
    pub rbxm: Vec<u8>,
    pub error: Option<String>,
}

#[inline]
fn accent_blue() -> Color32 {
    theme::accent()
}

/// Studio's switch is green when on.
#[inline]
fn switch_green() -> Color32 {
    if theme::is_dark() {
        Color32::from_rgb(0, 176, 111)
    } else {
        theme::success()
    }
}

#[inline]
fn link_color() -> Color32 {
    if theme::is_dark() {
        Color32::from_rgb(102, 145, 255)
    } else {
        theme::accent()
    }
}

#[inline]
fn is_syncing(m: &PluginManager, client: Option<&SharedClient>) -> bool {
    m.synced.is_none()
        && m.signed_in
        && m.loading_on()
        && client.is_some()
        && m.store.user_id != 0
}

/// Studio's toggle switch.
fn switch(ui: &mut egui::Ui, on: bool, enabled: bool) -> egui::Response {
    switch_sized(ui, on, enabled, Vec2::new(40.0, 22.0))
}

fn switch_compact(ui: &mut egui::Ui, on: bool, enabled: bool) -> egui::Response {
    switch_sized(ui, on, enabled, Vec2::new(32.0, 17.0))
}

fn switch_sized(ui: &mut egui::Ui, on: bool, enabled: bool, size: Vec2) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    let p = ui.painter();
    let rad = size.y * 0.5;
    let off_bg = if theme::is_dark() {
        Color32::from_rgb(110, 110, 110)
    } else {
        Color32::from_rgb(168, 174, 184)
    };
    let bg = if on { switch_green() } else { off_bg };
    p.rect_filled(r, rad, if enabled { bg } else { bg.gamma_multiply(0.5) });
    let x = if on { r.right() - rad } else { r.left() + rad };
    p.circle_filled(egui::pos2(x, r.center().y), rad - 2.5, Color32::WHITE);
    resp
}

fn date(iso: &str) -> String {
    // 2026-05-14T17:59:42.128Z → 5/14/2026 (Studio's short date)
    let d = iso.split('T').next().unwrap_or("");
    let p: Vec<&str> = d.split('-').collect();
    match p.as_slice() {
        [y, m, d] => format!("{}/{}/{}", m.trim_start_matches('0'), d.trim_start_matches('0'), y),
        _ => iso.to_string(),
    }
}

impl ManageUi {
    fn arm_local_import_watch(&mut self, list: &[PluginSource]) {
        let existing = list
            .iter()
            .filter(|p| p.kind == PluginKind::Local)
            .map(|p| p.id.clone())
            .collect();
        self.import_local_watch = Some((existing, rustudio_core::log::debug_entry_count()));
        self.import_status = None;
    }

    fn icon(&mut self, ctx: &egui::Context, pngs: &std::collections::HashMap<u64, Vec<u8>>, id: u64) -> Option<egui::TextureHandle> {
        if let Some(t) = self.icons.get(&id) {
            return Some(t.clone());
        }
        let png = pngs.get(&id)?;
        let img = image::load_from_memory(png).ok()?.to_rgba8();
        let ci = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], &img);
        let t = ctx.load_texture(format!("plugin-icon-{id}"), ci, egui::TextureOptions::LINEAR);
        self.icons.insert(id, t.clone());
        Some(t)
    }
}

/// Draws Manage Plugins (when open), the permission prompts and the
/// publish dialog.
pub fn show(ctx: &egui::Context, m: &mut PluginManager, client: Option<SharedClient>) {
    let _ = show_with_suite(ctx, m, client, None, &[]);
}

/// Draws Manage Plugins including the modular Built-in Suite section (native
/// Rust plugins + bundled Luau/Vide plugins) and returns any suite actions.
pub fn show_with_suite(
    ctx: &egui::Context,
    m: &mut PluginManager,
    client: Option<SharedClient>,
    suite_dir: Option<&Path>,
    suite: &[SuiteItem],
) -> Vec<SuiteAction> {
    let mut actions = Vec::new();
    prompts(ctx);
    publish_dialog(ctx, m, client.clone());
    if !m.ui.open {
        return actions;
    }
    let mut open = true;
    let list = m.store.list();
    if let Some((prev_ids, prev_log_len)) = m.ui.import_local_watch.clone() {
        let added: Vec<String> = list
            .iter()
            .filter(|p| p.kind == PluginKind::Local && !prev_ids.contains(&p.id))
            .map(|p| p.name.clone())
            .collect();
        let cur_log_len = rustudio_core::log::debug_entry_count();
        let mut err_msg: Option<String> = None;
        if cur_log_len != prev_log_len {
            let snap = rustudio_core::log::debug_snapshot("", None, &[]);
            if let Some(line) = snap
                .lines()
                .rev()
                .take(16)
                .find(|l| l.contains("Import Local Plugin") && l.contains("[error]"))
            {
                let clean = line
                    .split_once("Import Local Plugin")
                    .map(|(_, rest)| format!("Import Local Plugin{rest}"))
                    .unwrap_or_else(|| line.to_string());
                err_msg = Some(clean);
            }
        }
        if let Some(msg) = err_msg {
            m.ui.import_status = Some((msg, true));
            m.ui.import_local_watch = None;
        } else if !added.is_empty() {
            m.ui.import_status = Some((format!("Imported plugin: {}", added.join(", ")), false));
            m.ui.import_local_watch = None;
        }
    }
    let ids: Vec<u64> = list.iter().filter_map(|p| p.asset_id).collect();
    m.want_icons(client.clone(), &ids);
    // Studio's window is titled "Plugin Management" (602x554, floating).
    let screen = ctx.content_rect();
    let max_w = (screen.width() - 16.0).max(280.0);
    let max_h = (screen.height() - 32.0).max(240.0);
    let win_w = 602.0_f32.min(max_w);
    let win_h = 554.0_f32.min(max_h);
    let def_pos = egui::pos2(
        (screen.center().x - win_w * 0.5).max(screen.min.x + 8.0),
        (screen.center().y - win_h * 0.5).max(screen.min.y + 8.0),
    );
    egui::Window::new("Plugin Management")
        .id(egui::Id::new("manage_plugins"))
        .open(&mut open)
        .default_pos(def_pos)
        .default_size([win_w, win_h])
        .min_width(480.0_f32.min(max_w))
        .collapsible(false)
        .show(ctx, |ui| {
            if m.ui.find {
                find_page(ui, m, client.clone());
                return;
            }
            if let Some(id) = m.ui.perms_page.clone() {
                perms_page(ui, m, &id);
                return;
            }
            let has_suite = !suite.is_empty() || suite_dir.is_some();
            if !has_suite {
                m.ui.tab = ManageTab::Plugins;
            }
            // Top bar: tab strip on the left, context actions on the right (or stacked
            // on narrow mobile screens so "Import Plugin…" is never clipped off-screen).
            let narrow_header = ui.available_width() < 520.0;
            ui.horizontal(|ui| {
                tab_button(
                    ui,
                    &mut m.ui.tab,
                    ManageTab::Plugins,
                    if list.is_empty() {
                        "Plugins".to_string()
                    } else {
                        format!("Plugins ({})", list.len())
                    },
                );
                if has_suite {
                    ui.add_space(4.0);
                    tab_button(
                        ui,
                        &mut m.ui.tab,
                        ManageTab::BuiltIn,
                        format!("Built-in ({})", suite.len()),
                    );
                }
                if m.ui.tab == ManageTab::Plugins {
                    if !narrow_header {
                        header_actions(ui, m, client.clone(), &list, false);
                    }
                } else {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        #[cfg(not(target_arch = "wasm32"))]
                        if let Some(dir) = suite_dir {
                            if ui
                                .small_button("Suite Folder…")
                                .on_hover_text(format!("Open {}", dir.display()))
                                .clicked()
                            {
                                actions.push(SuiteAction::OpenSuiteFolder(dir.to_path_buf()));
                            }
                        }
                    });
                }
            });
            if narrow_header && m.ui.tab == ManageTab::Plugins {
                ui.add_space(4.0);
                header_actions(ui, m, client.clone(), &list, true);
            }
            ui.add_space(6.0);
            let plugin_matches: Vec<&PluginSource> = if m.ui.tab == ManageTab::Plugins {
                let q = m.ui.plugin_filter.trim().to_ascii_lowercase();
                list.iter()
                    .filter(|p| {
                        let desc = plugin_description(m, p);
                        plugin_matches_filter(p, desc, &q)
                    })
                    .collect()
            } else {
                Vec::new()
            };
            match m.ui.tab {
                ManageTab::Plugins => {
                    let filtering = !m.ui.plugin_filter.trim().is_empty();
                    let count = filtering.then_some((plugin_matches.len(), list.len()));
                    filter_bar(
                        ui,
                        &mut m.ui.plugin_filter,
                        "Search plugins by name, creator, or ID…",
                        count,
                    );
                }
                ManageTab::BuiltIn => {
                    let q = m.ui.suite_filter.trim().to_ascii_lowercase();
                    let matched = suite
                        .iter()
                        .filter(|i| {
                            q.is_empty()
                                || i.name.to_ascii_lowercase().contains(&q)
                                || i.description.to_ascii_lowercase().contains(&q)
                        })
                        .count();
                    let count = (!q.is_empty()).then_some((matched, suite.len()));
                    filter_bar(
                        ui,
                        &mut m.ui.suite_filter,
                        "Search built-in plugins…",
                        count,
                    );
                }
            }
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(4.0);
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                match m.ui.tab {
                    ManageTab::BuiltIn => {
                        suite_section(ui, suite_dir, suite, &m.ui.suite_filter, &mut actions);
                    }
                    ManageTab::Plugins => {
                        if let Some((msg, is_err)) = m.ui.import_status.clone() {
                            let tint = if is_err { theme::error() } else { switch_green() };
                            egui::Frame::NONE
                                .fill(tint.gamma_multiply(0.16))
                                .stroke(egui::Stroke::new(1.0, tint.gamma_multiply(0.55)))
                                .corner_radius(4.0)
                                .inner_margin(egui::Margin::symmetric(8, 5))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(msg).small().color(tint));
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            if ui.small_button("×").on_hover_text("Dismiss").clicked() {
                                                m.ui.import_status = None;
                                            }
                                        });
                                    });
                                });
                            ui.add_space(4.0);
                        }
                        if !m.signed_in {
                            ui.label(
                                RichText::new("Signed out: installed plugins and updates need you to sign in (File > Account).")
                                    .small()
                                    .color(theme::warn()),
                            );
                        }
                        if !m.loading_on() {
                            ui.label(
                                RichText::new("Plugin loading is turned off for this run.")
                                    .small()
                                    .color(theme::warn()),
                            );
                        }
                        let installed: Vec<&PluginSource> =
                            plugin_matches.iter().copied().filter(|p| p.kind == PluginKind::Installed).collect();
                        let pending: Vec<&PluginSource> =
                            installed.iter().copied().filter(|p| p.has_update()).collect();
                        let current: Vec<&PluginSource> =
                            installed.iter().copied().filter(|p| !p.has_update()).collect();
                        let local: Vec<&PluginSource> =
                            plugin_matches.iter().copied().filter(|p| p.kind == PluginKind::Local).collect();
                        if list.is_empty() {
                            ui.add_space(24.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new("You don't have any plugins installed.").color(theme::text_dim()),
                                );
                                ui.add_space(10.0);
                                #[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
                                {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("Import Local Plugin (.rbxm / .lua)…").color(theme::text_on(accent_blue())),
                                            )
                                            .fill(accent_blue())
                                            .min_size(Vec2::new(210.0, 30.0)),
                                        )
                                        .clicked()
                                    {
                                        m.ui.arm_local_import_watch(&list);
                                        m.ui.import_local_requested = true;
                                    }
                                    ui.add_space(6.0);
                                }
                                if ui.button("Find Plugins in Creator Store").clicked() {
                                    m.ui.find = true;
                                }
                            });
                        } else if installed.is_empty() && local.is_empty() {
                            let q = m.ui.plugin_filter.trim().to_string();
                            ui.add_space(24.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new(format!("No plugins match \"{q}\".")).color(theme::text_dim()),
                                );
                                ui.add_space(8.0);
                                if ui.button("Clear search").clicked() {
                                    m.ui.plugin_filter.clear();
                                }
                                if !q.is_empty() {
                                    ui.add_space(4.0);
                                    if ui.button(format!("Search Creator Store for \"{q}\"")).clicked() {
                                        m.ui.query = q.clone();
                                        m.ui.find = true;
                                        m.search(client.clone(), q);
                                    }
                                }
                            });
                        }
                        for (title, group) in [
                            ("Pending updates", pending),
                            ("Up to date", current),
                            ("Local plugins", local),
                        ] {
                            if group.is_empty() {
                                continue;
                            }
                            ui.add_space(6.0);
                            ui.label(RichText::new(title).size(15.0));
                            if title == "Local plugins" {
                                #[cfg(target_arch = "wasm32")]
                                let subtitle = "Stored locally in this browser (IndexedDB)".to_string();
                                #[cfg(not(target_arch = "wasm32"))]
                                let subtitle = m.store.plugins_dir.display().to_string();
                                ui.label(
                                    RichText::new(subtitle)
                                        .small()
                                        .color(theme::text_dim()),
                                );
                            }
                            ui.add_space(4.0);
                            for p in group {
                                ui.push_id(&p.id, |ui| {
                                    card(ui, m, client.clone(), p);
                                });
                            }
                        }
                    }
                }
                ui.add_space(12.0);
            });
        });
    m.ui.open = open;
    if !m.ui.open {
        m.ui.confirm_remove = None;
        m.ui.confirm_remove_opened_frame = None;
    }
    details_window(ctx, m);
    remove_confirm(ctx, m, client);
    import_window(ctx, m);
    actions
}

fn plugin_description<'a>(m: &'a PluginManager, p: &PluginSource) -> &'a str {
    p.asset_id
        .and_then(|a| m.store.meta.plugin_metadata.iter().find(|x| x.plugin_asset_id == a))
        .map(|x| x.description.as_str())
        .unwrap_or("")
}

fn plugin_matches_filter(p: &PluginSource, desc: &str, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    let name = p.name.to_ascii_lowercase();
    let creator = p.creator.as_deref().unwrap_or("").to_ascii_lowercase();
    let id = p.id.to_ascii_lowercase();
    let asset = p.asset_id.map(|a| a.to_string()).unwrap_or_default();
    let desc_l = desc.to_ascii_lowercase();
    query_lower.split_whitespace().all(|tok| {
        name.contains(tok)
            || creator.contains(tok)
            || id.contains(tok)
            || asset.contains(tok)
            || desc_l.contains(tok)
    })
}

fn filter_bar(ui: &mut egui::Ui, value: &mut String, hint: &str, count: Option<(usize, usize)>) {
    ui.horizontal(|ui| {
        let (icon_r, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
        rustudio_engine::ti::paint(ui.painter(), icon_r.shrink(1.0), "search", theme::text_dim());
        let reserve = if value.is_empty() { 0.0 } else { 92.0 };
        let w = (ui.available_width() - reserve).max(120.0);
        let resp = ui.add(
            egui::TextEdit::singleline(value)
                .hint_text(hint)
                .desired_width(w),
        );
        if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            value.clear();
        }
        if !value.is_empty() {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("×").on_hover_text("Clear search").clicked() {
                    value.clear();
                }
                if let Some((shown, total)) = count {
                    ui.label(
                        RichText::new(format!("{shown} of {total}"))
                            .small()
                            .color(theme::text_dim()),
                    );
                }
            });
        }
    });
}

fn tab_button(ui: &mut egui::Ui, active: &mut ManageTab, target: ManageTab, label: String) {
    let selected = *active == target;
    let fill = if selected {
        if theme::is_dark() { theme::active_tab() } else { theme::select_bg() }
    } else {
        Color32::TRANSPARENT
    };
    let text_color = if selected {
        if theme::is_dark() { theme::selection_text() } else { theme::text() }
    } else {
        theme::text_dim()
    };
    let btn = egui::Button::new(RichText::new(label).size(14.0).strong().color(text_color))
        .fill(fill)
        .corner_radius(4.0)
        .min_size(Vec2::new(0.0, 26.0));
    if ui.add(btn).clicked() {
        *active = target;
    }
}

fn suite_section(
    ui: &mut egui::Ui,
    suite_dir: Option<&Path>,
    suite: &[SuiteItem],
    filter: &str,
    actions: &mut Vec<SuiteAction>,
) {
    let q = filter.trim().to_ascii_lowercase();
    let matches = |item: &SuiteItem| {
        q.is_empty()
            || item.name.to_ascii_lowercase().contains(&q)
            || item.description.to_ascii_lowercase().contains(&q)
    };
    let luau: Vec<&SuiteItem> = suite
        .iter()
        .filter(|i| i.kind == SuiteItemKind::BundledLuau && matches(i))
        .collect();
    let rust: Vec<&SuiteItem> = suite
        .iter()
        .filter(|i| i.kind == SuiteItemKind::NativeRust && matches(i))
        .collect();

    #[cfg(not(target_arch = "wasm32"))]
    if let Some(dir) = suite_dir {
        ui.label(
            RichText::new(format!("Suite folder: {}", dir.display()))
                .small()
                .color(theme::text_dim()),
        );
        ui.add_space(4.0);
    }
    #[cfg(target_arch = "wasm32")]
    let _ = suite_dir;

    if luau.is_empty() && rust.is_empty() {
        ui.add_space(16.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("No matching built-in plugins.").color(theme::text_dim()));
        });
        return;
    }

    for (heading, items) in [
        (format!("Luau / Vide ({})", luau.len()), luau),
        (format!("Native Rust ({})", rust.len()), rust),
    ] {
        if items.is_empty() {
            continue;
        }
        ui.add_space(4.0);
        ui.label(RichText::new(heading).small().strong().color(theme::text_dim()));
        ui.add_space(2.0);
        for (idx, item) in items.iter().enumerate() {
            suite_row(ui, item, idx % 2 == 1, actions);
        }
        ui.add_space(6.0);
    }
}

fn suite_row(ui: &mut egui::Ui, item: &SuiteItem, alt: bool, actions: &mut Vec<SuiteAction>) {
    let frame = egui::Frame::NONE
        .fill(if alt { theme::faint_bg() } else { Color32::TRANSPARENT })
        .corner_radius(3.0)
        .inner_margin(egui::Margin::symmetric(8, 4));
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let right_w = if item.kind == SuiteItemKind::BundledLuau { 104.0 } else { 44.0 };
            let text_w = (ui.available_width() - right_w).max(160.0);
            ui.allocate_ui_with_layout(Vec2::new(text_w, 18.0), Layout::left_to_right(Align::Center), |ui| {
                ui.set_max_width(text_w);
                let name_color = if item.enabled && !item.overridden_by_roblox {
                    theme::text()
                } else {
                    theme::text_dim()
                };
                let name_resp = ui.label(RichText::new(&item.name).size(13.0).strong().color(name_color));
                if !item.description.is_empty() {
                    name_resp.on_hover_text(&item.description);
                    ui.add(
                        egui::Label::new(
                            RichText::new(&item.description).small().color(theme::text_dim()),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&item.description);
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let interactive = !item.overridden_by_roblox;
                let resp = switch_compact(ui, item.enabled && interactive, interactive);
                if interactive && resp.clicked() {
                    let next = !item.enabled;
                    match item.kind {
                        SuiteItemKind::NativeRust => actions.push(SuiteAction::ToggleNative(item.id.clone(), next)),
                        SuiteItemKind::BundledLuau => {
                            if let Some(p) = &item.path {
                                actions.push(SuiteAction::ToggleBundled(p.clone(), next));
                            }
                        }
                    }
                }
                if item.kind == SuiteItemKind::BundledLuau && item.enabled {
                    if let Some(p) = &item.path {
                        ui.add_space(4.0);
                        if ui.add(egui::Button::new(RichText::new("Reload").small()).min_size(Vec2::new(0.0, 18.0))).clicked() {
                            actions.push(SuiteAction::ReloadBundled(p.clone()));
                        }
                    }
                }
            });
        });
        if item.overridden_by_roblox {
            ui.label(
                RichText::new("Using Roblox's built-in plugin (change in Studio Settings > rustudio)")
                    .small()
                    .color(theme::warn()),
            );
        }
        for e in &item.errors {
            ui.label(RichText::new(e).small().color(theme::error()));
        }
    });
}

fn header_actions(
    ui: &mut egui::Ui,
    m: &mut PluginManager,
    client: Option<SharedClient>,
    list: &[PluginSource],
    narrow: bool,
) {
    let syncing = is_syncing(m, client.as_ref());
    let sync_err = match &m.synced {
        Some(Err(e)) => Some(e.clone()),
        _ => None,
    };
    let blue = accent_blue();
    let on_blue = theme::text_on(blue);
    let draw_items = |ui: &mut egui::Ui| {
        #[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
        if ui
            .add(
                egui::Button::new(RichText::new("Import Local Plugin…").small().color(on_blue))
                    .fill(blue)
                    .min_size(Vec2::new(0.0, 26.0)),
            )
            .on_hover_text("Load a local .lua, .luau, .rbxm, or .rbxmx plugin file")
            .clicked()
        {
            m.ui.arm_local_import_watch(list);
            m.ui.import_local_requested = true;
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
        if ui.small_button("Import from Studio…").clicked() {
            m.ui.import_open = true;
        }
        let n = list.iter().filter(|p| p.has_update()).count();
        if ui
            .add_enabled(
                n > 0 && client.is_some(),
                egui::Button::new("Update all").min_size(Vec2::new(88.0, 26.0)),
            )
            .clicked()
        {
            m.update_all(client.clone());
        }
        // "+": find plugins (Studio opens the Toolbox's Plugins; rustudio
        // searches the Creator Store here).
        let plus = ui.add(
            egui::Button::new(RichText::new("+").strong().color(on_blue).size(16.0))
                .fill(blue)
                .min_size(Vec2::new(26.0, 26.0)),
        );
        if plus.on_hover_text("Find Plugins").clicked() {
            m.ui.find = true;
        }
        if syncing {
            ui.add(egui::Spinner::new().size(14.0))
                .on_hover_text("Syncing installed plugins…");
        } else {
            if let Some(e) = &sync_err {
                ui.label(RichText::new("⚠").color(theme::warn())).on_hover_text(e);
            }
            if m.signed_in {
                if let Some(c) = client.clone() {
                    if ui
                        .add(egui::Button::new(RichText::new("↻").size(14.0)).min_size(Vec2::new(26.0, 26.0)))
                        .on_hover_text("Refresh plugins from Roblox")
                        .clicked()
                    {
                        m.sync(c);
                    }
                }
            }
        }
    };
    if narrow {
        ui.horizontal_wrapped(draw_items);
    } else {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            // Right-to-left keeps `+` at the far right, matching desktop Studio.
            let plus = ui.add(
                egui::Button::new(RichText::new("+").strong().color(on_blue).size(16.0))
                    .fill(blue)
                    .min_size(Vec2::new(26.0, 26.0)),
            );
            if plus.on_hover_text("Find Plugins").clicked() {
                m.ui.find = true;
            }
            let n = list.iter().filter(|p| p.has_update()).count();
            if ui
                .add_enabled(
                    n > 0 && client.is_some(),
                    egui::Button::new("Update all").min_size(Vec2::new(88.0, 26.0)),
                )
                .clicked()
            {
                m.update_all(client.clone());
            }
            #[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
            if ui
                .small_button("Import Local Plugin…")
                .on_hover_text("Load a local .lua, .luau, .rbxm, or .rbxmx plugin file")
                .clicked()
            {
                m.ui.arm_local_import_watch(list);
                m.ui.import_local_requested = true;
            }
            #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
            if ui.small_button("Import from Studio…").clicked() {
                m.ui.import_open = true;
            }
            if syncing {
                ui.add(egui::Spinner::new().size(14.0))
                    .on_hover_text("Syncing installed plugins…");
            } else {
                if m.signed_in {
                    if let Some(c) = client.clone() {
                        if ui
                            .add(egui::Button::new(RichText::new("↻").size(14.0)).min_size(Vec2::new(26.0, 26.0)))
                            .on_hover_text("Refresh plugins from Roblox")
                            .clicked()
                        {
                            m.sync(c);
                        }
                    }
                }
                if let Some(e) = &sync_err {
                    ui.label(RichText::new("⚠").color(theme::warn())).on_hover_text(e);
                }
            }
        });
    }
}

fn card(ui: &mut egui::Ui, m: &mut PluginManager, client: Option<SharedClient>, p: &PluginSource) {
    let ctx = ui.ctx().clone();
    let desc = p
        .asset_id
        .and_then(|a| m.store.meta.plugin_metadata.iter().find(|x| x.plugin_asset_id == a))
        .map(|x| x.description.clone())
        .unwrap_or_default();
    ui.add_space(4.0);
    ui.horizontal_top(|ui| {
        // Icon (58 px in Studio).
        let (r, _) = ui.allocate_exact_size(Vec2::splat(58.0), Sense::hover());
        match p.asset_id.and_then(|a| m.ui.icon(&ctx, &m.icons, a)) {
            Some(t) => {
                ui.painter().image(t.id(), r, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
            }
            None => {
                ui.painter().rect_filled(r, 2.0, theme::panel_alt());
                rustudio_engine::ti::paint(ui.painter(), r.shrink(14.0), if p.kind == PluginKind::Local { "file" } else { "plug" }, theme::text_dim());
            }
        }
        ui.add_space(14.0);
        let right_w = if p.has_update() {
            if ui.available_width() < 360.0 { 160.0 } else { 220.0 }
        } else {
            104.0
        };
        let text_w = (ui.available_width() - right_w).max(110.0);
        ui.vertical(|ui| {
            ui.set_width(text_w);
            ui.label(RichText::new(&p.name).size(15.0));
            match (&p.creator, p.kind) {
                (Some(c), _) => {
                    ui.label(RichText::new(c).small().color(link_color()));
                }
                (None, PluginKind::Local) => {
                    ui.label(RichText::new(p.id.trim_start_matches("user_")).small().color(theme::text_dim()));
                }
                _ => {}
            }
            if !desc.is_empty() {
                let one: String = desc.split_whitespace().collect::<Vec<_>>().join(" ");
                ui.add(egui::Label::new(RichText::new(one).small()).truncate());
            }
            perm_summary(ui, m, p);
            if p.kind == PluginKind::Installed {
                ui.horizontal(|ui| {
                    let mut auto = p.auto_update;
                    if ui.checkbox(&mut auto, RichText::new("Auto Update").small()).changed() {
                        if let Some(a) = p.asset_id {
                            m.set_auto_update(client.clone(), a, auto);
                        }
                    }
                    if let Some(u) = &p.updated {
                        ui.label(RichText::new(format!("|  Last updated on {}", date(u))).small());
                    }
                });
            }
            if p.moderated {
                ui.label(RichText::new("This plugin was moderated.").small().color(theme::error()));
            }
            if !p.present && p.kind == PluginKind::Installed {
                let t = if m.busy.contains(&p.id) { "Downloading…" } else { "Not downloaded yet (turn it on to download)" };
                ui.label(RichText::new(t).small().color(theme::text_dim()));
            }
            if let Some(e) = m.errors.get(&p.id) {
                ui.label(RichText::new(e).small().color(theme::error()));
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            ui.add_space(4.0);
            let dots = ui.add(egui::Button::new("···").min_size(Vec2::new(28.0, 28.0)));
            egui::Popup::menu(&dots).show(|ui| {
                if ui.button("Details").clicked() {
                    match p.asset_id {
                        Some(a) => ui.ctx().open_url(egui::OpenUrl::new_tab(format!("https://create.roblox.com/store/asset/{a}"))),
                        None => m.ui.details = Some(p.id.clone()),
                    }
                    ui.close();
                }
                match (p.kind, p.asset_id) {
                    (PluginKind::Installed, Some(a)) => {
                        if ui.button("Uninstall").clicked() {
                            m.ui.confirm_remove = Some(a);
                            m.ui.confirm_remove_opened_frame = Some(ui.ctx().cumulative_frame_nr());
                            ui.close();
                        }
                    }
                    _ => {
                        #[cfg(target_arch = "wasm32")]
                        {
                            if ui.button("Download").clicked() {
                                if let Some(bytes) = super::web_fs::read(&p.path) {
                                    let filename = p
                                        .path
                                        .file_name()
                                        .map(|n| n.to_string_lossy().into_owned())
                                        .unwrap_or_else(|| format!("{}.rbxm", p.name));
                                    crate::file_dialog::download_bytes(&filename, &bytes);
                                }
                                ui.close();
                            }
                            if ui.button("Remove").clicked() {
                                m.remove_local(&p.id);
                                ui.close();
                            }
                        }
                        #[cfg(any(target_os = "android", target_os = "ios"))]
                        if ui.button("Remove").clicked() {
                            m.remove_local(&p.id);
                            ui.close();
                        }
                        #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
                        if ui.button("Show in Plugins Folder").clicked() {
                            open_plugins_folder(m);
                            ui.close();
                        }
                    }
                }
            });
            ui.add_space(10.0);
            let resp = switch(ui, p.enabled, !p.moderated);
            if resp.clicked() {
                m.set_enabled(client.clone(), &p.id, !p.enabled);
            }
            if p.has_update() {
                ui.add_space(10.0);
                ui.vertical(|ui| {
                    let busy = m.busy.contains(&p.id);
                    let b = egui::Button::new(if busy { "Updating…" } else { "Update" }).min_size(Vec2::new(96.0, 28.0));
                    if ui.add_enabled(!busy && client.is_some(), b).clicked() {
                        m.update(client.clone(), p.asset_id.unwrap());
                    }
                    if let Some(u) = &p.updated {
                        ui.label(RichText::new(format!("Updated: {}", date(u))).size(10.0));
                    }
                });
            }
        });
    });
    ui.add_space(6.0);
    ui.separator();
}

/// Studio's permission line: "No Permissions Requested", or
/// "HTTP Requests ✓N | Script Injection Allowed | ✎".
fn perm_summary(ui: &mut egui::Ui, m: &mut PluginManager, p: &PluginSource) {
    let perms = permissions::global().lock().ok().and_then(|g| g.plugins.get(&p.id).cloned()).unwrap_or_default();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        if perms.script_injection.is_none() && perms.http.is_empty() {
            ui.label(RichText::new("No Permissions Requested").small());
            return;
        }
        if !perms.http.is_empty() {
            let ok = perms.http.values().filter(|v| **v).count();
            ui.label(RichText::new("HTTP Requests").small());
            ui.label(rustudio_engine::ti::text("check", 12.0));
            ui.label(RichText::new(ok.to_string()).small());
            ui.label(RichText::new("|").small().color(theme::text_dim()));
        }
        if let Some(si) = perms.script_injection {
            ui.label(RichText::new(if si { "Script Injection Allowed" } else { "Script Injection Denied" }).small());
            ui.label(RichText::new("|").small().color(theme::text_dim()));
        }
        if ui.small_button(rustudio_engine::ti::text("pencil", 12.0)).on_hover_text("Edit permissions").clicked() {
            m.ui.perms_page = Some(p.id.clone());
        }
    });
}

/// Studio's permissions page: back arrow, the plugin, its HTTP domains
/// (checkboxes) and the Script Injection switch.
fn perms_page(ui: &mut egui::Ui, m: &mut PluginManager, id: &str) {
    let name = m.store.get(id).map(|p| p.name).unwrap_or_else(|| id.to_string());
    ui.horizontal(|ui| {
        if ui.button("←").clicked() {
            m.ui.perms_page = None;
        }
        ui.separator();
        ui.label(RichText::new(name).strong());
    });
    ui.separator();
    let Ok(mut g) = permissions::global().lock() else { return };
    let perms = g.plugins.get(id).cloned().unwrap_or_default();
    egui::Grid::new("perm-page").num_columns(2).spacing([40.0, 6.0]).show(ui, |ui| {
        ui.label("HTTP Requests");
        ui.vertical(|ui| {
            if perms.http.is_empty() {
                ui.label(RichText::new("None requested").small().color(theme::text_dim()));
            }
            for (d, allowed) in &perms.http {
                let mut on = *allowed;
                if ui.checkbox(&mut on, RichText::new(d).small()).changed() {
                    g.set_http(id, d, on);
                }
            }
            ui.add_space(6.0);
            ui.label(
                RichText::new("By allowing HTTP requests, 3rd party developers are able to gather information on your machine. These might be harmless (such as crash logs) or malicious (such as gathering information on your game's scripts). Disabling HTTP requests might result in a non-working plugin.")
                    .small()
                    .color(theme::text_dim()),
            );
        });
        ui.end_row();
        ui.label("Script Injection");
        let on = perms.script_injection.unwrap_or(false);
        if switch(ui, on, true).clicked() {
            g.set_script_injection(id, !on);
        }
        ui.end_row();
    });
}

fn find_page(ui: &mut egui::Ui, m: &mut PluginManager, client: Option<SharedClient>) {
    ui.horizontal(|ui| {
        if ui.button("‹ Back").clicked() {
            m.ui.find = false;
        }
        ui.label(RichText::new("Find Plugins").strong());
    });
    ui.horizontal(|ui| {
        let r = ui.add(egui::TextEdit::singleline(&mut m.ui.query).hint_text("Search the Creator Store").desired_width(260.0));
        if r.gained_focus() {
            crate::android_bridge::show_keyboard_now();
        }
        let enter = (r.lost_focus() || r.has_focus()) && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let go = ui.button("Search").clicked() || enter;
        if go && !m.ui.query.trim().is_empty() {
            r.surrender_focus();
            crate::android_bridge::hide_keyboard_now();
            let q = m.ui.query.trim().to_string();
            m.search(client.clone(), q);
        }
        if m.searching {
            ui.spinner();
        }
    });
    ui.horizontal(|ui| {
        ui.label(RichText::new("Install by asset id").small());
        ui.add(egui::TextEdit::singleline(&mut m.ui.install_id).desired_width(140.0));
        let id = m.ui.install_id.trim().parse::<u64>().ok();
        if ui.add_enabled(id.is_some() && client.is_some(), egui::Button::new("Install")).clicked() {
            m.install(client.clone(), id.unwrap());
        }
    });
    ui.separator();
    let installed: std::collections::HashSet<u64> = m.store.list().iter().filter_map(|p| p.asset_id).collect();
    let hits = match &m.search {
        Some((_, Ok(page))) => page.hits.clone(),
        Some((_, Err(e))) => {
            ui.label(RichText::new(e).color(theme::error()));
            Vec::new()
        }
        None => Vec::new(),
    };
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        for h in hits {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(&h.name).strong());
                    let votes = h.up_percent.map(|p| format!("  ·  {p}% liked")).unwrap_or_default();
                    let unverified = if !h.verified { "  ·  Unverified creator" } else { "" };
                    ui.label(RichText::new(format!("By {}{}{}", h.creator_name, unverified, votes)).small().color(theme::text_dim()));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let id = super::cloud_id(h.id);
                    if installed.contains(&h.id) {
                        ui.label(RichText::new("Installed").small().color(theme::text_dim()));
                    } else if m.busy.contains(&id) {
                        ui.spinner();
                    } else if h.is_free {
                        if ui.button("Install").clicked() {
                            m.install(client.clone(), h.id);
                        }
                    } else {
                        // Paid plugins owned in the user's Roblox inventory can be
                        // installed directly without buying again; keep Buy… beside
                        // Install for unowned plugins.
                        if ui.button("Buy…").on_hover_text("Buy on the Creator Store website if you don't own it yet").clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(format!("https://create.roblox.com/store/asset/{}", h.id)));
                        }
                        if ui
                            .add_enabled(client.is_some(), egui::Button::new("Install"))
                            .on_hover_text("Install if you already own this plugin")
                            .clicked()
                        {
                            m.install(client.clone(), h.id);
                        }
                    }
                    if let Some(e) = m.errors.get(&id) {
                        ui.label(RichText::new(e).small().color(theme::error()));
                    }
                });
            });
            ui.separator();
        }
        ui.add_space(12.0);
    });
}

fn details_window(ctx: &egui::Context, m: &mut PluginManager) {
    let Some(id) = m.ui.details.clone() else { return };
    let Some(p) = m.store.get(&id) else {
        m.ui.details = None;
        return;
    };
    let desc = m.store.meta.plugin_metadata.iter().find(|x| Some(x.plugin_asset_id) == p.asset_id).map(|x| x.description.clone()).unwrap_or_default();
    let mut open = true;
    let screen = ctx.content_rect();
    let win_w = 380.0_f32.min((screen.width() - 24.0).max(260.0));
    let def_pos = egui::pos2(
        (screen.center().x - win_w * 0.5).max(screen.min.x + 8.0),
        (screen.center().y - 160.0).max(screen.min.y + 8.0),
    );
    egui::Window::new(format!("{} - Details", p.name))
        .open(&mut open)
        .order(egui::Order::Foreground)
        .default_pos(def_pos)
        .default_width(win_w)
        .collapsible(false)
        .show(ctx, |ui| {
        egui::Grid::new("plugin-details").num_columns(2).show(ui, |ui| {
            let mut row = |k: &str, v: String| {
                ui.label(RichText::new(k).color(theme::text_dim()));
                ui.label(v);
                ui.end_row();
            };
            row("Id", p.id.clone());
            row("Kind", p.kind_label().into());
            if let Some(c) = &p.creator {
                row("Creator", c.clone());
            }
            if let Some(v) = p.version {
                row("Version", v.to_string());
            }
            if let Some(l) = p.latest_version {
                row("Newest version", l.to_string());
            }
            if let Some(u) = &p.updated {
                row("Updated", date(u));
            }
            row("File", p.path.display().to_string());
            row("Settings", p.settings_path.display().to_string());
        });
        if !desc.is_empty() {
            ui.separator();
            egui::ScrollArea::vertical().max_height(200.0).show(ui, |ui| ui.label(desc));
        }
    });
    if !open {
        m.ui.details = None;
    }
}

fn remove_confirm(ctx: &egui::Context, m: &mut PluginManager, client: Option<SharedClient>) {
    let Some(a) = m.ui.confirm_remove else { return };
    let name = m.store.get(&super::cloud_id(a)).map(|p| p.name).unwrap_or_else(|| a.to_string());
    let modal_id = egui::Id::new("plugin_remove_confirm");
    let opened_this_frame = m.ui.confirm_remove_opened_frame == Some(ctx.cumulative_frame_nr());
    let max_w = (ctx.content_rect().width() - 32.0).clamp(240.0, 360.0);
    let mut confirm = false;
    let mut cancel = false;
    let modal = egui::Modal::new(modal_id).show(ctx, |ui| {
        ui.set_max_width(max_w);
        ui.set_min_width(max_w.min(260.0));
        ui.label(RichText::new("Uninstall Plugin").size(15.0).strong());
        ui.add_space(4.0);
        ui.add(egui::Label::new(format!("Uninstall {name}?")).wrap());
        ui.add_space(4.0);
        ui.add(
            egui::Label::new(
                RichText::new(
                    "Your Roblox inventory keeps ownership; install it again anytime from Find Plugins.",
                )
                .small()
                .color(theme::text_dim()),
            )
            .wrap(),
        );
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let uninstall_btn = egui::Button::new(
                RichText::new("Uninstall").color(theme::text_on(theme::error())).strong(),
            )
            .fill(theme::error())
            .min_size(Vec2::new(96.0, 30.0));
            let uninstall_resp = ui.add(uninstall_btn);
            #[cfg(test)]
            ctx.data_mut(|d| {
                d.insert_temp(
                    egui::Id::new("test_plugin_remove_confirm_btn_rect"),
                    uninstall_resp.rect,
                );
            });
            if uninstall_resp.clicked() {
                confirm = true;
            }
            if ui
                .add(egui::Button::new("Cancel").min_size(Vec2::new(84.0, 30.0)))
                .clicked()
            {
                cancel = true;
            }
        });
    });
    if opened_this_frame {
        ctx.move_to_top(egui::LayerId::new(egui::Order::Foreground, modal_id));
    }
    if confirm {
        m.remove(client, a);
        m.ui.confirm_remove = None;
        m.ui.confirm_remove_opened_frame = None;
    } else if cancel || (!opened_this_frame && modal.should_close()) {
        m.ui.confirm_remove = None;
        m.ui.confirm_remove_opened_frame = None;
    }
}

#[cfg(target_arch = "wasm32")]
fn import_window(_ctx: &egui::Context, m: &mut PluginManager) {
    m.ui.import_open = false;
}

#[cfg(not(target_arch = "wasm32"))]
fn import_window(ctx: &egui::Context, m: &mut PluginManager) {
    if !m.ui.import_open {
        return;
    }
    let mut open = true;
    let screen = ctx.content_rect();
    let win_w = 460.0_f32.min((screen.width() - 24.0).max(280.0));
    let def_pos = egui::pos2(
        (screen.center().x - win_w * 0.5).max(screen.min.x + 8.0),
        (screen.center().y - 150.0).max(screen.min.y + 8.0),
    );
    egui::Window::new("Import Plugins from Studio")
        .open(&mut open)
        .order(egui::Order::Foreground)
        .default_pos(def_pos)
        .collapsible(false)
        .default_width(win_w)
        .show(ctx, |ui| {
        ui.label("Copies the local and installed plugins (and their settings) of a Roblox Studio install into rustudio. Studio's files are only read.");
        ui.separator();
        let found = super::import::detect();
        if found.is_empty() {
            ui.label(RichText::new("No Studio install found.").color(theme::text_dim()));
        }
        for s in &found {
            let plan = super::import::plan(s, m.store.user_id);
            ui.horizontal(|ui| {
                ui.label(RichText::new(&s.label).strong());
                ui.label(RichText::new(format!("{} item(s)", plan.len())).small().color(theme::text_dim()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add_enabled(!plan.is_empty(), egui::Button::new("Import")).clicked() {
                        let rep = super::import::run(&mut m.store, &plan);
                        let report = format!(
                            "{}: copied {}, already there {}, failed {}{}",
                            s.label,
                            rep.copied.len(),
                            rep.skipped.len(),
                            rep.failed.len(),
                            rep.failed.first().map(|f| format!(" ({f})")).unwrap_or_default()
                        );
                        m.ui.import_status = Some((report.clone(), !rep.failed.is_empty()));
                        m.ui.import_report = Some(report);
                        m.queue_startup();
                    }
                });
            });
        }
        if let Some(r) = &m.ui.import_report {
            ui.separator();
            ui.label(r);
        }
    });
    m.ui.import_open = open;
}

/// Studio's permission prompts for running plugins.
fn prompts(ctx: &egui::Context) {
    let first = permissions::global().lock().ok().and_then(|g| g.prompts.first().cloned());
    let Some(p) = first else { return };
    let text = match &p.ask {
        Ask::Http(d) => format!("\"{}\" is requesting permission to make HTTP requests to {d}.", p.plugin_name),
        Ask::ScriptInjection => format!("\"{}\" is requesting permission to inject scripts (create or change scripts).", p.plugin_name),
    };
    egui::Window::new("Plugin Permission")
        .order(egui::Order::Foreground)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
        ui.label(text);
        ui.label(RichText::new("You can change this later in Plugins > Manage Plugins.").small().color(theme::text_dim()));
        ui.horizontal(|ui| {
            if ui.button("Allow").clicked() {
                if let Ok(mut g) = permissions::global().lock() {
                    g.answer(&p, true);
                }
            }
            if ui.button("Deny").clicked() {
                if let Ok(mut g) = permissions::global().lock() {
                    g.answer(&p, false);
                }
            }
        });
    });
}

fn publish_dialog(ctx: &egui::Context, m: &mut PluginManager, client: Option<SharedClient>) {
    let Some(d) = m.ui.publish.as_mut() else { return };
    let mut close = false;
    let mut send = None;
    egui::Window::new("Publish as Plugin")
        .order(egui::Order::Foreground)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
        egui::Grid::new("publish-plugin").num_columns(2).show(ui, |ui| {
            ui.label("Name");
            ui.text_edit_singleline(&mut d.name);
            ui.end_row();
            ui.label("Description");
            ui.text_edit_multiline(&mut d.description);
            ui.end_row();
            ui.label("Creator");
            ui.label(&d.creator);
            ui.end_row();
            ui.label("Overwrite");
            ui.add(egui::TextEdit::singleline(&mut d.overwrite).hint_text("asset id (empty: new plugin)"));
            ui.end_row();
        });
        ui.label(RichText::new("The plugin is published private, not for sale.").small().color(theme::text_dim()));
        if let Some(e) = &d.error {
            ui.label(RichText::new(e).color(theme::error()));
        }
        ui.horizontal(|ui| {
            let busy = m.publishing;
            if ui.add_enabled(!busy && !d.name.trim().is_empty(), egui::Button::new("Publish")).clicked() {
                let ow = d.overwrite.trim();
                match (ow.is_empty(), ow.parse::<u64>()) {
                    (true, _) => send = Some(None),
                    (false, Ok(id)) => send = Some(Some(id)),
                    (false, Err(_)) => d.error = Some("Overwrite: an asset id (digits)".into()),
                }
            }
            if busy {
                ui.spinner();
            }
            if ui.button("Cancel").clicked() {
                close = true;
            }
        });
    });
    if let Some(overwrite) = send {
        let d = m.ui.publish.take().unwrap();
        let req = rustudio_account::plugins::PublishRequest { overwrite, name: d.name.trim().to_string(), description: d.description, group_id: None };
        m.publish(client, req, d.rbxm);
    } else if close {
        m.ui.publish = None;
    }
}

/// Plugins Folder: opens the local Plugins folder in the file manager
/// (made if missing).
pub fn open_plugins_folder(m: &mut PluginManager) {
    #[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
    {
        let list = m.store.list();
        m.ui.arm_local_import_watch(&list);
        m.ui.import_local_requested = true;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
    match m.store.ensure_plugins_dir() {
        Ok(d) => {
            if std::env::var_os("RUSTUDIO_NO_OPEN").is_none() {
                let _ = rustudio_core::platform::open_path(&d);
            }
            m.lines.push(super::manager::Line { level: super::watcher::Level::Info, text: format!("Plugins folder: {}", d.display()) });
        }
        Err(e) => m.lines.push(super::manager::Line { level: super::watcher::Level::Error, text: format!("Plugins folder: {e}") }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_plugin() -> PluginSource {
        PluginSource {
            id: "cloud_4725618216".into(),
            kind: PluginKind::Installed,
            asset_id: Some(4725618216),
            name: "Moon Animator 2".into(),
            creator: Some("xsixx".into()),
            version: Some(12),
            latest_version: Some(12),
            updated: None,
            enabled: true,
            auto_update: true,
            moderated: false,
            present: true,
            path: PathBuf::from("/tmp/moon.rbxm"),
            settings_path: PathBuf::from("/tmp/moon.json"),
        }
    }

    #[test]
    fn plugin_filter_matches_name_creator_id_and_description() {
        let p = sample_plugin();
        let desc = "Animate characters and cameras in Roblox Studio";
        assert!(plugin_matches_filter(&p, desc, ""));
        assert!(plugin_matches_filter(&p, desc, "moon"));
        assert!(plugin_matches_filter(&p, desc, "xsixx"));
        assert!(plugin_matches_filter(&p, desc, "4725618216"));
        assert!(plugin_matches_filter(&p, desc, "cameras"));
        assert!(plugin_matches_filter(&p, desc, "moon xsixx"));
        assert!(!plugin_matches_filter(&p, desc, "moon terrain"));
        assert!(!plugin_matches_filter(&p, desc, "archimedes"));
    }

    #[test]
    fn spinner_only_shown_when_actually_syncing() {
        let mut m = PluginManager::default();
        // Signed out, no client, loading disabled (NoRuntime): never syncing.
        assert!(!is_syncing(&m, None));
        m.signed_in = true;
        m.store.user_id = 42;
        // Still false when runtime loading is off or client is absent.
        assert!(!is_syncing(&m, None));
        m.synced = Some(Ok(()));
        assert!(!is_syncing(&m, None));
    }

    #[test]
    fn uninstall_confirm_modal_renders_above_manage_plugins_on_mobile_and_uninstalls() {
        use super::super::runtime::NoRuntime;
        use super::super::tests::{tiny_rbxm, tmp};
        use super::super::{InstalledMeta, Store};

        let root = tmp("ui-uninstall-mobile");
        let mut store = Store::open(root.clone(), root.join("Plugins"), 1);
        store
            .install_bytes(
                InstalledMeta {
                    plugin_asset_id: 4242,
                    asset_version_id: 100,
                    enabled: true,
                    plugin_name: "Eclipse Animator".into(),
                    ..Default::default()
                },
                &tiny_rbxm(),
            )
            .unwrap();
        let mut m = PluginManager::new(store, Box::new(NoRuntime::default()));
        m.ui.open = true;

        let ctx = egui::Context::default();
        rustudio_engine::ti::install(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(390.0, 844.0));
        let run_frame = |m: &mut PluginManager, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                show(ui.ctx(), m, None);
            });
            out.textures_delta.clear();
        };

        // Frame 1: open Manage Plugins on a narrow mobile viewport.
        run_frame(&mut m, vec![]);
        let manage_layer = egui::LayerId::new(egui::Order::Middle, egui::Id::new("manage_plugins"));
        let confirm_layer =
            egui::LayerId::new(egui::Order::Foreground, egui::Id::new("plugin_remove_confirm"));
        assert!(ctx.memory(|mem| mem.areas().is_visible(&manage_layer)));

        // Trigger the uninstall confirmation just like clicking `··· -> Uninstall`,
        // then run two frames so the centered modal completes its sizing pass.
        m.ui.confirm_remove = Some(4242);
        m.ui.confirm_remove_opened_frame = Some(ctx.cumulative_frame_nr() + 1);
        run_frame(&mut m, vec![]);
        run_frame(&mut m, vec![]);

        // The confirm modal must remain in Order::Foreground strictly above Manage Plugins
        // and fit inside the 390px mobile viewport.
        assert_eq!(m.ui.confirm_remove, Some(4242));
        assert!(ctx.memory(|mem| mem.areas().is_visible(&confirm_layer)));
        assert!(confirm_layer.order > manage_layer.order);
        let modal_rect = ctx
            .memory(|mem| mem.area_rect(confirm_layer.id))
            .expect("confirm modal must have a laid-out rect");
        assert!(
            modal_rect.width() <= screen.width(),
            "confirm modal ({modal_rect:?}) must fit within 390px mobile viewport"
        );

        // Simulate tapping the modal's Uninstall button at its exact laid-out center.
        let btn_rect = ctx
            .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("test_plugin_remove_confirm_btn_rect")))
            .expect("Uninstall button rect must be laid out");
        assert!(
            screen.contains_rect(btn_rect),
            "Uninstall button ({btn_rect:?}) must lie fully inside the 390x844 mobile viewport"
        );
        let uninstall_pos = btn_rect.center();
        run_frame(
            &mut m,
            vec![
                egui::Event::PointerMoved(uninstall_pos),
                egui::Event::PointerButton {
                    pos: uninstall_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        run_frame(
            &mut m,
            vec![
                egui::Event::PointerMoved(uninstall_pos),
                egui::Event::PointerButton {
                    pos: uninstall_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );

        assert_eq!(m.ui.confirm_remove, None, "confirm modal should close after Uninstall");
        assert!(
            m.store.get("cloud_4242").is_none(),
            "installed plugin must be removed from store after tapping Uninstall"
        );
    }
}
