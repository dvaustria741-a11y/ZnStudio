//! Only transfer referenced project assets. The host keeps a manifest, not a
//! second copy of the project. The guest keeps verified files until unpair.
use rustudio_core::{assets, doc::SaveSnapshot, local_assets};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Condvar, LazyLock, Mutex, Weak,
    },
    time::SystemTime,
};

const MIB: usize = 1024 * 1024;
const MAX_TOTAL: u64 = 4 * 1024 * MIB as u64;
const MAX_FILE: usize = 32 * MIB;
pub(super) const MAX_COUNT: usize = 16_384;
const BATCH_BYTES: usize = 4 * MIB;
// Leave room for the JSON framing inside the 4096-byte guest message limit.
const BATCH_COUNT: usize = 56;
const IMPORT_PREFIX: &str = "rbxtemp://rustudio/import/";
#[cfg(any(target_os = "ios", target_os = "android"))]
const DEFAULT_PERSISTENT_CACHE_CAP: u64 = 2 * 1024 * 1024 * 1024;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
const DEFAULT_PERSISTENT_CACHE_CAP: u64 = 4 * 1024 * 1024 * 1024;
const PRUNE_WRITE_STEP: u64 = 64 * 1024 * 1024;
static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

// Reuse file digests across replays when path, mtime and length are unchanged.
static HASH_CACHE: LazyLock<Mutex<HashMap<(PathBuf, SystemTime, u64), String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub(super) id: String,
    pub(super) hash: String,
    pub(super) size: usize,
}

pub struct Pack {
    pub entries: Vec<Entry>,
    data: HashMap<String, local_assets::LocalAsset>,
    sizes: HashMap<String, u64>,
    pub total_bytes: u64,
    pub missing: usize,
}

fn has_rbxasset_scheme(id: &str) -> bool {
    id.get(..11)
        .is_some_and(|p| p.eq_ignore_ascii_case("rbxasset://"))
}

fn canonical_content_key(id: &str) -> String {
    let trimmed = id.trim();
    if let Some(rest) = trimmed
        .get(..11)
        .is_some_and(|p| p.eq_ignore_ascii_case("rbxasset://"))
        .then(|| &trimmed[11..])
    {
        format!("rbxasset://{rest}")
    } else {
        trimmed.to_owned()
    }
}

fn has_mesh_extension(s: &str) -> bool {
    s.len() >= 5 && s[s.len() - 5..].eq_ignore_ascii_case(".mesh")
}

fn import_digest(source: &str) -> Option<&str> {
    let (hash, _) = source.strip_prefix(IMPORT_PREFIX)?.split_once('/')?;
    (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hash)
}

enum SpecialMesh {
    Disk(PathBuf),
    Generated(String),
}

fn special_mesh(asset: &local_assets::LocalAsset) -> Option<SpecialMesh> {
    if asset.kind.is_ok() {
        return None;
    }
    if asset.sources().any(|s| has_rbxasset_scheme(s.trim())) {
        if let Some(path) = asset.path().filter(|p| {
            p.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("mesh"))
        }) {
            return Some(SpecialMesh::Disk(path.to_path_buf()));
        }
    }
    for raw in asset.sources() {
        let id = raw.trim();
        if id.starts_with("rbxtemp://rustudio/") && has_mesh_extension(id) {
            return Some(SpecialMesh::Generated(id.to_owned()));
        }
    }
    None
}

// LocalAsset::bytes also checks eligibility for cloud upload. SpecialMesh
// isn't uploadable, but the player's mesh loader can read its local/imported file.
fn device_bytes(asset: &local_assets::LocalAsset) -> Result<Arc<Vec<u8>>, String> {
    match special_mesh(asset) {
        Some(SpecialMesh::Disk(path)) => {
            // scan has already canonicalized this file under its content root.
            if asset.current() {
                let bytes = fs::read(&path).map_err(|e| e.to_string())?;
                if asset.current() {
                    return Ok(Arc::new(bytes));
                }
            }
            return Err("Project mesh changed during transfer".into());
        }
        Some(SpecialMesh::Generated(id)) => {
            let data = assets::generated(&id).ok_or("Missing imported mesh")?;
            if let Some(expected) = import_digest(&id) {
                if blake3::hash(&data).to_hex().as_str() != expected {
                    return Err("Imported mesh checksum mismatch".into());
                }
            }
            return Ok(data);
        }
        None => {}
    }
    asset.bytes()
}

#[cfg(test)]
pub fn pack(snapshot: SaveSnapshot) -> Result<Pack, String> {
    pack_cancelable(snapshot, &AtomicBool::new(false), None)
}

pub fn pack_cancelable(
    snapshot: SaveSnapshot,
    cancel: &AtomicBool,
    progress: Option<&AtomicUsize>,
) -> Result<Pack, String> {
    let mut out = Pack {
        entries: vec![],
        data: HashMap::new(),
        sizes: HashMap::new(),
        total_bytes: 0,
        missing: 0,
    };
    let mut total = 0u64;
    let mut emitted_ids = HashSet::new();
    for asset in local_assets::scan(&snapshot) {
        if cancel.load(Ordering::Relaxed) {
            return Err("Device Play cancelled".into());
        }
        if let Some(counter) = progress {
            counter.fetch_add(1, Ordering::Relaxed);
        }
        let mut valid_ids = Vec::new();
        for raw in asset.sources() {
            let id = raw.trim();
            if assets::device_content_id(id) && emitted_ids.insert(id.to_owned()) {
                valid_ids.push(id.to_owned());
            }
        }
        if valid_ids.is_empty() {
            continue;
        }
        let too_large = || format!("{} exceeds the 32 MiB limit per file", asset.name);
        let disk_key = asset.path().and_then(|path| {
            let meta = path.metadata().ok()?;
            let mtime = meta.modified().ok()?;
            Some((path.to_path_buf(), mtime, meta.len()))
        });
        if disk_key.as_ref().is_some_and(|(_, _, len)| *len > MAX_FILE as u64) {
            return Err(too_large());
        }
        let eligible_disk = asset.kind.is_ok()
            || matches!(special_mesh(&asset), Some(SpecialMesh::Disk(_)));
        let cached = if eligible_disk && asset.current() {
            disk_key.as_ref().and_then(|key| {
                let hash = HASH_CACHE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(key)
                    .cloned()?;
                Some((hash, key.2 as usize))
            })
        } else {
            None
        };
        let (hash, size) = if let Some(hit) = cached {
            hit
        } else {
            let Ok(bytes) = device_bytes(&asset) else {
                out.missing += 1;
                continue;
            };
            let size = bytes.len();
            if size > MAX_FILE {
                return Err(too_large());
            }
            let hash = blake3::hash(&bytes).to_hex().to_string();
            if let Some(key) = disk_key {
                if key.2 == size as u64 && asset.current() {
                    let mut cache = HASH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                    if cache.len() >= 32_768 {
                        cache.clear();
                    }
                    cache.insert(key, hash.clone());
                }
            }
            (hash, size)
        };
        if out.entries.len().saturating_add(valid_ids.len()) > MAX_COUNT {
            return Err("Device Play supports up to 16,384 asset references".into());
        }
        for id in &valid_ids {
            if id.len() > 1024 {
                return Err(format!(
                    "Asset name too long for Device Play ({})",
                    asset.name
                ));
            }
        }
        for id in valid_ids {
            out.entries.push(Entry {
                id,
                hash: hash.clone(),
                size,
            });
        }
        if let std::collections::hash_map::Entry::Vacant(entry) = out.data.entry(hash.clone()) {
            total += size as u64;
            if total > MAX_TOTAL {
                return Err("Device Play exceeds 4 GiB of local media".into());
            }
            out.sizes.insert(hash, size as u64);
            entry.insert(asset);
        }
    }
    out.total_bytes = total;
    Ok(out)
}

impl Pack {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub(super) fn preview_empty() -> Self {
        Self {
            entries: vec![],
            data: HashMap::new(),
            sizes: HashMap::new(),
            total_bytes: 0,
            missing: 0,
        }
    }

    pub fn unique_count(&self) -> usize {
        self.data.len()
    }

    pub fn batch_bytes(&self, hashes: &[String]) -> u64 {
        hashes
            .iter()
            .filter_map(|h| self.sizes.get(h))
            .copied()
            .sum()
    }

    #[cfg(test)]
    pub fn encode(&self, hashes: &[String]) -> Result<Vec<u8>, String> {
        self.encode_cancelable(hashes, &AtomicBool::new(false))
    }

    /// Reopen only files from the scanned manifest. Recheck each digest so
    /// changes during the transfer cannot replace an approved asset.
    pub fn encode_cancelable(
        &self,
        hashes: &[String],
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, String> {
        if hashes.is_empty() || hashes.len() > BATCH_COUNT {
            return Err("Invalid batch size".into());
        }
        let mut raw = Vec::new();
        for hash in hashes {
            if cancel.load(Ordering::Relaxed) {
                return Err("Device Play cancelled".into());
            }
            let bytes = device_bytes(self.data.get(hash).ok_or("Unknown device asset")?)?;
            if bytes.len() > MAX_FILE || (hashes.len() > 1 && raw.len() + bytes.len() > BATCH_BYTES)
            {
                return Err("Invalid device batch".into());
            }
            if blake3::hash(&bytes).to_hex().as_str() != hash {
                return Err("An asset changed during transfer. Start Device Play again.".into());
            }
            raw.extend_from_slice(&bytes);
        }
        if cancel.load(Ordering::Relaxed) {
            return Err("Device Play cancelled".into());
        }
        zstd::bulk::compress(&raw, 1).map_err(|e| e.to_string())
    }
}

#[derive(Default)]
pub struct Downloads {
    dir: Option<Arc<tempfile::TempDir>>,
    persistent_blobs: Option<PathBuf>,
    persistent_cap: u64,
    bytes_since_prune: u64,
    entries: Vec<Entry>,
    pub(super) cache: HashSet<String>,
    pending: VecDeque<(String, usize)>,
    pub total: u64,
    pub done: u64,
    pub total_files: usize,
    pub done_files: usize,
    pub cached_files: usize,
}

fn storage_error(e: std::io::Error) -> String {
    format!("Cannot cache game assets. Check free space on the device. {e}")
}

pub(super) fn persistent_cache_root() -> PathBuf {
    rustudio_core::paths::cache()
        .join("rustudio")
        .join("device-play")
}

fn touch_blob(path: &Path) {
    if let Ok(file) = fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

fn write_blob_atomic(blobs_dir: &Path, hash: &str, bytes: &[u8]) -> Result<(), String> {
    let dest = blobs_dir.join(hash);
    if dest.is_file() {
        touch_blob(&dest);
        return Ok(());
    }
    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = blobs_dir.join(format!("{hash}.{}.{seq}.tmp", std::process::id()));
    fs::write(&tmp, bytes).map_err(storage_error)?;
    if let Err(err) = fs::rename(&tmp, &dest) {
        let _ = fs::remove_file(&tmp);
        if dest.is_file() {
            touch_blob(&dest);
            return Ok(());
        }
        return Err(storage_error(err));
    }
    Ok(())
}

pub(super) fn prune_lru(blobs_dir: &Path, cap_bytes: u64) {
    let Ok(rd) = fs::read_dir(blobs_dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total = 0u64;
    for entry in rd.flatten() {
        let path = entry.path();
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".tmp"))
        {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        total = total.saturating_add(len);
        files.push((path, len, mtime));
    }
    if total <= cap_bytes {
        return;
    }
    files.sort_by_key(|(_, _, mtime)| *mtime);
    let target = (cap_bytes.saturating_mul(9)) / 10;
    for (path, len, _) in files {
        if total <= target {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

impl Downloads {
    /// Enable the persistent LRU blob store for real guest sessions so
    /// pre-synced `rbxtemp://` / `rbxasset://` files survive app restarts.
    pub fn enable_persistent_cache(&mut self) {
        let blobs = persistent_cache_root().join("blobs");
        if fs::create_dir_all(&blobs).is_ok() {
            prune_lru(&blobs, DEFAULT_PERSISTENT_CACHE_CAP);
            self.persistent_blobs = Some(blobs);
            self.persistent_cap = DEFAULT_PERSISTENT_CACHE_CAP;
        }
    }

    fn blob_root(&self) -> Option<&Path> {
        self.persistent_blobs
            .as_deref()
            .or_else(|| self.dir.as_deref().map(tempfile::TempDir::path))
    }

    /// Move this batch state to a background writer while retaining the shared
    /// temp directory and already-verified cache hashes so cancelling a sync
    /// does not wipe previously downloaded assets.
    pub fn take_for_saving(&mut self) -> Self {
        let kept = Self {
            dir: self.dir.clone(),
            persistent_blobs: self.persistent_blobs.clone(),
            persistent_cap: self.persistent_cap,
            bytes_since_prune: self.bytes_since_prune,
            cache: self.cache.clone(),
            ..Self::default()
        };
        std::mem::replace(self, kept)
    }

    pub fn begin(&mut self, entries: Vec<Entry>) -> Result<(), String> {
        if entries.len() > MAX_COUNT {
            return Err("Too many device assets".into());
        }
        // Verify cached files still exist on disk (OS temp sweep or LRU prune may evict them).
        if let Some(root) = self.blob_root().map(Path::to_path_buf) {
            self.cache.retain(|hash| root.join(hash).is_file());
        } else {
            self.cache.clear();
        }
        let mut wanted = HashMap::new();
        let mut total = 0u64;
        let mut pending = VecDeque::new();
        let mut done = 0;
        let mut cached_files = 0usize;
        for e in &entries {
            if e.size > MAX_FILE
                || e.id.len() > 1024
                || !assets::device_content_id(&e.id)
                || blake3::Hash::from_hex(&e.hash).is_err()
            {
                return Err("Invalid device asset list".into());
            }
            if let Some(size) = wanted.insert(e.hash.as_str(), e.size) {
                if size != e.size {
                    return Err("Conflicting device asset sizes".into());
                }
                continue;
            }
            total += e.size as u64;
            if total > MAX_TOTAL {
                return Err("Device Play exceeds 4 GiB of local media".into());
            }
            let mut hit = self.cache.contains(&e.hash);
            if !hit {
                if let Some(blobs) = &self.persistent_blobs {
                    let path = blobs.join(&e.hash);
                    if path.metadata().is_ok_and(|m| m.is_file() && m.len() == e.size as u64) {
                        if let Ok(bytes) = fs::read(&path) {
                            if blake3::hash(&bytes).to_hex().as_str() == e.hash {
                                touch_blob(&path);
                                self.cache.insert(e.hash.clone());
                                hit = true;
                            }
                        }
                    }
                }
            }
            if hit {
                if let Some(blobs) = &self.persistent_blobs {
                    touch_blob(&blobs.join(&e.hash));
                }
                done += e.size as u64;
                cached_files += 1;
            } else {
                pending.push_back((e.hash.clone(), e.size));
            }
        }
        if !entries.is_empty() && self.persistent_blobs.is_none() && self.dir.is_none() {
            self.dir = Some(Arc::new(tempfile::tempdir().map_err(storage_error)?));
        }
        if self.persistent_blobs.is_none() {
            if let Some(dir) = &self.dir {
                for hash in &self.cache {
                    if !wanted.contains_key(hash.as_str()) {
                        if let Err(err) = fs::remove_file(dir.path().join(hash)) {
                            if err.kind() != std::io::ErrorKind::NotFound {
                                return Err(storage_error(err));
                            }
                        }
                    }
                }
            }
        }
        self.cache.retain(|hash| wanted.contains_key(hash.as_str()));
        self.total_files = wanted.len();
        self.cached_files = cached_files;
        self.done_files = cached_files;
        self.pending = pending;
        self.entries = entries;
        self.total = total;
        self.done = done;
        Ok(())
    }

    fn batch(&self) -> (usize, usize) {
        let mut size = 0;
        let mut count = 0;
        for (_, len) in self.pending.iter().take(BATCH_COUNT) {
            if count > 0 && size + len > BATCH_BYTES {
                break;
            }
            size += len;
            count += 1;
        }
        (count, size)
    }

    pub fn next(&self) -> Vec<String> {
        self.pending
            .iter()
            .take(self.batch().0)
            .map(|(h, _)| h.clone())
            .collect()
    }

    #[cfg(test)]
    pub fn receive(&mut self, data: Vec<u8>) -> Result<(), String> {
        self.receive_cancelable(data, &AtomicBool::new(false))
    }

    pub fn receive_cancelable(&mut self, data: Vec<u8>, cancel: &AtomicBool) -> Result<(), String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("Device Play cancelled".into());
        }
        let (count, size) = self.batch();
        if count == 0 {
            return Err("Unexpected device assets".into());
        }
        let root = self.blob_root().ok_or("Missing device cache")?.to_path_buf();
        let raw =
            zstd::bulk::decompress(&data, size).map_err(|_| "Invalid compressed device assets")?;
        if raw.len() != size {
            return Err("Incomplete device assets".into());
        }
        let mut start = 0;
        for (hash, len) in self.pending.iter().take(count) {
            if cancel.load(Ordering::Relaxed) {
                return Err("Device Play cancelled".into());
            }
            let bytes = &raw[start..start + len];
            start += len;
            let digest = blake3::hash(bytes).to_hex();
            if digest.as_str() != hash {
                return Err("Device asset failed verification".into());
            }
            // Only a locally computed digest becomes a filename.
            write_blob_atomic(&root, digest.as_str(), bytes)?;
        }
        self.cache
            .extend(self.pending.drain(..count).map(|(hash, _)| hash));
        self.done += size as u64;
        self.done_files += count;
        if let Some(blobs) = &self.persistent_blobs {
            self.bytes_since_prune = self.bytes_since_prune.saturating_add(size as u64);
            let step = PRUNE_WRITE_STEP.min((self.persistent_cap / 4).max(1));
            if self.bytes_since_prune >= step {
                self.bytes_since_prune = 0;
                prune_lru(blobs, self.persistent_cap);
            }
        }
        Ok(())
    }

    pub fn content(&self) -> Result<assets::DeviceContent, String> {
        if !self.pending.is_empty() {
            return Err("Missing device asset".into());
        }
        let temp_dir = self.dir.clone();
        let persistent_dir = self.persistent_blobs.clone();
        let by_id: HashMap<_, _> = self
            .entries
            .iter()
            .map(|e| (canonical_content_key(&e.id), e.hash.clone()))
            .collect();
        let live = Mutex::new(HashMap::<String, Weak<Vec<u8>>>::new());
        Ok(Arc::new(move |id| {
            let hash = by_id.get(&canonical_content_key(id))?;
            if let Some(data) = live.lock().ok()?.get(hash).and_then(Weak::upgrade) {
                return Some(data);
            }
            let path = if let Some(p) = &persistent_dir {
                p.join(hash)
            } else {
                temp_dir.as_ref()?.path().join(hash)
            };
            let bytes = Arc::new(fs::read(&path).ok()?);
            if persistent_dir.is_some() {
                touch_blob(&path);
            }
            live.lock()
                .ok()?
                .insert(hash.clone(), Arc::downgrade(&bytes));
            Some(bytes)
        }))
    }
}

/// Returns the canonical folder containing `place_path` when it carries
/// `.rustudio-local-content` (e.g. an exported place with `meshes/`,
/// `textures/`, `sounds/` beside the `.rbxlx`).
pub fn opted_in_place_dir(place_path: Option<&std::path::Path>) -> Option<PathBuf> {
    let dir = place_path?.canonicalize().ok()?.parent()?.to_path_buf();
    dir.join(assets::LOCAL_CONTENT_MARKER)
        .is_file()
        .then_some(dir)
}

pub(super) fn canonical_local_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix("file://").unwrap_or(trimmed);
    let normalized = stripped.replace('\\', "/");
    normalized
        .strip_prefix("./")
        .unwrap_or(&normalized)
        .to_owned()
}

pub(super) enum StreamReply {
    Data(Vec<u8>),
    NotModified(u64),
    Missing(u64, String),
}

struct HostFetchReq {
    seq: u64,
    id: String,
    known_hash: Option<String>,
    priority: u8,
}

struct HostReqQueue {
    buckets: [VecDeque<HostFetchReq>; 4],
    queued: usize,
    closed: bool,
}

impl HostReqQueue {
    const CAP: usize = 256;

    fn new() -> Self {
        Self {
            buckets: Default::default(),
            queued: 0,
            closed: false,
        }
    }

    fn pop_highest(&mut self) -> Option<HostFetchReq> {
        for bucket in &mut self.buckets {
            if let Some(req) = bucket.pop_front() {
                self.queued = self.queued.saturating_sub(1);
                return Some(req);
            }
        }
        None
    }
}

/// Host-side background worker serving read-only files strictly confined to
/// the opened place's `.rustudio-local-content` directory, honoring request
/// priority and zero-transfer `known_hash` validation.
pub(super) struct LocalAssetServer {
    queue: Arc<(Mutex<HostReqQueue>, Condvar)>,
    reply_rx: std::sync::mpsc::Receiver<StreamReply>,
    pub served_files: usize,
    pub served_bytes: u64,
    pub validated_hits: usize,
}

impl Drop for LocalAssetServer {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.queue;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        q.closed = true;
        cvar.notify_all();
    }
}

impl LocalAssetServer {
    pub fn start(root: PathBuf, frame_tag: u8) -> Self {
        let queue = Arc::new((Mutex::new(HostReqQueue::new()), Condvar::new()));
        let (reply_tx, reply_rx) = std::sync::mpsc::channel::<StreamReply>();
        for worker_idx in 0..2 {
            let shared = Arc::clone(&queue);
            let tx = reply_tx.clone();
            let root = root.clone();
            let _ = std::thread::Builder::new()
                .name(format!("device-asset-{worker_idx}"))
                .spawn(move || loop {
                    let req = {
                        let (lock, cvar) = &*shared;
                        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(req) = q.pop_highest() {
                                break Some(req);
                            }
                            if q.closed {
                                break None;
                            }
                            q = cvar.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let Some(req) = req else { break };
                    let reply = serve_confined_local(&root, &req, frame_tag);
                    if tx.send(reply).is_err() {
                        break;
                    }
                });
        }
        Self {
            queue,
            reply_rx,
            served_files: 0,
            served_bytes: 0,
            validated_hits: 0,
        }
    }

    pub fn enqueue(&self, seq: u64, id: String, known_hash: Option<String>, priority: u8) -> bool {
        let (lock, cvar) = &*self.queue;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        if q.closed || q.queued >= HostReqQueue::CAP {
            return false;
        }
        let idx = priority.min(3) as usize;
        q.buckets[idx].push_back(HostFetchReq {
            seq,
            id,
            known_hash,
            priority,
        });
        q.queued += 1;
        cvar.notify_one();
        true
    }

    pub fn try_recv(&self) -> Option<StreamReply> {
        self.reply_rx.try_recv().ok()
    }
}

fn serve_confined_local(root: &Path, req: &HostFetchReq, frame_tag: u8) -> StreamReply {
    let trimmed = req.id.trim();
    if trimmed.is_empty() || trimmed.len() > 1024 || trimmed.contains('\0') {
        return StreamReply::Missing(req.seq, "Invalid local asset path".into());
    }
    if !assets::is_local_path(trimmed) {
        return StreamReply::Missing(req.seq, "Not a local place asset".into());
    }
    let normalized = canonical_local_key(trimmed);
    let candidate = {
        let p = Path::new(&normalized);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            root.join(p)
        }
    };
    let Ok(canon) = candidate.canonicalize() else {
        return StreamReply::Missing(req.seq, format!("Local asset not found on host: {trimmed}"));
    };
    if !canon.is_file() || !canon.starts_with(root) {
        return StreamReply::Missing(
            req.seq,
            format!("Local asset outside place folder: {trimmed}"),
        );
    }
    let meta = match fs::metadata(&canon) {
        Ok(m) => m,
        Err(e) => return StreamReply::Missing(req.seq, e.to_string()),
    };
    if meta.len() > MAX_FILE as u64 {
        return StreamReply::Missing(req.seq, format!("{trimmed} exceeds 32 MiB limit"));
    }
    let disk_key = meta
        .modified()
        .ok()
        .map(|mtime| (canon.clone(), mtime, meta.len()));
    let valid_expected = req
        .known_hash
        .as_deref()
        .filter(|h| blake3::Hash::from_hex(h).is_ok());

    if let (Some(expected), Some(key)) = (valid_expected, disk_key.as_ref()) {
        if HASH_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .is_some_and(|h| h == expected)
        {
            return StreamReply::NotModified(req.seq);
        }
    }

    let bytes = match fs::read(&canon) {
        Ok(b) => b,
        Err(e) => return StreamReply::Missing(req.seq, e.to_string()),
    };
    if bytes.len() > MAX_FILE {
        return StreamReply::Missing(req.seq, format!("{trimmed} exceeds 32 MiB limit"));
    }
    let hash = blake3::hash(&bytes).to_hex().to_string();
    if let Some(key) = disk_key {
        if key.2 == bytes.len() as u64 {
            let mut cache = HASH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if cache.len() >= 32_768 {
                cache.clear();
            }
            cache.insert(key, hash.clone());
        }
    }
    if valid_expected == Some(hash.as_str()) {
        return StreamReply::NotModified(req.seq);
    }
    let raw_len = bytes.len() as u32;
    match zstd::bulk::compress(&bytes, 1) {
        Ok(compressed) => {
            let mut frame = Vec::with_capacity(1 + 8 + 4 + compressed.len());
            frame.push(frame_tag);
            frame.extend_from_slice(&req.seq.to_le_bytes());
            frame.extend_from_slice(&raw_len.to_le_bytes());
            frame.extend_from_slice(&compressed);
            StreamReply::Data(frame)
        }
        Err(e) => StreamReply::Missing(req.seq, e.to_string()),
    }
}

enum StreamEntry {
    Queued {
        priority: u8,
        known_hash: Option<String>,
    },
    InFlight {
        known_hash: Option<String>,
    },
    Ready(String),
    Missing(String),
}

pub(super) struct OutboundFetch {
    pub seq: u64,
    pub id: String,
    pub known_hash: Option<String>,
    pub priority: u8,
}

struct LocalStreamInner {
    cache_root: PathBuf,
    blobs_dir: PathBuf,
    cap_bytes: u64,
    _temp_guard: Option<Arc<tempfile::TempDir>>,
    index: HashMap<String, String>,
    dirty_index_writes: usize,
    bytes_since_prune: u64,
    entries: HashMap<String, StreamEntry>,
    live: HashMap<String, Weak<Vec<u8>>>,
    pending_queues: [VecDeque<String>; 4],
    in_flight: HashMap<u64, (String, Option<String>)>,
    next_seq: u64,
    fetched_files: usize,
    fetched_bytes: u64,
    cache_hits: usize,
    bytes_saved: u64,
    active: bool,
}

impl LocalStreamInner {
    fn save_index(&mut self) {
        if self.dirty_index_writes == 0 {
            return;
        }
        let Ok(json) = serde_json::to_vec(&self.index) else {
            return;
        };
        let dest = self.cache_root.join("stream-index.json");
        let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .cache_root
            .join(format!("stream-index.{}.{seq}.tmp", std::process::id()));
        if fs::write(&tmp, &json).is_ok() {
            if fs::rename(&tmp, &dest).is_ok() {
                self.dirty_index_writes = 0;
            } else {
                let _ = fs::remove_file(&tmp);
            }
        }
    }

    fn queued_count(&self) -> usize {
        self.entries
            .values()
            .filter(|e| matches!(e, StreamEntry::Queued { .. }))
            .count()
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct LocalStreamStats {
    pub fetched_files: usize,
    pub fetched_bytes: u64,
    pub cache_hits: usize,
    pub bytes_saved: u64,
    pub in_flight: usize,
    pub queued: usize,
}

/// Guest-side persistent LRU + prioritized on-demand cache for
/// `.rustudio-local-content` files streamed from the paired host.
/// Validates cached blobs via `known_hash` (`If-None-Match`) so unchanged
/// files survive Disconnect and app restarts with zero re-transfer.
pub(super) struct LocalStreamCache {
    inner: Arc<Mutex<LocalStreamInner>>,
}

impl Drop for LocalStreamCache {
    fn drop(&mut self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.save_index();
    }
}

impl LocalStreamCache {
    pub const MAX_IN_FLIGHT: usize = 16;
    /// Reserve 4 in-flight slots exclusively for urgent audio/blocking and
    /// high-priority UI/texture fetches so bulk meshes never starve them.
    pub const LOW_PRIO_MAX_IN_FLIGHT: usize = 12;

    pub fn new() -> Result<Self, String> {
        #[cfg(test)]
        {
            let tmp = Arc::new(tempfile::tempdir().map_err(storage_error)?);
            let path = tmp.path().to_path_buf();
            return Self::new_in(path, DEFAULT_PERSISTENT_CACHE_CAP, Some(tmp));
        }
        #[cfg(not(test))]
        {
            let root = persistent_cache_root();
            match Self::new_in(root, DEFAULT_PERSISTENT_CACHE_CAP, None) {
                Ok(cache) => Ok(cache),
                Err(_) => {
                    // Fall back to a temporary directory if the persistent cache dir is unwritable.
                    let tmp = Arc::new(tempfile::tempdir().map_err(storage_error)?);
                    let path = tmp.path().to_path_buf();
                    Self::new_in(path, DEFAULT_PERSISTENT_CACHE_CAP, Some(tmp))
                }
            }
        }
    }

    pub(super) fn new_in(
        cache_root: PathBuf,
        cap_bytes: u64,
        temp_guard: Option<Arc<tempfile::TempDir>>,
    ) -> Result<Self, String> {
        let blobs_dir = cache_root.join("blobs");
        fs::create_dir_all(&blobs_dir).map_err(storage_error)?;
        prune_lru(&blobs_dir, cap_bytes);
        let index: HashMap<String, String> = fs::read(cache_root.join("stream-index.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Ok(Self {
            inner: Arc::new(Mutex::new(LocalStreamInner {
                cache_root,
                blobs_dir,
                cap_bytes,
                _temp_guard: temp_guard,
                index,
                dirty_index_writes: 0,
                bytes_since_prune: 0,
                entries: HashMap::new(),
                live: HashMap::new(),
                pending_queues: Default::default(),
                in_flight: HashMap::new(),
                next_seq: 1,
                fetched_files: 0,
                fetched_bytes: 0,
                cache_hits: 0,
                bytes_saved: 0,
                active: false,
            })),
        })
    }

    pub fn activate(&self) -> assets::DeviceLocalFetch {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.active = true;
        // Re-queue any entries that were interrupted on a previous stop.
        let interrupted: Vec<(String, Option<String>)> =
            g.in_flight.drain().map(|(_, v)| v).collect();
        for (key, known_hash) in interrupted {
            if matches!(g.entries.get(&key), Some(StreamEntry::InFlight { .. })) {
                let prio = assets::classify_local_priority(&key).min(3);
                g.entries.insert(
                    key.clone(),
                    StreamEntry::Queued {
                        priority: prio,
                        known_hash,
                    },
                );
                g.pending_queues[prio as usize].push_back(key);
            }
        }
        drop(g);
        let inner = Arc::clone(&self.inner);
        Arc::new(move |id, raw_priority| {
            let key = canonical_local_key(id);
            if key.is_empty() || key.len() > 1024 {
                return assets::Fetch::Unavailable("Invalid local asset path".into());
            }
            let priority = raw_priority.min(3);
            let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
            if !g.active {
                return assets::Fetch::Unavailable("Device session ended".into());
            }
            match g.entries.get(&key) {
                Some(StreamEntry::Ready(hash)) => {
                    if let Some(bytes) = g.live.get(hash).and_then(Weak::upgrade) {
                        return assets::Fetch::Ready(bytes);
                    }
                    let hash = hash.clone();
                    let path = g.blobs_dir.join(&hash);
                    drop(g);
                    match fs::read(&path) {
                        Ok(raw) => {
                            touch_blob(&path);
                            let bytes = Arc::new(raw);
                            let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                            g.live.insert(hash, Arc::downgrade(&bytes));
                            assets::Fetch::Ready(bytes)
                        }
                        Err(_) => {
                            // Evicted from cache; re-queue seamlessly without known_hash.
                            let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                            g.entries.insert(
                                key.clone(),
                                StreamEntry::Queued {
                                    priority,
                                    known_hash: None,
                                },
                            );
                            g.pending_queues[priority as usize].push_back(key);
                            assets::Fetch::Pending
                        }
                    }
                }
                Some(StreamEntry::Queued {
                    priority: cur_prio,
                    known_hash,
                }) => {
                    if priority < *cur_prio {
                        let known_hash = known_hash.clone();
                        g.entries.insert(
                            key.clone(),
                            StreamEntry::Queued {
                                priority,
                                known_hash,
                            },
                        );
                        g.pending_queues[priority as usize].push_back(key);
                    }
                    assets::Fetch::Pending
                }
                Some(StreamEntry::InFlight { .. }) => assets::Fetch::Pending,
                Some(StreamEntry::Missing(reason)) => assets::Fetch::Unavailable(reason.clone()),
                None => {
                    let known_hash = g.index.get(&key).cloned().filter(|h| {
                        blake3::Hash::from_hex(h).is_ok() && g.blobs_dir.join(h).is_file()
                    });
                    g.entries.insert(
                        key.clone(),
                        StreamEntry::Queued {
                            priority,
                            known_hash,
                        },
                    );
                    g.pending_queues[priority as usize].push_back(key);
                    assets::Fetch::Pending
                }
            }
        })
    }

    pub fn deactivate(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.active = false;
        let in_flight: Vec<String> = g.in_flight.drain().map(|(_, (k, _))| k).collect();
        for key in in_flight {
            g.entries.remove(&key);
        }
        let mut queued = Vec::new();
        for bucket in &mut g.pending_queues {
            queued.extend(bucket.drain(..));
        }
        for key in queued {
            if matches!(g.entries.get(&key), Some(StreamEntry::Queued { .. })) {
                g.entries.remove(&key);
            }
        }
        g.save_index();
    }

    pub fn next_request(&self) -> Option<OutboundFetch> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !g.active || g.in_flight.len() >= Self::MAX_IN_FLIGHT {
            return None;
        }
        let max_bucket = if g.in_flight.len() >= Self::LOW_PRIO_MAX_IN_FLIGHT {
            2 // Only urgent (0) and high (1) may use the reserved slots.
        } else {
            4
        };
        for bucket in 0..max_bucket {
            while let Some(key) = g.pending_queues[bucket].pop_front() {
                let Some(StreamEntry::Queued {
                    priority,
                    known_hash,
                }) = g.entries.get(&key)
                else {
                    continue;
                };
                if *priority as usize != bucket {
                    // Superseded by an earlier promotion to a higher bucket.
                    continue;
                }
                let priority = *priority;
                let known_hash = known_hash.clone();
                let seq = g.next_seq;
                g.next_seq = g.next_seq.wrapping_add(1).max(1);
                g.entries.insert(
                    key.clone(),
                    StreamEntry::InFlight {
                        known_hash: known_hash.clone(),
                    },
                );
                g.in_flight.insert(seq, (key.clone(), known_hash.clone()));
                return Some(OutboundFetch {
                    seq,
                    id: key,
                    known_hash,
                    priority,
                });
            }
        }
        None
    }

    pub fn receive_not_modified(&self, seq: u64) {
        let changed = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some((key, known_hash)) = g.in_flight.remove(&seq) else {
                return;
            };
            if let Some(hash) = known_hash {
                let path = g.blobs_dir.join(&hash);
                if let Ok(meta) = fs::metadata(&path) {
                    if meta.is_file() {
                        touch_blob(&path);
                        g.cache_hits += 1;
                        g.bytes_saved = g.bytes_saved.saturating_add(meta.len());
                        g.entries.insert(key, StreamEntry::Ready(hash));
                        true
                    } else {
                        let prio = assets::classify_local_priority(&key).min(3);
                        g.entries.insert(
                            key.clone(),
                            StreamEntry::Queued {
                                priority: prio,
                                known_hash: None,
                            },
                        );
                        g.pending_queues[prio as usize].push_back(key);
                        false
                    }
                } else {
                    let prio = assets::classify_local_priority(&key).min(3);
                    g.entries.insert(
                        key.clone(),
                        StreamEntry::Queued {
                            priority: prio,
                            known_hash: None,
                        },
                    );
                    g.pending_queues[prio as usize].push_back(key);
                    false
                }
            } else {
                g.entries.remove(&key);
                false
            }
        };
        if changed {
            assets::bump_device_content_generation();
        }
    }

    pub fn receive_frame(&self, payload: &[u8]) -> Result<(), String> {
        if payload.len() < 12 {
            return Err("Truncated device asset frame".into());
        }
        let seq = u64::from_le_bytes(payload[0..8].try_into().unwrap());
        let raw_len = u32::from_le_bytes(payload[8..12].try_into().unwrap()) as usize;
        if raw_len > MAX_FILE {
            return Err("Streamed device asset exceeds 32 MiB limit".into());
        }
        let (key, blobs_dir) = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some((key, _)) = g.in_flight.remove(&seq) else {
                // Late response after a cancel/stop; safely ignore.
                return Ok(());
            };
            (key, g.blobs_dir.clone())
        };
        let raw = zstd::bulk::decompress(&payload[12..], raw_len)
            .map_err(|_| "Invalid compressed streamed device asset")?;
        if raw.len() != raw_len {
            return Err("Incomplete streamed device asset".into());
        }
        let hash = blake3::hash(&raw).to_hex().to_string();
        write_blob_atomic(&blobs_dir, &hash, &raw)?;
        let bytes = Arc::new(raw);
        let should_prune = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.fetched_files += 1;
            g.fetched_bytes += raw_len as u64;
            g.bytes_since_prune = g.bytes_since_prune.saturating_add(raw_len as u64);
            g.live.insert(hash.clone(), Arc::downgrade(&bytes));
            if g.index.get(&key).map(String::as_str) != Some(hash.as_str()) {
                g.index.insert(key.clone(), hash.clone());
                g.dirty_index_writes += 1;
                if g.dirty_index_writes >= 32 {
                    g.save_index();
                }
            }
            g.entries.insert(key, StreamEntry::Ready(hash));
            let step = PRUNE_WRITE_STEP.min((g.cap_bytes / 4).max(1));
            if g.bytes_since_prune >= step {
                g.bytes_since_prune = 0;
                Some((g.blobs_dir.clone(), g.cap_bytes))
            } else {
                None
            }
        };
        if let Some((dir, cap)) = should_prune {
            prune_lru(&dir, cap);
        }
        assets::bump_device_content_generation();
        Ok(())
    }

    pub fn receive_missing(&self, seq: u64, reason: String) {
        let changed = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((key, _)) = g.in_flight.remove(&seq) {
                g.entries.insert(key, StreamEntry::Missing(reason));
                true
            } else {
                false
            }
        };
        if changed {
            assets::bump_device_content_generation();
        }
    }

    pub fn stats(&self) -> LocalStreamStats {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        LocalStreamStats {
            fetched_files: g.fetched_files,
            fetched_bytes: g.fetched_bytes,
            cache_hits: g.cache_hits,
            bytes_saved: g.bytes_saved,
            in_flight: g.in_flight.len(),
            queued: g.queued_count(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn batches_large_manifests_and_counts_identical_files_once() {
        let mut guest = Downloads::default();
        let mut entries = vec![];
        for i in 0..5000usize {
            entries.push(Entry {
                id: format!("rbxasset://models/project/{i}.mesh"),
                hash: blake3::hash(&(i / 2).to_le_bytes()).to_hex().to_string(),
                size: 128 * 1024,
            });
        }
        guest.begin(entries).unwrap();
        assert_eq!(guest.total, 2500 * 128 * 1024);
        assert_eq!(guest.next().len(), 32);
        assert!(guest.content().is_err());
        assert!(guest.receive(vec![0]).is_err());
        assert_eq!(guest.done, 0);
    }

    #[test]
    fn transfer_sample_place_if_configured() {
        let Some(path) = std::env::var_os("RUSTUDIO_TEST_MEDIA_PLACE") else {
            return;
        };
        let doc = rustudio_core::doc::Document::open(std::path::Path::new(&path)).unwrap();
        let pack = pack(doc.save_snapshot_async()).unwrap();
        let mut guest = Downloads::default();
        guest.begin(pack.entries.clone()).unwrap();
        eprintln!(
            "{} references, {} unique, {} missing, {} bytes",
            pack.entries.len(),
            pack.data.len(),
            pack.missing,
            guest.total
        );
        assert!(!pack.entries.is_empty());
        let mut sent = 0;
        let mut batches = 0;
        while !guest.pending.is_empty() {
            let batch = pack.encode(&guest.next()).unwrap();
            sent += batch.len();
            batches += 1;
            guest.receive(batch).unwrap();
        }
        eprintln!("{sent} bytes compressed in {batches} batches");
        let reader = guest.content().unwrap();
        for entry in &pack.entries {
            let data = reader(&entry.id).unwrap();
            assert_eq!(blake3::hash(&data).to_hex().as_str(), entry.hash);
        }
        guest.begin(pack.entries).unwrap();
        assert!(guest.next().is_empty());
        assert_eq!(guest.done, guest.total);
    }
}
