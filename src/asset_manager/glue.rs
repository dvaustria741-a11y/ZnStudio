//! Editor integration for the Asset Manager: per-frame tick, session sync,
//! DOM asset scanning, insertion via the Toolbox pipeline, drag-and-drop,
//! audio preview, place opening, and bulk import file dialog.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use rustudio_core::time::{Duration, Instant};

#[cfg(any(target_os = "ios", target_os = "android"))]
use rustudio_core::ios_dialog as rfd;

use crate::app::Editor;
use crate::file_dialog::Purpose;
use crate::toolbox::insert::Target;
use rustudio_account::VersionType;

use super::ui::DrawCtx;
use super::{Action, ImportModal, Scope, EXPERIENCE_SCAN_SLICE};

impl Editor {
    /// Per-frame tick (runs whether the Asset Manager tab is open or hidden).
    pub fn asset_manager_tick(&mut self, ctx: &egui::Context) {
        #[cfg(target_arch = "wasm32")]
        {
            self.asset_manager.pool.set_ctx(ctx);
            if self.dialogs.pending_multi_bytes_is(&Purpose::AssetManagerImport) {
                if let Some((_, files)) = self.dialogs.poll_multi_bytes() {
                    if !files.is_empty() {
                        self.asset_manager_import_bytes(files);
                    }
                }
            }
        }
        if self.asset_manager.session_checked.is_none_or(|t| t.elapsed().as_millis() > 500) {
            self.asset_manager.session_checked = Some(Instant::now());
            if let Some(c) = self.game.account.shared_client() {
                let got = c
                    .try_lock()
                    .ok()
                    .map(|g| g.as_ref().map(|c| (c.session.downloader(), c.user_id())));
                if let Some(s) = got {
                    #[cfg(not(target_arch = "wasm32"))]
                    let no_session = std::env::var_os("RUSTUDIO_NO_SESSION").is_some();
                    #[cfg(target_arch = "wasm32")]
                    let no_session = false;
                    self.asset_manager.set_session(s.filter(|_| !no_session));
                }
            } else {
                self.asset_manager.set_session(None);
            }
        }

        self.asset_permission_tick(ctx);
        self.local_upload_tick(ctx);
        self.reupload_animations_tick(ctx);
        let polled = self.asset_manager.poll();
        let local_polled = self.asset_manager.local.poll();
        let thumbs_dirty = self.asset_manager.thumbs.tick(ctx);

        // Keep audio preview state synced with Toolbox's audio player.
        self.asset_manager.playing_audio = self.toolbox.player.playing;

        // Forward any logs to the Output panel.
        for (err, line) in std::mem::take(&mut self.asset_manager.log) {
            if err {
                self.error(line);
            } else {
                self.info(line);
            }
        }

        // Repaint while background tasks, scans, or thumbnails are loading.
        if polled
            || local_polled
            || thumbs_dirty
            || self.asset_manager.is_experience_scanning()
            || self.asset_manager.local.is_scanning()
            || self.asset_manager.pool.busy.load(Ordering::Relaxed) > 0
        {
            ctx.request_repaint_after(Duration::from_millis(50));
        }

        self.asset_manager.save_if_changed(false);
    }

    /// Draws the Asset Manager dock panel.
    pub fn asset_manager_ui(&mut self, ui: &mut egui::Ui) {
        let playing = self.game.is_playing();
        if self.asset_manager.persist.scope == Scope::Local {
            self.asset_manager
                .local
                .refresh_async(&self.game.doc, playing, ui.ctx());
        } else if !playing
            && (self.asset_manager.persist.scope == Scope::Experience
                || self.asset_manager.is_experience_scanning()
                || self.asset_manager.experience_needs_initial_scan(&self.game.doc))
        {
            if self
                .asset_manager
                .step_experience_scan(&self.game.doc, Some(EXPERIENCE_SCAN_SLICE))
            {
                ui.ctx().request_repaint();
            }
        }

        let project_name = self
            .game
            .doc
            .cloud
            .as_ref()
            .map(|c| {
                if !c.experience.is_empty() {
                    c.experience.clone()
                } else {
                    c.name.clone()
                }
            })
            .or_else(|| {
                self.game
                    .doc
                    .path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "Current Place".into());
        let universe_id = self
            .game
            .doc
            .cloud
            .as_ref()
            .map(|c| c.universe_id)
            .filter(|u| *u > 0)
            .or_else(|| self.live_team_create_ids().map(|(u, _)| u));
        let place_id = self
            .game
            .doc
            .cloud
            .as_ref()
            .map(|c| c.place_id)
            .filter(|p| *p > 0)
            .or_else(|| self.live_team_create_ids().map(|(_, p)| p));
        let root_place_id = self
            .game
            .doc
            .cloud
            .as_ref()
            .map(|c| c.root_place_id)
            .filter(|p| *p > 0)
            .or_else(|| self.live_team_create_root_place_id());

        let doc_ref = &self.game.doc;
        let name_fn = |r| {
            doc_ref
                .dom
                .get_by_ref(r)
                .map(|i| format!("{} ({})", i.name, i.class))
                .unwrap_or_else(|| "Instance".into())
        };
        let dctx = DrawCtx {
            project_name: &project_name,
            universe_id,
            place_id,
            root_place_id,
            instance_name: &name_fn,
        };
        self.asset_manager.show(ui, &dctx);

        // Execute any queued actions.
        let actions = std::mem::take(&mut self.asset_manager.actions);
        for action in actions {
            match action {
                Action::RegisterDragAsset(entry) => {
                    self.toolbox
                        .assets
                        .entry(entry.id)
                        .or_insert_with(|| entry.to_toolbox_asset());
                }
                Action::Insert { entry, into_selection } => {
                    self.toolbox.assets.insert(entry.id, entry.to_toolbox_asset());
                    let target = if into_selection {
                        self.game
                            .doc
                            .selection
                            .first()
                            .copied()
                            .map(Target::Parent)
                            .unwrap_or(Target::Click)
                    } else {
                        Target::Click
                    };
                    self.toolbox_insert(entry.id, target);
                }
                Action::OpenPlace(pid) => {
                    self.asset_manager_open_place_window(pid);
                }
                Action::PlaceRenamed { place_id, name } => {
                    if let Some(cloud) = self.game.doc.cloud.as_mut() {
                        if cloud.place_id == place_id {
                            if self.game.doc.title == cloud.name {
                                self.game.doc.title = name.clone();
                            }
                            cloud.name = name;
                        }
                    }
                }
                Action::SelectInstances(refs) => {
                    let valid: Vec<_> = refs
                        .into_iter()
                        .filter(|r| self.game.doc.dom.get_by_ref(*r).is_some())
                        .collect();
                    if !valid.is_empty() {
                        self.select(valid);
                    }
                }
                Action::CopyText(text, msg) => {
                    ui.ctx().copy_text(text);
                    self.info(msg);
                }
                Action::ReviewPermissions => self.review_asset_permissions(),
                Action::ReuploadAnimations => self.open_reupload_animations_place(),
                Action::OpenImportDialog => {
                    self.asset_manager_open_import();
                }
                Action::SaveToRoblox => {
                    self.open_roblox_destination(VersionType::Saved);
                }
                Action::OpenAccount => {
                    self.game.account.open = true;
                }
                Action::PreviewAudio(id) => {
                    self.toolbox.play(id);
                }
                Action::StopAudio => {
                    if let Some(a) = self.toolbox.player.audio.as_mut() {
                        a.stop_all();
                    }
                    self.toolbox.player.playing = None;
                }
                Action::OpenUrl(url) => {
                    crate::toolbox::ui::open_url(&url);
                }
                Action::ImportLocalModel { index, path, bytes } => {
                    let companions = self
                        .asset_manager
                        .import_modal
                        .as_ref()
                        .filter(|m| !m.companions.is_empty())
                        .map(|m| m.companions.clone());
                    let result = self.asset_manager_import_local_model(
                        &path,
                        bytes.as_deref(),
                        companions.as_ref(),
                    );
                    if let Some(modal) = self.asset_manager.import_modal.as_mut() {
                        let is_retryable = |s: &super::ImportStatus| {
                            matches!(s, super::ImportStatus::Pending | super::ImportStatus::Failed(_))
                        };
                        let target_idx = modal
                            .items
                            .get(index)
                            .filter(|i| i.path == path && is_retryable(&i.status))
                            .map(|_| index)
                            .or_else(|| {
                                modal
                                    .items
                                    .iter()
                                    .position(|i| i.path == path && is_retryable(&i.status))
                            });
                        if let Some(idx) = target_idx {
                            modal.items[idx].status = match &result {
                                Ok(_) => super::ImportStatus::LocalImported,
                                Err(err) => super::ImportStatus::Failed(err.clone()),
                            };
                        }
                        modal.refresh_missing_companions();
                    }
                    match result {
                        Ok(refs) => {
                            self.info(format!("Inserted {} object(s) from {}", refs.len(), path.display()));
                            self.select_created(refs);
                        }
                        Err(err) => {
                            self.error(format!("Failed to import {}: {err}", path.display()));
                        }
                    }
                }
            }
        }
    }

    /// Reads and inserts a local model, 3D mesh, image, or audio file (or
    /// browser-picked bytes) into the active document, returning inserted refs.
    fn asset_manager_import_local_model(
        &mut self,
        path: &std::path::Path,
        in_memory: Option<&[u8]>,
        companions: Option<&std::collections::HashMap<String, Vec<u8>>>,
    ) -> Result<Vec<rbx_dom_weak::types::Ref>, String> {
        #[cfg(not(target_arch = "wasm32"))]
        let owned: Vec<u8>;
        #[cfg(not(target_arch = "wasm32"))]
        let bytes: &[u8] = if let Some(b) = in_memory {
            b
        } else {
            owned = std::fs::read(path).map_err(|e| e.to_string())?;
            &owned
        };
        #[cfg(target_arch = "wasm32")]
        let bytes: &[u8] = {
            in_memory.ok_or_else(|| "File bytes unavailable in browser".to_string())?
        };
        let parent = self.paste_target(false);
        let target = self.import_target_kind(parent);
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("asset");
        let base_dir = if in_memory.is_some() { None } else { path.parent() };
        let dom = crate::ugc::glb::import_bytes(
            name, bytes, base_dir, companions, target,
        )?;
        let refs = self.game.doc.try_paste_dom(dom, parent, "Insert from file");
        if refs.is_empty() {
            return Err("file contained no instances".into());
        }
        Ok(refs)
    }

    /// Opens a place of the experience in a new rustudio window on desktop, or
    /// switches to it in the active session on mobile (`ios`/`android`) and
    /// `wasm32` where spawning a second app process is not permitted. The place
    /// already open here is not opened twice.
    fn asset_manager_open_place_window(&mut self, place: u64) {
        let current = self.live_team_create_place()
            .or_else(|| self.game.doc.cloud.as_ref().map(|o| o.place_id));
        if current == Some(place) {
            self.info(format!("Place {place} is already open in this window"));
            return;
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            let exe = match crate::update::launch_exe() {
                Ok(exe) => exe,
                Err(e) => {
                    self.error(format!("Can't open place {place} in a new window: {e}"));
                    return;
                }
            };
            match std::process::Command::new(exe)
                .args(["--open-roblox", &place.to_string()])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                Ok(_) => self.info(format!("Opening place {place} in a new window")),
                Err(e) => self.error(format!("Can't open place {place} in a new window: {e}")),
            }
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            if self.game.play.is_some() {
                self.stop_play();
            }
            self.mobile_ui.open_drawer = None;
            let universe_id = self
                .game
                .doc
                .cloud
                .as_ref()
                .map(|c| c.universe_id)
                .filter(|u| *u > 0)
                .or_else(|| self.live_team_create_ids().map(|(u, _)| u))
                .unwrap_or(self.asset_manager.places.universe_id);
            let team_create = self
                .game
                .doc
                .cloud
                .as_ref()
                .and_then(|c| c.team_create)
                .or_else(|| self.live_team_create_ids().map(|_| true));
            let name = self
                .asset_manager
                .places
                .places
                .iter()
                .find(|p| p.id == place)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            let hint = (universe_id > 0).then_some(crate::start_page::CloudOpenHint {
                place_id: place,
                universe_id,
                team_create,
                name,
            });
            self.open_cloud_with_hint(place, None, false, hint);
        }
    }

    pub fn asset_manager_open_import(&mut self) {
        let d = rfd::AsyncFileDialog::new()
            .set_title("Import Assets")
            .add_filter(
                "All Supported Assets",
                &[
                    "png", "jpg", "jpeg", "bmp", "tga", "mp3", "ogg", "wav", "flac", "rbxm",
                    "rbxmx", "fbx", "obj", "gltf", "glb", "zip", "bin", "mtl",
                ],
            )
            .add_filter("Images", &["png", "jpg", "jpeg", "bmp", "tga"])
            .add_filter("Audio", &["mp3", "ogg", "wav", "flac"])
            .add_filter("Models & Meshes", &["rbxm", "rbxmx", "fbx", "obj", "gltf", "glb", "zip", "bin", "mtl"]);
        self.dialogs.start_multi(Purpose::AssetManagerImport, d);
    }

    /// Called by `poll_file_dialogs` when the multi-file import dialog finishes (native).
    pub fn asset_manager_import_files(&mut self, paths: Vec<PathBuf>) {
        let mut items = Vec::new();
        let mut companion_names = Vec::new();
        for p in &paths {
            if let Some(item) = super::api::classify_import_file(p) {
                items.push(item);
            } else if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                companion_names.push(name.to_string());
            }
        }
        if let Some(modal) = self.asset_manager.import_modal.as_mut() {
            let mut added = 0usize;
            for item in items {
                if !modal.items.iter().any(|existing| existing.path == item.path) {
                    modal.items.push(item);
                    added += 1;
                }
            }
            for item in &mut modal.items {
                if matches!(item.status, super::ImportStatus::Failed(_)) {
                    item.status = super::ImportStatus::Pending;
                }
            }
            modal.refresh_missing_companions();
            if added == 0 && !companion_names.is_empty() {
                self.info(format!(
                    "Added companion file(s): {}",
                    companion_names.join(", ")
                ));
            }
            return;
        }
        if items.is_empty() {
            if !paths.is_empty() {
                self.error("None of the selected files are supported Roblox asset formats.");
            }
            return;
        }
        let target_group = self.asset_manager_default_upload_group();
        let target_folder = self.asset_manager.persist.scope.folder_id().map(str::to_string);
        let mut modal = ImportModal {
            items,
            companions: std::collections::HashMap::new(),
            target_group,
            target_folder,
            uploading: false,
        };
        modal.refresh_missing_companions();
        self.asset_manager.import_modal = Some(modal);
    }

    /// Picks the default upload destination group: explicit Group scope, else
    /// `None` for explicit My Inventory scope, else the open experience's group
    /// when editing a group-owned cloud place.
    pub(super) fn asset_manager_default_upload_group(&self) -> Option<u64> {
        match self.asset_manager.persist.scope {
            Scope::Group { group_id, .. } => Some(group_id),
            Scope::MyInventory { .. } => None,
            _ => self
                .game
                .doc
                .cloud
                .as_ref()
                .filter(|c| {
                    c.creator_type == rustudio_account::cloud::CreatorKind::Group
                        && c.creator_id > 0
                })
                .map(|c| c.creator_id),
        }
    }

    /// Opens the Bulk Import modal for browser-picked `(filename, bytes)` files.
    #[cfg(target_arch = "wasm32")]
    pub fn asset_manager_import_bytes(&mut self, files: Vec<(String, Vec<u8>)>) {
        let had_files = !files.is_empty();
        let mut companions = std::collections::HashMap::new();
        let mut items = Vec::new();
        let mut companion_names = Vec::new();
        for (name, bytes) in files {
            companions.insert(name.clone(), bytes.clone());
            if let Some(item) = super::api::classify_import_bytes(&name, bytes) {
                items.push(item);
            } else {
                companion_names.push(name);
            }
        }
        if let Some(modal) = self.asset_manager.import_modal.as_mut() {
            modal.companions.extend(companions);
            let mut added = 0usize;
            for item in items {
                if !modal.items.iter().any(|existing| existing.path == item.path) {
                    modal.items.push(item);
                    added += 1;
                }
            }
            for item in &mut modal.items {
                if matches!(item.status, super::ImportStatus::Failed(_)) {
                    item.status = super::ImportStatus::Pending;
                }
            }
            modal.refresh_missing_companions();
            if added == 0 && !companion_names.is_empty() {
                self.info(format!(
                    "Added companion file(s): {}",
                    companion_names.join(", ")
                ));
            }
            return;
        }
        if items.is_empty() {
            if had_files {
                self.error("None of the selected files are supported Roblox asset formats.");
            }
            return;
        }
        let target_group = self.asset_manager_default_upload_group();
        let target_folder = self.asset_manager.persist.scope.folder_id().map(str::to_string);
        let mut modal = ImportModal {
            items,
            companions,
            target_group,
            target_folder,
            uploading: false,
        };
        modal.refresh_missing_companions();
        self.asset_manager.import_modal = Some(modal);
    }
}
