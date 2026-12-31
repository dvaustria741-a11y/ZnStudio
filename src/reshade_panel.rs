//! The ReShade Effects panel (`Tab::ReShade`, Window > 3D > ReShade
//! Effects): the folders with effects, the techniques in the order they run,
//! the controls the selected effect describes, its errors, and presets.
//!
//! What runs and what is saved is `game.reshade`
//! (crates/rustudio-player/src/reshade.rs); closing the panel leaves the
//! effects on.

use egui::{RichText, Sense, Vec2};
use rustudio_engine::{theme, ti};

use crate::app::Editor;

/// Where the effects most people start with are.
#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
const EFFECTS_URL: &str = "https://github.com/crosire/reshade-shaders";

#[derive(Default)]
pub struct ReShadePanelState {
    #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
    ui: desktop::State,
}

/// A message in the middle of the panel.
fn notice(ui: &mut egui::Ui, icon: &str, title: &str, text: &str, more: impl FnOnce(&mut egui::Ui)) {
    ui.add_space((ui.available_height() * 0.16).min(70.0));
    ui.vertical_centered(|ui| {
        ui.set_max_width(ui.available_width().min(340.0));
        let (r, _) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::hover());
        ti::paint(ui.painter(), r, icon, theme::text_dim());
        ui.add_space(6.0);
        ui.label(RichText::new(title).color(theme::text()).strong().size(13.5));
        ui.add_space(4.0);
        ui.label(RichText::new(text).color(theme::text_dim()).size(12.0));
        ui.add_space(10.0);
        more(ui);
    });
}

#[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
impl Editor {
    pub fn tick_effects(&mut self, _ctx: &egui::Context) {}

    pub fn reshade_panel_ui(&mut self, ui: &mut egui::Ui) {
        let why = if cfg!(target_arch = "wasm32") {
            "Effects don't run in the browser yet. rustudio for Linux, Windows and macOS has them."
        } else {
            "Effects don't run on phones and tablets yet. rustudio for Linux, Windows and macOS has them."
        };
        notice(ui, "color-filter", "Not available here", why, |_| {});
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
pub use desktop::PickedFor;

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
mod desktop {
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;
    use std::sync::Arc;

    use egui::{Align, Align2, Color32, CornerRadius, FontId, Layout, Rect, Stroke};
    use rustudio_player::reshade::{EffectInfo, Effects, Row};
    use rustudio_render::reshade::fx::{self, Annotations, Preset, Severity, Uniform};
    use rustudio_render::reshade::{is_fixed_definition, Status};

    use super::*;
    use crate::file_dialog::{Kind, Purpose};

    /// What a file dialog of the panel was for.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum PickedFor {
        Folder,
        LoadPreset,
        SavePreset,
    }

    #[derive(Default)]
    pub struct State {
        search: String,
        /// The selected technique and its file; the technique is empty for a
        /// file with errors.
        selected: Option<(String, String)>,
        /// Definitions being typed, by file and name.
        typing: Option<(String, String, String)>,
        about: bool,
        /// What went wrong with a preset.
        message: Option<String>,
    }

    /// A row being dragged to another place in the order.
    struct RowDrag(usize);

    impl Editor {
        /// Once a frame, before the 3D views.
        pub fn tick_effects(&mut self, ctx: &egui::Context) {
            self.game.reshade.panel_open = self.ui.panels_open.contains("ReShade Effects");
            self.game.tick_effects(ctx);
        }

        pub fn reshade_panel_ui(&mut self, ui: &mut egui::Ui) {
            if let Some(why) = self.game.reshade.unsupported() {
                notice(ui, "color-filter", "Not available with this graphics mode", why, |_| {});
                return;
            }
            let effects = &mut self.game.reshade;
            let state = &mut self.reshade_panel.ui;
            let mut pick = None;
            header(ui, effects, state, &mut pick);
            if effects.folders().is_empty() {
                notice(
                    ui,
                    "color-filter",
                    "No effects yet",
                    "Effects change the look of the 3D view: colours, sharpness, depth of field and more. \
                     Add a folder with .fx files. The reshade-shaders collection is a good start: \
                     download it, unpack it and add its folder.",
                    |ui| {
                        if ui.button("Add folder…").clicked() {
                            pick = Some(PickedFor::Folder);
                        }
                        ui.add_space(4.0);
                        ui.hyperlink_to("Get reshade-shaders on GitHub", EFFECTS_URL);
                    },
                );
            } else {
                body(ui, effects, state);
            }
            about(ui.ctx(), &mut state.about);
            if let Some(what) = pick {
                self.reshade_pick(what);
            }
        }

        fn reshade_pick(&mut self, what: PickedFor) {
            let mut d = rfd::AsyncFileDialog::new();
            let preset = self.game.reshade.preset_file();
            if let Some(dir) = preset.and_then(|p| p.parent()).filter(|d| d.is_dir()) {
                d = d.set_directory(dir);
            }
            let (d, kind) = match what {
                PickedFor::Folder => (rfd::AsyncFileDialog::new().set_title("Folder with .fx files"), Kind::PickFolder),
                PickedFor::LoadPreset => (d.add_filter("ReShade preset", &["ini"]), Kind::PickFile),
                PickedFor::SavePreset => {
                    let name = preset.and_then(|p| p.file_name()).map_or("MyLook.ini".into(), |n| n.to_string_lossy());
                    (d.add_filter("ReShade preset", &["ini"]).set_file_name(name), Kind::SaveFile)
                }
            };
            self.dialogs.start(Purpose::ReShade(what), d, kind);
        }

        pub fn reshade_picked(&mut self, what: PickedFor, path: PathBuf) {
            let effects = &mut self.game.reshade;
            let done = match what {
                PickedFor::Folder => {
                    effects.add_folder(path);
                    Ok(())
                }
                PickedFor::LoadPreset => effects.load_preset(Some(path)),
                PickedFor::SavePreset => {
                    let is_named = path.extension().is_some();
                    effects.save_preset(if is_named { path } else { path.with_extension("ini") })
                }
            };
            self.reshade_panel.ui.message = done.err();
        }
    }

    fn icon_button(ui: &mut egui::Ui, icon: &str, tip: &str) -> egui::Response {
        let (r, resp) = ui.allocate_exact_size(Vec2::new(22.0, 20.0), Sense::click());
        if resp.hovered() && ui.is_enabled() {
            ui.painter().rect_filled(r, CornerRadius::same(3), theme::hover_bg());
        }
        let color = if ui.is_enabled() { theme::text() } else { theme::text_dim() };
        ti::paint(ui.painter(), r.shrink(3.5), icon, color);
        resp.on_hover_text(tip)
    }

    fn small(text: impl Into<String>, color: Color32) -> RichText {
        RichText::new(text).color(color).size(11.5)
    }

    fn header(ui: &mut egui::Ui, effects: &mut Effects, state: &mut State, pick: &mut Option<PickedFor>) {
        egui::Frame::new().fill(theme::panel_dark()).inner_margin(egui::Margin::symmetric(6, 5)).show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
            ui.horizontal(|ui| {
                let mut on = effects.is_on();
                if ui.checkbox(&mut on, "Effects on").changed() {
                    effects.set_on(on);
                }
                let (text, color) = match effects.status() {
                    Some(Status::Building) => ("building…", theme::text_dim()),
                    Some(Status::Running) => ("running", theme::success()),
                    Some(Status::Nothing) => ("nothing runs", theme::warn()),
                    Some(Status::OutOfMemory(_)) => ("GPU memory", theme::error()),
                    None if on => ("nothing turned on", theme::text_dim()),
                    None => ("", theme::text_dim()),
                };
                ui.label(small(text, color));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, "info-circle", "About ReShade Effects").clicked() {
                        state.about = true;
                    }
                    if icon_button(ui, "refresh", "Read the effect folders again").clicked() {
                        effects.reload();
                    }
                    if icon_button(ui, "folder-plus", "Add a folder with .fx files").clicked() {
                        *pick = Some(PickedFor::Folder);
                    }
                });
            });
            ui.horizontal(|ui| {
                let name = effects.preset_file().and_then(|p| p.file_stem()).map(|n| n.to_string_lossy().into_owned());
                let changed = if effects.is_changed { " •" } else { "" };
                let title = format!("Preset: {}{changed}", name.as_deref().unwrap_or("not saved"));
                ui.menu_button(RichText::new(title).size(12.0), |ui| {
                    if ui.button("Load…").clicked() {
                        *pick = Some(PickedFor::LoadPreset);
                        ui.close();
                    }
                    if ui.button("Save as…").clicked() {
                        *pick = Some(PickedFor::SavePreset);
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("New, with nothing turned on").clicked() {
                        state.message = effects.load_preset(None).err();
                        ui.close();
                    }
                });
                let file = effects.preset_file().map(PathBuf::from);
                let tip = "Save the preset (changes are kept between runs either way)";
                ui.add_enabled_ui(effects.is_changed || file.is_none(), |ui| {
                    if icon_button(ui, "device-floppy", tip).clicked() {
                        match file {
                            Some(f) => state.message = effects.save_preset(f).err(),
                            None => *pick = Some(PickedFor::SavePreset),
                        }
                    }
                });
            });
        });
        if let Some(m) = state.message.clone() {
            strip(ui, theme::error(), &m, |ui| {
                if icon_button(ui, "x", "Dismiss").clicked() {
                    state.message = None;
                }
            });
        }
        if !effects.blamed.is_empty() {
            let names: Vec<&str> = effects.blamed.iter().map(|n| n.split('@').next().unwrap_or(n)).collect();
            let names = names.join(", ");
            let text = format!(
                "Effects are off: rustudio ended while these were starting: {names}. If the screen froze, \
                 one of them is too much for this GPU."
            );
            strip(ui, theme::warn(), &text, |ui| {
                if ui.button("Turn these off, the rest on").clicked() {
                    let blamed = std::mem::take(&mut effects.blamed);
                    let mut rows = effects.rows();
                    rows.iter_mut().filter(|r| blamed.contains(&r.id())).for_each(|r| r.on = false);
                    effects.set_rows(&rows);
                    effects.set_on(true);
                }
            });
        }
        if let Some(Status::OutOfMemory(why)) = effects.status() {
            strip(ui, theme::error(), why, |_| {});
        }
        for p in effects.problems().iter().filter(|p| p.file.is_empty()) {
            strip(ui, theme::error(), &p.message, |_| {});
        }
    }

    /// A line of text over the panel's width.
    fn strip(ui: &mut egui::Ui, color: Color32, text: &str, buttons: impl FnOnce(&mut egui::Ui)) {
        egui::Frame::new().fill(theme::panel_alt()).inner_margin(egui::Margin::symmetric(8, 5)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(small(text, color)).wrap());
            ui.horizontal(buttons);
        });
    }

    fn body(ui: &mut egui::Ui, effects: &mut Effects, state: &mut State) {
        folders(ui, effects);
        let whole = effects.rows();
        egui::Frame::new().inner_margin(egui::Margin::symmetric(6, 3)).show(ui, |ui| {
            ui.horizontal(|ui| {
                let search = egui::TextEdit::singleline(&mut state.search).hint_text("Search effects");
                ui.add(search.desired_width((ui.available_width() - 96.0).max(60.0)));
                if ui.button(small("Active first", theme::text())).on_hover_text("Move what is on to the top").clicked() {
                    let mut rows = whole.clone();
                    rows.sort_by_key(|r| !r.on);
                    effects.set_rows(&rows);
                }
            });
        });
        let height = (ui.available_height() * 0.45).max(90.0);
        egui::ScrollArea::vertical().id_salt("reshade_list").max_height(height).auto_shrink([false, false]).show(ui, |ui| {
            list(ui, effects, state, &whole);
        });
        ui.separator();
        egui::ScrollArea::vertical().id_salt("reshade_effect").auto_shrink([false, false]).show(ui, |ui| {
            egui::Frame::new().inner_margin(egui::Margin::symmetric(8, 2)).show(ui, |ui| details(ui, effects, state));
        });
    }

    fn folders(ui: &mut egui::Ui, effects: &mut Effects) {
        let mut remove = None;
        let count = effects.catalog().effects.len();
        let title = match effects.catalog().loading {
            Some((done, all)) => format!("Folders ({done} of {all} effects read)"),
            None => format!("Folders ({count} effects)"),
        };
        egui::CollapsingHeader::new(small(title, theme::text())).id_salt("reshade_folders").show(ui, |ui| {
            for (i, f) in effects.folders().iter().enumerate() {
                ui.horizontal(|ui| {
                    let is_missing = effects.catalog().missing.contains(f);
                    let color = if is_missing { theme::error() } else { theme::text_dim() };
                    if icon_button(ui, "x", "Remove from the list (nothing is deleted)").clicked() {
                        remove = Some(i);
                    }
                    let text = f.display().to_string();
                    let tip = if is_missing { format!("{text} can't be read") } else { text.clone() };
                    ui.add(egui::Label::new(small(text, color)).truncate()).on_hover_text(tip);
                });
            }
        });
        if let Some(i) = remove {
            effects.remove_folder(i);
        }
    }

    fn annotation<'a>(info: &'a EffectInfo, technique: &str, name: &str) -> &'a str {
        let list = info.effect.as_ref().map_or(&[][..], |e| &e.techniques);
        list.iter().find(|t| t.name == technique).map_or("", |t| t.annotations.text(name))
    }

    fn list(ui: &mut egui::Ui, effects: &mut Effects, state: &mut State, rows: &[Row]) {
        let search = state.search.to_lowercase();
        let is_found = |texts: [&str; 3]| search.is_empty() || texts.iter().any(|t| t.to_lowercase().contains(&search));
        let infos: HashMap<String, Arc<EffectInfo>> =
            effects.catalog().effects.iter().rev().map(|e| (e.file.clone(), e.clone())).collect();
        let refused: HashSet<(String, String)> =
            effects.problems().iter().filter(|p| p.error).map(|p| (p.file.clone(), p.technique.clone())).collect();
        let mut new: Option<Vec<Row>> = None;
        let mut shown = 0;
        for (i, row) in rows.iter().enumerate() {
            let Some(info) = infos.get(&row.file) else { continue };
            let label = match annotation(info, &row.name, "ui_label") {
                "" => row.name.as_str(),
                l => l,
            };
            let hidden = info.effect.iter().flat_map(|e| &e.techniques).any(|t| t.name == row.name && t.annotations.flag("hidden"));
            if hidden || !is_found([label, &row.name, &row.file]) {
                continue;
            }
            shown += 1;
            let key = (row.name.clone(), row.file.clone());
            let is_bad = info.is_old || (row.on && refused.contains(&(row.file.clone(), row.name.clone())));
            let mut on = row.on;
            let resp = row_ui(ui, i, label, info, Some(&mut on), is_bad, state.selected.as_ref() == Some(&key));
            let tip = annotation(info, &row.name, "ui_tooltip");
            let resp = if tip.is_empty() { resp } else { resp.on_hover_text(tip) };
            if resp.clicked() {
                state.selected = Some(key.clone());
            }
            if on != row.on {
                let mut all = rows.to_vec();
                all[i].on = on;
                new = Some(all);
                state.selected = Some(key);
            }
            // Dropped on this row: above or below it, by where the pointer is.
            if let Some(drag) = resp.dnd_hover_payload::<RowDrag>() {
                let y = ui.input(|i| i.pointer.hover_pos()).map_or(resp.rect.min.y, |p| p.y);
                let below = y > resp.rect.center().y;
                let line = if below { resp.rect.max.y } else { resp.rect.min.y };
                ui.painter().hline(resp.rect.x_range(), line, Stroke::new(2.0, theme::accent()));
                if resp.dnd_release_payload::<RowDrag>().is_some() {
                    new = Some(moved(rows, drag.0, i + usize::from(below)));
                }
            }
        }
        for info in effects.catalog().effects.iter().filter(|e| e.effect.is_none()) {
            if !is_found([&info.file, &info.shown, ""]) {
                continue;
            }
            shown += 1;
            let key = (String::new(), info.file.clone());
            let resp = row_ui(ui, rows.len(), &info.file, info, None, true, state.selected.as_ref() == Some(&key));
            if resp.clicked() {
                state.selected = Some(key);
            }
        }
        if shown == 0 {
            let text = match (effects.catalog().loading.is_some() || effects.catalog().library.is_none(), rows.is_empty()) {
                (true, _) => "Reading the folders…",
                (_, true) => "There are no .fx files in these folders.",
                _ => "Nothing matches the search.",
            };
            ui.add_space(8.0);
            ui.vertical_centered(|ui| ui.label(small(text, theme::text_dim())));
        }
        if let Some(all) = new {
            effects.set_rows(&all);
        }
    }

    /// `rows` with the one at `from` put before the one at `to`.
    pub(super) fn moved(rows: &[Row], from: usize, to: usize) -> Vec<Row> {
        let mut all = rows.to_vec();
        if from < all.len() {
            let row = all.remove(from);
            all.insert((if to > from { to - 1 } else { to }).min(all.len()), row);
        }
        all
    }

    /// One line of the list: grip, checkbox, name and file.
    fn row_ui(
        ui: &mut egui::Ui,
        index: usize,
        label: &str,
        info: &EffectInfo,
        on: Option<&mut bool>,
        is_bad: bool,
        is_selected: bool,
    ) -> egui::Response {
        let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 22.0), Sense::click());
        let fill = if is_selected { theme::select_bg() } else { theme::hover_bg() };
        if is_selected || resp.hovered() {
            ui.painter().rect_filled(r, 0.0, fill);
        }
        let part = |x: f32, w: f32| Rect::from_min_size(egui::pos2(r.min.x + x, r.min.y), Vec2::new(w, r.height()));
        match on {
            Some(on) => {
                let grip = ui.interact(part(2.0, 16.0), resp.id.with("grip"), Sense::drag()).on_hover_cursor(egui::CursorIcon::Grab);
                grip.dnd_set_drag_payload(RowDrag(index));
                ti::paint(ui.painter(), part(3.0, 14.0).shrink2(Vec2::new(0.0, 4.0)), "grip-vertical", theme::text_dim());
                ui.put(part(20.0, 20.0), egui::Checkbox::without_text(on));
            }
            None => ti::paint(ui.painter(), part(21.0, 14.0).shrink2(Vec2::new(0.0, 4.0)), "alert-triangle", theme::error()),
        }
        let text_color = if is_bad { theme::error() } else { theme::text() };
        let painter = ui.painter().with_clip_rect(r);
        let name = painter.text(part(44.0, 0.0).left_center(), Align2::LEFT_CENTER, label, FontId::proportional(12.5), text_color);
        let errors = info.errors();
        let note = match (errors, info.uses_depth()) {
            (1, _) => "1 error".to_owned(),
            (n, _) if n > 1 => format!("{n} errors"),
            (_, true) => format!("{} · depth", info.file),
            _ => info.file.clone(),
        };
        let color = if errors > 0 { theme::error() } else { theme::text_dim() };
        let room = r.max.x - name.max.x - 14.0;
        let note = painter.layout_no_wrap(note, FontId::proportional(11.0), color);
        if note.size().x < room {
            let at = egui::pos2(r.max.x - 6.0 - note.size().x, r.center().y - note.size().y * 0.5);
            painter.galley(at, note, color);
        }
        resp
    }

    // ------------------------------------------------------ the effect below

    fn details(ui: &mut egui::Ui, effects: &mut Effects, state: &mut State) {
        let first = || effects.rows().into_iter().find(|r| r.on).map(|r| (r.name, r.file));
        let Some((technique, file)) = state.selected.clone().or_else(first) else {
            ui.add_space(8.0);
            ui.label(small("Turn an effect on, or select one to see its settings.", theme::text_dim()));
            return;
        };
        let Some(info) = effects.catalog().effect(&file).cloned() else { return };
        ui.horizontal(|ui| {
            ui.label(RichText::new(if technique.is_empty() { &file } else { &technique }).strong().size(13.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if info.effect.is_some() && icon_button(ui, "restore", "Reset every setting of this effect").clicked() {
                    let all = info.effect.iter().flat_map(|e| &e.uniforms);
                    for u in all.filter(|u| u.source().is_empty() && !u.annotations.flag("noreset")) {
                        effects.reset_uniform(&file, &u.name);
                    }
                }
                if icon_button(ui, "file-code", "Open the file").clicked() {
                    open(&info.path, state);
                }
            });
        });
        errors(ui, effects, &info, &technique, state);
        if let Some(e) = &info.effect {
            controls(ui, effects, &file, &e.uniforms);
            definitions(ui, effects, &info, state);
        }
    }

    fn open(path: &std::path::Path, state: &mut State) {
        if let Err(e) = rustudio_core::platform::open_path(path) {
            state.message = Some(format!("couldn't open {}: {e}", path.display()));
        }
    }

    fn errors(ui: &mut egui::Ui, effects: &Effects, info: &EffectInfo, technique: &str, state: &mut State) {
        // (compile errors come from the file as it is now; the renderer adds
        // what the GPU refused)
        let compiled = info.diagnostics.iter().filter(|d| d.severity == Severity::Error).map(|d| (true, d.to_string()));
        let of_renderer = effects
            .problems()
            .iter()
            .filter(|p| p.file == info.file && (p.technique.is_empty() || p.technique == technique))
            .map(|p| (p.error, p.message.clone()));
        let mut seen = HashSet::new();
        let all: Vec<(bool, String)> = compiled.chain(of_renderer).filter(|p| seen.insert(p.1.clone())).collect();
        if all.is_empty() {
            return;
        }
        egui::Frame::new().fill(theme::panel_alt()).inner_margin(6).corner_radius(3).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if info.is_old {
                ui.label(small("The file has errors; the last version that worked goes on running.", theme::warn()));
            }
            for (is_error, text) in all.iter().take(20) {
                let color = if *is_error { theme::error() } else { theme::warn() };
                ui.add(egui::Label::new(small(text.as_str(), color)).wrap().selectable(true));
            }
            if all.len() > 20 {
                ui.label(small(format!("and {} more", all.len() - 20), theme::text_dim()));
            }
            ui.horizontal(|ui| {
                if ui.button(small("Copy", theme::text())).clicked() {
                    let lines: Vec<&str> = all.iter().map(|p| p.1.as_str()).collect();
                    ui.ctx().copy_text(lines.join("\n"));
                }
                if ui.button(small("Open file", theme::text())).clicked() {
                    // (the first error may be in a file this one includes)
                    let library = effects.catalog().library.as_ref();
                    let first = info.diagnostics.iter().find(|d| d.severity == Severity::Error);
                    let at = library.zip(first).and_then(|(l, d)| Some(l.disk_path(l.find(&d.file)?)?.to_path_buf()));
                    open(&at.unwrap_or_else(|| info.path.clone()), state);
                }
            });
        });
        ui.add_space(4.0);
    }

    /// The components of a uniform as they are now, as the bits of its type.
    pub(super) fn current(preset: &Preset, file: &str, u: &Uniform) -> Vec<u32> {
        let n = u.ty.components();
        let saved = preset.uniform(file, &u.name, &u.ty).unwrap_or_default();
        (0..n).map(|i| saved.get(i).copied().flatten().unwrap_or(u.initial.v[i])).collect()
    }

    fn controls(ui: &mut egui::Ui, effects: &mut Effects, file: &str, uniforms: &[Uniform]) {
        // (an array has no single value to show)
        let is_shown = |u: &&Uniform| u.source().is_empty() && !u.annotations.flag("hidden") && !u.ty.is_array();
        let list: Vec<&Uniform> = uniforms.iter().filter(is_shown).collect();
        for group in list.chunk_by(|a, b| a.annotations.text("ui_category") == b.annotations.text("ui_category")) {
            let category = group[0].annotations.text("ui_category");
            if category.is_empty() {
                group.iter().for_each(|u| control(ui, effects, file, u));
                continue;
            }
            // A switch may stand for the whole category.
            let switch = group.iter().find(|u| u.annotations.flag("ui_category_toggle") && u.ty.is_boolean());
            let is_closed = group.iter().any(|u| u.annotations.flag("ui_category_closed"));
            let title = RichText::new(category.trim()).size(12.5);
            let head = egui::CollapsingHeader::new(title).id_salt((file, category)).default_open(!is_closed).show(ui, |ui| {
                let mut is_on = true;
                if let Some(u) = switch {
                    control(ui, effects, file, u);
                    is_on = current(effects.preset(), file, u)[0] != 0;
                }
                let rest = group.iter().filter(|u| is_on && !switch.is_some_and(|s| std::ptr::eq(*s, **u)));
                rest.for_each(|u| control(ui, effects, file, u));
            });
            head.header_response.context_menu(|ui| {
                if ui.button("Reset this category").clicked() {
                    for u in group.iter().filter(|u| !u.annotations.flag("noreset")) {
                        effects.reset_uniform(file, &u.name);
                    }
                    ui.close();
                }
            });
        }
    }

    fn control(ui: &mut egui::Ui, effects: &mut Effects, file: &str, u: &Uniform) {
        let note = &u.annotations;
        ui.add_space(note.int("ui_spacing").unwrap_or(0).clamp(0, 8) as f32 * 5.0);
        let text = note.text("ui_text");
        if !text.is_empty() {
            ui.add(egui::Label::new(small(text, theme::text_dim())).wrap());
        }
        let label = match note.text("ui_label") {
            "" => u.name.as_str(),
            l => l,
        };
        let old = current(effects.preset(), file, u);
        let mut new = old.clone();
        let is_changed = old != u.initial.v[..old.len()];
        let row = ui.horizontal(|ui| {
            let width = (ui.available_width() * 0.42).clamp(70.0, 190.0);
            let name = ui.allocate_ui_with_layout(Vec2::new(width, 20.0), Layout::left_to_right(Align::Center), |ui| {
                ui.set_min_width(width);
                ui.add(egui::Label::new(RichText::new(label).size(12.0).color(theme::text())).truncate().sense(Sense::click()))
            });
            let tip = note.text("ui_tooltip");
            let name = if tip.is_empty() { name.inner } else { name.inner.on_hover_text(tip) };
            ui.add_enabled_ui(!note.flag("noedit"), |ui| value(ui, u, &mut new));
            let reset = is_changed && !note.flag("noreset");
            (name, reset && icon_button(ui, "arrow-back-up", "Reset to default").clicked())
        });
        let (name, reset) = row.inner;
        let mut reset = reset;
        name.context_menu(|ui| {
            if ui.button("Reset to default").clicked() {
                reset = true;
                ui.close();
            }
        });
        if reset {
            effects.reset_uniform(file, &u.name);
        } else if new != old {
            effects.set_uniform(file, u, &new);
        }
    }

    /// The choices of a `ui_items` annotation.
    pub(super) fn items(text: &str) -> Vec<&str> {
        let mut all: Vec<&str> = text.split('\0').collect();
        while all.last().is_some_and(|t| t.is_empty()) {
            all.pop();
        }
        all
    }

    fn value(ui: &mut egui::Ui, u: &Uniform, bits: &mut [u32]) {
        let note = &u.annotations;
        let kind = note.text("ui_type");
        let choices = items(note.text("ui_items"));
        if u.ty.is_boolean() {
            for b in bits.iter_mut() {
                let mut on = *b != 0;
                if ui.checkbox(&mut on, "").changed() {
                    *b = on.into();
                }
            }
            return;
        }
        let is_float = u.ty.is_floating();
        if is_float && kind == "color" && matches!(bits.len(), 3 | 4) {
            return color(ui, bits);
        }
        if !is_float && bits.len() == 1 && !choices.is_empty() && matches!(kind, "combo" | "radio" | "list") {
            return choice(ui, &u.unique_name, kind, &choices, &mut bits[0]);
        }
        let (min, max) = (note.float("ui_min"), note.float("ui_max"));
        let step = note.float("ui_step").filter(|s| *s > 0.0);
        let units = note.text("ui_units");
        let range = min.zip(max).filter(|(a, b)| b > a).map(|(a, b)| (f64::from(a), f64::from(b)));
        let is_signed = !u.ty.is_unsigned();
        for b in bits.iter_mut() {
            let get = |b: u32| match (is_float, is_signed) {
                (true, _) => f64::from(f32::from_bits(b)),
                (_, true) => f64::from(b as i32),
                _ => f64::from(b),
            };
            let put = |v: f64| match (is_float, is_signed) {
                (true, _) => (v as f32).to_bits(),
                (_, true) => v.round() as i32 as u32,
                _ => v.round().max(0.0) as u32,
            };
            let before = get(*b);
            let mut v = before;
            let step = step.map_or(if is_float { 0.001 } else { 1.0 }, f64::from);
            let speed = range.map_or(step.max(0.01), |(a, z)| ((z - a) / 200.0).max(step));
            let mut drag = egui::DragValue::new(&mut v).speed(speed).suffix(unit_text(units));
            drag = if is_float { drag.max_decimals(decimals(step)) } else { drag.max_decimals(0) };
            drag = match (range, min, max) {
                (Some((a, z)), ..) => drag.range(a..=z),
                (_, Some(a), _) => drag.range(f64::from(a)..=f64::INFINITY),
                (_, _, Some(z)) => drag.range(f64::NEG_INFINITY..=f64::from(z)),
                _ => drag,
            };
            ui.add(drag);
            if let Some((a, z)) = range.filter(|_| u.ty.components() == 1 && matches!(kind, "slider" | "drag")) {
                slider(ui, &mut v, a, z, step);
            }
            if v != before {
                *b = put(v);
            }
        }
    }

    /// `%` formats that effects put around a unit.
    fn unit_text(units: &str) -> String {
        units.replace("%%", "%")
    }

    pub(super) fn decimals(step: f64) -> usize {
        (0..6).find(|d| { let s = step * 10f64.powi(*d); (s - s.round()).abs() < 1e-3 }).unwrap_or(3).max(2) as usize
    }

    /// Studio's slider (prop_slider.rs), over the rest of the row.
    fn slider(ui: &mut egui::Ui, v: &mut f64, min: f64, max: f64, step: f64) {
        let width = (ui.available_width() - 28.0).clamp(30.0, 260.0);
        let (r, resp) = ui.allocate_exact_size(Vec2::new(width, 20.0), Sense::click_and_drag());
        if let Some(p) = resp.interact_pointer_pos().filter(|_| resp.is_pointer_button_down_on() || resp.clicked()) {
            let raw = min + (max - min) * crate::prop_slider::fraction_at(r, p.x);
            *v = (min + ((raw - min) / step).round() * step).clamp(min, max);
        }
        crate::prop_slider::paint_slider(ui.painter(), r, (*v - min) / (max - min));
    }

    fn color(ui: &mut egui::Ui, bits: &mut [u32]) {
        // (the number in the preset is the brightness on screen)
        let byte = |b: u32| (f32::from_bits(b).clamp(0.0, 1.0) * 255.0).round() as u8;
        let before: Vec<u8> = bits.iter().map(|b| byte(*b)).collect();
        let after: Vec<u8> = if let [r, g, b] = before[..] {
            let mut c = [r, g, b];
            ui.color_edit_button_srgb(&mut c);
            c.to_vec()
        } else {
            let mut c = [before[0], before[1], before[2], before[3]];
            ui.color_edit_button_srgba_unmultiplied(&mut c);
            c.to_vec()
        };
        for ((b, old), new) in bits.iter_mut().zip(&before).zip(&after).filter(|((_, old), new)| old != new) {
            let _ = old;
            *b = (f32::from(*new) / 255.0).to_bits();
        }
    }

    fn choice(ui: &mut egui::Ui, id: &str, kind: &str, items: &[&str], bits: &mut u32) {
        if kind == "combo" {
            let name = items.get(*bits as usize).copied().unwrap_or("");
            egui::ComboBox::from_id_salt(id).selected_text(name).width((ui.available_width() - 28.0).clamp(60.0, 220.0)).show_ui(ui, |ui| {
                for (i, t) in items.iter().enumerate() {
                    ui.selectable_value(bits, i as u32, *t);
                }
            });
            return;
        }
        ui.vertical(|ui| {
            for (i, t) in items.iter().enumerate() {
                if kind == "radio" {
                    ui.radio_value(bits, i as u32, *t);
                } else {
                    ui.selectable_value(bits, i as u32, *t);
                }
            }
        });
    }

    fn definitions(ui: &mut egui::Ui, effects: &mut Effects, info: &EffectInfo, state: &mut State) {
        let list: Vec<&(String, String)> = info.definitions.iter().filter(|d| !is_fixed_definition(&d.0)).collect();
        if list.is_empty() {
            return;
        }
        let set: Vec<String> = effects.preset().definitions(&info.file).into_iter().map(|d| d.0).collect();
        let title = RichText::new("Preprocessor definitions").size(12.5);
        egui::CollapsingHeader::new(title).id_salt((&info.file, "definitions")).default_open(false).show(ui, |ui| {
            ui.label(small("A change compiles the effect again.", theme::text_dim()));
            for (name, value) in list {
                ui.horizontal(|ui| {
                    let width = (ui.available_width() * 0.55).max(80.0);
                    ui.allocate_ui_with_layout(Vec2::new(width, 20.0), Layout::left_to_right(Align::Center), |ui| {
                        ui.set_min_width(width);
                        ui.add(egui::Label::new(small(name.as_str(), theme::text())).truncate()).on_hover_text(name);
                    });
                    let is_typed = state.typing.as_ref().is_some_and(|t| t.0 == info.file && t.1 == *name);
                    let mut text = if is_typed { state.typing.as_ref().map_or(String::new(), |t| t.2.clone()) } else { value.clone() };
                    let edit = ui.add(egui::TextEdit::singleline(&mut text).desired_width((ui.available_width() - 28.0).max(30.0)));
                    if edit.changed() {
                        state.typing = Some((info.file.clone(), name.clone(), text.clone()));
                    }
                    if edit.lost_focus() && is_typed {
                        state.typing = None;
                        if text.trim() != value {
                            effects.set_definition(&info.file, name, Some(text.trim()));
                        }
                    }
                    if set.contains(name) && icon_button(ui, "arrow-back-up", "Reset to default").clicked() {
                        state.typing = None;
                        effects.set_definition(&info.file, name, None);
                    }
                });
            }
        });
    }

    fn about(ctx: &egui::Context, open: &mut bool) {
        if !*open {
            return;
        }
        egui::Window::new("About ReShade Effects").open(open).collapsible(false).default_width(430.0).show(ctx, |ui| {
            ui.label("rustudio runs effects written in the ReShade FX language. It has its own compiler and renderer for them.");
            ui.add_space(4.0);
            ui.label("rustudio is not affiliated with ReShade or endorsed by it.");
            ui.add_space(4.0);
            ui.label("Effects come from their authors, each with a licence of its own. rustudio brings none.");
            ui.add_space(6.0);
            ui.hyperlink_to("ReShade", "https://reshade.me");
            ui.hyperlink_to("reshade-shaders on GitHub", EFFECTS_URL);
            ui.separator();
            ui.label(small("Parts of the compiler are derived from ReShade, under this licence:", theme::text_dim()));
            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                ui.label(RichText::new(fx::RESHADE_LICENSE).monospace().size(10.5));
            });
        });
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn row(name: &str) -> Row {
            Row { name: name.into(), file: "A.fx".into(), on: false }
        }

        #[test]
        fn a_dragged_row_lands_where_the_line_is() {
            let rows = ["a", "b", "c", "d"].map(row);
            let names = |from, to| moved(&rows, from, to).iter().map(|r| r.name.clone()).collect::<String>();
            assert_eq!(names(0, 0), "abcd");
            assert_eq!(names(0, 1), "abcd");
            assert_eq!(names(0, 3), "bcad");
            assert_eq!(names(3, 0), "dabc");
            assert_eq!(names(1, 4), "acdb");
            assert_eq!(names(9, 0), "abcd");
        }

        #[test]
        fn choices_end_where_the_text_does() {
            assert_eq!(items("Low\0Medium\0High\0"), ["Low", "Medium", "High"]);
            assert_eq!(items("Off\0\0On\0\0"), ["Off", "", "On"]);
            assert!(items("").is_empty());
        }
    }
}
