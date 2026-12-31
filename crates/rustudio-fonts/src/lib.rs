//! The fonts built into rustudio, there even without Studio content or system
//! fonts: egui's own and the Tabler icons (MIT, https://tabler.io/icons;
//! assets/tabler, credited in CREDITS.md). Studio's fonts and addon font packs
//! go on top of these in rustudio-engine's ti.rs.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use epaint::text::{FontData, FontDefinitions};
use epaint::FontFamily;

pub const OUTLINE: &[u8] = include_bytes!("../../../assets/tabler/tabler-icons.ttf");
pub const FILLED: &[u8] = include_bytes!("../../../assets/tabler/tabler-icons-filled.ttf");

fn table(text: &'static str) -> HashMap<&'static str, char> {
    text.lines()
        .filter_map(|l| {
            let (n, c) = l.split_once(' ')?;
            Some((n, char::from_u32(u32::from_str_radix(c, 16).ok()?)?))
        })
        .collect()
}

/// The code points of the outline icons, by name.
pub fn outline() -> &'static HashMap<&'static str, char> {
    static T: OnceLock<HashMap<&'static str, char>> = OnceLock::new();
    T.get_or_init(|| table(include_str!("../../../assets/tabler/codepoints.txt")))
}

/// The code points of the filled icons, by name (without "-filled").
pub fn filled() -> &'static HashMap<&'static str, char> {
    static T: OnceLock<HashMap<&'static str, char>> = OnceLock::new();
    T.get_or_init(|| table(include_str!("../../../assets/tabler/codepoints-filled.txt")))
}

/// The built-in glyph and font family for an icon name ("cube", "player-play-filled").
pub fn glyph(name: &str) -> Option<(char, FontFamily)> {
    match name.strip_suffix("-filled") {
        Some(n) => filled()
            .get(n)
            .map(|c| (*c, FontFamily::Name("tabler-filled".into()))),
        None => outline()
            .get(name)
            .map(|c| (*c, FontFamily::Name("tabler".into()))),
    }
}

/// Fonts available even without Studio content or system fonts.
pub fn bundled_fonts() -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    // Egui already embeds Hack for monospace. Reuse its arrows and symbols
    // when the proportional and emoji faces have no matching glyph.
    let symbols = defs.families[&FontFamily::Monospace][0].clone();
    defs.families.entry(FontFamily::Proportional).or_default().push(symbols);
    defs.font_data.insert(
        "tabler".into(),
        Arc::new(FontData::from_static(OUTLINE)),
    );
    defs.font_data.insert(
        "tabler-filled".into(),
        Arc::new(FontData::from_static(FILLED)),
    );
    defs.families
        .insert(FontFamily::Name("tabler".into()), vec!["tabler".into()]);
    defs.families.insert(
        FontFamily::Name("tabler-filled".into()),
        vec!["tabler-filled".into()],
    );
    // Custom addon icon font families default to falling back to Tabler.
    defs.families
        .insert(FontFamily::Name("addon-icon".into()), vec!["tabler".into()]);
    defs.families.insert(
        FontFamily::Name("addon-icon-filled".into()),
        vec!["tabler-filled".into()],
    );
    defs
}
