//! Web API helpers for the Asset Manager: universe places, user/group
//! inventories and creations, single-asset lookup, and file upload.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rustudio_account::cloud::{AssetUploadRequest, CloudApi, CloudPlace, Endpoints, UploadedAsset};
use rustudio_account::session::Session;

use super::{AssetEntry, AssetKind, ImportItem, ImportStatus};
#[cfg(not(target_arch = "wasm32"))]
use crate::toolbox::api::{self as tb_api, Failure, Filters, Http, ListReq, Source};
#[cfg(target_arch = "wasm32")]
use crate::toolbox::api::{self as tb_api, Failure, Filters, ListReq, Source, WebHttp};

/// Fetches all places belonging to `universe_id`, plus the universe's true
/// `rootPlaceId` (Start Place) when `known_root` is not yet known.
#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_places(
    session: &Session,
    universe_id: u64,
    known_root: Option<u64>,
) -> Result<(Vec<CloudPlace>, Option<u64>), String> {
    let api = CloudApi { session: session.downloader(), ep: Endpoints::default() };
    let places = api.places(universe_id).map_err(|e| e.0)?;
    let root = known_root.or_else(|| api.universe_root_place_id(universe_id).ok().flatten());
    Ok((places, root))
}

/// Fetches all places belonging to `universe_id` (browser async), plus the
/// universe's true `rootPlaceId` (Start Place) when `known_root` is not yet known.
#[cfg(target_arch = "wasm32")]
pub async fn fetch_places_async(
    session: &Session,
    universe_id: u64,
    known_root: Option<u64>,
) -> Result<(Vec<CloudPlace>, Option<u64>), String> {
    let api = CloudApi::new(session.downloader(), Endpoints::default(), None);
    let places = api.places_async(universe_id).await.map_err(|e| e.0)?;
    let root = match known_root {
        Some(id) => Some(id),
        None => api.universe_root_place_id_async(universe_id).await.ok().flatten(),
    };
    Ok((places, root))
}

/// Creates a new sub-place inside `universe_id` and sets its name.
#[cfg(not(target_arch = "wasm32"))]
pub fn create_place(session: &Session, universe_id: u64, name: &str) -> Result<u64, String> {
    let api = CloudApi { session: session.downloader(), ep: Endpoints::default() };
    api.create_place(universe_id, name).map_err(|e| e.0)
}

/// Creates a new sub-place inside `universe_id` and sets its name (browser async).
#[cfg(target_arch = "wasm32")]
pub async fn create_place_async(session: &Session, universe_id: u64, name: &str) -> Result<u64, String> {
    let api = CloudApi::new(session.downloader(), Endpoints::default(), None);
    api.create_place_async(universe_id, name).await.map_err(|e| e.0)
}

/// Renames an existing place.
#[cfg(not(target_arch = "wasm32"))]
pub fn rename_place(session: &Session, place_id: u64, name: &str) -> Result<(), String> {
    let api = CloudApi { session: session.downloader(), ep: Endpoints::default() };
    api.rename_place(place_id, name).map_err(|e| e.0)
}

/// Renames an existing place (browser async).
#[cfg(target_arch = "wasm32")]
pub async fn rename_place_async(session: &Session, place_id: u64, name: &str) -> Result<(), String> {
    let api = CloudApi::new(session.downloader(), Endpoints::default(), None);
    api.rename_place_async(place_id, name).await.map_err(|e| e.0)
}

/// Fetches the first page of a user's or group's creations + inventory across
/// the core Asset Manager asset kinds.
#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_inventory_first_page(
    h: &dyn Http,
    group_id: Option<u64>,
    cancel: &dyn Fn() -> bool,
) -> (Vec<AssetEntry>, HashMap<(AssetKind, bool), Option<String>>, Option<Failure>) {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let mut cursors = HashMap::new();
    let mut first_err: Option<Failure> = None;

    for &kind in &AssetKind::INVENTORY_KINDS {
        let Some(tb_kind) = kind.to_toolbox_kind() else { continue };
        for is_creation in [true, false] {
            if cancel() {
                return (items, cursors, Some(Failure::Cancelled));
            }
            let source = if is_creation {
                Source::Creations { group: group_id }
            } else {
                Source::Inventory { group: group_id }
            };
            let req = ListReq {
                source,
                kind: tb_kind,
                query: String::new(),
                category_path: None,
                sub_type: None,
                filters: Filters::default(),
            };
            match tb_api::fetch_page(h, &req, None, cancel) {
                Ok(page) => {
                    cursors.insert((kind, is_creation), page.next);
                    for a in &page.assets {
                        if seen.insert(a.id) {
                            items.push(AssetEntry::from_toolbox_asset(a, kind, is_creation));
                        }
                    }
                }
                Err(Failure::SignedOut) => return (items, cursors, Some(Failure::SignedOut)),
                Err(Failure::Cancelled) => return (items, cursors, Some(Failure::Cancelled)),
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
    }

    let err = if items.is_empty() { first_err } else { None };
    (items, cursors, err)
}

/// Fetches the first page of a user's or group's creations + inventory (browser async).
#[cfg(target_arch = "wasm32")]
pub async fn fetch_inventory_first_page_async(
    h: &WebHttp,
    group_id: Option<u64>,
    cancel: &std::sync::atomic::AtomicBool,
) -> (Vec<AssetEntry>, HashMap<(AssetKind, bool), Option<String>>, Option<Failure>) {
    use std::sync::atomic::Ordering;
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let mut cursors = HashMap::new();
    let mut first_err: Option<Failure> = None;

    for &kind in &AssetKind::INVENTORY_KINDS {
        let Some(tb_kind) = kind.to_toolbox_kind() else { continue };
        for is_creation in [true, false] {
            if cancel.load(Ordering::Relaxed) {
                return (items, cursors, Some(Failure::Cancelled));
            }
            let source = if is_creation {
                Source::Creations { group: group_id }
            } else {
                Source::Inventory { group: group_id }
            };
            let req = ListReq {
                source,
                kind: tb_kind,
                query: String::new(),
                category_path: None,
                sub_type: None,
                filters: Filters::default(),
            };
            match tb_api::fetch_page_async(h, &req, None, cancel).await {
                Ok(page) => {
                    cursors.insert((kind, is_creation), page.next);
                    for a in &page.assets {
                        if seen.insert(a.id) {
                            items.push(AssetEntry::from_toolbox_asset(a, kind, is_creation));
                        }
                    }
                }
                Err(Failure::SignedOut) => return (items, cursors, Some(Failure::SignedOut)),
                Err(Failure::Cancelled) => return (items, cursors, Some(Failure::Cancelled)),
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
    }

    let err = if items.is_empty() { first_err } else { None };
    (items, cursors, err)
}

/// Fetches the next page for any `(kind, is_creation)` pair that still has a cursor.
#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_inventory_next_page(
    h: &dyn Http,
    group_id: Option<u64>,
    prev_cursors: &HashMap<(AssetKind, bool), Option<String>>,
    cancel: &dyn Fn() -> bool,
) -> (Vec<AssetEntry>, HashMap<(AssetKind, bool), Option<String>>, Option<Failure>) {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let mut next_cursors = prev_cursors.clone();
    let mut first_err = None;

    for (&(kind, is_creation), cursor) in prev_cursors {
        let Some(cur) = cursor.as_deref() else { continue };
        let Some(tb_kind) = kind.to_toolbox_kind() else { continue };
        if cancel() {
            return (items, next_cursors, Some(Failure::Cancelled));
        }
        let source = if is_creation {
            Source::Creations { group: group_id }
        } else {
            Source::Inventory { group: group_id }
        };
        let req = ListReq {
            source,
            kind: tb_kind,
            query: String::new(),
            category_path: None,
            sub_type: None,
            filters: Filters::default(),
        };
        match tb_api::fetch_page(h, &req, Some(cur), cancel) {
            Ok(page) => {
                next_cursors.insert((kind, is_creation), page.next);
                for a in &page.assets {
                    if seen.insert(a.id) {
                        items.push(AssetEntry::from_toolbox_asset(a, kind, is_creation));
                    }
                }
            }
            Err(e) => {
                next_cursors.insert((kind, is_creation), None);
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }

    let err = if items.is_empty() { first_err } else { None };
    (items, next_cursors, err)
}

/// Fetches the next page for any `(kind, is_creation)` pair that still has a cursor (browser async).
#[cfg(target_arch = "wasm32")]
pub async fn fetch_inventory_next_page_async(
    h: &WebHttp,
    group_id: Option<u64>,
    prev_cursors: &HashMap<(AssetKind, bool), Option<String>>,
    cancel: &std::sync::atomic::AtomicBool,
) -> (Vec<AssetEntry>, HashMap<(AssetKind, bool), Option<String>>, Option<Failure>) {
    use std::sync::atomic::Ordering;
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let mut next_cursors = prev_cursors.clone();
    let mut first_err = None;

    for (&(kind, is_creation), cursor) in prev_cursors {
        let Some(cur) = cursor.as_deref() else { continue };
        let Some(tb_kind) = kind.to_toolbox_kind() else { continue };
        if cancel.load(Ordering::Relaxed) {
            return (items, next_cursors, Some(Failure::Cancelled));
        }
        let source = if is_creation {
            Source::Creations { group: group_id }
        } else {
            Source::Inventory { group: group_id }
        };
        let req = ListReq {
            source,
            kind: tb_kind,
            query: String::new(),
            category_path: None,
            sub_type: None,
            filters: Filters::default(),
        };
        match tb_api::fetch_page_async(h, &req, Some(cur), cancel).await {
            Ok(page) => {
                next_cursors.insert((kind, is_creation), page.next);
                for a in &page.assets {
                    if seen.insert(a.id) {
                        items.push(AssetEntry::from_toolbox_asset(a, kind, is_creation));
                    }
                }
            }
            Err(e) => {
                next_cursors.insert((kind, is_creation), None);
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }

    let err = if items.is_empty() { first_err } else { None };
    (items, next_cursors, err)
}

/// Looks up a single asset by numeric ID.
#[cfg(not(target_arch = "wasm32"))]
pub fn lookup_asset(h: &dyn Http, id: u64) -> Result<Option<AssetEntry>, Failure> {
    let list = tb_api::fetch_details(h, &[id], &|| false)?;
    Ok(list.into_iter().next().map(|a| {
        let kind = AssetKind::from_type_id(a.type_id);
        AssetEntry::from_toolbox_asset(&a, kind, false)
    }))
}

/// Looks up a single asset by numeric ID (browser async).
#[cfg(target_arch = "wasm32")]
pub async fn lookup_asset_async(h: &WebHttp, id: u64) -> Result<Option<AssetEntry>, Failure> {
    let never = std::sync::atomic::AtomicBool::new(false);
    let list = tb_api::fetch_details_async(h, &[id], &never).await?;
    Ok(list.into_iter().next().map(|a| {
        let kind = AssetKind::from_type_id(a.type_id);
        AssetEntry::from_toolbox_asset(&a, kind, false)
    }))
}

fn classify_extension(ext: &str) -> Option<(&'static str, AssetKind, &'static str)> {
    match ext {
        "png" => Some(("Decal", AssetKind::Image, "image/png")),
        "jpg" | "jpeg" => Some(("Decal", AssetKind::Image, "image/jpeg")),
        "bmp" => Some(("Decal", AssetKind::Image, "image/bmp")),
        "tga" => Some(("Decal", AssetKind::Image, "image/tga")),
        "mp3" => Some(("Audio", AssetKind::Audio, "audio/mpeg")),
        "ogg" => Some(("Audio", AssetKind::Audio, "audio/ogg")),
        "wav" => Some(("Audio", AssetKind::Audio, "audio/wav")),
        "flac" => Some(("Audio", AssetKind::Audio, "audio/flac")),
        "rbxm" | "rbxmx" => Some(("Model", AssetKind::Model, "model/x-rbxm")),
        "fbx" => Some(("Model", AssetKind::MeshPart, "model/fbx")),
        "obj" => Some(("Model", AssetKind::MeshPart, "model/obj")),
        "gltf" => Some(("Model", AssetKind::MeshPart, "model/gltf+json")),
        "glb" => Some(("Model", AssetKind::MeshPart, "model/gltf-binary")),
        "zip" => Some(("Model", AssetKind::Model, "application/zip")),
        _ => None,
    }
}

/// Inspects a local file path and prepares an `ImportItem` with Roblox asset
/// type and MIME type.
pub fn classify_import_file(path: &Path) -> Option<ImportItem> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let (asset_type, kind, mime) = classify_extension(&ext)?;
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Asset")
        .to_string();
    #[cfg(not(target_arch = "wasm32"))]
    let size_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    #[cfg(target_arch = "wasm32")]
    let size_bytes = 0;
    Some(ImportItem {
        path: path.to_path_buf(),
        bytes: None,
        display_name: stem,
        description: String::new(),
        asset_type,
        kind,
        mime,
        size_bytes,
        status: ImportStatus::Pending,
        missing_companions: Vec::new(),
    })
}

/// Classifies an in-memory file (e.g. from a browser multi-file picker) into an
/// `ImportItem` carrying its raw bytes.
pub fn classify_import_bytes(filename: &str, bytes: Vec<u8>) -> Option<ImportItem> {
    let path = PathBuf::from(filename);
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let (asset_type, kind, mime) = classify_extension(&ext)?;
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Asset")
        .to_string();
    let size_bytes = bytes.len() as u64;
    Some(ImportItem {
        path,
        bytes: Some(bytes),
        display_name: stem,
        description: String::new(),
        asset_type,
        kind,
        mime,
        size_bytes,
        status: ImportStatus::Pending,
        missing_companions: Vec::new(),
    })
}

/// Extracts all non-zero cloud asset IDs (and specifically `TexturePack` IDs)
/// referenced anywhere in `dom`.
pub fn extract_dom_asset_ids(dom: &rbx_dom_weak::WeakDom) -> (Vec<u64>, Vec<u64>) {
    use rbx_dom_weak::types::Variant;
    let mut ids = Vec::new();
    let mut packs = Vec::new();
    for inst in dom.descendants() {
        for (k, v) in &inst.properties {
            let uri = match v {
                Variant::ContentId(c) => Some(c.as_str()),
                Variant::Content(c) => c.as_uri(),
                Variant::String(s) => Some(s.as_str()),
                _ => None,
            };
            let Some(uri) = uri else { continue };
            let Some(a) = rustudio_core::assets::asset_ref(uri) else { continue };
            if a.id != 0 {
                if !ids.contains(&a.id) {
                    ids.push(a.id);
                }
                if matches!(k.as_str(), "TexturePack" | "TexturePackContent")
                    && !packs.contains(&a.id)
                {
                    packs.push(a.id);
                }
            }
        }
    }
    (ids, packs)
}

/// Upload an import item. Permission grants are separate, explicit operations.
#[cfg(not(target_arch = "wasm32"))]
pub fn upload_import_item(
    session: &Session, item: &ImportItem, group_id: Option<u64>,
) -> Result<u64, String> {
    Ok(upload_import_item_ex(session, item, group_id, None, None, false)?.asset_id)
}

/// Full asset upload / update (`PATCH` when `asset_id` is `Some`), returning
/// the confirmed asset ID, revision ID, and optional resolved Image ID for Decals.
#[cfg(not(target_arch = "wasm32"))]
pub fn upload_import_item_ex(
    session: &Session,
    item: &ImportItem,
    group_id: Option<u64>,
    asset_id: Option<u64>,
    expected_price: Option<u64>,
    resolve_image_id: bool,
) -> Result<UploadedAsset, String> {
    if item.mime == "application/zip" {
        return Err("ZIP archives can be inserted locally; upload individual assets or a .glb to Roblox.".into());
    }
    let owned;
    let bytes: &[u8] = if let Some(b) = &item.bytes {
        b.as_slice()
    } else {
        owned = std::fs::read(&item.path).map_err(|e| format!("Could not read file: {e}"))?;
        &owned
    };
    let filename = item
        .path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("asset");
    let api = CloudApi { session: session.downloader(), ep: Endpoints::default() };
    api.upload_asset_ex(&AssetUploadRequest {
        asset_type: item.asset_type,
        display_name: &item.display_name,
        description: &item.description,
        group_id,
        asset_id,
        expected_price,
        filename,
        mime: item.mime,
        bytes,
        resolve_image_id,
    })
    .map_err(|e| e.0)
}

/// Uploads one `ImportItem` from browser memory. Permission grants require a separate review.
#[cfg(target_arch = "wasm32")]
pub async fn upload_import_item_async(
    session: &Session, item: &ImportItem, group_id: Option<u64>,
) -> Result<u64, String> {
    Ok(upload_import_item_ex_async(session, item, group_id, None, None, false).await?.asset_id)
}

/// Full browser asset upload / update (`wasm32`).
#[cfg(target_arch = "wasm32")]
pub async fn upload_import_item_ex_async(
    session: &Session,
    item: &ImportItem,
    group_id: Option<u64>,
    asset_id: Option<u64>,
    expected_price: Option<u64>,
    resolve_image_id: bool,
) -> Result<UploadedAsset, String> {
    if item.mime == "application/zip" {
        return Err("ZIP archives can be inserted locally; upload individual assets or a .glb to Roblox.".into());
    }
    let bytes = item
        .bytes
        .as_deref()
        .ok_or_else(|| "File bytes unavailable for browser upload".to_string())?;
    let filename = item
        .path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("asset");
    let api = CloudApi::new(session.downloader(), Endpoints::default(), None);
    api.upload_asset_ex_async(&AssetUploadRequest {
        asset_type: item.asset_type,
        display_name: &item.display_name,
        description: &item.description,
        group_id,
        asset_id,
        expected_price,
        filename,
        mime: item.mime,
        bytes,
        resolve_image_id,
    })
    .await
    .map_err(|e| e.0)
}
