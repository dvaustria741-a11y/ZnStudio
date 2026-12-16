//! Virtual persistent filesystem for Rustudio Web plugins (`wasm32`).
//!
//! Small JSON state (metadata, permissions, plugin settings, shortcuts, widget
//! layout, built-in suite prefs) is stored synchronously in `localStorage`.
//! Binary plugin files (`.lua`, `.luau`, `.rbxm`, `.rbxmx`) live in an
//! in-memory map mirrored to browser IndexedDB (`window.__rswPluginsIdb` in
//! `web/index.html`) so plugins load synchronously inside `PluginHost` and
//! survive page reloads without hitting `localStorage` size limits.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use wasm_bindgen::JsCast as _;
use wasm_bindgen::JsValue;

static FILES: OnceLock<Mutex<BTreeMap<String, Vec<u8>>>> = OnceLock::new();
static HYDRATED: AtomicBool = AtomicBool::new(false);

fn store() -> &'static Mutex<BTreeMap<String, Vec<u8>>> {
    FILES.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Normalizes a virtual path to `/a/b/c` with forward slashes and no trailing slash.
pub fn norm(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let trimmed = raw.trim_end_matches('/');
    if trimmed.starts_with('/') {
        trimmed.to_string()
    } else if trimmed.is_empty() {
        "/".to_string()
    } else {
        format!("/{trimmed}")
    }
}

fn idb_obj() -> Option<JsValue> {
    let win = web_sys::window()?;
    let val = js_sys::Reflect::get(&win, &JsValue::from_str("__rswPluginsIdb")).ok()?;
    if val.is_undefined() || val.is_null() {
        None
    } else {
        Some(val)
    }
}

/// Drains the initial IndexedDB preload into the in-memory store once ready.
/// Returns `true` on the single call that finishes hydrating (so `PluginManager`
/// can immediately queue restored local and installed plugins for loading).
pub fn poll_hydrate() -> bool {
    if HYDRATED.load(Ordering::Relaxed) {
        return false;
    }
    let Some(idb) = idb_obj() else {
        HYDRATED.store(true, Ordering::Relaxed);
        return true;
    };
    let ready = js_sys::Reflect::get(&idb, &JsValue::from_str("ready"))
        .ok()
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok())
        .and_then(|f| f.call0(&idb).ok())
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    if !ready {
        return false;
    }
    if let Some(arr) = js_sys::Reflect::get(&idb, &JsValue::from_str("takeInitial"))
        .ok()
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok())
        .and_then(|f| f.call0(&idb).ok())
        .and_then(|v| v.dyn_into::<js_sys::Array>().ok())
    {
        if let Ok(mut g) = store().lock() {
            for item in arr.iter() {
                let key = js_sys::Reflect::get(&item, &JsValue::from_str("key"))
                    .ok()
                    .and_then(|v| v.as_string());
                let bytes = js_sys::Reflect::get(&item, &JsValue::from_str("bytes"))
                    .ok()
                    .and_then(|v| v.dyn_into::<js_sys::Uint8Array>().ok())
                    .map(|u| u.to_vec());
                if let (Some(k), Some(b)) = (key, bytes) {
                    // Never clobber a file already written during this session before IDB resolved.
                    g.entry(k).or_insert(b);
                }
            }
        }
    }
    HYDRATED.store(true, Ordering::Relaxed);
    true
}

pub fn is_hydrated() -> bool {
    HYDRATED.load(Ordering::Relaxed)
}

pub fn read(path: &Path) -> Option<Vec<u8>> {
    let key = norm(path);
    store().lock().ok()?.get(&key).cloned()
}

pub fn len(path: &Path) -> Option<u64> {
    let key = norm(path);
    store().lock().ok()?.get(&key).map(|b| b.len() as u64)
}

pub fn exists(path: &Path) -> bool {
    let key = norm(path);
    store().lock().ok().is_some_and(|g| g.contains_key(&key))
}

/// Writes `bytes` to `path` in memory and mirrors to IndexedDB when `persist` is true.
pub fn write(path: &Path, bytes: Vec<u8>, persist: bool) {
    let key = norm(path);
    if persist {
        if let Some(idb) = idb_obj() {
            if let Ok(f) = js_sys::Reflect::get(&idb, &JsValue::from_str("put"))
                .and_then(|v| v.dyn_into::<js_sys::Function>())
            {
                let arr = js_sys::Uint8Array::from(bytes.as_slice());
                let _ = f.call2(&idb, &JsValue::from_str(&key), &arr.into());
            }
        }
    }
    if let Ok(mut g) = store().lock() {
        g.insert(key, bytes);
    }
}

pub fn remove(path: &Path) -> bool {
    let key = norm(path);
    if let Some(idb) = idb_obj() {
        if let Ok(f) = js_sys::Reflect::get(&idb, &JsValue::from_str("del"))
            .and_then(|v| v.dyn_into::<js_sys::Function>())
        {
            let _ = f.call1(&idb, &JsValue::from_str(&key));
        }
    }
    store().lock().ok().is_some_and(|mut g| g.remove(&key).is_some())
}

pub fn remove_prefix(dir: &Path) -> bool {
    let prefix = format!("{}/", norm(dir).trim_end_matches('/'));
    if let Some(idb) = idb_obj() {
        if let Ok(f) = js_sys::Reflect::get(&idb, &JsValue::from_str("delPrefix"))
            .and_then(|v| v.dyn_into::<js_sys::Function>())
        {
            let _ = f.call1(&idb, &JsValue::from_str(&prefix));
        }
    }
    if let Ok(mut g) = store().lock() {
        let before = g.len();
        g.retain(|k, _| !k.starts_with(&prefix));
        g.len() != before
    } else {
        false
    }
}

/// Lists all stored file paths strictly inside `dir`.
pub fn list_under(dir: &Path) -> Vec<PathBuf> {
    let prefix = format!("{}/", norm(dir).trim_end_matches('/'));
    let Ok(g) = store().lock() else {
        return Vec::new();
    };
    g.keys()
        .filter(|k| k.starts_with(&prefix))
        .map(PathBuf::from)
        .collect()
}

pub fn local_storage_get(key: &str) -> Option<String> {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(key).ok().flatten())
}

pub fn local_storage_set(key: &str, value: &str) -> Result<(), String> {
    let storage = web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .ok_or_else(|| "browser localStorage unavailable".to_string())?;
    storage
        .set_item(key, value)
        .map_err(|_| "browser localStorage quota exceeded".to_string())
}

pub fn local_storage_remove(key: &str) {
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = storage.remove_item(key);
    }
}
