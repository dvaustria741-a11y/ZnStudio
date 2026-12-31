//! Editor-level RusTudio Addons integration (Desktop & Web).
//!
//! Manages the live [`rustudio_addons::AddonRegistry`], applies active UI
//! themes, script syntax themes, icon packs, font packs, keymap presets and
//! snippet packs, exposes optional `StudioStyleGuideColor` overrides to Roblox
//! plugins (`plugin_host/api_theme.rs`), handles `.rsaddon` / folder import &
//! uninstall, and backs `File > Manage Addons…` and `Studio Settings > rustudio`.

pub mod doc_bridge;
pub mod host;
pub mod palette;
pub mod permissions;
pub mod studio_icons;
pub mod theme_customizer;
pub mod ui;

use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use egui::Color32;
#[cfg(target_arch = "wasm32")]
use rustudio_addons::MemoryAddonPackage;
#[cfg(not(target_arch = "wasm32"))]
use rustudio_addons::validate_relative_path;
use rustudio_addons::{
    AddonManifest, AddonRegistry, AddonSource, Appearance, ColorPickerStyleSpec,
    DEFAULT_UI_THEME_ID, Diagnostic, DiagnosticLevel, DiscoveryConfig, FontPack,
    ForceFieldStyleSpec, IconPack, LoadedAddon, RegisteredFontPack, RegisteredIconPack,
    RegisteredKeymap, RegisteredScriptTheme, RegisteredSnippetPack, RegisteredUiTheme, Rgba,
    STUDIO_SETTINGS_SCRIPT_THEME_ID, ScriptTheme, StudioIconSource, UiTheme, env_disables_addons,
    extract_rsaddon_zip,
};
use rustudio_core::rustudio_settings as rs;
use rustudio_engine::theme::{self, Appearance as EngineAppearance, UiThemePalette};
use rustudio_engine::ti::{self, FontPackOverrides, IconPackOverlay};
use rustudio_render::forcefield::{self, ForceFieldStyle};

/// Active snippet item fed into the Script Editor autocomplete engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveSnippet {
    pub addon_id: String,
    pub addon_name: String,
    pub name: String,
    pub prefix: String,
    pub body: String,
    pub description: String,
}

/// Resolved class icon override from the active Icon Pack (if any).
#[derive(Clone, Debug)]
pub enum ClassIconOverride {
    Bitmap {
        rev: u64,
        key: String,
        bytes: Arc<[u8]>,
    },
    AtlasCell {
        rev: u64,
        key: String,
        bytes: Arc<[u8]>,
        index: u32,
    },
    Glyph {
        glyph: Option<String>,
        color: Option<Color32>,
    },
}

struct AddonsState {
    config: DiscoveryConfig,
    registry: AddonRegistry,
    enabled: BTreeMap<String, bool>,
    active_chrome: rustudio_addons::chrome::Chrome,
    active_ui_theme_id: String,
    active_script_theme_id: String,
    active_icon_pack_id: String,
    active_font_pack_id: String,
    active_keymap_id: String,
    active_style_guide: HashMap<String, [[f32; 3]; 5]>,
    active_script_theme: Option<ScriptTheme>,
    active_icon_pack: Option<IconPack>,
    active_font_pack: Option<FontPack>,
    active_keymap_bindings: BTreeMap<String, Vec<String>>,
    active_snippets: Vec<ActiveSnippet>,
    #[cfg(target_arch = "wasm32")]
    web_packages: Vec<MemoryAddonPackage>,
}

static STATE: OnceLock<RwLock<AddonsState>> = OnceLock::new();
static FONT_CONFIG_REV: AtomicU64 = AtomicU64::new(0);
static KEYMAP_REV: AtomicU64 = AtomicU64::new(0);
static HOST_SYNC_REV: AtomicU64 = AtomicU64::new(1);
static EXPLORER_DECOR_REV: AtomicU64 = AtomicU64::new(1);
static MODERN_COLOR_PICKER: AtomicBool = AtomicBool::new(false);
static INTERNED_STRINGS: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
static PANEL_TITLES: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();
static PANEL_DOCKS: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();

fn panel_docks() -> &'static RwLock<HashMap<String, String>> {
    PANEL_DOCKS.get_or_init(|| RwLock::new(HashMap::new()))
}

pub fn set_panel_dock(full_panel_id: &str, dock: &str) {
    if let Ok(mut map) = panel_docks().write() {
        map.insert(full_panel_id.to_string(), dock.to_string());
    }
}

pub fn panel_dock_for_id(full_panel_id: &str) -> Option<String> {
    panel_docks().read().ok()?.get(full_panel_id).cloned()
}

/// Interns an addon panel ID (`"{addon_id}:{panel_id}"`) into a `&'static str`
/// so `Tab::Addon(&'static str)` remains `Copy` across `egui_dock` and `panel_cache`.
pub fn intern_panel_id(panel_id: &str) -> &'static str {
    let set = INTERNED_STRINGS.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = set.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&existing) = guard.get(panel_id) {
        return existing;
    }
    let leaked: &'static str = Box::leak(panel_id.to_string().into_boxed_str());
    guard.insert(leaked);
    leaked
}

/// Interns the stable `Tab::key` (`"addon:{addon_id}:{panel_id}"`) for an addon panel.
pub fn intern_panel_tab_key(panel_id: &str) -> &'static str {
    let full = format!("addon:{panel_id}");
    intern_panel_id(&full)
}

pub(crate) fn replace_panel_titles(titles: HashMap<String, String>) {
    let map = PANEL_TITLES.get_or_init(|| RwLock::new(HashMap::new()));
    *map.write().unwrap() = titles;
}

/// Looks up the display title for an active addon panel ID (`"{addon_id}:{panel_id}"`).
pub fn panel_title_for_id(panel_id: &str) -> Option<String> {
    let map = PANEL_TITLES.get_or_init(|| RwLock::new(HashMap::new()));
    map.read().unwrap().get(panel_id).cloned()
}

/// Looks up the display title for a popped panel window key (`"addon:{addon_id}:{panel_id}"`
/// or `"addon:{addon_id}:{panel_id}-2"`).
pub fn panel_title_for_tab_key(win_key: &str) -> Option<String> {
    let rest = win_key.strip_prefix("addon:")?;
    let map = PANEL_TITLES.get_or_init(|| RwLock::new(HashMap::new()));
    let guard = map.read().unwrap();
    if let Some(title) = guard.get(rest) {
        return Some(title.clone());
    }
    // Strip trailing `-{n}` suffix added by `Panels::free_key`.
    if let Some((base, suffix)) = rest.rsplit_once('-') {
        if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
            if let Some(title) = guard.get(base) {
                return Some(title.clone());
            }
        }
    }
    // Fallback to the local panel id segment if the addon is currently disabled.
    let fallback = rest.split_once(':').map(|(_, p)| p).unwrap_or(rest);
    Some(fallback.to_string())
}

/// Monotonic revision bumped whenever addon registry, enabled states, or
/// capability permissions change and the programmable Luau host should resync.
#[inline]
pub fn host_sync_rev() -> u64 {
    HOST_SYNC_REV.load(Ordering::Relaxed)
}

#[inline]
pub fn bump_host_sync_rev() {
    HOST_SYNC_REV.fetch_add(1, Ordering::Relaxed);
    EXPLORER_DECOR_REV.fetch_add(1, Ordering::Relaxed);
}

/// Monotonic revision bumped whenever programmable addon Explorer row badges or
/// Properties sections change (used by `panel_cache.rs` to invalidate snapshots).
pub fn explorer_decor_rev() -> u64 {
    EXPLORER_DECOR_REV.load(Ordering::Relaxed)
}

pub fn bump_explorer_decor_rev() {
    EXPLORER_DECOR_REV.fetch_add(1, Ordering::Relaxed);
}

fn state() -> &'static RwLock<AddonsState> {
    STATE.get_or_init(|| {
        let config = DiscoveryConfig::builtins_only();
        let registry = AddonRegistry::discover(&config);
        let enabled = compute_enabled_map(&registry);
        MODERN_COLOR_PICKER.store(
            resolve_color_picker_style(&registry, &enabled) == ColorPickerStyleSpec::Modern,
            Ordering::Relaxed,
        );
        RwLock::new(AddonsState {
            config,
            registry,
            enabled,
            active_chrome: Default::default(),
            active_ui_theme_id: DEFAULT_UI_THEME_ID.to_string(),
            active_script_theme_id: STUDIO_SETTINGS_SCRIPT_THEME_ID.to_string(),
            active_icon_pack_id: rs::DEFAULT_ICON_PACK.to_string(),
            active_font_pack_id: rs::DEFAULT_FONT_PACK.to_string(),
            active_keymap_id: rs::DEFAULT_KEYMAP.to_string(),
            active_style_guide: HashMap::new(),
            active_script_theme: None,
            active_icon_pack: None,
            active_font_pack: None,
            active_keymap_bindings: BTreeMap::new(),
            active_snippets: Vec::new(),
            #[cfg(target_arch = "wasm32")]
            web_packages: Vec::new(),
        })
    })
}

fn compute_enabled_map(registry: &AddonRegistry) -> BTreeMap<String, bool> {
    let overrides = rs::addons_enabled_overrides();
    let mut map = BTreeMap::new();
    for addon in registry.addons() {
        let id = &addon.manifest.id;
        let enabled = if id == DEFAULT_UI_THEME_ID {
            true
        } else {
            overrides.get(id).copied().unwrap_or(addon.default_enabled)
        };
        map.insert(id.clone(), enabled);
    }
    map
}

fn is_enabled_in(enabled: &BTreeMap<String, bool>, addon_id: &str) -> bool {
    addon_id == DEFAULT_UI_THEME_ID || enabled.get(addon_id).copied().unwrap_or(true)
}

/// Monotonic revision bumped whenever the active font pack or custom icon font changes.
#[inline]
pub fn font_config_rev() -> u64 {
    FONT_CONFIG_REV.load(Ordering::Relaxed)
}

/// Monotonic revision bumped whenever the active keymap preset changes.
#[inline]
pub fn keymap_rev() -> u64 {
    KEYMAP_REV.load(Ordering::Relaxed)
}

/// Builds a [`DiscoveryConfig`] from CLI flags, environment variables and
/// interactive/deterministic run state.
pub fn discovery_config_for_harness(
    harness: &crate::app::Harness,
    interactive: bool,
) -> DiscoveryConfig {
    let deterministic = rustudio_core::deterministic();
    let env_no_addons = env_disables_addons(std::env::var("RUSTUDIO_NO_ADDONS").ok().as_deref());
    DiscoveryConfig {
        interactive,
        deterministic,
        no_addons: harness.no_addons || harness.run.playtest_only || env_no_addons,
        with_addons: harness.with_addons,
        extra_dirs: harness.addon_dirs.clone(),
        user_dir: None,
        memory_packages: Vec::new(),
    }
}

/// Recomputes all active contributions from `registry` + `enabled` + desired IDs
/// and pushes UI theme & icon overlay updates to `rustudio_engine`.
fn sync_active_state(s: &mut AddonsState, bump_theme_always: bool) {
    // 1. UI Theme
    let chosen_ui = s
        .registry
        .find_ui_theme(&s.active_ui_theme_id)
        .filter(|e| is_enabled_in(&s.enabled, &e.addon_id))
        .unwrap_or_else(|| s.registry.default_ui_theme());
    s.active_ui_theme_id = chosen_ui.theme.id.clone();
    let palette = to_engine_palette(&chosen_ui.theme);
    s.active_style_guide = convert_style_guide(&chosen_ui.theme.studio_style_guide);
    let chrome_changed = s.active_chrome != chosen_ui.theme.chrome;
    if chrome_changed {
        s.active_chrome.clone_from(&chosen_ui.theme.chrome);
    }
    if bump_theme_always || chrome_changed || palette != theme::palette() {
        theme::set_palette(&palette);
    }

    // 2. Script Syntax Theme
    if s.active_script_theme_id == STUDIO_SETTINGS_SCRIPT_THEME_ID {
        s.active_script_theme = None;
    } else if let Some(entry) = s
        .registry
        .find_script_theme(&s.active_script_theme_id)
        .filter(|e| is_enabled_in(&s.enabled, &e.addon_id))
    {
        s.active_script_theme = Some(entry.theme.clone());
    } else {
        s.active_script_theme_id = STUDIO_SETTINGS_SCRIPT_THEME_ID.to_string();
        s.active_script_theme = None;
    }

    // 3. Icon Pack
    let prev_icon_pack_id = s.active_icon_pack.as_ref().map(|p| p.id.clone());
    let prev_icon_font = s.active_icon_pack.as_ref().map(|p| {
        (
            p.font.outline_ttf.is_some(),
            p.font.filled_ttf.is_some(),
            p.id.clone(),
        )
    });
    if s.active_icon_pack_id == rs::DEFAULT_ICON_PACK {
        s.active_icon_pack = None;
        ti::clear_icon_overlay();
        if prev_icon_pack_id.is_some() {
            ti::bump_icon_pack_rev();
        }
    } else if let Some(entry) = s
        .registry
        .find_icon_pack(&s.active_icon_pack_id)
        .filter(|e| is_enabled_in(&s.enabled, &e.addon_id))
    {
        let pack = entry.pack.clone();
        ti::set_icon_overlay(to_engine_icon_overlay(&pack));
        s.active_icon_pack = Some(pack);
    } else {
        s.active_icon_pack_id = rs::DEFAULT_ICON_PACK.to_string();
        s.active_icon_pack = None;
        ti::clear_icon_overlay();
        if prev_icon_pack_id.is_some() {
            ti::bump_icon_pack_rev();
        }
    }
    let next_icon_font = s.active_icon_pack.as_ref().map(|p| {
        (
            p.font.outline_ttf.is_some(),
            p.font.filled_ttf.is_some(),
            p.id.clone(),
        )
    });
    let icon_font_changed = prev_icon_font != next_icon_font
        && (prev_icon_font.as_ref().is_some_and(|(o, f, _)| *o || *f)
            || next_icon_font.as_ref().is_some_and(|(o, f, _)| *o || *f));

    // 4. Font Pack
    let prev_font_id = s.active_font_pack.as_ref().map(|p| p.id.clone());
    if s.active_font_pack_id == rs::DEFAULT_FONT_PACK {
        s.active_font_pack = None;
    } else if let Some(entry) = s
        .registry
        .find_font_pack(&s.active_font_pack_id)
        .filter(|e| is_enabled_in(&s.enabled, &e.addon_id))
    {
        s.active_font_pack = Some(entry.pack.clone());
    } else {
        s.active_font_pack_id = rs::DEFAULT_FONT_PACK.to_string();
        s.active_font_pack = None;
    }
    let next_font_id = s.active_font_pack.as_ref().map(|p| p.id.clone());
    if prev_font_id != next_font_id || icon_font_changed {
        FONT_CONFIG_REV.fetch_add(1, Ordering::Relaxed);
    }

    // 5. Keymap Preset
    let prev_bindings = s.active_keymap_bindings.clone();
    if s.active_keymap_id == rs::DEFAULT_KEYMAP {
        s.active_keymap_bindings.clear();
    } else if let Some(entry) = s
        .registry
        .find_keymap(&s.active_keymap_id)
        .filter(|e| is_enabled_in(&s.enabled, &e.addon_id))
    {
        s.active_keymap_bindings = entry.preset.bindings.clone();
    } else {
        s.active_keymap_id = rs::DEFAULT_KEYMAP.to_string();
        s.active_keymap_bindings.clear();
    }
    if prev_bindings != s.active_keymap_bindings {
        KEYMAP_REV.fetch_add(1, Ordering::Relaxed);
    }

    // 6. Snippets (aggregate from all enabled addons)
    let mut snippets = Vec::new();
    for reg_pack in s.registry.snippet_packs() {
        if !is_enabled_in(&s.enabled, &reg_pack.addon_id) {
            continue;
        }
        for entry in &reg_pack.pack.snippets {
            for prefix in &entry.prefixes {
                snippets.push(ActiveSnippet {
                    addon_id: reg_pack.addon_id.clone(),
                    addon_name: reg_pack.addon_name.clone(),
                    name: entry.name.clone(),
                    prefix: prefix.clone(),
                    body: entry.body.clone(),
                    description: entry.description.clone(),
                });
            }
        }
    }
    s.active_snippets = snippets;

    // 7. Viewport Visuals (e.g. ForceField style override)
    apply_active_visuals_from_state(s);
}

fn resolve_forcefield_style(
    registry: &AddonRegistry,
    enabled: &BTreeMap<String, bool>,
) -> ForceFieldStyle {
    // Built-ins appear before user/CLI/imported addons in `registry.addons()`,
    // so iterating in registry order gives user-installed addons precedence
    // over built-ins (last-wins), defaulting to Roblox Studio's ForceField.
    let mut resolved = ForceFieldStyle::Studio;
    for addon in registry.addons() {
        if !is_enabled_in(enabled, &addon.manifest.id) {
            continue;
        }
        if let Some(spec) = addon.manifest.contributes.visuals.parsed_forcefield_style() {
            resolved = match spec {
                ForceFieldStyleSpec::Studio => ForceFieldStyle::Studio,
                ForceFieldStyleSpec::Enhanced => ForceFieldStyle::Enhanced,
            };
        }
    }
    resolved
}

fn resolve_color_picker_style(
    registry: &AddonRegistry,
    enabled: &BTreeMap<String, bool>,
) -> ColorPickerStyleSpec {
    // Built-ins appear before user/CLI/imported addons in `registry.addons()`,
    // so iterating in registry order gives user-installed addons precedence
    // over built-ins (last-wins), defaulting to the classic Studio dialog.
    let mut resolved = ColorPickerStyleSpec::Classic;
    for addon in registry.addons() {
        if !is_enabled_in(enabled, &addon.manifest.id) {
            continue;
        }
        if let Some(spec) = addon.manifest.contributes.visuals.parsed_color_picker_style() {
            resolved = spec;
        }
    }
    resolved
}

fn apply_active_visuals_from_state(s: &AddonsState) {
    forcefield::set_style(resolve_forcefield_style(&s.registry, &s.enabled));
    MODERN_COLOR_PICKER.store(
        resolve_color_picker_style(&s.registry, &s.enabled) == ColorPickerStyleSpec::Modern,
        Ordering::Relaxed,
    );
}

/// Returns `true` when the optional Modern Color Picker addon (or another
/// enabled addon setting `color_picker_style = "modern"`) is active.
#[inline]
pub fn modern_color_picker_enabled() -> bool {
    if STATE.get().is_none() {
        let _ = state();
    }
    MODERN_COLOR_PICKER.load(Ordering::Relaxed)
}

/// Applies active declarative viewport visual overrides (such as
/// `ForceFieldStyle`) from currently enabled addons directly to the renderer.
pub fn apply_active_visuals() {
    let s = state().read().unwrap();
    apply_active_visuals_from_state(&s);
}

/// Initializes the addon registry at startup and applies configured selections.
#[allow(unused_mut)]
pub fn init(mut config: DiscoveryConfig) {
    #[cfg(target_arch = "wasm32")]
    let web_packages = {
        let pkgs = load_web_packages();
        if !config.no_addons {
            config.memory_packages.extend(pkgs.clone());
        }
        pkgs
    };

    let registry = AddonRegistry::discover(&config);
    log_diagnostics(&registry);
    let enabled = compute_enabled_map(&registry);

    let mut s = state().write().unwrap();
    s.config = config;
    s.registry = registry;
    s.enabled = enabled;
    s.active_ui_theme_id = rs::addon_ui_theme();
    s.active_script_theme_id = rs::addon_script_theme();
    s.active_icon_pack_id = rs::addon_icon_pack();
    s.active_font_pack_id = rs::addon_font_pack();
    s.active_keymap_id = rs::addon_keymap();
    #[cfg(target_arch = "wasm32")]
    {
        s.web_packages = web_packages;
    }
    sync_active_state(&mut s, false);
    drop(s);
    bump_host_sync_rev();
}

/// Re-scans all configured addon directories and re-applies active selections.
/// Returns the number of loaded addons.
#[allow(unused_mut)]
pub fn reload() -> usize {
    let mut config = {
        let s = state().read().unwrap();
        s.config.clone()
    };
    #[cfg(target_arch = "wasm32")]
    {
        let pkgs = state().read().unwrap().web_packages.clone();
        config.memory_packages = pkgs;
    }

    let registry = AddonRegistry::discover(&config);
    log_diagnostics(&registry);
    let enabled = compute_enabled_map(&registry);
    let count = registry.addons().len();

    let mut s = state().write().unwrap();
    s.config = config;
    s.registry = registry;
    s.enabled = enabled;
    let previous_script = s.active_script_theme_id.clone();
    sync_active_state(&mut s, true);
    let script_changed = s.active_script_theme_id != previous_script;
    // Always refresh fonts & keymap on explicit reload in case on-disk files changed.
    FONT_CONFIG_REV.fetch_add(1, Ordering::Relaxed);
    KEYMAP_REV.fetch_add(1, Ordering::Relaxed);
    drop(s);
    if script_changed { crate::studio_settings::script_theme_changed(); }
    bump_host_sync_rev();
    count
}

/// Installs fonts into `ctx` with any active Font Pack and custom Icon Pack font overrides.
pub fn apply_fonts(ctx: &egui::Context) {
    let overrides = current_font_overrides();
    ti::install_with_overrides(ctx, &overrides);
}

/// Builds the current [`FontPackOverrides`] from active Font Pack + Icon Pack.
pub fn current_font_overrides() -> FontPackOverrides {
    let s = state().read().unwrap();
    let mut ov = FontPackOverrides::default();
    if let Some(fp) = &s.active_font_pack {
        ov.ui_regular = fp.ui_regular.clone();
        ov.ui_medium = fp.ui_medium.clone();
        ov.ui_bold = fp.ui_bold.clone();
        ov.code_regular = fp.code_regular.clone();
        ov.code_bold = fp.code_bold.clone();
    }
    if let Some(ip) = &s.active_icon_pack {
        ov.icon_outline_ttf = ip.font.outline_ttf.clone();
        ov.icon_filled_ttf = ip.font.filled_ttf.clone();
    }
    ov
}

/// Switches the active UI theme live and persists `addon_ui_theme`.
pub fn select_ui_theme(id: &str) -> bool {
    let mut s = state().write().unwrap();
    let Some(entry) = s
        .registry
        .find_ui_theme(id)
        .filter(|e| is_enabled_in(&s.enabled, &e.addon_id))
    else {
        return false;
    };
    let active_id = entry.theme.id.clone();
    s.active_ui_theme_id = active_id.clone();
    sync_active_state(&mut s, true);
    drop(s);
    rs::set_addon_ui_theme(&active_id);
    true
}

/// Switches the active Script Editor syntax theme live and persists `addon_script_theme`.
pub fn select_script_theme(id: &str) -> bool {
    let mut s = state().write().unwrap();
    let previous = s.active_script_theme_id.clone();
    if id == STUDIO_SETTINGS_SCRIPT_THEME_ID {
        s.active_script_theme_id = STUDIO_SETTINGS_SCRIPT_THEME_ID.to_string();
        sync_active_state(&mut s, false);
        drop(s);
        rs::set_addon_script_theme(STUDIO_SETTINGS_SCRIPT_THEME_ID);
        if previous != STUDIO_SETTINGS_SCRIPT_THEME_ID { crate::studio_settings::script_theme_changed(); }
        return true;
    }
    let Some(entry) = s
        .registry
        .find_script_theme(id)
        .filter(|e| is_enabled_in(&s.enabled, &e.addon_id))
    else {
        return false;
    };
    let active_id = entry.theme.id.clone();
    s.active_script_theme_id = active_id.clone();
    sync_active_state(&mut s, false);
    drop(s);
    rs::set_addon_script_theme(&active_id);
    if previous != active_id { crate::studio_settings::script_theme_changed(); }
    true
}

/// Switches the active Icon Pack live and persists `addon_icon_pack`.
pub fn select_icon_pack(id: &str) -> bool {
    let mut s = state().write().unwrap();
    if id == rs::DEFAULT_ICON_PACK {
        s.active_icon_pack_id = rs::DEFAULT_ICON_PACK.to_string();
        sync_active_state(&mut s, false);
        drop(s);
        rs::set_addon_icon_pack(rs::DEFAULT_ICON_PACK);
        return true;
    }
    let Some(entry) = s
        .registry
        .find_icon_pack(id)
        .filter(|e| is_enabled_in(&s.enabled, &e.addon_id))
    else {
        return false;
    };
    let active_id = entry.pack.id.clone();
    s.active_icon_pack_id = active_id.clone();
    sync_active_state(&mut s, false);
    drop(s);
    rs::set_addon_icon_pack(&active_id);
    true
}

/// Switches the active Font Pack live and persists `addon_font_pack`.
pub fn select_font_pack(id: &str) -> bool {
    let mut s = state().write().unwrap();
    if id == rs::DEFAULT_FONT_PACK {
        s.active_font_pack_id = rs::DEFAULT_FONT_PACK.to_string();
        sync_active_state(&mut s, false);
        drop(s);
        rs::set_addon_font_pack(rs::DEFAULT_FONT_PACK);
        return true;
    }
    let Some(entry) = s
        .registry
        .find_font_pack(id)
        .filter(|e| is_enabled_in(&s.enabled, &e.addon_id))
    else {
        return false;
    };
    let active_id = entry.pack.id.clone();
    s.active_font_pack_id = active_id.clone();
    sync_active_state(&mut s, false);
    drop(s);
    rs::set_addon_font_pack(&active_id);
    true
}

/// Switches the active Keymap Preset live and persists `addon_keymap`.
pub fn select_keymap(id: &str) -> bool {
    let mut s = state().write().unwrap();
    if id == rs::DEFAULT_KEYMAP {
        s.active_keymap_id = rs::DEFAULT_KEYMAP.to_string();
        sync_active_state(&mut s, false);
        drop(s);
        rs::set_addon_keymap(rs::DEFAULT_KEYMAP);
        return true;
    }
    let Some(entry) = s
        .registry
        .find_keymap(id)
        .filter(|e| is_enabled_in(&s.enabled, &e.addon_id))
    else {
        return false;
    };
    let active_id = entry.preset.id.clone();
    s.active_keymap_id = active_id.clone();
    sync_active_state(&mut s, false);
    drop(s);
    rs::set_addon_keymap(&active_id);
    true
}

/// Enables or disables an addon by ID, persisting to `rustudio-settings.json`
/// and cleanly falling back any active selections that belonged to it.
pub fn set_addon_enabled(addon_id: &str, enabled: bool) -> bool {
    if addon_id == DEFAULT_UI_THEME_ID && !enabled {
        return false;
    }
    let mut s = state().write().unwrap();
    let Some(addon) = s.registry.find_addon(addon_id) else {
        return false;
    };
    let default_enabled = addon.default_enabled;
    s.enabled.insert(addon_id.to_string(), enabled);
    let prev_ui = s.active_ui_theme_id.clone();
    let prev_script = s.active_script_theme_id.clone();
    let prev_icon = s.active_icon_pack_id.clone();
    let prev_font = s.active_font_pack_id.clone();
    let prev_km = s.active_keymap_id.clone();

    sync_active_state(&mut s, false);

    let new_ui = s.active_ui_theme_id.clone();
    let new_script = s.active_script_theme_id.clone();
    let new_icon = s.active_icon_pack_id.clone();
    let new_font = s.active_font_pack_id.clone();
    let new_km = s.active_keymap_id.clone();
    drop(s);

    rs::set_addon_enabled(addon_id, enabled, default_enabled);
    if new_ui != prev_ui {
        rs::set_addon_ui_theme(&new_ui);
    }
    if new_script != prev_script {
        rs::set_addon_script_theme(&new_script);
        crate::studio_settings::script_theme_changed();
    }
    if new_icon != prev_icon {
        rs::set_addon_icon_pack(&new_icon);
    }
    if new_font != prev_font {
        rs::set_addon_font_pack(&new_font);
    }
    if new_km != prev_km {
        rs::set_addon_keymap(&new_km);
    }
    bump_host_sync_rev();
    true
}

pub fn is_addon_enabled(addon_id: &str) -> bool {
    let s = state().read().unwrap();
    is_enabled_in(&s.enabled, addon_id)
}

pub fn active_ui_theme_id() -> String {
    state().read().unwrap().active_ui_theme_id.clone()
}

/// Returns a clone of the currently active [`UiTheme`] along with its source
/// and owning addon ID.
pub fn active_ui_theme_entry() -> (UiTheme, AddonSource, String) {
    let s = state().read().unwrap();
    let entry = s
        .registry
        .find_ui_theme(&s.active_ui_theme_id)
        .filter(|e| is_enabled_in(&s.enabled, &e.addon_id))
        .unwrap_or_else(|| s.registry.default_ui_theme());
    (entry.theme.clone(), entry.source.clone(), entry.addon_id.clone())
}

/// Looks up a registered UI theme by ID, returning `(theme, source, addon_id)`.
pub fn ui_theme_entry(id: &str) -> Option<(UiTheme, AddonSource, String)> {
    let s = state().read().unwrap();
    s.registry
        .find_ui_theme(id)
        .filter(|e| is_enabled_in(&s.enabled, &e.addon_id))
        .map(|e| (e.theme.clone(), e.source.clone(), e.addon_id.clone()))
}

/// Looks up a registered Script Syntax Theme by ID.
pub fn script_theme_by_id(id: &str) -> Option<ScriptTheme> {
    let s = state().read().unwrap();
    s.registry
        .find_script_theme(id)
        .filter(|e| is_enabled_in(&s.enabled, &e.addon_id))
        .map(|e| e.theme.clone())
}

/// Returns `(script_theme, base_preset_id)` seeded from the currently active
/// Script Syntax Theme, or the base dark/light script theme when Studio Settings
/// is active.
pub fn active_script_theme_seed(fallback_appearance: Appearance) -> (ScriptTheme, String) {
    let s = state().read().unwrap();
    if let Some(st) = &s.active_script_theme {
        (st.clone(), st.id.clone())
    } else {
        let base = match fallback_appearance {
            Appearance::Dark => ScriptTheme::base_dark(),
            Appearance::Light => ScriptTheme::base_light(),
        };
        (base, STUDIO_SETTINGS_SCRIPT_THEME_ID.to_string())
    }
}

pub(crate) fn active_chrome() -> rustudio_addons::chrome::Chrome {
    state().read().unwrap().active_chrome.clone()
}

/// Applies a draft [`UiTheme`] live to `rustudio_engine::theme` for instant
/// real-time preview without modifying persisted settings.
pub fn preview_ui_theme(draft: &UiTheme) {
    state().write().unwrap().active_chrome.clone_from(&draft.chrome);
    let palette = to_engine_palette(draft);
    theme::set_palette(&palette);
}

/// Applies a draft [`ScriptTheme`] live to the Script Editor without modifying
/// persisted settings.
pub fn preview_script_theme(draft: &ScriptTheme) {
    let mut s = state().write().unwrap();
    s.active_script_theme = Some(draft.clone());
}

/// Restores `rustudio_engine::theme` and the active Script Editor theme back
/// to the currently persisted selections (e.g. when discarding unsaved changes
/// in the Theme Customizer).
pub fn restore_active_ui_theme() {
    let mut s = state().write().unwrap();
    sync_active_state(&mut s, true);
}

// A customizer save rebuilds the package. Never replace a mixed bundle
// with just two TOML files, which would silently drop assets and commands.
fn can_update_theme(id: &str) -> bool {
    let s = state().read().unwrap();
    let Some(addon) = s.registry.find_addon(id) else { return false };
    let c = &addon.manifest.contributes;
    matches!(addon.source, AddonSource::UserDir(_) | AddonSource::Memory(_))
        && c.ui_themes.len() == 1 && c.script_themes.len() <= 1
        && c.font_packs.is_empty() && c.icon_packs.is_empty()
        && c.keymaps.is_empty() && c.snippets.is_empty() && c.visuals.is_empty()
        && addon.manifest.runtime.is_none()
}

/// Saves a customized [`UiTheme`] (and optional companion [`ScriptTheme`]) as
/// a real user theme addon (Desktop folder or Web `localStorage` package),
/// reloads the registry, and activates the saved theme(s).
///
/// When `overwrite_addon_id` is `Some(id)` (and not a built-in addon), updates
/// that existing user addon in place; otherwise allocates a fresh unique
/// `custom.<slug>` addon ID. Returns `(addon_id, theme_id)` on success.
pub fn save_custom_ui_theme(
    draft: &UiTheme,
    script_draft: Option<&ScriptTheme>,
    overwrite_addon_id: Option<&str>,
) -> Result<(String, String), String> {
    let display_name = draft.name.trim();
    if display_name.is_empty() {
        return Err("Theme name cannot be empty.".into());
    }

    let addon_id = match overwrite_addon_id {
        Some(existing) if !existing.is_empty() && !is_builtin_addon_id(existing) => {
            rustudio_addons::validate_addon_id(existing)?;
            if !can_update_theme(existing) {
                return Err("Save a copy to preserve the original add-on and its assets.".into());
            }
            existing.to_string()
        }
        _ => {
            let base = rustudio_addons::slugify_custom_theme_id(display_name);
            let s = state().read().unwrap();
            let mut candidate = base.clone();
            let mut n = 2u32;
            while is_builtin_addon_id(&candidate) || s.registry.find_addon(&candidate).is_some() {
                candidate = format!("{base}-{n}");
                n += 1;
            }
            candidate
        }
    };

    let mut saved = draft.clone();
    saved.id = addon_id.clone();
    saved.name = display_name.to_string();

    let saved_script = script_draft.map(|st| {
        let mut s = st.clone();
        s.id = addon_id.clone();
        s.name = display_name.to_string();
        s
    });

    let files = build_custom_theme_addon_files(&addon_id, &saved, saved_script.as_ref());

    #[cfg(not(target_arch = "wasm32"))]
    {
        let addons_dir = state().read().unwrap().registry.addons_dir().to_path_buf();
        install_files_to_dir(&addons_dir, &addon_id, &files)?;
    }
    #[cfg(target_arch = "wasm32")]
    {
        let mut s = state().write().unwrap();
        s.web_packages.retain(|pkg| {
            pkg.files
                .get("addon.toml")
                .and_then(|b| std::str::from_utf8(b).ok())
                .and_then(|src| AddonManifest::parse_toml(src).ok())
                .is_none_or(|m| m.id != addon_id)
        });
        s.web_packages.push(MemoryAddonPackage {
            label: format!("{addon_id}.rsaddon"),
            files,
        });
        save_web_packages(&s.web_packages);
    }

    reload();
    let _ = set_addon_enabled(&addon_id, true);
    if !select_ui_theme(&saved.id) {
        return Err(format!(
            "Saved theme files for {:?}, but could not activate theme (check addons diagnostics).",
            saved.name
        ));
    }
    if let Some(st) = &saved_script {
        let _ = select_script_theme(&st.id);
    }
    Ok((addon_id, saved.id))
}

fn build_custom_theme_addon_files(
    addon_id: &str,
    theme: &UiTheme,
    script_theme: Option<&ScriptTheme>,
) -> BTreeMap<String, Vec<u8>> {
    let escaped_name = theme
        .name
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let script_line = if script_theme.is_some() {
        "script_themes = [\"themes/script.toml\"]\n"
    } else {
        ""
    };
    let manifest_toml = format!(
        "schema = 1\n\
         id = \"{addon_id}\"\n\
         name = \"{escaped_name}\"\n\
         version = \"1.0.0\"\n\
         author = \"Custom\"\n\
         description = \"Custom theme created with the RusTudio Theme Customizer.\"\n\
         min_rustudio = \"0.8.0\"\n\
         platforms = [\"desktop\", \"web\"]\n\
         \n\
         [contributes]\n\
         ui_themes = [\"themes/ui.toml\"]\n\
         {script_line}"
    );
    let mut files = BTreeMap::new();
    files.insert("addon.toml".into(), manifest_toml.into_bytes());
    files.insert("themes/ui.toml".into(), theme.to_toml().into_bytes());
    if let Some(st) = script_theme {
        files.insert("themes/script.toml".into(), st.to_toml().into_bytes());
    }
    files
}

pub fn active_script_theme_id() -> String {
    state().read().unwrap().active_script_theme_id.clone()
}

/// Returns the active addon [`ScriptTheme`], or `None` when `"studio-settings"` is active.
pub fn active_script_theme() -> Option<ScriptTheme> {
    state().read().unwrap().active_script_theme.clone()
}

pub fn active_icon_pack_id() -> String {
    state().read().unwrap().active_icon_pack_id.clone()
}

pub fn active_font_pack_id() -> String {
    state().read().unwrap().active_font_pack_id.clone()
}

pub fn active_keymap_id() -> String {
    state().read().unwrap().active_keymap_id.clone()
}

/// Active addon keymap preset bindings (`action_id -> Vec<shortcut>`).
pub fn active_keymap_bindings() -> BTreeMap<String, Vec<String>> {
    state().read().unwrap().active_keymap_bindings.clone()
}

/// Active code snippets aggregated from all enabled addon snippet packs.
pub fn active_snippets() -> Vec<ActiveSnippet> {
    state().read().unwrap().active_snippets.clone()
}

/// Returns the active Icon Pack's runtime Studio icon source (if any).
pub fn active_studio_icon_source() -> Option<StudioIconSource> {
    if ti::icon_pack_rev() == 0 {
        return None;
    }
    state()
        .read()
        .unwrap()
        .active_icon_pack
        .as_ref()
        .and_then(|p| p.studio_source)
}

/// Command icons reuse the icon pack loader, including archive path checks,
/// in-memory packages and the texture revision bumped by pack changes.
pub(crate) fn paint_command_icon(
    p: &egui::Painter, r: egui::Rect, scope: &str, command: &str, tint: Color32,
) -> bool {
    let rev = ti::icon_pack_rev();
    if rev == 0 {
        return false;
    }
    let key = format!("{scope}.{command}");
    let (bytes, glyph, color) = {
        let s = state().read().unwrap();
        let Some(pack) = &s.active_icon_pack else { return false };
        let Some(ov) = pack.ui.get(&key) else { return false };
        let bytes = ov.image.as_ref().and_then(|path| pack.images.get(path)).cloned();
        (bytes, ov.glyph.clone(), ov.color.map(rgba_to_color32))
    };
    if bytes.is_some_and(|bytes| {
        ti::paint_cached_bitmap_tinted(p, r, "addon-command", rev, &key, &bytes, tint)
    }) {
        return true;
    }
    if let Some(glyph) = glyph.filter(|g| ti::glyph(g).is_some()) {
        let ink = color.unwrap_or_else(theme::text).gamma_multiply(tint.a() as f32 / 255.);
        ti::paint(p, r, &glyph, ink);
        return true;
    }
    false
}

/// Paint an available native icon for the active Studio pack, otherwise let
/// the caller supply its theme or plugin fallback.
pub fn paint_studio_ribbon_icon(
    p: &egui::Painter,
    r: egui::Rect,
    action: &str,
    tint: Color32,
) -> bool {
    if paint_command_icon(p, r, "ribbon", action, tint) {
        return true;
    }
    if active_studio_icon_source() != Some(StudioIconSource::Modern) {
        return false;
    }
    let dark = theme::is_dark();
    let Some(bytes) = studio_icons::resolve_modern_ribbon_icon(action, dark) else {
        return false;
    };
    let rev = ti::icon_pack_rev();
    let key = format!("studio-ribbon:{}:{action}", if dark { "dark" } else { "light" });
    ti::paint_cached_bitmap_tinted(p, r, "addon-studio-ribbon", rev, &key, &bytes, tint)
}

/// Paints a Script Editor autocomplete kind icon using the player's active Icon
/// Pack: local Studio artwork when a Studio icon pack is active, otherwise
/// `ti::paint` (which honors custom Icon Pack glyph/bitmap/font overlays and
/// falls back to RusTudio's bundled Tabler icon set).
pub fn paint_autocomplete_icon(
    p: &egui::Painter,
    r: egui::Rect,
    studio_stem: &str,
    tabler_name: &str,
    color: Color32,
    light_bg_unselected: bool,
) {
    if matches!(
        active_studio_icon_source(),
        Some(StudioIconSource::Modern | StudioIconSource::Classic)
    ) {
        let rev = ti::icon_pack_rev();
        if light_bg_unselected {
            if let Some(bytes) = studio_icons::resolve_studio_autocomplete_icon(studio_stem, false) {
                let key = format!("studio-ac:light:{studio_stem}");
                if ti::paint_cached_bitmap(p, r, "addon-studio-ac", rev, &key, &bytes) {
                    return;
                }
            }
        }
        if let Some(bytes) = studio_icons::resolve_studio_autocomplete_icon(studio_stem, true) {
            let key = format!("studio-ac:dark:{studio_stem}");
            if ti::paint_cached_bitmap_tinted(p, r, "addon-studio-ac", rev, &key, &bytes, color) {
                return;
            }
        }
    }
    ti::paint(p, r, tabler_name, color);
}

/// Resolves an Explorer class icon override from the active Icon Pack (explicit
/// exact class name first, then explicit base-family inheritance via `doc::is_a`,
/// then optional runtime `studio_source` such as Modern or Classic Studio icons).
pub fn resolve_class_icon(class: &str) -> Option<ClassIconOverride> {
    resolve_instance_icon(class, false)
}

pub(crate) fn resolve_instance_icon(class: &str, tinted: bool) -> Option<ClassIconOverride> {
    let rev = ti::icon_pack_rev();
    if rev == 0 {
        return None;
    }
    let (explicit, studio_source) = {
        let s = state().read().unwrap();
        let pack = s.active_icon_pack.as_ref()?;
        let matched = if let Some(ov) = pack.classes.get(class) {
            Some((class.to_string(), ov.clone()))
        } else {
            // Check inherited base-class overrides (deterministic order: longest base name wins).
            let mut best: Option<(&str, &rustudio_addons::IconOverride)> = None;
            for (base, ov) in &pack.classes {
                if base != class && rustudio_core::doc::is_a(class, base) {
                    let take = best.map_or(true, |(prev, _)| {
                        base.len() > prev.len()
                            || (base.len() == prev.len() && base.as_str() < prev)
                    });
                    if take {
                        best = Some((base.as_str(), ov));
                    }
                }
            }
            best.map(|(k, v)| (k.to_string(), v.clone()))
        };
        let explicit = matched.map(|(matched_key, ov)| {
            if let Some(img_rel) = &ov.image {
                if let Some(bytes) = pack.images.get(img_rel) {
                    return ClassIconOverride::Bitmap {
                        rev,
                        key: format!("{matched_key}:{img_rel}"),
                        bytes: bytes.clone(),
                    };
                }
            }
            ClassIconOverride::Glyph {
                glyph: ov.glyph,
                color: ov.color.map(rgba_to_color32),
            }
        });
        (explicit, pack.studio_source)
    };

    if explicit.is_some() {
        return explicit;
    }

    match studio_source? {
        StudioIconSource::Modern => {
            let dark = theme::is_dark();
            // Studio uses separate theme-specific CustomFolder artwork for
            // non-gray tints. Keep explicit pack overrides and older installs.
            let (class, bytes) = (tinted && class == "Folder")
                .then(|| studio_icons::resolve_modern_class_icon("CustomFolder", dark))
                .flatten()
                .map(|bytes| ("CustomFolder", bytes))
                .or_else(|| studio_icons::resolve_modern_class_icon(class, dark).map(|bytes| (class, bytes)))?;
            Some(ClassIconOverride::Bitmap {
                rev,
                key: format!("studio-modern:{}:{class}", if dark { "dark" } else { "light" }),
                bytes,
            })
        }
        StudioIconSource::Classic => {
            let (bytes, index) = studio_icons::resolve_classic_class_icon(class)?;
            Some(ClassIconOverride::AtlasCell {
                rev,
                key: "studio-classic:ClassImages.PNG".into(),
                bytes,
                index,
            })
        }
    }
}

/// Preview swatch metadata for a UI theme (used by the Setup Screen).
#[derive(Clone, Debug)]
pub struct UiThemeSwatch {
    pub id: String,
    pub name: String,
    pub appearance: Appearance,
    pub bg: Color32,
    pub panel: Color32,
    pub accent: Color32,
    pub text: Color32,
}

/// Lists preview swatches for all enabled UI themes.
pub fn ui_theme_swatches() -> Vec<UiThemeSwatch> {
    let s = state().read().unwrap();
    s.registry
        .ui_themes()
        .iter()
        .filter(|t| is_enabled_in(&s.enabled, &t.addon_id))
        .map(|t| UiThemeSwatch {
            id: t.theme.id.clone(),
            name: t.theme.name.clone(),
            appearance: t.theme.appearance,
            bg: rgba_to_color32(t.theme.bg),
            panel: rgba_to_color32(t.theme.panel),
            accent: rgba_to_color32(t.theme.accent),
            text: rgba_to_color32(t.theme.text),
        })
        .collect()
}

/// Lists `(theme_id, display_name, appearance)` for all enabled UI themes.
pub fn ui_theme_choices() -> Vec<(String, String, Appearance)> {
    let s = state().read().unwrap();
    s.registry
        .ui_themes()
        .iter()
        .filter(|t| is_enabled_in(&s.enabled, &t.addon_id))
        .map(|t| (t.theme.id.clone(), t.theme.name.clone(), t.theme.appearance))
        .collect()
}

/// Lists `(id, display_name)` for all enabled Script Syntax Themes (prefixed by Studio Settings).
pub fn script_theme_choices() -> Vec<(String, String)> {
    let s = state().read().unwrap();
    let mut out = vec![(
        STUDIO_SETTINGS_SCRIPT_THEME_ID.to_string(),
        "Studio Settings (Default)".to_string(),
    )];
    for t in s.registry.script_themes() {
        if is_enabled_in(&s.enabled, &t.addon_id) {
            out.push((
                t.theme.id.clone(),
                format!("{} ({})", t.theme.name, t.theme.appearance.label()),
            ));
        }
    }
    out
}

/// Lists `(id, display_name)` for all enabled Icon Packs (prefixed by Default).
pub fn icon_pack_choices() -> Vec<(String, String)> {
    let s = state().read().unwrap();
    let mut out = vec![(
        rs::DEFAULT_ICON_PACK.to_string(),
        "Default (Tabler)".to_string(),
    )];
    for p in s.registry.icon_packs() {
        if is_enabled_in(&s.enabled, &p.addon_id) {
            out.push((p.pack.id.clone(), p.pack.name.clone()));
        }
    }
    out
}

/// Lists `(id, display_name)` for all enabled Font Packs (prefixed by Default).
pub fn font_pack_choices() -> Vec<(String, String)> {
    let s = state().read().unwrap();
    let mut out = vec![(
        rs::DEFAULT_FONT_PACK.to_string(),
        "Default (Builder Sans / Mono)".to_string(),
    )];
    for p in s.registry.font_packs() {
        if is_enabled_in(&s.enabled, &p.addon_id) {
            out.push((p.pack.id.clone(), p.pack.name.clone()));
        }
    }
    out
}

/// Lists `(id, display_name)` for all enabled Keymap Presets (prefixed by Default).
pub fn keymap_choices() -> Vec<(String, String)> {
    let s = state().read().unwrap();
    let mut out = vec![(
        rs::DEFAULT_KEYMAP.to_string(),
        "Default (RusTudio)".to_string(),
    )];
    for k in s.registry.keymaps() {
        if is_enabled_in(&s.enabled, &k.addon_id) {
            out.push((k.preset.id.clone(), k.preset.name.clone()));
        }
    }
    out
}

/// Optional per-`StudioStyleGuideColor` override provided by the active UI theme.
pub fn studio_style_guide_override(color_name: &str, modifier: usize) -> Option<[f32; 3]> {
    let s = state().read().unwrap();
    s.active_style_guide
        .get(color_name)
        .map(|row| row[modifier.min(4)])
}

/// Snapshot of registry state cloned for lock-free UI rendering.
#[derive(Clone, Debug)]
pub struct AddonsSnapshot {
    pub addons: Vec<LoadedAddon>,
    pub enabled: BTreeMap<String, bool>,
    pub ui_themes: Vec<RegisteredUiTheme>,
    pub script_themes: Vec<RegisteredScriptTheme>,
    pub icon_packs: Vec<RegisteredIconPack>,
    pub font_packs: Vec<RegisteredFontPack>,
    pub keymaps: Vec<RegisteredKeymap>,
    pub snippet_packs: Vec<RegisteredSnippetPack>,
    pub diagnostics: Vec<Diagnostic>,
    pub active_ui_theme_id: String,
    pub active_script_theme_id: String,
    pub active_icon_pack_id: String,
    pub active_font_pack_id: String,
    pub active_keymap_id: String,
    pub addons_dir: PathBuf,
    pub user_dir_scanned: bool,
    pub no_addons: bool,
}

pub fn snapshot() -> AddonsSnapshot {
    let s = state().read().unwrap();
    AddonsSnapshot {
        addons: s.registry.addons().to_vec(),
        enabled: s.enabled.clone(),
        ui_themes: s.registry.ui_themes().to_vec(),
        script_themes: s.registry.script_themes().to_vec(),
        icon_packs: s.registry.icon_packs().to_vec(),
        font_packs: s.registry.font_packs().to_vec(),
        keymaps: s.registry.keymaps().to_vec(),
        snippet_packs: s.registry.snippet_packs().to_vec(),
        diagnostics: s.registry.diagnostics().to_vec(),
        active_ui_theme_id: s.active_ui_theme_id.clone(),
        active_script_theme_id: s.active_script_theme_id.clone(),
        active_icon_pack_id: s.active_icon_pack_id.clone(),
        active_font_pack_id: s.active_font_pack_id.clone(),
        active_keymap_id: s.active_keymap_id.clone(),
        addons_dir: s.registry.addons_dir().to_path_buf(),
        user_dir_scanned: s.registry.user_dir_scanned(),
        no_addons: s.config.no_addons,
    }
}

/// Creates `<data>/rustudio/addons/` if missing and opens it in the OS file manager.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_addons_folder() -> Result<PathBuf, String> {
    let dir = state().read().unwrap().registry.addons_dir().to_path_buf();
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    if std::env::var_os("RUSTUDIO_NO_OPEN").is_none() {
        rustudio_core::platform::open_path(&dir)
            .map_err(|e| format!("could not open {}: {e}", dir.display()))?;
    }
    Ok(dir)
}

/// Imports a `.rsaddon` / `.zip` archive from raw bytes (works on both Desktop and Web).
/// Returns the imported addon's display name on success.
pub fn import_rsaddon_bytes(file_name: &str, bytes: &[u8]) -> Result<String, String> {
    let files = extract_rsaddon_zip(bytes)?;
    let manifest_bytes = files
        .get("addon.toml")
        .ok_or_else(|| format!("{file_name}: archive is missing addon.toml"))?;
    let manifest_src = std::str::from_utf8(manifest_bytes)
        .map_err(|e| format!("{file_name}: addon.toml is not UTF-8: {e}"))?;
    let manifest = AddonManifest::parse_toml(manifest_src)?;

    if is_builtin_addon_id(&manifest.id) {
        return Err(format!(
            "addon id {:?} conflicts with a built-in RusTudio addon",
            manifest.id
        ));
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let addons_dir = state().read().unwrap().registry.addons_dir().to_path_buf();
        install_files_to_dir(&addons_dir, &manifest.id, &files)?;
        reload();
        Ok(format!("{} ({})", manifest.name, manifest.id))
    }
    #[cfg(target_arch = "wasm32")]
    {
        {
            let mut s = state().write().unwrap();
            // Replace any prior imported package with the same addon id.
            s.web_packages.retain(|pkg| {
                pkg.files
                    .get("addon.toml")
                    .and_then(|b| std::str::from_utf8(b).ok())
                    .and_then(|src| AddonManifest::parse_toml(src).ok())
                    .is_none_or(|m| m.id != manifest.id)
            });
            s.web_packages.push(MemoryAddonPackage {
                label: file_name.to_string(),
                files,
            });
            save_web_packages(&s.web_packages);
        }
        reload();
        Ok(format!("{} ({})", manifest.name, manifest.id))
    }
}

/// Imports an addon folder or `.rsaddon`/`.zip` file on Desktop into `<addons_dir>/<id>/`.
#[cfg(not(target_arch = "wasm32"))]
pub fn import_addon_from_path(path: &Path) -> Result<String, String> {
    if path.is_file() {
        let bytes = std::fs::read(path)
            .map_err(|e| format!("could not read {}: {e}", path.display()))?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("addon.rsaddon");
        return import_rsaddon_bytes(name, &bytes);
    }
    if !path.is_dir() {
        return Err(format!("{} is neither a folder nor an archive", path.display()));
    }
    let manifest_path = path.join("addon.toml");
    let manifest_src = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("could not read {}: {e}", manifest_path.display()))?;
    let manifest = AddonManifest::parse_toml(&manifest_src)?;
    if is_builtin_addon_id(&manifest.id) {
        return Err(format!(
            "addon id {:?} conflicts with a built-in RusTudio addon",
            manifest.id
        ));
    }

    let addons_dir = state().read().unwrap().registry.addons_dir().to_path_buf();
    let dest = addons_dir.join(&manifest.id);

    // If the user picked a folder already located at dest, just reload it.
    let same_dir = std::fs::canonicalize(path)
        .ok()
        .zip(std::fs::canonicalize(&dest).ok())
        .is_some_and(|(a, b)| a == b);
    if !same_dir {
        let mut files = BTreeMap::new();
        collect_dir_files(path, path, &mut files)?;
        install_files_to_dir(&addons_dir, &manifest.id, &files)?;
    }

    reload();
    Ok(format!("{} ({})", manifest.name, manifest.id))
}

/// Uninstalls a user-installed addon (Desktop folder or Web imported package).
pub fn uninstall_addon(addon_id: &str) -> Result<(), String> {
    if is_builtin_addon_id(addon_id) {
        return Err("built-in addons cannot be uninstalled".into());
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let (addons_dir, user_path) = {
            let s = state().read().unwrap();
            let Some(addon) = s.registry.find_addon(addon_id) else {
                return Err(format!("addon {addon_id:?} is not installed"));
            };
            let AddonSource::UserDir(path) = &addon.source else {
                return Err("only user-installed addons can be uninstalled".into());
            };
            (s.registry.addons_dir().to_path_buf(), path.clone())
        };
        let canon_root = std::fs::canonicalize(&addons_dir)
            .map_err(|e| format!("could not resolve addons folder: {e}"))?;
        let canon_target = std::fs::canonicalize(&user_path)
            .map_err(|e| format!("could not resolve addon folder: {e}"))?;
        if !canon_target.starts_with(&canon_root) || canon_target == canon_root {
            return Err("refusing to remove path outside addons directory".into());
        }
        std::fs::remove_dir_all(&canon_target)
            .map_err(|e| format!("could not remove {}: {e}", canon_target.display()))?;
        reload();
        Ok(())
    }

    #[cfg(target_arch = "wasm32")]
    {
        let removed = {
            let mut s = state().write().unwrap();
            let before = s.web_packages.len();
            s.web_packages.retain(|pkg| {
                pkg.files
                    .get("addon.toml")
                    .and_then(|b| std::str::from_utf8(b).ok())
                    .and_then(|src| AddonManifest::parse_toml(src).ok())
                    .is_none_or(|m| m.id != addon_id)
            });
            let changed = s.web_packages.len() != before;
            if changed {
                save_web_packages(&s.web_packages);
            }
            changed
        };
        if !removed {
            return Err(format!("addon {addon_id:?} is not an imported user addon"));
        }
        reload();
        Ok(())
    }
}

fn is_builtin_addon_id(id: &str) -> bool {
    rustudio_addons::BUILTIN_ADDONS.iter().any(|b| {
        AddonManifest::parse_toml(b.manifest_toml)
            .is_ok_and(|m| m.id == id)
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn install_files_to_dir(
    addons_dir: &Path,
    addon_id: &str,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
    std::fs::create_dir_all(addons_dir)
        .map_err(|e| format!("could not create {}: {e}", addons_dir.display()))?;
    let dest = addons_dir.join(addon_id);
    if dest.exists() {
        std::fs::remove_dir_all(&dest)
            .map_err(|e| format!("could not replace {}: {e}", dest.display()))?;
    }
    std::fs::create_dir_all(&dest)
        .map_err(|e| format!("could not create {}: {e}", dest.display()))?;
    for (rel, bytes) in files {
        validate_relative_path("install", rel)?;
        let out_path = dest.join(rel);
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
        }
        std::fs::write(&out_path, bytes)
            .map_err(|e| format!("could not write {}: {e}", out_path.display()))?;
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn collect_dir_files(
    root: &Path,
    cur: &Path,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
    let entries = std::fs::read_dir(cur)
        .map_err(|e| format!("could not read {}: {e}", cur.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("directory read error: {e}"))?;
        let path = entry.path();
        if path.file_name().and_then(|s| s.to_str()) == Some(".git") {
            continue;
        }
        if path.is_dir() {
            collect_dir_files(root, &path, out)?;
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| format!("path strip error: {e}"))?
                .to_string_lossy()
                .replace('\\', "/");
            validate_relative_path("folder", &rel)?;
            let bytes = std::fs::read(&path)
                .map_err(|e| format!("could not read {}: {e}", path.display()))?;
            out.insert(rel, bytes);
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ Web persistence

#[cfg(target_arch = "wasm32")]
const WEB_PACKAGES_STORAGE_KEY: &str = "rustudio.addons.packages.v1";

#[cfg(target_arch = "wasm32")]
#[derive(serde::Serialize, serde::Deserialize)]
struct StoredWebPackage {
    label: String,
    files: BTreeMap<String, String>,
}

#[cfg(target_arch = "wasm32")]
fn load_web_packages() -> Vec<MemoryAddonPackage> {
    let Some(raw) = web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|st| st.get_item(WEB_PACKAGES_STORAGE_KEY).ok().flatten())
    else {
        return Vec::new();
    };
    let Ok(stored) = serde_json::from_str::<Vec<StoredWebPackage>>(&raw) else {
        return Vec::new();
    };
    stored
        .into_iter()
        .map(|p| MemoryAddonPackage {
            label: p.label,
            files: p
                .files
                .into_iter()
                .filter_map(|(k, b64)| base64_decode(&b64).map(|bytes| (k, bytes)))
                .collect(),
        })
        .collect()
}

#[cfg(target_arch = "wasm32")]
fn save_web_packages(pkgs: &[MemoryAddonPackage]) {
    let Some(st) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) else {
        return;
    };
    if pkgs.is_empty() {
        let _ = st.remove_item(WEB_PACKAGES_STORAGE_KEY);
        return;
    }
    let stored: Vec<StoredWebPackage> = pkgs
        .iter()
        .map(|p| StoredWebPackage {
            label: p.label.clone(),
            files: p
                .files
                .iter()
                .map(|(k, v)| (k.clone(), base64_encode(v)))
                .collect(),
        })
        .collect();
    if let Ok(json) = serde_json::to_string(&stored) {
        let _ = st.set_item(WEB_PACKAGES_STORAGE_KEY, &json);
    }
}

#[cfg(target_arch = "wasm32")]
fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
    }
    out
}

#[cfg(target_arch = "wasm32")]
fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let raw: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if raw.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(raw.len() / 4 * 3);
    for chunk in raw.chunks_exact(4) {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        let pad1 = chunk[2] == b'=';
        let pad2 = chunk[3] == b'=';
        let c = if pad1 { 0 } else { val(chunk[2])? };
        let d = if pad2 { 0 } else { val(chunk[3])? };
        let n = (a << 18) | (b << 12) | (c << 6) | d;
        out.push(((n >> 16) & 0xff) as u8);
        if !pad1 {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if !pad2 {
            out.push((n & 0xff) as u8);
        }
    }
    Some(out)
}

// ------------------------------------------------------------------ conversions

#[inline]
pub fn rgba_to_color32(c: Rgba) -> Color32 {
    let [r, g, b, a] = c.to_array();
    if a == 255 {
        Color32::from_rgb(r, g, b)
    } else {
        Color32::from_rgba_unmultiplied(r, g, b, a)
    }
}

fn to_engine_icon_overlay(pack: &IconPack) -> IconPackOverlay {
    let mut ui_glyphs = HashMap::new();
    let mut ui_images = HashMap::new();
    for (name, ov) in &pack.ui {
        if let Some(img_rel) = &ov.image {
            if let Some(bytes) = pack.images.get(img_rel) {
                ui_images.insert(name.clone(), bytes.clone());
            }
        }
        if ov.glyph.is_some() || ov.color.is_some() {
            ui_glyphs.insert(
                name.clone(),
                (ov.glyph.clone(), ov.color.map(rgba_to_color32)),
            );
        }
    }
    IconPackOverlay {
        outline_codepoints: pack.font.outline_codepoints.clone(),
        filled_codepoints: pack.font.filled_codepoints.clone(),
        ui_glyphs,
        ui_images,
    }
}

/// Converts a declarative [`UiTheme`] into the engine's lock-free [`UiThemePalette`].
pub fn to_engine_palette(t: &UiTheme) -> UiThemePalette {
    UiThemePalette {
        appearance: match t.appearance {
            Appearance::Dark => EngineAppearance::Dark,
            Appearance::Light => EngineAppearance::Light,
        },
        bg: rgba_to_color32(t.bg),
        panel: rgba_to_color32(t.panel),
        panel_alt: rgba_to_color32(t.panel_alt),
        panel_dark: rgba_to_color32(t.panel_dark),
        menu_bar: rgba_to_color32(t.menu_bar),
        active_tab: rgba_to_color32(t.active_tab),
        divider: rgba_to_color32(t.divider),
        text: rgba_to_color32(t.text),
        text_dim: rgba_to_color32(t.text_dim),
        accent: rgba_to_color32(t.accent),
        select: rgba_to_color32(t.select),
        select_bg: rgba_to_color32(t.select_bg),
        hover_bg: rgba_to_color32(t.hover_bg),
        hover_3d: rgba_to_color32(t.hover_3d),
        faint_bg: rgba_to_color32(t.faint_bg),
        info: rgba_to_color32(t.info),
        warn: rgba_to_color32(t.warn),
        error: rgba_to_color32(t.error),
        success: rgba_to_color32(t.success),
        selection_text: rgba_to_color32(t.selection_text),
        on_accent: rgba_to_color32(t.on_accent),
        device_bar_bg: rgba_to_color32(t.device_bar_bg),
        device_pill_bg: rgba_to_color32(t.device_pill_bg),
        device_pill_open_bg: rgba_to_color32(t.device_pill_open_bg),
        device_frame_body: rgba_to_color32(t.device_frame_body),
        device_frame_body_grey: rgba_to_color32(t.device_frame_body_grey),
        device_side_button: rgba_to_color32(t.device_side_button),
        device_bezel_feature: rgba_to_color32(t.device_bezel_feature),
        device_chip_bg: rgba_to_color32(t.device_chip_bg),
        toast_bg: rgba_to_color32(t.toast_bg),
        toast_text: rgba_to_color32(t.toast_text),
        toast_action: rgba_to_color32(t.toast_action),
        toast_border: rgba_to_color32(t.toast_border),
        corner_radius_window: t.corner_radius_window,
        corner_radius_widget: t.corner_radius_widget,
        item_spacing: t.item_spacing,
        button_padding: t.button_padding,
        tab_bar_height: t.tab_bar_height,
        dock_separator_width: t.dock_separator_width,
    }
}

fn convert_style_guide(src: &HashMap<String, [Rgba; 5]>) -> HashMap<String, [[f32; 3]; 5]> {
    src.iter()
        .map(|(k, row)| (k.clone(), row.map(Rgba::to_rgb_f32)))
        .collect()
}

fn log_diagnostics(reg: &AddonRegistry) {
    for d in reg.diagnostics() {
        match d.level {
            DiagnosticLevel::Warning => log::warn!("addons [{}]: {}", d.source, d.message),
            DiagnosticLevel::Error => log::error!("addons [{}]: {}", d.source, d.message),
        }
    }
}

pub(crate) fn source_detail(source: &AddonSource) -> String {
    match source {
        AddonSource::BuiltIn => "Built-in".into(),
        AddonSource::UserDir(p) => p.display().to_string(),
        AddonSource::CliDir(p) => format!("--addon {}", p.display()),
        AddonSource::Memory(label) => format!("Imported ({label})"),
    }
}

#[cfg(test)]
pub(crate) static THEME_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_theme_protects_artwork_and_commands_follow_the_pack() {
        let _guard = THEME_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut config = DiscoveryConfig::builtins_only();
        config.no_addons = false;
        config.memory_packages.push(rustudio_addons::MemoryAddonPackage {
            label: "sample.rsaddon".into(),
            files: BTreeMap::from([
                ("addon.toml".into(), br#"schema = 1
id = "test.dawn"
version = "1.0.0"
name = "Dawn"
[contributes]
ui_themes = ["ui.toml"]
icon_packs = ["icons.toml"]
"#.to_vec()),
                ("ui.toml".into(), b"appearance = 'light'\n[chrome.surfaces.ribbon]\ncolors=['#fed38f', '#81c9bd']".to_vec()),
                ("icons.toml".into(), br#"[ui]
"ribbon.tool_move" = { image = "move.png" }
"menu.new" = { image = "broken.png", glyph = "file-plus" }
"strip.missing" = { image = "broken.png" }
"#.to_vec()),
                ("move.png".into(), include_bytes!("../../assets/icons/rustudio-16.png").to_vec()),
                ("broken.png".into(), Vec::new()),
            ]),
        });
        init(config);
        assert!(select_ui_theme("test.dawn"));
        assert!(select_icon_pack("test.dawn"));
        assert!(!can_update_theme("test.dawn"));
        assert!(save_custom_ui_theme(&UiTheme::base_light(), None, Some("test.dawn")).is_err());
        assert!(active_chrome().surfaces.contains_key(&rustudio_addons::chrome::Role::Ribbon));
        let ctx = egui::Context::default();
        apply_fonts(&ctx);
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let paint = |scope, key| paint_command_icon(ui.painter(),
                egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(24.)),
                scope, key, Color32::WHITE);
            assert!(paint("ribbon", "tool_move"));
            assert!(!paint("menu", "tool_move"));
            assert!(paint("menu", "new"));
            assert!(!paint("strip", "missing"));
            assert!(select_icon_pack(rs::DEFAULT_ICON_PACK));
            assert!(!paint("ribbon", "tool_move"));
        });
        out.textures_delta.clear();
        assert!(select_ui_theme(DEFAULT_UI_THEME_ID));
        assert_eq!(active_chrome(), Default::default());
        init(DiscoveryConfig::builtins_only());
    }

    #[test]
    fn studio_dark_addon_matches_engine_default_palette_exactly() {
        let reg = AddonRegistry::discover(&DiscoveryConfig::builtins_only());
        let dark = reg.find_ui_theme(DEFAULT_UI_THEME_ID).unwrap();
        assert_eq!(
            to_engine_palette(&dark.theme),
            UiThemePalette::studio_dark(),
            "built-in Studio Dark must match engine default palette bit-for-bit"
        );
    }

    #[test]
    fn select_ui_theme_switches_and_restores_live() {
        let _guard = THEME_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let rev0 = theme::rev();
        assert!(select_ui_theme(rustudio_addons::STUDIO_LIGHT_THEME_ID));
        assert!(theme::rev() > rev0);
        assert_eq!(theme::appearance(), EngineAppearance::Light);
        assert_eq!(active_ui_theme_id(), rustudio_addons::STUDIO_LIGHT_THEME_ID);
        #[cfg(not(target_arch = "wasm32"))]
        assert_eq!(crate::plugin_host::api::theme::theme_name(), "Light");

        assert!(!select_ui_theme("nonexistent.theme"));

        assert!(select_ui_theme(DEFAULT_UI_THEME_ID));
        assert_eq!(theme::appearance(), EngineAppearance::Dark);
        assert_eq!(theme::palette(), UiThemePalette::studio_dark());
        #[cfg(not(target_arch = "wasm32"))]
        assert_eq!(crate::plugin_host::api::theme::theme_name(), "Dark");
    }

    #[test]
    fn script_theme_keymap_and_addon_toggle_persistence_work_and_fallback() {
        let _guard = THEME_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        init(DiscoveryConfig::builtins_only());

        // Default script theme is studio-settings (None override).
        assert_eq!(active_script_theme_id(), STUDIO_SETTINGS_SCRIPT_THEME_ID);
        assert!(active_script_theme().is_none());

        // Switching to built-in Studio Light script theme works.
        assert!(select_script_theme(rustudio_addons::STUDIO_LIGHT_THEME_ID));
        assert!(active_script_theme().is_some());
        assert_eq!(
            active_script_theme().unwrap().appearance,
            Appearance::Light
        );

        // Disabling the addon owning the active script theme falls back to studio-settings.
        assert!(set_addon_enabled(rustudio_addons::STUDIO_LIGHT_THEME_ID, false));
        assert_eq!(active_script_theme_id(), STUDIO_SETTINGS_SCRIPT_THEME_ID);
        assert!(active_script_theme().is_none());
        assert!(set_addon_enabled(rustudio_addons::STUDIO_LIGHT_THEME_ID, true));

        // Core Studio Dark cannot be disabled.
        assert!(!set_addon_enabled(DEFAULT_UI_THEME_ID, false));

        // Luau snippets start disabled by default and populate active_snippets when enabled.
        assert!(active_snippets().is_empty());
        assert!(set_addon_enabled(rustudio_addons::LUAU_SNIPPETS_ADDON_ID, true));
        assert!(active_snippets().iter().any(|s| s.prefix == "lfn"));
        // Reload preserves toggle state.
        reload();
        assert!(active_snippets().iter().any(|s| s.prefix == "lfn"));
        assert!(set_addon_enabled(rustudio_addons::LUAU_SNIPPETS_ADDON_ID, false));
        assert!(active_snippets().is_empty());

        // Keymap preset bumps keymap_rev and exposes bindings.
        let km_rev0 = keymap_rev();
        assert!(select_keymap(rustudio_addons::VSCODE_KEYMAP_ADDON_ID));
        assert!(keymap_rev() > km_rev0);
        assert!(!active_keymap_bindings().is_empty());
        assert!(select_keymap(rs::DEFAULT_KEYMAP));
        assert!(active_keymap_bindings().is_empty());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn import_folder_icon_pack_and_uninstall_roundtrip() {
        let _guard = THEME_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!(
            "rustudio-addons-mod-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let addons_dir = root.join("installed");
        let src_dir = root.join("src-pack");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(
            src_dir.join("addon.toml"),
            r#"schema = 1
id = "test.iconpack"
name = "Test Icon Pack"
version = "1.0.0"

[contributes]
icon_packs = ["icons.toml"]
"#,
        )
        .unwrap();
        std::fs::write(
            src_dir.join("icons.toml"),
            r##"[classes]
Script = { glyph = "code", color = "#a6e3a1" }
"##,
        )
        .unwrap();

        init(DiscoveryConfig {
            interactive: true,
            deterministic: false,
            no_addons: false,
            with_addons: true,
            extra_dirs: Vec::new(),
            user_dir: Some(addons_dir.clone()),
            memory_packages: Vec::new(),
        });

        let imported = import_addon_from_path(&src_dir).expect("import should succeed");
        assert!(imported.contains("Test Icon Pack"));
        assert!(select_icon_pack("test.iconpack"));
        match resolve_class_icon("Script") {
            Some(ClassIconOverride::Glyph { glyph, color }) => {
                assert_eq!(glyph.as_deref(), Some("code"));
                assert_eq!(color, Some(Color32::from_rgb(0xa6, 0xe3, 0xa1)));
            }
            other => panic!("expected Glyph override, got {other:?}"),
        }

        uninstall_addon("test.iconpack").expect("uninstall should succeed");
        assert_eq!(active_icon_pack_id(), rs::DEFAULT_ICON_PACK);
        assert!(resolve_class_icon("Script").is_none());

        // Restore builtins-only state for other tests.
        init(DiscoveryConfig::builtins_only());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn enhanced_forcefield_addon_toggles_renderer_style_live() {
        let _guard = THEME_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        init(DiscoveryConfig::builtins_only());
        // Ensure clean baseline even if user settings had an override on disk.
        let _ = set_addon_enabled(rustudio_addons::ENHANCED_FORCEFIELD_ADDON_ID, false);

        assert!(!is_addon_enabled(
            rustudio_addons::ENHANCED_FORCEFIELD_ADDON_ID
        ));
        assert_eq!(forcefield::style(), ForceFieldStyle::Studio);

        // Enabling Enhanced ForceField flips renderer style immediately.
        assert!(set_addon_enabled(
            rustudio_addons::ENHANCED_FORCEFIELD_ADDON_ID,
            true
        ));
        assert_eq!(forcefield::style(), ForceFieldStyle::Enhanced);

        // Reload preserves the enabled state and Enhanced style.
        reload();
        assert_eq!(forcefield::style(), ForceFieldStyle::Enhanced);

        // Disabling reverts immediately to Roblox Studio's ForceField.
        assert!(set_addon_enabled(
            rustudio_addons::ENHANCED_FORCEFIELD_ADDON_ID,
            false
        ));
        assert_eq!(forcefield::style(), ForceFieldStyle::Studio);

        // User/imported addon overriding style to "studio" takes precedence over built-in "enhanced".
        let mut files = BTreeMap::new();
        files.insert(
            "addon.toml".into(),
            br#"schema = 1
id = "test.force-studio-ff"
name = "Force Studio ForceField"
version = "1.0.0"

[contributes.visuals]
forcefield_style = "studio"
"#
            .to_vec(),
        );
        init(DiscoveryConfig {
            interactive: false,
            deterministic: true,
            no_addons: false,
            with_addons: false,
            extra_dirs: Vec::new(),
            user_dir: None,
            memory_packages: vec![rustudio_addons::MemoryAddonPackage {
                label: "force-studio-ff.rsaddon".into(),
                files,
            }],
        });
        assert!(set_addon_enabled(
            rustudio_addons::ENHANCED_FORCEFIELD_ADDON_ID,
            true
        ));
        // Both built-in ("enhanced") and user memory addon ("studio") are enabled -> user wins.
        assert_eq!(forcefield::style(), ForceFieldStyle::Studio);
        // Disabling the user override lets the enabled built-in take effect.
        assert!(set_addon_enabled("test.force-studio-ff", false));
        assert_eq!(forcefield::style(), ForceFieldStyle::Enhanced);

        // Clean up settings overrides back to defaults.
        assert!(set_addon_enabled("test.force-studio-ff", true));
        assert!(set_addon_enabled(
            rustudio_addons::ENHANCED_FORCEFIELD_ADDON_ID,
            false
        ));
        init(DiscoveryConfig::builtins_only());
        assert_eq!(forcefield::style(), ForceFieldStyle::Studio);
    }

    #[test]
    fn studio_icon_pack_addons_switch_live_and_bump_rev() {
        let _guard = THEME_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        init(DiscoveryConfig::builtins_only());
        assert!(select_icon_pack(rs::DEFAULT_ICON_PACK));
        assert_eq!(active_studio_icon_source(), None);

        let rev0 = ti::icon_pack_rev();
        assert!(select_icon_pack(rustudio_addons::STUDIO_ICONS_ADDON_ID));
        assert_eq!(active_studio_icon_source(), Some(StudioIconSource::Modern));
        let rev1 = ti::icon_pack_rev();
        assert!(rev1 > rev0);
        if studio_icons::studio_source_available(StudioIconSource::Modern) {
            assert!(matches!(
                resolve_class_icon("Part"),
                Some(ClassIconOverride::Bitmap { .. })
            ));
            assert!(studio_icons::resolve_modern_ribbon_icon("tool_select", true).is_some());
            assert!(studio_icons::resolve_modern_ribbon_icon("tool_select", false).is_some());
        }

        assert!(select_icon_pack(rustudio_addons::CLASSIC_STUDIO_ICONS_ADDON_ID));
        assert_eq!(active_studio_icon_source(), Some(StudioIconSource::Classic));
        let rev2 = ti::icon_pack_rev();
        assert!(rev2 > rev1);
        if studio_icons::studio_source_available(StudioIconSource::Classic) {
            assert!(matches!(
                resolve_class_icon("Part"),
                Some(ClassIconOverride::AtlasCell { index: 1, .. })
            ));
            assert!(matches!(
                resolve_class_icon("Script"),
                Some(ClassIconOverride::AtlasCell { index: 6, .. })
            ));
        }

        assert!(select_icon_pack(rs::DEFAULT_ICON_PACK));
        assert_eq!(active_studio_icon_source(), None);
        assert!(
            ti::icon_pack_rev() > rev2,
            "returning to default icon pack must bump icon_pack_rev to invalidate cached panels"
        );
    }

    #[test]
    fn modern_color_picker_addon_toggles_live_and_persists_across_reload() {
        let _guard = THEME_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        init(DiscoveryConfig::builtins_only());
        // Ensure clean baseline even if user settings had an override on disk.
        let _ = set_addon_enabled(rustudio_addons::MODERN_COLOR_PICKER_ADDON_ID, false);

        assert!(!is_addon_enabled(
            rustudio_addons::MODERN_COLOR_PICKER_ADDON_ID
        ));
        assert!(!modern_color_picker_enabled());

        // Enabling Modern Color Picker flips the helper immediately.
        assert!(set_addon_enabled(
            rustudio_addons::MODERN_COLOR_PICKER_ADDON_ID,
            true
        ));
        assert!(is_addon_enabled(
            rustudio_addons::MODERN_COLOR_PICKER_ADDON_ID
        ));
        assert!(modern_color_picker_enabled());

        // Reload preserves the enabled state.
        reload();
        assert!(modern_color_picker_enabled());

        // Disabling reverts immediately to the classic Select Color dialog.
        assert!(set_addon_enabled(
            rustudio_addons::MODERN_COLOR_PICKER_ADDON_ID,
            false
        ));
        assert!(!modern_color_picker_enabled());
    }

    #[test]
    fn preview_and_custom_theme_addon_round_trip() {
        let _guard = THEME_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        init(DiscoveryConfig::builtins_only());
        assert!(select_ui_theme(DEFAULT_UI_THEME_ID));
        let original_accent = theme::accent();

        let mut custom = UiTheme::base_dark();
        custom.id = "custom.emerald-night".into();
        custom.name = "Emerald Night".into();
        custom.accent = Rgba::rgb(16, 185, 129);
        custom.corner_radius_widget = 5;

        // Live preview updates engine palette without changing active_ui_theme_id.
        preview_ui_theme(&custom);
        assert_eq!(theme::accent(), Color32::from_rgb(16, 185, 129));
        assert_eq!(active_ui_theme_id(), DEFAULT_UI_THEME_ID);

        // Restoring puts the persisted active theme back.
        restore_active_ui_theme();
        assert_eq!(theme::accent(), original_accent);

        // Generated addon files (UI + Script) parse cleanly through AddonRegistry with zero warnings.
        let mut custom_script = ScriptTheme::base_dark();
        custom_script.id = "custom.emerald-night".into();
        custom_script.name = "Emerald Night".into();
        custom_script.tokens.keyword.color = Rgba::rgb(16, 185, 129);
        custom_script.tokens.keyword.bold = true;

        preview_script_theme(&custom_script);
        assert_eq!(active_script_theme().as_ref(), Some(&custom_script));
        restore_active_ui_theme();
        assert_ne!(active_script_theme().as_ref(), Some(&custom_script));

        let files = build_custom_theme_addon_files(
            "custom.emerald-night",
            &custom,
            Some(&custom_script),
        );
        let mut cfg = DiscoveryConfig::builtins_only();
        cfg.no_addons = false;
        cfg.memory_packages.push(rustudio_addons::MemoryAddonPackage {
            label: "custom.emerald-night.rsaddon".into(),
            files,
        });
        let reg = AddonRegistry::discover(&cfg);
        assert!(
            reg.diagnostics().is_empty(),
            "unexpected diagnostics: {:?}",
            reg.diagnostics()
        );
        let loaded = reg.find_ui_theme("custom.emerald-night").expect("custom theme registered");
        assert_eq!(loaded.theme, custom);
        let loaded_script = reg
            .find_script_theme("custom.emerald-night")
            .expect("custom script theme registered");
        assert_eq!(loaded_script.theme, custom_script);
    }
}
