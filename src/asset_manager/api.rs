//! Web API helpers for the Asset Manager: universe places, user/group
//! inventories and creations, single-asset lookup, and file upload.

use std::borrow::Cow;
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;

use rustc_hash::FxHashSet;
use rustudio_account::cloud::{AssetUploadRequest, CloudApi, CloudPlace, Endpoints, UploadedAsset};
use rustudio_account::session::Session;

#[cfg(not(target_arch = "wasm32"))]
const INVENTORY_CONCURRENCY: usize = 4;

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
pub fn create_place(session: &Session, universe_id: u64, name: &str) -> Result<(u64, Option<String>), String> {
    let api = CloudApi { session: session.downloader(), ep: Endpoints::default() };
    api.create_place(universe_id, name).map_err(|e| e.0)
}

/// Creates a new sub-place inside `universe_id` and sets its name (browser async).
#[cfg(target_arch = "wasm32")]
pub async fn create_place_async(session: &Session, universe_id: u64, name: &str) -> Result<(u64, Option<String>), String> {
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
/// the core Asset Manager asset kinds in parallel (up to 4 concurrent requests).
#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_inventory_first_page(
    h: &dyn Http,
    group_id: Option<u64>,
    cancel: &AtomicBool,
) -> (Vec<AssetEntry>, HashMap<(AssetKind, bool), Option<String>>, Option<Failure>) {
    let mut tasks = Vec::new();
    for &kind in &AssetKind::INVENTORY_KINDS {
        let Some(tb_kind) = kind.to_toolbox_kind() else { continue };
        for is_creation in [true, false] {
            tasks.push((tasks.len(), kind, tb_kind, is_creation));
        }
    }
    let total = tasks.len();
    let queue = Mutex::new(VecDeque::from(tasks));
    let results: Mutex<Vec<Option<Result<crate::toolbox::model::Page, Failure>>>> =
        Mutex::new((0..total).map(|_| None).collect());
    let signed_out = AtomicBool::new(false);
    let workers = INVENTORY_CONCURRENCY.min(total.max(1));

    std::thread::scope(|s| {
        for _ in 0..workers {
            let queue = &queue;
            let results = &results;
            let signed_out = &signed_out;
            s.spawn(move || {
                let stop = || cancel.load(Ordering::Relaxed) || signed_out.load(Ordering::Relaxed);
                loop {
                    if stop() {
                        break;
                    }
                    let task = queue.lock().ok().and_then(|mut q| q.pop_front());
                    let Some((slot, _kind, tb_kind, is_creation)) = task else { break };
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
                    let res = tb_api::fetch_page(h, &req, None, &stop);
                    if matches!(res, Err(Failure::SignedOut)) {
                        signed_out.store(true, Ordering::Relaxed);
                    }
                    if let Ok(mut guard) = results.lock() {
                        guard[slot] = Some(res);
                    }
                }
            });
        }
    });

    let mut items = Vec::new();
    let mut seen = FxHashSet::default();
    let mut cursors = HashMap::new();
    let mut first_err: Option<Failure> = None;

    let mut slot = 0usize;
    let mut settled = results.into_inner().unwrap_or_default();
    for &kind in &AssetKind::INVENTORY_KINDS {
        if kind.to_toolbox_kind().is_none() {
            continue;
        }
        for is_creation in [true, false] {
            let res = settled.get_mut(slot).and_then(Option::take);
            slot += 1;
            match res {
                Some(Ok(page)) => {
                    cursors.insert((kind, is_creation), page.next);
                    for a in &page.assets {
                        if seen.insert(a.id) {
                            items.push(AssetEntry::from_toolbox_asset(a, kind, is_creation));
                        }
                    }
                }
                Some(Err(Failure::SignedOut)) => return (items, cursors, Some(Failure::SignedOut)),
                Some(Err(Failure::Cancelled)) => {
                    if signed_out.load(Ordering::Relaxed) {
                        return (items, cursors, Some(Failure::SignedOut));
                    }
                    if cancel.load(Ordering::Relaxed) {
                        return (items, cursors, Some(Failure::Cancelled));
                    }
                }
                Some(Err(e)) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
                None => {}
            }
        }
    }

    if signed_out.load(Ordering::Relaxed) {
        return (items, cursors, Some(Failure::SignedOut));
    }
    if cancel.load(Ordering::Relaxed) {
        return (items, cursors, Some(Failure::Cancelled));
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
    let mut seen = FxHashSet::default();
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
    cancel: &AtomicBool,
) -> (Vec<AssetEntry>, HashMap<(AssetKind, bool), Option<String>>, Option<Failure>) {
    let mut tasks = Vec::new();
    for (&(kind, is_creation), cursor) in prev_cursors {
        let Some(cur) = cursor.as_deref() else { continue };
        let Some(tb_kind) = kind.to_toolbox_kind() else { continue };
        tasks.push((tasks.len(), kind, tb_kind, is_creation, cur.to_string()));
    }
    let total = tasks.len();
    let queue = Mutex::new(VecDeque::from(tasks));
    let results: Mutex<Vec<Option<(AssetKind, bool, Result<crate::toolbox::model::Page, Failure>)>>> =
        Mutex::new((0..total).map(|_| None).collect());
    let workers = INVENTORY_CONCURRENCY.min(total.max(1));

    if total > 0 {
        std::thread::scope(|s| {
            for _ in 0..workers {
                let queue = &queue;
                let results = &results;
                s.spawn(move || {
                    let stop = || cancel.load(Ordering::Relaxed);
                    loop {
                        if stop() {
                            break;
                        }
                        let task = queue.lock().ok().and_then(|mut q| q.pop_front());
                        let Some((slot, kind, tb_kind, is_creation, cur)) = task else { break };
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
                        let res = tb_api::fetch_page(h, &req, Some(&cur), &stop);
                        if let Ok(mut guard) = results.lock() {
                            guard[slot] = Some((kind, is_creation, res));
                        }
                    }
                });
            }
        });
    }

    let mut items = Vec::new();
    let mut seen = FxHashSet::default();
    let mut next_cursors = prev_cursors.clone();
    let mut first_err = None;

    for entry in results.into_inner().unwrap_or_default().into_iter().flatten() {
        let (kind, is_creation, res) = entry;
        match res {
            Ok(page) => {
                next_cursors.insert((kind, is_creation), page.next);
                for a in &page.assets {
                    if seen.insert(a.id) {
                        items.push(AssetEntry::from_toolbox_asset(a, kind, is_creation));
                    }
                }
            }
            Err(Failure::Cancelled) => return (items, next_cursors, Some(Failure::Cancelled)),
            Err(e) => {
                next_cursors.insert((kind, is_creation), None);
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }

    if cancel.load(Ordering::Relaxed) {
        return (items, next_cursors, Some(Failure::Cancelled));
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
    let mut seen = FxHashSet::default();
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
        // The GLB importer returns the Model ID, not its child mesh ID.
        "obj" => Some(("Model", AssetKind::Model, "model/obj")),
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
    let mut seen_ids = FxHashSet::default();
    let mut seen_packs = FxHashSet::default();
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
                if seen_ids.insert(a.id) {
                    ids.push(a.id);
                }
                if matches!(k.as_str(), "TexturePack" | "TexturePackContent")
                    && seen_packs.insert(a.id)
                {
                    packs.push(a.id);
                }
            }
        }
    }
    (ids, packs)
}

/// Keep the original file available for local insertion and retries. Only the
/// upload payload changes when Roblox requires a different format.
struct ImportUpload<'a> {
    item: &'a ImportItem,
    filename: String,
    mime: &'static str,
    bytes: Cow<'a, [u8]>,
}

impl<'a> ImportUpload<'a> {
    fn prepare(item: &'a ImportItem) -> Result<Self, String> {
        if item.mime == "application/zip" {
            return Err("ZIP archives can be inserted locally; upload individual assets or a .glb to Roblox.".into());
        }
        let bytes = match item.bytes.as_deref() {
            Some(bytes) => Cow::Borrowed(bytes),
            #[cfg(not(target_arch = "wasm32"))]
            None => Cow::Owned(std::fs::read(&item.path).map_err(|e| format!("Could not read file: {e}"))?),
            #[cfg(target_arch = "wasm32")]
            None => return Err("File bytes unavailable for browser upload".into()),
        };
        let filename = item.path.file_name().and_then(|s| s.to_str()).unwrap_or("asset");
        if item.mime == "model/obj" {
            if item.asset_type != "Model" {
                return Err("OBJ files can only be uploaded as Models.".into());
            }
            // Roblox rejects raw OBJ. Use the same axis and scale conversion
            // as Local Assets, without reading or uploading sibling files.
            let mesh = rustudio_core::mesh::parse_obj(&bytes)?;
            let glb = crate::mesh_export::local_mesh_pack_glb(&[(&item.display_name, &mesh)])?;
            return Ok(Self {
                item,
                filename: Path::new(filename).with_extension("glb").to_string_lossy().into_owned(),
                mime: "model/gltf-binary",
                bytes: Cow::Owned(glb),
            });
        }
        Ok(Self { item, filename: filename.to_owned(), mime: item.mime, bytes })
    }

    fn request(
        &self,
        group_id: Option<u64>,
        asset_id: Option<u64>,
        expected_price: Option<u64>,
        resolve_image_id: bool,
    ) -> AssetUploadRequest<'_> {
        AssetUploadRequest {
            asset_type: self.item.asset_type,
            display_name: &self.item.display_name,
            description: &self.item.description,
            group_id,
            asset_id,
            expected_price,
            filename: &self.filename,
            mime: self.mime,
            bytes: &self.bytes,
            resolve_image_id,
        }
    }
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
    let upload = ImportUpload::prepare(item)?;
    let request = upload.request(group_id, asset_id, expected_price, resolve_image_id);
    let api = CloudApi { session: session.downloader(), ep: Endpoints::default() };
    api.upload_asset_ex(&request).map_err(|e| e.0)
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
    let upload = ImportUpload::prepare(item)?;
    let request = upload.request(group_id, asset_id, expected_price, resolve_image_id);
    let api = CloudApi::new(session.downloader(), Endpoints::default(), None);
    api.upload_asset_ex_async(&request).await.map_err(|e| e.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::{types::ContentId, InstanceBuilder, WeakDom};

    const OBJ: &[u8] = b"v 0 0 0 1 0 0\nv 2 0 0\nv 0 3 0\nvt 0.25 0.75\nf 1/1 2/1 3/1\n";

    #[test]
    fn obj_upload_converts_in_memory_geometry_and_preserves_source() {
        use rustudio_core::asset_import::{import_local_bytes, TargetKind};

        let mut item = classify_import_bytes("prop.v1.OBJ", OBJ.to_vec()).unwrap();
        item.display_name = "Triangle".into();
        item.description = "Test model".into();
        let upload = ImportUpload::prepare(&item).unwrap();
        let req = upload.request(None, Some(42), Some(0), false);
        assert_eq!(item.kind, AssetKind::Model);
        assert_eq!(req.asset_type, "Model");
        assert_eq!(req.display_name, "Triangle");
        assert_eq!(req.description, "Test model");
        assert_eq!(req.asset_id, Some(42));
        assert_eq!(req.expected_price, Some(0));
        assert_eq!(req.filename, "prop.v1.glb");
        assert_eq!(req.mime, "model/gltf-binary");
        assert_eq!(&req.bytes[..4], b"glTF");
        let len = u32::from_le_bytes(req.bytes[12..16].try_into().unwrap()) as usize;
        let json: serde_json::Value = serde_json::from_slice(&req.bytes[20..20 + len]).unwrap();
        assert_eq!(json["nodes"][0]["name"], "Triangle");
        let attrs = &json["meshes"][0]["primitives"][0]["attributes"];
        for key in ["POSITION", "NORMAL", "TEXCOORD_0", "COLOR_0"] {
            assert!(attrs[key].is_number(), "missing {key}");
        }
        let dom = import_local_bytes(req.filename, req.bytes, None, TargetKind::Workspace).unwrap();
        assert_eq!(dom.descendants().filter(|i| i.class == "MeshPart").count(), 1);
        assert_eq!(item.bytes.as_deref(), Some(OBJ));
    }

    #[test]
    fn obj_upload_rejects_invalid_faces_before_network_and_leaves_other_formats_alone() {
        let bad = classify_import_bytes("broken.obj", b"v 0 0 0\nf 1 2 3".to_vec()).unwrap();
        assert!(matches!(ImportUpload::prepare(&bad), Err(e) if e.contains("obj line 2")));
        let png = classify_import_bytes("icon.png", vec![1, 2, 3]).unwrap();
        let upload = ImportUpload::prepare(&png).unwrap();
        assert!(matches!(upload.bytes, Cow::Borrowed(_)));
        assert_eq!(upload.filename, "icon.png");
        assert_eq!(upload.mime, "image/png");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn obj_upload_from_disk_sends_glb_multipart_to_cloud() {
        use rustudio_account::{mock::{MockReply, MockServer}, Cookie, Profile};

        let path = std::env::temp_dir().join(format!("rustudio-upload-{}.obj", std::process::id()));
        std::fs::write(&path, OBJ).unwrap();
        let item = classify_import_file(&path).unwrap();
        let upload = ImportUpload::prepare(&item);
        std::fs::remove_file(&path).unwrap();
        let upload = upload.unwrap();
        let server = MockServer::start(std::sync::Arc::new(|_| {
            MockReply::json(200, r#"{"done":true,"response":{"assetId":"800"}}"#)
        })).unwrap();
        let session = Session::unchecked(
            Cookie::new("mock-obj").unwrap(),
            Profile { id: 17, name: "demo".into(), display_name: "Demo".into() },
        );
        let api = CloudApi::new(session, Endpoints::mock(&server.base), None);
        let result = api.upload_asset_ex(&upload.request(Some(77), None, None, false)).unwrap();
        assert_eq!(result.asset_id, 800);
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        let body = String::from_utf8_lossy(&requests[0].body);
        assert!(body.contains(".glb\"\r\nContent-Type: model/gltf-binary\r\n\r\nglTF"));
        assert!(!body.contains("model/obj"));
    }

    #[test]
    fn extract_dom_asset_ids_deduplicates_linearly() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        for i in 0..20_000 {
            let id = (i % 500) + 1;
            let mut b = InstanceBuilder::new("SurfaceAppearance")
                .with_property("ColorMap", ContentId::from(format!("rbxassetid://{id}")));
            if i % 10 == 0 {
                b = b.with_property("TexturePack", ContentId::from(format!("rbxassetid://{}", 100_000 + ((i / 10) % 50))));
            }
            dom.insert(root, b);
        }
        let (ids, packs) = extract_dom_asset_ids(&dom);
        assert_eq!(ids.len(), 550);
        assert_eq!(packs.len(), 50);
    }
}
