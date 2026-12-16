//! File > Customize Shortcuts for plugins: Studio's "Keyboard and Mouse"
//! window lists every action, plugin PluginActions and toolbar buttons
//! included, and lets a shortcut be bound to them; a bound shortcut fires
//! the action's Triggered / the button's Click.
//!
//! Measured in Studio 0.747 (a hidden Studio): the window (700x500,
//! title "Keyboard and Mouse") has a "Search Actions" field and a table
//! Name | Shortcut | Description sorted by Name, descending, case-sensitive
//! ("iii…" above "Zoom to" above "Zeta B"). A PluginAction is listed by its
//! Text with its StatusTip as description; one made with
//! allowBinding=false or with PluginMenu:AddNewAction is not listed; a
//! toolbar button by its label with its tooltip. Double-click the shortcut
//! cell, press the keys, OK: the binding is saved at once in
//! `HKCU\Software\Roblox\RobloxStudio\Roblox Studio Key Mapping` under
//! `<plugin Name>_<actionId>` (= the action's ActionId) or
//! `<plugin Name>_<toolbar>_<button id>` (every plugin entry is written,
//! "" when unbound), and pressing it fires Triggered. Defaults: no
//! shortcut. A PluginMenu shows a bound action's shortcut on the right.
//!
//! rustudio keeps the bindings in `<config>/rustudio/plugin-shortcuts.json`
//! under the same keys. rustudio's own menu commands are listed with their
//! fixed shortcuts (not rebindable here).

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use egui::{Key, KeyboardShortcut, Modifiers};
use rbx_dom_weak::types::Ref;

use crate::app::Editor;

#[derive(Default)]
pub struct Shortcuts {
    /// Studio key → shortcut text ("Ctrl+Alt+J"); loaded on first use.
    bindings: Option<BTreeMap<String, String>>,
    pub open: bool,
}

pub fn file() -> PathBuf {
    if let Some(p) = std::env::var_os("RUSTUDIO_PLUGIN_SHORTCUTS") {
        return PathBuf::from(p);
    }
    rustudio_core::paths::config().join("rustudio").join("plugin-shortcuts.json")
}

impl Shortcuts {
    fn map(&mut self) -> &mut BTreeMap<String, String> {
        self.bindings.get_or_insert_with(|| {
            #[cfg(target_arch = "wasm32")]
            {
                crate::plugin_store::web_fs::local_storage_get("rustudio.plugin_shortcuts.v1")
                    .and_then(|t| serde_json::from_str::<BTreeMap<String, String>>(&t).ok())
                    .unwrap_or_default()
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                std::fs::read_to_string(file())
                    .ok()
                    .and_then(|t| serde_json::from_str::<BTreeMap<String, String>>(&t).ok())
                    .unwrap_or_default()
            }
        })
    }

    /// Snapshot of plugin bindings for the shared "Keyboard and Mouse" dialog.
    pub(crate) fn snapshot(&mut self) -> BTreeMap<String, String> {
        self.map().clone()
    }

    /// Replaces plugin bindings and writes `plugin-shortcuts.json`.
    pub(crate) fn apply_and_save(&mut self, map: BTreeMap<String, String>) -> Result<(), String> {
        *self.map() = map;
        self.save()
    }

    /// Bound keys → shortcut text (for menus).
    pub fn labels(&mut self) -> HashMap<String, String> {
        self.map().iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    /// Binds (or with "" unbinds) and saves.
    pub fn set(&mut self, key: &str, shortcut: &str) -> Result<(), String> {
        self.map().insert(key.to_string(), shortcut.to_string());
        self.save()
    }

    fn save(&mut self) -> Result<(), String> {
        let map = self.map().clone();
        #[cfg(target_arch = "wasm32")]
        {
            let text = serde_json::to_string(&map).map_err(|e| e.to_string())?;
            return crate::plugin_store::web_fs::local_storage_set("rustudio.plugin_shortcuts.v1", &text);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let path = file();
            if let Some(d) = path.parent() {
                std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
            }
            let text = serde_json::to_string_pretty(&map).map_err(|e| e.to_string())?;
            std::fs::write(&path, text).map_err(|e| e.to_string())
        }
    }
}

/// A key press as Studio writes it ("Ctrl+Alt+J", "Shift+F3").
pub fn shortcut_text(m: Modifiers, k: Key) -> String {
    crate::shortcuts::format_shortcut(m, k)
}

/// "Ctrl+Alt+J" → egui's shortcut (Studio's order; any order accepted).
pub fn parse(s: &str) -> Option<KeyboardShortcut> {
    crate::shortcuts::parse_shortcut(s)
}

impl Editor {
    /// Bound plugin shortcuts pressed this frame fire their action /
    /// button (not while a text field has the keyboard).
    pub fn plugin_shortcut_keys(&mut self, ctx: &egui::Context) {
        if self.plugin_bar.shortcuts.open
            || ctx.egui_wants_keyboard_input()
            || self.plugin_ui.has_text_focus()
        {
            return;
        }
        let labels = self.plugin_bar.shortcuts.labels();
        if labels.is_empty() {
            return;
        }
        let mut targets: Vec<(Ref, &'static str, String)> = Vec::new();
        for a in &self.plugin_bar.model.actions {
            if let Some(s) = labels.get(&a.key) {
                targets.push((a.r, "Triggered", s.clone()));
            }
        }
        for g in &self.plugin_bar.model.groups {
            if self.is_hidden_from_plugins_tab(g) {
                continue;
            }
            for b in &g.buttons {
                if let Some(s) = labels.get(&b.key) {
                    targets.push((b.r, "Click", s.clone()));
                }
            }
        }
        let suppress_ctrl = self.game.is_playing();
        for (r, ev, s) in targets {
            if let Some(ks) = parse(&s) {
                if suppress_ctrl && (ks.modifiers.command || ks.modifiers.ctrl) {
                    continue;
                }
                if ctx.input_mut(|i| i.consume_shortcut(&ks)) {
                    self.plugin_fire(r, ev);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_round_trip() {
        let m = Modifiers { ctrl: true, alt: true, ..Modifiers::NONE };
        let t = shortcut_text(m, Key::J);
        assert_eq!(t, "Ctrl+Alt+J");
        let k = parse(&t).unwrap();
        assert_eq!(k.logical_key, Key::J);
        assert!(k.modifiers.alt && k.modifiers.command);
        assert!(parse("").is_none());
    }
}
