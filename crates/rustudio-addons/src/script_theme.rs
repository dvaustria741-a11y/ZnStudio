//! Declarative Script Editor syntax theme TOML schema and base fallbacks.

use serde::{Deserialize, Serialize};

use crate::ui_theme::{Appearance, Rgba};

/// Styling for a single syntax token kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenStyle {
    pub color: Rgba,
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub underline: bool,
}

impl TokenStyle {
    pub const fn color(color: Rgba) -> Self {
        Self {
            color,
            italic: false,
            bold: false,
            underline: false,
        }
    }

    pub const fn italic(color: Rgba) -> Self {
        Self {
            color,
            italic: true,
            bold: false,
            underline: false,
        }
    }

    pub const fn bold(color: Rgba) -> Self {
        Self {
            color,
            italic: false,
            bold: true,
            underline: false,
        }
    }
}

/// Token styles for every Luau syntax token category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptTokenPalette {
    pub plain: TokenStyle,
    pub keyword: TokenStyle,
    pub bool_nil: TokenStyle,
    pub type_keyword: TokenStyle,
    pub global: TokenStyle,
    pub function_call: TokenStyle,
    pub method_call: TokenStyle,
    pub property: TokenStyle,
    pub self_var: TokenStyle,
    pub string: TokenStyle,
    pub string_escape: TokenStyle,
    pub number: TokenStyle,
    pub comment: TokenStyle,
    pub operator: TokenStyle,
    pub bracket: TokenStyle,
    pub type_annotation: TokenStyle,
}

/// Editor canvas, gutter, guide, diff, and diagnostic chrome colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptChromeColors {
    pub background: Rgba,
    pub gutter_bg: Rgba,
    pub gutter_fg: Rgba,
    pub gutter_active_fg: Rgba,
    pub active_line_bg: Rgba,
    pub indent_guide: Rgba,
    pub indent_guide_active: Rgba,
    pub bracket_match_bg: Rgba,
    pub search_match_bg: Rgba,
    pub search_active_bg: Rgba,
    pub diag_error_bg: Rgba,
    pub diag_warn_bg: Rgba,
    pub diff_added: Rgba,
    pub diff_modified: Rgba,
    pub diff_removed: Rgba,
    pub overview_thumb: Rgba,
    pub overview_caret: Rgba,
}

/// Autocomplete popup chrome and per-kind badge colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptAutocompleteColors {
    pub menu_bg: Rgba,
    pub selected_bg: Rgba,
    pub primary_text: Rgba,
    pub secondary_text: Rgba,
    pub selected_text: Rgba,
    pub kind_keyword: Rgba,
    pub kind_local: Rgba,
    pub kind_function: Rgba,
    pub kind_method: Rgba,
    pub kind_property: Rgba,
    pub kind_event: Rgba,
    pub kind_service: Rgba,
    pub kind_class: Rgba,
    pub kind_enum: Rgba,
    pub kind_enum_item: Rgba,
    pub kind_instance: Rgba,
    pub kind_global: Rgba,
    pub kind_field: Rgba,
    pub kind_type: Rgba,
    pub kind_plugin: Rgba,
    pub kind_snippet: Rgba,
}

/// Complete resolved Script Editor syntax & chrome theme.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptTheme {
    pub id: String,
    pub name: String,
    pub appearance: Appearance,
    pub tokens: ScriptTokenPalette,
    pub chrome: ScriptChromeColors,
    pub autocomplete: ScriptAutocompleteColors,
}

impl ScriptTheme {
    /// Default Studio Dark script syntax theme.
    pub fn base_dark() -> Self {
        Self {
            id: "rustudio.studio-dark".into(),
            name: "Studio Dark".into(),
            appearance: Appearance::Dark,
            tokens: ScriptTokenPalette {
                plain: TokenStyle::color(Rgba::rgb(204, 204, 204)),
                keyword: TokenStyle::color(Rgba::rgb(248, 109, 124)),
                bool_nil: TokenStyle::color(Rgba::rgb(255, 198, 0)),
                type_keyword: TokenStyle::color(Rgba::rgb(248, 109, 124)),
                global: TokenStyle::color(Rgba::rgb(132, 214, 247)),
                function_call: TokenStyle::color(Rgba::rgb(253, 251, 172)),
                method_call: TokenStyle::color(Rgba::rgb(253, 251, 172)),
                property: TokenStyle::color(Rgba::rgb(97, 161, 241)),
                self_var: TokenStyle::color(Rgba::rgb(248, 109, 124)),
                string: TokenStyle::color(Rgba::rgb(173, 241, 149)),
                string_escape: TokenStyle::color(Rgba::rgb(255, 198, 109)),
                number: TokenStyle::color(Rgba::rgb(255, 198, 0)),
                comment: TokenStyle::italic(Rgba::rgb(102, 102, 102)),
                operator: TokenStyle::color(Rgba::rgb(204, 204, 204)),
                bracket: TokenStyle::color(Rgba::rgb(178, 184, 198)),
                type_annotation: TokenStyle::color(Rgba::rgb(132, 214, 247)),
            },
            chrome: ScriptChromeColors {
                background: Rgba::rgb(37, 37, 37),
                gutter_bg: Rgba::rgb(32, 34, 39),
                gutter_fg: Rgba::rgb(125, 127, 132),
                gutter_active_fg: Rgba::rgb(222, 223, 226),
                active_line_bg: Rgba::rgba(255, 255, 255, 10),
                indent_guide: Rgba::rgba(255, 255, 255, 16),
                indent_guide_active: Rgba::rgba(120, 170, 255, 42),
                bracket_match_bg: Rgba::rgba(110, 175, 255, 58),
                search_match_bg: Rgba::rgba(90, 165, 255, 48),
                search_active_bg: Rgba::rgba(245, 185, 65, 95),
                diag_error_bg: Rgba::rgba(240, 96, 86, 26),
                diag_warn_bg: Rgba::rgba(240, 190, 70, 20),
                diff_added: Rgba::rgb(78, 201, 120),
                diff_modified: Rgba::rgb(78, 161, 255),
                diff_removed: Rgba::rgb(224, 90, 90),
                overview_thumb: Rgba::rgba(185, 200, 230, 100),
                overview_caret: Rgba::rgba(235, 240, 255, 210),
            },
            autocomplete: ScriptAutocompleteColors {
                menu_bg: Rgba::rgb(25, 26, 31),
                selected_bg: Rgba::rgb(0, 39, 184),
                primary_text: Rgba::rgb(255, 255, 255),
                secondary_text: Rgba::rgb(106, 111, 129),
                selected_text: Rgba::rgb(255, 255, 255),
                kind_keyword: Rgba::rgb(235, 121, 115),
                kind_local: Rgba::rgb(156, 206, 255),
                kind_function: Rgba::rgb(250, 228, 170),
                kind_method: Rgba::rgb(198, 152, 255),
                kind_property: Rgba::rgb(112, 160, 255),
                kind_event: Rgba::rgb(245, 178, 72),
                kind_service: Rgba::rgb(82, 204, 156),
                kind_class: Rgba::rgb(92, 196, 232),
                kind_enum: Rgba::rgb(142, 214, 134),
                kind_enum_item: Rgba::rgb(168, 224, 160),
                kind_instance: Rgba::rgb(104, 214, 190),
                kind_global: Rgba::rgb(143, 180, 255),
                kind_field: Rgba::rgb(142, 196, 240),
                kind_type: Rgba::rgb(82, 139, 255),
                kind_plugin: Rgba::rgb(232, 134, 214),
                kind_snippet: Rgba::rgb(130, 210, 175),
            },
        }
    }

    /// Crisp Studio Light script syntax theme.
    pub fn base_light() -> Self {
        Self {
            id: "rustudio.studio-light".into(),
            name: "Studio Light".into(),
            appearance: Appearance::Light,
            tokens: ScriptTokenPalette {
                plain: TokenStyle::color(Rgba::rgb(31, 35, 40)),
                keyword: TokenStyle::bold(Rgba::rgb(0, 92, 197)),
                bool_nil: TokenStyle::bold(Rgba::rgb(0, 116, 166)),
                type_keyword: TokenStyle::bold(Rgba::rgb(130, 80, 223)),
                global: TokenStyle::color(Rgba::rgb(5, 80, 174)),
                function_call: TokenStyle::color(Rgba::rgb(111, 66, 193)),
                method_call: TokenStyle::color(Rgba::rgb(111, 66, 193)),
                property: TokenStyle::color(Rgba::rgb(17, 99, 139)),
                self_var: TokenStyle::italic(Rgba::rgb(176, 42, 55)),
                string: TokenStyle::color(Rgba::rgb(17, 122, 65)),
                string_escape: TokenStyle::color(Rgba::rgb(179, 98, 0)),
                number: TokenStyle::color(Rgba::rgb(0, 118, 128)),
                comment: TokenStyle::italic(Rgba::rgb(106, 115, 125)),
                operator: TokenStyle::color(Rgba::rgb(87, 96, 106)),
                bracket: TokenStyle::color(Rgba::rgb(98, 106, 116)),
                type_annotation: TokenStyle::color(Rgba::rgb(11, 114, 133)),
            },
            chrome: ScriptChromeColors {
                background: Rgba::rgb(255, 255, 255),
                gutter_bg: Rgba::rgb(243, 245, 248),
                gutter_fg: Rgba::rgb(122, 130, 142),
                gutter_active_fg: Rgba::rgb(27, 29, 34),
                active_line_bg: Rgba::rgba(29, 91, 255, 14),
                indent_guide: Rgba::rgba(0, 0, 0, 22),
                indent_guide_active: Rgba::rgba(29, 91, 255, 76),
                bracket_match_bg: Rgba::rgba(29, 91, 255, 42),
                search_match_bg: Rgba::rgba(29, 120, 255, 40),
                search_active_bg: Rgba::rgba(235, 160, 20, 95),
                diag_error_bg: Rgba::rgba(204, 43, 43, 28),
                diag_warn_bg: Rgba::rgba(196, 132, 0, 28),
                diff_added: Rgba::rgb(34, 150, 74),
                diff_modified: Rgba::rgb(29, 114, 232),
                diff_removed: Rgba::rgb(204, 48, 48),
                overview_thumb: Rgba::rgba(60, 72, 95, 95),
                overview_caret: Rgba::rgba(29, 91, 255, 210),
            },
            autocomplete: ScriptAutocompleteColors {
                menu_bg: Rgba::rgb(255, 255, 255),
                selected_bg: Rgba::rgb(204, 226, 255),
                primary_text: Rgba::rgb(27, 29, 34),
                secondary_text: Rgba::rgb(92, 98, 112),
                selected_text: Rgba::rgb(17, 24, 39),
                kind_keyword: Rgba::rgb(185, 46, 56),
                kind_local: Rgba::rgb(26, 95, 180),
                kind_function: Rgba::rgb(136, 78, 0),
                kind_method: Rgba::rgb(111, 66, 193),
                kind_property: Rgba::rgb(19, 100, 178),
                kind_event: Rgba::rgb(176, 98, 0),
                kind_service: Rgba::rgb(18, 126, 86),
                kind_class: Rgba::rgb(12, 116, 158),
                kind_enum: Rgba::rgb(34, 126, 52),
                kind_enum_item: Rgba::rgb(46, 138, 62),
                kind_instance: Rgba::rgb(16, 126, 112),
                kind_global: Rgba::rgb(35, 86, 186),
                kind_field: Rgba::rgb(24, 102, 156),
                kind_type: Rgba::rgb(29, 78, 216),
                kind_plugin: Rgba::rgb(164, 46, 146),
                kind_snippet: Rgba::rgb(20, 128, 92),
            },
        }
    }

    pub fn base_for(appearance: Appearance) -> Self {
        match appearance {
            Appearance::Dark => Self::base_dark(),
            Appearance::Light => Self::base_light(),
        }
    }

    /// Parses a Script Theme TOML document with graceful base-appearance fallback.
    pub fn parse_toml(
        src: &str,
        fallback_id: &str,
        fallback_name: &str,
    ) -> Result<(Self, Vec<String>), String> {
        let raw: RawScriptThemeFile =
            toml::from_str(src).map_err(|e| format!("invalid script theme TOML: {e}"))?;
        let appearance = raw.appearance.unwrap_or(Appearance::Dark);
        let mut theme = Self::base_for(appearance);
        theme.id = raw
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fallback_id.to_string());
        theme.name = raw
            .name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fallback_name.to_string());

        let mut warnings = Vec::new();

        let mut apply_tok = |field: &str, spec: &Option<RawTokenStyle>, dst: &mut TokenStyle| {
            let Some(spec) = spec else { return };
            match spec {
                RawTokenStyle::Hex(s) => match Rgba::parse_hex(s) {
                    Ok(c) => dst.color = c,
                    Err(e) => warnings.push(format!("tokens.{field}: {e} (using base fallback)")),
                },
                RawTokenStyle::Detailed(d) => {
                    if let Some(s) = &d.color {
                        match Rgba::parse_hex(s) {
                            Ok(c) => dst.color = c,
                            Err(e) => warnings
                                .push(format!("tokens.{field}.color: {e} (using base fallback)")),
                        }
                    }
                    if let Some(b) = d.italic {
                        dst.italic = b;
                    }
                    if let Some(b) = d.bold {
                        dst.bold = b;
                    }
                    if let Some(b) = d.underline {
                        dst.underline = b;
                    }
                }
            }
        };

        let t = &raw.tokens;
        apply_tok("plain", &t.plain, &mut theme.tokens.plain);
        apply_tok("keyword", &t.keyword, &mut theme.tokens.keyword);
        apply_tok("bool_nil", &t.bool_nil, &mut theme.tokens.bool_nil);
        apply_tok("type_keyword", &t.type_keyword, &mut theme.tokens.type_keyword);
        apply_tok("global", &t.global, &mut theme.tokens.global);
        apply_tok("function_call", &t.function_call, &mut theme.tokens.function_call);
        apply_tok("method_call", &t.method_call, &mut theme.tokens.method_call);
        apply_tok("property", &t.property, &mut theme.tokens.property);
        apply_tok("self_var", &t.self_var, &mut theme.tokens.self_var);
        apply_tok("string", &t.string, &mut theme.tokens.string);
        apply_tok("string_escape", &t.string_escape, &mut theme.tokens.string_escape);
        apply_tok("number", &t.number, &mut theme.tokens.number);
        apply_tok("comment", &t.comment, &mut theme.tokens.comment);
        apply_tok("operator", &t.operator, &mut theme.tokens.operator);
        apply_tok("bracket", &t.bracket, &mut theme.tokens.bracket);
        apply_tok(
            "type_annotation",
            &t.type_annotation,
            &mut theme.tokens.type_annotation,
        );

        let mut apply_col = |section: &str, field: &str, raw_val: &Option<String>, dst: &mut Rgba| {
            if let Some(s) = raw_val {
                match Rgba::parse_hex(s) {
                    Ok(c) => *dst = c,
                    Err(e) => {
                        warnings.push(format!("{section}.{field}: {e} (using base fallback)"))
                    }
                }
            }
        };

        let ch = &raw.chrome;
        apply_col("chrome", "background", &ch.background, &mut theme.chrome.background);
        apply_col("chrome", "gutter_bg", &ch.gutter_bg, &mut theme.chrome.gutter_bg);
        apply_col("chrome", "gutter_fg", &ch.gutter_fg, &mut theme.chrome.gutter_fg);
        apply_col(
            "chrome",
            "gutter_active_fg",
            &ch.gutter_active_fg,
            &mut theme.chrome.gutter_active_fg,
        );
        apply_col(
            "chrome",
            "active_line_bg",
            &ch.active_line_bg,
            &mut theme.chrome.active_line_bg,
        );
        apply_col("chrome", "indent_guide", &ch.indent_guide, &mut theme.chrome.indent_guide);
        apply_col(
            "chrome",
            "indent_guide_active",
            &ch.indent_guide_active,
            &mut theme.chrome.indent_guide_active,
        );
        apply_col(
            "chrome",
            "bracket_match_bg",
            &ch.bracket_match_bg,
            &mut theme.chrome.bracket_match_bg,
        );
        apply_col(
            "chrome",
            "search_match_bg",
            &ch.search_match_bg,
            &mut theme.chrome.search_match_bg,
        );
        apply_col(
            "chrome",
            "search_active_bg",
            &ch.search_active_bg,
            &mut theme.chrome.search_active_bg,
        );
        apply_col(
            "chrome",
            "diag_error_bg",
            &ch.diag_error_bg,
            &mut theme.chrome.diag_error_bg,
        );
        apply_col(
            "chrome",
            "diag_warn_bg",
            &ch.diag_warn_bg,
            &mut theme.chrome.diag_warn_bg,
        );
        apply_col("chrome", "diff_added", &ch.diff_added, &mut theme.chrome.diff_added);
        apply_col("chrome", "diff_modified", &ch.diff_modified, &mut theme.chrome.diff_modified);
        apply_col("chrome", "diff_removed", &ch.diff_removed, &mut theme.chrome.diff_removed);
        apply_col(
            "chrome",
            "overview_thumb",
            &ch.overview_thumb,
            &mut theme.chrome.overview_thumb,
        );
        apply_col(
            "chrome",
            "overview_caret",
            &ch.overview_caret,
            &mut theme.chrome.overview_caret,
        );

        let ac = &raw.autocomplete;
        apply_col("autocomplete", "menu_bg", &ac.menu_bg, &mut theme.autocomplete.menu_bg);
        apply_col(
            "autocomplete",
            "selected_bg",
            &ac.selected_bg,
            &mut theme.autocomplete.selected_bg,
        );
        apply_col(
            "autocomplete",
            "primary_text",
            &ac.primary_text,
            &mut theme.autocomplete.primary_text,
        );
        apply_col(
            "autocomplete",
            "secondary_text",
            &ac.secondary_text,
            &mut theme.autocomplete.secondary_text,
        );
        apply_col(
            "autocomplete",
            "selected_text",
            &ac.selected_text,
            &mut theme.autocomplete.selected_text,
        );
        apply_col(
            "autocomplete",
            "kind_keyword",
            &ac.kind_keyword,
            &mut theme.autocomplete.kind_keyword,
        );
        apply_col(
            "autocomplete",
            "kind_local",
            &ac.kind_local,
            &mut theme.autocomplete.kind_local,
        );
        apply_col(
            "autocomplete",
            "kind_function",
            &ac.kind_function,
            &mut theme.autocomplete.kind_function,
        );
        apply_col(
            "autocomplete",
            "kind_method",
            &ac.kind_method,
            &mut theme.autocomplete.kind_method,
        );
        apply_col(
            "autocomplete",
            "kind_property",
            &ac.kind_property,
            &mut theme.autocomplete.kind_property,
        );
        apply_col(
            "autocomplete",
            "kind_event",
            &ac.kind_event,
            &mut theme.autocomplete.kind_event,
        );
        apply_col(
            "autocomplete",
            "kind_service",
            &ac.kind_service,
            &mut theme.autocomplete.kind_service,
        );
        apply_col(
            "autocomplete",
            "kind_class",
            &ac.kind_class,
            &mut theme.autocomplete.kind_class,
        );
        apply_col(
            "autocomplete",
            "kind_enum",
            &ac.kind_enum,
            &mut theme.autocomplete.kind_enum,
        );
        apply_col(
            "autocomplete",
            "kind_enum_item",
            &ac.kind_enum_item,
            &mut theme.autocomplete.kind_enum_item,
        );
        apply_col(
            "autocomplete",
            "kind_instance",
            &ac.kind_instance,
            &mut theme.autocomplete.kind_instance,
        );
        apply_col(
            "autocomplete",
            "kind_global",
            &ac.kind_global,
            &mut theme.autocomplete.kind_global,
        );
        apply_col(
            "autocomplete",
            "kind_field",
            &ac.kind_field,
            &mut theme.autocomplete.kind_field,
        );
        apply_col(
            "autocomplete",
            "kind_type",
            &ac.kind_type,
            &mut theme.autocomplete.kind_type,
        );
        apply_col(
            "autocomplete",
            "kind_plugin",
            &ac.kind_plugin,
            &mut theme.autocomplete.kind_plugin,
        );
        apply_col(
            "autocomplete",
            "kind_snippet",
            &ac.kind_snippet,
            &mut theme.autocomplete.kind_snippet,
        );

        Ok((theme, warnings))
    }

    /// Serializes this Script Editor theme into a clean TOML document
    /// compatible with [`ScriptTheme::parse_toml`].
    pub fn to_toml(&self) -> String {
        use std::fmt::Write as _;

        let mut out = String::with_capacity(2048);
        let appearance = match self.appearance {
            Appearance::Dark => "dark",
            Appearance::Light => "light",
        };
        let _ = writeln!(out, "id = {}", toml_quote(&self.id));
        let _ = writeln!(out, "name = {}", toml_quote(&self.name));
        let _ = writeln!(out, "appearance = \"{appearance}\"");
        let _ = writeln!(out);
        let _ = writeln!(out, "[tokens]");
        let t = &self.tokens;
        let tokens: [(&str, TokenStyle); 16] = [
            ("plain", t.plain),
            ("keyword", t.keyword),
            ("bool_nil", t.bool_nil),
            ("type_keyword", t.type_keyword),
            ("global", t.global),
            ("function_call", t.function_call),
            ("method_call", t.method_call),
            ("property", t.property),
            ("self_var", t.self_var),
            ("string", t.string),
            ("string_escape", t.string_escape),
            ("number", t.number),
            ("comment", t.comment),
            ("operator", t.operator),
            ("bracket", t.bracket),
            ("type_annotation", t.type_annotation),
        ];
        for (k, st) in tokens {
            if st.italic || st.bold || st.underline {
                let mut parts = vec![format!("color = \"{}\"", st.color.to_hex())];
                if st.italic {
                    parts.push("italic = true".into());
                }
                if st.bold {
                    parts.push("bold = true".into());
                }
                if st.underline {
                    parts.push("underline = true".into());
                }
                let _ = writeln!(out, "{k} = {{ {} }}", parts.join(", "));
            } else {
                let _ = writeln!(out, "{k} = \"{}\"", st.color.to_hex());
            }
        }
        let _ = writeln!(out);
        let _ = writeln!(out, "[chrome]");
        let ch = &self.chrome;
        let chrome: [(&str, Rgba); 17] = [
            ("background", ch.background),
            ("gutter_bg", ch.gutter_bg),
            ("gutter_fg", ch.gutter_fg),
            ("gutter_active_fg", ch.gutter_active_fg),
            ("active_line_bg", ch.active_line_bg),
            ("indent_guide", ch.indent_guide),
            ("indent_guide_active", ch.indent_guide_active),
            ("bracket_match_bg", ch.bracket_match_bg),
            ("search_match_bg", ch.search_match_bg),
            ("search_active_bg", ch.search_active_bg),
            ("diag_error_bg", ch.diag_error_bg),
            ("diag_warn_bg", ch.diag_warn_bg),
            ("diff_added", ch.diff_added),
            ("diff_modified", ch.diff_modified),
            ("diff_removed", ch.diff_removed),
            ("overview_thumb", ch.overview_thumb),
            ("overview_caret", ch.overview_caret),
        ];
        for (k, c) in chrome {
            let _ = writeln!(out, "{k} = \"{}\"", c.to_hex());
        }
        let _ = writeln!(out);
        let _ = writeln!(out, "[autocomplete]");
        let ac = &self.autocomplete;
        let autocomplete: [(&str, Rgba); 21] = [
            ("menu_bg", ac.menu_bg),
            ("selected_bg", ac.selected_bg),
            ("primary_text", ac.primary_text),
            ("secondary_text", ac.secondary_text),
            ("selected_text", ac.selected_text),
            ("kind_keyword", ac.kind_keyword),
            ("kind_local", ac.kind_local),
            ("kind_function", ac.kind_function),
            ("kind_method", ac.kind_method),
            ("kind_property", ac.kind_property),
            ("kind_event", ac.kind_event),
            ("kind_service", ac.kind_service),
            ("kind_class", ac.kind_class),
            ("kind_enum", ac.kind_enum),
            ("kind_enum_item", ac.kind_enum_item),
            ("kind_instance", ac.kind_instance),
            ("kind_global", ac.kind_global),
            ("kind_field", ac.kind_field),
            ("kind_type", ac.kind_type),
            ("kind_plugin", ac.kind_plugin),
            ("kind_snippet", ac.kind_snippet),
        ];
        for (k, c) in autocomplete {
            let _ = writeln!(out, "{k} = \"{}\"", c.to_hex());
        }
        out
    }
}

fn toml_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawTokenStyle {
    Hex(String),
    Detailed(RawTokenStyleTable),
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawTokenStyleTable {
    color: Option<String>,
    italic: Option<bool>,
    bold: Option<bool>,
    underline: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawScriptThemeFile {
    id: Option<String>,
    name: Option<String>,
    appearance: Option<Appearance>,
    tokens: RawTokens,
    chrome: RawChrome,
    autocomplete: RawAutocomplete,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawTokens {
    plain: Option<RawTokenStyle>,
    keyword: Option<RawTokenStyle>,
    bool_nil: Option<RawTokenStyle>,
    type_keyword: Option<RawTokenStyle>,
    global: Option<RawTokenStyle>,
    function_call: Option<RawTokenStyle>,
    method_call: Option<RawTokenStyle>,
    property: Option<RawTokenStyle>,
    self_var: Option<RawTokenStyle>,
    string: Option<RawTokenStyle>,
    string_escape: Option<RawTokenStyle>,
    number: Option<RawTokenStyle>,
    comment: Option<RawTokenStyle>,
    operator: Option<RawTokenStyle>,
    bracket: Option<RawTokenStyle>,
    type_annotation: Option<RawTokenStyle>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawChrome {
    background: Option<String>,
    gutter_bg: Option<String>,
    gutter_fg: Option<String>,
    gutter_active_fg: Option<String>,
    active_line_bg: Option<String>,
    indent_guide: Option<String>,
    indent_guide_active: Option<String>,
    bracket_match_bg: Option<String>,
    search_match_bg: Option<String>,
    search_active_bg: Option<String>,
    diag_error_bg: Option<String>,
    diag_warn_bg: Option<String>,
    diff_added: Option<String>,
    diff_modified: Option<String>,
    diff_removed: Option<String>,
    overview_thumb: Option<String>,
    overview_caret: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawAutocomplete {
    menu_bg: Option<String>,
    selected_bg: Option<String>,
    primary_text: Option<String>,
    secondary_text: Option<String>,
    selected_text: Option<String>,
    kind_keyword: Option<String>,
    kind_local: Option<String>,
    kind_function: Option<String>,
    kind_method: Option<String>,
    kind_property: Option<String>,
    kind_event: Option<String>,
    kind_service: Option<String>,
    kind_class: Option<String>,
    kind_enum: Option<String>,
    kind_enum_item: Option<String>,
    kind_instance: Option<String>,
    kind_global: Option<String>,
    kind_field: Option<String>,
    kind_type: Option<String>,
    kind_plugin: Option<String>,
    kind_snippet: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_and_detailed_token_styles_with_fallbacks() {
        let src = r##"
name = "Mocha Syntax"
appearance = "dark"

[tokens]
keyword = { color = "#cba6f7", bold = true }
comment = { color = "#6c7086", italic = true, underline = true }
string = "#a6e3a1"
number = "bad-hex"

[chrome]
background = "#1e1e2e"
active_line_bg = "#31324480"

[autocomplete]
menu_bg = "#181825"
kind_snippet = "#94e2d5"
"##;
        let (theme, warnings) = ScriptTheme::parse_toml(src, "cat.mocha", "Fallback").unwrap();
        assert_eq!(theme.id, "cat.mocha");
        assert_eq!(theme.name, "Mocha Syntax");
        assert_eq!(theme.tokens.keyword.color, Rgba::rgb(0xcb, 0xa6, 0xf7));
        assert!(theme.tokens.keyword.bold);
        assert!(!theme.tokens.keyword.italic);
        assert_eq!(theme.tokens.comment.color, Rgba::rgb(0x6c, 0x70, 0x86));
        assert!(theme.tokens.comment.italic);
        assert!(theme.tokens.comment.underline);
        assert_eq!(theme.tokens.string.color, Rgba::rgb(0xa6, 0xe3, 0xa1));
        assert_eq!(theme.tokens.number, ScriptTheme::base_dark().tokens.number);
        assert_eq!(theme.chrome.background, Rgba::rgb(0x1e, 0x1e, 0x2e));
        assert_eq!(
            theme.chrome.active_line_bg,
            Rgba::rgba(0x31, 0x32, 0x44, 0x80)
        );
        assert_eq!(theme.autocomplete.menu_bg, Rgba::rgb(0x18, 0x18, 0x25));
        assert_eq!(theme.autocomplete.kind_snippet, Rgba::rgb(0x94, 0xe2, 0xd5));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("tokens.number"));
    }

    #[test]
    fn to_toml_round_trips_all_fields() {
        let mut original = ScriptTheme::base_dark();
        original.id = "custom.crimson-script".into();
        original.name = "Crimson \"Script\"".into();
        original.tokens.keyword = TokenStyle {
            color: Rgba::rgb(0xbe, 0x1e, 0x3c),
            italic: false,
            bold: true,
            underline: false,
        };
        original.tokens.comment = TokenStyle {
            color: Rgba::rgb(0x8a, 0x86, 0x9c),
            italic: true,
            bold: false,
            underline: true,
        };
        original.chrome.background = Rgba::rgb(0x13, 0x16, 0x21);
        original.chrome.active_line_bg = Rgba::rgba(0x26, 0x20, 0x33, 0x99);
        original.autocomplete.selected_bg = Rgba::rgb(0x4b, 0x18, 0x26);

        let toml_src = original.to_toml();
        let (parsed, warnings) = ScriptTheme::parse_toml(&toml_src, "fallback", "Fallback").unwrap();
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(parsed, original);
    }
}
