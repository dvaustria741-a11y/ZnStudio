//! Studio-style "Save to Roblox" Asset Configuration dialog & upload worker
//! for Explorer selections (`Model` and `Animation`) and `Plugin:SaveSelectedToRoblox`.
//!
//! Supports creating a new asset (`POST /assets/user-auth/v1/assets`) or
//! overwriting an existing one (`PATCH /assets/user-auth/v1/assets/{id}`),
//! choosing `Me` or a Roblox Group as creator, browsing/filtering the chosen
//! creator's existing Roblox Models or Animations, and caching uploaded bytes
//! locally for immediate use.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};

use egui::{Align, Align2, Context, Id, Layout, RichText, Stroke, Vec2};
use rbx_dom_weak::types::Ref;

use rustudio_account::cloud::{AssetUploadRequest, UploadedAsset};
#[cfg(not(target_arch = "wasm32"))]
use rustudio_account::{AccountConfig, Client};
use rustudio_account::{CloudApi, Endpoints, Session};
#[cfg(not(target_arch = "wasm32"))]
use rustudio_core::assets::AssetRef;
use rustudio_core::doc::{self, Document};

/// Which Roblox asset type a "Save to Roblox" dialog publishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveAssetKind {
    Model,
    Animation,
}

impl SaveAssetKind {
    pub fn api_type(self) -> &'static str {
        match self {
            Self::Model => "Model",
            Self::Animation => "Animation",
        }
    }

    pub fn creations_name(self) -> &'static str {
        match self {
            Self::Model => "Model",
            Self::Animation => "Animation",
        }
    }

    pub fn filename(self) -> &'static str {
        match self {
            Self::Model => "model.rbxm",
            Self::Animation => "animation.rbxm",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Model => "Model",
            Self::Animation => "Animation",
        }
    }

    pub fn plural_lower(self) -> &'static str {
        match self {
            Self::Model => "models",
            Self::Animation => "animations",
        }
    }

    /// Studio keeps uploaded Models off sale with `expectedPrice: 0`.
    pub fn expected_price(self) -> Option<u64> {
        match self {
            Self::Model => Some(0),
            Self::Animation => None,
        }
    }

    /// Studio's Asset Configuration dialog passes `PublishAsPackage = "false"`
    /// in `additionalParameters` when publishing a new standalone Model so
    /// Roblox creates a regular Model (distributable on the Creator Store)
    /// instead of defaulting to a Package.
    pub fn additional_parameters(self, overwrite: bool) -> &'static [(&'static str, &'static str)] {
        match (self, overwrite) {
            (Self::Model, false) => &[("PublishAsPackage", "false")],
            _ => &[],
        }
    }
}

/// Infers whether `sel` should be published as an `Animation` (single
/// `KeyframeSequence` / `CurveAnimation`) or a `Model`.
pub fn infer_kind(doc: &Document, sel: &[Ref]) -> SaveAssetKind {
    if sel.len() == 1
        && doc
            .class_of(sel[0])
            .is_some_and(|c| doc::is_a(&c, "AnimationClip"))
    {
        SaveAssetKind::Animation
    } else {
        SaveAssetKind::Model
    }
}

fn selection_has_package_link(doc: &Document, roots: &[Ref]) -> bool {
    let mut stack: Vec<Ref> = roots.to_vec();
    while let Some(r) = stack.pop() {
        let Some(inst) = doc.dom.get_by_ref(r) else {
            continue;
        };
        if inst.class == "PackageLink" {
            return true;
        }
        stack.extend_from_slice(inst.children());
    }
    false
}

/// Encodes `sel` to binary `.rbxm` for Roblox upload. For `SaveAssetKind::Model`,
/// strips any `PackageLink` instances from a temporary cloned export subtree
/// (leaving the live document untouched) so Roblox does not reject Creator Store
/// model uploads with "The user is not authorized to distribute packages".
///
/// Returns `(rbxm_bytes, stripped_package_link_count)`.
pub fn encode_selection_for_upload(
    doc: &Document,
    sel: &[Ref],
    kind: SaveAssetKind,
) -> Result<(Vec<u8>, usize), String> {
    let top = doc.top_level(sel);
    if top.is_empty() {
        return Err("Selection is empty.".into());
    }
    if kind != SaveAssetKind::Model || !selection_has_package_link(doc, &top) {
        return doc.encode(&top, false).map(|bytes| (bytes, 0));
    }

    let mut export_dom = rbx_dom_weak::WeakDom::new(rbx_dom_weak::InstanceBuilder::new("DataModel"));
    let mut export_roots = doc.dom.clone_multiple_into_external(&top, &mut export_dom);
    if rustudio_core::terrain_store::has_stand_in(&doc.dom) {
        rustudio_core::terrain_store::materialize(&mut export_dom);
    }

    let pkg_refs: Vec<Ref> = export_roots
        .iter()
        .flat_map(|&root| export_dom.descendants_of(root))
        .filter(|inst| inst.class == "PackageLink")
        .map(|inst| inst.referent())
        .collect();
    let mut stripped = 0usize;
    for r in pkg_refs {
        if export_dom.get_by_ref(r).is_some() {
            export_roots.retain(|&root| root != r);
            export_dom.destroy(r);
            stripped += 1;
        }
    }
    if export_roots.is_empty() {
        return Err(
            "Selection only contains PackageLink instances, which cannot be uploaded as a Model."
                .into(),
        );
    }

    let mut out = Vec::new();
    doc::binary_to_writer(&mut out, &export_dom, &export_roots).map_err(|e| e.to_string())?;
    Ok((out, stripped))
}

fn format_upload_error(raw: String) -> String {
    if raw
        .to_ascii_lowercase()
        .contains("not authorized to distribute packages")
    {
        format!(
            "Roblox rejected this upload because it contains restricted package data ({raw}). \
             Remove any PackageLink instances or upload to a group/account authorized to distribute packages."
        )
    } else {
        raw
    }
}

/// A creator entry in the Save to Roblox dialog (`Me` or a Roblox Group).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatorOption {
    pub group_id: Option<u64>,
    pub label: String,
}

/// An existing Roblox Model or Animation owned by the chosen creator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingAsset {
    pub id: u64,
    pub name: String,
}

/// Upload parameters submitted to the background worker.
#[derive(Debug, Clone)]
pub struct UploadJob {
    pub kind: SaveAssetKind,
    pub title: String,
    pub description: String,
    pub group_id: Option<u64>,
    pub overwrite_asset_id: Option<u64>,
    pub rbxm_bytes: Vec<u8>,
}

enum WorkerMsg {
    CreatorsLoaded(Vec<CreatorOption>),
    ExistingLoaded {
        group_id: Option<u64>,
        items: Vec<ExistingAsset>,
        error: Option<String>,
    },
    UploadFinished(Result<UploadedAsset, String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogEvent {
    Open,
    Closed,
    Submitted,
    Published {
        kind: SaveAssetKind,
        asset_id: u64,
        revision_id: Option<u64>,
    },
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Status {
    Editing,
    Uploading,
    Succeeded {
        asset_id: u64,
        revision_id: Option<u64>,
        copied: bool,
    },
    Failed(String),
}

/// Self-contained egui modal & background worker for "Save to Roblox".
pub struct SaveToRobloxDialog {
    pub kind: SaveAssetKind,
    pub title: String,
    pub description: String,
    rbxm_bytes: Vec<u8>,
    stripped_package_links: usize,
    creator_index: usize,
    creators: Vec<CreatorOption>,
    loading_creators: bool,
    overwrite_mode: bool,
    existing_asset_id_text: String,
    existing_assets: Vec<ExistingAsset>,
    loading_existing: bool,
    existing_error: Option<String>,
    existing_filter: String,
    existing_loaded_for: Option<Option<u64>>,
    signed_in: bool,
    status: Status,
    tx: Sender<WorkerMsg>,
    rx: Receiver<WorkerMsg>,
}

impl SaveToRobloxDialog {
    pub fn open(kind: SaveAssetKind, default_title: String, rbxm_bytes: Vec<u8>) -> Self {
        let (tx, rx) = mpsc::channel();
        let me_label = default_creator_label();
        let signed_in = me_label.is_some();
        let creators = vec![CreatorOption {
            group_id: None,
            label: me_label.unwrap_or_else(|| "Me".to_string()),
        }];
        let title = if default_title.trim().is_empty() {
            kind.label().to_string()
        } else {
            default_title.chars().take(50).collect()
        };
        if signed_in {
            let tx_c = tx.clone();
            #[cfg(target_arch = "wasm32")]
            wasm_bindgen_futures::spawn_local(async move {
                let list = match open_session() {
                    Ok(session) => {
                        let api = CloudApi::new(session, Endpoints::default(), None);
                        fetch_creators_async(&api).await
                    }
                    Err(_) => vec![CreatorOption {
                        group_id: None,
                        label: "Me".to_string(),
                    }],
                };
                let _ = tx_c.send(WorkerMsg::CreatorsLoaded(list));
            });
            #[cfg(not(target_arch = "wasm32"))]
            std::thread::spawn(move || {
                let list = match open_session() {
                    Ok(session) => {
                        let api = CloudApi::new(session, Endpoints::default(), None);
                        fetch_creators_with(&api)
                    }
                    Err(_) => vec![CreatorOption {
                        group_id: None,
                        label: "Me".to_string(),
                    }],
                };
                let _ = tx_c.send(WorkerMsg::CreatorsLoaded(list));
            });
        }
        Self {
            kind,
            title,
            description: String::new(),
            rbxm_bytes,
            stripped_package_links: 0,
            creator_index: 0,
            creators,
            loading_creators: signed_in,
            overwrite_mode: false,
            existing_asset_id_text: String::new(),
            existing_assets: Vec::new(),
            loading_existing: false,
            existing_error: None,
            existing_filter: String::new(),
            existing_loaded_for: None,
            signed_in,
            status: Status::Editing,
            tx,
            rx,
        }
    }

    pub fn is_uploading(&self) -> bool {
        matches!(self.status, Status::Uploading)
    }

    pub fn with_stripped_package_links(mut self, count: usize) -> Self {
        self.stripped_package_links = count;
        self
    }

    /// Polls background worker replies and renders the Asset Configuration window.
    pub fn show(&mut self, ctx: &Context, window_id: Id) -> DialogEvent {
        let mut event = DialogEvent::Open;

        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                WorkerMsg::CreatorsLoaded(list) => {
                    let prev_group = self
                        .creators
                        .get(self.creator_index)
                        .and_then(|c| c.group_id);
                    self.creators = list;
                    self.creator_index = self
                        .creators
                        .iter()
                        .position(|c| c.group_id == prev_group)
                        .unwrap_or(0);
                    self.loading_creators = false;
                }
                WorkerMsg::ExistingLoaded {
                    group_id,
                    items,
                    error,
                } => {
                    if self.existing_loaded_for == Some(group_id) {
                        self.existing_assets = items;
                        self.existing_error = error;
                        self.loading_existing = false;
                    }
                }
                WorkerMsg::UploadFinished(Ok(uploaded)) => {
                    self.status = Status::Succeeded {
                        asset_id: uploaded.asset_id,
                        revision_id: uploaded.revision_id,
                        copied: false,
                    };
                    event = DialogEvent::Published {
                        kind: self.kind,
                        asset_id: uploaded.asset_id,
                        revision_id: uploaded.revision_id,
                    };
                }
                WorkerMsg::UploadFinished(Err(err)) => {
                    self.status = Status::Failed(err.clone());
                    event = DialogEvent::Failed(err);
                }
            }
        }

        let uploading = self.is_uploading();
        if uploading || self.loading_creators || self.loading_existing {
            ctx.request_repaint();
        }

        let accent = rustudio_engine::theme::accent();
        let text_col = rustudio_engine::theme::text();
        let dimmed = rustudio_engine::theme::text_dim();
        let dark = rustudio_engine::theme::is_dark();
        let list_bg = if dark {
            rustudio_engine::theme::panel_dark()
        } else {
            rustudio_engine::theme::faint_bg()
        };
        let border = rustudio_engine::theme::divider();
        let success_col = rustudio_engine::theme::success();
        let error_col = rustudio_engine::theme::error();

        let mut open = true;
        let mut close_clicked = false;
        let win_title = format!("Asset Configuration — Save {} to Roblox", self.kind.label());
        let screen = ctx.content_rect();
        let win_w = (screen.width() - 24.0).clamp(300.0, 480.0);
        let inner_w = (win_w - 36.0).max(260.0);
        let field_w = (inner_w - 110.0).max(140.0);
        let max_body_h = (screen.height() - 120.0).max(180.0);

        let window_frame = egui::Frame::window(&ctx.global_style())
            .fill(rustudio_engine::theme::panel())
            .stroke(Stroke::new(1.0, border))
            .inner_margin(egui::Margin::ZERO);

        egui::Window::new(win_title)
            .id(window_id)
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .constrain_to(screen)
            .fixed_size(Vec2::new(win_w, 0.0))
            .frame(window_frame)
            .show(ctx, |ui| {
                ui.set_min_width(win_w);

                // Completion view
                if let Status::Succeeded {
                    asset_id,
                    revision_id,
                    ref mut copied,
                } = self.status
                {
                    let uri = format!("rbxassetid://{asset_id}");
                    egui::Frame::NONE
                        .inner_margin(egui::Margin::symmetric(18, 16))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let (ir, _) = ui.allocate_exact_size(Vec2::splat(22.0), egui::Sense::hover());
                                ui.painter().circle_filled(
                                    ir.center(),
                                    11.0,
                                    success_col.gamma_multiply(if dark { 0.2 } else { 0.14 }),
                                );
                                let c = ir.center();
                                let check_stroke = Stroke::new(2.0, success_col);
                                ui.painter().line_segment(
                                    [egui::pos2(c.x - 4.5, c.y + 0.5), egui::pos2(c.x - 1.2, c.y + 3.8)],
                                    check_stroke,
                                );
                                ui.painter().line_segment(
                                    [egui::pos2(c.x - 1.2, c.y + 3.8), egui::pos2(c.x + 4.8, c.y - 3.2)],
                                    check_stroke,
                                );
                                let heading = match revision_id {
                                    Some(v) if self.overwrite_mode => format!(
                                        "Successfully updated {} (version {v})",
                                        self.kind.label().to_ascii_lowercase()
                                    ),
                                    _ => format!(
                                        "Successfully submitted {}!",
                                        self.kind.label().to_ascii_lowercase()
                                    ),
                                };
                                ui.label(RichText::new(heading).color(text_col).size(14.5).strong());
                            });
                            ui.add_space(12.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Asset ID").color(dimmed));
                                let mut id_str = asset_id.to_string();
                                ui.add(
                                    egui::TextEdit::singleline(&mut id_str)
                                        .desired_width(140.0)
                                        .interactive(true),
                                );
                                if ui.button("Copy ID").clicked() {
                                    ctx.copy_text(asset_id.to_string());
                                    *copied = true;
                                }
                                if ui.button("Copy URI").clicked() {
                                    ctx.copy_text(uri.clone());
                                    *copied = true;
                                }
                            });
                            ui.add_space(6.0);
                            ui.label(RichText::new(&uri).monospace().small().color(dimmed));
                            if *copied {
                                ui.add_space(4.0);
                                ui.label(RichText::new("Copied to clipboard").small().color(success_col));
                            }
                        });
                    egui::Frame::NONE
                        .fill(list_bg)
                        .stroke(Stroke::new(1.0, border))
                        .inner_margin(egui::Margin::symmetric(18, 10))
                        .show(ui, |ui| {
                            ui.set_min_width(inner_w);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Close")
                                                .size(13.0)
                                                .color(rustudio_engine::theme::text_on(accent)),
                                        )
                                        .fill(accent)
                                        .corner_radius(egui::CornerRadius::same(6))
                                        .min_size(Vec2::new(88.0, 30.0)),
                                    )
                                    .clicked()
                                {
                                    close_clicked = true;
                                }
                            });
                        });
                    return;
                }

                if uploading {
                    egui::Frame::NONE
                        .inner_margin(egui::Margin::symmetric(18, 28))
                        .show(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                ui.add(egui::Spinner::new().size(22.0));
                                ui.add_space(10.0);
                                let verb = if self.overwrite_mode {
                                    format!(
                                        "Updating {} on Roblox…",
                                        self.kind.label().to_ascii_lowercase()
                                    )
                                } else {
                                    format!(
                                        "Saving {} to Roblox…",
                                        self.kind.label().to_ascii_lowercase()
                                    )
                                };
                                ui.label(RichText::new(verb).size(13.5).color(text_col));
                            });
                        });
                    return;
                }

                let mut current_group_out = None;
                let mut can_submit = false;
                let mut parsed_overwrite = None;

                egui::Frame::NONE
                    .inner_margin(egui::Margin::symmetric(18, 14))
                    .show(ui, |ui| {
                        ui.set_min_width(inner_w);
                        egui::ScrollArea::vertical()
                            .max_height(max_body_h)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                if !self.signed_in {
                                    egui::Frame::NONE
                                        .fill(rustudio_engine::theme::warn().gamma_multiply(if dark { 0.16 } else { 0.12 }))
                                        .stroke(Stroke::new(1.0, rustudio_engine::theme::warn().gamma_multiply(0.5)))
                                        .corner_radius(6.0)
                                        .inner_margin(egui::Margin::symmetric(10, 8))
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(
                                                    "You are not signed in. Sign in via the Account menu to save assets to Roblox.",
                                                )
                                                .color(text_col)
                                                .small(),
                                            );
                                        });
                                    ui.add_space(10.0);
                                }

                                if self.stripped_package_links > 0 {
                                    let noun = if self.stripped_package_links == 1 {
                                        "PackageLink"
                                    } else {
                                        "PackageLinks"
                                    };
                                    egui::Frame::NONE
                                        .fill(accent.gamma_multiply(if dark { 0.14 } else { 0.10 }))
                                        .stroke(Stroke::new(1.0, accent.gamma_multiply(0.4)))
                                        .corner_radius(6.0)
                                        .inner_margin(egui::Margin::symmetric(10, 8))
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(format!(
                                                    "Removed {} {noun} from the exported copy for Roblox Creator Store compatibility (your scene was not modified).",
                                                    self.stripped_package_links,
                                                ))
                                                .color(text_col)
                                                .small(),
                                            );
                                        });
                                    ui.add_space(10.0);
                                }

                                // Mode toggle: Create New vs Overwrite Existing
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    for (is_ow, lbl) in [(false, "Create New"), (true, "Overwrite Existing…")] {
                                        let active = self.overwrite_mode == is_ow;
                                        let fill = if active {
                                            accent
                                        } else if dark {
                                            rustudio_engine::theme::panel_alt()
                                        } else {
                                            rustudio_engine::theme::faint_bg()
                                        };
                                        let fg = if active {
                                            rustudio_engine::theme::text_on(accent)
                                        } else {
                                            text_col
                                        };
                                        let mut btn = egui::Button::new(RichText::new(lbl).size(12.5).color(fg))
                                            .fill(fill)
                                            .corner_radius(egui::CornerRadius::same(6))
                                            .min_size(Vec2::new(100.0, 28.0));
                                        if !active {
                                            btn = btn.stroke(Stroke::new(1.0, border));
                                        }
                                        if ui.add(btn).clicked() {
                                            self.overwrite_mode = is_ow;
                                        }
                                    }
                                });
                                ui.add_space(10.0);
                                ui.separator();
                                ui.add_space(10.0);

                                let selected_label = self
                                    .creators
                                    .get(self.creator_index)
                                    .map(|c| c.label.as_str())
                                    .unwrap_or("Me");

                                egui::Grid::new((window_id, "form_grid"))
                                    .num_columns(2)
                                    .spacing([12.0, 10.0])
                                    .show(ui, |ui| {
                                        ui.label(RichText::new("Title").color(text_col));
                                        ui.add(
                                            egui::TextEdit::singleline(&mut self.title)
                                                .char_limit(50)
                                                .desired_width(field_w)
                                                .hint_text(format!("{} name", self.kind.label())),
                                        );
                                        ui.end_row();

                                        ui.label(RichText::new("Description").color(text_col));
                                        ui.add(
                                            egui::TextEdit::multiline(&mut self.description)
                                                .char_limit(1000)
                                                .desired_rows(3)
                                                .desired_width(field_w)
                                                .hint_text("Optional description"),
                                        );
                                        ui.end_row();

                                        ui.label(RichText::new("Creator").color(text_col));
                                        ui.horizontal(|ui| {
                                            egui::ComboBox::from_id_salt((window_id, "creator"))
                                                .width((field_w - 36.0).max(120.0))
                                                .selected_text(selected_label)
                                                .show_ui(ui, |ui| {
                                                    for (idx, creator) in self.creators.iter().enumerate() {
                                                        ui.selectable_value(
                                                            &mut self.creator_index,
                                                            idx,
                                                            &creator.label,
                                                        );
                                                    }
                                                });
                                            if self.loading_creators {
                                                ui.spinner();
                                            }
                                        });
                                        ui.end_row();

                                        ui.label(RichText::new("Asset Type").color(dimmed));
                                        ui.label(RichText::new(self.kind.label()).color(dimmed));
                                        ui.end_row();
                                    });

                                let current_group = self
                                    .creators
                                    .get(self.creator_index)
                                    .and_then(|c| c.group_id);
                                current_group_out = current_group;

                                if self.overwrite_mode {
                                    if self.signed_in
                                        && !self.loading_existing
                                        && self.existing_loaded_for != Some(current_group)
                                    {
                                        self.trigger_load_existing(current_group);
                                    }

                                    ui.add_space(10.0);
                                    ui.separator();
                                    ui.add_space(8.0);
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new("Target Asset ID").color(text_col));
                                        ui.add(
                                            egui::TextEdit::singleline(&mut self.existing_asset_id_text)
                                                .desired_width((inner_w - 205.0).max(110.0))
                                                .hint_text("123456789 or rbxassetid://…"),
                                        );
                                        if self.signed_in
                                            && !self.loading_existing
                                            && ui.small_button("Refresh").clicked()
                                        {
                                            self.trigger_load_existing(current_group);
                                        }
                                    });

                                    ui.add_space(6.0);
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.existing_filter)
                                            .desired_width(inner_w)
                                            .hint_text(format!("Filter existing {}…", self.kind.plural_lower())),
                                    );
                                    ui.add_space(6.0);

                                    egui::Frame::NONE
                                        .fill(list_bg)
                                        .stroke(Stroke::new(1.0, border))
                                        .corner_radius(6.0)
                                        .inner_margin(egui::Margin::same(6))
                                        .show(ui, |ui| {
                                            ui.set_width((inner_w - 14.0).max(200.0));
                                            ui.set_min_height(110.0);
                                            if self.loading_existing {
                                                ui.horizontal(|ui| {
                                                    ui.spinner();
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "Loading existing {}…",
                                                            self.kind.plural_lower()
                                                        ))
                                                        .small()
                                                        .color(dimmed),
                                                    );
                                                });
                                            } else if let Some(err) = &self.existing_error {
                                                ui.label(RichText::new(err).small().color(error_col));
                                            } else if self.existing_assets.is_empty() {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "No existing {} found for this creator. You can still enter an Asset ID above.",
                                                        self.kind.plural_lower()
                                                    ))
                                                    .small()
                                                    .color(dimmed),
                                                );
                                            } else {
                                                let filter = self.existing_filter.trim().to_ascii_lowercase();
                                                let parsed_cur = parse_asset_id(&self.existing_asset_id_text);
                                                egui::ScrollArea::vertical()
                                                    .max_height(126.0)
                                                    .show(ui, |ui| {
                                                        for item in &self.existing_assets {
                                                            if !filter.is_empty()
                                                                && !item.name.to_ascii_lowercase().contains(&filter)
                                                                && !item.id.to_string().contains(&filter)
                                                            {
                                                                continue;
                                                            }
                                                            let selected = parsed_cur == Some(item.id);
                                                            let row = format!("{}  ({})", item.name, item.id);
                                                            if ui
                                                                .add(
                                                                    egui::Button::selectable(selected, row)
                                                                        .truncate()
                                                                        .min_size(Vec2::new(ui.available_width(), 24.0)),
                                                                )
                                                                .clicked()
                                                            {
                                                                self.existing_asset_id_text = item.id.to_string();
                                                                if self.title.trim().is_empty()
                                                                    || self.title == self.kind.label()
                                                                {
                                                                    self.title = item.name.clone();
                                                                }
                                                            }
                                                        }
                                                    });
                                            }
                                        });
                                }

                                if let Status::Failed(ref err) = self.status {
                                    ui.add_space(10.0);
                                    egui::Frame::NONE
                                        .fill(error_col.gamma_multiply(if dark { 0.16 } else { 0.10 }))
                                        .stroke(Stroke::new(1.0, error_col.gamma_multiply(0.45)))
                                        .corner_radius(6.0)
                                        .inner_margin(egui::Margin::symmetric(10, 7))
                                        .show(ui, |ui| {
                                            ui.label(RichText::new(err).color(error_col).small());
                                        });
                                }

                                parsed_overwrite = if self.overwrite_mode {
                                    parse_asset_id(&self.existing_asset_id_text)
                                } else {
                                    None
                                };
                                let title_ok = !self.title.trim().is_empty();
                                let overwrite_ok = !self.overwrite_mode || parsed_overwrite.is_some();
                                can_submit = self.signed_in && title_ok && overwrite_ok;
                            });
                    });

                // Footer bar
                egui::Frame::NONE
                    .fill(list_bg)
                    .stroke(Stroke::new(1.0, border))
                    .inner_margin(egui::Margin::symmetric(18, 10))
                    .show(ui, |ui| {
                        ui.set_min_width(inner_w);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let submit_label = if self.overwrite_mode { "Overwrite" } else { "Submit" };
                            let submit_fill = if can_submit {
                                accent
                            } else {
                                rustudio_engine::theme::panel_alt()
                            };
                            let submit_fg = if can_submit {
                                rustudio_engine::theme::text_on(accent)
                            } else {
                                dimmed
                            };
                            if ui
                                .add_enabled(
                                    can_submit,
                                    egui::Button::new(RichText::new(submit_label).size(13.0).color(submit_fg))
                                        .fill(submit_fill)
                                        .corner_radius(egui::CornerRadius::same(6))
                                        .min_size(Vec2::new(96.0, 30.0)),
                                )
                                .clicked()
                            {
                                self.status = Status::Uploading;
                                let job = UploadJob {
                                    kind: self.kind,
                                    title: self.title.trim().to_string(),
                                    description: self.description.trim().to_string(),
                                    group_id: current_group_out,
                                    overwrite_asset_id: parsed_overwrite,
                                    rbxm_bytes: self.rbxm_bytes.clone(),
                                };
                                let tx = self.tx.clone();
                                let ctx2 = ctx.clone();
                                #[cfg(target_arch = "wasm32")]
                                wasm_bindgen_futures::spawn_local(async move {
                                    let res = match open_session() {
                                        Ok(session) => {
                                            let api = CloudApi::new(session, Endpoints::default(), None);
                                            upload_async(&api, &job).await
                                        }
                                        Err(e) => Err(e),
                                    };
                                    let _ = tx.send(WorkerMsg::UploadFinished(res));
                                    ctx2.request_repaint();
                                });
                                #[cfg(not(target_arch = "wasm32"))]
                                std::thread::spawn(move || {
                                    let res = open_session().and_then(|session| {
                                        let api = CloudApi::new(session, Endpoints::default(), None);
                                        upload_with(&api, &job)
                                    });
                                    let _ = tx.send(WorkerMsg::UploadFinished(res));
                                    ctx2.request_repaint();
                                });
                                event = DialogEvent::Submitted;
                            }
                            ui.add_space(6.0);
                            if ui
                                .add(
                                    egui::Button::new(RichText::new("Cancel").size(13.0).color(text_col))
                                        .fill(if dark {
                                            rustudio_engine::theme::panel_alt()
                                        } else {
                                            rustudio_engine::theme::panel()
                                        })
                                        .stroke(Stroke::new(1.0, border))
                                        .corner_radius(egui::CornerRadius::same(6))
                                        .min_size(Vec2::new(82.0, 30.0)),
                                )
                                .clicked()
                            {
                                close_clicked = true;
                            }
                        });
                    });
            });

        if close_clicked || (!open && !uploading) {
            return DialogEvent::Closed;
        }
        event
    }

    fn trigger_load_existing(&mut self, group_id: Option<u64>) {
        self.loading_existing = true;
        self.existing_loaded_for = Some(group_id);
        self.existing_error = None;
        let kind = self.kind;
        let tx = self.tx.clone();
        #[cfg(target_arch = "wasm32")]
        wasm_bindgen_futures::spawn_local(async move {
            let msg = match open_session() {
                Ok(session) => {
                    let api = CloudApi::new(session, Endpoints::default(), None);
                    match fetch_existing_async(&api, kind, group_id).await {
                        Ok(items) => WorkerMsg::ExistingLoaded {
                            group_id,
                            items,
                            error: None,
                        },
                        Err(e) => WorkerMsg::ExistingLoaded {
                            group_id,
                            items: Vec::new(),
                            error: Some(e),
                        },
                    }
                }
                Err(e) => WorkerMsg::ExistingLoaded {
                    group_id,
                    items: Vec::new(),
                    error: Some(e),
                },
            };
            let _ = tx.send(msg);
        });
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || {
            let msg = match open_session() {
                Ok(session) => {
                    let api = CloudApi::new(session, Endpoints::default(), None);
                    match fetch_existing_with(&api, kind, group_id) {
                        Ok(items) => WorkerMsg::ExistingLoaded {
                            group_id,
                            items,
                            error: None,
                        },
                        Err(e) => WorkerMsg::ExistingLoaded {
                            group_id,
                            items: Vec::new(),
                            error: Some(e),
                        },
                    }
                }
                Err(e) => WorkerMsg::ExistingLoaded {
                    group_id,
                    items: Vec::new(),
                    error: Some(e),
                },
            };
            let _ = tx.send(msg);
        });
    }
}

/// Parses a numeric asset ID from plain digits, `rbxassetid://<id>`, or Roblox URLs.
pub fn parse_asset_id(text: &str) -> Option<u64> {
    crate::anim_editor::publish::parse_animation_asset_id(text)
}

fn default_creator_label() -> Option<String> {
    crate::anim_editor::publish::default_creator_label()
}

pub(crate) fn open_session() -> Result<Session, String> {
    if let Some(shared) = rustudio_core::assets::session_client() {
        if let Ok(guard) = shared.lock() {
            if let Some(client) = guard.as_ref() {
                return Ok(client.session.downloader());
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        return Err("Sign in to your Roblox account to save assets to Roblox.".into());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if std::env::var_os("RUSTUDIO_NO_SESSION").is_some() {
            return Err("Sign in to your Roblox account to save assets to Roblox.".into());
        }
        let config = AccountConfig::load().map_err(|e| e.0)?;
        Client::open(config)
            .map(|c| c.session.downloader())
            .map_err(|why| why.describe())
    }
}

pub fn fetch_creators_with(api: &CloudApi) -> Vec<CreatorOption> {
    crate::anim_editor::publish::fetch_creators_with(api)
        .into_iter()
        .map(|c| CreatorOption {
            group_id: c.group_id,
            label: c.label,
        })
        .collect()
}

#[cfg(target_arch = "wasm32")]
pub async fn fetch_creators_async(api: &CloudApi) -> Vec<CreatorOption> {
    crate::anim_editor::publish::fetch_creators_async(api)
        .await
        .into_iter()
        .map(|c| CreatorOption {
            group_id: c.group_id,
            label: c.label,
        })
        .collect()
}

#[cfg(target_arch = "wasm32")]
pub async fn fetch_existing_async(
    api: &CloudApi,
    kind: SaveAssetKind,
    group_id: Option<u64>,
) -> Result<Vec<ExistingAsset>, String> {
    let owner = match group_id {
        Some(gid) => format!("group/{gid}"),
        None => format!("user/{}", api.session.profile.id),
    };
    let url = format!(
        "{}/toolbox-service/v1/creations/{owner}/{}?limit=50",
        api.ep.apis,
        kind.creations_name()
    );
    let (status, text) = api.session.get_text_async(&url).await.map_err(|e| e.0)?;
    if !(200..300).contains(&status) {
        return Err(format!(
            "Could not load existing {} (HTTP {status})",
            kind.plural_lower()
        ));
    }
    let val: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("Invalid creations reply: {e}"))?;
    let mut items: Vec<ExistingAsset> = Vec::new();
    let mut missing_names: Vec<u64> = Vec::new();
    if let Some(arr) = val.get("data").and_then(|d| d.as_array()) {
        for entry in arr {
            let Some(id) = entry
                .get("id")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .filter(|&id| id > 0)
            else {
                continue;
            };
            let name = entry
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                missing_names.push(id);
            }
            items.push(ExistingAsset { id, name });
        }
    }
    if !missing_names.is_empty() {
        let mut names: HashMap<u64, String> = HashMap::new();
        for chunk in missing_names.chunks(50) {
            let list = chunk.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
            let durl = format!("{}/v1/assets?assetIds={list}", api.ep.develop);
            if let Ok((200..=299, body)) = api.session.get_text_async(&durl).await {
                if let Ok(dv) = serde_json::from_str::<serde_json::Value>(&body) {
                    if let Some(arr) = dv.get("data").and_then(|d| d.as_array()) {
                        for entry in arr {
                            let id = entry.get("id").and_then(|v| v.as_u64());
                            let name = entry.get("name").and_then(|v| v.as_str());
                            if let (Some(id), Some(name)) = (id, name) {
                                if !name.is_empty() {
                                    names.insert(id, name.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
        for item in &mut items {
            if item.name.is_empty() {
                item.name = names
                    .remove(&item.id)
                    .unwrap_or_else(|| format!("{} {}", kind.label(), item.id));
            }
        }
    }
    Ok(items)
}

#[cfg(target_arch = "wasm32")]
pub async fn upload_async(api: &CloudApi, job: &UploadJob) -> Result<UploadedAsset, String> {
    let title = job.title.trim();
    if title.is_empty() {
        return Err(format!(
            "Enter a title for the {}.",
            job.kind.label().to_ascii_lowercase()
        ));
    }
    if job.rbxm_bytes.is_empty() {
        return Err("Selection encoded to empty bytes.".into());
    }
    let out = api
        .upload_asset_ex_with_params_async(
            &AssetUploadRequest {
                asset_type: job.kind.api_type(),
                display_name: title,
                description: job.description.trim(),
                group_id: job.group_id,
                asset_id: job.overwrite_asset_id,
                expected_price: job.kind.expected_price(),
                filename: job.kind.filename(),
                mime: "model/x-rbxm",
                bytes: &job.rbxm_bytes,
                resolve_image_id: false,
            },
            job.kind
                .additional_parameters(job.overwrite_asset_id.is_some()),
        )
        .await
        .map_err(|e| format_upload_error(e.0))?;
    rustudio_core::studio_vfs::insert_rbx_asset(
        out.asset_id,
        std::sync::Arc::new(job.rbxm_bytes.clone()),
    );
    rustudio_core::assets::forget_refusals();
    rustudio_core::assets::content_track(&format!("rbxassetid://{}", out.asset_id), 2);
    Ok(out)
}

#[cfg(target_arch = "wasm32")]
pub fn fetch_existing_with(
    _api: &CloudApi,
    _kind: SaveAssetKind,
    _group_id: Option<u64>,
) -> Result<Vec<ExistingAsset>, String> {
    Err("Use fetch_existing_async on web.".into())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_existing_with(
    api: &CloudApi,
    kind: SaveAssetKind,
    group_id: Option<u64>,
) -> Result<Vec<ExistingAsset>, String> {
    let owner = match group_id {
        Some(gid) => format!("group/{gid}"),
        None => format!("user/{}", api.session.profile.id),
    };
    let url = format!(
        "{}/toolbox-service/v1/creations/{owner}/{}?limit=50",
        api.ep.apis,
        kind.creations_name()
    );
    let (status, text) = api.session.get(&url).map_err(|e| e.0)?;
    if !(200..300).contains(&status) {
        return Err(format!(
            "Could not load existing {} (HTTP {status})",
            kind.plural_lower()
        ));
    }
    let val: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("Invalid creations reply: {e}"))?;
    let mut items: Vec<ExistingAsset> = Vec::new();
    let mut missing_names: Vec<u64> = Vec::new();
    if let Some(arr) = val.get("data").and_then(|d| d.as_array()) {
        for entry in arr {
            let Some(id) = entry
                .get("id")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .filter(|&id| id > 0)
            else {
                continue;
            };
            let name = entry
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                missing_names.push(id);
            }
            items.push(ExistingAsset { id, name });
        }
    }

    if !missing_names.is_empty() {
        let mut names: HashMap<u64, String> = HashMap::new();
        for chunk in missing_names.chunks(50) {
            let list = chunk
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let durl = format!("{}/v1/assets?assetIds={list}", api.ep.develop);
            if let Ok((200..=299, body)) = api.session.get(&durl) {
                if let Ok(dv) = serde_json::from_str::<serde_json::Value>(&body) {
                    if let Some(arr) = dv.get("data").and_then(|d| d.as_array()) {
                        for entry in arr {
                            let id = entry.get("id").and_then(|v| v.as_u64());
                            let name = entry.get("name").and_then(|v| v.as_str());
                            if let (Some(id), Some(name)) = (id, name) {
                                if !name.is_empty() {
                                    names.insert(id, name.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
        for item in &mut items {
            if item.name.is_empty() {
                item.name = names
                    .remove(&item.id)
                    .unwrap_or_else(|| format!("{} {}", kind.label(), item.id));
            }
        }
    }
    Ok(items)
}

#[cfg(target_arch = "wasm32")]
pub fn upload_with(_api: &CloudApi, _job: &UploadJob) -> Result<UploadedAsset, String> {
    Err("Saving assets to Roblox is not supported on web yet.".into())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn upload_with(api: &CloudApi, job: &UploadJob) -> Result<UploadedAsset, String> {
    let title = job.title.trim();
    if title.is_empty() {
        return Err(format!("Enter a title for the {}.", job.kind.label().to_ascii_lowercase()));
    }
    if job.rbxm_bytes.is_empty() {
        return Err("Selection encoded to empty bytes.".into());
    }
    let out = api
        .upload_asset_ex_with_params(
            &AssetUploadRequest {
                asset_type: job.kind.api_type(),
                display_name: title,
                description: job.description.trim(),
                group_id: job.group_id,
                asset_id: job.overwrite_asset_id,
                expected_price: job.kind.expected_price(),
                filename: job.kind.filename(),
                mime: "model/x-rbxm",
                bytes: &job.rbxm_bytes,
                resolve_image_id: false,
            },
            job.kind
                .additional_parameters(job.overwrite_asset_id.is_some()),
        )
        .map_err(|e| format_upload_error(e.0))?;

    let cache_path = rustudio_core::assets::cache_path(AssetRef {
        id: out.asset_id,
        version: None,
    });
    if let Some(parent) = cache_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::write(&cache_path, &job.rbxm_bytes).is_ok() {
        rustudio_core::assets::forget_refusals();
        rustudio_core::assets::content_track(&format!("rbxassetid://{}", out.asset_id), 2);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_account::mock::{MockReply, MockServer};
    use rustudio_account::{Cookie, Profile};
    use std::sync::{Arc, Mutex};

    fn mock_api(server: &MockServer) -> CloudApi {
        let session = Session::unchecked(
            Cookie::new("mock-session-not-a-real-cookie").unwrap(),
            Profile {
                id: 88,
                name: "builder".into(),
                display_name: "Builder".into(),
            },
        );
        CloudApi::new(session, Endpoints::mock(&server.base), None)
    }

    #[test]
    fn infer_kind_detects_animation_clips_vs_models() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("M"));
        let part = doc.dom.insert(ws, InstanceBuilder::new("Part").with_name("P"));
        let ks = doc.dom.insert(ws, InstanceBuilder::new("KeyframeSequence").with_name("Walk"));
        let ca = doc.dom.insert(ws, InstanceBuilder::new("CurveAnimation").with_name("Run"));

        assert_eq!(infer_kind(&doc, &[model]), SaveAssetKind::Model);
        assert_eq!(infer_kind(&doc, &[part]), SaveAssetKind::Model);
        assert_eq!(infer_kind(&doc, &[ks]), SaveAssetKind::Animation);
        assert_eq!(infer_kind(&doc, &[ca]), SaveAssetKind::Animation);
        // Multi-selection falls back to Model even if it includes an AnimationClip.
        assert_eq!(infer_kind(&doc, &[ks, ca]), SaveAssetKind::Model);
    }

    #[test]
    fn encode_selection_for_upload_strips_package_links_without_mutating_doc() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let kit = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Kit"));
        let part = doc.dom.insert(kit, InstanceBuilder::new("Part").with_name("Base"));
        let pkg1 = doc
            .dom
            .insert(kit, InstanceBuilder::new("PackageLink").with_name("PackageLink"));
        let sub = doc.dom.insert(kit, InstanceBuilder::new("Model").with_name("Sub"));
        let pkg2 = doc
            .dom
            .insert(sub, InstanceBuilder::new("PackageLink").with_name("NestedLink"));

        let (bytes, stripped) =
            encode_selection_for_upload(&doc, &[kit], SaveAssetKind::Model).expect("encode kit");
        assert_eq!(stripped, 2);

        // Live document must remain completely untouched.
        assert!(doc.dom.get_by_ref(pkg1).is_some());
        assert!(doc.dom.get_by_ref(pkg2).is_some());
        assert!(doc.dom.get_by_ref(part).is_some());

        // Decoded export must have no PackageLink instances, while preserving parts/submodels.
        let decoded = Document::decode(&bytes).expect("decode exported .rbxm");
        assert!(
            !decoded.descendants().any(|i| i.class == "PackageLink"),
            "PackageLink should be stripped from exported Model"
        );
        assert!(decoded.descendants().any(|i| i.name == "Kit" && i.class == "Model"));
        assert!(decoded.descendants().any(|i| i.name == "Base" && i.class == "Part"));
        assert!(decoded.descendants().any(|i| i.name == "Sub" && i.class == "Model"));
    }

    #[test]
    fn encode_selection_for_upload_rejects_only_package_link() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let pkg = doc
            .dom
            .insert(ws, InstanceBuilder::new("PackageLink").with_name("PackageLink"));
        let err = encode_selection_for_upload(&doc, &[pkg], SaveAssetKind::Model)
            .expect_err("uploading bare PackageLink should fail");
        assert!(err.contains("PackageLink"));
        // Live doc untouched
        assert!(doc.dom.get_by_ref(pkg).is_some());
    }

    #[test]
    fn encode_selection_for_upload_keeps_plain_model_zero_stripped() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("House"));
        doc.dom.insert(model, InstanceBuilder::new("Part").with_name("Wall"));
        let (bytes, stripped) =
            encode_selection_for_upload(&doc, &[model], SaveAssetKind::Model).expect("encode");
        assert_eq!(stripped, 0);
        assert!(!bytes.is_empty());
    }

    #[test]
    fn format_upload_error_explains_package_distribution_rejection() {
        let msg = format_upload_error(
            "HTTP 400: The user is not authorized to distribute packages.".into(),
        );
        assert!(msg.contains("PackageLink"));
        assert!(msg.contains("not authorized to distribute packages"));
        let other = format_upload_error("HTTP 500: Internal error".into());
        assert_eq!(other, "HTTP 500: Internal error");
    }

    #[test]
    fn upload_and_fetch_existing_models_with_mock_server() {
        let seen: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_ref = seen.clone();
        let server = MockServer::start(Arc::new(move |r| match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/apis/toolbox-service/v1/creations/user/88/Model?limit=50") => {
                MockReply::json(200, r#"{"data":[{"id":77001,"name":"TreePack"}]}"#)
            }
            ("POST", "/apis/assets/user-auth/v1/assets") if r.header("x-csrf-token") != Some("m-csrf") => {
                MockReply::json(403, "{}").with_header("x-csrf-token", "m-csrf")
            }
            ("POST", "/apis/assets/user-auth/v1/assets") => {
                seen_ref.lock().unwrap().push((
                    r.method.clone(),
                    r.path.clone(),
                    String::from_utf8_lossy(&r.body).into_owned(),
                ));
                MockReply::json(200, r#"{"done":true,"response":{"assetId":"99220011","revisionId":"1"}}"#)
            }
            ("PATCH", "/apis/assets/user-auth/v1/assets/77001") => {
                seen_ref.lock().unwrap().push((
                    r.method.clone(),
                    r.path.clone(),
                    String::from_utf8_lossy(&r.body).into_owned(),
                ));
                MockReply::json(200, r#"{"done":true,"response":{"assetId":"77001","revisionId":"3"}}"#)
            }
            _ => MockReply::json(404, "{}"),
        }))
        .unwrap();

        let api = mock_api(&server);
        let existing = fetch_existing_with(&api, SaveAssetKind::Model, None).unwrap();
        assert_eq!(existing, vec![ExistingAsset { id: 77001, name: "TreePack".into() }]);

        let bytes = b"<roblox!fake-model".to_vec();
        let created = upload_with(
            &api,
            &UploadJob {
                kind: SaveAssetKind::Model,
                title: "Zombie Rig".into(),
                description: "Rigged zombie".into(),
                group_id: Some(321),
                overwrite_asset_id: None,
                rbxm_bytes: bytes.clone(),
            },
        )
        .unwrap();
        assert_eq!(created.asset_id, 99220011);

        let updated = upload_with(
            &api,
            &UploadJob {
                kind: SaveAssetKind::Model,
                title: "TreePack".into(),
                description: "v3".into(),
                group_id: None,
                overwrite_asset_id: Some(77001),
                rbxm_bytes: bytes,
            },
        )
        .unwrap();
        assert_eq!(updated.asset_id, 77001);
        assert_eq!(updated.revision_id, Some(3));

        let reqs = seen.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        assert!(reqs[0].2.contains(r#""assetType":"Model""#));
        assert!(reqs[0].2.contains(r#""expectedPrice":0"#));
        assert!(reqs[0].2.contains(r#""groupId":"321""#));
        assert!(
            reqs[0].2.contains(r#"name="additionalParameters""#)
                && reqs[0].2.contains(r#"{"PublishAsPackage":"false"}"#),
            "new Model upload must pass PublishAsPackage=false: {}",
            reqs[0].2
        );
        assert!(
            !reqs[1].2.contains(r#"name="additionalParameters""#),
            "PATCH overwrite must omit PublishAsPackage additionalParameters: {}",
            reqs[1].2
        );
        assert_eq!(reqs[1].0, "PATCH");
        assert_eq!(reqs[1].1, "/apis/assets/user-auth/v1/assets/77001");
    }

    #[test]
    fn headless_dialog_renders_all_states_without_panic() {
        let ctx = Context::default();
        let mut dlg = SaveToRobloxDialog::open(
            SaveAssetKind::Model,
            "MyModel".into(),
            b"<roblox!test".to_vec(),
        );
        dlg.signed_in = true;
        dlg.loading_creators = false;

        for step in 0..4 {
            match step {
                0 => {
                    dlg.overwrite_mode = false;
                    dlg.status = Status::Editing;
                }
                1 => {
                    dlg.overwrite_mode = true;
                    dlg.existing_loaded_for = Some(None);
                    dlg.existing_assets = vec![ExistingAsset {
                        id: 77001,
                        name: "TreePack".into(),
                    }];
                }
                2 => dlg.status = Status::Uploading,
                _ => {
                    dlg.status = Status::Succeeded {
                        asset_id: 99220011,
                        revision_id: Some(1),
                        copied: false,
                    };
                }
            }
            ctx.run_ui(egui::RawInput::default(), |ui| {
                let _ = dlg.show(ui.ctx(), Id::new("test_save_to_roblox"));
            })
            .textures_delta
            .clear();
        }
    }

    #[test]
    #[ignore = "hits live Roblox endpoints using the locally signed-in account"]
    fn live_account_upload_and_load_smoke() {
        use rustudio_engine::runtime::{RunMode, Runtime, World};

        let config = AccountConfig::load().expect("AccountConfig::load");
        let client = Client::open(config).expect("Client::open (must be signed in)");
        let profile = client.session.profile.clone();
        eprintln!(
            "[live] signed in as {} (@{}, id={})",
            profile.display_name, profile.name, profile.id
        );
        let api = CloudApi::new(client.session.downloader(), Endpoints::default(), None);
        let shared = Arc::new(Mutex::new(Some(client)));
        rustudio_core::assets::session_ready(Some(shared));

        // 1. Creators + existing animations & models
        let creators = fetch_creators_with(&api);
        eprintln!("[live] creators ({}): {:?}", creators.len(), creators);
        assert!(!creators.is_empty());

        let existing_anims = crate::anim_editor::publish::fetch_existing_animations_with(&api, None);
        eprintln!("[live] existing animations: {:?}", existing_anims.as_ref().map(|v| v.len()));
        assert!(existing_anims.is_ok(), "fetch_existing_animations failed: {existing_anims:?}");

        let existing_models = fetch_existing_with(&api, SaveAssetKind::Model, None);
        eprintln!("[live] existing models: {:?}", existing_models.as_ref().map(|v| v.len()));
        assert!(existing_models.is_ok(), "fetch_existing_models failed: {existing_models:?}");

        // 2. Animation Editor Publish (Create + Overwrite)
        let mut anim_data = crate::anim_editor::model::AnimationData::new_rig_animation("rustudio_live_anim");
        anim_data.metadata.name = "rustudio_live_anim".into();
        let anim_bytes = crate::anim_editor::serialization::encode_clip_to_rbxm_bytes(&anim_data, None)
            .expect("encode anim rbxm");
        let anim_new = crate::anim_editor::publish::upload_animation_with(
            &api,
            &crate::anim_editor::publish::PublishRequest {
                title: "rustudio_live_anim".into(),
                description: "Live test animation from Rustudio".into(),
                group_id: None,
                overwrite_asset_id: None,
                universe_id: None,
                rbxm_bytes: anim_bytes.clone(),
            },
        );
        eprintln!("[live] Animation create: {anim_new:?}");
        let anim_created = anim_new.expect("live Animation create failed");
        let anim_upd = crate::anim_editor::publish::upload_animation_with(
            &api,
            &crate::anim_editor::publish::PublishRequest {
                title: "rustudio_live_anim".into(),
                description: "Live test animation v2 from Rustudio".into(),
                group_id: None,
                overwrite_asset_id: Some(anim_created.asset_id),
                universe_id: None,
                rbxm_bytes: anim_bytes,
            },
        );
        eprintln!("[live] Animation overwrite: {anim_upd:?}");
        assert!(anim_upd.is_ok(), "live Animation overwrite failed: {anim_upd:?}");

        // 3. Explorer Save to Roblox — Model (Create + Overwrite)
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let m = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("rustudio_live_model"));
        doc.dom.insert(m, InstanceBuilder::new("Part").with_name("Part"));
        let model_bytes = doc.encode(&[m], false).expect("encode model rbxm");
        let model_new = upload_with(
            &api,
            &UploadJob {
                kind: SaveAssetKind::Model,
                title: "rustudio_live_model".into(),
                description: "Live test model from Rustudio".into(),
                group_id: None,
                overwrite_asset_id: None,
                rbxm_bytes: model_bytes.clone(),
            },
        );
        eprintln!("[live] Model create: {model_new:?}");
        let model_created = model_new.expect("live Model create failed");
        let model_upd = upload_with(
            &api,
            &UploadJob {
                kind: SaveAssetKind::Model,
                title: "rustudio_live_model".into(),
                description: "Live test model v2 from Rustudio".into(),
                group_id: None,
                overwrite_asset_id: Some(model_created.asset_id),
                rbxm_bytes: model_bytes,
            },
        );
        eprintln!("[live] Model overwrite: {model_upd:?}");
        assert!(model_upd.is_ok(), "live Model overwrite failed: {model_upd:?}");

        // 4. AssetService:CreateAssetAsync (Image, Mesh + CreateMeshPartAsync + PhysicalConfigData, Model + CreateAssetVersionAsync)
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let script = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_property(
                "Source",
                r#"
local AS = game:GetService("AssetService")

-- Image
local ei = AS:CreateEditableImage({ Size = Vector2.new(8, 8) })
ei:DrawRectangle(Vector2.zero, Vector2.new(8, 8), Color3.new(0.2, 0.7, 0.9), 0, Enum.ImageCombineType.Overwrite)
local rImg, idImg = AS:CreateAssetAsync(ei, Enum.AssetType.Image, { Name = "rustudio_live_img", Description = "live test" })
print("LIVE_IMAGE", tostring(rImg), tostring(idImg))

-- Mesh
local em = AS:CreateEditableMesh()
local v1 = em:AddVertex(Vector3.new(0, 0, 0))
local v2 = em:AddVertex(Vector3.new(2, 0, 0))
local v3 = em:AddVertex(Vector3.new(0, 2, 0))
local v4 = em:AddVertex(Vector3.new(0, 0, 2))
em:AddTriangle(v1, v2, v3)
em:AddTriangle(v1, v2, v4)
em:AddTriangle(v2, v3, v4)
em:AddTriangle(v3, v1, v4)
local rMesh, idMesh = AS:CreateAssetAsync(em, Enum.AssetType.Mesh, { Name = "rustudio_live_mesh", Description = "live test" })
print("LIVE_MESH", tostring(rMesh), tostring(idMesh))
if rMesh == Enum.CreateAssetResult.Success then
    local mp = AS:CreateMeshPartAsync(Content.fromAssetId(idMesh), { CollisionFidelity = Enum.CollisionFidelity.PreciseConvexDecomposition })
    mp.Name = "LiveMeshPart"
    mp.Parent = workspace
    print("LIVE_MESHPART", mp.MeshId, tostring(mp.MeshContent.Uri), tostring(mp.Size))
end

-- Model + Version
local mdl = Instance.new("Model")
mdl.Name = "rustudio_live_luau_model"
Instance.new("Part", mdl)
local rMod, idMod = AS:CreateAssetAsync(mdl, Enum.AssetType.Model, { Name = "rustudio_live_luau_model", Description = "live test" })
print("LIVE_MODEL", tostring(rMod), tostring(idMod))
if rMod == Enum.CreateAssetResult.Success then
    local rVer, ver = AS:CreateAssetVersionAsync(mdl, Enum.AssetType.Model, idMod, { Description = "live test v2" })
    print("LIVE_MODEL_VER", tostring(rVer), tostring(ver))
end

print("LIVE_ALL_DONE")
"#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Edit));
        rt.bind_globals().unwrap();
        rt.run_script(script);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
        while std::time::Instant::now() < deadline {
            rt.step(1.0 / 60.0);
            let done = rustudio_engine::runtime::world(&rt.lua)
                .map(|w| w.output.iter().any(|(_, s)| s.contains("LIVE_ALL_DONE")))
                .unwrap_or(false);
            if done {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let world = rt.leave();
        for (_, line) in &world.output {
            eprintln!("[live-lua] {line}");
        }
        assert!(
            world.output.iter().any(|(_, s)| s.contains("LIVE_ALL_DONE")),
            "live Luau script did not finish: {:?}",
            world.output
        );
        let ws = world.d().workspace().unwrap();
        let mp_ref = world.d().find_named(ws, "LiveMeshPart").expect("LiveMeshPart");
        let inst = world.d().dom.get_by_ref(mp_ref).unwrap();
        let ss = match inst.properties.get(&rbx_dom_weak::ustr("PhysicalConfigData")) {
            Some(rbx_dom_weak::types::Variant::SharedString(s)) => s,
            other => panic!("expected PhysicalConfigData SharedString, got {other:?}"),
        };
        let decoded = rustudio_physics::physics_mesh::decode(ss.data()).expect("decode CSGPHS v8");
        eprintln!("[live] LiveMeshPart PhysicalConfigData decoded OK: {:?}", std::mem::discriminant(&decoded));
        assert!(inst.properties.get(&rbx_dom_weak::ustr("MeshContent")).is_some());
        assert!(
            world.output.iter().any(|(_, s)| s.contains("LIVE_IMAGE") && s.contains("Success")),
            "CreateAssetAsync(Image) failed: {:?}",
            world.output
        );
        assert!(
            world.output.iter().any(|(_, s)| s.contains("LIVE_MESH") && s.contains("Success")),
            "CreateAssetAsync(Mesh) failed: {:?}",
            world.output
        );
        assert!(
            world.output.iter().any(|(_, s)| s.contains("LIVE_MODEL_VER") && s.contains("Success")),
            "CreateAssetAsync/Version(Model) failed: {:?}",
            world.output
        );
    }

    #[test]
    #[ignore = "read-only verification of live uploaded assets on Roblox CDN"]
    fn live_verify_uploaded_assets_on_roblox_cdn() {
        let config = AccountConfig::load().expect("AccountConfig::load");
        let client = Client::open(config).expect("Client::open");
        let api = CloudApi::new(client.session.downloader(), Endpoints::default(), None);

        let anims = crate::anim_editor::publish::fetch_existing_animations_with(&api, None).unwrap();
        let models = fetch_existing_with(&api, SaveAssetKind::Model, None).unwrap();
        eprintln!("[cdn] existing animations: {anims:?}");
        eprintln!("[cdn] existing models: {models:?}");
        assert!(anims.iter().any(|a| a.id == 84326597095581));
        assert!(models.iter().any(|m| m.id == 76711807080643));

        // Download each freshly uploaded asset straight from Roblox assetdelivery CDN (no local cache)
        // and verify Roblox ingested valid bytes for each asset type!
        let (anim_bytes, _) = api.download(84326597095581, None).expect("download live Animation");
        let anim_dom = Document::decode(&anim_bytes).expect("decode downloaded Animation .rbxm");
        eprintln!(
            "[cdn] Animation 84326597095581: {} bytes, root children={:?}",
            anim_bytes.len(),
            anim_dom.root().children().iter().filter_map(|r| anim_dom.get_by_ref(*r).map(|i| (&i.class, &i.name))).collect::<Vec<_>>()
        );

        let (model_bytes, _) = api.download(76711807080643, None).expect("download live Model");
        let model_dom = Document::decode(&model_bytes).expect("decode downloaded Model .rbxm");
        eprintln!(
            "[cdn] Model 76711807080643: {} bytes, root children={:?}",
            model_bytes.len(),
            model_dom.root().children().iter().filter_map(|r| model_dom.get_by_ref(*r).map(|i| (&i.class, &i.name))).collect::<Vec<_>>()
        );

        let (img_bytes, _) = api.download(91279957542254, None).expect("download live Image");
        let img = image::load_from_memory(&img_bytes).expect("decode downloaded Image");
        eprintln!("[cdn] Image 91279957542254: {} bytes, {}x{}", img_bytes.len(), img.width(), img.height());
        assert_eq!((img.width(), img.height()), (8, 8));

        let (mesh_bytes, _) = api.download(86516990059495, None).expect("download live Mesh");
        let parsed_mesh = rustudio_core::mesh::parse(&mesh_bytes).expect("parse downloaded Mesh");
        eprintln!(
            "[cdn] Mesh 86516990059495: {} bytes, tris={}, bounds={:?}..{:?}",
            mesh_bytes.len(),
            parsed_mesh.positions.len() / 3,
            parsed_mesh.min,
            parsed_mesh.max
        );
        assert_eq!(parsed_mesh.positions.len(), 12); // 4 triangles * 3 verts
        let phys = rustudio_physics::physics_mesh::build_physical_config(
            &parsed_mesh.positions,
            parsed_mesh.max - parsed_mesh.min,
            rustudio_physics::physics_mesh::FIDELITY_PRECISE,
        );
        let decoded = rustudio_physics::physics_mesh::decode(&phys.data).expect("decode CSGPHS v8 from live CDN mesh");
        eprintln!("[cdn] CSGPHS v8 encoded & decoded from live CDN mesh OK (vol={:.3}): {:?}", phys.unscaled_volume, std::mem::discriminant(&decoded));
        assert!(phys.unscaled_volume > 1.0);
    }

    #[test]
    #[ignore = "live Roblox API check: verifies Save to Roblox creates a non-package Model"]
    fn live_save_model_is_not_a_package() {
        let config = AccountConfig::load().expect("AccountConfig::load");
        let client = Client::open(config).expect("Client::open");
        let api = CloudApi::new(client.session.downloader(), Endpoints::default(), None);

        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let m = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("rustudio_nonpkg_test"));
        doc.dom.insert(m, InstanceBuilder::new("Part").with_name("Part"));
        let (model_bytes, stripped) =
            encode_selection_for_upload(&doc, &[m], SaveAssetKind::Model).expect("encode");
        assert_eq!(stripped, 0);

        let uploaded = upload_with(
            &api,
            &UploadJob {
                kind: SaveAssetKind::Model,
                title: "rustudio_nonpkg_test".into(),
                description: "Live check for PublishAsPackage=false".into(),
                group_id: None,
                overwrite_asset_id: None,
                rbxm_bytes: model_bytes,
            },
        )
        .expect("live non-package Model upload failed");
        eprintln!("[live] uploaded non-package model: {uploaded:?}");

        let details_url = format!(
            "{}/toolbox-service/v1/items/details?assetIds={}",
            api.ep.apis, uploaded.asset_id
        );
        let (st_det, body_det) = api.session.get(&details_url).expect("toolbox details");
        eprintln!("[live] toolbox details HTTP {st_det}: {body_det}");

        let pkg_url = format!(
            "{}/packages-api/v1/packages/assets/versions/metadata/get",
            api.ep.apis
        );
        let pkg_req = serde_json::json!([{ "assetId": uploaded.asset_id, "assetVersionNumber": 1 }]).to_string();
        let (st_pkg, body_pkg) = api
            .session
            .send_csrf("POST", &pkg_url, "application/json", pkg_req.as_bytes())
            .expect("packages-api check");
        eprintln!("[live] packages-api HTTP {st_pkg}: {body_pkg}");

        let develop_url = format!(
            "{}/v1/assets?assetIds={}",
            api.ep.develop, uploaded.asset_id
        );
        let (st_dev, body_dev) = api.session.get(&develop_url).expect("develop assets");
        eprintln!("[live] develop assets HTTP {st_dev}: {body_dev}");

        // Compare against earlier model uploaded without PublishAsPackage=false (if still accessible)
        let old_det_url = format!(
            "{}/toolbox-service/v1/items/details?assetIds=76711807080643",
            api.ep.apis
        );
        if let Ok((st_old, body_old)) = api.session.get(&old_det_url) {
            eprintln!("[live] old model 76711807080643 details HTTP {st_old}: {body_old}");
        }

        let dev_json: serde_json::Value = serde_json::from_str(&body_dev).expect("parse develop json");
        let is_pkg_dev = dev_json["data"][0]["isPackage"].as_bool();
        let det_json: serde_json::Value = serde_json::from_str(&body_det).unwrap_or_default();
        let is_pkg_det = det_json["data"][0]["asset"]["isPackage"].as_bool();
        assert_ne!(is_pkg_dev, Some(true), "develop API still reports isPackage=true: {body_dev}");
        assert_ne!(is_pkg_det, Some(true), "toolbox API still reports isPackage=true: {body_det}");
    }
}
