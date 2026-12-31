//! `addon.toml` manifest schema and validation.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Current manifest schema version supported by this build.
pub const SCHEMA_VERSION: u32 = 1;

/// Target platform filter declared by an addon manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Desktop,
    Web,
}

impl Platform {
    /// Returns the platform this binary was compiled for.
    pub const fn current() -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            Platform::Web
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            Platform::Desktop
        }
    }
}

fn default_platforms() -> Vec<Platform> {
    vec![Platform::Desktop, Platform::Web]
}

/// Top-level `addon.toml` manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddonManifest {
    pub schema: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub min_rustudio: Option<String>,
    #[serde(default = "default_platforms")]
    pub platforms: Vec<Platform>,
    #[serde(default)]
    pub contributes: Contributes,
    #[serde(default)]
    pub runtime: Option<RuntimeSpec>,
    #[serde(default)]
    pub permissions: PermissionsSpec,
}

/// Canonical `ForceField` visual style override declared under `[contributes.visuals]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForceFieldStyleSpec {
    Studio,
    Enhanced,
}

impl ForceFieldStyleSpec {
    /// Parses a case-insensitive manifest `forcefield_style` value (`"studio"` or `"enhanced"`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "studio" => Some(Self::Studio),
            "enhanced" => Some(Self::Enhanced),
            _ => None,
        }
    }

    /// Canonical lowercase identifier (`"studio"` or `"enhanced"`).
    pub const fn id(self) -> &'static str {
        match self {
            Self::Studio => "studio",
            Self::Enhanced => "enhanced",
        }
    }

    /// Human-readable label shown in the Manage Addons UI.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Studio => "Studio",
            Self::Enhanced => "Enhanced",
        }
    }
}

/// Canonical color picker dialog style override declared under `[contributes.visuals]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorPickerStyleSpec {
    Classic,
    Modern,
}

impl ColorPickerStyleSpec {
    /// Parses a case-insensitive manifest `color_picker_style` value (`"classic"` or `"modern"`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "classic" => Some(Self::Classic),
            "modern" => Some(Self::Modern),
            _ => None,
        }
    }

    /// Canonical lowercase identifier (`"classic"` or `"modern"`).
    pub const fn id(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::Modern => "modern",
        }
    }

    /// Human-readable label shown in the Manage Addons UI.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Classic => "Classic",
            Self::Modern => "Modern",
        }
    }
}

/// Declarative viewport and dialog visual overrides declared under `[contributes.visuals]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VisualsSpec {
    /// Optional `ForceField` visual style override (`"studio"` or `"enhanced"`).
    pub forcefield_style: Option<String>,
    /// Optional `Select Color` dialog style override (`"classic"` or `"modern"`).
    pub color_picker_style: Option<String>,
}

impl VisualsSpec {
    /// Returns the parsed `forcefield_style` override, if declared and valid.
    pub fn parsed_forcefield_style(&self) -> Option<ForceFieldStyleSpec> {
        self.forcefield_style
            .as_deref()
            .and_then(ForceFieldStyleSpec::parse)
    }

    /// Returns the parsed `color_picker_style` override, if declared and valid.
    pub fn parsed_color_picker_style(&self) -> Option<ColorPickerStyleSpec> {
        self.color_picker_style
            .as_deref()
            .and_then(ColorPickerStyleSpec::parse)
    }

    /// Returns true if no visual overrides are declared.
    pub fn is_empty(&self) -> bool {
        self.forcefield_style.is_none() && self.color_picker_style.is_none()
    }
}

/// Declarative (zero-code, zero-permission) contributions declared in `[contributes]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Contributes {
    pub ui_themes: Vec<String>,
    pub script_themes: Vec<String>,
    pub icon_packs: Vec<String>,
    pub font_packs: Vec<String>,
    pub keymaps: Vec<String>,
    pub snippets: Vec<String>,
    pub visuals: VisualsSpec,
}

impl Contributes {
    /// Returns true if the manifest declares at least one declarative contribution.
    pub fn has_any(&self) -> bool {
        !self.ui_themes.is_empty()
            || !self.script_themes.is_empty()
            || !self.icon_packs.is_empty()
            || !self.font_packs.is_empty()
            || !self.keymaps.is_empty()
            || !self.snippets.is_empty()
            || !self.visuals.is_empty()
    }
}

/// Programmable addon entrypoint declared in `[runtime]` (Phase 2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeSpec {
    pub engine: String,
    pub entry: String,
    #[serde(default)]
    pub activation_events: Vec<String>,
}

/// Programmable addon capabilities declared under `[permissions].capabilities`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// Register commands in the Command Palette and bind keyboard shortcuts.
    Commands,
    /// Create custom dockable panels inside the RusTudio workspace.
    Ui,
    /// Store and retrieve per-addon persistent key-value data.
    Storage,
    /// Display non-blocking status notifications in the editor.
    Notifications,
    /// Read open script buffers, cursor/selection, and contribute diagnostics,
    /// completions, hovers, and decorations.
    ScriptEditorRead,
    /// Intercept script editor key events (e.g. Vim/Emacs modal editing),
    /// mutate script text/cursor, and register document formatters.
    ScriptEditorEdit,
    /// Read open place hierarchy, properties, attributes, tags, selection, and
    /// contribute Explorer row badges and read-only Properties inspector sections.
    DocRead,
    /// Apply undoable edits to the open place (create, rename, reparent, delete,
    /// properties/attributes/tags, selection, open scripts) and Explorer context actions.
    DocWrite,
    /// Send outbound HTTP(S) requests to domains allowlisted in `permissions.http_domains`.
    Http,
    /// Attach RusTudio's signed-in Roblox session to HTTPS requests sent to official
    /// `*.roblox.com` endpoints without exposing the raw `.ROBLOSECURITY` cookie to Luau.
    RobloxAuth,
}

impl Capability {
    /// Every capability supported by the programmable addon host.
    pub const ALL: &'static [Capability] = &[
        Capability::Commands,
        Capability::Ui,
        Capability::Storage,
        Capability::Notifications,
        Capability::ScriptEditorRead,
        Capability::ScriptEditorEdit,
        Capability::DocRead,
        Capability::DocWrite,
        Capability::Http,
        Capability::RobloxAuth,
    ];

    /// Parses a manifest capability name (accepts canonical names and dotted aliases).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "commands" | "ui.commands" => Some(Capability::Commands),
            "ui" | "ui.panels" | "ui.status" => Some(Capability::Ui),
            "storage" | "storage.local" => Some(Capability::Storage),
            "notifications" | "ui.notifications" => Some(Capability::Notifications),
            "script_editor.read" | "script_editor_read" | "editor.read" => {
                Some(Capability::ScriptEditorRead)
            }
            "script_editor.edit" | "script_editor_edit" | "editor.edit" => {
                Some(Capability::ScriptEditorEdit)
            }
            "doc.read" | "doc_read" | "document.read" => Some(Capability::DocRead),
            "doc.write" | "doc_write" | "document.write" => Some(Capability::DocWrite),
            "http" | "network" | "net.http" => Some(Capability::Http),
            "roblox.auth" | "roblox_auth" | "http.roblox_auth" => Some(Capability::RobloxAuth),
            _ => None,
        }
    }

    /// Canonical capability identifier used in persistence and diagnostics.
    pub const fn id(self) -> &'static str {
        match self {
            Capability::Commands => "commands",
            Capability::Ui => "ui",
            Capability::Storage => "storage",
            Capability::Notifications => "notifications",
            Capability::ScriptEditorRead => "script_editor.read",
            Capability::ScriptEditorEdit => "script_editor.edit",
            Capability::DocRead => "doc.read",
            Capability::DocWrite => "doc.write",
            Capability::Http => "http",
            Capability::RobloxAuth => "roblox.auth",
        }
    }

    /// Short human-readable title shown in the Permission Review UI.
    pub const fn title(self) -> &'static str {
        match self {
            Capability::Commands => "Register Commands",
            Capability::Ui => "Custom Panels & UI",
            Capability::Storage => "Local Storage",
            Capability::Notifications => "Notifications",
            Capability::ScriptEditorRead => "Read Script Editor",
            Capability::ScriptEditorEdit => "Edit Scripts & Keymaps",
            Capability::DocRead => "Read Place & Selection",
            Capability::DocWrite => "Modify Place (Undoable)",
            Capability::Http => "HTTP Network Requests",
            Capability::RobloxAuth => "Use Signed-In Roblox Account",
        }
    }

    /// Plain-English explanation shown to users before granting this capability.
    pub const fn description(self) -> &'static str {
        match self {
            Capability::Commands => {
                "Register commands in the Command Palette and attach optional keyboard shortcuts."
            }
            Capability::Ui => {
                "Create and render custom dockable panels inside the RusTudio workspace."
            }
            Capability::Storage => {
                "Save and load small per-addon persistent settings and state on this device."
            }
            Capability::Notifications => {
                "Display non-blocking status notifications in the editor."
            }
            Capability::ScriptEditorRead => {
                "Read open script text and cursor position, and provide diagnostics, completions, hovers, and decorations."
            }
            Capability::ScriptEditorEdit => {
                "Intercept script editor key events (such as modal keymaps), modify open scripts, and format documents."
            }
            Capability::DocRead => {
                "Inspect the open place hierarchy, properties, attributes, tags, and selection, and add Explorer badges or Properties sections."
            }
            Capability::DocWrite => {
                "Create, rename, reparent, delete, or edit instances and selection in the open place using undoable transactions."
            }
            Capability::Http => {
                "Send outbound HTTP(S) requests to domains explicitly allowlisted in the addon manifest."
            }
            Capability::RobloxAuth => {
                "Attach your signed-in RusTudio Roblox session to HTTPS requests sent to official *.roblox.com APIs (your raw .ROBLOSECURITY cookie is never exposed to the addon)."
            }
        }
    }

    /// Risk tier badge label for permission review cards.
    pub const fn risk_tier(self) -> &'static str {
        match self {
            Capability::Commands
            | Capability::Ui
            | Capability::Storage
            | Capability::Notifications => "Low",
            Capability::ScriptEditorRead
            | Capability::ScriptEditorEdit
            | Capability::DocRead => "Medium",
            Capability::DocWrite | Capability::Http | Capability::RobloxAuth => "High",
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// Capabilities declared in `[permissions]` (Phase 2).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PermissionsSpec {
    pub capabilities: Vec<String>,
    pub http_domains: Vec<String>,
    pub external_editor: bool,
}

impl PermissionsSpec {
    /// Parses declared capability strings into known Phase 2A capabilities and
    /// any unrecognized capability identifiers (surfaced as warnings).
    pub fn parse_capabilities(&self) -> (BTreeSet<Capability>, Vec<String>) {
        let mut known = BTreeSet::new();
        let mut unknown = Vec::new();
        for raw in &self.capabilities {
            if let Some(cap) = Capability::parse(raw) {
                known.insert(cap);
            } else {
                unknown.push(raw.clone());
            }
        }
        (known, unknown)
    }

    /// Returns true if the manifest requests `cap` (by canonical name or alias).
    pub fn has_capability(&self, cap: Capability) -> bool {
        self.capabilities
            .iter()
            .any(|raw| Capability::parse(raw) == Some(cap))
    }

    /// Returns true if the manifest declares any capability or elevated permission.
    pub fn requires_permissions(&self) -> bool {
        !self.capabilities.is_empty() || !self.http_domains.is_empty() || self.external_editor
    }
}

impl AddonManifest {
    /// Parses and validates an `addon.toml` document.
    pub fn parse_toml(src: &str) -> Result<Self, String> {
        let manifest: Self = toml::from_str(src).map_err(|e| format!("invalid addon.toml: {e}"))?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Validates schema version, identifier grammar, required metadata and relative paths.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != SCHEMA_VERSION {
            return Err(format!(
                "unsupported addon schema version {} (expected {})",
                self.schema, SCHEMA_VERSION
            ));
        }
        validate_addon_id(&self.id)?;
        if self.name.trim().is_empty() {
            return Err("addon `name` must not be empty".into());
        }
        if self.version.trim().is_empty() {
            return Err("addon `version` must not be empty".into());
        }
        if self.platforms.is_empty() {
            return Err("addon `platforms` must list at least one platform".into());
        }
        for (kind, list) in [
            ("ui_themes", &self.contributes.ui_themes),
            ("script_themes", &self.contributes.script_themes),
            ("icon_packs", &self.contributes.icon_packs),
            ("font_packs", &self.contributes.font_packs),
            ("keymaps", &self.contributes.keymaps),
            ("snippets", &self.contributes.snippets),
        ] {
            for rel in list {
                validate_relative_path(kind, rel)?;
            }
        }
        if let Some(style) = &self.contributes.visuals.forcefield_style {
            if ForceFieldStyleSpec::parse(style).is_none() {
                return Err(format!(
                    "addon `contributes.visuals.forcefield_style` has invalid value {style:?} (expected \"studio\" or \"enhanced\")"
                ));
            }
        }
        if let Some(style) = &self.contributes.visuals.color_picker_style {
            if ColorPickerStyleSpec::parse(style).is_none() {
                return Err(format!(
                    "addon `contributes.visuals.color_picker_style` has invalid value {style:?} (expected \"classic\" or \"modern\")"
                ));
            }
        }
        if let Some(rt) = &self.runtime {
            if rt.engine.trim().is_empty() {
                return Err("addon `runtime.engine` must not be empty".into());
            }
            validate_relative_path("runtime.entry", &rt.entry)?;
        }
        for cap in &self.permissions.capabilities {
            if cap.trim().is_empty() {
                return Err("addon `permissions.capabilities` must not contain empty entries".into());
            }
        }
        Ok(())
    }

    /// Whether this addon declares support for the platform this binary runs on.
    pub fn supports_current_platform(&self) -> bool {
        self.platforms.contains(&Platform::current())
    }

    /// Whether this addon declares a programmable `[runtime]` entrypoint.
    pub fn is_programmable(&self) -> bool {
        self.runtime.is_some()
    }

    /// Whether this addon declares a programmable Luau runtime entrypoint.
    pub fn is_luau_runtime(&self) -> bool {
        self.runtime
            .as_ref()
            .is_some_and(|rt| rt.engine.eq_ignore_ascii_case("luau"))
    }
}

/// Validates reverse-DNS / slug addon identifiers (`[a-z0-9._-]`, starting with `[a-z0-9]`).
pub fn validate_addon_id(id: &str) -> Result<(), String> {
    if id.is_empty() {
        return Err("addon `id` must not be empty".into());
    }
    if id.len() > 128 {
        return Err(format!("addon `id` {id:?} exceeds 128 characters"));
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err(format!(
            "addon `id` {id:?} must start with a lowercase ASCII letter or digit"
        ));
    }
    if id.contains("..") {
        return Err(format!("addon `id` {id:?} must not contain '..'"));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!(
            "addon `id` {id:?} may only contain [a-z0-9._-]"
        ));
    }
    Ok(())
}

/// Ensures contributed paths stay strictly inside the addon package.
pub fn validate_relative_path(field: &str, rel: &str) -> Result<(), String> {
    if rel.trim().is_empty() {
        return Err(format!("{field}: path must not be empty"));
    }
    if rel.contains('\0') {
        return Err(format!("{field}: path {rel:?} contains NUL byte"));
    }
    if rel.starts_with('/') || rel.starts_with('\\') {
        return Err(format!("{field}: path {rel:?} must be relative"));
    }
    // Reject Windows drive-letter prefixes like `C:\...` or `C:...`.
    if rel.as_bytes().get(1) == Some(&b':') && rel.as_bytes()[0].is_ascii_alphabetic() {
        return Err(format!("{field}: path {rel:?} must be relative"));
    }
    for segment in rel.split(['/', '\\']) {
        if segment == ".." {
            return Err(format!(
                "{field}: path {rel:?} must not contain parent traversal ('..')"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_manifest() {
        let src = r#"
schema = 1
id = "catppuccin.mocha"
name = "Catppuccin Mocha"
version = "1.0.0"
author = "Example"
description = "Soothing pastel theme"
min_rustudio = "0.8.0"
platforms = ["desktop", "web"]

[contributes]
ui_themes = ["themes/mocha-ui.toml"]
script_themes = ["themes/mocha-script.toml"]
icon_packs = ["icons/pack.toml"]
font_packs = ["fonts/pack.toml"]
keymaps = ["keymaps/vscode.toml"]
snippets = ["snippets/luau.json"]

[runtime]
engine = "luau"
entry = "src/init.luau"
activation_events = ["onStartup"]

[permissions]
capabilities = ["ui.panels", "storage.local"]
http_domains = ["api.example.com"]
external_editor = false
"#;
        let m = AddonManifest::parse_toml(src).expect("valid manifest");
        assert_eq!(m.id, "catppuccin.mocha");
        assert_eq!(m.contributes.ui_themes, vec!["themes/mocha-ui.toml"]);
        assert_eq!(m.contributes.snippets, vec!["snippets/luau.json"]);
        assert_eq!(m.runtime.as_ref().unwrap().engine, "luau");
        assert_eq!(m.permissions.capabilities, vec!["ui.panels", "storage.local"]);
        assert!(m.supports_current_platform());
    }

    #[test]
    fn defaults_platforms_to_desktop_and_web() {
        let src = r#"
schema = 1
id = "example.minimal"
name = "Minimal"
version = "0.1.0"
"#;
        let m = AddonManifest::parse_toml(src).unwrap();
        assert_eq!(m.platforms, vec![Platform::Desktop, Platform::Web]);
    }

    #[test]
    fn rejects_bad_schema_id_and_traversal() {
        assert!(AddonManifest::parse_toml(
            r#"schema = 2
id = "ok.id"
name = "X"
version = "1.0.0""#
        )
        .is_err());

        assert!(AddonManifest::parse_toml(
            r#"schema = 1
id = "BadCaps"
name = "X"
version = "1.0.0""#
        )
        .is_err());

        assert!(AddonManifest::parse_toml(
            r#"schema = 1
id = "ok.id"
name = "X"
version = "1.0.0"
[contributes]
ui_themes = ["../escape.toml"]"#
        )
        .is_err());

        assert!(AddonManifest::parse_toml(
            r#"schema = 1
id = "ok.id"
name = "X"
version = "1.0.0"
[contributes]
ui_themes = ["/etc/passwd"]"#
        )
        .is_err());

        assert!(AddonManifest::parse_toml(
            r#"schema = 1
id = "ok.id"
name = "X"
version = "1.0.0"
[permissions]
capabilities = ["  "]"#
        )
        .is_err());
    }

    #[test]
    fn parses_phase2a_capabilities_and_aliases() {
        assert_eq!(Capability::parse("commands"), Some(Capability::Commands));
        assert_eq!(Capability::parse("ui.commands"), Some(Capability::Commands));
        assert_eq!(Capability::parse("ui"), Some(Capability::Ui));
        assert_eq!(Capability::parse("ui.panels"), Some(Capability::Ui));
        assert_eq!(Capability::parse("storage"), Some(Capability::Storage));
        assert_eq!(Capability::parse("storage.local"), Some(Capability::Storage));
        assert_eq!(Capability::parse("notifications"), Some(Capability::Notifications));
        assert_eq!(Capability::parse("ui.notifications"), Some(Capability::Notifications));
        assert_eq!(Capability::parse("roblox.auth"), Some(Capability::RobloxAuth));
        assert_eq!(Capability::parse("roblox_auth"), Some(Capability::RobloxAuth));
        assert_eq!(Capability::parse("http.roblox_auth"), Some(Capability::RobloxAuth));
        assert_eq!(Capability::RobloxAuth.id(), "roblox.auth");
        assert_eq!(Capability::RobloxAuth.risk_tier(), "High");
        assert_eq!(Capability::parse("unknown.cap"), None);

        let spec = PermissionsSpec {
            capabilities: vec![
                "commands".into(),
                "ui.panels".into(),
                "storage.local".into(),
                "notifications".into(),
                "future.cap".into(),
            ],
            http_domains: Vec::new(),
            external_editor: false,
        };
        let (known, unknown) = spec.parse_capabilities();
        assert_eq!(known.len(), 4);
        assert!(spec.has_capability(Capability::Commands));
        assert!(spec.has_capability(Capability::Ui));
        assert!(spec.has_capability(Capability::Storage));
        assert!(spec.has_capability(Capability::Notifications));
        assert_eq!(unknown, vec!["future.cap".to_string()]);
        assert!(spec.requires_permissions());
    }

    #[test]
    fn parses_and_validates_visuals_forcefield_style() {
        for (raw, expected) in [
            ("enhanced", ForceFieldStyleSpec::Enhanced),
            ("studio", ForceFieldStyleSpec::Studio),
            ("Enhanced", ForceFieldStyleSpec::Enhanced),
            ("STUDIO", ForceFieldStyleSpec::Studio),
            (" enhanced ", ForceFieldStyleSpec::Enhanced),
        ] {
            let src = format!(
                r#"
schema = 1
id = "acme.visuals"
name = "Visuals Test"
version = "1.0.0"

[contributes.visuals]
forcefield_style = "{raw}"
"#
            );
            let m = AddonManifest::parse_toml(&src).expect("valid visuals manifest");
            assert_eq!(m.contributes.visuals.parsed_forcefield_style(), Some(expected));
            assert!(!m.contributes.visuals.is_empty());
            assert!(m.contributes.has_any());
        }

        for bad in ["", "   ", "neon", "classic"] {
            let src = format!(
                r#"
schema = 1
id = "acme.bad-visuals"
name = "Bad Visuals"
version = "1.0.0"

[contributes.visuals]
forcefield_style = "{bad}"
"#
            );
            let err = AddonManifest::parse_toml(&src).unwrap_err();
            assert!(
                err.contains("forcefield_style"),
                "expected error mentioning forcefield_style for {bad:?}, got: {err}"
            );
        }
    }

    #[test]
    fn parses_and_validates_visuals_color_picker_style() {
        for (raw, expected) in [
            ("modern", ColorPickerStyleSpec::Modern),
            ("classic", ColorPickerStyleSpec::Classic),
            ("Modern", ColorPickerStyleSpec::Modern),
            ("CLASSIC", ColorPickerStyleSpec::Classic),
            (" modern ", ColorPickerStyleSpec::Modern),
        ] {
            let src = format!(
                r#"
schema = 1
id = "acme.color-picker"
name = "Color Picker Test"
version = "1.0.0"

[contributes.visuals]
color_picker_style = "{raw}"
"#
            );
            let m = AddonManifest::parse_toml(&src).expect("valid color picker manifest");
            assert_eq!(m.contributes.visuals.parsed_color_picker_style(), Some(expected));
            assert!(!m.contributes.visuals.is_empty());
            assert!(m.contributes.has_any());
        }

        for bad in ["", "   ", "retro", "neon"] {
            let src = format!(
                r#"
schema = 1
id = "acme.bad-picker"
name = "Bad Picker"
version = "1.0.0"

[contributes.visuals]
color_picker_style = "{bad}"
"#
            );
            let err = AddonManifest::parse_toml(&src).unwrap_err();
            assert!(
                err.contains("color_picker_style"),
                "expected error mentioning color_picker_style for {bad:?}, got: {err}"
            );
        }
    }
}
