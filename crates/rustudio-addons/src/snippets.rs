//! VS Code-compatible declarative Snippet Pack (`snippets/*.json`) parser.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// One code snippet definition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnippetEntry {
    pub name: String,
    pub prefixes: Vec<String>,
    pub body: String,
    pub description: String,
}

/// Collection of snippets contributed by one file inside an addon.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnippetPack {
    pub id: String,
    pub name: String,
    pub snippets: Vec<SnippetEntry>,
}

impl SnippetPack {
    /// Parses a VS Code-compatible snippet JSON file (`{ "Name": { "prefix", "body", "description" } }`).
    /// Tolerates `//` single-line comments outside strings for convenience.
    pub fn parse_json(
        src: &str,
        fallback_id: &str,
        fallback_name: &str,
    ) -> Result<(Self, Vec<String>), String> {
        let cleaned = strip_json_line_comments(src);
        let raw: BTreeMap<String, RawSnippet> =
            serde_json::from_str(&cleaned).map_err(|e| format!("invalid snippet JSON: {e}"))?;

        let mut warnings = Vec::new();
        let mut snippets = Vec::new();

        for (name, entry) in raw {
            let prefixes: Vec<String> = match entry.prefix {
                RawStringOrVec::One(s) => {
                    let t = s.trim();
                    if t.is_empty() {
                        Vec::new()
                    } else {
                        vec![t.to_string()]
                    }
                }
                RawStringOrVec::Many(list) => list
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect(),
            };
            if prefixes.is_empty() {
                warnings.push(format!("snippet {name:?}: missing non-empty `prefix`; skipped"));
                continue;
            }
            let body = match entry.body {
                RawStringOrVec::One(s) => s,
                RawStringOrVec::Many(lines) => lines.join("\n"),
            };
            if body.is_empty() {
                warnings.push(format!("snippet {name:?}: empty `body`; skipped"));
                continue;
            }
            let description = entry.description.unwrap_or_else(|| name.clone());
            snippets.push(SnippetEntry {
                name,
                prefixes,
                body,
                description,
            });
        }

        Ok((
            Self {
                id: fallback_id.to_string(),
                name: fallback_name.to_string(),
                snippets,
            },
            warnings,
        ))
    }
}

#[derive(Debug, Deserialize)]
struct RawSnippet {
    prefix: RawStringOrVec,
    body: RawStringOrVec,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawStringOrVec {
    One(String),
    Many(Vec<String>),
}

fn strip_json_line_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;

    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            continue;
        }
        if c == '/' && chars.peek() == Some(&'/') {
            for next in chars.by_ref() {
                if next == '\n' {
                    out.push('\n');
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vscode_snippet_json_variants() {
        let src = r#"{
            // Luau function snippet
            "Local Function": {
                "prefix": ["lfn", "localfn"],
                "body": [
                    "local function ${1:name}(${2:args})",
                    "\t$0",
                    "end"
                ],
                "description": "Declare a local function"
            },
            "Print": {
                "prefix": "pr",
                "body": "print(${1:msg})$0"
            }
        }"#;
        let (pack, warnings) = SnippetPack::parse_json(src, "test.snips", "Test").unwrap();
        assert!(warnings.is_empty());
        assert_eq!(pack.snippets.len(), 2);
        let lfn = pack.snippets.iter().find(|s| s.name == "Local Function").unwrap();
        assert_eq!(lfn.prefixes, vec!["lfn", "localfn"]);
        assert_eq!(lfn.body, "local function ${1:name}(${2:args})\n\t$0\nend");
        assert_eq!(lfn.description, "Declare a local function");
        let pr = pack.snippets.iter().find(|s| s.name == "Print").unwrap();
        assert_eq!(pr.prefixes, vec!["pr"]);
        assert_eq!(pr.body, "print(${1:msg})$0");
        assert_eq!(pr.description, "Print");
    }
}
