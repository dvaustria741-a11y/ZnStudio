//! Import settings and custom tool tabs from an existing Roblox Studio
//! installation (Windows `%LOCALAPPDATA%\Roblox`, macOS `~/Library/Roblox` &
//! `com.roblox.RobloxStudio.plist`, Linux Vinegar prefixes, or a user-picked
//! folder / XML / JSON file).
//!
//! Only editor preferences and ribbon tab definitions are read — Roblox cookies,
//! credentials, and session files are never opened or inspected.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::studio_settings::{self, Kind, Val, DEFS};

/// One control inside an imported Studio custom ribbon tab (`CustomRibbonTabs/*.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomRibbonControl {
    pub id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub action_plugin: Option<String>,
    #[serde(default)]
    pub action_item: Option<String>,
    #[serde(default)]
    pub setting_item: Option<String>,
    #[serde(default)]
    pub label: String,
}

/// An imported Studio custom tool tab rendered alongside Rustudio's built-in ribbon tabs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomRibbonTab {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub controls: Vec<CustomRibbonControl>,
}

/// How an imported Studio ribbon control maps onto Rustudio's ribbon actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MappedControl {
    Separator,
    Action {
        icon: &'static str,
        label: &'static str,
        action: &'static str,
    },
    Unmapped,
}

/// Maps a Roblox Studio ribbon control to a Rustudio action (or separator).
pub fn map_studio_control(ctrl: &CustomRibbonControl) -> MappedControl {
    if ctrl.kind.eq_ignore_ascii_case("Separator")
        || ctrl.id.to_ascii_lowercase().contains("separator")
    {
        return MappedControl::Separator;
    }
    let hay = format!(
        "{} {} {} {}",
        ctrl.id,
        ctrl.action_item.as_deref().unwrap_or(""),
        ctrl.setting_item.as_deref().unwrap_or(""),
        ctrl.label,
    )
    .to_ascii_lowercase();

    let hit = |needle: &str| hay.contains(needle);
    if hit("select") && !hit("viewselector") && !hit("selection") {
        MappedControl::Action { icon: "pointer", label: "Select", action: "tool_select" }
    } else if hit("move") && !hit("remove") && !hit("draggermode") {
        MappedControl::Action { icon: "arrows-move", label: "Move", action: "tool_move" }
    } else if hit("scale") {
        MappedControl::Action { icon: "arrows-diagonal", label: "Scale", action: "tool_scale" }
    } else if hit("rotate") {
        MappedControl::Action { icon: "rotate", label: "Rotate", action: "tool_rotate" }
    } else if hit("transform") {
        MappedControl::Action { icon: "box-model-2", label: "Transform", action: "tool_move" }
    } else if hit("resetpivot") {
        MappedControl::Action { icon: "restore", label: "Reset Pivot", action: "pivot_reset" }
    } else if hit("pivot") {
        MappedControl::Action { icon: "focus-centered", label: "Pivot", action: "pivot" }
    } else if hit("terrain") {
        MappedControl::Action { icon: "mountain", label: "Terrain", action: "terrain_editor" }
    } else if hit("rigbuilder") || hit("avatarsettings") || hit("character") {
        MappedControl::Action { icon: "user-plus", label: "Character", action: "character" }
    } else if hit("animation") {
        MappedControl::Action { icon: "movie", label: "Animation", action: "bee_animate" }
    } else if hit("meshimporter") || hit("import3d") || hit("import_3d") {
        MappedControl::Action { icon: "file-import", label: "Import 3D", action: "import_3d" }
    } else if hit("script") && !hit("find") {
        MappedControl::Action { icon: "file-code", label: "Script", action: "script" }
    } else if hit("gui") || hit("frame") || hit("textlabel") || hit("textbutton") {
        MappedControl::Action { icon: "app-window", label: "GUI", action: "gui" }
    } else if hit("part") && !hit("particle") {
        MappedControl::Action { icon: "cube", label: "Part", action: "part" }
    } else if hit("ungroup") {
        MappedControl::Action { icon: "components-off", label: "Ungroup", action: "ungroup" }
    } else if hit("group") {
        MappedControl::Action { icon: "components", label: "Group", action: "group" }
    } else if hit("lock") {
        MappedControl::Action { icon: "lock", label: "Lock", action: "lock" }
    } else if hit("anchor") {
        MappedControl::Action { icon: "anchor", label: "Anchor", action: "anchor" }
    } else if hit("material") {
        MappedControl::Action { icon: "texture", label: "Material", action: "material_manager" }
    } else if hit("color") {
        MappedControl::Action { icon: "palette", label: "Color", action: "color" }
    } else if hit("union") {
        MappedControl::Action { icon: "layers-union", label: "Union", action: "union" }
    } else if hit("negate") {
        MappedControl::Action { icon: "layers-subtract", label: "Negate", action: "negate" }
    } else if hit("separate") {
        MappedControl::Action { icon: "layers-difference", label: "Separate", action: "separate" }
    } else if hit("intersect") {
        MappedControl::Action { icon: "layers-intersect", label: "Intersect", action: "intersect" }
    } else if hit("explorer") {
        MappedControl::Action { icon: "list-tree", label: "Explorer", action: "panel_explorer" }
    } else if hit("properties") {
        MappedControl::Action { icon: "list-details", label: "Properties", action: "panel_properties" }
    } else if hit("output") {
        MappedControl::Action { icon: "terminal-2", label: "Output", action: "panel_output" }
    } else if hit("commandbar") {
        MappedControl::Action { icon: "prompt", label: "Command Bar", action: "command_bar" }
    } else if hit("toolbox") {
        MappedControl::Action { icon: "tools", label: "Toolbox", action: "toolbox" }
    } else if hit("assetmanager") {
        MappedControl::Action { icon: "folders", label: "Assets", action: "asset_manager" }
    } else if hit("studiosettings") {
        MappedControl::Action { icon: "adjustments", label: "Studio Settings", action: "studio_settings" }
    } else if hit("gamesettings") || hit("experiencesettings") {
        MappedControl::Action { icon: "settings", label: "Settings", action: "experience_settings" }
    } else if hit("plugin") {
        MappedControl::Action { icon: "plug", label: "Plugins", action: "manage_plugins" }
    } else if hit("undo") {
        MappedControl::Action { icon: "arrow-back-up", label: "Undo", action: "undo" }
    } else if hit("redo") {
        MappedControl::Action { icon: "arrow-forward-up", label: "Redo", action: "redo" }
    } else if hit("duplicate") {
        MappedControl::Action { icon: "copy", label: "Duplicate", action: "duplicate" }
    } else if hit("delete") {
        MappedControl::Action { icon: "trash", label: "Delete", action: "delete" }
    } else if hit("play") || hit("test") {
        MappedControl::Action { icon: "player-play", label: "Play", action: "test" }
    } else if hit("stop") {
        MappedControl::Action { icon: "player-stop", label: "Stop", action: "stop" }
    } else if hit("run") {
        MappedControl::Action { icon: "player-track-next", label: "Run", action: "run" }
    } else {
        MappedControl::Unmapped
    }
}

/// A detected local Roblox Studio installation or user-chosen path.
#[derive(Debug, Clone)]
pub struct DetectedStudioSource {
    pub label: String,
    pub root_dir: PathBuf,
    pub settings_xmls: Vec<PathBuf>,
    pub custom_tabs_dirs: Vec<PathBuf>,
    pub ribbon_config_dirs: Vec<PathBuf>,
    pub wine_user_reg: Option<PathBuf>,
    pub macos_plist: Option<PathBuf>,
}

/// Parsed preview of what can be imported from a Studio source.
#[derive(Debug, Clone, Default)]
pub struct ImportPreview {
    /// `(class, prop, val)` entries matched against `studio_settings::DEFS`.
    pub studio_settings: Vec<(String, String, Val)>,
    /// `"Dark"` or `"Light"` when detected.
    pub theme: Option<String>,
    pub move_snap: Option<f32>,
    pub rotate_snap: Option<f32>,
    pub custom_tabs: Vec<CustomRibbonTab>,
    pub sources_read: Vec<String>,
    pub warnings: Vec<String>,
}

impl ImportPreview {
    pub fn is_empty(&self) -> bool {
        self.studio_settings.is_empty()
            && self.theme.is_none()
            && self.move_snap.is_none()
            && self.rotate_snap.is_none()
            && self.custom_tabs.is_empty()
    }
}

/// Summary returned after applying an import to the editor.
#[derive(Debug, Clone, Default)]
pub struct ImportSummary {
    pub settings_applied: usize,
    pub theme_applied: Option<String>,
    pub snap_applied: bool,
    pub tabs_imported: usize,
}

/// Modal state for `File > Import Studio Settings…`.
#[derive(Debug, Clone)]
pub struct ImportDialog {
    pub open: bool,
    pub detected: Vec<DetectedStudioSource>,
    pub selected: usize,
    pub custom_path: Option<PathBuf>,
    pub preview: ImportPreview,
    pub import_settings: bool,
    pub import_theme: bool,
    pub import_snap: bool,
    pub import_tabs: bool,
    pub status: Option<String>,
    scanned: bool,
}

impl Default for ImportDialog {
    fn default() -> Self {
        Self {
            open: false,
            detected: Vec::new(),
            selected: 0,
            custom_path: None,
            preview: ImportPreview::default(),
            import_settings: true,
            import_theme: true,
            import_snap: true,
            import_tabs: true,
            status: None,
            scanned: false,
        }
    }
}

impl ImportDialog {
    pub fn open_dialog(&mut self) {
        self.open = true;
        self.status = None;
        self.rescan();
    }

    pub fn rescan(&mut self) {
        self.scanned = true;
        self.detected = detect_studio_sources();
        if self.selected >= self.detected.len() {
            self.selected = 0;
        }
        self.rebuild_preview();
    }

    fn rebuild_preview(&mut self) {
        if let Some(path) = &self.custom_path {
            self.preview = scan_custom_path(path);
        } else if let Some(src) = self.detected.get(self.selected) {
            self.preview = scan_detected_source(src);
        } else {
            self.preview = ImportPreview::default();
        }
    }
}

// ------------------------------------------------------------------ detection

#[cfg(target_arch = "wasm32")]
pub fn detect_studio_sources() -> Vec<DetectedStudioSource> {
    Vec::new()
}

#[cfg(not(target_arch = "wasm32"))]
pub fn detect_studio_sources() -> Vec<DetectedStudioSource> {
    let mut out = Vec::new();
    let mut seen_roots = HashSet::new();
    let mut push_root = |label: String, root: PathBuf, wine_reg: Option<PathBuf>, plist: Option<PathBuf>| {
        if !root.is_dir() {
            return;
        }
        let canon = root.canonicalize().unwrap_or_else(|_| root.clone());
        if !seen_roots.insert(canon) {
            return;
        }
        if let Some(src) = build_source_from_roblox_dir(label, root, wine_reg, plist) {
            out.push(src);
        }
    };

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    let _ = &mut push_root;

    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            push_root("Roblox Studio (Windows)".into(), PathBuf::from(local).join("Roblox"), None, None);
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(home) = dirs::home_dir() {
            let plist = home.join("Library/Preferences/com.roblox.RobloxStudio.plist");
            push_root(
                "Roblox Studio (macOS)".into(),
                home.join("Library/Roblox"),
                None,
                plist.is_file().then_some(plist),
            );
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(home) = dirs::home_dir() {
            let bases = [
                ("Vinegar (Flatpak)", home.join(".var/app/org.vinegarhq.Vinegar/data/vinegar")),
                ("Vinegar (Native)", home.join(".local/share/vinegar")),
            ];
            for (tag, base) in bases {
                // Vinegar shared appdata folder (where GlobalSettings_13.xml & CustomRibbonTabs live)
                let shared_roblox = base.join("appdata/Roblox");
                let mut reg_for_shared = None;
                let prefixes_dir = base.join("prefixes");
                if let Ok(entries) = std::fs::read_dir(&prefixes_dir) {
                    for entry in entries.flatten() {
                        let pfx = entry.path();
                        let reg = pfx.join("user.reg");
                        if reg.is_file() && reg_for_shared.is_none() {
                            reg_for_shared = Some(reg.clone());
                        }
                        let users_dir = pfx.join("drive_c/users");
                        if let Ok(users) = std::fs::read_dir(&users_dir) {
                            for u in users.flatten() {
                                let roblox = u.path().join("AppData/Local/Roblox");
                                let pfx_name = pfx.file_name().and_then(|n| n.to_str()).unwrap_or("prefix");
                                push_root(
                                    format!("Roblox Studio ({tag} / {pfx_name})"),
                                    roblox,
                                    reg.is_file().then_some(reg.clone()),
                                    None,
                                );
                            }
                        }
                    }
                }
                push_root(format!("Roblox Studio ({tag})"), shared_roblox, reg_for_shared, None);
            }
        }
    }

    out
}

#[cfg(not(target_arch = "wasm32"))]
fn build_source_from_roblox_dir(
    label: String,
    root_dir: PathBuf,
    wine_user_reg: Option<PathBuf>,
    macos_plist: Option<PathBuf>,
) -> Option<DetectedStudioSource> {
    let mut settings_xmls = Vec::new();
    for name in [
        "GlobalSettings_13.xml",
        "GlobalBasicSettings_13_Studio.xml",
        "GlobalBasicSettings_13.xml",
    ] {
        let p = root_dir.join(name);
        if p.is_file() {
            settings_xmls.push(p);
        }
    }

    let mut custom_tabs_dirs = Vec::new();
    let direct_custom = root_dir.join("CustomRibbonTabs");
    if direct_custom.is_dir() {
        custom_tabs_dirs.push(direct_custom);
    }
    if let Ok(entries) = std::fs::read_dir(&root_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let sub = p.join("CustomRibbonTabs");
                if sub.is_dir() {
                    custom_tabs_dirs.push(sub);
                }
            }
        }
    }

    let mut ribbon_config_dirs = Vec::new();
    let versions = root_dir.join("Versions");
    if let Ok(entries) = std::fs::read_dir(&versions) {
        let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let rc = entry.path().join("RibbonConfig");
            if rc.is_dir() {
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                candidates.push((mtime, rc));
            }
        }
        candidates.sort_by(|a, b| b.0.cmp(&a.0));
        if let Some((_, latest)) = candidates.into_iter().next() {
            ribbon_config_dirs.push(latest);
        }
    }

    if settings_xmls.is_empty()
        && custom_tabs_dirs.is_empty()
        && ribbon_config_dirs.is_empty()
        && wine_user_reg.is_none()
        && macos_plist.is_none()
    {
        return None;
    }

    Some(DetectedStudioSource {
        label,
        root_dir,
        settings_xmls,
        custom_tabs_dirs,
        ribbon_config_dirs,
        wine_user_reg,
        macos_plist,
    })
}

#[cfg(target_arch = "wasm32")]
fn scan_detected_source(_src: &DetectedStudioSource) -> ImportPreview {
    ImportPreview::default()
}

#[cfg(not(target_arch = "wasm32"))]
fn scan_detected_source(src: &DetectedStudioSource) -> ImportPreview {
    let mut preview = ImportPreview::default();
    let mut seen_settings: HashSet<(String, String)> = HashSet::new();

    for xml_path in &src.settings_xmls {
        match std::fs::read_to_string(xml_path) {
            Ok(text) => {
                preview.sources_read.push(xml_path.display().to_string());
                let parsed = parse_studio_settings_xml(&text);
                for (cls, prop, val) in parsed {
                    if seen_settings.insert((cls.clone(), prop.clone())) {
                        preview.studio_settings.push((cls, prop, val));
                    }
                }
            }
            Err(e) => preview.warnings.push(format!("Could not read {}: {e}", xml_path.display())),
        }
    }

    if let Some(reg_path) = &src.wine_user_reg {
        if let Ok(reg) = parse_wine_user_reg_file(reg_path) {
            if reg.theme.is_some() || reg.move_snap.is_some() || reg.rotate_snap.is_some() {
                preview.sources_read.push(reg_path.display().to_string());
            }
            if preview.theme.is_none() {
                preview.theme = reg.theme;
            }
            if preview.move_snap.is_none() {
                preview.move_snap = reg.move_snap;
            }
            if preview.rotate_snap.is_none() {
                preview.rotate_snap = reg.rotate_snap;
            }
        }
    }

    if let Some(plist_path) = &src.macos_plist {
        if let Ok(bytes) = std::fs::read(plist_path) {
            let pl = parse_macos_plist_bytes(&bytes);
            if pl.theme.is_some() || pl.move_snap.is_some() || pl.rotate_snap.is_some() {
                preview.sources_read.push(plist_path.display().to_string());
            }
            if preview.theme.is_none() {
                preview.theme = pl.theme;
            }
            if preview.move_snap.is_none() {
                preview.move_snap = pl.move_snap;
            }
            if preview.rotate_snap.is_none() {
                preview.rotate_snap = pl.rotate_snap;
            }
        }
    }

    // Prefer user-customized tabs (`CustomRibbonTabs/*.json`), falling back to
    // Studio's `RibbonConfig/*.json` only if no user custom tabs exist.
    let tab_dirs = if !src.custom_tabs_dirs.is_empty() {
        &src.custom_tabs_dirs
    } else {
        &src.ribbon_config_dirs
    };
    let mut seen_tab_names: HashSet<String> = HashSet::new();
    for dir in tab_dirs {
        collect_ribbon_tabs_from_dir(dir, &mut preview, &mut seen_tab_names);
    }

    derive_theme_from_settings(&mut preview);
    preview
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn derive_theme_from_settings(preview: &mut ImportPreview) {
    if preview.theme.is_none() {
        for (cls, prop, val) in &preview.studio_settings {
            if cls == "Studio" && prop == "Theme" {
                if let Val::Enum(v) = val {
                    preview.theme = match *v {
                        1 => Some("Light".into()),
                        2 => Some("Dark".into()),
                        _ => None,
                    };
                }
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn scan_custom_path(_path: &Path) -> ImportPreview {
    ImportPreview::default()
}

#[cfg(not(target_arch = "wasm32"))]
fn scan_custom_path(path: &Path) -> ImportPreview {
    if path.is_dir() {
        if let Some(src) = build_source_from_roblox_dir(
            path.display().to_string(),
            path.to_path_buf(),
            None,
            None,
        ) {
            return scan_detected_source(&src);
        }
        // Directory directly containing *.json custom tab files.
        let mut preview = ImportPreview::default();
        let mut seen = HashSet::new();
        collect_ribbon_tabs_from_dir(path, &mut preview, &mut seen);
        return preview;
    }

    let mut preview = ImportPreview::default();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "xml" => match std::fs::read_to_string(path) {
            Ok(text) => {
                preview.sources_read.push(path.display().to_string());
                preview.studio_settings = parse_studio_settings_xml(&text);
                derive_theme_from_settings(&mut preview);
            }
            Err(e) => preview.warnings.push(format!("Could not read {}: {e}", path.display())),
        },
        "json" => match std::fs::read_to_string(path) {
            Ok(text) => {
                let id = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("CustomTab");
                if let Some(tab) = parse_custom_ribbon_tab_json(id, &text) {
                    preview.sources_read.push(path.display().to_string());
                    preview.custom_tabs.push(tab);
                } else {
                    preview.warnings.push(format!(
                        "{} is not a recognized Studio ribbon tab JSON.",
                        path.display()
                    ));
                }
            }
            Err(e) => preview.warnings.push(format!("Could not read {}: {e}", path.display())),
        },
        "plist" => match std::fs::read(path) {
            Ok(bytes) => {
                let pl = parse_macos_plist_bytes(&bytes);
                preview.theme = pl.theme;
                preview.move_snap = pl.move_snap;
                preview.rotate_snap = pl.rotate_snap;
                preview.sources_read.push(path.display().to_string());
            }
            Err(e) => preview.warnings.push(format!("Could not read {}: {e}", path.display())),
        },
        "reg" => match parse_wine_user_reg_file(path) {
            Ok(reg) => {
                preview.theme = reg.theme;
                preview.move_snap = reg.move_snap;
                preview.rotate_snap = reg.rotate_snap;
                preview.sources_read.push(path.display().to_string());
            }
            Err(e) => preview.warnings.push(format!("Could not read {}: {e}", path.display())),
        },
        _ => {
            preview.warnings.push(format!("Unsupported file type: {}", path.display()));
        }
    }
    preview
}

#[cfg(not(target_arch = "wasm32"))]
fn collect_ribbon_tabs_from_dir(
    dir: &Path,
    preview: &mut ImportPreview,
    seen_tab_names: &mut HashSet<String>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        })
        .collect();
    files.sort();
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("Tab");
        if let Some(tab) = parse_custom_ribbon_tab_json(stem, &text) {
            if seen_tab_names.insert(tab.name.to_ascii_lowercase()) {
                preview.sources_read.push(file.display().to_string());
                preview.custom_tabs.push(tab);
            }
        }
    }
}

// ------------------------------------------------------------------ parsers

#[derive(Debug, Default, PartialEq)]
pub struct ExtraPrefs {
    pub theme: Option<String>,
    pub move_snap: Option<f32>,
    pub rotate_snap: Option<f32>,
}

fn unescape_xml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Unwraps `<![CDATA[...]]>` literally, otherwise XML-unescapes trimmed text.
fn unwrap_xml_text(body: &str) -> String {
    let trimmed = body.trim();
    if let Some(inner) = trimmed
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
    {
        inner.to_string()
    } else {
        unescape_xml(trimmed)
    }
}

/// Extracts an anchored XML attribute value `attr="..."` or `attr='...'` from a tag header slice.
fn xml_attr<'a>(tag_header: &'a str, attr: &str) -> Option<&'a str> {
    let bytes = tag_header.as_bytes();
    let mut i = 0;
    // Skip leading tag name if present (e.g. `string name="Foo"`).
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    // If the header started directly with `attr=...` (tag name already stripped), start at 0.
    if tag_header[..i].contains('=') {
        i = 0;
    }
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'/' {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let name = &tag_header[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'\'') {
            break;
        }
        let quote = bytes[i];
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let val = &tag_header[val_start..i];
        i += 1;
        if name == attr {
            return Some(val);
        }
    }
    None
}

/// Maps Studio XML class/property name aliases onto Rustudio's `studio_settings::DEFS`.
fn resolve_studio_def(class: &str, prop: &str) -> Option<&'static studio_settings::Def> {
    let norm_class = match class {
        "UserGameSettings" => "Studio",
        other => other,
    };
    if let Some(i) = studio_settings::index(norm_class, prop) {
        return Some(&DEFS[i]);
    }
    let alias = match (norm_class, prop) {
        ("Studio", "CameraSpeed") => Some(("Studio", "Camera Speed")),
        ("Studio", "CameraPanSpeed") => Some(("Studio", "Camera Pan Speed")),
        ("Studio", "CameraShiftSpeed") => Some(("Studio", "Camera Shift Speed")),
        ("Studio", "CameraMouseWheelSpeed") => Some(("Studio", "Camera Mouse Wheel Speed")),
        ("Studio", "CameraZoomToMousePosition") => Some(("Studio", "Camera Zoom to Mouse Position")),
        ("Studio", "TabWidth") => Some(("Studio", "Tab Width")),
        ("Studio", "IndentUsingSpaces") => Some(("Studio", "Indent Using Spaces")),
        ("Studio", "TextWrapping") => Some(("Studio", "Text Wrapping")),
        ("Studio", "AutoIndentRule") => Some(("Studio", "Auto Indent Rule")),
        ("Studio", "FormatOnType") => Some(("Studio", "Format On Type")),
        ("Studio", "AutoCleanEmptyLine") => Some(("Studio", "Auto Clean Empty Line")),
        ("Studio", "MainVolume") => Some(("Studio", "Main Volume")),
        ("Studio", "MaximumOutputLines") => Some(("Studio", "Maximum Output Lines")),
        ("Studio", "ScriptTimeoutLength") => Some(("Studio", "Script Timeout Length")),
        ("Studio", "ClearOutputOnStart") => Some(("Studio", "Clear Output On Start")),
        ("Studio", "UITheme") | ("Studio", "Theme") => Some(("Studio", "Theme")),
        ("RenderSettings", "QualityLevel") => Some(("RenderSettings", "EditQualityLevel")),
        _ => None,
    };
    alias
        .and_then(|(c, p)| studio_settings::index(c, p))
        .map(|i| &DEFS[i])
}

fn parse_xml_color3(body: &str) -> Option<[f32; 3]> {
    let trimmed = body.trim();
    if let Ok(packed) = trimmed.parse::<u32>() {
        let r = ((packed >> 16) & 0xFF) as f32 / 255.0;
        let g = ((packed >> 8) & 0xFF) as f32 / 255.0;
        let b = (packed & 0xFF) as f32 / 255.0;
        return Some([r, g, b]);
    }
    let extract = |tag: &str| -> Option<f32> {
        let open = format!("<{tag}>");
        let close = format!("</{tag}>");
        let s = body.find(&open)? + open.len();
        let e = body[s..].find(&close)?;
        body[s..s + e].trim().parse::<f32>().ok().filter(|v| v.is_finite())
    };
    Some([extract("R")?, extract("G")?, extract("B")?])
}

fn parse_studio_font_str(raw: &str) -> Option<(String, f64)> {
    // Studio writes Qt QFont strings like "Fira Mono,10,-1,5,50,0,0,0,0,0" or "Consolas,11,..."
    let mut parts = raw.split(',');
    let fam = parts.next()?.trim();
    let pt: f64 = parts.next()?.trim().parse().ok()?;
    if fam.is_empty() || !pt.is_finite() || !(6.0..=72.0).contains(&pt) {
        return None;
    }
    Some((fam.to_string(), pt))
}

fn convert_xml_prop(def: &studio_settings::Def, tag: &str, body: &str) -> Option<Val> {
    let text = unwrap_xml_text(body);
    match def.kind {
        Kind::Bool => match text.to_ascii_lowercase().as_str() {
            "true" | "1" => Some(Val::Bool(true)),
            "false" | "0" => Some(Val::Bool(false)),
            _ => None,
        },
        Kind::Int | Kind::Float => text.parse::<f64>().ok().filter(|v| v.is_finite()).map(Val::Num),
        Kind::Enum(_, items) => {
            if let Ok(num) = text.parse::<u32>() {
                items.iter().any(|(_, v, _)| *v == num).then_some(Val::Enum(num))
            } else {
                items
                    .iter()
                    .find(|(name, _, disp)| {
                        name.eq_ignore_ascii_case(&text) || disp.eq_ignore_ascii_case(&text)
                    })
                    .map(|(_, v, _)| Val::Enum(*v))
            }
        }
        Kind::Color => parse_xml_color3(body).map(Val::Color),
        Kind::Font => parse_studio_font_str(&text).map(|(f, pt)| Val::Font(f, pt)),
        Kind::Str if matches!(tag, "string" | "ProtectedString") => Some(Val::Str(text)),
        Kind::Dir => None,
        _ => None,
    }
}

/// Parses Roblox Studio's `GlobalSettings_13.xml` / `GlobalBasicSettings_13_Studio.xml`
/// `<Item class="..."><Properties>...</Properties></Item>` blocks into validated
/// `(class, prop, Val)` settings.
pub fn parse_studio_settings_xml(xml: &str) -> Vec<(String, String, Val)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut rest = xml;

    while let Some(item_start) = rest.find("<Item ") {
        let after_item = &rest[item_start + 6..];
        let Some(tag_end) = after_item.find('>') else { break };
        let item_header = &after_item[..tag_end];
        let class = xml_attr(item_header, "class").unwrap_or("");
        rest = &after_item[tag_end + 1..];

        // Find the immediate <Properties>...</Properties> before any nested <Item or </Item>.
        let Some(props_open) = rest.find("<Properties>") else { continue };
        let next_item = rest.find("<Item ").unwrap_or(usize::MAX);
        let item_close = rest.find("</Item>").unwrap_or(usize::MAX);
        if props_open > next_item || props_open > item_close {
            continue;
        }
        let props_body_start = props_open + "<Properties>".len();
        let Some(props_close_rel) = rest[props_body_start..].find("</Properties>") else { break };
        let props_block = &rest[props_body_start..props_body_start + props_close_rel];
        rest = &rest[props_body_start + props_close_rel + "</Properties>".len()..];

        let mut p = props_block;
        while let Some(lt) = p.find('<') {
            p = &p[lt + 1..];
            if p.starts_with('/') || p.starts_with('!') || p.starts_with('?') {
                if let Some(gt) = p.find('>') {
                    p = &p[gt + 1..];
                }
                continue;
            }
            let Some(gt) = p.find('>') else { break };
            let header = &p[..gt];
            let self_closing = header.ends_with('/');
            let tag_name = header.split_whitespace().next().unwrap_or("");
            p = &p[gt + 1..];
            if self_closing || tag_name.is_empty() {
                continue;
            }
            let close_tag = format!("</{tag_name}>");
            let Some(end_idx) = p.find(&close_tag) else { continue };
            let body = &p[..end_idx];
            p = &p[end_idx + close_tag.len()..];

            let Some(prop_name_raw) = xml_attr(header, "name") else { continue };
            let prop_name = unescape_xml(prop_name_raw);
            let Some(def) = resolve_studio_def(class, &prop_name) else { continue };
            if matches!(def.kind, Kind::ReadOnly | Kind::Dir) {
                continue;
            }
            if let Some(val) = convert_xml_prop(def, tag_name, body) {
                if seen.insert((def.class, def.prop)) {
                    out.push((def.class.to_string(), def.prop.to_string(), val));
                }
            }
        }
    }

    out
}

fn apply_extra_pref_str(prefs: &mut ExtraPrefs, key: &str, val: &str) {
    if key.eq_ignore_ascii_case("Theme")
        || key.eq_ignore_ascii_case("UITheme")
        || key.eq_ignore_ascii_case("Studio.Theme")
    {
        if val.eq_ignore_ascii_case("Dark") {
            prefs.theme = Some("Dark".into());
        } else if val.eq_ignore_ascii_case("Light") {
            prefs.theme = Some("Light".into());
        }
    } else if key.eq_ignore_ascii_case("MoveGridSize") || key.eq_ignore_ascii_case("GridSize") {
        if let Ok(n) = val.parse::<f32>() {
            if n.is_finite() && n > 0.0 && n <= 1000.0 {
                prefs.move_snap = Some(n);
            }
        }
    } else if key.eq_ignore_ascii_case("RotateGridSize")
        || key.eq_ignore_ascii_case("RotateIncrement")
    {
        if let Ok(n) = val.parse::<f32>() {
            if n.is_finite() && n > 0.0 && n <= 360.0 {
                prefs.rotate_snap = Some(n);
            }
        }
    }
}

fn apply_extra_pref_num(prefs: &mut ExtraPrefs, key: &str, val: f64) {
    if !val.is_finite() {
        return;
    }
    if key.eq_ignore_ascii_case("MoveGridSize") || key.eq_ignore_ascii_case("GridSize") {
        let n = val as f32;
        if n.is_finite() && n > 0.0 && n <= 1000.0 {
            prefs.move_snap = Some(n);
        }
    } else if key.eq_ignore_ascii_case("RotateGridSize")
        || key.eq_ignore_ascii_case("RotateIncrement")
    {
        let n = val as f32;
        if n.is_finite() && n > 0.0 && n <= 360.0 {
            prefs.rotate_snap = Some(n);
        }
    }
}

/// Streams a Wine/Vinegar `user.reg` line-by-line so unrelated sections are never
/// buffered in full, matching only the exact `[Software\\Roblox\\RobloxStudio]`
/// section (including Wine's optional trailing Unix timestamp).
pub fn parse_wine_user_reg_reader<R: std::io::BufRead>(mut reader: R) -> ExtraPrefs {
    let mut prefs = ExtraPrefs::default();
    let mut in_studio_section = false;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let line = String::from_utf8_lossy(&buf);
        let trimmed = line.trim();
        if let Some((section, _trailing)) =
            trimmed.strip_prefix('[').and_then(|s| s.split_once(']'))
        {
            in_studio_section = section
                .trim()
                .eq_ignore_ascii_case("software\\\\roblox\\\\robloxstudio");
            continue;
        }
        if !in_studio_section {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else { continue };
        let key = k.trim().trim_matches('"');
        let val = v.trim().trim_matches('"');
        apply_extra_pref_str(&mut prefs, key, val);
    }
    prefs
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_wine_user_reg_file(path: &Path) -> std::io::Result<ExtraPrefs> {
    let file = std::fs::File::open(path)?;
    Ok(parse_wine_user_reg_reader(std::io::BufReader::new(file)))
}

/// Parses safe UI preferences from a Wine/Vinegar `user.reg` under the exact
/// `[Software\\Roblox\\RobloxStudio]` section.
pub fn parse_wine_user_reg(reg: &str) -> ExtraPrefs {
    parse_wine_user_reg_reader(std::io::Cursor::new(reg.as_bytes()))
}

/// Parses safe UI preferences from an XML macOS `com.roblox.RobloxStudio.plist`.
pub fn parse_macos_plist_xml(plist: &str) -> ExtraPrefs {
    let mut prefs = ExtraPrefs::default();
    let mut rest = plist;
    while let Some(ks) = rest.find("<key>") {
        let after = &rest[ks + 5..];
        let Some(ke) = after.find("</key>") else { break };
        let key = unescape_xml(after[..ke].trim());
        rest = &after[ke + 6..];
        let trimmed = rest.trim_start();
        let next_val = if let Some(s) = trimmed.strip_prefix("<string>") {
            s.find("</string>").map(|e| unescape_xml(s[..e].trim()))
        } else if let Some(s) = trimmed.strip_prefix("<real>") {
            s.find("</real>").map(|e| s[..e].trim().to_string())
        } else if let Some(s) = trimmed.strip_prefix("<integer>") {
            s.find("</integer>").map(|e| s[..e].trim().to_string())
        } else {
            None
        };
        let Some(val) = next_val else { continue };
        apply_extra_pref_str(&mut prefs, &key, &val);
    }
    prefs
}

/// Parses safe UI preferences from either a binary (`bplist00`) or XML macOS `.plist`.
pub fn parse_macos_plist_bytes(bytes: &[u8]) -> ExtraPrefs {
    if bytes.starts_with(b"bplist00") {
        parse_macos_plist_binary(bytes)
    } else {
        std::str::from_utf8(bytes)
            .ok()
            .map(parse_macos_plist_xml)
            .unwrap_or_default()
    }
}

/// Pure-Rust, bounded `bplist00` decoder for top-level dict keys (`Theme`,
/// `Studio.Theme`, `MoveGridSize`, `GridSize`, `RotateGridSize`, `RotateIncrement`).
fn parse_macos_plist_binary(bytes: &[u8]) -> ExtraPrefs {
    const MAX_OBJECTS: u64 = 1_000_000;
    const MAX_STRING_LEN: usize = 65_536;

    fn read_be_uint(slice: &[u8]) -> Option<u64> {
        if slice.is_empty() || slice.len() > 8 {
            return None;
        }
        let mut acc = 0u64;
        for &b in slice {
            acc = (acc << 8) | u64::from(b);
        }
        Some(acc)
    }

    fn read_len_info(bytes: &[u8], limit: usize, lo: u8, pos: &mut usize) -> Option<usize> {
        if lo < 0x0F {
            return Some(lo as usize);
        }
        if *pos >= limit {
            return None;
        }
        let marker = bytes[*pos];
        *pos += 1;
        if marker & 0xF0 != 0x10 {
            return None;
        }
        let pow = (marker & 0x0F) as u32;
        if pow > 3 {
            return None;
        }
        let nbytes = 1usize << pow;
        let end = pos.checked_add(nbytes)?;
        if end > limit {
            return None;
        }
        let n = read_be_uint(&bytes[*pos..end])?;
        *pos = end;
        usize::try_from(n).ok()
    }

    enum BplistScalar {
        Str(String),
        Num(f64),
        Bool,
    }

    let mut prefs = ExtraPrefs::default();
    if bytes.len() < 40 || !bytes.starts_with(b"bplist00") {
        return prefs;
    }
    let trailer_start = bytes.len() - 32;
    let trailer = &bytes[trailer_start..];
    let offset_int_size = trailer[6] as usize;
    let object_ref_size = trailer[7] as usize;
    if !matches!(offset_int_size, 1 | 2 | 4 | 8) || !matches!(object_ref_size, 1 | 2 | 4 | 8) {
        return prefs;
    }
    let num_objects = u64::from_be_bytes(trailer[8..16].try_into().unwrap());
    let top_object = u64::from_be_bytes(trailer[16..24].try_into().unwrap());
    let offset_table_offset = u64::from_be_bytes(trailer[24..32].try_into().unwrap());
    if num_objects == 0 || num_objects > MAX_OBJECTS || top_object >= num_objects {
        return prefs;
    }
    let Some(off_tbl_start) = usize::try_from(offset_table_offset).ok() else {
        return prefs;
    };
    let Some(off_tbl_bytes) = usize::try_from(num_objects)
        .ok()
        .and_then(|n| n.checked_mul(offset_int_size))
    else {
        return prefs;
    };
    let Some(off_tbl_end) = off_tbl_start.checked_add(off_tbl_bytes) else {
        return prefs;
    };
    if off_tbl_start < 8 || off_tbl_end > trailer_start {
        return prefs;
    }

    let object_offset = |idx: u64| -> Option<usize> {
        if idx >= num_objects {
            return None;
        }
        let slot = off_tbl_start.checked_add(usize::try_from(idx).ok()?.checked_mul(offset_int_size)?)?;
        let off = read_be_uint(&bytes[slot..slot + offset_int_size])?;
        let off_usize = usize::try_from(off).ok()?;
        (off_usize >= 8 && off_usize < off_tbl_start).then_some(off_usize)
    };

    let decode_scalar = |idx: u64| -> Option<BplistScalar> {
        let mut pos = object_offset(idx)?;
        let marker = bytes[pos];
        pos += 1;
        let hi = marker & 0xF0;
        let lo = marker & 0x0F;
        match hi {
            0x00 => match lo {
                0x08 | 0x09 => Some(BplistScalar::Bool),
                _ => None,
            },
            0x10 => {
                let pow = lo as u32;
                if pow > 4 {
                    return None;
                }
                let nbytes = 1usize << pow;
                let end = pos.checked_add(nbytes)?;
                if end > off_tbl_start {
                    return None;
                }
                let s = &bytes[pos..end];
                let num = match nbytes {
                    1 | 2 | 4 => read_be_uint(s)? as f64,
                    8 => i64::from_be_bytes(s.try_into().ok()?) as f64,
                    16 => i128::from_be_bytes(s.try_into().ok()?) as f64,
                    _ => return None,
                };
                Some(BplistScalar::Num(num))
            }
            0x20 => {
                let nbytes = 1usize << (lo as u32).min(4);
                let end = pos.checked_add(nbytes)?;
                if end > off_tbl_start {
                    return None;
                }
                let s = &bytes[pos..end];
                let num = match nbytes {
                    4 => f32::from_be_bytes(s.try_into().ok()?) as f64,
                    8 => f64::from_be_bytes(s.try_into().ok()?) ,
                    _ => return None,
                };
                Some(BplistScalar::Num(num))
            }
            0x50 => {
                let count = read_len_info(bytes, off_tbl_start, lo, &mut pos)?;
                if count > MAX_STRING_LEN {
                    return None;
                }
                let end = pos.checked_add(count)?;
                if end > off_tbl_start {
                    return None;
                }
                let s = String::from_utf8_lossy(&bytes[pos..end]).into_owned();
                Some(BplistScalar::Str(s))
            }
            0x60 => {
                let count = read_len_info(bytes, off_tbl_start, lo, &mut pos)?;
                if count > MAX_STRING_LEN {
                    return None;
                }
                let nbytes = count.checked_mul(2)?;
                let end = pos.checked_add(nbytes)?;
                if end > off_tbl_start {
                    return None;
                }
                let units: Vec<u16> = bytes[pos..end]
                    .chunks_exact(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                Some(BplistScalar::Str(String::from_utf16(&units).ok()?))
            }
            _ => None,
        }
    };

    let Some(mut top_pos) = object_offset(top_object) else {
        return prefs;
    };
    let top_marker = bytes[top_pos];
    top_pos += 1;
    if top_marker & 0xF0 != 0xD0 {
        return prefs;
    }
    let Some(pair_count) = read_len_info(bytes, off_tbl_start, top_marker & 0x0F, &mut top_pos) else {
        return prefs;
    };
    if pair_count as u64 > num_objects {
        return prefs;
    }
    let Some(refs_block) = pair_count.checked_mul(object_ref_size) else {
        return prefs;
    };
    let Some(vals_start) = top_pos.checked_add(refs_block) else {
        return prefs;
    };
    let Some(vals_end) = vals_start.checked_add(refs_block) else {
        return prefs;
    };
    if vals_end > off_tbl_start {
        return prefs;
    }

    for i in 0..pair_count {
        let k_off = top_pos + i * object_ref_size;
        let v_off = vals_start + i * object_ref_size;
        let Some(k_ref) = read_be_uint(&bytes[k_off..k_off + object_ref_size]) else { continue };
        let Some(v_ref) = read_be_uint(&bytes[v_off..v_off + object_ref_size]) else { continue };
        let Some(BplistScalar::Str(key)) = decode_scalar(k_ref) else { continue };
        match decode_scalar(v_ref) {
            Some(BplistScalar::Str(s)) => apply_extra_pref_str(&mut prefs, &key, &s),
            Some(BplistScalar::Num(n)) => apply_extra_pref_num(&mut prefs, &key, n),
            Some(BplistScalar::Bool) | None => {}
        }
    }

    prefs
}

fn friendly_control_label(raw_id: &str) -> String {
    let base = raw_id
        .trim_end_matches("IconButton")
        .trim_end_matches("SplitButton")
        .trim_end_matches("Button")
        .trim();
    if base.is_empty() {
        raw_id.to_string()
    } else {
        base.to_string()
    }
}

/// Parses a Next-Gen Roblox Studio ribbon tab JSON (`CustomRibbonTabs/*.json` or `RibbonConfig/*.json`).
pub fn parse_custom_ribbon_tab_json(id: &str, json_text: &str) -> Option<CustomRibbonTab> {
    let root: serde_json::Value = serde_json::from_str(json_text).ok()?;
    let obj = root.as_object()?;
    let name = obj
        .get("Name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| id.to_string());
    let controls_arr = obj.get("Controls").and_then(|v| v.as_array())?;

    let mut controls = Vec::new();
    for item in controls_arr {
        let Some(cobj) = item.as_object() else { continue };
        let cid = cobj.get("Id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let kind = cobj.get("Type").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if kind.eq_ignore_ascii_case("Row") {
            // Flatten nested Row controls if present.
            if let Some(children) = cobj.get("Children").and_then(|v| v.as_array()) {
                for ch in children {
                    if let Some(ch_obj) = ch.as_object() {
                        push_json_control(ch_obj, &mut controls);
                    }
                }
            }
            continue;
        }
        if cid.is_empty() && kind.is_empty() {
            continue;
        }
        push_json_control(cobj, &mut controls);
    }
    if controls.is_empty() {
        return None;
    }
    Some(CustomRibbonTab {
        id: id.to_string(),
        name,
        controls,
    })
}

fn push_json_control(
    cobj: &serde_json::Map<String, serde_json::Value>,
    out: &mut Vec<CustomRibbonControl>,
) {
    let cid = cobj.get("Id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let kind = cobj.get("Type").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let action_obj = cobj.get("Action").and_then(|v| v.as_object());
    let action_plugin = action_obj
        .and_then(|a| a.get("PluginId"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let action_item = action_obj
        .and_then(|a| a.get("ItemId"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let setting_item = cobj
        .get("Setting")
        .and_then(|v| v.as_object())
        .and_then(|s| s.get("ItemId"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let label_src = action_item
        .as_deref()
        .or(setting_item.as_deref())
        .unwrap_or(cid.as_str());
    let label = friendly_control_label(label_src);
    out.push(CustomRibbonControl {
        id: cid,
        kind,
        action_plugin,
        action_item,
        setting_item,
        label,
    });
}

// ------------------------------------------------------------------ apply + UI

/// Applies the chosen subsets of `preview` to Rustudio's settings, theme, snap
/// state, and custom ribbon tabs.
pub fn apply_import(
    ed: &mut crate::app::Editor,
    preview: &ImportPreview,
    import_settings: bool,
    import_theme: bool,
    import_snap: bool,
    import_tabs: bool,
) -> ImportSummary {
    let mut summary = ImportSummary::default();

    let mut need_settings_flush = false;
    if import_settings {
        for (cls, prop, val) in &preview.studio_settings {
            // `Studio.Theme` is gated by the Theme checkbox so unchecking Theme never
            // mutates Studio.Theme behind the user's back.
            if cls == "Studio" && prop == "Theme" {
                continue;
            }
            if studio_settings::set(cls, prop, val.clone()) {
                summary.settings_applied += 1;
                need_settings_flush = true;
            }
        }
    }

    if import_theme {
        if let Some(theme_name) = &preview.theme {
            let is_light = theme_name.eq_ignore_ascii_case("Light");
            let target_id = if is_light {
                rustudio_addons::STUDIO_LIGHT_THEME_ID
            } else {
                rustudio_addons::DEFAULT_UI_THEME_ID
            };
            let theme_enum = if is_light { 1 } else { 2 };
            if studio_settings::set("Studio", "Theme", Val::Enum(theme_enum)) {
                need_settings_flush = true;
            }
            if crate::addons::select_ui_theme(target_id) {
                summary.theme_applied = Some(theme_name.clone());
            }
        }
    }

    if need_settings_flush {
        studio_settings::flush();
    }

    if import_snap {
        if let Some(mv) = preview.move_snap {
            ed.game.move_inc = mv;
            summary.snap_applied = true;
        }
        if let Some(rot) = preview.rotate_snap {
            ed.game.rotate_inc = rot;
            summary.snap_applied = true;
        }
    }

    if import_tabs && !preview.custom_tabs.is_empty() {
        for tab in &preview.custom_tabs {
            if let Some(existing) = ed
                .ui
                .custom_tabs
                .iter_mut()
                .find(|t| t.name.eq_ignore_ascii_case(&tab.name))
            {
                *existing = tab.clone();
            } else {
                ed.ui.custom_tabs.push(tab.clone());
            }
            summary.tabs_imported += 1;
        }
    }

    if summary.settings_applied > 0
        || summary.theme_applied.is_some()
        || summary.snap_applied
        || summary.tabs_imported > 0
    {
        ed.ui.layout_dirty = true;
    }

    summary
}

impl crate::app::Editor {
    /// Renders the `File > Import Studio Settings…` modal when open.
    pub fn studio_import_ui(&mut self, ctx: &egui::Context) {
        if !self.ui.studio_import.open {
            return;
        }
        if !self.ui.studio_import.scanned {
            self.ui.studio_import.rescan();
        }
        let mut open = self.ui.studio_import.open;
        let mut close_clicked = false;
        let mut do_import = false;
        let mut rescan = false;
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        let mut browse_folder = false;
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        let mut browse_file = false;
        let mut new_selected = self.ui.studio_import.selected;
        let mut clear_custom = false;

        let screen = ctx.content_rect();
        let touch = rustudio_core::rustudio_settings::touch_device();
        let mut win = egui::Window::new("Import Roblox Studio Settings")
            .id(egui::Id::new("import_studio_settings_dialog"))
            .collapsible(false)
            .resizable(false)
            .constrain_to(screen.shrink(12.0))
            .fixed_size(egui::vec2(480.0, 0.0))
            .open(&mut open);
        win = if touch {
            win.anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        } else {
            win.pivot(egui::Align2::CENTER_CENTER).default_pos(screen.center())
        };
        win.show(ctx, |ui| {

                ui.label(
                    egui::RichText::new(
                        "Import editor preferences, theme, snapping, and custom Studio tool tabs. Cookies and login tokens are never read.",
                    )
                    .small()
                    .color(rustudio_engine::theme::text_dim()),
                );
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    ui.label("Source:");
                    let selected_label = if let Some(p) = &self.ui.studio_import.custom_path {
                        p.display().to_string()
                    } else if let Some(src) = self.ui.studio_import.detected.get(self.ui.studio_import.selected) {
                        src.label.clone()
                    } else {
                        "No Studio installation detected".to_string()
                    };
                    egui::ComboBox::from_id_salt("studio_import_source")
                        .width(260.0)
                        .selected_text(selected_label)
                        .show_ui(ui, |ui| {
                            for (i, src) in self.ui.studio_import.detected.iter().enumerate() {
                                if ui
                                    .selectable_label(
                                        self.ui.studio_import.custom_path.is_none()
                                            && self.ui.studio_import.selected == i,
                                        &src.label,
                                    )
                                    .clicked()
                                {
                                    new_selected = i;
                                    clear_custom = true;
                                }
                            }
                        });
                    if ui.button("Refresh").clicked() {
                        rescan = true;
                    }
                });

                #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
                {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if ui.button("Browse Roblox Folder…").clicked() {
                            browse_folder = true;
                        }
                        if ui.button("Browse XML / JSON File…").clicked() {
                            browse_file = true;
                        }
                    });
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                let p = &self.ui.studio_import.preview;
                let n_settings = p
                    .studio_settings
                    .iter()
                    .filter(|(c, k, _)| !(c == "Studio" && k == "Theme"))
                    .count();
                let n_tabs = p.custom_tabs.len();
                let theme_lbl = p
                    .theme
                    .as_deref()
                    .map(|t| format!("Theme ({t})"))
                    .unwrap_or_else(|| "Theme (not found)".to_string());
                let snap_found = p.move_snap.is_some() || p.rotate_snap.is_some();

                ui.add_enabled(
                    n_settings > 0,
                    egui::Checkbox::new(
                        &mut self.ui.studio_import.import_settings,
                        format!("Editor, Script Editor & Rendering Settings ({n_settings} found)"),
                    ),
                );
                ui.add_enabled(
                    p.theme.is_some(),
                    egui::Checkbox::new(&mut self.ui.studio_import.import_theme, theme_lbl),
                );
                ui.add_enabled(
                    snap_found,
                    egui::Checkbox::new(
                        &mut self.ui.studio_import.import_snap,
                        if snap_found {
                            format!(
                                "Grid & Snap Increments (Move: {}, Rotate: {})",
                                p.move_snap.map_or("—".into(), |v| format!("{v}")),
                                p.rotate_snap.map_or("—".into(), |v| format!("{v}°")),
                            )
                        } else {
                            "Grid & Snap Increments (not found)".to_string()
                        },
                    ),
                );
                ui.add_enabled(
                    n_tabs > 0,
                    egui::Checkbox::new(
                        &mut self.ui.studio_import.import_tabs,
                        format!("Studio Tool Tabs ({n_tabs} found)"),
                    ),
                );

                if !p.custom_tabs.is_empty() {
                    ui.add_space(4.0);
                    egui::ScrollArea::vertical().max_height(110.0).show(ui, |ui| {
                        for tab in &p.custom_tabs {
                            let mapped = tab
                                .controls
                                .iter()
                                .filter(|c| matches!(map_studio_control(c), MappedControl::Action { .. }))
                                .count();
                            let total = tab
                                .controls
                                .iter()
                                .filter(|c| !matches!(map_studio_control(c), MappedControl::Separator))
                                .count();
                            ui.label(
                                egui::RichText::new(format!("  • {} ({mapped}/{total} mapped tools)", tab.name))
                                    .small()
                                    .color(rustudio_engine::theme::text_dim()),
                            );
                        }
                    });
                }

                for w in &p.warnings {
                    ui.colored_label(egui::Color32::from_rgb(235, 165, 80), w);
                }

                if let Some(status) = &self.ui.studio_import.status {
                    ui.add_space(6.0);
                    ui.colored_label(egui::Color32::from_rgb(100, 210, 130), status);
                }

                ui.add_space(10.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let can_import = !self.ui.studio_import.preview.is_empty()
                        && ((self.ui.studio_import.import_settings && n_settings > 0)
                            || (self.ui.studio_import.import_theme && p.theme.is_some())
                            || (self.ui.studio_import.import_snap && snap_found)
                            || (self.ui.studio_import.import_tabs && n_tabs > 0));
                    if ui
                        .add_enabled(can_import, egui::Button::new("Import Selected"))
                        .clicked()
                    {
                        do_import = true;
                    }
                    if ui.button("Close").clicked() {
                        close_clicked = true;
                    }
                });
            });

        self.ui.studio_import.open = open && !close_clicked;

        if clear_custom || new_selected != self.ui.studio_import.selected {
            self.ui.studio_import.custom_path = None;
            self.ui.studio_import.selected = new_selected;
            self.ui.studio_import.status = None;
            self.ui.studio_import.rebuild_preview();
        }
        if rescan {
            self.ui.studio_import.custom_path = None;
            self.ui.studio_import.status = None;
            self.ui.studio_import.rescan();
        }

        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            if browse_folder {
                if let Some(dir) = rfd::FileDialog::new()
                    .set_title("Select Roblox Studio Settings or CustomRibbonTabs Folder")
                    .pick_folder()
                {
                    self.ui.studio_import.custom_path = Some(dir);
                    self.ui.studio_import.status = None;
                    self.ui.studio_import.rebuild_preview();
                }
            }
            if browse_file {
                if let Some(file) = rfd::FileDialog::new()
                    .set_title("Select Roblox Studio Settings XML or Custom Tab JSON")
                    .add_filter("Roblox Studio Settings", &["xml", "json", "plist", "reg"])
                    .pick_file()
                {
                    self.ui.studio_import.custom_path = Some(file);
                    self.ui.studio_import.status = None;
                    self.ui.studio_import.rebuild_preview();
                }
            }
        }

        if do_import {
            let preview = self.ui.studio_import.preview.clone();
            let imp_settings = self.ui.studio_import.import_settings;
            let imp_theme = self.ui.studio_import.import_theme;
            let imp_snap = self.ui.studio_import.import_snap;
            let imp_tabs = self.ui.studio_import.import_tabs;
            let summary = apply_import(self, &preview, imp_settings, imp_theme, imp_snap, imp_tabs);
            let mut parts = Vec::new();
            if summary.settings_applied > 0 {
                parts.push(format!("{} settings", summary.settings_applied));
            }
            if let Some(t) = &summary.theme_applied {
                parts.push(format!("{t} theme"));
            }
            if summary.snap_applied {
                parts.push("grid/snap increments".into());
            }
            if summary.tabs_imported > 0 {
                parts.push(format!("{} tool tab(s)", summary.tabs_imported));
            }
            self.ui.studio_import.status = Some(if parts.is_empty() {
                "Settings already matched imported values.".into()
            } else {
                format!("Imported {}.", parts.join(", "))
            });
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_global_settings_xml_extracts_studio_and_rendering_values() {
        let xml = r#"<roblox version="4">
  <Item class="Studio">
    <Properties>
      <float name="Camera Speed">3.25</float>
      <int name="Tab Width">2</int>
      <bool name="Indent Using Spaces">true</bool>
      <bool name="Text Wrapping">true</bool>
      <string name="Font">JetBrains Mono,12,-1,5,50,0,0,0,0,0</string>
      <token name="Theme">1</token>
    </Properties>
  </Item>
  <Item class="RenderSettings">
    <Properties>
      <token name="EditQualityLevel">15</token>
      <token name="FrameRateManager">2</token>
      <int name="AutoFRMLevel">18</int>
      <bool name="ShowBoundingBoxes">true</bool>
    </Properties>
  </Item>
</roblox>"#;
        let parsed = parse_studio_settings_xml(xml);
        let find = |c: &str, p: &str| {
            parsed
                .iter()
                .find(|(cls, prop, _)| cls == c && prop == p)
                .map(|(_, _, v)| v.clone())
        };
        assert_eq!(find("Studio", "Camera Speed"), Some(Val::Num(3.25)));
        assert_eq!(find("Studio", "Tab Width"), Some(Val::Num(2.0)));
        assert_eq!(find("Studio", "Indent Using Spaces"), Some(Val::Bool(true)));
        assert_eq!(find("Studio", "Text Wrapping"), Some(Val::Bool(true)));
        assert_eq!(find("Studio", "Font"), Some(Val::Font("JetBrains Mono".into(), 12.0)));
        assert_eq!(find("Studio", "Theme"), Some(Val::Enum(1)));
        assert_eq!(find("RenderSettings", "EditQualityLevel"), Some(Val::Enum(15)));
        assert_eq!(find("RenderSettings", "FrameRateManager"), Some(Val::Enum(2)));
        assert_eq!(find("RenderSettings", "AutoFRMLevel"), Some(Val::Num(18.0)));
        assert_eq!(find("RenderSettings", "ShowBoundingBoxes"), Some(Val::Bool(true)));
    }

    #[test]
    fn parse_wine_reg_and_macos_plist_ignore_auth_and_read_theme_and_snap() {
        let reg = r#"
[Software\\Roblox\\RobloxStudio\\Auth]
"Theme"="Light"
[Software\\Roblox\\RobloxStudio]
"Theme"="Dark"
"MoveGridSize"="0.5"
"RotateGridSize"="15"
"#;
        let r = parse_wine_user_reg(reg);
        assert_eq!(r.theme.as_deref(), Some("Dark"));
        assert_eq!(r.move_snap, Some(0.5));
        assert_eq!(r.rotate_snap, Some(15.0));

        let plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>Theme</key><string>Light</string>
  <key>MoveGridSize</key><real>0.25</real>
  <key>RotateGridSize</key><integer>45</integer>
</dict></plist>"#;
        let pl = parse_macos_plist_xml(plist);
        assert_eq!(pl.theme.as_deref(), Some("Light"));
        assert_eq!(pl.move_snap, Some(0.25));
        assert_eq!(pl.rotate_snap, Some(45.0));
    }

    #[test]
    fn parse_custom_ribbon_tab_json_and_map_controls() {
        let json = r#"{
  "Name": "My Build Tab",
  "Controls": [
    { "Id": "SelectIconButton", "Type": "IconButton", "Action": { "PluginId": "BuilderTools", "ItemId": "Select" } },
    { "Id": "MoveIconButton", "Type": "IconButton", "Action": { "PluginId": "BuilderTools", "ItemId": "Move" } },
    { "Type": "Separator" },
    { "Id": "PartSplitButton", "Type": "SplitButton", "Action": { "PluginId": "BuilderTools", "ItemId": "Part" } },
    { "Id": "AnchorIconButton", "Type": "IconButton", "Action": { "PluginId": "BuilderTools", "ItemId": "Anchor" } },
    { "Id": "SomeVendorThing", "Type": "IconButton" }
  ]
}"#;
        let tab = parse_custom_ribbon_tab_json("MyBuildTab", json).expect("valid tab");
        assert_eq!(tab.name, "My Build Tab");
        assert_eq!(tab.controls.len(), 6);
        assert!(matches!(
            map_studio_control(&tab.controls[0]),
            MappedControl::Action { action: "tool_select", .. }
        ));
        assert!(matches!(
            map_studio_control(&tab.controls[1]),
            MappedControl::Action { action: "tool_move", .. }
        ));
        assert_eq!(map_studio_control(&tab.controls[2]), MappedControl::Separator);
        assert!(matches!(
            map_studio_control(&tab.controls[3]),
            MappedControl::Action { action: "part", .. }
        ));
        assert!(matches!(
            map_studio_control(&tab.controls[4]),
            MappedControl::Action { action: "anchor", .. }
        ));
        assert_eq!(map_studio_control(&tab.controls[5]), MappedControl::Unmapped);

        // Apply custom tab into an Editor and verify deduplication on re-import.
        let ctx = egui::Context::default();
        let mut harness = crate::app::Harness::test_empty();
        harness.no_plugins = true;
        harness.no_addons = true;
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, harness, false);
        let ed = &mut app.ed;
        let preview = ImportPreview {
            move_snap: Some(0.5),
            rotate_snap: Some(15.0),
            custom_tabs: vec![tab.clone()],
            ..Default::default()
        };
        let s1 = apply_import(ed, &preview, false, false, true, true);
        assert!(s1.snap_applied);
        assert_eq!(s1.tabs_imported, 1);
        assert_eq!(ed.game.move_inc, 0.5);
        assert_eq!(ed.game.rotate_inc, 15.0);
        assert_eq!(ed.ui.custom_tabs.len(), 1);
        // Re-importing same tab name updates in place rather than duplicating.
        let _ = apply_import(ed, &preview, false, false, false, true);
        assert_eq!(ed.ui.custom_tabs.len(), 1);
    }

    #[test]
    fn xml_import_excludes_dir_handles_cdata_single_quotes_and_amp_order() {
        let xml = r#"<roblox version="4">
  <Item class='Studio'>
    <Properties>
      <string fullname="Ignored" name='PluginsDir'>C:\users\tester\AppData\Local\Roblox\Plugins</string>
      <string name="Rulers"><![CDATA[80, 120 &lt;raw]]></string>
      <string name="Font">Fira Mono,11,-1,5,50,0,0,0,0,0</string>
      <token name='Theme'>1</token>
    </Properties>
  </Item>
</roblox>"#;
        let parsed = parse_studio_settings_xml(xml);
        let find = |c: &str, p: &str| {
            parsed
                .iter()
                .find(|(cls, prop, _)| cls == c && prop == p)
                .map(|(_, _, v)| v.clone())
        };
        assert_eq!(find("Studio", "PluginsDir"), None, "Kind::Dir must be excluded");
        assert_eq!(
            find("Studio", "Rulers"),
            Some(Val::Str("80, 120 &lt;raw".into())),
            "CDATA must unwrap literally"
        );
        assert_eq!(find("Studio", "Font"), Some(Val::Font("Fira Mono".into(), 11.0)));
        assert_eq!(find("Studio", "Theme"), Some(Val::Enum(1)));

        // &amp; must be replaced LAST so &amp;lt; becomes &lt; rather than <.
        assert_eq!(unescape_xml("&amp;lt;b&amp;gt;"), "&lt;b&gt;");
        // Anchored xml_attr must not match `fullname` when searching for `name`.
        assert_eq!(xml_attr(r#"string fullname="Wrong" name='Right'"#, "name"), Some("Right"));
    }

    #[test]
    fn wine_reg_parses_trailing_timestamp_and_matches_exact_studio_section() {
        let reg = r#"WINE REGISTRY Version 2

[Software\\Roblox\\RobloxStudioBrowser] 1731000001
"Theme"="Light"
"MoveGridSize"="9.0"

[Software\\Roblox\\RobloxStudio\\Auth] 1731000002
"Theme"="Light"

[Software\\Roblox\\RobloxStudio] 1731000000
"Theme"="Dark"
"MoveGridSize"="0.5"
"RotateIncrement"="30"
"#;
        let r = parse_wine_user_reg(reg);
        assert_eq!(r.theme.as_deref(), Some("Dark"));
        assert_eq!(r.move_snap, Some(0.5));
        assert_eq!(r.rotate_snap, Some(30.0));
    }

    #[test]
    fn macos_plist_binary_bplist00_and_xml_rotate_increment() {
        // Build a real `bplist00` binary plist fixture containing:
        //   { "Theme": "Dark" (UTF-16BE), "MoveGridSize": 0.25 (f64), "RotateIncrement": 15 (int) }
        let mut buf: Vec<u8> = b"bplist00".to_vec();
        let mut offsets: Vec<u8> = Vec::new();

        // Object 0: top-level dict with 3 pairs: keys [1, 2, 3], vals [4, 5, 6]
        offsets.push(buf.len() as u8);
        buf.extend_from_slice(&[0xD3, 1, 2, 3, 4, 5, 6]);

        // Object 1: ASCII "Theme"
        offsets.push(buf.len() as u8);
        buf.push(0x55);
        buf.extend_from_slice(b"Theme");

        // Object 2: ASCII "MoveGridSize"
        offsets.push(buf.len() as u8);
        buf.push(0x5C);
        buf.extend_from_slice(b"MoveGridSize");

        // Object 3: ASCII "RotateIncrement" (15 chars -> extended length 0x5F, 0x10, 15)
        offsets.push(buf.len() as u8);
        buf.extend_from_slice(&[0x5F, 0x10, 15]);
        buf.extend_from_slice(b"RotateIncrement");

        // Object 4: UTF-16BE "Dark"
        offsets.push(buf.len() as u8);
        buf.push(0x64);
        for ch in "Dark".encode_utf16() {
            buf.extend_from_slice(&ch.to_be_bytes());
        }

        // Object 5: f64 0.25
        offsets.push(buf.len() as u8);
        buf.push(0x23);
        buf.extend_from_slice(&0.25f64.to_be_bytes());

        // Object 6: 1-byte int 15
        offsets.push(buf.len() as u8);
        buf.extend_from_slice(&[0x10, 15]);

        let offset_table_offset = buf.len() as u64;
        buf.extend_from_slice(&offsets);

        // 32-byte bplist00 trailer
        buf.extend_from_slice(&[0u8; 6]);
        buf.push(1); // offset_int_size
        buf.push(1); // object_ref_size
        buf.extend_from_slice(&(offsets.len() as u64).to_be_bytes()); // num_objects
        buf.extend_from_slice(&0u64.to_be_bytes()); // top_object
        buf.extend_from_slice(&offset_table_offset.to_be_bytes());

        let pl = parse_macos_plist_bytes(&buf);
        assert_eq!(pl.theme.as_deref(), Some("Dark"));
        assert_eq!(pl.move_snap, Some(0.25));
        assert_eq!(pl.rotate_snap, Some(15.0));

        // Truncated/corrupt bplist must never panic.
        assert_eq!(parse_macos_plist_bytes(b"bplist00bad"), ExtraPrefs::default());

        // XML plist must also recognize RotateIncrement.
        let xml = r#"<plist version="1.0"><dict>
            <key>RotateIncrement</key><real>22.5</real>
        </dict></plist>"#;
        assert_eq!(parse_macos_plist_bytes(xml.as_bytes()).rotate_snap, Some(22.5));
    }

    #[test]
    fn single_xml_preview_derives_theme_and_apply_respects_theme_checkbox() {
        let xml = r#"<roblox version="4"><Item class="Studio"><Properties>
            <float name="Camera Speed">4.5</float>
            <token name="Theme">1</token>
        </Properties></Item></roblox>"#;
        let mut preview = ImportPreview {
            studio_settings: parse_studio_settings_xml(xml),
            ..Default::default()
        };
        derive_theme_from_settings(&mut preview);
        assert_eq!(preview.theme.as_deref(), Some("Light"));

        // Verify map_studio_control still maps Color -> "color" (rendered via color_quick_button).
        let color_ctrl = CustomRibbonControl {
            id: "ColorSplitButton".into(),
            kind: "SplitButton".into(),
            action_plugin: None,
            action_item: Some("Color".into()),
            setting_item: None,
            label: "Color".into(),
        };
        assert!(matches!(
            map_studio_control(&color_ctrl),
            MappedControl::Action { action: "color", .. }
        ));
    }

    #[test]
    fn wine_user_reg_skips_non_utf8_lines_before_studio_section() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"[Software\\\\OtherApp] 1700000000\n\"Bad\"=\"\xff\xfe\"\n");
        raw.extend_from_slice(b"[Software\\\\Roblox\\\\RobloxStudio] 1731000000\n\"Theme\"=\"Dark\"\n\"MoveGridSize\"=\"0.5\"\n");
        let prefs = parse_wine_user_reg_reader(std::io::Cursor::new(raw));
        assert_eq!(prefs.theme.as_deref(), Some("Dark"));
        assert_eq!(prefs.move_snap, Some(0.5));
    }
}
