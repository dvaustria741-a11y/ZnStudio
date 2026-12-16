//! Declarative Icon Pack (`icons/pack.toml`) schema and parser.

use std::collections::HashMap;
use std::sync::Arc;

use serde::Deserialize;

use crate::manifest::validate_relative_path;
use crate::ui_theme::Rgba;

/// One class, family, or UI icon override entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IconOverride {
    /// Replacement icon glyph name (resolved through custom icon font or Tabler).
    pub glyph: Option<String>,
    /// Replacement tint color.
    pub color: Option<Rgba>,
    /// Relative path to a custom PNG/JPEG bitmap icon inside the addon package.
    pub image: Option<String>,
}

/// Optional custom vector icon font override (falls back to bundled Tabler for unmapped glyphs).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IconFontSpec {
    pub outline_ttf: Option<Vec<u8>>,
    pub outline_codepoints: HashMap<String, char>,
    pub filled_ttf: Option<Vec<u8>>,
    pub filled_codepoints: HashMap<String, char>,
}

/// Optional local Roblox Studio icon set loaded dynamically at runtime
/// (never bundled into the addon archive).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StudioIconSource {
    /// Modern Studio icons (`content/studio_svg_textures/Shared/`), adapting
    /// automatically between Dark and Light variants with the active UI theme.
    Modern,
    /// Classic legacy 16x16 Explorer class icon sprite sheet
    /// (`content/textures/ClassImages.PNG` indexed by `ReflectionMetadata.xml`).
    Classic,
}

impl StudioIconSource {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "modern" => Some(Self::Modern),
            "classic" => Some(Self::Classic),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Modern => "Modern",
            Self::Classic => "Classic",
        }
    }
}

/// Resolved declarative icon pack ready to apply to `ti` and `icons`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IconPack {
    pub id: String,
    pub name: String,
    /// Optional runtime Studio asset source (`modern` or `classic`).
    pub studio_source: Option<StudioIconSource>,
    pub font: IconFontSpec,
    /// Roblox class or base-family overrides (e.g. `Script`, `Part`, `BasePart`).
    pub classes: HashMap<String, IconOverride>,
    /// Editor UI icon overrides keyed by icon name (e.g. `player-play-filled`, `folder`).
    pub ui: HashMap<String, IconOverride>,
    /// Loaded bitmap image bytes keyed by relative path referenced from `classes` / `ui`.
    pub images: HashMap<String, Arc<[u8]>>,
}

/// Parses a `name hex_codepoint` codepoints table (matching `assets/tabler/codepoints.txt`).
pub fn parse_codepoints_txt(text: &str) -> HashMap<String, char> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (name, hex) = line.split_once(char::is_whitespace)?;
            let hex = hex.trim().strip_prefix("0x").or_else(|| hex.trim().strip_prefix("0X")).unwrap_or(hex.trim());
            let cp = u32::from_str_radix(hex, 16).ok()?;
            let ch = char::from_u32(cp)?;
            Some((name.trim().to_string(), ch))
        })
        .collect()
}

impl IconPack {
    /// Parses `icons/pack.toml` and loads any referenced font/image assets via `read_bytes`.
    pub fn parse_toml<F>(
        src: &str,
        fallback_id: &str,
        fallback_name: &str,
        mut read_bytes: F,
    ) -> Result<(Self, Vec<String>), String>
    where
        F: FnMut(&str) -> Result<Vec<u8>, String>,
    {
        let raw: RawIconPackFile =
            toml::from_str(src).map_err(|e| format!("invalid icon pack TOML: {e}"))?;
        let id = raw
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fallback_id.to_string());
        let name = raw
            .name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fallback_name.to_string());

        let mut warnings = Vec::new();
        let studio_source = match raw.studio_source.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(raw_src) => match StudioIconSource::parse(raw_src) {
                Some(parsed) => Some(parsed),
                None => {
                    warnings.push(format!(
                        "studio_source: unknown value '{raw_src}' (expected 'modern' or 'classic')"
                    ));
                    None
                }
            },
        };
        let mut font = IconFontSpec::default();

        if let Some(f) = raw.font {
            if let Some(rel) = f.outline_ttf {
                match validate_relative_path("font.outline_ttf", &rel).and_then(|()| read_bytes(&rel)) {
                    Ok(bytes) => font.outline_ttf = Some(bytes),
                    Err(e) => warnings.push(format!("font.outline_ttf: {e}")),
                }
            }
            if let Some(rel) = f.outline_codepoints {
                match validate_relative_path("font.outline_codepoints", &rel)
                    .and_then(|()| read_bytes(&rel))
                {
                    Ok(bytes) => match String::from_utf8(bytes) {
                        Ok(txt) => font.outline_codepoints = parse_codepoints_txt(&txt),
                        Err(e) => warnings.push(format!("font.outline_codepoints: non-UTF-8 ({e})")),
                    },
                    Err(e) => warnings.push(format!("font.outline_codepoints: {e}")),
                }
            }
            if let Some(rel) = f.filled_ttf {
                match validate_relative_path("font.filled_ttf", &rel).and_then(|()| read_bytes(&rel)) {
                    Ok(bytes) => font.filled_ttf = Some(bytes),
                    Err(e) => warnings.push(format!("font.filled_ttf: {e}")),
                }
            }
            if let Some(rel) = f.filled_codepoints {
                match validate_relative_path("font.filled_codepoints", &rel)
                    .and_then(|()| read_bytes(&rel))
                {
                    Ok(bytes) => match String::from_utf8(bytes) {
                        Ok(txt) => font.filled_codepoints = parse_codepoints_txt(&txt),
                        Err(e) => warnings.push(format!("font.filled_codepoints: non-UTF-8 ({e})")),
                    },
                    Err(e) => warnings.push(format!("font.filled_codepoints: {e}")),
                }
            }
        }

        let mut images: HashMap<String, Arc<[u8]>> = HashMap::new();
        let mut parse_entries = |section: &str, raw_map: HashMap<String, RawIconEntry>| {
            let mut out = HashMap::new();
            for (key, entry) in raw_map {
                let mut ov = IconOverride::default();
                if let Some(g) = entry.glyph.filter(|s| !s.trim().is_empty()) {
                    ov.glyph = Some(g);
                }
                if let Some(c) = entry.color {
                    match Rgba::parse_hex(&c) {
                        Ok(rgba) => ov.color = Some(rgba),
                        Err(e) => warnings.push(format!("{section}.{key}.color: {e}")),
                    }
                }
                if let Some(img_rel) = entry.image.filter(|s| !s.trim().is_empty()) {
                    match validate_relative_path(&format!("{section}.{key}.image"), &img_rel) {
                        Ok(()) => {
                            if !images.contains_key(&img_rel) {
                                match read_bytes(&img_rel) {
                                    Ok(bytes) => {
                                        images.insert(img_rel.clone(), Arc::from(bytes));
                                        ov.image = Some(img_rel);
                                    }
                                    Err(e) => {
                                        warnings.push(format!("{section}.{key}.image: {e}"));
                                    }
                                }
                            } else {
                                ov.image = Some(img_rel);
                            }
                        }
                        Err(e) => warnings.push(e),
                    }
                }
                if ov.glyph.is_some() || ov.color.is_some() || ov.image.is_some() {
                    out.insert(key, ov);
                }
            }
            out
        };

        let classes = parse_entries("classes", raw.classes);
        let ui = parse_entries("ui", raw.ui);

        Ok((
            Self {
                id,
                name,
                studio_source,
                font,
                classes,
                ui,
                images,
            },
            warnings,
        ))
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawIconPackFile {
    id: Option<String>,
    name: Option<String>,
    studio_source: Option<String>,
    font: Option<RawIconFont>,
    classes: HashMap<String, RawIconEntry>,
    ui: HashMap<String, RawIconEntry>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawIconFont {
    outline_ttf: Option<String>,
    outline_codepoints: Option<String>,
    filled_ttf: Option<String>,
    filled_codepoints: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawIconEntry {
    glyph: Option<String>,
    color: Option<String>,
    image: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_icon_pack_classes_ui_and_custom_font() {
        let src = r##"
id = "acme.icons"
name = "Acme Icons"

[font]
outline_ttf = "icons/custom.ttf"
outline_codepoints = "icons/codepoints.txt"

[classes]
Script = { glyph = "brand-lua", color = "#a6e3a1" }
Part = { image = "icons/part.png" }
BadPath = { image = "../escape.png" }

[ui]
"player-play-filled" = { glyph = "play", color = "#89b4fa" }
"##;
        let (pack, warnings) = IconPack::parse_toml(src, "fallback", "Fallback", |rel| match rel {
            "icons/custom.ttf" => Ok(vec![0, 1, 2, 3]),
            "icons/codepoints.txt" => Ok(b"brand-lua ea01\nplay ea02\n".to_vec()),
            "icons/part.png" => Ok(vec![0x89, b'P', b'N', b'G']),
            _ => Err(format!("missing {rel}")),
        })
        .unwrap();

        assert_eq!(pack.id, "acme.icons");
        assert_eq!(pack.name, "Acme Icons");
        assert_eq!(pack.font.outline_ttf.as_deref(), Some(&[0, 1, 2, 3][..]));
        assert_eq!(pack.font.outline_codepoints.get("brand-lua"), char::from_u32(0xea01).as_ref());
        assert_eq!(pack.classes["Script"].glyph.as_deref(), Some("brand-lua"));
        assert_eq!(pack.classes["Script"].color, Some(Rgba::rgb(0xa6, 0xe3, 0xa1)));
        assert_eq!(pack.classes["Part"].image.as_deref(), Some("icons/part.png"));
        assert!(pack.images.contains_key("icons/part.png"));
        assert_eq!(pack.ui["player-play-filled"].glyph.as_deref(), Some("play"));
        assert!(!pack.classes.contains_key("BadPath"));
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn parses_studio_icon_sources_and_warns_on_unknown() {
        let (modern, w1) = IconPack::parse_toml(
            "id = \"a.modern\"\nname = \"Modern\"\nstudio_source = \"modern\"\n",
            "f",
            "F",
            |_| Err("unused".into()),
        )
        .unwrap();
        assert!(w1.is_empty());
        assert_eq!(modern.studio_source, Some(StudioIconSource::Modern));

        let (classic, w2) = IconPack::parse_toml(
            "id = \"a.classic\"\nname = \"Classic\"\nstudio_source = \"CLASSIC\"\n",
            "f",
            "F",
            |_| Err("unused".into()),
        )
        .unwrap();
        assert!(w2.is_empty());
        assert_eq!(classic.studio_source, Some(StudioIconSource::Classic));

        let (bad, w3) = IconPack::parse_toml(
            "id = \"a.bad\"\nname = \"Bad\"\nstudio_source = \"retro99\"\n",
            "f",
            "F",
            |_| Err("unused".into()),
        )
        .unwrap();
        assert_eq!(bad.studio_source, None);
        assert_eq!(w3.len(), 1);
    }
}
