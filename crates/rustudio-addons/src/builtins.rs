//! Bundled built-in addons embedded directly into the binary (Desktop & Web).

pub const DEFAULT_UI_THEME_ID: &str = "rustudio.studio-dark";
pub const STUDIO_LIGHT_THEME_ID: &str = "rustudio.studio-light";
pub const HIGH_CONTRAST_THEME_ID: &str = "rustudio.high-contrast";
pub const RETRO_2013_ADDON_ID: &str = "rustudio.retro-2013";
pub const CATPPUCCIN_MOCHA_ADDON_ID: &str = "rustudio.catppuccin-mocha";
pub const ONE_DARK_ADDON_ID: &str = "rustudio.one-dark";
pub const ROSE_PINE_ADDON_ID: &str = "rustudio.rose-pine";
pub const ROSE_VAMPIRE_ADDON_ID: &str = "rustudio.rose-vampire";
pub const MONOKAI_ADDON_ID: &str = "rustudio.monokai";
pub const LUAU_SNIPPETS_ADDON_ID: &str = "rustudio.luau-snippets";
pub const VSCODE_KEYMAP_ADDON_ID: &str = "rustudio.vscode-keymap";
pub const ENHANCED_FORCEFIELD_ADDON_ID: &str = "rustudio.enhanced-forcefield";
pub const MODERN_COLOR_PICKER_ADDON_ID: &str = "rustudio.modern-color-picker";
pub const STUDIO_ICONS_ADDON_ID: &str = "rustudio.studio-icons";
pub const CLASSIC_STUDIO_ICONS_ADDON_ID: &str = "rustudio.classic-studio-icons";
pub const VIM_MODE_ADDON_ID: &str = "rustudio.vim-mode";

const MODERN_COLOR_PICKER_MANIFEST: &str = r#"schema = 1
id = "rustudio.modern-color-picker"
name = "Modern Color Picker"
version = "1.0.0"
author = "RusTudio"
description = "Replaces the classic Select Color dialog with a sleek, theme-aware color picker featuring a smooth 2D Saturation/Value picker, Hue rainbow slider, Before/After swatch comparison, Hex and RGB/HSV scrubbing, and saved color swatches."
min_rustudio = "0.8.0"
platforms = ["desktop", "web"]

[contributes.visuals]
color_picker_style = "modern"
"#;

/// Sentinel script theme ID meaning "use Studio Settings > Script Editor colors".
pub const STUDIO_SETTINGS_SCRIPT_THEME_ID: &str = "studio-settings";

/// One embedded built-in addon package.
pub struct BuiltinAddon {
    pub manifest_toml: &'static str,
    pub files: &'static [(&'static str, &'static [u8])],
    /// Whether this built-in addon is enabled by default before user toggles.
    pub default_enabled: bool,
}

pub const BUILTIN_ADDONS: &[BuiltinAddon] = &[
    BuiltinAddon {
        manifest_toml: include_str!("../builtins/studio-dark/addon.toml"),
        files: &[
            (
                "themes/studio-dark.toml",
                include_bytes!("../builtins/studio-dark/themes/studio-dark.toml"),
            ),
            (
                "themes/studio-dark-script.toml",
                include_bytes!("../builtins/studio-dark/themes/studio-dark-script.toml"),
            ),
        ],
        default_enabled: true,
    },
    BuiltinAddon {
        manifest_toml: include_str!("../builtins/studio-light/addon.toml"),
        files: &[
            (
                "themes/studio-light.toml",
                include_bytes!("../builtins/studio-light/themes/studio-light.toml"),
            ),
            (
                "themes/studio-light-script.toml",
                include_bytes!("../builtins/studio-light/themes/studio-light-script.toml"),
            ),
        ],
        default_enabled: true,
    },
    BuiltinAddon {
        manifest_toml: include_str!("../builtins/high-contrast/addon.toml"),
        files: &[
            (
                "themes/high-contrast.toml",
                include_bytes!("../builtins/high-contrast/themes/high-contrast.toml"),
            ),
            (
                "themes/high-contrast-script.toml",
                include_bytes!("../builtins/high-contrast/themes/high-contrast-script.toml"),
            ),
        ],
        default_enabled: true,
    },
    BuiltinAddon {
        manifest_toml: include_str!("../builtins/retro-2013/addon.toml"),
        files: &[
            (
                "themes/retro-2013-ui.toml",
                include_bytes!("../builtins/retro-2013/themes/retro-2013-ui.toml"),
            ),
            (
                "themes/retro-2013-script.toml",
                include_bytes!("../builtins/retro-2013/themes/retro-2013-script.toml"),
            ),
            (
                "icons/retro-2013-icons.toml",
                include_bytes!("../builtins/retro-2013/icons/retro-2013-icons.toml"),
            ),
        ],
        default_enabled: true,
    },
    BuiltinAddon {
        manifest_toml: include_str!("../builtins/catppuccin-mocha/addon.toml"),
        files: &[
            (
                "themes/catppuccin-mocha-ui.toml",
                include_bytes!("../builtins/catppuccin-mocha/themes/catppuccin-mocha-ui.toml"),
            ),
            (
                "themes/catppuccin-mocha-script.toml",
                include_bytes!("../builtins/catppuccin-mocha/themes/catppuccin-mocha-script.toml"),
            ),
        ],
        default_enabled: true,
    },
    BuiltinAddon {
        manifest_toml: include_str!("../builtins/one-dark/addon.toml"),
        files: &[
            (
                "themes/one-dark-ui.toml",
                include_bytes!("../builtins/one-dark/themes/one-dark-ui.toml"),
            ),
            (
                "themes/one-dark-script.toml",
                include_bytes!("../builtins/one-dark/themes/one-dark-script.toml"),
            ),
        ],
        default_enabled: true,
    },
    BuiltinAddon {
        manifest_toml: include_str!("../builtins/rose-pine/addon.toml"),
        files: &[
            (
                "themes/rose-pine-ui.toml",
                include_bytes!("../builtins/rose-pine/themes/rose-pine-ui.toml"),
            ),
            (
                "themes/rose-pine-script.toml",
                include_bytes!("../builtins/rose-pine/themes/rose-pine-script.toml"),
            ),
        ],
        default_enabled: true,
    },
    BuiltinAddon {
        manifest_toml: include_str!("../builtins/rose-vampire/addon.toml"),
        files: &[
            (
                "themes/rose-vampire-ui.toml",
                include_bytes!("../builtins/rose-vampire/themes/rose-vampire-ui.toml"),
            ),
            (
                "themes/rose-vampire-script.toml",
                include_bytes!("../builtins/rose-vampire/themes/rose-vampire-script.toml"),
            ),
        ],
        default_enabled: true,
    },
    BuiltinAddon {
        manifest_toml: include_str!("../builtins/monokai/addon.toml"),
        files: &[(
            "themes/monokai-script.toml",
            include_bytes!("../builtins/monokai/themes/monokai-script.toml"),
        )],
        default_enabled: true,
    },
    BuiltinAddon {
        manifest_toml: include_str!("../builtins/luau-snippets/addon.toml"),
        files: &[(
            "snippets/luau.json",
            include_bytes!("../builtins/luau-snippets/snippets/luau.json"),
        )],
        // Opt-in by default so default autocomplete stays identical unless enabled.
        default_enabled: false,
    },
    BuiltinAddon {
        manifest_toml: include_str!("../builtins/vscode-keymap/addon.toml"),
        files: &[(
            "keymaps/vscode.toml",
            include_bytes!("../builtins/vscode-keymap/keymaps/vscode.toml"),
        )],
        default_enabled: true,
    },
    BuiltinAddon {
        manifest_toml: include_str!("../builtins/enhanced-forcefield/addon.toml"),
        files: &[],
        // Opt-in by default so base RusTudio stays WYSIWYG with Roblox Studio's ForceField.
        default_enabled: false,
    },
    BuiltinAddon {
        manifest_toml: MODERN_COLOR_PICKER_MANIFEST,
        files: &[],
        // Opt-in by default so base RusTudio keeps the classic Studio Select Color dialog.
        default_enabled: false,
    },
    BuiltinAddon {
        manifest_toml: include_str!("../builtins/studio-icons/addon.toml"),
        files: &[(
            "icons/studio-icons.toml",
            include_bytes!("../builtins/studio-icons/icons/studio-icons.toml"),
        )],
        default_enabled: true,
    },
    BuiltinAddon {
        manifest_toml: include_str!("../builtins/classic-studio-icons/addon.toml"),
        files: &[(
            "icons/classic-studio-icons.toml",
            include_bytes!("../builtins/classic-studio-icons/icons/classic-studio-icons.toml"),
        )],
        default_enabled: true,
    },
    BuiltinAddon {
        manifest_toml: include_str!("../builtins/vim-mode/addon.toml"),
        files: &[(
            "src/init.luau",
            include_bytes!("../builtins/vim-mode/src/init.luau"),
        )],
        default_enabled: false,
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AddonManifest, AddonRegistry, Appearance, ColorPickerStyleSpec, DiscoveryConfig, FontPack,
        ForceFieldStyleSpec, IconPack, KeymapPreset, Rgba, ScriptTheme, SnippetPack, UiTheme,
        parse_codepoints_txt,
    };

    fn relative_luminance(c: Rgba) -> f64 {
        let lin = |ch: u8| -> f64 {
            let s = ch as f64 / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.0[0]) + 0.7152 * lin(c.0[1]) + 0.0722 * lin(c.0[2])
    }

    fn contrast_ratio(a: Rgba, b: Rgba) -> f64 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn all_builtins_parse_cleanly_without_warnings() {
        for b in BUILTIN_ADDONS {
            let manifest = AddonManifest::parse_toml(b.manifest_toml)
                .expect("built-in addon.toml must be valid");
            let read_bytes = |rel: &str| -> Result<Vec<u8>, String> {
                b.files
                    .iter()
                    .find(|(p, _)| *p == rel)
                    .map(|(_, s)| s.to_vec())
                    .ok_or_else(|| format!("missing built-in file {rel} in {}", manifest.id))
            };
            let read = |rel: &str| -> &'static str {
                let bytes = b
                    .files
                    .iter()
                    .find(|(p, _)| *p == rel)
                    .map(|(_, s)| *s)
                    .unwrap_or_else(|| panic!("missing built-in file {rel} in {}", manifest.id));
                std::str::from_utf8(bytes).expect("utf-8 built-in asset")
            };
            for rel in &manifest.contributes.ui_themes {
                let (theme, warnings) =
                    UiTheme::parse_toml(read(rel), &manifest.id, &manifest.name).unwrap();
                assert!(
                    warnings.is_empty(),
                    "built-in {} UI theme warnings: {warnings:?}",
                    manifest.id
                );
                assert_eq!(theme.id, manifest.id);
            }
            for rel in &manifest.contributes.script_themes {
                let (theme, warnings) =
                    ScriptTheme::parse_toml(read(rel), &manifest.id, &manifest.name).unwrap();
                assert!(
                    warnings.is_empty(),
                    "built-in {} script theme warnings: {warnings:?}",
                    manifest.id
                );
                assert_eq!(theme.id, manifest.id);
            }
            for rel in &manifest.contributes.icon_packs {
                let (pack, warnings) =
                    IconPack::parse_toml(read(rel), &manifest.id, &manifest.name, read_bytes)
                        .unwrap();
                assert!(
                    warnings.is_empty(),
                    "built-in {} icon pack warnings: {warnings:?}",
                    manifest.id
                );
                assert_eq!(pack.id, manifest.id);
                assert!(
                    !pack.classes.is_empty() || !pack.ui.is_empty() || pack.studio_source.is_some(),
                    "built-in {} icon pack must define overrides or a studio_source",
                    manifest.id
                );
            }
            for rel in &manifest.contributes.font_packs {
                let (pack, warnings) =
                    FontPack::parse_toml(read(rel), &manifest.id, &manifest.name, read_bytes)
                        .unwrap();
                assert!(
                    warnings.is_empty(),
                    "built-in {} font pack warnings: {warnings:?}",
                    manifest.id
                );
                assert_eq!(pack.id, manifest.id);
            }
            for rel in &manifest.contributes.keymaps {
                let (km, warnings) =
                    KeymapPreset::parse_toml(read(rel), &manifest.id, &manifest.name).unwrap();
                assert!(
                    warnings.is_empty(),
                    "built-in {} keymap warnings: {warnings:?}",
                    manifest.id
                );
                assert_eq!(km.id, manifest.id);
            }
            for rel in &manifest.contributes.snippets {
                let (pack, warnings) =
                    SnippetPack::parse_json(read(rel), &manifest.id, &manifest.name).unwrap();
                assert!(
                    warnings.is_empty(),
                    "built-in {} snippet warnings: {warnings:?}",
                    manifest.id
                );
                assert!(!pack.snippets.is_empty());
            }
        }
    }

    #[test]
    fn builtin_studio_dark_matches_base_dark_exactly() {
        let dark_file = std::str::from_utf8(BUILTIN_ADDONS[0].files[0].1).unwrap();
        let (theme, warnings) =
            UiTheme::parse_toml(dark_file, DEFAULT_UI_THEME_ID, "Studio Dark").unwrap();
        assert!(warnings.is_empty());
        assert_eq!(theme, UiTheme::base_dark());
    }

    #[test]
    fn showcase_builtins_register_themes_and_icon_pack_cleanly() {
        let reg = AddonRegistry::discover(&DiscoveryConfig::builtins_only());
        assert!(
            reg.diagnostics().is_empty(),
            "built-in registry diagnostics: {:?}",
            reg.diagnostics()
        );

        for id in [
            RETRO_2013_ADDON_ID,
            CATPPUCCIN_MOCHA_ADDON_ID,
            ONE_DARK_ADDON_ID,
            ROSE_PINE_ADDON_ID,
            ROSE_VAMPIRE_ADDON_ID,
            MONOKAI_ADDON_ID,
        ] {
            let addon = reg
                .find_addon(id)
                .unwrap_or_else(|| panic!("missing showcase built-in addon {id}"));
            assert!(
                addon.default_enabled,
                "showcase built-in addon {id} should be enabled by default"
            );
        }

        // UI Themes
        let retro_ui = &reg.find_ui_theme(RETRO_2013_ADDON_ID).unwrap().theme;
        assert_eq!(retro_ui.appearance, Appearance::Light);
        assert_eq!(retro_ui.bg, Rgba::rgb(0xe8, 0xeb, 0xf0));
        assert_eq!(retro_ui.panel_alt, Rgba::rgb(0xd6, 0xdc, 0xe5));
        assert_eq!(retro_ui.select, Rgba::rgb(0x33, 0x99, 0xff));

        let mocha_ui = &reg.find_ui_theme(CATPPUCCIN_MOCHA_ADDON_ID).unwrap().theme;
        assert_eq!(mocha_ui.appearance, Appearance::Dark);
        assert_eq!(mocha_ui.bg, Rgba::rgb(0x11, 0x11, 0x1b));
        assert_eq!(mocha_ui.panel_dark, Rgba::rgb(0x18, 0x18, 0x25));
        assert_eq!(mocha_ui.panel, Rgba::rgb(0x1e, 0x1e, 0x2e));
        assert_eq!(mocha_ui.panel_alt, Rgba::rgb(0x31, 0x32, 0x44));
        assert_eq!(mocha_ui.text, Rgba::rgb(0xcd, 0xd6, 0xf4));
        assert_eq!(mocha_ui.text_dim, Rgba::rgb(0xa6, 0xad, 0xc8));
        assert_eq!(mocha_ui.accent, Rgba::rgb(0x89, 0xb4, 0xfa));
        assert_eq!(mocha_ui.select, Rgba::rgb(0xcb, 0xa6, 0xf7));

        let one_dark_ui = &reg.find_ui_theme(ONE_DARK_ADDON_ID).unwrap().theme;
        assert_eq!(one_dark_ui.appearance, Appearance::Dark);
        assert_eq!(one_dark_ui.bg, Rgba::rgb(0x21, 0x25, 0x2b));
        assert_eq!(one_dark_ui.panel, Rgba::rgb(0x28, 0x2c, 0x34));
        assert_eq!(one_dark_ui.panel_alt, Rgba::rgb(0x2c, 0x31, 0x3a));
        assert_eq!(one_dark_ui.accent, Rgba::rgb(0x61, 0xaf, 0xef));
        assert_eq!(one_dark_ui.text, Rgba::rgb(0xab, 0xb2, 0xbf));

        let rose_pine_ui = &reg.find_ui_theme(ROSE_PINE_ADDON_ID).unwrap().theme;
        assert_eq!(rose_pine_ui.appearance, Appearance::Dark);
        assert_eq!(rose_pine_ui.bg, Rgba::rgb(0x19, 0x17, 0x24));
        assert_eq!(rose_pine_ui.text, Rgba::rgb(0xe0, 0xde, 0xf4));
        assert_eq!(rose_pine_ui.accent, Rgba::rgb(0xeb, 0xbc, 0xba));
        assert!(reg.find_script_theme(ROSE_PINE_ADDON_ID).is_some());

        let rose_vampire_ui = &reg.find_ui_theme(ROSE_VAMPIRE_ADDON_ID).unwrap().theme;
        assert_eq!(rose_vampire_ui.appearance, Appearance::Dark);
        assert_eq!(rose_vampire_ui.bg, Rgba::rgb(0x0b, 0x0c, 0x12));
        assert_eq!(rose_vampire_ui.panel, Rgba::rgb(0x13, 0x16, 0x21));
        assert_eq!(rose_vampire_ui.text, Rgba::rgb(0xed, 0xe6, 0xec));
        assert_eq!(rose_vampire_ui.accent, Rgba::rgb(0xbe, 0x1e, 0x3c));
        assert_eq!(rose_vampire_ui.select, Rgba::rgb(0xe0, 0x3e, 0x5c));
        assert_eq!(rose_vampire_ui.select_bg, Rgba::rgb(0x3b, 0x13, 0x23));
        assert_eq!(rose_vampire_ui.info, Rgba::rgb(0x8f, 0xa8, 0xd6));

        let rose_vampire_script = &reg.find_script_theme(ROSE_VAMPIRE_ADDON_ID).unwrap().theme;
        assert_eq!(rose_vampire_script.appearance, Appearance::Dark);
        assert_eq!(rose_vampire_script.chrome.background, Rgba::rgb(0x0c, 0x0e, 0x15));
        assert_eq!(rose_vampire_script.tokens.keyword.color, Rgba::rgb(0xe0, 0x3e, 0x5c));
        assert!(rose_vampire_script.tokens.keyword.bold);
        assert!(rose_vampire_script.tokens.comment.italic);

        // Monokai contributes a script syntax theme only.
        assert!(reg.find_ui_theme(MONOKAI_ADDON_ID).is_none());

        // Script Syntax Themes
        let retro_script = &reg.find_script_theme(RETRO_2013_ADDON_ID).unwrap().theme;
        assert_eq!(retro_script.appearance, Appearance::Light);
        assert_eq!(retro_script.chrome.background, Rgba::rgb(0xff, 0xff, 0xff));
        assert_eq!(retro_script.tokens.keyword.color, Rgba::rgb(0x00, 0x00, 0xff));
        assert_eq!(retro_script.tokens.comment.color, Rgba::rgb(0x00, 0x80, 0x00));
        assert_eq!(retro_script.tokens.string.color, Rgba::rgb(0x80, 0x00, 0x80));
        assert_eq!(retro_script.tokens.number.color, Rgba::rgb(0x00, 0x80, 0x80));

        let mocha_script = &reg.find_script_theme(CATPPUCCIN_MOCHA_ADDON_ID).unwrap().theme;
        assert_eq!(mocha_script.appearance, Appearance::Dark);
        assert!(mocha_script.tokens.comment.italic);
        assert!(mocha_script.tokens.keyword.bold);
        assert_eq!(mocha_script.tokens.keyword.color, Rgba::rgb(0xcb, 0xa6, 0xf7));
        assert_eq!(mocha_script.tokens.number.color, Rgba::rgb(0xfa, 0xb3, 0x87));
        assert_eq!(mocha_script.tokens.string.color, Rgba::rgb(0xa6, 0xe3, 0xa1));
        assert_eq!(mocha_script.tokens.function_call.color, Rgba::rgb(0x89, 0xb4, 0xfa));
        assert_eq!(mocha_script.tokens.type_annotation.color, Rgba::rgb(0xf9, 0xe2, 0xaf));
        assert_eq!(mocha_script.tokens.operator.color, Rgba::rgb(0x89, 0xdc, 0xeb));
        assert_eq!(mocha_script.tokens.self_var.color, Rgba::rgb(0xf5, 0xe0, 0xdc));

        let one_dark_script = &reg.find_script_theme(ONE_DARK_ADDON_ID).unwrap().theme;
        assert_eq!(one_dark_script.appearance, Appearance::Dark);
        assert_eq!(one_dark_script.tokens.keyword.color, Rgba::rgb(0xc6, 0x78, 0xdd));
        assert_eq!(one_dark_script.tokens.string.color, Rgba::rgb(0x98, 0xc3, 0x79));
        assert_eq!(one_dark_script.tokens.number.color, Rgba::rgb(0xd1, 0x9a, 0x66));
        assert_eq!(one_dark_script.tokens.function_call.color, Rgba::rgb(0x61, 0xaf, 0xef));
        assert_eq!(one_dark_script.tokens.type_annotation.color, Rgba::rgb(0xe5, 0xc0, 0x7b));
        assert_eq!(one_dark_script.tokens.property.color, Rgba::rgb(0xe0, 0x6c, 0x75));
        assert_eq!(one_dark_script.tokens.self_var.color, Rgba::rgb(0xe0, 0x6c, 0x75));
        assert_eq!(one_dark_script.tokens.comment.color, Rgba::rgb(0x5c, 0x63, 0x70));
        assert!(one_dark_script.tokens.comment.italic);

        let monokai_script = &reg.find_script_theme(MONOKAI_ADDON_ID).unwrap().theme;
        assert_eq!(monokai_script.appearance, Appearance::Dark);
        assert_eq!(monokai_script.chrome.background, Rgba::rgb(0x27, 0x28, 0x22));
        assert_eq!(monokai_script.tokens.keyword.color, Rgba::rgb(0xf9, 0x26, 0x72));
        assert_eq!(monokai_script.tokens.operator.color, Rgba::rgb(0xf9, 0x26, 0x72));
        assert_eq!(monokai_script.tokens.function_call.color, Rgba::rgb(0xa6, 0xe2, 0x2e));
        assert_eq!(monokai_script.tokens.string.color, Rgba::rgb(0xe6, 0xdb, 0x74));
        assert_eq!(monokai_script.tokens.number.color, Rgba::rgb(0xae, 0x81, 0xff));
        assert_eq!(monokai_script.tokens.bool_nil.color, Rgba::rgb(0xae, 0x81, 0xff));
        assert_eq!(monokai_script.tokens.type_annotation.color, Rgba::rgb(0x66, 0xd9, 0xef));
        assert!(monokai_script.tokens.type_annotation.italic);
        assert_eq!(monokai_script.tokens.comment.color, Rgba::rgb(0x75, 0x71, 0x5e));
        assert!(monokai_script.tokens.comment.italic);

        // Classic Class Colors icon pack
        let icon_pack = &reg.find_icon_pack(RETRO_2013_ADDON_ID).unwrap().pack;
        assert_eq!(icon_pack.name, "Classic Class Colors");
        for class_name in [
            "Part",
            "Model",
            "Folder",
            "Script",
            "LocalScript",
            "ModuleScript",
            "Workspace",
            "Lighting",
            "StarterGui",
            "ReplicatedStorage",
            "ServerScriptService",
            "Humanoid",
            "Sound",
            "PointLight",
            "Camera",
            "Terrain",
        ] {
            let ov = icon_pack
                .classes
                .get(class_name)
                .unwrap_or_else(|| panic!("missing icon override for class {class_name}"));
            assert!(ov.glyph.is_some(), "class {class_name} missing glyph");
            assert!(ov.color.is_some(), "class {class_name} missing color");
        }
    }

    #[test]
    fn builtin_icon_pack_glyphs_exist_in_bundled_tabler_fonts() {
        let outline = parse_codepoints_txt(include_str!("../../../assets/tabler/codepoints.txt"));
        let filled =
            parse_codepoints_txt(include_str!("../../../assets/tabler/codepoints-filled.txt"));
        let drawn = ["rs-model", "rs-virtual-controller"];

        let has_tabler_glyph = |name: &str| -> bool {
            if drawn.contains(&name) {
                return true;
            }
            match name.strip_suffix("-filled") {
                Some(base) => filled.contains_key(base),
                None => outline.contains_key(name),
            }
        };

        let reg = AddonRegistry::discover(&DiscoveryConfig::builtins_only());
        assert!(!reg.icon_packs().is_empty());
        for entry in reg.icon_packs() {
            for (class_name, ov) in &entry.pack.classes {
                if let Some(g) = &ov.glyph {
                    assert!(
                        has_tabler_glyph(g),
                        "icon pack {} class {} references unknown Tabler glyph {:?}",
                        entry.pack.id,
                        class_name,
                        g
                    );
                }
            }
            for (ui_name, ov) in &entry.pack.ui {
                if let Some(g) = &ov.glyph {
                    assert!(
                        has_tabler_glyph(g),
                        "icon pack {} ui {} references unknown Tabler glyph {:?}",
                        entry.pack.id,
                        ui_name,
                        g
                    );
                }
            }
        }
    }

    #[test]
    fn builtin_themes_have_readable_contrast() {
        let reg = AddonRegistry::discover(&DiscoveryConfig::builtins_only());
        for entry in reg.ui_themes() {
            let t = &entry.theme;
            let text_on_panel = contrast_ratio(t.text, t.panel);
            let text_on_bg = contrast_ratio(t.text, t.bg);
            let text_on_panel_dark = contrast_ratio(t.text, t.panel_dark);
            let dim_on_panel = contrast_ratio(t.text_dim, t.panel);
            assert!(
                text_on_panel >= 6.0,
                "{}: text on panel contrast {text_on_panel:.2} < 6.0",
                t.id
            );
            assert!(
                text_on_bg >= 6.0,
                "{}: text on bg contrast {text_on_bg:.2} < 6.0",
                t.id
            );
            assert!(
                text_on_panel_dark >= 6.0,
                "{}: text on panel_dark contrast {text_on_panel_dark:.2} < 6.0",
                t.id
            );
            assert!(
                dim_on_panel >= 3.5,
                "{}: text_dim on panel contrast {dim_on_panel:.2} < 3.5",
                t.id
            );
            let info_on_panel = contrast_ratio(t.info, t.panel);
            assert!(
                info_on_panel >= 4.5,
                "{}: info on panel contrast {info_on_panel:.2} < 4.5",
                t.id
            );
            if t.appearance == Appearance::Dark {
                let sel = contrast_ratio(t.selection_text, t.select_bg);
                assert!(
                    sel >= 6.5,
                    "{}: selection_text on select_bg contrast {sel:.2} < 6.5",
                    t.id
                );
            } else {
                let sel_row = contrast_ratio(t.text, t.select_bg);
                assert!(
                    sel_row >= 6.5,
                    "{}: text on select_bg contrast {sel_row:.2} < 6.5",
                    t.id
                );
            }
        }

        for entry in reg.script_themes() {
            let t = &entry.theme;
            let plain_on_bg = contrast_ratio(t.tokens.plain.color, t.chrome.background);
            let ac_primary = contrast_ratio(t.autocomplete.primary_text, t.autocomplete.menu_bg);
            assert!(
                plain_on_bg >= 6.0,
                "{}: plain token on editor bg contrast {plain_on_bg:.2} < 6.0",
                t.id
            );
            assert!(
                ac_primary >= 6.0,
                "{}: autocomplete primary_text on menu_bg contrast {ac_primary:.2} < 6.0",
                t.id
            );
        }
    }

    #[test]
    fn builtin_enhanced_forcefield_is_registered_valid_and_disabled_by_default() {
        let reg = AddonRegistry::discover(&DiscoveryConfig::builtins_only());
        assert!(
            reg.diagnostics().is_empty(),
            "built-in registry diagnostics: {:?}",
            reg.diagnostics()
        );
        let addon = reg
            .find_addon(ENHANCED_FORCEFIELD_ADDON_ID)
            .expect("built-in Enhanced ForceField addon must be registered");
        assert_eq!(addon.manifest.id, "rustudio.enhanced-forcefield");
        assert_eq!(addon.manifest.name, "Enhanced ForceField");
        assert_eq!(addon.manifest.version, "1.0.0");
        assert_eq!(addon.manifest.author, "RusTudio");
        assert!(!addon.default_enabled, "Enhanced ForceField must be disabled by default");
        assert!(addon.manifest.contributes.has_any());
        assert_eq!(
            addon.manifest.contributes.visuals.parsed_forcefield_style(),
            Some(ForceFieldStyleSpec::Enhanced)
        );
        assert!(addon.manifest.supports_current_platform());
    }

    #[test]
    fn builtin_modern_color_picker_is_registered_valid_and_disabled_by_default() {
        let reg = AddonRegistry::discover(&DiscoveryConfig::builtins_only());
        assert!(
            reg.diagnostics().is_empty(),
            "built-in registry diagnostics: {:?}",
            reg.diagnostics()
        );
        let addon = reg
            .find_addon(MODERN_COLOR_PICKER_ADDON_ID)
            .expect("built-in Modern Color Picker addon must be registered");
        assert_eq!(addon.manifest.id, "rustudio.modern-color-picker");
        assert_eq!(addon.manifest.name, "Modern Color Picker");
        assert_eq!(addon.manifest.version, "1.0.0");
        assert_eq!(addon.manifest.author, "RusTudio");
        assert!(
            !addon.default_enabled,
            "Modern Color Picker must be disabled by default"
        );
        assert!(addon.manifest.contributes.has_any());
        assert!(!addon.manifest.contributes.visuals.is_empty());
        assert_eq!(
            addon.manifest.contributes.visuals.parsed_color_picker_style(),
            Some(ColorPickerStyleSpec::Modern)
        );
        assert!(addon.manifest.supports_current_platform());
    }
}
