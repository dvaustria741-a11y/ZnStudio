//! Avatar web requests for AvatarEditorService (avatar_aes.luau): each one
//! runs on a worker thread with the signed-in session (the same endpoints
//! Studio calls, found in Studio; checks/parity/avatar.md) and
//! the calling script polls it from Luau, so the *Async methods yield on the
//! task scheduler like Studio's. Read-only: GETs, and the catalog's
//! read-only batch-details POST. Signed out, a request fails the way an
//! offline Studio's does ("HTTP 401 (Unauthorized)").

use std::collections::HashMap;
use std::sync::Mutex;

type Reply = Result<(u16, String), String>;

struct Jobs {
    next: u64,
    done: HashMap<u64, Option<Reply>>,
}

static JOBS: std::sync::LazyLock<Mutex<Jobs>> =
    std::sync::LazyLock::new(|| Mutex::new(Jobs { next: 1, done: HashMap::new() }));

/// The signed-in session, waiting briefly for a check still under way.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn session() -> Option<rustudio_account::session::Session> {
    if !rustudio_core::assets::wait_for_session(std::time::Duration::from_secs(20)) {
        return None;
    }
    let client = rustudio_core::assets::session_client()?;
    let g = client.lock().ok()?;
    g.as_ref().map(|c| c.session.downloader())
}

/// The signed-in user's id (0 signed out).
pub fn user_id() -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        0
    }
    #[cfg(not(target_arch = "wasm32"))]
    rustudio_core::assets::session_client()
        .and_then(|c| c.lock().ok().and_then(|g| g.as_ref().map(|c| c.user_id())))
        .unwrap_or(0)
}

fn reason(status: u16) -> &'static str {
    #[cfg(not(target_arch = "wasm32"))]
    {
        ureq::http::StatusCode::from_u16(status)
            .ok()
            .and_then(|s| s.canonical_reason())
            .unwrap_or("Error")
    }
    #[cfg(target_arch = "wasm32")]
    match status {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

/// "HTTP 404 (Not Found)", Studio's text for a failed web call.
pub fn http_error(status: u16) -> String {
    format!("HTTP {status} ({})", reason(status))
}

/// Starts a request; poll it with [`poll`].
pub fn start(method: &str, url: String, body: Option<String>) -> u64 {
    let id = {
        let mut j = JOBS.lock().unwrap_or_else(|e| e.into_inner());
        let id = j.next;
        j.next += 1;
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (method, url, body);
            j.done.insert(id, Some(Err(http_error(401))));
            return id;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            j.done.insert(id, None);
            id
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
    let post = method.eq_ignore_ascii_case("POST");
    crate::runtime::domains::spawn_io(move || {
        let r: Reply = match session() {
            None => Err(http_error(401)),
            Some(s) => {
                let r = if post {
                    s.post_csrf(&url, "application/json", body.unwrap_or_default().as_bytes())
                } else {
                    s.get(&url)
                };
                r.map_err(|e| e.to_string())
            }
        };
        if let Ok(mut j) = JOBS.lock() {
            j.done.insert(id, Some(r));
        }
    });
    id
    }
}

/// None while running; the reply once (then forgotten).
pub fn poll(id: u64) -> Option<Reply> {
    let mut j = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    match j.done.get(&id) {
        Some(Some(_)) => j.done.remove(&id).flatten(),
        Some(None) => None,
        None => Some(Err("request not found".into())),
    }
}

type Bytes = Result<Vec<u8>, String>;

static ASSETS: std::sync::LazyLock<Mutex<(u64, HashMap<u64, Option<Bytes>>)>> =
    std::sync::LazyLock::new(|| Mutex::new((1, HashMap::new())));

/// Fetches an asset's bytes the way Studio's avatar loader does: the
/// batch asset API (`POST assetdelivery.roblox.com/v1/assets/batch`, a
/// read-only lookup) with an optional `assetFormat` (Studio asks for
/// `avatar_meshpart_head` for heads, which turns a DynamicHead into its
/// MeshPart head), then the content URL it answers with. Disk-cached per
/// (id, format). Poll with [`poll_asset`].
pub fn start_asset(id: u64, format: Option<String>) -> u64 {
    let job = {
        let mut g = ASSETS.lock().unwrap_or_else(|e| e.into_inner());
        let j = g.0;
        g.0 += 1;
        #[cfg(target_arch = "wasm32")]
        {
            let r = if format.is_none() {
                rustudio_core::assets::remote_cached(id).map(|b| (*b).clone())
            } else {
                Err(http_error(401))
            };
            g.1.insert(j, Some(r));
            return j;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(cached) = prefetch::cached_asset(id, format.as_deref()) {
                g.1.insert(j, Some(Ok((*cached).clone())));
                return j;
            }
            g.1.insert(j, None);
            j
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
    crate::runtime::domains::spawn_io(move || {
        let cache = rustudio_core::assets::cache_dir().join(format!(
            "assets/{id}_{}.bin",
            format.as_deref().unwrap_or("vlatest")
        ));
        let r: Bytes = match std::fs::read(&cache) {
            Ok(b) if !b.is_empty() => Ok(b),
            _ => (|| {
                if format.is_none() {
                    return rustudio_core::assets::remote_cached(id).map(|b| (*b).clone());
                }
                let s = session().ok_or_else(|| http_error(401))?;
                let body = serde_json::json!([{ "assetId": id, "requestId": "0", "assetFormat": format }]).to_string();
                let (status, text) = s
                    .post_csrf("https://assetdelivery.roblox.com/v1/assets/batch", "application/json", body.as_bytes())
                    .map_err(|e| e.to_string())?;
                if status != 200 {
                    return Err(http_error(status));
                }
                let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
                let loc = v
                    .pointer("/0/location")
                    .and_then(|l| l.as_str())
                    .ok_or_else(|| {
                        v.pointer("/0/errors/0/message")
                            .and_then(|m| m.as_str())
                            .unwrap_or("asset not available")
                            .to_string()
                    })?;
                let (status, bytes) = s.fetch_bytes(loc, false).map_err(|e| e.to_string())?;
                if status != 200 {
                    return Err(http_error(status));
                }
                if let Some(dir) = cache.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(&cache, &bytes);
                Ok(bytes)
            })(),
        };
        if let Ok(mut g) = ASSETS.lock() {
            g.1.insert(job, Some(r));
        }
    });
    job
    }
}

pub fn poll_asset(job: u64) -> Option<Bytes> {
    let mut g = ASSETS.lock().unwrap_or_else(|e| e.into_inner());
    match g.1.get(&job) {
        Some(Some(_)) => g.1.remove(&job).flatten(),
        Some(None) => None,
        None => Some(Err("request not found".into())),
    }
}

// ------------------------------------------------------------------ non-blocking prefetch & short cache

#[cfg(not(target_arch = "wasm32"))]
mod prefetch {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, LazyLock, Mutex};
    use rustudio_core::time::{Duration, Instant};

    const HIT_TTL: Duration = Duration::from_secs(60);
    const MISS_TTL: Duration = Duration::from_secs(5);
    const MAX_AVATAR_ENTRIES: usize = 128;
    const MAX_ASSET_ENTRIES: usize = 256;

    type AvatarEntry = (Instant, Option<rustudio_account::avatar::AvatarInfo>);

    static USER_AVATARS: LazyLock<Mutex<HashMap<u64, AvatarEntry>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    static OUTFIT_AVATARS: LazyLock<Mutex<HashMap<u64, AvatarEntry>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    static ASSET_CACHE: LazyLock<Mutex<HashMap<(u64, Option<String>), Option<Arc<Vec<u8>>>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    static PREFETCH_JOBS: LazyLock<Mutex<(u64, HashMap<u64, Arc<AtomicBool>>)>> =
        LazyLock::new(|| Mutex::new((1, HashMap::new())));

    fn fresh(at: Instant, hit: bool) -> bool {
        at.elapsed() < if hit { HIT_TTL } else { MISS_TTL }
    }

    pub fn cached_user_avatar(uid: u64) -> Option<Option<rustudio_account::avatar::AvatarInfo>> {
        let g = USER_AVATARS.lock().ok()?;
        let (at, info) = g.get(&uid)?;
        fresh(*at, info.is_some()).then(|| info.clone())
    }

    pub fn fetch_user_avatar_cached(uid: u64) -> Option<rustudio_account::avatar::AvatarInfo> {
        if let Some(hit) = cached_user_avatar(uid) {
            return hit;
        }
        let info = {
            let json = super::session()
                .and_then(|s| rustudio_account::characters::user_avatar(&s, uid).ok());
            match json {
                Some(v) => Some(crate::avatar::info_from_json(uid, &v)),
                None => rustudio_account::avatar::fetch_avatar(uid).ok(),
            }
        };
        if let Ok(mut g) = USER_AVATARS.lock() {
            if g.len() >= MAX_AVATAR_ENTRIES {
                g.retain(|_, (at, v)| fresh(*at, v.is_some()));
                if g.len() >= MAX_AVATAR_ENTRIES {
                    g.clear();
                }
            }
            g.insert(uid, (Instant::now(), info.clone()));
        }
        info
    }

    pub fn cached_outfit_avatar(oid: u64) -> Option<Option<rustudio_account::avatar::AvatarInfo>> {
        let g = OUTFIT_AVATARS.lock().ok()?;
        let (at, info) = g.get(&oid)?;
        fresh(*at, info.is_some()).then(|| info.clone())
    }

    pub fn fetch_outfit_avatar_cached(oid: u64) -> Option<rustudio_account::avatar::AvatarInfo> {
        if let Some(hit) = cached_outfit_avatar(oid) {
            return hit;
        }
        let info = super::session()
            .and_then(|s| rustudio_account::characters::outfit_details(&s, oid).ok())
            .map(|json| crate::avatar::info_from_json(0, &json));
        if let Ok(mut g) = OUTFIT_AVATARS.lock() {
            if g.len() >= MAX_AVATAR_ENTRIES {
                g.retain(|_, (at, v)| fresh(*at, v.is_some()));
                if g.len() >= MAX_AVATAR_ENTRIES {
                    g.clear();
                }
            }
            g.insert(oid, (Instant::now(), info.clone()));
        }
        info
    }

    pub fn fetch_asset_format_cached(id: u64, format: Option<&str>) -> Option<Arc<Vec<u8>>> {
        let key = (id, format.map(str::to_string));
        if let Ok(g) = ASSET_CACHE.lock() {
            if let Some(hit) = g.get(&key) {
                return hit.clone();
            }
        }
        let bytes = match format {
            Some(fmt) => crate::avatar::asset_in_format(id, fmt),
            None => {
                // Local-only / ledger / disk cache / network fetch (same order as load_asset).
                rustudio_core::assets::local_only_asset_path(id)
                    .and_then(|p| std::fs::read(p).ok())
                    .or_else(|| rustudio_core::assets::upload_ledger_path(id).and_then(|p| std::fs::read(p).ok()))
                    .or_else(|| {
                        let p = rustudio_core::assets::cache_dir().join(format!("assets/{id}_vlatest.bin"));
                        std::fs::read(p).ok().filter(|b| !b.is_empty())
                    })
                    .or_else(|| crate::runtime::domains::assets_cloud::web::load::asset_bytes(id).ok())
            }
        };
        let val = bytes.map(Arc::new);
        if let Ok(mut g) = ASSET_CACHE.lock() {
            if g.len() >= MAX_ASSET_ENTRIES {
                g.clear();
            }
            g.insert(key, val.clone());
        }
        val
    }

    pub fn cached_asset(id: u64, format: Option<&str>) -> Option<Arc<Vec<u8>>> {
        let key = (id, format.map(str::to_string));
        ASSET_CACHE.lock().ok()?.get(&key)?.clone()
    }

    /// Seeds the in-memory asset cache for offline unit tests (no disk or network I/O).
    pub fn seed_asset_for_test(id: u64, bytes: Vec<u8>) {
        if let Ok(mut g) = ASSET_CACHE.lock() {
            g.insert((id, None), Some(Arc::new(bytes)));
        }
    }

    fn alloc_job() -> (u64, Arc<AtomicBool>) {
        let done = Arc::new(AtomicBool::new(false));
        let mut g = PREFETCH_JOBS.lock().unwrap_or_else(|e| e.into_inner());
        let id = g.0;
        g.0 = g.0.wrapping_add(1).max(1);
        g.1.insert(id, done.clone());
        (id, done)
    }

    pub fn start_user_avatar(uid: u64) -> u64 {
        if uid == 0 || cached_user_avatar(uid).is_some() {
            return 0;
        }
        let (job, done) = alloc_job();
        crate::runtime::domains::spawn_io(move || {
            let _ = fetch_user_avatar_cached(uid);
            done.store(true, Ordering::Release);
        });
        job
    }

    pub fn start_outfit_avatar(oid: u64) -> u64 {
        if oid == 0 || cached_outfit_avatar(oid).is_some() {
            return 0;
        }
        let (job, done) = alloc_job();
        crate::runtime::domains::spawn_io(move || {
            let _ = fetch_outfit_avatar_cached(oid);
            done.store(true, Ordering::Release);
        });
        job
    }

    pub fn start_assets(reqs: Vec<(u64, Option<String>)>) -> u64 {
        let mut todo: Vec<(u64, Option<String>)> = Vec::new();
        {
            let g = ASSET_CACHE.lock().ok();
            for req in reqs {
                if req.0 == 0 {
                    continue;
                }
                if g.as_ref().is_some_and(|m| m.contains_key(&req)) {
                    continue;
                }
                if !todo.contains(&req) {
                    todo.push(req);
                }
            }
        }
        if todo.is_empty() {
            return 0;
        }
        let (job, done) = alloc_job();
        let workers = todo.len().min(4);
        let queue = Arc::new(todo);
        let next = Arc::new(AtomicUsize::new(0));
        let remaining = Arc::new(AtomicUsize::new(workers));
        for _ in 0..workers {
            let queue = queue.clone();
            let next = next.clone();
            let remaining = remaining.clone();
            let done = done.clone();
            crate::runtime::domains::spawn_io(move || {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((id, fmt)) = queue.get(i) else { break };
                    let _ = fetch_asset_format_cached(*id, fmt.as_deref());
                }
                if remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
                    done.store(true, Ordering::Release);
                }
            });
        }
        job
    }

    pub fn poll(job: u64) -> bool {
        if job == 0 {
            return true;
        }
        let mut g = PREFETCH_JOBS.lock().unwrap_or_else(|e| e.into_inner());
        match g.1.get(&job) {
            Some(done) if done.load(Ordering::Acquire) => {
                g.1.remove(&job);
                true
            }
            Some(_) => false,
            None => true,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use prefetch::seed_asset_for_test;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use prefetch::{
    cached_user_avatar, fetch_asset_format_cached, fetch_outfit_avatar_cached,
    fetch_user_avatar_cached, poll as poll_prefetch, start_assets as start_prefetch_assets,
    start_outfit_avatar as start_prefetch_outfit_avatar,
    start_user_avatar as start_prefetch_user_avatar,
};

#[cfg(target_arch = "wasm32")]
pub(crate) fn poll_prefetch(_job: u64) -> bool {
    true
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn start_prefetch_user_avatar(_uid: u64) -> u64 {
    0
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn start_prefetch_outfit_avatar(_oid: u64) -> u64 {
    0
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn start_prefetch_assets(_reqs: Vec<(u64, Option<String>)>) -> u64 {
    0
}
