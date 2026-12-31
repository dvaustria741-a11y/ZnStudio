//! Roblox Studio Collaborate / Manage Collaborators backend API.
//!
//! Uses the exact endpoints Roblox Studio's built-in ManageCollaborators plugin
//! talks to:
//! - `GET  develop.roblox.com/v2/universes/{id}/permissions`
//! - `POST / DELETE develop.roblox.com/v2/universes/{id}/permissions_batched`
//! - `PATCH / POST develop.roblox.com/v1/universes/{id}/teamcreate`
//! - `GET  apis.roblox.com/teamcreate/v1/MultiGetUniversesActiveSessionMembers`
//! - `POST users.roblox.com/v1/usernames/users`
//! - `GET  apis.roblox.com/search-api/omni-search?verticalType=user`
//! - `GET  groups.roblox.com/v1/groups/search/lookup`
//! - `GET  friends.roblox.com/v1/users/{userId}/friends`
//! - `GET  thumbnails.roblox.com/v1/users/avatar-headshot`
//!
//! All hosts route through [`crate::cloud::Endpoints`], so tests point them at
//! a local [`crate::mock::MockServer`] and never mutate live Roblox state.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use crate::cloud::{CloudApi, CloudOrigin, CreatorKind};
use crate::{Error, Result};

/// Collaborator subject kind matching Roblox's `permissions_batched` schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubjectType {
    User,
    Group,
    Roleset,
}

impl SubjectType {
    pub fn as_web_key(self) -> &'static str {
        match self {
            SubjectType::User => "User",
            SubjectType::Group => "Group",
            SubjectType::Roleset => "Roleset",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SubjectType::User => "User",
            SubjectType::Group => "Group",
            SubjectType::Roleset => "Role",
        }
    }
}

/// Permission level granted to a collaborator on an experience.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CollaboratorAction {
    NoAccess,
    Play,
    Edit,
    Admin,
}

impl CollaboratorAction {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "Play" => Some(Self::Play),
            "Edit" => Some(Self::Edit),
            "Admin" => Some(Self::Admin),
            "NoAccess" | "None" | "" => Some(Self::NoAccess),
            _ => None,
        }
    }

    pub fn as_web_key(self) -> Option<&'static str> {
        match self {
            Self::Play => Some("Play"),
            Self::Edit => Some("Edit"),
            Self::Admin => Some("Admin"),
            Self::NoAccess => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NoAccess => "Remove",
            Self::Play => "Play",
            Self::Edit => "Edit",
            Self::Admin => "Admin",
        }
    }
}

/// Unique key identifying one collaborator row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SubjectKey {
    pub kind: SubjectType,
    pub id: u64,
}

/// One user, group, or group roleset with permissions on the experience.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollaboratorEntry {
    pub subject_type: SubjectType,
    pub subject_id: u64,
    pub name: String,
    pub display_name: Option<String>,
    pub group_id: Option<u64>,
    pub group_name: Option<String>,
    pub role_rank: Option<u32>,
    pub action: CollaboratorAction,
    pub allowed_actions: Vec<CollaboratorAction>,
    pub is_owner: bool,
}

impl CollaboratorEntry {
    pub fn key(&self) -> SubjectKey {
        SubjectKey {
            kind: self.subject_type,
            id: self.subject_id,
        }
    }

    pub fn can_grant(&self, action: CollaboratorAction) -> bool {
        if action == CollaboratorAction::NoAccess {
            return !self.is_owner;
        }
        if self.allowed_actions.is_empty() {
            matches!(action, CollaboratorAction::Play | CollaboratorAction::Edit)
        } else {
            self.allowed_actions.contains(&action)
        }
    }
}

/// One user or group returned by collaborator search or the user's friends list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollaboratorSearchHit {
    pub subject_type: SubjectType,
    pub subject_id: u64,
    pub name: String,
    pub display_name: String,
    pub is_friend: bool,
}

impl CollaboratorSearchHit {
    pub fn key(&self) -> SubjectKey {
        SubjectKey {
            kind: self.subject_type,
            id: self.subject_id,
        }
    }
}

/// One active Team Create session member reported by Roblox's presence API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveSessionMember {
    pub user_id: u64,
    pub username: Option<String>,
}

/// Full snapshot loaded when opening or refreshing the Collaborate dialog.
#[derive(Debug, Clone)]
pub struct CollaborateSnapshot {
    pub universe_id: u64,
    pub owner_type: CreatorKind,
    pub owner_id: u64,
    pub owner_name: String,
    pub can_manage: bool,
    pub can_cloud_edit: bool,
    pub can_collaborate: Option<bool>,
    pub team_create_enabled: Option<bool>,
    pub team_create_reason: Option<String>,
    pub collaborators: Vec<CollaboratorEntry>,
    pub active_members: Vec<ActiveSessionMember>,
    pub friends: Vec<CollaboratorSearchHit>,
}

/// One batched permission mutation to send to `permissions_batched`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionChange {
    pub subject_type: SubjectType,
    pub subject_id: u64,
    pub action: CollaboratorAction,
}

fn parse_u64_field(v: &Value, key: &str) -> Option<u64> {
    let field = v.get(key)?;
    if let Some(n) = field.as_u64() {
        return Some(n);
    }
    if let Some(s) = field.as_str() {
        return s.trim().parse::<u64>().ok();
    }
    None
}

fn parse_allowed_permissions(raw: Option<&str>) -> Vec<CollaboratorAction> {
    let Some(raw) = raw else {
        return vec![CollaboratorAction::Play, CollaboratorAction::Edit];
    };
    let mut out = Vec::new();
    for part in raw.split(',') {
        if let Some(a) = CollaboratorAction::parse(part.trim()) {
            if a != CollaboratorAction::NoAccess && !out.contains(&a) {
                out.push(a);
            }
        }
    }
    if out.is_empty() {
        out.push(CollaboratorAction::Play);
    }
    out
}

fn parse_roblox_error(body: &str, status: u16, what: &str) -> Error {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        if let Some(arr) = v.get("errors").and_then(Value::as_array) {
            let msgs: Vec<&str> = arr
                .iter()
                .filter_map(|e| {
                    e.get("userFacingMessage")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .or_else(|| e.get("message").and_then(Value::as_str))
                })
                .collect();
            if !msgs.is_empty() {
                return Error::new(format!("{what} failed (HTTP {status}): {}", msgs.join("; ")));
            }
        }
        if let Some(msg) = v.get("message").and_then(Value::as_str) {
            if !msg.is_empty() {
                return Error::new(format!("{what} failed (HTTP {status}): {msg}"));
            }
        }
    }
    let snippet = body.trim();
    if snippet.is_empty() {
        Error::new(format!("{what} failed (HTTP {status})"))
    } else {
        // (By characters: a byte count can end inside an accented one.)
        let start: String = snippet.chars().take(200).collect();
        Error::new(format!("{what} failed (HTTP {status}): {start}"))
    }
}

fn percent_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
impl CloudApi {
    /// Fetches collaborator permissions, Team Create status, active live session
    /// members, and the signed-in user's friends list for suggestions.
    pub fn fetch_collaborators(
        &self,
        universe_id: u64,
        origin: Option<&CloudOrigin>,
        current_user_id: Option<u64>,
    ) -> Result<CollaborateSnapshot> {
        if universe_id == 0 {
            return Err(Error::new("Universe ID must be positive"));
        }
        let tc = self.team_create(universe_id);
        let mut owner_type = origin.map(|o| o.creator_type).unwrap_or(CreatorKind::User);
        let mut owner_id = origin.map(|o| o.creator_id).unwrap_or(0);
        let mut owner_name = origin
            .map(|o| o.creator_name.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_default();

        // If origin didn't supply creator info, fetch it from develop v1.
        if owner_id == 0 {
            let meta_url = format!("{}/v1/universes/{universe_id}", self.ep.develop);
            if let Ok(v) = self.get_json(&meta_url, "universe metadata") {
                if let Some(cid) = parse_u64_field(&v, "creatorTargetId") {
                    owner_id = cid;
                }
                if let Some(ct) = v.get("creatorType").and_then(Value::as_str) {
                    owner_type = if ct.eq_ignore_ascii_case("Group") {
                        CreatorKind::Group
                    } else {
                        CreatorKind::User
                    };
                }
                if owner_name.is_empty() {
                    if let Some(cn) = v.get("creatorName").and_then(Value::as_str) {
                        owner_name = cn.to_string();
                    }
                }
            }
        }
        if owner_name.is_empty() {
            owner_name = if owner_id > 0 {
                format!("{owner_type:?} #{owner_id}")
            } else {
                "Owner".into()
            };
        }

        // Only the experience owner (or the owning group's owner) can manage
        // collaborators and Team Create. `develop/v1/universes/{id}/permissions`
        // reports `canManage = true` for all Team Create editors, so we must
        // check actual ownership just like Studio's ManageCollaborators plugin.
        let can_manage_collaborators = match (owner_type, owner_id, current_user_id) {
            (CreatorKind::User, oid, Some(uid)) if oid > 0 => oid == uid,
            (CreatorKind::Group, gid, Some(uid)) if gid > 0 => {
                let grp_url = format!("{}/v1/groups/{gid}", self.ep.groups);
                self.get_json(&grp_url, "group owner")
                    .ok()
                    .and_then(|v| v.get("owner").and_then(|o| parse_u64_field(o, "userId")))
                    .is_some_and(|group_owner_uid| group_owner_uid == uid)
            }
            _ => false,
        };

        // 1. Collaborator permissions list (develop v2).
        let perms_url = format!("{}/v2/universes/{universe_id}/permissions", self.ep.develop);
        let mut collaborators = Vec::new();
        let perms_res = self.get_json(&perms_url, "universe permissions");
        match perms_res {
            Ok(v) => {
                if let Some(items) = v.get("data").and_then(Value::as_array) {
                    for item in items {
                        let action = item
                            .get("action")
                            .and_then(Value::as_str)
                            .and_then(CollaboratorAction::parse)
                            .unwrap_or(CollaboratorAction::Play);
                        let allowed_actions = parse_allowed_permissions(
                            item.get("allowedPermissions").and_then(Value::as_str),
                        );
                        if let Some(uid) = parse_u64_field(item, "userId") {
                            let name = item
                                .get("userName")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let is_owner = owner_type == CreatorKind::User && owner_id == uid;
                            collaborators.push(CollaboratorEntry {
                                subject_type: SubjectType::User,
                                subject_id: uid,
                                name: if name.is_empty() { format!("User {uid}") } else { name },
                                display_name: None,
                                group_id: None,
                                group_name: None,
                                role_rank: None,
                                action,
                                allowed_actions,
                                is_owner,
                            });
                        } else if let Some(rid) = parse_u64_field(item, "rolesetId") {
                            let name = item
                                .get("rolesetName")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let group_id = parse_u64_field(item, "groupId");
                            let group_name = item
                                .get("groupName")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            let role_rank = parse_u64_field(item, "rank").map(|r| r as u32);
                            collaborators.push(CollaboratorEntry {
                                subject_type: SubjectType::Roleset,
                                subject_id: rid,
                                name: if name.is_empty() { format!("Role {rid}") } else { name },
                                display_name: None,
                                group_id,
                                group_name,
                                role_rank,
                                action,
                                allowed_actions,
                                is_owner: false,
                            });
                        } else if let Some(gid) = parse_u64_field(item, "groupId") {
                            let name = item
                                .get("groupName")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let is_owner = owner_type == CreatorKind::Group && owner_id == gid;
                            collaborators.push(CollaboratorEntry {
                                subject_type: SubjectType::Group,
                                subject_id: gid,
                                name: if name.is_empty() { format!("Group {gid}") } else { name },
                                display_name: None,
                                group_id: Some(gid),
                                group_name: None,
                                role_rank: None,
                                action,
                                allowed_actions,
                                is_owner,
                            });
                        }
                    }
                }
            }
            Err(e) => {
                // Non-managers may get 403 on v2/permissions; only fail hard if
                // we also believe the user can manage the experience.
                if tc.can_manage == Some(true) {
                    return Err(e);
                }
            }
        }

        // 2. Active Team Create session members (best-effort).
        let active_url = format!(
            "{}/teamcreate/v1/MultiGetUniversesActiveSessionMembers?maxUsers=10&ids={universe_id}",
            self.ep.apis
        );
        let mut active_members = Vec::new();
        if let Ok(v) = self.get_json(&active_url, "active team create members") {
            if let Some(arr) = v.get("data").and_then(Value::as_array) {
                for entry in arr {
                    if entry.get("id").and_then(Value::as_u64) == Some(universe_id) {
                        if let Some(users) = entry.get("activeUsers").and_then(Value::as_array) {
                            for u in users {
                                if let Some(uid) = parse_u64_field(u, "id")
                                    .or_else(|| parse_u64_field(u, "userId"))
                                {
                                    let username = u
                                        .get("name")
                                        .or_else(|| u.get("username"))
                                        .and_then(Value::as_str)
                                        .map(str::to_string);
                                    active_members.push(ActiveSessionMember {
                                        user_id: uid,
                                        username,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        // 3. Friends list for instant search suggestions (only needed when user can add collaborators).
        let mut friends = Vec::new();
        if can_manage_collaborators {
            if let Some(uid) = current_user_id.filter(|&u| u > 0) {
                let friends_url = format!("{}/v1/users/{uid}/friends", self.ep.friends);
                if let Ok(v) = self.get_json(&friends_url, "friends") {
                    if let Some(arr) = v.get("data").and_then(Value::as_array) {
                        for f in arr {
                            let Some(fid) = parse_u64_field(f, "id") else { continue };
                            let name = f.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                            if name.is_empty() {
                                continue;
                            }
                            let display_name = f
                                .get("displayName")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .unwrap_or(&name)
                                .to_string();
                            friends.push(CollaboratorSearchHit {
                                subject_type: SubjectType::User,
                                subject_id: fid,
                                name,
                                display_name,
                                is_friend: true,
                            });
                        }
                    }
                }
            }
        }

        // Sort collaborators cleanly: owner first, then users, groups, rolesets alphabetically.
        collaborators.sort_by(|a, b| {
            b.is_owner
                .cmp(&a.is_owner)
                .then_with(|| (a.subject_type as u8).cmp(&(b.subject_type as u8)))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        Ok(CollaborateSnapshot {
            universe_id,
            owner_type,
            owner_id,
            owner_name,
            can_manage: can_manage_collaborators,
            can_cloud_edit: tc.can_cloud_edit.unwrap_or(false),
            can_collaborate: tc.can_collaborate,
            team_create_enabled: tc.enabled,
            team_create_reason: tc.reason,
            collaborators,
            active_members,
            friends,
        })
    }

    /// Searches Roblox users (exact username + omni-search) and groups for adding
    /// collaborators, deduplicating hits.
    pub fn search_collaborators(&self, query: &str) -> Result<Vec<CollaboratorSearchHit>> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let mut results: Vec<CollaboratorSearchHit> = Vec::new();
        let mut seen: HashSet<SubjectKey> = HashSet::new();

        // 1. Exact username lookup (`users.roblox.com/v1/usernames/users`).
        let exact_url = format!("{}/v1/usernames/users", self.ep.users);
        let exact_body = json!({
            "usernames": [q],
            "excludeBannedUsers": true,
        });
        if let Ok((200, text)) = self.session.post_csrf(
            &exact_url,
            "application/json",
            exact_body.to_string().as_bytes(),
        ) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(arr) = v.get("data").and_then(Value::as_array) {
                    for u in arr {
                        let Some(id) = parse_u64_field(u, "id") else { continue };
                        let name = u.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                        if name.is_empty() {
                            continue;
                        }
                        let display_name = u
                            .get("displayName")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&name)
                            .to_string();
                        let key = SubjectKey {
                            kind: SubjectType::User,
                            id,
                        };
                        if seen.insert(key) {
                            results.push(CollaboratorSearchHit {
                                subject_type: SubjectType::User,
                                subject_id: id,
                                name,
                                display_name,
                                is_friend: false,
                            });
                        }
                    }
                }
            }
        }

        // 2. Fuzzy user search (`apis.roblox.com/search-api/omni-search`).
        let enc = percent_encode_query(q);
        let omni_url = format!(
            "{}/search-api/omni-search?searchQuery={enc}&sessionId=rustudio-collab&pageType=all&verticalType=user",
            self.ep.apis
        );
        if let Ok(v) = self.get_json(&omni_url, "user search") {
            if let Some(groups) = v.get("searchResults").and_then(Value::as_array) {
                for grp in groups {
                    let Some(contents) = grp.get("contents").and_then(Value::as_array) else {
                        continue;
                    };
                    for item in contents.iter().take(8) {
                        let Some(id) = parse_u64_field(item, "contentId")
                            .or_else(|| parse_u64_field(item, "id"))
                        else {
                            continue;
                        };
                        let name = item
                            .get("username")
                            .or_else(|| item.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        if name.is_empty() {
                            continue;
                        }
                        let display_name = item
                            .get("displayName")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&name)
                            .to_string();
                        let key = SubjectKey {
                            kind: SubjectType::User,
                            id,
                        };
                        if seen.insert(key) {
                            results.push(CollaboratorSearchHit {
                                subject_type: SubjectType::User,
                                subject_id: id,
                                name,
                                display_name,
                                is_friend: false,
                            });
                        }
                    }
                }
            }
        }

        // 3. Group lookup (`groups.roblox.com/v1/groups/search/lookup`).
        let grp_url = format!(
            "{}/v1/groups/search/lookup?groupName={enc}&maxRows=5",
            self.ep.groups
        );
        if let Ok(v) = self.get_json(&grp_url, "group search") {
            if let Some(arr) = v.get("data").and_then(Value::as_array) {
                for g in arr.iter().take(5) {
                    let Some(id) = parse_u64_field(g, "id") else { continue };
                    let name = g.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                    if name.is_empty() {
                        continue;
                    }
                    let key = SubjectKey {
                        kind: SubjectType::Group,
                        id,
                    };
                    if seen.insert(key) {
                        results.push(CollaboratorSearchHit {
                            subject_type: SubjectType::Group,
                            subject_id: id,
                            display_name: name.clone(),
                            name,
                            is_friend: false,
                        });
                    }
                }
            }
        }

        Ok(results)
    }

    /// Persists batched collaborator grants/updates (`POST`) and revokes (`DELETE`)
    /// to `develop.roblox.com/v2/universes/{universeId}/permissions_batched`.
    pub fn save_collaborator_changes(
        &self,
        universe_id: u64,
        grants: &[PermissionChange],
        revokes: &[PermissionChange],
    ) -> Result<()> {
        if universe_id == 0 {
            return Err(Error::new("Universe ID must be positive"));
        }
        let url = format!(
            "{}/v2/universes/{universe_id}/permissions_batched",
            self.ep.develop
        );

        let encode_batch = |changes: &[PermissionChange]| -> Vec<Value> {
            changes
                .iter()
                .filter_map(|c| {
                    let act = c.action.as_web_key()?;
                    Some(json!({
                        "subjectType": c.subject_type.as_web_key(),
                        "subjectId": c.subject_id,
                        "action": act,
                    }))
                })
                .collect()
        };

        // Send revokes first so downgrading or removing never collides with grants.
        let revoke_body = encode_batch(revokes);
        if !revoke_body.is_empty() {
            let payload = serde_json::to_vec(&revoke_body)?;
            let (status, text) =
                self.session
                    .send_csrf("DELETE", &url, "application/json", &payload)?;
            if !(200..300).contains(&status) {
                return Err(parse_roblox_error(
                    &text,
                    status,
                    "Removing collaborator permissions",
                ));
            }
        }

        let grant_body = encode_batch(grants);
        if !grant_body.is_empty() {
            let payload = serde_json::to_vec(&grant_body)?;
            let (status, text) =
                self.session
                    .send_csrf("POST", &url, "application/json", &payload)?;
            if !(200..300).contains(&status) {
                return Err(parse_roblox_error(
                    &text,
                    status,
                    "Updating collaborator permissions",
                ));
            }
        }

        Ok(())
    }

    /// Enables or disables Team Create on a universe via
    /// `PATCH /v1/universes/{universeId}/teamcreate` (with `POST` fallback on 405).
    pub fn set_team_create_enabled(&self, universe_id: u64, enabled: bool) -> Result<()> {
        if universe_id == 0 {
            return Err(Error::new("Universe ID must be positive"));
        }
        let url = format!("{}/v1/universes/{universe_id}/teamcreate", self.ep.develop);
        let body = json!({ "isEnabled": enabled }).to_string();
        let (status, text) =
            self.session
                .send_csrf("PATCH", &url, "application/json", body.as_bytes())?;
        if (200..300).contains(&status) {
            return Ok(());
        }
        if status == 405 {
            let (status2, text2) =
                self.session
                    .send_csrf("POST", &url, "application/json", body.as_bytes())?;
            if (200..300).contains(&status2) {
                return Ok(());
            }
            return Err(parse_roblox_error(&text2, status2, "Updating Team Create"));
        }
        Err(parse_roblox_error(&text, status, "Updating Team Create"))
    }

    /// Fetches circular 48x48 avatar headshot URLs for user IDs.
    pub fn user_headshot_urls(&self, user_ids: &[u64]) -> Result<HashMap<u64, String>> {
        let mut out = HashMap::new();
        let ids: Vec<u64> = user_ids.iter().copied().filter(|&id| id > 0).collect();
        if ids.is_empty() {
            return Ok(out);
        }
        for chunk in ids.chunks(50) {
            let csv: String = chunk
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let url = format!(
                "{}/v1/users/avatar-headshot?userIds={csv}&size=48x48&format=Png&isCircular=true",
                self.ep.thumbnails
            );
            if let Ok(v) = self.get_json(&url, "avatar headshots") {
                if let Some(arr) = v.get("data").and_then(Value::as_array) {
                    for row in arr {
                        let Some(uid) = parse_u64_field(row, "targetId") else { continue };
                        if row.get("state").and_then(Value::as_str) != Some("Completed") {
                            continue;
                        }
                        if let Some(img) = row
                            .get("imageUrl")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            out.insert(uid, img.to_string());
                        }
                    }
                }
            }
        }
        Ok(out)
    }
}

#[cfg(target_arch = "wasm32")]
impl CloudApi {
    /// Async browser equivalent of `fetch_collaborators`.
    pub async fn fetch_collaborators_async(
        &self,
        universe_id: u64,
        origin: Option<&CloudOrigin>,
        current_user_id: Option<u64>,
    ) -> Result<CollaborateSnapshot> {
        if universe_id == 0 {
            return Err(Error::new("Universe ID must be positive"));
        }
        let tc = self.team_create_async(universe_id).await;
        let mut owner_type = origin.map(|o| o.creator_type).unwrap_or(CreatorKind::User);
        let mut owner_id = origin.map(|o| o.creator_id).unwrap_or(0);
        let mut owner_name = origin
            .map(|o| o.creator_name.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_default();

        if owner_id == 0 {
            let meta_url = format!("{}/v1/universes/{universe_id}", self.ep.develop);
            if let Ok(v) = self.get_json(&meta_url, "universe metadata").await {
                if let Some(cid) = parse_u64_field(&v, "creatorTargetId") {
                    owner_id = cid;
                }
                if let Some(ct) = v.get("creatorType").and_then(Value::as_str) {
                    owner_type = if ct.eq_ignore_ascii_case("Group") {
                        CreatorKind::Group
                    } else {
                        CreatorKind::User
                    };
                }
                if owner_name.is_empty() {
                    if let Some(cn) = v.get("creatorName").and_then(Value::as_str) {
                        owner_name = cn.to_string();
                    }
                }
            }
        }
        if owner_name.is_empty() {
            owner_name = if owner_id > 0 {
                format!("{owner_type:?} #{owner_id}")
            } else {
                "Owner".into()
            };
        }

        let can_manage_collaborators = match (owner_type, owner_id, current_user_id) {
            (CreatorKind::User, oid, Some(uid)) if oid > 0 => oid == uid,
            (CreatorKind::Group, gid, Some(uid)) if gid > 0 => {
                let grp_url = format!("{}/v1/groups/{gid}", self.ep.groups);
                self.get_json(&grp_url, "group owner")
                    .await
                    .ok()
                    .and_then(|v| v.get("owner").and_then(|o| parse_u64_field(o, "userId")))
                    .is_some_and(|group_owner_uid| group_owner_uid == uid)
            }
            _ => false,
        };

        let perms_url = format!("{}/v2/universes/{universe_id}/permissions", self.ep.develop);
        let mut collaborators = Vec::new();
        match self.get_json(&perms_url, "universe permissions").await {
            Ok(v) => {
                if let Some(items) = v.get("data").and_then(Value::as_array) {
                    for item in items {
                        let action = item
                            .get("action")
                            .and_then(Value::as_str)
                            .and_then(CollaboratorAction::parse)
                            .unwrap_or(CollaboratorAction::Play);
                        let allowed_actions = parse_allowed_permissions(
                            item.get("allowedPermissions").and_then(Value::as_str),
                        );
                        if let Some(uid) = parse_u64_field(item, "userId") {
                            let name = item
                                .get("userName")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let is_owner = owner_type == CreatorKind::User && owner_id == uid;
                            collaborators.push(CollaboratorEntry {
                                subject_type: SubjectType::User,
                                subject_id: uid,
                                name: if name.is_empty() { format!("User {uid}") } else { name },
                                display_name: None,
                                group_id: None,
                                group_name: None,
                                role_rank: None,
                                action,
                                allowed_actions,
                                is_owner,
                            });
                        } else if let Some(rid) = parse_u64_field(item, "rolesetId") {
                            let name = item
                                .get("rolesetName")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let group_id = parse_u64_field(item, "groupId");
                            let group_name = item
                                .get("groupName")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            let role_rank = parse_u64_field(item, "rank").map(|r| r as u32);
                            collaborators.push(CollaboratorEntry {
                                subject_type: SubjectType::Roleset,
                                subject_id: rid,
                                name: if name.is_empty() { format!("Role {rid}") } else { name },
                                display_name: None,
                                group_id,
                                group_name,
                                role_rank,
                                action,
                                allowed_actions,
                                is_owner: false,
                            });
                        } else if let Some(gid) = parse_u64_field(item, "groupId") {
                            let name = item
                                .get("groupName")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let is_owner = owner_type == CreatorKind::Group && owner_id == gid;
                            collaborators.push(CollaboratorEntry {
                                subject_type: SubjectType::Group,
                                subject_id: gid,
                                name: if name.is_empty() { format!("Group {gid}") } else { name },
                                display_name: None,
                                group_id: Some(gid),
                                group_name: None,
                                role_rank: None,
                                action,
                                allowed_actions,
                                is_owner,
                            });
                        }
                    }
                }
            }
            Err(e) => {
                if tc.can_manage == Some(true) {
                    return Err(e);
                }
            }
        }

        let active_url = format!(
            "{}/teamcreate/v1/MultiGetUniversesActiveSessionMembers?maxUsers=10&ids={universe_id}",
            self.ep.apis
        );
        let mut active_members = Vec::new();
        if let Ok(v) = self.get_json(&active_url, "active team create members").await {
            if let Some(arr) = v.get("data").and_then(Value::as_array) {
                for entry in arr {
                    if entry.get("id").and_then(Value::as_u64) == Some(universe_id) {
                        if let Some(users) = entry.get("activeUsers").and_then(Value::as_array) {
                            for u in users {
                                if let Some(uid) = parse_u64_field(u, "id")
                                    .or_else(|| parse_u64_field(u, "userId"))
                                {
                                    let username = u
                                        .get("name")
                                        .or_else(|| u.get("username"))
                                        .and_then(Value::as_str)
                                        .map(str::to_string);
                                    active_members.push(ActiveSessionMember {
                                        user_id: uid,
                                        username,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut friends = Vec::new();
        if can_manage_collaborators {
            if let Some(uid) = current_user_id.filter(|&u| u > 0) {
                let friends_url = format!("{}/v1/users/{uid}/friends", self.ep.friends);
                if let Ok(v) = self.get_json(&friends_url, "friends").await {
                    if let Some(arr) = v.get("data").and_then(Value::as_array) {
                        for f in arr {
                            let Some(fid) = parse_u64_field(f, "id") else { continue };
                            let name = f.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                            if name.is_empty() {
                                continue;
                            }
                            let display_name = f
                                .get("displayName")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .unwrap_or(&name)
                                .to_string();
                            friends.push(CollaboratorSearchHit {
                                subject_type: SubjectType::User,
                                subject_id: fid,
                                name,
                                display_name,
                                is_friend: true,
                            });
                        }
                    }
                }
            }
        }

        collaborators.sort_by(|a, b| {
            b.is_owner
                .cmp(&a.is_owner)
                .then_with(|| (a.subject_type as u8).cmp(&(b.subject_type as u8)))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        Ok(CollaborateSnapshot {
            universe_id,
            owner_type,
            owner_id,
            owner_name,
            can_manage: can_manage_collaborators,
            can_cloud_edit: tc.can_cloud_edit.unwrap_or(false),
            can_collaborate: tc.can_collaborate,
            team_create_enabled: tc.enabled,
            team_create_reason: tc.reason,
            collaborators,
            active_members,
            friends,
        })
    }

    pub async fn search_collaborators_async(&self, query: &str) -> Result<Vec<CollaboratorSearchHit>> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let mut results: Vec<CollaboratorSearchHit> = Vec::new();
        let mut seen: HashSet<SubjectKey> = HashSet::new();

        let exact_url = format!("{}/v1/usernames/users", self.ep.users);
        let exact_body = json!({
            "usernames": [q],
            "excludeBannedUsers": true,
        });
        if let Ok((200, text)) = self
            .session
            .post_csrf_async(&exact_url, "application/json", exact_body.to_string().as_bytes(), &[])
            .await
        {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(arr) = v.get("data").and_then(Value::as_array) {
                    for u in arr {
                        let Some(id) = parse_u64_field(u, "id") else { continue };
                        let name = u.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                        if name.is_empty() {
                            continue;
                        }
                        let display_name = u
                            .get("displayName")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&name)
                            .to_string();
                        let key = SubjectKey {
                            kind: SubjectType::User,
                            id,
                        };
                        if seen.insert(key) {
                            results.push(CollaboratorSearchHit {
                                subject_type: SubjectType::User,
                                subject_id: id,
                                name,
                                display_name,
                                is_friend: false,
                            });
                        }
                    }
                }
            }
        }

        let enc = percent_encode_query(q);
        let omni_url = format!(
            "{}/search-api/omni-search?searchQuery={enc}&sessionId=rustudio-collab&pageType=all&verticalType=user",
            self.ep.apis
        );
        if let Ok(v) = self.get_json(&omni_url, "user search").await {
            if let Some(groups) = v.get("searchResults").and_then(Value::as_array) {
                for grp in groups {
                    let Some(contents) = grp.get("contents").and_then(Value::as_array) else {
                        continue;
                    };
                    for item in contents.iter().take(8) {
                        let Some(id) = parse_u64_field(item, "contentId")
                            .or_else(|| parse_u64_field(item, "id"))
                        else {
                            continue;
                        };
                        let name = item
                            .get("username")
                            .or_else(|| item.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        if name.is_empty() {
                            continue;
                        }
                        let display_name = item
                            .get("displayName")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&name)
                            .to_string();
                        let key = SubjectKey {
                            kind: SubjectType::User,
                            id,
                        };
                        if seen.insert(key) {
                            results.push(CollaboratorSearchHit {
                                subject_type: SubjectType::User,
                                subject_id: id,
                                name,
                                display_name,
                                is_friend: false,
                            });
                        }
                    }
                }
            }
        }

        let grp_url = format!(
            "{}/v1/groups/search/lookup?groupName={enc}&maxRows=5",
            self.ep.groups
        );
        if let Ok(v) = self.get_json(&grp_url, "group search").await {
            if let Some(arr) = v.get("data").and_then(Value::as_array) {
                for g in arr.iter().take(5) {
                    let Some(id) = parse_u64_field(g, "id") else { continue };
                    let name = g.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                    if name.is_empty() {
                        continue;
                    }
                    let key = SubjectKey {
                        kind: SubjectType::Group,
                        id,
                    };
                    if seen.insert(key) {
                        results.push(CollaboratorSearchHit {
                            subject_type: SubjectType::Group,
                            subject_id: id,
                            display_name: name.clone(),
                            name,
                            is_friend: false,
                        });
                    }
                }
            }
        }

        Ok(results)
    }

    pub async fn save_collaborator_changes_async(
        &self,
        universe_id: u64,
        grants: &[PermissionChange],
        revokes: &[PermissionChange],
    ) -> Result<()> {
        if universe_id == 0 {
            return Err(Error::new("Universe ID must be positive"));
        }
        let url = format!(
            "{}/v2/universes/{universe_id}/permissions_batched",
            self.ep.develop
        );

        let encode_batch = |changes: &[PermissionChange]| -> Vec<Value> {
            changes
                .iter()
                .filter_map(|c| {
                    let act = c.action.as_web_key()?;
                    Some(json!({
                        "subjectType": c.subject_type.as_web_key(),
                        "subjectId": c.subject_id,
                        "action": act,
                    }))
                })
                .collect()
        };

        let revoke_body = encode_batch(revokes);
        if !revoke_body.is_empty() {
            let payload = serde_json::to_vec(&revoke_body)?;
            let (status, text) = self
                .session
                .send_csrf_async("DELETE", &url, "application/json", &payload)
                .await?;
            if !(200..300).contains(&status) {
                return Err(parse_roblox_error(
                    &text,
                    status,
                    "Removing collaborator permissions",
                ));
            }
        }

        let grant_body = encode_batch(grants);
        if !grant_body.is_empty() {
            let payload = serde_json::to_vec(&grant_body)?;
            let (status, text) = self
                .session
                .send_csrf_async("POST", &url, "application/json", &payload)
                .await?;
            if !(200..300).contains(&status) {
                return Err(parse_roblox_error(
                    &text,
                    status,
                    "Updating collaborator permissions",
                ));
            }
        }

        Ok(())
    }

    pub async fn set_team_create_enabled_async(&self, universe_id: u64, enabled: bool) -> Result<()> {
        if universe_id == 0 {
            return Err(Error::new("Universe ID must be positive"));
        }
        let url = format!("{}/v1/universes/{universe_id}/teamcreate", self.ep.develop);
        let body = json!({ "isEnabled": enabled }).to_string();
        let (status, text) = self
            .session
            .send_csrf_async("PATCH", &url, "application/json", body.as_bytes())
            .await?;
        if (200..300).contains(&status) {
            return Ok(());
        }
        if status == 405 {
            let (status2, text2) = self
                .session
                .send_csrf_async("POST", &url, "application/json", body.as_bytes())
                .await?;
            if (200..300).contains(&status2) {
                return Ok(());
            }
            return Err(parse_roblox_error(&text2, status2, "Updating Team Create"));
        }
        Err(parse_roblox_error(&text, status, "Updating Team Create"))
    }

    pub async fn user_headshot_urls_async(&self, user_ids: &[u64]) -> Result<HashMap<u64, String>> {
        let mut out = HashMap::new();
        let ids: Vec<u64> = user_ids.iter().copied().filter(|&id| id > 0).collect();
        if ids.is_empty() {
            return Ok(out);
        }
        for chunk in ids.chunks(50) {
            let csv: String = chunk
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let url = format!(
                "{}/v1/users/avatar-headshot?userIds={csv}&size=48x48&format=Png&isCircular=true",
                self.ep.thumbnails
            );
            if let Ok(v) = self.get_json(&url, "avatar headshots").await {
                if let Some(arr) = v.get("data").and_then(Value::as_array) {
                    for row in arr {
                        let Some(uid) = parse_u64_field(row, "targetId") else { continue };
                        if row.get("state").and_then(Value::as_str) != Some("Completed") {
                            continue;
                        }
                        if let Some(img) = row
                            .get("imageUrl")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            out.insert(uid, img.to_string());
                        }
                    }
                }
            }
        }
        Ok(out)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::cloud::Endpoints;
    use crate::mock::{MockReply, MockRequest, MockServer};
    use crate::session::{Cookie, Profile, Session};

    fn test_session() -> Session {
        Session::unchecked(
            Cookie::new("_|WARNING:-DO-NOT-SHARE-THIS.|_test").unwrap(),
            Profile {
                id: 101,
                name: "owner_user".into(),
                display_name: "owner_user".into(),
            },
        )
    }

    fn path_only(raw: &str) -> &str {
        raw.split('?').next().unwrap_or(raw)
    }

    #[test]
    fn an_error_page_in_any_language_is_cut_between_characters() {
        // A proxy's or a Wi-Fi sign-in page: byte 200 falls inside a letter.
        let page = format!("<{}", "é".repeat(300));
        let error = parse_roblox_error(&page, 403, "Loading collaborators").to_string();
        assert!(error.ends_with(&format!("(HTTP 403): <{}", "é".repeat(199))), "{error}");
    }

    #[test]
    fn fetch_collaborators_parses_users_groups_rolesets_active_and_friends() {
        let mock = MockServer::start(Arc::new(|req: &MockRequest| {
            match (req.method.as_str(), path_only(&req.path)) {
                ("GET", "/develop/v1/universes/multiget/teamcreate") => {
                    MockReply::json(200, r#"{"data":[{"id":3735,"isEnabled":true}]}"#)
                }
                ("POST", "/apis/team-create-service/v1/GetCanCollaborate") => {
                    MockReply::json(200, r#"{"CanCollaborate":true,"Error":"None"}"#)
                }
                ("GET", "/develop/v1/universes/3735/permissions") => {
                    MockReply::json(200, r#"{"canManage":true,"canCloudEdit":true}"#)
                }
                ("GET", "/develop/v2/universes/3735/permissions") => MockReply::json(
                    200,
                    r#"{"data":[
                        {"userId":"101","userName":"owner_user","action":"Edit","allowedPermissions":"Play,Edit"},
                        {"userId":202,"userName":"bob","action":"Edit","allowedPermissions":"Play,Edit"},
                        {"groupId":"500","groupName":"Builders","action":"Play","allowedPermissions":"Play"},
                        {"rolesetId":"900","rolesetName":"Devs","groupId":"500","groupName":"Builders","rank":200,"action":"Edit","allowedPermissions":"Play,Edit"}
                    ]}"#,
                ),
                ("GET", "/apis/teamcreate/v1/MultiGetUniversesActiveSessionMembers") => MockReply::json(
                    200,
                    r#"{"data":[{"id":3735,"access":1,"activeUsers":[{"id":202,"name":"bob"}]}]}"#,
                ),
                ("GET", "/friends/v1/users/101/friends") => MockReply::json(
                    200,
                    r#"{"data":[{"id":303,"name":"alice","displayName":"Alice"}]}"#,
                ),
                _ => MockReply::json(404, r#"{"errors":[{"message":"not found"}]}"#),
            }
        }))
        .unwrap();

        let api = CloudApi::new(test_session(), Endpoints::mock(&mock.base), None);
        let origin = CloudOrigin {
            universe_id: 3735,
            creator_id: 101,
            creator_type: CreatorKind::User,
            creator_name: "owner_user".into(),
            ..Default::default()
        };
        let snap = api.fetch_collaborators(3735, Some(&origin), Some(101)).unwrap();
        assert_eq!(snap.universe_id, 3735);
        assert!(snap.can_manage);
        assert_eq!(snap.team_create_enabled, Some(true));
        assert_eq!(snap.collaborators.len(), 4);
        assert!(snap.collaborators[0].is_owner);
        assert_eq!(snap.collaborators[0].name, "owner_user");
        assert_eq!(snap.active_members.len(), 1);
        assert_eq!(snap.active_members[0].user_id, 202);
        assert_eq!(snap.friends.len(), 1);
        assert_eq!(snap.friends[0].name, "alice");

        // Non-owner Edit collaborator must NOT get can_manage even though
        // develop/v1/universes/{id}/permissions returns canManage: true.
        let non_owner_snap = api.fetch_collaborators(3735, Some(&origin), Some(202)).unwrap();
        assert!(!non_owner_snap.can_manage, "non-owner Edit collaborator must be read-only");
        assert!(non_owner_snap.friends.is_empty());
    }

    #[test]
    fn search_collaborators_merges_exact_omni_and_groups() {
        let mock = MockServer::start(Arc::new(|req: &MockRequest| {
            match (req.method.as_str(), path_only(&req.path)) {
                ("POST", "/users/v1/usernames/users") => MockReply::json(
                    200,
                    r#"{"data":[{"id":202,"name":"rippelz","displayName":"Rippelz"}]}"#,
                ),
                ("GET", "/apis/search-api/omni-search") => MockReply::json(
                    200,
                    r#"{"searchResults":[{"contents":[
                        {"contentId":202,"username":"rippelz","displayName":"Rippelz"},
                        {"contentId":404,"username":"rippelz_alt","displayName":"Alt"}
                    ]}]}"#,
                ),
                ("GET", "/groups/v1/groups/search/lookup") => {
                    MockReply::json(200, r#"{"data":[{"id":888,"name":"Rippelz Studio"}]}"#)
                }
                _ => MockReply::json(404, "{}"),
            }
        }))
        .unwrap();

        let api = CloudApi::new(test_session(), Endpoints::mock(&mock.base), None);
        let hits = api.search_collaborators("rippelz").unwrap();
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].subject_type, SubjectType::User);
        assert_eq!(hits[0].subject_id, 202);
        assert_eq!(hits[1].subject_id, 404);
        assert_eq!(hits[2].subject_type, SubjectType::Group);
        assert_eq!(hits[2].subject_id, 888);
    }

    #[test]
    fn save_collaborator_changes_sends_csrf_delete_and_post_batches() {
        let mock = MockServer::start(Arc::new(|req: &MockRequest| {
            if path_only(&req.path) == "/develop/v2/universes/3735/permissions_batched" {
                if req.header("x-csrf-token").is_none() {
                    return MockReply::json(403, r#"{"message":"token validation failed"}"#)
                        .with_header("x-csrf-token", "tok123");
                }
                return MockReply::json(200, "{}");
            }
            MockReply::json(404, "{}")
        }))
        .unwrap();

        let api = CloudApi::new(test_session(), Endpoints::mock(&mock.base), None);
        api.save_collaborator_changes(
            3735,
            &[PermissionChange {
                subject_type: SubjectType::User,
                subject_id: 202,
                action: CollaboratorAction::Edit,
            }],
            &[PermissionChange {
                subject_type: SubjectType::User,
                subject_id: 303,
                action: CollaboratorAction::Play,
            }],
        )
        .unwrap();

        let reqs = mock.requests();
        let deletes: Vec<_> = reqs
            .iter()
            .filter(|r| r.method == "DELETE" && r.header("x-csrf-token") == Some("tok123"))
            .collect();
        let posts: Vec<_> = reqs
            .iter()
            .filter(|r| r.method == "POST" && r.header("x-csrf-token") == Some("tok123"))
            .collect();
        assert_eq!(deletes.len(), 1);
        assert_eq!(posts.len(), 1);
        assert!(String::from_utf8_lossy(&deletes[0].body).contains("\"subjectId\":303"));
        assert!(String::from_utf8_lossy(&posts[0].body).contains("\"subjectId\":202"));
    }

    #[test]
    fn set_team_create_enabled_falls_back_from_patch_405_to_post() {
        let mock = MockServer::start(Arc::new(|req: &MockRequest| {
            match (req.method.as_str(), path_only(&req.path)) {
                ("PATCH", "/develop/v1/universes/3735/teamcreate") => MockReply::json(405, "{}"),
                ("POST", "/develop/v1/universes/3735/teamcreate") => {
                    MockReply::json(200, r#"{"isEnabled":true}"#)
                }
                _ => MockReply::json(404, "{}"),
            }
        }))
        .unwrap();

        let api = CloudApi::new(test_session(), Endpoints::mock(&mock.base), None);
        api.set_team_create_enabled(3735, true).unwrap();
        assert!(mock.requests().iter().any(|r| r.method == "POST"));
    }
}
