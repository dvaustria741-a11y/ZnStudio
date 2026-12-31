//! Runtime loader & cache for local Roblox Studio icon assets
//! (`StudioIconSource::Modern` and `StudioIconSource::Classic`).
//!
//! No proprietary Studio icons are embedded in the repository; all textures and
//! metadata are read lazily at runtime from the user's local Studio content
//! directory via `rustudio_core::assets::read_studio_file` / `read_studio_text`.
//! When local Studio assets are unavailable (e.g. on Web or without a local
//! install), every resolver returns `None` and RusTudio falls back cleanly to
//! its bundled Tabler icon set.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use rustudio_addons::StudioIconSource;

static MODERN_CLASS_CACHE: OnceLock<RwLock<HashMap<(bool, String), Option<Arc<[u8]>>>>> =
    OnceLock::new();
static MODERN_RIBBON_CACHE: OnceLock<RwLock<HashMap<(bool, String), Option<Arc<[u8]>>>>> =
    OnceLock::new();
static STUDIO_AC_CACHE: OnceLock<RwLock<HashMap<(bool, String), Option<Arc<[u8]>>>>> =
    OnceLock::new();
static CLASSIC_SHEET: OnceLock<Option<Arc<[u8]>>> = OnceLock::new();
static CLASSIC_INDICES: OnceLock<HashMap<String, u32>> = OnceLock::new();
static MODERN_AVAILABLE: OnceLock<bool> = OnceLock::new();

fn read_studio_arc(rel: &str) -> Option<Arc<[u8]>> {
    let v = rustudio_core::assets::read_studio_file(rel)?;
    Some(Arc::from(v.as_slice()))
}

fn theme_dir(dark: bool) -> &'static str {
    if dark { "Dark" } else { "Light" }
}

/// Walks `class` and its Roblox superclass chain (up to 16 hops) using the
/// loaded API dump when available.
fn class_chain(class: &str) -> Vec<String> {
    let mut out = vec![class.to_string()];
    if let Some(api) = rustudio_core::api::get() {
        let mut cur = class;
        for _ in 0..16 {
            let Some(k) = api.classes.get(cur) else {
                break;
            };
            let Some(super_name) = k.superclass.as_deref() else {
                break;
            };
            if super_name.is_empty() || super_name == "<<<ROOT>>>" || super_name == cur {
                break;
            }
            out.push(super_name.to_string());
            cur = super_name;
        }
    }
    out
}

/// Resolves a modern Studio class icon PNG (`InsertableObjects/{Dark|Light}/Standard/{Class}@2x.png`)
/// with superclass inheritance fallback and in-memory caching.
pub fn resolve_modern_class_icon(class: &str, dark: bool) -> Option<Arc<[u8]>> {
    let cache = MODERN_CLASS_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    let key = (dark, class.to_string());
    if let Some(hit) = cache.read().unwrap().get(&key) {
        return hit.clone();
    }

    let mode = theme_dir(dark);
    let mut found: Option<Arc<[u8]>> = None;
    for candidate in class_chain(class) {
        let hi = format!(
            "content/studio_svg_textures/Shared/InsertableObjects/{mode}/Standard/{candidate}@2x.png"
        );
        if let Some(bytes) = read_studio_arc(&hi) {
            found = Some(bytes);
            break;
        }
        let std = format!(
            "content/studio_svg_textures/Shared/InsertableObjects/{mode}/Standard/{candidate}.png"
        );
        if let Some(bytes) = read_studio_arc(&std) {
            found = Some(bytes);
            break;
        }
    }

    cache.write().unwrap().insert(key, found.clone());
    found
}

/// Maps a RusTudio ribbon action ID to its relative path stem under
/// `content/studio_svg_textures/Shared/` (using `{THEME}` placeholder for
/// `Dark` / `Light`).
fn ribbon_stem_for_action(action: &str) -> Option<&'static str> {
    Some(match action {
        "tool_select" => "Ribbon/{THEME}/Medium/RibbonSelect",
        "tool_move" => "Ribbon/{THEME}/Medium/RibbonMove",
        "tool_scale" => "Ribbon/{THEME}/Medium/RibbonScale",
        "tool_rotate" => "Ribbon/{THEME}/Medium/RibbonRotate",
        "transform" => "Ribbon/{THEME}/Medium/RibbonTransform",
        "geometric" => "Ribbon/{THEME}/Medium/RibbonGeometric",
        "physical" => "Ribbon/{THEME}/Medium/RibbonPhysical",
        "part" => "Ribbon/{THEME}/Medium/RibbonPart",
        "terrain_editor" => "Ribbon/{THEME}/Medium/RibbonTerrain",
        "character" => "Ribbon/{THEME}/Medium/RibbonCharacter",
        "gui" => "Ribbon/{THEME}/Medium/RibbonGUI",
        "script" => "Ribbon/{THEME}/Medium/RibbonScript",
        "import_3d" | "import_model" => "Ribbon/{THEME}/Medium/Ribbon3DImport",
        "material" => "Ribbon/{THEME}/Medium/RibbonMaterial",
        "color" => "Ribbon/{THEME}/Medium/RibbonColor",
        "group" => "Ribbon/{THEME}/Medium/RibbonGroup",
        "lock" | "lock_tool" => "Ribbon/{THEME}/Medium/RibbonLock",
        "anchor" => "Ribbon/{THEME}/Medium/RibbonAnchor",
        "panel_explorer" => "Ribbon/{THEME}/Medium/RibbonExplorer",
        "panel_properties" => "Ribbon/{THEME}/Medium/RibbonProperties",
        "toolbox" => "Ribbon/{THEME}/Medium/RibbonToolbox",
        "asset_manager" => "Ribbon/{THEME}/Medium/RibbonAssetManager",
        "experience_settings" => "Navigation/{THEME}/Standard/Settings",
        "pivot" => "Ribbon/{THEME}/Medium/RibbonEditPivot",
        "pivot_reset" => "Ribbon/{THEME}/Medium/RibbonResetPivot",
        "effect" => "Ribbon/{THEME}/Medium/RibbonEffect_ParticleEmitter",
        "attachment" => "Ribbon/{THEME}/Medium/RibbonAttachment",
        "constraint" => "Ribbon/{THEME}/Medium/RibbonHingeConstraint",
        "weld" => "Ribbon/{THEME}/Medium/RibbonWeldConstraint",
        "texture_tool" => "Ribbon/{THEME}/Medium/RibbonMeshTextureTool",
        "align" => "Ribbon/{THEME}/Medium/RibbonAlignTool",
        "union" => "Ribbon/{THEME}/Medium/RibbonUnionOperation",
        "intersect" => "Ribbon/{THEME}/Medium/RibbonIntersectOperation",
        "negate" => "Ribbon/{THEME}/Medium/RibbonNegateOperation",
        "separate" => "Ribbon/{THEME}/Medium/RibbonSeparateOperation",
        "avatar_settings" => "Ribbon/{THEME}/Medium/RibbonAvatarSettings",
        "avatar_setup" => "Ribbon/{THEME}/Medium/RibbonSetup",
        "accessory_editor" => "Ribbon/{THEME}/Medium/RibbonAccessory",
        "ugc_validation" => "Ribbon/{THEME}/Medium/RibbonUGCValidation",
        "clip_editor" => "Ribbon/{THEME}/Medium/RibbonAnimation",
        "graph_editor" => "WidgetIcons/{THEME}/Large/AnimationGraphEditor",
        "ui_frame" => "Ribbon/{THEME}/Medium/RibbonFrame",
        "ui_label" => "Ribbon/{THEME}/Medium/RibbonTextLabel",
        "ui_input" => "Ribbon/{THEME}/Medium/RibbonTextBox",
        "ui_appearance" => "Ribbon/{THEME}/Medium/RibbonUICorner",
        "ui_layout" => "Ribbon/{THEME}/Medium/RibbonUIListLayout",
        "ui_constraint" => "Ribbon/{THEME}/Medium/RibbonUIAspectRatioConstraint",
        "style_editor" => "Ribbon/{THEME}/Medium/RibbonStyleEditor",
        "script_back" => "Ribbon/{THEME}/Medium/RibbonBack",
        "script_fwd" => "Ribbon/{THEME}/Medium/RibbonFwd",
        "format_document" => "Ribbon/{THEME}/Medium/RibbonFormatDocument",
        "find_in_place" => "Ribbon/{THEME}/Medium/RibbonFindAll",
        "goto_line" => "Ribbon/{THEME}/Medium/RibbonGoToLine",
        "command_bar" => "Ribbon/{THEME}/Medium/RibbonCommand",
        "panel_output" => "Ribbon/{THEME}/Medium/RibbonOutput",
        "breakpoints" => "Ribbon/{THEME}/Medium/RibbonBreakpoints",
        "call_stack" => "Ribbon/{THEME}/Medium/RibbonCallStack",
        "watch" => "Ribbon/{THEME}/Medium/RibbonWatch",
        "script_analysis" => "Ribbon/{THEME}/Medium/RibbonAnalysis",
        "script_activity" => "Ribbon/{THEME}/Medium/RibbonPerformance",
        _ => return None,
    })
}

/// Resolves a modern Studio Ribbon icon PNG (`@2x.png` preferred) for `action`
/// matching the active Dark/Light theme, cached in memory.
pub fn resolve_modern_ribbon_icon(action: &str, dark: bool) -> Option<Arc<[u8]>> {
    let stem = ribbon_stem_for_action(action)?;
    let cache = MODERN_RIBBON_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    let key = (dark, action.to_string());
    if let Some(hit) = cache.read().unwrap().get(&key) {
        return hit.clone();
    }

    let rel_stem = format!(
        "content/studio_svg_textures/Shared/{}",
        stem.replace("{THEME}", theme_dir(dark))
    );
    let found = read_studio_arc(&format!("{rel_stem}@2x.png"))
        .or_else(|| read_studio_arc(&format!("{rel_stem}.png")));
    cache.write().unwrap().insert(key, found.clone());
    found
}

/// Resolves a Studio Script Editor autocomplete kind icon PNG
/// (`InsertableObjects/{Dark|Light}/Standard/{stem}@2x.png`), cached in memory.
pub fn resolve_studio_autocomplete_icon(stem: &str, dark: bool) -> Option<Arc<[u8]>> {
    let cache = STUDIO_AC_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    let key = (dark, stem.to_string());
    if let Some(hit) = cache.read().unwrap().get(&key) {
        return hit.clone();
    }

    let mode = theme_dir(dark);
    let hi = format!(
        "content/studio_svg_textures/Shared/InsertableObjects/{mode}/Standard/{stem}@2x.png"
    );
    let found = read_studio_arc(&hi).or_else(|| {
        let std = format!(
            "content/studio_svg_textures/Shared/InsertableObjects/{mode}/Standard/{stem}.png"
        );
        read_studio_arc(&std)
    });

    cache.write().unwrap().insert(key, found.clone());
    found
}

fn classic_sheet() -> Option<Arc<[u8]>> {
    CLASSIC_SHEET
        .get_or_init(|| {
            read_studio_arc("content/textures/ClassImages.PNG")
                .or_else(|| read_studio_arc("content/textures/ClassImages.png"))
        })
        .clone()
}

fn classic_indices() -> &'static HashMap<String, u32> {
    CLASSIC_INDICES.get_or_init(|| {
        let Some(xml) = rustudio_core::assets::read_studio_text("ReflectionMetadata.xml") else {
            return HashMap::new();
        };
        parse_reflection_metadata_indices(&xml)
    })
}

/// Extracts `ClassName -> ExplorerImageIndex` from Studio's `ReflectionMetadata.xml`
/// without pulling in an XML crate. Only inspects each `ReflectionMetadataClass`'s
/// own `<Properties>...</Properties>` block (ignoring nested member blocks).
pub fn parse_reflection_metadata_indices(xml: &str) -> HashMap<String, u32> {
    let mut out = HashMap::new();
    let needle = "class=\"ReflectionMetadataClass\"";
    let mut cursor = xml;
    while let Some(pos) = cursor.find(needle) {
        cursor = &cursor[pos + needle.len()..];
        let Some(props_start) = cursor.find("<Properties>") else {
            break;
        };
        let after_props = &cursor[props_start + "<Properties>".len()..];
        let Some(props_end) = after_props.find("</Properties>") else {
            break;
        };
        let props = &after_props[..props_end];
        let name = extract_prop_value(props, "Name");
        let idx = extract_prop_value(props, "ExplorerImageIndex")
            .and_then(|s| s.trim().parse::<u32>().ok());
        if let (Some(name), Some(idx)) = (name, idx) {
            if !name.is_empty() {
                out.insert(name.to_string(), idx);
            }
        }
        cursor = &after_props[props_end + "</Properties>".len()..];
    }
    out
}

fn extract_prop_value<'a>(props: &'a str, attr_name: &str) -> Option<&'a str> {
    let pat = format!("name=\"{attr_name}\">");
    let start = props.find(&pat)? + pat.len();
    let rest = &props[start..];
    let end = rest.find("</")?;
    Some(rest[..end].trim())
}

/// Resolves a classic 16x16 Explorer class icon (`ClassImages.PNG` bytes + cell index)
/// via `ReflectionMetadata.xml` with superclass inheritance fallback.
pub fn resolve_classic_class_icon(class: &str) -> Option<(Arc<[u8]>, u32)> {
    let sheet = classic_sheet()?;
    let indices = classic_indices();
    if indices.is_empty() {
        return None;
    }
    for candidate in class_chain(class) {
        if let Some(&idx) = indices.get(&candidate) {
            return Some((sheet, idx));
        }
    }
    // Cell 0 is the classic default `Instance` icon.
    Some((sheet, 0))
}

/// Whether the local Studio asset files needed for `source` are available on
/// this machine.
pub fn studio_source_available(source: StudioIconSource) -> bool {
    match source {
        StudioIconSource::Modern => *MODERN_AVAILABLE.get_or_init(|| {
            rustudio_core::assets::read_studio_file(
                "content/studio_svg_textures/Shared/InsertableObjects/Dark/Standard/Part.png",
            )
            .is_some()
        }),
        StudioIconSource::Classic => classic_sheet().is_some() && !classic_indices().is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_reflection_metadata_class_indices_ignoring_nested_members() {
        let xml = r#"
<roblox>
  <Item class="ReflectionMetadataClasses">
    <Item class="ReflectionMetadataClass">
      <Properties>
        <string name="Name">Part</string>
        <string name="ExplorerImageIndex">1</string>
      </Properties>
      <Item class="ReflectionMetadataProperties">
        <Item class="ReflectionMetadataMember">
          <Properties>
            <string name="Name">Color</string>
          </Properties>
        </Item>
      </Item>
    </Item>
    <Item class="ReflectionMetadataClass">
      <Properties>
        <string name="Name">Script</string>
        <string name="ExplorerOrder">20</string>
        <string name="ExplorerImageIndex">6</string>
      </Properties>
    </Item>
    <Item class="ReflectionMetadataClass">
      <Properties>
        <string name="Name">NoIconClass</string>
      </Properties>
    </Item>
  </Item>
</roblox>
"#;
        let map = parse_reflection_metadata_indices(xml);
        assert_eq!(map.get("Part"), Some(&1));
        assert_eq!(map.get("Script"), Some(&6));
        assert!(!map.contains_key("Color"));
        assert!(!map.contains_key("NoIconClass"));
    }
}
