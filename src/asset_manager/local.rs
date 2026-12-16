//! Local files and explicit ID fallbacks. Never feed them to the inventory,
//! delivery or permission APIs. Only a confirmed selection enters the pool.
use super::{natural_cmp, Action, AssetKind, AssetManager, Scope, SortBy, SortDir, ViewMode};
use crate::app::{Editor, Tab};
use egui::{Color32, Rect, Vec2};
use rustudio_account::{cloud::UploadedAsset, CloudApi, Endpoints};
use rustudio_core::{
    doc::Document,
    local_assets::{self, Kind, LocalAsset, NativeMesh, Upload},
};
use rustudio_engine::theme;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::mpsc::{channel, Receiver, TryRecvError},
};

// Save As can change the base of every relative path without editing a property.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    document: u64,
    revision: u64,
    folder: Option<PathBuf>,
}

impl Stamp {
    fn matches(&self, doc: &Document) -> bool {
        self.document == doc.id
            && self.revision == doc.place_revision
            && self.folder.as_deref() == doc.path.as_deref().and_then(|p| p.parent())
    }
}

#[derive(Default)]
pub(super) struct Local {
    pub(super) stamp: Option<Stamp>,
    pub(super) rows: Vec<LocalAsset>,
    pub(super) filters: Vec<&'static str>,
    pub(super) sort_by: SortBy,
    pub(super) sort_dir: SortDir,
    focused: Option<usize>,
    selected: HashSet<usize>,
    anchor: Option<usize>,
    playing: bool,
    batch: Option<Batch>,
    // Preserve confirmed IDs for Undo and delayed Decal resolution within this session.
    known: HashMap<(Option<u64>, Kind, String), Published>,
    errors: HashMap<String, String>,
    pub(super) thumbnails: HashMap<String, Option<egui::TextureHandle>>,
}

/// Retain the parent receipt even when the child is still processing.
#[derive(Clone, Copy)]
struct Published {
    asset_id: u64,
    target: Option<u64>,
    native_mesh: Option<NativeMesh>,
}

impl Published {
    fn new(kind: Kind, created: UploadedAsset, file: &Upload) -> Self {
        let target = match kind {
            Kind::Image => created.image_asset_id,
            Kind::Mesh => None,
            Kind::Audio => Some(created.asset_id),
        };
        Self {
            asset_id: created.asset_id,
            target,
            native_mesh: file.native_mesh(),
        }
    }

    fn resolve_mesh(&mut self, bytes: &[u8]) {
        self.target = match self.native_mesh {
            Some(original) => original.matches(bytes).then_some(self.asset_id),
            None => local_assets::model_mesh_id(bytes, self.asset_id),
        };
    }
}

fn create_error(file: &Upload, error: String) -> String {
    if file.native_mesh().is_some() {
        format!("{error} Roblox only supports Mesh re-uploads of original Asset Delivery files. The local mesh is unchanged.")
    } else {
        error
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn publish(
    api: &CloudApi,
    row: &LocalAsset,
    group: Option<u64>,
    prior: Option<Published>,
) -> Result<Published, String> {
    let kind = row.kind.clone()?;
    if !row.current() {
        return Err("File changed. Refresh Local Assets and review it again.".into());
    }
    let mut result = match prior {
        Some(saved) => saved,
        None => {
            let file = Upload::prepare(row, crate::mesh_export::local_mesh_glb)?;
            let created = api
                .upload_asset_ex_once(&file.request(&row.name, group))
                .map_err(|e| create_error(&file, e.0))?;
            Published::new(kind, created, &file)
        }
    };
    if result.target.is_none() {
        let id = result.asset_id;
        if kind == Kind::Mesh {
            if let Ok((bytes, _)) = api.download(id, None) {
                result.resolve_mesh(&bytes);
            }
        } else if kind == Kind::Image && prior.is_some() {
            result.target = api.resolve_decal_image_id(id);
        }
    }
    Ok(result)
}

struct Batch {
    stamp: Stamp,
    account: u64,
    group: Option<u64>,
    items: Vec<LocalAsset>,
    confirmed: bool,
    next: usize,
    pending: Option<Receiver<Result<Published, String>>>,
    resolved: Vec<(usize, u64)>,
}

impl Local {
    pub(super) fn account_changed(&mut self) {
        self.focused = None;
        self.anchor = None;
        self.known.clear();
        self.errors.clear();
        self.selected.clear();
    }

    pub(super) fn refresh(&mut self, doc: &Document, playing: bool) {
        self.playing = playing;
        if playing || self.stamp.as_ref().is_some_and(|s| s.matches(doc)) {
            return;
        }
        let folder = doc.path.as_deref().and_then(|p| p.parent());
        self.rows = local_assets::scan_in(&doc.save_snapshot_async(), folder);
        self.stamp = Some(Stamp {
            document: doc.id,
            revision: doc.place_revision,
            folder: folder.map(PathBuf::from),
        });
        self.selected.clear();
        self.focused = None;
        self.anchor = None;
        let keys: HashSet<_> = self.rows.iter().map(LocalAsset::key).collect();
        self.thumbnails.retain(|k, _| keys.contains(k.as_str()));
        self.errors.retain(|k, _| keys.contains(k.as_str()));
    }

    pub(super) fn status(&self, count: usize, signed_in: bool) -> String {
        if let Some(b) = self.batch.as_ref().filter(|b| b.confirmed) {
            return format!("Uploading {} of {}…", b.next + 1, b.items.len());
        }
        if self.playing {
            return "Stop Play to manage local assets.".into();
        }
        if !signed_in {
            return format!("{count} local  ·  Sign in to upload");
        }
        format!("{} selected  ·  {count} shown", self.selected.len())
    }

    pub(super) fn draw_filters(&mut self, ui: &mut egui::Ui) {
        for kind in ["Image", "Audio", "Mesh", "Other"] {
            let count = self.rows.iter().filter(|row| label(row) == kind).count();
            let mut on = self.filters.contains(&kind);
            if ui.checkbox(&mut on, format!("{kind} ({count})")).changed() {
                if on {
                    self.filters.push(kind);
                } else {
                    self.filters.retain(|k| *k != kind);
                }
            }
        }
    }

    fn visible(&mut self, query: &str) -> Vec<usize> {
        let mut visible: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                (self.filters.is_empty() || self.filters.contains(&label(r)))
                    && (query.is_empty()
                        || r.name.to_lowercase().contains(query)
                        || label(r).to_lowercase().contains(query)
                        || r.source.to_lowercase().contains(query))
            })
            .map(|(i, _)| i)
            .collect();
        // Only the source indices are ordered at this point. Once sorted, Shift
        // selection must use positions in the visible grid/list instead.
        self.selected.retain(|i| visible.binary_search(i).is_ok());
        self.focused = self.focused.filter(|i| visible.binary_search(i).is_ok());
        self.anchor = self.anchor.filter(|i| visible.binary_search(i).is_ok());
        visible.sort_by(|&a, &b| {
            let (a, b) = (&self.rows[a], &self.rows[b]);
            let ord = match self.sort_by {
                SortBy::AssetType => label(a).cmp(label(b)),
                SortBy::Uses => a.usages.len().cmp(&b.usages.len()),
                _ => std::cmp::Ordering::Equal,
            }
            .then_with(|| natural_cmp(&a.name, &b.name));
            if self.sort_dir == SortDir::Desc {
                ord.reverse()
            } else {
                ord
            }
        });
        visible
    }

    fn select(&mut self, index: usize, visible: &[usize], range: bool, toggle: bool) {
        self.focused = Some(index);
        if range {
            let position = |i| visible.iter().position(|&item| item == i);
            if let (Some(a), Some(b)) = (self.anchor.and_then(position), position(index)) {
                self.selected = visible[a.min(b)..=a.max(b)]
                    .iter()
                    .copied()
                    .filter(|&i| self.rows[i].kind.is_ok())
                    .collect();
                return;
            }
        }
        if !toggle {
            self.selected.clear();
        }
        if self.rows[index].kind.is_ok() && !self.selected.insert(index) {
            self.selected.remove(&index);
        }
        self.anchor = Some(index);
    }

    fn review(&mut self, indices: &[usize], account: u64) {
        let Some(stamp) = self.stamp.clone() else { return };
        if self.playing || self.batch.is_some() || account == 0 {
            return;
        }
        let items: Vec<_> = indices
            .iter()
            .filter_map(|&i| self.rows.get(i))
            .filter(|r| r.kind.is_ok())
            .cloned()
            .collect();
        if !items.is_empty() {
            self.batch = Some(Batch {
                stamp,
                account,
                group: None,
                items,
                confirmed: false,
                next: 0,
                pending: None,
                resolved: vec![],
            });
        }
    }
}

impl Editor {
    pub(crate) fn open_local_assets(&mut self) {
        self.asset_manager.navigate(Scope::Local);
        self.asset_manager.query.clear();
        if rustudio_core::rustudio_settings::mobile_ui() {
            self.mobile_open_drawer(crate::mobile_ui::MobileDrawer::Assets);
        } else {
            self.ui.panel_requests.push((Tab::AssetManager, Some(true)));
        }
    }

    pub(super) fn local_upload_tick(&mut self, ctx: &egui::Context) {
        let Some(mut batch) = self.asset_manager.local.batch.take() else {
            return;
        };
        let current = self.game.account.user_id() == Some(batch.account)
            && self.asset_manager.user_id == batch.account
            && !self.game.is_playing()
            && batch.stamp.matches(&self.game.doc);
        let manager = &mut self.asset_manager;
        let local = &mut manager.local;
        if !batch.confirmed {
            if !current {
                self.warn("The place or account changed. Select local assets again.");
                return;
            }
            let groups = manager
                .groups
                .as_ref()
                .and_then(|g| g.as_ref().ok())
                .map(Vec::as_slice)
                .unwrap_or_default();
            let modal = egui::Modal::new(egui::Id::new("local_asset_upload")).show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 52.0).clamp(236.0, 405.0));
                ui.heading("Upload local assets");
                ui.label(format!("Signed in as {} ({})", manager.user_name, batch.account));
                let dest = groups.iter().find(|g| Some(g.0) == batch.group)
                    .map(|(id, name)| format!("{name} ({id})")).unwrap_or("My Inventory".into());
                ui.horizontal(|ui| {
                    ui.label("Owner");
                    egui::ComboBox::from_id_salt("local_owner").selected_text(dest).show_ui(ui, |ui| {
                        ui.selectable_value(&mut batch.group, None, "My Inventory");
                        for (id, name) in groups {
                            ui.selectable_value(&mut batch.group, Some(*id), format!("{name} ({id})"));
                        }
                    });
                });
                ui.separator();
                egui::ScrollArea::vertical().max_height(ctx.content_rect().height() * 0.32)
                    .show_rows(ui, 20., batch.items.len(), |ui, range| {
                        for row in &batch.items[range] {
                            let known = row.kind.as_ref().ok().and_then(|kind| local.known.get(&(batch.group, *kind, row.key().into())));
                            let action = known.map(|a| format!("Reuse #{}", a.asset_id))
                                .unwrap_or_else(|| label(row).to_owned());
                            let n = row.usages.len();
                            let uses = if n == 1 { "use" } else { "uses" };
                            ui.add(egui::Label::new(format!("{}  ·  {action}  ·  {n} {uses}", row.name)).truncate())
                                .on_hover_text(details(row));
                        }
                    });
                ui.separator();
                if batch.items.iter().any(|row| row.kind == Ok(Kind::Mesh)) {
                    ui.label("Static meshes use the mesh ID inside a Model. Skinned and multi-LOD meshes require original Roblox Asset Delivery files. Textures upload separately.");
                }
                ui.label("Successful uploads replace all matching uses in this place. Undo restores local references. It cannot delete assets on Roblox.");
                ui.label("Review experience permissions separately.");
                if batch.items.iter().any(|r| local.errors.contains_key(r.key())) {
                    ui.colored_label(theme::warn(), "Check your inventory before retrying an interrupted upload. It may already exist.");
                }
                ui.horizontal(|ui| {
                    if ui.button(format!("Upload and Replace ({})", batch.items.len())).clicked() {
                        batch.confirmed = true;
                    }
                    if ui.button("Cancel").clicked() { ui.close(); }
                });
            });
            if !batch.confirmed {
                if !modal.should_close() {
                    local.batch = Some(batch);
                }
                return;
            }
        }

        let group = batch.group;
        if let Some(rx) = &batch.pending {
            let result = match rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Disconnected) => Err("Upload outcome unknown. Check your inventory.".into()),
                Err(TryRecvError::Empty) => {
                    local.batch = Some(batch);
                    ctx.request_repaint_after(std::time::Duration::from_millis(80));
                    return;
                }
            };
            batch.pending = None;
            if manager.user_id == batch.account {
                manager.finish_local_item(&mut batch, result);
            }
            batch.next += 1;
        }
        if !current {
            self.warn("Upload stopped because the place or account changed. Check Roblox for completed uploads. No references were replaced.");
            return;
        }
        if batch.next == batch.items.len() {
            let resolved: Vec<_> = batch.resolved.iter().map(|&(i, id)| (&batch.items[i], id)).collect();
            let count = local_assets::apply(&mut self.game.doc, &resolved);
            let failed = batch.items.len() - resolved.iter().filter(|(row, _)| row.current()).count();
            if failed > 0 {
                manager.local.stamp = None;
            }
            self.info(format!("Updated {count} local references. {failed} assets remain unresolved. Review Asset Permissions before publishing."));
            return;
        }
        let Some(session) = manager.session.as_ref().filter(|s| s.profile.id == batch.account) else {
            self.warn("Sign in again before uploading.");
            return;
        };
        let api = CloudApi::new(session.downloader(), Endpoints::default(), None);
        let row = batch.items[batch.next].clone();
        let Ok(kind) = row.kind else { return };
        let prior = manager.local.known.get(&(group, kind, row.key().into())).copied();
        let (tx, rx) = channel();
        batch.pending = Some(rx);
        manager.local.batch = Some(batch);
        #[cfg(not(target_arch = "wasm32"))]
        manager.pool.spawn(move |_| {
            let _ = tx.send(publish(&api, &row, group, prior));
            None
        });
        #[cfg(target_arch = "wasm32")]
        manager.pool.spawn_web(move |_| async move {
            let result = async {
                let mut saved = match prior {
                    Some(saved) => saved,
                    None => {
                        let file = Upload::prepare(&row, crate::mesh_export::local_mesh_glb)?;
                        let created = api
                            .upload_asset_ex_once_async(&file.request(&row.name, group))
                            .await
                            .map_err(|e| create_error(&file, e.0))?;
                        Published::new(kind, created, &file)
                    }
                };
                if saved.target.is_none() {
                    let id = saved.asset_id;
                    if kind == Kind::Mesh {
                        if let Ok((bytes, _)) = api.download_place_async(id, None).await {
                            saved.resolve_mesh(&bytes);
                        }
                    } else if kind == Kind::Image && prior.is_some() {
                        saved.target = api.resolve_decal_image_id_async(id).await;
                    }
                }
                Ok(saved)
            }
            .await;
            let _ = tx.send(result);
            None
        });
        ctx.request_repaint();
    }
}

fn details(row: &LocalAsset) -> String {
    match row.path() {
        Some(path) => format!("{}\n{}", row.source, path.display()),
        None => row.source.clone(),
    }
}

// Flat-shaded local geometry only. Draw on the thumbnail worker without
// inserting temporary instances, loading sibling files or contacting Roblox.
fn mesh_preview(bytes: &[u8]) -> Option<egui::ColorImage> {
    use glam::{Quat, Vec3};
    let mesh = rustudio_core::mesh::parse(bytes).ok()?;
    let view = Quat::from_rotation_x(-0.35) * Quat::from_rotation_y(-0.55);
    let center = (mesh.min + mesh.max) * 0.5;
    let radius = mesh.positions.iter().map(|p| p.distance(center)).fold(0.0, f32::max);
    if !radius.is_finite() || radius <= 0.0 {
        return None;
    }
    const N: usize = 160;
    let mut out = egui::ColorImage::filled([N, N], Color32::TRANSPARENT);
    let mut depth = vec![f32::NEG_INFINITY; N * N];
    let light = Vec3::new(-0.45, 0.7, 0.55).normalize();
    let project = |p: Vec3| {
        let p = view * (p - center) * (0.46 * N as f32 / radius);
        Vec3::new(0.5 * N as f32 + p.x, 0.5 * N as f32 - p.y, p.z)
    };
    for tri in mesh.positions.chunks_exact(3) {
        let [a, b, c] = [project(tri[0]), project(tri[1]), project(tri[2])];
        let ab = b - a;
        let ac = c - a;
        let cross = ab.cross(ac);
        if cross.z.abs() < 1e-5 {
            continue;
        }
        let n = cross.normalize() * cross.z.signum();
        let bright = (0.42 + 0.55 * Vec3::new(n.x, -n.y, n.z).dot(light)).clamp(0.24, 1.);
        let color = Color32::from_rgb((207. * bright) as u8, (221. * bright) as u8, (246. * bright) as u8);
        let lo = a.min(b).min(c).floor().as_uvec3();
        let hi = a.max(b).max(c).ceil().as_uvec3();
        for y in lo.y as usize..(hi.y as usize).min(N) {
            for x in lo.x as usize..(hi.x as usize).min(N) {
                let p = glam::vec2(x as f32 + 0.5, y as f32 + 0.5) - a.truncate();
                let u = p.perp_dot(ac.truncate()) / cross.z;
                let v = ab.truncate().perp_dot(p) / cross.z;
                if u < 0. || v < 0. || u + v > 1. {
                    continue;
                }
                let z = a.z + u * ab.z + v * ac.z;
                let i = y * N + x;
                if z > depth[i] {
                    depth[i] = z;
                    out.pixels[i] = color;
                }
            }
        }
    }
    out.pixels.iter().any(|p| p.a() != 0).then_some(out)
}

fn thumbnail(row: &LocalAsset) -> Option<egui::ColorImage> {
    let bytes = row.bytes().ok()?;
    if row.kind == Ok(Kind::Mesh) {
        return mesh_preview(&bytes);
    }
    let img = rustudio_core::texture::decode(&bytes).ok()?;
    let raw = image::RgbaImage::from_raw(img.width, img.height, img.pixels)?;
    let small = image::DynamicImage::ImageRgba8(raw).thumbnail(180, 180).to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [small.width() as usize, small.height() as usize],
        &small,
    ))
}

impl AssetManager {
    fn finish_local_item(&mut self, batch: &mut Batch, result: Result<Published, String>) {
        let row = &batch.items[batch.next];
        let upload = match result {
            Err(error) => {
                self.log.push((true, format!("{} · {error}", row.name)));
                self.local.errors.insert(row.key().into(), error);
                return;
            }
            Ok(upload) => upload,
        };
        let Ok(source_kind) = row.kind else { return };
        let kind = match source_kind {
            Kind::Image => AssetKind::Image,
            Kind::Audio => AssetKind::Audio,
            Kind::Mesh if upload.native_mesh.is_some() => AssetKind::MeshPart,
            Kind::Mesh => AssetKind::Model,
        };
        if let Some(id) = upload.target {
            batch.resolved.push((batch.next, id));
            self.local.errors.remove(row.key());
        } else {
            let reason = if upload.native_mesh.is_some() {
                format!("Mesh #{} is unavailable or differs from the original. Kept the local mesh. Retry to check delivery without uploading again.", upload.asset_id)
            } else if source_kind == Kind::Mesh {
                format!("Model #{} has no single usable mesh ID yet. Retry to check this model again without uploading another copy.", upload.asset_id)
            } else {
                format!("Decal #{} is processing. Retry to check its image ID.", upload.asset_id)
            };
            self.local.errors.insert(row.key().into(), reason);
        }
        self.record_upload(upload.asset_id, row.name.clone(), String::new(), kind, batch.group);
        self.log
            .push((false, format!("{} · Roblox asset {}", row.name, upload.asset_id)));
        self.local
            .known
            .insert((batch.group, source_kind, row.key().into()), upload);
    }

    pub(super) fn draw_local_details(&mut self, ui: &mut egui::Ui, dctx: &super::ui::DrawCtx<'_>) {
        let local = &self.local;
        let Some(row) = local.focused.and_then(|i| local.rows.get(i)).filter(|_| !local.playing) else {
            ui.weak("Select a local asset to view its details.");
            return;
        };
        egui::ScrollArea::vertical().id_salt("local_details").show(ui, |ui| {
            ui.strong(&row.name);
            ui.weak(format!(
                "{}  ·  {} {}",
                label(row),
                row.usages.len(),
                if row.usages.len() == 1 { "use" } else { "uses" }
            ));
            if let Some(Some(texture)) = local.thumbnails.get(row.key()) {
                let size = texture.size_vec2();
                ui.vertical_centered(|ui| {
                    ui.image((texture.id(), size * (ui.available_width().min(144.) / size.max_elem())));
                });
            }
            if let Some(msg) = row.kind.as_ref().err().or_else(|| local.errors.get(row.key())) {
                ui.colored_label(theme::warn(), msg);
            }
            ui.add(egui::Label::new(details(row)).wrap().selectable(true));
            ui.separator();
            if ui.button("Select Usages").clicked() {
                self.actions.push(Action::SelectInstances(row.usages.clone()));
            }
            for &id in &row.usages {
                if ui.link((dctx.instance_name)(id)).clicked() {
                    self.actions.push(Action::SelectInstances(vec![id]));
                }
            }
        });
    }

    pub(super) fn draw_local(&mut self, ui: &mut egui::Ui, rect: Rect, footer: Rect) {
        ui.painter().rect_filled(footer, 0., theme::panel_dark());
        let mut bottom = ui.new_child(egui::UiBuilder::new().max_rect(footer.shrink2(Vec2::new(7., 4.))));
        let mut panel = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(Vec2::new(5., 2.))));
        panel.set_clip_rect(panel.clip_rect().intersect(rect));
        let ui = &mut panel;
        let local = &mut self.local;
        if local.playing {
            ui.label("Stop Play to view local assets.");
            return;
        }
        let query = self.query.trim().to_lowercase();
        let visible = local.visible(&query);
        if local.rows.is_empty() && rect.height() < 155. {
            ui.label("No local assets in this place.");
            ui.label("Choose Import, then Insert Locally.");
            return;
        }
        if local.rows.is_empty() {
            super::ui::draw_empty_state(
                ui,
                "folder",
                "No local assets",
                "Import files and choose Insert Locally to use them in this place.",
                Some(("Import", Action::OpenImportDialog)),
                &mut self.actions,
            );
            return;
        }
        let selected: Vec<_> = visible.iter().copied().filter(|i| local.selected.contains(i)).collect();
        let enabled = self.signed_in && local.batch.is_none();
        let total = visible.iter().filter(|&&i| local.rows[i].kind.is_ok()).count();
        let compact = footer.width() < 540.;
        let status = local.status(visible.len(), self.signed_in);
        if compact {
            bottom.small(&status);
        }
        bottom.horizontal(|ui| {
            if !compact {
                ui.add_sized(
                    [ui.available_width() - 350., 22.],
                    egui::Label::new(egui::RichText::new(&status).size(11.).color(theme::text_dim())).truncate(),
                );
            }
            let button = if compact { "Upload" } else { "Upload Selected" };
            if ui
                .add_enabled(
                    enabled && !selected.is_empty(),
                    egui::Button::new(format!("{button} ({})", selected.len())).fill(theme::accent()),
                )
                .clicked()
            {
                local.review(&selected, self.user_id);
            }
            let all = if query.is_empty() && local.filters.is_empty() {
                "Upload All"
            } else {
                "Upload Shown"
            };
            if ui
                .add_enabled(enabled && total > 0, egui::Button::new(format!("{all} ({total})")))
                .clicked()
            {
                local.review(&visible, self.user_id);
            }
            if ui
                .add_enabled(
                    !selected.is_empty() || local.focused.is_some(),
                    egui::Button::new(if compact { "Usages" } else { "Select Usages" }),
                )
                .clicked()
            {
                let mut seen = HashSet::new();
                let refs = selected
                    .iter()
                    .copied()
                    .chain(local.focused.filter(|_| selected.is_empty()))
                    .flat_map(|i| local.rows[i].usages.iter().copied())
                    .filter(|r| seen.insert(*r))
                    .collect();
                self.actions.push(Action::SelectInstances(refs));
            }
        });
        if visible.is_empty() {
            ui.label("No local assets match this search or filter.");
            return;
        }
        let mut select = None;
        let mut individual = None;
        let grid = self.persist.view == ViewMode::Grid;
        let wide = rect.width() >= 370.;
        let tile = self.persist.tile_size.clamp(72., 180.);
        let gap = if grid { 8. } else { 2. };
        let cols = if grid {
            ((ui.available_width() + gap) / (tile + gap)).floor().max(1.) as usize
        } else {
            1
        };
        let height = if grid {
            tile + 42.
        } else if wide {
            24.
        } else {
            36.
        };
        ui.spacing_mut().item_spacing.y = gap;
        egui::ScrollArea::vertical()
            .id_salt(("local_assets", grid))
            .auto_shrink([false, false])
            .show_rows(ui, height, visible.len().div_ceil(cols), |ui, range| {
                for line in range {
                    let (strip, _) =
                        ui.allocate_exact_size(Vec2::new(ui.available_width(), height), egui::Sense::hover());
                    let step = (strip.width() + gap) / cols as f32;
                    for col in 0..cols {
                        let Some(&i) = visible.get(line * cols + col) else {
                            break;
                        };
                        let row = &local.rows[i];
                        let can = row.kind.is_ok();
                        let selected = local.selected.contains(&i) || (!can && local.focused == Some(i));
                        let r = Rect::from_min_size(
                            strip.min + egui::vec2(col as f32 * step, 0.),
                            egui::vec2(step - gap, height),
                        );
                        let response = ui.interact(r, ui.id().with(("local_asset", i)), egui::Sense::click());
                        if grid {
                            ui.painter().rect_filled(r, 5., theme::panel_alt());
                        }
                        if selected || response.hovered() {
                            ui.painter().rect_filled(
                                r,
                                3.,
                                if selected {
                                    theme::select_bg()
                                } else {
                                    theme::hover_bg()
                                },
                            );
                        }
                        let fg = if selected { Color32::WHITE } else { theme::text() };
                        let secondary = if selected { fg } else { theme::text_dim() };
                        let icon = if grid {
                            let preview = Rect::from_min_max(
                                r.min + Vec2::splat(4.),
                                egui::pos2(r.right() - 4., r.top() + tile - 4.),
                            );
                            ui.painter().rect_filled(preview, 4., theme::panel_dark());
                            Rect::from_center_size(
                                preview.center(),
                                Vec2::splat(preview.width().min(preview.height()).max(0.)),
                            )
                        } else {
                            Rect::from_center_size(egui::pos2(r.left() + 42., r.center().y), Vec2::splat(height - 4.))
                        };
                        let box_rect = Rect::from_center_size(
                            egui::pos2(
                                r.left() + if grid { 15. } else { 13. },
                                if grid { r.top() + 15. } else { r.center().y },
                            ),
                            Vec2::splat(14.),
                        );
                        if matches!(row.kind, Ok(Kind::Image | Kind::Mesh)) && !local.thumbnails.contains_key(row.key())
                        {
                            let preview = row.clone();
                            let key = row.key().to_owned();
                            local.thumbnails.insert(key.clone(), None);
                            let ctx = ui.ctx().clone();
                            let load = move || {
                                let texture = thumbnail(&preview)
                                    .map(|image| ctx.load_texture("local preview", image, Default::default()));
                                ctx.request_repaint();
                                Some(super::Msg::LocalThumbnail(key, texture))
                            };
                            #[cfg(not(target_arch = "wasm32"))]
                            self.pool.spawn(move |_| load());
                            #[cfg(target_arch = "wasm32")]
                            self.pool.spawn_web(move |_| async move { load() });
                        }
                        if let Some(Some(tex)) = local.thumbnails.get(row.key()) {
                            let size = tex.size_vec2();
                            let fit = Rect::from_center_size(icon.center(), size * (icon.width() / size.max_elem()));
                            ui.painter().image(
                                tex.id(),
                                fit,
                                Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                                Color32::WHITE,
                            );
                        } else {
                            rustudio_engine::ti::paint(
                                ui.painter(),
                                if grid {
                                    Rect::from_center_size(icon.center(), Vec2::splat(32.))
                                } else {
                                    icon.shrink(4.)
                                },
                                if row.kind == Ok(Kind::Audio) {
                                    "music"
                                } else if row.kind == Ok(Kind::Image) {
                                    "photo"
                                } else {
                                    "box"
                                },
                                secondary,
                            );
                        }
                        if can {
                            if grid {
                                ui.painter().rect_filled(box_rect.expand(2.), 4., theme::panel_dark());
                            }
                            ui.painter().rect_stroke(
                                box_rect,
                                3.,
                                egui::Stroke::new(1., secondary),
                                egui::StrokeKind::Inside,
                            );
                            if selected {
                                rustudio_engine::ti::paint(ui.painter(), box_rect, "check", fg);
                            }
                        }
                        let err = row.kind.as_ref().err().or_else(|| local.errors.get(row.key()));
                        let status = if !can {
                            match err.map(String::as_str) {
                                Some(e) if e.starts_with("File missing") => "Missing",
                                Some(e) if e.starts_with("Local fallback") => "Mapped",
                                Some(e) if e.starts_with("Import the file") => "Restricted",
                                _ => "Unsupported",
                            }
                        } else if err.is_some() {
                            "Check upload"
                        } else if local
                            .batch
                            .as_ref()
                            .is_some_and(|b| b.confirmed && b.items[b.next].key() == row.key())
                        {
                            "Uploading…"
                        } else {
                            "Local"
                        };
                        let mut name_rect = r;
                        name_rect.min.x += 61.;
                        let uses = format!(
                            "{} {}",
                            row.usages.len(),
                            if row.usages.len() == 1 { "use" } else { "uses" }
                        );
                        let color = if err.is_some() { theme::warn() } else { secondary };
                        let font = egui::FontId::proportional(11.5);
                        if grid {
                            name_rect = Rect::from_min_max(
                                egui::pos2(r.left() + 7., r.bottom() - 42.),
                                r.max - egui::vec2(7., 21.),
                            );
                            let meta = if err.is_some() || status != "Local" {
                                status.to_owned()
                            } else {
                                format!("{}  ·  {uses}", label(row))
                            };
                            ui.painter()
                                .with_clip_rect(r.shrink(4.).intersect(ui.clip_rect()))
                                .text(
                                    egui::pos2(r.left() + 7., r.bottom() - 20.),
                                    egui::Align2::LEFT_TOP,
                                    meta,
                                    font,
                                    color,
                                );
                        } else if wide {
                            name_rect.max.x -= 230.;
                            for (offset, text, c) in [
                                (215., label(row), secondary),
                                (147., &uses, secondary),
                                (85., status, color),
                            ] {
                                ui.painter().text(
                                    egui::pos2(r.right() - offset, r.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    text,
                                    font.clone(),
                                    c,
                                );
                            }
                        } else {
                            name_rect.max.y -= 16.;
                            ui.painter().text(
                                name_rect.left_bottom(),
                                egui::Align2::LEFT_TOP,
                                format!("{}  ·  {uses}  ·  {status}", label(row)),
                                font,
                                color,
                            );
                        }
                        ui.painter().with_clip_rect(name_rect.intersect(ui.clip_rect())).text(
                            name_rect.left_center(),
                            egui::Align2::LEFT_CENTER,
                            &row.name,
                            egui::FontId::proportional(13.),
                            fg,
                        );
                        if response.clicked() {
                            let mods = ui.input(|i| i.modifiers);
                            select = Some((
                                i,
                                mods.shift,
                                mods.ctrl
                                    || mods.command
                                    || response
                                        .interact_pointer_pos()
                                        .is_some_and(|p| box_rect.expand(4.).contains(p)),
                            ));
                        }
                        response.context_menu(|ui| {
                            if ui.add_enabled(can && enabled, egui::Button::new("Upload…")).clicked() {
                                individual = Some(i);
                                ui.close();
                            }
                            if ui.button("Select Usages").clicked() {
                                self.actions.push(Action::SelectInstances(row.usages.clone()));
                                ui.close();
                            }
                            if let Some(msg) = err {
                                ui.label(msg);
                            }
                        });
                        response.on_hover_ui(|ui| {
                            ui.label(details(row));
                            if let Some(msg) = err {
                                ui.label(msg);
                            }
                        });
                    }
                }
            });
        if let Some((i, range, toggle)) = select {
            local.select(i, &visible, range, toggle);
        }
        if let Some(i) = individual {
            local.review(&[i], self.user_id);
        }
    }
}

fn label(row: &LocalAsset) -> &'static str {
    match row.kind {
        Ok(Kind::Image) => "Image",
        Ok(Kind::Audio) => "Audio",
        Ok(Kind::Mesh) => "Mesh",
        Err(_) if row.source.ends_with(".mesh") || row.source.ends_with(".obj") => "Mesh",
        _ => "Other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustudio_core::asset_import::{import_local_bytes, TargetKind};

    fn fixture() -> (Document, AssetManager) {
        let mut doc = Document::new_place();
        for (name, bytes) in [
            ("A.wav", b"RIFF1234WAVE".as_slice()),
            ("B.obj", b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n"),
            ("C.png", include_bytes!("../../assets/icons/rustudio-32.png")),
            ("D.ogg", b"OggS-Test"),
        ] {
            let dom = import_local_bytes(name, bytes, None, TargetKind::Workspace).unwrap();
            doc.try_paste_dom(dom, doc.default_parent(), "Import");
        }
        let mut manager = AssetManager::default();
        manager.local.refresh(&doc, false);
        assert_eq!(manager.local.rows.len(), 4);
        // Exercise selection with a mesh that cannot be converted.
        assert_eq!(manager.local.rows[1].kind, Ok(Kind::Mesh));
        manager.local.rows[1].kind = Err("Requires separate import".into());
        (doc, manager)
    }

    // One square, two triangles at LOD0 and a single triangle at LOD1.
    // The palette maps local slot 0 to Tip and slot 1 to Root.
    fn native_fixture(skinned: bool, lod: bool) -> Vec<u8> {
        let mut bytes = b"version 4.00\n".to_vec();
        bytes.extend([24, 0, 1, 0]);
        bytes.extend(4u32.to_le_bytes());
        bytes.extend((2 + u32::from(lod)).to_le_bytes());
        bytes.extend([if lod { 3 } else { 2 }, 0, if skinned { 2 } else { 0 }, 0]);
        bytes.extend((if skinned { 9u32 } else { 0 }).to_le_bytes());
        bytes.extend([skinned as u8, 0, 1, 0]);
        for (x, y) in [(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)] {
            bytes.extend(
                [x, y, 0., 0., 0., 1., (x + 1.) / 2., (y + 1.) / 2.]
                    .into_iter()
                    .flat_map(f32::to_le_bytes),
            );
            bytes.extend([127, 0, 0, 127, 17, 120, 198, 220]);
        }
        if skinned {
            bytes.extend([0, 1, 0, 0, 64, 191, 0, 0].repeat(4));
        }
        bytes.extend([0, 1, 2, 0, 2, 3].into_iter().flat_map(u32::to_le_bytes));
        if lod {
            bytes.extend([0, 1, 3, 0, 2, 3].into_iter().flat_map(u32::to_le_bytes));
        } else {
            bytes.extend([0; 8]); // unused LOD table
        }
        if skinned {
            for (offset, parent, y) in [(0u32, u16::MAX, 0.), (5, 0, 1.)] {
                bytes.extend(offset.to_le_bytes());
                bytes.extend(parent.to_le_bytes());
                bytes.extend(u16::MAX.to_le_bytes());
                bytes.extend(
                    [0., 1., 0., 0., 0., 1., 0., 0., 0., 1., 0., y, 0.]
                        .into_iter()
                        .flat_map(f32::to_le_bytes),
                );
            }
            bytes.extend(b"Root\0Tip\0");
            bytes.extend([0, 2 + u32::from(lod), 0, 4, 2].into_iter().flat_map(u32::to_le_bytes));
            bytes.extend([1, 0, 0, 0]);
            bytes.extend([0; 48]);
        }
        bytes
    }

    #[test]
    fn native_mesh_keeps_deformation_and_every_lod() {
        use glam::{Mat3, Vec3};
        use rustudio_core::{math::Xform, mesh};
        use rustudio_render::skin;

        for (skinned, lod) in [(true, false), (false, true), (true, true)] {
            let bytes = native_fixture(skinned, lod);
            let mut doc = Document::new_place();
            let dom = import_local_bytes("Square.mesh", &bytes, None, TargetKind::Workspace).unwrap();
            doc.try_paste_dom(dom, doc.default_parent(), "Mesh");
            let row = &local_assets::scan(&doc.save_snapshot_async())[0];
            assert!(thumbnail(row).is_some());
            let file = Upload::prepare(row, crate::mesh_export::local_mesh_glb).unwrap();
            let request = file.request("Square", None);
            assert_eq!(request.asset_type, "Mesh");
            assert_eq!(request.mime, "model/x-file-mesh-data");
            assert_eq!(request.bytes, bytes);
            let (m, levels) = mesh::parse_with_lods(request.bytes).unwrap();
            assert_eq!(m.positions.len(), if lod { 9 } else { 6 });
            assert_eq!(m.uvs[2].to_array(), [1., 1.]);
            assert_eq!(m.colors[0].w, 220. / 255.);
            if lod {
                assert_eq!(levels.face_offsets, [0, 2, 3]);
                assert_eq!((levels.lod_type, levels.high_quality_count), (1, 1));
                assert_eq!(m.uvs[8].to_array(), [0., 1.]);
                assert_eq!(mesh::parse(request.bytes).unwrap().positions.len(), 6);
            }
            assert_eq!(m.skin.is_some(), skinned);
            if let Some(s) = m.skin {
                assert_eq!(s.bones[1].parent, Some(0));
                assert_eq!(s.corner_bones.last().unwrap()[..2], [1, 0]);
                assert_eq!(s.vertex_weights[0], [64, 191, 0, 0]);
                let base = skin::base(&row.source, request.bytes).unwrap();
                let part = row.usages[0];
                let root = doc
                    .dom
                    .insert(part, rbx_dom_weak::InstanceBuilder::new("Bone").with_name("Root"));
                let tip = Xform {
                    pos: Vec3::Y,
                    rot: Mat3::IDENTITY,
                };
                let turn = Xform {
                    pos: Vec3::ZERO,
                    rot: Mat3::from_rotation_z(std::f32::consts::PI),
                };
                doc.dom.insert(
                    root,
                    rbx_dom_weak::InstanceBuilder::new("Bone")
                        .with_name("Tip")
                        .with_property("CFrame", tip.to_cframe())
                        .with_property("Transform", turn.to_cframe()),
                );
                let mats = skin::matrices(&doc, part, &base, Vec3::ONE).unwrap();
                let (p, _) = skin::deform(&base, &mats, Vec3::ONE, Vec3::ZERO);
                // Rotate (-1,-1) around (0,1) to (1,3), then blend and normalize by extent.
                let expected = Vec3::new(-0.5, -0.5, 0.) + Vec3::new(1., 2., 0.) * (64. / 255.);
                assert!(p[0].abs_diff_eq(expected, 1e-5), "{:?}", p[0]);
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn native_mesh_checks_delivery_before_replacement_and_reuses_receipt() {
        use rustudio_account::{
            mock::{MockReply, MockServer},
            Cookie, Profile, Session,
        };
        use std::{
            io::Write,
            sync::{Arc, Mutex},
        };
        let bytes = native_fixture(true, true);
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(&bytes).unwrap();
        let compressed = gzip.finish().unwrap();
        let mut doc = Document::new_place();
        for _ in 0..2 {
            let dom = import_local_bytes("Square.mesh", &compressed, None, TargetKind::Workspace).unwrap();
            doc.try_paste_dom(dom, doc.default_parent(), "Mesh");
        }
        let mut manager = AssetManager::default();
        manager.local.refresh(&doc, false);
        manager.local.review(&[0], 17);
        let mut batch = manager.local.batch.take().unwrap();
        batch.group = Some(7);
        let base = Arc::new(Mutex::new(String::new()));
        let address = base.clone();
        let delivery = Arc::new(Mutex::new(
            br#"<roblox version="4"><Item class="MeshPart"/></roblox>"#.to_vec(),
        ));
        let response = delivery.clone();
        let server = MockServer::start(Arc::new(move |r| match (r.method.as_str(), r.path.as_str()) {
            ("POST", "/apis/assets/user-auth/v1/assets") => {
                let body = String::from_utf8_lossy(&r.body);
                assert!(body.contains("model/x-file-mesh-data") && body.contains("\"assetType\":\"Mesh\""));
                assert!(body.contains("\"expectedPrice\":0") && body.contains("\"groupId\":\"7\""));
                assert!(r.body.windows(bytes.len()).any(|w| w == bytes));
                MockReply::json(200, r#"{"done":true,"response":{"assetId":"802"}}"#)
            }
            ("GET", "/assetdelivery/v2/assetId/802") => MockReply::json(
                200,
                &format!(
                    r#"{{"locations":[{{"location":"{}/cdn/mesh"}}]}}"#,
                    address.lock().unwrap()
                ),
            ),
            ("GET", "/cdn/mesh") => MockReply {
                status: 200,
                headers: vec![],
                body: response.lock().unwrap().clone(),
            },
            _ => MockReply::json(404, "{}"),
        }))
        .unwrap();
        *base.lock().unwrap() = server.base.clone();
        let api = CloudApi::new(
            Session::unchecked(
                Cookie::new("mock-native-mesh").unwrap(),
                Profile {
                    id: 17,
                    name: "demo".into(),
                    display_name: "Demo".into(),
                },
            ),
            Endpoints::mock(&server.base),
            None,
        );
        let row = batch.items[0].clone();
        assert_eq!(row.usages.len(), 2);
        let first = publish(&api, &row, batch.group, None).unwrap();
        manager.finish_local_item(&mut batch, Ok(first));
        assert!(batch.resolved.is_empty());
        let saved = manager.local.known[&(batch.group, Kind::Mesh, row.key().into())];
        for altered in [native_fixture(false, true), native_fixture(true, false)] {
            *delivery.lock().unwrap() = altered;
            assert!(publish(&api, &row, batch.group, Some(saved)).unwrap().target.is_none());
        }
        assert_eq!(row.bytes().unwrap().as_slice(), compressed);
        *delivery.lock().unwrap() = compressed;
        let retry = publish(&api, &row, batch.group, Some(saved)).unwrap();
        manager.finish_local_item(&mut batch, Ok(retry));
        assert_eq!(batch.resolved, [(0, 802)]);
        assert_eq!(manager.persist.recent_uploads[0].kind, AssetKind::MeshPart);
        assert_eq!(server.requests().iter().filter(|r| r.method != "GET").count(), 1);
        assert_eq!(local_assets::apply(&mut doc, &[(&row, 802)]), 2);
        assert!(local_assets::scan(&doc.save_snapshot_async()).is_empty());
        doc.undo();
        assert_eq!(local_assets::scan(&doc.save_snapshot_async())[0].usages.len(), 2);
    }

    #[test]
    fn invalid_native_mesh_never_falls_back_to_static_upload() {
        let raw = native_fixture(true, true);
        let first_vertex = b"version 4.00\n".len() + 24;
        let envelopes = first_vertex + 4 * 40;
        let offsets = envelopes + 4 * 8 + 3 * 12;
        let root = offsets + 3 * 4;
        for (offset, invalid) in [
            (first_vertex, f32::NAN.to_le_bytes().to_vec()),
            (envelopes, vec![2]),                       // nonzero weight beyond subset palette
            (offsets + 4, 3u32.to_le_bytes().to_vec()), // empty LOD1
            (root + 4, 1u16.to_le_bytes().to_vec()),    // parent cycle
            (root + 12, 0f32.to_le_bytes().to_vec()),   // singular bind
        ] {
            let mut bytes = raw.clone();
            bytes[offset..offset + invalid.len()].copy_from_slice(&invalid);
            let mut doc = Document::new_place();
            let dom = import_local_bytes("Invalid.mesh", &bytes, None, TargetKind::Workspace).unwrap();
            doc.try_paste_dom(dom, doc.default_parent(), "Mesh");
            let row = &local_assets::scan(&doc.save_snapshot_async())[0];
            assert!(Upload::prepare(row, |_| panic!("lossy conversion")).is_err());
            assert_eq!(row.bytes().unwrap().as_slice(), bytes);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn mesh_creation_retries_delivery_only_and_uses_child_id() {
        use rustudio_account::{
            mock::{MockReply, MockServer},
            Cookie, Profile, Session,
        };
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Mutex,
        };
        let mut doc = Document::new_place();
        let dom = import_local_bytes(
            "triangle.obj",
            b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n",
            None,
            TargetKind::Workspace,
        )
        .unwrap();
        doc.try_paste_dom(dom, doc.default_parent(), "Mesh");
        let mut manager = AssetManager::default();
        manager.local.refresh(&doc, false);
        manager.local.review(&[0], 17);
        let mut batch = manager.local.batch.take().unwrap();
        let row = &batch.items[0];
        assert_eq!(row.kind, Ok(Kind::Mesh));
        assert!(thumbnail(row).is_some());
        let file = Upload::prepare(row, crate::mesh_export::local_mesh_glb).unwrap();
        let request = file.request("Triangle", None);
        assert_eq!(request.asset_type, "Model");
        assert_eq!(request.mime, "model/gltf-binary");
        assert_eq!(&request.bytes[..4], b"glTF");
        let round_trip = import_local_bytes("mesh.glb", request.bytes, None, TargetKind::Workspace).unwrap();
        assert_eq!(round_trip.descendants().filter(|i| i.class == "MeshPart").count(), 1);
        let base = Arc::new(Mutex::new(String::new()));
        let address = base.clone();
        let available = Arc::new(AtomicBool::new(false));
        let delivery = available.clone();
        let server=MockServer::start(Arc::new(move |r| match (r.method.as_str(),r.path.as_str()) {
            ("POST","/apis/assets/user-auth/v1/assets")=>{
                let body=String::from_utf8_lossy(&r.body);
                assert!(body.contains("mesh.glb") && body.contains("glTF") && body.contains("\"expectedPrice\":0"));
                MockReply::json(200,r#"{"done":true,"response":{"assetId":"800"}}"#)
            }
            ("GET","/assetdelivery/v2/assetId/800")=>MockReply::json(200,&format!(r#"{{"locations":[{{"location":"{}/cdn/model"}}]}}"#,address.lock().unwrap())),
            ("GET","/cdn/model")=>MockReply{status:200,headers:vec![],body:if !delivery.load(Ordering::SeqCst) {
                b"processing".to_vec()
            } else { br#"<roblox version="4"><Item class="MeshPart"><Properties><Content name="TextureID"><url>rbxassetid://123</url></Content><Content name="MeshId"><url>rbxassetid://801</url></Content></Properties></Item></roblox>"#.to_vec() }},
            _=>MockReply::json(404,"{}")
        })).unwrap();
        *base.lock().unwrap() = server.base.clone();
        let api = CloudApi::new(
            Session::unchecked(
                Cookie::new("mock-mesh").unwrap(),
                Profile {
                    id: 17,
                    name: "demo".into(),
                    display_name: "Demo".into(),
                },
            ),
            Endpoints::mock(&server.base),
            None,
        );
        let first = publish(&api, row, None, None).unwrap();
        assert_eq!(first.target, None);
        manager.finish_local_item(&mut batch, Ok(first));
        assert!(batch.resolved.is_empty());
        let row = &batch.items[0];
        let saved = manager.local.known[&(None, Kind::Mesh, row.key().into())];
        available.store(true, Ordering::SeqCst);
        let retry = publish(&api, row, None, Some(saved)).unwrap();
        manager.finish_local_item(&mut batch, Ok(retry));
        assert_eq!(batch.resolved, [(0, 801)]);
        assert_eq!(server.requests().iter().filter(|r| r.method != "GET").count(), 1);
        assert_eq!(local_assets::apply(&mut doc, &[(&batch.items[0], 801)]), 1);
        for xml in [true, false] {
            let reopened = Document::from_place_bytes(&doc.encode_all(xml).unwrap(), "test".into()).unwrap();
            assert!(local_assets::scan(&reopened.save_snapshot_async()).is_empty());
            assert!(reopened.dom.descendants().any(|i| i.class == "MeshPart"
                && rustudio_core::doc::content_string(i.properties.get(&rbx_dom_weak::ustr("MeshContent")).cloned())
                    .as_deref()
                    == Some("rbxassetid://801")));
        }
        doc.undo();
        assert_eq!(local_assets::scan(&doc.save_snapshot_async()).len(), 1);
    }

    #[test]
    #[ignore = "Set RUSTUDIO_MESH_FIXTURE to a place with local meshes for an offline conversion check"]
    fn local_mesh_place_round_trip() {
        let path = std::env::var_os("RUSTUDIO_MESH_FIXTURE").unwrap();
        let mut doc = Document::open(std::path::Path::new(&path)).unwrap();
        let rows = local_assets::scan_in(&doc.save_snapshot_async(), doc.path.as_deref().and_then(|p| p.parent()));
        let mut converted = vec![];
        for row in rows.iter().filter(|r| r.kind == Ok(Kind::Mesh)) {
            let upload = Upload::prepare(row, crate::mesh_export::local_mesh_glb).unwrap();
            let bytes = upload.request("Mesh", None).bytes;
            let filename = if let Some(original) = upload.native_mesh() {
                assert!(original.matches(&row.bytes().unwrap()));
                assert!(original.matches(bytes));
                "mesh.mesh"
            } else {
                "mesh.glb"
            };
            let model = import_local_bytes(filename, bytes, None, TargetKind::Workspace).unwrap();
            assert_eq!(
                model.descendants().filter(|i| i.class == "MeshPart").count(),
                1,
                "{}",
                row.name
            );
            converted.push((row, 900000000000 + converted.len() as u64));
        }
        assert!(!converted.is_empty());
        let updated = local_assets::apply(&mut doc, &converted);
        eprintln!("{} meshes converted, {updated} references updated", converted.len());
        for xml in [true, false] {
            let reopened = Document::from_place_bytes(&doc.encode_all(xml).unwrap(), "test".into()).unwrap();
            let remaining = local_assets::scan(&reopened.save_snapshot_async());
            assert_eq!(remaining.len(), rows.len() - converted.len());
            assert!(remaining.iter().all(|r| r.kind != Ok(Kind::Mesh)));
        }
        doc.undo();
        assert_eq!(local_assets::scan_in(&doc.save_snapshot_async(), doc.path.as_deref().and_then(|p| p.parent())).len(), rows.len());
    }

    #[test]
    fn filtered_batches_and_ranges_follow_display_order() {
        let (_, mut manager) = fixture();
        manager.persist.scope = Scope::Local;
        manager.persist.type_filters.push(AssetKind::Model);
        assert_eq!(manager.active_filter_count(), 0);
        let local = &mut manager.local;
        local.sort_by = SortBy::AssetType;
        let shown = local.visible("");
        assert_eq!(shown, [0, 3, 2, 1]);
        local.select(0, &shown, false, false);
        local.select(3, &shown, true, false);
        assert_eq!(local.selected, HashSet::from([0, 3]));
        local.filters.push("Image");
        let images = local.visible("");
        assert_eq!(images, [2]);
        assert!(local.selected.is_empty());
        assert!(local.focused.is_none());
        local.review(&images, 17);
        let batch = local.batch.take().unwrap();
        assert_eq!(batch.items.len(), 1);
        assert_eq!(batch.items[0].kind, Ok(Kind::Image));
        local.filters.clear();
        local.sort_dir = SortDir::Desc;
        assert_eq!(local.visible("audio"), [3, 0]);
        local.sort_by = SortBy::Uses;
        let id = local.rows[2].usages[0];
        local.rows[2].usages.push(id);
        assert_eq!(local.visible("")[0], 2);
        local.filters.push("Mesh");
        let meshes = local.visible("");
        assert_eq!(meshes, [1]);
        local.select(1, &meshes, false, false);
        assert_eq!(local.focused, Some(1));
        assert!(local.selected.is_empty());
        local.review(&meshes, 17);
        assert!(local.batch.is_none());
        assert_eq!(manager.active_filter_count(), 1);
        assert_eq!(manager.persist.type_filters, [AssetKind::Model]);
    }

    #[test]
    fn selection_excludes_unsupported_and_hidden_rows() {
        let (mut doc, mut manager) = fixture();
        let local = &mut manager.local;
        let shown = [0, 1, 2, 3];
        local.select(0, &shown, false, false);
        local.select(3, &shown, true, false);
        assert_eq!(local.selected, HashSet::from([0, 2, 3]));
        local.select(2, &shown, false, true);
        assert_eq!(local.selected, HashSet::from([0, 3]));
        local.review(&[1, 2], 17);
        let batch = local.batch.take().unwrap();
        assert_eq!(batch.items.len(), 1);
        assert_eq!(batch.items[0].kind, Ok(Kind::Image));
        assert!(!batch.confirmed);
        local.refresh(&doc, false);
        assert_eq!(local.selected.len(), 2);
        doc.path = Some("other/place.rbxl".into());
        assert!(!batch.stamp.matches(&doc));
        local.refresh(&doc, false);
        assert!(local.selected.is_empty());
        assert!(local.stamp.as_ref().unwrap().matches(&doc));
        doc.place_revision += 1;
        local.refresh(&doc, false);
        assert_ne!(local.stamp, Some(batch.stamp));
        assert!(local.selected.is_empty());
        local.refresh(&doc, true);
        local.review(&shown, 17);
        assert!(local.batch.is_none());
    }

    #[test]
    fn partial_batch_keeps_failures_and_pending_decals_local() {
        let (mut doc, mut manager) = fixture();
        manager.local.review(&[0, 1, 2, 3], 17);
        let mut batch = manager.local.batch.take().unwrap();
        batch.group = Some(7);
        assert_eq!(batch.items.len(), 3);
        let done = |asset_id| {
            Ok(Published {
                asset_id,
                target: (asset_id == 90).then_some(asset_id),
                native_mesh: None,
            })
        };
        manager.finish_local_item(&mut batch, done(90));
        batch.next += 1;
        manager.finish_local_item(&mut batch, done(91));
        batch.next += 1;
        manager.finish_local_item(&mut batch, Err("mock refusal".into()));
        assert_eq!(batch.resolved, [(0, 90)]);
        assert_eq!(manager.local.errors.len(), 2);
        let image = &batch.items[1];
        let key = image.key().to_owned();
        assert_eq!(manager.local.known[&(Some(7), Kind::Image, key.clone())].asset_id, 91);
        assert!(!manager.local.known.contains_key(&(None, Kind::Image, key)));
        let resolved: Vec<_> = batch.resolved.iter().map(|&(i, id)| (&batch.items[i], id)).collect();
        assert_eq!(local_assets::apply(&mut doc, &resolved), 1);
        assert_eq!(local_assets::scan(&doc.save_snapshot_async()).len(), 3);
        doc.undo();
        assert_eq!(local_assets::scan(&doc.save_snapshot_async()).len(), 4);
        manager.local.account_changed();
        assert!(manager.local.known.is_empty());
    }
}
