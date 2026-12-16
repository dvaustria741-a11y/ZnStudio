//! Addon discovery, deterministic gating, non-fatal diagnostics and registry.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::builtins::{BUILTIN_ADDONS, DEFAULT_UI_THEME_ID};
use crate::font_pack::FontPack;
use crate::icon_pack::IconPack;
use crate::keymap::KeymapPreset;
use crate::manifest::AddonManifest;
use crate::script_theme::ScriptTheme;
use crate::snippets::SnippetPack;
use crate::ui_theme::UiTheme;

/// Where a loaded addon came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddonSource {
    BuiltIn,
    UserDir(PathBuf),
    CliDir(PathBuf),
    /// Imported in-memory package (used on Web / browser storage and tests).
    Memory(String),
}

impl AddonSource {
    pub fn label(&self) -> &'static str {
        match self {
            AddonSource::BuiltIn => "Built-in",
            AddonSource::UserDir(_) => "User",
            AddonSource::CliDir(_) => "CLI",
            AddonSource::Memory(_) => "Imported",
        }
    }

    pub fn is_user_removable(&self) -> bool {
        matches!(self, AddonSource::UserDir(_) | AddonSource::Memory(_))
    }
}

/// Severity of a non-fatal load diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticLevel {
    Warning,
    Error,
}

/// Non-fatal manifest or contribution load diagnostic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub level: DiagnosticLevel,
    pub source: String,
    pub message: String,
}

/// An in-memory addon package (e.g. extracted from a `.rsaddon` archive on Web).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryAddonPackage {
    pub label: String,
    pub files: BTreeMap<String, Vec<u8>>,
}

/// Loaded script sources for a programmable `[runtime]` addon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddonRuntimeFiles {
    pub engine: String,
    /// Normalized forward-slash relative path to the entrypoint (e.g. `src/init.luau`).
    pub entry_path: String,
    /// UTF-8 source text of the entrypoint script.
    pub entry_source: String,
    /// Relative helper `.luau` / `.lua` modules in the package (normalized forward-slash paths).
    pub modules: BTreeMap<String, String>,
}

/// A discovered and parsed addon package.
#[derive(Clone, Debug)]
pub struct LoadedAddon {
    pub manifest: AddonManifest,
    pub source: AddonSource,
    pub default_enabled: bool,
    pub ui_theme_ids: Vec<String>,
    pub script_theme_ids: Vec<String>,
    pub icon_pack_ids: Vec<String>,
    pub font_pack_ids: Vec<String>,
    pub keymap_ids: Vec<String>,
    pub snippet_pack_ids: Vec<String>,
    pub runtime_files: Option<AddonRuntimeFiles>,
}

/// A registered UI theme contributed by a loaded addon.
#[derive(Clone, Debug)]
pub struct RegisteredUiTheme {
    pub addon_id: String,
    pub addon_name: String,
    pub source: AddonSource,
    pub theme: UiTheme,
}

/// A registered Script Editor syntax theme contributed by a loaded addon.
#[derive(Clone, Debug)]
pub struct RegisteredScriptTheme {
    pub addon_id: String,
    pub addon_name: String,
    pub source: AddonSource,
    pub theme: ScriptTheme,
}

/// A registered Icon Pack contributed by a loaded addon.
#[derive(Clone, Debug)]
pub struct RegisteredIconPack {
    pub addon_id: String,
    pub addon_name: String,
    pub source: AddonSource,
    pub pack: IconPack,
}

/// A registered Font Pack contributed by a loaded addon.
#[derive(Clone, Debug)]
pub struct RegisteredFontPack {
    pub addon_id: String,
    pub addon_name: String,
    pub source: AddonSource,
    pub pack: FontPack,
}

/// A registered Keymap Preset contributed by a loaded addon.
#[derive(Clone, Debug)]
pub struct RegisteredKeymap {
    pub addon_id: String,
    pub addon_name: String,
    pub source: AddonSource,
    pub preset: KeymapPreset,
}

/// A registered Snippet Pack contributed by a loaded addon.
#[derive(Clone, Debug)]
pub struct RegisteredSnippetPack {
    pub addon_id: String,
    pub addon_name: String,
    pub source: AddonSource,
    pub pack: SnippetPack,
}

/// Controls which addon sources are scanned during discovery.
#[derive(Clone, Debug)]
pub struct DiscoveryConfig {
    /// True for interactive runs driven by a user (`layout_store::enabled` on Desktop, `true` on Web).
    pub interactive: bool,
    /// True when `RUSTUDIO_DETERMINISTIC` is set.
    pub deterministic: bool,
    /// True when `--no-addons` or `RUSTUDIO_NO_ADDONS=1` disables all user addons.
    pub no_addons: bool,
    /// True when `--with-addons` explicitly opts into user addons even in deterministic/harness runs.
    pub with_addons: bool,
    /// Explicit `--addon <DIR>` paths loaded for this run (unless `no_addons` is true).
    pub extra_dirs: Vec<PathBuf>,
    /// Override user addons folder (defaults to `default_addons_dir()`).
    pub user_dir: Option<PathBuf>,
    /// Optional in-memory packages (used for Web `.rsaddon` imports and tests).
    pub memory_packages: Vec<MemoryAddonPackage>,
}

impl DiscoveryConfig {
    /// Built-in addons only (used by unit tests and safe fallback).
    pub fn builtins_only() -> Self {
        Self {
            interactive: false,
            deterministic: true,
            no_addons: true,
            with_addons: false,
            extra_dirs: Vec::new(),
            user_dir: None,
            memory_packages: Vec::new(),
        }
    }

    /// Web configuration (built-in addons + hydrated in-memory packages).
    pub fn web() -> Self {
        Self {
            interactive: true,
            deterministic: false,
            no_addons: false,
            with_addons: false,
            extra_dirs: Vec::new(),
            user_dir: None,
            memory_packages: Vec::new(),
        }
    }

    /// Resolves whether user addons in `<data>/rustudio/addons/` should be auto-discovered.
    pub fn should_load_user_dir(&self) -> bool {
        if self.no_addons {
            return false;
        }
        self.with_addons || (self.interactive && !self.deterministic)
    }

    /// Resolves whether explicit `--addon <DIR>` paths should be loaded.
    pub fn should_load_extra_dirs(&self) -> bool {
        !self.no_addons && !self.extra_dirs.is_empty()
    }

    /// Resolves whether in-memory imported packages should be loaded.
    pub fn should_load_memory_packages(&self) -> bool {
        !self.no_addons && !self.memory_packages.is_empty()
    }

    /// Effective user addons directory path.
    pub fn effective_user_dir(&self) -> PathBuf {
        self.user_dir.clone().unwrap_or_else(default_addons_dir)
    }
}

/// Returns true if `RUSTUDIO_NO_ADDONS` env value requests disabling user addons.
pub fn env_disables_addons(val: Option<&str>) -> bool {
    match val.map(str::trim) {
        Some(v) if !v.is_empty() => {
            !(v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off"))
        }
        _ => false,
    }
}

/// Default Desktop user addons folder (`RUSTUDIO_ADDONS_DIR` if set and non-empty,
/// else `<data>/rustudio/addons`).
pub fn default_addons_dir() -> PathBuf {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(dir) = std::env::var_os("RUSTUDIO_ADDONS_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    rustudio_core::paths::data().join("rustudio").join("addons")
}

#[derive(Default)]
struct SeenIds {
    addons: HashSet<String>,
    ui_themes: HashSet<String>,
    script_themes: HashSet<String>,
    icon_packs: HashSet<String>,
    font_packs: HashSet<String>,
    keymaps: HashSet<String>,
    snippet_packs: HashSet<String>,
}

/// Registry of all built-in and discovered addons and their declarative contributions.
#[derive(Clone, Debug)]
pub struct AddonRegistry {
    addons: Vec<LoadedAddon>,
    ui_themes: Vec<RegisteredUiTheme>,
    script_themes: Vec<RegisteredScriptTheme>,
    icon_packs: Vec<RegisteredIconPack>,
    font_packs: Vec<RegisteredFontPack>,
    keymaps: Vec<RegisteredKeymap>,
    snippet_packs: Vec<RegisteredSnippetPack>,
    diagnostics: Vec<Diagnostic>,
    user_dir_scanned: bool,
    addons_dir: PathBuf,
}

impl AddonRegistry {
    /// Discovers built-in and (when allowed by `config`) Desktop user/CLI addons
    /// and in-memory packages. Never fails or panics on malformed manifests or
    /// contributions; all issues are recorded in [`AddonRegistry::diagnostics`].
    pub fn discover(config: &DiscoveryConfig) -> Self {
        let addons_dir = config.effective_user_dir();
        let mut reg = Self {
            addons: Vec::new(),
            ui_themes: Vec::new(),
            script_themes: Vec::new(),
            icon_packs: Vec::new(),
            font_packs: Vec::new(),
            keymaps: Vec::new(),
            snippet_packs: Vec::new(),
            diagnostics: Vec::new(),
            user_dir_scanned: false,
            addons_dir: addons_dir.clone(),
        };
        let mut seen = SeenIds::default();

        // 1. Always load bundled built-ins first so user addons can never shadow them.
        for builtin in BUILTIN_ADDONS {
            reg.load_package(
                builtin.manifest_toml,
                "builtin",
                AddonSource::BuiltIn,
                builtin.default_enabled,
                &mut seen,
                &mut |rel| {
                    builtin
                        .files
                        .iter()
                        .find(|(p, _)| *p == rel)
                        .map(|(_, b)| b.to_vec())
                        .ok_or_else(|| format!("missing embedded file {rel:?}"))
                },
                &mut || {
                    builtin
                        .files
                        .iter()
                        .map(|(p, _)| (*p).to_string())
                        .collect()
                },
            );
        }

        // 2. Desktop user directory & CLI `--addon` directories.
        #[cfg(not(target_arch = "wasm32"))]
        {
            if config.should_load_user_dir() {
                reg.user_dir_scanned = true;
                reg.scan_parent_dir(&addons_dir, &mut seen);
            }
            if config.should_load_extra_dirs() {
                for dir in &config.extra_dirs {
                    reg.load_addon_dir(dir, AddonSource::CliDir(dir.clone()), &mut seen);
                }
            }
        }

        // 3. In-memory packages (Web imported `.rsaddon` archives & tests).
        if config.should_load_memory_packages() {
            for pkg in &config.memory_packages {
                let Some(manifest_bytes) = pkg.files.get("addon.toml") else {
                    reg.diagnostics.push(Diagnostic {
                        level: DiagnosticLevel::Error,
                        source: pkg.label.clone(),
                        message: "missing addon.toml in package".into(),
                    });
                    continue;
                };
                let manifest_src = match std::str::from_utf8(manifest_bytes) {
                    Ok(s) => s,
                    Err(e) => {
                        reg.diagnostics.push(Diagnostic {
                            level: DiagnosticLevel::Error,
                            source: format!("{}:addon.toml", pkg.label),
                            message: format!("addon.toml is not valid UTF-8: {e}"),
                        });
                        continue;
                    }
                };
                reg.load_package(
                    manifest_src,
                    &pkg.label,
                    AddonSource::Memory(pkg.label.clone()),
                    true,
                    &mut seen,
                    &mut |rel| {
                        let norm = rel.replace('\\', "/");
                        pkg.files
                            .get(&norm)
                            .cloned()
                            .ok_or_else(|| format!("missing file {rel:?} in package"))
                    },
                    &mut || pkg.files.keys().cloned().collect(),
                );
            }
        }

        reg
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn scan_parent_dir(&mut self, parent: &Path, seen: &mut SeenIds) {
        if !parent.is_dir() {
            return;
        }
        let entries = match std::fs::read_dir(parent) {
            Ok(rd) => rd,
            Err(e) => {
                self.diagnostics.push(Diagnostic {
                    level: DiagnosticLevel::Warning,
                    source: parent.display().to_string(),
                    message: format!("could not read addons directory: {e}"),
                });
                return;
            }
        };
        let mut subdirs: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        subdirs.sort();
        for dir in subdirs {
            if !dir.join("addon.toml").is_file() {
                continue;
            }
            self.load_addon_dir(&dir, AddonSource::UserDir(dir.clone()), seen);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn load_addon_dir(&mut self, dir: &Path, source: AddonSource, seen: &mut SeenIds) {
        let manifest_path = dir.join("addon.toml");
        let manifest_src = match std::fs::read_to_string(&manifest_path) {
            Ok(s) => s,
            Err(e) => {
                self.diagnostics.push(Diagnostic {
                    level: DiagnosticLevel::Error,
                    source: manifest_path.display().to_string(),
                    message: format!("could not read addon.toml: {e}"),
                });
                return;
            }
        };
        let source_label = dir.display().to_string();
        self.load_package(
            &manifest_src,
            &source_label,
            source,
            true,
            seen,
            &mut |rel| {
                let path = dir.join(rel);
                std::fs::read(&path).map_err(|e| format!("could not read {}: {e}", path.display()))
            },
            &mut || collect_luau_rel_paths(dir),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn load_package(
        &mut self,
        manifest_src: &str,
        source_prefix: &str,
        source: AddonSource,
        default_enabled: bool,
        seen: &mut SeenIds,
        read_bytes: &mut dyn FnMut(&str) -> Result<Vec<u8>, String>,
        list_files: &mut dyn FnMut() -> Vec<String>,
    ) {
        let manifest = match AddonManifest::parse_toml(manifest_src) {
            Ok(m) => m,
            Err(e) => {
                self.diagnostics.push(Diagnostic {
                    level: DiagnosticLevel::Error,
                    source: format!("{source_prefix}/addon.toml"),
                    message: e,
                });
                return;
            }
        };
        if !manifest.supports_current_platform() {
            self.diagnostics.push(Diagnostic {
                level: DiagnosticLevel::Warning,
                source: format!("{source_prefix}/addon.toml"),
                message: format!(
                    "addon {:?} does not target this platform; skipped",
                    manifest.id
                ),
            });
            return;
        }
        if !seen.addons.insert(manifest.id.clone()) {
            self.diagnostics.push(Diagnostic {
                level: DiagnosticLevel::Warning,
                source: format!("{source_prefix}/addon.toml"),
                message: format!("duplicate addon id {:?}; skipped", manifest.id),
            });
            return;
        }

        let diag_src = |rel: &str| format!("{source_prefix}:{}:{rel}", manifest.id);

        // --- UI Themes ---
        let mut ui_theme_ids = Vec::new();
        let multi_ui = manifest.contributes.ui_themes.len() > 1;
        for rel in &manifest.contributes.ui_themes {
            let text = match read_utf8(read_bytes, rel) {
                Ok(s) => s,
                Err(e) => {
                    self.diagnostics.push(Diagnostic {
                        level: DiagnosticLevel::Error,
                        source: diag_src(rel),
                        message: format!("could not read UI theme: {e}"),
                    });
                    continue;
                }
            };
            let fallback_id = default_contrib_id(&manifest.id, rel, multi_ui);
            match UiTheme::parse_toml(&text, &fallback_id, &manifest.name) {
                Ok((theme, warnings)) => {
                    self.push_warnings(&diag_src(rel), warnings);
                    if !seen.ui_themes.insert(theme.id.clone()) {
                        self.diagnostics.push(Diagnostic {
                            level: DiagnosticLevel::Warning,
                            source: diag_src(rel),
                            message: format!("duplicate UI theme id {:?}; skipped", theme.id),
                        });
                        continue;
                    }
                    ui_theme_ids.push(theme.id.clone());
                    self.ui_themes.push(RegisteredUiTheme {
                        addon_id: manifest.id.clone(),
                        addon_name: manifest.name.clone(),
                        source: source.clone(),
                        theme,
                    });
                }
                Err(e) => self.push_error(&diag_src(rel), e),
            }
        }

        // --- Script Syntax Themes ---
        let mut script_theme_ids = Vec::new();
        let multi_script = manifest.contributes.script_themes.len() > 1;
        for rel in &manifest.contributes.script_themes {
            let text = match read_utf8(read_bytes, rel) {
                Ok(s) => s,
                Err(e) => {
                    self.push_error(&diag_src(rel), format!("could not read script theme: {e}"));
                    continue;
                }
            };
            let fallback_id = default_contrib_id(&manifest.id, rel, multi_script);
            match ScriptTheme::parse_toml(&text, &fallback_id, &manifest.name) {
                Ok((theme, warnings)) => {
                    self.push_warnings(&diag_src(rel), warnings);
                    if !seen.script_themes.insert(theme.id.clone()) {
                        self.diagnostics.push(Diagnostic {
                            level: DiagnosticLevel::Warning,
                            source: diag_src(rel),
                            message: format!("duplicate script theme id {:?}; skipped", theme.id),
                        });
                        continue;
                    }
                    script_theme_ids.push(theme.id.clone());
                    self.script_themes.push(RegisteredScriptTheme {
                        addon_id: manifest.id.clone(),
                        addon_name: manifest.name.clone(),
                        source: source.clone(),
                        theme,
                    });
                }
                Err(e) => self.push_error(&diag_src(rel), e),
            }
        }

        // --- Icon Packs ---
        let mut icon_pack_ids = Vec::new();
        let multi_icons = manifest.contributes.icon_packs.len() > 1;
        for rel in &manifest.contributes.icon_packs {
            let text = match read_utf8(read_bytes, rel) {
                Ok(s) => s,
                Err(e) => {
                    self.push_error(&diag_src(rel), format!("could not read icon pack: {e}"));
                    continue;
                }
            };
            let fallback_id = default_contrib_id(&manifest.id, rel, multi_icons);
            match IconPack::parse_toml(&text, &fallback_id, &manifest.name, |asset| {
                read_bytes(asset)
            }) {
                Ok((pack, warnings)) => {
                    self.push_warnings(&diag_src(rel), warnings);
                    if !seen.icon_packs.insert(pack.id.clone()) {
                        self.diagnostics.push(Diagnostic {
                            level: DiagnosticLevel::Warning,
                            source: diag_src(rel),
                            message: format!("duplicate icon pack id {:?}; skipped", pack.id),
                        });
                        continue;
                    }
                    icon_pack_ids.push(pack.id.clone());
                    self.icon_packs.push(RegisteredIconPack {
                        addon_id: manifest.id.clone(),
                        addon_name: manifest.name.clone(),
                        source: source.clone(),
                        pack,
                    });
                }
                Err(e) => self.push_error(&diag_src(rel), e),
            }
        }

        // --- Font Packs ---
        let mut font_pack_ids = Vec::new();
        let multi_fonts = manifest.contributes.font_packs.len() > 1;
        for rel in &manifest.contributes.font_packs {
            let text = match read_utf8(read_bytes, rel) {
                Ok(s) => s,
                Err(e) => {
                    self.push_error(&diag_src(rel), format!("could not read font pack: {e}"));
                    continue;
                }
            };
            let fallback_id = default_contrib_id(&manifest.id, rel, multi_fonts);
            match FontPack::parse_toml(&text, &fallback_id, &manifest.name, |asset| {
                read_bytes(asset)
            }) {
                Ok((pack, warnings)) => {
                    self.push_warnings(&diag_src(rel), warnings);
                    if !seen.font_packs.insert(pack.id.clone()) {
                        self.diagnostics.push(Diagnostic {
                            level: DiagnosticLevel::Warning,
                            source: diag_src(rel),
                            message: format!("duplicate font pack id {:?}; skipped", pack.id),
                        });
                        continue;
                    }
                    font_pack_ids.push(pack.id.clone());
                    self.font_packs.push(RegisteredFontPack {
                        addon_id: manifest.id.clone(),
                        addon_name: manifest.name.clone(),
                        source: source.clone(),
                        pack,
                    });
                }
                Err(e) => self.push_error(&diag_src(rel), e),
            }
        }

        // --- Keymaps ---
        let mut keymap_ids = Vec::new();
        let multi_km = manifest.contributes.keymaps.len() > 1;
        for rel in &manifest.contributes.keymaps {
            let text = match read_utf8(read_bytes, rel) {
                Ok(s) => s,
                Err(e) => {
                    self.push_error(&diag_src(rel), format!("could not read keymap: {e}"));
                    continue;
                }
            };
            let fallback_id = default_contrib_id(&manifest.id, rel, multi_km);
            match KeymapPreset::parse_toml(&text, &fallback_id, &manifest.name) {
                Ok((preset, warnings)) => {
                    self.push_warnings(&diag_src(rel), warnings);
                    if !seen.keymaps.insert(preset.id.clone()) {
                        self.diagnostics.push(Diagnostic {
                            level: DiagnosticLevel::Warning,
                            source: diag_src(rel),
                            message: format!("duplicate keymap id {:?}; skipped", preset.id),
                        });
                        continue;
                    }
                    keymap_ids.push(preset.id.clone());
                    self.keymaps.push(RegisteredKeymap {
                        addon_id: manifest.id.clone(),
                        addon_name: manifest.name.clone(),
                        source: source.clone(),
                        preset,
                    });
                }
                Err(e) => self.push_error(&diag_src(rel), e),
            }
        }

        // --- Snippet Packs ---
        let mut snippet_pack_ids = Vec::new();
        let multi_sn = manifest.contributes.snippets.len() > 1;
        for rel in &manifest.contributes.snippets {
            let text = match read_utf8(read_bytes, rel) {
                Ok(s) => s,
                Err(e) => {
                    self.push_error(&diag_src(rel), format!("could not read snippets: {e}"));
                    continue;
                }
            };
            let fallback_id = default_contrib_id(&manifest.id, rel, multi_sn);
            match SnippetPack::parse_json(&text, &fallback_id, &manifest.name) {
                Ok((pack, warnings)) => {
                    self.push_warnings(&diag_src(rel), warnings);
                    if !seen.snippet_packs.insert(pack.id.clone()) {
                        self.diagnostics.push(Diagnostic {
                            level: DiagnosticLevel::Warning,
                            source: diag_src(rel),
                            message: format!("duplicate snippet pack id {:?}; skipped", pack.id),
                        });
                        continue;
                    }
                    snippet_pack_ids.push(pack.id.clone());
                    self.snippet_packs.push(RegisteredSnippetPack {
                        addon_id: manifest.id.clone(),
                        addon_name: manifest.name.clone(),
                        source: source.clone(),
                        pack,
                    });
                }
                Err(e) => self.push_error(&diag_src(rel), e),
            }
        }

        // --- Programmable Runtime Sources (Phase 2A) ---
        let mut runtime_files = None;
        if let Some(rt) = &manifest.runtime {
            let (_, unknown_caps) = manifest.permissions.parse_capabilities();
            for unknown in unknown_caps {
                self.diagnostics.push(Diagnostic {
                    level: DiagnosticLevel::Warning,
                    source: format!("{source_prefix}/addon.toml"),
                    message: format!(
                        "addon {:?} declares unrecognized capability {:?}; ignored",
                        manifest.id, unknown
                    ),
                });
            }
            if !rt.engine.eq_ignore_ascii_case("luau") {
                self.diagnostics.push(Diagnostic {
                    level: DiagnosticLevel::Warning,
                    source: format!("{source_prefix}/addon.toml"),
                    message: format!(
                        "addon {:?} targets unsupported runtime engine {:?} (expected \"luau\")",
                        manifest.id, rt.engine
                    ),
                });
            } else {
                let entry_path = rt.entry.replace('\\', "/");
                match read_utf8(read_bytes, &entry_path) {
                    Ok(entry_source) => {
                        let mut modules = BTreeMap::new();
                        for raw_rel in list_files() {
                            let norm = raw_rel.replace('\\', "/");
                            if norm == entry_path || !is_luau_module_path(&norm) {
                                continue;
                            }
                            if crate::manifest::validate_relative_path("runtime.module", &norm).is_err() {
                                continue;
                            }
                            match read_utf8(read_bytes, &norm) {
                                Ok(src) => {
                                    modules.insert(norm, src);
                                }
                                Err(e) => {
                                    self.diagnostics.push(Diagnostic {
                                        level: DiagnosticLevel::Warning,
                                        source: diag_src(&norm),
                                        message: format!("could not read helper module: {e}"),
                                    });
                                }
                            }
                        }
                        runtime_files = Some(AddonRuntimeFiles {
                            engine: rt.engine.clone(),
                            entry_path,
                            entry_source,
                            modules,
                        });
                    }
                    Err(e) => {
                        self.push_error(
                            &diag_src(&entry_path),
                            format!("could not read runtime entrypoint: {e}"),
                        );
                    }
                }
            }
        }

        self.addons.push(LoadedAddon {
            manifest,
            source,
            default_enabled,
            ui_theme_ids,
            script_theme_ids,
            icon_pack_ids,
            font_pack_ids,
            keymap_ids,
            snippet_pack_ids,
            runtime_files,
        });
    }

    fn push_warnings(&mut self, source: &str, warnings: Vec<String>) {
        for w in warnings {
            self.diagnostics.push(Diagnostic {
                level: DiagnosticLevel::Warning,
                source: source.to_string(),
                message: w,
            });
        }
    }

    fn push_error(&mut self, source: &str, message: String) {
        self.diagnostics.push(Diagnostic {
            level: DiagnosticLevel::Error,
            source: source.to_string(),
            message,
        });
    }

    pub fn addons(&self) -> &[LoadedAddon] {
        &self.addons
    }

    pub fn find_addon(&self, id: &str) -> Option<&LoadedAddon> {
        self.addons.iter().find(|a| a.manifest.id == id)
    }

    pub fn ui_themes(&self) -> &[RegisteredUiTheme] {
        &self.ui_themes
    }

    pub fn find_ui_theme(&self, id: &str) -> Option<&RegisteredUiTheme> {
        self.ui_themes.iter().find(|t| t.theme.id == id)
    }

    pub fn default_ui_theme(&self) -> &RegisteredUiTheme {
        self.find_ui_theme(DEFAULT_UI_THEME_ID)
            .unwrap_or_else(|| &self.ui_themes[0])
    }

    pub fn script_themes(&self) -> &[RegisteredScriptTheme] {
        &self.script_themes
    }

    pub fn find_script_theme(&self, id: &str) -> Option<&RegisteredScriptTheme> {
        self.script_themes.iter().find(|t| t.theme.id == id)
    }

    pub fn icon_packs(&self) -> &[RegisteredIconPack] {
        &self.icon_packs
    }

    pub fn find_icon_pack(&self, id: &str) -> Option<&RegisteredIconPack> {
        self.icon_packs.iter().find(|p| p.pack.id == id)
    }

    pub fn font_packs(&self) -> &[RegisteredFontPack] {
        &self.font_packs
    }

    pub fn find_font_pack(&self, id: &str) -> Option<&RegisteredFontPack> {
        self.font_packs.iter().find(|p| p.pack.id == id)
    }

    pub fn keymaps(&self) -> &[RegisteredKeymap] {
        &self.keymaps
    }

    pub fn find_keymap(&self, id: &str) -> Option<&RegisteredKeymap> {
        self.keymaps.iter().find(|k| k.preset.id == id)
    }

    pub fn snippet_packs(&self) -> &[RegisteredSnippetPack] {
        &self.snippet_packs
    }

    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    pub fn user_dir_scanned(&self) -> bool {
        self.user_dir_scanned
    }

    pub fn addons_dir(&self) -> &Path {
        &self.addons_dir
    }
}

fn is_luau_module_path(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    lower.ends_with(".luau") || lower.ends_with(".lua")
}

#[cfg(not(target_arch = "wasm32"))]
fn collect_luau_rel_paths(root: &Path) -> Vec<String> {
    fn walk(root: &Path, cur: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(cur) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        paths.sort();
        for path in paths {
            if path.file_name().and_then(|s| s.to_str()) == Some(".git") {
                continue;
            }
            if path.is_dir() {
                walk(root, &path, out);
            } else if path.is_file() {
                if let Ok(rel) = path.strip_prefix(root) {
                    let norm = rel.to_string_lossy().replace('\\', "/");
                    if is_luau_module_path(&norm) {
                        out.push(norm);
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

fn read_utf8(
    read_bytes: &mut dyn FnMut(&str) -> Result<Vec<u8>, String>,
    rel: &str,
) -> Result<String, String> {
    let bytes = read_bytes(rel)?;
    String::from_utf8(bytes).map_err(|e| format!("file {rel:?} is not valid UTF-8: {e}"))
}

fn default_contrib_id(addon_id: &str, rel_path: &str, multi: bool) -> String {
    if !multi {
        return addon_id.to_string();
    }
    let stem = Path::new(rel_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("item");
    format!("{addon_id}.{stem}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins::{
        ENHANCED_FORCEFIELD_ADDON_ID, HIGH_CONTRAST_THEME_ID, LUAU_SNIPPETS_ADDON_ID,
        STUDIO_LIGHT_THEME_ID, VSCODE_KEYMAP_ADDON_ID,
    };

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "rustudio-addons-test-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn write_sample_addon(dir: &Path, id: &str, name: &str, accent: &str) {
        std::fs::create_dir_all(dir.join("themes")).unwrap();
        std::fs::write(
            dir.join("addon.toml"),
            format!(
                r#"schema = 1
id = "{id}"
name = "{name}"
version = "1.0.0"
author = "Tester"
description = "Test theme addon"

[contributes]
ui_themes = ["themes/custom.toml"]
"#
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join("themes/custom.toml"),
            format!(
                r##"id = "{id}"
name = "{name}"
appearance = "dark"

[colors]
accent = "{accent}"
"##
            ),
        )
        .unwrap();
    }

    #[test]
    fn builtins_always_present() {
        let reg = AddonRegistry::discover(&DiscoveryConfig::builtins_only());
        assert!(reg.diagnostics().is_empty(), "{:?}", reg.diagnostics());
        assert!(reg.find_ui_theme(DEFAULT_UI_THEME_ID).is_some());
        assert!(reg.find_ui_theme(STUDIO_LIGHT_THEME_ID).is_some());
        assert!(reg.find_ui_theme(HIGH_CONTRAST_THEME_ID).is_some());
        assert!(reg.find_script_theme(DEFAULT_UI_THEME_ID).is_some());
        assert!(reg.find_script_theme(STUDIO_LIGHT_THEME_ID).is_some());
        assert!(reg.find_script_theme(HIGH_CONTRAST_THEME_ID).is_some());
        assert!(reg.find_keymap(VSCODE_KEYMAP_ADDON_ID).is_some());
        assert!(reg
            .snippet_packs()
            .iter()
            .any(|p| p.addon_id == LUAU_SNIPPETS_ADDON_ID));
        assert!(!reg.find_addon(LUAU_SNIPPETS_ADDON_ID).unwrap().default_enabled);
        let ff = reg
            .find_addon(ENHANCED_FORCEFIELD_ADDON_ID)
            .expect("built-in Enhanced ForceField addon must exist");
        assert!(!ff.default_enabled);
        assert_eq!(
            ff.manifest.contributes.visuals.parsed_forcefield_style(),
            Some(crate::ForceFieldStyleSpec::Enhanced)
        );
        assert_eq!(reg.default_ui_theme().theme.id, DEFAULT_UI_THEME_ID);
    }

    #[test]
    fn loads_all_six_declarative_contribution_types_from_memory_package() {
        let mut files = BTreeMap::new();
        files.insert(
            "addon.toml".into(),
            br#"schema = 1
id = "acme.full-pack"
name = "Acme Full Pack"
version = "1.2.3"

[contributes]
ui_themes = ["ui.toml"]
script_themes = ["script.toml"]
icon_packs = ["icons.toml"]
font_packs = ["fonts.toml"]
keymaps = ["keymap.toml"]
snippets = ["snips.json"]
"#
            .to_vec(),
        );
        files.insert("ui.toml".into(), b"appearance = \"dark\"\n[colors]\naccent = \"#ff0088\"\n".to_vec());
        files.insert("script.toml".into(), b"appearance = \"dark\"\n[tokens]\nkeyword = \"#ffaa00\"\n".to_vec());
        files.insert("icons.toml".into(), b"[classes]\nScript = { glyph = \"code\", color = \"#00ff00\" }\nPart = { image = \"part.png\" }\n".to_vec());
        files.insert("part.png".into(), vec![137, 80, 78, 71]);
        files.insert("fonts.toml".into(), b"[fonts]\nui_regular = \"font.ttf\"\n".to_vec());
        files.insert("font.ttf".into(), vec![0, 1, 0, 0]);
        files.insert("keymap.toml".into(), b"[bindings]\n\"script.find\" = \"Ctrl+K\"\n".to_vec());
        files.insert("snips.json".into(), br#"{"Hello":{"prefix":"hi","body":"print(\"hi\")$0"}}"#.to_vec());

        let empty_user_dir = temp_dir("mem-pkg-empty-user");
        let reg = AddonRegistry::discover(&DiscoveryConfig {
            interactive: true,
            deterministic: false,
            no_addons: false,
            with_addons: false,
            extra_dirs: Vec::new(),
            user_dir: Some(empty_user_dir.clone()),
            memory_packages: vec![MemoryAddonPackage {
                label: "acme.rsaddon".into(),
                files,
            }],
        });
        let _ = std::fs::remove_dir_all(&empty_user_dir);

        assert!(reg.diagnostics().is_empty(), "{:?}", reg.diagnostics());
        assert!(reg.find_ui_theme("acme.full-pack").is_some());
        assert!(reg.find_script_theme("acme.full-pack").is_some());
        let icons = reg.find_icon_pack("acme.full-pack").unwrap();
        assert!(icons.pack.images.contains_key("part.png"));
        let fonts = reg.find_font_pack("acme.full-pack").unwrap();
        assert_eq!(fonts.pack.font_count(), 1);
        let km = reg.find_keymap("acme.full-pack").unwrap();
        assert_eq!(km.preset.bindings["script.find"], vec!["Ctrl+K"]);
        assert!(reg
            .snippet_packs()
            .iter()
            .any(|p| p.addon_id == "acme.full-pack" && p.pack.snippets.len() == 1));
    }

    #[test]
    fn deterministic_and_non_interactive_skip_user_dir_unless_opted_in() {
        let root = temp_dir("gating");
        write_sample_addon(&root.join("my-theme"), "test.my-theme", "My Theme", "#ff5500");

        let reg = AddonRegistry::discover(&DiscoveryConfig {
            interactive: true,
            deterministic: false,
            no_addons: false,
            with_addons: false,
            extra_dirs: Vec::new(),
            user_dir: Some(root.clone()),
            memory_packages: Vec::new(),
        });
        assert!(reg.user_dir_scanned());
        assert!(reg.find_ui_theme("test.my-theme").is_some());

        let reg = AddonRegistry::discover(&DiscoveryConfig {
            interactive: true,
            deterministic: true,
            no_addons: false,
            with_addons: false,
            extra_dirs: Vec::new(),
            user_dir: Some(root.clone()),
            memory_packages: Vec::new(),
        });
        assert!(!reg.user_dir_scanned());
        assert!(reg.find_ui_theme("test.my-theme").is_none());

        let reg = AddonRegistry::discover(&DiscoveryConfig {
            interactive: false,
            deterministic: false,
            no_addons: false,
            with_addons: false,
            extra_dirs: Vec::new(),
            user_dir: Some(root.clone()),
            memory_packages: Vec::new(),
        });
        assert!(!reg.user_dir_scanned());
        assert!(reg.find_ui_theme("test.my-theme").is_none());

        let reg = AddonRegistry::discover(&DiscoveryConfig {
            interactive: false,
            deterministic: true,
            no_addons: false,
            with_addons: true,
            extra_dirs: Vec::new(),
            user_dir: Some(root.clone()),
            memory_packages: Vec::new(),
        });
        assert!(reg.user_dir_scanned());
        assert!(reg.find_ui_theme("test.my-theme").is_some());

        let reg = AddonRegistry::discover(&DiscoveryConfig {
            interactive: false,
            deterministic: true,
            no_addons: false,
            with_addons: false,
            extra_dirs: vec![root.join("my-theme")],
            user_dir: Some(root.clone()),
            memory_packages: Vec::new(),
        });
        assert!(!reg.user_dir_scanned());
        let found = reg.find_ui_theme("test.my-theme").unwrap();
        assert!(matches!(found.source, AddonSource::CliDir(_)));

        let reg = AddonRegistry::discover(&DiscoveryConfig {
            interactive: true,
            deterministic: false,
            no_addons: true,
            with_addons: true,
            extra_dirs: vec![root.join("my-theme")],
            user_dir: Some(root.clone()),
            memory_packages: Vec::new(),
        });
        assert!(!reg.user_dir_scanned());
        assert!(reg.find_ui_theme("test.my-theme").is_none());
        assert!(reg.find_ui_theme(DEFAULT_UI_THEME_ID).is_some());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn malformed_addons_produce_non_fatal_diagnostics() {
        let root = temp_dir("malformed");

        let bad_manifest = root.join("01-broken");
        std::fs::create_dir_all(&bad_manifest).unwrap();
        std::fs::write(bad_manifest.join("addon.toml"), "not valid = [ toml").unwrap();

        let dup_builtin = root.join("02-dup-builtin");
        write_sample_addon(&dup_builtin, DEFAULT_UI_THEME_ID, "Fake Dark", "#00ff00");

        let bad_theme = root.join("03-bad-theme");
        std::fs::create_dir_all(bad_theme.join("themes")).unwrap();
        std::fs::write(
            bad_theme.join("addon.toml"),
            r#"schema = 1
id = "test.bad-theme"
name = "Bad Theme"
version = "1.0.0"
[contributes]
ui_themes = ["themes/broken.toml"]
"#,
        )
        .unwrap();
        std::fs::write(bad_theme.join("themes/broken.toml"), "[[[invalid").unwrap();

        let good = root.join("04-good");
        write_sample_addon(&good, "test.survivor", "Survivor", "#123456");

        let reg = AddonRegistry::discover(&DiscoveryConfig {
            interactive: true,
            deterministic: false,
            no_addons: false,
            with_addons: false,
            extra_dirs: Vec::new(),
            user_dir: Some(root.clone()),
            memory_packages: Vec::new(),
        });

        assert!(reg.find_ui_theme("test.survivor").is_some());
        assert!(
            reg.diagnostics().len() >= 3,
            "expected diagnostics for broken manifest, dup id, and broken theme: {:?}",
            reg.diagnostics()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn env_disables_addons_parsing() {
        assert!(!env_disables_addons(None));
        assert!(!env_disables_addons(Some("")));
        assert!(!env_disables_addons(Some("0")));
        assert!(!env_disables_addons(Some("false")));
        assert!(!env_disables_addons(Some("off")));
        assert!(env_disables_addons(Some("1")));
        assert!(env_disables_addons(Some("true")));
        assert!(env_disables_addons(Some("on")));
    }

    #[test]
    fn loads_luau_runtime_entry_and_helper_modules_from_fs_and_memory() {
        // 1. Desktop FS source
        let root = temp_dir("runtime-fs");
        let addon_dir = root.join("hello-luau");
        std::fs::create_dir_all(addon_dir.join("src/util")).unwrap();
        std::fs::write(
            addon_dir.join("addon.toml"),
            r#"schema = 1
id = "acme.hello-fs"
name = "Hello FS"
version = "1.0.0"

[runtime]
engine = "luau"
entry = "src/init.luau"

[permissions]
capabilities = ["commands", "ui", "storage", "notifications"]
"#,
        )
        .unwrap();
        std::fs::write(
            addon_dir.join("src/init.luau"),
            "local h = require('./util/helper')\nreturn { activate = function() return h.val end }\n",
        )
        .unwrap();
        std::fs::write(
            addon_dir.join("src/util/helper.luau"),
            "return { val = 42 }\n",
        )
        .unwrap();

        // 2. Memory package source
        let mut mem_files = BTreeMap::new();
        mem_files.insert(
            "addon.toml".into(),
            br#"schema = 1
id = "acme.hello-mem"
name = "Hello Mem"
version = "1.0.0"

[runtime]
engine = "luau"
entry = "main.luau"

[permissions]
capabilities = ["commands"]
"#
            .to_vec(),
        );
        mem_files.insert("main.luau".into(), b"return {}".to_vec());
        mem_files.insert("lib/math_ext.lua".into(), b"return { add = function(a,b) return a+b end }".to_vec());

        let reg = AddonRegistry::discover(&DiscoveryConfig {
            interactive: true,
            deterministic: false,
            no_addons: false,
            with_addons: false,
            extra_dirs: Vec::new(),
            user_dir: Some(root.clone()),
            memory_packages: vec![MemoryAddonPackage {
                label: "hello-mem.rsaddon".into(),
                files: mem_files,
            }],
        });

        assert!(reg.diagnostics().is_empty(), "{:?}", reg.diagnostics());
        let fs_addon = reg.find_addon("acme.hello-fs").unwrap();
        let fs_rt = fs_addon.runtime_files.as_ref().expect("FS runtime loaded");
        assert_eq!(fs_rt.entry_path, "src/init.luau");
        assert!(fs_rt.entry_source.contains("require('./util/helper')"));
        assert_eq!(
            fs_rt.modules.get("src/util/helper.luau").map(String::as_str),
            Some("return { val = 42 }\n")
        );

        let mem_addon = reg.find_addon("acme.hello-mem").unwrap();
        let mem_rt = mem_addon.runtime_files.as_ref().expect("Memory runtime loaded");
        assert_eq!(mem_rt.entry_path, "main.luau");
        assert!(mem_rt.modules.contains_key("lib/math_ext.lua"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn invalid_forcefield_style_produces_non_fatal_diagnostic() {
        let mut files = BTreeMap::new();
        files.insert(
            "addon.toml".into(),
            br#"schema = 1
id = "acme.bad-ff"
name = "Bad FF"
version = "1.0.0"

[contributes.visuals]
forcefield_style = "hologram"
"#
            .to_vec(),
        );
        let empty_user_dir = temp_dir("bad-ff-empty-user");
        let reg = AddonRegistry::discover(&DiscoveryConfig {
            interactive: true,
            deterministic: false,
            no_addons: false,
            with_addons: false,
            extra_dirs: Vec::new(),
            user_dir: Some(empty_user_dir.clone()),
            memory_packages: vec![MemoryAddonPackage {
                label: "bad-ff.rsaddon".into(),
                files,
            }],
        });
        let _ = std::fs::remove_dir_all(&empty_user_dir);
        assert!(reg.find_addon("acme.bad-ff").is_none());
        assert!(
            reg.diagnostics()
                .iter()
                .any(|d| d.level == DiagnosticLevel::Error && d.message.contains("forcefield_style")),
            "expected forcefield_style error diagnostic, got: {:?}",
            reg.diagnostics()
        );
    }
}
