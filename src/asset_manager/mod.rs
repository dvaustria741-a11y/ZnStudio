//! The Asset Manager panel: Roblox Studio's unified asset browser,
//! organizer, places manager, and bulk importer.
//!
//! * `mod.rs`: state, folder hierarchy, persistence (`asset_manager.json`),
//!   in-experience DOM asset scanner, natural alphanumeric sorting, search
//!   query matching, and worker pool.
//! * `api.rs`: Roblox web API calls (universe places, user/group inventories
//!   and creations, groups, asset details lookup, and asset uploads).
//! * `ui.rs`: 1:1 Roblox Studio Asset Manager UI in `theme.rs` dark style.
//! * `glue.rs`: `Editor` integration (per-frame tick, session sync, DOM scan,
//!   insertion via `toolbox`, drag-and-drop, place opening, bulk import).

pub mod api;
mod permissions;
mod local;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use local::publish_setup_dependency;
pub(crate) mod reupload_animations;
pub mod glue;
pub mod ui;

use std::collections::{HashMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Condvar, Mutex};
#[cfg(target_arch = "wasm32")]
use std::sync::{Arc, Mutex};
use rustc_hash::{FxHashMap, FxHashSet};
use rustudio_core::time::{Duration, Instant};

/// The longest the In-Experience list lags edits (`step_experience_scan`).
const EXPERIENCE_RESCAN: Duration = Duration::from_secs(1);
/// Per-frame time budget for time-sliced In-Experience DOM scanning.
pub(crate) const EXPERIENCE_SCAN_SLICE: Duration = Duration::from_millis(2);
/// Check the slice clock every N visited instances to avoid per-node syscalls.
const SCAN_CLOCK_STRIDE: usize = 1024;

use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{PropMap, Ustr};
use rustudio_account::cloud::CloudPlace;
use rustudio_core::doc::{Document, Mark, UNSAVED_SERVICES};
use serde::{Deserialize, Serialize};

#[cfg(not(target_arch = "wasm32"))]
use crate::toolbox::api::{AnonHttp, Failure, Http, OfflineHttp, SessionHttp};
#[cfg(target_arch = "wasm32")]
use crate::toolbox::api::{Failure, WebHttp};
use crate::toolbox::categories::Kind;
use crate::toolbox::model::Asset;
use crate::toolbox::thumbs::Thumbs;

/// Asset types shown in the Asset Manager filter menu, badges, and columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum AssetKind {
    Model,
    MeshPart,
    Image,
    Audio,
    Animation,
    Package,
    Video,
    Font,
    Plugin,
    Place,
}

impl AssetKind {
    /// Filterable asset kinds (excluding Place, which has its own Places view).
    pub const FILTERABLE: [AssetKind; 9] = [
        AssetKind::Model,
        AssetKind::MeshPart,
        AssetKind::Image,
        AssetKind::Audio,
        AssetKind::Animation,
        AssetKind::Package,
        AssetKind::Video,
        AssetKind::Font,
        AssetKind::Plugin,
    ];

    /// Primary kinds fetched for an Inventory / Creations view.
    pub const INVENTORY_KINDS: [AssetKind; 6] = [
        AssetKind::Model,
        AssetKind::MeshPart,
        AssetKind::Image,
        AssetKind::Audio,
        AssetKind::Animation,
        AssetKind::Package,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AssetKind::Model => "Model",
            AssetKind::MeshPart => "Mesh",
            AssetKind::Image => "Image",
            AssetKind::Audio => "Audio",
            AssetKind::Animation => "Animation",
            AssetKind::Package => "Package",
            AssetKind::Video => "Video",
            AssetKind::Font => "Font",
            AssetKind::Plugin => "Plugin",
            AssetKind::Place => "Place",
        }
    }

    pub fn plural(self) -> &'static str {
        match self {
            AssetKind::Model => "Models",
            AssetKind::MeshPart => "Meshes",
            AssetKind::Image => "Images",
            AssetKind::Audio => "Audio",
            AssetKind::Animation => "Animations",
            AssetKind::Package => "Packages",
            AssetKind::Video => "Videos",
            AssetKind::Font => "Fonts",
            AssetKind::Plugin => "Plugins",
            AssetKind::Place => "Places",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            AssetKind::Model => "rs-model",
            AssetKind::MeshPart => "cube",
            AssetKind::Image => "photo",
            AssetKind::Audio => "volume",
            AssetKind::Animation => "run",
            AssetKind::Package => "package",
            AssetKind::Video => "movie",
            AssetKind::Font => "typography",
            AssetKind::Plugin => "puzzle",
            AssetKind::Place => "map-pin",
        }
    }

    pub fn asset_type_id(self) -> u32 {
        match self {
            AssetKind::Model => 10,
            AssetKind::MeshPart => 40,
            AssetKind::Image => 13,
            AssetKind::Audio => 3,
            AssetKind::Animation => 24,
            AssetKind::Package => 10,
            AssetKind::Video => 62,
            AssetKind::Font => 73,
            AssetKind::Plugin => 38,
            AssetKind::Place => 9,
        }
    }

    pub fn from_type_id(id: u32) -> AssetKind {
        match id {
            1 | 13 => AssetKind::Image,
            3 => AssetKind::Audio,
            4 | 40 => AssetKind::MeshPart,
            9 => AssetKind::Place,
            24 => AssetKind::Animation,
            38 => AssetKind::Plugin,
            62 => AssetKind::Video,
            73 => AssetKind::Font,
            _ => AssetKind::Model,
        }
    }

    pub fn to_toolbox_kind(self) -> Option<Kind> {
        Some(match self {
            AssetKind::Model => Kind::Model,
            AssetKind::MeshPart => Kind::MeshPart,
            AssetKind::Image => Kind::Decal,
            AssetKind::Audio => Kind::Audio,
            AssetKind::Animation => Kind::Animation,
            AssetKind::Package => Kind::Package,
            AssetKind::Video => Kind::Video,
            AssetKind::Font => Kind::Font,
            AssetKind::Plugin => Kind::Plugin,
            AssetKind::Place => return None,
        })
    }
}

/// Which root inventory / section is selected in the left sidebar.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Scope {
    /// Project > Places (all places in the current Roblox universe).
    Places,
    /// Project > In Experience (all assets referenced by the open DataModel).
    Experience,
    Local,
    /// Inventories > My Inventory (optionally inside a nested folder id).
    MyInventory { folder: Option<String> },
    /// Inventories > Group (optionally inside a nested folder id).
    Group { group_id: u64, folder: Option<String> },
    /// Recent > Uploads (recently uploaded & imported assets).
    RecentUploads,
}

impl Default for Scope {
    fn default() -> Self {
        Scope::Experience
    }
}

impl Scope {
    /// The inventory root key that owns custom folders for this scope.
    pub fn folder_root(&self) -> Option<String> {
        match self {
            Scope::MyInventory { .. } => Some("user".into()),
            Scope::Group { group_id, .. } => Some(format!("group:{group_id}")),
            _ => None,
        }
    }

    pub fn folder_id(&self) -> Option<&str> {
        match self {
            Scope::MyInventory { folder } | Scope::Group { folder, .. } => folder.as_deref(),
            _ => None,
        }
    }

    pub fn with_folder(&self, folder: Option<String>) -> Scope {
        match self {
            Scope::MyInventory { .. } => Scope::MyInventory { folder },
            Scope::Group { group_id, .. } => Scope::Group { group_id: *group_id, folder },
            other => other.clone(),
        }
    }
}

/// A user-created folder inside My Inventory or a Group Inventory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub id: String,
    pub root: String,
    pub parent: Option<String>,
    pub name: String,
    #[serde(default)]
    pub asset_ids: Vec<u64>,
}

/// One asset item displayed in the Asset Manager grid or list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssetEntry {
    pub id: u64,
    pub name: String,
    pub kind: AssetKind,
    pub creator_name: String,
    pub creator_id: u64,
    pub creator_verified: bool,
    pub created: String,
    pub updated: String,
    pub description: String,
    /// True if this is the Start Place in the Places view.
    #[serde(default)]
    pub is_start_place: bool,
    /// For In-Experience assets: instances in the open document using this asset.
    #[serde(skip)]
    pub usages: Arc<Vec<Ref>>,
    /// True if created by the signed-in user or selected group.
    #[serde(default)]
    pub is_creation: bool,
    /// Full Toolbox Asset metadata when available (used for insertion).
    #[serde(skip)]
    pub raw: Option<Asset>,
}

impl AssetEntry {
    pub fn from_toolbox_asset(a: &Asset, kind: AssetKind, is_creation: bool) -> AssetEntry {
        AssetEntry {
            id: a.id,
            name: if a.name.is_empty() { format!("Asset {}", a.id) } else { a.name.clone() },
            kind: if a.type_id != 0 { AssetKind::from_type_id(a.type_id) } else { kind },
            creator_name: a.creator.name.clone(),
            creator_id: a.creator.id,
            creator_verified: a.creator.verified,
            created: a.created.clone(),
            updated: a.updated.clone(),
            description: a.description.clone(),
            is_start_place: false,
            usages: Arc::default(),
            is_creation,
            raw: Some(a.clone()),
        }
    }

    pub fn from_place(p: &CloudPlace, is_start_place: bool) -> AssetEntry {
        AssetEntry {
            id: p.id,
            name: p.name.clone(),
            kind: AssetKind::Place,
            creator_name: String::new(),
            creator_id: 0,
            creator_verified: false,
            created: String::new(),
            updated: String::new(),
            description: String::new(),
            is_start_place,
            usages: Arc::default(),
            is_creation: true,
            raw: None,
        }
    }

    pub fn to_toolbox_asset(&self) -> Asset {
        if let Some(a) = &self.raw {
            return a.clone();
        }
        Asset {
            id: self.id,
            name: self.name.clone(),
            description: self.description.clone(),
            type_id: self.kind.asset_type_id(),
            creator: crate::toolbox::model::Creator {
                id: self.creator_id,
                name: self.creator_name.clone(),
                kind: 1,
                verified: self.creator_verified,
            },
            created: self.created.clone(),
            updated: self.updated.clone(),
            detailed: true,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ViewMode {
    #[default]
    Grid,
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SortBy {
    #[default]
    Name,
    Modified,
    Created,
    AssetType,
    Creator,
    Id,
    Uses,
}

impl SortBy {
    pub const ALL: [SortBy; 6] = [
        SortBy::Name,
        SortBy::Modified,
        SortBy::Created,
        SortBy::AssetType,
        SortBy::Creator,
        SortBy::Id,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SortBy::Name => "Name",
            SortBy::Modified => "Date Modified",
            SortBy::Created => "Date Created",
            SortBy::AssetType => "Asset Type",
            SortBy::Creator => "Creator",
            SortBy::Id => "Asset ID",
            SortBy::Uses => "Usage Count",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SortDir {
    #[default]
    Asc,
    Desc,
}

impl SortDir {
    pub fn flip(self) -> Self {
        match self {
            SortDir::Asc => SortDir::Desc,
            SortDir::Desc => SortDir::Asc,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum OwnershipFilter {
    #[default]
    All,
    Creations,
    Inventory,
}

impl OwnershipFilter {
    pub fn label(self) -> &'static str {
        match self {
            OwnershipFilter::All => "All",
            OwnershipFilter::Creations => "Created by Me",
            OwnershipFilter::Inventory => "Inventory",
        }
    }
}

/// Which columns are visible in List View.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Columns {
    pub asset_type: bool,
    pub id: bool,
    pub creator: bool,
    pub modified: bool,
    pub usages: bool,
}

impl Default for Columns {
    fn default() -> Self {
        Columns {
            asset_type: true,
            id: true,
            creator: true,
            modified: true,
            usages: true,
        }
    }
}

/// One file queued for Bulk Import / Upload.
#[derive(Debug, Clone)]
pub struct ImportItem {
    pub path: PathBuf,
    /// In-memory file contents when imported via browser picker (None on native disk paths).
    pub bytes: Option<Vec<u8>>,
    pub display_name: String,
    pub description: String,
    pub asset_type: &'static str,
    pub kind: AssetKind,
    pub mime: &'static str,
    pub size_bytes: u64,
    pub status: ImportStatus,
    /// External companion files (e.g. `scene.bin` for a `.gltf`) currently
    /// missing from the item's directory / companion map.
    pub missing_companions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportStatus {
    Pending,
    Uploading,
    Done(u64),
    LocalImported,
    Failed(String),
}

/// Saved Asset Manager preferences and local folder hierarchy.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Persist {
    pub scope: Scope,
    pub view: ViewMode,
    pub sort_by: SortBy,
    pub sort_dir: SortDir,
    pub tile_size: f32,
    pub sidebar_open: bool,
    pub sidebar_width: f32,
    pub details_open: bool,
    pub type_filters: Vec<AssetKind>,
    pub ownership: OwnershipFilter,
    pub columns: Columns,
    pub folders: Vec<Folder>,
    pub hidden_groups: HashSet<u64>,
    pub recent_uploads: Vec<AssetEntry>,
    pub next_folder_seq: u64,
}

impl Default for Persist {
    fn default() -> Self {
        Persist {
            scope: Scope::Experience,
            view: ViewMode::Grid,
            sort_by: SortBy::Name,
            sort_dir: SortDir::Asc,
            tile_size: 104.0,
            sidebar_open: true,
            sidebar_width: 196.0,
            details_open: false,
            type_filters: Vec::new(),
            ownership: OwnershipFilter::All,
            columns: Columns::default(),
            folders: Vec::new(),
            hidden_groups: HashSet::new(),
            recent_uploads: Vec::new(),
            next_folder_seq: 1,
        }
    }
}

/// Cached cloud listing for an inventory root (`"user"` or `"group:<id>"`).
#[derive(Debug, Clone, Default)]
pub struct InventoryCache {
    pub items: Vec<AssetEntry>,
    pub cursors: HashMap<(AssetKind, bool), Option<String>>,
    pub loading: bool,
    pub error: Option<Failure>,
    pub loaded: bool,
    pub has_more: bool,
}

/// Cached places listing for a universe.
#[derive(Debug, Clone, Default)]
pub struct PlacesCache {
    pub universe_id: u64,
    pub root_place_id: Option<u64>,
    pub places: Vec<AssetEntry>,
    pub loading: bool,
    pub error: Option<String>,
    pub loaded: bool,
}

/// Worker thread messages returned to the UI thread.
pub enum Msg {
    LocalThumbnail(String, Option<egui::TextureHandle>),
    Groups(Result<Vec<(u64, String)>, Failure>),
    Places {
        universe_id: u64,
        result: Result<(Vec<CloudPlace>, Option<u64>), String>,
    },
    PlaceCreated {
        universe_id: u64,
        name: String,
        open_after: bool,
        /// The new place, and why it could not be named.
        result: Result<(u64, Option<String>), String>,
    },
    PlaceRenamed {
        universe_id: u64,
        place_id: u64,
        name: String,
        result: Result<(), String>,
    },
    InventoryBatch {
        root: String,
        append: bool,
        items: Vec<AssetEntry>,
        cursors: HashMap<(AssetKind, bool), Option<String>>,
        error: Option<Failure>,
    },
    LookupAsset {
        id: u64,
        result: Result<Option<AssetEntry>, Failure>,
    },
    UploadFinished {
        index: usize,
        result: Result<u64, String>,
    },
}

#[cfg(not(target_arch = "wasm32"))]
type Task = Box<dyn FnOnce(&dyn Http) -> Option<Msg> + Send>;

#[cfg(not(target_arch = "wasm32"))]
pub struct Pool {
    queue: Arc<(Mutex<VecDeque<Task>>, Condvar)>,
    http: Arc<Mutex<Arc<dyn Http>>>,
    tx: Sender<Msg>,
    pub rx: Receiver<Msg>,
    started: bool,
    pub busy: Arc<AtomicUsize>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for Pool {
    fn default() -> Self {
        let (tx, rx) = channel();
        Pool {
            queue: Arc::new((Mutex::new(VecDeque::new()), Condvar::new())),
            http: Arc::new(Mutex::new(Arc::new(AnonHttp))),
            tx,
            rx,
            started: false,
            busy: Arc::new(AtomicUsize::new(0)),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Pool {
    pub fn set_http(&mut self, h: Arc<dyn Http>) {
        *self.http.lock().unwrap() = h;
    }

    pub fn spawn(&mut self, task: impl FnOnce(&dyn Http) -> Option<Msg> + Send + 'static) {
        if !self.started {
            self.started = true;
            for n in 0..3 {
                let q = self.queue.clone();
                let http = self.http.clone();
                let tx = self.tx.clone();
                let busy = self.busy.clone();
                let _ = std::thread::Builder::new()
                    .name(format!("asset-mgr-{n}"))
                    .spawn(move || loop {
                        let job = {
                            let (lock, cv) = &*q;
                            let mut g = lock.lock().unwrap();
                            while g.is_empty() {
                                g = cv.wait(g).unwrap();
                            }
                            g.pop_front()
                        };
                        if let Some(job) = job {
                            busy.fetch_add(1, Ordering::Relaxed);
                            let h = http.lock().unwrap().clone();
                            let msg = job(&*h);
                            busy.fetch_sub(1, Ordering::Relaxed);
                            if let Some(m) = msg {
                                let _ = tx.send(m);
                            }
                        }
                    });
            }
        }
        let (lock, cv) = &*self.queue;
        lock.lock().unwrap().push_back(Box::new(task));
        cv.notify_one();
    }
}

#[cfg(target_arch = "wasm32")]
pub struct Pool {
    http: Arc<Mutex<Arc<WebHttp>>>,
    tx: Sender<Msg>,
    pub rx: Receiver<Msg>,
    pub busy: Arc<AtomicUsize>,
    ctx: Arc<Mutex<Option<egui::Context>>>,
}

#[cfg(target_arch = "wasm32")]
impl Default for Pool {
    fn default() -> Self {
        let (tx, rx) = channel();
        Pool {
            http: Arc::new(Mutex::new(Arc::new(WebHttp::anon()))),
            tx,
            rx,
            busy: Arc::new(AtomicUsize::new(0)),
            ctx: Arc::new(Mutex::new(None)),
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl Pool {
    pub fn set_http(&mut self, h: Arc<WebHttp>) {
        if let Ok(mut g) = self.http.lock() {
            *g = h;
        }
    }

    pub fn http(&self) -> Arc<WebHttp> {
        self.http.lock().map(|g| g.clone()).unwrap_or_else(|_| Arc::new(WebHttp::anon()))
    }

    pub fn set_ctx(&self, ctx: &egui::Context) {
        if let Ok(mut g) = self.ctx.lock() {
            if g.is_none() {
                *g = Some(ctx.clone());
            }
        }
    }

    pub fn spawn_web<F>(&self, f: impl FnOnce(Arc<WebHttp>) -> F + 'static)
    where
        F: std::future::Future<Output = Option<Msg>> + 'static,
    {
        let h = self.http();
        let tx = self.tx.clone();
        let busy = self.busy.clone();
        let ctx = self.ctx.lock().ok().and_then(|g| g.clone());
        busy.fetch_add(1, Ordering::Relaxed);
        wasm_bindgen_futures::spawn_local(async move {
            let out = f(h).await;
            busy.fetch_sub(1, Ordering::Relaxed);
            if let Some(m) = out {
                let _ = tx.send(m);
            }
            if let Some(c) = ctx {
                c.request_repaint();
            }
        });
    }
}

/// Modal state for creating or renaming a folder.
#[derive(Debug, Clone)]
pub enum FolderDialog {
    Create { root: String, parent: Option<String>, name: String },
    Rename { folder_id: String, name: String },
}

/// Modal state for creating a new sub-place or renaming an existing place.
#[derive(Debug, Clone)]
pub enum PlaceDialog {
    Create {
        universe_id: u64,
        name: String,
        open_after: bool,
        submitting: bool,
        error: Option<String>,
        focus_requested: bool,
    },
    Rename {
        universe_id: u64,
        place_id: u64,
        name: String,
        submitting: bool,
        error: Option<String>,
        focus_requested: bool,
    },
}

/// Actions queued by the UI and executed by `glue.rs` against `Editor`.
#[derive(Debug, Clone)]
pub enum Action {
    Insert { entry: AssetEntry, into_selection: bool },
    /// Lazily registers a single dragged asset into Toolbox's asset map on drag start.
    RegisterDragAsset(AssetEntry),
    OpenPlace(u64),
    PlaceRenamed { place_id: u64, name: String },
    SelectInstances(Vec<Ref>),
    CopyText(String, String),
    ReviewPermissions,
    ReuploadAnimations,
    OpenImportDialog,
    SaveToRoblox,
    OpenAccount,
    PreviewAudio(u64),
    StopAudio,
    OpenUrl(String),
    ImportLocalModel { index: usize, path: PathBuf, bytes: Option<Vec<u8>> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct VisibleKey {
    data_gen: u64,
    source_len: usize,
    scope: Scope,
    query: String,
    sort_by: SortBy,
    sort_dir: SortDir,
    ownership: OwnershipFilter,
    type_filters: Vec<AssetKind>,
}

#[derive(Default)]
struct VisibleCache {
    key: Option<VisibleKey>,
    entries: Arc<Vec<AssetEntry>>,
}

struct ScanAcc {
    kind: AssetKind,
    name: String,
    usages: Vec<Ref>,
}

/// Time-sliced incremental DFS scanner for In-Experience assets.
/// Avoids cloning `WeakDom` (no `Arc::make_mut` deep-copy risk during live edits)
/// and runs identically across Desktop, Mobile, and Web.
struct ExperienceScan {
    doc_id: u64,
    root: Ref,
    started_place_rev: u64,
    started_journal: u64,
    stack: Vec<Ref>,
    map: FxHashMap<u64, ScanAcc>,
    template_cache: FxHashMap<usize, Vec<(Ustr, u64)>>,
}

impl ExperienceScan {
    fn new(doc: &Document) -> Self {
        let root = doc.dom.root_ref();
        let stack = experience_scan_roots(doc);
        Self {
            doc_id: doc.id,
            root,
            started_place_rev: doc.place_revision,
            started_journal: doc.journal_end(),
            stack,
            map: FxHashMap::default(),
            template_cache: FxHashMap::default(),
        }
    }

    /// Processes nodes from `self.stack` until empty or `budget` elapses.
    /// Returns `true` when finished.
    fn step(&mut self, doc: &Document, budget: Option<Duration>) -> bool {
        let start = budget.map(|_| Instant::now());
        let mut since_check = 0usize;
        while let Some(r) = self.stack.pop() {
            let Some(inst) = doc.dom.get_by_ref(r) else { continue };
            let class = inst.class.as_str();
            if let Some(tmpl) = inst.properties.template() {
                let tid = tmpl.id();
                let cached = self.template_cache.entry(tid).or_insert_with(|| {
                    let tmp = PropMap::from_template_and_own_slots(Some(tmpl), Vec::new());
                    let mut hits = Vec::new();
                    for (prop, val) in &tmp {
                        if let Some(id) = extract_prop_asset_id(prop.as_str(), val) {
                            hits.push((*prop, id));
                        }
                    }
                    hits
                });
                if !cached.is_empty() {
                    for &(tprop, id) in cached.iter() {
                        if inst.properties.own_entries().any(|(k, _)| k == tprop) {
                            continue;
                        }
                        record_dom_usage(&mut self.map, id, class, tprop.as_str(), &inst.name, r);
                    }
                }
                for (prop, maybe_val) in inst.properties.own_entries() {
                    let Some(val) = maybe_val else { continue };
                    let pname = prop.as_str();
                    if let Some(id) = extract_prop_asset_id(pname, val) {
                        record_dom_usage(&mut self.map, id, class, pname, &inst.name, r);
                    }
                }
            } else {
                for (prop, val) in &inst.properties {
                    let pname = prop.as_str();
                    if let Some(id) = extract_prop_asset_id(pname, val) {
                        record_dom_usage(&mut self.map, id, class, pname, &inst.name, r);
                    }
                }
            }
            for &child in inst.children().iter().rev() {
                self.stack.push(child);
            }
            if let (Some(t0), Some(limit)) = (start, budget) {
                since_check += 1;
                if since_check >= SCAN_CLOCK_STRIDE {
                    since_check = 0;
                    if t0.elapsed() >= limit {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn finish(self) -> Vec<AssetEntry> {
        let mut out: Vec<AssetEntry> = self
            .map
            .into_iter()
            .map(|(id, acc)| {
                let count = acc.usages.len();
                AssetEntry {
                    id,
                    name: acc.name,
                    kind: acc.kind,
                    creator_name: "In Experience".into(),
                    creator_id: 0,
                    creator_verified: false,
                    created: String::new(),
                    updated: String::new(),
                    description: format!("Referenced by {count} instance(s) in this place."),
                    is_start_place: false,
                    usages: Arc::new(acc.usages),
                    is_creation: false,
                    raw: None,
                }
            })
            .collect();
        out.sort_unstable_by_key(|a| a.id);
        out
    }
}

pub struct AssetManager {
    pub persist: Persist,
    pub query: String,
    pub selected: Vec<u64>,
    selected_set: FxHashSet<u64>,
    pub anchor: Option<u64>,
    pub back: Vec<Scope>,
    pub forward: Vec<Scope>,
    pub expanded_folders: HashSet<String>,
    pub project_expanded: bool,
    pub inventories_expanded: bool,
    pub groups_expanded: bool,
    pub recent_expanded: bool,

    // Session & networking
    #[cfg(not(target_arch = "wasm32"))]
    pub http: Arc<dyn Http>,
    #[cfg(target_arch = "wasm32")]
    pub http: Arc<WebHttp>,
    pub session: Option<rustudio_account::session::Session>,
    pub user_id: u64,
    pub user_name: String,
    pub signed_in: bool,
    pub pool: Pool,
    pub thumbs: Thumbs,
    pub session_checked: Option<Instant>,

    // Cached data
    pub groups: Option<Result<Vec<(u64, String)>, Failure>>,
    pub groups_loading: bool,
    pub places: PlacesCache,
    pub inventories: HashMap<String, InventoryCache>,
    pub experience_assets: Vec<AssetEntry>,
    pub experience_anim_count: usize,
    pub experience_rev: u64,
    pub experience_root: Ref,
    experience_doc_id: u64,
    experience_journal: u64,
    /// When the in-experience list was last rebuilt: edits rescan at most once a second.
    pub experience_scanned: Option<Instant>,
    experience_scan: Option<ExperienceScan>,
    pub lookup_cache: HashMap<u64, Option<AssetEntry>>,
    pub lookup_inflight: HashSet<u64>,
    data_gen: u64,
    visible_cache: VisibleCache,

    // Popups / modals / transient UI state
    pub filter_popup: bool,
    pub sort_popup: bool,
    pub view_popup: bool,
    pub folder_dialog: Option<FolderDialog>,
    pub place_dialog: Option<PlaceDialog>,
    pub import_modal: Option<ImportModal>,
    permission_review: Option<permissions::Review>,
    local: local::Local,
    reupload_animations: reupload_animations::ReuploadState,
    pub actions: Vec<Action>,
    pub log: Vec<(bool, String)>,
    pub dirty_since: Option<Instant>,
    pub cancel: Arc<AtomicBool>,
    pub playing_audio: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ImportModal {
    pub items: Vec<ImportItem>,
    /// In-memory companion files (e.g. `.bin`, `.mtl`, textures) picked alongside
    /// `.gltf`/`.obj` files (primarily used on Web where there is no disk dir).
    pub companions: HashMap<String, Vec<u8>>,
    pub target_group: Option<u64>,
    pub target_folder: Option<String>,
    pub uploading: bool,
}

impl ImportModal {
    /// Checks each `.gltf` item in the modal for missing external buffer files
    /// (such as `scene.bin`) and updates `item.missing_companions`.
    pub fn refresh_missing_companions(&mut self) {
        let siblings = (!self.companions.is_empty()).then_some(&self.companions);
        for item in &mut self.items {
            let is_gltf = item
                .path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("gltf"));
            if !is_gltf {
                item.missing_companions.clear();
                continue;
            }
            let base_dir = if item.bytes.is_some() { None } else { item.path.parent() };
            #[cfg(not(target_arch = "wasm32"))]
            let owned;
            #[cfg(not(target_arch = "wasm32"))]
            let bytes_opt: Option<&[u8]> = if let Some(b) = item.bytes.as_deref() {
                Some(b)
            } else if let Ok(b) = std::fs::read(&item.path) {
                owned = b;
                Some(&owned)
            } else {
                None
            };
            #[cfg(target_arch = "wasm32")]
            let bytes_opt: Option<&[u8]> = item.bytes.as_deref();

            item.missing_companions = match bytes_opt {
                Some(b) => rustudio_core::asset_import::missing_gltf_buffers(b, base_dir, siblings),
                None => Vec::new(),
            };
        }
    }
}

impl Default for AssetManager {
    fn default() -> Self {
        let mut persist = load_persist();
        if persist.tile_size < 64.0 || persist.tile_size > 200.0 {
            persist.tile_size = 104.0;
        }
        if persist.sidebar_width < 130.0 || persist.sidebar_width > 360.0 {
            persist.sidebar_width = 196.0;
        }
        AssetManager {
            persist,
            query: String::new(),
            selected: Vec::new(),
            selected_set: FxHashSet::default(),
            anchor: None,
            back: Vec::new(),
            forward: Vec::new(),
            expanded_folders: HashSet::new(),
            project_expanded: true,
            inventories_expanded: true,
            groups_expanded: true,
            recent_expanded: true,
            #[cfg(not(target_arch = "wasm32"))]
            http: Arc::new(AnonHttp),
            #[cfg(target_arch = "wasm32")]
            http: Arc::new(WebHttp::anon()),
            session: None,
            user_id: 0,
            user_name: String::new(),
            signed_in: false,
            pool: Pool::default(),
            thumbs: Thumbs::default(),
            session_checked: None,
            groups: None,
            groups_loading: false,
            places: PlacesCache::default(),
            inventories: HashMap::new(),
            experience_assets: Vec::new(),
            experience_anim_count: 0,
            experience_rev: u64::MAX,
            experience_root: Ref::none(),
            experience_doc_id: 0,
            experience_journal: 0,
            experience_scanned: None,
            experience_scan: None,
            lookup_cache: HashMap::new(),
            lookup_inflight: HashSet::new(),
            data_gen: 1,
            visible_cache: VisibleCache::default(),
            filter_popup: false,
            sort_popup: false,
            view_popup: false,
            folder_dialog: None,
            place_dialog: None,
            import_modal: None,
            permission_review: None,
            local: Default::default(),
            reupload_animations: Default::default(),
            actions: Vec::new(),
            log: Vec::new(),
            dirty_since: None,
            cancel: Arc::new(AtomicBool::new(false)),
            playing_audio: None,
        }
    }
}

impl AssetManager {
    #[inline]
    pub(crate) fn bump_data_gen(&mut self) {
        self.data_gen = self.data_gen.wrapping_add(1);
    }

    #[inline]
    pub fn is_selected(&self, id: u64) -> bool {
        self.selected_set.contains(&id)
    }

    pub fn set_selected(&mut self, ids: Vec<u64>) {
        self.selected_set.clear();
        self.selected_set.extend(ids.iter().copied());
        self.selected = ids;
    }

    pub fn clear_selected(&mut self) {
        self.selected.clear();
        self.selected_set.clear();
    }

    pub fn toggle_selected(&mut self, id: u64) {
        if self.selected_set.remove(&id) {
            if let Some(pos) = self.selected.iter().position(|x| *x == id) {
                self.selected.remove(pos);
            }
        } else {
            self.selected_set.insert(id);
            self.selected.push(id);
        }
    }

    pub fn is_experience_scanning(&self) -> bool {
        self.experience_scan.is_some()
    }

    pub fn mark_dirty(&mut self) {
        if self.dirty_since.is_none() {
            self.dirty_since = Some(Instant::now());
        }
    }

    /// Records a completed upload (e.g. from MCP) into Recent Uploads and the
    /// user inventory cache so it appears in the Asset Manager immediately.
    pub fn record_upload(
        &mut self,
        id: u64,
        name: String,
        description: String,
        kind: AssetKind,
        group_id: Option<u64>,
    ) {
        let entry = AssetEntry {
            id,
            name,
            kind,
            creator_name: if group_id.is_some() { String::new() } else { self.user_name.clone() },
            creator_id: group_id.unwrap_or(self.user_id),
            creator_verified: false,
            created: now_iso(),
            updated: now_iso(),
            description,
            is_start_place: false,
            usages: Arc::default(),
            is_creation: true,
            raw: None,
        };
        self.persist.recent_uploads.retain(|a| a.id != entry.id);
        self.persist.recent_uploads.insert(0, entry.clone());
        if self.persist.recent_uploads.len() > 200 {
            self.persist.recent_uploads.truncate(200);
        }
        if group_id.is_none() {
            if let Some(cache) = self.inventories.get_mut("user") {
                if !cache.items.iter().any(|a| a.id == entry.id) {
                    cache.items.insert(0, entry);
                }
            }
        }
        self.bump_data_gen();
        self.mark_dirty();
    }

    pub fn save_if_changed(&mut self, force: bool) {
        let Some(t) = self.dirty_since else { return };
        if !force && t.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.dirty_since = None;
        save_persist(&self.persist);
    }

    pub fn set_session(&mut self, session: Option<(rustudio_account::session::Session, u64)>) {
        #[cfg(not(target_arch = "wasm32"))]
        let offline = std::env::var_os("RUSTUDIO_TOOLBOX_OFFLINE").is_some();
        let new_uid = session.as_ref().map(|(_, u)| *u).unwrap_or(0);
        let new_signed = session.is_some();
        if new_uid == self.user_id && new_signed == self.signed_in {
            return;
        }
        self.user_id = new_uid;
        self.signed_in = new_signed;
        self.reupload_animations.clear_session();
        self.user_name = session
            .as_ref()
            .map(|(s, _)| {
                if !s.profile.display_name.is_empty() {
                    s.profile.display_name.clone()
                } else {
                    s.profile.name.clone()
                }
            })
            .unwrap_or_default();
        self.session = session.as_ref().map(|(s, _)| s.downloader());
        #[cfg(not(target_arch = "wasm32"))]
        let h: Arc<dyn Http> = match session {
            Some((_, u)) if offline => Arc::new(OfflineHttp(u)),
            Some((s, _)) => Arc::new(SessionHttp(s)),
            None => Arc::new(AnonHttp),
        };
        #[cfg(target_arch = "wasm32")]
        let h: Arc<WebHttp> = match session {
            Some((s, _)) => Arc::new(WebHttp::from_session(s)),
            None => Arc::new(WebHttp::anon()),
        };
        self.http = h.clone();
        self.pool.set_http(h.clone());
        self.thumbs.set_http(h);
        self.local.account_changed();
        self.groups = None;
        self.groups_loading = false;
        self.inventories.clear();
        self.places = PlacesCache::default();
        self.place_dialog = None;
        self.bump_data_gen();
        if new_signed {
            self.fetch_groups();
        }
    }

    pub fn navigate(&mut self, scope: Scope) {
        if self.persist.scope == scope {
            return;
        }
        let prev = std::mem::replace(&mut self.persist.scope, scope);
        self.back.push(prev);
        if self.back.len() > 64 {
            self.back.remove(0);
        }
        self.forward.clear();
        self.clear_selected();
        self.anchor = None;
        self.mark_dirty();
    }

    pub fn go_back(&mut self) {
        if let Some(prev) = self.back.pop() {
            let cur = std::mem::replace(&mut self.persist.scope, prev);
            self.forward.push(cur);
            self.clear_selected();
            self.anchor = None;
            self.mark_dirty();
        }
    }

    pub fn go_forward(&mut self) {
        if let Some(next) = self.forward.pop() {
            let cur = std::mem::replace(&mut self.persist.scope, next);
            self.back.push(cur);
            self.clear_selected();
            self.anchor = None;
            self.mark_dirty();
        }
    }

    pub fn fetch_groups(&mut self) {
        if !self.signed_in || self.groups_loading {
            return;
        }
        self.groups_loading = true;
        #[cfg(not(target_arch = "wasm32"))]
        self.pool.spawn(|h| Some(Msg::Groups(crate::toolbox::api::fetch_groups(h))));
        #[cfg(target_arch = "wasm32")]
        self.pool.spawn_web(|h| async move {
            Some(Msg::Groups(crate::toolbox::api::fetch_groups_async(&h).await))
        });
    }

    pub fn ensure_places(&mut self, universe_id: u64, force: bool) {
        if universe_id == 0 || !self.signed_in {
            return;
        }
        if !force && self.places.universe_id == universe_id && (self.places.loaded || self.places.loading) {
            return;
        }
        self.places.universe_id = universe_id;
        self.places.loading = true;
        self.places.error = None;
        let Some(sess) = self.session.as_ref().map(|s| s.downloader()) else {
            self.places.loading = false;
            return;
        };
        let known_root = self.places.root_place_id;
        #[cfg(not(target_arch = "wasm32"))]
        self.pool.spawn(move |_| {
            let res = api::fetch_places(&sess, universe_id, known_root);
            Some(Msg::Places { universe_id, result: res })
        });
        #[cfg(target_arch = "wasm32")]
        self.pool.spawn_web(move |_| async move {
            let res = api::fetch_places_async(&sess, universe_id, known_root).await;
            Some(Msg::Places { universe_id, result: res })
        });
    }

    pub fn open_create_place_dialog(&mut self, universe_id: u64) {
        if universe_id == 0 || !self.signed_in {
            return;
        }
        self.place_dialog = Some(PlaceDialog::Create {
            universe_id,
            name: "New Place".into(),
            open_after: false,
            submitting: false,
            error: None,
            focus_requested: false,
        });
    }

    pub fn open_rename_place_dialog(&mut self, universe_id: u64, place_id: u64, current_name: String) {
        if universe_id == 0 || place_id == 0 || !self.signed_in {
            return;
        }
        self.place_dialog = Some(PlaceDialog::Rename {
            universe_id,
            place_id,
            name: current_name,
            submitting: false,
            error: None,
            focus_requested: false,
        });
    }

    pub fn submit_create_place(&mut self, universe_id: u64, name: String, open_after: bool) {
        let name = name.trim().to_string();
        if name.is_empty() {
            if let Some(PlaceDialog::Create { error, submitting, .. }) = &mut self.place_dialog {
                *submitting = false;
                *error = Some("Enter a name for the place.".into());
            }
            return;
        }
        let Some(sess) = self.session.as_ref().map(|s| s.downloader()) else {
            if let Some(PlaceDialog::Create { error, submitting, .. }) = &mut self.place_dialog {
                *submitting = false;
                *error = Some("Sign in to your Roblox account to create a sub-place.".into());
            }
            return;
        };
        let req_name = name.clone();
        #[cfg(not(target_arch = "wasm32"))]
        self.pool.spawn(move |_| {
            let result = api::create_place(&sess, universe_id, &req_name);
            Some(Msg::PlaceCreated { universe_id, name, open_after, result })
        });
        #[cfg(target_arch = "wasm32")]
        self.pool.spawn_web(move |_| async move {
            let result = api::create_place_async(&sess, universe_id, &req_name).await;
            Some(Msg::PlaceCreated { universe_id, name, open_after, result })
        });
    }

    pub fn submit_rename_place(&mut self, universe_id: u64, place_id: u64, name: String) {
        let name = name.trim().to_string();
        if name.is_empty() {
            if let Some(PlaceDialog::Rename { error, submitting, .. }) = &mut self.place_dialog {
                *submitting = false;
                *error = Some("Enter a name for the place.".into());
            }
            return;
        }
        let Some(sess) = self.session.as_ref().map(|s| s.downloader()) else {
            if let Some(PlaceDialog::Rename { error, submitting, .. }) = &mut self.place_dialog {
                *submitting = false;
                *error = Some("Sign in to your Roblox account to rename a place.".into());
            }
            return;
        };
        let req_name = name.clone();
        #[cfg(not(target_arch = "wasm32"))]
        self.pool.spawn(move |_| {
            let result = api::rename_place(&sess, place_id, &req_name);
            Some(Msg::PlaceRenamed { universe_id, place_id, name, result })
        });
        #[cfg(target_arch = "wasm32")]
        self.pool.spawn_web(move |_| async move {
            let result = api::rename_place_async(&sess, place_id, &req_name).await;
            Some(Msg::PlaceRenamed { universe_id, place_id, name, result })
        });
    }

    pub fn ensure_inventory(&mut self, root: &str, group_id: Option<u64>, force: bool) {
        if !self.signed_in {
            return;
        }
        let cache = self.inventories.entry(root.to_string()).or_default();
        if !force && (cache.loaded || cache.loading) {
            return;
        }
        cache.loading = true;
        cache.error = None;
        if force {
            cache.items.clear();
            cache.cursors.clear();
            cache.loaded = false;
            self.bump_data_gen();
        }
        let root_owned = root.to_string();
        let cancel = self.cancel.clone();
        #[cfg(not(target_arch = "wasm32"))]
        self.pool.spawn(move |h| {
            let (items, cursors, err) = api::fetch_inventory_first_page(h, group_id, &cancel);
            Some(Msg::InventoryBatch {
                root: root_owned,
                append: false,
                items,
                cursors,
                error: err,
            })
        });
        #[cfg(target_arch = "wasm32")]
        self.pool.spawn_web(move |h| async move {
            let (items, cursors, err) = api::fetch_inventory_first_page_async(&h, group_id, &cancel).await;
            Some(Msg::InventoryBatch {
                root: root_owned,
                append: false,
                items,
                cursors,
                error: err,
            })
        });
    }

    pub fn load_more_inventory(&mut self, root: &str, group_id: Option<u64>) {
        if !self.signed_in {
            return;
        }
        let Some(cache) = self.inventories.get_mut(root) else { return };
        if cache.loading || !cache.has_more {
            return;
        }
        cache.loading = true;
        let cursors = cache.cursors.clone();
        let root_owned = root.to_string();
        let cancel = self.cancel.clone();
        #[cfg(not(target_arch = "wasm32"))]
        self.pool.spawn(move |h| {
            let (items, next_cursors, err) =
                api::fetch_inventory_next_page(h, group_id, &cursors, &cancel);
            Some(Msg::InventoryBatch {
                root: root_owned,
                append: true,
                items,
                cursors: next_cursors,
                error: err,
            })
        });
        #[cfg(target_arch = "wasm32")]
        self.pool.spawn_web(move |h| async move {
            let (items, next_cursors, err) =
                api::fetch_inventory_next_page_async(&h, group_id, &cursors, &cancel).await;
            Some(Msg::InventoryBatch {
                root: root_owned,
                append: true,
                items,
                cursors: next_cursors,
                error: err,
            })
        });
    }

    pub fn lookup_asset_id(&mut self, id: u64) {
        if id == 0 || !self.signed_in || self.lookup_cache.contains_key(&id) || !self.lookup_inflight.insert(id) {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.pool.spawn(move |h| {
            let res = api::lookup_asset(h, id);
            Some(Msg::LookupAsset { id, result: res })
        });
        #[cfg(target_arch = "wasm32")]
        self.pool.spawn_web(move |h| async move {
            let res = api::lookup_asset_async(&h, id).await;
            Some(Msg::LookupAsset { id, result: res })
        });
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(msg) = self.pool.rx.try_recv() {
            changed = true;
            match msg {
                Msg::Groups(res) => {
                    self.groups_loading = false;
                    self.groups = Some(res);
                }
                Msg::Places { universe_id, result } => {
                    if self.places.universe_id == universe_id {
                        self.places.loading = false;
                        self.places.loaded = true;
                        match result {
                            Ok((list, fetched_root)) => {
                                self.places.error = None;
                                // Prefer an authoritative rootPlaceId from the universe endpoint
                                // or document metadata. Never assume `i == 0` is the Start Place
                                // because Roblox's `/universes/{id}/places` endpoint sorts by
                                // PlaceId ascending, so newer/lower-ID sub-places appear first.
                                let root_id = fetched_root
                                    .filter(|&id| id > 0)
                                    .or(self.places.root_place_id.filter(|&id| id > 0));
                                self.places.root_place_id = root_id;
                                self.places.places = list
                                    .iter()
                                    .map(|p| {
                                        let is_start = root_id.map_or(list.len() == 1, |root| p.id == root);
                                        AssetEntry::from_place(p, is_start)
                                    })
                                    .collect();
                                self.bump_data_gen();
                            }
                            Err(e) => {
                                self.places.error = Some(e);
                            }
                        }
                    }
                }
                Msg::PlaceCreated { universe_id, name, open_after, result } => {
                    match result {
                        Ok((place_id, warning)) => {
                            self.place_dialog = None;
                            if self.places.universe_id == universe_id {
                                let is_start = self.places.root_place_id == Some(place_id)
                                    || (self.places.root_place_id.is_none() && self.places.places.is_empty());
                                if !self.places.places.iter().any(|p| p.id == place_id) {
                                    self.places.places.push(AssetEntry::from_place(
                                        &CloudPlace { id: place_id, universe_id, name: name.clone() },
                                        is_start,
                                    ));
                                    self.bump_data_gen();
                                }
                                self.set_selected(vec![place_id]);
                                self.anchor = Some(place_id);
                            }
                            self.ensure_places(universe_id, true);
                            match warning {
                                Some(why) => self.log.push((true, format!("{why}. Rename it from its menu; don't create it again."))),
                                None => self.log.push((false, format!("Created sub-place \"{name}\" (Place ID {place_id})"))),
                            }
                            if open_after {
                                self.actions.push(Action::OpenPlace(place_id));
                            }
                        }
                        Err(err) => {
                            if let Some(PlaceDialog::Create { submitting, error, .. }) = &mut self.place_dialog {
                                *submitting = false;
                                *error = Some(err.clone());
                            }
                            self.log.push((true, format!("Failed to create place \"{name}\": {err}")));
                        }
                    }
                }
                Msg::PlaceRenamed { universe_id, place_id, name, result } => {
                    match result {
                        Ok(()) => {
                            self.place_dialog = None;
                            if self.places.universe_id == universe_id {
                                if let Some(entry) = self.places.places.iter_mut().find(|p| p.id == place_id) {
                                    entry.name = name.clone();
                                    self.bump_data_gen();
                                }
                            }
                            self.actions.push(Action::PlaceRenamed { place_id, name: name.clone() });
                            self.log.push((false, format!("Renamed place {place_id} to \"{name}\"")));
                        }
                        Err(err) => {
                            if let Some(PlaceDialog::Rename { submitting, error, .. }) = &mut self.place_dialog {
                                *submitting = false;
                                *error = Some(err.clone());
                            }
                            self.log.push((true, format!("Failed to rename place {place_id}: {err}")));
                        }
                    }
                }
                Msg::InventoryBatch { root, append, items, cursors, error } => {
                    let cache = self.inventories.entry(root).or_default();
                    cache.loading = false;
                    cache.loaded = true;
                    cache.error = error;
                    cache.has_more = cursors.values().any(|c| c.is_some());
                    cache.cursors = cursors;
                    if !append {
                        cache.items.clear();
                    }
                    let mut seen: FxHashSet<u64> = cache.items.iter().map(|a| a.id).collect();
                    for item in items {
                        if seen.insert(item.id) {
                            cache.items.push(item);
                        }
                    }
                    self.bump_data_gen();
                }
                Msg::LookupAsset { id, result } => {
                    self.lookup_inflight.remove(&id);
                    if let Ok(entry) = result {
                        self.lookup_cache.insert(id, entry);
                        self.bump_data_gen();
                    }
                }
                Msg::LocalThumbnail(key, texture) => {
                    if let Some(slot) = self.local.thumbnails.get_mut(&key) { *slot = texture; }
                }
                Msg::UploadFinished { index, result } => {
                    let mut finished_entry: Option<(AssetEntry, Option<String>)> = None;
                    if let Some(modal) = &mut self.import_modal {
                        if let Some(item) = modal.items.get_mut(index) {
                            match result {
                                Ok(new_id) => {
                                    item.status = ImportStatus::Done(new_id);
                                    let entry = AssetEntry {
                                        id: new_id,
                                        name: item.display_name.clone(),
                                        kind: item.kind,
                                        creator_name: self.user_name.clone(),
                                        creator_id: self.user_id,
                                        creator_verified: false,
                                        created: now_iso(),
                                        updated: now_iso(),
                                        description: item.description.clone(),
                                        is_start_place: false,
                                        usages: Arc::default(),
                                        is_creation: true,
                                        raw: None,
                                    };
                                    finished_entry = Some((entry, modal.target_folder.clone()));
                                    self.log.push((false, format!("Uploaded \"{}\" (rbxassetid://{new_id})", item.display_name)));
                                }
                                Err(e) => {
                                    item.status = ImportStatus::Failed(e.clone());
                                    self.log.push((true, format!("Upload failed for \"{}\": {e}", item.display_name)));
                                }
                            }
                        }
                        let any_pending = modal
                            .items
                            .iter()
                            .any(|i| matches!(i.status, ImportStatus::Pending | ImportStatus::Uploading));
                        if !any_pending {
                            modal.uploading = false;
                        }
                    }
                    if let Some((entry, folder_id)) = finished_entry {
                        self.persist.recent_uploads.retain(|a| a.id != entry.id);
                        self.persist.recent_uploads.insert(0, entry.clone());
                        if self.persist.recent_uploads.len() > 200 {
                            self.persist.recent_uploads.truncate(200);
                        }
                        if let Some(fid) = folder_id {
                            self.add_asset_to_folder(entry.id, &fid);
                        }
                        // Also add into the user's inventory cache if loaded.
                        if let Some(cache) = self.inventories.get_mut("user") {
                            if !cache.items.iter().any(|a| a.id == entry.id) {
                                cache.items.insert(0, entry);
                            }
                        }
                        self.bump_data_gen();
                        self.mark_dirty();
                    }
                }
            }
        }
        changed
    }

    // ------------------------------------------------------------------ folders

    pub fn create_folder(&mut self, root: String, parent: Option<String>, name: String) -> String {
        let name = name.trim().to_string();
        let name = if name.is_empty() { "New Folder".into() } else { name };
        let id = format!("f_{}", self.persist.next_folder_seq);
        self.persist.next_folder_seq += 1;
        self.persist.folders.push(Folder {
            id: id.clone(),
            root,
            parent: parent.clone(),
            name,
            asset_ids: Vec::new(),
        });
        if let Some(p) = parent {
            self.expanded_folders.insert(p);
        }
        self.bump_data_gen();
        self.mark_dirty();
        id
    }

    pub fn rename_folder(&mut self, folder_id: &str, name: String) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        if let Some(f) = self.persist.folders.iter_mut().find(|f| f.id == folder_id) {
            f.name = name.to_string();
            self.bump_data_gen();
            self.mark_dirty();
        }
    }

    pub fn delete_folder(&mut self, folder_id: &str) {
        let mut to_remove = HashSet::new();
        to_remove.insert(folder_id.to_string());
        loop {
            let before = to_remove.len();
            for f in &self.persist.folders {
                if f.parent.as_deref().is_some_and(|p| to_remove.contains(p)) {
                    to_remove.insert(f.id.clone());
                }
            }
            if to_remove.len() == before {
                break;
            }
        }
        let parent_of_target = self
            .persist
            .folders
            .iter()
            .find(|f| f.id == folder_id)
            .and_then(|f| f.parent.clone());
        self.persist.folders.retain(|f| !to_remove.contains(&f.id));
        if self.persist.scope.folder_id().is_some_and(|cur| to_remove.contains(cur)) {
            self.persist.scope = self.persist.scope.with_folder(parent_of_target);
        }
        self.bump_data_gen();
        self.mark_dirty();
    }

    pub fn add_asset_to_folder(&mut self, asset_id: u64, folder_id: &str) {
        if let Some(f) = self.persist.folders.iter_mut().find(|f| f.id == folder_id) {
            if !f.asset_ids.contains(&asset_id) {
                f.asset_ids.push(asset_id);
                self.bump_data_gen();
                self.mark_dirty();
            }
        }
    }

    pub fn remove_asset_from_folder(&mut self, asset_id: u64, folder_id: &str) {
        if let Some(f) = self.persist.folders.iter_mut().find(|f| f.id == folder_id) {
            let before = f.asset_ids.len();
            f.asset_ids.retain(|id| *id != asset_id);
            if f.asset_ids.len() != before {
                self.bump_data_gen();
                self.mark_dirty();
            }
        }
    }

    pub fn child_folders(&self, root: &str, parent: Option<&str>) -> Vec<Folder> {
        let mut out: Vec<Folder> = self
            .persist
            .folders
            .iter()
            .filter(|f| f.root == root && f.parent.as_deref() == parent)
            .cloned()
            .collect();
        out.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        out
    }

    pub fn folder_breadcrumbs(&self, folder_id: &str) -> Vec<(String, String)> {
        let mut chain = Vec::new();
        let mut cur = Some(folder_id.to_string());
        let mut guard = 0;
        while let Some(id) = cur {
            guard += 1;
            if guard > 32 {
                break;
            }
            if let Some(f) = self.persist.folders.iter().find(|f| f.id == id) {
                chain.push((f.id.clone(), f.name.clone()));
                cur = f.parent.clone();
            } else {
                break;
            }
        }
        chain.reverse();
        chain
    }

    /// Synchronously scans the open `Document` for every referenced Roblox asset ID.
    /// UI code should prefer [`Self::step_experience_scan`] with a per-frame time budget.
    pub fn scan_document(&mut self, doc: &Document) {
        self.step_experience_scan(doc, None);
    }

    /// Returns true if the active document has never been scanned into `experience_assets`.
    pub(crate) fn experience_needs_initial_scan(&self, doc: &Document) -> bool {
        self.experience_rev == u64::MAX
            || self.experience_doc_id != doc.id
            || self.experience_root != doc.dom.root_ref()
    }

    /// Advances (or starts, when needed) a time-sliced incremental In-Experience scan.
    /// Returns `true` while a scan is still in progress and needs another frame slice.
    pub fn step_experience_scan(&mut self, doc: &Document, budget: Option<Duration>) -> bool {
        let doc_id = doc.id;
        let root = doc.dom.root_ref();
        let place_rev = doc.place_revision;

        // Abort an in-flight scan if invalidated or the document/root switched underneath it.
        if let Some(scan) = &self.experience_scan {
            if self.experience_rev == u64::MAX || scan.doc_id != doc_id || scan.root != root {
                self.experience_scan = None;
            }
        }

        if self.experience_scan.is_none() {
            let same_doc = self.experience_doc_id == doc_id && self.experience_root == root;
            let forced = self.experience_rev == u64::MAX || !same_doc;
            if !forced && self.experience_rev == place_rev {
                return false;
            }
            if !forced && !experience_marks_need_rescan(doc, self.experience_journal) {
                self.experience_rev = place_rev;
                self.experience_journal = doc.journal_end();
                return false;
            }
            if !forced && self.experience_scanned.is_some_and(|t| t.elapsed() < EXPERIENCE_RESCAN) {
                return false;
            }
            if !same_doc && !self.experience_assets.is_empty() {
                self.experience_assets.clear();
                self.experience_anim_count = 0;
                self.bump_data_gen();
            }
            if self.experience_rev == u64::MAX {
                self.experience_rev = u64::MAX - 1;
            }
            self.experience_scan = Some(ExperienceScan::new(doc));
        }

        let finished = if let Some(scan) = self.experience_scan.as_mut() {
            scan.step(doc, budget)
        } else {
            return false;
        };

        if finished {
            if let Some(scan) = self.experience_scan.take() {
                let doc_id = scan.doc_id;
                let root = scan.root;
                let started_place_rev = scan.started_place_rev;
                let started_journal = scan.started_journal;
                let entries = scan.finish();
                self.experience_anim_count =
                    entries.iter().filter(|a| a.kind == AssetKind::Animation).count();
                self.experience_assets = entries;
                self.experience_doc_id = doc_id;
                self.experience_root = root;
                self.experience_rev = started_place_rev;
                self.experience_journal = started_journal;
                self.experience_scanned = Some(Instant::now());
                self.bump_data_gen();
            }
            false
        } else {
            true
        }
    }

    fn active_source_len(&self) -> usize {
        match &self.persist.scope {
            Scope::Places => self.places.places.len(),
            Scope::Experience => self.experience_assets.len(),
            Scope::Local => 0,
            Scope::RecentUploads => self.persist.recent_uploads.len(),
            Scope::MyInventory { .. } => self.inventories.get("user").map_or(0, |c| c.items.len()),
            Scope::Group { group_id, .. } => {
                let key = format!("group:{group_id}");
                self.inventories.get(&key).map_or(0, |c| c.items.len())
            }
        }
    }

    /// Returns a cheaply cloned `Arc` to the cached filtered and sorted entries
    /// for the active scope, recomputing only when inputs actually changed.
    pub(crate) fn visible_entries_arc(&mut self) -> Arc<Vec<AssetEntry>> {
        let source_len = self.active_source_len();
        let cache_hit = self.visible_cache.key.as_ref().is_some_and(|k| {
            k.data_gen == self.data_gen
                && k.source_len == source_len
                && k.scope == self.persist.scope
                && k.query == self.query
                && k.sort_by == self.persist.sort_by
                && k.sort_dir == self.persist.sort_dir
                && k.ownership == self.persist.ownership
                && k.type_filters == self.persist.type_filters
        });
        if cache_hit {
            return self.visible_cache.entries.clone();
        }
        let entries = Arc::new(self.visible_entries());
        self.visible_cache.key = Some(VisibleKey {
            data_gen: self.data_gen,
            source_len,
            scope: self.persist.scope.clone(),
            query: self.query.clone(),
            sort_by: self.persist.sort_by,
            sort_dir: self.persist.sort_dir,
            ownership: self.persist.ownership,
            type_filters: self.persist.type_filters.clone(),
        });
        self.visible_cache.entries = entries.clone();
        entries
    }

    /// Returns the filtered and sorted entries for the active scope.
    pub fn visible_entries(&self) -> Vec<AssetEntry> {
        let mut list: Vec<AssetEntry> = match &self.persist.scope {
            Scope::Places => self.places.places.clone(),
            Scope::Experience => self.experience_assets.clone(),
            Scope::Local => return Vec::new(),
            Scope::RecentUploads => self.persist.recent_uploads.clone(),
            Scope::MyInventory { folder } => {
                let items = self.inventories.get("user").map(|c| c.items.as_slice()).unwrap_or(&[]);
                filter_by_folder(items, folder.as_deref(), &self.persist.folders)
            }
            Scope::Group { group_id, folder } => {
                let key = format!("group:{group_id}");
                let items = self.inventories.get(&key).map(|c| c.items.as_slice()).unwrap_or(&[]);
                filter_by_folder(items, folder.as_deref(), &self.persist.folders)
            }
        };

        // Ownership filter (applicable to Inventory scopes).
        if matches!(self.persist.scope, Scope::MyInventory { .. } | Scope::Group { .. }) {
            match self.persist.ownership {
                OwnershipFilter::All => {}
                OwnershipFilter::Creations => list.retain(|a| a.is_creation),
                OwnershipFilter::Inventory => list.retain(|a| !a.is_creation),
            }
        }

        // Asset type filter (not applied in Places view).
        if !self.persist.type_filters.is_empty() && !matches!(self.persist.scope, Scope::Places) {
            list.retain(|a| self.persist.type_filters.contains(&a.kind));
        }

        // Search query filter.
        let q = self.query.trim();
        if !q.is_empty() {
            let parsed_id = parse_asset_id(q);
            let compiled = CompiledQuery::new(q, parsed_id);
            list.retain(|a| compiled.matches(a));
            // If user typed an explicit asset ID that isn't in the current list,
            // include the direct lookup result if fetched.
            if let Some(id) = parsed_id {
                if !list.iter().any(|a| a.id == id) {
                    if let Some(Some(found)) = self.lookup_cache.get(&id) {
                        list.insert(0, found.clone());
                    }
                }
            }
        }

        // Sort (Places keeps Start Place first when sorting by Name asc).
        let dir = self.persist.sort_dir;
        let by = self.persist.sort_by;
        list.sort_by(|a, b| {
            let ord = match by {
                SortBy::Name => natural_cmp(&a.name, &b.name),
                SortBy::Modified => a.updated.cmp(&b.updated).then_with(|| natural_cmp(&a.name, &b.name)),
                SortBy::Created => a.created.cmp(&b.created).then_with(|| natural_cmp(&a.name, &b.name)),
                SortBy::AssetType => a.kind.label().cmp(b.kind.label()).then_with(|| natural_cmp(&a.name, &b.name)),
                SortBy::Creator => natural_cmp(&a.creator_name, &b.creator_name).then_with(|| natural_cmp(&a.name, &b.name)),
                SortBy::Id => a.id.cmp(&b.id),
                SortBy::Uses => a.usages.len().cmp(&b.usages.len()),
            };
            match dir {
                SortDir::Asc => ord,
                SortDir::Desc => ord.reverse(),
            }
        });
        if matches!(self.persist.scope, Scope::Places) {
            list.sort_by_key(|a| !a.is_start_place);
        }
        list
    }

    pub fn active_filter_count(&self) -> usize {
        if self.persist.scope == Scope::Local {
            return self.local.filters.len();
        }
        let mut n = self.persist.type_filters.len();
        if self.persist.ownership != OwnershipFilter::All {
            n += 1;
        }
        n
    }

    pub fn find_entry(&self, id: u64) -> Option<AssetEntry> {
        if let Some(e) = self.experience_assets.iter().find(|a| a.id == id) {
            return Some(e.clone());
        }
        if let Some(e) = self.places.places.iter().find(|a| a.id == id) {
            return Some(e.clone());
        }
        if let Some(e) = self.persist.recent_uploads.iter().find(|a| a.id == id) {
            return Some(e.clone());
        }
        for cache in self.inventories.values() {
            if let Some(e) = cache.items.iter().find(|a| a.id == id) {
                return Some(e.clone());
            }
        }
        self.lookup_cache.get(&id).and_then(|o| o.clone())
    }
}

fn filter_by_folder(items: &[AssetEntry], folder_id: Option<&str>, folders: &[Folder]) -> Vec<AssetEntry> {
    let Some(fid) = folder_id else {
        return items.to_vec();
    };
    let Some(folder) = folders.iter().find(|f| f.id == fid) else {
        return Vec::new();
    };
    let set: FxHashSet<u64> = folder.asset_ids.iter().copied().collect();
    items.iter().filter(|a| set.contains(&a.id)).cloned().collect()
}

/// Parses a bare numeric asset ID or `rbxassetid://<id>` or Roblox asset URL.
/// Zero-allocation fast path so DOM scanning never allocates temporary strings.
pub fn parse_asset_id(input: &str) -> Option<u64> {
    let s = input.trim();
    let first = *s.as_bytes().first()?;
    if first.is_ascii_digit() {
        return s.parse::<u64>().ok().filter(|&id| id > 0);
    }
    if !matches!(first, b'r' | b'R' | b'h' | b'H') {
        return None;
    }
    for prefix in [
        "rbxassetid://",
        "http://www.roblox.com/asset/?id=",
        "https://www.roblox.com/asset/?id=",
        "https://create.roblox.com/store/asset/",
        "https://www.roblox.com/library/",
    ] {
        let Some(head) = s.get(..prefix.len()) else { continue };
        if head.eq_ignore_ascii_case(prefix) {
            let rest = &s[prefix.len()..];
            let digit_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digit_len > 0 {
                if let Ok(id) = rest[..digit_len].parse::<u64>() {
                    if id > 0 {
                        return Some(id);
                    }
                }
            }
            return None;
        }
    }
    None
}

/// Case-insensitive ASCII substring search without allocating a lowercased copy.
#[inline]
pub(super) fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    let first = n[0];
    let last_start = h.len() - n.len();
    let mut i = 0;
    while i <= last_start {
        if h[i].to_ascii_lowercase() == first {
            let mut j = 1;
            while j < n.len() && h[i + j].to_ascii_lowercase() == n[j] {
                j += 1;
            }
            if j == n.len() {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Checks whether the decimal representation of `id` contains `needle` without allocating.
#[inline]
pub(super) fn id_contains_str(mut id: u64, needle: &str) -> bool {
    if !needle.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let mut buf = [0u8; 20];
    let mut pos = buf.len();
    if id == 0 {
        pos -= 1;
        buf[pos] = b'0';
    } else {
        while id > 0 {
            pos -= 1;
            buf[pos] = b'0' + (id % 10) as u8;
            id /= 10;
        }
    }
    let s = std::str::from_utf8(&buf[pos..]).unwrap_or("");
    s.contains(needle)
}

enum QueryTerm {
    Type(String),
    Creator(String),
    Any(String),
}

struct CompiledQuery {
    parsed_id: Option<u64>,
    terms: Vec<QueryTerm>,
}

impl CompiledQuery {
    fn new(raw_query: &str, parsed_id: Option<u64>) -> Self {
        let lower = raw_query.to_ascii_lowercase();
        let terms = lower
            .split_whitespace()
            .map(|token| {
                if let Some(t) = token.strip_prefix("type:") {
                    QueryTerm::Type(t.to_string())
                } else if let Some(c) = token.strip_prefix("creator:") {
                    QueryTerm::Creator(c.to_string())
                } else {
                    QueryTerm::Any(token.to_string())
                }
            })
            .collect();
        Self { parsed_id, terms }
    }

    fn matches(&self, a: &AssetEntry) -> bool {
        if let Some(id) = self.parsed_id {
            if a.id == id {
                return true;
            }
        }
        for term in &self.terms {
            match term {
                QueryTerm::Type(t) => {
                    if !contains_ascii_ci(a.kind.label(), t) && !contains_ascii_ci(a.kind.plural(), t) {
                        return false;
                    }
                }
                QueryTerm::Creator(c) => {
                    if !contains_ascii_ci(&a.creator_name, c) {
                        return false;
                    }
                }
                QueryTerm::Any(token) => {
                    let hit = contains_ascii_ci(&a.name, token)
                        || contains_ascii_ci(&a.creator_name, token)
                        || contains_ascii_ci(a.kind.label(), token)
                        || id_contains_str(a.id, token);
                    if !hit {
                        return false;
                    }
                }
            }
        }
        true
    }
}

/// Natural alphanumeric comparison (case-insensitive): "Part 2" < "Part 11".
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ia = a.chars().peekable();
    let mut ib = b.chars().peekable();
    loop {
        match (ia.peek().copied(), ib.peek().copied()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(ca), Some(cb)) if ca.is_ascii_digit() && cb.is_ascii_digit() => {
                let mut na: u128 = 0;
                let mut la = 0usize;
                while let Some(c) = ia.peek().copied().filter(|c| c.is_ascii_digit()) {
                    na = na.saturating_mul(10).saturating_add((c as u8 - b'0') as u128);
                    la += 1;
                    ia.next();
                }
                let mut nb: u128 = 0;
                let mut lb = 0usize;
                while let Some(c) = ib.peek().copied().filter(|c| c.is_ascii_digit()) {
                    nb = nb.saturating_mul(10).saturating_add((c as u8 - b'0') as u128);
                    lb += 1;
                    ib.next();
                }
                let ord = na.cmp(&nb).then_with(|| la.cmp(&lb));
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            (Some(ca), Some(cb)) => {
                let ord = ca.to_ascii_lowercase().cmp(&cb.to_ascii_lowercase());
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
                ia.next();
                ib.next();
            }
        }
    }
}

#[inline]
fn extract_prop_asset_id(pname: &str, val: &Variant) -> Option<u64> {
    let raw_str: Option<&str> = match val {
        Variant::Content(c) => c.as_uri(),
        Variant::ContentId(c) => Some(c.as_str()),
        Variant::String(s)
            if pname.ends_with("Id")
                || pname == "AnimationContent"
                || pname.contains("Texture")
                || pname == "Image" =>
        {
            Some(s.as_str())
        }
        _ => None,
    };
    raw_str.and_then(parse_asset_id)
}

#[inline]
fn record_dom_usage(
    map: &mut FxHashMap<u64, ScanAcc>,
    id: u64,
    class: &str,
    pname: &str,
    inst_name: &str,
    r: Ref,
) {
    let entry = map.entry(id).or_insert_with(|| ScanAcc {
        kind: infer_dom_asset_kind(class, pname),
        name: format!("{inst_name} ({id})"),
        usages: Vec::new(),
    });
    // DFS visits each instance once and scans all of its properties consecutively,
    // so checking the last pushed Ref deduplicates in O(1) instead of O(N).
    if entry.usages.last() != Some(&r) {
        entry.usages.push(r);
    }
}

fn experience_scan_roots(doc: &Document) -> Vec<Ref> {
    let root_ref = doc.dom.root_ref();
    let Some(root) = doc.dom.get_by_ref(root_ref) else {
        return Vec::new();
    };
    let mut roots = Vec::with_capacity(root.children().len());
    for &c in root.children().iter().rev() {
        if let Some(inst) = doc.dom.get_by_ref(c) {
            if UNSAVED_SERVICES.contains(&inst.class.as_str()) {
                continue;
            }
            roots.push(c);
        }
    }
    roots
}

fn prop_val_may_hold_asset(pname: &str, val: Option<&Variant>) -> bool {
    match val {
        None => true,
        Some(Variant::Content(_) | Variant::ContentId(_)) => true,
        Some(Variant::String(_)) => {
            pname.ends_with("Id")
                || pname == "AnimationContent"
                || pname.contains("Texture")
                || pname == "Image"
        }
        Some(_) => false,
    }
}

fn experience_marks_need_rescan(doc: &Document, since_journal: u64) -> bool {
    let Some(marks) = doc.marks_since(since_journal) else {
        return true;
    };
    for &mark in marks {
        match mark {
            Mark::Tree(_) => return true,
            Mark::Prop(r, prop) => {
                let val = doc.dom.get_by_ref(r).and_then(|i| i.properties.get(&prop));
                if prop_val_may_hold_asset(prop.as_str(), val) {
                    return true;
                }
            }
        }
    }
    false
}

/// Scans all saved-service instances in `doc` and extracts every referenced Roblox asset.
pub fn scan_dom_assets(doc: &Document) -> Vec<AssetEntry> {
    let mut scan = ExperienceScan::new(doc);
    scan.step(doc, None);
    scan.finish()
}

fn infer_dom_asset_kind(class: &str, prop: &str) -> AssetKind {
    match (class, prop) {
        ("Sound", _) | (_, "SoundId") => AssetKind::Audio,
        ("Animation" | "AnimationPlayer", _) | (_, "AnimationId" | "AnimationContent") => AssetKind::Animation,
        ("VideoFrame", _) | (_, "Video") => AssetKind::Video,
        ("PackageLink", _) | (_, "PackageId") => AssetKind::Package,
        (_, "MeshId") => AssetKind::MeshPart,
        ("Decal" | "Texture" | "ImageLabel" | "ImageButton" | "Sky" | "ParticleEmitter" | "Beam" | "Trail"
        | "SurfaceAppearance" | "Shirt" | "Pants" | "ShirtGraphic" | "MaterialVariant", _) => AssetKind::Image,
        (_, p) if p.contains("Texture") || p.contains("Image") || p.ends_with("Map") => AssetKind::Image,
        _ => AssetKind::Model,
    }
}

fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

#[cfg(not(target_arch = "wasm32"))]
fn persist_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("rustudio").join("asset_manager.json"))
}

#[cfg(not(target_arch = "wasm32"))]
fn load_persist() -> Persist {
    let Some(p) = persist_path() else { return Persist::default() };
    std::fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

#[cfg(target_arch = "wasm32")]
fn load_persist() -> Persist {
    rustudio_account::store::load_str("rustudio_asset_manager")
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

#[cfg(not(target_arch = "wasm32"))]
fn save_persist(p: &Persist) {
    let Some(path) = persist_path() else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(p) {
        let _ = std::fs::write(path, json);
    }
}

#[cfg(target_arch = "wasm32")]
fn save_persist(p: &Persist) {
    if let Ok(json) = serde_json::to_string(p) {
        rustudio_account::store::save_str("rustudio_asset_manager", &json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_sorting_orders_numbers_properly() {
        let mut names = vec!["Part 11", "Part 2", "Part 1", "part 10", "Asset"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, vec!["Asset", "Part 1", "Part 2", "part 10", "Part 11"]);
    }

    #[test]
    fn parse_asset_ids_handles_uris_and_numbers() {
        assert_eq!(parse_asset_id("123456"), Some(123456));
        assert_eq!(parse_asset_id("rbxassetid://987654321"), Some(987654321));
        assert_eq!(parse_asset_id("http://www.roblox.com/asset/?id=42"), Some(42));
        assert_eq!(parse_asset_id("https://create.roblox.com/store/asset/555123/My-Model"), Some(555123));
        assert_eq!(parse_asset_id("not-an-id"), None);
        assert_eq!(parse_asset_id("0"), None);
    }

    #[test]
    fn folder_hierarchy_create_rename_delete_and_membership() {
        let mut am = AssetManager::default();
        am.persist.folders.clear();
        let root_id = am.create_folder("user".into(), None, "Props".into());
        let child_id = am.create_folder("user".into(), Some(root_id.clone()), "Trees".into());
        am.add_asset_to_folder(100, &child_id);
        am.add_asset_to_folder(100, &child_id);
        assert_eq!(am.persist.folders.iter().find(|f| f.id == child_id).unwrap().asset_ids, vec![100]);
        assert_eq!(am.folder_breadcrumbs(&child_id), vec![(root_id.clone(), "Props".into()), (child_id.clone(), "Trees".into())]);
        am.rename_folder(&child_id, "Pine Trees".into());
        assert_eq!(am.persist.folders.iter().find(|f| f.id == child_id).unwrap().name, "Pine Trees");
        am.remove_asset_from_folder(100, &child_id);
        assert!(am.persist.folders.iter().find(|f| f.id == child_id).unwrap().asset_ids.is_empty());
        am.delete_folder(&root_id);
        assert!(am.persist.folders.is_empty());
    }

    #[test]
    fn classify_import_bytes_handles_supported_and_unknown_formats() {
        let png = api::classify_import_bytes("hero.PNG", vec![1, 2, 3, 4]).unwrap();
        assert_eq!(png.display_name, "hero");
        assert_eq!(png.kind, AssetKind::Image);
        assert_eq!(png.asset_type, "Decal");
        assert_eq!(png.mime, "image/png");
        assert_eq!(png.size_bytes, 4);
        assert_eq!(png.bytes.as_deref(), Some(&[1, 2, 3, 4][..]));

        let model = api::classify_import_bytes("tree.rbxm", vec![9; 12]).unwrap();
        assert_eq!(model.kind, AssetKind::Model);
        assert_eq!(model.asset_type, "Model");
        assert_eq!(model.size_bytes, 12);

        let audio = api::classify_import_bytes("bgm.ogg", vec![0; 8]).unwrap();
        assert_eq!(audio.kind, AssetKind::Audio);

        let mesh = api::classify_import_bytes("rock.glb", vec![0; 16]).unwrap();
        assert_eq!(mesh.kind, AssetKind::MeshPart);

        let zip = api::classify_import_bytes("bundle.zip", vec![0x50, 0x4B, 0x03, 0x04]).unwrap();
        assert_eq!(zip.kind, AssetKind::Model);
        assert_eq!(zip.mime, "application/zip");

        assert!(api::classify_import_bytes("notes.txt", vec![1, 2]).is_none());

        let gltf_json = br#"{"asset":{"version":"2.0"},"buffers":[{"uri":"scene.bin","byteLength":4}]}"#;
        let gltf_item = api::classify_import_bytes("scene.gltf", gltf_json.to_vec()).unwrap();
        let mut modal = ImportModal {
            items: vec![gltf_item],
            companions: HashMap::new(),
            target_group: None,
            target_folder: None,
            uploading: false,
        };
        modal.refresh_missing_companions();
        assert_eq!(modal.items[0].missing_companions, vec!["scene.bin".to_string()]);
        modal.companions.insert("scene.bin".into(), vec![1, 2, 3, 4]);
        modal.refresh_missing_companions();
        assert!(modal.items[0].missing_companions.is_empty());
    }

    #[test]
    fn place_create_and_rename_messages_update_cache_and_actions() {
        let mut am = AssetManager::default();
        am.places.universe_id = 42;
        am.places.root_place_id = Some(100);
        am.places.places = vec![AssetEntry::from_place(
            &CloudPlace { id: 100, universe_id: 42, name: "Start".into() },
            true,
        )];
        am.place_dialog = Some(PlaceDialog::Create {
            universe_id: 42,
            name: "Dungeon".into(),
            open_after: true,
            submitting: true,
            error: None,
            focus_requested: true,
        });

        // Failed create keeps dialog open with error.
        let _ = am.pool.tx.send(Msg::PlaceCreated {
            universe_id: 42,
            name: "Dungeon".into(),
            open_after: true,
            result: Err("HTTP 403".into()),
        });
        assert!(am.poll());
        match &am.place_dialog {
            Some(PlaceDialog::Create { submitting, error, .. }) => {
                assert!(!submitting);
                assert_eq!(error.as_deref(), Some("HTTP 403"));
            }
            other => panic!("expected Create dialog with error, got {other:?}"),
        }

        // Successful create closes dialog, inserts sub-place, selects it, and queues OpenPlace.
        let _ = am.pool.tx.send(Msg::PlaceCreated {
            universe_id: 42,
            name: "Dungeon".into(),
            open_after: true,
            result: Ok((200, None)),
        });
        assert!(am.poll());
        assert!(am.place_dialog.is_none());
        assert_eq!(am.selected, vec![200]);
        let sub = am.places.places.iter().find(|p| p.id == 200).unwrap();
        assert_eq!(sub.name, "Dungeon");
        assert!(!sub.is_start_place);
        assert!(am.actions.iter().any(|a| matches!(a, Action::OpenPlace(200))));

        // Created without its name: the dialog closes too, or its button
        // would create a second place.
        am.place_dialog = Some(PlaceDialog::Create {
            universe_id: 42,
            name: "Bad name".into(),
            open_after: false,
            submitting: true,
            error: None,
            focus_requested: true,
        });
        let _ = am.pool.tx.send(Msg::PlaceCreated {
            universe_id: 42,
            name: "Bad name".into(),
            open_after: false,
            result: Ok((201, Some("Place 201 was created, but its name was refused".into()))),
        });
        assert!(am.poll());
        assert!(am.place_dialog.is_none());
        assert!(am.places.places.iter().any(|p| p.id == 201));
        assert!(am.log.iter().any(|(bad, line)| *bad && line.contains("its name was refused")));

        // Successful rename updates cached entry and emits PlaceRenamed.
        am.place_dialog = Some(PlaceDialog::Rename {
            universe_id: 42,
            place_id: 200,
            name: "Boss Arena".into(),
            submitting: true,
            error: None,
            focus_requested: true,
        });
        let _ = am.pool.tx.send(Msg::PlaceRenamed {
            universe_id: 42,
            place_id: 200,
            name: "Boss Arena".into(),
            result: Ok(()),
        });
        assert!(am.poll());
        assert!(am.place_dialog.is_none());
        assert_eq!(am.places.places.iter().find(|p| p.id == 200).unwrap().name, "Boss Arena");
        assert!(am.actions.iter().any(|a| matches!(a, Action::PlaceRenamed { place_id: 200, name } if name == "Boss Arena")));
    }

    #[test]
    fn places_never_mislabel_first_place_as_start_when_root_unknown_and_apply_fetched_root() {
        let mut am = AssetManager::default();
        am.places.universe_id = 42;
        am.places.root_place_id = None;
        let places = vec![
            CloudPlace { id: 100, universe_id: 42, name: "Test Level".into() },
            CloudPlace { id: 200, universe_id: 42, name: "Assets".into() },
            CloudPlace { id: 300, universe_id: 42, name: "Lobby".into() },
        ];

        // Unknown root with multiple places: never guess index 0 ("Test Level").
        let _ = am.pool.tx.send(Msg::Places {
            universe_id: 42,
            result: Ok((places.clone(), None)),
        });
        assert!(am.poll());
        assert!(am.places.places.iter().all(|p| !p.is_start_place));

        // Authoritative fetched rootPlaceId marks only the true Start Place.
        let _ = am.pool.tx.send(Msg::Places {
            universe_id: 42,
            result: Ok((places, Some(300))),
        });
        assert!(am.poll());
        assert_eq!(am.places.root_place_id, Some(300));
        assert!(!am.places.places.iter().find(|p| p.id == 100).unwrap().is_start_place);
        assert!(am.places.places.iter().find(|p| p.id == 300).unwrap().is_start_place);
    }

    #[test]
    fn parse_asset_id_edge_cases() {
        assert_eq!(parse_asset_id("  12345  "), Some(12345));
        assert_eq!(parse_asset_id("RbXaSsEtId://987654321"), Some(987654321));
        assert_eq!(parse_asset_id("HTTP://WWW.ROBLOX.COM/ASSET/?ID=42&version=1"), Some(42));
        assert_eq!(parse_asset_id("https://www.roblox.com/asset/?id=777"), Some(777));
        assert_eq!(parse_asset_id("https://www.roblox.com/library/999/Name"), Some(999));
        assert_eq!(parse_asset_id("rbxasset://textures/face.png"), None);
        assert_eq!(parse_asset_id("rbxassetid://0"), None);
        assert_eq!(parse_asset_id("rbxassetid://abc"), None);
        assert_eq!(parse_asset_id(""), None);
    }

    #[test]
    fn scan_dom_assets_scales_linearly_on_50k_shared_usages_and_skips_unsaved_services() {
        use rbx_dom_weak::types::ContentId;
        use rbx_dom_weak::InstanceBuilder;

        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let core_gui = doc.dom.insert(
            doc.dom.root_ref(),
            InstanceBuilder::new("CoreGui").with_name("CoreGui"),
        );
        doc.dom.insert(
            core_gui,
            InstanceBuilder::new("ImageLabel")
                .with_name("PluginIcon")
                .with_property("Image", ContentId::from("rbxassetid://999999")),
        );

        const N: usize = 50_000;
        for i in 0..N {
            doc.dom.insert(
                ws,
                InstanceBuilder::new("MeshPart")
                    .with_name(format!("Tree{i}"))
                    .with_property("MeshId", ContentId::from("rbxassetid://111222"))
                    .with_property("TextureID", ContentId::from("rbxassetid://111222")),
            );
        }
        doc.dom.share_properties();

        let t0 = Instant::now();
        let entries = scan_dom_assets(&doc);
        let elapsed = t0.elapsed();
        eprintln!("50k shared-usage scan_dom_assets elapsed: {elapsed:?}");

        assert_eq!(entries.len(), 1, "CoreGui plugin asset must be skipped");
        assert_eq!(entries[0].id, 111222);
        assert_eq!(entries[0].usages.len(), N, "duplicate property refs on the same instance must dedupe");
        let unique: FxHashSet<Ref> = entries[0].usages.iter().copied().collect();
        assert_eq!(unique.len(), N);
        assert!(
            elapsed < Duration::from_secs(2),
            "50k shared-usage scan took {:?} (expected linear time)",
            elapsed
        );
    }

    #[test]
    fn incremental_experience_scan_matches_sync_and_skips_non_asset_edits() {
        use rbx_dom_weak::types::{ContentId, Vector3};
        use rbx_dom_weak::InstanceBuilder;

        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let part = doc.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_name("Crate")
                .with_property("MeshId", ContentId::from("rbxassetid://555"))
                .with_property("TextureID", ContentId::from("rbxassetid://666")),
        );
        for i in 0..3000 {
            doc.insert(
                ws,
                InstanceBuilder::new("Decal")
                    .with_name(format!("D{i}"))
                    .with_property("Texture", ContentId::from("rbxassetid://777")),
            );
        }
        doc.dom.share_properties();

        let sync = scan_dom_assets(&doc);
        let mut am = AssetManager::default();
        let mut slices = 0usize;
        while am.step_experience_scan(&doc, Some(Duration::from_nanos(1))) {
            slices += 1;
            assert!(slices < 10_000, "incremental scan must terminate");
        }
        assert!(slices >= 1, "tiny budget should take multiple slices on 3k instances");
        assert_eq!(am.experience_assets.len(), sync.len());
        for (a, b) in am.experience_assets.iter().zip(sync.iter()) {
            assert_eq!(a.id, b.id);
            assert_eq!(a.kind, b.kind);
            assert_eq!(a.usages.len(), b.usages.len());
        }

        // A non-asset property edit (Size) bumps place_revision, but journal fast-skip
        // must avoid starting a new DOM scan.
        am.experience_scanned = None;
        doc.set_props(
            "Resize",
            vec![(part, rbx_dom_weak::ustr("Size"), Variant::Vector3(Vector3::new(4.0, 4.0, 4.0)))],
            None,
        );
        assert!(!am.step_experience_scan(&doc, Some(Duration::from_nanos(1))));
        assert!(!am.is_experience_scanning());
        assert_eq!(am.experience_rev, doc.place_revision);

        // An asset property edit (MeshId) MUST trigger a rescan.
        am.experience_scanned = None;
        doc.set_props(
            "SwapMesh",
            vec![(part, rbx_dom_weak::ustr("MeshId"), Variant::ContentId(ContentId::from("rbxassetid://888")))],
            None,
        );
        while am.step_experience_scan(&doc, Some(Duration::from_millis(5))) {}
        assert!(am.experience_assets.iter().any(|e| e.id == 888));
        assert!(!am.experience_assets.iter().any(|e| e.id == 555));
    }

    #[test]
    fn visible_cache_reuses_arc_and_invalidates_on_changes() {
        let mut am = AssetManager::default();
        am.persist.scope = Scope::Experience;
        am.experience_assets = vec![
            AssetEntry {
                id: 10,
                name: "Part 11".into(),
                kind: AssetKind::MeshPart,
                creator_name: "Alice".into(),
                creator_id: 1,
                creator_verified: false,
                created: String::new(),
                updated: String::new(),
                description: String::new(),
                is_start_place: false,
                usages: Arc::default(),
                is_creation: false,
                raw: None,
            },
            AssetEntry {
                id: 20,
                name: "Part 2".into(),
                kind: AssetKind::Audio,
                creator_name: "Bob".into(),
                creator_id: 2,
                creator_verified: false,
                created: String::new(),
                updated: String::new(),
                description: String::new(),
                is_start_place: false,
                usages: Arc::default(),
                is_creation: false,
                raw: None,
            },
        ];
        am.bump_data_gen();

        let first = am.visible_entries_arc();
        let second = am.visible_entries_arc();
        assert!(Arc::ptr_eq(&first, &second), "unchanged state must reuse cached Arc");
        assert_eq!(first.iter().map(|e| e.id).collect::<Vec<_>>(), vec![20, 10]);

        am.query = "type:audio".into();
        let filtered = am.visible_entries_arc();
        assert!(!Arc::ptr_eq(&first, &filtered));
        assert_eq!(filtered.iter().map(|e| e.id).collect::<Vec<_>>(), vec![20]);

        am.query = "10".into();
        let by_id = am.visible_entries_arc();
        assert_eq!(by_id.iter().map(|e| e.id).collect::<Vec<_>>(), vec![10]);
    }

    #[test]
    fn scan_dom_assets_classifies_animation_content_as_animation() {
        use rbx_dom_weak::types::Content;
        use rbx_dom_weak::InstanceBuilder;
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        doc.insert(
            ws,
            InstanceBuilder::new("Animation")
                .with_name("EquipAnim")
                .with_property(
                    "AnimationContent",
                    Variant::Content(Content::from_uri("rbxassetid://14038853412")),
                ),
        );
        doc.insert(
            ws,
            InstanceBuilder::new("AnimationPlayer")
                .with_name("WalkPlayer")
                .with_property(
                    "AnimationContent",
                    Variant::Content(Content::from_uri("rbxassetid://24038853412")),
                ),
        );
        let assets = scan_dom_assets(&doc);
        let a1 = assets.iter().find(|a| a.id == 14038853412).expect("EquipAnim");
        let a2 = assets.iter().find(|a| a.id == 24038853412).expect("WalkPlayer");
        assert_eq!(a1.kind, AssetKind::Animation);
        assert_eq!(a2.kind, AssetKind::Animation);
    }
}
