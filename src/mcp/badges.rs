//! MCP tool handlers for Roblox Badge Service management
//! (`badges.roblox.com`, `publish.roblox.com`, `thumbnails.roblox.com`,
//! and `gameinternationalization.roblox.com`).

use std::path::{Path, PathBuf};

use rustudio_account::badges::{
    BadgeIconUpload, BadgesApi, CreateBadgeRequest, OrderingBin, PaymentSourceType,
};
use rustudio_core::time::Duration;
use serde_json::{json, Value as J};

use super::{Op, Step};
use crate::app::Editor;

type R<T> = Result<T, String>;

fn s<'a>(a: &'a J, k: &str) -> Option<&'a str> {
    a.get(k).and_then(|v| v.as_str())
}

fn flag(a: &J, k: &str, default: bool) -> bool {
    a.get(k).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn req_u64(a: &J, k: &str) -> R<u64> {
    a.get(k)
        .and_then(|v| v.as_u64())
        .filter(|&id| id > 0)
        .ok_or_else(|| format!("Missing or invalid positive integer {k:?}"))
}

fn opt_u64(a: &J, k: &str) -> R<Option<u64>> {
    match a.get(k) {
        None | Some(J::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .filter(|&id| id > 0)
            .map(Some)
            .ok_or_else(|| format!("{k:?} must be a positive integer")),
    }
}

fn opt_u32(a: &J, k: &str) -> R<Option<u32>> {
    match a.get(k) {
        None | Some(J::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n > 0)
            .map(Some)
            .ok_or_else(|| format!("{k:?} must be a positive integer")),
    }
}

fn opt_i64_pos(a: &J, k: &str) -> R<Option<i64>> {
    match a.get(k) {
        None | Some(J::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .filter(|&n| n > 0)
            .map(Some)
            .ok_or_else(|| format!("{k:?} must be a positive integer")),
    }
}

fn parse_u64_array(v: &J, k: &str) -> R<Vec<u64>> {
    let arr = v
        .as_array()
        .ok_or_else(|| format!("{k:?} must be an array of positive integers"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let id = item
            .as_u64()
            .filter(|&n| n > 0)
            .ok_or_else(|| format!("Every element of {k:?} must be a positive integer"))?;
        out.push(id);
    }
    Ok(out)
}

fn parse_i64_array(v: &J, k: &str) -> R<Vec<i64>> {
    let arr = v
        .as_array()
        .ok_or_else(|| format!("{k:?} must be an array of positive integers"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let id = item
            .as_i64()
            .filter(|&n| n > 0)
            .ok_or_else(|| format!("Every element of {k:?} must be a positive integer"))?;
        out.push(id);
    }
    Ok(out)
}

fn path_arg(a: &J, k: &str) -> R<PathBuf> {
    let raw = s(a, k).ok_or_else(|| format!("Missing {k:?}"))?;
    let p = PathBuf::from(raw);
    if !p.is_absolute() {
        return Err(format!("{k:?} must be an absolute path"));
    }
    Ok(p)
}

pub(crate) fn read_badge_icon_file(path: &Path) -> R<(String, &'static str, Vec<u8>)> {
    if !path.is_file() {
        return Err(format!("{} doesn't exist or isn't a file", path.display()));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "bmp" => "image/bmp",
        "tga" => "image/x-tga",
        other => {
            return Err(format!(
                "Unsupported badge icon format {other:?} for {} (supported: png, jpg, jpeg, bmp, tga)",
                path.display()
            ));
        }
    };
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.is_empty() {
        return Err(format!("{} is empty", path.display()));
    }
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("icon.png")
        .to_owned();
    Ok((filename, mime, bytes))
}

pub(crate) fn parse_ordering_bins(a: &J) -> R<Vec<OrderingBin>> {
    if let Some(bins_val) = a.get("ordering_bins").filter(|v| !v.is_null()) {
        let arr = bins_val
            .as_array()
            .ok_or("\"ordering_bins\" must be an array of {ids, upper_bound?, lower_bound?}")?;
        if arr.is_empty() {
            return Err("\"ordering_bins\" cannot be empty".into());
        }
        let mut bins = Vec::with_capacity(arr.len());
        for entry in arr {
            let ids_v = entry
                .get("ids")
                .or_else(|| entry.get("Ids"))
                .ok_or("Each entry in \"ordering_bins\" must include \"ids\"")?;
            let ids = parse_i64_array(ids_v, "ids")?;
            if ids.is_empty() {
                return Err("Each ordering bin's \"ids\" array cannot be empty".into());
            }
            let upper_bound = match entry.get("upper_bound").or_else(|| entry.get("UpperBound")) {
                None | Some(J::Null) => None,
                Some(v) => Some(
                    v.as_i64()
                        .filter(|&n| n > 0)
                        .ok_or("upper_bound must be a positive integer")?,
                ),
            };
            let lower_bound = match entry.get("lower_bound").or_else(|| entry.get("LowerBound")) {
                None | Some(J::Null) => None,
                Some(v) => Some(
                    v.as_i64()
                        .filter(|&n| n > 0)
                        .ok_or("lower_bound must be a positive integer")?,
                ),
            };
            bins.push(OrderingBin {
                upper_bound,
                ids,
                lower_bound,
            });
        }
        return Ok(bins);
    }
    if let Some(ids_v) = a.get("badge_ids").filter(|v| !v.is_null()) {
        let ids = parse_i64_array(ids_v, "badge_ids")?;
        if ids.is_empty() {
            return Err("\"badge_ids\" cannot be empty".into());
        }
        let upper_bound = opt_i64_pos(a, "upper_bound")?;
        let lower_bound = opt_i64_pos(a, "lower_bound")?;
        return Ok(vec![OrderingBin {
            upper_bound,
            ids,
            lower_bound,
        }]);
    }
    Err("Provide \"badge_ids\" or \"ordering_bins\" to reorder_badges".into())
}

pub(crate) fn spawn_bg_json<F>(label: &'static str, timeout_secs: u64, f: F) -> R<Step>
where
    F: FnOnce() -> R<J> + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name(format!("rustudio-mcp-{label}"))
        .spawn(move || {
            let _ = tx.send(f());
        })
        .map_err(|e| format!("Could not start {label} thread: {e}"))?;
    Ok(Step::Wait(
        Op::BgJson { rx, label },
        Duration::from_secs(timeout_secs),
    ))
}

impl Editor {
    pub(crate) fn mcp_roblox_session(&self) -> R<(rustudio_account::session::Session, u64)> {
        if std::env::var_os("RUSTUDIO_NO_SESSION").is_some() {
            return Err(
                "Not signed in to a Roblox account (sign in via the account button in the top-right corner)."
                    .into(),
            );
        }
        self.game
            .account
            .shared_client()
            .and_then(|c| {
                c.lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|c| (c.session.downloader(), c.user_id())))
            })
            .ok_or_else(|| {
                "Not signed in to a Roblox account (sign in via the account button in the top-right corner)."
                    .into()
            })
    }

    pub(crate) fn mcp_open_universe_id(&self) -> Option<u64> {
        self.game
            .doc
            .cloud
            .as_ref()
            .map(|c| c.universe_id)
            .filter(|&id| id > 0)
            .or_else(|| {
                self.mcp_live_status()
                    .get("universe_id")
                    .and_then(J::as_u64)
                    .filter(|&id| id > 0)
            })
    }

    pub(crate) fn mcp_resolve_universe_id(&self, a: &J) -> R<u64> {
        if let Some(u) = opt_u64(a, "universe_id")? {
            return Ok(u);
        }
        self.mcp_open_universe_id().ok_or_else(|| {
            "No \"universe_id\" provided and the open place is not linked to a Roblox experience. Pass \"universe_id\" explicitly."
                .into()
        })
    }

    pub(crate) fn mcp_get_badge(&self, a: &J) -> R<Step> {
        let badge_id = req_u64(a, "badge_id")?;
        let include_localizations = flag(a, "include_localizations", false);
        let include_thumbnail = flag(a, "include_thumbnail", false);
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("get_badge", 45, move || {
            let api = BadgesApi::new(session);
            let mut out = api.get_badge(badge_id).map_err(|e| e.0)?;
            if let Some(icon_id) = out.get("iconImageId").and_then(J::as_u64).filter(|&id| id > 0) {
                out["icon_content_id"] = json!(format!("rbxassetid://{icon_id}"));
            }
            if include_localizations {
                let text = api.get_badge_localizations(badge_id).map_err(|e| e.0)?;
                let icons = api
                    .get_badge_localized_icons(badge_id, None, None)
                    .map_err(|e| e.0)?;
                out["localizations"] = json!({
                    "name_description": text.get("data").cloned().unwrap_or(text),
                    "icons": icons.get("data").cloned().unwrap_or(icons),
                });
            }
            if include_thumbnail {
                let thumbs = api
                    .get_badge_icon_thumbnails(&[badge_id], "150x150", "Png", false)
                    .map_err(|e| e.0)?;
                out["thumbnail"] = thumbs
                    .get("data")
                    .and_then(J::as_array)
                    .and_then(|arr| arr.first())
                    .cloned()
                    .unwrap_or(J::Null);
            }
            Ok(out)
        })
    }

    pub(crate) fn mcp_list_badges(&self, a: &J) -> R<Step> {
        let universe_id = self.mcp_resolve_universe_id(a)?;
        let sort_by = s(a, "sort_by").map(str::to_owned);
        if let Some(sb) = sort_by.as_deref() {
            if !matches!(sb, "Rank" | "DateCreated") {
                return Err(format!(
                    "Invalid sort_by {sb:?} (expected \"Rank\" or \"DateCreated\")"
                ));
            }
        }
        let sort_order = s(a, "sort_order").map(str::to_owned);
        if let Some(so) = sort_order.as_deref() {
            if !matches!(so, "Asc" | "Desc") {
                return Err(format!(
                    "Invalid sort_order {so:?} (expected \"Asc\" or \"Desc\")"
                ));
            }
        }
        let limit = opt_u32(a, "limit")?;
        let cursor = s(a, "cursor").map(str::to_owned);
        let all = flag(a, "all", false);
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("list_badges", 60, move || {
            let api = BadgesApi::new(session);
            if all {
                api.list_all_universe_badges(universe_id, sort_by.as_deref(), sort_order.as_deref())
                    .map_err(|e| e.0)
            } else {
                let mut page = api
                    .list_universe_badges(
                        universe_id,
                        sort_by.as_deref(),
                        Some(limit.unwrap_or(50)),
                        cursor.as_deref(),
                        sort_order.as_deref(),
                    )
                    .map_err(|e| e.0)?;
                if let Some(obj) = page.as_object_mut() {
                    obj.insert("universeId".into(), json!(universe_id));
                }
                Ok(page)
            }
        })
    }

    pub(crate) fn mcp_get_badge_metadata(&self, a: &J) -> R<Step> {
        let universe_id = match opt_u64(a, "universe_id")? {
            Some(u) => Some(u),
            None => self.mcp_open_universe_id(),
        };
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("get_badge_metadata", 45, move || {
            let api = BadgesApi::new(session);
            let metadata = api.get_metadata().map_err(|e| e.0)?;
            let mut out = json!({ "metadata": metadata });
            if let Some(u) = universe_id {
                out["universe_id"] = json!(u);
                match api.get_free_quota(u) {
                    Ok(q) => out["free_badges_quota"] = json!(q),
                    Err(e) => out["free_badges_quota_error"] = json!(e.0),
                }
                match api.is_authorized_to_reorder(u) {
                    Ok(auth) => out["reorder_authorization"] = auth,
                    Err(e) => out["reorder_authorization_error"] = json!(e.0),
                }
            }
            Ok(out)
        })
    }

    pub(crate) fn mcp_get_user_badges(&self, a: &J) -> R<Step> {
        let (session, me) = self.mcp_roblox_session()?;
        let user_id = opt_u64(a, "user_id")?.unwrap_or(me);
        let single_badge_id = opt_u64(a, "badge_id")?;
        let batch_badge_ids = match a.get("badge_ids") {
            None | Some(J::Null) => None,
            Some(v) => Some(parse_u64_array(v, "badge_ids")?),
        };
        if single_badge_id.is_some() && batch_badge_ids.is_some() {
            return Err("Pass either \"badge_id\" or \"badge_ids\", not both".into());
        }
        let sort_order = s(a, "sort_order").map(str::to_owned);
        if let Some(so) = sort_order.as_deref() {
            if !matches!(so, "Asc" | "Desc") {
                return Err(format!(
                    "Invalid sort_order {so:?} (expected \"Asc\" or \"Desc\")"
                ));
            }
        }
        let limit = opt_u32(a, "limit")?;
        let cursor = s(a, "cursor").map(str::to_owned);
        let all = flag(a, "all", false);
        spawn_bg_json("get_user_badges", 60, move || {
            let api = BadgesApi::new(session);
            if let Some(bid) = single_badge_id {
                return api
                    .get_user_badge_awarded_date(user_id, bid)
                    .map_err(|e| e.0);
            }
            if let Some(ids) = batch_badge_ids {
                return api
                    .get_user_badges_awarded_dates(user_id, &ids)
                    .map_err(|e| e.0);
            }
            if all {
                api.list_all_user_badges(user_id, sort_order.as_deref())
                    .map_err(|e| e.0)
            } else {
                let mut page = api
                    .list_user_badges(
                        user_id,
                        Some(limit.unwrap_or(50)),
                        cursor.as_deref(),
                        sort_order.as_deref(),
                    )
                    .map_err(|e| e.0)?;
                if let Some(obj) = page.as_object_mut() {
                    obj.insert("userId".into(), json!(user_id));
                }
                Ok(page)
            }
        })
    }

    pub(crate) fn mcp_get_badge_icons(&self, a: &J) -> R<Step> {
        let badge_ids = match a.get("badge_ids") {
            None | Some(J::Null) => None,
            Some(v) => Some(parse_u64_array(v, "badge_ids")?),
        };
        let localized_badge_id = opt_u64(a, "badge_id")?;
        if badge_ids.is_none() && localized_badge_id.is_none() {
            return Err(
                "Provide \"badge_ids\" (thumbnails) and/or \"badge_id\" (localized icons)".into(),
            );
        }
        let size = s(a, "size").unwrap_or("150x150").to_owned();
        let format = s(a, "format").unwrap_or("Png").to_owned();
        if !matches!(format.as_str(), "Png" | "Webp") {
            return Err(format!(
                "Invalid format {format:?} (expected \"Png\" or \"Webp\")"
            ));
        }
        let is_circular = flag(a, "is_circular", false);
        let width = opt_u32(a, "width")?;
        let height = opt_u32(a, "height")?;
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("get_badge_icons", 45, move || {
            let api = BadgesApi::new(session);
            match (badge_ids, localized_badge_id) {
                (Some(ids), None) => api
                    .get_badge_icon_thumbnails(&ids, &size, &format, is_circular)
                    .map_err(|e| e.0),
                (None, Some(bid)) => api
                    .get_badge_localized_icons(bid, width, height)
                    .map_err(|e| e.0),
                (Some(ids), Some(bid)) => {
                    let thumbs = api
                        .get_badge_icon_thumbnails(&ids, &size, &format, is_circular)
                        .map_err(|e| e.0)?;
                    let localized = api
                        .get_badge_localized_icons(bid, width, height)
                        .map_err(|e| e.0)?;
                    Ok(json!({
                        "thumbnails": thumbs.get("data").cloned().unwrap_or(thumbs),
                        "localized_icons": localized.get("data").cloned().unwrap_or(localized),
                    }))
                }
                (None, None) => unreachable!(),
            }
        })
    }

    pub(crate) fn mcp_get_badge_localizations(&self, a: &J) -> R<Step> {
        let badge_id = req_u64(a, "badge_id")?;
        let include_icons = flag(a, "include_icons", true);
        let width = opt_u32(a, "width")?;
        let height = opt_u32(a, "height")?;
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("get_badge_localizations", 45, move || {
            let api = BadgesApi::new(session);
            let text = api.get_badge_localizations(badge_id).map_err(|e| e.0)?;
            let mut out = json!({
                "badge_id": badge_id,
                "name_description": text.get("data").cloned().unwrap_or(text),
            });
            if include_icons {
                let icons = api
                    .get_badge_localized_icons(badge_id, width, height)
                    .map_err(|e| e.0)?;
                out["icons"] = icons.get("data").cloned().unwrap_or(icons);
            }
            Ok(out)
        })
    }

    pub(crate) fn mcp_create_badge(&self, a: &J) -> R<Step> {
        let universe_id = self.mcp_resolve_universe_id(a)?;
        let name = s(a, "name")
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .ok_or("Missing or empty \"name\"")?
            .to_owned();
        let description = s(a, "description").unwrap_or("").to_owned();
        let payment_source = match s(a, "payment_source") {
            Some(ps) => PaymentSourceType::parse(ps).map_err(|e| e.0)?,
            None => PaymentSourceType::User,
        };
        let expected_cost = match a.get("expected_cost") {
            None | Some(J::Null) => 0i64,
            Some(v) => v
                .as_i64()
                .filter(|&n| n >= 0)
                .ok_or("\"expected_cost\" must be a non-negative integer")?,
        };
        let is_active = flag(a, "is_active", true);
        let idempotency_key = s(a, "idempotency_key")
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::to_owned);
        let icon = match a.get("icon_file") {
            None | Some(J::Null) => None,
            Some(_) => {
                let p = path_arg(a, "icon_file")?;
                Some(read_badge_icon_file(&p)?)
            }
        };
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("create_badge", 90, move || {
            let api = BadgesApi::new(session);
            let icon_ref = icon.as_ref().map(|(f, m, b)| BadgeIconUpload {
                filename: f,
                mime: m,
                bytes: b,
            });
            let mut created = api
                .create_badge(&CreateBadgeRequest {
                    universe_id,
                    name: &name,
                    description: &description,
                    payment_source,
                    expected_cost,
                    is_active,
                    idempotency_key: idempotency_key.as_deref(),
                    icon: icon_ref,
                })
                .map_err(|e| e.0)?;
            if let Some(icon_id) = created
                .get("iconImageId")
                .and_then(J::as_u64)
                .filter(|&id| id > 0)
            {
                created["icon_content_id"] = json!(format!("rbxassetid://{icon_id}"));
            }
            created["universe_id"] = json!(universe_id);
            Ok(created)
        })
    }

    pub(crate) fn mcp_update_badge(&self, a: &J) -> R<Step> {
        let badge_id = req_u64(a, "badge_id")?;
        let name = s(a, "name").map(str::to_owned);
        let description = s(a, "description").map(str::to_owned);
        let enabled = match a.get("enabled") {
            None | Some(J::Null) => None,
            Some(v) => Some(v.as_bool().ok_or("\"enabled\" must be a boolean")?),
        };
        let icon = match a.get("icon_file") {
            None | Some(J::Null) => None,
            Some(_) => {
                let p = path_arg(a, "icon_file")?;
                Some(read_badge_icon_file(&p)?)
            }
        };
        let has_meta = name.is_some() || description.is_some() || enabled.is_some();
        if !has_meta && icon.is_none() {
            return Err(
                "Provide at least one of \"name\", \"description\", \"enabled\", or \"icon_file\""
                    .into(),
            );
        }
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("update_badge", 90, move || {
            let api = BadgesApi::new(session);
            let mut out = json!({ "badge_id": badge_id });
            if has_meta {
                let updated = api
                    .update_badge(badge_id, name.as_deref(), description.as_deref(), enabled)
                    .map_err(|e| e.0)?;
                out["config"] = updated;
            }
            if let Some((filename, mime, bytes)) = icon {
                let uploaded = api
                    .upload_badge_icon(
                        badge_id,
                        &BadgeIconUpload {
                            filename: &filename,
                            mime,
                            bytes: &bytes,
                        },
                    )
                    .map_err(|e| e.0)?;
                if let Some(tid) = uploaded.get("targetId").and_then(J::as_u64) {
                    out["icon_image_id"] = json!(tid);
                    out["icon_content_id"] = json!(format!("rbxassetid://{tid}"));
                }
                out["icon_upload"] = uploaded;
            }
            Ok(out)
        })
    }

    pub(crate) fn mcp_reorder_badges(&self, a: &J) -> R<Step> {
        let universe_id = self.mcp_resolve_universe_id(a)?;
        let bins = parse_ordering_bins(a)?;
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("reorder_badges", 45, move || {
            let api = BadgesApi::new(session);
            let reply = api.reorder_badges(universe_id, &bins).map_err(|e| e.0)?;
            Ok(json!({
                "universe_id": universe_id,
                "reordered": true,
                "bins": bins,
                "response": reply,
            }))
        })
    }

    pub(crate) fn mcp_manage_badge_localization(&self, a: &J) -> R<Step> {
        let badge_id = req_u64(a, "badge_id")?;
        let language_code = s(a, "language_code")
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .ok_or("Missing or empty \"language_code\"")?
            .to_owned();
        let action = s(a, "action").unwrap_or("set").to_owned();
        match action.as_str() {
            "set" => {
                let name = s(a, "name").map(str::to_owned);
                let description = s(a, "description").map(str::to_owned);
                let icon = match a.get("icon_file") {
                    None | Some(J::Null) => None,
                    Some(_) => {
                        let p = path_arg(a, "icon_file")?;
                        Some(read_badge_icon_file(&p)?)
                    }
                };
                if name.is_none() && description.is_none() && icon.is_none() {
                    return Err(
                        "For action \"set\", provide \"name\", \"description\", and/or \"icon_file\""
                            .into(),
                    );
                }
                let (session, _) = self.mcp_roblox_session()?;
                spawn_bg_json("manage_badge_localization", 90, move || {
                    let api = BadgesApi::new(session);
                    let mut out = json!({
                        "badge_id": badge_id,
                        "language_code": language_code,
                        "action": "set",
                    });
                    if name.is_some() || description.is_some() {
                        let res = api
                            .set_badge_localization(
                                badge_id,
                                &language_code,
                                name.as_deref(),
                                description.as_deref(),
                            )
                            .map_err(|e| e.0)?;
                        out["text_updated"] = json!(true);
                        out["text_response"] = res;
                    }
                    if let Some((filename, mime, bytes)) = icon {
                        let res = api
                            .upload_badge_localized_icon(
                                badge_id,
                                &language_code,
                                &BadgeIconUpload {
                                    filename: &filename,
                                    mime,
                                    bytes: &bytes,
                                },
                            )
                            .map_err(|e| e.0)?;
                        out["icon_updated"] = json!(true);
                        out["icon_response"] = res;
                    }
                    Ok(out)
                })
            }
            "delete" => {
                let target = s(a, "target").unwrap_or("all").to_owned();
                if !matches!(target.as_str(), "text" | "icon" | "all") {
                    return Err(format!(
                        "Invalid target {target:?} (expected \"text\", \"icon\", or \"all\")"
                    ));
                }
                let (session, _) = self.mcp_roblox_session()?;
                spawn_bg_json("manage_badge_localization", 60, move || {
                    let api = BadgesApi::new(session);
                    let mut out = json!({
                        "badge_id": badge_id,
                        "language_code": language_code,
                        "action": "delete",
                        "target": target,
                    });
                    if target == "text" || target == "all" {
                        let res = api
                            .delete_badge_localization(badge_id, &language_code)
                            .map_err(|e| e.0)?;
                        out["text_deleted"] = json!(true);
                        out["text_response"] = res;
                    }
                    if target == "icon" || target == "all" {
                        let res = api
                            .delete_badge_localized_icon(badge_id, &language_code)
                            .map_err(|e| e.0)?;
                        out["icon_deleted"] = json!(true);
                        out["icon_response"] = res;
                    }
                    Ok(out)
                })
            }
            other => Err(format!(
                "Invalid action {other:?} (expected \"set\" or \"delete\")"
            )),
        }
    }

    pub(crate) fn mcp_remove_user_badge(&self, a: &J) -> R<Step> {
        let badge_id = req_u64(a, "badge_id")?;
        let (session, user_id) = self.mcp_roblox_session()?;
        spawn_bg_json("remove_user_badge", 45, move || {
            let api = BadgesApi::new(session);
            let mut res = api.remove_user_badge(badge_id).map_err(|e| e.0)?;
            res["userId"] = json!(user_id);
            Ok(res)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ordering_bins_supports_flat_and_multi_bin_forms() {
        let flat = parse_ordering_bins(&json!({
            "badge_ids": [101, 102, 103],
            "upper_bound": 100,
            "lower_bound": 104
        }))
        .unwrap();
        assert_eq!(flat.len(), 1);
        assert_eq!(flat[0].ids, vec![101, 102, 103]);
        assert_eq!(flat[0].upper_bound, Some(100));
        assert_eq!(flat[0].lower_bound, Some(104));

        let multi = parse_ordering_bins(&json!({
            "ordering_bins": [
                { "ids": [10, 11], "upper_bound": 9 },
                { "Ids": [20], "LowerBound": 21 }
            ]
        }))
        .unwrap();
        assert_eq!(multi.len(), 2);
        assert_eq!(multi[0].ids, vec![10, 11]);
        assert_eq!(multi[0].upper_bound, Some(9));
        assert_eq!(multi[1].ids, vec![20]);
        assert_eq!(multi[1].lower_bound, Some(21));

        assert!(parse_ordering_bins(&json!({})).is_err());
        assert!(parse_ordering_bins(&json!({ "badge_ids": [] })).is_err());
    }

    #[test]
    fn read_badge_icon_file_validates_extension_and_non_empty() {
        let dir = std::env::temp_dir().join(format!("rustudio-mcp-badge-icon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let png = dir.join("trophy.png");
        let empty = dir.join("empty.png");
        let bad = dir.join("bad.svg");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(&empty, b"").unwrap();
        std::fs::write(&bad, b"<svg/>").unwrap();

        let (name, mime, bytes) = read_badge_icon_file(&png).unwrap();
        assert_eq!(name, "trophy.png");
        assert_eq!(mime, "image/png");
        assert_eq!(bytes.len(), 8);

        assert!(read_badge_icon_file(&empty).is_err());
        assert!(read_badge_icon_file(&bad).is_err());
        assert!(read_badge_icon_file(&dir.join("missing.png")).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
