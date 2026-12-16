//! plugin:GetSetting / plugin:SetSetting, kept as Studio keeps them: one
//! JSON object per settings file, `<user id>/InstalledPlugins/<key>/
//! settings.json`, where the key is "0" for every local plugin (they share
//! one file) and the asset id for an installed one. Measured in Studio
//! 0.747 (2026-11-14): a SetSetting is on disk at once and read by the
//! plugin's copies in the Play server and client; numbers, booleans,
//! strings and tables are stored as JSON; other values as text: a Vector3
//! or Color3 as its tostring ("1, 2, 3"), an EnumItem as its Name
//! ("Grass"), anything else (an Instance, a function) as its type name.
//! GetSetting of a missing key is nil.
//!
//! The files live under rustudio's plugin store root (`<data>/rustudio`,
//! matching `plugin_store::default_root()`; `RUSTUDIO_PLUGIN_DATA` moves it,
//! for tests), never in a Studio or Vinegar folder. Legacy files written
//! under `<data>/plugin-data` are still read as a fallback if no file exists
//! at the store root yet.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use mlua::{Lua, Value};
use serde_json::{Map, Value as Json};

/// The signed-in user's id (0 signed out): the settings folder, and
/// GetStudioUserId. (It lives in the engine: StudioService.GetUserId reads
/// it there too.)
pub use rustudio_engine::runtime::domains::plugin_api::{set_user_id, user_id};

/// Serializes reads and writes of the settings files (the edit and Play
/// VMs share them).
static LOCK: Mutex<()> = Mutex::new(());
#[cfg(not(target_arch = "wasm32"))]
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Retry backoff (in ms) after transient read, parse, or rename errors (6 attempts total).
#[cfg(not(target_arch = "wasm32"))]
const RETRY_DELAYS_MS: [u64; 5] = [10, 20, 40, 80, 120];

#[cfg(not(target_arch = "wasm32"))]
struct FileLockGuard(std::fs::File);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for FileLockGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn lock_settings_dir(dir: &std::path::Path, exclusive: bool) -> Result<Option<FileLockGuard>, String> {
    if !exclusive && !dir.exists() {
        return Ok(None);
    }
    let lock_path = dir.join(".settings.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("{}: {e}", lock_path.display()))?;
    let res = if exclusive { file.lock() } else { file.lock_shared() };
    match res {
        Ok(()) => Ok(Some(FileLockGuard(file))),
        // Android (and some sandboxed/network filesystems) do not support
        // `File::lock()`; in-process serialization is already guaranteed by `LOCK`.
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => Ok(None),
        Err(e) => Err(format!("{}: {e}", lock_path.display())),
    }
}

pub fn data_root() -> PathBuf {
    #[cfg(target_arch = "wasm32")]
    {
        return crate::plugin_store::default_root();
    }
    #[cfg(not(target_arch = "wasm32"))]
    match std::env::var_os("RUSTUDIO_PLUGIN_DATA") {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => crate::plugin_store::default_root(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn legacy_file(key: &str) -> Option<PathBuf> {
    if std::env::var_os("RUSTUDIO_PLUGIN_DATA").is_some_and(|p| !p.is_empty())
        || std::env::var_os("RUSTUDIO_PLUGIN_ROOT").is_some_and(|p| !p.is_empty())
    {
        return None;
    }
    Some(
        rustudio_core::paths::data()
            .join("plugin-data")
            .join(user_id().to_string())
            .join("InstalledPlugins")
            .join(key)
            .join("settings.json"),
    )
}

pub fn file(key: &str) -> PathBuf {
    data_root()
        .join(user_id().to_string())
        .join("InstalledPlugins")
        .join(key)
        .join("settings.json")
}

#[cfg(not(target_arch = "wasm32"))]
fn read_json_map(path: &std::path::Path) -> Result<Option<Map<String, Json>>, String> {
    for attempt in 0..=RETRY_DELAYS_MS.len() {
        match std::fs::read(path) {
            Ok(bytes) => match serde_json::from_slice::<Json>(&bytes) {
                Ok(Json::Object(m)) => return Ok(Some(m)),
                Ok(_) => {
                    let msg = format!("plugin settings file {} is not a JSON object", path.display());
                    log::warn!("{msg}");
                    return Err(msg);
                }
                Err(err) => {
                    if let Some(&delay) = RETRY_DELAYS_MS.get(attempt) {
                        std::thread::sleep(std::time::Duration::from_millis(delay));
                        let _ = err;
                        continue;
                    }
                    let msg = format!("could not parse plugin settings {}: {err}", path.display());
                    log::warn!("{msg}");
                    return Err(msg);
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                if let Some(&delay) = RETRY_DELAYS_MS.get(attempt) {
                    std::thread::sleep(std::time::Duration::from_millis(delay));
                    let _ = err;
                    continue;
                }
                let msg = format!("could not read plugin settings {}: {err}", path.display());
                log::warn!("{msg}");
                return Err(msg);
            }
        }
    }
    unreachable!()
}

#[cfg(not(target_arch = "wasm32"))]
fn read_all(path: &std::path::Path, legacy: Option<&std::path::Path>) -> Result<Option<Map<String, Json>>, String> {
    if let Some(m) = read_json_map(path)? {
        return Ok(Some(m));
    }
    if let Some(old) = legacy {
        if let Some(m) = read_json_map(old)? {
            return Ok(Some(m));
        }
    }
    Ok(None)
}

#[cfg(not(target_arch = "wasm32"))]
fn get_at(path: &std::path::Path, legacy: Option<&std::path::Path>, name: &str) -> Option<Json> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _flock = path.parent().and_then(|dir| lock_settings_dir(dir, false).ok().flatten());
    match read_all(path, legacy) {
        Ok(Some(mut m)) => m.remove(name),
        Ok(None) | Err(_) => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn set_at(
    path: &std::path::Path,
    legacy: Option<&std::path::Path>,
    name: &str,
    value: Option<Json>,
) -> Result<(), String> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = path.parent().ok_or_else(|| format!("no parent for {}", path.display()))?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let _flock = lock_settings_dir(dir, true)?;
    let mut all = read_all(path, legacy)?.unwrap_or_default();
    match value {
        Some(v) => {
            all.insert(name.to_string(), v);
        }
        None => {
            all.remove(name);
        }
    }
    let text = studio_json(&Json::Object(all), true);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".settings.{}.{seq}.tmp", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let mut last_err = None;
    for attempt in 0..=RETRY_DELAYS_MS.len() {
        match std::fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if let Some(&delay) = RETRY_DELAYS_MS.get(attempt) {
                    std::thread::sleep(std::time::Duration::from_millis(delay));
                }
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(format!("{}: {}", path.display(), last_err.unwrap()))
}

#[cfg(target_arch = "wasm32")]
fn web_settings_key(key: &str) -> String {
    format!("rustudio.plugin_settings.v1.{}.{key}", user_id())
}

pub fn get(key: &str, name: &str) -> Option<Json> {
    #[cfg(target_arch = "wasm32")]
    {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let raw = crate::plugin_store::web_fs::local_storage_get(&web_settings_key(key))?;
        let Ok(Json::Object(mut m)) = serde_json::from_str::<Json>(&raw) else {
            return None;
        };
        return m.remove(name);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let path = file(key);
        let legacy = legacy_file(key);
        get_at(&path, legacy.as_deref(), name)
    }
}

/// Sets (or with None removes) one setting and writes the file atomically.
pub fn set(key: &str, name: &str, value: Option<Json>) -> Result<(), String> {
    #[cfg(target_arch = "wasm32")]
    {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let sk = web_settings_key(key);
        let mut all = crate::plugin_store::web_fs::local_storage_get(&sk)
            .and_then(|raw| match serde_json::from_str::<Json>(&raw).ok()? {
                Json::Object(m) => Some(m),
                _ => None,
            })
            .unwrap_or_default();
        match value {
            Some(v) => {
                all.insert(name.to_string(), v);
            }
            None => {
                all.remove(name);
            }
        }
        let text = studio_json(&Json::Object(all), true);
        return crate::plugin_store::web_fs::local_storage_set(&sk, &text);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let path = file(key);
        let legacy = legacy_file(key);
        set_at(&path, legacy.as_deref(), name, value)
    }
}

/// Studio's own layout for the file: `{ "a":1, "t":{  "x":[ true,"y" ] } }`.
fn studio_json(v: &Json, top: bool) -> String {
    match v {
        Json::Object(m) if m.is_empty() => if top { "{}".into() } else { "{  }".into() },
        Json::Object(m) => {
            let body: Vec<String> = m
                .iter()
                .map(|(k, v)| format!("{}:{}", Json::String(k.clone()), studio_json(v, false)))
                .collect();
            if top {
                format!("{{ {} }}", body.join(", "))
            } else {
                format!("{{  {} }}", body.join(", "))
            }
        }
        Json::Array(a) if a.is_empty() => "[  ]".into(),
        Json::Array(a) => {
            let body: Vec<String> = a.iter().map(|v| studio_json(v, false)).collect();
            format!("[ {} ]", body.join(","))
        }
        other => other.to_string(),
    }
}

/// A Lua value as Studio stores it (see the header). None
/// for nil (the key is removed). A table with an array part keeps only that
/// part (`{1,2,x=3}` → `[1,2]`, `{[1]=1,[3]=3}` → `[1]`); otherwise its
/// keys become strings (`{[10]="a"}` → `{"10":"a"}`). NaN and infinities:
/// Studio writes a bare `NAN` / `INF` that makes the whole shared file
/// unreadable (F25, every setting lost); rustudio stores nothing for that
/// key instead, so the other plugins' settings survive.
pub fn to_json(lua: &Lua, v: &Value, depth: usize) -> Option<Json> {
    Some(match v {
        Value::Nil => return None,
        Value::Boolean(b) => Json::Bool(*b),
        Value::Integer(i) => Json::from(*i),
        Value::Number(n) => {
            if !n.is_finite() {
                return None;
            }
            if n.fract() == 0.0 && n.abs() <= 9.007_199_254_740_992e15 {
                Json::from(*n as i64)
            } else {
                serde_json::Number::from_f64(*n).map(Json::Number)?
            }
        }
        Value::String(s) => Json::String(s.to_string_lossy()),
        Value::Table(t) if depth < 64 => {
            let mut arr = Vec::new();
            let mut k = 1usize;
            loop {
                let item: Value = t.raw_get(k).unwrap_or(Value::Nil);
                if item.is_nil() {
                    break;
                }
                arr.push(to_json(lua, &item, depth + 1).unwrap_or(Json::Null));
                k += 1;
            }
            if !arr.is_empty() {
                Json::Array(arr)
            } else {
                let mut m = Map::new();
                for (k, v) in t.clone().pairs::<Value, Value>().flatten() {
                    let key = match &k {
                        Value::String(s) => s.to_string_lossy(),
                        Value::Integer(i) => i.to_string(),
                        Value::Number(n) if n.fract() == 0.0 => format!("{}", *n as i64),
                        other => lua_tostring(lua, other),
                    };
                    if let Some(j) = to_json(lua, &v, depth + 1) {
                        m.insert(key, j);
                    }
                }
                Json::Object(m)
            }
        }
        Value::UserData(ud) => {
            let ty = lua_typeof(lua, v);
            match ty.as_str() {
                "EnumItem" => {
                    let name = ud.borrow::<rustudio_engine::ltypes::LEnumItem>().map(|e| e.name.clone()).ok();
                    Json::String(name.unwrap_or_else(|| lua_tostring(lua, v)))
                }
                "Instance" | "RBXScriptSignal" | "RBXScriptConnection" => Json::String(ty),
                _ => Json::String(lua_tostring(lua, v)),
            }
        }
        Value::Buffer(b) => Json::String(format!("buffer {{ Size = {} }}", b.len())),
        // (Vector3 is Luau's native vector: "1, 2, 3" as tostring gives.)
        Value::Function(_) | Value::Thread(_) => Json::String(lua_typeof(lua, v)),
        other => Json::String(lua_tostring(lua, other)),
    })
}

pub fn from_json(lua: &Lua, j: &Json) -> mlua::Result<Value> {
    Ok(match j {
        Json::Null => Value::Nil,
        Json::Bool(b) => Value::Boolean(*b),
        Json::Number(n) => Value::Number(n.as_f64().unwrap_or(0.0)),
        Json::String(s) => Value::String(lua.create_string(s)?),
        Json::Array(a) => {
            let t = lua.create_table()?;
            for (i, v) in a.iter().enumerate() {
                t.raw_set(i + 1, from_json(lua, v)?)?;
            }
            Value::Table(t)
        }
        Json::Object(m) => {
            let t = lua.create_table()?;
            for (k, v) in m {
                t.raw_set(k.as_str(), from_json(lua, v)?)?;
            }
            Value::Table(t)
        }
    })
}

fn lua_typeof(lua: &Lua, v: &Value) -> String {
    lua.globals()
        .get::<mlua::Function>("typeof")
        .and_then(|f| f.call::<String>(v.clone()))
        .unwrap_or_else(|_| v.type_name().to_string())
}

fn lua_tostring(lua: &Lua, v: &Value) -> String {
    lua.globals()
        .get::<mlua::Function>("tostring")
        .and_then(|f| f.call::<String>(v.clone()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn studio_layout() {
        let v: Json = serde_json::from_str(r#"{"a":1,"t":{"x":[true,"y"],"e":[]}}"#).unwrap();
        assert_eq!(studio_json(&v, true), r#"{ "a":1, "t":{  "x":[ true,"y" ], "e":[  ] } }"#);
    }

    #[test]
    fn nested_table_keys_preserve_dots() {
        let lua = Lua::new();
        let v: Value = lua.load(r#"return { ["user_Plugin.rbxm"] = { ["1.2.3"] = true } }"#).eval().unwrap();
        let j = to_json(&lua, &v, 0).unwrap();
        assert_eq!(j["user_Plugin.rbxm"]["1.2.3"], Json::Bool(true));
    }

    #[test]
    fn corrupt_settings_file_is_not_wiped_by_set() {
        let dir = std::env::temp_dir().join(format!(
            "rustudio-settings-corrupt-{}-{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");

        // Corrupt JSON must cause set() to return Err and leave the file untouched.
        let corrupt = r#"{ "eclipse_key": 123, broken"#;
        std::fs::write(&path, corrupt).unwrap();
        let err = set_at(&path, None, "new_key", Some(Json::Bool(true))).unwrap_err();
        assert!(err.contains("could not parse"), "unexpected error: {err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), corrupt);

        // Non-object JSON must also be preserved rather than silently overwritten.
        let non_obj = "[1, 2, 3]";
        std::fs::write(&path, non_obj).unwrap();
        let err = set_at(&path, None, "new_key", Some(Json::Bool(true))).unwrap_err();
        assert!(err.contains("not a JSON object"), "unexpected error: {err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), non_obj);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_set_preserves_all_keys() {
        let dir = std::env::temp_dir().join(format!(
            "rustudio-settings-concurrent-{}-{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");

        let mut threads = Vec::new();
        for t in 0..8 {
            let p = path.clone();
            threads.push(std::thread::spawn(move || {
                for i in 0..10 {
                    let key = format!("t{t}_k{i}");
                    set_at(&p, None, &key, Some(Json::from((t * 100 + i) as i64))).unwrap();
                    assert_eq!(get_at(&p, None, &key), Some(Json::from((t * 100 + i) as i64)));
                }
            }));
        }
        for th in threads {
            th.join().unwrap();
        }

        for t in 0..8 {
            for i in 0..10 {
                let key = format!("t{t}_k{i}");
                assert_eq!(
                    get_at(&path, None, &key),
                    Some(Json::from((t * 100 + i) as i64)),
                    "missing key {key} after concurrent writes"
                );
            }
        }
        assert!(dir.join(".settings.lock").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
