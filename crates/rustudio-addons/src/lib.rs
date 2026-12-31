//! Pure-Rust addon manifest schema, declarative themes, icon/font/keymap/snippet
//! packs, `.rsaddon` archive reader, built-in addons and discovery registry for
//! RusTudio (Desktop & Web).

pub mod archive;
pub mod builtins;
pub mod chrome;
pub mod font_pack;
pub mod icon_pack;
pub mod keymap;
pub mod manifest;
pub mod registry;
pub mod script_theme;
pub mod snippets;
pub mod ui_theme;

pub use archive::extract_rsaddon_zip;
pub use builtins::{
    BUILTIN_ADDONS, BuiltinAddon, CATPPUCCIN_MOCHA_ADDON_ID, CLASSIC_STUDIO_ICONS_ADDON_ID,
    DEFAULT_UI_THEME_ID, ENHANCED_FORCEFIELD_ADDON_ID, HIGH_CONTRAST_THEME_ID,
    LUAU_SNIPPETS_ADDON_ID, MODERN_COLOR_PICKER_ADDON_ID, MONOKAI_ADDON_ID, ONE_DARK_ADDON_ID,
    RETRO_2013_ADDON_ID, ROSE_PINE_ADDON_ID, ROSE_VAMPIRE_ADDON_ID, STUDIO_ICONS_ADDON_ID,
    STUDIO_LIGHT_THEME_ID, STUDIO_SETTINGS_SCRIPT_THEME_ID, VIM_MODE_ADDON_ID,
    VSCODE_KEYMAP_ADDON_ID,
};
pub use font_pack::FontPack;
pub use icon_pack::{
    IconFontSpec, IconOverride, IconPack, StudioIconSource, parse_codepoints_txt,
};
pub use keymap::KeymapPreset;
pub use manifest::{
    AddonManifest, Capability, ColorPickerStyleSpec, Contributes, ForceFieldStyleSpec,
    PermissionsSpec, Platform, RuntimeSpec, SCHEMA_VERSION, VisualsSpec, validate_addon_id,
    validate_relative_path,
};
pub use registry::{
    AddonRegistry, AddonRuntimeFiles, AddonSource, Diagnostic, DiagnosticLevel, DiscoveryConfig,
    LoadedAddon, MemoryAddonPackage, RegisteredFontPack, RegisteredIconPack, RegisteredKeymap,
    RegisteredScriptTheme, RegisteredSnippetPack, RegisteredUiTheme, default_addons_dir,
    env_disables_addons,
};
pub use script_theme::{
    ScriptAutocompleteColors, ScriptChromeColors, ScriptTheme, ScriptTokenPalette, TokenStyle,
};
pub use snippets::{SnippetEntry, SnippetPack};
pub use ui_theme::{Appearance, Rgba, UiTheme, contrast_ratio, slugify_custom_theme_id};
