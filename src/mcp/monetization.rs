//! MCP tool handlers for Roblox Creator Monetization management:
//! Game Passes, Developer Products, Experience Subscriptions, and Experience
//! Monetization Settings (Paid Access, Private/VIP Servers, Third-Party Sales,
//! Rewarded Ads).

use std::path::PathBuf;

use rustudio_account::cloud::{CloudApi, Endpoints};
use rustudio_account::game_settings::{ConfigSaveError, ConfigurationPatch, DeveloperProduct};
use rustudio_account::monetization::{
    CreateDevProductRequest, CreateGamePassRequest, ExperienceSubscription, GamePass,
    MonetizationApi, MonetizationImageUpload, UpdateDevProductRequest, UpdateGamePassRequest,
};
use serde_json::{json, Value as J};

use super::badges::{read_badge_icon_file, spawn_bg_json};
use super::Step;
use crate::app::Editor;

type R<T> = Result<T, String>;

const PAID_ACCESS_MIN_ROBUX: u64 = 25;
const PAID_ACCESS_MAX_ROBUX: u64 = 1000;
const PRIVATE_SERVER_MIN_PAID_ROBUX: u64 = 10;

fn opt_str<'a>(a: &'a J, k: &str) -> R<Option<&'a str>> {
    match a.get(k) {
        None | Some(J::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(Some)
            .ok_or_else(|| format!("{k:?} must be a string")),
    }
}

fn opt_bool(a: &J, k: &str) -> R<Option<bool>> {
    match a.get(k) {
        None | Some(J::Null) => Ok(None),
        Some(v) => v
            .as_bool()
            .map(Some)
            .ok_or_else(|| format!("{k:?} must be a boolean")),
    }
}

fn flag(a: &J, k: &str, default: bool) -> R<bool> {
    Ok(opt_bool(a, k)?.unwrap_or(default))
}

fn req_u64_pos(a: &J, k: &str) -> R<u64> {
    a.get(k)
        .and_then(J::as_u64)
        .filter(|&id| id > 0)
        .ok_or_else(|| format!("Missing or invalid positive integer {k:?}"))
}

fn opt_u64_nonneg(a: &J, k: &str) -> R<Option<u64>> {
    match a.get(k) {
        None | Some(J::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("{k:?} must be a non-negative integer")),
    }
}

fn req_u64_nonneg(a: &J, k: &str) -> R<u64> {
    a.get(k)
        .and_then(J::as_u64)
        .ok_or_else(|| format!("Missing or invalid non-negative integer {k:?}"))
}

fn opt_page_size(a: &J, k: &str) -> R<u32> {
    match a.get(k) {
        None | Some(J::Null) => Ok(50),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| (1..=100).contains(&n))
            .ok_or_else(|| format!("{k:?} must be an integer between 1 and 100")),
    }
}

fn game_pass_json(gp: &GamePass) -> J {
    let mut v = serde_json::to_value(gp).unwrap_or_else(|_| json!({}));
    if let Some(icon_id) = gp.icon_image_asset_id.filter(|&id| id > 0) {
        v["icon_content_id"] = json!(format!("rbxassetid://{icon_id}"));
    }
    v
}

fn dev_product_json(dp: &DeveloperProduct) -> J {
    let mut v = serde_json::to_value(dp).unwrap_or_else(|_| json!({}));
    if let Some(icon_id) = dp.icon_image_asset_id.filter(|&id| id > 0) {
        v["icon_content_id"] = json!(format!("rbxassetid://{icon_id}"));
    }
    v
}

fn subscription_json(sub: &ExperienceSubscription) -> J {
    let mut v = serde_json::to_value(sub).unwrap_or_else(|_| json!({}));
    if let Some(icon_id) = sub.icon_image_asset_id.filter(|&id| id > 0) {
        v["icon_content_id"] = json!(format!("rbxassetid://{icon_id}"));
    }
    v
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedCreateGamePass {
    name: String,
    description: String,
    price_in_robux: Option<u64>,
    is_for_sale: bool,
    is_regional_pricing_enabled: bool,
    icon_path: Option<PathBuf>,
}

fn parse_create_game_pass_args(a: &J) -> R<ParsedCreateGamePass> {
    let name = opt_str(a, "name")?
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or("Missing or empty \"name\"")?
        .to_owned();
    let description = opt_str(a, "description")?.unwrap_or("").to_owned();
    let raw_price = opt_u64_nonneg(a, "price_in_robux")?;
    let is_for_sale = opt_bool(a, "is_for_sale")?.unwrap_or(raw_price.is_some());
    if is_for_sale && !raw_price.is_some_and(|p| p >= 1) {
        return Err(
            "\"price_in_robux\" must be at least 1 Robux when \"is_for_sale\" is true".into(),
        );
    }
    let price_in_robux = match raw_price {
        Some(0) if !is_for_sale => None,
        other => other,
    };
    let is_regional_pricing_enabled = flag(a, "is_regional_pricing_enabled", false)?;
    let icon_path = match opt_str(a, "icon_path")? {
        None => None,
        Some(raw) => {
            let p = PathBuf::from(raw);
            if !p.is_absolute() {
                return Err("\"icon_path\" must be an absolute path".into());
            }
            Some(p)
        }
    };
    Ok(ParsedCreateGamePass {
        name,
        description,
        price_in_robux,
        is_for_sale,
        is_regional_pricing_enabled,
        icon_path,
    })
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedUpdateGamePass {
    game_pass_id: u64,
    name: Option<String>,
    description: Option<String>,
    price_in_robux: Option<u64>,
    is_for_sale: Option<bool>,
    is_regional_pricing_enabled: Option<bool>,
    icon_path: Option<PathBuf>,
}

fn parse_update_game_pass_args(a: &J) -> R<ParsedUpdateGamePass> {
    let game_pass_id = req_u64_pos(a, "game_pass_id")?;
    let name = match opt_str(a, "name")? {
        None => None,
        Some(n) => {
            let trimmed = n.trim();
            if trimmed.is_empty() {
                return Err("\"name\" cannot be empty".into());
            }
            Some(trimmed.to_owned())
        }
    };
    let description = opt_str(a, "description")?.map(str::to_owned);
    let price_in_robux = opt_u64_nonneg(a, "price_in_robux")?;
    let is_for_sale = opt_bool(a, "is_for_sale")?;
    let is_regional_pricing_enabled = opt_bool(a, "is_regional_pricing_enabled")?;
    let icon_path = match opt_str(a, "icon_path")? {
        None => None,
        Some(raw) => {
            let p = PathBuf::from(raw);
            if !p.is_absolute() {
                return Err("\"icon_path\" must be an absolute path".into());
            }
            Some(p)
        }
    };
    if let Some(0) = price_in_robux {
        return Err(
            "\"price_in_robux\" must be at least 1 Robux (set \"is_for_sale\": false to take a game pass off sale)"
                .into(),
        );
    }
    if name.is_none()
        && description.is_none()
        && price_in_robux.is_none()
        && is_for_sale.is_none()
        && is_regional_pricing_enabled.is_none()
        && icon_path.is_none()
    {
        return Err(
            "Provide at least one of \"name\", \"description\", \"price_in_robux\", \"is_for_sale\", \"is_regional_pricing_enabled\", or \"icon_path\""
                .into(),
        );
    }
    Ok(ParsedUpdateGamePass {
        game_pass_id,
        name,
        description,
        price_in_robux,
        is_for_sale,
        is_regional_pricing_enabled,
        icon_path,
    })
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedCreateDevProduct {
    name: String,
    price_in_robux: u64,
    description: String,
    is_for_sale: bool,
    is_regional_pricing_enabled: bool,
    store_page_enabled: bool,
    icon_path: Option<PathBuf>,
}

fn parse_create_dev_product_args(a: &J) -> R<ParsedCreateDevProduct> {
    let name = opt_str(a, "name")?
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or("Missing or empty \"name\"")?
        .to_owned();
    let price_in_robux = req_u64_nonneg(a, "price_in_robux")?;
    let description = opt_str(a, "description")?.unwrap_or("").to_owned();
    let is_for_sale = flag(a, "is_for_sale", true)?;
    if is_for_sale && price_in_robux < 1 {
        return Err(
            "\"price_in_robux\" must be at least 1 Robux when \"is_for_sale\" is true".into(),
        );
    }
    let is_regional_pricing_enabled = flag(a, "is_regional_pricing_enabled", false)?;
    let store_page_enabled = flag(a, "store_page_enabled", false)?;
    let icon_path = match opt_str(a, "icon_path")? {
        None => None,
        Some(raw) => {
            let p = PathBuf::from(raw);
            if !p.is_absolute() {
                return Err("\"icon_path\" must be an absolute path".into());
            }
            Some(p)
        }
    };
    Ok(ParsedCreateDevProduct {
        name,
        price_in_robux,
        description,
        is_for_sale,
        is_regional_pricing_enabled,
        store_page_enabled,
        icon_path,
    })
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedUpdateDevProduct {
    product_id: u64,
    name: Option<String>,
    price_in_robux: Option<u64>,
    description: Option<String>,
    is_for_sale: Option<bool>,
    is_regional_pricing_enabled: Option<bool>,
    store_page_enabled: Option<bool>,
    icon_path: Option<PathBuf>,
}

fn parse_update_dev_product_args(a: &J) -> R<ParsedUpdateDevProduct> {
    let product_id = req_u64_pos(a, "product_id")?;
    let name = match opt_str(a, "name")? {
        None => None,
        Some(n) => {
            let trimmed = n.trim();
            if trimmed.is_empty() {
                return Err("\"name\" cannot be empty".into());
            }
            Some(trimmed.to_owned())
        }
    };
    let price_in_robux = opt_u64_nonneg(a, "price_in_robux")?;
    let description = opt_str(a, "description")?.map(str::to_owned);
    let is_for_sale = opt_bool(a, "is_for_sale")?;
    let is_regional_pricing_enabled = opt_bool(a, "is_regional_pricing_enabled")?;
    let store_page_enabled = opt_bool(a, "store_page_enabled")?;
    let icon_path = match opt_str(a, "icon_path")? {
        None => None,
        Some(raw) => {
            let p = PathBuf::from(raw);
            if !p.is_absolute() {
                return Err("\"icon_path\" must be an absolute path".into());
            }
            Some(p)
        }
    };
    if price_in_robux == Some(0) && is_for_sale != Some(false) {
        return Err(
            "\"price_in_robux\" must be at least 1 Robux when for sale (set \"is_for_sale\": false to take a developer product off sale)"
                .into(),
        );
    }
    if name.is_none()
        && price_in_robux.is_none()
        && description.is_none()
        && is_for_sale.is_none()
        && is_regional_pricing_enabled.is_none()
        && store_page_enabled.is_none()
        && icon_path.is_none()
    {
        return Err(
            "Provide at least one of \"name\", \"price_in_robux\", \"description\", \"is_for_sale\", \"is_regional_pricing_enabled\", \"store_page_enabled\", or \"icon_path\""
                .into(),
        );
    }
    Ok(ParsedUpdateDevProduct {
        product_id,
        name,
        price_in_robux,
        description,
        is_for_sale,
        is_regional_pricing_enabled,
        store_page_enabled,
        icon_path,
    })
}

fn parse_monetization_settings_patch(a: &J) -> R<ConfigurationPatch> {
    let is_for_sale = opt_bool(a, "is_for_sale")?;
    let price = opt_u64_nonneg(a, "price")?;
    if let Some(p) = price {
        if !(PAID_ACCESS_MIN_ROBUX..=PAID_ACCESS_MAX_ROBUX).contains(&p) {
            return Err(format!(
                "Paid Access \"price\" must be between {PAID_ACCESS_MIN_ROBUX} and {PAID_ACCESS_MAX_ROBUX} Robux (got {p})"
            ));
        }
    }
    let allow_private_servers = opt_bool(a, "allow_private_servers")?;
    let private_server_price = opt_u64_nonneg(a, "private_server_price")?;
    if let Some(p) = private_server_price {
        if p != 0 && p < PRIVATE_SERVER_MIN_PAID_ROBUX {
            return Err(format!(
                "Private server \"private_server_price\" must be 0 (free) or at least {PRIVATE_SERVER_MIN_PAID_ROBUX} Robux (got {p})"
            ));
        }
    }
    let allow_third_party_sales = opt_bool(a, "allow_third_party_sales")?;
    let allow_rewarded_ads = opt_bool(a, "allow_rewarded_ads")?;

    let patch = ConfigurationPatch {
        is_for_sale,
        price,
        allow_private_servers,
        private_server_price,
        allow_third_party_sales,
        allow_rewarded_ads,
        ..Default::default()
    };
    if patch.is_empty() {
        return Err(
            "Provide at least one monetization setting to update (\"is_for_sale\", \"price\", \"allow_private_servers\", \"private_server_price\", \"allow_third_party_sales\", or \"allow_rewarded_ads\")"
                .into(),
        );
    }
    Ok(patch)
}

fn format_config_save_error(universe_id: u64, err: &ConfigSaveError) -> String {
    if let Some(cooldown) = &err.vip_price_cooldown {
        let payload = json!({
            "universe_id": universe_id,
            "updated": false,
            "error": err.message,
            "vip_price_cooldown": cooldown,
        });
        return serde_json::to_string_pretty(&payload).unwrap_or_else(|_| err.message.clone());
    }
    err.message.clone()
}

impl Editor {
    // -------------------------------------------------------------- Game Passes

    pub(crate) fn mcp_list_game_passes(&self, a: &J) -> R<Step> {
        let universe_id = self.mcp_resolve_universe_id(a)?;
        let page_size = opt_page_size(a, "page_size")?;
        let page_token = opt_str(a, "page_token")?.map(str::to_owned);
        let fetch_all = flag(a, "fetch_all", false)?;
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("list_game_passes", 60, move || {
            let api = MonetizationApi::new(session);
            if fetch_all {
                let passes = api.list_all_game_passes(universe_id).map_err(|e| e.0)?;
                let items: Vec<J> = passes.iter().map(game_pass_json).collect();
                Ok(json!({
                    "universe_id": universe_id,
                    "count": items.len(),
                    "game_passes": items,
                }))
            } else {
                let (passes, next_page_token, _) = api
                    .list_game_passes(universe_id, page_size, page_token.as_deref())
                    .map_err(|e| e.0)?;
                let items: Vec<J> = passes.iter().map(game_pass_json).collect();
                Ok(json!({
                    "universe_id": universe_id,
                    "count": items.len(),
                    "next_page_token": next_page_token,
                    "game_passes": items,
                }))
            }
        })
    }

    pub(crate) fn mcp_get_game_pass(&self, a: &J) -> R<Step> {
        let game_pass_id = req_u64_pos(a, "game_pass_id")?;
        let universe_id = self.mcp_resolve_universe_id(a)?;
        let include_thumbnail = flag(a, "include_thumbnail", false)?;
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("get_game_pass", 45, move || {
            let api = MonetizationApi::new(session);
            let (pass, raw) = api
                .get_game_pass(universe_id, game_pass_id)
                .map_err(|e| e.0)?;
            let mut out = json!({
                "universe_id": universe_id,
                "game_pass": game_pass_json(&pass),
                "raw": raw,
            });
            if include_thumbnail {
                let thumbs = api
                    .get_game_pass_thumbnails(&[game_pass_id], "150x150")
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

    pub(crate) fn mcp_create_game_pass(&self, a: &J) -> R<Step> {
        let universe_id = self.mcp_resolve_universe_id(a)?;
        let parsed = parse_create_game_pass_args(a)?;
        let icon = match &parsed.icon_path {
            Some(p) => Some(read_badge_icon_file(p)?),
            None => None,
        };
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("create_game_pass", 90, move || {
            let api = MonetizationApi::new(session);
            let icon_ref = icon.as_ref().map(|(f, m, b)| MonetizationImageUpload {
                filename: f,
                mime: m,
                bytes: b,
            });
            let (created, raw) = api
                .create_game_pass(&CreateGamePassRequest {
                    universe_id,
                    name: &parsed.name,
                    description: &parsed.description,
                    price_in_robux: parsed.price_in_robux,
                    is_for_sale: parsed.is_for_sale,
                    is_regional_pricing_enabled: parsed.is_regional_pricing_enabled,
                    icon: icon_ref,
                })
                .map_err(|e| e.0)?;
            Ok(json!({
                "universe_id": universe_id,
                "game_pass": game_pass_json(&created),
                "raw": raw,
            }))
        })
    }

    pub(crate) fn mcp_update_game_pass(&self, a: &J) -> R<Step> {
        let universe_id = self.mcp_resolve_universe_id(a)?;
        let parsed = parse_update_game_pass_args(a)?;
        let icon = match &parsed.icon_path {
            Some(p) => Some(read_badge_icon_file(p)?),
            None => None,
        };
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("update_game_pass", 90, move || {
            let api = MonetizationApi::new(session);
            let icon_ref = icon.as_ref().map(|(f, m, b)| MonetizationImageUpload {
                filename: f,
                mime: m,
                bytes: b,
            });
            let reply = api
                .update_game_pass(&UpdateGamePassRequest {
                    universe_id,
                    game_pass_id: parsed.game_pass_id,
                    name: parsed.name.as_deref(),
                    description: parsed.description.as_deref(),
                    price_in_robux: parsed.price_in_robux,
                    is_for_sale: parsed.is_for_sale,
                    is_regional_pricing_enabled: parsed.is_regional_pricing_enabled,
                    icon: icon_ref,
                })
                .map_err(|e| e.0)?;
            Ok(json!({
                "universe_id": universe_id,
                "game_pass_id": parsed.game_pass_id,
                "updated": true,
                "response": reply,
            }))
        })
    }

    // ------------------------------------------------------- Developer Products

    pub(crate) fn mcp_list_developer_products(&self, a: &J) -> R<Step> {
        let universe_id = self.mcp_resolve_universe_id(a)?;
        let page_size = opt_page_size(a, "page_size")?;
        let page_token = opt_str(a, "page_token")?.map(str::to_owned);
        let fetch_all = flag(a, "fetch_all", false)?;
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("list_developer_products", 60, move || {
            let api = MonetizationApi::new(session);
            if fetch_all {
                let products = api
                    .list_all_developer_products(universe_id)
                    .map_err(|e| e.0)?;
                let items: Vec<J> = products.iter().map(dev_product_json).collect();
                Ok(json!({
                    "universe_id": universe_id,
                    "count": items.len(),
                    "developer_products": items,
                }))
            } else {
                let (products, next_page_token, _) = api
                    .list_developer_products(universe_id, page_size, page_token.as_deref())
                    .map_err(|e| e.0)?;
                let items: Vec<J> = products.iter().map(dev_product_json).collect();
                Ok(json!({
                    "universe_id": universe_id,
                    "count": items.len(),
                    "next_page_token": next_page_token,
                    "developer_products": items,
                }))
            }
        })
    }

    pub(crate) fn mcp_get_developer_product(&self, a: &J) -> R<Step> {
        let product_id = req_u64_pos(a, "product_id")?;
        let universe_id = self.mcp_resolve_universe_id(a)?;
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("get_developer_product", 45, move || {
            let api = MonetizationApi::new(session);
            let (product, raw) = api
                .get_developer_product(universe_id, product_id)
                .map_err(|e| e.0)?;
            Ok(json!({
                "universe_id": universe_id,
                "developer_product": dev_product_json(&product),
                "raw": raw,
            }))
        })
    }

    pub(crate) fn mcp_create_developer_product(&self, a: &J) -> R<Step> {
        let universe_id = self.mcp_resolve_universe_id(a)?;
        let parsed = parse_create_dev_product_args(a)?;
        let icon = match &parsed.icon_path {
            Some(p) => Some(read_badge_icon_file(p)?),
            None => None,
        };
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("create_developer_product", 90, move || {
            let api = MonetizationApi::new(session);
            let icon_ref = icon.as_ref().map(|(f, m, b)| MonetizationImageUpload {
                filename: f,
                mime: m,
                bytes: b,
            });
            let (created, raw) = api
                .create_developer_product(&CreateDevProductRequest {
                    universe_id,
                    name: &parsed.name,
                    description: &parsed.description,
                    price_in_robux: parsed.price_in_robux,
                    is_for_sale: parsed.is_for_sale,
                    is_regional_pricing_enabled: parsed.is_regional_pricing_enabled,
                    store_page_enabled: parsed.store_page_enabled,
                    icon: icon_ref,
                })
                .map_err(|e| e.0)?;
            Ok(json!({
                "universe_id": universe_id,
                "developer_product": dev_product_json(&created),
                "raw": raw,
            }))
        })
    }

    pub(crate) fn mcp_update_developer_product(&self, a: &J) -> R<Step> {
        let universe_id = self.mcp_resolve_universe_id(a)?;
        let parsed = parse_update_dev_product_args(a)?;
        let icon = match &parsed.icon_path {
            Some(p) => Some(read_badge_icon_file(p)?),
            None => None,
        };
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("update_developer_product", 90, move || {
            let api = MonetizationApi::new(session);
            let icon_ref = icon.as_ref().map(|(f, m, b)| MonetizationImageUpload {
                filename: f,
                mime: m,
                bytes: b,
            });
            let reply = api
                .update_developer_product(&UpdateDevProductRequest {
                    universe_id,
                    product_id: parsed.product_id,
                    name: parsed.name.as_deref(),
                    description: parsed.description.as_deref(),
                    price_in_robux: parsed.price_in_robux,
                    is_for_sale: parsed.is_for_sale,
                    is_regional_pricing_enabled: parsed.is_regional_pricing_enabled,
                    store_page_enabled: parsed.store_page_enabled,
                    icon: icon_ref,
                })
                .map_err(|e| e.0)?;
            Ok(json!({
                "universe_id": universe_id,
                "product_id": parsed.product_id,
                "updated": true,
                "response": reply,
            }))
        })
    }

    // ------------------------------------------------- Experience Subscriptions

    pub(crate) fn mcp_list_subscriptions(&self, a: &J) -> R<Step> {
        let universe_id = self.mcp_resolve_universe_id(a)?;
        let page_token = opt_str(a, "page_token")?.map(str::to_owned);
        let fetch_all = flag(a, "fetch_all", false)?;
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("list_subscriptions", 60, move || {
            let api = MonetizationApi::new(session);
            if fetch_all {
                let subs = api.list_all_subscriptions(universe_id).map_err(|e| e.0)?;
                let items: Vec<J> = subs.iter().map(subscription_json).collect();
                Ok(json!({
                    "universe_id": universe_id,
                    "count": items.len(),
                    "subscriptions": items,
                }))
            } else {
                let (subs, next_page_token, _) = api
                    .list_subscriptions(universe_id, page_token.as_deref())
                    .map_err(|e| e.0)?;
                let items: Vec<J> = subs.iter().map(subscription_json).collect();
                Ok(json!({
                    "universe_id": universe_id,
                    "count": items.len(),
                    "next_page_token": next_page_token,
                    "subscriptions": items,
                }))
            }
        })
    }

    pub(crate) fn mcp_get_subscription(&self, a: &J) -> R<Step> {
        let subscription_id = opt_str(a, "subscription_id")?
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or("Missing or empty \"subscription_id\"")?
            .to_owned();
        let universe_id = self.mcp_resolve_universe_id(a)?;
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("get_subscription", 45, move || {
            let api = MonetizationApi::new(session);
            let (sub, raw) = api
                .get_subscription(universe_id, &subscription_id)
                .map_err(|e| e.0)?;
            Ok(json!({
                "universe_id": universe_id,
                "subscription": subscription_json(&sub),
                "raw": raw,
            }))
        })
    }

    // ----------------------------------------- Experience Monetization Settings

    pub(crate) fn mcp_get_monetization_settings(&self, a: &J) -> R<Step> {
        let universe_id = self.mcp_resolve_universe_id(a)?;
        let root_place_id = self
            .game
            .doc
            .cloud
            .as_ref()
            .filter(|c| c.universe_id == universe_id)
            .map(|c| c.place_id)
            .unwrap_or(0);
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("get_monetization_settings", 60, move || {
            let cloud = CloudApi::new(session, Endpoints::default(), None);
            let snap = cloud
                .fetch_game_settings(universe_id, root_place_id)
                .map_err(|e| e.0)?;
            Ok(json!({
                "universe_id": universe_id,
                "can_manage_config": snap.can_manage_config,
                "is_for_sale": snap.config.is_for_sale,
                "price": snap.config.price,
                "allow_private_servers": snap.config.allow_private_servers,
                "private_server_price": snap.config.private_server_price,
                "active_vip_servers": snap.monetization.active_vip_servers,
                "active_vip_subscriptions": snap.monetization.active_vip_subscriptions,
                "allow_third_party_sales": snap.config.allow_third_party_sales,
                "allow_rewarded_ads": snap.config.allow_rewarded_ads,
                "rewarded_ads_eligible": snap.monetization.rewarded_ads_eligible,
                "tax_rate": snap.monetization.tax_rate,
                "minimum_fee": snap.monetization.minimum_fee,
                "counts": {
                    "game_passes": snap.monetization.game_passes.len(),
                    "dev_products": snap.monetization.dev_products.len(),
                    "subscriptions": snap.monetization.subscriptions.len(),
                    "badges": snap.monetization.badges.len(),
                },
            }))
        })
    }

    pub(crate) fn mcp_update_monetization_settings(&self, a: &J) -> R<Step> {
        let universe_id = self.mcp_resolve_universe_id(a)?;
        let patch = parse_monetization_settings_patch(a)?;
        let (session, _) = self.mcp_roblox_session()?;
        spawn_bg_json("update_monetization_settings", 45, move || {
            let cloud = CloudApi::new(session, Endpoints::default(), None);
            match cloud.patch_universe_configuration(universe_id, &patch) {
                Ok(reply) => Ok(json!({
                    "universe_id": universe_id,
                    "updated": true,
                    "patch": patch.to_json(),
                    "response": reply,
                })),
                Err(err) => Err(format_config_save_error(universe_id, &err)),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monetization_settings_validates_paid_access_price_range() {
        assert!(parse_monetization_settings_patch(&json!({ "price": 24 })).is_err());
        assert!(parse_monetization_settings_patch(&json!({ "price": 0 })).is_err());
        assert!(parse_monetization_settings_patch(&json!({ "price": 1001 })).is_err());
        assert!(parse_monetization_settings_patch(&json!({ "price": -5 })).is_err());

        let min = parse_monetization_settings_patch(&json!({
            "is_for_sale": true,
            "price": 25
        }))
        .unwrap();
        assert_eq!(min.is_for_sale, Some(true));
        assert_eq!(min.price, Some(25));

        let max = parse_monetization_settings_patch(&json!({ "price": 1000 })).unwrap();
        assert_eq!(max.price, Some(1000));
    }

    #[test]
    fn monetization_settings_validates_private_server_price() {
        // 0 (free) and >= 10 are valid; 1..=9 and negatives are invalid.
        let free = parse_monetization_settings_patch(&json!({
            "allow_private_servers": true,
            "private_server_price": 0
        }))
        .unwrap();
        assert_eq!(free.allow_private_servers, Some(true));
        assert_eq!(free.private_server_price, Some(0));

        let ten = parse_monetization_settings_patch(&json!({
            "private_server_price": 10
        }))
        .unwrap();
        assert_eq!(ten.private_server_price, Some(10));

        let hundred = parse_monetization_settings_patch(&json!({
            "private_server_price": 100
        }))
        .unwrap();
        assert_eq!(hundred.private_server_price, Some(100));

        for invalid in [1, 5, 9] {
            assert!(
                parse_monetization_settings_patch(&json!({ "private_server_price": invalid }))
                    .is_err(),
                "expected private_server_price={invalid} to fail"
            );
        }
        assert!(parse_monetization_settings_patch(&json!({ "private_server_price": -1 })).is_err());
    }

    #[test]
    fn monetization_settings_rejects_empty_patch_and_maps_flags() {
        assert!(parse_monetization_settings_patch(&json!({})).is_err());
        assert!(parse_monetization_settings_patch(&json!({ "universe_id": 12345 })).is_err());

        let flags = parse_monetization_settings_patch(&json!({
            "allow_third_party_sales": true,
            "allow_rewarded_ads": false
        }))
        .unwrap();
        assert_eq!(flags.allow_third_party_sales, Some(true));
        assert_eq!(flags.allow_rewarded_ads, Some(false));
    }

    #[test]
    fn config_save_error_formats_structured_vip_price_cooldown() {
        let cooldown_err = ConfigSaveError {
            message: "Update experience configuration returned HTTP 400: cooldown".into(),
            name_moderated: false,
            description_moderated: false,
            vip_price_cooldown: Some("You can change the price again after 2026-01-15 00:00 UTC".into()),
        };
        let formatted = format_config_save_error(42, &cooldown_err);
        let parsed: J = serde_json::from_str(&formatted).expect("structured cooldown JSON");
        assert_eq!(parsed["universe_id"], json!(42));
        assert_eq!(parsed["updated"], json!(false));
        assert_eq!(
            parsed["vip_price_cooldown"],
            json!("You can change the price again after 2026-01-15 00:00 UTC")
        );

        let plain_err = ConfigSaveError {
            message: "HTTP 403".into(),
            name_moderated: false,
            description_moderated: false,
            vip_price_cooldown: None,
        };
        assert_eq!(format_config_save_error(42, &plain_err), "HTTP 403");
    }

    #[test]
    fn create_game_pass_validates_name_and_for_sale_price() {
        // Missing or blank name rejected.
        assert!(parse_create_game_pass_args(&json!({})).is_err());
        assert!(parse_create_game_pass_args(&json!({ "name": "   " })).is_err());

        // Off-sale without price defaults is_for_sale=false.
        let off_sale = parse_create_game_pass_args(&json!({ "name": "VIP" })).unwrap();
        assert_eq!(off_sale.name, "VIP");
        assert!(!off_sale.is_for_sale);
        assert_eq!(off_sale.price_in_robux, None);

        // With price defaults is_for_sale=true.
        let priced = parse_create_game_pass_args(&json!({
            "name": "Double Coins",
            "price_in_robux": 199,
            "is_regional_pricing_enabled": true
        }))
        .unwrap();
        assert!(priced.is_for_sale);
        assert_eq!(priced.price_in_robux, Some(199));
        assert!(priced.is_regional_pricing_enabled);

        // For-sale with missing or zero price rejected.
        assert!(parse_create_game_pass_args(&json!({
            "name": "Bad Pass",
            "is_for_sale": true
        }))
        .is_err());
        assert!(parse_create_game_pass_args(&json!({
            "name": "Zero Pass",
            "price_in_robux": 0
        }))
        .is_err());
        assert!(parse_create_game_pass_args(&json!({
            "name": "Zero Pass",
            "price_in_robux": 0,
            "is_for_sale": true
        }))
        .is_err());

        // Relative icon_path rejected.
        assert!(parse_create_game_pass_args(&json!({
            "name": "VIP",
            "icon_path": "relative/icon.png"
        }))
        .is_err());
    }

    #[test]
    fn update_game_pass_requires_at_least_one_field_and_valid_values() {
        // Empty update rejected.
        assert!(parse_update_game_pass_args(&json!({ "game_pass_id": 77 })).is_err());
        // Invalid ID rejected.
        assert!(parse_update_game_pass_args(&json!({ "game_pass_id": 0, "name": "A" })).is_err());
        // Blank name rejected.
        assert!(parse_update_game_pass_args(&json!({ "game_pass_id": 77, "name": "  " })).is_err());
        // Zero price rejected.
        assert!(
            parse_update_game_pass_args(&json!({ "game_pass_id": 77, "price_in_robux": 0 }))
                .is_err()
        );

        let ok = parse_update_game_pass_args(&json!({
            "game_pass_id": 77,
            "price_in_robux": 50,
            "is_for_sale": true
        }))
        .unwrap();
        assert_eq!(ok.game_pass_id, 77);
        assert_eq!(ok.price_in_robux, Some(50));
        assert_eq!(ok.is_for_sale, Some(true));
    }

    #[test]
    fn create_and_update_dev_product_validate_name_price_and_non_empty() {
        // Create requires non-empty name and price >= 1 when for sale (default true).
        assert!(parse_create_dev_product_args(&json!({ "price_in_robux": 25 })).is_err());
        assert!(
            parse_create_dev_product_args(&json!({ "name": "   ", "price_in_robux": 25 })).is_err()
        );
        assert!(parse_create_dev_product_args(&json!({ "name": "100 Gems" })).is_err());
        assert!(
            parse_create_dev_product_args(&json!({ "name": "100 Gems", "price_in_robux": 0 }))
                .is_err()
        );

        let created = parse_create_dev_product_args(&json!({
            "name": "100 Gems",
            "price_in_robux": 25,
            "store_page_enabled": true
        }))
        .unwrap();
        assert_eq!(created.name, "100 Gems");
        assert_eq!(created.price_in_robux, 25);
        assert!(created.is_for_sale);
        assert!(created.store_page_enabled);

        // Off-sale with price 0 is allowed if explicitly is_for_sale=false.
        let off_sale = parse_create_dev_product_args(&json!({
            "name": "Hidden Pack",
            "price_in_robux": 0,
            "is_for_sale": false
        }))
        .unwrap();
        assert!(!off_sale.is_for_sale);

        // Update requires at least one field, non-empty name, and price >= 1 unless off-sale.
        assert!(parse_update_dev_product_args(&json!({ "product_id": 99 })).is_err());
        assert!(parse_update_dev_product_args(&json!({ "product_id": 99, "name": "" })).is_err());
        assert!(
            parse_update_dev_product_args(&json!({ "product_id": 99, "price_in_robux": 0 }))
                .is_err()
        );

        let updated = parse_update_dev_product_args(&json!({
            "product_id": 99,
            "price_in_robux": 75,
            "store_page_enabled": true
        }))
        .unwrap();
        assert_eq!(updated.product_id, 99);
        assert_eq!(updated.price_in_robux, Some(75));
        assert_eq!(updated.store_page_enabled, Some(true));
    }

    #[test]
    fn page_size_validation_enforces_1_to_100() {
        assert_eq!(opt_page_size(&json!({}), "page_size").unwrap(), 50);
        assert_eq!(opt_page_size(&json!({ "page_size": 1 }), "page_size").unwrap(), 1);
        assert_eq!(opt_page_size(&json!({ "page_size": 100 }), "page_size").unwrap(), 100);
        assert!(opt_page_size(&json!({ "page_size": 0 }), "page_size").is_err());
        assert!(opt_page_size(&json!({ "page_size": 101 }), "page_size").is_err());
    }
}
