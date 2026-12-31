//! Inserting a Toolbox asset, as Studio's Toolbox does it (Toolbox_25017
//! Util/InsertAsset.lua, read as bytecode; NOTES.md):
//!
//! * the asset is downloaded and decoded off the UI thread (`prepare`,
//!   with stages for the progress line and a cancel flag);
//! * models, packages, meshes, decals, animations: the asset file's
//!   top-level instances. Sky / Atmosphere go to Lighting, a MaterialPack
//!   to MaterialService, a Tool / HopperBin asks Workspace or StarterPack,
//!   the rest goes to Workspace and is moved like `Model:MoveTo` to the
//!   insert point: the hit of the ray through the 3D view's centre
//!   (`getInsertPosition`, 2048 studs) or 64 studs in front of the camera,
//!   for a drag the hit under the mouse (snapped to the Move increment),
//!   raised until it overlaps nothing. A decal goes into the selected
//!   object (or Workspace); dropped on a part, into that part on the face
//!   under the mouse;
//! * audio: a Sound (SoundId, Name, SourceAssetId) in the first selected
//!   object or Workspace; video: a VideoFrame (Video, Size {1,0},{1,0})
//!   likewise; fonts: nothing is inserted (Studio's insertFont is empty);
//!   plugins: installed through the plugin store;
//! * one undo step named like Studio's waypoint ("After insert asset <id>"),
//!   the inserted objects selected, SourceAssetId set on them; a model with
//!   scripts asks first (`promptScriptWarningAndWait`) unless the account
//!   made it.

use glam::Vec3;
use rbx_dom_weak::types::{Ref, Variant, Vector3};
use rbx_dom_weak::WeakDom;

#[cfg(not(target_arch = "wasm32"))]
use super::api::{self, Failure, Http};
#[cfg(target_arch = "wasm32")]
use super::api::{self, Failure, WebHttp};
use super::categories::Kind;
use super::model::Asset;
use rustudio_core::math::Xform;

/// Where an insert goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Target {
    /// Click / Insert button / deep link: the view's insert point.
    Click,
    /// Dropped in the 3D view: the hit under the mouse (None: nothing under
    /// it, in front of the camera along the mouse ray), the part hit and its face.
    Drop { at: Option<Vec3>, ray_origin: Vec3, ray_dir: Vec3, part: Option<Ref>, face: Option<u32> },
    /// Dropped on an Explorer row: parented there.
    Parent(Ref),
}

/// A card dragged into the 3D view (edit mode). Studio inserts the asset as
/// the drag enters the view and hands the instances to the 3D view's dragger
/// while the button is still held: the active plugin's PluginMouse.DragEnter
/// when a plugin holds the mouse, else Studio's own Select / Move tools,
/// which are the same DraggerFramework (`DraggerToolComponent` connects
/// `mouse.DragEnter`). Its code, bundled in the corpus plugin Model Reflect
/// (stravant DraggerFramework 0.1.4): `DraggerToolModel:
/// _processToolboxInitiatedFreeformSelectionDrag` / `_processToolboxInitiatedFaceDrag`
/// "We didn't get an associated mouse down"; `DraggingParts` moves the
/// selection under the mouse each move from the bounding box centre
/// (`basisPoint = Vector3.new()`, "Just drag from the center of the
/// object") and on mouse up adds the waypoint "End Freeform Drag";
/// `DraggingFaceInstance` (one Decal / Texture) parents it to the part under
/// the mouse with Face = that surface and adds "Drag Face Instance"; "When
/// the user drags out of the 3D view, the face instance that was passed to
/// us will be removed".
#[derive(Debug, Clone, PartialEq)]
pub struct DragIn {
    pub id: u64,
    /// The insert job started on entering (None once applied or dropped).
    pub job: Option<u64>,
    /// What the insert made (DragEnter's instances), and its undo label.
    pub inserted: Vec<Ref>,
    pub label: String,
    /// The inserted roots and everything under them as inserted (what a
    /// drag-out takes back: `Document::retract_inserted`).
    pub made: Vec<Ref>,
    /// No plugin held the mouse on entering: rustudio's own dragger moves it.
    pub builtin: bool,
    /// The built-in dragger's live changes: property values before the drag
    /// (recorded as one step at the release).
    pub moved: Vec<(Ref, rbx_dom_weak::Ustr, Option<Variant>)>,
    /// Face drag: the Decal / Texture, its parent and Face as inserted.
    pub face: Option<(Ref, Ref, Option<Variant>)>,
    /// The pointer where the dragger last placed it.
    pub at: Option<[f32; 2]>,
    /// Most recent drop target over the 3D view (used if the user releases
    /// before the async download finishes so the asset lands at the release
    /// point rather than the edge where the cursor first entered the view).
    pub last_target: Option<Target>,
}

/// What the worker made ready.
pub enum Prepared {
    Model { dom: WeakDom, scripts: usize },
    Sound,
    Video,
    Font,
    Plugin,
}

pub struct Ready {
    pub job: u64,
    pub asset: Asset,
    pub kind: Kind,
    pub target: Target,
    pub prepared: Prepared,
}

/// Progress stages shown on the insert line.
pub const STAGES: [&str; 4] = ["Getting details…", "Downloading…", "Reading the model…", "Placing…"];

fn classify_delivery_error(v: &serde_json::Value) -> (bool, Failure) {
    let msg = v.pointer("/errors/0/message").and_then(|m| m.as_str()).unwrap_or("").to_string();
    let code = v.pointer("/errors/0/code").and_then(|c| c.as_u64()).unwrap_or(0);
    let lower = msg.to_ascii_lowercase();
    let auth_required = code == 401 || lower.contains("authentication required");
    let failure = match code {
        401 => Failure::SignedOut,
        403 | 409 => Failure::Forbidden(if msg.is_empty() { String::new() } else { msg }),
        404 => Failure::NotFound,
        _ if auth_required => Failure::SignedOut,
        _ if lower.contains("not authorized") || lower.contains("permission") => {
            Failure::Forbidden(if msg.is_empty() { String::new() } else { msg })
        }
        _ if lower.contains("moderat") => Failure::Moderated,
        _ if msg.is_empty() => Failure::Other("Roblox gave no download for this asset.".into()),
        _ => Failure::Other(msg),
    };
    (auth_required, failure)
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_descriptor_user_context(
    h: &dyn Http,
    url: &str,
    cancel: &dyn Fn() -> bool,
) -> Option<Result<serde_json::Value, Failure>> {
    if cancel() {
        return Some(Err(Failure::Cancelled));
    }
    let res = h.get_user_context(url)?;
    let (st, body) = match res {
        Ok(pair) => pair,
        Err(e) => return Some(Err(Failure::Offline(e))),
    };
    if (200..300).contains(&st) {
        Some(
            serde_json::from_slice(&body)
                .map_err(|e| Failure::Other(format!("Unexpected reply ({e})"))),
        )
    } else {
        Some(Err(Failure::from_status(st, &String::from_utf8_lossy(&body))))
    }
}

/// The asset file over the session (asset delivery v2 with the place's
/// context, then the CDN location without the cookie).
///
/// Retries once after refreshing a rotated `.ROBLOSECURITY` cookie on both
/// `401` ("Authentication required") and `403`/`409` ("User is not authorized
/// to access Asset." — which Roblox returns for non-public library assets even
/// when the cookie has rotated), and falls back once to a user-scoped Studio
/// request without `Roblox-Place-Id` if the open place context rejects a
/// user-owned library asset.
#[cfg(not(target_arch = "wasm32"))]
pub fn download(h: &dyn Http, id: u64, cancel: &dyn Fn() -> bool) -> Result<Vec<u8>, Failure> {
    let url = format!("https://assetdelivery.roblox.com/v2/assetId/{id}");
    let mut refreshed = false;
    let loc = loop {
        let v = match api::get_json(h, &url, cancel) {
            Ok(v) => v,
            Err(Failure::SignedOut) if !refreshed && h.refresh_cookie() => {
                refreshed = true;
                continue;
            }
            Err(Failure::Forbidden(_)) => {
                if !refreshed && h.refresh_cookie() {
                    refreshed = true;
                    continue;
                }
                if let Some(Ok(v2)) = fetch_descriptor_user_context(h, &url, cancel) {
                    if let Some(loc) = v2
                        .pointer("/locations/0/location")
                        .and_then(|l| l.as_str())
                        .filter(|l| !l.is_empty())
                    {
                        break loc.to_string();
                    }
                }
                return Err(Failure::Forbidden(
                    "You don't have permission to use this asset. It may be private or not shared with you.".into(),
                ));
            }
            Err(e) => return Err(e),
        };
        if let Some(loc) = v.pointer("/locations/0/location").and_then(|l| l.as_str()).filter(|l| !l.is_empty()) {
            break loc.to_string();
        }
        let (auth_required, failure) = classify_delivery_error(&v);
        let is_forbidden = matches!(failure, Failure::Forbidden(_));
        if (auth_required || is_forbidden) && !refreshed && h.refresh_cookie() {
            refreshed = true;
            continue;
        }
        if is_forbidden {
            if let Some(Ok(v2)) = fetch_descriptor_user_context(h, &url, cancel) {
                if let Some(loc) = v2
                    .pointer("/locations/0/location")
                    .and_then(|l| l.as_str())
                    .filter(|l| !l.is_empty())
                {
                    break loc.to_string();
                }
            }
        }
        return Err(failure);
    };
    api::get_bytes(h, &loc, false, cancel)
}

/// Worker side: details (if missing), the file, the decoded model.
#[cfg(not(target_arch = "wasm32"))]
pub fn prepare(h: &dyn Http, job: u64, mut asset: Asset, target: Target, cancel: &dyn Fn() -> bool, stage: &dyn Fn(usize)) -> Result<Ready, Failure> {
    stage(0);
    if asset.type_id == 0 || asset.name.is_empty() {
        if let Some(d) = api::fetch_details(h, &[asset.id], cancel)?.into_iter().next() {
            asset.merge(&d);
        }
    }
    let kind = Kind::from_asset_type(asset.type_id).unwrap_or(Kind::Model);
    let kind = if kind == Kind::Model && asset.sub_types.iter().any(|s| s == "Package") { Kind::Package } else { kind };
    let prepared = match kind {
        Kind::Audio => Prepared::Sound,
        Kind::Video => Prepared::Video,
        Kind::Font => Prepared::Font,
        Kind::Plugin => Prepared::Plugin,
        _ => {
            stage(1);
            // Test seam: RUSTUDIO_TOOLBOX_INSERT_DELAY_MS holds the download
            // (cancellable) so a check can drag out while it is loading.
            if let Some(ms) = std::env::var("RUSTUDIO_TOOLBOX_INSERT_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
                let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
                while std::time::Instant::now() < until {
                    if cancel() {
                        return Err(Failure::Cancelled);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
            let bytes = match download(h, asset.id, cancel) {
                Ok(b) => b,
                Err(Failure::Forbidden(msg)) if h.signed_in() && asset.price.is_free() => {
                    // Some free Creator Store assets require $0 acquisition before
                    // assetdelivery authorizes download. Never spends Robux/money.
                    if matches!(api::acquire_free(h, &asset), Ok(true)) {
                        download(h, asset.id, cancel)?
                    } else {
                        return Err(Failure::Forbidden(msg));
                    }
                }
                Err(e) => return Err(e),
            };
            if cancel() {
                return Err(Failure::Cancelled);
            }
            stage(2);
            let dom = rustudio_core::doc::Document::decode(&bytes).map_err(|e| Failure::Other(format!("The asset file can't be read: {e}")))?;
            let scripts = dom
                .descendants()
                .filter(|i| matches!(i.class.as_str(), "Script" | "LocalScript" | "ModuleScript"))
                .count();
            Prepared::Model { dom, scripts }
        }
    };
    Ok(Ready { job, asset, kind, target, prepared })
}

/// Browser (`wasm32`) async asset download over `/__rbx/`.
#[cfg(target_arch = "wasm32")]
pub async fn download_async(
    h: &WebHttp,
    id: u64,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Vec<u8>, Failure> {
    let v = api::get_json_async(h, &format!("https://assetdelivery.roblox.com/v2/assetId/{id}"), cancel).await;
    let v = match v {
        Ok(v) => v,
        Err(Failure::Forbidden(_)) => {
            return Err(Failure::Forbidden("You don't have permission to use this asset. It may be private or not shared with you.".into()))
        }
        Err(e) => return Err(e),
    };
    let Some(loc) = v.pointer("/locations/0/location").and_then(|l| l.as_str()).filter(|l| !l.is_empty()) else {
        return Err(classify_delivery_error(&v).1);
    };
    api::get_bytes_async(h, loc, false, cancel).await
}

/// Browser (`wasm32`) async insert preparation.
#[cfg(target_arch = "wasm32")]
pub async fn prepare_async(
    h: &WebHttp,
    job: u64,
    mut asset: Asset,
    target: Target,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    stage: std::sync::Arc<std::sync::atomic::AtomicUsize>,
) -> Result<Ready, Failure> {
    use std::sync::atomic::Ordering;
    stage.store(0, Ordering::Relaxed);
    if asset.type_id == 0 || asset.name.is_empty() {
        if let Some(d) = api::fetch_details_async(h, &[asset.id], &cancel).await?.into_iter().next() {
            asset.merge(&d);
        }
    }
    let kind = Kind::from_asset_type(asset.type_id).unwrap_or(Kind::Model);
    let kind = if kind == Kind::Model && asset.sub_types.iter().any(|s| s == "Package") { Kind::Package } else { kind };
    let prepared = match kind {
        Kind::Audio => Prepared::Sound,
        Kind::Video => Prepared::Video,
        Kind::Font => Prepared::Font,
        Kind::Plugin => Prepared::Plugin,
        _ => {
            stage.store(1, Ordering::Relaxed);
            let bytes = match download_async(h, asset.id, &cancel).await {
                Ok(b) => b,
                Err(Failure::Forbidden(msg)) if h.signed_in() && asset.price.is_free() => {
                    if matches!(api::acquire_free_async(h, &asset).await, Ok(true)) {
                        download_async(h, asset.id, &cancel).await?
                    } else {
                        return Err(Failure::Forbidden(msg));
                    }
                }
                Err(e) => return Err(e),
            };
            if cancel.load(Ordering::Relaxed) {
                return Err(Failure::Cancelled);
            }
            stage.store(2, Ordering::Relaxed);
            let dom = rustudio_core::doc::Document::decode(&bytes).map_err(|e| Failure::Other(format!("The asset file can't be read: {e}")))?;
            let scripts = dom
                .descendants()
                .filter(|i| matches!(i.class.as_str(), "Script" | "LocalScript" | "ModuleScript"))
                .count();
            Prepared::Model { dom, scripts }
        }
    };
    Ok(Ready { job, asset, kind, target, prepared })
}

/// Studio's insert waypoint name.
pub fn waypoint(id: u64, kind: Kind) -> String {
    if kind == Kind::Plugin { format!("After attempt to install plugin {id}") } else { format!("After insert asset {id}") }
}

// ------------------------------------------------------------- placement

fn is_part(class: &str) -> bool {
    rustudio_core::doc::is_a(class, "BasePart")
}

/// World AABB of the BaseParts under `roots` in `dom`.
pub fn aabb(dom: &WeakDom, roots: &[Ref]) -> Option<(Vec3, Vec3)> {
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    let mut any = false;
    for &r in roots {
        let mut stack = vec![r];
        while let Some(x) = stack.pop() {
            let Some(i) = dom.get_by_ref(x) else { continue };
            stack.extend_from_slice(i.children());
            if !is_part(i.class.as_str()) {
                continue;
            }
            let (Some(Variant::CFrame(cf)), Some(Variant::Vector3(sz))) = (i.properties.get(&"CFrame".into()), i.properties.get(&"Size".into())) else { continue };
            let xf = Xform::from_cframe(cf);
            let half = Vec3::new(sz.x, sz.y, sz.z) * 0.5;
            let ext = xf.rot.x_axis.abs() * half.x + xf.rot.y_axis.abs() * half.y + xf.rot.z_axis.abs() * half.z;
            if !ext.is_finite() || !xf.pos.is_finite() {
                continue;
            }
            lo = lo.min(xf.pos - ext);
            hi = hi.max(xf.pos + ext);
            any = true;
        }
    }
    any.then_some((lo, hi))
}

/// Solves joint rest poses (Motor6D / AnimationConstraint / AccessoryWeld /
/// attached accessories) for any character rig Model under `roots` that has a
/// rig root (`HumanoidRootPart`, `Model.PrimaryPart`, or `Torso` / `UpperTorso`
/// / `LowerTorso`) and either a `Humanoid`/`AnimationController` or rig joints.
/// Run before `aabb` / `move_to` / `translate` so Toolbox / imported R15 / R6 /
/// NPC rigs with stale or origin-piled limb CFrames snap together.
pub fn pose_rigs(dom: &mut WeakDom, roots: &[Ref]) {
    let mut models = Vec::new();
    let mut stack: Vec<Ref> = roots.to_vec();
    while let Some(x) = stack.pop() {
        let Some(i) = dom.get_by_ref(x) else { continue };
        stack.extend_from_slice(i.children());
        if !rustudio_core::doc::is_a(i.class.as_str(), "Model") {
            continue;
        }
        let has_primary = matches!(
            i.properties.get(&"PrimaryPart".into()),
            Some(Variant::Ref(pp)) if dom.get_by_ref(*pp).is_some_and(|p| is_part(p.class.as_str()))
        );
        let has_root_child = i.children().iter().any(|c| {
            dom.get_by_ref(*c).is_some_and(|ch| {
                is_part(ch.class.as_str())
                    && matches!(
                        ch.name.as_str(),
                        "HumanoidRootPart" | "Torso" | "UpperTorso" | "LowerTorso"
                    )
            })
        });
        if !has_primary && !has_root_child {
            continue;
        }
        let has_rig = dom.descendants_of(x).any(|d| {
            matches!(
                d.class.as_str(),
                "Humanoid" | "AnimationController" | "Motor6D" | "AnimationConstraint"
            )
        });
        if has_rig {
            models.push(x);
        }
    }
    if models.is_empty() {
        return;
    }
    let placeholder = WeakDom::new(rbx_dom_weak::InstanceBuilder::new("DataModel"));
    let owned = std::mem::replace(dom, placeholder);
    let mut doc = rustudio_core::doc::Document::from_weak_dom(owned);
    for m in models {
        rustudio_engine::rig::place_by_joints(&mut doc, m);
    }
    *dom = doc.dom;
}

/// Moves everything under `roots` by `d` (BasePart CFrames, Model
/// WorldPivots; attachments and bones are relative and follow).
pub fn translate(dom: &mut WeakDom, roots: &[Ref], d: Vec3) {
    if d == Vec3::ZERO || !d.is_finite() {
        return;
    }
    let mut stack: Vec<Ref> = roots.to_vec();
    while let Some(x) = stack.pop() {
        let Some(i) = dom.get_by_ref_mut(x) else { continue };
        stack.extend_from_slice(i.children());
        for key in ["CFrame", "WorldPivotData", "WorldPivot"] {
            match i.properties.get_mut(&key.into()) {
                Some(Variant::CFrame(cf)) if key == "CFrame" && is_part(i.class.as_str()) || key != "CFrame" => {
                    cf.position = Vector3::new(cf.position.x + d.x, cf.position.y + d.y, cf.position.z + d.z);
                }
                Some(Variant::OptionalCFrame(Some(cf))) => {
                    cf.position = Vector3::new(cf.position.x + d.x, cf.position.y + d.y, cf.position.z + d.z);
                }
                _ => {}
            }
        }
    }
}

/// Model:MoveTo: the box's centre to `to`, then raised until it overlaps
/// none of `world` (AABBs of the parts already there). Returns the shift.
pub fn move_to(lo: Vec3, hi: Vec3, to: Vec3, world: &[(Vec3, Vec3)]) -> Vec3 {
    let c = (lo + hi) * 0.5;
    let mut d = to - c;
    let half = (hi - lo) * 0.5;
    for _ in 0..64 {
        let (blo, bhi) = (to - half + Vec3::new(0.0, d.y - (to.y - c.y), 0.0), to + half + Vec3::new(0.0, d.y - (to.y - c.y), 0.0));
        let eps = 1e-3;
        let mut top = None::<f32>;
        for (wl, wh) in world {
            let overlap = blo.x < wh.x - eps && bhi.x > wl.x + eps && blo.y < wh.y - eps && bhi.y > wl.y + eps && blo.z < wh.z - eps && bhi.z > wl.z + eps;
            if overlap {
                top = Some(top.map_or(wh.y, |t: f32| t.max(wh.y)));
            }
        }
        match top {
            Some(t) => d.y += t - blo.y,
            None => break,
        }
    }
    d
}

/// Snaps a horizontal position to the Move increment (drag inserts) in `f64`.
pub fn snap(p: Vec3, inc: f32) -> Vec3 {
    if !(inc > 0.0) {
        return p;
    }
    Vec3::new(
        rustudio_core::math::snap(p.x, inc),
        p.y,
        rustudio_core::math::snap(p.z, inc),
    )
}

/// The face (Enum.NormalId value: Right 0, Top 1, Back 2, Left 3, Bottom 4,
/// Front 5) of a box hit at world point `p`.
pub fn face_of(xf: &Xform, size: Vec3, p: Vec3) -> u32 {
    let l = xf.to_local_point(p);
    let n = l / (size * 0.5).max(Vec3::splat(1e-4));
    let a = n.abs();
    if a.x >= a.y && a.x >= a.z {
        if n.x > 0.0 { 0 } else { 3 }
    } else if a.y >= a.z {
        if n.y > 0.0 { 1 } else { 4 }
    } else if n.z > 0.0 {
        2
    } else {
        5
    }
}

/// Where a top-level instance of an inserted model goes (placeAssetInCorrectService).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Home {
    World,
    Lighting,
    Terrain,
    MaterialService,
    /// Tool / HopperBin: Studio asks.
    AskToolHome,
}

pub fn is_lighting_class(class: &str) -> bool {
    matches!(
        class,
        "Sky"
            | "Atmosphere"
            | "BloomEffect"
            | "BlurEffect"
            | "ColorCorrectionEffect"
            | "DepthOfFieldEffect"
            | "SunRaysEffect"
            | "ColorGradingEffect"
    ) || rustudio_core::doc::is_a(class, "Sky")
        || rustudio_core::doc::is_a(class, "Atmosphere")
        || rustudio_core::doc::is_a(class, "PostEffect")
}

pub fn is_terrain_class(class: &str) -> bool {
    class == "Clouds" || rustudio_core::doc::is_a(class, "Clouds")
}

pub fn home_of(class: &str, sub_types: &[String]) -> Home {
    if is_lighting_class(class) {
        Home::Lighting
    } else if is_terrain_class(class) {
        Home::Terrain
    } else if sub_types.iter().any(|s| s == "MaterialPack") {
        Home::MaterialService
    } else if class == "Tool" || class == "HopperBin" {
        Home::AskToolHome
    } else {
        Home::World
    }
}

/// Top-level refs split by destination service for a Toolbox model insert.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RoutedRoots {
    pub world: Vec<Ref>,
    pub lighting: Vec<Ref>,
    pub terrain: Vec<Ref>,
    pub material: Vec<Ref>,
}

fn collect_lighting_pack_leaves(
    dom: &WeakDom,
    container: Ref,
    sub_types: &[String],
    lighting: &mut Vec<Ref>,
    terrain: &mut Vec<Ref>,
) -> bool {
    let Some(inst) = dom.get_by_ref(container) else {
        return false;
    };
    if inst.children().is_empty() {
        return false;
    }
    let start_l = lighting.len();
    let start_t = terrain.len();
    for &child in inst.children() {
        let Some(ci) = dom.get_by_ref(child) else {
            lighting.truncate(start_l);
            terrain.truncate(start_t);
            return false;
        };
        let cls = ci.class.as_str();
        match home_of(cls, sub_types) {
            Home::Lighting => lighting.push(child),
            Home::Terrain => terrain.push(child),
            _ if matches!(cls, "Model" | "Folder" | "Lighting" | "Configuration") => {
                if !collect_lighting_pack_leaves(dom, child, sub_types, lighting, terrain) {
                    lighting.truncate(start_l);
                    terrain.truncate(start_t);
                    return false;
                }
            }
            _ => {
                lighting.truncate(start_l);
                terrain.truncate(start_t);
                return false;
            }
        }
    }
    lighting.len() > start_l || terrain.len() > start_t
}

/// Routes inserted top-level refs to their target services.
///
/// Direct `Sky`, `Atmosphere`, and `PostEffect` instances route to `Lighting`,
/// and `Clouds` routes to `Workspace.Terrain`. If a top-level container
/// (`Model`, `Folder`, `Lighting`, `Configuration`) contains *exclusively*
/// lighting/terrain items (a wrapped skybox/lighting pack), its leaf items are
/// unpacked directly into `Lighting` / `Terrain` so they activate immediately.
pub fn route_roots(dom: &WeakDom, roots: &[Ref], sub_types: &[String]) -> RoutedRoots {
    let mut out = RoutedRoots::default();
    let is_mat_pack = sub_types.iter().any(|s| s == "MaterialPack");
    for &r in roots {
        let Some(i) = dom.get_by_ref(r) else { continue };
        let cls = i.class.as_str();
        match home_of(cls, sub_types) {
            Home::Lighting => out.lighting.push(r),
            Home::Terrain => out.terrain.push(r),
            Home::MaterialService => out.material.push(r),
            _ if !is_mat_pack
                && matches!(cls, "Model" | "Folder" | "Lighting" | "Configuration") =>
            {
                if !collect_lighting_pack_leaves(dom, r, sub_types, &mut out.lighting, &mut out.terrain) {
                    out.world.push(r);
                }
            }
            _ => out.world.push(r),
        }
    }
    out
}

/// Encodes `refs` of `dom` as binary model bytes (for Document::paste_groups).
pub fn encode(dom: &WeakDom, refs: &[Ref]) -> Vec<u8> {
    let mut out = Vec::new();
    let _ = rustudio_core::doc::binary_to_writer(&mut out, dom, refs);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::CFrame;
    use rbx_dom_weak::InstanceBuilder;

    fn part(dom: &mut WeakDom, parent: Ref, pos: Vec3, size: Vec3) -> Ref {
        dom.insert(
            parent,
            InstanceBuilder::new("Part")
                .with_property("CFrame", CFrame::new(Vector3::new(pos.x, pos.y, pos.z), rbx_dom_weak::types::Matrix3::identity()))
                .with_property("Size", Vector3::new(size.x, size.y, size.z)),
        )
    }

    #[test]
    fn move_to_sits_on_the_floor() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let m = dom.insert(root, InstanceBuilder::new("Model"));
        part(&mut dom, m, Vec3::new(100.0, 50.0, 0.0), Vec3::new(4.0, 2.0, 4.0));
        part(&mut dom, m, Vec3::new(100.0, 53.0, 0.0), Vec3::new(2.0, 4.0, 2.0));
        let (lo, hi) = aabb(&dom, &[m]).unwrap();
        assert_eq!((lo, hi), (Vec3::new(98.0, 49.0, -2.0), Vec3::new(102.0, 55.0, 2.0)));
        // baseplate top at y = 0, hit at (0, 0, 0)
        let base = [(Vec3::new(-256.0, -8.0, -256.0), Vec3::new(256.0, 0.0, 256.0))];
        let d = move_to(lo, hi, Vec3::ZERO, &base);
        translate(&mut dom, &[m], d);
        let (lo2, hi2) = aabb(&dom, &[m]).unwrap();
        assert!((lo2.y - 0.0).abs() < 1e-4, "{lo2:?}");
        assert!((lo2.x + hi2.x).abs() < 1e-4 && (lo2.z + hi2.z).abs() < 1e-4);
        // nothing under it: centre at the point
        let d = move_to(lo2, hi2, Vec3::new(5.0, 10.0, 5.0), &[]);
        assert_eq!(((lo2 + hi2) * 0.5 + d), Vec3::new(5.0, 10.0, 5.0));
    }

    #[test]
    fn faces_and_homes() {
        let xf = Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY };
        let s = Vec3::new(4.0, 2.0, 6.0);
        assert_eq!(face_of(&xf, s, Vec3::new(0.0, 1.0, 0.0)), 1);
        assert_eq!(face_of(&xf, s, Vec3::new(-2.0, 0.0, 0.0)), 3);
        assert_eq!(face_of(&xf, s, Vec3::new(0.0, 0.0, -3.0)), 5);
        assert_eq!(home_of("Sky", &[]), Home::Lighting);
        assert_eq!(home_of("Atmosphere", &[]), Home::Lighting);
        assert_eq!(home_of("BloomEffect", &[]), Home::Lighting);
        assert_eq!(home_of("BlurEffect", &[]), Home::Lighting);
        assert_eq!(home_of("ColorCorrectionEffect", &[]), Home::Lighting);
        assert_eq!(home_of("DepthOfFieldEffect", &[]), Home::Lighting);
        assert_eq!(home_of("SunRaysEffect", &[]), Home::Lighting);
        assert_eq!(home_of("ColorGradingEffect", &[]), Home::Lighting);
        assert_eq!(home_of("Clouds", &[]), Home::Terrain);
        assert_eq!(home_of("Tool", &[]), Home::AskToolHome);
        assert_eq!(home_of("Model", &["MaterialPack".into()]), Home::MaterialService);
        assert_eq!(home_of("Model", &[]), Home::World);
        assert_eq!(snap(Vec3::new(1.4, 2.2, -0.6), 1.0), Vec3::new(1.0, 2.2, -1.0));
        assert_eq!(waypoint(5, Kind::Model), "After insert asset 5");
    }

    #[test]
    fn route_roots_handles_multi_item_skybox_and_wrapped_pack() {
        // 1. Multi-root skybox asset (e.g. 7108851308: Sky + Atmosphere + PostEffects + Clouds).
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let sky = dom.insert(root, InstanceBuilder::new("Sky"));
        let atmos = dom.insert(root, InstanceBuilder::new("Atmosphere"));
        let bloom = dom.insert(root, InstanceBuilder::new("BloomEffect"));
        let cc = dom.insert(root, InstanceBuilder::new("ColorCorrectionEffect"));
        let rays = dom.insert(root, InstanceBuilder::new("SunRaysEffect"));
        let clouds = dom.insert(root, InstanceBuilder::new("Clouds"));
        let roots = dom.root().children().to_vec();
        let routed = route_roots(&dom, &roots, &[]);
        assert!(routed.world.is_empty());
        assert_eq!(routed.lighting, vec![sky, atmos, bloom, cc, rays]);
        assert_eq!(routed.terrain, vec![clouds]);

        // 2. Wrapped Model skybox pack (only lighting/terrain items inside).
        let mut dom2 = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root2 = dom2.root_ref();
        let pack = dom2.insert(root2, InstanceBuilder::new("Model").with_name("SkyPack"));
        let sub = dom2.insert(pack, InstanceBuilder::new("Folder").with_name("Lighting"));
        let p_sky = dom2.insert(sub, InstanceBuilder::new("Sky"));
        let p_atmos = dom2.insert(sub, InstanceBuilder::new("Atmosphere"));
        let p_blur = dom2.insert(pack, InstanceBuilder::new("BlurEffect"));
        let p_clouds = dom2.insert(pack, InstanceBuilder::new("Clouds"));
        let routed2 = route_roots(&dom2, &[pack], &[]);
        assert!(routed2.world.is_empty());
        assert_eq!(routed2.lighting, vec![p_sky, p_atmos, p_blur]);
        assert_eq!(routed2.terrain, vec![p_clouds]);

        // 3. Mixed Model (contains a Part alongside a Sky): stays intact in World.
        let mut dom3 = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root3 = dom3.root_ref();
        let mixed = dom3.insert(root3, InstanceBuilder::new("Model").with_name("Mixed"));
        dom3.insert(mixed, InstanceBuilder::new("Sky"));
        dom3.insert(mixed, InstanceBuilder::new("Part"));
        let routed3 = route_roots(&dom3, &[mixed], &[]);
        assert_eq!(routed3.world, vec![mixed]);
        assert!(routed3.lighting.is_empty());
        assert!(routed3.terrain.is_empty());
    }

    #[test]
    fn pose_rigs_snaps_stale_r15_limbs_and_accessory_weld() {
        use rbx_dom_weak::InstanceBuilder;
        use rustudio_core::math::Xform;

        let zero_cf = Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY }.to_cframe();
        let hrp_cf = Xform { pos: Vec3::new(0.0, 5.0, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe();
        let c0_head = Xform { pos: Vec3::new(0.0, 1.5, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe();
        let c1_head = Xform { pos: Vec3::new(0.0, -0.5, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe();
        let hair_c0 = Xform { pos: Vec3::new(0.0, -0.3, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe();
        let hair_c1 = Xform { pos: Vec3::new(0.0, 0.6, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe();

        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let model = dom.insert(dom.root_ref(), InstanceBuilder::new("Model").with_name("Bacon"));
        dom.insert(model, InstanceBuilder::new("Humanoid").with_name("Humanoid"));
        let hrp = dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("HumanoidRootPart")
                .with_property("Size", Vector3::new(2.0, 2.0, 1.0))
                .with_property("CFrame", hrp_cf),
        );
        let head = dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("Head")
                .with_property("Size", Vector3::new(1.2, 1.2, 1.2))
                .with_property("CFrame", zero_cf),
        );
        dom.insert(
            head,
            InstanceBuilder::new("Motor6D")
                .with_name("Neck")
                .with_property("Part0", Variant::Ref(hrp))
                .with_property("Part1", Variant::Ref(head))
                .with_property("C0", c0_head)
                .with_property("C1", c1_head),
        );
        let acc = dom.insert(model, InstanceBuilder::new("Accessory").with_name("PalHair"));
        let handle = dom.insert(
            acc,
            InstanceBuilder::new("Part")
                .with_name("Handle")
                .with_property("Size", Vector3::new(1.0, 1.0, 1.0))
                .with_property("CFrame", zero_cf),
        );
        dom.insert(
            handle,
            InstanceBuilder::new("Weld")
                .with_name("AccessoryWeld")
                .with_property("Part0", Variant::Ref(handle))
                .with_property("Part1", Variant::Ref(head))
                .with_property("C0", hair_c0)
                .with_property("C1", hair_c1),
        );

        pose_rigs(&mut dom, &[model]);

        let pos = |r: Ref| match dom.get_by_ref(r).unwrap().properties.get(&"CFrame".into()) {
            Some(Variant::CFrame(c)) => Vec3::new(c.position.x, c.position.y, c.position.z),
            _ => panic!("missing CFrame"),
        };
        assert!((pos(head) - Vec3::new(0.0, 7.0, 0.0)).length() < 1e-4, "head={:?}", pos(head));
        assert!((pos(handle) - Vec3::new(0.0, 7.9, 0.0)).length() < 1e-4, "handle={:?}", pos(handle));
    }

    #[test]
    fn pose_rigs_falls_back_to_primary_part_and_torso() {
        use rbx_dom_weak::InstanceBuilder;
        use rustudio_core::math::Xform;

        let zero_cf = Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY }.to_cframe();
        let root_cf = Xform { pos: Vec3::new(0.0, 4.0, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe();
        let c0 = Xform { pos: Vec3::new(0.0, 1.0, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe();
        let c1 = Xform { pos: Vec3::new(0.0, -0.5, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe();

        // Rig with Torso fallback (no HumanoidRootPart, no PrimaryPart).
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let model = dom.insert(dom.root_ref(), InstanceBuilder::new("Model").with_name("R6NoHrp"));
        dom.insert(model, InstanceBuilder::new("Humanoid").with_name("Humanoid"));
        let torso = dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("Torso")
                .with_property("Size", Vector3::new(2.0, 2.0, 1.0))
                .with_property("CFrame", root_cf),
        );
        let head = dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("Head")
                .with_property("Size", Vector3::new(1.0, 1.0, 1.0))
                .with_property("CFrame", zero_cf),
        );
        dom.insert(
            torso,
            InstanceBuilder::new("Motor6D")
                .with_name("Neck")
                .with_property("Part0", Variant::Ref(torso))
                .with_property("Part1", Variant::Ref(head))
                .with_property("C0", c0)
                .with_property("C1", c1),
        );
        pose_rigs(&mut dom, &[model]);
        let head_pos = match dom.get_by_ref(head).unwrap().properties.get(&"CFrame".into()) {
            Some(Variant::CFrame(c)) => Vec3::new(c.position.x, c.position.y, c.position.z),
            _ => panic!("missing CFrame"),
        };
        assert!((head_pos - Vec3::new(0.0, 5.5, 0.0)).length() < 1e-4, "head={head_pos:?}");

        // Rig with PrimaryPart fallback (custom root name).
        let mut dom2 = WeakDom::new(InstanceBuilder::new("DataModel"));
        let model2 = dom2.insert(dom2.root_ref(), InstanceBuilder::new("Model").with_name("CustomRig"));
        dom2.insert(model2, InstanceBuilder::new("AnimationController").with_name("Anim"));
        let pelvis = dom2.insert(
            model2,
            InstanceBuilder::new("Part")
                .with_name("Pelvis")
                .with_property("Size", Vector3::new(2.0, 1.0, 1.0))
                .with_property("CFrame", root_cf),
        );
        dom2.get_by_ref_mut(model2)
            .unwrap()
            .properties
            .insert("PrimaryPart".into(), Variant::Ref(pelvis));
        let spine = dom2.insert(
            model2,
            InstanceBuilder::new("Part")
                .with_name("Spine")
                .with_property("Size", Vector3::new(1.5, 1.5, 1.0))
                .with_property("CFrame", zero_cf),
        );
        dom2.insert(
            pelvis,
            InstanceBuilder::new("Motor6D")
                .with_name("Waist")
                .with_property("Part0", Variant::Ref(pelvis))
                .with_property("Part1", Variant::Ref(spine))
                .with_property("C0", c0)
                .with_property("C1", c1),
        );
        pose_rigs(&mut dom2, &[model2]);
        let spine_pos = match dom2.get_by_ref(spine).unwrap().properties.get(&"CFrame".into()) {
            Some(Variant::CFrame(c)) => Vec3::new(c.position.x, c.position.y, c.position.z),
            _ => panic!("missing CFrame"),
        };
        assert!((spine_pos - Vec3::new(0.0, 5.5, 0.0)).length() < 1e-4, "spine={spine_pos:?}");
    }

    #[test]
    fn download_retries_after_cookie_rotation_and_classifies_409_forbidden() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        struct RotatingMock {
            calls: AtomicUsize,
            refreshed: AtomicBool,
        }
        impl api::Http for RotatingMock {
            fn get(&self, url: &str, _cookie: bool) -> Result<(u16, Vec<u8>), String> {
                if url.contains("cdn.rbxcdn.com") {
                    return Ok((200, b"rbxm-bytes".to_vec()));
                }
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    Ok((200, br#"{"errors":[{"code":401,"message":"Authentication required to access Asset."}]}"#.to_vec()))
                } else {
                    Ok((200, br#"{"locations":[{"location":"https://cdn.rbxcdn.com/asset"}]}"#.to_vec()))
                }
            }
            fn post(&self, _: &str, _: &str, _: &[u8]) -> Result<(u16, String), String> {
                Ok((404, String::new()))
            }
            fn user_id(&self) -> u64 { 1 }
            fn signed_in(&self) -> bool { true }
            fn refresh_cookie(&self) -> bool {
                self.refreshed.store(true, Ordering::SeqCst);
                true
            }
        }
        let m = RotatingMock { calls: AtomicUsize::new(0), refreshed: AtomicBool::new(false) };
        let bytes = download(&m, 42, &|| false).unwrap();
        assert_eq!(bytes, b"rbxm-bytes");
        assert!(m.refreshed.load(Ordering::SeqCst));
        assert_eq!(m.calls.load(Ordering::SeqCst), 2);

        let v409 = serde_json::json!({"errors":[{"code":409,"message":"User is not authorized to access Asset."}]});
        let (auth_req, fail) = classify_delivery_error(&v409);
        assert!(!auth_req);
        assert!(matches!(fail, Failure::Forbidden(_)));
    }

    #[test]
    fn download_retries_403_library_asset_after_cookie_rotation_and_user_context_fallback() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        // 1. Non-public library asset returns JSON code 403 ("User is not authorized
        // to access Asset.", customErrorCode 1) when .ROBLOSECURITY rotated; refreshing
        // the cookie and retrying succeeds.
        struct RotatedLibraryMock {
            calls: AtomicUsize,
            refreshed: AtomicBool,
        }
        impl api::Http for RotatedLibraryMock {
            fn get(&self, url: &str, _cookie: bool) -> Result<(u16, Vec<u8>), String> {
                if url.contains("cdn.rbxcdn.com") {
                    return Ok((200, b"library-rbxm".to_vec()));
                }
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    Ok((
                        200,
                        br#"{"errors":[{"code":403,"message":"User is not authorized to access Asset.","customErrorCode":1}]}"#.to_vec(),
                    ))
                } else {
                    Ok((200, br#"{"locations":[{"location":"https://cdn.rbxcdn.com/lib"}]}"#.to_vec()))
                }
            }
            fn post(&self, _: &str, _: &str, _: &[u8]) -> Result<(u16, String), String> {
                Ok((404, String::new()))
            }
            fn user_id(&self) -> u64 { 1 }
            fn signed_in(&self) -> bool { true }
            fn refresh_cookie(&self) -> bool {
                self.refreshed.store(true, Ordering::SeqCst);
                true
            }
        }
        let m1 = RotatedLibraryMock { calls: AtomicUsize::new(0), refreshed: AtomicBool::new(false) };
        assert_eq!(download(&m1, 116973538910537, &|| false).unwrap(), b"library-rbxm");
        assert!(m1.refreshed.load(Ordering::SeqCst));
        assert_eq!(m1.calls.load(Ordering::SeqCst), 2);

        // 2. When the open place context rejects a user-owned library asset even with a
        // fresh cookie, falling back to `get_user_context` (no Roblox-Place-Id + Studio UA)
        // recovers the asset.
        struct PlaceContextMismatchMock {
            user_ctx_calls: AtomicUsize,
        }
        impl api::Http for PlaceContextMismatchMock {
            fn get(&self, url: &str, _cookie: bool) -> Result<(u16, Vec<u8>), String> {
                if url.contains("cdn.rbxcdn.com") {
                    return Ok((200, b"user-ctx-rbxm".to_vec()));
                }
                Ok((
                    200,
                    br#"{"errors":[{"code":403,"message":"User is not authorized to access Asset.","customErrorCode":1}]}"#.to_vec(),
                ))
            }
            fn get_user_context(&self, _url: &str) -> Option<Result<(u16, Vec<u8>), String>> {
                self.user_ctx_calls.fetch_add(1, Ordering::SeqCst);
                Some(Ok((
                    200,
                    br#"{"locations":[{"location":"https://cdn.rbxcdn.com/user-ctx"}]}"#.to_vec(),
                )))
            }
            fn post(&self, _: &str, _: &str, _: &[u8]) -> Result<(u16, String), String> {
                Ok((404, String::new()))
            }
            fn user_id(&self) -> u64 { 1 }
            fn signed_in(&self) -> bool { true }
        }
        let m2 = PlaceContextMismatchMock { user_ctx_calls: AtomicUsize::new(0) };
        assert_eq!(download(&m2, 99912687364624, &|| false).unwrap(), b"user-ctx-rbxm");
        assert_eq!(m2.user_ctx_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn prepare_acquires_free_asset_on_forbidden_and_never_acquires_paid() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let part = dom.insert(dom.root_ref(), InstanceBuilder::new("Part").with_name("Box"));
        let rbxm = encode(&dom, &[part]);

        struct FreeAcquireMock {
            rbxm: Vec<u8>,
            acquired: AtomicBool,
            post_calls: AtomicUsize,
        }
        impl api::Http for FreeAcquireMock {
            fn get(&self, url: &str, _cookie: bool) -> Result<(u16, Vec<u8>), String> {
                if url.contains("is-owned") {
                    return Ok((200, if self.acquired.load(Ordering::SeqCst) { b"true".to_vec() } else { b"false".to_vec() }));
                }
                if url.contains("cdn.rbxcdn.com") {
                    return Ok((200, self.rbxm.clone()));
                }
                if self.acquired.load(Ordering::SeqCst) {
                    Ok((200, br#"{"locations":[{"location":"https://cdn.rbxcdn.com/free"}]}"#.to_vec()))
                } else {
                    Ok((200, br#"{"errors":[{"code":403,"message":"User is not authorized to access Asset.","customErrorCode":1}]}"#.to_vec()))
                }
            }
            fn post(&self, url: &str, _ct: &str, _body: &[u8]) -> Result<(u16, String), String> {
                self.post_calls.fetch_add(1, Ordering::SeqCst);
                if url.contains("product/purchase") {
                    self.acquired.store(true, Ordering::SeqCst);
                    return Ok((200, r#"{"purchaseTransactionStatus":"PURCHASE_TRANSACTION_STATUS_SUCCESS"}"#.into()));
                }
                Ok((404, String::new()))
            }
            fn user_id(&self) -> u64 { 1 }
            fn signed_in(&self) -> bool { true }
        }

        let free_asset = Asset {
            id: 555,
            name: "FreeModel".into(),
            type_id: 10,
            price: super::super::model::Price::Free,
            ..Default::default()
        };
        let m = FreeAcquireMock { rbxm: rbxm.clone(), acquired: AtomicBool::new(false), post_calls: AtomicUsize::new(0) };
        let ready = prepare(&m, 1, free_asset, Target::Click, &|| false, &|_| {}).unwrap();
        assert!(matches!(ready.prepared, Prepared::Model { .. }));
        assert_eq!(m.post_calls.load(Ordering::SeqCst), 1);

        // Paid asset must NEVER attempt purchase.
        let paid_asset = Asset {
            id: 556,
            name: "PaidModel".into(),
            type_id: 10,
            price: super::super::model::Price::Cents(499),
            ..Default::default()
        };
        let m_paid = FreeAcquireMock { rbxm, acquired: AtomicBool::new(false), post_calls: AtomicUsize::new(0) };
        let err = prepare(&m_paid, 2, paid_asset, Target::Click, &|| false, &|_| {});
        assert!(matches!(err, Err(Failure::Forbidden(_))));
        assert_eq!(m_paid.post_calls.load(Ordering::SeqCst), 0);
    }
}
