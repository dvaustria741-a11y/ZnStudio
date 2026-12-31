//! Persisted Start Page layout: section order, collapsed sections, and hidden
//! sections. Kept in `~/.config/rustudio/start_page.json` (or `localStorage` on
//! wasm32).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StartPagePrefs {
    /// Section keys in user order (e.g. `"templates"`, `"recent"`, `"files"`,
    /// `"mine"`, `"shared"`, `"group:<id>"`). Keys not listed here keep their
    /// default order after the ordered ones.
    #[serde(default)]
    pub order: Vec<String>,
    /// Folded section keys, persisted across restarts.
    #[serde(default)]
    pub collapsed: Vec<String>,
    /// Sections hidden from the Start Page (restorable via Hidden menu or Reset).
    #[serde(default)]
    pub hidden: Vec<String>,
}

pub fn prefs_file() -> PathBuf {
    match std::env::var_os("RUSTUDIO_START_PAGE_PREFS") {
        Some(p) => PathBuf::from(p),
        None => rustudio_core::paths::config().join("rustudio").join("start_page.json"),
    }
}

impl StartPagePrefs {
    pub fn load() -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            return web_sys::window()
                .and_then(|w| w.local_storage().ok().flatten())
                .and_then(|s| s.get_item("rustudio_start_page_v1").ok().flatten())
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default();
        }
        #[cfg(not(target_arch = "wasm32"))]
        std::fs::read_to_string(prefs_file())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        #[cfg(target_arch = "wasm32")]
        {
            if let Some(s) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
                let text = serde_json::to_string(self).map_err(|e| e.to_string())?;
                let _ = s.set_item("rustudio_start_page_v1", &text);
            }
            return Ok(());
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if std::env::var_os("RUSTUDIO_NO_RECENT").is_some()
                && std::env::var_os("RUSTUDIO_START_PAGE_PREFS").is_none()
            {
                return Ok(());
            }
            let f = prefs_file();
            if let Some(d) = f.parent() {
                std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
            }
            let tmp = f.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_string_pretty(self).map_err(|e| e.to_string())?)
                .map_err(|e| format!("{}: {e}", tmp.display()))?;
            std::fs::rename(&tmp, &f).map_err(|e| format!("{}: {e}", f.display()))
        }
    }

    pub fn is_collapsed(&self, key: &str) -> bool {
        self.collapsed.iter().any(|k| k == key)
    }

    /// Toggles collapsed state for `key`. Returns `true` if now collapsed.
    pub fn toggle_collapsed(&mut self, key: &str) -> bool {
        if let Some(i) = self.collapsed.iter().position(|k| k == key) {
            self.collapsed.remove(i);
            false
        } else {
            self.collapsed.push(key.to_string());
            true
        }
    }

    /// Sets collapsed state for `key`. Returns `true` if anything changed.
    pub fn set_collapsed(&mut self, key: &str, collapsed: bool) -> bool {
        let was = self.is_collapsed(key);
        if was == collapsed {
            return false;
        }
        if collapsed {
            self.collapsed.push(key.to_string());
        } else {
            self.collapsed.retain(|k| k != key);
        }
        true
    }

    pub fn is_hidden(&self, key: &str) -> bool {
        self.hidden.iter().any(|k| k == key)
    }

    pub fn set_hidden(&mut self, key: &str, hide: bool) {
        self.hidden.retain(|k| k != key);
        if hide {
            self.hidden.push(key.to_string());
        }
    }

    pub fn is_customized(&self) -> bool {
        !self.order.is_empty() || !self.hidden.is_empty()
    }

    /// Stable-sorts `items` by `self.order`; unknown keys stay in their
    /// natural order after the ordered ones.
    pub fn sort_keys<T>(&self, items: &mut [T], key: impl Fn(&T) -> &str) {
        if self.order.is_empty() {
            return;
        }
        items.sort_by_key(|item| {
            let k = key(item);
            self.order.iter().position(|x| x == k).unwrap_or(usize::MAX)
        });
    }

    /// Moves `from` before or after `to`, preserving any previously-ordered
    /// keys (such as offline groups) not present in `current_keys`.
    pub fn move_section(&mut self, current_keys: &[String], from: &str, to: &str, after: bool) -> bool {
        if from == to {
            return false;
        }
        let mut keys: Vec<String> = self.order.clone();
        for k in current_keys {
            if !keys.iter().any(|x| x == k) {
                keys.push(k.clone());
            }
        }
        let Some(from_idx) = keys.iter().position(|k| k == from) else {
            return false;
        };
        let moved = keys.remove(from_idx);
        let Some(to_idx) = keys.iter().position(|k| k == to) else {
            return false;
        };
        let insert_idx = if after { to_idx + 1 } else { to_idx };
        keys.insert(insert_idx, moved);
        if keys == self.order {
            return false;
        }
        self.order = keys;
        true
    }

    /// Moves `key` one step up (`delta < 0`) or down (`delta > 0`) within
    /// `visible_keys`.
    pub fn move_step(&mut self, visible_keys: &[String], key: &str, delta: isize) -> bool {
        let Some(idx) = visible_keys.iter().position(|k| k == key) else {
            return false;
        };
        let target = idx as isize + delta;
        if target < 0 || (target as usize) >= visible_keys.len() {
            return false;
        }
        let neighbor = visible_keys[target as usize].clone();
        self.move_section(visible_keys, key, &neighbor, delta > 0)
    }

    /// Moves `key` to the very top of `visible_keys`.
    pub fn move_to_top(&mut self, visible_keys: &[String], key: &str) -> bool {
        let Some(first) = visible_keys.first() else {
            return false;
        };
        if first == key {
            return false;
        }
        self.move_section(visible_keys, key, first, false)
    }

    /// Restores default section order, visibility, and unfolds all sections.
    pub fn restore_defaults(&mut self) {
        self.order.clear();
        self.hidden.clear();
        self.collapsed.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn move_section_reorders_and_preserves_unlisted_keys() {
        let mut prefs = StartPagePrefs::default();
        let base = keys(&["templates", "recent", "files", "mine", "shared", "group:1"]);

        assert!(prefs.move_section(&base, "files", "templates", false));
        assert_eq!(prefs.order, keys(&["files", "templates", "recent", "mine", "shared", "group:1"]));

        // Move group:1 after files.
        let mut current = base.clone();
        prefs.sort_keys(&mut current, |s| s.as_str());
        assert_eq!(current, keys(&["files", "templates", "recent", "mine", "shared", "group:1"]));
        assert!(prefs.move_section(&current, "group:1", "files", true));
        assert_eq!(prefs.order, keys(&["files", "group:1", "templates", "recent", "mine", "shared"]));

        // Reorder while offline (group:1 absent from current list): group:1 stays remembered.
        let offline = keys(&["files", "templates", "recent", "mine", "shared"]);
        assert!(prefs.move_section(&offline, "mine", "templates", false));
        assert_eq!(prefs.order, keys(&["files", "group:1", "mine", "templates", "recent", "shared"]));

        // A newly discovered group appends naturally after ordered keys.
        let mut with_new = keys(&["templates", "recent", "files", "mine", "shared", "group:1", "group:2"]);
        prefs.sort_keys(&mut with_new, |s| s.as_str());
        assert_eq!(
            with_new,
            keys(&["files", "group:1", "mine", "templates", "recent", "shared", "group:2"])
        );
    }

    #[test]
    fn step_top_collapse_hide_and_reset() {
        let mut prefs = StartPagePrefs::default();
        let visible = keys(&["templates", "recent", "files", "mine"]);

        assert!(prefs.move_step(&visible, "files", -1));
        assert_eq!(prefs.order, keys(&["templates", "files", "recent", "mine"]));

        let mut visible2 = visible.clone();
        prefs.sort_keys(&mut visible2, |s| s.as_str());
        assert!(prefs.move_to_top(&visible2, "mine"));
        assert_eq!(prefs.order, keys(&["mine", "templates", "files", "recent"]));

        assert!(prefs.toggle_collapsed("templates"));
        assert!(prefs.is_collapsed("templates"));
        assert!(!prefs.set_collapsed("templates", true));
        assert!(prefs.set_collapsed("templates", false));
        assert!(!prefs.is_collapsed("templates"));

        prefs.set_hidden("recent", true);
        assert!(prefs.is_hidden("recent"));
        assert!(prefs.is_customized());

        let json = serde_json::to_string(&prefs).unwrap();
        let decoded: StartPagePrefs = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, prefs);

        prefs.restore_defaults();
        assert!(!prefs.is_customized());
        assert!(prefs.order.is_empty() && prefs.hidden.is_empty() && prefs.collapsed.is_empty());
    }
}
