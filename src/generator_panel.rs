//! 1:1 Roblox Studio generative 3D & Material UI:
//! - **Material Generator** dock panel (matching `MaterialGenerator.rbxm`: Prompt +
//!   PromptToolbar, scrollable multi-prompt Browser with Plane/Sphere preview tiles
//!   and PromptGroupFooter, responsive Editor pane with live pre-upload 3D viewport
//!   preview, Name / Base Material / Studs Per Tile slider / Organic toggle, and
//!   Save / Save & Apply Variant).
//! - **Generate mesh** floating viewport popover (matching `Gen3d.rbxm` `MeshGenPanel`
//!   + `FloatingPopover`: `Describe a mesh`, `Upload image`, `Parts` pill, `Triangle budget`
//!   pill, `⋯` options menu, live elapsed timer, and `Keep` / `Revert` / `Regenerate`
//!   completion card).
//! - **Generate Texture** floating viewport popover (matching `Gen3d.rbxm` `TextureGenPanel`
//!   + `GenerationPopover`: exact selection empty/invalid states, `Fast` vs `Quality`
//!   model picker with Studio descriptions, `⋯` View/UV options, and `Keep` / `Revert` /
//!   `Upgrade with Quality` completion bar).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use egui::{
    Align, Color32, CornerRadius, FontId, Frame, Layout, Margin, Pos2, Rect, RichText, Sense,
    Shadow, Stroke, TextureHandle, Vec2,
};
use rbx_dom_weak::types::{Content, ContentId, Enum as RbxEnum, Ref, Variant};
use rbx_dom_weak::{ustr, InstanceBuilder};
use rustudio_account::assistant::QuotaSummary;
use rustudio_account::generation::{
    ImageInput, MaterialGenOutput, MaterialPreviewBatch, MaterialPreviewMaps, MaterialSample,
    ModelGenOutput, ModelGenRequest, SuggestedSize, TextureGenOutput, TextureGenRequest,
};
use rustudio_core::doc;
#[cfg(any(target_os = "ios", target_os = "android"))]
use rustudio_core::ios_dialog as rfd;
use rustudio_core::time::Instant;
use rustudio_engine::{theme, ti};

use crate::app::Editor;
use crate::assistant::gen_tools::{self, PREDEFINED_SCHEMAS};

/// Exact 32 base materials exposed by Roblox Studio's `MaterialGenerator.rbxm`
/// (`MaterialGenerator.Src.Util.Constants.SUPPORTED_MATERIALS`).
const STUDIO_MATGEN_MATERIALS: &[&str] = &[
    "Asphalt",
    "Basalt",
    "Brick",
    "Cobblestone",
    "Concrete",
    "CorrodedMetal",
    "CrackedLava",
    "DiamondPlate",
    "Fabric",
    "Foil",
    "Glacier",
    "Granite",
    "Grass",
    "Ground",
    "Ice",
    "LeafyGrass",
    "Limestone",
    "Marble",
    "Metal",
    "Mud",
    "Pavement",
    "Pebble",
    "Plastic",
    "Rock",
    "Salt",
    "Sand",
    "Sandstone",
    "Slate",
    "SmoothPlastic",
    "Snow",
    "Wood",
    "WoodPlanks",
];

const PREVIEW_VARIANT_NAME: &str = "__RustudioMaterialGeneratorPreview";

/// Target generator surface used by actions, menus, and Assistant links.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeneratorTab {
    Material,
    Mesh,
    Procedural,
    Texture,
}

/// Preview geometry mode in Material Generator (`MaterialPreviewGeometryType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatPreviewGeometry {
    Plane,
    Sphere,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegMode {
    Auto,
    None,
    Explicit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextureViewMode {
    Automatic,
    Manual,
}

/// Attached local reference image for Mesh or Texture generation.
pub struct RefImageState {
    pub name: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
    pub texture: Option<TextureHandle>,
}

/// One generated sample inside a Material Generator prompt group.
pub struct MaterialTile {
    pub sample_index: usize,
    pub sample: MaterialSample,
    pub pbr_maps: MaterialPreviewMaps,
    pub uploaded: Option<(String, MaterialSample, Option<Ref>)>,
    pub registered_temp: bool,
}

/// One prompt generation group in the Material Generator Browser (`CellGroup`).
pub struct MaterialPromptGroup {
    pub operation_id: String,
    pub prompt: String,
    pub tiles: Vec<MaterialTile>,
}

/// Live pre-upload 3D viewport preview state (Studio `PreviewProvider`).
#[derive(Default)]
struct MatLivePreview {
    variant_ref: Option<Ref>,
    /// Original `(Material, MaterialVariant)` properties per previewed BasePart.
    saved_parts: Vec<(Ref, Option<Variant>, Option<Variant>)>,
    /// Fingerprint of the last synced preview settings so we avoid redundant writes.
    last_key: String,
}

/// Completion state for `Generate mesh` (`MeshGenCompletionContent`).
pub struct MeshCompletion {
    pub prompt: String,
    pub asset_id: Option<u64>,
    pub root_ref: Option<Ref>,
    pub max_triangles: u32,
    pub model_name: String,
    pub status_label: String,
}

/// Snapshot of a MeshPart/Part before `Generate Texture` touched it, enabling 1:1 Studio `Revert`.
struct TextureRevertSnapshot {
    target_ref: Ref,
    prev_texture_id: Option<Variant>,
    prev_texture_content: Option<Variant>,
    created_surface_appearance: Option<Ref>,
    prev_sa_props: Vec<(Ref, Vec<(String, Option<Variant>)>)>,
}

/// Completion state for `Generate Texture`.
pub struct TextureCompletion {
    pub prompt: String,
    pub target_name: String,
    pub target_ref: Ref,
    pub used_fast: bool,
    pub snapshot: TextureRevertSnapshot,
}

/// Background worker events delivered to `GeneratorPanel`.
pub enum GenPanelEvt {
    Quota(Result<QuotaSummary, String>),
    MatProgress(String),
    MatPreviewsDone(Result<MaterialPreviewBatch, String>),
    MatUploadDone {
        operation_id: String,
        sample_index: usize,
        apply_to_selection: bool,
        result: Result<(String, MaterialSample), String>,
    },
    MeshProgress(String),
    MeshDone {
        prompt: String,
        max_triangles: u32,
        target_box: Option<(glam::Vec3, glam::Vec3)>,
        result: Result<ModelGenOutput, String>,
    },
    TexProgress(String),
    TexDone {
        target_ref: Ref,
        target_name: String,
        prompt: String,
        used_fast: bool,
        result: Result<TextureGenOutput, String>,
    },
}

/// State owned by `Editor::generator` for Material Generator + floating Mesh/Texture popovers.
pub struct GeneratorPanel {
    // ── Shared 3D generation credit quota (product=1) ──
    pub quota: Option<QuotaSummary>,
    pub quota_loading: bool,
    pub quota_checked: bool,

    // ── Material Generator (standalone Studio dock panel) ──
    pub mat_prompt: String,
    pub mat_groups: Vec<MaterialPromptGroup>,
    /// Currently selected `(operation_id, sample_index)` for the Material Editor pane.
    pub mat_selected: Option<(String, usize)>,
    pub mat_preview_geometry: MatPreviewGeometry,
    pub mat_variant_name: String,
    pub mat_base_material: String,
    pub mat_pattern_organic: bool,
    pub mat_studs_per_tile: f32,
    pub mat_base_required_err: bool,
    pub mat_busy: bool,
    pub mat_status: String,
    pub mat_error: Option<String>,
    pub mat_cancel: Option<Arc<AtomicBool>>,
    /// Brief `"Prompt copied to clipboard"` feedback `(op_id, until)`.
    mat_copied_feedback: Option<(String, Instant)>,
    mat_live_preview: MatLivePreview,
    /// Decoded plane & sphere egui textures keyed by `"{op_id}:{sample_idx}:{plane|sphere}"`.
    pub preview_textures: HashMap<String, TextureHandle>,

    // ── Generate Mesh (Studio floating viewport popover) ──
    pub mesh_popover_open: bool,
    pub mesh_popover_pos: Option<Pos2>,
    pub mesh_prompt: String,
    pub mesh_image: Option<RefImageState>,
    pub mesh_max_tris: u32,
    pub mesh_seg_mode: SegMode,
    pub mesh_predefined_schema: String,
    pub mesh_part_names: String,
    pub mesh_use_size: bool,
    pub mesh_size: [f32; 3],
    pub mesh_generate_texture: bool,
    pub mesh_publish: bool,
    pub mesh_busy: bool,
    pub mesh_started_at: Option<Instant>,
    pub mesh_status: String,
    pub mesh_error: Option<String>,
    pub mesh_cancel: Option<Arc<AtomicBool>>,
    pub mesh_completion: Option<MeshCompletion>,

    // ── Generate Texture (Studio floating viewport popover) ──
    pub tex_popover_open: bool,
    pub tex_popover_pos: Option<Pos2>,
    pub tex_prompt: String,
    pub tex_image: Option<RefImageState>,
    /// `true` = Fast (`rbx-texture-1`), `false` = Quality (`rbx-texture-2`).
    pub tex_fast_model: bool,
    pub tex_view_mode: TextureViewMode,
    pub tex_keep_existing_uv: bool,
    pub tex_busy: bool,
    pub tex_started_at: Option<Instant>,
    pub tex_status: String,
    pub tex_error: Option<String>,
    pub tex_cancel: Option<Arc<AtomicBool>>,
    pub tex_completion: Option<TextureCompletion>,

    // ── File picker target + async worker channel ──
    image_pick_target: GeneratorTab,
    evt_tx: Sender<GenPanelEvt>,
    evt_rx: Receiver<GenPanelEvt>,
}

impl Default for GeneratorPanel {
    fn default() -> Self {
        let (evt_tx, evt_rx) = mpsc::channel();
        Self {
            quota: None,
            quota_loading: false,
            quota_checked: false,

            mat_prompt: String::new(),
            mat_groups: Vec::new(),
            mat_selected: None,
            mat_preview_geometry: MatPreviewGeometry::Plane,
            mat_variant_name: String::new(),
            mat_base_material: "Plastic".to_string(),
            mat_pattern_organic: false,
            mat_studs_per_tile: 10.0,
            mat_base_required_err: false,
            mat_busy: false,
            mat_status: String::new(),
            mat_error: None,
            mat_cancel: None,
            mat_copied_feedback: None,
            mat_live_preview: MatLivePreview::default(),
            preview_textures: HashMap::new(),

            mesh_popover_open: false,
            mesh_popover_pos: None,
            mesh_prompt: String::new(),
            mesh_image: None,
            mesh_max_tris: 10_000,
            mesh_seg_mode: SegMode::Auto,
            mesh_predefined_schema: String::new(),
            mesh_part_names: String::new(),
            mesh_use_size: false,
            mesh_size: [6.0, 6.0, 6.0],
            mesh_generate_texture: true,
            mesh_publish: true,
            mesh_busy: false,
            mesh_started_at: None,
            mesh_status: String::new(),
            mesh_error: None,
            mesh_cancel: None,
            mesh_completion: None,

            tex_popover_open: false,
            tex_popover_pos: None,
            tex_prompt: String::new(),
            tex_image: None,
            tex_fast_model: false,
            tex_view_mode: TextureViewMode::Automatic,
            tex_keep_existing_uv: true,
            tex_busy: false,
            tex_started_at: None,
            tex_status: String::new(),
            tex_error: None,
            tex_cancel: None,
            tex_completion: None,

            image_pick_target: GeneratorTab::Mesh,
            evt_tx,
            evt_rx,
        }
    }
}

impl GeneratorPanel {
    pub fn cancel_material(&mut self) {
        if let Some(flag) = self.mat_cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }
        self.mat_busy = false;
        self.mat_status.clear();
    }

    pub fn cancel_mesh(&mut self) {
        if let Some(flag) = self.mesh_cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }
        self.mesh_busy = false;
        self.mesh_started_at = None;
        self.mesh_status.clear();
    }

    pub fn cancel_texture(&mut self) {
        if let Some(flag) = self.tex_cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }
        self.tex_busy = false;
        self.tex_started_at = None;
        self.tex_status.clear();
    }

    fn find_tile(&self, op_id: &str, sample_idx: usize) -> Option<(&MaterialPromptGroup, &MaterialTile)> {
        let g = self.mat_groups.iter().find(|g| g.operation_id == op_id)?;
        let t = g.tiles.iter().find(|t| t.sample_index == sample_idx)?;
        Some((g, t))
    }

    fn find_tile_mut(&mut self, op_id: &str, sample_idx: usize) -> Option<&mut MaterialTile> {
        let g = self.mat_groups.iter_mut().find(|g| g.operation_id == op_id)?;
        g.tiles.iter_mut().find(|t| t.sample_index == sample_idx)
    }

    /// Adopts a material batch generated from AI Assistant `/generate_material`
    /// so all 4 swatches also appear inside Studio's Material Generator Browser.
    pub fn adopt_assistant_material_batch(
        &mut self,
        operation_id: String,
        prompt: String,
        samples: Vec<MaterialSample>,
        color_previews: Vec<Option<Vec<u8>>>,
        uploaded_idx: usize,
        upload_op_id: String,
        uploaded_mat: MaterialSample,
    ) {
        let tiles = samples
            .into_iter()
            .enumerate()
            .map(|(i, sample)| {
                let color = color_previews.get(i).cloned().flatten();
                MaterialTile {
                    sample_index: i,
                    sample,
                    pbr_maps: MaterialPreviewMaps {
                        color,
                        ..Default::default()
                    },
                    uploaded: if i == uploaded_idx {
                        Some((upload_op_id.clone(), uploaded_mat.clone(), None))
                    } else {
                        None
                    },
                    registered_temp: false,
                }
            })
            .collect();
        self.mat_groups.retain(|g| g.operation_id != operation_id);
        self.mat_groups.insert(
            0,
            MaterialPromptGroup {
                operation_id,
                prompt,
                tiles,
            },
        );
        if self.mat_groups.len() > 16 {
            self.mat_groups.truncate(16);
        }
    }
}

/// Best-effort BaseMaterial inference from a prompt so saving is one click while
/// still letting users pick any of the 32 Studio base materials (or `None`).
fn infer_base_material(prompt: &str) -> &'static str {
    let p = prompt.to_ascii_lowercase();
    for (needle, mat) in [
        ("cobblestone", "Cobblestone"),
        ("cobble", "Cobblestone"),
        ("brick", "Brick"),
        ("plank", "WoodPlanks"),
        ("wood", "Wood"),
        ("oak", "Wood"),
        ("timber", "Wood"),
        ("bark", "Wood"),
        ("asphalt", "Asphalt"),
        ("concrete", "Concrete"),
        ("pavement", "Pavement"),
        ("granite", "Granite"),
        ("marble", "Marble"),
        ("basalt", "Basalt"),
        ("volcanic", "Basalt"),
        ("lava", "CrackedLava"),
        ("limestone", "Limestone"),
        ("sandstone", "Sandstone"),
        ("slate", "Slate"),
        ("pebble", "Pebble"),
        ("rock", "Rock"),
        ("stone", "Slate"),
        ("rust", "CorrodedMetal"),
        ("corrod", "CorrodedMetal"),
        ("diamond plate", "DiamondPlate"),
        ("foil", "Foil"),
        ("metal", "Metal"),
        ("steel", "Metal"),
        ("iron", "Metal"),
        ("gold", "Metal"),
        ("copper", "Metal"),
        ("bronze", "Metal"),
        ("fabric", "Fabric"),
        ("cloth", "Fabric"),
        ("woven", "Fabric"),
        ("tapestry", "Fabric"),
        ("carpet", "Fabric"),
        ("grass", "Grass"),
        ("moss", "Grass"),
        ("mud", "Mud"),
        ("dirt", "Ground"),
        ("soil", "Ground"),
        ("sand", "Sand"),
        ("snow", "Snow"),
        ("glacier", "Glacier"),
        ("ice", "Ice"),
        ("salt", "Salt"),
    ] {
        if p.contains(needle) {
            return mat;
        }
    }
    "Plastic"
}

fn format_elapsed(started: Option<Instant>) -> String {
    let secs = started.map(|t| t.elapsed().as_secs()).unwrap_or(0);
    format!("{}:{:02}", secs / 60, secs % 60)
}

fn format_tri_count(n: u32) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + 2);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn temp_map_uri(op_id: &str, sample_idx: usize, channel: &str) -> String {
    format!("rbxtemp://rustudio/matgen/{op_id}_{sample_idx}_{channel}.png")
}

impl Editor {
    /// Opens the requested Studio AI generator tool (1:1 routing):
    /// - `Material` → standalone **Material Generator** dock panel
    /// - `Mesh` → floating **Generate mesh** viewport popover
    /// - `Texture` → floating **Generate Texture** viewport popover
    /// - `Procedural` → **AI Assistant** prefilled with `/generate_procedural_model `
    pub fn open_generator_tab(&mut self, tab: GeneratorTab) {
        match tab {
            GeneratorTab::Material => {
                self.ui
                    .panel_requests
                    .push((crate::app::Tab::Generator, Some(true)));
            }
            GeneratorTab::Mesh => {
                self.generator.mesh_popover_open = true;
                self.generator.tex_popover_open = false;
            }
            GeneratorTab::Texture => {
                self.generator.tex_popover_open = true;
                self.generator.mesh_popover_open = false;
            }
            GeneratorTab::Procedural => {
                self.ui
                    .panel_requests
                    .push((crate::app::Tab::Assistant, Some(true)));
                if !self
                    .assistant
                    .input
                    .trim_start()
                    .starts_with("/generate_procedural_model")
                {
                    self.assistant.input = "/generate_procedural_model ".to_string();
                }
            }
        }
    }

    /// Toggles Studio's floating **Generate mesh** popover.
    pub fn toggle_mesh_generator_popover(&mut self) {
        let next = !self.generator.mesh_popover_open;
        self.generator.mesh_popover_open = next;
        if next {
            self.generator.tex_popover_open = false;
        }
    }

    /// Toggles Studio's floating **Generate Texture** popover.
    pub fn toggle_texture_generator_popover(&mut self) {
        let next = !self.generator.tex_popover_open;
        self.generator.tex_popover_open = next;
        if next {
            self.generator.mesh_popover_open = false;
        }
    }

    /// Handles a reference image picked via `Purpose::GeneratorImage`.
    pub fn generator_attach_image_bytes(&mut self, name: String, bytes: Vec<u8>) {
        let lower = name.to_ascii_lowercase();
        let mime_type = if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
            "image/jpeg".to_string()
        } else if lower.ends_with(".webp") {
            "image/webp".to_string()
        } else {
            "image/png".to_string()
        };
        let img = RefImageState {
            name,
            mime_type,
            bytes,
            texture: None,
        };
        match self.generator.image_pick_target {
            GeneratorTab::Mesh => self.generator.mesh_image = Some(img),
            GeneratorTab::Texture => self.generator.tex_image = Some(img),
            GeneratorTab::Material | GeneratorTab::Procedural => {}
        }
    }

    fn generator_pick_reference_image(&mut self, tab: GeneratorTab) {
        self.generator.image_pick_target = tab;
        let d = rfd::AsyncFileDialog::new()
            .set_title("Upload image")
            .add_filter("Images", &["png", "jpg", "jpeg", "webp"]);
        self.dialogs.start(
            crate::file_dialog::Purpose::GeneratorImage,
            d,
            crate::file_dialog::Kind::PickFile,
        );
    }

    fn generator_session(&self) -> Option<rustudio_account::Session> {
        let shared = self.game.account.shared_client()?;
        crate::plugin_store::manager::session_of(&shared).map(|(s, _)| s)
    }

    fn generator_context(&self) -> rustudio_account::generation::GenerationContext {
        rustudio_account::generation::GenerationContext {
            universe_id: self.game.doc.cloud.as_ref().map(|c| c.universe_id),
            place_id: self.game.doc.cloud.as_ref().map(|c| c.place_id),
        }
    }

    pub fn generator_refresh_quota(&mut self, ctx: &egui::Context) {
        if self.generator.quota_loading {
            return;
        }
        let Some(session) = self.generator_session() else {
            return;
        };
        self.generator.quota_loading = true;
        self.generator.quota_checked = true;
        let tx = self.generator.evt_tx.clone();
        let c = ctx.clone();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let s = session.downloader();
            std::thread::spawn(move || {
                let res = rustudio_account::generation::fetch_generation_quota(&s)
                    .map_err(|e| e.to_string());
                let _ = tx.send(GenPanelEvt::Quota(res));
                c.request_repaint();
            });
        }
        #[cfg(target_arch = "wasm32")]
        {
            let s = session.downloader();
            wasm_bindgen_futures::spawn_local(async move {
                let res = rustudio_account::generation::fetch_generation_quota_async(&s)
                    .await
                    .map_err(|e| e.to_string());
                let _ = tx.send(GenPanelEvt::Quota(res));
                c.request_repaint();
            });
        }
    }

    // -----------------------------------------------------------------------
    // Live pre-upload 3D viewport preview (1:1 Studio MaterialGenerator PreviewProvider)
    // -----------------------------------------------------------------------

    fn register_tile_temp_maps(&mut self, op_id: &str, sample_idx: usize) {
        let Some(tile) = self.generator.find_tile_mut(op_id, sample_idx) else {
            return;
        };
        if tile.registered_temp {
            return;
        }
        if let Some(b) = tile.pbr_maps.color.clone() {
            rustudio_core::assets::register_generated(&temp_map_uri(op_id, sample_idx, "color"), b);
        }
        if let Some(b) = tile.pbr_maps.normal.clone() {
            rustudio_core::assets::register_generated(&temp_map_uri(op_id, sample_idx, "normal"), b);
        }
        if let Some(b) = tile.pbr_maps.metalness.clone() {
            rustudio_core::assets::register_generated(
                &temp_map_uri(op_id, sample_idx, "metalness"),
                b,
            );
        }
        if let Some(b) = tile.pbr_maps.roughness.clone() {
            rustudio_core::assets::register_generated(
                &temp_map_uri(op_id, sample_idx, "roughness"),
                b,
            );
        }
        tile.registered_temp = true;
    }

    /// Restores all parts that were live-previewing an un-uploaded swatch and
    /// removes the temporary `__RustudioMaterialGeneratorPreview` MaterialVariant.
    pub fn clear_material_live_preview(&mut self) {
        let saved = std::mem::take(&mut self.generator.mat_live_preview.saved_parts);
        let var_ref = self.generator.mat_live_preview.variant_ref.take();
        self.generator.mat_live_preview.last_key.clear();

        let mut changed = false;
        for (part_ref, orig_mat, orig_mv) in saved {
            if let Some(inst) = self.game.doc.dom.get_by_ref_mut(part_ref) {
                match orig_mat {
                    Some(v) => {
                        inst.properties.insert(ustr("Material"), v);
                    }
                    None => {
                        inst.properties.remove(&ustr("Material"));
                    }
                }
                match orig_mv {
                    Some(v) => {
                        inst.properties.insert(ustr("MaterialVariant"), v);
                    }
                    None => {
                        inst.properties.remove(&ustr("MaterialVariant"));
                    }
                }
                changed = true;
            }
        }
        if let Some(r) = var_ref {
            if self.game.doc.dom.get_by_ref(r).is_some() {
                self.game.doc.dom.destroy(r);
                changed = true;
            }
        }
        if changed {
            self.game.doc.place_revision = self.game.doc.place_revision.wrapping_add(1);
        }
    }

    fn sync_material_live_preview(&mut self) {
        let Some((op_id, sample_idx)) = self.generator.mat_selected.clone() else {
            if self.generator.mat_live_preview.variant_ref.is_some()
                || !self.generator.mat_live_preview.saved_parts.is_empty()
            {
                self.clear_material_live_preview();
            }
            return;
        };

        // Ensure rbxtemp:// maps are registered for this tile.
        self.register_tile_temp_maps(&op_id, sample_idx);

        let selected_parts: Vec<Ref> = self
            .game
            .doc
            .selection
            .iter()
            .copied()
            .filter(|&r| {
                self.game
                    .doc
                    .class_of(r)
                    .is_some_and(|c| doc::is_a(&c, "BasePart") && c != "Terrain")
            })
            .collect();

        if selected_parts.is_empty() {
            if !self.generator.mat_live_preview.saved_parts.is_empty() {
                self.clear_material_live_preview();
            }
            return;
        }

        let Some((_, tile)) = self.generator.find_tile(&op_id, sample_idx) else {
            return;
        };
        let has_color = tile.pbr_maps.color.is_some();
        let has_normal = tile.pbr_maps.normal.is_some();
        let has_metal = tile.pbr_maps.metalness.is_some();
        let has_rough = tile.pbr_maps.roughness.is_some();
        if !has_color {
            return;
        }

        let base_str = if self.generator.mat_base_material == "None"
            || self.generator.mat_base_material.is_empty()
        {
            "Plastic"
        } else {
            self.generator.mat_base_material.as_str()
        };
        let (_, base_enum_id) = gen_tools::resolve_base_material(Some(base_str));
        let pat_id: u32 = if self.generator.mat_pattern_organic {
            1
        } else {
            0
        };
        let spt = self.generator.mat_studs_per_tile.clamp(0.5, 100.0);

        let key = format!(
            "{op_id}:{sample_idx}:{base_enum_id}:{pat_id}:{:.2}:{:?}",
            spt, selected_parts
        );
        if self.generator.mat_live_preview.last_key == key
            && self
                .generator
                .mat_live_preview
                .variant_ref
                .is_some_and(|r| self.game.doc.dom.get_by_ref(r).is_some())
        {
            return;
        }

        // Restore any parts that are no longer selected
        let mut still_saved = Vec::new();
        for (part_ref, orig_mat, orig_mv) in
            std::mem::take(&mut self.generator.mat_live_preview.saved_parts)
        {
            if selected_parts.contains(&part_ref) {
                still_saved.push((part_ref, orig_mat, orig_mv));
            } else if let Some(inst) = self.game.doc.dom.get_by_ref_mut(part_ref) {
                match orig_mat {
                    Some(v) => {
                        inst.properties.insert(ustr("Material"), v);
                    }
                    None => {
                        inst.properties.remove(&ustr("Material"));
                    }
                }
                match orig_mv {
                    Some(v) => {
                        inst.properties.insert(ustr("MaterialVariant"), v);
                    }
                    None => {
                        inst.properties.remove(&ustr("MaterialVariant"));
                    }
                }
            }
        }
        self.generator.mat_live_preview.saved_parts = still_saved;

        // Ensure MaterialService exists
        let root = self.game.doc.dom.root_ref();
        let ms_ref = self
            .game
            .doc
            .find_child(root, "MaterialService")
            .unwrap_or_else(|| {
                self.game
                    .doc
                    .dom
                    .insert(root, InstanceBuilder::new("MaterialService").with_name("MaterialService"))
            });

        let color_uri = temp_map_uri(&op_id, sample_idx, "color");
        let normal_uri = has_normal.then(|| temp_map_uri(&op_id, sample_idx, "normal"));
        let metal_uri = has_metal.then(|| temp_map_uri(&op_id, sample_idx, "metalness"));
        let rough_uri = has_rough.then(|| temp_map_uri(&op_id, sample_idx, "roughness"));

        let var_ref = match self
            .generator
            .mat_live_preview
            .variant_ref
            .filter(|&r| self.game.doc.dom.get_by_ref(r).is_some())
        {
            Some(r) => r,
            None => {
                let r = self.game.doc.dom.insert(
                    ms_ref,
                    InstanceBuilder::new("MaterialVariant").with_name(PREVIEW_VARIANT_NAME),
                );
                self.generator.mat_live_preview.variant_ref = Some(r);
                r
            }
        };

        if let Some(inst) = self.game.doc.dom.get_by_ref_mut(var_ref) {
            inst.properties.insert(
                ustr("BaseMaterial"),
                Variant::Enum(RbxEnum::from_u32(base_enum_id)),
            );
            inst.properties.insert(
                ustr("MaterialPattern"),
                Variant::Enum(RbxEnum::from_u32(pat_id)),
            );
            inst.properties
                .insert(ustr("StudsPerTile"), Variant::Float32(spt));
            inst.properties
                .insert(ustr("ColorMap"), Variant::ContentId(ContentId::from(color_uri.clone())));
            inst.properties
                .insert(ustr("ColorMapContent"), Variant::Content(Content::from_uri(color_uri)));
            if let Some(u) = normal_uri {
                inst.properties
                    .insert(ustr("NormalMap"), Variant::ContentId(ContentId::from(u.clone())));
                inst.properties
                    .insert(ustr("NormalMapContent"), Variant::Content(Content::from_uri(u)));
            } else {
                inst.properties.remove(&ustr("NormalMap"));
                inst.properties.remove(&ustr("NormalMapContent"));
            }
            if let Some(u) = metal_uri {
                inst.properties
                    .insert(ustr("MetalnessMap"), Variant::ContentId(ContentId::from(u.clone())));
                inst.properties
                    .insert(ustr("MetalnessMapContent"), Variant::Content(Content::from_uri(u)));
            } else {
                inst.properties.remove(&ustr("MetalnessMap"));
                inst.properties.remove(&ustr("MetalnessMapContent"));
            }
            if let Some(u) = rough_uri {
                inst.properties
                    .insert(ustr("RoughnessMap"), Variant::ContentId(ContentId::from(u.clone())));
                inst.properties
                    .insert(ustr("RoughnessMapContent"), Variant::Content(Content::from_uri(u)));
            } else {
                inst.properties.remove(&ustr("RoughnessMap"));
                inst.properties.remove(&ustr("RoughnessMapContent"));
            }
        }

        // Apply live preview variant to selected BaseParts
        for part_ref in selected_parts {
            if !self
                .generator
                .mat_live_preview
                .saved_parts
                .iter()
                .any(|(r, _, _)| *r == part_ref)
            {
                let orig_mat = self.game.doc.prop(part_ref, "Material");
                let orig_mv = self.game.doc.prop(part_ref, "MaterialVariant");
                self.generator
                    .mat_live_preview
                    .saved_parts
                    .push((part_ref, orig_mat, orig_mv));
            }
            if let Some(inst) = self.game.doc.dom.get_by_ref_mut(part_ref) {
                inst.properties.insert(
                    ustr("Material"),
                    Variant::Enum(RbxEnum::from_u32(base_enum_id)),
                );
                inst.properties.insert(
                    ustr("MaterialVariant"),
                    Variant::String(PREVIEW_VARIANT_NAME.to_string()),
                );
            }
        }

        self.generator.mat_live_preview.last_key = key;
        self.game.doc.place_revision = self.game.doc.place_revision.wrapping_add(1);
    }

    // -----------------------------------------------------------------------
    // Poll async worker events
    // -----------------------------------------------------------------------

    pub fn generator_poll_events(&mut self, ctx: &egui::Context) {
        if !self.generator.quota_checked && self.generator_session().is_some() {
            self.generator_refresh_quota(ctx);
        }
        while let Ok(evt) = self.generator.evt_rx.try_recv() {
            match evt {
                GenPanelEvt::Quota(res) => {
                    self.generator.quota_loading = false;
                    if let Ok(q) = res {
                        self.generator.quota = Some(q);
                    }
                }
                GenPanelEvt::MatProgress(msg) => {
                    self.generator.mat_status = msg;
                }
                GenPanelEvt::MatPreviewsDone(res) => {
                    self.generator.mat_busy = false;
                    self.generator.mat_cancel = None;
                    self.generator.mat_status.clear();
                    match res {
                        Ok(batch) => {
                            let op_id = batch.operation_id.clone();
                            let prompt = batch.prompt.clone();
                            let mut tiles = Vec::with_capacity(batch.samples.len());
                            for (i, sample) in batch.samples.into_iter().enumerate() {
                                let pbr_maps = batch
                                    .pbr_previews
                                    .get(i)
                                    .cloned()
                                    .unwrap_or_default();
                                tiles.push(MaterialTile {
                                    sample_index: i,
                                    sample,
                                    pbr_maps,
                                    uploaded: None,
                                    registered_temp: false,
                                });
                            }
                            self.generator.mat_groups.insert(
                                0,
                                MaterialPromptGroup {
                                    operation_id: op_id.clone(),
                                    prompt: prompt.clone(),
                                    tiles,
                                },
                            );
                            if self.generator.mat_groups.len() > 16 {
                                self.generator.mat_groups.truncate(16);
                            }
                            // Auto-select the first swatch so Editor + live preview open immediately
                            self.select_material_tile(&op_id, 0);
                            self.generator.mat_error = None;
                            self.generator_refresh_quota(ctx);
                        }
                        Err(e) => {
                            self.generator.mat_error = Some(e);
                        }
                    }
                }
                GenPanelEvt::MatUploadDone {
                    operation_id,
                    sample_index,
                    apply_to_selection,
                    result,
                } => {
                    self.generator.mat_busy = false;
                    self.generator.mat_cancel = None;
                    self.generator.mat_status.clear();
                    match result {
                        Ok((upload_op_id, mat)) => {
                            // Clear temporary preview BEFORE inserting/applying real MaterialVariant
                            self.clear_material_live_preview();

                            let prompt = self
                                .generator
                                .mat_groups
                                .iter()
                                .find(|g| g.operation_id == operation_id)
                                .map(|g| g.prompt.clone())
                                .unwrap_or_default();
                            let all_samples: Vec<MaterialSample> = self
                                .generator
                                .mat_groups
                                .iter()
                                .find(|g| g.operation_id == operation_id)
                                .map(|g| g.tiles.iter().map(|t| t.sample.clone()).collect())
                                .unwrap_or_default();
                            let out = MaterialGenOutput {
                                operation_id: operation_id.clone(),
                                upload_operation_id: upload_op_id.clone(),
                                material: mat.clone(),
                                all_preview_samples: all_samples,
                                preview_color_images: Vec::new(),
                            };
                            let base_mat = self.generator.mat_base_material.clone();
                            let pat = if self.generator.mat_pattern_organic {
                                "Organic"
                            } else {
                                "Regular"
                            };
                            let name = self.generator.mat_variant_name.clone();
                            let spt = self.generator.mat_studs_per_tile;
                            match gen_tools::insert_generated_material_with_options(
                                self,
                                out,
                                &prompt,
                                Some(&base_mat),
                                Some(pat),
                                Some(&name),
                                Some(spt),
                                apply_to_selection,
                            ) {
                                Ok((mv_ref, msg)) => {
                                    if let Some(tile) =
                                        self.generator.find_tile_mut(&operation_id, sample_index)
                                    {
                                        tile.uploaded = Some((upload_op_id, mat, Some(mv_ref)));
                                    }
                                    self.generator.mat_error = None;
                                    self.info(msg);
                                }
                                Err(e) => {
                                    self.generator.mat_error = Some(e);
                                }
                            }
                        }
                        Err(e) => {
                            self.generator.mat_error = Some(e);
                        }
                    }
                }
                GenPanelEvt::MeshProgress(msg) => {
                    self.generator.mesh_status = msg;
                }
                GenPanelEvt::MeshDone {
                    prompt,
                    max_triangles,
                    target_box,
                    result,
                } => {
                    self.generator.mesh_busy = false;
                    self.generator.mesh_started_at = None;
                    self.generator.mesh_cancel = None;
                    self.generator.mesh_status.clear();
                    match result {
                        Ok(out) => {
                            let aid = out.asset_id;
                            match gen_tools::insert_generated_mesh(self, out, &prompt, target_box) {
                                Ok(msg) => {
                                    let root_ref = self.game.doc.selection.first().copied();
                                    let model_name = root_ref
                                        .and_then(|r| self.game.doc.dom.get_by_ref(r))
                                        .map(|i| i.name.clone())
                                        .unwrap_or_else(|| {
                                            gen_tools::make_short_asset_name(
                                                &prompt,
                                                "GeneratedMesh",
                                            )
                                        });
                                    let status_label = if aid.is_some() {
                                        "Published".to_string()
                                    } else {
                                        "Placed".to_string()
                                    };
                                    self.generator.mesh_completion = Some(MeshCompletion {
                                        prompt,
                                        asset_id: aid,
                                        root_ref,
                                        max_triangles,
                                        model_name,
                                        status_label,
                                    });
                                    self.generator.mesh_error = None;
                                    self.info(msg);
                                    self.generator_refresh_quota(ctx);
                                }
                                Err(e) => self.generator.mesh_error = Some(e),
                            }
                        }
                        Err(e) => self.generator.mesh_error = Some(e),
                    }
                }
                GenPanelEvt::TexProgress(msg) => {
                    self.generator.tex_status = msg;
                }
                GenPanelEvt::TexDone {
                    target_ref,
                    target_name,
                    prompt,
                    used_fast,
                    result,
                } => {
                    self.generator.tex_busy = false;
                    self.generator.tex_started_at = None;
                    self.generator.tex_cancel = None;
                    self.generator.tex_status.clear();
                    match result {
                        Ok(out) => {
                            let snapshot = self.capture_texture_snapshot(target_ref);
                            match gen_tools::insert_generated_texture(
                                self, out, target_ref, &prompt,
                            ) {
                                Ok(msg) => {
                                    let mut snapshot = snapshot;
                                    // Record any newly created SurfaceAppearance child so Revert can remove it
                                    if let Some(inst) = self.game.doc.dom.get_by_ref(target_ref) {
                                        let existing_sa: Vec<Ref> = snapshot
                                            .prev_sa_props
                                            .iter()
                                            .map(|(r, _)| *r)
                                            .collect();
                                        for &c in inst.children() {
                                            if self
                                                .game
                                                .doc
                                                .class_of(c)
                                                .as_deref()
                                                == Some("SurfaceAppearance")
                                                && !existing_sa.contains(&c)
                                            {
                                                snapshot.created_surface_appearance = Some(c);
                                            }
                                        }
                                    }
                                    self.generator.tex_completion = Some(TextureCompletion {
                                        prompt,
                                        target_name,
                                        target_ref,
                                        used_fast,
                                        snapshot,
                                    });
                                    self.generator.tex_error = None;
                                    self.info(msg);
                                    self.generator_refresh_quota(ctx);
                                }
                                Err(e) => self.generator.tex_error = Some(e),
                            }
                        }
                        Err(e) => self.generator.tex_error = Some(e),
                    }
                }
            }
        }
    }

    fn select_material_tile(&mut self, op_id: &str, sample_idx: usize) {
        let prompt = self
            .generator
            .mat_groups
            .iter()
            .find(|g| g.operation_id == op_id)
            .map(|g| g.prompt.clone())
            .unwrap_or_default();
        self.generator.mat_selected = Some((op_id.to_string(), sample_idx));
        self.generator.mat_variant_name =
            gen_tools::make_short_asset_name(&prompt, "GeneratedMaterial");
        self.generator.mat_base_material = infer_base_material(&prompt).to_string();
        self.generator.mat_base_required_err = false;
        self.sync_material_live_preview();
    }

    fn capture_texture_snapshot(&self, target_ref: Ref) -> TextureRevertSnapshot {
        let prev_texture_id = self.game.doc.prop(target_ref, "TextureID");
        let prev_texture_content = self.game.doc.prop(target_ref, "TextureContent");
        let mut prev_sa_props = Vec::new();
        if let Some(inst) = self.game.doc.dom.get_by_ref(target_ref) {
            for &c in inst.children() {
                if self.game.doc.class_of(c).as_deref() == Some("SurfaceAppearance") {
                    let keys = [
                        "ColorMap",
                        "ColorMapContent",
                        "NormalMap",
                        "NormalMapContent",
                        "RoughnessMap",
                        "RoughnessMapContent",
                        "MetalnessMap",
                        "MetalnessMapContent",
                    ];
                    let saved = keys
                        .iter()
                        .map(|k| ((*k).to_string(), self.game.doc.prop(c, k)))
                        .collect();
                    prev_sa_props.push((c, saved));
                }
            }
        }
        TextureRevertSnapshot {
            target_ref,
            prev_texture_id,
            prev_texture_content,
            created_surface_appearance: None,
            prev_sa_props,
        }
    }

    fn revert_texture_snapshot(&mut self, snap: TextureRevertSnapshot) {
        if let Some(sa_ref) = snap.created_surface_appearance {
            if self.game.doc.dom.get_by_ref(sa_ref).is_some() {
                self.game.doc.dom.destroy(sa_ref);
            }
        }
        if let Some(inst) = self.game.doc.dom.get_by_ref_mut(snap.target_ref) {
            match snap.prev_texture_id {
                Some(v) => {
                    inst.properties.insert(ustr("TextureID"), v);
                }
                None => {
                    inst.properties.remove(&ustr("TextureID"));
                }
            }
            match snap.prev_texture_content {
                Some(v) => {
                    inst.properties.insert(ustr("TextureContent"), v);
                }
                None => {
                    inst.properties.remove(&ustr("TextureContent"));
                }
            }
        }
        for (sa_ref, props) in snap.prev_sa_props {
            if let Some(inst) = self.game.doc.dom.get_by_ref_mut(sa_ref) {
                for (k, v) in props {
                    match v {
                        Some(val) => {
                            inst.properties.insert(ustr(&k), val);
                        }
                        None => {
                            inst.properties.remove(&ustr(&k));
                        }
                    }
                }
            }
        }
        self.game.doc.place_revision = self.game.doc.place_revision.wrapping_add(1);
    }

    // -----------------------------------------------------------------------
    // 1. Standalone Material Generator Dock Panel (1:1 MaterialGenerator.rbxm)
    // -----------------------------------------------------------------------

    /// Renders the standalone **Material Generator** dock panel (`Tab::Generator`),
    /// matching Roblox Studio's `MaterialGenerator.rbxm` layout 1:1 in Rustudio chrome.
    pub fn generator_panel_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.generator_poll_events(&ctx);

        let signed_in = self.generator_session().is_some();

        // Keep live 3D viewport preview synchronized while Material Generator Editor is open
        if self.generator.mat_selected.is_some() {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.generator.mat_selected = None;
                self.clear_material_live_preview();
            } else {
                self.sync_material_live_preview();
            }
        }

        // Clear stale "Prompt copied" toast after 2s
        if let Some((_, until)) = self.generator.mat_copied_feedback {
            if Instant::now() >= until {
                self.generator.mat_copied_feedback = None;
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
            }
        }

        // ── 1. Signed-out banner if needed ──
        if !signed_in {
            Frame::new()
                .fill(Color32::from_rgb(56, 44, 24))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(8, 6))
                .outer_margin(Margin {
                    left: 8,
                    right: 8,
                    top: 8,
                    bottom: 0,
                })
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Sign in to your Roblox account to generate PBR materials.",
                            )
                            .size(11.5)
                            .color(Color32::from_rgb(245, 210, 150)),
                        )
                        .wrap(),
                    );
                });
        }

        // ── 2. Error alert (Studio `Alert` at top of App) ──
        if let Some(err) = self.generator.mat_error.clone() {
            Frame::new()
                .fill(Color32::from_rgb(64, 26, 28))
                .corner_radius(CornerRadius::same(6))
                .stroke(Stroke::new(1.0, Color32::from_rgb(130, 52, 56)))
                .inner_margin(Margin::symmetric(8, 6))
                .outer_margin(Margin {
                    left: 8,
                    right: 8,
                    top: 8,
                    bottom: 0,
                })
                .show(ui, |ui| {
                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        if ui.small_button("×").clicked() {
                            self.generator.mat_error = None;
                        }
                        ui.with_layout(Layout::top_down_justified(Align::Min), |ui| {
                            ui.label(
                                RichText::new("Error")
                                    .size(11.0)
                                    .strong()
                                    .color(Color32::from_rgb(255, 190, 190)),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&err)
                                        .size(11.0)
                                        .color(Color32::from_rgb(255, 165, 165)),
                                )
                                .wrap(),
                            );
                        });
                    });
                });
        }

        // ── 3. Top Prompt Box + Integrated PromptToolbar (`Generate`) ──
        let mut trigger_generate = false;
        Frame::new()
            .fill(theme::panel_dark())
            .stroke(Stroke::new(1.0, theme::divider()))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::same(8))
            .outer_margin(Margin::symmetric(8, 8))
            .show(ui, |ui| {
                let prompt_resp = ui.add_enabled(
                    !self.generator.mat_busy,
                    egui::TextEdit::multiline(&mut self.generator.mat_prompt)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY)
                        .frame(Frame::NONE)
                        .hint_text("Ancient stone wall..."),
                );
                if prompt_resp.has_focus()
                    && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift)
                {
                    let trimmed = self.generator.mat_prompt.trim_end_matches('\n').to_string();
                    self.generator.mat_prompt = trimmed;
                    if signed_in && !self.generator.mat_busy && !self.generator.mat_prompt.trim().is_empty() {
                        trigger_generate = true;
                    }
                }

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if self.generator.mat_busy {
                        ui.spinner();
                        let st = if self.generator.mat_status.is_empty() {
                            "Generating…".to_string()
                        } else {
                            self.generator.mat_status.clone()
                        };
                        ui.label(RichText::new(st).size(11.0).color(theme::text_dim()));
                    } else {
                        // Subtle plane/sphere toggle icon on left of toolbar
                        let is_sphere =
                            self.generator.mat_preview_geometry == MatPreviewGeometry::Sphere;
                        let mode_lbl = if is_sphere { "Sphere" } else { "Plane" };
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(mode_lbl).size(11.0).color(theme::text_dim()),
                                )
                                .fill(theme::panel_alt())
                                .corner_radius(CornerRadius::same(4)),
                            )
                            .on_hover_text("Switch between Plane Preview and Sphere Preview")
                            .clicked()
                        {
                            self.generator.mat_preview_geometry = if is_sphere {
                                MatPreviewGeometry::Plane
                            } else {
                                MatPreviewGeometry::Sphere
                            };
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.generator.mat_busy {
                            if ui
                                .add(
                                    egui::Button::new(RichText::new("Cancel").size(11.5))
                                        .fill(theme::panel_alt())
                                        .corner_radius(CornerRadius::same(4)),
                                )
                                .clicked()
                            {
                                self.generator.cancel_material();
                            }
                        } else {
                            let can_gen =
                                signed_in && !self.generator.mat_prompt.trim().is_empty();
                            if ui
                                .add_enabled(
                                    can_gen,
                                    egui::Button::new(
                                        RichText::new("Generate")
                                            .size(12.0)
                                            .color(Color32::WHITE),
                                    )
                                    .fill(theme::select())
                                    .corner_radius(CornerRadius::same(5)),
                                )
                                .clicked()
                            {
                                trigger_generate = true;
                            }
                        }
                    });
                });
            });

        if trigger_generate {
            self.start_material_preview_job(&ctx);
        }

        // ── 4. Responsive Browser + Editor Split (Studio `AppLayout`) ──
        let avail = ui.available_size();
        let has_editor = self.generator.mat_selected.is_some();
        let side_by_side = has_editor && avail.x >= 520.0;

        if side_by_side {
            let editor_w = 264.0f32.min(avail.x * 0.48);
            let browser_w = (avail.x - editor_w - 8.0).max(160.0);
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(browser_w, avail.y),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        self.mat_browser_ui(ui, &ctx, avail.y);
                    },
                );
                ui.separator();
                ui.allocate_ui_with_layout(
                    Vec2::new(editor_w, avail.y),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        self.mat_editor_ui(ui, &ctx, signed_in, avail.y);
                    },
                );
            });
        } else if has_editor {
            // Vertical Studio layout: Browser on top, Editor below
            let editor_h = (avail.y * 0.56).clamp(240.0, 390.0);
            let browser_h = (avail.y - editor_h - 6.0).max(96.0);
            ui.allocate_ui_with_layout(
                Vec2::new(avail.x, browser_h),
                Layout::top_down(Align::LEFT),
                |ui| {
                    self.mat_browser_ui(ui, &ctx, browser_h);
                },
            );
            ui.separator();
            ui.allocate_ui_with_layout(
                Vec2::new(avail.x, editor_h),
                Layout::top_down(Align::LEFT),
                |ui| {
                    self.mat_editor_ui(ui, &ctx, signed_in, editor_h);
                },
            );
        } else {
            self.mat_browser_ui(ui, &ctx, avail.y);
        }
    }

    fn ensure_material_tile_texture(
        &mut self,
        ctx: &egui::Context,
        op_id: &str,
        sample_idx: usize,
        geom: MatPreviewGeometry,
    ) -> Option<egui::TextureId> {
        let suffix = match geom {
            MatPreviewGeometry::Plane => "plane",
            MatPreviewGeometry::Sphere => "sphere",
        };
        let key = format!("{op_id}:{sample_idx}:{suffix}");
        if let Some(h) = self.generator.preview_textures.get(&key) {
            return Some(h.id());
        }
        let (_, tile) = self.generator.find_tile(op_id, sample_idx)?;
        let color_bytes = tile.pbr_maps.color.as_deref()?;
        let normal_bytes = tile.pbr_maps.normal.as_deref();
        let tex = match geom {
            MatPreviewGeometry::Plane => gen_tools::decode_preview_texture(ctx, &key, color_bytes, 256),
            MatPreviewGeometry::Sphere => {
                gen_tools::decode_sphere_preview_texture(ctx, &key, color_bytes, normal_bytes, 192)
            }
        }?;
        let id = tex.id();
        self.generator.preview_textures.insert(key, tex);
        Some(id)
    }

    fn mat_browser_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, max_h: f32) {
        let geom = self.generator.mat_preview_geometry;

        // Pre-decode any visible swatch textures
        let to_decode: Vec<(String, usize)> = self
            .generator
            .mat_groups
            .iter()
            .flat_map(|g| {
                g.tiles
                    .iter()
                    .map(move |t| (g.operation_id.clone(), t.sample_index))
            })
            .collect();
        for (op_id, sidx) in to_decode {
            let _ = self.ensure_material_tile_texture(ctx, &op_id, sidx, geom);
        }

        let mut click_select: Option<(String, usize)> = None;
        let mut remove_one: Option<(String, usize)> = None;
        let mut remove_all = false;
        let mut set_geom: Option<MatPreviewGeometry> = None;
        let mut copy_prompt: Option<(String, String)> = None;
        let mut quick_prompt: Option<String> = None;

        egui::ScrollArea::vertical()
            .id_salt("matgen_browser_scroll")
            .max_height(max_h.max(60.0))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        if self.generator.mat_groups.is_empty() {
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new("Describe a material above and click Generate to create 4 tileable PBR variations.")
                                    .size(11.5)
                                    .color(theme::text_dim()),
                            );
                            ui.add_space(10.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
                                for idea in [
                                    "Ancient stone wall",
                                    "Mossy cobblestone",
                                    "Brushed gold metal",
                                    "Weathered oak planks",
                                    "Cracked volcanic rock",
                                ] {
                                    if ui
                                        .add(
                                            egui::Button::new(RichText::new(idea).size(11.0))
                                                .fill(theme::panel_alt())
                                                .corner_radius(CornerRadius::same(12)),
                                        )
                                        .clicked()
                                    {
                                        quick_prompt = Some(idea.to_string());
                                    }
                                }
                            });
                            return;
                        }

                        let avail_w = ui.available_width().max(160.0);
                        let cols = if avail_w >= 460.0 { 4 } else { 2 };
                        let gap = 6.0;
                        let cell = ((avail_w - gap * ((cols - 1) as f32)) / (cols as f32))
                            .clamp(68.0, 150.0);
                        let suffix = match geom {
                            MatPreviewGeometry::Plane => "plane",
                            MatPreviewGeometry::Sphere => "sphere",
                        };

                        for group in &self.generator.mat_groups {
                            let op_id = group.operation_id.clone();
                            let group_prompt = group.prompt.clone();

                            // Swatch grid (2x2 or 4x1)
                            for row in group.tiles.chunks(cols) {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    for tile in row {
                                        let sidx = tile.sample_index;
                                        let is_sel = self
                                            .generator
                                            .mat_selected
                                            .as_ref()
                                            .is_some_and(|(o, i)| o == &op_id && *i == sidx);
                                        let is_uploaded = tile.uploaded.is_some();
                                        let (rect, resp) = ui.allocate_exact_size(
                                            Vec2::splat(cell),
                                            Sense::click(),
                                        );
                                        let p = ui.painter();
                                        p.rect_filled(
                                            rect,
                                            CornerRadius::same(6),
                                            theme::panel_dark(),
                                        );
                                        let key = format!("{op_id}:{sidx}:{suffix}");
                                        if let Some(tex) = self.generator.preview_textures.get(&key) {
                                            p.image(
                                                tex.id(),
                                                rect.shrink(1.5),
                                                Rect::from_min_max(
                                                    Pos2::new(0.0, 0.0),
                                                    Pos2::new(1.0, 1.0),
                                                ),
                                                Color32::WHITE,
                                            );
                                        } else {
                                            p.text(
                                                rect.center(),
                                                egui::Align2::CENTER_CENTER,
                                                format!("#{}", sidx + 1),
                                                FontId::proportional(13.0),
                                                theme::text_dim(),
                                            );
                                        }
                                        let stroke = if is_sel {
                                            Stroke::new(2.0, theme::select())
                                        } else if resp.hovered() {
                                            Stroke::new(1.2, Color32::from_gray(145))
                                        } else {
                                            Stroke::new(1.0, theme::divider())
                                        };
                                        p.rect_stroke(
                                            rect,
                                            CornerRadius::same(6),
                                            stroke,
                                            egui::StrokeKind::Inside,
                                        );

                                        // Uploaded status check badge (Studio `StatusIcon`)
                                        if is_uploaded {
                                            let badge = Rect::from_min_size(
                                                Pos2::new(rect.max.x - 20.0, rect.min.y + 5.0),
                                                Vec2::splat(15.0),
                                            );
                                            p.circle_filled(
                                                badge.center(),
                                                7.5,
                                                Color32::from_rgb(36, 148, 76),
                                            );
                                            ti::paint(p, badge.shrink(2.5), "check", Color32::WHITE);
                                        }

                                        if resp.clicked() {
                                            click_select = Some((op_id.clone(), sidx));
                                        }

                                        // Exact Studio Browser right-click menu
                                        resp.context_menu(|ui| {
                                            if ui
                                                .radio(
                                                    geom == MatPreviewGeometry::Plane,
                                                    "Plane Preview",
                                                )
                                                .clicked()
                                            {
                                                set_geom = Some(MatPreviewGeometry::Plane);
                                                ui.close();
                                            }
                                            if ui
                                                .radio(
                                                    geom == MatPreviewGeometry::Sphere,
                                                    "Sphere Preview",
                                                )
                                                .clicked()
                                            {
                                                set_geom = Some(MatPreviewGeometry::Sphere);
                                                ui.close();
                                            }
                                            ui.separator();
                                            if ui.button("Remove").clicked() {
                                                remove_one = Some((op_id.clone(), sidx));
                                                ui.close();
                                            }
                                            if ui.button("Remove All").clicked() {
                                                remove_all = true;
                                                ui.close();
                                            }
                                        });
                                    }
                                });
                                ui.add_space(gap);
                            }

                            // Studio `PromptGroupFooter`: prompt label + Copy prompt button
                            let copied_now = self
                                .generator
                                .mat_copied_feedback
                                .as_ref()
                                .is_some_and(|(o, _)| o == &op_id);
                            ui.horizontal(|ui| {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let tip = if copied_now {
                                        "Prompt copied to clipboard"
                                    } else {
                                        "Copy prompt"
                                    };
                                    let (btn_r, btn_resp) = ui.allocate_exact_size(
                                        Vec2::splat(20.0),
                                        Sense::click(),
                                    );
                                    if btn_resp.hovered() {
                                        ui.painter().rect_filled(
                                            btn_r,
                                            CornerRadius::same(4),
                                            theme::panel_alt(),
                                        );
                                    }
                                    ti::paint(
                                        ui.painter(),
                                        btn_r.shrink(3.5),
                                        if copied_now { "check" } else { "copy" },
                                        if copied_now {
                                            Color32::from_rgb(95, 215, 130)
                                        } else {
                                            theme::text_dim()
                                        },
                                    );
                                    if btn_resp.on_hover_text(tip).clicked() {
                                        copy_prompt = Some((op_id.clone(), group_prompt.clone()));
                                    }

                                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(if copied_now {
                                                    "Prompt copied to clipboard"
                                                } else {
                                                    group_prompt.as_str()
                                                })
                                                .size(11.0)
                                                .color(if copied_now {
                                                    Color32::from_rgb(130, 225, 160)
                                                } else {
                                                    theme::text_dim()
                                                }),
                                            )
                                            .truncate(),
                                        );
                                    });
                                });
                            });
                            ui.add_space(10.0);
                        }
                    });
            });

        if let Some(p) = quick_prompt {
            self.generator.mat_prompt = p;
            if self.generator_session().is_some() && !self.generator.mat_busy {
                self.start_material_preview_job(ctx);
            }
        }
        if let Some(g) = set_geom {
            self.generator.mat_preview_geometry = g;
        }
        if let Some((op_id, prompt)) = copy_prompt {
            ctx.copy_text(prompt);
            self.generator.mat_copied_feedback =
                Some((op_id, Instant::now() + std::time::Duration::from_secs(2)));
        }
        if let Some((op_id, sidx)) = click_select {
            self.select_material_tile(&op_id, sidx);
        }
        if remove_all {
            self.generator.mat_selected = None;
            self.clear_material_live_preview();
            self.generator.mat_groups.clear();
            self.generator.preview_textures.clear();
        } else if let Some((op_id, sidx)) = remove_one {
            if self
                .generator
                .mat_selected
                .as_ref()
                .is_some_and(|(o, i)| o == &op_id && *i == sidx)
            {
                self.generator.mat_selected = None;
                self.clear_material_live_preview();
            }
            if let Some(g) = self
                .generator
                .mat_groups
                .iter_mut()
                .find(|g| g.operation_id == op_id)
            {
                g.tiles.retain(|t| t.sample_index != sidx);
            }
            self.generator.mat_groups.retain(|g| !g.tiles.is_empty());
        }
    }

    fn mat_editor_ui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        signed_in: bool,
        max_h: f32,
    ) {
        let Some((op_id, sample_idx)) = self.generator.mat_selected.clone() else {
            return;
        };
        let geom = self.generator.mat_preview_geometry;
        let tex_id = self.ensure_material_tile_texture(ctx, &op_id, sample_idx, geom);
        let already_uploaded = self
            .generator
            .find_tile(&op_id, sample_idx)
            .is_some_and(|(_, t)| t.uploaded.is_some());

        let selected_part_count = self
            .game
            .doc
            .selection
            .iter()
            .filter(|&&r| {
                self.game
                    .doc
                    .class_of(r)
                    .is_some_and(|c| doc::is_a(&c, "BasePart") && c != "Terrain")
            })
            .count();

        let mut close_editor = false;
        let mut toggle_geom = false;
        let mut do_save_only = false;
        let mut do_save_and_apply = false;

        let footer_h = 40.0;
        let body_h = (max_h - footer_h).max(80.0);

        // Scrollable PreviewPane + SettingsPane
        egui::ScrollArea::vertical()
            .id_salt("matgen_editor_scroll")
            .max_height(body_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        // ── PreviewPane (Studio large swatch + close X + Plane/Sphere toggle) ──
                        let avail_w = ui.available_width().max(120.0);
                        let preview_h = (avail_w * 0.56).clamp(108.0, 156.0);
                        let (prect, presp) = ui.allocate_exact_size(
                            Vec2::new(avail_w, preview_h),
                            Sense::click(),
                        );
                        let p = ui.painter();
                        p.rect_filled(prect, CornerRadius::same(6), Color32::from_rgb(34, 36, 41));
                        if let Some(tid) = tex_id {
                            let side = preview_h.min(avail_w) - 8.0;
                            let img_r = Rect::from_center_size(prect.center(), Vec2::splat(side));
                            p.image(
                                tid,
                                img_r,
                                Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                                Color32::WHITE,
                            );
                        }
                        p.rect_stroke(
                            prect,
                            CornerRadius::same(6),
                            Stroke::new(1.0, theme::divider()),
                            egui::StrokeKind::Inside,
                        );

                        // Top-left Plane/Sphere chip
                        let mode_r = Rect::from_min_size(
                            Pos2::new(prect.min.x + 6.0, prect.min.y + 6.0),
                            Vec2::new(52.0, 20.0),
                        );
                        let mode_resp = ui.interact(
                            mode_r,
                            ui.id().with("mat_editor_geom_btn"),
                            Sense::click(),
                        );
                        p.rect_filled(
                            mode_r,
                            CornerRadius::same(4),
                            if mode_resp.hovered() {
                                Color32::from_rgba_unmultiplied(24, 26, 30, 225)
                            } else {
                                Color32::from_rgba_unmultiplied(18, 20, 24, 185)
                            },
                        );
                        p.text(
                            mode_r.center(),
                            egui::Align2::CENTER_CENTER,
                            if geom == MatPreviewGeometry::Sphere {
                                "Sphere"
                            } else {
                                "Plane"
                            },
                            FontId::proportional(10.5),
                            Color32::from_gray(225),
                        );
                        if mode_resp.clicked() {
                            toggle_geom = true;
                        }

                        // Top-right Close button (`CloseButton` in Studio Editor)
                        let close_r = Rect::from_min_size(
                            Pos2::new(prect.max.x - 26.0, prect.min.y + 6.0),
                            Vec2::splat(20.0),
                        );
                        let close_resp = ui.interact(
                            close_r,
                            ui.id().with("mat_editor_close_btn"),
                            Sense::click(),
                        );
                        p.rect_filled(
                            close_r,
                            CornerRadius::same(4),
                            if close_resp.hovered() {
                                Color32::from_rgba_unmultiplied(44, 46, 54, 230)
                            } else {
                                Color32::from_rgba_unmultiplied(18, 20, 24, 185)
                            },
                        );
                        ti::paint(p, close_r.shrink(4.0), "x", Color32::from_gray(225));
                        if close_resp.on_hover_text("Close preview (Esc)").clicked() {
                            close_editor = true;
                        }

                        // Live preview indicator on bottom-left when parts are selected
                        if selected_part_count > 0 {
                            let pill_w = 138.0f32.min(avail_w - 12.0);
                            let live_r = Rect::from_min_size(
                                Pos2::new(prect.min.x + 6.0, prect.max.y - 22.0),
                                Vec2::new(pill_w, 16.0),
                            );
                            p.rect_filled(
                                live_r,
                                CornerRadius::same(4),
                                Color32::from_rgba_unmultiplied(18, 34, 24, 210),
                            );
                            p.text(
                                live_r.center(),
                                egui::Align2::CENTER_CENTER,
                                format!("Live preview · {selected_part_count} part(s)"),
                                FontId::proportional(10.0),
                                Color32::from_rgb(155, 235, 180),
                            );
                        }

                        presp.context_menu(|ui| {
                            if ui
                                .radio(geom == MatPreviewGeometry::Plane, "Plane Preview")
                                .clicked()
                            {
                                self.generator.mat_preview_geometry = MatPreviewGeometry::Plane;
                                ui.close();
                            }
                            if ui
                                .radio(geom == MatPreviewGeometry::Sphere, "Sphere Preview")
                                .clicked()
                            {
                                self.generator.mat_preview_geometry = MatPreviewGeometry::Sphere;
                                ui.close();
                            }
                        });

                        ui.add_space(8.0);

                        // ── SettingsPane (exact Studio 4 settings) ──
                        egui::Grid::new("matgen_studio_settings")
                            .num_columns(2)
                            .spacing([10.0, 7.0])
                            .show(ui, |ui| {
                                // 1. Name
                                ui.label(
                                    RichText::new("Name")
                                        .size(11.5)
                                        .color(theme::text_dim()),
                                );
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.generator.mat_variant_name)
                                        .desired_width(f32::INFINITY),
                                );
                                ui.end_row();

                                // 2. Base Material
                                ui.label(
                                    RichText::new("Base Material")
                                        .size(11.5)
                                        .color(if self.generator.mat_base_required_err {
                                            Color32::from_rgb(245, 110, 110)
                                        } else {
                                            theme::text_dim()
                                        }),
                                );
                                ui.vertical(|ui| {
                                    let cur = if self.generator.mat_base_material.is_empty() {
                                        "None"
                                    } else {
                                        self.generator.mat_base_material.as_str()
                                    };
                                    egui::ComboBox::from_id_salt("matgen_studio_base_mat")
                                        .selected_text(cur)
                                        .width((avail_w - 102.0).max(110.0))
                                        .show_ui(ui, |ui| {
                                            if ui
                                                .selectable_value(
                                                    &mut self.generator.mat_base_material,
                                                    "None".to_string(),
                                                    "None",
                                                )
                                                .clicked()
                                            {
                                                self.generator.mat_base_required_err = false;
                                            }
                                            for &m in STUDIO_MATGEN_MATERIALS {
                                                if ui
                                                    .selectable_value(
                                                        &mut self.generator.mat_base_material,
                                                        m.to_string(),
                                                        m,
                                                    )
                                                    .clicked()
                                                {
                                                    self.generator.mat_base_required_err = false;
                                                }
                                            }
                                        });
                                    if self.generator.mat_base_required_err {
                                        ui.label(
                                            RichText::new("Required")
                                                .size(10.0)
                                                .color(Color32::from_rgb(245, 110, 110)),
                                        );
                                    }
                                });
                                ui.end_row();

                                // 3. Studs Per Tile (Studio SliderSetting: 0.5..=20.0, 0.5 step)
                                ui.label(
                                    RichText::new("Studs Per Tile")
                                        .size(11.5)
                                        .color(theme::text_dim()),
                                );
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::DragValue::new(&mut self.generator.mat_studs_per_tile)
                                            .range(0.5..=100.0)
                                            .speed(0.5)
                                            .fixed_decimals(1),
                                    );
                                    // Crisp custom horizontal track slider matching Studio SliderSetting
                                    let track_w = (avail_w - 154.0).clamp(48.0, 140.0);
                                    let (srect, sresp) = ui.allocate_exact_size(
                                        Vec2::new(track_w, 18.0),
                                        Sense::click_and_drag(),
                                    );
                                    if sresp.dragged() || sresp.clicked() {
                                        if let Some(pos) = sresp.interact_pointer_pos() {
                                            let t = ((pos.x - srect.min.x) / srect.width())
                                                .clamp(0.0, 1.0);
                                            let raw = 0.5 + t * 19.5;
                                            self.generator.mat_studs_per_tile =
                                                (raw * 2.0).round() * 0.5;
                                        }
                                    }
                                    let frac = ((self.generator.mat_studs_per_tile - 0.5) / 19.5)
                                        .clamp(0.0, 1.0);
                                    let sp = ui.painter();
                                    let bar_y = srect.center().y;
                                    let track = Rect::from_min_max(
                                        Pos2::new(srect.min.x, bar_y - 2.0),
                                        Pos2::new(srect.max.x, bar_y + 2.0),
                                    );
                                    sp.rect_filled(
                                        track,
                                        CornerRadius::same(2),
                                        Color32::from_gray(72),
                                    );
                                    let knob_x = srect.min.x + frac * srect.width();
                                    let fill = Rect::from_min_max(
                                        track.min,
                                        Pos2::new(knob_x, track.max.y),
                                    );
                                    sp.rect_filled(fill, CornerRadius::same(2), theme::select());
                                    sp.circle_filled(
                                        Pos2::new(knob_x, bar_y),
                                        5.5,
                                        Color32::WHITE,
                                    );
                                });
                                ui.end_row();

                                // 4. Pattern (`Organic` toggle switch — Studio ToggleButtonSetting)
                                ui.label(
                                    RichText::new("Pattern")
                                        .size(11.5)
                                        .color(theme::text_dim()),
                                );
                                ui.horizontal(|ui| {
                                    let on = self.generator.mat_pattern_organic;
                                    let (trect, tresp) = ui.allocate_exact_size(
                                        Vec2::new(34.0, 18.0),
                                        Sense::click(),
                                    );
                                    let tp = ui.painter();
                                    tp.rect_filled(
                                        trect,
                                        CornerRadius::same(9),
                                        if on {
                                            theme::select()
                                        } else {
                                            Color32::from_gray(68)
                                        },
                                    );
                                    let kx = if on {
                                        trect.max.x - 9.0
                                    } else {
                                        trect.min.x + 9.0
                                    };
                                    tp.circle_filled(
                                        Pos2::new(kx, trect.center().y),
                                        6.5,
                                        Color32::WHITE,
                                    );
                                    if tresp.clicked() {
                                        self.generator.mat_pattern_organic = !on;
                                    }
                                    ui.label(
                                        RichText::new("Organic")
                                            .size(11.5)
                                            .color(if on {
                                                theme::text()
                                            } else {
                                                theme::text_dim()
                                            }),
                                    );
                                });
                                ui.end_row();
                            });
                    });
            });

        // ── Pinned Footer: `Save` + `Save & Apply Variant` (or `Apply Variant`) ──
        Frame::new()
            .fill(theme::panel_dark())
            .stroke(Stroke::new(1.0, theme::divider()))
            .inner_margin(Margin::symmetric(8, 6))
            .show(ui, |ui| {
                let can_upload = signed_in && !self.generator.mat_busy;
                ui.horizontal(|ui| {
                    if !already_uploaded {
                        if ui
                            .add_enabled(
                                can_upload,
                                egui::Button::new(RichText::new("Save").size(12.0))
                                    .fill(theme::panel_alt())
                                    .corner_radius(CornerRadius::same(5)),
                            )
                            .on_hover_text("Save MaterialVariant to MaterialService")
                            .clicked()
                        {
                            do_save_only = true;
                        }
                    }

                    let primary_label = if already_uploaded {
                        "Apply Variant"
                    } else {
                        "Save & Apply Variant"
                    };
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                can_upload,
                                egui::Button::new(
                                    RichText::new(primary_label)
                                        .size(12.0)
                                        .color(Color32::WHITE),
                                )
                                .fill(theme::select())
                                .corner_radius(CornerRadius::same(5)),
                            )
                            .clicked()
                        {
                            do_save_and_apply = true;
                        }
                    });
                });
            });

        if toggle_geom {
            self.generator.mat_preview_geometry = match geom {
                MatPreviewGeometry::Plane => MatPreviewGeometry::Sphere,
                MatPreviewGeometry::Sphere => MatPreviewGeometry::Plane,
            };
        }
        if close_editor {
            self.generator.mat_selected = None;
            self.clear_material_live_preview();
        }
        if do_save_only || do_save_and_apply {
            if self.generator.mat_base_material == "None"
                || self.generator.mat_base_material.trim().is_empty()
            {
                self.generator.mat_base_required_err = true;
                self.generator.mat_error = Some("Please choose a base material.".to_string());
            } else {
                self.generator.mat_base_required_err = false;
                self.start_or_reuse_material_upload(ctx, do_save_and_apply);
            }
        }
    }

    fn start_material_preview_job(&mut self, ctx: &egui::Context) {
        let Some(session) = self.generator_session() else {
            self.generator.mat_error = Some("Sign in to your Roblox account first.".into());
            return;
        };
        let prompt = self.generator.mat_prompt.trim().to_string();
        if prompt.is_empty() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.generator.mat_cancel = Some(Arc::clone(&cancel));
        self.generator.mat_busy = true;
        self.generator.mat_status = "Generating…".into();
        self.generator.mat_error = None;

        let tx = self.generator.evt_tx.clone();
        let c = ctx.clone();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let s = session.downloader();
            std::thread::spawn(move || {
                let res = rustudio_account::generation::generate_material_previews(
                    &s,
                    &prompt,
                    4,
                    &cancel,
                    |msg| {
                        let _ = tx.send(GenPanelEvt::MatProgress(msg.to_string()));
                        c.request_repaint();
                    },
                )
                .map_err(|e| e.to_string());
                let _ = tx.send(GenPanelEvt::MatPreviewsDone(res));
                c.request_repaint();
            });
        }
        #[cfg(target_arch = "wasm32")]
        {
            let s = session.downloader();
            wasm_bindgen_futures::spawn_local(async move {
                let res = rustudio_account::generation::generate_material_previews_async(
                    &s,
                    &prompt,
                    4,
                    &cancel,
                    |msg| {
                        let _ = tx.send(GenPanelEvt::MatProgress(msg.to_string()));
                        c.request_repaint();
                    },
                )
                .await
                .map_err(|e| e.to_string());
                let _ = tx.send(GenPanelEvt::MatPreviewsDone(res));
                c.request_repaint();
            });
        }
    }

    fn start_or_reuse_material_upload(&mut self, ctx: &egui::Context, apply_to_selection: bool) {
        let Some((op_id, sample_idx)) = self.generator.mat_selected.clone() else {
            return;
        };
        let already = self
            .generator
            .find_tile(&op_id, sample_idx)
            .and_then(|(g, t)| {
                t.uploaded.clone().map(|u| {
                    (
                        g.prompt.clone(),
                        g.tiles.iter().map(|x| x.sample.clone()).collect::<Vec<_>>(),
                        u,
                    )
                })
            });

        if let Some((prompt, all_samples, (upload_op_id, mat, _))) = already {
            self.clear_material_live_preview();
            let out = MaterialGenOutput {
                operation_id: op_id,
                upload_operation_id: upload_op_id,
                material: mat,
                all_preview_samples: all_samples,
                preview_color_images: Vec::new(),
            };
            let base_mat = self.generator.mat_base_material.clone();
            let pat = if self.generator.mat_pattern_organic {
                "Organic"
            } else {
                "Regular"
            };
            let name = self.generator.mat_variant_name.clone();
            let spt = self.generator.mat_studs_per_tile;
            match gen_tools::insert_generated_material_with_options(
                self,
                out,
                &prompt,
                Some(&base_mat),
                Some(pat),
                Some(&name),
                Some(spt),
                apply_to_selection,
            ) {
                Ok((_, msg)) => {
                    self.generator.mat_error = None;
                    self.info(msg);
                }
                Err(e) => self.generator.mat_error = Some(e),
            }
            return;
        }

        let Some(session) = self.generator_session() else {
            self.generator.mat_error = Some("Sign in to your Roblox account first.".into());
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.generator.mat_cancel = Some(Arc::clone(&cancel));
        self.generator.mat_busy = true;
        self.generator.mat_status = "Saving material variant…".into();
        self.generator.mat_error = None;

        let tx = self.generator.evt_tx.clone();
        let c = ctx.clone();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let s = session.downloader();
            std::thread::spawn(move || {
                let res = rustudio_account::generation::upload_material_sample(
                    &s,
                    &op_id,
                    sample_idx,
                    &cancel,
                    |msg| {
                        let _ = tx.send(GenPanelEvt::MatProgress(msg.to_string()));
                        c.request_repaint();
                    },
                )
                .map_err(|e| e.to_string());
                let _ = tx.send(GenPanelEvt::MatUploadDone {
                    operation_id: op_id,
                    sample_index: sample_idx,
                    apply_to_selection,
                    result: res,
                });
                c.request_repaint();
            });
        }
        #[cfg(target_arch = "wasm32")]
        {
            let s = session.downloader();
            wasm_bindgen_futures::spawn_local(async move {
                let res = rustudio_account::generation::upload_material_sample_async(
                    &s,
                    &op_id,
                    sample_idx,
                    &cancel,
                    |msg| {
                        let _ = tx.send(GenPanelEvt::MatProgress(msg.to_string()));
                        c.request_repaint();
                    },
                )
                .await
                .map_err(|e| e.to_string());
                let _ = tx.send(GenPanelEvt::MatUploadDone {
                    operation_id: op_id,
                    sample_index: sample_idx,
                    apply_to_selection,
                    result: res,
                });
                c.request_repaint();
            });
        }
    }

    // -----------------------------------------------------------------------
    // 2 & 3. Studio Floating Viewport Popovers (`Generate mesh` & `Generate Texture`)
    // -----------------------------------------------------------------------

    /// Renders Studio's floating draggable viewport popovers (`Generate mesh` and
    /// `Generate Texture`) over `self.game.viewport_rect`, 1:1 with `Gen3d.rbxm`.
    pub fn generator_floating_popovers_ui(&mut self, ctx: &egui::Context) {
        if rustudio_core::rustudio_settings::hide_ai_features() {
            return;
        }
        self.generator_poll_events(ctx);

        // If Material Generator panel was closed while a live preview was active, clean it up!
        if !self.ui.panels_open.contains("Material Generator")
            && (self.generator.mat_live_preview.variant_ref.is_some()
                || !self.generator.mat_live_preview.saved_parts.is_empty())
        {
            self.clear_material_live_preview();
        }

        if self.generator.mesh_popover_open {
            self.mesh_gen_popover_ui(ctx);
        }
        if self.generator.tex_popover_open {
            self.texture_gen_popover_ui(ctx);
        }
    }

    fn default_popover_pos(&self, ctx: &egui::Context, width: f32) -> Pos2 {
        let vp = if self.game.viewport_rect.is_positive() && self.game.viewport_rect.width() > 300.0 {
            self.game.viewport_rect
        } else {
            ctx.content_rect()
        };
        Pos2::new(
            (vp.center().x - width * 0.5).max(vp.min.x + 12.0),
            (vp.max.y - 250.0).max(vp.min.y + 24.0),
        )
    }

    // ── Generate Mesh Popover (1:1 `Gen3d.Src.Components.MeshGenPanel`) ──

    fn mesh_gen_popover_ui(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !self.generator.mesh_busy {
            self.generator.mesh_popover_open = false;
            return;
        }
        if self.generator.mesh_busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }

        let pop_w = 380.0;
        let default_pos = self.default_popover_pos(ctx, pop_w);
        let pos = *self.generator.mesh_popover_pos.get_or_insert(default_pos);
        let signed_in = self.generator_session().is_some();

        // Decode reference image thumbnail if needed
        if let Some(ref mut img) = self.generator.mesh_image {
            if img.texture.is_none() {
                img.texture = gen_tools::decode_preview_texture(
                    ctx,
                    &format!("mesh-pop-ref-{}", img.name),
                    &img.bytes,
                    128,
                );
            }
        }

        let mut close_now = false;
        let mut pick_img = false;
        let mut clear_img = false;
        let mut trigger_gen = false;
        let mut do_revert = false;
        let mut do_keep = false;
        let mut do_regen = false;
        let mut drag_delta = Vec2::ZERO;

        egui::Area::new(egui::Id::new("studio_gen3d_mesh_popover"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(theme::panel_dark())
                    .stroke(Stroke::new(1.0, theme::divider()))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(12))
                    .shadow(Shadow {
                        offset: [0, 6],
                        blur: 18,
                        spread: 0,
                        color: Color32::from_black_alpha(150),
                    })
                    .show(ui, |ui| {
                        ui.set_width(pop_w - 24.0);

                        // ── Draggable Header Bar (`Generate mesh` + `Beta` + credits + `×`) ──
                        let (hrect, hresp) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), 24.0),
                            Sense::drag(),
                        );
                        if hresp.dragged() {
                            drag_delta = hresp.drag_delta();
                        }
                        let hp = ui.painter();
                        let icon_r = Rect::from_center_size(
                            Pos2::new(hrect.min.x + 8.0, hrect.center().y),
                            Vec2::splat(14.0),
                        );
                        ti::paint(hp, icon_r, "cube", theme::select());
                        let title_g = hp.layout_no_wrap(
                            "Generate mesh".to_string(),
                            FontId::proportional(13.0),
                            theme::text(),
                        );
                        let title_end_x = hrect.min.x + 22.0 + title_g.size().x;
                        hp.galley(
                            Pos2::new(hrect.min.x + 22.0, hrect.center().y - title_g.size().y * 0.5),
                            title_g,
                            theme::text(),
                        );
                        // Studio `Beta` pill badge
                        let beta_r = Rect::from_min_size(
                            Pos2::new(title_end_x + 6.0, hrect.center().y - 8.5),
                            Vec2::new(34.0, 17.0),
                        );
                        hp.rect_filled(
                            beta_r,
                            CornerRadius::same(4),
                            Color32::from_rgb(76, 62, 32),
                        );
                        hp.text(
                            beta_r.center(),
                            egui::Align2::CENTER_CENTER,
                            "Beta",
                            FontId::proportional(10.0),
                            Color32::from_rgb(245, 210, 130),
                        );

                        // Right-aligned credit quota + close button
                        let close_r = Rect::from_center_size(
                            Pos2::new(hrect.max.x - 10.0, hrect.center().y),
                            Vec2::splat(20.0),
                        );
                        let close_resp = ui.interact(
                            close_r,
                            ui.id().with("mesh_pop_close"),
                            Sense::click(),
                        );
                        if close_resp.hovered() {
                            hp.rect_filled(close_r, CornerRadius::same(4), theme::panel_alt());
                        }
                        ti::paint(hp, close_r.shrink(4.0), "x", theme::text_dim());
                        if close_resp.clicked() {
                            close_now = true;
                        }
                        if let Some(q) = &self.generator.quota {
                            let qtxt = format!(
                                "{}/{} credits",
                                q.free_trial_remaining, q.free_trial_daily_allowance
                            );
                            hp.text(
                                Pos2::new(close_r.min.x - 8.0, hrect.center().y),
                                egui::Align2::RIGHT_CENTER,
                                qtxt,
                                FontId::proportional(10.5),
                                theme::text_dim(),
                            );
                        }

                        ui.add_space(8.0);

                        // Error banner
                        if let Some(err) = self.generator.mesh_error.clone() {
                            Frame::new()
                                .fill(Color32::from_rgb(64, 26, 28))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(8, 6))
                                .show(ui, |ui| {
                                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                                        if ui.small_button("×").clicked() {
                                            self.generator.mesh_error = None;
                                        }
                                        ui.with_layout(Layout::top_down_justified(Align::Min), |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&err)
                                                        .size(11.0)
                                                        .color(Color32::from_rgb(255, 165, 165)),
                                                )
                                                .wrap(),
                                            );
                                        });
                                    });
                                });
                            ui.add_space(6.0);
                        }

                        // ── Completion View (`MeshGenCompletionContent`) ──
                        if let Some(comp) = &self.generator.mesh_completion {
                            Frame::new()
                                .fill(theme::panel_alt())
                                .corner_radius(CornerRadius::same(8))
                                .stroke(Stroke::new(1.0, theme::divider()))
                                .inner_margin(Margin::same(10))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Output")
                                                .size(11.5)
                                                .strong()
                                                .color(theme::text()),
                                        );
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            ui.label(
                                                RichText::new(&comp.status_label)
                                                    .size(11.0)
                                                    .color(Color32::from_rgb(130, 225, 160)),
                                            );
                                        });
                                    });
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(format!(
                                            "{} · {} tris",
                                            comp.model_name,
                                            format_tri_count(comp.max_triangles)
                                        ))
                                        .size(11.5)
                                        .color(theme::text()),
                                    );
                                    let sub = match comp.asset_id {
                                        Some(aid) => format!(
                                            "Mesh placed in the workspace · rbxassetid://{aid}"
                                        ),
                                        None => "Mesh placed in the workspace".to_string(),
                                    };
                                    ui.label(
                                        RichText::new(sub).size(10.5).color(theme::text_dim()),
                                    );
                                    if !comp.prompt.is_empty() {
                                        ui.add_space(6.0);
                                        ui.label(
                                            RichText::new("Inputs")
                                                .size(10.5)
                                                .color(theme::text_dim()),
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&comp.prompt)
                                                    .size(11.5)
                                                    .color(theme::text()),
                                            )
                                            .wrap(),
                                        );
                                    }
                                });
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                if ui
                                    .add(
                                        egui::Button::new(RichText::new("Revert").size(12.0))
                                            .fill(theme::panel_alt())
                                            .corner_radius(CornerRadius::same(5)),
                                    )
                                    .clicked()
                                {
                                    do_revert = true;
                                }
                                if ui
                                    .add(
                                        egui::Button::new(RichText::new("Regenerate").size(12.0))
                                            .fill(theme::panel_alt())
                                            .corner_radius(CornerRadius::same(5)),
                                    )
                                    .clicked()
                                {
                                    do_regen = true;
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("Keep")
                                                    .size(12.0)
                                                    .color(Color32::WHITE),
                                            )
                                            .fill(theme::select())
                                            .corner_radius(CornerRadius::same(5)),
                                        )
                                        .clicked()
                                    {
                                        do_keep = true;
                                    }
                                });
                            });
                            return;
                        }

                        // ── Running View (Elapsed timer + Cancel) ──
                        if self.generator.mesh_busy {
                            Frame::new()
                                .fill(theme::panel_alt())
                                .corner_radius(CornerRadius::same(8))
                                .stroke(Stroke::new(1.0, theme::select()))
                                .inner_margin(Margin::same(10))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        let st = if self.generator.mesh_status.is_empty() {
                                            "Generating mesh...".to_string()
                                        } else {
                                            self.generator.mesh_status.clone()
                                        };
                                        ui.label(RichText::new(st).size(12.0).color(theme::text()));
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            ui.label(
                                                RichText::new(format!(
                                                    "Elapsed {}",
                                                    format_elapsed(self.generator.mesh_started_at)
                                                ))
                                                .size(11.0)
                                                .color(theme::text_dim()),
                                            );
                                        });
                                    });
                                });
                            ui.add_space(8.0);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(
                                        egui::Button::new(RichText::new("Cancel").size(12.0))
                                            .fill(theme::panel_alt())
                                            .corner_radius(CornerRadius::same(5)),
                                    )
                                    .clicked()
                                {
                                    self.generator.cancel_mesh();
                                }
                            });
                            return;
                        }

                        // ── Prompt Composer Card (`PromptTextArea` + `ComposerMenu`) ──
                        Frame::new()
                            .fill(theme::panel_alt())
                            .corner_radius(CornerRadius::same(8))
                            .stroke(Stroke::new(1.0, theme::divider()))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                if let Some(ref img) = self.generator.mesh_image {
                                    ui.horizontal(|ui| {
                                        if let Some(ref tex) = img.texture {
                                            ui.image(egui::load::SizedTexture::new(
                                                tex.id(),
                                                Vec2::splat(32.0),
                                            ));
                                        }
                                        ui.label(
                                            RichText::new(&img.name)
                                                .size(11.0)
                                                .color(theme::text()),
                                        );
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            if ui.small_button("×").clicked() {
                                                clear_img = true;
                                            }
                                        });
                                    });
                                    ui.add_space(4.0);
                                }

                                ui.add(
                                    egui::TextEdit::multiline(&mut self.generator.mesh_prompt)
                                        .desired_rows(3)
                                        .desired_width(f32::INFINITY)
                                        .frame(Frame::NONE)
                                        .hint_text("Describe a mesh"),
                                );

                                // Studio `Name parts` sub-field when explicit segmentation selected
                                if self.generator.mesh_seg_mode == SegMode::Explicit {
                                    ui.add_space(6.0);
                                    ui.separator();
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new("Name parts")
                                            .size(11.0)
                                            .color(theme::text_dim()),
                                    );
                                    ui.add(
                                        egui::TextEdit::multiline(
                                            &mut self.generator.mesh_part_names,
                                        )
                                        .desired_rows(2)
                                        .desired_width(f32::INFINITY)
                                        .hint_text("Body\nLeft wheel\nRight wheel"),
                                    );
                                }

                                if self.generator.mesh_use_size {
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Size:")
                                                .size(11.0)
                                                .color(theme::text_dim()),
                                        );
                                        for (i, pre) in ["X:", "Y:", "Z:"].iter().enumerate() {
                                            ui.add(
                                                egui::DragValue::new(
                                                    &mut self.generator.mesh_size[i],
                                                )
                                                .prefix(*pre)
                                                .range(0.5..=200.0)
                                                .speed(0.2),
                                            );
                                        }
                                    });
                                }

                                ui.add_space(6.0);

                                // ── Studio Composer Bottom Pill Bar ──
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;

                                    // Upload image icon button
                                    let (img_r, img_resp) = ui.allocate_exact_size(
                                        Vec2::splat(24.0),
                                        Sense::click(),
                                    );
                                    ui.painter().rect_filled(
                                        img_r,
                                        CornerRadius::same(12),
                                        if img_resp.hovered() {
                                            Color32::from_gray(58)
                                        } else {
                                            theme::panel_dark()
                                        },
                                    );
                                    ti::paint(
                                        ui.painter(),
                                        img_r.shrink(5.0),
                                        "photo",
                                        theme::text_dim(),
                                    );
                                    if img_resp.on_hover_text("Upload image").clicked() {
                                        pick_img = true;
                                    }

                                    // Parts pill (`Auto` / `1 part` / `Name parts...`)
                                    let parts_lbl = match self.generator.mesh_seg_mode {
                                        SegMode::Auto => "Auto parts ▾",
                                        SegMode::None => "1 part ▾",
                                        SegMode::Explicit => "Name parts ▾",
                                    };
                                    ui.menu_button(
                                        RichText::new(parts_lbl).size(11.0),
                                        |ui| {
                                            if ui
                                                .radio_value(
                                                    &mut self.generator.mesh_seg_mode,
                                                    SegMode::Auto,
                                                    "Auto",
                                                )
                                                .clicked()
                                            {
                                                ui.close();
                                            }
                                            if ui
                                                .radio_value(
                                                    &mut self.generator.mesh_seg_mode,
                                                    SegMode::None,
                                                    "One part",
                                                )
                                                .clicked()
                                            {
                                                ui.close();
                                            }
                                            if ui
                                                .radio_value(
                                                    &mut self.generator.mesh_seg_mode,
                                                    SegMode::Explicit,
                                                    "Name parts...",
                                                )
                                                .clicked()
                                            {
                                                ui.close();
                                            }
                                        },
                                    );

                                    // Triangle budget pill
                                    let tri_lbl = format!(
                                        "{} tris ▾",
                                        format_tri_count(self.generator.mesh_max_tris)
                                    );
                                    ui.menu_button(
                                        RichText::new(tri_lbl).size(11.0),
                                        |ui| {
                                            for (val, label) in [
                                                (2_000, "2,000"),
                                                (5_000, "5,000"),
                                                (10_000, "10,000 (Default)"),
                                                (20_000, "20,000"),
                                            ] {
                                                if ui
                                                    .radio_value(
                                                        &mut self.generator.mesh_max_tris,
                                                        val,
                                                        label,
                                                    )
                                                    .clicked()
                                                {
                                                    ui.close();
                                                }
                                            }
                                        },
                                    );

                                    // `⋯` More options menu
                                    ui.menu_button(RichText::new("⋯").size(12.0), |ui| {
                                        ui.checkbox(
                                            &mut self.generator.mesh_generate_texture,
                                            "Generate PBR texture",
                                        );
                                        ui.checkbox(
                                            &mut self.generator.mesh_publish,
                                            "Publish to Roblox assets",
                                        );
                                        ui.checkbox(
                                            &mut self.generator.mesh_use_size,
                                            "Custom bounding size",
                                        );
                                        if let Some((_, sz)) =
                                            gen_tools::selected_bounding_box(self)
                                        {
                                            if ui.button("Use selection bounds").clicked() {
                                                self.generator.mesh_use_size = true;
                                                self.generator.mesh_size = [sz.x, sz.y, sz.z];
                                                ui.close();
                                            }
                                        }
                                        ui.menu_button("Schema preset", |ui| {
                                            for &(id, label) in PREDEFINED_SCHEMAS {
                                                if ui
                                                    .radio_value(
                                                        &mut self.generator.mesh_predefined_schema,
                                                        id.to_string(),
                                                        label,
                                                    )
                                                    .clicked()
                                                {
                                                    ui.close();
                                                }
                                            }
                                        });
                                        ui.separator();
                                        if ui.button("Reset options").clicked() {
                                            self.generator.mesh_max_tris = 10_000;
                                            self.generator.mesh_seg_mode = SegMode::Auto;
                                            self.generator.mesh_predefined_schema.clear();
                                            self.generator.mesh_part_names.clear();
                                            self.generator.mesh_use_size = false;
                                            self.generator.mesh_generate_texture = true;
                                            self.generator.mesh_publish = true;
                                            ui.close();
                                        }
                                    });

                                    // Primary `Generate` CTA on right
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        let can_gen = signed_in
                                            && (!self.generator.mesh_prompt.trim().is_empty()
                                                || self.generator.mesh_image.is_some());
                                        if ui
                                            .add_enabled(
                                                can_gen,
                                                egui::Button::new(
                                                    RichText::new("Generate")
                                                        .size(12.0)
                                                        .color(Color32::WHITE),
                                                )
                                                .fill(theme::select())
                                                .corner_radius(CornerRadius::same(5)),
                                            )
                                            .clicked()
                                        {
                                            trigger_gen = true;
                                        }
                                    });
                                });
                            });
                    });
            });

        if drag_delta != Vec2::ZERO {
            if let Some(p) = &mut self.generator.mesh_popover_pos {
                *p += drag_delta;
            }
        }
        if pick_img {
            self.generator_pick_reference_image(GeneratorTab::Mesh);
        }
        if clear_img {
            self.generator.mesh_image = None;
        }
        if close_now {
            self.generator.mesh_popover_open = false;
        }
        if do_revert {
            if let Some(comp) = self.generator.mesh_completion.take() {
                if let Some(r) = comp.root_ref {
                    if self.game.doc.dom.get_by_ref(r).is_some() {
                        self.game.doc.dom.destroy(r);
                        self.game.doc.selection.retain(|&s| s != r);
                        self.game.doc.place_revision =
                            self.game.doc.place_revision.wrapping_add(1);
                    }
                }
            }
        }
        if do_keep {
            self.generator.mesh_completion = None;
        }
        if do_regen {
            if let Some(comp) = self.generator.mesh_completion.take() {
                if let Some(r) = comp.root_ref {
                    if self.game.doc.dom.get_by_ref(r).is_some() {
                        self.game.doc.dom.destroy(r);
                        self.game.doc.selection.retain(|&s| s != r);
                        self.game.doc.place_revision =
                            self.game.doc.place_revision.wrapping_add(1);
                    }
                }
            }
            trigger_gen = true;
        }
        if trigger_gen {
            self.start_mesh_gen_job(ctx);
        }
    }

    fn start_mesh_gen_job(&mut self, ctx: &egui::Context) {
        let Some(session) = self.generator_session() else {
            self.generator.mesh_error = Some("Sign in to your Roblox account first.".into());
            return;
        };
        let prompt = self.generator.mesh_prompt.trim().to_string();
        let image = self.generator.mesh_image.as_ref().map(|i| ImageInput {
            mime_type: i.mime_type.clone(),
            bytes: i.bytes.clone(),
        });
        let schema_definition: Vec<String> = if self.generator.mesh_seg_mode == SegMode::Explicit {
            self.generator
                .mesh_part_names
                .split(|c| c == ',' || c == '\n')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .take(8)
                .collect()
        } else {
            Vec::new()
        };
        let predefined_schema = match self.generator.mesh_seg_mode {
            SegMode::None => Some("Body1".to_string()),
            SegMode::Auto if !self.generator.mesh_predefined_schema.is_empty() => {
                Some(self.generator.mesh_predefined_schema.clone())
            }
            _ => None,
        };
        let target_box = gen_tools::selected_bounding_box(self);
        let suggested_size = if self.generator.mesh_use_size {
            Some(SuggestedSize {
                x: self.generator.mesh_size[0],
                y: self.generator.mesh_size[1],
                z: self.generator.mesh_size[2],
            })
        } else {
            target_box.map(|(_, sz)| SuggestedSize {
                x: sz.x,
                y: sz.y,
                z: sz.z,
            })
        };
        let max_triangles = self.generator.mesh_max_tris.clamp(12, 20_000);
        let publish = self.generator.mesh_publish;
        let req = ModelGenRequest {
            text_prompt: prompt.clone(),
            style_hint: None,
            predefined_schema,
            schema_definition,
            suggested_size,
            max_triangle_count: Some(max_triangles),
            should_generate_texture: self.generator.mesh_generate_texture,
            image,
            context: self.generator_context(),
        };

        let cancel = Arc::new(AtomicBool::new(false));
        self.generator.mesh_cancel = Some(Arc::clone(&cancel));
        self.generator.mesh_busy = true;
        self.generator.mesh_started_at = Some(Instant::now());
        self.generator.mesh_status = "Generating mesh...".into();
        self.generator.mesh_error = None;
        self.generator.mesh_completion = None;

        let tx = self.generator.evt_tx.clone();
        let c = ctx.clone();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let s = session.downloader();
            std::thread::spawn(move || {
                let res = rustudio_account::generation::generate_model(
                    &s,
                    &req,
                    publish,
                    &cancel,
                    |msg| {
                        let _ = tx.send(GenPanelEvt::MeshProgress(msg.to_string()));
                        c.request_repaint();
                    },
                )
                .map_err(|e| e.to_string());
                let _ = tx.send(GenPanelEvt::MeshDone {
                    prompt,
                    max_triangles,
                    target_box,
                    result: res,
                });
                c.request_repaint();
            });
        }
        #[cfg(target_arch = "wasm32")]
        {
            let s = session.downloader();
            wasm_bindgen_futures::spawn_local(async move {
                let res = rustudio_account::generation::generate_model_async(
                    &s,
                    &req,
                    publish,
                    &cancel,
                    |msg| {
                        let _ = tx.send(GenPanelEvt::MeshProgress(msg.to_string()));
                        c.request_repaint();
                    },
                )
                .await
                .map_err(|e| e.to_string());
                let _ = tx.send(GenPanelEvt::MeshDone {
                    prompt,
                    max_triangles,
                    target_box,
                    result: res,
                });
                c.request_repaint();
            });
        }
    }

    // ── Generate Texture Popover (1:1 `Gen3d.Src.Components.TextureGenPanel`) ──

    fn collect_texture_targets(&self) -> (usize, Vec<Ref>) {
        let sel_count = self.game.doc.selection.len();
        let mut valid = Vec::new();
        for &r in &self.game.doc.selection {
            if let Some(cls) = self.game.doc.class_of(r) {
                if cls == "MeshPart" || doc::is_a(&cls, "BasePart") && cls != "Terrain" {
                    valid.push(r);
                } else if cls == "Model" {
                    // Check if Model contains any MeshPart / BasePart
                    for desc in self.game.doc.dom.descendants_of(r) {
                        if desc.class == "MeshPart" {
                            valid.push(desc.referent());
                            break;
                        }
                    }
                }
            }
        }
        (sel_count, valid)
    }

    fn texture_gen_popover_ui(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !self.generator.tex_busy {
            self.generator.tex_popover_open = false;
            return;
        }
        if self.generator.tex_busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }

        let pop_w = 380.0;
        let default_pos = self.default_popover_pos(ctx, pop_w);
        let pos = *self.generator.tex_popover_pos.get_or_insert(default_pos);
        let signed_in = self.generator_session().is_some();

        if let Some(ref mut img) = self.generator.tex_image {
            if img.texture.is_none() {
                img.texture = gen_tools::decode_preview_texture(
                    ctx,
                    &format!("tex-pop-ref-{}", img.name),
                    &img.bytes,
                    128,
                );
            }
        }

        let (sel_count, valid_targets) = self.collect_texture_targets();
        let primary_target = valid_targets.first().copied();
        let primary_name = primary_target
            .and_then(|r| self.game.doc.dom.get_by_ref(r))
            .map(|i| i.name.clone())
            .unwrap_or_default();

        let mut close_now = false;
        let mut pick_img = false;
        let mut clear_img = false;
        let mut trigger_gen = false;
        let mut do_revert = false;
        let mut do_keep = false;
        let mut do_upgrade_quality = false;
        let mut drag_delta = Vec2::ZERO;

        egui::Area::new(egui::Id::new("studio_gen3d_texture_popover"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(theme::panel_dark())
                    .stroke(Stroke::new(1.0, theme::divider()))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(12))
                    .shadow(Shadow {
                        offset: [0, 6],
                        blur: 18,
                        spread: 0,
                        color: Color32::from_black_alpha(150),
                    })
                    .show(ui, |ui| {
                        ui.set_width(pop_w - 24.0);

                        // ── Draggable Header Bar (`Generate Texture` + `Beta` + `×`) ──
                        let (hrect, hresp) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), 24.0),
                            Sense::drag(),
                        );
                        if hresp.dragged() {
                            drag_delta = hresp.drag_delta();
                        }
                        let hp = ui.painter();
                        let icon_r = Rect::from_center_size(
                            Pos2::new(hrect.min.x + 8.0, hrect.center().y),
                            Vec2::splat(14.0),
                        );
                        ti::paint(hp, icon_r, "photo", theme::select());
                        let title_g = hp.layout_no_wrap(
                            "Generate Texture".to_string(),
                            FontId::proportional(13.0),
                            theme::text(),
                        );
                        let title_end_x = hrect.min.x + 22.0 + title_g.size().x;
                        hp.galley(
                            Pos2::new(hrect.min.x + 22.0, hrect.center().y - title_g.size().y * 0.5),
                            title_g,
                            theme::text(),
                        );
                        let beta_r = Rect::from_min_size(
                            Pos2::new(title_end_x + 6.0, hrect.center().y - 8.5),
                            Vec2::new(34.0, 17.0),
                        );
                        hp.rect_filled(
                            beta_r,
                            CornerRadius::same(4),
                            Color32::from_rgb(76, 62, 32),
                        );
                        hp.text(
                            beta_r.center(),
                            egui::Align2::CENTER_CENTER,
                            "Beta",
                            FontId::proportional(10.0),
                            Color32::from_rgb(245, 210, 130),
                        );

                        let close_r = Rect::from_center_size(
                            Pos2::new(hrect.max.x - 10.0, hrect.center().y),
                            Vec2::splat(20.0),
                        );
                        let close_resp = ui.interact(
                            close_r,
                            ui.id().with("tex_pop_close"),
                            Sense::click(),
                        );
                        if close_resp.hovered() {
                            hp.rect_filled(close_r, CornerRadius::same(4), theme::panel_alt());
                        }
                        ti::paint(hp, close_r.shrink(4.0), "x", theme::text_dim());
                        if close_resp.clicked() {
                            close_now = true;
                        }

                        ui.add_space(8.0);

                        if let Some(err) = self.generator.tex_error.clone() {
                            Frame::new()
                                .fill(Color32::from_rgb(64, 26, 28))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(8, 6))
                                .show(ui, |ui| {
                                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                                        if ui.small_button("×").clicked() {
                                            self.generator.tex_error = None;
                                        }
                                        ui.with_layout(Layout::top_down_justified(Align::Min), |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&err)
                                                        .size(11.0)
                                                        .color(Color32::from_rgb(255, 165, 165)),
                                                )
                                                .wrap(),
                                            );
                                        });
                                    });
                                });
                            ui.add_space(6.0);
                        }

                        // ── Completion View (`Re-texturing complete` + Revert / Upgrade / Keep) ──
                        if let Some(comp) = &self.generator.tex_completion {
                            Frame::new()
                                .fill(theme::panel_alt())
                                .corner_radius(CornerRadius::same(8))
                                .stroke(Stroke::new(1.0, theme::divider()))
                                .inner_margin(Margin::same(10))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new("Re-texturing complete")
                                            .size(12.0)
                                            .strong()
                                            .color(Color32::from_rgb(130, 225, 160)),
                                    );
                                    ui.add_space(3.0);
                                    ui.label(
                                        RichText::new(format!("Target: {}", comp.target_name))
                                            .size(11.0)
                                            .color(theme::text_dim()),
                                    );
                                });
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                if ui
                                    .add(
                                        egui::Button::new(RichText::new("Revert").size(12.0))
                                            .fill(theme::panel_alt())
                                            .corner_radius(CornerRadius::same(5)),
                                    )
                                    .clicked()
                                {
                                    do_revert = true;
                                }
                                if comp.used_fast {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("Upgrade with Quality").size(11.5),
                                            )
                                            .fill(theme::panel_alt())
                                            .corner_radius(CornerRadius::same(5)),
                                        )
                                        .clicked()
                                    {
                                        do_upgrade_quality = true;
                                    }
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("Keep")
                                                    .size(12.0)
                                                    .color(Color32::WHITE),
                                            )
                                            .fill(theme::select())
                                            .corner_radius(CornerRadius::same(5)),
                                        )
                                        .clicked()
                                    {
                                        do_keep = true;
                                    }
                                });
                            });
                            return;
                        }

                        // ── Running View ──
                        if self.generator.tex_busy {
                            Frame::new()
                                .fill(theme::panel_alt())
                                .corner_radius(CornerRadius::same(8))
                                .stroke(Stroke::new(1.0, theme::select()))
                                .inner_margin(Margin::same(10))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        let st = if self.generator.tex_status.is_empty() {
                                            format!("Re-texturing: {primary_name}")
                                        } else {
                                            self.generator.tex_status.clone()
                                        };
                                        ui.label(RichText::new(st).size(12.0).color(theme::text()));
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            ui.label(
                                                RichText::new(format_elapsed(
                                                    self.generator.tex_started_at,
                                                ))
                                                .size(11.0)
                                                .color(theme::text_dim()),
                                            );
                                        });
                                    });
                                });
                            ui.add_space(8.0);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(
                                        egui::Button::new(RichText::new("Cancel").size(12.0))
                                            .fill(theme::panel_alt())
                                            .corner_radius(CornerRadius::same(5)),
                                    )
                                    .clicked()
                                {
                                    self.generator.cancel_texture();
                                }
                            });
                            return;
                        }

                        // ── Studio Empty / Unsupported Selection States ──
                        if sel_count == 0 {
                            Frame::new()
                                .fill(theme::panel_alt())
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::same(12))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new("Nothing selected")
                                            .size(12.5)
                                            .strong()
                                            .color(theme::text()),
                                    );
                                    ui.add_space(3.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(
                                                "Select a mesh or model in the viewport to get started.",
                                            )
                                            .size(11.5)
                                            .color(theme::text_dim()),
                                        )
                                        .wrap(),
                                    );
                                });
                            return;
                        }
                        if valid_targets.is_empty() {
                            Frame::new()
                                .fill(theme::panel_alt())
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::same(12))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new("Unsupported selection")
                                            .size(12.5)
                                            .strong()
                                            .color(theme::text()),
                                    );
                                    ui.add_space(3.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(
                                                "Select a MeshPart or a Model that contains meshes to generate a texture.",
                                            )
                                            .size(11.5)
                                            .color(theme::text_dim()),
                                        )
                                        .wrap(),
                                    );
                                });
                            return;
                        }

                        if valid_targets.len() > 1 {
                            ui.label(
                                RichText::new(format!(
                                    "Textures all {} selected objects from a single prompt.",
                                    valid_targets.len()
                                ))
                                .size(11.0)
                                .color(theme::text_dim()),
                            );
                            ui.add_space(4.0);
                        }

                        // ── Studio TextureGen Prompt Form ──
                        Frame::new()
                            .fill(theme::panel_alt())
                            .corner_radius(CornerRadius::same(8))
                            .stroke(Stroke::new(1.0, theme::divider()))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                let has_img = self.generator.tex_image.is_some();
                                if let Some(ref img) = self.generator.tex_image {
                                    ui.horizontal(|ui| {
                                        if let Some(ref tex) = img.texture {
                                            ui.image(egui::load::SizedTexture::new(
                                                tex.id(),
                                                Vec2::splat(32.0),
                                            ));
                                        }
                                        ui.vertical(|ui| {
                                            ui.label(
                                                RichText::new("Image")
                                                    .size(10.5)
                                                    .color(theme::text_dim()),
                                            );
                                            ui.label(
                                                RichText::new(&img.name)
                                                    .size(11.0)
                                                    .color(theme::text()),
                                            );
                                        });
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            if ui.small_button("×").clicked() {
                                                clear_img = true;
                                            }
                                        });
                                    });
                                    ui.add_space(4.0);
                                }

                                let hint = if has_img {
                                    "Prompt is ignored when an image is attached"
                                } else {
                                    "Describe the texture you want to create"
                                };
                                ui.add_enabled(
                                    !has_img,
                                    egui::TextEdit::multiline(&mut self.generator.tex_prompt)
                                        .desired_rows(3)
                                        .desired_width(f32::INFINITY)
                                        .frame(Frame::NONE)
                                        .hint_text(hint),
                                );

                                ui.add_space(6.0);

                                // ── Studio Composer Bottom Row: Image + Model pill + `⋯` + Generate ──
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;

                                    // Upload image icon button
                                    let (img_r, img_resp) = ui.allocate_exact_size(
                                        Vec2::splat(24.0),
                                        Sense::click(),
                                    );
                                    ui.painter().rect_filled(
                                        img_r,
                                        CornerRadius::same(12),
                                        if img_resp.hovered() {
                                            Color32::from_gray(58)
                                        } else {
                                            theme::panel_dark()
                                        },
                                    );
                                    ti::paint(
                                        ui.painter(),
                                        img_r.shrink(5.0),
                                        "photo",
                                        theme::text_dim(),
                                    );
                                    if img_resp.on_hover_text("Upload image").clicked() {
                                        pick_img = true;
                                    }

                                    // Studio Model selector pill (`Fast` vs `Quality`)
                                    let model_lbl = if self.generator.tex_fast_model {
                                        "Fast ▾"
                                    } else {
                                        "Quality ▾"
                                    };
                                    ui.menu_button(
                                        RichText::new(model_lbl).size(11.0),
                                        |ui| {
                                            ui.set_min_width(230.0);
                                            ui.label(
                                                RichText::new("Model")
                                                    .size(10.5)
                                                    .color(theme::text_dim()),
                                            );
                                            ui.add_space(2.0);
                                            if ui
                                                .selectable_label(
                                                    self.generator.tex_fast_model,
                                                    RichText::new("Fast (1K diffuse map, 30 sec)")
                                                        .strong(),
                                                )
                                                .clicked()
                                            {
                                                self.generator.tex_fast_model = true;
                                                ui.close();
                                            }
                                            ui.label(
                                                RichText::new(
                                                    "  Quick flat texture. Great for trying ideas.",
                                                )
                                                .size(10.5)
                                                .color(theme::text_dim()),
                                            );
                                            ui.add_space(4.0);
                                            if ui
                                                .selectable_label(
                                                    !self.generator.tex_fast_model,
                                                    RichText::new("Quality (4K, PBR, minutes)")
                                                        .strong(),
                                                )
                                                .clicked()
                                            {
                                                self.generator.tex_fast_model = false;
                                                ui.close();
                                            }
                                            ui.label(
                                                RichText::new(
                                                    "  Detailed realistic texture. Great for final assets.",
                                                )
                                                .size(10.5)
                                                .color(theme::text_dim()),
                                            );
                                        },
                                    );

                                    // `⋯` More options menu (exact Studio TextureGen menu items!)
                                    ui.menu_button(RichText::new("⋯").size(12.0), |ui| {
                                        let view_str = match self.generator.tex_view_mode {
                                            TextureViewMode::Automatic => "Automatic",
                                            TextureViewMode::Manual => "Manual",
                                        };
                                        ui.menu_button(format!("View: {view_str}"), |ui| {
                                            if ui
                                                .radio_value(
                                                    &mut self.generator.tex_view_mode,
                                                    TextureViewMode::Automatic,
                                                    "Automatic",
                                                )
                                                .clicked()
                                            {
                                                ui.close();
                                            }
                                            let manual_lbl = if self.generator.tex_fast_model {
                                                "Manual"
                                            } else {
                                                "Manual (Fast only)"
                                            };
                                            if ui
                                                .add_enabled(
                                                    self.generator.tex_fast_model,
                                                    egui::RadioButton::new(
                                                        self.generator.tex_view_mode
                                                            == TextureViewMode::Manual,
                                                        manual_lbl,
                                                    ),
                                                )
                                                .clicked()
                                            {
                                                self.generator.tex_view_mode =
                                                    TextureViewMode::Manual;
                                                ui.close();
                                            }
                                        });
                                        let uv_val = if self.generator.tex_keep_existing_uv {
                                            "Yes"
                                        } else {
                                            "No"
                                        };
                                        if ui
                                            .button(format!("Keep existing UVs: {uv_val}"))
                                            .clicked()
                                        {
                                            self.generator.tex_keep_existing_uv =
                                                !self.generator.tex_keep_existing_uv;
                                            ui.close();
                                        }
                                        ui.separator();
                                        if ui.button("Clear prompt").clicked() {
                                            self.generator.tex_prompt.clear();
                                            ui.close();
                                        }
                                        if has_img && ui.button("Remove image").clicked() {
                                            clear_img = true;
                                            ui.close();
                                        }
                                    });

                                    // Primary `Generate` CTA on right
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        let can_gen = signed_in
                                            && primary_target.is_some()
                                            && (!self.generator.tex_prompt.trim().is_empty()
                                                || has_img);
                                        if ui
                                            .add_enabled(
                                                can_gen,
                                                egui::Button::new(
                                                    RichText::new("Generate")
                                                        .size(12.0)
                                                        .color(Color32::WHITE),
                                                )
                                                .fill(theme::select())
                                                .corner_radius(CornerRadius::same(5)),
                                            )
                                            .clicked()
                                        {
                                            trigger_gen = true;
                                        }
                                    });
                                });
                            });
                    });
            });

        if drag_delta != Vec2::ZERO {
            if let Some(p) = &mut self.generator.tex_popover_pos {
                *p += drag_delta;
            }
        }
        if pick_img {
            self.generator_pick_reference_image(GeneratorTab::Texture);
        }
        if clear_img {
            self.generator.tex_image = None;
        }
        if close_now {
            self.generator.tex_popover_open = false;
        }
        if do_revert {
            if let Some(comp) = self.generator.tex_completion.take() {
                self.revert_texture_snapshot(comp.snapshot);
            }
        }
        if do_keep {
            self.generator.tex_completion = None;
        }
        if do_upgrade_quality {
            if let Some(comp) = self.generator.tex_completion.take() {
                self.generator.tex_fast_model = false;
                self.generator.tex_prompt = comp.prompt;
                self.start_texture_gen_job(ctx, comp.target_ref, comp.target_name);
            }
        }
        if trigger_gen {
            if let Some(target_ref) = primary_target {
                self.start_texture_gen_job(ctx, target_ref, primary_name);
            }
        }
    }

    fn start_texture_gen_job(&mut self, ctx: &egui::Context, target_ref: Ref, target_name: String) {
        let Some(session) = self.generator_session() else {
            self.generator.tex_error = Some("Sign in to your Roblox account first.".into());
            return;
        };
        let prompt = self.generator.tex_prompt.trim().to_string();
        let used_fast = self.generator.tex_fast_model;
        let model_id = if used_fast {
            "rbx-texture-1".to_string()
        } else {
            "rbx-texture-2".to_string()
        };

        let (glb_bytes, asset_id) = match gen_tools::extract_target_mesh_for_texture(self, None) {
            Ok((_, glb, aid, _)) => (glb, aid),
            Err(_) => {
                let glb = crate::mesh_export::export_selection_glb_bytes(
                    &self.game.doc,
                    &[target_ref],
                    &target_name,
                )
                .ok()
                .map(|(_, bytes)| bytes);
                if glb.is_none() {
                    self.generator.tex_error =
                        Some("Could not export target mesh as GLB.".to_string());
                    return;
                }
                (glb, None)
            }
        };

        let image = self.generator.tex_image.as_ref().map(|i| ImageInput {
            mime_type: i.mime_type.clone(),
            bytes: i.bytes.clone(),
        });
        let req = TextureGenRequest {
            text_prompt: prompt.clone(),
            glb_bytes,
            asset_id,
            image,
            model: Some(model_id),
            context: self.generator_context(),
        };

        let cancel = Arc::new(AtomicBool::new(false));
        self.generator.tex_cancel = Some(Arc::clone(&cancel));
        self.generator.tex_busy = true;
        self.generator.tex_started_at = Some(Instant::now());
        self.generator.tex_status = format!("Re-texturing: {target_name}");
        self.generator.tex_error = None;
        self.generator.tex_completion = None;

        let tx = self.generator.evt_tx.clone();
        let c = ctx.clone();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let s = session.downloader();
            std::thread::spawn(move || {
                let res = rustudio_account::generation::generate_texture(
                    &s,
                    &req,
                    true,
                    &cancel,
                    |msg| {
                        let _ = tx.send(GenPanelEvt::TexProgress(msg.to_string()));
                        c.request_repaint();
                    },
                )
                .map_err(|e| e.to_string());
                let _ = tx.send(GenPanelEvt::TexDone {
                    target_ref,
                    target_name,
                    prompt,
                    used_fast,
                    result: res,
                });
                c.request_repaint();
            });
        }
        #[cfg(target_arch = "wasm32")]
        {
            let s = session.downloader();
            wasm_bindgen_futures::spawn_local(async move {
                let res = rustudio_account::generation::generate_texture_async(
                    &s,
                    &req,
                    true,
                    &cancel,
                    |msg| {
                        let _ = tx.send(GenPanelEvt::TexProgress(msg.to_string()));
                        c.request_repaint();
                    },
                )
                .await
                .map_err(|e| e.to_string());
                let _ = tx.send(GenPanelEvt::TexDone {
                    target_ref,
                    target_name,
                    prompt,
                    used_fast,
                    result: res,
                });
                c.request_repaint();
            });
        }
    }
}
