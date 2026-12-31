use super::*;
use crate::toolbox::preview::Orbit;
use egui::{Color32, ComboBox, DragValue, RichText, Ui, Vec2};

const SETUP: &str = "avatar_setup";
const FIT: &str = "accessory_editor";
const LAYER: &str = "adaptive";
const CHECK: &str = "ugc_validation";

#[derive(Default)]
pub(crate) struct Studio {
    tab: Option<&'static str>,
    doc: u64,
    draft: Option<(Ref, Fit)>,
    rig: Option<Ref>,
    r6: bool,
    item_only: bool,
    refresh: bool,
    pub preview: Option<Box<Previews>>,
    report: Option<(Ref, u64, validation::Report)>,
    error: Option<String>,
    face_preview: Option<(u64, Ref, rbx_dom_weak::Ustr)>,
    #[cfg(not(target_arch = "wasm32"))]
    options: generate::Options,
    #[cfg(not(target_arch = "wasm32"))]
    job: Option<generate::Job>,
    #[cfg(not(target_arch = "wasm32"))]
    review: Option<marketplace::Review>,
    #[cfg(not(target_arch = "wasm32"))]
    cloud: Option<auto_setup::Panel>,
}

fn selected(doc: &Document) -> Result<Ref, String> {
    match doc.selection.as_slice() {
        [r] if doc.exists(*r) => Ok(*r),
        _ => Err("Select one item in Explorer.".into()),
    }
}
fn label(doc: &Document, r: Ref) -> &str {
    doc.dom
        .get_by_ref(r)
        .map(|i| i.name.as_str())
        .unwrap_or("Removed")
}
fn vector(ui: &mut Ui, label: &str, v: &mut Vec3, positive: bool) {
    ui.horizontal(|ui| {
        ui.add_sized([72., 20.], egui::Label::new(label));
        for (i, axis) in ["X", "Y", "Z"].iter().enumerate() {
            let drag = DragValue::new(&mut v[i])
                .prefix(format!("{axis} "))
                .speed(if label == "Rotate °" { 0.5 } else { 0.01 })
                .max_decimals(3);
            ui.add(if positive {
                drag.range(0.001..=f32::MAX)
            } else {
                drag
            });
        }
    });
}
fn cage(ui: &mut Ui, doc: &Document, title: &str, value: &mut String) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(title);
        if ui
            .add(
                egui::TextEdit::singleline(value)
                    .desired_width(175.)
                    .hint_text("Mesh ID or URI"),
            )
            .changed()
        {
            changed = true;
        }
        let mesh = selected(doc)
            .map(|r| uri(doc, r, "MeshId"))
            .unwrap_or_default();
        if ui
            .add_enabled(!mesh.is_empty(), egui::Button::new("Use selection"))
            .clicked()
        {
            *value = mesh;
            changed = true;
        }
    });
    changed
}

fn preview_changed(a: &Fit, b: &Fit) -> bool {
    a.category != b.category
        || a.mount != b.mount
        || a.offset != b.offset
        || a.degrees != b.degrees
        || a.size != b.size
        || a.layered != b.layered
        || a.generated_cages != b.generated_cages
        || a.inner != b.inner
        || a.outer != b.outer
        || a.texture != b.texture
        || a.maps != b.maps
}

#[cfg(target_os = "linux")]
fn prune_stale_handoffs(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = rustudio_core::time::SystemTime::now();
    let max_age = std::time::Duration::from_secs(24 * 60 * 60);
    let mut files: Vec<(std::time::SystemTime, std::path::PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name();
            let s = name.to_str()?;
            if !(s.starts_with("UGC-") && s.ends_with(".rbxl")) {
                return None;
            }
            let mtime = e.metadata().ok()?.modified().ok()?;
            Some((mtime, e.path()))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (idx, (mtime, p)) in files.into_iter().enumerate() {
        let stale = now.duration_since(mtime).is_ok_and(|age| age > max_age);
        if idx >= 5 || stale {
            let _ = std::fs::remove_file(p);
        }
    }
}

impl Studio {
    pub fn active(&self, a: &str) -> bool {
        self.tab == Some(a)
    }
    fn retire(&mut self) {
        if let Some(p) = self.preview.as_mut() {
            p.retire(0);
        }
    }
    fn switch(&mut self, a: &'static str, doc: &Document) {
        self.retire();
        self.tab = Some(a);
        self.doc = doc.id;
        self.error = None;
        self.report = None;
        self.refresh = true;
        if matches!(a, FIT | LAYER) {
            if self.draft.is_none() && !doc.selection.is_empty() {
                self.load(doc);
            } else if let Some((_, f)) = self.draft.as_mut() {
                f.layered = a == LAYER || !f.category().rigid;
            }
        }
    }
    pub fn toggle(&mut self, a: &str, doc: &Document) {
        if self.active(a) {
            self.close();
            return;
        }
        let a = match a {
            SETUP => SETUP,
            LAYER => LAYER,
            CHECK => CHECK,
            _ => FIT,
        };
        if self.doc != doc.id || !matches!(self.tab, Some(FIT | LAYER)) {
            self.draft = None;
            self.rig = None;
        }
        self.switch(a, doc);
    }
    fn close(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(job) = self.job.take() {
            job.cancel();
        }
        self.tab = None;
        self.draft = None;
        self.rig = None;
        self.report = None;
        self.retire();
    }
    fn load(&mut self, doc: &Document) {
        match selected(doc).and_then(|r| Fit::load(doc, r, self.active(LAYER))) {
            Ok(pair) => {
                self.draft = Some(pair);
                self.item_only = false;
                self.error = None;
                self.refresh = true;
            }
            Err(e) => self.error = Some(e),
        }
    }
    fn fit_ui(&mut self, ui: &mut Ui, doc: &Document) -> Option<Action> {
        let mut action = None;
        ui.horizontal(|ui| {
            if ui.button("Import 3D…").clicked() {
                action = Some(Action::Import);
            }
            if ui.button("Use selected mesh").clicked() {
                self.load(doc);
            }
            if let Some((h, _)) = &self.draft {
                ui.strong(label(doc, *h));
            }
        });
        let Some((h, fit)) = self.draft.as_mut() else {
            ui.label("Select a MeshPart, a single-mesh model or an existing Accessory. Then choose Use selected mesh.");
            return action;
        };
        let before = fit.clone();
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("Name");
            ui.text_edit_singleline(&mut fit.name);
        });
        ui.horizontal(|ui| {
            ComboBox::from_id_salt("type")
                .selected_text(&fit.category().name)
                .width(105.)
                .show_ui(ui, |ui| {
                    for (i, c) in RULES.categories.iter().enumerate() {
                        if ui.selectable_value(&mut fit.category, i, &c.name).changed() {
                            fit.mount = 0;
                            fit.offset = fit.mount().offset;
                            fit.layered = !c.rigid || self.tab == Some(LAYER);
                        }
                    }
                });
            ComboBox::from_id_salt("attachment")
                .selected_text(&fit.mount().name)
                .width(186.)
                .show_ui(ui, |ui| {
                    for (i, m) in RULES.categories[fit.category].mounts.iter().enumerate() {
                        if ui.selectable_value(&mut fit.mount, i, &m.name).changed() {
                            fit.offset = m.offset;
                        }
                    }
                });
        });
        let size = fit.mount().size;
        ui.weak(format!(
            "Fitting box   {} × {} × {} studs",
            size.x, size.y, size.z
        ));
        vector(ui, "Offset", &mut fit.offset, false);
        vector(ui, "Rotate °", &mut fit.degrees, false);
        vector(ui, "Size", &mut fit.size, true);
        ui.horizontal(|ui| {
            if ui.button("Reset fit").clicked() {
                fit.degrees = Vec3::ZERO;
                fit.offset = fit.mount().offset;
                fit.size = doc::vec3_of(doc.prop(*h, "Size")).unwrap_or(Vec3::ONE);
            }
            if ui.button("Fit to bounds").clicked() {
                fit.size = fit.size.max(Vec3::splat(0.001));
                fit.size *= (fit.mount().size / fit.size).min_element().min(1.);
                fit.offset = fit.mount().offset;
                fit.degrees = Vec3::ZERO;
            }
        });
        let image = selected(doc).ok().and_then(|r| {
            ["Texture", "Image", "ColorMap", "TextureID"]
                .into_iter()
                .map(|key| uri(doc, r, key))
                .find(|v| !v.is_empty())
        });
        let input = |ui: &mut Ui, title: &str, value: &mut String| {
            ui.horizontal(|ui| {
                ui.add_sized([75., 20.], egui::Label::new(title));
                ui.add(
                    egui::TextEdit::singleline(value)
                        .desired_width(151.)
                        .hint_text("Image ID or URI"),
                );
                if ui
                    .add_enabled(image.is_some(), egui::Button::new("Use selection"))
                    .on_disabled_hover_text("Select a decal or image in Explorer.")
                    .clicked()
                {
                    value.clone_from(image.as_ref().unwrap());
                }
            });
        };
        input(ui, "Texture", &mut fit.texture);
        ui.collapsing("SurfaceAppearance maps", |ui| {
            for (title, v) in ["Color", "Normal", "Roughness", "Metalness"]
                .into_iter()
                .zip(&mut fit.maps)
            {
                input(ui, title, v);
            }
        });
        ui.horizontal(|ui| {
            ui.label("Scale type");
            ComboBox::from_id_salt("ugc-scale")
                .selected_text(if fit.scale.is_empty() {
                    "Default"
                } else {
                    &fit.scale
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut fit.scale, String::new(), "Default");
                    for value in SCALE_TYPES {
                        ui.selectable_value(&mut fit.scale, value.to_owned(), value);
                    }
                });
        });
        ui.separator();
        ui.add_enabled(
            fit.category().rigid,
            egui::Checkbox::new(&mut fit.layered, "Layered clothing"),
        );
        if fit.layered {
            if cage(ui, doc, "Inner", &mut fit.inner) | cage(ui, doc, "Outer", &mut fit.outer) {
                fit.generated_cages = false;
            }
            ui.horizontal(|ui| {
                ui.add(DragValue::new(&mut fit.order).prefix("Order "));
                ui.add(
                    DragValue::new(&mut fit.puff)
                        .range(0.0..=1.)
                        .speed(0.01)
                        .prefix("Puffiness "),
                );
                ComboBox::from_id_salt("skin")
                    .selected_text(
                        doc::enum_item_name("WrapLayerAutoSkin", fit.skin).unwrap_or_default(),
                    )
                    .show_ui(ui, |ui| {
                        for s in ["Disabled", "EnabledPreserve", "EnabledOverride"] {
                            if let Some(n) = doc::enum_item_value("WrapLayerAutoSkin", s) {
                                ui.selectable_value(&mut fit.skin, n, s);
                            }
                        }
                    });
            });
            #[cfg(not(target_arch = "wasm32"))]
            ui.horizontal(|ui| {
                if ui.button("Generate cages").clicked() {
                    action = Some(Action::Cages);
                }
                clearance(ui, &mut self.options.pad);
            });
            #[cfg(not(target_arch = "wasm32"))]
            ui.weak("Check deformation on an equipped R15 rig. Generation downloads the Roblox template once.");
            #[cfg(target_arch = "wasm32")]
            ui.weak("Check deformation on an equipped R15 rig. Automatic cage generation is available in desktop Rustudio.");
        }
        if *fit != before {
            if preview_changed(fit, &before) {
                self.refresh = true;
            }
            self.error = None;
        }
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("Use selected rig").clicked() {
                match selected(doc)
                    .ok()
                    .filter(|r| doc.find_child(*r, "Humanoid").is_some())
                {
                    Some(r) => {
                        self.rig = Some(r);
                        self.error = None;
                        self.refresh = true;
                    }
                    None => self.error = Some("Select a character model with a Humanoid.".into()),
                }
            }
            if let Some(r) = self.rig {
                ui.label(label(doc, r));
                if ui.small_button("Clear").clicked() {
                    self.rig = None;
                    self.refresh = true;
                }
            }
        });
        if let Some(target) = self
            .rig
            .and_then(|r| target_frame(&doc.dom, r, &fit.mount().name))
        {
            if ui.button("Match current mesh placement on rig").clicked() {
                fit.set_pose(target.to_local(&frame(&doc.dom, *h, "CFrame")));
                self.refresh = true;
            }
        }
        action
    }

    fn preview_dom(&self, doc: &Document) -> Result<WeakDom, String> {
        let (h, f) = self.draft.as_ref().ok_or("Select a mesh.")?;
        let mut dom = f.build(doc, *h, true)?;
        let acc = dom.root().children()[0];
        if self.item_only {
            // Render in Handle space, exactly where the thumbnail camera is stored.
            let handle = named(&dom, acc, "Handle").unwrap();
            dom.get_by_ref_mut(handle)
                .unwrap()
                .properties
                .insert(ustr("CFrame"), Variant::CFrame(IDENTITY.to_cframe()));
            return Ok(dom);
        }
        let model = if let Some(r) = self.rig {
            if !doc.exists(r) {
                return Err("Choose another character.".into());
            }
            let m = doc.dom.clone_multiple_into_external(&[r], &mut dom)[0];
            dom.transfer_within(m, dom.root_ref());
            m
        } else {
            dom.insert(
                dom.root_ref(),
                mannequin(if self.r6 {
                    rig::RigType::R6
                } else {
                    rig::RigType::R15
                }),
            )
        };
        if target_frame(&dom, model, &f.mount().name).is_none() {
            return Err(format!("This rig has no {}.", f.mount().name));
        }
        dom.transfer_within(acc, model);
        avatar::weld_accessory(&mut dom, model, acc);
        Ok(dom)
    }

    fn draw_preview(&mut self, ui: &mut Ui, doc: &Document) {
        ui.horizontal(|ui| {
            self.refresh |= ui
                .selectable_value(&mut self.item_only, false, "Try on")
                .changed();
            self.refresh |= ui
                .selectable_value(&mut self.item_only, true, "Item")
                .changed();
            if self.rig.is_none() && !self.item_only {
                self.refresh |= ui.selectable_value(&mut self.r6, false, "R15").changed();
                self.refresh |= ui.selectable_value(&mut self.r6, true, "R6").changed();
            }
            if ui.small_button("Refresh").clicked() {
                self.refresh = true;
            }
        });
        if self.refresh {
            let previous = self.preview.as_ref().and_then(|p| p.texture);
            self.retire();
            self.refresh = false;
            match self.preview_dom(doc) {
                Ok(dom) => {
                    let p = self.preview.get_or_insert_with(|| {
                        let mut p = Box::<Previews>::default();
                        p.keep_orbit = true;
                        p.orbit.yaw = std::f32::consts::PI - 0.4;
                        p.orbit.pitch = -0.12;
                        p
                    });
                    p.texture = previous;
                    p.state.insert(0, PState::Loaded(Box::new(dom)));
                }
                Err(e) => {
                    self.error = Some(e);
                    return;
                }
            }
        }
        let Some(p) = self.preview.as_mut() else {
            return;
        };
        if p.state.is_empty() {
            return;
        }
        let side = ui.available_width().min(270.);
        let (rect, response) =
            ui.allocate_exact_size(Vec2::splat(side), egui::Sense::click_and_drag());
        let size = (side * ui.ctx().pixels_per_point()) as u32;
        p.show(0, [size, size]);
        ui.painter()
            .rect_filled(rect, 6., ui.visuals().extreme_bg_color);
        if let Some((_, texture, _)) = p.texture {
            ui.painter().image(
                texture,
                rect,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                Color32::WHITE,
            );
        } else {
            ui.ctx().request_repaint();
        }
        if response.dragged() {
            let d = response.drag_delta();
            p.orbit.yaw -= d.x * 0.01;
            p.orbit.pitch = (p.orbit.pitch - d.y * 0.01).clamp(-1.45, 1.45);
        }
        if response.hovered() {
            let dy = ui.input_mut(|i| std::mem::take(&mut i.smooth_scroll_delta.y));
            p.orbit.zoom = (p.orbit.zoom * (1. - dy * 0.002)).clamp(0.2, 4.);
        }
        ui.horizontal(|ui| {
            for (name, yaw) in [
                ("Front", std::f32::consts::PI),
                ("Side", std::f32::consts::FRAC_PI_2),
                ("Back", 0.),
            ] {
                if ui.small_button(name).clicked() {
                    p.orbit = Orbit {
                        yaw,
                        pitch: 0.,
                        zoom: 1.,
                    };
                }
            }
        });
        ui.weak("Drag to orbit • Scroll to zoom");
        if let Some((_, fit)) = self.draft.as_mut() {
            if !matches!(fit.category().name.as_str(), "Eyebrow" | "Eyelash") {
                if self.item_only {
                    if let Some(PState::Installed { center, radius, .. }) = p.state.get(&0) {
                        if ui.button("Use view as thumbnail").clicked() {
                            fit.thumbnail = Some(p.orbit.camera(*center, *radius).0);
                        }
                    }
                }
                if fit.thumbnail.is_some() {
                    ui.horizontal(|ui| {
                        ui.label("Custom thumbnail set");
                        if ui.small_button("Remove").clicked() {
                            fit.thumbnail = None;
                        }
                    });
                } else if !self.item_only {
                    ui.weak("Choose Item to set a thumbnail.");
                }
            }
        }
    }

    fn validation_ui(&mut self, ui: &mut Ui, doc: &Document) -> Option<Action> {
        let mut action = None;
        let Ok(r) = selected(doc) else {
            ui.label(
                "Select an Accessory, dynamic Head, R15 character or shoe pair model in Explorer.",
            );
            return None;
        };
        ui.horizontal(|ui| {
            ui.strong(label(doc, r));
            if ui.button("Run validation").clicked() {
                self.report = Some((r, doc.place_revision, validation::check(doc, r)));
                self.error = None;
            }
        });
        ui.weak("Local checks only. Roblox runs the final validation and moderation.");
        if let Some((_, _, report)) = self
            .report
            .as_ref()
            .filter(|(a, v, _)| *a == r && *v == doc.place_revision)
        {
            ui.separator();
            ui.strong(format!(
                "Errors   {}     •     Meshes checked   {}     •     Triangles   {}",
                report.errors.len(),
                report.meshes,
                report.triangles
            ));
            for e in &report.errors {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            if report.local {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    "Upload local dependencies in Local Assets before submitting the item.",
                );
            }
            for n in &report.notes {
                ui.label(format!("• {n}"));
            }
            let head = named(&doc.dom, r, "Head").unwrap_or(r);
            if let Some(fc) = doc.find_child(head, "FaceControls") {
                ui.collapsing("Try facial expressions", |ui| {
                    ui.label(
                        "Hold a control to preview it. Release to return to the current pose.",
                    );
                    ui.horizontal_wrapped(|ui| {
                        let mut preview = |key: &str| {
                            if ui.button(key).is_pointer_button_down_on() {
                                action = Some(Action::Expression(fc, ustr(key)));
                            }
                        };
                        if report.expressions.is_empty() {
                            for c in face::CONTROLS {
                                preview(rustudio_core::mesh::control_property(c));
                            }
                        } else {
                            for key in &report.expressions {
                                preview(key);
                            }
                        }
                    });
                });
            }
            ui.separator();
            ui.strong("Save and publish");
            ui.horizontal_wrapped(|ui| {
                if ui.button("Save RBXM…").clicked() {
                    action = Some(Action::Save);
                }
                if ui.button("Bundle with assets…").clicked() {
                    action = Some(Action::Bundle);
                }
                if ui.button("Local Assets").clicked() {
                    action = Some(Action::Local);
                }
            });
            #[cfg(not(target_arch = "wasm32"))]
            if ui
                .add_enabled(
                    report.errors.is_empty() && !report.local && self.review.is_none(),
                    egui::Button::new("Submit to Marketplace…"),
                )
                .clicked()
            {
                action = Some(Action::Review);
            }
            #[cfg(target_os = "linux")]
            if ui
                .add_enabled(
                    report.errors.is_empty() && !report.local,
                    egui::Button::new("Open copy in Roblox Studio…"),
                )
                .clicked()
            {
                action = Some(Action::Handoff);
            }
            #[cfg(not(target_arch = "wasm32"))]
            ui.label("Roblox validates each submission. Review the creator and fee before uploading. Selling an approved item is a separate step.");
            #[cfg(target_arch = "wasm32")]
            ui.label("Export an RBXM or bundle here. Direct Marketplace submission is available in desktop Rustudio.");
            ui.hyperlink_to(
                "Marketplace publishing guide",
                "https://create.roblox.com/docs/marketplace/publish-to-marketplace",
            );
        }
        action
    }
}

enum Action {
    #[cfg(not(target_arch = "wasm32"))]
    Cloud,
    Expression(Ref, rbx_dom_weak::Ustr),
    Import,
    Create(bool),
    Prepare,
    #[cfg(not(target_arch = "wasm32"))]
    Cages,
    #[cfg(not(target_arch = "wasm32"))]
    Auto,
    Save,
    Bundle,
    Local,
    Plugin,
    Character,
    #[cfg(target_os = "linux")]
    Handoff,
    #[cfg(not(target_arch = "wasm32"))]
    Review,
}

#[cfg(not(target_arch = "wasm32"))]
fn clearance(ui: &mut Ui, value: &mut f32) {
    ui.add(
        DragValue::new(value)
            .prefix("Clearance ")
            .suffix(" studs")
            .speed(0.001)
            .range(0.001..=0.25),
    );
}

fn setup_ui(ui: &mut Ui, plugin: bool, _state: &mut Studio) -> Option<Action> {
    let mut action = None;
    #[cfg(not(target_arch = "wasm32"))]
    {
        ui.heading("Roblox Auto Setup");
        ui.label("Select a character model or MeshPart. Roblox can split the body into R15 parts, fit cages and rig the face.");
        if ui
            .add_enabled(
                _state.cloud.is_none(),
                egui::Button::new("Review selection…"),
            )
            .clicked()
        {
            action = Some(Action::Cloud);
        }
        ui.separator();
    }
    ui.heading("Local setup for R15 bodies and dynamic heads");
    ui.label("Select a model with 15 named R15 MeshParts, or one head MeshPart. Setup creates a copy with attachments and builds joints for segmented bodies.");
    #[cfg(not(target_arch = "wasm32"))]
    {
        let opts = &mut _state.options;
        ui.horizontal(|ui| {
            ui.checkbox(&mut opts.cages, "Fit missing body cages");
            if opts.cages {
                clearance(ui, &mut opts.pad);
            }
        });
        if opts.cages {
            ui.weak("Downloads the Roblox cage template once. Your mesh stays on this computer.");
        }
        ui.checkbox(&mut opts.face, "Rig the face for 17 expressions");
        if opts.face {
            ui.weak("Use an upright head facing −Z. Setup preserves existing FACS data and replaces other head skinning on the copy.");
            ui.collapsing("Facial landmarks", |ui| {
                ui.label("Fractions of head width or height, measured from the center.");
                for (i, title) in [
                    "Half eye spacing",
                    "Eye height",
                    "Mouth height",
                    "Brow height",
                    "Half mouth width",
                ]
                .iter()
                .enumerate()
                {
                    ui.horizontal(|ui| {
                        ui.label(*title);
                        ui.add(DragValue::new(&mut opts.anchors[i]).speed(0.005).range(
                            if i == 0 || i == 4 {
                                0.01..=0.45
                            } else {
                                -0.45..=0.45
                            },
                        ));
                    });
                }
                if ui.button("Reset landmarks").clicked() {
                    opts.anchors = rustudio_core::mech::UGC_FACE_LANDMARKS;
                }
            });
        }
        if ui
            .add_enabled(opts.face || opts.cages, egui::Button::new("Set up locally"))
            .clicked()
        {
            action = Some(Action::Auto);
        }
        ui.separator();
    }
    #[cfg(target_arch = "wasm32")]
    {
        ui.weak("Roblox Auto Setup, automatic cage generation, and local facial rigging are available in desktop Rustudio.");
        ui.separator();
    }
    ui.horizontal_wrapped(|ui| {
        if ui.button("Import 3D…").clicked() {
            action = Some(Action::Import);
        }
        if ui.button("Character builder").clicked() {
            action = Some(Action::Character);
        }
        if ui.button("Attachments and joints only").clicked() {
            action = Some(Action::Prepare);
        }
        if plugin && ui.button("Studio Avatar Setup").clicked() {
            action = Some(Action::Plugin);
        }
    });
    action
}

impl Editor {
    fn clear_face_preview(&mut self) -> bool {
        let Some((id, fc, key)) = self.ugc.face_preview.take() else {
            return false;
        };
        let doc = &mut self.game.doc;
        if doc.id == id && doc.visual_facs.get(&(fc, key)) == Some(&1.0) {
            doc.set_visual_facs(fc, key, 0.);
            doc.visual_facs.remove(&(fc, key));
        }
        true
    }

    pub(crate) fn ugc_window(&mut self, ctx: &egui::Context) {
        #[cfg(not(target_arch = "wasm32"))]
        if self
            .ugc
            .review
            .as_mut()
            .is_some_and(|review| !review.show(ctx))
        {
            self.ugc.review = None;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(panel) = &mut self.ugc.cloud {
            let (keep, result) =
                panel.show(ctx, self.game.play.is_none().then_some(self.game.doc.id));
            if !keep {
                self.ugc.cloud = None;
            }
            if let Some(mut dom) = result {
                auto_setup::place(self, &mut dom);
                match insert(&mut self.game.doc, dom, None, "") {
                    Ok(roots) => self.ugc_created(roots),
                    Err(e) => {
                        self.game.error(format!("Avatar Auto Setup: {e}"));
                        self.ugc.error = Some(e);
                    }
                }
            }
        }
        if self.ugc.tab.is_none() {
            if self.clear_face_preview() {
                ctx.request_repaint();
            }
            if self.ugc.preview.as_ref().is_some_and(|p| p.retired()) {
                self.ugc.preview = None;
            }
            return;
        }
        if self.game.play.is_some() || self.ugc.doc != self.game.doc.id {
            if self.clear_face_preview() {
                ctx.request_repaint();
            }
            self.ugc.close();
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(job) = &self.ugc.job {
            if let Ok(result) = job.result.try_recv().or_else(|e| match e {
                std::sync::mpsc::TryRecvError::Disconnected => {
                    Ok(Err("Generation worker stopped.".into()))
                }
                _ => Err(e),
            }) {
                let changed = job.revision != self.game.doc.place_revision;
                self.ugc.job = None;
                let result = if changed {
                    Err("The place changed. Run generation again.".into())
                } else {
                    result
                };
                match result {
                    Ok(generate::Generated::Body(dom)) => {
                        match insert(&mut self.game.doc, dom, None, "") {
                            Ok(roots) => self.ugc_created(roots),
                            Err(e) => self.ugc.error = Some(e),
                        }
                    }
                    Ok(generate::Generated::Clothing(h, old, a, b)) => {
                        if let Some((_, f)) = self
                            .ugc
                            .draft
                            .as_mut()
                            .filter(|(source, f)| *source == h && *f == old)
                        {
                            f.generated_cages = true;
                            f.inner = a;
                            f.outer = b;
                            f.skin = doc::enum_item_value("WrapLayerAutoSkin", "EnabledPreserve")
                                .unwrap_or(1);
                            self.ugc.refresh = true;
                        } else {
                            self.ugc.error =
                                Some("Draft changed. Generate the cages again.".into());
                        }
                    }
                    Err(e) => self.ugc.error = Some(e),
                }
            }
        }
        let plugin = self.builtin_tools.plugins_enabled
            && self
                .builtin_button_state(
                    "AvatarCompatibilityPreviewer",
                    Some("AvatarPreviewer"),
                    Some("previewAvatar"),
                )
                .0;
        let mut open = true;
        let mut action = None;
        let state = &mut self.ugc;
        let doc = &self.game.doc;
        let center = ctx.content_rect().center();
        let height = (ctx.content_rect().height() - 160.).clamp(245., 580.);
        egui::Window::new("Avatar • UGC creation")
            .open(&mut open)
            .default_pos(center - egui::vec2(330., height * 0.5))
            .default_height(height)
            .default_width(660.)
            .show(ctx, |ui| {
                #[cfg(not(target_arch = "wasm32"))]
                if state.job.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Generating avatar data…");
                        if ui.button("Cancel").clicked() {
                            if let Some(job) = state.job.take() {
                                job.cancel();
                            }
                        }
                    });
                    return;
                }
                ui.horizontal_wrapped(|ui| {
                    for (id, title) in [
                        (SETUP, "Body & head"),
                        (FIT, "Accessory"),
                        (LAYER, "Layered"),
                        (CHECK, "UGC Validation"),
                    ] {
                        if ui.selectable_label(state.active(id), title).clicked() {
                            state.switch(id, doc);
                        }
                    }
                });
                ui.separator();
                let fitting = matches!(state.tab, Some(FIT | LAYER));
                let footer = if fitting { 36. } else { 0. };
                egui::ScrollArea::vertical()
                    .max_height((ui.available_height() - footer).max(120.))
                    .show(ui, |ui| {
                        match state.tab {
                            Some(SETUP) => action = setup_ui(ui, plugin, state),
                            Some(CHECK) => action = state.validation_ui(ui, doc),
                            _ => {
                                ui.horizontal_top(|ui| {
                                    ui.vertical(|ui| {
                                        ui.set_width(360.);
                                        action = state.fit_ui(ui, doc);
                                    });
                                    if state.draft.is_some() {
                                        ui.vertical(|ui| {
                                            ui.set_width(270.);
                                            state.draw_preview(ui, doc);
                                        });
                                    }
                                });
                            }
                        }
                        if let Some(e) = state.error.as_ref() {
                            ui.label(RichText::new(e).color(ui.visuals().error_fg_color));
                        }
                    });
                if fitting && state.draft.is_some() {
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("Create accessory").clicked() {
                            action = Some(Action::Create(false));
                        }
                        if ui
                            .add_enabled(
                                state.rig.is_some(),
                                egui::Button::new("Equip copy on rig"),
                            )
                            .clicked()
                        {
                            action = Some(Action::Create(true));
                        }
                    });
                }
            });
        if !open {
            if self.clear_face_preview() {
                ctx.request_repaint();
            }
            self.ugc.close();
            return;
        }
        if !matches!(action, Some(Action::Expression(..))) && self.clear_face_preview() {
            ctx.request_repaint();
        }
        if let Some(a) = action {
            if let Err(e) = self.ugc_action(a, ctx) {
                self.ugc.error = Some(e);
            }
        }
    }

    fn ugc_created(&mut self, roots: Vec<Ref>) {
        self.select_created(roots);
        self.ugc.switch(CHECK, &self.game.doc);
        let doc = &self.game.doc;
        let Ok(r) = selected(doc) else {
            return;
        };
        self.ugc.report = Some((r, doc.place_revision, validation::check(doc, r)));
    }
    fn ugc_action(&mut self, a: Action, ctx: &egui::Context) -> Result<(), String> {
        match a {
            #[cfg(not(target_arch = "wasm32"))]
            Action::Cloud => {
                let doc = &self.game.doc;
                self.ugc.cloud = Some(auto_setup::Panel::new(doc, selected(doc)?, ctx.clone())?);
            }
            Action::Expression(fc, key) => {
                if self.ugc.face_preview == Some((self.game.doc.id, fc, key)) {
                    return Ok(());
                }
                self.clear_face_preview();
                let doc = &mut self.game.doc;
                if doc.visual_facs.contains_key(&(fc, key)) {
                    return Err("Stop the animation preview before trying expressions.".into());
                }
                doc.set_visual_facs(fc, key, 1.);
                self.ugc.face_preview = Some((doc.id, fc, key));
                ctx.request_repaint();
            }
            Action::Import => self.import_3d_file(),
            Action::Character => self.ui_action(ctx, "character"),
            Action::Plugin => {
                self.trigger_builtin_plugin_button(
                    "AvatarCompatibilityPreviewer",
                    Some("AvatarPreviewer"),
                    Some("previewAvatar"),
                );
                self.ugc.close();
            }
            #[cfg(not(target_arch = "wasm32"))]
            Action::Auto | Action::Cages => {
                let doc = &self.game.doc;
                let dir = doc
                    .path
                    .as_deref()
                    .and_then(|p| p.parent())
                    .map(|p| p.to_owned());
                let opts = self.ugc.options;
                self.ugc.error = None;
                self.ugc.job = Some(if matches!(a, Action::Auto) {
                    let dom = body::prepare(doc, selected(doc)?)?;
                    generate::Job::start(doc.place_revision, ctx, move |cancel| {
                        generate::setup_cancellable(dom, dir.as_deref(), opts, Some(&cancel))
                            .map(generate::Generated::Body)
                    })
                } else {
                    let (h, f) = self.ugc.draft.clone().ok_or("Select a mesh.")?;
                    let id = uri(doc, h, "MeshId");
                    generate::Job::start(doc.place_revision, ctx, move |cancel| {
                        let (a, b) = generate::clothing_cancellable(
                            &id,
                            dir.as_deref(),
                            &f.category().name,
                            opts.pad,
                            Some(&cancel),
                        )?;
                        Ok(generate::Generated::Clothing(h, f, a, b))
                    })
                });
            }
            Action::Create(_) | Action::Prepare => {
                let doc = &mut self.game.doc;
                let roots = if let Action::Create(equip) = a {
                    let (h, fit) = self.ugc.draft.as_ref().ok_or("Choose a mesh.")?;
                    let dom = fit.build(doc, *h, false)?;
                    let rig = if equip {
                        Some(self.ugc.rig.ok_or("Select a rig.")?)
                    } else {
                        None
                    };
                    insert(doc, dom, rig, &fit.mount().name)?
                } else {
                    let dom = body::prepare(doc, selected(doc)?)?;
                    insert(doc, dom, None, "")?
                };
                self.ugc_created(roots);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Action::Review => {
                let doc = &self.game.doc;
                self.ugc.review = Some(marketplace::Review::new(doc, selected(doc)?)?);
            }
            Action::Save => self.save_selection(),
            Action::Bundle => self.export_bundle(),
            Action::Local => self.open_local_assets(),
            #[cfg(target_os = "linux")]
            Action::Handoff => {
                let doc = &self.game.doc;
                let bytes = studio_place(doc, selected(doc)?)?;
                let dir = rustudio_core::assets::cache_dir().join("ugc");
                let path = dir.join(format!("UGC-{}.rbxl", rbx_dom_weak::new_ref()));
                crate::autosave::atomic_write_file(&path, &bytes)?;
                prune_stale_handoffs(&dir);
                let mut child = std::process::Command::new("vinegar")
                    .arg(&path)
                    .spawn()
                    .map_err(|e| {
                        format!(
                            "Could not start Vinegar ({e}). Open {} in Studio.",
                            path.display()
                        )
                    })?;
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                self.info(format!(
                    "Sent a local copy to Vinegar at {}",
                    path.display()
                ));
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub(super) fn studio_place(doc: &Document, r: Ref) -> Result<Vec<u8>, String> {
    let mut place = Document::new_place();
    let copy = doc.dom.clone_multiple_into_external(&[r], &mut place.dom)[0];
    place.dom.transfer_within(copy, place.default_parent());
    // A rig weld references the Studio user's character, outside this export.
    let welds: Vec<_> = place
        .dom
        .descendants_of(copy)
        .filter(|i| i.class == "Weld" && i.name == "AccessoryWeld")
        .map(|i| i.referent())
        .collect();
    for w in welds {
        place.dom.destroy(w)
    }
    place.encode_all(false)
}
