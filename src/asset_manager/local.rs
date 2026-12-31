//! Local files and explicit ID fallbacks. Never feed them to the inventory,
//! delivery or permission APIs. Only a confirmed selection enters the pool.
use super::{
    contains_ascii_ci, natural_cmp, Action, AssetKind, AssetManager, Scope, SortBy, SortDir,
    ViewMode,
};
use crate::app::{Editor, Tab};
use egui::{Color32, Rect, Vec2};
use rbx_dom_weak::types::Variant;
use rustudio_account::{cloud::UploadedAsset, CloudApi, Endpoints};
use rustudio_core::{
    doc::{Document, Mark},
    local_assets::{self, Kind, LocalAsset, NativeMesh, PreparedMesh, Upload},
    mesh,
    time::{Duration, Instant},
};

const LOCAL_RESCAN: Duration = Duration::from_secs(1);
use rustudio_engine::theme;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{channel, Receiver, Sender, TryRecvError},
        Arc,
    },
};

#[cfg(not(target_arch = "wasm32"))]
const UPLOAD_CONCURRENCY: usize = 8;
const PACK_MAX_TRIS: usize = 32_000;
const PACK_MAX_MESHES: usize = 32;
const PACK_MAX_BYTES: usize = 5_500_000;
/// Roblox's GLB importer clamps any scene whose bounding extent exceeds 2048
/// studs, which would shrink every other mesh in the same pack. Keep oversized
/// meshes (or packs whose combined span would exceed this) in separate uploads.
const PACK_MAX_EXTENT: f32 = 2000.0;

// Save As can change the base of every relative path without editing a property.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    document: u64,
    revision: u64,
    folder: Option<PathBuf>,
    journal: u64,
}

impl Stamp {
    fn matches(&self, doc: &Document) -> bool {
        self.document == doc.id
            && self.revision == doc.place_revision
            && self.folder.as_deref() == doc.path.as_deref().and_then(|p| p.parent())
    }

    fn same_doc_and_folder(&self, doc: &Document) -> bool {
        self.document == doc.id
            && self.folder.as_deref() == doc.path.as_deref().and_then(|p| p.parent())
    }
}

fn local_marks_need_rescan(doc: &Document, since_journal: u64) -> bool {
    let Some(marks) = doc.marks_since(since_journal) else {
        return true;
    };
    for &mark in marks {
        match mark {
            Mark::Tree(_) => return true,
            Mark::Prop(r, prop) => {
                let pname = prop.as_str();
                if matches!(pname, "Size" | "size" | "Source") {
                    return true;
                }
                let val = doc.dom.get_by_ref(r).and_then(|i| i.properties.get(&prop));
                match val {
                    None | Some(Variant::Content(_) | Variant::ContentId(_) | Variant::String(_)) => {
                        return true;
                    }
                    Some(_) => {}
                }
            }
        }
    }
    false
}

#[cfg(not(target_arch = "wasm32"))]
struct LocalScanDone {
    gen: u64,
    stamp: Stamp,
    rows: Vec<LocalAsset>,
    warnings: Vec<local_assets::PublishWarning>,
}

#[derive(Clone, PartialEq, Eq)]
struct LocalVisibleKey {
    rows_gen: u64,
    query: String,
    filters: Vec<&'static str>,
    sort_by: SortBy,
    sort_dir: SortDir,
}

#[derive(Default)]
struct LocalVisibleCache {
    key: Option<LocalVisibleKey>,
    indices: Vec<usize>,
}

#[derive(Default)]
pub(super) struct Local {
    pub(super) stamp: Option<Stamp>,
    pub(super) rows: Vec<LocalAsset>,
    rows_gen: u64,
    pub(super) warnings: Vec<local_assets::PublishWarning>,
    pub(super) filters: Vec<&'static str>,
    pub(super) sort_by: SortBy,
    pub(super) sort_dir: SortDir,
    visible_cache: LocalVisibleCache,
    last_scanned: Option<Instant>,
    #[cfg(not(target_arch = "wasm32"))]
    scan_gen: u64,
    #[cfg(not(target_arch = "wasm32"))]
    scan_rx: Option<Receiver<LocalScanDone>>,
    focused: Option<usize>,
    selected: HashSet<usize>,
    anchor: Option<usize>,
    playing: bool,
    batch: Option<Batch>,
    // Detached receivers from cancelled/interrupted batches so late receipts
    // from already-in-flight uploads still land in `known` and `recent_uploads`.
    orphaned: Vec<OrphanedBatch>,
    // Preserve confirmed IDs for Undo and delayed Decal resolution within this session.
    known: HashMap<(Option<u64>, Kind, String), Published>,
    errors: HashMap<String, String>,
    pub(super) thumbnails: HashMap<String, Option<egui::TextureHandle>>,
}

/// Retain the parent receipt even when the child is still processing.
#[derive(Clone)]
struct Published {
    asset_id: u64,
    target: Option<u64>,
    native_mesh: Option<NativeMesh>,
    pack_node: Option<String>,
    uploaded_initial_size: Option<[f32; 3]>,
    original_mesh_extent: Option<[f32; 3]>,
}

impl Published {
    fn new(kind: Kind, created: UploadedAsset, file: &Upload, original_mesh_extent: Option<[f32; 3]>) -> Self {
        let target = match kind {
            Kind::Image => created.image_asset_id,
            Kind::Mesh => None,
            Kind::Audio => Some(created.asset_id),
        };
        Self {
            asset_id: created.asset_id,
            target,
            native_mesh: file.native_mesh(),
            pack_node: None,
            uploaded_initial_size: None,
            original_mesh_extent,
        }
    }

    fn resolve_mesh(&mut self, bytes: &[u8]) {
        match (&self.native_mesh, &self.pack_node) {
            (Some(original), _) => {
                self.target = original.matches(bytes).then_some(self.asset_id);
            }
            (None, Some(node)) => {
                if let Some(info) = local_assets::model_mesh_infos(bytes, self.asset_id)
                    .and_then(|map| map.get(node).copied())
                {
                    self.target = Some(info.id);
                    self.uploaded_initial_size = info.initial_size;
                } else {
                    self.target = None;
                }
            }
            (None, None) => {
                if let Some(info) = local_assets::model_mesh_info(bytes, self.asset_id) {
                    self.target = Some(info.id);
                    self.uploaded_initial_size = info.initial_size;
                } else {
                    self.target = None;
                }
            }
        }
    }
}

fn create_error(file: &Upload, error: String) -> String {
    if file.native_mesh().is_some() {
        format!("{error} Roblox only supports Mesh re-uploads of original Asset Delivery files. The local mesh is unchanged.")
    } else {
        error
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn download_model_with_retry(
    api: &CloudApi,
    asset_id: u64,
    cancel: Option<&AtomicBool>,
    mut try_resolve: impl FnMut(&[u8]) -> bool,
) {
    #[cfg(test)]
    let delays: &[u64] = &[];
    #[cfg(not(test))]
    let delays: &[u64] = &[150, 350, 750, 1500];
    for attempt in 0..=delays.len() {
        if let Ok((bytes, _)) = api.download(asset_id, None) {
            if try_resolve(&bytes) {
                return;
            }
        }
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return;
        }
        if let Some(&ms) = delays.get(attempt) {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
fn publish(
    api: &CloudApi,
    row: &LocalAsset,
    group: Option<u64>,
    prior: Option<Published>,
) -> Result<Published, String> {
    publish_with_cancel(api, row, group, prior, None, None, None)
}

#[cfg(not(target_arch = "wasm32"))]
fn publish_with_cancel(
    api: &CloudApi,
    row: &LocalAsset,
    group: Option<u64>,
    prior: Option<Published>,
    prepared: Option<Upload>,
    original_mesh_extent: Option<[f32; 3]>,
    cancel: Option<&AtomicBool>,
) -> Result<Published, String> {
    let kind = row.kind.clone()?;
    if !row.current() {
        return Err("File changed. Refresh Local Assets and review it again.".into());
    }
    let mut result = match prior {
        Some(saved) => saved,
        None => {
            let (file, orig_ext) = match prepared {
                Some(file) => (file, original_mesh_extent),
                None if kind == Kind::Mesh => match Upload::prepare_mesh(row)? {
                    PreparedMesh::Native(upload) => (upload, None),
                    PreparedMesh::Static(m) => {
                        let ext = (m.max - m.min).to_array();
                        (Upload::packed_mesh_glb(crate::mesh_export::local_mesh_glb(&m)?), Some(ext))
                    }
                },
                None => (Upload::prepare(row, crate::mesh_export::local_mesh_glb)?, None),
            };
            let created = api
                .upload_asset_ex_once(&file.request(&row.name, group))
                .map_err(|e| create_error(&file, e.0))?;
            Published::new(kind, created, &file, orig_ext)
        }
    };
    if result.target.is_none() {
        let id = result.asset_id;
        if kind == Kind::Mesh {
            download_model_with_retry(api, id, cancel, |bytes| {
                result.resolve_mesh(bytes);
                result.target.is_some()
            });
        } else if kind == Kind::Image {
            download_model_with_retry(api, id, cancel, |bytes| {
                result.target = local_assets::decal_image_id(bytes, id);
                result.target.is_some()
            });
        }
    }
    Ok(result)
}

/// Resolve one reviewed input on the detached Auto Setup snapshot only.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn publish_setup_dependency<'a>(
    api: &CloudApi,
    row: &'a LocalAsset,
    group: Option<u64>,
    cancel: &AtomicBool,
) -> Result<local_assets::ResolvedAsset<'a>, String> {
    let result = publish_with_cancel(api, row, group, None, None, None, Some(cancel))?;
    Ok(local_assets::ResolvedAsset {
        asset: row,
        id: result.target.ok_or_else(|| format!(
            "Roblox created asset {} but its contents could not be verified. Check Creator Dashboard before retrying.",
            result.asset_id
        ))?,
        uploaded_initial_size: result.uploaded_initial_size,
        original_mesh_extent: result.original_mesh_extent,
    })
}

/// First-fit decreasing bin packing of static single-LOD meshes into GLB packs
/// that stay comfortably under Roblox's scene triangle, mesh count, extent, and
/// single-part upload size limits.
fn plan_mesh_packs(meshes: Vec<(usize, mesh::MeshData)>) -> Vec<Vec<(usize, mesh::MeshData)>> {
    struct Bin {
        tris: usize,
        bytes: usize,
        min: glam::Vec3,
        max: glam::Vec3,
        entries: Vec<(usize, mesh::MeshData)>,
    }
    let mut sorted: Vec<_> = meshes
        .into_iter()
        .map(|(idx, m)| {
            let tris = m.positions.len() / 3;
            let bytes = crate::mesh_export::estimated_local_mesh_glb_bytes(&m);
            (idx, m, tris, bytes)
        })
        .collect();
    sorted.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));

    let mut bins: Vec<Bin> = Vec::new();
    let mut oversized: Vec<Vec<(usize, mesh::MeshData)>> = Vec::new();
    for (idx, m, tris, bytes) in sorted {
        let own_extent = (m.max - m.min).max_element();
        if !own_extent.is_finite() || own_extent > PACK_MAX_EXTENT {
            // Keep oversized meshes solo so Roblox's 2048-stud scene clamp
            // never shrinks unrelated smaller meshes in the same pack.
            oversized.push(vec![(idx, m)]);
            continue;
        }
        if let Some(bin) = bins.iter_mut().find(|b| {
            let next_min = b.min.min(m.min);
            let next_max = b.max.max(m.max);
            b.tris + tris <= PACK_MAX_TRIS
                && b.entries.len() + 1 <= PACK_MAX_MESHES
                && b.bytes + bytes <= PACK_MAX_BYTES
                && (next_max - next_min).max_element() <= PACK_MAX_EXTENT
        }) {
            bin.tris += tris;
            bin.bytes += bytes;
            bin.min = bin.min.min(m.min);
            bin.max = bin.max.max(m.max);
            bin.entries.push((idx, m));
        } else {
            let (min, max) = (m.min, m.max);
            bins.push(Bin {
                tris,
                bytes,
                min,
                max,
                entries: vec![(idx, m)],
            });
        }
    }
    let mut out: Vec<_> = bins.into_iter().map(|b| b.entries).collect();
    out.extend(oversized);
    out
}

#[cfg(not(target_arch = "wasm32"))]
enum UploadJob {
    Single {
        idx: usize,
        prepared: Option<Upload>,
        original_mesh_extent: Option<[f32; 3]>,
        /// Delivery-only retry (no POST to Roblox).
        prior_only: bool,
    },
    MeshPack {
        pack_num: usize,
        entries: Vec<(usize, mesh::MeshData)>,
    },
}

#[cfg(not(target_arch = "wasm32"))]
impl UploadJob {
    fn indices(&self) -> Vec<usize> {
        match self {
            Self::Single { idx, .. } => vec![*idx],
            Self::MeshPack { entries, .. } => entries.iter().map(|(i, _)| *i).collect(),
        }
    }

    fn posts_to_roblox(&self) -> bool {
        !matches!(self, Self::Single { prior_only: true, .. })
    }
}

enum BatchEvent {
    Planned {
        upload_jobs: usize,
        pack_count: usize,
        packed_meshes: usize,
    },
    Started(Vec<usize>),
    ItemDone {
        idx: usize,
        result: Result<Published, String>,
    },
    PackDone {
        asset_id: Option<u64>,
        display_name: String,
        items: Vec<(usize, Result<Published, String>)>,
    },
    Finished,
}

#[cfg(not(target_arch = "wasm32"))]
fn execute_mesh_pack(
    api: &CloudApi,
    items: &[LocalAsset],
    group: Option<u64>,
    pack_num: usize,
    entries: Vec<(usize, mesh::MeshData)>,
    cancel: &AtomicBool,
) -> BatchEvent {
    let display_name = format!("Mesh Pack {pack_num}");
    let mut results: Vec<(usize, Result<Published, String>)> = Vec::with_capacity(entries.len());
    let mut live: Vec<(usize, String, mesh::MeshData)> = Vec::with_capacity(entries.len());
    for (idx, mesh_data) in entries {
        if !items[idx].current() {
            results.push((idx, Err("File changed. Refresh Local Assets and review it again.".into())));
        } else {
            let node = format!("m{}", live.len());
            live.push((idx, node, mesh_data));
        }
    }
    if live.is_empty() {
        return BatchEvent::PackDone {
            asset_id: None,
            display_name,
            items: results,
        };
    }
    if live.len() == 1 {
        let (idx, _, mesh_data) = live.pop().unwrap();
        let orig_ext = (mesh_data.max - mesh_data.min).to_array();
        let res = match crate::mesh_export::local_mesh_glb(&mesh_data) {
            Ok(glb) => publish_with_cancel(
                api,
                &items[idx],
                group,
                None,
                Some(Upload::packed_mesh_glb(glb)),
                Some(orig_ext),
                Some(cancel),
            ),
            Err(e) => Err(e),
        };
        if results.is_empty() {
            return BatchEvent::ItemDone { idx, result: res };
        }
        let asset_id = res.as_ref().ok().map(|p| p.asset_id);
        let name = items[idx].name.clone();
        results.push((idx, res));
        return BatchEvent::PackDone {
            asset_id,
            display_name: name,
            items: results,
        };
    }

    let refs: Vec<(&str, &mesh::MeshData)> = live.iter().map(|(_, n, m)| (n.as_str(), m)).collect();
    let glb = match crate::mesh_export::local_mesh_pack_glb(&refs) {
        Ok(bytes) => bytes,
        Err(e) => {
            for (idx, _, _) in live {
                results.push((idx, Err(e.clone())));
            }
            return BatchEvent::PackDone {
                asset_id: None,
                display_name,
                items: results,
            };
        }
    };
    let upload = Upload::packed_mesh_glb(glb);
    let created = match api.upload_asset_ex_once(&upload.request(&display_name, group)) {
        Ok(created) => created,
        Err(e) => {
            let msg = create_error(&upload, e.0);
            for (idx, _, _) in live {
                results.push((idx, Err(msg.clone())));
            }
            return BatchEvent::PackDone {
                asset_id: None,
                display_name,
                items: results,
            };
        }
    };

    let mut map: HashMap<String, local_assets::ResolvedMesh> = HashMap::new();
    let expected = live.len();
    download_model_with_retry(api, created.asset_id, Some(cancel), |bytes| {
        if let Some(parsed) = local_assets::model_mesh_infos(bytes, created.asset_id) {
            let complete = live.iter().all(|(_, node, _)| parsed.contains_key(node));
            map = parsed;
            return complete || (!map.is_empty() && map.len() >= expected);
        }
        false
    });

    for (idx, node, mesh_data) in live {
        let info = map.get(&node).copied();
        results.push((
            idx,
            Ok(Published {
                asset_id: created.asset_id,
                target: info.map(|i| i.id),
                native_mesh: None,
                pack_node: Some(node),
                uploaded_initial_size: info.and_then(|i| i.initial_size),
                original_mesh_extent: Some((mesh_data.max - mesh_data.min).to_array()),
            }),
        ));
    }
    BatchEvent::PackDone {
        asset_id: Some(created.asset_id),
        display_name,
        items: results,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_upload_batch(
    session: rustudio_account::Session,
    endpoints: Endpoints,
    items: Vec<LocalAsset>,
    priors: Vec<Option<Published>>,
    group: Option<u64>,
    cancel: Arc<AtomicBool>,
    tx: Sender<BatchEvent>,
    notify: Arc<dyn Fn() + Send + Sync>,
) {
    let send = |ev: BatchEvent| {
        let _ = tx.send(ev);
        notify();
    };

    let mut jobs: Vec<UploadJob> = Vec::new();
    let mut static_meshes: Vec<(usize, mesh::MeshData)> = Vec::new();
    for (idx, row) in items.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            send(BatchEvent::Finished);
            return;
        }
        let prior = priors.get(idx).and_then(Clone::clone);
        if prior.is_some() {
            jobs.push(UploadJob::Single {
                idx,
                prepared: None,
                original_mesh_extent: None,
                prior_only: true,
            });
            continue;
        }
        match &row.kind {
            Ok(Kind::Mesh) => match Upload::prepare_mesh(row) {
                Ok(PreparedMesh::Native(upload)) => {
                    jobs.push(UploadJob::Single {
                        idx,
                        prepared: Some(upload),
                        original_mesh_extent: None,
                        prior_only: false,
                    });
                }
                Ok(PreparedMesh::Static(mesh_data)) => {
                    match crate::mesh_export::validate_local_static_mesh(&mesh_data) {
                        Ok(()) => static_meshes.push((idx, mesh_data)),
                        Err(err) => send(BatchEvent::ItemDone { idx, result: Err(err) }),
                    }
                }
                Err(err) => send(BatchEvent::ItemDone { idx, result: Err(err) }),
            },
            Ok(Kind::Image | Kind::Audio) => {
                jobs.push(UploadJob::Single {
                    idx,
                    prepared: None,
                    original_mesh_extent: None,
                    prior_only: false,
                });
            }
            Err(err) => send(BatchEvent::ItemDone {
                idx,
                result: Err(err.clone()),
            }),
        }
    }

    let mut pack_count = 0usize;
    let mut packed_meshes = 0usize;
    for bin in plan_mesh_packs(static_meshes) {
        if bin.len() == 1 {
            let (idx, mesh_data) = bin.into_iter().next().unwrap();
            let orig_ext = (mesh_data.max - mesh_data.min).to_array();
            match crate::mesh_export::local_mesh_glb(&mesh_data) {
                Ok(glb) => jobs.push(UploadJob::Single {
                    idx,
                    prepared: Some(Upload::packed_mesh_glb(glb)),
                    original_mesh_extent: Some(orig_ext),
                    prior_only: false,
                }),
                Err(err) => send(BatchEvent::ItemDone { idx, result: Err(err) }),
            }
        } else {
            pack_count += 1;
            packed_meshes += bin.len();
            jobs.push(UploadJob::MeshPack {
                pack_num: pack_count,
                entries: bin,
            });
        }
    }

    if jobs.is_empty() || cancel.load(Ordering::Relaxed) {
        send(BatchEvent::Finished);
        return;
    }

    send(BatchEvent::Planned {
        upload_jobs: jobs.len(),
        pack_count,
        packed_meshes,
    });

    // Warm the CSRF token on one POST job before fanning out so concurrent
    // workers don't all hit a 403 CSRF challenge at the same time.
    let items = Arc::new(items);
    let priors = Arc::new(priors);
    let run_job = move |api: &CloudApi, job: UploadJob, items: &[LocalAsset], priors: &[Option<Published>], cancel: &AtomicBool, tx: &Sender<BatchEvent>, notify: &Arc<dyn Fn() + Send + Sync>| {
        let _ = tx.send(BatchEvent::Started(job.indices()));
        notify();
        let ev = match job {
            UploadJob::Single {
                idx,
                prepared,
                original_mesh_extent,
                ..
            } => {
                let prior = priors.get(idx).and_then(Clone::clone);
                let result = publish_with_cancel(
                    api,
                    &items[idx],
                    group,
                    prior,
                    prepared,
                    original_mesh_extent,
                    Some(cancel),
                );
                BatchEvent::ItemDone { idx, result }
            }
            UploadJob::MeshPack { pack_num, entries } => {
                execute_mesh_pack(api, items, group, pack_num, entries, cancel)
            }
        };
        let _ = tx.send(ev);
        notify();
    };

    if !session.csrf_token_held() && jobs.len() > 1 {
        if let Some(pos) = jobs.iter().position(UploadJob::posts_to_roblox) {
            let first = jobs.remove(pos);
            let api = CloudApi::new(session.downloader(), endpoints.clone(), None);
            run_job(&api, first, &items, &priors, &cancel, &tx, &notify);
            if cancel.load(Ordering::Relaxed) {
                send(BatchEvent::Finished);
                return;
            }
        }
    }

    if jobs.is_empty() {
        send(BatchEvent::Finished);
        return;
    }

    let workers = UPLOAD_CONCURRENCY.min(jobs.len());
    let queue: Arc<std::sync::Mutex<std::collections::VecDeque<UploadJob>>> =
        Arc::new(std::sync::Mutex::new(jobs.into()));
    let next_worker = AtomicUsize::new(0);
    let mut handles = Vec::with_capacity(workers);
    for _ in 0..workers {
        let id = next_worker.fetch_add(1, Ordering::Relaxed);
        let sess = session.downloader();
        let ep = endpoints.clone();
        let queue = queue.clone();
        let items = items.clone();
        let priors = priors.clone();
        let cancel = cancel.clone();
        let tx = tx.clone();
        let notify = notify.clone();
        if let Ok(h) = std::thread::Builder::new()
            .name(format!("local-upload-{id}"))
            .spawn(move || {
                let api = CloudApi::new(sess, ep, None);
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let Some(job) = queue.lock().unwrap().pop_front() else {
                        break;
                    };
                    run_job(&api, job, &items, &priors, &cancel, &tx, &notify);
                }
            })
        {
            handles.push(h);
        }
    }
    for h in handles {
        let _ = h.join();
    }
    send(BatchEvent::Finished);
}

struct OrphanedBatch {
    account: u64,
    group: Option<u64>,
    items: Vec<LocalAsset>,
    rx: Receiver<BatchEvent>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ResolvedItem {
    idx: usize,
    id: u64,
    uploaded_initial_size: Option<[f32; 3]>,
    original_mesh_extent: Option<[f32; 3]>,
}

struct Batch {
    stamp: Stamp,
    account: u64,
    group: Option<u64>,
    items: Vec<LocalAsset>,
    confirmed: bool,
    started: bool,
    cancel: Arc<AtomicBool>,
    rx: Option<Receiver<BatchEvent>>,
    in_flight: HashSet<usize>,
    completed: usize,
    resolved: Vec<ResolvedItem>,
    upload_jobs: Option<usize>,
    pack_count: usize,
    packed_meshes: usize,
}

impl Local {
    pub(super) fn account_changed(&mut self) {
        self.focused = None;
        self.anchor = None;
        self.known.clear();
        self.errors.clear();
        self.selected.clear();
    }

    fn apply_scan_results(
        &mut self,
        stamp: Stamp,
        rows: Vec<LocalAsset>,
        warnings: Vec<local_assets::PublishWarning>,
    ) {
        self.rows = rows;
        self.rows_gen = self.rows_gen.wrapping_add(1);
        self.warnings = warnings;
        self.stamp = Some(stamp);
        self.last_scanned = Some(Instant::now());
        self.selected.clear();
        self.focused = None;
        self.anchor = None;
        let keys: HashSet<_> = self.rows.iter().map(LocalAsset::key).collect();
        self.thumbnails.retain(|k, _| keys.contains(k.as_str()));
        self.errors.retain(|k, _| keys.contains(k.as_str()));
    }

    pub(super) fn invalidate(&mut self) {
        self.stamp = None;
        self.last_scanned = None;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.scan_rx = None;
            self.scan_gen = self.scan_gen.wrapping_add(1);
        }
    }

    pub(super) fn is_scanning(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.scan_rx.is_some()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    pub(super) fn poll(&mut self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(rx) = self.scan_rx.take() else {
                return false;
            };
            match rx.try_recv() {
                Ok(done) => {
                    if done.gen == self.scan_gen {
                        self.apply_scan_results(done.stamp, done.rows, done.warnings);
                        return true;
                    }
                    false
                }
                Err(TryRecvError::Empty) => {
                    self.scan_rx = Some(rx);
                    false
                }
                Err(TryRecvError::Disconnected) => false,
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    #[cfg(any(test, target_arch = "wasm32"))]
    pub(super) fn refresh(&mut self, doc: &Document, playing: bool) {
        self.playing = playing;
        if playing {
            return;
        }
        if let Some(stamp) = self.stamp.as_mut() {
            if stamp.matches(doc) {
                return;
            }
            if stamp.same_doc_and_folder(doc) && !local_marks_need_rescan(doc, stamp.journal) {
                stamp.revision = doc.place_revision;
                stamp.journal = doc.journal_end();
                return;
            }
        }
        let folder = doc.path.as_deref().and_then(|p| p.parent());
        let snap = doc.save_snapshot_async();
        let rows = local_assets::scan_in(&snap, folder);
        let warnings = local_assets::publish_warnings(&snap);
        let stamp = Stamp {
            document: doc.id,
            revision: doc.place_revision,
            folder: folder.map(PathBuf::from),
            journal: doc.journal_end(),
        };
        self.apply_scan_results(stamp, rows, warnings);
    }

    /// Non-blocking refresh for UI frames: journal-filtered, debounced, and
    /// offloaded to a background worker on native platforms.
    pub(super) fn refresh_async(&mut self, doc: &Document, playing: bool, ctx: &egui::Context) {
        self.playing = playing;
        self.poll();
        if playing {
            return;
        }
        if let Some(stamp) = self.stamp.as_mut() {
            if stamp.matches(doc) {
                return;
            }
            if stamp.same_doc_and_folder(doc) && !local_marks_need_rescan(doc, stamp.journal) {
                stamp.revision = doc.place_revision;
                stamp.journal = doc.journal_end();
                return;
            }
            if stamp.same_doc_and_folder(doc)
                && self.last_scanned.is_some_and(|t| t.elapsed() < LOCAL_RESCAN)
            {
                return;
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.scan_rx.is_some() {
                return;
            }
            let folder = doc.path.as_deref().and_then(|p| p.parent()).map(PathBuf::from);
            if self.stamp.as_ref().is_some_and(|s| !s.same_doc_and_folder(doc)) {
                self.rows.clear();
                self.warnings.clear();
                self.rows_gen = self.rows_gen.wrapping_add(1);
                self.selected.clear();
                self.focused = None;
                self.anchor = None;
            }
            let snap = doc.save_snapshot_async();
            let stamp = Stamp {
                document: doc.id,
                revision: doc.place_revision,
                folder: folder.clone(),
                journal: doc.journal_end(),
            };
            self.scan_gen = self.scan_gen.wrapping_add(1);
            let gen = self.scan_gen;
            let (tx, rx) = channel();
            self.scan_rx = Some(rx);
            let repaint_ctx = ctx.clone();
            let _ = std::thread::Builder::new()
                .name("local-asset-scan".into())
                .spawn(move || {
                    let rows = local_assets::scan_in(&snap, folder.as_deref());
                    let warnings = local_assets::publish_warnings(&snap);
                    drop(snap);
                    let _ = tx.send(LocalScanDone {
                        gen,
                        stamp,
                        rows,
                        warnings,
                    });
                    repaint_ctx.request_repaint();
                });
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = ctx;
            self.refresh(doc, playing);
        }
    }

    pub(super) fn status(&self, count: usize, signed_in: bool) -> String {
        if let Some(b) = self.batch.as_ref().filter(|b| b.confirmed) {
            if b.upload_jobs.is_none() {
                return format!("Preparing {} uploads…", b.items.len());
            }
            if b.pack_count > 0 {
                return format!(
                    "Uploading {} of {} ({} active · {} mesh packs)…",
                    b.completed,
                    b.items.len(),
                    b.in_flight.len(),
                    b.pack_count
                );
            }
            return format!(
                "Uploading {} of {} ({} active)…",
                b.completed,
                b.items.len(),
                b.in_flight.len()
            );
        }
        if self.playing {
            return "Stop Play to manage local assets.".into();
        }
        if !signed_in {
            return format!("{count} local  ·  Sign in to upload");
        }
        format!("{} selected  ·  {count} shown", self.selected.len())
    }

    pub(super) fn draw_filters(&mut self, ui: &mut egui::Ui) {
        for kind in ["Image", "Audio", "Mesh", "Other"] {
            let count = self.rows.iter().filter(|row| label(row) == kind).count();
            let mut on = self.filters.contains(&kind);
            if ui.checkbox(&mut on, format!("{kind} ({count})")).changed() {
                if on {
                    self.filters.push(kind);
                } else {
                    self.filters.retain(|k| *k != kind);
                }
            }
        }
    }

    fn visible(&mut self, query: &str) -> Vec<usize> {
        let hit = self.visible_cache.key.as_ref().is_some_and(|k| {
            k.rows_gen == self.rows_gen
                && k.query == query
                && k.filters == self.filters
                && k.sort_by == self.sort_by
                && k.sort_dir == self.sort_dir
        });
        if hit {
            return self.visible_cache.indices.clone();
        }
        let mut visible: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                (self.filters.is_empty() || self.filters.contains(&label(r)))
                    && (query.is_empty()
                        || contains_ascii_ci(&r.name, query)
                        || contains_ascii_ci(label(r), query)
                        || contains_ascii_ci(&r.source, query))
            })
            .map(|(i, _)| i)
            .collect();
        // Only the source indices are ordered at this point. Once sorted, Shift
        // selection must use positions in the visible grid/list instead.
        self.selected.retain(|i| visible.binary_search(i).is_ok());
        self.focused = self.focused.filter(|i| visible.binary_search(i).is_ok());
        self.anchor = self.anchor.filter(|i| visible.binary_search(i).is_ok());
        visible.sort_by(|&a, &b| {
            let (a, b) = (&self.rows[a], &self.rows[b]);
            let ord = match self.sort_by {
                SortBy::AssetType => label(a).cmp(label(b)),
                SortBy::Uses => a.usages.len().cmp(&b.usages.len()),
                _ => std::cmp::Ordering::Equal,
            }
            .then_with(|| natural_cmp(&a.name, &b.name));
            if self.sort_dir == SortDir::Desc {
                ord.reverse()
            } else {
                ord
            }
        });
        self.visible_cache.key = Some(LocalVisibleKey {
            rows_gen: self.rows_gen,
            query: query.to_string(),
            filters: self.filters.clone(),
            sort_by: self.sort_by,
            sort_dir: self.sort_dir,
        });
        self.visible_cache.indices = visible.clone();
        visible
    }

    fn select(&mut self, index: usize, visible: &[usize], range: bool, toggle: bool) {
        self.focused = Some(index);
        if range {
            let position = |i| visible.iter().position(|&item| item == i);
            if let (Some(a), Some(b)) = (self.anchor.and_then(position), position(index)) {
                self.selected = visible[a.min(b)..=a.max(b)]
                    .iter()
                    .copied()
                    .filter(|&i| self.rows[i].kind.is_ok())
                    .collect();
                return;
            }
        }
        if !toggle {
            self.selected.clear();
        }
        if self.rows[index].kind.is_ok() && !self.selected.insert(index) {
            self.selected.remove(&index);
        }
        self.anchor = Some(index);
    }

    fn review(&mut self, indices: &[usize], account: u64) {
        let Some(stamp) = self.stamp.clone() else { return };
        if self.playing || self.batch.is_some() || account == 0 {
            return;
        }
        let items: Vec<_> = indices
            .iter()
            .filter_map(|&i| self.rows.get(i))
            .filter(|r| r.kind.is_ok())
            .cloned()
            .collect();
        if !items.is_empty() {
            self.batch = Some(Batch {
                stamp,
                account,
                group: None,
                items,
                confirmed: false,
                started: false,
                cancel: Arc::new(AtomicBool::new(false)),
                rx: None,
                in_flight: HashSet::new(),
                completed: 0,
                resolved: vec![],
                upload_jobs: None,
                pack_count: 0,
                packed_meshes: 0,
            });
        }
    }
}

impl Editor {
    pub(crate) fn open_local_assets(&mut self) {
        self.asset_manager.navigate(Scope::Local);
        self.asset_manager.query.clear();
        if rustudio_core::rustudio_settings::mobile_ui() {
            self.mobile_open_drawer(crate::mobile_ui::MobileDrawer::Assets);
        } else {
            self.ui.panel_requests.push((Tab::AssetManager, Some(true)));
        }
    }

    pub(super) fn local_upload_tick(&mut self, ctx: &egui::Context) {
        self.asset_manager.drain_orphaned_uploads();
        let Some(mut batch) = self.asset_manager.local.batch.take() else {
            return;
        };
        let current = self.game.account.user_id() == Some(batch.account)
            && self.asset_manager.user_id == batch.account
            && !self.game.is_playing()
            && batch.stamp.matches(&self.game.doc);
        let manager = &mut self.asset_manager;
        let local = &mut manager.local;
        if !batch.confirmed {
            if !current {
                self.warn("The place or account changed. Select local assets again.");
                return;
            }
            let groups = manager
                .groups
                .as_ref()
                .and_then(|g| g.as_ref().ok())
                .map(Vec::as_slice)
                .unwrap_or_default();
            let modal = egui::Modal::new(egui::Id::new("local_asset_upload")).show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 52.0).clamp(236.0, 405.0));
                ui.heading("Upload local assets");
                ui.label(format!("Signed in as {} ({})", manager.user_name, batch.account));
                let dest = groups.iter().find(|g| Some(g.0) == batch.group)
                    .map(|(id, name)| format!("{name} ({id})")).unwrap_or("My Inventory".into());
                ui.horizontal(|ui| {
                    ui.label("Owner");
                    egui::ComboBox::from_id_salt("local_owner").selected_text(dest).show_ui(ui, |ui| {
                        ui.selectable_value(&mut batch.group, None, "My Inventory");
                        for (id, name) in groups {
                            ui.selectable_value(&mut batch.group, Some(*id), format!("{name} ({id})"));
                        }
                    });
                });
                ui.separator();
                egui::ScrollArea::vertical().max_height(ctx.content_rect().height() * 0.32)
                    .show_rows(ui, 20., batch.items.len(), |ui, range| {
                        for row in &batch.items[range] {
                            let known = row.kind.as_ref().ok().and_then(|kind| local.known.get(&(batch.group, *kind, row.key().into())));
                            let action = known.map(|a| format!("Reuse #{}", a.asset_id))
                                .unwrap_or_else(|| label(row).to_owned());
                            let n = row.usages.len();
                            let uses = if n == 1 { "use" } else { "uses" };
                            ui.add(egui::Label::new(format!("{}  ·  {action}  ·  {n} {uses}", row.name)).truncate())
                                .on_hover_text(details(row));
                        }
                    });
                ui.separator();
                if batch.items.iter().any(|row| row.kind == Ok(Kind::Mesh)) {
                    ui.label("Static meshes are packed into Model uploads and use their inner mesh IDs. Skinned and multi-LOD meshes require original Roblox Asset Delivery files. Textures upload separately.");
                }
                ui.label("Successful uploads replace all matching uses in this place. Undo restores local references. It cannot delete assets on Roblox.");
                ui.label("Review experience permissions separately.");
                if batch.items.iter().any(|r| local.errors.contains_key(r.key())) {
                    ui.colored_label(theme::warn(), "Check your inventory before retrying an interrupted upload. It may already exist.");
                }
                ui.horizontal(|ui| {
                    if ui.button(format!("Upload and Replace ({})", batch.items.len())).clicked() {
                        batch.confirmed = true;
                    }
                    if ui.button("Cancel").clicked() { ui.close(); }
                });
            });
            if !batch.confirmed {
                if !modal.should_close() {
                    local.batch = Some(batch);
                }
                return;
            }
        }

        if !batch.started {
            if !current {
                self.warn("Upload stopped because the place or account changed. No assets were uploaded.");
                return;
            }
            let Some(session) = manager.session.as_ref().filter(|s| s.profile.id == batch.account) else {
                self.warn("Sign in again before uploading.");
                return;
            };
            let group = batch.group;
            let items = batch.items.clone();
            let priors: Vec<Option<Published>> = items
                .iter()
                .map(|row| {
                    row.kind
                        .as_ref()
                        .ok()
                        .and_then(|kind| local.known.get(&(group, *kind, row.key().into())).cloned())
                })
                .collect();
            let (tx, rx) = channel();
            let cancel = batch.cancel.clone();
            let repaint_ctx = ctx.clone();
            batch.rx = Some(rx);
            batch.started = true;

            #[cfg(not(target_arch = "wasm32"))]
            {
                let sess = session.downloader();
                let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || repaint_ctx.request_repaint());
                let _ = std::thread::Builder::new()
                    .name("local-upload-coord".into())
                    .spawn(move || {
                        run_upload_batch(sess, Endpoints::default(), items, priors, group, cancel, tx, notify);
                    });
            }
            #[cfg(target_arch = "wasm32")]
            {
                let api = CloudApi::new(session.downloader(), Endpoints::default(), None);
                manager.pool.spawn_web(move |_| async move {
                    let _ = tx.send(BatchEvent::Planned {
                        upload_jobs: items.len(),
                        pack_count: 0,
                        packed_meshes: 0,
                    });
                    repaint_ctx.request_repaint();
                    for (idx, row) in items.iter().enumerate() {
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let _ = tx.send(BatchEvent::Started(vec![idx]));
                        repaint_ctx.request_repaint();
                        let prior = priors[idx].clone();
                        let result = async {
                            let kind = row.kind.clone()?;
                            if !row.current() {
                                return Err("File changed. Refresh Local Assets and review it again.".into());
                            }
                            let mut saved = match prior {
                                Some(saved) => saved,
                                None => {
                                    let (file, orig_ext) = if kind == Kind::Mesh {
                                        match Upload::prepare_mesh(row)? {
                                            PreparedMesh::Native(upload) => (upload, None),
                                            PreparedMesh::Static(m) => {
                                                let ext = (m.max - m.min).to_array();
                                                (
                                                    Upload::packed_mesh_glb(crate::mesh_export::local_mesh_glb(&m)?),
                                                    Some(ext),
                                                )
                                            }
                                        }
                                    } else {
                                        (Upload::prepare(row, crate::mesh_export::local_mesh_glb)?, None)
                                    };
                                    let created = api
                                        .upload_asset_ex_once_async(&file.request(&row.name, group))
                                        .await
                                        .map_err(|e| create_error(&file, e.0))?;
                                    Published::new(kind, created, &file, orig_ext)
                                }
                            };
                            if saved.target.is_none() {
                                let id = saved.asset_id;
                                if kind == Kind::Mesh {
                                    if let Ok((bytes, _)) = api.download_place_async(id, None).await {
                                        saved.resolve_mesh(&bytes);
                                    }
                                } else if kind == Kind::Image {
                                    if let Ok((bytes, _)) = api.download_place_async(id, None).await {
                                        saved.target = local_assets::decal_image_id(&bytes, id);
                                    }
                                    if saved.target.is_none() {
                                        saved.target = api.resolve_decal_image_id_async(id).await;
                                    }
                                }
                            }
                            Ok(saved)
                        }
                        .await;
                        let _ = tx.send(BatchEvent::ItemDone { idx, result });
                        repaint_ctx.request_repaint();
                    }
                    let _ = tx.send(BatchEvent::Finished);
                    repaint_ctx.request_repaint();
                    None
                });
            }
            local.batch = Some(batch);
            ctx.request_repaint();
            return;
        }

        let mut finished = false;
        let mut disconnected = false;
        if let Some(rx) = batch.rx.take() {
            loop {
                match rx.try_recv() {
                    Ok(BatchEvent::Planned {
                        upload_jobs,
                        pack_count,
                        packed_meshes,
                    }) => {
                        batch.upload_jobs = Some(upload_jobs);
                        batch.pack_count = pack_count;
                        batch.packed_meshes = packed_meshes;
                    }
                    Ok(BatchEvent::Started(indices)) => {
                        batch.in_flight.extend(indices);
                    }
                    Ok(BatchEvent::ItemDone { idx, result }) => {
                        batch.in_flight.remove(&idx);
                        batch.completed += 1;
                        if manager.user_id == batch.account {
                            manager.finish_local_item_at(&mut batch, idx, result, true);
                        }
                    }
                    Ok(BatchEvent::PackDone {
                        asset_id,
                        display_name,
                        items,
                    }) => {
                        if manager.user_id == batch.account {
                            if let Some(id) = asset_id {
                                manager.record_upload(
                                    id,
                                    display_name.clone(),
                                    String::new(),
                                    AssetKind::Model,
                                    batch.group,
                                );
                                manager
                                    .log
                                    .push((false, format!("{display_name} · Roblox asset {id}")));
                            }
                        }
                        for (idx, result) in items {
                            batch.in_flight.remove(&idx);
                            batch.completed += 1;
                            if manager.user_id == batch.account {
                                manager.finish_local_item_at(&mut batch, idx, result, false);
                            }
                        }
                    }
                    Ok(BatchEvent::Finished) => {
                        finished = true;
                        break;
                    }
                    Err(TryRecvError::Empty) => {
                        batch.rx = Some(rx);
                        break;
                    }
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }

        let cancelled = batch.cancel.load(Ordering::Relaxed);
        if !current {
            batch.cancel.store(true, Ordering::Relaxed);
            if let Some(rx) = batch.rx.take() {
                manager.local.orphaned.push(OrphanedBatch {
                    account: batch.account,
                    group: batch.group,
                    items: batch.items,
                    rx,
                });
            }
            self.warn("Upload stopped because the place or account changed. Check Roblox for completed uploads. No references were replaced.");
            return;
        }
        if cancelled {
            let active = batch.in_flight.len();
            if let Some(rx) = batch.rx.take() {
                manager.local.orphaned.push(OrphanedBatch {
                    account: batch.account,
                    group: batch.group,
                    items: batch.items.clone(),
                    rx,
                });
            }
            batch.resolved.sort_by_key(|r| r.idx);
            let resolved: Vec<_> = batch
                .resolved
                .iter()
                .map(|r| local_assets::ResolvedAsset {
                    asset: &batch.items[r.idx],
                    id: r.id,
                    uploaded_initial_size: r.uploaded_initial_size,
                    original_mesh_extent: r.original_mesh_extent,
                })
                .collect();
            let count = local_assets::apply_resolved(&mut self.game.doc, &resolved);
            manager.local.invalidate();
            let active_note = if active > 0 {
                format!(" {active} active upload(s) may still finish on Roblox and will be remembered for reuse.")
            } else {
                String::new()
            };
            if count > 0 {
                self.info(format!(
                    "Upload cancelled. Updated {count} local references from completed uploads.{active_note}"
                ));
            } else {
                self.info(format!(
                    "Upload cancelled. No local references were replaced.{active_note}"
                ));
            }
            return;
        }
        if finished || disconnected {
            batch.resolved.sort_by_key(|r| r.idx);
            let resolved: Vec<_> = batch
                .resolved
                .iter()
                .map(|r| local_assets::ResolvedAsset {
                    asset: &batch.items[r.idx],
                    id: r.id,
                    uploaded_initial_size: r.uploaded_initial_size,
                    original_mesh_extent: r.original_mesh_extent,
                })
                .collect();
            let count = local_assets::apply_resolved(&mut self.game.doc, &resolved);
            let failed = batch.items.len().saturating_sub(
                resolved.iter().filter(|r| r.asset.current()).count(),
            );
            if failed > 0 || disconnected {
                manager.local.invalidate();
            }
            self.info(format!("Updated {count} local references. {failed} assets remain unresolved. Review Asset Permissions before publishing."));
            return;
        }

        manager.local.batch = Some(batch);
        ctx.request_repaint_after(std::time::Duration::from_millis(80));
    }
}

fn details(row: &LocalAsset) -> String {
    match row.path() {
        Some(path) => format!("{}\n{}", row.source, path.display()),
        None => row.source.clone(),
    }
}

// Flat-shaded local geometry only. Draw on the thumbnail worker without
// inserting temporary instances, loading sibling files or contacting Roblox.
fn mesh_preview(bytes: &[u8]) -> Option<egui::ColorImage> {
    use glam::{Quat, Vec3};
    let mesh = rustudio_core::mesh::parse(bytes).ok()?;
    let view = Quat::from_rotation_x(-0.35) * Quat::from_rotation_y(-0.55);
    let center = (mesh.min + mesh.max) * 0.5;
    let radius = mesh.positions.iter().map(|p| p.distance(center)).fold(0.0, f32::max);
    if !radius.is_finite() || radius <= 0.0 {
        return None;
    }
    const N: usize = 160;
    let mut out = egui::ColorImage::filled([N, N], Color32::TRANSPARENT);
    let mut depth = vec![f32::NEG_INFINITY; N * N];
    let light = Vec3::new(-0.45, 0.7, 0.55).normalize();
    let project = |p: Vec3| {
        let p = view * (p - center) * (0.46 * N as f32 / radius);
        Vec3::new(0.5 * N as f32 + p.x, 0.5 * N as f32 - p.y, p.z)
    };
    for tri in mesh.positions.chunks_exact(3) {
        let [a, b, c] = [project(tri[0]), project(tri[1]), project(tri[2])];
        let ab = b - a;
        let ac = c - a;
        let cross = ab.cross(ac);
        if cross.z.abs() < 1e-5 {
            continue;
        }
        let n = cross.normalize() * cross.z.signum();
        let bright = (0.42 + 0.55 * Vec3::new(n.x, -n.y, n.z).dot(light)).clamp(0.24, 1.);
        let color = Color32::from_rgb((207. * bright) as u8, (221. * bright) as u8, (246. * bright) as u8);
        let lo = a.min(b).min(c).floor().as_uvec3();
        let hi = a.max(b).max(c).ceil().as_uvec3();
        for y in lo.y as usize..(hi.y as usize).min(N) {
            for x in lo.x as usize..(hi.x as usize).min(N) {
                let p = glam::vec2(x as f32 + 0.5, y as f32 + 0.5) - a.truncate();
                let u = p.perp_dot(ac.truncate()) / cross.z;
                let v = ab.truncate().perp_dot(p) / cross.z;
                if u < 0. || v < 0. || u + v > 1. {
                    continue;
                }
                let z = a.z + u * ab.z + v * ac.z;
                let i = y * N + x;
                if z > depth[i] {
                    depth[i] = z;
                    out.pixels[i] = color;
                }
            }
        }
    }
    out.pixels.iter().any(|p| p.a() != 0).then_some(out)
}

fn thumbnail(row: &LocalAsset) -> Option<egui::ColorImage> {
    let bytes = row.bytes().ok()?;
    if row.kind == Ok(Kind::Mesh) {
        return mesh_preview(&bytes);
    }
    let img = rustudio_core::texture::decode(&bytes).ok()?;
    let raw = image::RgbaImage::from_raw(img.width, img.height, img.pixels)?;
    let small = image::DynamicImage::ImageRgba8(raw).thumbnail(180, 180).to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [small.width() as usize, small.height() as usize],
        &small,
    ))
}

impl AssetManager {
    fn drain_orphaned_uploads(&mut self) {
        let mut orphaned = std::mem::take(&mut self.local.orphaned);
        orphaned.retain(|orphan| loop {
            match orphan.rx.try_recv() {
                Ok(BatchEvent::ItemDone { idx, result }) => {
                    if self.user_id == orphan.account {
                        if let Ok(upload) = result {
                            if let Some(row) = orphan.items.get(idx) {
                                if let Ok(source_kind) = row.kind {
                                    let kind = match source_kind {
                                        Kind::Image => AssetKind::Image,
                                        Kind::Audio => AssetKind::Audio,
                                        Kind::Mesh if upload.native_mesh.is_some() => AssetKind::MeshPart,
                                        Kind::Mesh => AssetKind::Model,
                                    };
                                    self.record_upload(upload.asset_id, row.name.clone(), String::new(), kind, orphan.group);
                                    self.local.known.insert((orphan.group, source_kind, row.key().into()), upload);
                                }
                            }
                        }
                    }
                }
                Ok(BatchEvent::PackDone { asset_id, display_name, items }) => {
                    if self.user_id == orphan.account {
                        if let Some(id) = asset_id {
                            self.record_upload(id, display_name, String::new(), AssetKind::Model, orphan.group);
                        }
                        for (idx, result) in items {
                            if let Ok(upload) = result {
                                if let Some(row) = orphan.items.get(idx) {
                                    if let Ok(source_kind) = row.kind {
                                        self.local.known.insert((orphan.group, source_kind, row.key().into()), upload);
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(BatchEvent::Planned { .. } | BatchEvent::Started(_)) => {}
                Ok(BatchEvent::Finished) | Err(TryRecvError::Disconnected) => break false,
                Err(TryRecvError::Empty) => break true,
            }
        });
        self.local.orphaned = orphaned;
    }

    fn finish_local_item_at(
        &mut self,
        batch: &mut Batch,
        idx: usize,
        result: Result<Published, String>,
        record_asset: bool,
    ) {
        let row = &batch.items[idx];
        let upload = match result {
            Err(error) => {
                self.log.push((true, format!("{} · {error}", row.name)));
                self.local.errors.insert(row.key().into(), error);
                return;
            }
            Ok(upload) => upload,
        };
        let Ok(source_kind) = row.kind else { return };
        let kind = match source_kind {
            Kind::Image => AssetKind::Image,
            Kind::Audio => AssetKind::Audio,
            Kind::Mesh if upload.native_mesh.is_some() => AssetKind::MeshPart,
            Kind::Mesh => AssetKind::Model,
        };
        if let Some(id) = upload.target {
            batch.resolved.push(ResolvedItem {
                idx,
                id,
                uploaded_initial_size: upload.uploaded_initial_size,
                original_mesh_extent: upload.original_mesh_extent,
            });
            self.local.errors.remove(row.key());
        } else {
            let reason = if upload.native_mesh.is_some() {
                format!("Mesh #{} is unavailable or differs from the original. Kept the local mesh. Retry to check delivery without uploading again.", upload.asset_id)
            } else if source_kind == Kind::Mesh {
                format!("Model #{} has no single usable mesh ID yet. Retry to check this model again without uploading another copy.", upload.asset_id)
            } else {
                format!("Decal #{} is processing. Retry to check its image ID.", upload.asset_id)
            };
            self.local.errors.insert(row.key().into(), reason);
        }
        if record_asset {
            self.record_upload(upload.asset_id, row.name.clone(), String::new(), kind, batch.group);
            self.log
                .push((false, format!("{} · Roblox asset {}", row.name, upload.asset_id)));
        }
        self.local
            .known
            .insert((batch.group, source_kind, row.key().into()), upload);
    }

    pub(super) fn draw_local_details(&mut self, ui: &mut egui::Ui, dctx: &super::ui::DrawCtx<'_>) {
        let local = &self.local;
        let Some(row) = local.focused.and_then(|i| local.rows.get(i)).filter(|_| !local.playing) else {
            ui.weak("Select a local asset to view its details.");
            return;
        };
        egui::ScrollArea::vertical().id_salt("local_details").show(ui, |ui| {
            ui.strong(&row.name);
            ui.weak(format!(
                "{}  ·  {} {}",
                label(row),
                row.usages.len(),
                if row.usages.len() == 1 { "use" } else { "uses" }
            ));
            if let Some(Some(texture)) = local.thumbnails.get(row.key()) {
                let size = texture.size_vec2();
                ui.vertical_centered(|ui| {
                    ui.image((texture.id(), size * (ui.available_width().min(144.) / size.max_elem())));
                });
            }
            if let Some(msg) = row.kind.as_ref().err().or_else(|| local.errors.get(row.key())) {
                ui.colored_label(theme::warn(), msg);
            }
            ui.add(egui::Label::new(details(row)).wrap().selectable(true));
            ui.separator();
            if ui.button("Select Usages").clicked() {
                self.actions.push(Action::SelectInstances(row.usages.clone()));
            }
            const MAX_DETAIL_USAGES: usize = 20;
            for &id in row.usages.iter().take(MAX_DETAIL_USAGES) {
                if ui.link((dctx.instance_name)(id)).clicked() {
                    self.actions.push(Action::SelectInstances(vec![id]));
                }
            }
            if row.usages.len() > MAX_DETAIL_USAGES {
                ui.weak(format!(
                    "… and {} more (click Select Usages to select all)",
                    row.usages.len() - MAX_DETAIL_USAGES
                ));
            }
        });
    }

    pub(super) fn draw_local(&mut self, ui: &mut egui::Ui, rect: Rect, footer: Rect) {
        ui.painter().rect_filled(footer, 0., theme::panel_dark());
        let mut bottom = ui.new_child(egui::UiBuilder::new().max_rect(footer.shrink2(Vec2::new(7., 4.))));
        let mut panel = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(Vec2::new(5., 2.))));
        panel.set_clip_rect(panel.clip_rect().intersect(rect));
        let ui = &mut panel;
        let local = &mut self.local;
        if local.playing {
            ui.label("Stop Play to view local assets.");
            return;
        }
        let query = self.query.trim().to_lowercase();
        let visible = local.visible(&query);
        if !local.warnings.is_empty() {
            egui::Frame::group(ui.style())
                .fill(theme::panel_dark())
                .inner_margin(egui::Margin::symmetric(6, 4))
                .show(ui, |ui| {
                    ui.colored_label(
                        theme::warn(),
                        format!(
                            "Roblox publish warnings ({}):",
                            local.warnings.len()
                        ),
                    );
                    for w in local.warnings.iter().take(4) {
                        if ui
                            .add(
                                egui::Label::new(
                                    egui::RichText::new(&w.message)
                                        .size(11.)
                                        .color(theme::warn()),
                                )
                                .wrap()
                                .sense(egui::Sense::click()),
                            )
                            .on_hover_text("Click to select instance")
                            .clicked()
                        {
                            self.actions.push(Action::SelectInstances(vec![w.instance]));
                        }
                    }
                    if local.warnings.len() > 4 {
                        ui.weak(format!(
                            "… and {} more (also logged on Save/Publish to Roblox).",
                            local.warnings.len() - 4
                        ));
                    }
                });
            ui.add_space(4.);
        }
        if local.rows.is_empty() && local.is_scanning() {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.3).max(16.));
                ui.spinner();
                ui.add_space(6.);
                ui.weak("Scanning local assets…");
            });
            return;
        }
        if local.rows.is_empty() && rect.height() < 155. {
            ui.label("No local assets in this place.");
            ui.label("Choose Import, then Insert Locally.");
            return;
        }
        if local.rows.is_empty() {
            super::ui::draw_empty_state(
                ui,
                "folder",
                "No local assets",
                "Import files and choose Insert Locally to use them in this place.",
                Some(("Import", Action::OpenImportDialog)),
                &mut self.actions,
            );
            return;
        }
        let selected: Vec<_> = visible.iter().copied().filter(|i| local.selected.contains(i)).collect();
        let uploading = local.batch.as_ref().is_some_and(|b| b.confirmed);
        let enabled = self.signed_in && local.batch.is_none();
        let total = visible.iter().filter(|&&i| local.rows[i].kind.is_ok()).count();
        let compact = footer.width() < 540.;
        let status = local.status(visible.len(), self.signed_in);
        if compact {
            bottom.small(&status);
        }
        bottom.horizontal(|ui| {
            if uploading {
                if !compact {
                    ui.add_sized(
                        [(ui.available_width() - 90.).max(60.), 22.],
                        egui::Label::new(egui::RichText::new(&status).size(11.).color(theme::text_dim())).truncate(),
                    );
                }
                if ui.button("Cancel").clicked() {
                    if let Some(b) = local.batch.as_ref() {
                        b.cancel.store(true, Ordering::Relaxed);
                        ui.ctx().request_repaint();
                    }
                }
                return;
            }
            if !compact {
                ui.add_sized(
                    [ui.available_width() - 350., 22.],
                    egui::Label::new(egui::RichText::new(&status).size(11.).color(theme::text_dim())).truncate(),
                );
            }
            let button = if compact { "Upload" } else { "Upload Selected" };
            if ui
                .add_enabled(
                    enabled && !selected.is_empty(),
                    egui::Button::new(format!("{button} ({})", selected.len())).fill(theme::accent()),
                )
                .clicked()
            {
                local.review(&selected, self.user_id);
            }
            let all = if query.is_empty() && local.filters.is_empty() {
                "Upload All"
            } else {
                "Upload Shown"
            };
            if ui
                .add_enabled(enabled && total > 0, egui::Button::new(format!("{all} ({total})")))
                .clicked()
            {
                local.review(&visible, self.user_id);
            }
            if ui
                .add_enabled(
                    !selected.is_empty() || local.focused.is_some(),
                    egui::Button::new(if compact { "Usages" } else { "Select Usages" }),
                )
                .clicked()
            {
                let mut seen = HashSet::new();
                let refs = selected
                    .iter()
                    .copied()
                    .chain(local.focused.filter(|_| selected.is_empty()))
                    .flat_map(|i| local.rows[i].usages.iter().copied())
                    .filter(|r| seen.insert(*r))
                    .collect();
                self.actions.push(Action::SelectInstances(refs));
            }
        });
        if visible.is_empty() {
            ui.label("No local assets match this search or filter.");
            return;
        }
        let uploading_keys: HashSet<String> = local
            .batch
            .as_ref()
            .filter(|b| b.confirmed)
            .map(|b| b.in_flight.iter().map(|&idx| b.items[idx].key().to_owned()).collect())
            .unwrap_or_default();
        let uploaded_keys: HashSet<String> = local
            .batch
            .as_ref()
            .filter(|b| b.confirmed)
            .map(|b| b.resolved.iter().map(|r| b.items[r.idx].key().to_owned()).collect())
            .unwrap_or_default();
        let mut select = None;
        let mut individual = None;
        let grid = self.persist.view == ViewMode::Grid;
        let wide = rect.width() >= 370.;
        let tile = self.persist.tile_size.clamp(72., 180.);
        let gap = if grid { 8. } else { 2. };
        let cols = if grid {
            ((ui.available_width() + gap) / (tile + gap)).floor().max(1.) as usize
        } else {
            1
        };
        let height = if grid {
            tile + 42.
        } else if wide {
            24.
        } else {
            36.
        };
        ui.spacing_mut().item_spacing.y = gap;
        egui::ScrollArea::vertical()
            .id_salt(("local_assets", grid))
            .auto_shrink([false, false])
            .show_rows(ui, height, visible.len().div_ceil(cols), |ui, range| {
                for line in range {
                    let (strip, _) =
                        ui.allocate_exact_size(Vec2::new(ui.available_width(), height), egui::Sense::hover());
                    let step = (strip.width() + gap) / cols as f32;
                    for col in 0..cols {
                        let Some(&i) = visible.get(line * cols + col) else {
                            break;
                        };
                        let row = &local.rows[i];
                        let can = row.kind.is_ok();
                        let selected = local.selected.contains(&i) || (!can && local.focused == Some(i));
                        let r = Rect::from_min_size(
                            strip.min + egui::vec2(col as f32 * step, 0.),
                            egui::vec2(step - gap, height),
                        );
                        let response = ui.interact(r, ui.id().with(("local_asset", i)), egui::Sense::click());
                        if grid {
                            ui.painter().rect_filled(r, 5., theme::panel_alt());
                        }
                        if selected || response.hovered() {
                            ui.painter().rect_filled(
                                r,
                                3.,
                                if selected {
                                    theme::select_bg()
                                } else {
                                    theme::hover_bg()
                                },
                            );
                        }
                        let fg = if selected { Color32::WHITE } else { theme::text() };
                        let secondary = if selected { fg } else { theme::text_dim() };
                        let icon = if grid {
                            let preview = Rect::from_min_max(
                                r.min + Vec2::splat(4.),
                                egui::pos2(r.right() - 4., r.top() + tile - 4.),
                            );
                            ui.painter().rect_filled(preview, 4., theme::panel_dark());
                            Rect::from_center_size(
                                preview.center(),
                                Vec2::splat(preview.width().min(preview.height()).max(0.)),
                            )
                        } else {
                            Rect::from_center_size(egui::pos2(r.left() + 42., r.center().y), Vec2::splat(height - 4.))
                        };
                        let box_rect = Rect::from_center_size(
                            egui::pos2(
                                r.left() + if grid { 15. } else { 13. },
                                if grid { r.top() + 15. } else { r.center().y },
                            ),
                            Vec2::splat(14.),
                        );
                        if matches!(row.kind, Ok(Kind::Image | Kind::Mesh)) && !local.thumbnails.contains_key(row.key())
                        {
                            let preview = row.clone();
                            let key = row.key().to_owned();
                            local.thumbnails.insert(key.clone(), None);
                            let ctx = ui.ctx().clone();
                            let load = move || {
                                let texture = thumbnail(&preview)
                                    .map(|image| ctx.load_texture("local preview", image, Default::default()));
                                ctx.request_repaint();
                                Some(super::Msg::LocalThumbnail(key, texture))
                            };
                            #[cfg(not(target_arch = "wasm32"))]
                            self.pool.spawn(move |_| load());
                            #[cfg(target_arch = "wasm32")]
                            self.pool.spawn_web(move |_| async move { load() });
                        }
                        if let Some(Some(tex)) = local.thumbnails.get(row.key()) {
                            let size = tex.size_vec2();
                            let fit = Rect::from_center_size(icon.center(), size * (icon.width() / size.max_elem()));
                            ui.painter().image(
                                tex.id(),
                                fit,
                                Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                                Color32::WHITE,
                            );
                        } else {
                            rustudio_engine::ti::paint(
                                ui.painter(),
                                if grid {
                                    Rect::from_center_size(icon.center(), Vec2::splat(32.))
                                } else {
                                    icon.shrink(4.)
                                },
                                if row.kind == Ok(Kind::Audio) {
                                    "music"
                                } else if row.kind == Ok(Kind::Image) {
                                    "photo"
                                } else {
                                    "box"
                                },
                                secondary,
                            );
                        }
                        if can {
                            if grid {
                                ui.painter().rect_filled(box_rect.expand(2.), 4., theme::panel_dark());
                            }
                            ui.painter().rect_stroke(
                                box_rect,
                                3.,
                                egui::Stroke::new(1., secondary),
                                egui::StrokeKind::Inside,
                            );
                            if selected {
                                rustudio_engine::ti::paint(ui.painter(), box_rect, "check", fg);
                            }
                        }
                        let err = row.kind.as_ref().err().or_else(|| local.errors.get(row.key()));
                        let status = if !can {
                            match err.map(String::as_str) {
                                Some(e) if e.starts_with("File missing") => "Missing",
                                Some(e) if e.starts_with("Local fallback") => "Mapped",
                                Some(e) if e.starts_with("Import the file") => "Restricted",
                                _ => "Unsupported",
                            }
                        } else if err.is_some() {
                            "Check upload"
                        } else if uploading_keys.contains(row.key()) {
                            "Uploading…"
                        } else if uploaded_keys.contains(row.key()) {
                            "Uploaded"
                        } else {
                            "Local"
                        };
                        let mut name_rect = r;
                        name_rect.min.x += 61.;
                        let uses = format!(
                            "{} {}",
                            row.usages.len(),
                            if row.usages.len() == 1 { "use" } else { "uses" }
                        );
                        let color = if err.is_some() { theme::warn() } else { secondary };
                        let font = egui::FontId::proportional(11.5);
                        if grid {
                            name_rect = Rect::from_min_max(
                                egui::pos2(r.left() + 7., r.bottom() - 42.),
                                r.max - egui::vec2(7., 21.),
                            );
                            let meta = if err.is_some() || status != "Local" {
                                status.to_owned()
                            } else {
                                format!("{}  ·  {uses}", label(row))
                            };
                            ui.painter()
                                .with_clip_rect(r.shrink(4.).intersect(ui.clip_rect()))
                                .text(
                                    egui::pos2(r.left() + 7., r.bottom() - 20.),
                                    egui::Align2::LEFT_TOP,
                                    meta,
                                    font,
                                    color,
                                );
                        } else if wide {
                            name_rect.max.x -= 230.;
                            for (offset, text, c) in [
                                (215., label(row), secondary),
                                (147., &uses, secondary),
                                (85., status, color),
                            ] {
                                ui.painter().text(
                                    egui::pos2(r.right() - offset, r.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    text,
                                    font.clone(),
                                    c,
                                );
                            }
                        } else {
                            name_rect.max.y -= 16.;
                            ui.painter().text(
                                name_rect.left_bottom(),
                                egui::Align2::LEFT_TOP,
                                format!("{}  ·  {uses}  ·  {status}", label(row)),
                                font,
                                color,
                            );
                        }
                        ui.painter().with_clip_rect(name_rect.intersect(ui.clip_rect())).text(
                            name_rect.left_center(),
                            egui::Align2::LEFT_CENTER,
                            &row.name,
                            egui::FontId::proportional(13.),
                            fg,
                        );
                        if response.clicked() {
                            let mods = ui.input(|i| i.modifiers);
                            select = Some((
                                i,
                                mods.shift,
                                mods.ctrl
                                    || mods.command
                                    || response
                                        .interact_pointer_pos()
                                        .is_some_and(|p| box_rect.expand(4.).contains(p)),
                            ));
                        }
                        response.context_menu(|ui| {
                            if ui.add_enabled(can && enabled, egui::Button::new("Upload…")).clicked() {
                                individual = Some(i);
                                ui.close();
                            }
                            let link = row.source.trim();
                            if !link.is_empty() && ui.button("Copy Asset Link").clicked() {
                                self.actions.push(Action::CopyText(
                                    link.to_owned(),
                                    format!("Copied {link}"),
                                ));
                                ui.close();
                            }
                            if ui.button("Select Usages").clicked() {
                                self.actions.push(Action::SelectInstances(row.usages.clone()));
                                ui.close();
                            }
                            if let Some(msg) = err {
                                ui.label(msg);
                            }
                        });
                        response.on_hover_ui(|ui| {
                            ui.label(details(row));
                            if let Some(msg) = err {
                                ui.label(msg);
                            }
                        });
                    }
                }
            });
        if let Some((i, range, toggle)) = select {
            local.select(i, &visible, range, toggle);
        }
        if let Some(i) = individual {
            local.review(&[i], self.user_id);
        }
    }
}

fn label(row: &LocalAsset) -> &'static str {
    match row.kind {
        Ok(Kind::Image) => "Image",
        Ok(Kind::Audio) => "Audio",
        Ok(Kind::Mesh) => "Mesh",
        Err(_) if row.source.ends_with(".mesh") || row.source.ends_with(".obj") => "Mesh",
        _ => "Other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustudio_core::asset_import::{import_local_bytes, TargetKind};

    fn fixture() -> (Document, AssetManager) {
        let mut doc = Document::new_place();
        for (name, bytes) in [
            ("A.wav", b"RIFF1234WAVE".as_slice()),
            ("B.obj", b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n"),
            ("C.png", include_bytes!("../../assets/icons/rustudio-32.png")),
            ("D.ogg", b"OggS-Test"),
        ] {
            let dom = import_local_bytes(name, bytes, None, TargetKind::Workspace).unwrap();
            doc.try_paste_dom(dom, doc.default_parent(), "Import");
        }
        let mut manager = AssetManager::default();
        manager.local.refresh(&doc, false);
        assert_eq!(manager.local.rows.len(), 4);
        // Exercise selection with a mesh that cannot be converted.
        assert_eq!(manager.local.rows[1].kind, Ok(Kind::Mesh));
        manager.local.rows[1].kind = Err("Requires separate import".into());
        (doc, manager)
    }

    // One square, two triangles at LOD0 and a single triangle at LOD1.
    // The palette maps local slot 0 to Tip and slot 1 to Root.
    fn native_fixture(skinned: bool, lod: bool) -> Vec<u8> {
        let mut bytes = b"version 4.00\n".to_vec();
        bytes.extend([24, 0, 1, 0]);
        bytes.extend(4u32.to_le_bytes());
        bytes.extend((2 + u32::from(lod)).to_le_bytes());
        bytes.extend([if lod { 3 } else { 2 }, 0, if skinned { 2 } else { 0 }, 0]);
        bytes.extend((if skinned { 9u32 } else { 0 }).to_le_bytes());
        bytes.extend([skinned as u8, 0, 1, 0]);
        for (x, y) in [(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)] {
            bytes.extend(
                [x, y, 0., 0., 0., 1., (x + 1.) / 2., (y + 1.) / 2.]
                    .into_iter()
                    .flat_map(f32::to_le_bytes),
            );
            bytes.extend([127, 0, 0, 127, 17, 120, 198, 220]);
        }
        if skinned {
            bytes.extend([0, 1, 0, 0, 64, 191, 0, 0].repeat(4));
        }
        bytes.extend([0, 1, 2, 0, 2, 3].into_iter().flat_map(u32::to_le_bytes));
        if lod {
            bytes.extend([0, 1, 3, 0, 2, 3].into_iter().flat_map(u32::to_le_bytes));
        } else {
            bytes.extend([0; 8]); // unused LOD table
        }
        if skinned {
            for (offset, parent, y) in [(0u32, u16::MAX, 0.), (5, 0, 1.)] {
                bytes.extend(offset.to_le_bytes());
                bytes.extend(parent.to_le_bytes());
                bytes.extend(u16::MAX.to_le_bytes());
                bytes.extend(
                    [0., 1., 0., 0., 0., 1., 0., 0., 0., 1., 0., y, 0.]
                        .into_iter()
                        .flat_map(f32::to_le_bytes),
                );
            }
            bytes.extend(b"Root\0Tip\0");
            bytes.extend([0, 2 + u32::from(lod), 0, 4, 2].into_iter().flat_map(u32::to_le_bytes));
            bytes.extend([1, 0, 0, 0]);
            bytes.extend([0; 48]);
        }
        bytes
    }

    #[test]
    fn native_mesh_keeps_deformation_and_every_lod() {
        use glam::{Mat3, Vec3};
        use rustudio_core::{math::Xform, mesh};
        use rustudio_render::skin;

        for (skinned, lod) in [(true, false), (false, true), (true, true)] {
            let bytes = native_fixture(skinned, lod);
            let mut doc = Document::new_place();
            let dom = import_local_bytes("Square.mesh", &bytes, None, TargetKind::Workspace).unwrap();
            doc.try_paste_dom(dom, doc.default_parent(), "Mesh");
            let row = &local_assets::scan(&doc.save_snapshot_async())[0];
            assert!(thumbnail(row).is_some());
            let file = Upload::prepare(row, crate::mesh_export::local_mesh_glb).unwrap();
            let request = file.request("Square", None);
            assert_eq!(request.asset_type, "Mesh");
            assert_eq!(request.mime, "model/x-file-mesh-data");
            assert_eq!(request.bytes, bytes);
            let (m, levels) = mesh::parse_with_lods(request.bytes).unwrap();
            assert_eq!(m.positions.len(), if lod { 9 } else { 6 });
            assert_eq!(m.uvs[2].to_array(), [1., 1.]);
            assert_eq!(m.colors[0].w, 220. / 255.);
            if lod {
                assert_eq!(levels.face_offsets, [0, 2, 3]);
                assert_eq!((levels.lod_type, levels.high_quality_count), (1, 1));
                assert_eq!(m.uvs[8].to_array(), [0., 1.]);
                assert_eq!(mesh::parse(request.bytes).unwrap().positions.len(), 6);
            }
            assert_eq!(m.skin.is_some(), skinned);
            if let Some(s) = m.skin {
                assert_eq!(s.bones[1].parent, Some(0));
                assert_eq!(s.corner_bones.last().unwrap()[..2], [1, 0]);
                assert_eq!(s.vertex_weights[0], [64, 191, 0, 0]);
                let base = skin::base(&row.source, request.bytes).unwrap();
                let part = row.usages[0];
                let root = doc
                    .dom
                    .insert(part, rbx_dom_weak::InstanceBuilder::new("Bone").with_name("Root"));
                let tip = Xform {
                    pos: Vec3::Y,
                    rot: Mat3::IDENTITY,
                };
                let turn = Xform {
                    pos: Vec3::ZERO,
                    rot: Mat3::from_rotation_z(std::f32::consts::PI),
                };
                doc.dom.insert(
                    root,
                    rbx_dom_weak::InstanceBuilder::new("Bone")
                        .with_name("Tip")
                        .with_property("CFrame", tip.to_cframe())
                        .with_property("Transform", turn.to_cframe()),
                );
                let mats = skin::matrices(&doc, part, &base, Vec3::ONE).unwrap();
                let (p, _) = skin::deform(&base, &mats, Vec3::ONE, Vec3::ZERO);
                // Rotate (-1,-1) around (0,1) to (1,3), then blend and normalize by extent.
                let expected = Vec3::new(-0.5, -0.5, 0.) + Vec3::new(1., 2., 0.) * (64. / 255.);
                assert!(p[0].abs_diff_eq(expected, 1e-5), "{:?}", p[0]);
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn native_mesh_checks_delivery_before_replacement_and_reuses_receipt() {
        use rustudio_account::{
            mock::{MockReply, MockServer},
            Cookie, Profile, Session,
        };
        use std::{
            io::Write,
            sync::{Arc, Mutex},
        };
        let bytes = native_fixture(true, true);
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(&bytes).unwrap();
        let compressed = gzip.finish().unwrap();
        let mut doc = Document::new_place();
        for _ in 0..2 {
            let dom = import_local_bytes("Square.mesh", &compressed, None, TargetKind::Workspace).unwrap();
            doc.try_paste_dom(dom, doc.default_parent(), "Mesh");
        }
        let mut manager = AssetManager::default();
        manager.local.refresh(&doc, false);
        manager.local.review(&[0], 17);
        let mut batch = manager.local.batch.take().unwrap();
        batch.group = Some(7);
        let base = Arc::new(Mutex::new(String::new()));
        let address = base.clone();
        let delivery = Arc::new(Mutex::new(
            br#"<roblox version="4"><Item class="MeshPart"/></roblox>"#.to_vec(),
        ));
        let response = delivery.clone();
        let server = MockServer::start(Arc::new(move |r| match (r.method.as_str(), r.path.as_str()) {
            ("POST", "/apis/assets/user-auth/v1/assets") => {
                let body = String::from_utf8_lossy(&r.body);
                assert!(body.contains("model/x-file-mesh-data") && body.contains("\"assetType\":\"Mesh\""));
                assert!(body.contains("\"expectedPrice\":0") && body.contains("\"groupId\":\"7\""));
                assert!(r.body.windows(bytes.len()).any(|w| w == bytes));
                MockReply::json(200, r#"{"done":true,"response":{"assetId":"802"}}"#)
            }
            ("GET", "/assetdelivery/v2/assetId/802") => MockReply::json(
                200,
                &format!(
                    r#"{{"locations":[{{"location":"{}/cdn/mesh"}}]}}"#,
                    address.lock().unwrap()
                ),
            ),
            ("GET", "/cdn/mesh") => MockReply {
                status: 200,
                headers: vec![],
                body: response.lock().unwrap().clone(),
            },
            _ => MockReply::json(404, "{}"),
        }))
        .unwrap();
        *base.lock().unwrap() = server.base.clone();
        let api = CloudApi::new(
            Session::unchecked(
                Cookie::new("mock-native-mesh").unwrap(),
                Profile {
                    id: 17,
                    name: "demo".into(),
                    display_name: "Demo".into(),
                },
            ),
            Endpoints::mock(&server.base),
            None,
        );
        let row = batch.items[0].clone();
        assert_eq!(row.usages.len(), 2);
        let first = publish(&api, &row, batch.group, None).unwrap();
        manager.finish_local_item_at(&mut batch, 0, Ok(first), true);
        assert!(batch.resolved.is_empty());
        let saved = manager.local.known[&(batch.group, Kind::Mesh, row.key().into())].clone();
        for altered in [native_fixture(false, true), native_fixture(true, false)] {
            *delivery.lock().unwrap() = altered;
            assert!(publish(&api, &row, batch.group, Some(saved.clone())).unwrap().target.is_none());
        }
        assert_eq!(row.bytes().unwrap().as_slice(), compressed);
        *delivery.lock().unwrap() = compressed;
        let retry = publish(&api, &row, batch.group, Some(saved)).unwrap();
        manager.finish_local_item_at(&mut batch, 0, Ok(retry), true);
        assert_eq!(batch.resolved.iter().map(|r| (r.idx, r.id)).collect::<Vec<_>>(), [(0, 802)]);
        assert_eq!(manager.persist.recent_uploads[0].kind, AssetKind::MeshPart);
        assert_eq!(server.requests().iter().filter(|r| r.method != "GET").count(), 1);
        assert_eq!(local_assets::apply(&mut doc, &[(&row, 802)]), 2);
        assert!(local_assets::scan(&doc.save_snapshot_async()).is_empty());
        doc.undo();
        assert_eq!(local_assets::scan(&doc.save_snapshot_async())[0].usages.len(), 2);
    }

    #[test]
    fn invalid_native_mesh_never_falls_back_to_static_upload() {
        let raw = native_fixture(true, true);
        let first_vertex = b"version 4.00\n".len() + 24;
        let envelopes = first_vertex + 4 * 40;
        let offsets = envelopes + 4 * 8 + 3 * 12;
        let root = offsets + 3 * 4;
        for (offset, invalid) in [
            (first_vertex, f32::NAN.to_le_bytes().to_vec()),
            (envelopes, vec![2]),                       // nonzero weight beyond subset palette
            (offsets + 4, 3u32.to_le_bytes().to_vec()), // empty LOD1
            (root + 4, 1u16.to_le_bytes().to_vec()),    // parent cycle
            (root + 12, 0f32.to_le_bytes().to_vec()),   // singular bind
        ] {
            let mut bytes = raw.clone();
            bytes[offset..offset + invalid.len()].copy_from_slice(&invalid);
            let mut doc = Document::new_place();
            let dom = import_local_bytes("Invalid.mesh", &bytes, None, TargetKind::Workspace).unwrap();
            doc.try_paste_dom(dom, doc.default_parent(), "Mesh");
            let row = &local_assets::scan(&doc.save_snapshot_async())[0];
            assert!(Upload::prepare(row, |_| panic!("lossy conversion")).is_err());
            assert_eq!(row.bytes().unwrap().as_slice(), bytes);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn mesh_creation_retries_delivery_only_and_uses_child_id() {
        use rustudio_account::{
            mock::{MockReply, MockServer},
            Cookie, Profile, Session,
        };
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Mutex,
        };
        let mut doc = Document::new_place();
        let dom = import_local_bytes(
            "triangle.obj",
            b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n",
            None,
            TargetKind::Workspace,
        )
        .unwrap();
        doc.try_paste_dom(dom, doc.default_parent(), "Mesh");
        let mut manager = AssetManager::default();
        manager.local.refresh(&doc, false);
        manager.local.review(&[0], 17);
        let mut batch = manager.local.batch.take().unwrap();
        let row = &batch.items[0];
        assert_eq!(row.kind, Ok(Kind::Mesh));
        assert!(thumbnail(row).is_some());
        let file = Upload::prepare(row, crate::mesh_export::local_mesh_glb).unwrap();
        let request = file.request("Triangle", None);
        assert_eq!(request.asset_type, "Model");
        assert_eq!(request.mime, "model/gltf-binary");
        assert_eq!(&request.bytes[..4], b"glTF");
        let round_trip = import_local_bytes("mesh.glb", request.bytes, None, TargetKind::Workspace).unwrap();
        assert_eq!(round_trip.descendants().filter(|i| i.class == "MeshPart").count(), 1);
        let base = Arc::new(Mutex::new(String::new()));
        let address = base.clone();
        let available = Arc::new(AtomicBool::new(false));
        let delivery = available.clone();
        let server=MockServer::start(Arc::new(move |r| match (r.method.as_str(),r.path.as_str()) {
            ("POST","/apis/assets/user-auth/v1/assets")=>{
                let body=String::from_utf8_lossy(&r.body);
                assert!(body.contains("mesh.glb") && body.contains("glTF") && body.contains("\"expectedPrice\":0"));
                MockReply::json(200,r#"{"done":true,"response":{"assetId":"800"}}"#)
            }
            ("GET","/assetdelivery/v2/assetId/800")=>MockReply::json(200,&format!(r#"{{"locations":[{{"location":"{}/cdn/model"}}]}}"#,address.lock().unwrap())),
            ("GET","/cdn/model")=>MockReply{status:200,headers:vec![],body:if !delivery.load(Ordering::SeqCst) {
                b"processing".to_vec()
            } else { br#"<roblox version="4"><Item class="MeshPart"><Properties><Content name="TextureID"><url>rbxassetid://123</url></Content><Content name="MeshId"><url>rbxassetid://801</url></Content></Properties></Item></roblox>"#.to_vec() }},
            _=>MockReply::json(404,"{}")
        })).unwrap();
        *base.lock().unwrap() = server.base.clone();
        let api = CloudApi::new(
            Session::unchecked(
                Cookie::new("mock-mesh").unwrap(),
                Profile {
                    id: 17,
                    name: "demo".into(),
                    display_name: "Demo".into(),
                },
            ),
            Endpoints::mock(&server.base),
            None,
        );
        let first = publish(&api, row, None, None).unwrap();
        assert_eq!(first.target, None);
        manager.finish_local_item_at(&mut batch, 0, Ok(first), true);
        assert!(batch.resolved.is_empty());
        let row = &batch.items[0];
        let saved = manager.local.known[&(None, Kind::Mesh, row.key().into())].clone();
        available.store(true, Ordering::SeqCst);
        let retry = publish(&api, row, None, Some(saved)).unwrap();
        manager.finish_local_item_at(&mut batch, 0, Ok(retry), true);
        assert_eq!(batch.resolved.iter().map(|r| (r.idx, r.id)).collect::<Vec<_>>(), [(0, 801)]);
        assert_eq!(server.requests().iter().filter(|r| r.method != "GET").count(), 1);
        assert_eq!(local_assets::apply(&mut doc, &[(&batch.items[0], 801)]), 1);
        for xml in [true, false] {
            let reopened = Document::from_place_bytes(&doc.encode_all(xml).unwrap(), "test".into()).unwrap();
            assert!(local_assets::scan(&reopened.save_snapshot_async()).is_empty());
            assert!(reopened.dom.descendants().any(|i| i.class == "MeshPart"
                && rustudio_core::doc::content_string(i.properties.get(&rbx_dom_weak::ustr("MeshContent")).cloned())
                    .as_deref()
                    == Some("rbxassetid://801")));
        }
        doc.undo();
        assert_eq!(local_assets::scan(&doc.save_snapshot_async()).len(), 1);
    }

    #[test]
    #[ignore = "Set RUSTUDIO_MESH_FIXTURE to a place with local meshes for an offline conversion check"]
    fn local_mesh_place_round_trip() {
        let path = std::env::var_os("RUSTUDIO_MESH_FIXTURE").unwrap();
        let mut doc = Document::open(std::path::Path::new(&path)).unwrap();
        let rows = local_assets::scan_in(&doc.save_snapshot_async(), doc.path.as_deref().and_then(|p| p.parent()));
        let mut converted = vec![];
        for row in rows.iter().filter(|r| r.kind == Ok(Kind::Mesh)) {
            let upload = Upload::prepare(row, crate::mesh_export::local_mesh_glb).unwrap();
            let bytes = upload.request("Mesh", None).bytes;
            let filename = if let Some(original) = upload.native_mesh() {
                assert!(original.matches(&row.bytes().unwrap()));
                assert!(original.matches(bytes));
                "mesh.mesh"
            } else {
                "mesh.glb"
            };
            let model = import_local_bytes(filename, bytes, None, TargetKind::Workspace).unwrap();
            assert_eq!(
                model.descendants().filter(|i| i.class == "MeshPart").count(),
                1,
                "{}",
                row.name
            );
            converted.push((row, 900000000000 + converted.len() as u64));
        }
        assert!(!converted.is_empty());
        let updated = local_assets::apply(&mut doc, &converted);
        eprintln!("{} meshes converted, {updated} references updated", converted.len());
        for xml in [true, false] {
            let reopened = Document::from_place_bytes(&doc.encode_all(xml).unwrap(), "test".into()).unwrap();
            let remaining = local_assets::scan(&reopened.save_snapshot_async());
            assert_eq!(remaining.len(), rows.len() - converted.len());
            assert!(remaining.iter().all(|r| r.kind != Ok(Kind::Mesh)));
        }
        doc.undo();
        assert_eq!(local_assets::scan_in(&doc.save_snapshot_async(), doc.path.as_deref().and_then(|p| p.parent())).len(), rows.len());
    }

    #[test]
    fn filtered_batches_and_ranges_follow_display_order() {
        let (_, mut manager) = fixture();
        manager.persist.scope = Scope::Local;
        manager.persist.type_filters.push(AssetKind::Model);
        assert_eq!(manager.active_filter_count(), 0);
        let local = &mut manager.local;
        local.sort_by = SortBy::AssetType;
        let shown = local.visible("");
        assert_eq!(shown, [0, 3, 2, 1]);
        local.select(0, &shown, false, false);
        local.select(3, &shown, true, false);
        assert_eq!(local.selected, HashSet::from([0, 3]));
        local.filters.push("Image");
        let images = local.visible("");
        assert_eq!(images, [2]);
        assert!(local.selected.is_empty());
        assert!(local.focused.is_none());
        local.review(&images, 17);
        let batch = local.batch.take().unwrap();
        assert_eq!(batch.items.len(), 1);
        assert_eq!(batch.items[0].kind, Ok(Kind::Image));
        local.filters.clear();
        local.sort_dir = SortDir::Desc;
        assert_eq!(local.visible("audio"), [3, 0]);
        local.sort_by = SortBy::Uses;
        let id = local.rows[2].usages[0];
        local.rows[2].usages.push(id);
        assert_eq!(local.visible("")[0], 2);
        local.filters.push("Mesh");
        let meshes = local.visible("");
        assert_eq!(meshes, [1]);
        local.select(1, &meshes, false, false);
        assert_eq!(local.focused, Some(1));
        assert!(local.selected.is_empty());
        local.review(&meshes, 17);
        assert!(local.batch.is_none());
        assert_eq!(manager.active_filter_count(), 1);
        assert_eq!(manager.persist.type_filters, [AssetKind::Model]);
    }

    #[test]
    fn selection_excludes_unsupported_and_hidden_rows() {
        let (mut doc, mut manager) = fixture();
        let local = &mut manager.local;
        let shown = [0, 1, 2, 3];
        local.select(0, &shown, false, false);
        local.select(3, &shown, true, false);
        assert_eq!(local.selected, HashSet::from([0, 2, 3]));
        local.select(2, &shown, false, true);
        assert_eq!(local.selected, HashSet::from([0, 3]));
        local.review(&[1, 2], 17);
        let batch = local.batch.take().unwrap();
        assert_eq!(batch.items.len(), 1);
        assert_eq!(batch.items[0].kind, Ok(Kind::Image));
        assert!(!batch.confirmed);
        local.refresh(&doc, false);
        assert_eq!(local.selected.len(), 2);
        doc.path = Some("other/place.rbxl".into());
        assert!(!batch.stamp.matches(&doc));
        local.refresh(&doc, false);
        assert!(local.selected.is_empty());
        assert!(local.stamp.as_ref().unwrap().matches(&doc));
        doc.place_revision += 1;
        local.refresh(&doc, false);
        assert_ne!(local.stamp, Some(batch.stamp));
        assert!(local.selected.is_empty());
        local.refresh(&doc, true);
        local.review(&shown, 17);
        assert!(local.batch.is_none());
    }

    #[test]
    fn local_asset_context_menu_copies_asset_link() {
        let (_doc, mut manager) = fixture();
        manager.persist.scope = Scope::Local;
        let expected_uri = manager.local.rows[0].source.clone();
        assert!(!expected_uri.trim().is_empty());

        let ctx = egui::Context::default();
        rustudio_engine::ti::install(&ctx);
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(520.0, 420.0));
        let footer = egui::Rect::from_min_size(egui::pos2(0.0, 420.0), egui::vec2(520.0, 32.0));
        let draw = |manager: &mut AssetManager, input: egui::RawInput| {
            let mut out = ctx.run_ui(input, |ui| {
                manager.draw_local(ui, rect, footer);
            });
            out.textures_delta.clear();
            out
        };

        // Frame 1: locate the first rendered local asset row by its name text.
        let first_name = manager.local.rows[0].name.clone();
        let out0 = draw(&mut manager, egui::RawInput::default());
        let mut row_pos = None;
        for clipped in &out0.shapes {
            if let egui::epaint::Shape::Text(t) = &clipped.shape {
                if t.galley.text() == first_name {
                    row_pos = Some(t.pos + t.galley.size() * 0.5);
                    break;
                }
            }
        }
        let row_pos = row_pos.expect("first local asset row should be painted");

        // Right-click the row to open its context menu.
        for pressed in [true, false] {
            let mut input = egui::RawInput::default();
            input.events.push(egui::Event::PointerMoved(row_pos));
            input.events.push(egui::Event::PointerButton {
                pos: row_pos,
                button: egui::PointerButton::Secondary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            let _ = draw(&mut manager, input);
        }

        // Find and click "Copy Asset Link" in the open context menu.
        let out_menu = draw(&mut manager, egui::RawInput::default());
        let mut copy_pos = None;
        for clipped in &out_menu.shapes {
            if let egui::epaint::Shape::Text(t) = &clipped.shape {
                if t.galley.text() == "Copy Asset Link" {
                    copy_pos = Some(t.pos + t.galley.size() * 0.5);
                    break;
                }
            }
        }
        let pos = copy_pos.expect("Copy Asset Link should appear in Local Assets context menu");
        for pressed in [true, false] {
            let mut input = egui::RawInput::default();
            input.events.push(egui::Event::PointerMoved(pos));
            input.events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            let _ = draw(&mut manager, input);
        }
        let copied = manager.actions.iter().any(|a| {
            matches!(a, Action::CopyText(uri, _) if uri == &expected_uri)
        });
        assert!(copied, "expected Action::CopyText({expected_uri:?}), got {:?}", manager.actions);
    }

    #[test]
    fn partial_batch_keeps_failures_and_pending_decals_local() {
        let (mut doc, mut manager) = fixture();
        manager.local.review(&[0, 1, 2, 3], 17);
        let mut batch = manager.local.batch.take().unwrap();
        batch.group = Some(7);
        assert_eq!(batch.items.len(), 3);
        let done = |asset_id| {
            Ok(Published {
                asset_id,
                target: (asset_id == 90).then_some(asset_id),
                native_mesh: None,
                pack_node: None,
                uploaded_initial_size: None,
                original_mesh_extent: None,
            })
        };
        manager.finish_local_item_at(&mut batch, 0, done(90), true);
        manager.finish_local_item_at(&mut batch, 1, done(91), true);
        manager.finish_local_item_at(&mut batch, 2, Err("mock refusal".into()), true);
        assert_eq!(batch.resolved.iter().map(|r| (r.idx, r.id)).collect::<Vec<_>>(), [(0, 90)]);
        assert_eq!(manager.local.errors.len(), 2);
        let image = &batch.items[1];
        let key = image.key().to_owned();
        assert_eq!(manager.local.known[&(Some(7), Kind::Image, key.clone())].asset_id, 91);
        assert!(!manager.local.known.contains_key(&(None, Kind::Image, key)));
        let resolved: Vec<_> = batch.resolved.iter().map(|r| (&batch.items[r.idx], r.id)).collect();
        assert_eq!(local_assets::apply(&mut doc, &resolved), 1);
        assert_eq!(local_assets::scan(&doc.save_snapshot_async()).len(), 3);
        doc.undo();
        assert_eq!(local_assets::scan(&doc.save_snapshot_async()).len(), 4);
        manager.local.account_changed();
        assert!(manager.local.known.is_empty());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn static_meshes_pack_into_single_glb_upload_and_retry_reuses_model() {
        use rustudio_account::{
            mock::{MockReply, MockServer},
            Cookie, Profile, Session,
        };
        use std::sync::{Arc, Mutex};

        let mut doc = Document::new_place();
        for (name, obj) in [
            ("alpha.obj", b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n".as_slice()),
            ("beta.obj", b"v 0 0 0\nv 2 0 0\nv 0 2 0\nf 1 2 3\n".as_slice()),
            ("gamma.obj", b"v 0 0 0\nv 3 0 0\nv 0 3 0\nf 1 2 3\n".as_slice()),
        ] {
            let dom = import_local_bytes(name, obj, None, TargetKind::Workspace).unwrap();
            doc.try_paste_dom(dom, doc.default_parent(), "Mesh");
        }
        let mut manager = AssetManager::default();
        manager.user_id = 17;
        manager.local.refresh(&doc, false);
        assert_eq!(manager.local.rows.len(), 3);
        manager.local.review(&[0, 1, 2], 17);
        let mut batch = manager.local.batch.take().unwrap();

        let base = Arc::new(Mutex::new(String::new()));
        let address = base.clone();
        let ready = Arc::new(AtomicBool::new(false));
        let ready_flag = ready.clone();
        let server = MockServer::start(Arc::new(move |r| match (r.method.as_str(), r.path.as_str()) {
            ("POST", "/apis/assets/user-auth/v1/assets") => {
                let body = String::from_utf8_lossy(&r.body);
                assert!(body.contains("mesh.glb") && body.contains("glTF") && body.contains("Mesh Pack 1"));
                MockReply::json(200, r#"{"done":true,"response":{"assetId":"900"}}"#)
            }
            ("GET", "/assetdelivery/v2/assetId/900") => MockReply::json(
                200,
                &format!(
                    r#"{{"locations":[{{"location":"{}/cdn/pack"}}]}}"#,
                    address.lock().unwrap()
                ),
            ),
            ("GET", "/cdn/pack") => MockReply {
                status: 200,
                headers: vec![],
                body: if !ready_flag.load(Ordering::SeqCst) {
                    b"processing".to_vec()
                } else {
                    br#"<roblox version="4"><Item class="Model">
                        <Item class="MeshPart"><Properties><string name="Name">m0</string><Content name="MeshId"><url>rbxassetid://901</url></Content></Properties></Item>
                        <Item class="MeshPart"><Properties><string name="Name">m1</string><Content name="MeshId"><url>rbxassetid://902</url></Content></Properties></Item>
                        <Item class="MeshPart"><Properties><string name="Name">m2</string><Content name="MeshId"><url>rbxassetid://903</url></Content></Properties></Item>
                    </Item></roblox>"#.to_vec()
                },
            },
            _ => MockReply::json(404, "{}"),
        }))
        .unwrap();
        *base.lock().unwrap() = server.base.clone();

        let session = Session::unchecked(
            Cookie::new("mock-pack").unwrap(),
            Profile {
                id: 17,
                name: "demo".into(),
                display_name: "Demo".into(),
            },
        );
        let (tx, rx) = channel();
        run_upload_batch(
            session.downloader(),
            Endpoints::mock(&server.base),
            batch.items.clone(),
            vec![None; 3],
            None,
            Arc::new(AtomicBool::new(false)),
            tx,
            Arc::new(|| {}),
        );

        let mut pack_count = 0;
        for ev in rx {
            match ev {
                BatchEvent::Planned { pack_count: pc, packed_meshes, .. } => {
                    pack_count = pc;
                    assert_eq!(packed_meshes, 3);
                }
                BatchEvent::PackDone { asset_id, items, .. } => {
                    assert_eq!(asset_id, Some(900));
                    for (idx, res) in items {
                        manager.finish_local_item_at(&mut batch, idx, res, false);
                    }
                }
                _ => {}
            }
        }
        assert_eq!(pack_count, 1);
        assert!(batch.resolved.is_empty());
        assert_eq!(server.requests().iter().filter(|r| r.method == "POST").count(), 1);

        // Retry with saved receipts: should resolve all 3 via GET without a second POST.
        ready.store(true, Ordering::SeqCst);
        let priors: Vec<Option<Published>> = batch
            .items
            .iter()
            .map(|row| manager.local.known.get(&(None, Kind::Mesh, row.key().into())).cloned())
            .collect();
        assert!(priors.iter().all(Option::is_some));
        let (tx2, rx2) = channel();
        run_upload_batch(
            session,
            Endpoints::mock(&server.base),
            batch.items.clone(),
            priors,
            None,
            Arc::new(AtomicBool::new(false)),
            tx2,
            Arc::new(|| {}),
        );
        for ev in rx2 {
            if let BatchEvent::ItemDone { idx, result } = ev {
                manager.finish_local_item_at(&mut batch, idx, result, true);
            }
        }
        batch.resolved.sort_by_key(|r| r.idx);
        assert_eq!(
            batch.resolved.iter().map(|r| (r.idx, r.id)).collect::<Vec<_>>(),
            [(0, 901), (1, 902), (2, 903)]
        );
        assert_eq!(server.requests().iter().filter(|r| r.method == "POST").count(), 1);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn cancelling_batch_stops_queued_uploads() {
        use rustudio_account::{
            mock::{MockReply, MockServer},
            Cookie, Profile, Session,
        };
        use std::sync::Arc;

        let mut doc = Document::new_place();
        for i in 0..16 {
            let wav = format!("RIFF1234WAVE{i:04}");
            let dom = import_local_bytes(&format!("clip_{i}.wav"), wav.as_bytes(), None, TargetKind::Workspace).unwrap();
            doc.try_paste_dom(dom, doc.default_parent(), "Audio");
        }
        let rows = local_assets::scan(&doc.save_snapshot_async());
        assert_eq!(rows.len(), 16);

        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_on_first = cancel.clone();
        let posts = Arc::new(AtomicUsize::new(0));
        let posts_srv = posts.clone();
        let server = MockServer::start(Arc::new(move |r| match (r.method.as_str(), r.path.as_str()) {
            ("POST", "/apis/assets/user-auth/v1/assets") => {
                let n = posts_srv.fetch_add(1, Ordering::SeqCst) + 1;
                cancel_on_first.store(true, Ordering::Relaxed);
                MockReply::json(200, &format!(r#"{{"done":true,"response":{{"assetId":"{}"}}}}"#, 1000 + n))
            }
            _ => MockReply::json(404, "{}"),
        }))
        .unwrap();

        let session = Session::unchecked(
            Cookie::new("mock-cancel").unwrap(),
            Profile {
                id: 17,
                name: "demo".into(),
                display_name: "Demo".into(),
            },
        );
        let (tx, rx) = channel();
        run_upload_batch(
            session,
            Endpoints::mock(&server.base),
            rows,
            vec![None; 16],
            None,
            cancel,
            tx,
            Arc::new(|| {}),
        );
        let events: Vec<_> = rx.into_iter().collect();
        assert!(matches!(events.last(), Some(BatchEvent::Finished)));
        // CSRF warm-up runs 1 job first and triggers cancel before workers fan out,
        // so only 1 of the 16 assets is ever POSTed.
        assert_eq!(posts.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn model_mesh_ids_rejects_duplicate_names() {
        let xml = br#"<roblox version="4"><Item class="Model">
            <Item class="MeshPart"><Properties><string name="Name">m0</string><Content name="MeshId"><url>rbxassetid://101</url></Content></Properties></Item>
            <Item class="MeshPart"><Properties><string name="Name">m1</string><Content name="MeshId"><url>rbxassetid://102</url></Content></Properties></Item>
            <Item class="MeshPart"><Properties><string name="Name">m1</string><Content name="MeshId"><url>rbxassetid://103</url></Content></Properties></Item>
        </Item></roblox>"#;
        let ids = local_assets::model_mesh_ids(xml, 100).unwrap();
        assert_eq!(ids.get("m0"), Some(&101));
        assert_eq!(ids.get("m1"), None);
    }

    #[test]
    fn local_mesh_glb_preserves_stud_scale_and_packs_isolate_oversized_meshes() {
        use glam::{Vec2, Vec3, Vec4};
        let make_tri = |size: f32| mesh::MeshData {
            positions: vec![Vec3::new(0., 0., 0.), Vec3::new(size, 0., 0.), Vec3::new(0., size, size * 0.5)],
            normals: vec![Vec3::new(0.6, 0.0, 0.8); 3],
            uvs: vec![Vec2::ZERO, Vec2::X, Vec2::Y],
            colors: vec![Vec4::new(0.5, 0.6, 0.7, 1.0); 3],
            min: Vec3::ZERO,
            max: Vec3::new(size, size, size * 0.5),
            skin: None,
            projection_tags: vec![],
            colors_tint: false,
        };
        let m10 = make_tri(10.0);
        let glb = crate::mesh_export::local_mesh_glb(&m10).unwrap();
        let jlen = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
        let json: serde_json::Value = serde_json::from_slice(&glb[20..20 + jlen]).unwrap();
        let bin_off = 20 + jlen + 8;
        // 1:1 stud scale, pre-rotated 180° around Y: min=(-10, 0, -5), max=(0, 10, 0)
        let min = json["accessors"][0]["min"].as_array().unwrap();
        let max = json["accessors"][0]["max"].as_array().unwrap();
        assert!((min[0].as_f64().unwrap() + 10.0).abs() < 1e-4, "expected min.x=-10, got {min:?}");
        assert!((min[2].as_f64().unwrap() + 5.0).abs() < 1e-4, "expected min.z=-5, got {min:?}");
        assert!((max[1].as_f64().unwrap() - 10.0).abs() < 1e-4, "expected max.y=10, got {max:?}");
        // Normal pre-rotated 180° around Y: (-0.6, 0.0, -0.8)
        let n_bv = json["accessors"][1]["bufferView"].as_u64().unwrap() as usize;
        let n_off = bin_off + json["bufferViews"][n_bv]["byteOffset"].as_u64().unwrap() as usize;
        let nx = f32::from_le_bytes(glb[n_off..n_off + 4].try_into().unwrap());
        let nz = f32::from_le_bytes(glb[n_off + 8..n_off + 12].try_into().unwrap());
        assert!((nx + 0.6).abs() < 1e-4 && (nz + 0.8).abs() < 1e-4, "got normal ({nx}, {nz})");
        // Raw sRGB vertex color (not gamma-darkened by srgb_linear)
        let c_bv = json["accessors"][3]["bufferView"].as_u64().unwrap() as usize;
        let c_off = bin_off + json["bufferViews"][c_bv]["byteOffset"].as_u64().unwrap() as usize;
        let cr = f32::from_le_bytes(glb[c_off..c_off + 4].try_into().unwrap());
        assert!((cr - 0.5).abs() < 1e-4, "expected raw sRGB 0.5, got {cr}");

        // Oversized mesh (> 2000 studs) must not share a pack with normal meshes.
        let bins = plan_mesh_packs(vec![(0, make_tri(10.0)), (1, make_tri(3000.0)), (2, make_tri(20.0))]);
        assert_eq!(bins.len(), 2);
        assert!(bins.iter().any(|b| b.len() == 2 && b.iter().all(|(i, _)| *i != 1)));
        assert!(bins.iter().any(|b| b.len() == 1 && b[0].0 == 1));
    }

    #[test]
    fn apply_resolved_syncs_initial_size_for_clamped_meshes_and_undoes_cleanly() {
        use rbx_dom_weak::ustr;
        let mut doc = Document::new_place();
        let dom = import_local_bytes(
            "sky.obj",
            b"v -2000 -400 -1000\nv 2000 -400 -1000\nv 0 400 1000\nf 1 2 3\n",
            None,
            TargetKind::Workspace,
        )
        .unwrap();
        doc.try_paste_dom(dom, doc.default_parent(), "Mesh");
        let rows = local_assets::scan(&doc.save_snapshot_async());
        assert_eq!(rows.len(), 1);
        let part_ref = rows[0].usages[0];
        let orig_init = doc.dom.get_by_ref(part_ref).unwrap().properties.get(&ustr("InitialSize")).cloned();
        assert!(orig_init.is_some());

        let updated = local_assets::apply_resolved(
            &mut doc,
            &[local_assets::ResolvedAsset {
                asset: &rows[0],
                id: 555,
                uploaded_initial_size: Some([2000.0, 400.0, 1000.0]),
                original_mesh_extent: Some([4000.0, 800.0, 2000.0]),
            }],
        );
        assert_eq!(updated, 1);
        let new_init = doc.dom.get_by_ref(part_ref).unwrap().properties.get(&ustr("InitialSize")).cloned();
        let Some(rbx_dom_weak::types::Variant::Vector3(orig_v)) = orig_init.clone() else { panic!() };
        let Some(rbx_dom_weak::types::Variant::Vector3(new_v)) = new_init else { panic!() };
        assert!((new_v.x - orig_v.x * 0.5).abs() < 1e-3);
        assert!((new_v.y - orig_v.y * 0.5).abs() < 1e-3);
        assert!((new_v.z - orig_v.z * 0.5).abs() < 1e-3);

        doc.undo();
        assert_eq!(
            doc.dom.get_by_ref(part_ref).unwrap().properties.get(&ustr("InitialSize")).cloned(),
            orig_init
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    #[ignore = "Set RUSTUDIO_LIVE_UPLOAD_IN and RUSTUDIO_LIVE_UPLOAD_OUT to run a live Roblox upload check"]
    fn live_place_upload_round_trip() {
        let src = std::env::var_os("RUSTUDIO_LIVE_UPLOAD_IN").expect("RUSTUDIO_LIVE_UPLOAD_IN");
        let dst = std::env::var_os("RUSTUDIO_LIVE_UPLOAD_OUT").expect("RUSTUDIO_LIVE_UPLOAD_OUT");
        let (cookie, _) = rustudio_account::session::load_cookie(true)
            .expect("load_cookie")
            .expect("no saved Roblox cookie");
        let session = rustudio_account::Session::validate(cookie).expect("validate session");
        let user_id = session.profile.id;
        let mut doc = Document::open(std::path::Path::new(&src)).expect("open place");
        let mut manager = AssetManager::default();
        manager.user_id = user_id;
        manager.local.refresh(&doc, false);
        let all: Vec<usize> = (0..manager.local.rows.len()).collect();
        manager.local.review(&all, user_id);
        let mut batch = manager.local.batch.take().expect("batch");
        eprintln!("Starting live upload of {} local assets...", batch.items.len());
        let t0 = std::time::Instant::now();
        let (tx, rx) = channel();
        run_upload_batch(
            session,
            Endpoints::default(),
            batch.items.clone(),
            vec![None; batch.items.len()],
            None,
            Arc::new(AtomicBool::new(false)),
            tx,
            Arc::new(|| {}),
        );
        for ev in rx {
            match ev {
                BatchEvent::Planned { upload_jobs, pack_count, packed_meshes } => {
                    eprintln!("Planned: {upload_jobs} jobs ({pack_count} mesh packs covering {packed_meshes} meshes)");
                }
                BatchEvent::ItemDone { idx, result } => {
                    if let Err(ref e) = result {
                        eprintln!("Item {idx} ({}) failed: {e}", batch.items[idx].name);
                    }
                    manager.finish_local_item_at(&mut batch, idx, result, true);
                }
                BatchEvent::PackDone { asset_id, display_name, items } => {
                    eprintln!("Pack {display_name} -> {:?} ({} items)", asset_id, items.len());
                    for (idx, res) in items {
                        if let Err(ref e) = res {
                            eprintln!("  Pack item {idx} ({}) failed: {e}", batch.items[idx].name);
                        }
                        manager.finish_local_item_at(&mut batch, idx, res, false);
                    }
                }
                BatchEvent::Started(_) | BatchEvent::Finished => {}
            }
        }
        batch.resolved.sort_by_key(|r| r.idx);
        let resolved: Vec<_> = batch
            .resolved
            .iter()
            .map(|r| local_assets::ResolvedAsset {
                asset: &batch.items[r.idx],
                id: r.id,
                uploaded_initial_size: r.uploaded_initial_size,
                original_mesh_extent: r.original_mesh_extent,
            })
            .collect();
        let updated = local_assets::apply_resolved(&mut doc, &resolved);
        let remaining = local_assets::scan_in(&doc.save_snapshot_async(), doc.path.as_deref().and_then(|p| p.parent()));
        eprintln!(
            "Done in {:.1}s: {}/{} resolved, {updated} refs updated, {} local remaining, {} errors",
            t0.elapsed().as_secs_f32(),
            resolved.len(),
            batch.items.len(),
            remaining.len(),
            manager.local.errors.len()
        );
        for (k, e) in &manager.local.errors {
            eprintln!("  ERR {k}: {e}");
        }
        let encoded = doc.encode_all(false).expect("encode rbxl");
        std::fs::write(&dst, encoded).expect("write output rbxl");
        assert!(remaining.is_empty(), "{} local assets remained unresolved", remaining.len());
    }
}
