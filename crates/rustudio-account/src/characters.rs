//! What the character builder lists: saved outfits, outfit and user avatar
//! descriptions, player search, friends and avatar thumbnails, from Roblox's
//! documented web APIs over the signed-in session (read-only).

use crate::api::agent;
use crate::session::{session_agent, Session};
use crate::{Error, Result};

/// A person the builder can show (search result, friend).
#[derive(Debug, Clone)]
pub struct Person {
    pub id: u64,
    pub name: String,
    pub display: String,
}

/// An outfit: one of Studio's preset outfits or one the person saved.
#[derive(Debug, Clone)]
pub struct Outfit {
    pub id: u64,
    pub name: String,
}

/// One avatar catalog item returned by `catalog.roblox.com/v1/search/items/details`
/// or a direct `economy.roblox.com/v2/assets/{id}/details` lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogItem {
    pub id: u64,
    pub name: String,
    pub creator: String,
    pub asset_type: u32,
}

/// One page of avatar catalog search results.
#[derive(Debug, Clone, Default)]
pub struct CatalogPage {
    pub items: Vec<CatalogItem>,
    pub next_cursor: Option<String>,
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Extracts a numeric Roblox asset ID from a bare number, `rbxassetid://…`,
/// or a `roblox.com/catalog/<id>` / `library/<id>` URL.
pub fn parse_catalog_asset_id(query: &str) -> Option<u64> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    if let Ok(id) = q.parse::<u64>() {
        return (id > 0).then_some(id);
    }
    if let Some(rest) = q.strip_prefix("rbxassetid://") {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        return digits.parse::<u64>().ok().filter(|&id| id > 0);
    }
    for marker in ["/catalog/", "/library/", "/asset/?id=", "id="] {
        if let Some(idx) = q.find(marker) {
            let rest = &q[idx + marker.len()..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(id) = digits.parse::<u64>() {
                if id > 0 {
                    return Some(id);
                }
            }
        }
    }
    None
}

fn get_json_maybe_auth(s: Option<&Session>, url: &str) -> Result<serde_json::Value> {
    let (status, text) = match s {
        Some(sess) => sess.get(url)?,
        None => {
            let mut r = agent().get(url).call()?;
            let status = r.status().as_u16();
            let text = r.body_mut().read_to_string()?;
            (status, text)
        }
    };
    if status == 429 {
        return Err(Error("Roblox catalog rate limited — try again in a moment".into()));
    }
    if status != 200 {
        return Err(Error(format!("{url} returned HTTP {status}")));
    }
    Ok(serde_json::from_str(&text)?)
}

/// Fetches one catalog item's metadata by asset id (`economy.roblox.com/v2/assets/{id}/details`).
pub fn catalog_asset_details(s: Option<&Session>, asset_id: u64) -> Result<CatalogItem> {
    let v = get_json_maybe_auth(
        s,
        &format!("https://economy.roblox.com/v2/assets/{asset_id}/details"),
    )?;
    let id = v.get("AssetId").and_then(|x| x.as_u64()).unwrap_or(asset_id);
    let name = v
        .get("Name")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Catalog Item")
        .to_string();
    let creator = v
        .pointer("/Creator/Name")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let asset_type = v.get("AssetTypeId").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
    Ok(CatalogItem { id, name, creator, asset_type })
}

/// Searches Roblox's Avatar Catalog (`catalog.roblox.com/v1/search/items/details`)
/// for accessories and clothing. Works both signed in and anonymously.
pub fn catalog_search(
    s: Option<&Session>,
    category: u32,
    subcategory: u32,
    keyword: &str,
    cursor: Option<&str>,
    limit: u32,
) -> Result<CatalogPage> {
    let q = keyword.trim();
    let mut items = Vec::new();
    let direct_id = if cursor.is_none() { parse_catalog_asset_id(q) } else { None };
    if let Some(id) = direct_id {
        if let Ok(item) = catalog_asset_details(s, id) {
            items.push(item);
        }
        // When the user explicitly entered an asset ID or URL, return that exact item
        // without also hitting the keyword search endpoint.
        if !items.is_empty() {
            return Ok(CatalogPage { items, next_cursor: None });
        }
    }
    let lim = match limit {
        0..=10 => 10,
        11..=28 => 28,
        _ => 30,
    };
    let mut url = format!(
        "https://catalog.roblox.com/v1/search/items/details?Category={category}&Subcategory={subcategory}&Limit={lim}"
    );
    if !q.is_empty() {
        url.push_str("&Keyword=");
        url.push_str(&percent_encode(q));
    }
    if let Some(cur) = cursor.filter(|c| !c.is_empty()) {
        url.push_str("&Cursor=");
        url.push_str(&percent_encode(cur));
    }
    let v = get_json_maybe_auth(s, &url)?;
    let next_cursor = v
        .get("nextPageCursor")
        .and_then(|c| c.as_str())
        .filter(|c| !c.is_empty())
        .map(str::to_string);
    if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
        for row in arr {
            let Some(id) = row.get("id").and_then(|x| x.as_u64()) else { continue };
            let item_type = row.get("itemType").and_then(|x| x.as_str()).unwrap_or("Asset");
            if item_type != "Asset" {
                continue;
            }
            let name = row
                .get("name")
                .and_then(|x| x.as_str())
                .unwrap_or("Catalog Item")
                .to_string();
            let creator = row
                .get("creatorName")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let asset_type = row.get("assetType").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
            items.push(CatalogItem { id, name, creator, asset_type });
        }
    }
    Ok(CatalogPage { items, next_cursor })
}

fn json(s: &Session, url: &str) -> Result<serde_json::Value> {
    let (status, text) = s.get(url)?;
    if status != 200 {
        return Err(Error(format!("{url} returned HTTP {status}")));
    }
    Ok(serde_json::from_str(&text)?)
}

/// An outfit's description (`avatar.roblox.com/v3/outfits/{id}/details`,
/// falling back to `v1` if needed): assets (with `meta` adjustments in v3),
/// bodyColors, `scale` and playerAvatarType.
pub fn outfit_details(s: &Session, id: u64) -> Result<serde_json::Value> {
    let mut v = json(s, &format!("https://avatar.roblox.com/v3/outfits/{id}/details"))
        .or_else(|_| json(s, &format!("https://avatar.roblox.com/v1/outfits/{id}/details")))?;
    if let Some(scale) = v.get("scale").cloned() {
        v["scales"] = scale;
    }
    Ok(v)
}

/// Anyone's current avatar (`avatar.roblox.com/v2/avatar/users/{id}/avatar`,
/// which includes per-accessory `meta` adjustments).
pub fn user_avatar(s: &Session, user_id: u64) -> Result<serde_json::Value> {
    json(s, &format!("https://avatar.roblox.com/v2/avatar/users/{user_id}/avatar"))
}

/// The person's saved avatar outfits (first 50).
pub fn outfits(s: &Session, user_id: u64) -> Result<Vec<Outfit>> {
    let v = json(
        s,
        &format!("https://avatar.roblox.com/v2/avatar/users/{user_id}/outfits?page=1&itemsPerPage=50&isEditable=true"),
    )?;
    Ok(v.get("data")
        .and_then(|d| d.as_array())
        .into_iter()
        .flatten()
        .filter(|o| o.get("outfitType").and_then(|t| t.as_str()).is_none_or(|t| t == "Avatar"))
        .filter_map(|o| {
            Some(Outfit {
                id: o.get("id")?.as_u64()?,
                name: o.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string(),
            })
        })
        .collect())
}

fn people(v: &serde_json::Value) -> Vec<Person> {
    v.get("data")
        .and_then(|d| d.as_array())
        .into_iter()
        .flatten()
        .filter_map(|p| {
            Some(Person {
                id: p.get("id")?.as_u64()?,
                name: p.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string(),
                display: p.get("displayName").and_then(|n| n.as_str()).unwrap_or("").to_string(),
            })
        })
        .collect()
}

/// Players matching `query`: an exact username or user id first, then
/// Roblox's keyword search.
pub fn search(s: &Session, query: &str) -> Result<Vec<Person>> {
    let q = query.trim();
    let mut out: Vec<Person> = Vec::new();
    if let Ok(id) = q.parse::<u64>() {
        out.extend(names(&[id]).unwrap_or_default());
    }
    if let Ok(id) = crate::avatar::user_id_for(q) {
        out.extend(names(&[id]).unwrap_or_default());
    }
    let enc: String = q
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    if q.len() >= 3 {
        if let Ok(v) = json(s, &format!("https://users.roblox.com/v1/users/search?keyword={enc}&limit=25")) {
            out.extend(people(&v));
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|p| seen.insert(p.id));
    Ok(out)
}

/// Names for user ids (`POST users.roblox.com/v1/users`, public).
pub fn names(ids: &[u64]) -> Result<Vec<Person>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for chunk in ids.chunks(100) {
        let body = serde_json::json!({ "userIds": chunk, "excludeBannedUsers": true });
        let mut r = agent().post("https://users.roblox.com/v1/users").send_json(&body)?;
        let text = r.body_mut().read_to_string()?;
        let v: serde_json::Value = serde_json::from_str(&text)?;
        out.extend(people(&v));
    }
    // In the order asked.
    out.sort_by_key(|p| ids.iter().position(|i| *i == p.id).unwrap_or(usize::MAX));
    Ok(out)
}

/// The person's friends, with names.
pub fn friends(s: &Session, user_id: u64) -> Result<Vec<Person>> {
    let v = json(s, &format!("https://friends.roblox.com/v1/users/{user_id}/friends"))?;
    let ids: Vec<u64> = people(&v).into_iter().map(|p| p.id).collect();
    let mut list = names(&ids)?;
    list.sort_by_key(|p| p.display.to_lowercase());
    Ok(list)
}

/// Which avatar thumbnail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Thumb {
    /// A user's full-body avatar.
    User,
    /// An outfit's full body.
    Outfit,
    /// A catalog asset (emotes, accessories).
    Asset,
}

/// Full-body thumbnails (150x150 PNG) for up to 100 ids. Ids whose
/// thumbnail isn't ready (state Pending / Blocked) are left out.
pub fn thumbnails(kind: Thumb, ids: &[u64]) -> Result<Vec<(u64, Vec<u8>)>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let agent = session_agent();
    let mut out = Vec::new();
    for chunk in ids.chunks(100) {
        let list: Vec<String> = chunk.iter().map(|i| i.to_string()).collect();
        let url = match kind {
            Thumb::User => format!(
                "https://thumbnails.roblox.com/v1/users/avatar?userIds={}&size=150x150&format=Png&isCircular=false",
                list.join(",")
            ),
            Thumb::Outfit => format!(
                "https://thumbnails.roblox.com/v1/users/outfits?userOutfitIds={}&size=150x150&format=Png&isCircular=false",
                list.join(",")
            ),
            Thumb::Asset => format!(
                "https://thumbnails.roblox.com/v1/assets?assetIds={}&size=150x150&format=Png&isCircular=false",
                list.join(",")
            ),
        };
        let text = agent.get(&url).call()?.body_mut().read_to_string()?;
        let v: serde_json::Value = serde_json::from_str(&text)?;
        let urls: Vec<(u64, String)> = v
            .get("data")
            .and_then(|d| d.as_array())
            .into_iter()
            .flatten()
            .filter_map(|t| {
                Some((
                    t.get("targetId")?.as_u64()?,
                    t.get("imageUrl")?.as_str().filter(|u| !u.is_empty())?.to_string(),
                ))
            })
            .collect();
        // The images in parallel (8 at a time).
        let got = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|sc| {
            for part in urls.chunks(urls.len().div_ceil(8).max(1)) {
                let (agent, got) = (&agent, &got);
                sc.spawn(move || {
                    for (id, img) in part {
                        if let Ok(mut r) = agent.get(img.as_str()).call() {
                            if r.status().as_u16() == 200 {
                                if let Ok(bytes) = r.body_mut().with_config().limit(4 << 20).read_to_vec() {
                                    got.lock().unwrap().push((*id, bytes));
                                }
                            }
                        }
                    }
                });
            }
        });
        out.extend(got.into_inner().unwrap());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_catalog_asset_id_accepts_bare_uri_and_urls() {
        assert_eq!(parse_catalog_asset_id("1103003368"), Some(1103003368));
        assert_eq!(parse_catalog_asset_id(" rbxassetid://417457461 "), Some(417457461));
        assert_eq!(
            parse_catalog_asset_id("https://www.roblox.com/catalog/607785314/ROBLOX-Jacket"),
            Some(607785314)
        );
        assert_eq!(parse_catalog_asset_id("https://create.roblox.com/store/asset/12345?id=999"), Some(999));
        assert_eq!(parse_catalog_asset_id("black hair"), None);
        assert_eq!(parse_catalog_asset_id("0"), None);
        assert_eq!(parse_catalog_asset_id(""), None);
    }

    #[test]
    fn outfit_scale_reads_as_scales() {
        let mut v: serde_json::Value = serde_json::from_str(
            r#"{"assets":[{"id":1,"assetType":{"id":27,"name":"Torso"}}],
                "bodyColors":{"headColorId":5},"scale":{"height":1.05},"playerAvatarType":"R6"}"#,
        )
        .unwrap();
        if let Some(scale) = v.get("scale").cloned() {
            v["scales"] = scale;
        }
        let a = crate::avatar::parse_avatar(1, &v);
        assert!(!a.r15);
        assert!((a.height - 1.05).abs() < 1e-6);
        assert_eq!(a.assets[0].type_name, "Torso");
    }
}

/// A game's avatar rules as the engine reads them at join
/// (`avatar.roblox.com/v1/game-start-info?universeId=…`):
/// allowCustomAnimations ("True" / "False" = Game Settings' Player Choice /
/// Standard) and universeAvatarAssetOverrides (asset type, asset id,
/// isPlayerChoice).
pub fn game_start_info(universe_id: u64) -> Result<serde_json::Value> {
    let mut r = agent()
        .get(&format!("https://avatar.roblox.com/v1/game-start-info?universeId={universe_id}"))
        .call()?;
    let text = r.body_mut().read_to_string()?;
    Ok(serde_json::from_str(&text)?)
}
