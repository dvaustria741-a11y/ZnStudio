//! Full Roblox Badges Web API client (`badges.roblox.com`, `publish.roblox.com`,
//! `thumbnails.roblox.com`, and `gameinternationalization.roblox.com`).
//!
//! Covers every endpoint in Roblox's official Badges API specification:
//! - System metadata (`GET /v1/badges/metadata`), daily free quota
//!   (`GET /v1/universes/{universeId}/free-badges-quota`), and reorder authorization
//!   (`GET /v1/universes/{universeId}/badges/is-authorized-to-reorder`)
//! - Experience badges: list (`GET /v1/universes/{universeId}/badges`), get
//!   (`GET /v1/badges/{badgeId}`), create (`POST /v1/universes/{universeId}/badges`),
//!   update (`PATCH /v1/badges/{badgeId}`), upload/overwrite icon
//!   (`POST /v1/badges/{badgeId}/icon` with `publish.roblox.com` fallback), and
//!   reorder (`PATCH /v1/universes/{universeId}/badges`)
//! - User badges: list (`GET /v3/users/{userId}/badges`), single awarded date
//!   (`GET /v3/users/{userId}/badges/{badgeId}/awarded-date`), batch awarded dates
//!   (`GET /v3/users/{userId}/badges/awarded-dates`), and remove from authenticated
//!   user (`DELETE /v1/user/badges/{badgeId}`)
//! - Badge icon thumbnails (`GET thumbnails/v1/badges/icons`)
//! - Badge localization (`gameinternationalization.roblox.com`): get/update/delete
//!   localized names & descriptions and get/upload/delete localized icons.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cloud::Endpoints;
use crate::session::Session;
use crate::{Error, Result};

const MAX_RETRIES: usize = 3;
const MAX_AUTO_PAGES: usize = 50;
const BATCH_CHUNK: usize = 100;

/// Who pays when creating a badge beyond the daily free quota.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PaymentSourceType {
    #[default]
    User = 1,
    Group = 2,
}

impl PaymentSourceType {
    pub fn as_i32(self) -> i32 {
        self as i32
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "user" | "1" => Ok(Self::User),
            "group" | "2" => Ok(Self::Group),
            other => Err(Error::new(format!(
                "Invalid payment_source {other:?} (expected \"User\" or \"Group\")"
            ))),
        }
    }
}

/// Optional icon image payload for badge creation or icon upload.
#[derive(Debug, Clone)]
pub struct BadgeIconUpload<'a> {
    pub filename: &'a str,
    pub mime: &'a str,
    pub bytes: &'a [u8],
}

/// Parameters for `POST /v1/universes/{universeId}/badges`.
#[derive(Debug, Clone)]
pub struct CreateBadgeRequest<'a> {
    pub universe_id: u64,
    pub name: &'a str,
    pub description: &'a str,
    pub payment_source: PaymentSourceType,
    pub expected_cost: i64,
    pub is_active: bool,
    pub idempotency_key: Option<&'a str>,
    pub icon: Option<BadgeIconUpload<'a>>,
}

/// One ordering bin for `PATCH /v1/universes/{universeId}/badges`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderingBin {
    #[serde(rename = "UpperBound", skip_serializing_if = "Option::is_none")]
    pub upper_bound: Option<i64>,
    #[serde(rename = "Ids")]
    pub ids: Vec<i64>,
    #[serde(rename = "LowerBound", skip_serializing_if = "Option::is_none")]
    pub lower_bound: Option<i64>,
}

/// Client for every Roblox Badge Service endpoint using the signed-in session.
pub struct BadgesApi {
    session: Session,
    ep: Endpoints,
}

impl BadgesApi {
    pub fn new(session: Session) -> Self {
        Self::with_endpoints(session, Endpoints::default())
    }

    pub fn with_endpoints(session: Session, ep: Endpoints) -> Self {
        Self { session, ep }
    }

    // ------------------------------------------------------------------ system

    /// `GET badges/v1/badges/metadata`
    pub fn get_metadata(&self) -> Result<Value> {
        let url = format!("{}/v1/badges/metadata", self.ep.badges);
        self.get_json(&url, "get badge metadata")
    }

    /// `GET badges/v1/universes/{universeId}/free-badges-quota`
    pub fn get_free_quota(&self, universe_id: u64) -> Result<i64> {
        let url = format!("{}/v1/universes/{universe_id}/free-badges-quota", self.ep.badges);
        let text = self.get_text(&url, "get free badges quota")?;
        let trimmed = text.trim();
        if let Ok(n) = trimmed.parse::<i64>() {
            return Ok(n);
        }
        let v: Value = serde_json::from_str(trimmed)
            .map_err(|e| self.err("get free badges quota", format!("invalid reply: {e}")))?;
        v.as_i64()
            .or_else(|| v.get("quota").and_then(Value::as_i64))
            .ok_or_else(|| self.err("get free badges quota", format!("unexpected reply: {trimmed}")))
    }

    /// `GET badges/v1/universes/{universeId}/badges/is-authorized-to-reorder`
    pub fn is_authorized_to_reorder(&self, universe_id: u64) -> Result<Value> {
        let url = format!(
            "{}/v1/universes/{universe_id}/badges/is-authorized-to-reorder",
            self.ep.badges
        );
        self.get_json(&url, "check badge reorder authorization")
    }

    // -------------------------------------------------------- experience badges

    /// `GET badges/v1/badges/{badgeId}`
    pub fn get_badge(&self, badge_id: u64) -> Result<Value> {
        let url = format!("{}/v1/badges/{badge_id}", self.ep.badges);
        self.get_json(&url, "get badge")
    }

    /// `GET badges/v1/universes/{universeId}/badges`
    pub fn list_universe_badges(
        &self,
        universe_id: u64,
        sort_by: Option<&str>,
        limit: Option<u32>,
        cursor: Option<&str>,
        sort_order: Option<&str>,
    ) -> Result<Value> {
        let mut qs = Vec::new();
        if let Some(sb) = sort_by {
            qs.push(format!("sortBy={}", pct_encode(sb)));
        }
        if let Some(lim) = limit {
            qs.push(format!("limit={}", snap_limit(lim)));
        }
        if let Some(c) = cursor.filter(|c| !c.is_empty()) {
            qs.push(format!("cursor={}", pct_encode(c)));
        }
        if let Some(so) = sort_order {
            qs.push(format!("sortOrder={}", pct_encode(so)));
        }
        let suffix = if qs.is_empty() {
            String::new()
        } else {
            format!("?{}", qs.join("&"))
        };
        let url = format!("{}/v1/universes/{universe_id}/badges{suffix}", self.ep.badges);
        self.get_json(&url, "list universe badges")
    }

    /// Auto-paginates `GET badges/v1/universes/{universeId}/badges`.
    pub fn list_all_universe_badges(
        &self,
        universe_id: u64,
        sort_by: Option<&str>,
        sort_order: Option<&str>,
    ) -> Result<Value> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        let mut pages = 0usize;
        let mut truncated = false;
        loop {
            let page = self.list_universe_badges(
                universe_id,
                sort_by,
                Some(100),
                cursor.as_deref(),
                sort_order,
            )?;
            pages += 1;
            if let Some(arr) = page.get("data").and_then(Value::as_array) {
                all.extend(arr.iter().cloned());
            }
            let next = page
                .get("nextPageCursor")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            match next {
                Some(nc) if pages < MAX_AUTO_PAGES && cursor.as_deref() != Some(nc.as_str()) => {
                    cursor = Some(nc);
                }
                Some(_) => {
                    truncated = true;
                    break;
                }
                None => break,
            }
        }
        Ok(json!({
            "universeId": universe_id,
            "count": all.len(),
            "pagesFetched": pages,
            "truncated": truncated,
            "data": all,
        }))
    }

    /// `POST badges/v1/universes/{universeId}/badges` (multipart/form-data).
    ///
    /// Does not auto-retry 5xx so a timed-out or ambiguous charge cannot double-bill;
    /// `Session::send_csrf_with_timeout` still handles `X-CSRF-TOKEN` 403 retries safely.
    pub fn create_badge(&self, req: &CreateBadgeRequest<'_>) -> Result<Value> {
        if req.name.trim().is_empty() {
            return Err(Error::new("Badge name cannot be empty"));
        }
        if let Some(icon) = &req.icon {
            if icon.bytes.is_empty() {
                return Err(Error::new("Badge icon file is empty"));
            }
        }
        let payment_str = req.payment_source.as_i32().to_string();
        let cost_str = req.expected_cost.to_string();
        let active_str = if req.is_active { "true" } else { "false" };
        let mut fields: Vec<(&str, &str)> = vec![
            ("name", req.name),
            ("description", req.description),
            ("paymentSourceType", &payment_str),
            ("expectedCost", &cost_str),
            ("isActive", active_str),
        ];
        if let Some(key) = req.idempotency_key.filter(|k| !k.is_empty()) {
            fields.push(("idempotencyKey", key));
        }
        let file_part = req
            .icon
            .as_ref()
            .map(|i| ("files", i.filename, i.mime, i.bytes));
        let (content_type, body) = build_multipart(&fields, file_part);
        let url = format!("{}/v1/universes/{}/badges", self.ep.badges, req.universe_id);
        let (status, text) = self
            .session
            .send_csrf_with_timeout("POST", &url, &content_type, &body, Some(Duration::from_secs(60)))
            .map_err(|e| self.err("create badge", e.0))?;
        self.parse_json_reply(status, text, "create badge")
    }

    /// `PATCH badges/v1/badges/{badgeId}`
    ///
    /// When only a subset of `(name, description, enabled)` is given, fetches
    /// the current badge first so omitted fields are preserved safely.
    pub fn update_badge(
        &self,
        badge_id: u64,
        name: Option<&str>,
        description: Option<&str>,
        enabled: Option<bool>,
    ) -> Result<Value> {
        if name.is_none() && description.is_none() && enabled.is_none() {
            return Err(Error::new(
                "Provide at least one of name, description, or enabled to update a badge",
            ));
        }
        // Never invent values for omitted fields. An incomplete response
        // could otherwise rename a badge or re-enable a disabled one.
        let current = if name.is_none() || description.is_none() || enabled.is_none() {
            self.get_badge(badge_id)?
        } else {
            Value::Null
        };
        let final_name = name.or_else(|| current.get("name")?.as_str())
            .ok_or_else(|| Error::new("Cannot preserve badge name from the current response"))?;
        let final_desc = description.or_else(|| match current.get("description")? {
            Value::Null => Some(""),
            v => v.as_str(),
        }).ok_or_else(|| Error::new("Cannot preserve badge description from the current response"))?;
        let final_enabled = enabled.or_else(|| current.get("enabled")?.as_bool())
            .ok_or_else(|| Error::new("Cannot preserve badge enabled state from the current response"))?;
        let payload = json!({
            "name": final_name,
            "description": final_desc,
            "enabled": final_enabled,
        });
        let url = format!("{}/v1/badges/{badge_id}", self.ep.badges);
        self.send_json("PATCH", &url, &payload, "update badge")?;
        Ok(json!({
            "badgeId": badge_id,
            "name": final_name,
            "description": final_desc,
            "enabled": final_enabled,
            "updated": true,
        }))
    }

    /// `POST badges/v1/badges/{badgeId}/icon` (multipart field `Files`), with
    /// automatic fallback to `POST publish/v1/badges/{badgeId}/icon` on 404/405.
    pub fn upload_badge_icon(
        &self,
        badge_id: u64,
        icon: &BadgeIconUpload<'_>,
    ) -> Result<Value> {
        if icon.bytes.is_empty() {
            return Err(Error::new("Badge icon file is empty"));
        }
        let (content_type, body) = build_multipart(
            &[],
            Some(("Files", icon.filename, icon.mime, icon.bytes)),
        );
        let primary = format!("{}/v1/badges/{badge_id}/icon", self.ep.badges);
        let (status, text) = self.send_with_retry("POST", &primary, &content_type, &body, "upload badge icon")?;
        if status == 404 || status == 405 {
            let fallback = format!("{}/v1/badges/{badge_id}/icon", self.ep.publish);
            let (st2, txt2) =
                self.send_with_retry("POST", &fallback, &content_type, &body, "upload badge icon")?;
            return self.parse_json_reply(st2, txt2, "upload badge icon");
        }
        self.parse_json_reply(status, text, "upload badge icon")
    }

    /// `PATCH badges/v1/universes/{universeId}/badges`
    pub fn reorder_badges(&self, universe_id: u64, bins: &[OrderingBin]) -> Result<Value> {
        if bins.is_empty() {
            return Err(Error::new("orderingBins cannot be empty"));
        }
        let url = format!("{}/v1/universes/{universe_id}/badges", self.ep.badges);
        let payload = json!({ "orderingBins": bins });
        self.send_json("PATCH", &url, &payload, "reorder badges")
    }

    // -------------------------------------------------------------- user badges

    /// `GET badges/v3/users/{userId}/badges` (falls back to `v1` on 404/410).
    pub fn list_user_badges(
        &self,
        user_id: u64,
        limit: Option<u32>,
        cursor: Option<&str>,
        sort_order: Option<&str>,
    ) -> Result<Value> {
        let mut qs = Vec::new();
        if let Some(lim) = limit {
            qs.push(format!("limit={}", snap_limit(lim)));
        }
        if let Some(c) = cursor.filter(|c| !c.is_empty()) {
            qs.push(format!("cursor={}", pct_encode(c)));
        }
        if let Some(so) = sort_order {
            qs.push(format!("sortOrder={}", pct_encode(so)));
        }
        let suffix = if qs.is_empty() {
            String::new()
        } else {
            format!("?{}", qs.join("&"))
        };
        let v3 = format!("{}/v3/users/{user_id}/badges{suffix}", self.ep.badges);
        let v1 = format!("{}/v1/users/{user_id}/badges{suffix}", self.ep.badges);
        self.get_json_with_fallback(&v3, &v1, "list user badges")
    }

    /// Auto-paginates `GET badges/v3/users/{userId}/badges`.
    pub fn list_all_user_badges(&self, user_id: u64, sort_order: Option<&str>) -> Result<Value> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        let mut pages = 0usize;
        let mut truncated = false;
        loop {
            let page = self.list_user_badges(user_id, Some(100), cursor.as_deref(), sort_order)?;
            pages += 1;
            if let Some(arr) = page.get("data").and_then(Value::as_array) {
                all.extend(arr.iter().cloned());
            }
            let next = page
                .get("nextPageCursor")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            match next {
                Some(nc) if pages < MAX_AUTO_PAGES && cursor.as_deref() != Some(nc.as_str()) => {
                    cursor = Some(nc);
                }
                Some(_) => {
                    truncated = true;
                    break;
                }
                None => break,
            }
        }
        Ok(json!({
            "userId": user_id,
            "count": all.len(),
            "pagesFetched": pages,
            "truncated": truncated,
            "data": all,
        }))
    }

    /// `GET badges/v3/users/{userId}/badges/{badgeId}/awarded-date`
    /// (falls back to `v1` on 404/410; HTTP 204 means the user does not own the badge).
    pub fn get_user_badge_awarded_date(&self, user_id: u64, badge_id: u64) -> Result<Value> {
        let v3 = format!(
            "{}/v3/users/{user_id}/badges/{badge_id}/awarded-date",
            self.ep.badges
        );
        let v1 = format!(
            "{}/v1/users/{user_id}/badges/{badge_id}/awarded-date",
            self.ep.badges
        );
        let (status, text) = self.get_raw_with_fallback(&v3, &v1, "get badge awarded date")?;
        if status == 204 || (status == 200 && text.trim().is_empty()) {
            return Ok(json!({
                "userId": user_id,
                "badgeId": badge_id,
                "awarded": false,
                "awardedDate": Value::Null,
            }));
        }
        let mut v = self.parse_json_reply(status, text, "get badge awarded date")?;
        if let Some(obj) = v.as_object_mut() {
            let awarded = obj
                .get("awardedDate")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            obj.insert("userId".into(), json!(user_id));
            obj.insert("awarded".into(), json!(awarded));
        }
        Ok(v)
    }

    /// `GET badges/v3/users/{userId}/badges/awarded-dates?badgeIds=...`
    /// (auto-chunks into batches of 100, falls back to `v1` on 404/410).
    pub fn get_user_badges_awarded_dates(
        &self,
        user_id: u64,
        badge_ids: &[u64],
    ) -> Result<Value> {
        if badge_ids.is_empty() {
            return Ok(json!({ "userId": user_id, "data": [] }));
        }
        let mut combined = Vec::new();
        for chunk in badge_ids.chunks(BATCH_CHUNK) {
            let ids = join_ids(chunk);
            let v3 = format!(
                "{}/v3/users/{user_id}/badges/awarded-dates?badgeIds={ids}",
                self.ep.badges
            );
            let v1 = format!(
                "{}/v1/users/{user_id}/badges/awarded-dates?badgeIds={ids}",
                self.ep.badges
            );
            let reply = self.get_json_with_fallback(&v3, &v1, "get badge awarded dates")?;
            if let Some(arr) = reply.get("data").and_then(Value::as_array) {
                combined.extend(arr.iter().cloned());
            }
        }
        Ok(json!({
            "userId": user_id,
            "requested": badge_ids.len(),
            "awardedCount": combined.len(),
            "data": combined,
        }))
    }

    /// `DELETE badges/v1/user/badges/{badgeId}` — removes a badge from the
    /// signed-in user's own inventory.
    pub fn remove_user_badge(&self, badge_id: u64) -> Result<Value> {
        let url = format!("{}/v1/user/badges/{badge_id}", self.ep.badges);
        self.send_json("DELETE", &url, &json!({}), "remove user badge")?;
        Ok(json!({
            "badgeId": badge_id,
            "removed": true,
        }))
    }

    // --------------------------------------------------------------- thumbnails

    /// `GET thumbnails/v1/badges/icons?badgeIds=...&size=...&format=...&isCircular=...`
    pub fn get_badge_icon_thumbnails(
        &self,
        badge_ids: &[u64],
        size: &str,
        format: &str,
        is_circular: bool,
    ) -> Result<Value> {
        if badge_ids.is_empty() {
            return Ok(json!({ "data": [] }));
        }
        let mut combined = Vec::new();
        let circular = if is_circular { "true" } else { "false" };
        for chunk in badge_ids.chunks(BATCH_CHUNK) {
            let ids = join_ids(chunk);
            let url = format!(
                "{}/v1/badges/icons?badgeIds={ids}&size={}&format={}&isCircular={circular}",
                self.ep.thumbnails,
                pct_encode(size),
                pct_encode(format),
            );
            let reply = self.get_json(&url, "get badge icon thumbnails")?;
            if let Some(arr) = reply.get("data").and_then(Value::as_array) {
                combined.extend(arr.iter().cloned());
            }
        }
        Ok(json!({ "data": combined }))
    }

    // ------------------------------------------------------------- localization

    /// `GET gameinternationalization/v1/badges/{badgeId}/name-description`
    pub fn get_badge_localizations(&self, badge_id: u64) -> Result<Value> {
        let url = format!(
            "{}/v1/badges/{badge_id}/name-description",
            self.ep.gameinternationalization
        );
        self.get_json(&url, "get badge localizations")
    }

    /// Updates localized name, description, or both via `gameinternationalization`:
    /// - both: `PATCH /v1/badges/{badgeId}/name-description/language-codes/{languageCode}`
    /// - name only: `PATCH /v1/badges/{badgeId}/name/language-codes/{languageCode}`
    /// - description only: `PATCH /v1/badges/{badgeId}/description/language-codes/{languageCode}`
    pub fn set_badge_localization(
        &self,
        badge_id: u64,
        language_code: &str,
        name: Option<&str>,
        description: Option<&str>,
    ) -> Result<Value> {
        let lang = validate_language_code(language_code)?;
        let (url, body) = match (name, description) {
            (Some(n), Some(d)) => (
                format!(
                    "{}/v1/badges/{badge_id}/name-description/language-codes/{lang}",
                    self.ep.gameinternationalization
                ),
                json!({ "name": n, "description": d }),
            ),
            (Some(n), None) => (
                format!(
                    "{}/v1/badges/{badge_id}/name/language-codes/{lang}",
                    self.ep.gameinternationalization
                ),
                json!({ "name": n }),
            ),
            (None, Some(d)) => (
                format!(
                    "{}/v1/badges/{badge_id}/description/language-codes/{lang}",
                    self.ep.gameinternationalization
                ),
                json!({ "description": d }),
            ),
            (None, None) => {
                return Err(Error::new(
                    "Provide name and/or description to set badge localization",
                ));
            }
        };
        self.send_json("PATCH", &url, &body, "update badge localization")
    }

    /// `DELETE gameinternationalization/v1/badges/{badgeId}/name-description/language-codes/{languageCode}`
    pub fn delete_badge_localization(&self, badge_id: u64, language_code: &str) -> Result<Value> {
        let lang = validate_language_code(language_code)?;
        let url = format!(
            "{}/v1/badges/{badge_id}/name-description/language-codes/{lang}",
            self.ep.gameinternationalization
        );
        self.send_json("DELETE", &url, &json!({}), "delete badge localization")
    }

    /// `GET gameinternationalization/v1/badges/{badgeId}/icons`
    pub fn get_badge_localized_icons(
        &self,
        badge_id: u64,
        width: Option<u32>,
        height: Option<u32>,
    ) -> Result<Value> {
        let mut qs = Vec::new();
        if let Some(w) = width {
            qs.push(format!("width={w}"));
        }
        if let Some(h) = height {
            qs.push(format!("height={h}"));
        }
        let suffix = if qs.is_empty() {
            String::new()
        } else {
            format!("?{}", qs.join("&"))
        };
        let url = format!(
            "{}/v1/badges/{badge_id}/icons{suffix}",
            self.ep.gameinternationalization
        );
        self.get_json(&url, "get badge localized icons")
    }

    /// `POST gameinternationalization/v1/badges/{badgeId}/icons/language-codes/{languageCode}`
    /// (multipart field `Files`).
    pub fn upload_badge_localized_icon(
        &self,
        badge_id: u64,
        language_code: &str,
        icon: &BadgeIconUpload<'_>,
    ) -> Result<Value> {
        if icon.bytes.is_empty() {
            return Err(Error::new("Badge icon file is empty"));
        }
        let lang = validate_language_code(language_code)?;
        let (content_type, body) = build_multipart(
            &[],
            Some(("Files", icon.filename, icon.mime, icon.bytes)),
        );
        let url = format!(
            "{}/v1/badges/{badge_id}/icons/language-codes/{lang}",
            self.ep.gameinternationalization
        );
        let (status, text) = self.send_with_retry(
            "POST",
            &url,
            &content_type,
            &body,
            "upload localized badge icon",
        )?;
        self.parse_json_reply(status, text, "upload localized badge icon")
    }

    /// `DELETE gameinternationalization/v1/badges/{badgeId}/icons/language-codes/{languageCode}`
    pub fn delete_badge_localized_icon(&self, badge_id: u64, language_code: &str) -> Result<Value> {
        let lang = validate_language_code(language_code)?;
        let url = format!(
            "{}/v1/badges/{badge_id}/icons/language-codes/{lang}",
            self.ep.gameinternationalization
        );
        self.send_json("DELETE", &url, &json!({}), "delete localized badge icon")
    }

    // ------------------------------------------------------------- HTTP helpers

    fn err(&self, op: &str, detail: String) -> Error {
        if self.session.cookie().appears_in(&detail) {
            Error::new(format!("{op} failed"))
        } else {
            let detail: String = detail.chars().take(400).collect();
            Error::new(format!("{op}: {detail}"))
        }
    }

    fn get_raw(&self, url: &str, op: &str) -> Result<(u16, String)> {
        let mut attempt = 0;
        loop {
            let (status, text) = self
                .session
                .get_with_timeout(url, Some(Duration::from_secs(30)))
                .map_err(|e| self.err(op, e.0))?;
            if is_transient(status) && attempt < MAX_RETRIES {
                std::thread::sleep(retry_delay(attempt));
                attempt += 1;
                continue;
            }
            return Ok((status, text));
        }
    }

    fn get_raw_with_fallback(&self, primary: &str, fallback: &str, op: &str) -> Result<(u16, String)> {
        let (status, text) = self.get_raw(primary, op)?;
        if status == 404 || status == 410 {
            return self.get_raw(fallback, op);
        }
        Ok((status, text))
    }

    fn get_text(&self, url: &str, op: &str) -> Result<String> {
        let (status, text) = self.get_raw(url, op)?;
        if (200..300).contains(&status) {
            Ok(text)
        } else {
            Err(self.http_err(status, &text, op))
        }
    }

    fn get_json(&self, url: &str, op: &str) -> Result<Value> {
        let (status, text) = self.get_raw(url, op)?;
        self.parse_json_reply(status, text, op)
    }

    fn get_json_with_fallback(&self, primary: &str, fallback: &str, op: &str) -> Result<Value> {
        let (status, text) = self.get_raw_with_fallback(primary, fallback, op)?;
        self.parse_json_reply(status, text, op)
    }

    fn send_with_retry(
        &self,
        method: &str,
        url: &str,
        content_type: &str,
        body: &[u8],
        op: &str,
    ) -> Result<(u16, String)> {
        let mut attempt = 0;
        loop {
            let (status, text) = self
                .session
                .send_csrf_with_timeout(method, url, content_type, body, Some(Duration::from_secs(60)))
                .map_err(|e| self.err(op, e.0))?;
            if is_transient(status) && attempt < MAX_RETRIES {
                std::thread::sleep(retry_delay(attempt));
                attempt += 1;
                continue;
            }
            return Ok((status, text));
        }
    }

    fn send_json(&self, method: &str, url: &str, payload: &Value, op: &str) -> Result<Value> {
        let body = payload.to_string();
        let (status, text) =
            self.send_with_retry(method, url, "application/json", body.as_bytes(), op)?;
        self.parse_json_reply(status, text, op)
    }

    fn parse_json_reply(&self, status: u16, text: String, op: &str) -> Result<Value> {
        if !(200..300).contains(&status) {
            return Err(self.http_err(status, &text, op));
        }
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(json!({}));
        }
        serde_json::from_str(trimmed)
            .map_err(|e| self.err(op, format!("invalid JSON reply: {e}")))
    }

    fn http_err(&self, status: u16, body: &str, op: &str) -> Error {
        let detail = parse_roblox_error(body).unwrap_or_else(|| body.trim().to_owned());
        if detail.is_empty() {
            self.err(op, format!("HTTP {status}"))
        } else {
            self.err(op, format!("HTTP {status}: {detail}"))
        }
    }
}

fn is_transient(status: u16) -> bool {
    matches!(status, 429 | 500 | 502 | 503 | 504)
}

fn retry_delay(attempt: usize) -> Duration {
    #[cfg(test)]
    let ms = [15u64, 30, 60][attempt.min(2)];
    #[cfg(not(test))]
    let ms = [500u64, 1500, 3000][attempt.min(2)];
    Duration::from_millis(ms)
}

fn snap_limit(n: u32) -> u32 {
    match n {
        0..=10 => 10,
        11..=25 => 25,
        26..=50 => 50,
        _ => 100,
    }
}

fn join_ids(ids: &[u64]) -> String {
    ids.iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn validate_language_code(code: &str) -> Result<&str> {
    let trimmed = code.trim();
    if trimmed.is_empty()
        || trimmed.len() > 32
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(Error::new(format!(
            "Invalid language_code {code:?} (expected e.g. \"en\", \"es\", \"pt-br\", \"zh-hans\")"
        )));
    }
    Ok(trimmed)
}

fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn sanitize_filename(name: &str) -> String {
    let clean: String = name
        .chars()
        .filter(|&c| c != '"' && c != '\r' && c != '\n' && c != '\\')
        .collect();
    if clean.is_empty() {
        "icon.png".into()
    } else {
        clean
    }
}

/// Builds a `multipart/form-data` body containing text fields and an optional binary file field.
pub(crate) fn build_multipart(
    fields: &[(&str, &str)],
    file: Option<(&str, &str, &str, &[u8])>,
) -> (String, Vec<u8>) {
    let mut boundary = "----rustudio-badge-9a4e".to_owned();
    let collides = |b: &str| {
        fields.iter().any(|(_, v)| v.contains(b))
            || file.is_some_and(|(_, _, _, bytes)| {
                bytes.windows(b.len()).any(|w| w == b.as_bytes())
            })
    };
    while collides(&boundary) {
        boundary.push('x');
    }
    let mut body = Vec::new();
    for (k, v) in fields {
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                .as_bytes(),
        );
    }
    if let Some((field, filename, mime, bytes)) = file {
        let safe_name = sanitize_filename(filename);
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{safe_name}\"\r\nContent-Type: {mime}\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

fn parse_roblox_error(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    if let Some(errs) = v.get("errors").and_then(Value::as_array) {
        let msgs: Vec<String> = errs
            .iter()
            .filter_map(|e| {
                let msg = e
                    .get("userFacingMessage")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| e.get("message").and_then(Value::as_str))?;
                match e.get("code").and_then(Value::as_i64) {
                    Some(c) => Some(format!("[{c}] {msg}")),
                    None => Some(msg.to_owned()),
                }
            })
            .collect();
        if !msgs.is_empty() {
            return Some(msgs.join("; "));
        }
    }
    v.get("message")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{MockReply, MockServer};
    use crate::session::{Cookie, Profile};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn mock_session() -> Session {
        Session::unchecked(
            Cookie::new("badge-secret-cookie-value").unwrap(),
            Profile {
                id: 42,
                name: "TestCreator".into(),
                display_name: "TestCreator".into(),
            },
        )
    }

    #[test]
    fn partial_update_rejects_incomplete_badge_before_writing() {
        let srv = MockServer::start(Arc::new(|r| {
            assert_eq!(r.method, "GET");
            MockReply::json(200, r#"{"name":"Winner","description":"First place"}"#)
        })).unwrap();
        let api = BadgesApi::with_endpoints(mock_session(), Endpoints::mock(&srv.base));
        let err = api.update_badge(9001, Some("Champion"), None, None).unwrap_err();
        assert!(err.0.contains("enabled state"));
    }

    #[test]
    fn metadata_quota_and_reorder_auth() {
        let srv = MockServer::start(Arc::new(|r| match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/badges/v1/badges/metadata") => MockReply::json(
                200,
                r#"{"badgeCreationPrice":100,"maxBadgeNameLength":50,"maxBadgeDescriptionLength":1000,"defaultBadgeIconImageId":118488295868225}"#,
            ),
            ("GET", "/badges/v1/universes/777/free-badges-quota") => MockReply::json(200, "5"),
            ("GET", "/badges/v1/universes/777/badges/is-authorized-to-reorder") => {
                MockReply::json(200, r#"{"isAuthorized":true}"#)
            }
            _ => MockReply::json(404, "{}"),
        }))
        .unwrap();

        let api = BadgesApi::with_endpoints(mock_session(), Endpoints::mock(&srv.base));
        let meta = api.get_metadata().unwrap();
        assert_eq!(meta["badgeCreationPrice"], 100);
        assert_eq!(api.get_free_quota(777).unwrap(), 5);
        assert_eq!(api.is_authorized_to_reorder(777).unwrap()["isAuthorized"], true);
    }

    #[test]
    fn create_update_icon_and_reorder_with_csrf_dance() {
        let srv = MockServer::start(Arc::new(|r| {
            let needs_csrf = matches!(r.method.as_str(), "POST" | "PATCH" | "DELETE");
            if needs_csrf && r.header("x-csrf-token") != Some("csrf-ok") {
                return MockReply::json(403, r#"{"errors":[{"code":0,"message":"Token Validation Failed"}]}"#)
                    .with_header("x-csrf-token", "csrf-ok");
            }
            match (r.method.as_str(), r.path.as_str()) {
                ("POST", "/badges/v1/universes/777/badges") => {
                    let body = String::from_utf8_lossy(&r.body);
                    assert!(body.contains("name=\"name\"\r\n\r\nWinner\r\n"));
                    assert!(body.contains("name=\"paymentSourceType\"\r\n\r\n2\r\n"));
                    assert!(body.contains("name=\"expectedCost\"\r\n\r\n0\r\n"));
                    assert!(body.contains("name=\"isActive\"\r\n\r\ntrue\r\n"));
                    assert!(body.contains("name=\"files\"; filename=\"win.png\""));
                    MockReply::json(
                        200,
                        r#"{"id":9001,"name":"Winner","description":"You won!","enabled":true,"iconImageId":555}"#,
                    )
                }
                ("GET", "/badges/v1/badges/9001") => MockReply::json(
                    200,
                    r#"{"id":9001,"name":"Winner","description":"You won!","enabled":true,"iconImageId":555}"#,
                ),
                ("PATCH", "/badges/v1/badges/9001") => {
                    let v: Value = serde_json::from_slice(&r.body).unwrap();
                    assert_eq!(v["name"], "Winner");
                    assert_eq!(v["description"], "You won!");
                    assert_eq!(v["enabled"], false);
                    MockReply::json(200, "{}")
                }
                ("POST", "/badges/v1/badges/9001/icon") => {
                    // Simulate 404 on badges host to verify publish fallback
                    MockReply::json(404, "{}")
                }
                ("POST", "/publish/v1/badges/9001/icon") => {
                    let body = String::from_utf8_lossy(&r.body);
                    assert!(body.contains("name=\"Files\"; filename=\"new.png\""));
                    MockReply::json(200, r#"{"targetId":777888}"#)
                }
                ("PATCH", "/badges/v1/universes/777/badges") => {
                    let v: Value = serde_json::from_slice(&r.body).unwrap();
                    assert_eq!(v["orderingBins"][0]["Ids"], json!([9002, 9001]));
                    assert_eq!(v["orderingBins"][0]["UpperBound"], json!(9000));
                    MockReply::json(200, "{}")
                }
                _ => MockReply::json(404, "{}"),
            }
        }))
        .unwrap();

        let api = BadgesApi::with_endpoints(mock_session(), Endpoints::mock(&srv.base));
        let created = api
            .create_badge(&CreateBadgeRequest {
                universe_id: 777,
                name: "Winner",
                description: "You won!",
                payment_source: PaymentSourceType::Group,
                expected_cost: 0,
                is_active: true,
                idempotency_key: None,
                icon: Some(BadgeIconUpload {
                    filename: "win.png",
                    mime: "image/png",
                    bytes: b"\x89PNG\r\n\x1a\n",
                }),
            })
            .unwrap();
        assert_eq!(created["id"], 9001);

        // Partial update preserves name & description by fetching current badge first.
        let updated = api.update_badge(9001, None, None, Some(false)).unwrap();
        assert_eq!(updated["name"], "Winner");
        assert_eq!(updated["enabled"], false);

        // Icon upload falls back to publish.roblox.com when badges returns 404.
        let icon = api
            .upload_badge_icon(
                9001,
                &BadgeIconUpload {
                    filename: "new.png",
                    mime: "image/png",
                    bytes: b"\x89PNG",
                },
            )
            .unwrap();
        assert_eq!(icon["targetId"], 777888);

        // Reorder uses orderingBins.
        api.reorder_badges(
            777,
            &[OrderingBin {
                upper_bound: Some(9000),
                ids: vec![9002, 9001],
                lower_bound: None,
            }],
        )
        .unwrap();
    }

    #[test]
    fn user_badges_awarded_dates_204_remove_and_thumbnails() {
        let srv = MockServer::start(Arc::new(|r| match (r.method.as_str(), r.path.as_str()) {
            ("GET", p) if p.starts_with("/badges/v3/users/42/badges?") => MockReply::json(
                200,
                r#"{"previousPageCursor":null,"nextPageCursor":null,"data":[{"id":10,"name":"First"}]}"#,
            ),
            ("GET", "/badges/v3/users/42/badges/10/awarded-date") => {
                MockReply::json(200, r#"{"badgeId":10,"awardedDate":"2026-01-02T03:04:05Z"}"#)
            }
            ("GET", "/badges/v3/users/42/badges/11/awarded-date") => MockReply::json(204, ""),
            ("GET", "/badges/v3/users/42/badges/awarded-dates?badgeIds=10,11") => MockReply::json(
                200,
                r#"{"data":[{"badgeId":10,"awardedDate":"2026-01-02T03:04:05Z"}]}"#,
            ),
            ("DELETE", "/badges/v1/user/badges/10") => MockReply::json(200, "{}"),
            ("GET", "/thumbnails/v1/badges/icons?badgeIds=10,11&size=150x150&format=Png&isCircular=false") => {
                MockReply::json(
                    200,
                    r#"{"data":[{"targetId":10,"state":"Completed","imageUrl":"https://tr.rbxcdn.com/10.png"}]}"#,
                )
            }
            _ => MockReply::json(404, "{}"),
        }))
        .unwrap();

        let api = BadgesApi::with_endpoints(mock_session(), Endpoints::mock(&srv.base));
        let listed = api.list_user_badges(42, Some(25), None, Some("Desc")).unwrap();
        assert_eq!(listed["data"][0]["id"], 10);

        let hit = api.get_user_badge_awarded_date(42, 10).unwrap();
        assert_eq!(hit["awarded"], true);
        let miss = api.get_user_badge_awarded_date(42, 11).unwrap();
        assert_eq!(miss["awarded"], false);
        assert!(miss["awardedDate"].is_null());

        let batch = api.get_user_badges_awarded_dates(42, &[10, 11]).unwrap();
        assert_eq!(batch["awardedCount"], 1);

        let removed = api.remove_user_badge(10).unwrap();
        assert_eq!(removed["removed"], true);

        let thumbs = api
            .get_badge_icon_thumbnails(&[10, 11], "150x150", "Png", false)
            .unwrap();
        assert_eq!(thumbs["data"][0]["imageUrl"], "https://tr.rbxcdn.com/10.png");
    }

    #[test]
    fn localization_text_and_icons_and_pagination() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls2 = calls.clone();
        let srv = MockServer::start(Arc::new(move |r| match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/gameinternationalization/v1/badges/50/name-description") => MockReply::json(
                200,
                r#"{"data":[{"languageCode":"es","name":"Ganador","description":"Ganaste"}]}"#,
            ),
            ("PATCH", "/gameinternationalization/v1/badges/50/name-description/language-codes/fr") => {
                let v: Value = serde_json::from_slice(&r.body).unwrap();
                assert_eq!(v["name"], "Gagnant");
                assert_eq!(v["description"], "Bravo");
                MockReply::json(200, "{}")
            }
            ("PATCH", "/gameinternationalization/v1/badges/50/name/language-codes/de") => {
                let v: Value = serde_json::from_slice(&r.body).unwrap();
                assert_eq!(v["name"], "Sieger");
                MockReply::json(200, "{}")
            }
            ("DELETE", "/gameinternationalization/v1/badges/50/name-description/language-codes/fr") => {
                MockReply::json(200, "{}")
            }
            ("GET", "/gameinternationalization/v1/badges/50/icons?width=150&height=150") => {
                MockReply::json(200, r#"{"data":[{"languageCode":"es","imageId":123}]}"#)
            }
            ("POST", "/gameinternationalization/v1/badges/50/icons/language-codes/es") => {
                let body = String::from_utf8_lossy(&r.body);
                assert!(body.contains("name=\"Files\"; filename=\"es.png\""));
                MockReply::json(200, r#"{"imageId":456}"#)
            }
            ("DELETE", "/gameinternationalization/v1/badges/50/icons/language-codes/es") => {
                MockReply::json(200, "{}")
            }
            ("GET", p) if p.starts_with("/badges/v1/universes/777/badges?") => {
                let n = calls2.fetch_add(1, Ordering::Relaxed);
                if n == 0 {
                    MockReply::json(
                        200,
                        r#"{"nextPageCursor":"abc+123=","data":[{"id":1},{"id":2}]}"#,
                    )
                } else {
                    assert!(p.contains("cursor=abc%2B123%3D"));
                    MockReply::json(200, r#"{"nextPageCursor":null,"data":[{"id":3}]}"#)
                }
            }
            _ => MockReply::json(404, "{}"),
        }))
        .unwrap();

        let api = BadgesApi::with_endpoints(mock_session(), Endpoints::mock(&srv.base));
        let locs = api.get_badge_localizations(50).unwrap();
        assert_eq!(locs["data"][0]["languageCode"], "es");
        api.set_badge_localization(50, "fr", Some("Gagnant"), Some("Bravo")).unwrap();
        api.set_badge_localization(50, "de", Some("Sieger"), None).unwrap();
        api.delete_badge_localization(50, "fr").unwrap();
        let icons = api.get_badge_localized_icons(50, Some(150), Some(150)).unwrap();
        assert_eq!(icons["data"][0]["imageId"], 123);
        let up = api
            .upload_badge_localized_icon(
                50,
                "es",
                &BadgeIconUpload {
                    filename: "es.png",
                    mime: "image/png",
                    bytes: b"png",
                },
            )
            .unwrap();
        assert_eq!(up["imageId"], 456);
        api.delete_badge_localized_icon(50, "es").unwrap();

        // Reject path traversal in language code.
        assert!(api.delete_badge_localization(50, "../en").is_err());

        // Auto-pagination percent-encodes cursors and merges pages.
        let all = api.list_all_universe_badges(777, Some("Rank"), Some("Asc")).unwrap();
        assert_eq!(all["count"], 3);
        assert_eq!(all["pagesFetched"], 2);
    }

    #[test]
    fn errors_parse_roblox_codes_and_scrub_cookie() {
        let srv = MockServer::start(Arc::new(|r| match r.path.as_str() {
            "/badges/v1/badges/1" => MockReply::json(
                400,
                r#"{"errors":[{"code":18,"message":"Expected badge cost is different from the actual badge cost."}]}"#,
            ),
            "/badges/v1/badges/2" => MockReply::json(500, "leaked badge-secret-cookie-value here"),
            _ => MockReply::json(404, "{}"),
        }))
        .unwrap();

        let api = BadgesApi::with_endpoints(mock_session(), Endpoints::mock(&srv.base));
        let e1 = api.get_badge(1).unwrap_err();
        assert!(e1.0.contains("[18]"), "got: {}", e1.0);
        let e2 = api.get_badge(2).unwrap_err();
        assert!(!e2.0.contains("badge-secret-cookie-value"), "leaked cookie: {}", e2.0);
    }
}
