//! Roblox Creator Monetization Cloud APIs (`apis.roblox.com` and `thumbnails.roblox.com`).
//!
//! Covers Game Passes, Developer Products (v2 creator multipart + v1 JSON fallbacks),
//! and Experience Subscriptions, matching Roblox Studio's `DataModelPatch.rbxm`
//! Creator Monetization endpoints and exact `-------CreatorMonetizationFormBoundary`
//! multipart framing.

#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

#[cfg(not(target_arch = "wasm32"))]
use crate::cloud::Endpoints;
use crate::game_settings::DeveloperProduct;
#[cfg(not(target_arch = "wasm32"))]
use crate::session::Session;
use crate::{Error, Result};

/// Roblox Studio's exact Creator Monetization multipart boundary (`DataModelPatch.rbxm`).
pub const MONETIZATION_MULTIPART_BOUNDARY: &str = "-------CreatorMonetizationFormBoundary";

pub(crate) const MAX_AUTO_PAGES: usize = 50;
#[cfg(not(target_arch = "wasm32"))]
const MAX_RETRIES: usize = 3;
#[cfg(not(target_arch = "wasm32"))]
const BATCH_CHUNK: usize = 100;

/// One Experience Game Pass (`apis/game-passes/v1/universes/{id}/game-passes`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GamePass {
    pub id: u64,
    pub product_id: u64,
    pub name: String,
    pub description: String,
    pub price_in_robux: Option<u64>,
    pub is_for_sale: bool,
    pub is_regional_pricing_enabled: bool,
    pub icon_image_asset_id: Option<u64>,
    pub created: String,
    pub updated: String,
}

/// One Experience Subscription (`apis/experience-subscriptions/v1/experiences/{id}/experience-subscriptions`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ExperienceSubscription {
    pub id: String,
    pub name: String,
    pub description: String,
    pub period: String,
    pub price_tier: String,
    pub price_in_robux: Option<u64>,
    pub display_price: String,
    pub active: bool,
    pub state: String,
    pub icon_image_asset_id: Option<u64>,
}

/// Optional icon image payload for Game Pass or Developer Product create/update.
#[derive(Debug, Clone)]
pub struct MonetizationImageUpload<'a> {
    pub filename: &'a str,
    pub mime: &'a str,
    pub bytes: &'a [u8],
}

/// Parameters for `POST apis/game-passes/v1/universes/{universe_id}/game-passes`.
#[derive(Debug, Clone)]
pub struct CreateGamePassRequest<'a> {
    pub universe_id: u64,
    pub name: &'a str,
    pub description: &'a str,
    pub price_in_robux: Option<u64>,
    pub is_for_sale: bool,
    pub is_regional_pricing_enabled: bool,
    pub icon: Option<MonetizationImageUpload<'a>>,
}

/// Parameters for `PATCH apis/game-passes/v1/universes/{universe_id}/game-passes/{game_pass_id}`.
#[derive(Debug, Clone)]
pub struct UpdateGamePassRequest<'a> {
    pub universe_id: u64,
    pub game_pass_id: u64,
    pub name: Option<&'a str>,
    pub description: Option<&'a str>,
    pub price_in_robux: Option<u64>,
    pub is_for_sale: Option<bool>,
    pub is_regional_pricing_enabled: Option<bool>,
    pub icon: Option<MonetizationImageUpload<'a>>,
}

/// Parameters for `POST apis/developer-products/v2/universes/{universe_id}/developer-products`.
#[derive(Debug, Clone)]
pub struct CreateDevProductRequest<'a> {
    pub universe_id: u64,
    pub name: &'a str,
    pub description: &'a str,
    pub price_in_robux: u64,
    pub is_for_sale: bool,
    pub is_regional_pricing_enabled: bool,
    pub store_page_enabled: bool,
    pub icon: Option<MonetizationImageUpload<'a>>,
}

/// Parameters for `PATCH apis/developer-products/v2/universes/{universe_id}/developer-products/{product_id}`.
#[derive(Debug, Clone)]
pub struct UpdateDevProductRequest<'a> {
    pub universe_id: u64,
    pub product_id: u64,
    pub name: Option<&'a str>,
    pub description: Option<&'a str>,
    pub price_in_robux: Option<u64>,
    pub is_for_sale: Option<bool>,
    pub is_regional_pricing_enabled: Option<bool>,
    pub store_page_enabled: Option<bool>,
    pub icon: Option<MonetizationImageUpload<'a>>,
}

// -----------------------------------------------------------------------------
// Target-agnostic multipart builders & JSON parsers (shared by native & wasm32)
// -----------------------------------------------------------------------------

/// Builds a `multipart/form-data` payload using Studio's exact
/// `-------CreatorMonetizationFormBoundary` boundary.
pub fn build_monetization_multipart(
    fields: &[(&str, &str)],
    file: Option<(&str, &str, &str, &[u8])>,
) -> (String, Vec<u8>) {
    let mut boundary = MONETIZATION_MULTIPART_BOUNDARY.to_owned();
    let collides = |b: &str| {
        fields.iter().any(|(_, v)| v.contains(b))
            || file.is_some_and(|(_, _, _, bytes)| {
                bytes.windows(b.len()).any(|w| w == b.as_bytes())
            })
    };
    while collides(&boundary) {
        boundary.push('x');
    }
    let approx = fields.iter().map(|(k, v)| k.len() + v.len() + 96).sum::<usize>()
        + file.map_or(0, |(_, n, m, b)| n.len() + m.len() + b.len() + 160)
        + boundary.len()
        + 16;
    let mut body = Vec::with_capacity(approx);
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

pub(crate) fn build_create_game_pass_multipart(
    req: &CreateGamePassRequest<'_>,
) -> Result<(String, Vec<u8>)> {
    if req.name.trim().is_empty() {
        return Err(Error::new("Game pass name cannot be empty"));
    }
    if let Some(icon) = &req.icon {
        if icon.bytes.is_empty() {
            return Err(Error::new("Game pass icon file is empty"));
        }
    }
    let price_str = req.price_in_robux.map(|p| p.to_string());
    let for_sale = bool_str(req.is_for_sale);
    let regional = bool_str(req.is_regional_pricing_enabled);
    let mut fields: Vec<(&str, &str)> = vec![
        ("name", req.name),
        ("description", req.description),
        ("isForSale", for_sale),
        ("isRegionalPricingEnabled", regional),
    ];
    if let Some(ref p) = price_str {
        fields.push(("price", p.as_str()));
    }
    let file = req
        .icon
        .as_ref()
        .map(|i| ("file", i.filename, i.mime, i.bytes));
    Ok(build_monetization_multipart(&fields, file))
}

pub(crate) fn build_update_game_pass_multipart(
    req: &UpdateGamePassRequest<'_>,
) -> Result<(String, Vec<u8>)> {
    if req.name.is_none()
        && req.description.is_none()
        && req.price_in_robux.is_none()
        && req.is_for_sale.is_none()
        && req.is_regional_pricing_enabled.is_none()
        && req.icon.is_none()
    {
        return Err(Error::new(
            "Provide at least one field or icon to update a game pass",
        ));
    }
    if let Some(name) = req.name {
        if name.trim().is_empty() {
            return Err(Error::new("Game pass name cannot be empty"));
        }
    }
    if let Some(icon) = &req.icon {
        if icon.bytes.is_empty() {
            return Err(Error::new("Game pass icon file is empty"));
        }
    }
    let price_str = req.price_in_robux.map(|p| p.to_string());
    let mut fields: Vec<(&str, &str)> = Vec::new();
    if let Some(name) = req.name {
        fields.push(("name", name));
    }
    if let Some(description) = req.description {
        fields.push(("description", description));
    }
    if let Some(ref p) = price_str {
        fields.push(("price", p.as_str()));
    }
    if let Some(is_for_sale) = req.is_for_sale {
        fields.push(("isForSale", bool_str(is_for_sale)));
    }
    if let Some(regional) = req.is_regional_pricing_enabled {
        fields.push(("isRegionalPricingEnabled", bool_str(regional)));
    }
    let file = req
        .icon
        .as_ref()
        .map(|i| ("file", i.filename, i.mime, i.bytes));
    Ok(build_monetization_multipart(&fields, file))
}

pub(crate) fn build_create_dev_product_multipart(
    req: &CreateDevProductRequest<'_>,
) -> Result<(String, Vec<u8>)> {
    if req.name.trim().is_empty() {
        return Err(Error::new("Developer product name cannot be empty"));
    }
    if let Some(icon) = &req.icon {
        if icon.bytes.is_empty() {
            return Err(Error::new("Developer product icon file is empty"));
        }
    }
    let price_str = req.price_in_robux.to_string();
    let fields: Vec<(&str, &str)> = vec![
        ("name", req.name),
        ("description", req.description),
        ("price", price_str.as_str()),
        ("isForSale", bool_str(req.is_for_sale)),
        (
            "isRegionalPricingEnabled",
            bool_str(req.is_regional_pricing_enabled),
        ),
        ("storePageEnabled", bool_str(req.store_page_enabled)),
    ];
    let file = req
        .icon
        .as_ref()
        .map(|i| ("imageFile", i.filename, i.mime, i.bytes));
    Ok(build_monetization_multipart(&fields, file))
}

pub(crate) fn build_update_dev_product_multipart(
    req: &UpdateDevProductRequest<'_>,
) -> Result<(String, Vec<u8>)> {
    if req.name.is_none()
        && req.description.is_none()
        && req.price_in_robux.is_none()
        && req.is_for_sale.is_none()
        && req.is_regional_pricing_enabled.is_none()
        && req.store_page_enabled.is_none()
        && req.icon.is_none()
    {
        return Err(Error::new(
            "Provide at least one field or icon to update a developer product",
        ));
    }
    if let Some(name) = req.name {
        if name.trim().is_empty() {
            return Err(Error::new("Developer product name cannot be empty"));
        }
    }
    if let Some(icon) = &req.icon {
        if icon.bytes.is_empty() {
            return Err(Error::new("Developer product icon file is empty"));
        }
    }
    let price_str = req.price_in_robux.map(|p| p.to_string());
    let mut fields: Vec<(&str, &str)> = Vec::new();
    if let Some(name) = req.name {
        fields.push(("name", name));
    }
    if let Some(description) = req.description {
        fields.push(("description", description));
    }
    if let Some(ref p) = price_str {
        fields.push(("price", p.as_str()));
    }
    if let Some(is_for_sale) = req.is_for_sale {
        fields.push(("isForSale", bool_str(is_for_sale)));
    }
    if let Some(regional) = req.is_regional_pricing_enabled {
        fields.push(("isRegionalPricingEnabled", bool_str(regional)));
    }
    if let Some(store_page) = req.store_page_enabled {
        fields.push(("storePageEnabled", bool_str(store_page)));
    }
    let file = req
        .icon
        .as_ref()
        .map(|i| ("imageFile", i.filename, i.mime, i.bytes));
    Ok(build_monetization_multipart(&fields, file))
}

pub(crate) fn build_create_dev_product_v1_json(req: &CreateDevProductRequest<'_>) -> Value {
    json!({
        "name": req.name,
        "price": req.price_in_robux,
        "priceInRobux": req.price_in_robux,
        "description": req.description,
    })
}

pub(crate) fn build_update_dev_product_v1_json(req: &UpdateDevProductRequest<'_>) -> Value {
    let mut m = Map::new();
    if let Some(name) = req.name {
        m.insert("Name".into(), json!(name));
    }
    if let Some(price) = req.price_in_robux {
        m.insert("PriceInRobux".into(), json!(price));
    }
    if let Some(description) = req.description {
        m.insert("Description".into(), json!(description));
    }
    if let Some(is_for_sale) = req.is_for_sale {
        m.insert("IsForSale".into(), json!(is_for_sale));
    }
    if let Some(store_page) = req.store_page_enabled {
        m.insert("StorePageEnabled".into(), json!(store_page));
    }
    Value::Object(m)
}

fn has_regional_pricing_feature(v: &Value) -> bool {
    v.pointer("/priceInformation/isEnabledFeatures")
        .or_else(|| v.pointer("/priceInformation/enabledFeatures"))
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|f| f.eq_ignore_ascii_case("RegionalPricing"))
        })
}

fn str_any(v: &Value, keys: &[&str]) -> String {
    for k in keys {
        if let Some(s) = v.get(*k).and_then(Value::as_str) {
            return s.to_owned();
        }
    }
    String::new()
}

fn u64_any(v: &Value, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(n) = v.get(*k).and_then(Value::as_u64) {
            return Some(n);
        }
    }
    None
}

fn string_or_u64_any(v: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(val) = v.get(*k) {
            if let Some(s) = val.as_str() {
                if !s.is_empty() {
                    return Some(s.to_owned());
                }
            } else if let Some(n) = val.as_u64() {
                return Some(n.to_string());
            }
        }
    }
    None
}

/// Parses a single Game Pass from Roblox Creator / Details JSON.
pub(crate) fn parse_game_pass(v: &Value) -> Option<GamePass> {
    let id = u64_any(v, &["gamePassId", "id", "GamePassId", "Id", "TargetId"])?;
    let product_id = u64_any(v, &["productId", "ProductId"]).unwrap_or(0);
    let name = str_any(v, &["name", "Name", "displayName"]);
    let description = str_any(v, &["description", "Description"]);
    let price_in_robux = u64_any(v, &["price", "priceInRobux", "PriceInRobux", "Price"])
        .or_else(|| {
            v.pointer("/priceInformation/defaultPriceInRobux")
                .and_then(Value::as_u64)
        })
        .or_else(|| {
            v.pointer("/priceInformation/priceInRobux")
                .and_then(Value::as_u64)
        });
    let is_for_sale = v
        .get("isForSale")
        .or_else(|| v.get("IsForSale"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let is_regional_pricing_enabled = v
        .get("isRegionalPricingEnabled")
        .or_else(|| v.get("IsRegionalPricingEnabled"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| has_regional_pricing_feature(v));
    let icon_image_asset_id = u64_any(
        v,
        &[
            "iconAssetId",
            "iconImageAssetId",
            "IconImageAssetId",
            "IconAssetId",
            "displayIconImageAssetId",
        ],
    )
    .filter(|&n| n != 0);
    let created = str_any(v, &["created", "createdTimestamp", "Created"]);
    let updated = str_any(v, &["updated", "updatedTimestamp", "Updated"]);
    Some(GamePass {
        id,
        product_id,
        name,
        description,
        price_in_robux,
        is_for_sale,
        is_regional_pricing_enabled,
        icon_image_asset_id,
        created,
        updated,
    })
}

/// Parses a single Developer Product from Roblox v2 Creator, legacy v2, or v1 Details JSON.
pub(crate) fn parse_dev_product(v: &Value) -> Option<DeveloperProduct> {
    let id = u64_any(
        v,
        &[
            "id",
            "developerProductId",
            "DeveloperProductId",
            "productId",
            "ProductId",
            "TargetId",
        ],
    )?;
    let product_id = u64_any(v, &["productId", "ProductId", "TargetId"]).unwrap_or(id);
    let name = str_any(v, &["name", "Name"]);
    let description = str_any(v, &["description", "Description"]);
    let price_in_robux = u64_any(v, &["priceInRobux", "PriceInRobux", "price", "Price"])
        .or_else(|| {
            v.pointer("/priceInformation/defaultPriceInRobux")
                .and_then(Value::as_u64)
        })
        .or_else(|| {
            v.pointer("/priceInformation/priceInRobux")
                .and_then(Value::as_u64)
        })
        .unwrap_or(0);
    let icon_image_asset_id = u64_any(
        v,
        &[
            "iconImageAssetId",
            "IconImageAssetId",
            "displayIcon",
            "DisplayIcon",
            "iconAssetId",
            "IconAssetId",
        ],
    )
    .filter(|&n| n != 0);
    let is_for_sale = v
        .get("isForSale")
        .or_else(|| v.get("IsForSale"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let is_regional_pricing_enabled = v
        .get("isRegionalPricingEnabled")
        .or_else(|| v.get("IsRegionalPricingEnabled"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| has_regional_pricing_feature(v));
    let store_page_enabled = v
        .get("storePageEnabled")
        .or_else(|| v.get("StorePageEnabled"))
        .or_else(|| v.get("isStorePageEnabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(DeveloperProduct {
        id,
        product_id,
        name,
        price_in_robux,
        description,
        icon_image_asset_id,
        is_for_sale,
        is_regional_pricing_enabled,
        store_page_enabled,
    })
}

/// Parses a single Experience Subscription from Roblox JSON.
pub(crate) fn parse_subscription(v: &Value) -> Option<ExperienceSubscription> {
    let id = string_or_u64_any(v, &["id", "subscriptionId", "productId", "subscriptionProductId"])?;
    let name = str_any(v, &["name", "displayName", "Name"]);
    let description = str_any(v, &["description", "Description"]);
    let period = str_any(v, &["subscriptionPeriod", "period", "periodType"]);
    let price_tier = string_or_u64_any(v, &["priceTier", "basePriceId"])
        .or_else(|| {
            v.pointer("/priceInformation/basePriceId")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let price_in_robux = u64_any(v, &["priceInRobux", "price", "PriceInRobux"])
        .or_else(|| {
            v.pointer("/priceInformation/priceInRobux")
                .and_then(Value::as_u64)
        })
        .or_else(|| {
            v.pointer("/priceInformation/defaultPriceInRobux")
                .and_then(Value::as_u64)
        });
    let display_price = v
        .get("displayPrice")
        .or_else(|| v.pointer("/priceInformation/displayPrice"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let state = str_any(v, &["state", "status", "State"]);
    let active = v
        .get("active")
        .or_else(|| v.get("isForSale"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            state.eq_ignore_ascii_case("Active") || state.eq_ignore_ascii_case("OnSale")
        });
    let icon_image_asset_id = u64_any(
        v,
        &[
            "iconImageAssetId",
            "iconAssetId",
            "imageAssetId",
            "IconImageAssetId",
        ],
    )
    .filter(|&n| n != 0);
    Some(ExperienceSubscription {
        id,
        name,
        description,
        period,
        price_tier,
        price_in_robux,
        display_price,
        active,
        state,
        icon_image_asset_id,
    })
}

pub(crate) fn next_page_token(v: &Value) -> Option<String> {
    v.get("nextPageToken")
        .or_else(|| v.get("nextPageCursor"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(crate) fn parse_game_passes_page(v: &Value) -> (Vec<GamePass>, Option<String>) {
    let items = v
        .get("gamePasses")
        .or_else(|| v.get("data"))
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(parse_game_pass).collect())
        .unwrap_or_default();
    (items, next_page_token(v))
}

pub(crate) fn parse_dev_products_page(v: &Value) -> (Vec<DeveloperProduct>, Option<String>) {
    let items = v
        .get("developerProducts")
        .or_else(|| v.get("DeveloperProducts"))
        .or_else(|| v.get("data"))
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(parse_dev_product).collect())
        .unwrap_or_default();
    (items, next_page_token(v))
}

pub(crate) fn parse_subscriptions_page(v: &Value) -> (Vec<ExperienceSubscription>, Option<String>) {
    let items = v
        .get("experienceSubscriptions")
        .or_else(|| v.get("developerSubscriptions"))
        .or_else(|| v.get("subscriptions"))
        .or_else(|| v.get("data"))
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(parse_subscription).collect())
        .unwrap_or_default();
    (items, next_page_token(v))
}

pub(crate) fn finalize_created_game_pass(v: &Value, req: &CreateGamePassRequest<'_>) -> GamePass {
    let mut gp = parse_game_pass(v).unwrap_or_default();
    if gp.name.is_empty() {
        gp.name = req.name.to_owned();
    }
    if gp.description.is_empty() {
        gp.description = req.description.to_owned();
    }
    if gp.price_in_robux.is_none() {
        gp.price_in_robux = req.price_in_robux;
    }
    if v.get("isForSale").is_none() && v.get("IsForSale").is_none() {
        gp.is_for_sale = req.is_for_sale;
    }
    if v.get("isRegionalPricingEnabled").is_none()
        && v.get("IsRegionalPricingEnabled").is_none()
        && !has_regional_pricing_feature(v)
    {
        gp.is_regional_pricing_enabled = req.is_regional_pricing_enabled;
    }
    gp
}

pub(crate) fn finalize_created_dev_product(
    v: &Value,
    req: &CreateDevProductRequest<'_>,
) -> DeveloperProduct {
    let mut dp = parse_dev_product(v).unwrap_or_default();
    if dp.name.is_empty() {
        dp.name = req.name.to_owned();
    }
    if dp.description.is_empty() {
        dp.description = req.description.to_owned();
    }
    if dp.price_in_robux == 0 {
        dp.price_in_robux = req.price_in_robux;
    }
    if v.get("isForSale").is_none() && v.get("IsForSale").is_none() {
        dp.is_for_sale = req.is_for_sale;
    }
    if v.get("isRegionalPricingEnabled").is_none()
        && v.get("IsRegionalPricingEnabled").is_none()
        && !has_regional_pricing_feature(v)
    {
        dp.is_regional_pricing_enabled = req.is_regional_pricing_enabled;
    }
    if v.get("storePageEnabled").is_none()
        && v.get("StorePageEnabled").is_none()
        && v.get("isStorePageEnabled").is_none()
    {
        dp.store_page_enabled = req.store_page_enabled;
    }
    dp
}

pub(crate) fn pct_encode(s: &str) -> String {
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

fn bool_str(v: bool) -> &'static str {
    if v { "true" } else { "false" }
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

// -----------------------------------------------------------------------------
// Native HTTP client (`MonetizationApi`)
// -----------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
pub struct MonetizationApi {
    session: Session,
    ep: Endpoints,
}

#[cfg(not(target_arch = "wasm32"))]
impl MonetizationApi {
    pub fn new(session: Session) -> Self {
        Self::with_endpoints(session, Endpoints::default())
    }

    pub fn with_endpoints(session: Session, ep: Endpoints) -> Self {
        Self { session, ep }
    }

    // -------------------------------------------------------------- Game Passes

    /// `GET apis/game-passes/v1/universes/{universe_id}/game-passes?passView=Full&pageSize={page_size}[&pageToken=...]`
    pub fn list_game_passes(
        &self,
        universe_id: u64,
        page_size: u32,
        page_token: Option<&str>,
    ) -> Result<(Vec<GamePass>, Option<String>, Value)> {
        let size = if page_size == 0 { 50 } else { page_size.min(100) };
        let mut url = format!(
            "{}/game-passes/v1/universes/{universe_id}/game-passes?passView=Full&pageSize={size}",
            self.ep.apis
        );
        if let Some(tok) = page_token.filter(|t| !t.is_empty()) {
            url.push_str("&pageToken=");
            url.push_str(&pct_encode(tok));
        }
        let val = self.get_json(&url, "list game passes")?;
        let (passes, next) = parse_game_passes_page(&val);
        Ok((passes, next, val))
    }

    /// Auto-paginates `list_game_passes`, capped at 50 pages.
    pub fn list_all_game_passes(&self, universe_id: u64) -> Result<Vec<GamePass>> {
        let mut all = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..MAX_AUTO_PAGES {
            let (page, next, _) = self.list_game_passes(universe_id, 100, token.as_deref())?;
            all.extend(page);
            match next {
                Some(nt) if token.as_deref() != Some(nt.as_str()) => token = Some(nt),
                _ => break,
            }
        }
        Ok(all)
    }

    /// `GET apis/game-passes/v1/universes/{universe_id}/game-passes/{game_pass_id}/creator`
    /// with fallback to `GET apis/game-passes/v1/game-passes/{game_pass_id}/details`.
    pub fn get_game_pass(&self, universe_id: u64, game_pass_id: u64) -> Result<(GamePass, Value)> {
        let primary = format!(
            "{}/game-passes/v1/universes/{universe_id}/game-passes/{game_pass_id}/creator",
            self.ep.apis
        );
        let fallback = format!(
            "{}/game-passes/v1/game-passes/{game_pass_id}/details",
            self.ep.apis
        );
        let val = self.get_json_with_fallback(&primary, &fallback, "get game pass")?;
        let gp = parse_game_pass(&val)
            .ok_or_else(|| self.err("get game pass", "unexpected game pass reply".into()))?;
        Ok((gp, val))
    }

    /// `POST apis/game-passes/v1/universes/{universe_id}/game-passes` (multipart/form-data).
    ///
    /// Does not auto-retry 5xx so a timed-out request cannot create duplicate passes.
    pub fn create_game_pass(&self, req: &CreateGamePassRequest<'_>) -> Result<(GamePass, Value)> {
        let (ct, body) = build_create_game_pass_multipart(req)?;
        let url = format!(
            "{}/game-passes/v1/universes/{}/game-passes",
            self.ep.apis, req.universe_id
        );
        let (status, text) = self
            .session
            .send_csrf_with_timeout("POST", &url, &ct, &body, Some(Duration::from_secs(60)))
            .map_err(|e| self.err("create game pass", e.0))?;
        let val = self.parse_json_reply(status, text, "create game pass")?;
        let gp = finalize_created_game_pass(&val, req);
        Ok((gp, val))
    }

    /// `PATCH apis/game-passes/v1/universes/{universe_id}/game-passes/{game_pass_id}`
    /// (multipart/form-data), falling back to `POST apis/game-passes/v1/game-passes/{game_pass_id}/details`
    /// when PATCH returns 404 or 405.
    pub fn update_game_pass(&self, req: &UpdateGamePassRequest<'_>) -> Result<Value> {
        let (ct, body) = build_update_game_pass_multipart(req)?;
        let primary = format!(
            "{}/game-passes/v1/universes/{}/game-passes/{}",
            self.ep.apis, req.universe_id, req.game_pass_id
        );
        let (status, text) =
            self.send_with_retry("PATCH", &primary, &ct, &body, "update game pass")?;
        if status == 404 || status == 405 {
            let fallback = format!(
                "{}/game-passes/v1/game-passes/{}/details",
                self.ep.apis, req.game_pass_id
            );
            let (st2, txt2) =
                self.send_with_retry("POST", &fallback, &ct, &body, "update game pass")?;
            return self.parse_json_reply(st2, txt2, "update game pass");
        }
        self.parse_json_reply(status, text, "update game pass")
    }

    /// `GET thumbnails/v1/game-passes?gamePassIds=...&size={size}&format=Png&isCircular=false`
    pub fn get_game_pass_thumbnails(&self, pass_ids: &[u64], size: &str) -> Result<Value> {
        if pass_ids.is_empty() {
            return Ok(json!({ "data": [] }));
        }
        let mut combined = Vec::new();
        for chunk in pass_ids.chunks(BATCH_CHUNK) {
            let ids = join_ids(chunk);
            let url = format!(
                "{}/v1/game-passes?gamePassIds={ids}&size={}&format=Png&isCircular=false",
                self.ep.thumbnails,
                pct_encode(size),
            );
            let reply = self.get_json(&url, "get game pass thumbnails")?;
            if let Some(arr) = reply.get("data").and_then(Value::as_array) {
                combined.extend(arr.iter().cloned());
            }
        }
        Ok(json!({ "data": combined }))
    }

    // ------------------------------------------------------- Developer Products

    /// `GET apis/developer-products/v2/universes/{universe_id}/developer-products/creator?pageSize={page_size}[&pageToken=...]`
    /// with fallback to `GET apis/developer-products/v2/universes/{universe_id}/developerproducts?limit={page_size}[&cursor=...]`.
    pub fn list_developer_products(
        &self,
        universe_id: u64,
        page_size: u32,
        page_token: Option<&str>,
    ) -> Result<(Vec<DeveloperProduct>, Option<String>, Value)> {
        let size = if page_size == 0 { 50 } else { page_size.min(100) };
        let mut primary = format!(
            "{}/developer-products/v2/universes/{universe_id}/developer-products/creator?pageSize={size}",
            self.ep.apis
        );
        let mut fallback = format!(
            "{}/developer-products/v2/universes/{universe_id}/developerproducts?limit={size}",
            self.ep.apis
        );
        if let Some(tok) = page_token.filter(|t| !t.is_empty()) {
            let enc = pct_encode(tok);
            primary.push_str("&pageToken=");
            primary.push_str(&enc);
            fallback.push_str("&cursor=");
            fallback.push_str(&enc);
        }
        let val = self.get_json_with_fallback(&primary, &fallback, "list developer products")?;
        let (products, next) = parse_dev_products_page(&val);
        Ok((products, next, val))
    }

    /// Auto-paginates `list_developer_products`, capped at 50 pages.
    pub fn list_all_developer_products(&self, universe_id: u64) -> Result<Vec<DeveloperProduct>> {
        let mut all = Vec::new();
        let mut token: Option<String> = None;
        let mut use_legacy = false;
        for _ in 0..MAX_AUTO_PAGES {
            let val = if use_legacy {
                let mut url = format!(
                    "{}/developer-products/v2/universes/{universe_id}/developerproducts?limit=100",
                    self.ep.apis
                );
                if let Some(ref tok) = token {
                    url.push_str("&cursor=");
                    url.push_str(&pct_encode(tok));
                }
                self.get_json(&url, "list developer products")?
            } else {
                let mut primary = format!(
                    "{}/developer-products/v2/universes/{universe_id}/developer-products/creator?pageSize=100",
                    self.ep.apis
                );
                if let Some(ref tok) = token {
                    primary.push_str("&pageToken=");
                    primary.push_str(&pct_encode(tok));
                }
                let (status, text) = self.get_raw(&primary, "list developer products")?;
                if matches!(status, 404 | 405 | 410) {
                    use_legacy = true;
                    let mut fallback = format!(
                        "{}/developer-products/v2/universes/{universe_id}/developerproducts?limit=100",
                        self.ep.apis
                    );
                    if let Some(ref tok) = token {
                        fallback.push_str("&cursor=");
                        fallback.push_str(&pct_encode(tok));
                    }
                    self.get_json(&fallback, "list developer products")?
                } else {
                    self.parse_json_reply(status, text, "list developer products")?
                }
            };
            let (page, next) = parse_dev_products_page(&val);
            all.extend(page);
            match next {
                Some(nt) if token.as_deref() != Some(nt.as_str()) => token = Some(nt),
                _ => break,
            }
        }
        Ok(all)
    }

    /// `GET apis/developer-products/v2/universes/{universe_id}/developer-products/{product_id}/creator`
    /// with fallback to `GET apis/developer-products/v1/developer-products/{product_id}/details`.
    pub fn get_developer_product(
        &self,
        universe_id: u64,
        product_id: u64,
    ) -> Result<(DeveloperProduct, Value)> {
        let primary = format!(
            "{}/developer-products/v2/universes/{universe_id}/developer-products/{product_id}/creator",
            self.ep.apis
        );
        let fallback = format!(
            "{}/developer-products/v1/developer-products/{product_id}/details",
            self.ep.apis
        );
        let val = self.get_json_with_fallback(&primary, &fallback, "get developer product")?;
        let dp = parse_dev_product(&val)
            .ok_or_else(|| self.err("get developer product", "unexpected developer product reply".into()))?;
        Ok((dp, val))
    }

    /// `POST apis/developer-products/v2/universes/{universe_id}/developer-products`
    /// (multipart/form-data), falling back to v1 JSON
    /// `POST apis/developer-products/v1/universes/{universe_id}/developerproducts` on 404/405.
    ///
    /// Does not auto-retry 5xx so a timed-out request cannot create duplicate products.
    pub fn create_developer_product(
        &self,
        req: &CreateDevProductRequest<'_>,
    ) -> Result<(DeveloperProduct, Value)> {
        let (ct, body) = build_create_dev_product_multipart(req)?;
        let primary = format!(
            "{}/developer-products/v2/universes/{}/developer-products",
            self.ep.apis, req.universe_id
        );
        let (status, text) = self
            .session
            .send_csrf_with_timeout("POST", &primary, &ct, &body, Some(Duration::from_secs(60)))
            .map_err(|e| self.err("create developer product", e.0))?;
        let val = if status == 404 || status == 405 {
            let fallback = format!(
                "{}/developer-products/v1/universes/{}/developerproducts",
                self.ep.apis, req.universe_id
            );
            let json_body = build_create_dev_product_v1_json(req).to_string();
            let (st2, txt2) = self
                .session
                .send_csrf_with_timeout(
                    "POST",
                    &fallback,
                    "application/json",
                    json_body.as_bytes(),
                    Some(Duration::from_secs(60)),
                )
                .map_err(|e| self.err("create developer product", e.0))?;
            self.parse_json_reply(st2, txt2, "create developer product")?
        } else {
            self.parse_json_reply(status, text, "create developer product")?
        };
        let dp = finalize_created_dev_product(&val, req);
        Ok((dp, val))
    }

    /// `PATCH apis/developer-products/v2/universes/{universe_id}/developer-products/{product_id}`
    /// (multipart/form-data), falling back to v1 JSON
    /// `POST apis/developer-products/v1/universes/{universe_id}/developerproducts/{product_id}/update`
    /// on 404/405.
    pub fn update_developer_product(&self, req: &UpdateDevProductRequest<'_>) -> Result<Value> {
        let (ct, body) = build_update_dev_product_multipart(req)?;
        let primary = format!(
            "{}/developer-products/v2/universes/{}/developer-products/{}",
            self.ep.apis, req.universe_id, req.product_id
        );
        let (status, text) =
            self.send_with_retry("PATCH", &primary, &ct, &body, "update developer product")?;
        if status == 404 || status == 405 {
            let fallback = format!(
                "{}/developer-products/v1/universes/{}/developerproducts/{}/update",
                self.ep.apis, req.universe_id, req.product_id
            );
            let json_body = build_update_dev_product_v1_json(req).to_string();
            let (st2, txt2) = self.send_with_retry(
                "POST",
                &fallback,
                "application/json",
                json_body.as_bytes(),
                "update developer product",
            )?;
            return self.parse_json_reply(st2, txt2, "update developer product");
        }
        self.parse_json_reply(status, text, "update developer product")
    }

    // ------------------------------------------------- Experience Subscriptions

    /// `GET apis/experience-subscriptions/v1/experiences/{universe_id}/experience-subscriptions[?pageToken=...]`
    pub fn list_subscriptions(
        &self,
        universe_id: u64,
        page_token: Option<&str>,
    ) -> Result<(Vec<ExperienceSubscription>, Option<String>, Value)> {
        let mut url = format!(
            "{}/experience-subscriptions/v1/experiences/{universe_id}/experience-subscriptions",
            self.ep.apis
        );
        if let Some(tok) = page_token.filter(|t| !t.is_empty()) {
            url.push_str("?pageToken=");
            url.push_str(&pct_encode(tok));
        }
        let val = self.get_json(&url, "list experience subscriptions")?;
        let (subs, next) = parse_subscriptions_page(&val);
        Ok((subs, next, val))
    }

    /// Auto-paginates `list_subscriptions`, capped at 50 pages.
    pub fn list_all_subscriptions(&self, universe_id: u64) -> Result<Vec<ExperienceSubscription>> {
        let mut all = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..MAX_AUTO_PAGES {
            let (page, next, _) = self.list_subscriptions(universe_id, token.as_deref())?;
            all.extend(page);
            match next {
                Some(nt) if token.as_deref() != Some(nt.as_str()) => token = Some(nt),
                _ => break,
            }
        }
        Ok(all)
    }

    /// `GET apis/experience-subscriptions/v1/experiences/{universe_id}/experience-subscriptions/{subscription_id}`
    pub fn get_subscription(
        &self,
        universe_id: u64,
        subscription_id: &str,
    ) -> Result<(ExperienceSubscription, Value)> {
        let sid = subscription_id.trim();
        if sid.is_empty() {
            return Err(Error::new("Subscription ID cannot be empty"));
        }
        let url = format!(
            "{}/experience-subscriptions/v1/experiences/{universe_id}/experience-subscriptions/{}",
            self.ep.apis,
            pct_encode(sid),
        );
        let val = self.get_json(&url, "get experience subscription")?;
        let sub = parse_subscription(&val).ok_or_else(|| {
            self.err(
                "get experience subscription",
                "unexpected subscription reply".into(),
            )
        })?;
        Ok((sub, val))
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

    fn get_raw_with_fallback(
        &self,
        primary: &str,
        fallback: &str,
        op: &str,
    ) -> Result<(u16, String)> {
        let (status, text) = self.get_raw(primary, op)?;
        if matches!(status, 404 | 405 | 410) {
            return self.get_raw(fallback, op);
        }
        Ok((status, text))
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
                .send_csrf_with_timeout(
                    method,
                    url,
                    content_type,
                    body,
                    Some(Duration::from_secs(60)),
                )
                .map_err(|e| self.err(op, e.0))?;
            if is_transient(status) && attempt < MAX_RETRIES {
                std::thread::sleep(retry_delay(attempt));
                attempt += 1;
                continue;
            }
            return Ok((status, text));
        }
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

#[cfg(not(target_arch = "wasm32"))]
fn is_transient(status: u16) -> bool {
    matches!(status, 429 | 500 | 502 | 503 | 504)
}

#[cfg(not(target_arch = "wasm32"))]
fn retry_delay(attempt: usize) -> Duration {
    #[cfg(test)]
    let ms = [15u64, 30, 60][attempt.min(2)];
    #[cfg(not(test))]
    let ms = [500u64, 1500, 3000][attempt.min(2)];
    Duration::from_millis(ms)
}

#[cfg(not(target_arch = "wasm32"))]
fn join_ids(ids: &[u64]) -> String {
    ids.iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::mock::{MockReply, MockRequest, MockServer};
    use crate::session::{Cookie, Profile};

    fn mock_session() -> Session {
        Session::unchecked(
            Cookie::new("monetization-secret-cookie").unwrap(),
            Profile {
                id: 42,
                name: "Builder".into(),
                display_name: "Builder".into(),
            },
        )
    }

    fn test_api(srv: &MockServer) -> MonetizationApi {
        MonetizationApi::with_endpoints(mock_session(), Endpoints::mock(&srv.base))
    }

    #[test]
    fn game_passes_paginated_list_and_get_with_fallback() {
        let srv = MockServer::start(Arc::new(|req: &MockRequest| {
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/apis/game-passes/v1/universes/777/game-passes?passView=Full&pageSize=100") => {
                    MockReply::json(
                        200,
                        r#"{
                            "gamePasses": [{
                                "gamePassId": 1001,
                                "productId": 2001,
                                "name": "VIP Lounge",
                                "description": "Access the VIP room",
                                "isForSale": true,
                                "iconAssetId": 55501,
                                "created": "2026-01-01T00:00:00Z",
                                "updated": "2026-01-02T00:00:00Z",
                                "priceInformation": {
                                    "defaultPriceInRobux": 250,
                                    "isEnabledFeatures": ["RegionalPricing"]
                                }
                            }],
                            "nextPageToken": "page2"
                        }"#,
                    )
                }
                ("GET", "/apis/game-passes/v1/universes/777/game-passes?passView=Full&pageSize=100&pageToken=page2") => {
                    MockReply::json(
                        200,
                        r#"{
                            "gamePasses": [{
                                "id": 1002,
                                "productId": 2002,
                                "name": "Double Jump",
                                "description": "Jump twice",
                                "price": 75,
                                "isForSale": false,
                                "isRegionalPricingEnabled": false,
                                "iconImageAssetId": 55502
                            }]
                        }"#,
                    )
                }
                ("GET", "/apis/game-passes/v1/universes/777/game-passes/1001/creator") => {
                    MockReply::json(
                        200,
                        r#"{
                            "gamePassId": 1001,
                            "productId": 2001,
                            "name": "VIP Lounge",
                            "description": "Access the VIP room",
                            "price": 250,
                            "isForSale": true,
                            "isRegionalPricingEnabled": true,
                            "iconAssetId": 55501
                        }"#,
                    )
                }
                ("GET", "/apis/game-passes/v1/universes/777/game-passes/1002/creator") => {
                    MockReply::json(404, "{}")
                }
                ("GET", "/apis/game-passes/v1/game-passes/1002/details") => {
                    MockReply::json(
                        200,
                        r#"{
                            "gamePassId": 1002,
                            "productId": 2002,
                            "name": "Double Jump",
                            "description": "Jump twice",
                            "priceInRobux": 75,
                            "isForSale": false,
                            "iconAssetId": 55502
                        }"#,
                    )
                }
                ("GET", "/thumbnails/v1/game-passes?gamePassIds=1001,1002&size=150x150&format=Png&isCircular=false") => {
                    MockReply::json(
                        200,
                        r#"{"data":[{"targetId":1001,"imageUrl":"https://tr.rbxcdn.com/gp1.png"}]}"#,
                    )
                }
                _ => MockReply::json(404, "{}"),
            }
        }))
        .unwrap();

        let api = test_api(&srv);
        let all = api.list_all_game_passes(777).expect("list all game passes");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, 1001);
        assert_eq!(all[0].product_id, 2001);
        assert_eq!(all[0].price_in_robux, Some(250));
        assert!(all[0].is_for_sale);
        assert!(all[0].is_regional_pricing_enabled);
        assert_eq!(all[0].icon_image_asset_id, Some(55501));
        assert_eq!(all[0].created, "2026-01-01T00:00:00Z");

        assert_eq!(all[1].id, 1002);
        assert_eq!(all[1].price_in_robux, Some(75));
        assert!(!all[1].is_for_sale);
        assert!(!all[1].is_regional_pricing_enabled);
        assert_eq!(all[1].icon_image_asset_id, Some(55502));

        let (gp1, _) = api.get_game_pass(777, 1001).expect("creator get");
        assert_eq!(gp1.name, "VIP Lounge");
        assert!(gp1.is_regional_pricing_enabled);

        let (gp2, _) = api.get_game_pass(777, 1002).expect("details fallback");
        assert_eq!(gp2.name, "Double Jump");
        assert_eq!(gp2.price_in_robux, Some(75));

        let thumbs = api
            .get_game_pass_thumbnails(&[1001, 1002], "150x150")
            .expect("thumbs");
        assert_eq!(thumbs["data"][0]["targetId"], 1001);
    }

    #[test]
    fn game_pass_create_and_update_multipart_and_fallback() {
        let srv = MockServer::start(Arc::new(|req: &MockRequest| {
            match (req.method.as_str(), req.path.as_str()) {
                ("POST", "/apis/game-passes/v1/universes/777/game-passes") => {
                    let ct = req.header("content-type").unwrap_or("");
                    assert!(
                        ct.contains(MONETIZATION_MULTIPART_BOUNDARY),
                        "expected Studio boundary in {ct}"
                    );
                    let body = String::from_utf8_lossy(&req.body);
                    assert!(body.contains("name=\"name\"\r\n\r\nSpeed Coil"));
                    assert!(body.contains("name=\"description\"\r\n\r\nRun faster"));
                    assert!(body.contains("name=\"isForSale\"\r\n\r\ntrue"));
                    assert!(body.contains("name=\"isRegionalPricingEnabled\"\r\n\r\ntrue"));
                    assert!(body.contains("name=\"price\"\r\n\r\n150"));
                    let has_icon = body.contains("name=\"file\"; filename=\"coil.png\"");
                    if has_icon {
                        assert!(body.contains("Content-Type: image/png"));
                        MockReply::json(200, r#"{"gamePassId": 5001, "iconAssetId": 88001}"#)
                    } else {
                        MockReply::json(200, r#"{"gamePassId": 5002}"#)
                    }
                }
                ("PATCH", "/apis/game-passes/v1/universes/777/game-passes/5001") => {
                    let ct = req.header("content-type").unwrap_or("");
                    assert!(ct.contains(MONETIZATION_MULTIPART_BOUNDARY));
                    let body = String::from_utf8_lossy(&req.body);
                    assert!(body.contains("name=\"name\"\r\n\r\nTurbo Coil"));
                    assert!(body.contains("name=\"price\"\r\n\r\n200"));
                    assert!(body.contains("name=\"file\"; filename=\"new.png\""));
                    MockReply::json(200, r#"{"updated": true}"#)
                }
                ("PATCH", "/apis/game-passes/v1/universes/777/game-passes/5002") => {
                    MockReply::json(405, "{}")
                }
                ("POST", "/apis/game-passes/v1/game-passes/5002/details") => {
                    let body = String::from_utf8_lossy(&req.body);
                    assert!(body.contains("name=\"isForSale\"\r\n\r\nfalse"));
                    MockReply::json(200, r#"{"fallback": true}"#)
                }
                _ => MockReply::json(404, "{}"),
            }
        }))
        .unwrap();

        let api = test_api(&srv);

        // Create WITH icon
        let (gp_icon, _) = api
            .create_game_pass(&CreateGamePassRequest {
                universe_id: 777,
                name: "Speed Coil",
                description: "Run faster",
                price_in_robux: Some(150),
                is_for_sale: true,
                is_regional_pricing_enabled: true,
                icon: Some(MonetizationImageUpload {
                    filename: "coil.png",
                    mime: "image/png",
                    bytes: b"\x89PNG\r\n\x1a\n",
                }),
            })
            .expect("create with icon");
        assert_eq!(gp_icon.id, 5001);
        assert_eq!(gp_icon.icon_image_asset_id, Some(88001));
        assert_eq!(gp_icon.name, "Speed Coil");
        assert_eq!(gp_icon.price_in_robux, Some(150));
        assert!(gp_icon.is_regional_pricing_enabled);

        // Create WITHOUT icon
        let (gp_plain, _) = api
            .create_game_pass(&CreateGamePassRequest {
                universe_id: 777,
                name: "Speed Coil",
                description: "Run faster",
                price_in_robux: Some(150),
                is_for_sale: true,
                is_regional_pricing_enabled: true,
                icon: None,
            })
            .expect("create without icon");
        assert_eq!(gp_plain.id, 5002);
        assert_eq!(gp_plain.icon_image_asset_id, None);

        // Update via primary PATCH
        let u1 = api
            .update_game_pass(&UpdateGamePassRequest {
                universe_id: 777,
                game_pass_id: 5001,
                name: Some("Turbo Coil"),
                description: None,
                price_in_robux: Some(200),
                is_for_sale: None,
                is_regional_pricing_enabled: None,
                icon: Some(MonetizationImageUpload {
                    filename: "new.png",
                    mime: "image/png",
                    bytes: b"\x89PNG",
                }),
            })
            .expect("update primary");
        assert_eq!(u1["updated"], true);

        // Update via fallback POST /details on 405
        let u2 = api
            .update_game_pass(&UpdateGamePassRequest {
                universe_id: 777,
                game_pass_id: 5002,
                name: None,
                description: None,
                price_in_robux: None,
                is_for_sale: Some(false),
                is_regional_pricing_enabled: None,
                icon: None,
            })
            .expect("update fallback");
        assert_eq!(u2["fallback"], true);
    }

    #[test]
    fn developer_products_paginated_list_get_create_update_and_v1_fallbacks() {
        let srv = MockServer::start(Arc::new(|req: &MockRequest| {
            match (req.method.as_str(), req.path.as_str()) {
                // Paginated creator list for universe 100
                ("GET", "/apis/developer-products/v2/universes/100/developer-products/creator?pageSize=100") => {
                    MockReply::json(
                        200,
                        r#"{
                            "developerProducts": [{
                                "id": 10,
                                "productId": 1010,
                                "name": "100 Gems",
                                "description": "Small gem pack",
                                "iconImageAssetId": 7001,
                                "isForSale": true,
                                "storePageEnabled": true,
                                "priceInformation": {
                                    "defaultPriceInRobux": 49,
                                    "isEnabledFeatures": ["RegionalPricing"]
                                }
                            }],
                            "nextPageToken": "tok2"
                        }"#,
                    )
                }
                ("GET", "/apis/developer-products/v2/universes/100/developer-products/creator?pageSize=100&pageToken=tok2") => {
                    MockReply::json(
                        200,
                        r#"{
                            "developerProducts": [{
                                "id": 11,
                                "productId": 1011,
                                "name": "500 Gems",
                                "description": "Big gem pack",
                                "priceInRobux": 199,
                                "isForSale": false,
                                "storePageEnabled": false
                            }]
                        }"#,
                    )
                }
                // Legacy list fallback for universe 200
                ("GET", p) if p.starts_with("/apis/developer-products/v2/universes/200/developer-products/creator") => {
                    MockReply::json(404, "{}")
                }
                ("GET", "/apis/developer-products/v2/universes/200/developerproducts?limit=100") => {
                    MockReply::json(
                        200,
                        r#"{"developerProducts":[{"id":20,"ProductId":2020,"Name":"Legacy Potion","PriceInRobux":25,"Description":"Heals"}],"nextPageCursor":"c2"}"#,
                    )
                }
                ("GET", "/apis/developer-products/v2/universes/200/developerproducts?limit=100&cursor=c2") => {
                    MockReply::json(
                        200,
                        r#"{"developerProducts":[{"id":21,"ProductId":2021,"Name":"Mega Potion","PriceInRobux":80,"Description":"Full heal"}]}"#,
                    )
                }
                // Get primary + details fallback
                ("GET", "/apis/developer-products/v2/universes/100/developer-products/1010/creator") => {
                    MockReply::json(
                        200,
                        r#"{"id":10,"productId":1010,"name":"100 Gems","priceInRobux":49,"description":"Small gem pack","isForSale":true,"storePageEnabled":true,"iconImageAssetId":7001}"#,
                    )
                }
                ("GET", "/apis/developer-products/v2/universes/200/developer-products/2020/creator") => {
                    MockReply::json(404, "{}")
                }
                ("GET", "/apis/developer-products/v1/developer-products/2020/details") => {
                    MockReply::json(
                        200,
                        r#"{"DeveloperProductId":20,"ProductId":2020,"Name":"Legacy Potion","PriceInRobux":25,"Description":"Heals"}"#,
                    )
                }
                // Create v2 multipart (universe 100)
                ("POST", "/apis/developer-products/v2/universes/100/developer-products") => {
                    let ct = req.header("content-type").unwrap_or("");
                    assert!(ct.contains(MONETIZATION_MULTIPART_BOUNDARY));
                    let body = String::from_utf8_lossy(&req.body);
                    assert!(body.contains("name=\"name\"\r\n\r\nRevive"));
                    assert!(body.contains("name=\"price\"\r\n\r\n35"));
                    assert!(body.contains("name=\"isForSale\"\r\n\r\ntrue"));
                    assert!(body.contains("name=\"isRegionalPricingEnabled\"\r\n\r\ntrue"));
                    assert!(body.contains("name=\"storePageEnabled\"\r\n\r\ntrue"));
                    assert!(body.contains("name=\"imageFile\"; filename=\"revive.png\""));
                    MockReply::json(200, r#"{"id":30,"productId":3030,"iconImageAssetId":9001}"#)
                }
                // Create v1 fallback (universe 200)
                ("POST", "/apis/developer-products/v2/universes/200/developer-products") => {
                    MockReply::json(404, "{}")
                }
                ("POST", "/apis/developer-products/v1/universes/200/developerproducts") => {
                    let v: Value = serde_json::from_slice(&req.body).unwrap();
                    assert_eq!(v["name"], "Fallback Coin");
                    assert_eq!(v["priceInRobux"], 10);
                    MockReply::json(200, r#"{"id":40,"productId":4040}"#)
                }
                // Update v2 multipart (universe 100)
                ("PATCH", "/apis/developer-products/v2/universes/100/developer-products/3030") => {
                    let ct = req.header("content-type").unwrap_or("");
                    assert!(ct.contains(MONETIZATION_MULTIPART_BOUNDARY));
                    let body = String::from_utf8_lossy(&req.body);
                    assert!(body.contains("name=\"storePageEnabled\"\r\n\r\nfalse"));
                    MockReply::json(200, r#"{"v2Updated":true}"#)
                }
                // Update v1 fallback (universe 200)
                ("PATCH", "/apis/developer-products/v2/universes/200/developer-products/4040") => {
                    MockReply::json(405, "{}")
                }
                ("POST", "/apis/developer-products/v1/universes/200/developerproducts/4040/update") => {
                    let v: Value = serde_json::from_slice(&req.body).unwrap();
                    assert_eq!(v["Name"], "Fallback Coin+");
                    assert_eq!(v["PriceInRobux"], 15);
                    MockReply::json(200, r#"{"v1Updated":true}"#)
                }
                _ => MockReply::json(404, "{}"),
            }
        }))
        .unwrap();

        let api = test_api(&srv);

        // Paginated v2 creator list
        let prods = api.list_all_developer_products(100).expect("v2 creator list");
        assert_eq!(prods.len(), 2);
        assert_eq!(prods[0].product_id, 1010);
        assert_eq!(prods[0].price_in_robux, 49);
        assert_eq!(prods[0].icon_image_asset_id, Some(7001));
        assert!(prods[0].is_for_sale);
        assert!(prods[0].is_regional_pricing_enabled);
        assert!(prods[0].store_page_enabled);
        assert!(!prods[1].is_for_sale);

        // Paginated legacy fallback list
        let legacy = api.list_all_developer_products(200).expect("legacy list");
        assert_eq!(legacy.len(), 2);
        assert_eq!(legacy[0].name, "Legacy Potion");
        assert!(legacy[0].is_for_sale); // defaulted true when omitted
        assert_eq!(legacy[1].name, "Mega Potion");

        // Get primary & fallback
        let (p1, _) = api.get_developer_product(100, 1010).expect("get v2");
        assert!(p1.store_page_enabled);
        let (p2, _) = api.get_developer_product(200, 2020).expect("get v1 fallback");
        assert_eq!(p2.id, 20);
        assert_eq!(p2.product_id, 2020);

        // Create v2 multipart
        let (created_v2, _) = api
            .create_developer_product(&CreateDevProductRequest {
                universe_id: 100,
                name: "Revive",
                description: "Extra life",
                price_in_robux: 35,
                is_for_sale: true,
                is_regional_pricing_enabled: true,
                store_page_enabled: true,
                icon: Some(MonetizationImageUpload {
                    filename: "revive.png",
                    mime: "image/png",
                    bytes: b"\x89PNG",
                }),
            })
            .expect("create v2");
        assert_eq!(created_v2.product_id, 3030);
        assert_eq!(created_v2.icon_image_asset_id, Some(9001));
        assert!(created_v2.store_page_enabled);

        // Create v1 fallback
        let (created_v1, _) = api
            .create_developer_product(&CreateDevProductRequest {
                universe_id: 200,
                name: "Fallback Coin",
                description: "Coin",
                price_in_robux: 10,
                is_for_sale: true,
                is_regional_pricing_enabled: false,
                store_page_enabled: false,
                icon: None,
            })
            .expect("create v1 fallback");
        assert_eq!(created_v1.product_id, 4040);
        assert_eq!(created_v1.name, "Fallback Coin");

        // Update v2 multipart
        let u_v2 = api
            .update_developer_product(&UpdateDevProductRequest {
                universe_id: 100,
                product_id: 3030,
                name: None,
                description: None,
                price_in_robux: None,
                is_for_sale: None,
                is_regional_pricing_enabled: None,
                store_page_enabled: Some(false),
                icon: None,
            })
            .expect("update v2");
        assert_eq!(u_v2["v2Updated"], true);

        // Update v1 fallback
        let u_v1 = api
            .update_developer_product(&UpdateDevProductRequest {
                universe_id: 200,
                product_id: 4040,
                name: Some("Fallback Coin+"),
                description: Some("More coins"),
                price_in_robux: Some(15),
                is_for_sale: None,
                is_regional_pricing_enabled: None,
                store_page_enabled: None,
                icon: None,
            })
            .expect("update v1 fallback");
        assert_eq!(u_v1["v1Updated"], true);
    }

    #[test]
    fn subscriptions_list_and_get() {
        let srv = MockServer::start(Arc::new(|req: &MockRequest| {
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/apis/experience-subscriptions/v1/experiences/777/experience-subscriptions") => {
                    MockReply::json(
                        200,
                        r#"{
                            "experienceSubscriptions": [{
                                "id": "EXP-111",
                                "name": "Starter Club",
                                "description": "Monthly crate",
                                "subscriptionPeriod": "Month",
                                "priceTier": "Tier1",
                                "priceInRobux": 299,
                                "displayPrice": "$2.99",
                                "state": "Active",
                                "iconImageAssetId": 66001
                            }],
                            "nextPageToken": "sub2"
                        }"#,
                    )
                }
                ("GET", "/apis/experience-subscriptions/v1/experiences/777/experience-subscriptions?pageToken=sub2") => {
                    MockReply::json(
                        200,
                        r#"{
                            "experienceSubscriptions": [{
                                "productId": "EXP-222",
                                "name": "Pro Club",
                                "description": "All perks",
                                "subscriptionPeriod": "Month",
                                "basePriceId": "bp-tier-2",
                                "displayPrice": "$9.99",
                                "state": "Inactive",
                                "active": false
                            }]
                        }"#,
                    )
                }
                ("GET", "/apis/experience-subscriptions/v1/experiences/777/experience-subscriptions/EXP-111") => {
                    MockReply::json(
                        200,
                        r#"{
                            "id": "EXP-111",
                            "name": "Starter Club",
                            "description": "Monthly crate",
                            "subscriptionPeriod": "Month",
                            "priceTier": "Tier1",
                            "priceInRobux": 299,
                            "displayPrice": "$2.99",
                            "state": "Active",
                            "iconImageAssetId": 66001
                        }"#,
                    )
                }
                _ => MockReply::json(404, "{}"),
            }
        }))
        .unwrap();

        let api = test_api(&srv);
        let subs = api.list_all_subscriptions(777).expect("list subscriptions");
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0].id, "EXP-111");
        assert_eq!(subs[0].period, "Month");
        assert_eq!(subs[0].price_tier, "Tier1");
        assert_eq!(subs[0].price_in_robux, Some(299));
        assert_eq!(subs[0].display_price, "$2.99");
        assert!(subs[0].active);
        assert_eq!(subs[0].icon_image_asset_id, Some(66001));

        assert_eq!(subs[1].id, "EXP-222");
        assert_eq!(subs[1].price_tier, "bp-tier-2");
        assert!(!subs[1].active);
        assert_eq!(subs[1].state, "Inactive");

        let (sub, _) = api.get_subscription(777, "EXP-111").expect("get subscription");
        assert_eq!(sub.name, "Starter Club");
        assert!(sub.active);
    }
}
