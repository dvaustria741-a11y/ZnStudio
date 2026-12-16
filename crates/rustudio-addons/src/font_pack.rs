//! Declarative Font Pack (`fonts/pack.toml`) schema and parser.

use serde::Deserialize;

use crate::manifest::validate_relative_path;

/// Resolved declarative font pack ready to apply via `ti::install_with_overrides`.
#[derive(Clone, Debug, PartialEq)]
pub struct FontPack {
    pub id: String,
    pub name: String,
    pub ui_regular: Option<Vec<u8>>,
    pub ui_medium: Option<Vec<u8>>,
    pub ui_bold: Option<Vec<u8>>,
    pub code_regular: Option<Vec<u8>>,
    pub code_bold: Option<Vec<u8>>,
    pub ui_scale: Option<f32>,
    pub code_line_height: Option<f32>,
}

impl FontPack {
    /// Parses `fonts/pack.toml` and loads referenced `.ttf` / `.otf` assets via `read_bytes`.
    pub fn parse_toml<F>(
        src: &str,
        fallback_id: &str,
        fallback_name: &str,
        mut read_bytes: F,
    ) -> Result<(Self, Vec<String>), String>
    where
        F: FnMut(&str) -> Result<Vec<u8>, String>,
    {
        let raw: RawFontPackFile =
            toml::from_str(src).map_err(|e| format!("invalid font pack TOML: {e}"))?;
        let id = raw
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fallback_id.to_string());
        let name = raw
            .name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fallback_name.to_string());

        let mut warnings = Vec::new();
        let mut load_font = |field: &str, rel: Option<String>| -> Option<Vec<u8>> {
            let rel = rel.filter(|s| !s.trim().is_empty())?;
            if let Err(e) = validate_relative_path(field, &rel) {
                warnings.push(e);
                return None;
            }
            match read_bytes(&rel) {
                Ok(bytes) if !bytes.is_empty() => Some(bytes),
                Ok(_) => {
                    warnings.push(format!("{field}: {rel:?} is empty"));
                    None
                }
                Err(e) => {
                    warnings.push(format!("{field}: {e}"));
                    None
                }
            }
        };

        let ui_regular = load_font("fonts.ui_regular", raw.fonts.ui_regular.or(raw.ui_regular));
        let ui_medium = load_font("fonts.ui_medium", raw.fonts.ui_medium.or(raw.ui_medium));
        let ui_bold = load_font("fonts.ui_bold", raw.fonts.ui_bold.or(raw.ui_bold));
        let code_regular = load_font(
            "fonts.code_regular",
            raw.fonts.code_regular.or(raw.code_regular),
        );
        let code_bold = load_font("fonts.code_bold", raw.fonts.code_bold.or(raw.code_bold));

        let ui_scale = raw.ui_scale.and_then(|s| {
            if s.is_finite() && (0.75..=1.5).contains(&s) {
                Some(s)
            } else {
                warnings.push(format!("ui_scale: {s} out of range 0.75..=1.5"));
                None
            }
        });
        let code_line_height = raw.code_line_height.and_then(|h| {
            if h.is_finite() && (0.8..=2.0).contains(&h) {
                Some(h)
            } else {
                warnings.push(format!("code_line_height: {h} out of range 0.8..=2.0"));
                None
            }
        });

        Ok((
            Self {
                id,
                name,
                ui_regular,
                ui_medium,
                ui_bold,
                code_regular,
                code_bold,
                ui_scale,
                code_line_height,
            },
            warnings,
        ))
    }

    pub fn font_count(&self) -> usize {
        [
            self.ui_regular.is_some(),
            self.ui_medium.is_some(),
            self.ui_bold.is_some(),
            self.code_regular.is_some(),
            self.code_bold.is_some(),
        ]
        .into_iter()
        .filter(|&b| b)
        .count()
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawFontPackFile {
    id: Option<String>,
    name: Option<String>,
    ui_scale: Option<f32>,
    code_line_height: Option<f32>,
    ui_regular: Option<String>,
    ui_medium: Option<String>,
    ui_bold: Option<String>,
    code_regular: Option<String>,
    code_bold: Option<String>,
    fonts: RawFontSlots,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawFontSlots {
    ui_regular: Option<String>,
    ui_medium: Option<String>,
    ui_bold: Option<String>,
    code_regular: Option<String>,
    code_bold: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_font_pack_and_validates_paths_and_ranges() {
        let src = r#"
id = "acme.fonts"
name = "Inter + JetBrains"
ui_scale = 1.05
code_line_height = 5.0

[fonts]
ui_regular = "fonts/Inter.ttf"
code_regular = "fonts/JBMono.ttf"
code_bold = "../escape.ttf"
"#;
        let (pack, warnings) = FontPack::parse_toml(src, "fb", "FB", |rel| match rel {
            "fonts/Inter.ttf" => Ok(vec![1, 2, 3]),
            "fonts/JBMono.ttf" => Ok(vec![4, 5, 6]),
            _ => Err("missing".into()),
        })
        .unwrap();

        assert_eq!(pack.id, "acme.fonts");
        assert_eq!(pack.font_count(), 2);
        assert_eq!(pack.ui_regular.as_deref(), Some(&[1, 2, 3][..]));
        assert_eq!(pack.code_regular.as_deref(), Some(&[4, 5, 6][..]));
        assert!(pack.code_bold.is_none());
        assert_eq!(pack.ui_scale, Some(1.05));
        assert_eq!(pack.code_line_height, None);
        assert_eq!(warnings.len(), 2);
    }
}
