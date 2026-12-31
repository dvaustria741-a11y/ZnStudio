//! Native Collaborate dialog modeled directly after Roblox Studio's
//! Manage Collaborators window:
//! - Flat Studio dark canvas (no nested cards or pill clutter)
//! - Full-width collaborator search bar with a flat dropdown that always lists
//!   matching Friends first, followed by Users and Groups
//! - Clean 52 px collaborator rows with circular avatars, live Team Create
//!   online presence dots + inline Fly-to / Script links, Studio permission
//!   dropdown (`Play` / `Edit`), and flat hover-highlighted remove button
//! - Exact Studio bottom footer bar: `View all permissions in Creator Hub`,
//!   `Copy Game Link`, and right-aligned `Cancel` / `Save` buttons.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, Sender};
use rustudio_core::time::{Duration, Instant};

use egui::{
    Align, Align2, Color32, FontId, Id, Layout, Margin, Order, Pos2, Rect, RichText,
    Sense, Stroke, StrokeKind, TextureHandle, Vec2,
};
use rustudio_account::cloud::CloudOrigin;
use rustudio_account::collaborators::{
    CollaborateSnapshot, CollaboratorAction, CollaboratorEntry, CollaboratorSearchHit,
    PermissionChange, SubjectKey, SubjectType,
};
use rustudio_account::VersionType;
use rustudio_engine::theme;

use crate::app::Editor;
use crate::cloud_ui::LivePeerInfo;

const SEARCH_DEBOUNCE_MS: u64 = 280;
const COPIED_FEEDBACK_SECS: u64 = 3;

enum CollabMsg {
    Loaded {
        gen: u64,
        universe_id: u64,
        res: Result<CollaborateSnapshot, String>,
    },
    Searched {
        gen: u64,
        query: String,
        res: Result<Vec<CollaboratorSearchHit>, String>,
    },
    Saved {
        gen: u64,
        universe_id: u64,
        granted_edit: bool,
        res: Result<(), String>,
    },
    TeamCreateToggled {
        gen: u64,
        universe_id: u64,
        enabled: bool,
        res: Result<(), String>,
    },
    Avatar(u64, egui::ColorImage),
}

/// Pending unsaved edits before the user clicks Save.
#[derive(Debug, Default, Clone)]
pub struct PendingEdits {
    /// Existing subject -> pending action (`NoAccess` = marked for removal).
    pub actions: HashMap<SubjectKey, CollaboratorAction>,
    /// Newly added subjects not yet saved to Roblox.
    pub added: Vec<CollaboratorEntry>,
}

impl PendingEdits {
    pub fn clear(&mut self) {
        self.actions.clear();
        self.added.clear();
    }

    pub fn is_empty(&self, baseline: &[CollaboratorEntry]) -> bool {
        let (grants, revokes) = self.compute_diff(baseline);
        grants.is_empty() && revokes.is_empty()
    }

    pub fn effective_action(&self, entry: &CollaboratorEntry) -> CollaboratorAction {
        self.actions.get(&entry.key()).copied().unwrap_or(entry.action)
    }

    pub fn add_hit(&mut self, baseline: &[CollaboratorEntry], hit: &CollaboratorSearchHit) {
        let key = hit.key();
        let default_action = match hit.subject_type {
            SubjectType::Group => CollaboratorAction::Play,
            _ => CollaboratorAction::Edit,
        };
        if let Some(existing) = baseline.iter().find(|e| e.key() == key) {
            if self.effective_action(existing) == CollaboratorAction::NoAccess {
                self.actions.remove(&key);
            }
            return;
        }
        if self.added.iter().any(|e| e.key() == key) {
            return;
        }
        let allowed_actions = match hit.subject_type {
            SubjectType::Group => vec![CollaboratorAction::Play],
            _ => vec![CollaboratorAction::Play, CollaboratorAction::Edit],
        };
        let action = if allowed_actions.contains(&default_action) {
            default_action
        } else {
            allowed_actions.first().copied().unwrap_or(CollaboratorAction::Play)
        };
        self.added.push(CollaboratorEntry {
            subject_type: hit.subject_type,
            subject_id: hit.subject_id,
            name: hit.name.clone(),
            display_name: (!hit.display_name.is_empty() && hit.display_name != hit.name)
                .then(|| hit.display_name.clone()),
            group_id: (hit.subject_type == SubjectType::Group).then_some(hit.subject_id),
            group_name: (hit.subject_type == SubjectType::Group).then(|| hit.name.clone()),
            role_rank: None,
            action,
            allowed_actions,
            is_owner: false,
        });
    }

    pub fn set_action(
        &mut self,
        baseline: &[CollaboratorEntry],
        key: SubjectKey,
        action: CollaboratorAction,
    ) {
        if let Some(existing) = baseline.iter().find(|e| e.key() == key) {
            if existing.is_owner {
                return;
            }
            if action == existing.action {
                self.actions.remove(&key);
            } else {
                self.actions.insert(key, action);
            }
            return;
        }
        if action == CollaboratorAction::NoAccess {
            self.added.retain(|e| e.key() != key);
        } else if let Some(entry) = self.added.iter_mut().find(|e| e.key() == key) {
            entry.action = action;
        }
    }

    pub fn compute_diff(
        &self,
        baseline: &[CollaboratorEntry],
    ) -> (Vec<PermissionChange>, Vec<PermissionChange>) {
        let mut grants = Vec::new();
        let mut revokes = Vec::new();
        for entry in baseline {
            if entry.is_owner {
                continue;
            }
            let key = entry.key();
            let Some(&next) = self.actions.get(&key) else {
                continue;
            };
            if next == entry.action {
                continue;
            }
            if entry.action != CollaboratorAction::NoAccess {
                revokes.push(PermissionChange {
                    subject_type: entry.subject_type,
                    subject_id: entry.subject_id,
                    action: entry.action,
                });
            }
            if next != CollaboratorAction::NoAccess {
                grants.push(PermissionChange {
                    subject_type: entry.subject_type,
                    subject_id: entry.subject_id,
                    action: next,
                });
            }
        }
        for entry in &self.added {
            if entry.action != CollaboratorAction::NoAccess {
                grants.push(PermissionChange {
                    subject_type: entry.subject_type,
                    subject_id: entry.subject_id,
                    action: entry.action,
                });
            }
        }
        (grants, revokes)
    }

    pub fn dirty_count(&self, baseline: &[CollaboratorEntry]) -> usize {
        let modified = baseline
            .iter()
            .filter(|e| !e.is_owner && self.actions.get(&e.key()).is_some_and(|&a| a != e.action))
            .count();
        modified + self.added.len()
    }
}

/// Partitioned search dropdown results with Friends always ranked first.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct GroupedSearchHits {
    pub friends: Vec<CollaboratorSearchHit>,
    pub users: Vec<CollaboratorSearchHit>,
    pub groups: Vec<CollaboratorSearchHit>,
}

impl GroupedSearchHits {
    pub fn is_empty(&self) -> bool {
        self.friends.is_empty() && self.users.is_empty() && self.groups.is_empty()
    }
}

/// Filters and ranks search candidates so matching Friends always appear first
/// (exact -> prefix -> substring), followed by non-friend Users, then Groups.
pub(crate) fn rank_search_hits(
    query: &str,
    friends: &[CollaboratorSearchHit],
    remote: &[CollaboratorSearchHit],
) -> GroupedSearchHits {
    let q = query.trim().to_lowercase();
    let match_rank = |h: &CollaboratorSearchHit| -> Option<u8> {
        if q.is_empty() {
            return Some(2);
        }
        let n = h.name.to_lowercase();
        let d = h.display_name.to_lowercase();
        if n == q || d == q {
            Some(0)
        } else if n.starts_with(&q) || d.starts_with(&q) {
            Some(1)
        } else if n.contains(&q) || d.contains(&q) {
            Some(2)
        } else {
            None
        }
    };

    let mut friend_ids: HashSet<u64> = HashSet::new();
    let mut matched_friends: Vec<(u8, CollaboratorSearchHit)> = Vec::new();
    for f in friends {
        friend_ids.insert(f.subject_id);
        if let Some(rank) = match_rank(f) {
            matched_friends.push((rank, f.clone()));
        }
    }
    matched_friends.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.display_name.to_lowercase().cmp(&b.1.display_name.to_lowercase()))
            .then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase()))
    });

    let mut seen: HashSet<SubjectKey> = HashSet::new();
    let mut out = GroupedSearchHits::default();
    for (_, f) in matched_friends.into_iter().take(6) {
        if seen.insert(f.key()) {
            out.friends.push(f);
        }
    }

    if !q.is_empty() {
        let mut users: Vec<(u8, CollaboratorSearchHit)> = Vec::new();
        let mut groups: Vec<(u8, CollaboratorSearchHit)> = Vec::new();
        for h in remote {
            if !seen.insert(h.key()) {
                continue;
            }
            let rank = match_rank(h).unwrap_or(3);
            match h.subject_type {
                SubjectType::User => {
                    if friend_ids.contains(&h.subject_id) {
                        let mut f = h.clone();
                        f.is_friend = true;
                        out.friends.push(f);
                    } else {
                        users.push((rank, h.clone()));
                    }
                }
                SubjectType::Group => groups.push((rank, h.clone())),
                SubjectType::Roleset => {}
            }
        }
        users.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase()))
        });
        groups.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase()))
        });
        out.users = users.into_iter().take(6).map(|(_, h)| h).collect();
        out.groups = groups.into_iter().take(4).map(|(_, h)| h).collect();
    }

    out
}

/// Persistent UI state for the Collaborate dialog, stored on [`Editor`].
pub struct CollaborateState {
    tx: Sender<CollabMsg>,
    rx: Receiver<CollabMsg>,
    was_open: bool,
    loaded_universe: Option<u64>,
    load_gen: u64,
    loading: bool,
    load_error: Option<String>,
    snapshot: Option<CollaborateSnapshot>,
    pending: PendingEdits,

    saving: bool,
    toggling_tc: bool,
    confirm_disable_tc: bool,
    /// When `Some(universe_id)`, automatically join the live Team Create session
    /// once the reloaded snapshot confirms Team Create is enabled (e.g. right
    /// after granting `Edit` access to a collaborator).
    join_after_load: Option<u64>,
    status_err: Option<String>,
    copied_at: Option<Instant>,

    search_query: String,
    search_open: bool,
    search_gen: u64,
    searching: bool,
    search_dirty_at: Option<Instant>,
    search_sent_query: String,
    search_results: Vec<CollaboratorSearchHit>,
    search_error: Option<String>,

    avatars: HashMap<u64, TextureHandle>,
    avatars_asked: HashSet<u64>,
    #[cfg(target_arch = "wasm32")]
    repaint_ctx: Option<egui::Context>,
}

impl Default for CollaborateState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            was_open: false,
            loaded_universe: None,
            load_gen: 0,
            loading: false,
            load_error: None,
            snapshot: None,
            pending: PendingEdits::default(),
            saving: false,
            toggling_tc: false,
            confirm_disable_tc: false,
            join_after_load: None,
            status_err: None,
            copied_at: None,
            search_query: String::new(),
            search_open: false,
            search_gen: 0,
            searching: false,
            search_dirty_at: None,
            search_sent_query: String::new(),
            search_results: Vec::new(),
            search_error: None,
            avatars: HashMap::new(),
            avatars_asked: HashSet::new(),
            #[cfg(target_arch = "wasm32")]
            repaint_ctx: None,
        }
    }
}

impl CollaborateState {
    fn reset_for_universe(&mut self, universe_id: Option<u64>) {
        self.loaded_universe = universe_id;
        self.snapshot = None;
        self.load_error = None;
        self.pending.clear();
        self.confirm_disable_tc = false;
        self.join_after_load = None;
        self.status_err = None;
        self.copied_at = None;
        self.search_query.clear();
        self.search_open = false;
        self.search_sent_query.clear();
        self.search_results.clear();
        self.search_error = None;
        self.search_dirty_at = None;
        self.searching = false;
    }
}

fn monogram_color(id: u64) -> Color32 {
    const PALETTE: [Color32; 8] = [
        Color32::from_rgb(56, 118, 212),
        Color32::from_rgb(54, 146, 102),
        Color32::from_rgb(132, 92, 198),
        Color32::from_rgb(198, 114, 54),
        Color32::from_rgb(188, 78, 104),
        Color32::from_rgb(48, 142, 156),
        Color32::from_rgb(164, 130, 52),
        Color32::from_rgb(84, 104, 198),
    ];
    PALETTE[(id as usize) % PALETTE.len()]
}

fn draw_avatar(
    ui: &mut egui::Ui,
    avatars: &HashMap<u64, TextureHandle>,
    subject_type: SubjectType,
    id: u64,
    name: &str,
    size: f32,
    presence: Option<bool>, // Some(true) = active online, Some(false) = idle
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::empty());
    let p = ui.painter();
    if subject_type == SubjectType::User {
        if let Some(tex) = avatars.get(&id) {
            p.image(
                tex.id(),
                rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            p.circle_filled(rect.center(), size * 0.5, monogram_color(id));
            let initial = name
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "?".into());
            p.text(
                rect.center(),
                Align2::CENTER_CENTER,
                initial,
                FontId::proportional(size * 0.44),
                Color32::WHITE,
            );
        }
    } else {
        p.circle_filled(rect.center(), size * 0.5, theme::panel_alt());
        let icon_name = if subject_type == SubjectType::Group {
            "users-group"
        } else {
            "shield"
        };
        rustudio_engine::ti::paint(p, rect.shrink(size * 0.24), icon_name, theme::text_dim());
    }

    if let Some(active) = presence {
        let dot_r = (size * 0.14).clamp(4.0, 5.0);
        let c = Pos2::new(rect.max.x - dot_r + 1.0, rect.max.y - dot_r + 1.0);
        p.circle_filled(c, dot_r + 1.5, theme::panel());
        p.circle_filled(
            c,
            dot_r,
            if active {
                theme::success()
            } else {
                theme::text_dim()
            },
        );
    }
}

impl Editor {
    fn collaborate_request_avatars(&mut self, user_ids: Vec<u64>) {
        let missing: Vec<u64> = user_ids
            .into_iter()
            .filter(|&id| id > 0 && self.collaborate.avatars_asked.insert(id))
            .collect();
        if missing.is_empty() {
            return;
        }
        let factory = self.cloud.factory(self.game.account.shared_client());
        let tx = self.collaborate.tx.clone();
        #[cfg(target_arch = "wasm32")]
        {
            let ctx = self.collaborate.repaint_ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let Some(api) = factory() else { return };
                let Ok(urls) = api.user_headshot_urls_async(&missing).await else { return };
                for (uid, url) in urls {
                    let Ok(bytes) = api.image_async(&url).await else { continue };
                    let Ok(img) = image::load_from_memory(&bytes) else { continue };
                    let rgba = img.thumbnail(48, 48).to_rgba8();
                    let size = [rgba.width() as usize, rgba.height() as usize];
                    let ci = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                    let _ = tx.send(CollabMsg::Avatar(uid, ci));
                    if let Some(c) = &ctx {
                        c.request_repaint();
                    }
                }
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || {
            let Some(api) = factory() else { return };
            let Ok(urls) = api.user_headshot_urls(&missing) else { return };
            for (uid, url) in urls {
                let Ok(bytes) = api.image(&url) else { continue };
                let Ok(img) = image::load_from_memory(&bytes) else { continue };
                let rgba = img.thumbnail(48, 48).to_rgba8();
                let size = [rgba.width() as usize, rgba.height() as usize];
                let ci = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                let _ = tx.send(CollabMsg::Avatar(uid, ci));
            }
        });
    }

    fn collaborate_start_load(&mut self, universe_id: u64, origin: Option<CloudOrigin>) {
        self.collaborate.load_gen = self.collaborate.load_gen.wrapping_add(1);
        let gen = self.collaborate.load_gen;
        self.collaborate.loaded_universe = Some(universe_id);
        self.collaborate.loading = true;
        self.collaborate.load_error = None;
        let current_user_id = self
            .game
            .account
            .shared_client()
            .and_then(|c| c.try_lock().ok().and_then(|g| g.as_ref().map(|cl| cl.user_id())));
        let factory = self.cloud.factory(self.game.account.shared_client());
        let tx = self.collaborate.tx.clone();
        #[cfg(target_arch = "wasm32")]
        {
            let ctx = self.collaborate.repaint_ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let res = match factory() {
                    Some(api) => api
                        .fetch_collaborators_async(universe_id, origin.as_ref(), current_user_id)
                        .await
                        .map_err(|e| e.to_string()),
                    None => Err("Sign in to Roblox to manage collaborators.".into()),
                };
                let _ = tx.send(CollabMsg::Loaded {
                    gen,
                    universe_id,
                    res,
                });
                if let Some(c) = &ctx {
                    c.request_repaint();
                }
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || {
            let res = match factory() {
                Some(api) => api
                    .fetch_collaborators(universe_id, origin.as_ref(), current_user_id)
                    .map_err(|e| e.to_string()),
                None => Err("Sign in to Roblox to manage collaborators.".into()),
            };
            let _ = tx.send(CollabMsg::Loaded {
                gen,
                universe_id,
                res,
            });
        });
    }

    fn collaborate_start_search(&mut self, query: String) {
        self.collaborate.search_gen = self.collaborate.search_gen.wrapping_add(1);
        let gen = self.collaborate.search_gen;
        self.collaborate.searching = true;
        self.collaborate.search_error = None;
        self.collaborate.search_sent_query = query.clone();
        let factory = self.cloud.factory(self.game.account.shared_client());
        let tx = self.collaborate.tx.clone();
        #[cfg(target_arch = "wasm32")]
        {
            let ctx = self.collaborate.repaint_ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let res = match factory() {
                    Some(api) => api
                        .search_collaborators_async(&query)
                        .await
                        .map_err(|e| e.to_string()),
                    None => Err("Sign in to search collaborators.".into()),
                };
                let _ = tx.send(CollabMsg::Searched { gen, query, res });
                if let Some(c) = &ctx {
                    c.request_repaint();
                }
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || {
            let res = match factory() {
                Some(api) => api.search_collaborators(&query).map_err(|e| e.to_string()),
                None => Err("Sign in to search collaborators.".into()),
            };
            let _ = tx.send(CollabMsg::Searched { gen, query, res });
        });
    }

    fn collaborate_start_save(&mut self, universe_id: u64) {
        let Some(snap) = self.collaborate.snapshot.as_ref() else { return };
        let (grants, revokes) = self.collaborate.pending.compute_diff(&snap.collaborators);
        if grants.is_empty() && revokes.is_empty() {
            return;
        }
        let granted_edit = grants
            .iter()
            .any(|g| g.action == CollaboratorAction::Edit);
        self.collaborate.load_gen = self.collaborate.load_gen.wrapping_add(1);
        let gen = self.collaborate.load_gen;
        self.collaborate.saving = true;
        self.collaborate.status_err = None;
        let factory = self.cloud.factory(self.game.account.shared_client());
        let tx = self.collaborate.tx.clone();
        #[cfg(target_arch = "wasm32")]
        {
            let ctx = self.collaborate.repaint_ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let res = match factory() {
                    Some(api) => api
                        .save_collaborator_changes_async(universe_id, &grants, &revokes)
                        .await
                        .map_err(|e| e.to_string()),
                    None => Err("Sign in to save collaborator changes.".into()),
                };
                let _ = tx.send(CollabMsg::Saved {
                    gen,
                    universe_id,
                    granted_edit,
                    res,
                });
                if let Some(c) = &ctx {
                    c.request_repaint();
                }
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || {
            let res = match factory() {
                Some(api) => api
                    .save_collaborator_changes(universe_id, &grants, &revokes)
                    .map_err(|e| e.to_string()),
                None => Err("Sign in to save collaborator changes.".into()),
            };
            let _ = tx.send(CollabMsg::Saved {
                gen,
                universe_id,
                granted_edit,
                res,
            });
        });
    }

    fn collaborate_start_tc_toggle(&mut self, universe_id: u64, enabled: bool) {
        self.collaborate.load_gen = self.collaborate.load_gen.wrapping_add(1);
        let gen = self.collaborate.load_gen;
        self.collaborate.toggling_tc = true;
        self.collaborate.confirm_disable_tc = false;
        self.collaborate.status_err = None;
        let factory = self.cloud.factory(self.game.account.shared_client());
        let tx = self.collaborate.tx.clone();
        #[cfg(target_arch = "wasm32")]
        {
            let ctx = self.collaborate.repaint_ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let res = match factory() {
                    Some(api) => api
                        .set_team_create_enabled_async(universe_id, enabled)
                        .await
                        .map_err(|e| e.to_string()),
                    None => Err("Sign in to update Team Create.".into()),
                };
                let _ = tx.send(CollabMsg::TeamCreateToggled {
                    gen,
                    universe_id,
                    enabled,
                    res,
                });
                if let Some(c) = &ctx {
                    c.request_repaint();
                }
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || {
            let res = match factory() {
                Some(api) => api
                    .set_team_create_enabled(universe_id, enabled)
                    .map_err(|e| e.to_string()),
                None => Err("Sign in to update Team Create.".into()),
            };
            let _ = tx.send(CollabMsg::TeamCreateToggled {
                gen,
                universe_id,
                enabled,
                res,
            });
        });
    }

    /// Switches into the live Team Create session for `universe_id` (or opens
    /// the save-before-joining confirmation if the current place has unsaved
    /// local edits) when Team Create is enabled on the open place and we are
    /// not already in or joining a live session.
    fn maybe_auto_join_team_create(
        &mut self,
        universe_id: u64,
        origin: Option<&CloudOrigin>,
    ) -> bool {
        if self.live_session_open()
            || self.cloud.join.is_some()
            || self.cloud_upload_pending()
            || self.confirm_discard.is_some()
            || self.confirm_saving.is_some()
        {
            return false;
        }
        if !origin.is_some_and(|o| o.universe_id == universe_id) {
            return false;
        }
        self.join_current_team_create();
        true
    }

    fn collaborate_poll(&mut self, ctx: &egui::Context, origin: Option<CloudOrigin>) {
        let mut need_avatars: Vec<u64> = Vec::new();
        let mut reload_universe: Option<u64> = None;
        while let Ok(msg) = self.collaborate.rx.try_recv() {
            match msg {
                CollabMsg::Loaded {
                    gen,
                    universe_id,
                    res,
                } => {
                    if gen != self.collaborate.load_gen {
                        continue;
                    }
                    self.collaborate.loading = false;
                    let pending_join = self.collaborate.join_after_load == Some(universe_id);
                    if pending_join {
                        self.collaborate.join_after_load = None;
                    }
                    match res {
                        Ok(snap) => {
                            for c in &snap.collaborators {
                                if c.subject_type == SubjectType::User {
                                    need_avatars.push(c.subject_id);
                                }
                            }
                            for f in snap.friends.iter().take(40) {
                                need_avatars.push(f.subject_id);
                            }
                            for m in &snap.active_members {
                                need_avatars.push(m.user_id);
                            }
                            if let Some(enabled) = snap.team_create_enabled {
                                if let Some((u, st)) = self.cloud.status.as_mut() {
                                    if *u == universe_id {
                                        st.enabled = Some(enabled);
                                    }
                                }
                            }
                            let tc_on = snap.team_create_enabled == Some(true);
                            if self.collaborate.loaded_universe == Some(universe_id) {
                                self.collaborate.snapshot = Some(snap);
                                self.collaborate.load_error = None;
                            }
                            if pending_join && tc_on {
                                if self.maybe_auto_join_team_create(universe_id, origin.as_ref()) {
                                    self.cloud.live_collaborators_open = false;
                                }
                            }
                        }
                        Err(e) => {
                            self.collaborate.load_error = Some(e);
                        }
                    }
                }
                CollabMsg::Searched { gen, query, res } => {
                    if gen != self.collaborate.search_gen
                        || query.trim() != self.collaborate.search_query.trim()
                    {
                        continue;
                    }
                    self.collaborate.searching = false;
                    match res {
                        Ok(hits) => {
                            for h in &hits {
                                if h.subject_type == SubjectType::User {
                                    need_avatars.push(h.subject_id);
                                }
                            }
                            self.collaborate.search_results = hits;
                            self.collaborate.search_error = None;
                        }
                        Err(e) => {
                            self.collaborate.search_error = Some(e);
                        }
                    }
                }
                CollabMsg::Saved {
                    gen,
                    universe_id,
                    granted_edit,
                    res,
                } => {
                    if gen != self.collaborate.load_gen {
                        continue;
                    }
                    self.collaborate.saving = false;
                    match res {
                        Ok(()) => {
                            self.collaborate.pending.clear();
                            self.collaborate.status_err = None;
                            if granted_edit
                                && !self.live_session_open()
                                && self.cloud.join.is_none()
                            {
                                self.collaborate.join_after_load = Some(universe_id);
                            }
                            reload_universe = Some(universe_id);
                        }
                        Err(e) => {
                            self.collaborate.status_err = Some(e);
                        }
                    }
                }
                CollabMsg::TeamCreateToggled {
                    gen,
                    universe_id,
                    enabled,
                    res,
                } => {
                    if gen != self.collaborate.load_gen {
                        continue;
                    }
                    self.collaborate.toggling_tc = false;
                    match res {
                        Ok(()) => {
                            self.collaborate.status_err = None;
                            if let Some((u, st)) = self.cloud.status.as_mut() {
                                if *u == universe_id {
                                    st.enabled = Some(enabled);
                                }
                            }
                            if self.collaborate.loaded_universe == Some(universe_id) {
                                if let Some(snap) = self.collaborate.snapshot.as_mut() {
                                    snap.team_create_enabled = Some(enabled);
                                }
                            }
                            reload_universe = Some(universe_id);
                            if enabled {
                                // Match Roblox Studio: enabling Team Create on a
                                // non-live place immediately switches into (or
                                // prompts to save before joining) the live session.
                                self.maybe_auto_join_team_create(universe_id, origin.as_ref());
                            } else {
                                self.collaborate.join_after_load = None;
                            }
                        }
                        Err(e) => {
                            self.collaborate.status_err = Some(e);
                        }
                    }
                }
                CollabMsg::Avatar(uid, img) => {
                    let tex = ctx.load_texture(
                        format!("collab-avatar-{uid}"),
                        img,
                        egui::TextureOptions::LINEAR,
                    );
                    self.collaborate.avatars.insert(uid, tex);
                }
            }
        }
        if !need_avatars.is_empty() {
            self.collaborate_request_avatars(need_avatars);
        }
        if let Some(uid) = reload_universe {
            self.collaborate_start_load(uid, origin);
        }
        if self.collaborate.loading
            || self.collaborate.saving
            || self.collaborate.toggling_tc
            || self.collaborate.searching
            || self.collaborate.join_after_load.is_some()
            || self
                .collaborate
                .copied_at
                .is_some_and(|t| t.elapsed() < Duration::from_secs(COPIED_FEEDBACK_SECS))
        {
            ctx.request_repaint_after(Duration::from_millis(60));
        }
    }

    /// Studio's Manage Collaborators window (`self.cloud.live_collaborators_open`).
    pub fn collaborate_window(&mut self, ctx: &egui::Context) {
        #[cfg(target_arch = "wasm32")]
        {
            self.collaborate.repaint_ctx = Some(ctx.clone());
        }
        if !self.cloud.live_collaborators_open {
            self.collaborate.was_open = false;
            // Finish any in-flight toggle/save/post-save join even if the user
            // closed the Collaborate window right after clicking.
            if self.collaborate.toggling_tc
                || self.collaborate.saving
                || self.collaborate.join_after_load.is_some()
            {
                let (_, origin) = self.live_universe_and_origin();
                self.collaborate_poll(ctx, origin);
            }
            return;
        }

        let (universe_id, origin) = self.live_universe_and_origin();
        let signed_in = self.game.account.signed_in();
        let peers = self.live_peer_infos();
        let in_live_session = self.live_session_open();

        if !peers.is_empty() {
            self.collaborate_request_avatars(peers.iter().map(|p| p.user_id).collect());
        }

        let just_opened = !self.collaborate.was_open;
        self.collaborate.was_open = true;
        if universe_id != self.collaborate.loaded_universe {
            self.collaborate.reset_for_universe(universe_id);
        }
        if signed_in {
            if let Some(uid) = universe_id {
                if just_opened
                    || (self.collaborate.snapshot.is_none()
                        && !self.collaborate.loading
                        && self.collaborate.load_error.is_none())
                {
                    self.collaborate_start_load(uid, origin.clone());
                }
            }
        }

        self.collaborate_poll(ctx, origin.clone());
        if let Some(dirty_at) = self.collaborate.search_dirty_at {
            let trimmed = self.collaborate.search_query.trim().to_string();
            if trimmed.len() < 2 {
                self.collaborate.search_dirty_at = None;
                self.collaborate.search_results.clear();
                self.collaborate.search_sent_query.clear();
                self.collaborate.searching = false;
            } else if dirty_at.elapsed() >= Duration::from_millis(SEARCH_DEBOUNCE_MS) {
                self.collaborate.search_dirty_at = None;
                if trimmed != self.collaborate.search_sent_query {
                    self.collaborate_start_search(trimmed);
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
        }

        let mut open = self.cloud.live_collaborators_open;
        let mut want_close = false;
        let mut want_refresh = false;
        let mut want_sign_in = false;
        let mut want_publish = false;
        let mut want_join_tc = false;
        let mut want_save = false;
        let mut want_tc_toggle: Option<bool> = None;
        let mut fly_cframe: Option<rbx_types::CFrame> = None;
        let mut open_script_guid: Option<(String, Option<usize>)> = None;
        let mut open_url: Option<String> = None;
        let mut copy_link: Option<String> = None;

        // Map live peers by user_id for clean inline presence on collaborator rows.
        let peer_by_uid: HashMap<u64, &LivePeerInfo> =
            peers.iter().map(|p| (p.user_id, p)).collect();

        let place_id = origin
            .as_ref()
            .map(|o| o.place_id)
            .or_else(|| self.live_team_create_place());

        let dark = theme::is_dark();
        let footer_bg = if dark { theme::panel_dark() } else { theme::faint_bg() };
        let screen = ctx.content_rect();
        let max_size = (screen.size() - Vec2::new(32.0, 48.0)).max(Vec2::new(360.0, 320.0));
        let def_size = Vec2::new(640.0, 490.0).min(max_size);
        let def_pos = screen.center() - def_size * 0.5;

        let window_frame = egui::Frame::window(&ctx.global_style())
            .fill(theme::panel())
            .stroke(Stroke::new(1.0, theme::divider()))
            .inner_margin(Margin::ZERO);

        egui::Window::new("Manage Collaborators")
            .id(Id::new("live_collaborators_window"))
            .collapsible(false)
            .resizable(true)
            .default_pos(def_pos)
            .default_size(def_size)
            .min_size(Vec2::new(480.0, 360.0).min(max_size))
            .max_size(max_size)
            .constrain_to(screen)
            .frame(window_frame)
            .open(&mut open)
            .show(ctx, |ui| {
                // -------------------------------- Signed-out / Local gates
                if !signed_in {
                    self.draw_empty_gate(
                        ui,
                        "users",
                        "Sign In to Collaborate",
                        "Sign in to Roblox to manage collaborators and Team Create for this experience.",
                        "Sign In",
                        &mut want_sign_in,
                    );
                    return;
                }
                let Some(uid) = universe_id else {
                    self.draw_empty_gate(
                        ui,
                        "cloud-upload",
                        "Save to Roblox to Collaborate",
                        "Save this place to Roblox to add collaborators and edit together with Team Create.",
                        "Save to Roblox",
                        &mut want_publish,
                    );
                    return;
                };

                let footer_h = 52.0;
                let pad_x = 24.0;
                let content_h = (ui.available_height() - footer_h).max(160.0);

                // -------------------------------- Main content area
                let content_rect = Rect::from_min_size(
                    ui.cursor().min,
                    Vec2::new(ui.available_width(), content_h),
                );
                let _ = ui.allocate_rect(content_rect, Sense::empty());
                let mut body_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(content_rect.shrink2(Vec2::new(pad_x, 0.0)))
                        .layout(Layout::top_down(Align::Min)),
                );

                body_ui.add_space(16.0);

                // 1. Search bar (always at top like Studio's CollaboratorSearchWidget)
                let can_manage = self
                    .collaborate
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.can_manage);
                let search_bar_rect = self.draw_studio_search_bar(&mut body_ui, can_manage);

                body_ui.add_space(14.0);

                // 2. Collaborators section header + subtle inline Team Create toggle
                let snap_opt = self.collaborate.snapshot.clone();
                let tc_enabled = snap_opt.as_ref().and_then(|s| s.team_create_enabled);
                let header_busy = self.collaborate.toggling_tc || self.collaborate.saving;
                body_ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Collaborators")
                            .size(14.0)
                            .strong()
                            .color(theme::text()),
                    );
                    if self.collaborate.loading {
                        ui.add_space(6.0);
                        ui.add(egui::Spinner::new().size(13.0));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if can_manage {
                            if let Some(on) = tc_enabled {
                                let mut checked = on;
                                if ui
                                    .add_enabled(
                                        !header_busy,
                                        egui::Checkbox::new(
                                            &mut checked,
                                            RichText::new("Team Create")
                                                .size(12.5)
                                                .color(theme::text_dim()),
                                        ),
                                    )
                                    .changed()
                                {
                                    if checked {
                                        want_tc_toggle = Some(true);
                                    } else {
                                        self.collaborate.confirm_disable_tc = true;
                                    }
                                }
                            }
                        } else if tc_enabled == Some(true) || in_live_session {
                            ui.label(
                                RichText::new(if in_live_session {
                                    "Team Create · Live"
                                } else {
                                    "Team Create"
                                })
                                .size(12.0)
                                .color(theme::text_dim()),
                            );
                        }
                    });
                });

                // Prominent banner when Team Create is enabled on Roblox but the
                // editor is still on a static/local copy (e.g. after canceling
                // a save prompt or saving over a Team Create place).
                if !in_live_session && !self.collaborate.confirm_disable_tc && tc_enabled == Some(true) {
                    body_ui.add_space(6.0);
                    egui::Frame::new()
                        .fill(theme::panel_alt())
                        .stroke(Stroke::new(1.0, theme::divider()))
                        .corner_radius(4.0)
                        .inner_margin(Margin::symmetric(10, 7))
                        .show(&mut body_ui, |ui| {
                            ui.horizontal(|ui| {
                                if self.cloud.join.is_some() {
                                    ui.add(egui::Spinner::new().size(13.0));
                                    ui.label(
                                        RichText::new("Joining live Team Create session…")
                                            .size(12.0)
                                            .color(theme::text()),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new(
                                            "Team Create is on — you're editing a local copy.",
                                        )
                                        .size(12.0)
                                        .color(theme::warn()),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        let join_busy =
                                            header_busy || self.cloud_upload_pending();
                                        let fill = if join_busy {
                                            theme::panel_dark()
                                        } else {
                                            theme::accent()
                                        };
                                        let fg = if join_busy {
                                            theme::text_dim()
                                        } else {
                                            theme::text_on(fill)
                                        };
                                        if ui
                                            .add_enabled(
                                                !join_busy,
                                                egui::Button::new(
                                                    RichText::new("Join Session")
                                                        .size(12.0)
                                                        .color(fg),
                                                )
                                                .fill(fill),
                                            )
                                            .clicked()
                                        {
                                            want_join_tc = true;
                                        }
                                    });
                                }
                            });
                        });
                }

                // Inline confirmation only when turning Team Create off.
                if self.collaborate.confirm_disable_tc {
                    body_ui.add_space(6.0);
                    body_ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Turn off Team Create and disconnect active editors?")
                                .size(12.0)
                                .color(theme::warn()),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("Cancel").clicked() {
                                self.collaborate.confirm_disable_tc = false;
                            }
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Turn Off")
                                            .size(11.5)
                                            .color(theme::text_on(theme::error())),
                                    )
                                    .fill(theme::error()),
                                )
                                .clicked()
                            {
                                want_tc_toggle = Some(false);
                            }
                        });
                    });
                }

                body_ui.add_space(6.0);
                body_ui.separator();

                // 3. Flat scrollable collaborator list
                let err_reserve = if self.collaborate.status_err.is_some()
                    || self.collaborate.load_error.is_some()
                {
                    24.0
                } else {
                    0.0
                };
                let list_h = (body_ui.available_height() - err_reserve).max(80.0);

                egui::ScrollArea::vertical()
                    .id_salt("collab_list_scroll")
                    .max_height(list_h)
                    .auto_shrink([false, false])
                    .show(&mut body_ui, |ui| {
                        if let Some(snap) = &snap_opt {
                            self.draw_studio_collaborators_list(
                                ui,
                                snap,
                                &peers,
                                &peer_by_uid,
                                &mut fly_cframe,
                                &mut open_script_guid,
                            );
                        } else if self.collaborate.loading {
                            ui.add_space(28.0);
                            ui.vertical_centered(|ui| {
                                ui.spinner();
                            });
                        } else if !peers.is_empty() {
                            self.draw_live_peers_fallback(
                                ui,
                                &peers,
                                &mut fly_cframe,
                                &mut open_script_guid,
                            );
                        }
                    });

                // Subtle inline error line above footer divider (matching Studio's ERROR_COLOR).
                if let Some(err) = self
                    .collaborate
                    .status_err
                    .clone()
                    .or_else(|| self.collaborate.load_error.clone())
                {
                    body_ui.horizontal(|ui| {
                        ui.label(RichText::new(err).size(12.0).color(theme::error()));
                        if self.collaborate.load_error.is_some()
                            && ui.small_button("Retry").clicked()
                        {
                            want_refresh = true;
                        }
                    });
                }

                // 4. Floating Search Dropdown (rendered above the collaborator list)
                if can_manage && self.collaborate.search_open {
                    if let Some(snap) = snap_opt.as_ref() {
                        self.draw_studio_search_dropdown(ui.ctx(), search_bar_rect, snap);
                    }
                }

                // -------------------------------- Studio Footer bar
                let footer_rect = Rect::from_min_size(
                    Pos2::new(content_rect.min.x, content_rect.max.y),
                    Vec2::new(content_rect.width(), footer_h),
                );
                let _ = ui.allocate_rect(footer_rect, Sense::empty());
                ui.painter().rect_filled(footer_rect, 0.0, footer_bg);
                ui.painter().hline(
                    footer_rect.x_range(),
                    footer_rect.min.y,
                    Stroke::new(1.0, theme::divider()),
                );

                let mut footer_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(footer_rect.shrink2(Vec2::new(pad_x, 0.0)))
                        .layout(Layout::left_to_right(Align::Center)),
                );

                // Left: Studio's exact footer links (Creator Hub + Copy Game Link)
                let link_btn = |ui: &mut egui::Ui, text: &str| {
                    ui.add(
                        egui::Button::new(RichText::new(text).size(12.5).color(theme::select()))
                            .frame(false),
                    )
                };
                if link_btn(&mut footer_ui, "View all permissions in Creator Hub").clicked() {
                    open_url = Some(format!(
                        "https://create.roblox.com/dashboard/creations/experiences/{uid}/collaboration"
                    ));
                }
                if let Some(pid) = place_id {
                    footer_ui.label(RichText::new("|").size(12.0).color(theme::divider()));
                    let copied = self
                        .collaborate
                        .copied_at
                        .is_some_and(|t| t.elapsed() < Duration::from_secs(COPIED_FEEDBACK_SECS));
                    let label = if copied { "Copied" } else { "Copy Game Link" };
                    if link_btn(&mut footer_ui, label).clicked() {
                        copy_link = Some(format!("https://www.roblox.com/games/{pid}"));
                    }
                }

                // Right: Studio's exact Cancel / Save ButtonBar
                let dirty_count = snap_opt
                    .as_ref()
                    .map(|s| self.collaborate.pending.dirty_count(&s.collaborators))
                    .unwrap_or(0);
                let busy = self.collaborate.saving || self.collaborate.toggling_tc;
                let save_enabled = can_manage && dirty_count > 0 && !busy;

                footer_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let save_fill = if save_enabled {
                        theme::accent()
                    } else {
                        theme::panel_alt()
                    };
                    let save_fg = if save_enabled {
                        theme::text_on(save_fill)
                    } else {
                        theme::text_dim()
                    };
                    let save_label = if self.collaborate.saving {
                        "Saving…"
                    } else {
                        "Save"
                    };
                    if ui
                        .add_enabled(
                            save_enabled,
                            egui::Button::new(RichText::new(save_label).size(13.0).color(save_fg))
                                .fill(save_fill)
                                .corner_radius(egui::CornerRadius::same(6))
                                .min_size(Vec2::new(84.0, 30.0)),
                        )
                        .clicked()
                    {
                        want_save = true;
                    }
                    ui.add_space(6.0);
                    if ui
                        .add(
                            egui::Button::new(RichText::new("Cancel").size(13.0).color(theme::text()))
                                .fill(if dark { theme::panel_alt() } else { theme::panel() })
                                .stroke(Stroke::new(1.0, theme::divider()))
                                .corner_radius(egui::CornerRadius::same(6))
                                .min_size(Vec2::new(84.0, 30.0)),
                        )
                        .clicked()
                    {
                        self.collaborate.pending.clear();
                        self.collaborate.status_err = None;
                        want_close = true;
                    }
                });
            });

        self.cloud.live_collaborators_open = open && !want_close;

        if want_sign_in {
            self.game.account.open = true;
        }
        if want_publish {
            self.open_roblox_destination(VersionType::Saved);
        }
        if want_join_tc {
            self.join_current_team_create();
        }
        if let Some(uid) = universe_id {
            if want_refresh {
                self.collaborate_start_load(uid, origin.clone());
            }
            if want_save {
                self.collaborate_start_save(uid);
            }
            if let Some(enabled) = want_tc_toggle {
                self.collaborate_start_tc_toggle(uid, enabled);
            }
        }
        if let Some(frame) = fly_cframe {
            self.fly_to_cframe(frame);
        }
        if let Some((guid, line)) = open_script_guid {
            self.open_script_by_guid(&guid, line);
        }
        if let Some(url) = open_url {
            ctx.open_url(egui::OpenUrl::new_tab(url));
        }
        if let Some(link) = copy_link {
            ctx.copy_text(link);
            self.collaborate.copied_at = Some(Instant::now());
        }
    }

    fn draw_empty_gate(
        &self,
        ui: &mut egui::Ui,
        icon: &str,
        heading: &str,
        message: &str,
        button_label: &str,
        clicked: &mut bool,
    ) {
        let dark = theme::is_dark();
        let accent = theme::accent();
        let avail = ui.available_rect_before_wrap();
        let full = Rect::from_min_size(
            avail.min,
            Vec2::new(avail.width().max(320.0), avail.height().max(260.0)),
        );
        ui.allocate_rect(full, Sense::hover());

        let card_w = (full.width() - 48.0).clamp(280.0, 440.0);
        let card_h = 236.0f32.min((full.height() - 32.0).max(200.0));
        let card_rect = Rect::from_center_size(full.center(), Vec2::new(card_w, card_h));

        let card_bg = if dark { theme::panel_dark() } else { theme::faint_bg() };
        let card_border = theme::divider().gamma_multiply(if dark { 0.8 } else { 0.9 });
        let p = ui.painter();
        p.rect_filled(card_rect, egui::CornerRadius::same(12), card_bg);
        p.rect_stroke(
            card_rect,
            egui::CornerRadius::same(12),
            Stroke::new(1.0, card_border),
            StrokeKind::Inside,
        );

        let mut card_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(card_rect.shrink2(Vec2::new(28.0, 22.0)))
                .layout(Layout::top_down(Align::Center)),
        );
        card_ui.add_space(4.0);
        let (badge, _) = card_ui.allocate_exact_size(Vec2::splat(48.0), Sense::hover());
        card_ui.painter().circle_filled(
            badge.center(),
            24.0,
            accent.gamma_multiply(if dark { 0.18 } else { 0.12 }),
        );
        rustudio_engine::ti::paint(
            card_ui.painter(),
            Rect::from_center_size(badge.center(), Vec2::splat(22.0)),
            icon,
            accent,
        );
        card_ui.add_space(12.0);
        card_ui.label(RichText::new(heading).size(15.5).strong().color(theme::text()));
        card_ui.add_space(6.0);
        card_ui.add(
            egui::Label::new(RichText::new(message).size(13.0).color(theme::text_dim())).wrap(),
        );
        card_ui.add_space(18.0);
        if card_ui
            .add(
                egui::Button::new(
                    RichText::new(button_label)
                        .size(13.0)
                        .color(theme::text_on(accent)),
                )
                .fill(accent)
                .corner_radius(egui::CornerRadius::same(6))
                .min_size(Vec2::new(164.0, 34.0)),
            )
            .clicked()
        {
            *clicked = true;
        }
    }

    fn draw_studio_search_bar(&mut self, ui: &mut egui::Ui, enabled: bool) -> Rect {
        let dark = theme::is_dark();
        let h = 34.0;
        let w = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::empty());
        let focused = self.collaborate.search_open;
        let border = if !enabled {
            theme::divider()
        } else if focused {
            theme::select()
        } else {
            theme::divider()
        };
        ui.painter().rect(
            rect,
            6.0,
            if dark { theme::panel_dark() } else { theme::faint_bg() },
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );
        rustudio_engine::ti::paint(
            ui.painter(),
            Rect::from_center_size(Pos2::new(rect.min.x + 17.0, rect.center().y), Vec2::splat(15.0)),
            "search",
            theme::text_dim(),
        );

        let right_pad = if self.collaborate.search_query.is_empty() {
            10.0
        } else {
            28.0
        };
        let text_rect = Rect::from_min_max(
            Pos2::new(rect.min.x + 32.0, rect.min.y + 3.0),
            Pos2::new(rect.max.x - right_pad, rect.max.y - 3.0),
        );
        let hint = if enabled {
            "Add users, groups"
        } else {
            "Only the experience owner can add collaborators"
        };
        let resp = ui.add_enabled_ui(enabled, |ui| {
            ui.put(
                text_rect,
                egui::TextEdit::singleline(&mut self.collaborate.search_query)
                    .hint_text(hint)
                    .frame(egui::Frame::NONE)
                    .desired_width(text_rect.width())
                    .vertical_align(Align::Center),
            )
        }).inner;

        if enabled {
            if resp.gained_focus() || resp.clicked() {
                self.collaborate.search_open = true;
            }
            if resp.changed() {
                self.collaborate.search_open = true;
                self.collaborate.search_dirty_at = Some(Instant::now());
            }
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.collaborate.search_open = false;
            }
            if !self.collaborate.search_query.is_empty() {
                let xr = Rect::from_center_size(
                    Pos2::new(rect.max.x - 14.0, rect.center().y),
                    Vec2::splat(18.0),
                );
                let x = ui.interact(xr, ui.id().with("collab_search_clear"), Sense::click());
                rustudio_engine::ti::paint(
                    ui.painter(),
                    xr.shrink(3.0),
                    "x",
                    if x.hovered() {
                        theme::text()
                    } else {
                        theme::text_dim()
                    },
                );
                if x.clicked() {
                    self.collaborate.search_query.clear();
                    self.collaborate.search_results.clear();
                    self.collaborate.search_sent_query.clear();
                    self.collaborate.search_dirty_at = None;
                    self.collaborate.searching = false;
                }
            }
        }
        rect
    }

    fn draw_studio_search_dropdown(
        &mut self,
        ctx: &egui::Context,
        anchor: Rect,
        snap: &CollaborateSnapshot,
    ) {
        let grouped = rank_search_hits(
            &self.collaborate.search_query,
            &snap.friends,
            &self.collaborate.search_results,
        );
        let q_empty = self.collaborate.search_query.trim().is_empty();
        if q_empty && grouped.is_empty() {
            return;
        }

        let already_present = |key: SubjectKey, pending: &PendingEdits| -> bool {
            if let Some(ex) = snap.collaborators.iter().find(|e| e.key() == key) {
                return pending.effective_action(ex) != CollaboratorAction::NoAccess;
            }
            pending.added.iter().any(|e| e.key() == key)
        };

        let mut picked: Option<CollaboratorSearchHit> = None;
        let area_resp = egui::Area::new(Id::new("collab_search_dropdown"))
            .order(Order::Foreground)
            .fixed_pos(Pos2::new(anchor.min.x, anchor.max.y + 2.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(if theme::is_dark() { theme::panel_dark() } else { theme::panel() })
                    .stroke(Stroke::new(1.0, theme::divider()))
                    .corner_radius(6.0)
                    .inner_margin(Margin::symmetric(0, 4))
                    .show(ui, |ui| {
                        ui.set_width(anchor.width());
                        egui::ScrollArea::vertical()
                            .id_salt("collab_search_dd_scroll")
                            .max_height(280.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                let sections: [(&str, &[CollaboratorSearchHit]); 3] = [
                                    ("Friends", &grouped.friends),
                                    ("Users", &grouped.users),
                                    ("Groups", &grouped.groups),
                                ];
                                for (header, items) in sections {
                                    if items.is_empty() {
                                        continue;
                                    }
                                    ui.horizontal(|ui| {
                                        ui.add_space(12.0);
                                        ui.label(
                                            RichText::new(header)
                                                .size(11.5)
                                                .strong()
                                                .color(theme::text_dim()),
                                        );
                                    });
                                    ui.add_space(2.0);
                                    for hit in items {
                                        let added =
                                            already_present(hit.key(), &self.collaborate.pending);
                                        let (r, _) = ui.allocate_exact_size(
                                            Vec2::new(ui.available_width(), 44.0),
                                            Sense::empty(),
                                        );
                                        let resp = ui.interact(
                                            r,
                                            ui.id().with((
                                                "collab_dd_hit",
                                                hit.subject_type as u8,
                                                hit.subject_id,
                                            )),
                                            if added {
                                                Sense::hover()
                                            } else {
                                                Sense::click()
                                            },
                                        );
                                        if resp.hovered() && !added {
                                            ui.painter().rect_filled(r, 0.0, theme::hover_bg());
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                        }
                                        let mut row_ui = ui.new_child(
                                            egui::UiBuilder::new()
                                                .max_rect(r.shrink2(Vec2::new(12.0, 0.0)))
                                                .layout(Layout::left_to_right(Align::Center)),
                                        );
                                        draw_avatar(
                                            &mut row_ui,
                                            &self.collaborate.avatars,
                                            hit.subject_type,
                                            hit.subject_id,
                                            &hit.name,
                                            30.0,
                                            None,
                                        );
                                        row_ui.add_space(6.0);
                                        row_ui.vertical(|ui| {
                                            ui.spacing_mut().item_spacing.y = 0.0;
                                            let primary = if hit.display_name.is_empty() {
                                                &hit.name
                                            } else {
                                                &hit.display_name
                                            };
                                            ui.label(
                                                RichText::new(primary)
                                                    .size(13.0)
                                                    .color(if added {
                                                        theme::text_dim()
                                                    } else {
                                                        theme::text()
                                                    }),
                                            );
                                            let sub = match hit.subject_type {
                                                SubjectType::Group => {
                                                    format!("Group · #{}", hit.subject_id)
                                                }
                                                _ => format!("@{}", hit.name),
                                            };
                                            ui.label(
                                                RichText::new(sub)
                                                    .size(11.5)
                                                    .color(theme::text_dim()),
                                            );
                                        });
                                        row_ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if added {
                                                    ui.label(
                                                        RichText::new("Already added")
                                                            .size(11.5)
                                                            .color(theme::text_dim()),
                                                    );
                                                } else if hit.is_friend {
                                                    ui.label(
                                                        RichText::new("Friend")
                                                            .size(11.5)
                                                            .color(theme::text_dim()),
                                                    );
                                                }
                                            },
                                        );
                                        if resp.clicked() && !added {
                                            picked = Some(hit.clone());
                                        }
                                    }
                                    ui.add_space(4.0);
                                }

                                if self.collaborate.searching {
                                    ui.horizontal(|ui| {
                                        ui.add_space(12.0);
                                        ui.add(egui::Spinner::new().size(13.0));
                                        ui.label(
                                            RichText::new("Searching…")
                                                .size(12.0)
                                                .color(theme::text_dim()),
                                        );
                                    });
                                } else if grouped.is_empty() {
                                    ui.horizontal(|ui| {
                                        ui.add_space(12.0);
                                        ui.label(
                                            RichText::new("No matching users or groups found.")
                                                .size(12.0)
                                                .color(theme::text_dim()),
                                        );
                                    });
                                }
                            });
                    });
            });

        if let Some(hit) = picked {
            self.collaborate
                .pending
                .add_hit(&snap.collaborators, &hit);
            self.collaborate.search_query.clear();
            self.collaborate.search_results.clear();
            self.collaborate.search_sent_query.clear();
            self.collaborate.search_open = false;
            return;
        }

        // Close dropdown when clicking outside both the search bar and dropdown.
        if ctx.input(|i| i.pointer.any_pressed()) {
            let pos = ctx.pointer_interact_pos();
            let inside_anchor = pos.is_some_and(|p| anchor.contains(p));
            let inside_dd = pos.is_some_and(|p| area_resp.response.rect.contains(p));
            if !inside_anchor && !inside_dd {
                self.collaborate.search_open = false;
            }
        }
    }

    fn draw_studio_collaborators_list(
        &mut self,
        ui: &mut egui::Ui,
        snap: &CollaborateSnapshot,
        peers: &[LivePeerInfo],
        peer_by_uid: &HashMap<u64, &LivePeerInfo>,
        fly_cframe: &mut Option<rbx_types::CFrame>,
        open_script_guid: &mut Option<(String, Option<usize>)>,
    ) {
        let mut shown_peer_uids: HashSet<u64> = HashSet::new();

        // Pinned Owner row if not already in collaborators.
        let has_owner_row = snap.collaborators.iter().any(|c| c.is_owner);
        if !has_owner_row && !snap.owner_name.is_empty() {
            let owner_kind = match snap.owner_type {
                rustudio_account::cloud::CreatorKind::Group => SubjectType::Group,
                rustudio_account::cloud::CreatorKind::User => SubjectType::User,
            };
            let peer = if owner_kind == SubjectType::User {
                shown_peer_uids.insert(snap.owner_id);
                peer_by_uid.get(&snap.owner_id).copied()
            } else {
                None
            };
            self.draw_studio_owner_row(
                ui,
                owner_kind,
                snap.owner_id,
                &snap.owner_name,
                peer,
                fly_cframe,
                open_script_guid,
            );
        }

        let mut pending_changes: Vec<(SubjectKey, CollaboratorAction)> = Vec::new();
        let mut rows: Vec<(CollaboratorEntry, bool)> = snap
            .collaborators
            .iter()
            .cloned()
            .map(|e| (e, false))
            .collect();
        rows.extend(
            self.collaborate
                .pending
                .added
                .iter()
                .cloned()
                .map(|e| (e, true)),
        );

        let busy = self.collaborate.saving || self.collaborate.toggling_tc;

        for (entry, is_new) in rows {
            let key = entry.key();
            let cur_action = if is_new {
                entry.action
            } else {
                self.collaborate.pending.effective_action(&entry)
            };
            let is_removing = !is_new && cur_action == CollaboratorAction::NoAccess;
            let is_modified = !is_new && !is_removing && cur_action != entry.action;

            let peer = if entry.subject_type == SubjectType::User {
                shown_peer_uids.insert(entry.subject_id);
                peer_by_uid.get(&entry.subject_id).copied()
            } else {
                None
            };
            let presence = peer.map(|p| !p.idle);

            let (row_rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 54.0), Sense::empty());
            let row_divider = theme::divider().gamma_multiply(if theme::is_dark() { 0.55 } else { 0.78 });
            ui.painter().hline(
                row_rect.x_range(),
                row_rect.max.y,
                Stroke::new(1.0, row_divider),
            );

            let right_w = if entry.is_owner || !snap.can_manage {
                120.0
            } else {
                190.0
            };
            let left_rect = Rect::from_min_max(
                row_rect.min,
                Pos2::new((row_rect.max.x - right_w).max(row_rect.min.x + 120.0), row_rect.max.y),
            );
            let right_rect = Rect::from_min_max(
                Pos2::new(left_rect.max.x + 4.0, row_rect.min.y),
                row_rect.max,
            );

            let mut left_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(left_rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            left_ui.set_clip_rect(left_rect);

            draw_avatar(
                &mut left_ui,
                &self.collaborate.avatars,
                entry.subject_type,
                entry.subject_id,
                &entry.name,
                34.0,
                presence,
            );
            left_ui.add_space(10.0);

            left_ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                let primary = entry.display_name.as_deref().unwrap_or(&entry.name);
                let mut name_rt = RichText::new(primary).size(13.0).color(if is_removing {
                    theme::text_dim()
                } else {
                    theme::text()
                });
                if is_removing {
                    name_rt = name_rt.strikethrough();
                }
                ui.add(egui::Label::new(name_rt).truncate());

                let mut sub = match entry.subject_type {
                    SubjectType::User => format!("@{}", entry.name),
                    SubjectType::Group => format!("Group · #{}", entry.subject_id),
                    SubjectType::Roleset => match &entry.group_name {
                        Some(g) => format!("Role in {g}"),
                        None => format!("Role #{}", entry.subject_id),
                    },
                };
                if let Some(p) = peer {
                    if p.is_self {
                        sub.push_str(" · You");
                    } else if p.idle {
                        sub.push_str(" · Idle");
                    } else {
                        sub.push_str(" · Editing now");
                    }
                }
                if is_new {
                    sub.push_str(" · Pending");
                } else if is_modified {
                    sub.push_str(" · Unsaved");
                } else if is_removing {
                    sub.push_str(" · Will be removed");
                }
                ui.add(egui::Label::new(RichText::new(sub).size(11.5).color(theme::text_dim())).truncate());
            });

            let mut right_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(right_rect)
                    .layout(Layout::right_to_left(Align::Center)),
            );
            right_ui.scope(|ui| {
                if entry.is_owner {
                    ui.label(RichText::new("Owner").size(13.0).color(theme::text_dim()));
                } else if !snap.can_manage {
                    ui.label(
                        RichText::new(cur_action.label())
                            .size(13.0)
                            .color(theme::text_dim()),
                    );
                } else if is_removing {
                    if ui
                        .add_enabled(
                            !busy,
                            egui::Button::new(
                                RichText::new("Undo").size(12.5).color(theme::select()),
                            )
                            .frame(false),
                        )
                        .clicked()
                    {
                        pending_changes.push((key, entry.action));
                    }
                } else {
                    // Studio's flat hover-highlighted delete button on the right edge.
                    let (xr, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::empty());
                    let x_resp = ui.interact(
                        xr,
                        ui.id().with((
                            "collab_del",
                            entry.subject_type as u8,
                            entry.subject_id,
                            is_new,
                        )),
                        if busy { Sense::hover() } else { Sense::click() },
                    );
                    if x_resp.hovered() && !busy {
                        ui.painter().rect_filled(xr, 3.0, theme::hover_bg());
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    rustudio_engine::ti::paint(
                        ui.painter(),
                        xr.shrink(4.0),
                        "x",
                        if x_resp.hovered() {
                            theme::text()
                        } else {
                            theme::text_dim()
                        },
                    );
                    if x_resp.clicked() && !busy {
                        pending_changes.push((key, CollaboratorAction::NoAccess));
                    }

                    ui.add_space(4.0);
                    let mut selected = cur_action;
                    ui.add_enabled_ui(!busy, |ui| {
                        egui::ComboBox::from_id_salt((
                            "collab_perm",
                            entry.subject_type as u8,
                            entry.subject_id,
                            is_new,
                        ))
                        .width(96.0)
                        .selected_text(selected.label())
                        .show_ui(ui, |ui| {
                            for opt in [CollaboratorAction::Play, CollaboratorAction::Edit] {
                                if entry.can_grant(opt) {
                                    ui.selectable_value(&mut selected, opt, opt.label());
                                }
                            }
                        });
                    });
                    if selected != cur_action {
                        pending_changes.push((key, selected));
                    }
                }

                // Inline live Team Create actions (Fly to / Script) without extra boxes.
                if let Some(p) = peer {
                    Self::draw_inline_peer_actions(ui, p, fly_cframe, open_script_guid);
                }
            });
        }

        // Any live Team Create peers not already shown in the permissions rows
        // (for instance, group members or non-owner sessions).
        for p in peers {
            if p.user_id != 0 && shown_peer_uids.contains(&p.user_id) {
                continue;
            }
            self.draw_live_peer_row(ui, p, fly_cframe, open_script_guid);
        }

        for (key, action) in pending_changes {
            self.collaborate
                .pending
                .set_action(&snap.collaborators, key, action);
        }
    }

    fn draw_studio_owner_row(
        &self,
        ui: &mut egui::Ui,
        owner_kind: SubjectType,
        owner_id: u64,
        owner_name: &str,
        peer: Option<&LivePeerInfo>,
        fly_cframe: &mut Option<rbx_types::CFrame>,
        open_script_guid: &mut Option<(String, Option<usize>)>,
    ) {
        let (row_rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 54.0), Sense::empty());
        let row_divider = theme::divider().gamma_multiply(if theme::is_dark() { 0.55 } else { 0.78 });
        ui.painter().hline(
            row_rect.x_range(),
            row_rect.max.y,
            Stroke::new(1.0, row_divider),
        );
        let left_rect = Rect::from_min_max(
            row_rect.min,
            Pos2::new((row_rect.max.x - 140.0).max(row_rect.min.x + 120.0), row_rect.max.y),
        );
        let right_rect = Rect::from_min_max(
            Pos2::new(left_rect.max.x + 4.0, row_rect.min.y),
            row_rect.max,
        );
        let mut left_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(left_rect)
                .layout(Layout::left_to_right(Align::Center)),
        );
        left_ui.set_clip_rect(left_rect);
        draw_avatar(
            &mut left_ui,
            &self.collaborate.avatars,
            owner_kind,
            owner_id,
            owner_name,
            34.0,
            peer.map(|p| !p.idle),
        );
        left_ui.add_space(10.0);
        left_ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.add(egui::Label::new(RichText::new(owner_name).size(13.0).color(theme::text())).truncate());
            let mut sub = match owner_kind {
                SubjectType::Group => format!("Group · #{owner_id}"),
                _ => format!("@{owner_name}"),
            };
            if let Some(p) = peer {
                if p.is_self {
                    sub.push_str(" · You");
                } else if p.idle {
                    sub.push_str(" · Idle");
                } else {
                    sub.push_str(" · Editing now");
                }
            }
            ui.add(egui::Label::new(RichText::new(sub).size(11.5).color(theme::text_dim())).truncate());
        });
        let mut right_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(right_rect)
                .layout(Layout::right_to_left(Align::Center)),
        );
        right_ui.label(RichText::new("Owner").size(13.0).color(theme::text_dim()));
        if let Some(p) = peer {
            Self::draw_inline_peer_actions(&mut right_ui, p, fly_cframe, open_script_guid);
        }
    }

    fn draw_live_peers_fallback(
        &self,
        ui: &mut egui::Ui,
        peers: &[LivePeerInfo],
        fly_cframe: &mut Option<rbx_types::CFrame>,
        open_script_guid: &mut Option<(String, Option<usize>)>,
    ) {
        for p in peers {
            self.draw_live_peer_row(ui, p, fly_cframe, open_script_guid);
        }
    }

    fn draw_live_peer_row(
        &self,
        ui: &mut egui::Ui,
        peer: &LivePeerInfo,
        fly_cframe: &mut Option<rbx_types::CFrame>,
        open_script_guid: &mut Option<(String, Option<usize>)>,
    ) {
        let (row_rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 54.0), Sense::empty());
        let row_divider = theme::divider().gamma_multiply(if theme::is_dark() { 0.55 } else { 0.78 });
        ui.painter().hline(
            row_rect.x_range(),
            row_rect.max.y,
            Stroke::new(1.0, row_divider),
        );
        let left_rect = Rect::from_min_max(
            row_rect.min,
            Pos2::new((row_rect.max.x - 140.0).max(row_rect.min.x + 120.0), row_rect.max.y),
        );
        let right_rect = Rect::from_min_max(
            Pos2::new(left_rect.max.x + 4.0, row_rect.min.y),
            row_rect.max,
        );
        let mut left_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(left_rect)
                .layout(Layout::left_to_right(Align::Center)),
        );
        left_ui.set_clip_rect(left_rect);
        draw_avatar(
            &mut left_ui,
            &self.collaborate.avatars,
            SubjectType::User,
            peer.user_id,
            &peer.name,
            34.0,
            Some(!peer.idle),
        );
        left_ui.add_space(10.0);
        left_ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.add(egui::Label::new(RichText::new(&peer.name).size(13.0).color(theme::text())).truncate());
            let state = if peer.is_self {
                "You · In session"
            } else if peer.idle {
                "Idle · In session"
            } else {
                "Editing now"
            };
            ui.add(egui::Label::new(RichText::new(state).size(11.5).color(theme::text_dim())).truncate());
        });
        let mut right_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(right_rect)
                .layout(Layout::right_to_left(Align::Center)),
        );
        right_ui.label(RichText::new("Edit").size(13.0).color(theme::text_dim()));
        Self::draw_inline_peer_actions(&mut right_ui, peer, fly_cframe, open_script_guid);
    }

    fn draw_inline_peer_actions(
        ui: &mut egui::Ui,
        peer: &LivePeerInfo,
        fly_cframe: &mut Option<rbx_types::CFrame>,
        open_script_guid: &mut Option<(String, Option<usize>)>,
    ) {
        if !peer.is_self && peer.cframe.is_some() {
            ui.add_space(8.0);
            if ui
                .add(
                    egui::Button::new(RichText::new("Fly to").size(12.0).color(theme::select()))
                        .frame(false),
                )
                .on_hover_text("Move camera to this collaborator")
                .clicked()
            {
                *fly_cframe = peer.cframe;
            }
        }
        if !peer.script_guid.is_empty() {
            ui.add_space(6.0);
            let label = if peer.script_line > 0 {
                format!("Script :{}", peer.script_line)
            } else {
                "Script".into()
            };
            if ui
                .add(
                    egui::Button::new(RichText::new(label).size(12.0).color(theme::select()))
                        .frame(false),
                )
                .clicked()
            {
                let line = (peer.script_line > 0).then_some(peer.script_line as usize);
                *open_script_guid = Some((peer.script_guid.clone(), line));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user_entry(id: u64, name: &str, action: CollaboratorAction) -> CollaboratorEntry {
        CollaboratorEntry {
            subject_type: SubjectType::User,
            subject_id: id,
            name: name.into(),
            display_name: None,
            group_id: None,
            group_name: None,
            role_rank: None,
            action,
            allowed_actions: vec![CollaboratorAction::Play, CollaboratorAction::Edit],
            is_owner: false,
        }
    }

    fn hit(kind: SubjectType, id: u64, name: &str, display: &str, friend: bool) -> CollaboratorSearchHit {
        CollaboratorSearchHit {
            subject_type: kind,
            subject_id: id,
            name: name.into(),
            display_name: display.into(),
            is_friend: friend,
        }
    }

    #[test]
    fn pending_diff_grants_updates_and_revokes() {
        let baseline = vec![
            user_entry(10, "Alice", CollaboratorAction::Play),
            user_entry(20, "Bob", CollaboratorAction::Edit),
        ];
        let mut pending = PendingEdits::default();
        assert!(pending.is_empty(&baseline));

        pending.add_hit(&baseline, &hit(SubjectType::User, 30, "Charlie", "Chuck", true));
        pending.set_action(
            &baseline,
            SubjectKey { kind: SubjectType::User, id: 10 },
            CollaboratorAction::Edit,
        );
        pending.set_action(
            &baseline,
            SubjectKey { kind: SubjectType::User, id: 20 },
            CollaboratorAction::NoAccess,
        );

        assert_eq!(pending.dirty_count(&baseline), 3);
        let (grants, revokes) = pending.compute_diff(&baseline);
        assert_eq!(
            grants,
            vec![
                PermissionChange {
                    subject_type: SubjectType::User,
                    subject_id: 10,
                    action: CollaboratorAction::Edit,
                },
                PermissionChange {
                    subject_type: SubjectType::User,
                    subject_id: 30,
                    action: CollaboratorAction::Edit,
                },
            ]
        );
        assert_eq!(
            revokes,
            vec![
                PermissionChange {
                    subject_type: SubjectType::User,
                    subject_id: 10,
                    action: CollaboratorAction::Play,
                },
                PermissionChange {
                    subject_type: SubjectType::User,
                    subject_id: 20,
                    action: CollaboratorAction::Edit,
                },
            ]
        );

        pending.set_action(
            &baseline,
            SubjectKey { kind: SubjectType::User, id: 10 },
            CollaboratorAction::Play,
        );
        pending.set_action(
            &baseline,
            SubjectKey { kind: SubjectType::User, id: 20 },
            CollaboratorAction::Edit,
        );
        pending.set_action(
            &baseline,
            SubjectKey { kind: SubjectType::User, id: 30 },
            CollaboratorAction::NoAccess,
        );
        assert!(pending.is_empty(&baseline));
        assert_eq!(pending.dirty_count(&baseline), 0);
    }

    #[test]
    fn search_ranks_friends_first_and_deduplicates_remote_hits() {
        let friends = vec![
            hit(SubjectType::User, 1, "my_alex_dev", "MyAlex", true),
            hit(SubjectType::User, 2, "alex", "Alex", true),
            hit(SubjectType::User, 3, "alexandra", "Alexandra", true),
            hit(SubjectType::User, 4, "unrelated", "Other", true),
        ];
        let remote = vec![
            hit(SubjectType::User, 2, "alex", "Alex", false), // duplicate of friend
            hit(SubjectType::User, 50, "alex_stranger", "Alex Stranger", false),
            hit(SubjectType::Group, 99, "Alex Studios", "Alex Studios", false),
        ];

        let grouped = rank_search_hits("alex", &friends, &remote);
        // Friends appear first in exact -> prefix -> substring order.
        let friend_ids: Vec<u64> = grouped.friends.iter().map(|h| h.subject_id).collect();
        assert_eq!(friend_ids, vec![2, 3, 1]);
        // Non-friend users exclude duplicates already in Friends.
        let user_ids: Vec<u64> = grouped.users.iter().map(|h| h.subject_id).collect();
        assert_eq!(user_ids, vec![50]);
        // Groups come in their own group section.
        let group_ids: Vec<u64> = grouped.groups.iter().map(|h| h.subject_id).collect();
        assert_eq!(group_ids, vec![99]);

        // Empty query still offers Friends immediately.
        let empty = rank_search_hits("", &friends, &remote);
        assert_eq!(empty.friends.len(), 4);
        assert!(empty.users.is_empty());
        assert!(empty.groups.is_empty());
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn dirty_cloud_editor() -> (egui::Context, crate::app::RustudioApp, CloudOrigin) {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        let origin = CloudOrigin {
            universe_id: 111,
            place_id: 222,
            version: 3,
            name: "My Place".into(),
            experience: "My Game".into(),
            root_place_id: 222,
            creator_id: 1,
            creator_type: rustudio_account::CreatorKind::User,
            creator_name: "tester".into(),
            team_create: Some(false),
            local_copy: false,
        };
        app.ed.game.doc.cloud = Some(origin.clone());
        let ws = app
            .ed
            .game
            .doc
            .find_child(app.ed.game.doc.dom.root_ref(), "Workspace")
            .expect("Workspace");
        app.ed.game.doc.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Part").with_name("LocalPart"),
        );
        assert!(app.ed.game.doc.dirty());
        (ctx, app, origin)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn sample_snapshot(universe_id: u64, tc_enabled: Option<bool>) -> CollaborateSnapshot {
        CollaborateSnapshot {
            universe_id,
            owner_id: 1,
            owner_type: rustudio_account::CreatorKind::User,
            owner_name: "tester".into(),
            can_manage: true,
            can_cloud_edit: true,
            can_collaborate: Some(true),
            team_create_enabled: tc_enabled,
            team_create_reason: None,
            collaborators: Vec::new(),
            active_members: Vec::new(),
            friends: Vec::new(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn enabling_team_create_triggers_join_prompt_when_dirty() {
        let (ctx, mut app, origin) = dirty_cloud_editor();
        let ed = &mut app.ed;
        ed.collaborate.loaded_universe = Some(111);
        ed.collaborate.snapshot = Some(sample_snapshot(111, Some(false)));
        ed.cloud.status = Some((
            111,
            rustudio_account::TeamCreateStatus {
                enabled: Some(false),
                ..Default::default()
            },
        ));
        ed.collaborate.load_gen = 5;
        ed.collaborate.toggling_tc = true;
        ed.collaborate
            .tx
            .send(CollabMsg::TeamCreateToggled {
                gen: 5,
                universe_id: 111,
                enabled: true,
                res: Ok(()),
            })
            .unwrap();

        ed.collaborate_poll(&ctx, Some(origin));

        assert!(!ed.collaborate.toggling_tc);
        assert_eq!(
            ed.collaborate
                .snapshot
                .as_ref()
                .and_then(|s| s.team_create_enabled),
            Some(true)
        );
        assert_eq!(ed.cloud.status.as_ref().and_then(|(_, s)| s.enabled), Some(true));
        assert!(matches!(
            ed.confirm_discard,
            Some(crate::app::PendingAction::JoinTeamCreate(ref o))
                if o.universe_id == 111 && o.place_id == 222
        ));
        assert!(!ed.live_session_open());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn disabling_team_create_does_not_trigger_join() {
        let (ctx, mut app, origin) = dirty_cloud_editor();
        let ed = &mut app.ed;
        ed.collaborate.loaded_universe = Some(111);
        ed.collaborate.snapshot = Some(sample_snapshot(111, Some(true)));
        ed.collaborate.load_gen = 7;
        ed.collaborate.toggling_tc = true;
        ed.collaborate
            .tx
            .send(CollabMsg::TeamCreateToggled {
                gen: 7,
                universe_id: 111,
                enabled: false,
                res: Ok(()),
            })
            .unwrap();

        ed.collaborate_poll(&ctx, Some(origin));

        assert!(!ed.collaborate.toggling_tc);
        assert_eq!(
            ed.collaborate
                .snapshot
                .as_ref()
                .and_then(|s| s.team_create_enabled),
            Some(false)
        );
        assert!(ed.confirm_discard.is_none());
        assert!(ed.cloud.join.is_none());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn saving_edit_collaborator_auto_joins_after_reload_confirms_team_create() {
        let (ctx, mut app, origin) = dirty_cloud_editor();
        let ed = &mut app.ed;
        ed.cloud.live_collaborators_open = true;
        ed.collaborate.loaded_universe = Some(111);
        ed.collaborate.snapshot = Some(sample_snapshot(111, Some(true)));
        ed.collaborate.load_gen = 9;
        ed.collaborate.saving = true;
        ed.collaborate
            .tx
            .send(CollabMsg::Saved {
                gen: 9,
                universe_id: 111,
                granted_edit: true,
                res: Ok(()),
            })
            .unwrap();

        ed.collaborate_poll(&ctx, Some(origin.clone()));
        assert!(!ed.collaborate.saving);
        assert_eq!(ed.collaborate.join_after_load, Some(111));

        // That load is real: signed out, it soon answers with an error, which
        // must count as an old load's and not end the one answered below.
        ed.collaborate.load_gen += 1;
        let next_gen = ed.collaborate.load_gen;
        ed.collaborate
            .tx
            .send(CollabMsg::Loaded {
                gen: next_gen,
                universe_id: 111,
                res: Ok(sample_snapshot(111, Some(true))),
            })
            .unwrap();

        ed.collaborate_poll(&ctx, Some(origin));
        assert_eq!(ed.collaborate.join_after_load, None);
        assert!(!ed.cloud.live_collaborators_open);
        assert!(matches!(
            ed.confirm_discard,
            Some(crate::app::PendingAction::JoinTeamCreate(ref o))
                if o.universe_id == 111 && o.place_id == 222
        ));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn saving_play_only_collaborator_does_not_auto_join() {
        let (ctx, mut app, origin) = dirty_cloud_editor();
        let ed = &mut app.ed;
        ed.cloud.live_collaborators_open = true;
        ed.collaborate.loaded_universe = Some(111);
        ed.collaborate.snapshot = Some(sample_snapshot(111, Some(true)));
        ed.collaborate.load_gen = 11;
        ed.collaborate.saving = true;
        ed.collaborate
            .tx
            .send(CollabMsg::Saved {
                gen: 11,
                universe_id: 111,
                granted_edit: false,
                res: Ok(()),
            })
            .unwrap();

        ed.collaborate_poll(&ctx, Some(origin.clone()));
        assert_eq!(ed.collaborate.join_after_load, None);

        let next_gen = ed.collaborate.load_gen;
        ed.collaborate
            .tx
            .send(CollabMsg::Loaded {
                gen: next_gen,
                universe_id: 111,
                res: Ok(sample_snapshot(111, Some(true))),
            })
            .unwrap();

        ed.collaborate_poll(&ctx, Some(origin));
        assert!(ed.confirm_discard.is_none());
        assert!(ed.cloud.live_collaborators_open);
    }
}
