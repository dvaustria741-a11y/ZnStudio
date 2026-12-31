//! Explicit experience access for saved assets. Editor downloads use the
//! user's credentials and cannot tell us whether the experience has access.
use crate::app::Editor;
use rbx_dom_weak::types::Variant;
use rustudio_account::{permissions::GrantReport, CloudApi, Endpoints};
use rustudio_core::doc::SaveSnapshot;
use std::collections::{BTreeMap, HashSet};
use std::sync::mpsc::{channel, Receiver, TryRecvError};

#[derive(PartialEq, Eq)]
struct Target {
    document: u64,
    revision: u64,
    account: u64,
    universe: u64,
}

pub(super) struct Review {
    target: Target,
    rows: Vec<(u64, String)>,
    selected: HashSet<u64>,
    scanning: Option<Receiver<Vec<(u64, String)>>>,
    pending: Option<Receiver<rustudio_account::Result<GrantReport>>>,
}

// Content parsing for rendering accepts bare numbers and loose URLs. A
// permission operation should only offer explicit unversioned asset IDs.
fn grant_id(uri: &str) -> Option<u64> {
    let uri = uri.trim();
    let digits = [
        "rbxassetid://",
        "https://www.roblox.com/asset/?id=",
        "http://www.roblox.com/asset/?id=",
    ]
    .into_iter()
    .find_map(|prefix| {
        uri.get(..prefix.len())?
            .eq_ignore_ascii_case(prefix)
            .then(|| &uri[prefix.len()..])
    })?;
    if !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|id| *id != 0)
}

fn candidates(snapshot: &SaveSnapshot) -> Vec<(u64, String)> {
    let mut rows = BTreeMap::new();
    snapshot.for_each_instance(|inst| {
        for (key, value) in &inst.properties {
            let id = match value {
                Variant::Content(c) => c.as_uri().and_then(grant_id),
                Variant::ContentId(c) => grant_id(c.as_str()),
                Variant::Int64(id) if key.as_str() == "SourceAssetId" && *id > 0 => {
                    Some(*id as u64)
                }
                _ => None,
            };
            if let Some(id) = id {
                if rustudio_core::doc::shadowed_decal_view(inst, key.as_str()) {
                    continue;
                }
                rows.entry(id)
                    .or_insert_with(|| format!("{} · {}.{}", inst.name, inst.class, key));
            }
        }
    });
    rows.into_iter().collect()
}

impl Editor {
    fn permission_target(&self) -> Option<Target> {
        let doc = &self.game.doc;
        let universe = doc
            .cloud
            .as_ref()
            .map(|o| o.universe_id)
            .filter(|id| *id != 0)
            .or_else(|| self.live_team_create_ids().map(|(id, _)| id))?;
        Some(Target {
            document: doc.id,
            revision: doc.place_revision,
            account: self.game.account.user_id()?,
            universe,
        })
    }

    pub(super) fn review_asset_permissions(&mut self) {
        if self.asset_manager.permission_review.is_some() {
            return;
        }
        let Some(target) = self.permission_target() else {
            return;
        };
        let snap = self.game.doc.save_snapshot_async();
        let (tx, rx) = channel();
        #[cfg(not(target_arch = "wasm32"))]
        self.asset_manager.pool.spawn(move |_| {
            let rows = candidates(&snap);
            drop(snap);
            let _ = tx.send(rows);
            None
        });
        #[cfg(target_arch = "wasm32")]
        self.asset_manager.pool.spawn_web(move |_| async move {
            let rows = candidates(&snap);
            drop(snap);
            let _ = tx.send(rows);
            None
        });
        self.asset_manager.permission_review = Some(Review {
            target,
            rows: Vec::new(),
            selected: HashSet::new(),
            scanning: Some(rx),
            pending: None,
        });
    }

    pub(super) fn asset_permission_tick(&mut self, ctx: &egui::Context) {
        let Some(mut review) = self.asset_manager.permission_review.take() else {
            return;
        };
        let current = self.permission_target().as_ref() == Some(&review.target);
        if let Some(rx) = &review.pending {
            match rx.try_recv() {
                Ok(Ok(report)) => {
                    let ids = report.usable_ids();
                    if current {
                        let mut changed = self.game.assets.retry_ids(&ids);
                        changed |= self.game.textures.retry_ids(&ids);
                        for &id in &ids {
                            changed |= rustudio_render::matpack::retry_surface_appearance_pack(id);
                        }
                        if changed {
                            self.game.asset_gen += 1;
                        }
                    }
                    match report.require_all() {
                        Ok(()) => self.info(format!(
                            "Confirmed access to {} assets for experience {}.",
                            ids.len(),
                            report.universe_id
                        )),
                        Err(err) => self.warn(err.0),
                    }
                    return;
                }
                Ok(Err(err)) => {
                    self.error(err.0);
                    return;
                }
                Err(TryRecvError::Disconnected) => {
                    self.warn("Permission results unavailable. Check access before retrying.");
                    return;
                }
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                    self.asset_manager.permission_review = Some(review);
                    return;
                }
            }
        }
        if !current {
            self.warn("The account or place changed. Review asset permissions again.");
            return;
        }
        if let Some(rx) = review.scanning.take() {
            match rx.try_recv() {
                Ok(rows) => {
                    if rows.is_empty() {
                        self.info("No saved Roblox asset IDs to review.");
                        return;
                    }
                    review.rows = rows;
                }
                Err(TryRecvError::Empty) => {
                    review.scanning = Some(rx);
                    ctx.request_repaint_after(std::time::Duration::from_millis(50));
                }
                Err(TryRecvError::Disconnected) => {
                    self.warn("Asset permission scan was interrupted. Try again.");
                    return;
                }
            }
        }
        let is_scanning = review.scanning.is_some();
        let mut submit = false;
        let modal = egui::Modal::new(egui::Id::new("review_asset_permissions")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 48.0).clamp(230.0, 480.0));
            ui.heading("Review Asset Permissions");
            ui.label(format!("Account {} · Experience {}", review.target.account, review.target.universe));
            ui.label("Select assets to share with this experience. The list includes public assets. Only assets you manage can be shared.");
            ui.separator();
            if is_scanning {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Scanning place for Roblox assets…");
                });
            } else {
                let height = ui.spacing().interact_size.y;
                egui::ScrollArea::vertical()
                    .max_height(ctx.content_rect().height() * 0.44)
                    .show_rows(ui, height, review.rows.len(), |ui, range| {
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                        for (id, name) in &review.rows[range] {
                            let mut checked = review.selected.contains(id);
                            if ui.checkbox(&mut checked, format!("{id}    {name}")).changed() {
                                if checked {
                                    review.selected.insert(*id);
                                } else {
                                    review.selected.remove(id);
                                }
                            }
                        }
                    });
            }
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                let count = review.selected.len();
                submit = ui
                    .add_enabled(!is_scanning && count > 0, egui::Button::new(format!("Grant Access ({count})")))
                    .clicked();
                if ui.button("Cancel").clicked() {
                    ui.close();
                }
            });
        });
        if modal.should_close() {
            return;
        }
        if submit {
            let Some(session) = self
                .asset_manager
                .session
                .as_ref()
                .filter(|s| s.profile.id == review.target.account)
            else {
                self.warn("Account changed. Review asset permissions again.");
                return;
            };
            let api = CloudApi::new(session.downloader(), Endpoints::default(), None);
            let universe = review.target.universe;
            let ids: Vec<_> = review.selected.iter().copied().collect();
            let (tx, rx) = channel();
            review.pending = Some(rx);
            #[cfg(not(target_arch = "wasm32"))]
            self.asset_manager.pool.spawn(move |_| {
                let _ = tx.send(api.grant_universe_asset_permissions_report(universe, &ids, None));
                None
            });
            #[cfg(target_arch = "wasm32")]
            self.asset_manager.pool.spawn_web(move |_| async move {
                let _ = tx.send(
                    api.grant_universe_asset_permissions_async_report(universe, &ids, None)
                        .await,
                );
                None
            });
            self.info(format!(
                "Requesting asset access for experience {universe}…"
            ));
            ctx.request_repaint();
        }
        self.asset_manager.permission_review = Some(review);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::{types::ContentId, InstanceBuilder};
    use rustudio_core::doc::Document;

    #[test]
    fn permission_review_includes_source_and_child_without_failed_downloads() {
        let mut doc = Document::new_place();
        let m = doc.insert(
            doc.default_parent(),
            InstanceBuilder::new("Model").with_property("SourceAssetId", 300_i64),
        );
        for _ in 0..2 {
            doc.insert(
                m,
                InstanceBuilder::new("Sound")
                    .with_property("SoundId", ContentId::from("rbxassetid://456")),
            );
        }
        doc.insert(
            m,
            InstanceBuilder::new("StringValue")
                .with_property("Value", "rbxassetid://777".to_owned()),
        );
        doc.insert(
            m,
            InstanceBuilder::new("Decal")
                .with_property("TextureContent", rbx_dom_weak::types::Content::none())
                .with_property("ColorMap", ContentId::from("rbxassetid://888")),
        );
        let rows = candidates(&doc.save_snapshot_async());
        assert!(rows.iter().any(|r| r.0 == 300));
        assert_eq!(rows.iter().filter(|r| r.0 == 456).count(), 1);
        assert!(!rows.iter().any(|r| matches!(r.0, 777 | 888)));
        assert_eq!(grant_id("http://www.roblox.com/asset/?ID=42"), Some(42));
        for s in [
            "0",
            "123",
            "rbxassetid://0",
            "rbxassetid://12?version=1",
            "https://other.invalid/?id=1",
            "rbxtemp://123",
        ] {
            assert_eq!(grant_id(s), None);
        }
    }
}
