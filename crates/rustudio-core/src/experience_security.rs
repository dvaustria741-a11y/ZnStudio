//! Runtime Experience Security flags (from Experience Settings > Security) and
//! Studio-compatible Local Secrets (`StudioService.Secrets`, `HttpService:GetSecret`).
//!
//! Local Secrets JSON format (matches Roblox Studio's `StudioService.Secrets`):
//! `{ "SECRET_NAME": ["<base64_value>", "<domain_pattern>"] }`
//! where `<domain_pattern>` is `"*"` (any domain), `"example.com"`, `"*.example.com"`,
//! or a comma-separated list of patterns.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::RwLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExperienceSecurity {
    pub universe_id: u64,
    pub studio_access_to_apis_allowed: bool,
    pub allow_third_party_sales: bool,
    pub allow_third_party_teleports: bool,
    pub allow_mesh_texture_apis: bool,
}

static ACTIVE_SECURITY: RwLock<Option<ExperienceSecurity>> = RwLock::new(None);

/// Updates the active experience's security flags (called when Experience Settings
/// finishes loading or saving a cloud snapshot).
pub fn set_security(sec: ExperienceSecurity) {
    if let Ok(mut g) = ACTIVE_SECURITY.write() {
        *g = Some(sec);
    }
}

/// Clears active cloud security flags (called when switching/closing a place).
pub fn clear_security() {
    if let Ok(mut g) = ACTIVE_SECURITY.write() {
        *g = None;
    }
}

/// Returns the currently loaded experience security flags, if any.
pub fn current_security() -> Option<ExperienceSecurity> {
    ACTIVE_SECURITY.read().ok().and_then(|g| *g)
}

/// Returns `Some(allowed)` when Experience Settings has loaded/saved
/// `studio_access_to_apis_allowed` for `universe`, else `None`.
pub fn studio_access_to_apis_allowed_for(universe: u64) -> Option<bool> {
    if universe == 0 {
        return None;
    }
    current_security()
        .filter(|s| s.universe_id == universe)
        .map(|s| s.studio_access_to_apis_allowed)
}

/// Runtime value for `PermissionsService:GetIsThirdPartyPurchaseAllowed()`.
/// Defaults to `true` when no cloud snapshot is loaded (matches offline Studio/CoreScript tests).
pub fn third_party_sales_allowed() -> bool {
    current_security().map_or(true, |s| s.allow_third_party_sales)
}

/// Runtime value for `PermissionsService:GetIsThirdPartyTeleportAllowed()`.
/// Defaults to `true` when no cloud snapshot is loaded (matches offline Studio/CoreScript tests).
pub fn third_party_teleports_allowed() -> bool {
    current_security().map_or(true, |s| s.allow_third_party_teleports)
}

// ------------------------------------------------------------------ Local Secrets

/// One parsed entry from `StudioService.Secrets` / `local-secrets.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSecret {
    pub name: String,
    /// Base64-encoded secret value (`""` for explicit `<blank>`).
    pub encoded_value: String,
    /// Allowed domain pattern (`"*"` by default).
    pub domain: String,
}

/// In-memory mirror / override of the raw `StudioService.Secrets` JSON.
/// Updated immediately when Game Settings saves or `StudioService.Secrets` is assigned;
/// prevents `cargo test` from touching user disk state.
static LOCAL_SECRETS_MEM: RwLock<Option<String>> = RwLock::new(None);

#[cfg(not(target_arch = "wasm32"))]
pub fn secrets_path() -> PathBuf {
    crate::paths::config().join("rustudio").join("local-secrets.json")
}

/// Loads raw `StudioService.Secrets` JSON from memory, disk, or `localStorage`.
pub fn load_local_secrets_json() -> String {
    if let Ok(g) = LOCAL_SECRETS_MEM.read() {
        if let Some(json) = g.as_ref() {
            return json.clone();
        }
    }
    if cfg!(test) {
        return "{}".to_string();
    }
    #[cfg(target_arch = "wasm32")]
    {
        web_sys::window()
            .and_then(|w| w.local_storage().ok().flatten())
            .and_then(|s| s.get_item("rustudio_local_secrets_v1").ok().flatten())
            .unwrap_or_else(|| "{}".to_string())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::fs::read_to_string(secrets_path()).unwrap_or_else(|_| "{}".to_string())
    }
}

/// Persists raw `StudioService.Secrets` JSON (updates in-memory mirror + disk/localStorage).
pub fn save_local_secrets_json(json: &str) -> Result<(), String> {
    if let Ok(mut g) = LOCAL_SECRETS_MEM.write() {
        *g = Some(json.to_string());
    }
    if cfg!(test) {
        return Ok(());
    }
    #[cfg(target_arch = "wasm32")]
    {
        let storage = web_sys::window()
            .and_then(|w| w.local_storage().ok().flatten())
            .ok_or_else(|| "Browser localStorage is unavailable".to_string())?;
        storage
            .set_item("rustudio_local_secrets_v1", json)
            .map_err(|e| format!("Failed to save local secrets: {e:?}"))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let path = secrets_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&path, json).map_err(|e| e.to_string())
    }
}

/// Clears the in-memory secrets override (test helper).
pub fn clear_local_secrets_mem() {
    if let Ok(mut g) = LOCAL_SECRETS_MEM.write() {
        *g = None;
    }
}

pub fn parse_secrets_json(text: &str) -> Vec<LocalSecret> {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    let mut rows: Vec<LocalSecret> = map
        .into_iter()
        .filter_map(|(name, val)| {
            let arr = val.as_array()?;
            let encoded_value = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
            let domain = arr
                .get(1)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("*")
                .to_string();
            Some(LocalSecret { name, encoded_value, domain })
        })
        .collect();
    rows.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    rows
}

pub fn encode_secrets_json(rows: &[LocalSecret]) -> String {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in rows {
        let dom = if r.domain.trim().is_empty() { "*" } else { r.domain.trim() };
        map.insert(r.name.clone(), vec![r.encoded_value.clone(), dom.to_string()]);
    }
    serde_json::to_string_pretty(&map).unwrap_or_else(|_| "{}".into())
}

/// Decodes a stored base64 secret value into UTF-8 plaintext (accepts optional missing `=` padding).
pub fn decode_secret_value(encoded: &str) -> Option<String> {
    if encoded.is_empty() {
        return Some(String::new());
    }
    let clean: Vec<u8> = encoded.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    };
    let mut padded = clean;
    while padded.len() % 4 != 0 {
        padded.push(b'=');
    }
    let mut out = Vec::with_capacity(padded.len() / 4 * 3);
    for (gi, g) in padded.chunks(4).enumerate() {
        let last = gi + 1 == padded.len() / 4;
        let pad = g.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return None;
        }
        let mut n = 0u32;
        for (i, &c) in g.iter().enumerate() {
            let v = if i >= 4 - pad { 0 } else { val(c)? };
            n = (n << 6) | v;
        }
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    String::from_utf8(out).ok()
}

/// Looks up `key` in the local secrets store, returning `(decoded_value, domain_pattern)`.
pub fn lookup_local_secret(key: &str) -> Option<(String, String)> {
    let json = load_local_secrets_json();
    let rows = parse_secrets_json(&json);
    let row = rows.into_iter().find(|r| r.name == key)?;
    let decoded = decode_secret_value(&row.encoded_value)?;
    Some((decoded, row.domain))
}

/// Extracts the lowercased hostname (without userinfo or port) from an HTTP(S)/WS(S) URL.
pub fn url_host(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map(|(_, h)| h).unwrap_or(authority);
    host_port.split(':').next().unwrap_or("").to_ascii_lowercase()
}

/// Checks whether `host` satisfies Roblox's secret domain pattern
/// (`"*"`, exact host, `"*.example.com"`, or comma-separated list).
pub fn domain_matches(pattern: &str, host: &str) -> bool {
    let host = host.trim().to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    for raw in pattern.split(',') {
        let pat = raw.trim().to_ascii_lowercase();
        if pat.is_empty() {
            continue;
        }
        if pat == "*" {
            return true;
        }
        if let Some(base) = pat.strip_prefix("*.") {
            if !base.is_empty() && (host == base || host.ends_with(&format!(".{base}"))) {
                return true;
            }
        } else if host == pat {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_pattern_matching() {
        assert!(domain_matches("*", "api.example.com"));
        assert!(domain_matches("api.example.com", "API.EXAMPLE.COM"));
        assert!(!domain_matches("api.example.com", "evil-example.com"));
        assert!(domain_matches("*.example.com", "sub.example.com"));
        assert!(domain_matches("*.example.com", "example.com"));
        assert!(!domain_matches("*.example.com", "notexample.com"));
        assert!(domain_matches("a.io, *.b.io", "api.b.io"));
        assert!(!domain_matches("a.io, *.b.io", "c.io"));
        assert!(!domain_matches("*", ""));
    }

    #[test]
    fn decode_secret_and_lookup_roundtrip() {
        save_local_secrets_json(r#"{"API_KEY":["c2VjcmV0MTIz","*.example.com"],"EMPTY":["","*"]}"#).unwrap();
        let (v, d) = lookup_local_secret("API_KEY").expect("secret found");
        assert_eq!(v, "secret123");
        assert_eq!(d, "*.example.com");
        let (v2, d2) = lookup_local_secret("EMPTY").expect("blank secret found");
        assert_eq!(v2, "");
        assert_eq!(d2, "*");
        assert!(lookup_local_secret("MISSING").is_none());
        clear_local_secrets_mem();
    }
}
