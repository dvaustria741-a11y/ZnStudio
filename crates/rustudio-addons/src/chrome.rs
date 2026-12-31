//! Optional editor chrome in UI theme TOML. Themes supply data, never drawing code.
use crate::Rgba;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Menu,
    Rail,
    Ribbon,
    Status,
    Caption,
    Band,
    Control,
    Selection,
    Hover,
    Pressed,
    Field,
    Welcome,
    Nav,
    Card,
    CardHover,
    Gutter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Ink(pub Rgba);

impl TryFrom<String> for Ink {
    type Error = String;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Rgba::parse_hex(&s).map(Self)
    }
}
impl From<Ink> for String {
    fn from(value: Ink) -> String {
        value.0.to_hex()
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Trail {
    pub shift: f32,
    pub slope: f32,
    pub width: f32,
    pub color: Ink,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Brush {
    pub colors: Vec<Ink>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stops: Vec<f32>,
    pub horizontal: bool,
    pub rim: Option<Ink>,
    pub bottom: Option<Ink>,
    pub border: Option<Ink>,
    pub radius: u8,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub trails: Vec<Trail>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Shadow {
    pub offset: [i8; 2],
    pub blur: u8,
    pub spread: u8,
    pub color: Ink,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Chrome {
    pub native_frame: bool,
    pub cover_thumbnails: bool,
    pub card_rim: Option<Ink>,
    pub card_divider: Option<Ink>,
    pub popup_shadow: Option<Shadow>,
    pub window_border: Option<Ink>,
    pub control_border: Option<Ink>,
    pub hover_border: Option<Ink>,
    pub open_border: Option<Ink>,
    pub open_fill: Option<Ink>,
    pub surfaces: BTreeMap<Role, Brush>,
}

impl Chrome {
    pub(crate) fn parse(value: toml::Value, warnings: &mut Vec<String>) -> Self {
        let mut result: Self = match value.try_into() {
            Ok(style) => style,
            Err(err) => {
                warnings.push(format!("chrome: {err} (using standard chrome)"));
                return Self::default();
            }
        };
        result.surfaces.retain(|role, b| {
            let valid = (1..=16).contains(&b.colors.len())
                && (b.stops.is_empty()
                    || (b.stops.len() == b.colors.len()
                        && b.stops.first() == Some(&0.0)
                        && b.stops.last() == Some(&1.0)
                        && b.stops.windows(2).all(|v| v[0] < v[1])))
                && b.trails.len() <= 8
                && b.trails.iter().all(|t| {
                    (-1.0..=1.0).contains(&t.shift)
                        && (-2.0..=2.0).contains(&t.slope)
                        && t.width > 0.0
                        && t.width <= 1.0
                });
            if !valid {
                warnings.push(format!(
                    "chrome.surfaces.{role:?}: invalid colors, stops or trails (skipping brush)"
                ));
            }
            valid
        });
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::UiTheme;

    #[test]
    fn arbitrary_theme_round_trip() {
        let text = r##"
id = "example.sunrise"
appearance = "light"
[chrome]
native_frame = true
[chrome.surfaces.menu]
horizontal = true
colors = ["#123", "#abcd", "#ffffff"]
stops = [0.0, 0.19, 1.0]
[chrome.surfaces.selection]
colors = ["#bb0099"]
"##;
        let (t, warnings) = UiTheme::parse_toml(text, "example", "Example").unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(t.chrome.native_frame);
        assert_eq!(
            t.chrome.surfaces[&Role::Menu].colors[1].0.0,
            [170, 187, 204, 221]
        );
        let (copy, warnings) = UiTheme::parse_toml(&t.to_toml(), "", "").unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(copy.chrome, t.chrome);
        assert!(!UiTheme::base_dark().to_toml().contains("[chrome"));
    }

    #[test]
    fn malformed_brush_does_not_poison_the_palette() {
        let text = r##"
[chrome.surfaces.card]
colors = ["#123", "#fff", "#222"]
stops = [0.0, nan, 1.0]
[chrome.surfaces.menu]
colors = ["#123"]
"##;
        let (t, warnings) = UiTheme::parse_toml(text, "a", "b").unwrap();
        assert_eq!(warnings.len(), 1);
        assert_eq!(t.chrome.surfaces.len(), 1);
        assert!(t.chrome.surfaces.contains_key(&Role::Menu));
        for invalid in ["éa", "invalid", "#fffzzz"] {
            let (t, w) =
                UiTheme::parse_toml(&format!("[chrome]\nwindow_border = '{invalid}'"), "x", "X")
                    .unwrap();
            assert!(!w.is_empty());
            assert_eq!(t.chrome, Chrome::default());
        }
    }
}
