//! Declarative Keymap Preset (`keymaps/*.toml`) schema and parser.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A declarative keymap preset mapping RusTudio action IDs to shortcut strings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeymapPreset {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Action ID -> list of shortcut strings (`[]` or `[""]` means explicitly unbound).
    pub bindings: BTreeMap<String, Vec<String>>,
}

impl KeymapPreset {
    /// Parses a keymap TOML document.
    pub fn parse_toml(
        src: &str,
        fallback_id: &str,
        fallback_name: &str,
    ) -> Result<(Self, Vec<String>), String> {
        let raw: RawKeymapFile =
            toml::from_str(src).map_err(|e| format!("invalid keymap TOML: {e}"))?;
        let id = raw
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fallback_id.to_string());
        let name = raw
            .name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fallback_name.to_string());
        let description = raw.description.unwrap_or_default();

        let mut warnings = Vec::new();
        let mut bindings = BTreeMap::new();

        for (action_id, spec) in raw.bindings {
            let trimmed_id = action_id.trim();
            if trimmed_id.is_empty() {
                warnings.push("bindings: skipped empty action id".into());
                continue;
            }
            let list = match spec {
                RawBindingSpec::One(s) => {
                    let t = s.trim();
                    if t.is_empty() {
                        Vec::new()
                    } else {
                        vec![t.to_string()]
                    }
                }
                RawBindingSpec::Many(v) => v
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect(),
            };
            bindings.insert(trimmed_id.to_string(), list);
        }

        Ok((
            Self {
                id,
                name,
                description,
                bindings,
            },
            warnings,
        ))
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawKeymapFile {
    id: Option<String>,
    name: Option<String>,
    description: Option<String>,
    bindings: BTreeMap<String, RawBindingSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawBindingSpec {
    One(String),
    Many(Vec<String>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_multi_and_unbind_keymap_entries() {
        let src = r#"
id = "acme.vscode"
name = "VS Code"
description = "VS Code editing shortcuts"

[bindings]
"script.find" = "Ctrl+F"
"script.duplicate_line_down" = ["Shift+Alt+Down", "Ctrl+Shift+D"]
"script.close_tab" = ""
"#;
        let (km, warnings) = KeymapPreset::parse_toml(src, "fb", "FB").unwrap();
        assert!(warnings.is_empty());
        assert_eq!(km.id, "acme.vscode");
        assert_eq!(km.bindings["script.find"], vec!["Ctrl+F"]);
        assert_eq!(
            km.bindings["script.duplicate_line_down"],
            vec!["Shift+Alt+Down", "Ctrl+Shift+D"]
        );
        assert!(km.bindings["script.close_tab"].is_empty());
    }
}
