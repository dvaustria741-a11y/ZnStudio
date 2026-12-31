//! Publish-to-Roblox backend for Rustudio's native Animation Editor.
//!
//! Uploads serialized `KeyframeSequence` / `CurveAnimation` `.rbxm` clips to
//! Roblox via `CloudApi::upload_asset_ex` (`assetType: "Animation"`,
//! `POST` for new animations or `PATCH` to overwrite an existing animation),
//! and fetches the signed-in user's groups and existing animations for the
//! Studio-style Publish dialog.

use std::collections::HashMap;
use std::sync::mpsc::Sender;

use rustudio_account::cloud::{AssetUploadRequest, UploadedAsset};
#[cfg(not(target_arch = "wasm32"))]
use rustudio_account::{AccountConfig, Client};
use rustudio_account::{CloudApi, Endpoints, Session};
#[cfg(not(target_arch = "wasm32"))]
use rustudio_core::assets::AssetRef;

/// A creator entry in the Publish to Roblox dialog (`Me` or a Roblox Group).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishCreator {
    pub group_id: Option<u64>,
    pub label: String,
}

/// An existing Roblox Animation asset owned by the chosen creator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingAnimation {
    pub id: u64,
    pub name: String,
}

/// Parameters for publishing or overwriting a Roblox Animation asset.
#[derive(Debug, Clone)]
pub struct PublishRequest {
    pub title: String,
    pub description: String,
    pub group_id: Option<u64>,
    pub overwrite_asset_id: Option<u64>,
    /// Active experience universe ID to grant `"Use"` permission on after upload.
    pub universe_id: Option<u64>,
    pub rbxm_bytes: Vec<u8>,
}

/// Asynchronous messages sent from background publish workers back to the editor.
#[derive(Debug)]
pub enum PublishMsg {
    CreatorsLoaded(Vec<PublishCreator>),
    ExistingLoaded {
        group_id: Option<u64>,
        items: Vec<ExistingAnimation>,
        error: Option<String>,
    },
    UploadFinished(Result<UploadedAsset, String>),
    ImportFinished {
        asset_id: u64,
        result: Result<Vec<u8>, String>,
    },
}

/// Parses a numeric Animation asset ID from plain digits, `rbxassetid://<id>`,
/// `http(s)://www.roblox.com/asset/?id=<id>`, or Creator Store / library URLs.
pub fn parse_animation_asset_id(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(id) = trimmed.parse::<u64>() {
        return (id > 0).then_some(id);
    }
    if let Some(a) = rustudio_core::assets::asset_ref(trimmed) {
        return (a.id > 0).then_some(a.id);
    }
    for marker in ["/asset/", "/library/", "/catalog/", "?id=", "&id="] {
        if let Some(pos) = trimmed.find(marker) {
            let after = &trimmed[pos + marker.len()..];
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(id) = digits.parse::<u64>() {
                if id > 0 {
                    return Some(id);
                }
            }
        }
    }
    None
}

/// Non-blocking label for the currently signed-in account, if any.
pub fn default_creator_label() -> Option<String> {
    let shared = rustudio_core::assets::session_client()?;
    let guard = shared.lock().ok()?;
    let client = guard.as_ref()?;
    let p = &client.session.profile;
    Some(format_me_label(&p.display_name, &p.name))
}

fn format_me_label(display_name: &str, name: &str) -> String {
    if !name.is_empty() {
        format!("Me ({name})")
    } else if !display_name.is_empty() {
        format!("Me ({display_name})")
    } else {
        "Me".to_string()
    }
}

fn open_session() -> Result<Session, String> {
    if let Some(shared) = rustudio_core::assets::session_client() {
        if let Ok(guard) = shared.lock() {
            if let Some(client) = guard.as_ref() {
                return Ok(client.session.downloader());
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        return Err("Sign in to your Roblox account to publish animations.".into());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if std::env::var_os("RUSTUDIO_NO_SESSION").is_some() {
            return Err("Sign in to your Roblox account to publish animations.".into());
        }
        let config = AccountConfig::load().map_err(|e| e.0)?;
        Client::open(config)
            .map(|c| c.session.downloader())
            .map_err(|why| why.describe())
    }
}

/// Builds the creator dropdown list: `Me (<username>)` followed by the user's groups.
pub fn fetch_creators_with(api: &CloudApi) -> Vec<PublishCreator> {
    let p = &api.session.profile;
    let mut out = vec![PublishCreator {
        group_id: None,
        label: format_me_label(&p.display_name, &p.name),
    }];
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(mut groups) = api.groups() {
        groups.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        for g in groups {
            if !g.name.is_empty() {
                out.push(PublishCreator {
                    group_id: Some(g.id),
                    label: g.name,
                });
            }
        }
    }
    out
}

/// Builds the creator dropdown list asynchronously on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub async fn fetch_creators_async(api: &CloudApi) -> Vec<PublishCreator> {
    let p = &api.session.profile;
    let mut out = vec![PublishCreator {
        group_id: None,
        label: format_me_label(&p.display_name, &p.name),
    }];
    if let Ok(mut groups) = api.groups_async().await {
        groups.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        for g in groups {
            if !g.name.is_empty() {
                out.push(PublishCreator {
                    group_id: Some(g.id),
                    label: g.name,
                });
            }
        }
    }
    out
}

/// Fetches up to 50 existing Roblox Animation assets asynchronously on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub async fn fetch_existing_animations_async(
    api: &CloudApi,
    group_id: Option<u64>,
) -> Result<Vec<ExistingAnimation>, String> {
    let owner = match group_id {
        Some(gid) => format!("group/{gid}"),
        None => format!("user/{}", api.session.profile.id),
    };
    let url = format!(
        "{}/toolbox-service/v1/creations/{owner}/Animation?limit=50",
        api.ep.apis
    );
    let (status, text) = api.session.get_text_async(&url).await.map_err(|e| e.0)?;
    if !(200..300).contains(&status) {
        return Err(format!("Could not load existing animations (HTTP {status})"));
    }
    let val: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("Invalid creations reply: {e}"))?;
    let mut items: Vec<ExistingAnimation> = Vec::new();
    let mut missing_names: Vec<u64> = Vec::new();
    if let Some(arr) = val.get("data").and_then(|d| d.as_array()) {
        for entry in arr {
            let Some(id) = entry
                .get("id")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .filter(|&id| id > 0)
            else {
                continue;
            };
            let name = entry
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                missing_names.push(id);
            }
            items.push(ExistingAnimation { id, name });
        }
    }
    if !missing_names.is_empty() {
        let mut names: HashMap<u64, String> = HashMap::new();
        for chunk in missing_names.chunks(50) {
            let list = chunk.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
            let durl = format!("{}/v1/assets?assetIds={list}", api.ep.develop);
            if let Ok((200..=299, body)) = api.session.get_text_async(&durl).await {
                if let Ok(dv) = serde_json::from_str::<serde_json::Value>(&body) {
                    if let Some(arr) = dv.get("data").and_then(|d| d.as_array()) {
                        for entry in arr {
                            let id = entry.get("id").and_then(|v| v.as_u64());
                            let name = entry.get("name").and_then(|v| v.as_str());
                            if let (Some(id), Some(name)) = (id, name) {
                                if !name.is_empty() {
                                    names.insert(id, name.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
        for item in &mut items {
            if item.name.is_empty() {
                item.name = names
                    .remove(&item.id)
                    .unwrap_or_else(|| format!("Animation {}", item.id));
            }
        }
    }
    Ok(items)
}

/// Uploads or overwrites a Roblox Animation asset asynchronously on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub async fn upload_animation_async(
    api: &CloudApi,
    req: &PublishRequest,
) -> Result<UploadedAsset, String> {
    let title = req.title.trim();
    if title.is_empty() {
        return Err("Enter a title for the animation.".into());
    }
    if req.rbxm_bytes.is_empty() {
        return Err("Animation data is empty.".into());
    }
    let out = api
        .upload_asset_ex_async(&AssetUploadRequest {
            asset_type: "Animation",
            display_name: title,
            description: req.description.trim(),
            group_id: req.group_id,
            asset_id: req.overwrite_asset_id,
            expected_price: None,
            filename: "animation.rbxm",
            mime: "model/x-rbxm",
            bytes: &req.rbxm_bytes,
            resolve_image_id: false,
        })
        .await
        .map_err(|e| e.0)?;
    if let Some(uid) = req.universe_id.filter(|&u| u > 0) {
        let _ = api
            .grant_universe_asset_permissions_async_report(uid, &[out.asset_id], None)
            .await;
    }
    rustudio_core::studio_vfs::insert_rbx_asset(
        out.asset_id,
        std::sync::Arc::new(req.rbxm_bytes.clone()),
    );
    rustudio_core::assets::forget_refusals();
    rustudio_core::assets::content_track(&format!("rbxassetid://{}", out.asset_id), 2);
    Ok(out)
}

/// Fetches up to 50 existing Roblox Animation assets for the signed-in user or a group.
#[cfg(target_arch = "wasm32")]
pub fn fetch_existing_animations_with(
    _api: &CloudApi,
    _group_id: Option<u64>,
) -> Result<Vec<ExistingAnimation>, String> {
    Err("Use fetch_existing_animations_async on web.".into())
}

/// Fetches up to 50 existing Roblox Animation assets for the signed-in user or a group.
#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_existing_animations_with(
    api: &CloudApi,
    group_id: Option<u64>,
) -> Result<Vec<ExistingAnimation>, String> {
    let owner = match group_id {
        Some(gid) => format!("group/{gid}"),
        None => format!("user/{}", api.session.profile.id),
    };
    let url = format!(
        "{}/toolbox-service/v1/creations/{owner}/Animation?limit=50",
        api.ep.apis
    );
    let (status, text) = api.session.get(&url).map_err(|e| e.0)?;
    if !(200..300).contains(&status) {
        return Err(format!("Could not load existing animations (HTTP {status})"));
    }
    let val: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("Invalid creations reply: {e}"))?;
    let mut items: Vec<ExistingAnimation> = Vec::new();
    let mut missing_names: Vec<u64> = Vec::new();
    if let Some(arr) = val.get("data").and_then(|d| d.as_array()) {
        for entry in arr {
            let Some(id) = entry
                .get("id")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .filter(|&id| id > 0)
            else {
                continue;
            };
            let name = entry
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                missing_names.push(id);
            }
            items.push(ExistingAnimation { id, name });
        }
    }

    // Fill any missing animation names via develop/v1/assets?assetIds=...
    if !missing_names.is_empty() {
        let mut names: HashMap<u64, String> = HashMap::new();
        for chunk in missing_names.chunks(50) {
            let list = chunk
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let durl = format!("{}/v1/assets?assetIds={list}", api.ep.develop);
            if let Ok((200..=299, body)) = api.session.get(&durl) {
                if let Ok(dv) = serde_json::from_str::<serde_json::Value>(&body) {
                    if let Some(arr) = dv.get("data").and_then(|d| d.as_array()) {
                        for entry in arr {
                            let id = entry.get("id").and_then(|v| v.as_u64());
                            let name = entry.get("name").and_then(|v| v.as_str());
                            if let (Some(id), Some(name)) = (id, name) {
                                if !name.is_empty() {
                                    names.insert(id, name.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
        for item in &mut items {
            if item.name.is_empty() {
                item.name = names
                    .remove(&item.id)
                    .unwrap_or_else(|| format!("Animation {}", item.id));
            }
        }
    }
    Ok(items)
}

/// Uploads or overwrites a Roblox Animation asset and writes the uploaded
/// `.rbxm` bytes to the local asset cache for immediate playback.
#[cfg(target_arch = "wasm32")]
pub fn upload_animation_with(
    _api: &CloudApi,
    _req: &PublishRequest,
) -> Result<UploadedAsset, String> {
    Err("Publishing animations is not supported on web yet.".into())
}

/// Uploads or overwrites a Roblox Animation asset and writes the uploaded
/// `.rbxm` bytes to the local asset cache for immediate playback.
#[cfg(not(target_arch = "wasm32"))]
pub fn upload_animation_with(
    api: &CloudApi,
    req: &PublishRequest,
) -> Result<UploadedAsset, String> {
    let title = req.title.trim();
    if title.is_empty() {
        return Err("Enter a title for the animation.".into());
    }
    if req.rbxm_bytes.is_empty() {
        return Err("Animation data is empty.".into());
    }
    let out = api
        .upload_asset_ex(&AssetUploadRequest {
            asset_type: "Animation",
            display_name: title,
            description: req.description.trim(),
            group_id: req.group_id,
            asset_id: req.overwrite_asset_id,
            expected_price: None,
            filename: "animation.rbxm",
            mime: "model/x-rbxm",
            bytes: &req.rbxm_bytes,
            resolve_image_id: false,
        })
        .map_err(|e| e.0)?;

    if let Some(uid) = req.universe_id.filter(|&u| u > 0) {
        let _ = api.grant_universe_asset_permissions_report(uid, &[out.asset_id], None);
    }

    let cache_path = rustudio_core::assets::cache_path(AssetRef {
        id: out.asset_id,
        version: None,
    });
    if let Some(parent) = cache_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::write(&cache_path, &req.rbxm_bytes).is_ok() {
        rustudio_core::assets::forget_refusals();
        rustudio_core::assets::content_track(&format!("rbxassetid://{}", out.asset_id), 2);
    }
    Ok(out)
}

/// Loads the signed-in user's creator list (`Me` + groups) on a background worker.
pub fn spawn_load_creators(tx: Sender<PublishMsg>) {
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_futures::spawn_local(async move {
        let creators = match open_session() {
            Ok(session) => {
                let api = CloudApi::new(session, Endpoints::default(), None);
                fetch_creators_async(&api).await
            }
            Err(_) => vec![PublishCreator {
                group_id: None,
                label: "Me".to_string(),
            }],
        };
        let _ = tx.send(PublishMsg::CreatorsLoaded(creators));
    });
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(move || {
        let creators = match open_session() {
            Ok(session) => {
                let api = CloudApi::new(session, Endpoints::default(), None);
                fetch_creators_with(&api)
            }
            Err(_) => vec![PublishCreator {
                group_id: None,
                label: "Me".to_string(),
            }],
        };
        let _ = tx.send(PublishMsg::CreatorsLoaded(creators));
    });
}

/// Loads existing Roblox animations for `group_id` (`None` = signed-in user) on a background worker.
pub fn spawn_load_existing(group_id: Option<u64>, tx: Sender<PublishMsg>) {
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_futures::spawn_local(async move {
        let msg = match open_session() {
            Ok(session) => {
                let api = CloudApi::new(session, Endpoints::default(), None);
                match fetch_existing_animations_async(&api, group_id).await {
                    Ok(items) => PublishMsg::ExistingLoaded {
                        group_id,
                        items,
                        error: None,
                    },
                    Err(e) => PublishMsg::ExistingLoaded {
                        group_id,
                        items: Vec::new(),
                        error: Some(e),
                    },
                }
            }
            Err(e) => PublishMsg::ExistingLoaded {
                group_id,
                items: Vec::new(),
                error: Some(e),
            },
        };
        let _ = tx.send(msg);
    });
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(move || {
        let msg = match open_session() {
            Ok(session) => {
                let api = CloudApi::new(session, Endpoints::default(), None);
                match fetch_existing_animations_with(&api, group_id) {
                    Ok(items) => PublishMsg::ExistingLoaded {
                        group_id,
                        items,
                        error: None,
                    },
                    Err(e) => PublishMsg::ExistingLoaded {
                        group_id,
                        items: Vec::new(),
                        error: Some(e),
                    },
                }
            }
            Err(e) => PublishMsg::ExistingLoaded {
                group_id,
                items: Vec::new(),
                error: Some(e),
            },
        };
        let _ = tx.send(msg);
    });
}

/// Uploads or overwrites an animation on a background worker.
pub fn spawn_upload(req: PublishRequest, tx: Sender<PublishMsg>) {
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_futures::spawn_local(async move {
        let res = match open_session() {
            Ok(session) => {
                let api = CloudApi::new(session, Endpoints::default(), None);
                upload_animation_async(&api, &req).await
            }
            Err(e) => Err(e),
        };
        let _ = tx.send(PublishMsg::UploadFinished(res));
    });
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(move || {
        let res = open_session().and_then(|session| {
            let api = CloudApi::new(session, Endpoints::default(), None);
            upload_animation_with(&api, &req)
        });
        let _ = tx.send(PublishMsg::UploadFinished(res));
    });
}

/// Downloads raw animation asset bytes from Roblox (or local cache) on native.
#[cfg(not(target_arch = "wasm32"))]
pub fn download_animation_bytes(asset_id: u64) -> Result<Vec<u8>, String> {
    if asset_id == 0 {
        return Err("Enter a valid Roblox Animation ID.".into());
    }
    rustudio_core::assets::forget_refusals();
    rustudio_core::assets::public_cached(asset_id)
        .map(|b| (*b).clone())
        .map_err(|e| format_import_error(asset_id, e))
}

/// Downloads raw animation asset bytes from Roblox (or VFS cache) on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub async fn download_animation_bytes_async(asset_id: u64) -> Result<Vec<u8>, String> {
    if asset_id == 0 {
        return Err("Enter a valid Roblox Animation ID.".into());
    }
    if let Some(b) = rustudio_core::studio_vfs::read_rbx_asset(asset_id) {
        return Ok((*b).clone());
    }
    let res = match open_session() {
        Ok(session) => session
            .download_asset_or_public_async(asset_id, None)
            .await
            .map_err(|e| e.0),
        Err(e) => Err(e),
    };
    res.map_err(|e| format_import_error(asset_id, e))
}

fn format_import_error(asset_id: u64, raw: String) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("403") || lower.contains("not authorized") || lower.contains("forbidden") {
        format!(
            "Roblox denied access to animation {asset_id} (HTTP 403). \
             Only public animations or animations owned by your signed-in account/group can be imported."
        )
    } else if lower.contains("404") || lower.contains("not found") {
        format!("Animation {asset_id} was not found on Roblox.")
    } else {
        format!("Could not import animation {asset_id}: {raw}")
    }
}

/// Downloads an animation asset from Roblox on a background worker.
pub fn spawn_import_from_roblox(asset_id: u64, tx: Sender<PublishMsg>) {
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_futures::spawn_local(async move {
        let result = download_animation_bytes_async(asset_id).await;
        let _ = tx.send(PublishMsg::ImportFinished { asset_id, result });
    });
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(move || {
        let result = download_animation_bytes(asset_id);
        let _ = tx.send(PublishMsg::ImportFinished { asset_id, result });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustudio_account::mock::{MockReply, MockServer};
    use rustudio_account::{Cookie, Profile};
    use std::sync::{Arc, Mutex};

    fn mock_api(server: &MockServer) -> CloudApi {
        let session = Session::unchecked(
            Cookie::new("mock-session-not-a-real-cookie").unwrap(),
            Profile {
                id: 77,
                name: "animator".into(),
                display_name: "Animator".into(),
            },
        );
        CloudApi::new(session, Endpoints::mock(&server.base), None)
    }

    #[test]
    fn parse_animation_asset_id_accepts_numbers_uris_and_urls() {
        assert_eq!(parse_animation_asset_id("123456"), Some(123456));
        assert_eq!(parse_animation_asset_id("  rbxassetid://987654  "), Some(987654));
        assert_eq!(
            parse_animation_asset_id("https://create.roblox.com/store/asset/555111/Walk"),
            Some(555111)
        );
        assert_eq!(
            parse_animation_asset_id("https://www.roblox.com/library/444222/Idle"),
            Some(444222)
        );
        assert_eq!(
            parse_animation_asset_id("http://www.roblox.com/asset/?id=333000"),
            Some(333000)
        );
        assert_eq!(parse_animation_asset_id("0"), None);
        assert_eq!(parse_animation_asset_id(""), None);
        assert_eq!(parse_animation_asset_id("not-an-id"), None);
    }

    #[test]
    fn upload_animation_creates_new_and_overwrites_existing_and_caches_bytes() {
        let seen: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_ref = seen.clone();
        let server = MockServer::start(Arc::new(move |r| {
            if r.header("x-csrf-token") != Some("anim-csrf") {
                return MockReply::json(403, "{}").with_header("x-csrf-token", "anim-csrf");
            }
            let body = String::from_utf8_lossy(&r.body).into_owned();
            seen_ref
                .lock()
                .unwrap()
                .push((r.method.clone(), r.path.clone(), body));
            match (r.method.as_str(), r.path.as_str()) {
                ("POST", "/apis/assets/user-auth/v1/assets") => MockReply::json(
                    200,
                    r#"{"done":true,"response":{"assetId":"99110011","revisionId":"1"}}"#,
                ),
                ("PATCH", "/apis/assets/user-auth/v1/assets/99110011") => MockReply::json(
                    200,
                    r#"{"done":true,"response":{"assetId":"99110011","revisionId":"2"}}"#,
                ),
                ("PATCH", "/apis/asset-permissions-api/v1/assets/permissions") => {
                    MockReply::json(200, r#"{"results":[]}"#)
                }
                _ => MockReply::json(404, "{}"),
            }
        }))
        .unwrap();

        let api = mock_api(&server);
        let bytes = b"<roblox!fake-animation-rbxm".to_vec();
        let created = upload_animation_with(
            &api,
            &PublishRequest {
                title: "Zombie Walk".into(),
                description: "Walk loop".into(),
                group_id: Some(888),
                overwrite_asset_id: None,
                universe_id: Some(7809475319),
                rbxm_bytes: bytes.clone(),
            },
        )
        .unwrap();
        assert_eq!(created.asset_id, 99110011);
        assert_eq!(created.revision_id, Some(1));

        // Verify local cache write-through.
        let cached = std::fs::read(rustudio_core::assets::cache_path(AssetRef {
            id: 99110011,
            version: None,
        }))
        .unwrap();
        assert_eq!(cached, bytes);

        let updated = upload_animation_with(
            &api,
            &PublishRequest {
                title: "Zombie Walk v2".into(),
                description: "Faster".into(),
                group_id: None,
                overwrite_asset_id: Some(99110011),
                universe_id: None,
                rbxm_bytes: bytes,
            },
        )
        .unwrap();
        assert_eq!(updated.asset_id, 99110011);
        assert_eq!(updated.revision_id, Some(2));

        let reqs = seen.lock().unwrap();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0].0, "POST");
        assert!(reqs[0].2.contains(r#""assetType":"Animation""#));
        assert!(reqs[0].2.contains(r#""groupId":"888""#));
        assert!(reqs[0].2.contains("model/x-rbxm"));
        assert_eq!(reqs[1].0, "PATCH");
        assert_eq!(reqs[1].1, "/apis/asset-permissions-api/v1/assets/permissions");
        assert!(reqs[1].2.contains("7809475319"));
        assert!(reqs[1].2.contains("99110011"));
        assert_eq!(reqs[2].0, "PATCH");
        assert_eq!(reqs[2].1, "/apis/assets/user-auth/v1/assets/99110011");
    }

    #[test]
    fn fetch_creators_and_existing_animations_parses_user_and_group_lists() {
        let server = MockServer::start(Arc::new(|r| match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/groups/v2/users/77/groups/roles") => MockReply::json(
                200,
                r#"{"data":[{"group":{"id":500,"name":"Zeta Studio"},"role":{"name":"Owner"}},{"group":{"id":100,"name":"Alpha Games"},"role":{"name":"Dev"}}]}"#,
            ),
            ("GET", "/apis/toolbox-service/v1/creations/user/77/Animation?limit=50") => MockReply::json(
                200,
                r#"{"data":[{"id":1001,"name":"Idle"},{"id":1002}]}"#,
            ),
            ("GET", "/develop/v1/assets?assetIds=1002") => MockReply::json(
                200,
                r#"{"data":[{"id":1002,"name":"Run"}]}"#,
            ),
            ("GET", "/apis/toolbox-service/v1/creations/group/100/Animation?limit=50") => MockReply::json(
                200,
                r#"{"data":[{"id":2001,"name":"GroupAttack"}]}"#,
            ),
            _ => MockReply::json(404, "{}"),
        }))
        .unwrap();

        let api = mock_api(&server);
        let creators = fetch_creators_with(&api);
        assert_eq!(creators.len(), 3);
        assert_eq!(creators[0].group_id, None);
        assert_eq!(creators[0].label, "Me (animator)");
        assert_eq!(creators[1].group_id, Some(100));
        assert_eq!(creators[1].label, "Alpha Games");
        assert_eq!(creators[2].group_id, Some(500));
        assert_eq!(creators[2].label, "Zeta Studio");

        let mine = fetch_existing_animations_with(&api, None).unwrap();
        assert_eq!(
            mine,
            vec![
                ExistingAnimation { id: 1001, name: "Idle".into() },
                ExistingAnimation { id: 1002, name: "Run".into() },
            ]
        );

        let group_anims = fetch_existing_animations_with(&api, Some(100)).unwrap();
        assert_eq!(
            group_anims,
            vec![ExistingAnimation { id: 2001, name: "GroupAttack".into() }]
        );
    }
}
