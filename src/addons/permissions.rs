//! Capability permission grants and user consent UI for programmable addons.
//!
//! Built-in addons are pre-trusted. User, CLI, and imported programmable addons
//! requesting any Phase 2A capability must be explicitly approved before their
//! Luau VM activates. Grants are persisted per `(addon_id, capability_set)` in
//! `<config>/rustudio/addon-permissions.json` (Desktop) or `localStorage` (Web).
//! Updating an addon manifest to request new capabilities automatically
//! requires a fresh user approval before activation.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

use egui::{Align, CornerRadius, Layout, Margin, RichText, Stroke, Vec2};
use rustudio_addons::Capability;
use rustudio_engine::{theme, ti};
use serde::{Deserialize, Serialize};

const STORE_VERSION: u32 = 1;

#[cfg(target_arch = "wasm32")]
const WEB_STORAGE_KEY: &str = "rustudio.addons.permissions.v1";

/// User decision persisted for a specific addon capability set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GrantDecision {
    Allowed,
    Denied,
}

/// Persisted permission grant record for one addon.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredGrant {
    /// Sorted canonical capability IDs (`commands`, `notifications`, `storage`, `ui`).
    pub capabilities: Vec<String>,
    pub decision: GrantDecision,
}

/// On-disk / `localStorage` permission store.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PermissionStore {
    pub version: u32,
    pub grants: BTreeMap<String, StoredGrant>,
}

impl Default for PermissionStore {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            grants: BTreeMap::new(),
        }
    }
}

/// Effective permission status for a programmable addon's declared capabilities.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PermissionStatus {
    /// Addon is trusted (built-in, zero capabilities, or user-approved).
    Granted(BTreeSet<Capability>),
    /// User must review and approve requested capabilities before activation.
    NeedsReview {
        requested: BTreeSet<Capability>,
        /// Capabilities not previously approved (equals `requested` on first prompt,
        /// or the escalated delta when an addon updates its manifest).
        newly_added: BTreeSet<Capability>,
    },
    /// User explicitly denied this capability set; addon stays inactive until reviewed.
    Denied { requested: BTreeSet<Capability> },
}

impl PermissionStatus {
    pub fn is_granted(&self) -> bool {
        matches!(self, PermissionStatus::Granted(_))
    }

    pub fn granted_caps(&self) -> Option<&BTreeSet<Capability>> {
        match self {
            PermissionStatus::Granted(caps) => Some(caps),
            _ => None,
        }
    }
}

fn canonical_ids(caps: &BTreeSet<Capability>) -> Vec<String> {
    caps.iter().map(|c| c.id().to_string()).collect()
}

fn parse_stored_caps(ids: &[String]) -> BTreeSet<Capability> {
    ids.iter().filter_map(|raw| Capability::parse(raw)).collect()
}

impl PermissionStore {
    /// Evaluates the effective permission status for `addon_id`.
    pub fn check(
        &self,
        addon_id: &str,
        is_builtin: bool,
        requested: &BTreeSet<Capability>,
    ) -> PermissionStatus {
        if is_builtin || requested.is_empty() {
            return PermissionStatus::Granted(requested.clone());
        }
        let Some(grant) = self.grants.get(addon_id) else {
            return PermissionStatus::NeedsReview {
                requested: requested.clone(),
                newly_added: requested.clone(),
            };
        };
        let stored_caps = parse_stored_caps(&grant.capabilities);
        let newly_added: BTreeSet<Capability> =
            requested.difference(&stored_caps).copied().collect();
        if !newly_added.is_empty() {
            return PermissionStatus::NeedsReview {
                requested: requested.clone(),
                newly_added,
            };
        }
        match grant.decision {
            GrantDecision::Allowed => PermissionStatus::Granted(requested.clone()),
            GrantDecision::Denied => PermissionStatus::Denied {
                requested: requested.clone(),
            },
        }
    }

    /// Records an explicit user approval for `(addon_id, caps)`.
    pub fn set_allowed(&mut self, addon_id: &str, caps: &BTreeSet<Capability>) {
        self.version = STORE_VERSION;
        self.grants.insert(
            addon_id.to_string(),
            StoredGrant {
                capabilities: canonical_ids(caps),
                decision: GrantDecision::Allowed,
            },
        );
    }

    /// Records an explicit user denial for `(addon_id, caps)`.
    pub fn set_denied(&mut self, addon_id: &str, caps: &BTreeSet<Capability>) {
        self.version = STORE_VERSION;
        self.grants.insert(
            addon_id.to_string(),
            StoredGrant {
                capabilities: canonical_ids(caps),
                decision: GrantDecision::Denied,
            },
        );
    }

    /// Removes any saved decision so the addon will re-prompt before activating.
    pub fn revoke(&mut self, addon_id: &str) -> bool {
        self.grants.remove(addon_id).is_some()
    }

    pub fn from_json(text: &str) -> Option<Self> {
        let store = serde_json::from_str::<Self>(text).ok()?;
        (store.version == STORE_VERSION).then_some(store)
    }

    pub fn to_json_pretty(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|e| e.to_string())
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn permissions_file() -> PathBuf {
    if let Some(p) = std::env::var_os("RUSTUDIO_ADDON_PERMISSIONS").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    rustudio_core::paths::config()
        .join("rustudio")
        .join("addon-permissions.json")
}

#[cfg(not(target_arch = "wasm32"))]
fn load_store() -> PermissionStore {
    if std::env::var_os("RUSTUDIO_DETERMINISTIC").is_some()
        && std::env::var_os("RUSTUDIO_ADDON_PERMISSIONS").is_none()
    {
        return PermissionStore::default();
    }
    std::fs::read_to_string(permissions_file())
        .ok()
        .and_then(|s| PermissionStore::from_json(&s))
        .unwrap_or_default()
}

#[cfg(target_arch = "wasm32")]
fn load_store() -> PermissionStore {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|st| st.get_item(WEB_STORAGE_KEY).ok().flatten())
        .and_then(|s| PermissionStore::from_json(&s))
        .unwrap_or_default()
}

#[cfg(not(target_arch = "wasm32"))]
fn save_store(store: &PermissionStore) {
    if std::env::var_os("RUSTUDIO_DETERMINISTIC").is_some()
        && std::env::var_os("RUSTUDIO_ADDON_PERMISSIONS").is_none()
    {
        return;
    }
    let path = permissions_file();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = store.to_json_pretty() {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, &json).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn save_store(store: &PermissionStore) {
    let Some(st) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) else {
        return;
    };
    if store.grants.is_empty() {
        let _ = st.remove_item(WEB_STORAGE_KEY);
        return;
    }
    if let Ok(json) = serde_json::to_string(store) {
        let _ = st.set_item(WEB_STORAGE_KEY, &json);
    }
}

static STORE: OnceLock<RwLock<PermissionStore>> = OnceLock::new();

fn store() -> &'static RwLock<PermissionStore> {
    STORE.get_or_init(|| RwLock::new(load_store()))
}

/// Evaluates permission status for `addon_id` against the live store.
pub fn check_addon(
    addon_id: &str,
    is_builtin: bool,
    requested: &BTreeSet<Capability>,
) -> PermissionStatus {
    store()
        .read()
        .unwrap()
        .check(addon_id, is_builtin, requested)
}

/// Approves `caps` for `addon_id`, persists the grant, and triggers addon host reconciliation.
pub fn allow_addon(addon_id: &str, caps: &BTreeSet<Capability>) {
    let mut s = store().write().unwrap();
    s.set_allowed(addon_id, caps);
    save_store(&s);
    drop(s);
    super::bump_host_sync_rev();
}

/// Denies `caps` for `addon_id`, persists the denial, and triggers addon host reconciliation.
pub fn deny_addon(addon_id: &str, caps: &BTreeSet<Capability>) {
    let mut s = store().write().unwrap();
    s.set_denied(addon_id, caps);
    save_store(&s);
    drop(s);
    super::bump_host_sync_rev();
}

/// Revokes any stored permission decision for `addon_id` and triggers addon host reconciliation.
pub fn revoke_addon(addon_id: &str) {
    let mut s = store().write().unwrap();
    if s.revoke(addon_id) {
        save_store(&s);
    }
    drop(s);
    super::bump_host_sync_rev();
}

// ------------------------------------------------------------------ Consent UI

/// State for an addon permission review card or modal prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingPermissionPrompt {
    pub addon_id: String,
    pub addon_name: String,
    pub version: String,
    pub author: String,
    pub source_label: String,
    pub requested: BTreeSet<Capability>,
    pub newly_added: BTreeSet<Capability>,
}

/// User action returned by a permission review card or modal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptDecision {
    Allow,
    Deny,
    Dismiss,
}

/// Renders an inline Permission Review card (used inside `Manage Addons` inspector).
pub fn draw_permission_review_card(
    ui: &mut egui::Ui,
    prompt: &PendingPermissionPrompt,
) -> Option<PromptDecision> {
    let mut decision = None;
    let is_upgrade = prompt.newly_added.len() < prompt.requested.len();

    egui::Frame::new()
        .fill(theme::warn().gamma_multiply(0.10))
        .stroke(Stroke::new(1.0, theme::warn().gamma_multiply(0.55)))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (icon_r, _) = ui.allocate_exact_size(Vec2::splat(15.0), egui::Sense::hover());
                ti::paint(ui.painter(), icon_r, "shield-lock", theme::warn());
                let heading = if is_upgrade {
                    "New Permissions Requested"
                } else {
                    "Permission Review Required"
                };
                ui.label(RichText::new(heading).strong().size(12.5).color(theme::warn()));
            });
            ui.add_space(4.0);
            let intro = if is_upgrade {
                format!(
                    "{} (v{}) was updated and requests additional permissions before activating:",
                    prompt.addon_name, prompt.version
                )
            } else {
                format!(
                    "{} (v{}) is a programmable Luau addon requesting these capabilities:",
                    prompt.addon_name, prompt.version
                )
            };
            ui.label(RichText::new(intro).small());
            ui.add_space(6.0);

            draw_capability_rows(ui, &prompt.requested, &prompt.newly_added, is_upgrade);

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("Allow & Activate").strong())
                            .fill(theme::select_bg())
                            .stroke(Stroke::new(1.0, theme::select())),
                    )
                    .clicked()
                {
                    decision = Some(PromptDecision::Allow);
                }
                if ui
                    .add(egui::Button::new(RichText::new("Deny").color(theme::error())))
                    .clicked()
                {
                    decision = Some(PromptDecision::Deny);
                }
            });
        });

    decision
}

/// Renders a floating modal Permission Review dialog when an enabled user addon
/// requires capability approval.
pub fn show_permission_modal(
    ctx: &egui::Context,
    prompt: &PendingPermissionPrompt,
) -> Option<PromptDecision> {
    let mut decision = None;
    let is_upgrade = prompt.newly_added.len() < prompt.requested.len();

    let modal_resp = egui::Modal::new(egui::Id::new(("addon_permission_modal", &prompt.addon_id)))
        .show(ctx, |ui| {
            ui.set_width(440.0_f32.min((ctx.content_rect().width() - 40.0).max(300.0)));
            ui.horizontal(|ui| {
                let (icon_r, _) = ui.allocate_exact_size(Vec2::splat(18.0), egui::Sense::hover());
                ti::paint(ui.painter(), icon_r, "shield-lock", theme::warn());
                let title = if is_upgrade {
                    "Addon Requests New Permissions"
                } else {
                    "Review Addon Permissions"
                };
                ui.label(RichText::new(title).strong().size(15.0));
            });

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(&prompt.addon_name).strong());
                ui.label(
                    RichText::new(format!("v{} · {}", prompt.version, prompt.source_label))
                        .small()
                        .color(theme::text_dim()),
                );
                if !prompt.author.is_empty() {
                    ui.label(
                        RichText::new(format!("by {}", prompt.author))
                            .small()
                            .color(theme::text_dim()),
                    );
                }
            });
            ui.label(
                RichText::new(&prompt.addon_id)
                    .small()
                    .monospace()
                    .color(theme::text_dim()),
            );

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "This programmable Luau addon runs inside a sandboxed VM and requests the following capabilities:",
                )
                .small()
                .color(theme::text_dim()),
            );
            ui.add_space(6.0);

            draw_capability_rows(ui, &prompt.requested, &prompt.newly_added, is_upgrade);

            ui.add_space(10.0);
            ui.separator();
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Decide Later").clicked() {
                    decision = Some(PromptDecision::Dismiss);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("Allow").strong())
                                .fill(theme::select_bg())
                                .stroke(Stroke::new(1.0, theme::select())),
                        )
                        .clicked()
                    {
                        decision = Some(PromptDecision::Allow);
                    }
                    if ui
                        .add(egui::Button::new(RichText::new("Deny").color(theme::error())))
                        .clicked()
                    {
                        decision = Some(PromptDecision::Deny);
                    }
                });
            });
        });

    if decision.is_none() && modal_resp.should_close() {
        decision = Some(PromptDecision::Dismiss);
    }
    decision
}

fn draw_capability_rows(
    ui: &mut egui::Ui,
    requested: &BTreeSet<Capability>,
    newly_added: &BTreeSet<Capability>,
    highlight_new: bool,
) {
    for cap in requested {
        let is_new = highlight_new && newly_added.contains(cap);
        egui::Frame::new()
            .fill(theme::panel_dark())
            .stroke(Stroke::new(
                1.0,
                if is_new {
                    theme::warn().gamma_multiply(0.6)
                } else {
                    theme::divider()
                },
            ))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(Margin::symmetric(8, 5))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(cap.title()).strong().size(12.0));
                    ui.label(
                        RichText::new(cap.id())
                            .small()
                            .monospace()
                            .color(theme::text_dim()),
                    );
                    if is_new {
                        ui.label(RichText::new("NEW").small().strong().color(theme::warn()));
                    }
                });
                ui.label(RichText::new(cap.description()).small().color(theme::text_dim()));
            });
        ui.add_space(3.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(list: &[Capability]) -> BTreeSet<Capability> {
        list.iter().copied().collect()
    }

    #[test]
    fn builtins_and_empty_caps_are_auto_granted() {
        let store = PermissionStore::default();
        let all = caps(Capability::ALL);
        assert_eq!(
            store.check("rustudio.builtin", true, &all),
            PermissionStatus::Granted(all.clone())
        );
        assert_eq!(
            store.check("user.nocaps", false, &BTreeSet::new()),
            PermissionStatus::Granted(BTreeSet::new())
        );
    }

    #[test]
    fn user_addon_requires_review_and_reprompts_on_capability_escalation() {
        let mut store = PermissionStore::default();
        let initial = caps(&[Capability::Commands, Capability::Notifications]);

        // Unseen user addon must prompt.
        assert_eq!(
            store.check("acme.tools", false, &initial),
            PermissionStatus::NeedsReview {
                requested: initial.clone(),
                newly_added: initial.clone(),
            }
        );

        // Approving persists the grant and satisfies future checks.
        store.set_allowed("acme.tools", &initial);
        assert_eq!(
            store.check("acme.tools", false, &initial),
            PermissionStatus::Granted(initial.clone())
        );

        // Requesting a subset stays granted without re-prompting.
        let subset = caps(&[Capability::Commands]);
        assert_eq!(
            store.check("acme.tools", false, &subset),
            PermissionStatus::Granted(subset)
        );

        // Updating manifest to add `storage` MUST re-prompt with `newly_added = {storage}`.
        let escalated = caps(&[
            Capability::Commands,
            Capability::Notifications,
            Capability::Storage,
        ]);
        assert_eq!(
            store.check("acme.tools", false, &escalated),
            PermissionStatus::NeedsReview {
                requested: escalated.clone(),
                newly_added: caps(&[Capability::Storage]),
            }
        );

        // Denying persists denial and round-trips through JSON.
        store.set_denied("acme.tools", &escalated);
        let json = store.to_json_pretty().unwrap();
        let restored = PermissionStore::from_json(&json).expect("valid JSON");
        assert_eq!(
            restored.check("acme.tools", false, &escalated),
            PermissionStatus::Denied {
                requested: escalated.clone()
            }
        );

        // Revoking forces a fresh review.
        let mut restored = restored;
        assert!(restored.revoke("acme.tools"));
        assert!(matches!(
            restored.check("acme.tools", false, &escalated),
            PermissionStatus::NeedsReview { .. }
        ));
    }
}
