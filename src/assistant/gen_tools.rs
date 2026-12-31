//! Roblox Studio Assistant 3D / Model / Mesh / Material / Texture Generation tools.
//!
//! Implements:
//! - Tool schemas for `generate_procedural_model`, `generate_mesh`, `generate_material`,
//!   and `generate_texture` matching Roblox Studio's Assistant tool contract.
//! - `ModelBuilder` Luau post-processor converting raw `primitive-generations` output
//!   into a live `ProceduralModel` + `ProceduralGeneration` `ModuleScript` + `Dependencies`.
//! - Editor insertion & ground placement helpers for procedural models, Cube 3D meshes
//!   (`.rbxm` / `.glb`), PBR `MaterialVariant`s, and textured meshes / `SurfaceAppearance`s.
//! - Slash-command metadata for the Assistant composer autocomplete popup.

use glam::Vec3;
use rbx_dom_weak::types::{
    Attributes, CFrame, Color3, ContentId, Enum as RbxEnum, Matrix3, Ref, Tags, Variant,
    Vector3 as RbxVec3,
};
use rbx_dom_weak::{ustr, InstanceBuilder, WeakDom};
use rustudio_account::assistant::ToolDefinition;
use rustudio_account::generation::{
    GenerationContext, ImageInput, MaterialGenOutput, ModelGenOutput, PrimitiveDependency,
    PrimitiveGenOutput, SuggestedSize, TextureGenOutput,
};
use rustudio_core::doc::{self, Document};
use serde_json::{json, Value as J};

use crate::app::Editor;
use crate::mcp::tree;

/// Valid `Enum.Material` base materials for `MaterialVariant` (excluding Neon, Glass,
/// ForceField, Air, Water — 1:1 with Studio's Material Generator).
pub const MATERIAL_BASE_OPTIONS: &[&str] = &[
    "Plastic",
    "SmoothPlastic",
    "Wood",
    "WoodPlanks",
    "Slate",
    "Concrete",
    "Metal",
    "CorrodedMetal",
    "DiamondPlate",
    "Foil",
    "Grass",
    "LeafyGrass",
    "Sand",
    "Fabric",
    "Granite",
    "Marble",
    "Brick",
    "Cobblestone",
    "Rock",
    "Sandstone",
    "Basalt",
    "CrackedLava",
    "Snow",
    "Ice",
    "Glacier",
    "Mud",
    "Ground",
    "Asphalt",
    "Salt",
    "Pavement",
    "Limestone",
    "Cardboard",
    "Carpet",
    "CeramicTiles",
    "ClayRoofTiles",
    "RoofShingles",
    "Leather",
    "Plaster",
    "Rubber",
];

/// Curated predefined Cube 3D segmentation schemas (`FStringAssistantMeshGenSchemaData`).
pub const PREDEFINED_SCHEMAS: &[(&str, &str)] = &[
    ("", "Auto (Server Default)"),
    ("Body1", "Single Piece (Body1)"),
    ("CarSimple5", "Car (5 parts)"),
    ("PoliceCar6", "Police Car (6 parts)"),
    ("MotorcycleSimple5", "Motorcycle (5 parts)"),
    ("PropPlaneSimple2", "Prop Plane (2 parts)"),
    ("JetPlaneSimple2", "Jet Plane (2 parts)"),
    ("HelicopterSimple2", "Helicopter (2 parts)"),
    ("Drone5", "Drone (5 parts)"),
    ("MotorboatSimple2", "Motorboat (2 parts)"),
    ("Chair3", "Chair (3 parts)"),
    ("Table2", "Table (2 parts)"),
    ("House4", "House (4 parts)"),
    ("Building4", "Building (4 parts)"),
    ("TreasureChest2", "Treasure Chest (2 parts)"),
    ("Sword4", "Sword (4 parts)"),
    ("GunSimple3", "Gun (3 parts)"),
    ("Pickaxe2", "Pickaxe (2 parts)"),
    ("HumanSimple6", "Humanoid (6 parts)"),
    ("RobotSimple6", "Robot (6 parts)"),
    ("Animal4Legs7", "4-Legged Animal (7 parts)"),
    ("AnimalBird6", "Bird (6 parts)"),
];

/// Synthesizes a 3D PBR-lit sphere preview texture from downloaded material ColorMap
/// (and optional NormalMap) PNG bytes, matching Roblox Studio's `Sphere Preview` mode.
pub fn decode_sphere_preview_texture(
    ctx: &egui::Context,
    key: &str,
    color_bytes: &[u8],
    normal_bytes: Option<&[u8]>,
    size: u32,
) -> Option<egui::TextureHandle> {
    let color_img = image::load_from_memory(color_bytes).ok()?.to_rgba8();
    let (cw, ch) = color_img.dimensions();
    if cw == 0 || ch == 0 {
        return None;
    }
    let normal_img = normal_bytes
        .and_then(|b| image::load_from_memory(b).ok())
        .map(|i| i.to_rgba8());
    let s = size.clamp(64, 384) as usize;
    let mut out = vec![0u8; s * s * 4];
    let bg = [34.0f32, 36.0, 41.0];

    // Studio-like 3-point soft lighting
    let key_l = [0.46f32, -0.52, 0.72]; // top-right-front
    let key_len = (key_l[0] * key_l[0] + key_l[1] * key_l[1] + key_l[2] * key_l[2]).sqrt();
    let key_l = [key_l[0] / key_len, key_l[1] / key_len, key_l[2] / key_len];
    let fill_l = [-0.65f32, 0.35, 0.67];
    let fill_len = (fill_l[0] * fill_l[0] + fill_l[1] * fill_l[1] + fill_l[2] * fill_l[2]).sqrt();
    let fill_l = [fill_l[0] / fill_len, fill_l[1] / fill_len, fill_l[2] / fill_len];
    let radius = 0.88f32;

    for py in 0..s {
        let vy = ((py as f32 + 0.5) / s as f32) * 2.0 - 1.0;
        for px in 0..s {
            let vx = ((px as f32 + 0.5) / s as f32) * 2.0 - 1.0;
            let sx = vx / radius;
            let sy = vy / radius;
            let r2 = sx * sx + sy * sy;
            let idx = (py * s + px) * 4;
            if r2 > 1.04 {
                // Soft contact shadow underneath the sphere
                let dx = vx * 0.95;
                let dy = (vy - 0.86) * 3.8;
                let sh = (1.0 - (dx * dx + dy * dy)).clamp(0.0, 1.0);
                let dim = 1.0 - sh * sh * 0.48;
                out[idx] = (bg[0] * dim) as u8;
                out[idx + 1] = (bg[1] * dim) as u8;
                out[idx + 2] = (bg[2] * dim) as u8;
                out[idx + 3] = 255;
                continue;
            }
            let r = r2.sqrt();
            let cov = ((1.02 - r) / 0.04).clamp(0.0, 1.0);
            let clamped_r2 = r2.min(0.9999);
            let nz = (1.0 - clamped_r2).sqrt();
            let nx = sx;
            let ny = sy;

            // Spherical UV mapping with 1.6x tiling so pattern reads clearly on the sphere
            let u = (nx.atan2(nz) / std::f32::consts::PI * 0.8 + 0.5).rem_euclid(1.0);
            let v = (ny.clamp(-1.0, 1.0).asin() / std::f32::consts::PI * 1.6 + 0.5).rem_euclid(1.0);
            let tx = ((u * cw as f32) as u32).min(cw - 1);
            let ty = ((v * ch as f32) as u32).min(ch - 1);
            let cp = color_img.get_pixel(tx, ty);
            let mut albedo = [cp[0] as f32 / 255.0, cp[1] as f32 / 255.0, cp[2] as f32 / 255.0];

            // Optional tangent-space normal perturbation
            let mut n = [nx, ny, nz];
            if let Some(ref ni) = normal_img {
                let (nw, nh) = ni.dimensions();
                let ntx = ((u * nw as f32) as u32).min(nw - 1);
                let nty = ((v * nh as f32) as u32).min(nh - 1);
                let np = ni.get_pixel(ntx, nty);
                let tnx = (np[0] as f32 / 255.0) * 2.0 - 1.0;
                let tny = (np[1] as f32 / 255.0) * 2.0 - 1.0;
                // Tangent basis on sphere
                let t_len = (nx * nx + nz * nz).sqrt().max(1e-4);
                let txv = [nz / t_len, 0.0, -nx / t_len];
                let bxv = [
                    ny * txv[2] - nz * txv[1],
                    nz * txv[0] - nx * txv[2],
                    nx * txv[1] - ny * txv[0],
                ];
                let strength = 0.55;
                n[0] += (txv[0] * tnx + bxv[0] * tny) * strength;
                n[1] += (txv[1] * tnx + bxv[1] * tny) * strength;
                n[2] += (txv[2] * tnx + bxv[2] * tny) * strength;
                let nl = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-4);
                n = [n[0] / nl, n[1] / nl, n[2] / nl];
            }

            let ndl_key = (n[0] * key_l[0] + n[1] * key_l[1] + n[2] * key_l[2]).max(0.0);
            let ndl_fill = (n[0] * fill_l[0] + n[1] * fill_l[1] + n[2] * fill_l[2]).max(0.0);
            // Blinn-Phong subtle specular (view = [0, 0, 1])
            let hx = key_l[0];
            let hy = key_l[1];
            let hz = key_l[2] + 1.0;
            let hl = (hx * hx + hy * hy + hz * hz).sqrt();
            let ndh = ((n[0] * hx + n[1] * hy + n[2] * hz) / hl).max(0.0);
            let spec = ndh.powf(28.0) * 0.22;
            let rim = (1.0 - nz).powf(3.0) * 0.14;

            let light = 0.24 + ndl_key * 0.82 + ndl_fill * 0.22;
            for c in 0..3 {
                albedo[c] = (albedo[c] * light + spec + rim).clamp(0.0, 1.0) * 255.0;
                let blended = albedo[c] * cov + bg[c] * (1.0 - cov);
                out[idx + c] = blended.clamp(0.0, 255.0) as u8;
            }
            out[idx + 3] = 255;
        }
    }

    let color = egui::ColorImage::from_rgba_unmultiplied([s, s], &out);
    Some(ctx.load_texture(key.to_string(), color, egui::TextureOptions::LINEAR))
}

/// Decodes raw PNG/JPEG/WebP image bytes into a downscaled `egui::TextureHandle`
/// suitable for swatch grids and inline chat previews.
pub fn decode_preview_texture(
    ctx: &egui::Context,
    key: &str,
    bytes: &[u8],
    max_side: u32,
) -> Option<egui::TextureHandle> {
    let img = image::load_from_memory(bytes).ok()?;
    let img = if img.width() > max_side || img.height() > max_side {
        img.resize(max_side, max_side, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let color = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rgba.as_raw());
    Some(ctx.load_texture(key.to_string(), color, egui::TextureOptions::LINEAR))
}

/// Minimum extent in studs for newly inserted generated meshes (`MIN_SCALE_SIZE = 4.0`).
const MIN_SCALE_SIZE: f32 = 4.0;

/// Slash command entry shown in the Assistant composer `/` autocomplete popup.
#[derive(Clone, Copy, Debug)]
pub struct SlashCommand {
    pub command: &'static str,
    pub tool_name: &'static str,
    pub description: &'static str,
    pub placeholder: &'static str,
    pub icon: &'static str,
}

pub const SLASH_COMMANDS: &[SlashCommand] = &[
    SlashCommand {
        command: "/generate_procedural_model",
        tool_name: "generate_procedural_model",
        description: "Generate a parametric procedural 3D model (ProceduralModel)",
        placeholder: "<describe the model and editable attributes>",
        icon: "cube",
    },
    SlashCommand {
        command: "/generate_mesh",
        tool_name: "generate_mesh",
        description: "Generate a textured 3D mesh with Roblox Cube 3D",
        placeholder: "<describe the 3D mesh to generate>",
        icon: "box",
    },
    SlashCommand {
        command: "/generate_material",
        tool_name: "generate_material",
        description: "Generate a PBR MaterialVariant under MaterialService",
        placeholder: "<describe the material texture>",
        icon: "palette",
    },
    SlashCommand {
        command: "/generate_texture",
        tool_name: "generate_texture",
        description: "Generate a PBR texture for the selected MeshPart",
        placeholder: "<describe the surface texture for the selected mesh>",
        icon: "brush",
    },
];

/// Returns matching slash commands when the composer input begins with `/`.
pub fn matching_slash_commands(input: &str) -> Vec<&'static SlashCommand> {
    let trimmed = input.trim_start();
    if !trimmed.starts_with('/') {
        return Vec::new();
    }
    // Hide the autocomplete popup once the user has typed a space after the command.
    if trimmed.contains(char::is_whitespace) {
        return Vec::new();
    }
    let query = trimmed.to_ascii_lowercase();
    SLASH_COMMANDS
        .iter()
        .filter(|c| c.command.starts_with(&query) || c.command.contains(query.trim_start_matches('/')))
        .collect()
}

/// If a user message starts with a generation slash command, returns a context hint
/// guiding both Roblox Assistant and BYOK LLMs to call the corresponding tool directly.
pub fn slash_command_context_hint(user_text: &str) -> Option<String> {
    let trimmed = user_text.trim();
    for cmd in SLASH_COMMANDS {
        if let Some(rest) = trimmed.strip_prefix(cmd.command) {
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                let prompt = rest.trim();
                return Some(format!(
                    "[Slash command invoked: `{}` — call the `{}` tool directly with the user's request{}.]",
                    cmd.command,
                    cmd.tool_name,
                    if prompt.is_empty() {
                        String::new()
                    } else {
                        format!(": \"{prompt}\"")
                    }
                ));
            }
        }
    }
    None
}

/// Tool definitions for Roblox's 3D / Material / Texture / Procedural generation tools.
pub fn generation_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: "generate_procedural_model".into(),
            description: "Generate a parametric procedural 3D model (ProceduralModel with editable Size and custom Attributes) from a text prompt and/or attached reference image using Roblox's procedural generation service.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "prompt": {
                        "type": "string",
                        "description": "Description of what to build and any configurable attributes to expose (empty string allowed when an image is attached)."
                    },
                    "attachedImageUri": {
                        "type": "string",
                        "description": "Optional attached image reference."
                    },
                    "partNames": {
                        "description": "Optional comma-separated string or array of up to 8 part names.",
                        "oneOf": [
                            { "type": "string" },
                            { "type": "array", "items": { "type": "string" } }
                        ]
                    },
                    "segmentation": {
                        "type": "string",
                        "enum": ["auto", "none", "explicit"],
                        "description": "Part segmentation mode ('auto', 'none', or 'explicit' with partNames)."
                    },
                    "name": {
                        "type": "string",
                        "description": "Optional name for the generated ProceduralModel."
                    },
                    "size": {
                        "type": "object",
                        "properties": {
                            "x": { "type": "number" },
                            "y": { "type": "number" },
                            "z": { "type": "number" }
                        },
                        "description": "Optional suggested bounding box size in studs."
                    }
                },
                "required": ["prompt"]
            }),
        },
        ToolDefinition {
            name: "generate_mesh".into(),
            description: "Generate a textured 3D mesh/model using Roblox Cube 3D (`model-generations`) from a text prompt and/or attached image, publish it to Roblox assets, and insert it into Workspace.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "textPrompt": {
                        "type": "string",
                        "description": "Text description of the 3D mesh to generate (required unless hintImage is provided)."
                    },
                    "hintImage": {
                        "type": "string",
                        "description": "Optional attached image reference."
                    },
                    "size": {
                        "type": "object",
                        "properties": {
                            "x": { "type": "number" },
                            "y": { "type": "number" },
                            "z": { "type": "number" }
                        },
                        "description": "Optional bounding box size in studs."
                    },
                    "maxTriangles": {
                        "type": "integer",
                        "minimum": 12,
                        "maximum": 20000,
                        "description": "Maximum triangle budget (12..20000, default 10000)."
                    },
                    "partNames": {
                        "description": "Optional comma-separated string or array of up to 8 part names.",
                        "oneOf": [
                            { "type": "string" },
                            { "type": "array", "items": { "type": "string" } }
                        ]
                    },
                    "segmentation": {
                        "type": "string",
                        "enum": ["auto", "none", "explicit"],
                        "description": "Segmentation mode ('auto', 'none', or 'explicit')."
                    },
                    "predefinedSchema": {
                        "type": "string",
                        "description": "Optional Roblox predefined schema ID (e.g. 'Body1', 'CarSimple5', 'Chair3', 'Sword4', 'House4')."
                    },
                    "shouldGenerateTexture": {
                        "type": "boolean",
                        "description": "Whether to generate PBR textures for the mesh (default true)."
                    }
                },
                "required": ["textPrompt"]
            }),
        },
        ToolDefinition {
            name: "generate_material".into(),
            description: "Generate a PBR material (ColorMap, NormalMap, RoughnessMap, MetalnessMap) using Roblox Material Generator, upload it to Roblox assets, and create a MaterialVariant under MaterialService.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "materialDescription": {
                        "type": "string",
                        "description": "Text description of the PBR material to generate (e.g. 'mossy weathered cobblestone')."
                    },
                    "baseMaterial": {
                        "type": "string",
                        "description": "Roblox Enum.Material base material (e.g. 'Plastic', 'Wood', 'Rock', 'Metal', 'Brick', 'Grass', 'Cobblestone'; excludes Neon, Glass, ForceField, Air, Water)."
                    },
                    "materialPattern": {
                        "type": "string",
                        "enum": ["Regular", "Organic"],
                        "description": "Tiling pattern: 'Regular' or 'Organic' (default 'Regular')."
                    },
                    "materialId": {
                        "type": "string",
                        "description": "Optional custom name for the created MaterialVariant."
                    },
                    "applyToSelection": {
                        "type": "boolean",
                        "description": "If true, apply the generated MaterialVariant to currently selected BaseParts (default true when BaseParts are selected)."
                    }
                },
                "required": ["materialDescription"]
            }),
        },
        ToolDefinition {
            name: "generate_texture".into(),
            description: "Generate a PBR texture for an existing MeshPart or Model (by path or current selection) from a text prompt and/or attached reference image using Roblox's 3D texture generation service.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "prompt": {
                        "type": "string",
                        "description": "Text description of the desired surface texture."
                    },
                    "targetPath": {
                        "type": "string",
                        "description": "Optional DataModel path to the target MeshPart or Model (defaults to current Explorer selection)."
                    },
                    "attachedImageUri": {
                        "type": "string",
                        "description": "Optional attached reference image."
                    },
                    "model": {
                        "type": "string",
                        "enum": ["rbx-texture-2", "rbx-texture-1"],
                        "description": "Texture generation model version (default 'rbx-texture-2')."
                    }
                },
                "required": ["prompt"]
            }),
        },
    ]
}

// ---------------------------------------------------------------------------
// Argument parsing & editor context helpers
// ---------------------------------------------------------------------------

pub fn parse_part_names(args: &J) -> Vec<String> {
    let Some(val) = args.get("partNames").or_else(|| args.get("part_names")) else {
        return Vec::new();
    };
    let raw: Vec<String> = match val {
        J::String(s) => s.split(',').map(|p| p.trim().to_string()).collect(),
        J::Array(arr) => arr
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
            .collect(),
        _ => Vec::new(),
    };
    raw.into_iter().filter(|s| !s.is_empty()).take(8).collect()
}

pub fn parse_suggested_size(args: &J) -> Option<SuggestedSize> {
    let obj = args.get("size")?.as_object()?;
    let x = obj.get("x").or_else(|| obj.get("X")).and_then(|v| v.as_f64())? as f32;
    let y = obj.get("y").or_else(|| obj.get("Y")).and_then(|v| v.as_f64())? as f32;
    let z = obj.get("z").or_else(|| obj.get("Z")).and_then(|v| v.as_f64())? as f32;
    if x.is_finite() && y.is_finite() && z.is_finite() && x > 0.0 && y > 0.0 && z > 0.0 {
        Some(SuggestedSize { x, y, z })
    } else {
        None
    }
}

pub fn editor_generation_context(ed: &Editor) -> GenerationContext {
    let (place_id, universe_id) = ed
        .game
        .doc
        .cloud
        .as_ref()
        .map(|c| (c.place_id, c.universe_id))
        .unwrap_or((0, 0));
    GenerationContext {
        universe_id: (universe_id > 0).then_some(universe_id),
        place_id: (place_id > 0).then_some(place_id),
    }
}

/// Resolves an attached image from the active Assistant thread (matching `uri_hint`
/// by filename if given, or using the most recent user-attached image in the thread).
pub fn resolve_attached_image(ed: &Editor, uri_hint: Option<&str>) -> Option<ImageInput> {
    let thread = ed.assistant.active_thread()?;
    let hint = uri_hint.map(str::trim).filter(|s| !s.is_empty());
    let mut fallback: Option<&super::ComposerAttachment> = None;
    for msg in thread.messages.iter().rev() {
        for att in msg.attachments.iter().rev() {
            if !att.is_image || att.data_b64.is_empty() {
                continue;
            }
            if let Some(h) = hint {
                if att.name.eq_ignore_ascii_case(h)
                    || h.ends_with(&att.name)
                    || h.starts_with("IMAGEID_")
                {
                    if let Some(bytes) = super::base64_decode(&att.data_b64) {
                        return Some(ImageInput {
                            mime_type: att.mime_type.clone(),
                            bytes,
                        });
                    }
                }
            }
            if fallback.is_none() {
                fallback = Some(att);
            }
        }
        // Only pull implicit fallback images from the most recent user message unless hint was explicit.
        if msg.role == "user" && hint.is_none() {
            break;
        }
    }
    let att = fallback?;
    let bytes = super::base64_decode(&att.data_b64)?;
    Some(ImageInput {
        mime_type: att.mime_type.clone(),
        bytes,
    })
}

/// If the user currently has a single `BasePart` selected, returns its bounding box `(center, size)`.
pub fn selected_bounding_box(ed: &Editor) -> Option<(Vec3, Vec3)> {
    let sel = &ed.game.doc.selection;
    if sel.len() != 1 {
        return None;
    }
    let r = sel[0];
    let cls = ed.game.doc.class_of(r)?;
    if !doc::is_a(&cls, "BasePart") || cls == "Terrain" {
        return None;
    }
    let sz = match ed.game.doc.prop(r, "Size") {
        Some(Variant::Vector3(v)) => Vec3::new(v.x, v.y, v.z),
        _ => return None,
    };
    let pos = match ed.game.doc.prop(r, "CFrame") {
        Some(Variant::CFrame(cf)) => Vec3::new(cf.position.x, cf.position.y, cf.position.z),
        _ => Vec3::ZERO,
    };
    Some((pos, sz))
}

/// Extracts `.glb` bytes (and/or existing Roblox `MeshId` numeric asset ID) from a target
/// `MeshPart` or `Model` (specified by `target_path` or the current selection) for `/generate_texture`.
pub fn extract_target_mesh_for_texture(
    ed: &Editor,
    target_path: Option<&str>,
) -> Result<(Ref, Option<Vec<u8>>, Option<u64>, String), String> {
    let target_ref = if let Some(path) = target_path.filter(|s| !s.trim().is_empty()) {
        tree::resolve(&ed.game.doc, path)
            .map_err(|e| format!("Could not find target mesh at '{path}': {e}"))?
    } else {
        ed.game
            .doc
            .selection
            .first()
            .copied()
            .ok_or_else(|| {
                "Select a MeshPart or Model (or pass `targetPath`) before running generate_texture."
                    .to_string()
            })?
    };

    let target_name = ed
        .game
        .doc
        .dom
        .get_by_ref(target_ref)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Mesh".to_string());

    // Try extracting a numeric MeshId asset ID if the target is a MeshPart with an rbxassetid:// mesh.
    let mut mesh_asset_id = None;
    if ed.game.doc.class_of(target_ref).as_deref() == Some("MeshPart") {
        if let Some(uri) = prop_content_str(&ed.game.doc, target_ref, "MeshId")
            .or_else(|| prop_content_str(&ed.game.doc, target_ref, "MeshContent"))
        {
            mesh_asset_id = parse_rbx_asset_id(&uri);
        }
    }

    // Export selection to GLB bytes using Rustudio's built-in glTF/GLB exporter.
    let glb_bytes = crate::mesh_export::export_selection_glb_bytes(
        &ed.game.doc,
        &[target_ref],
        &target_name,
    )
    .ok()
    .map(|(_, bytes)| bytes);

    if glb_bytes.is_none() && mesh_asset_id.is_none() {
        return Err(format!(
            "Could not export geometry or read MeshId from '{}' for texture generation.",
            tree::path(&ed.game.doc, target_ref)
        ));
    }

    Ok((target_ref, glb_bytes, mesh_asset_id, target_name))
}

fn prop_content_str(doc: &Document, r: Ref, key: &str) -> Option<String> {
    match doc.prop(r, key) {
        Some(Variant::ContentId(c)) if !c.as_str().is_empty() => Some(c.as_str().to_string()),
        Some(Variant::Content(c)) => c.as_uri().filter(|u| !u.is_empty()).map(str::to_string),
        Some(Variant::String(s)) if !s.is_empty() => Some(s),
        _ => None,
    }
}

fn parse_rbx_asset_id(uri: &str) -> Option<u64> {
    let trimmed = uri.trim();
    if let Some(rest) = trimmed.strip_prefix("rbxassetid://") {
        return rest.trim().parse::<u64>().ok();
    }
    if let Some(idx) = trimmed.find("id=") {
        let digits: String = trimmed[idx + 3..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        return digits.parse::<u64>().ok();
    }
    trimmed.parse::<u64>().ok()
}

// ---------------------------------------------------------------------------
// PrimitiveGenTool.ModelBuilder Luau Post-Processor
// ---------------------------------------------------------------------------

/// Output of `build_procedural_model_module`.
#[derive(Clone, Debug)]
pub struct BuiltProceduralModel {
    pub object_name: String,
    pub smart_size: Vec3,
    pub attributes: Attributes,
    pub generator_source: String,
    /// `(module_name, wrapped_source)` in dependency order.
    pub dependencies: Vec<(String, String)>,
}

/// Transforms raw `primitive-generations` Luau output into a Roblox Studio
/// `ProceduralModel` `Generator` `ModuleScript` (Section 2.3 of `ASSISTANT-GEN-RE.md`).
pub fn build_procedural_model_module(
    generation_id: &str,
    raw_luau: &str,
    deps: &[PrimitiveDependency],
    fallback_name: Option<&str>,
    requested_size: Option<SuggestedSize>,
) -> BuiltProceduralModel {
    let (root_var, extracted_name) = extract_gp_model_binding(raw_luau);
    let raw_name = extracted_name
        .or_else(|| fallback_name.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
        .unwrap_or_else(|| "ProceduralObject".to_string());
    let object_name = sanitize_luau_ident(&raw_name);

    // Default SmartSize falls back to requested_size or (4, 4, 4).
    let mut smart_size = requested_size
        .map(|s| Vec3::new(s.x, s.y, s.z))
        .unwrap_or(Vec3::splat(4.0));
    let mut attributes = Attributes::new();
    let mut type_fields: Vec<(String, &'static str)> = Vec::new();
    let mut seen_attrs = std::collections::HashSet::new();

    // Rewrite `SO.getAttribute(...)` calls using a balanced-parenthesis scanner.
    let mut rewritten = rewrite_so_get_attributes(
        raw_luau,
        &mut smart_size,
        &mut attributes,
        &mut type_fields,
        &mut seen_attrs,
    );

    // Patch orientation right after `local <rootVar> = GP.model(...)`
    if let Some(ref rv) = root_var {
        rewritten = insert_world_pivot_fix(&rewritten, rv);
    }

    // Strip trailing `return <var>` and append `<rootVar>.Parent = targetContainer`.
    rewritten = strip_trailing_return(&rewritten);
    if let Some(ref rv) = root_var {
        rewritten.push_str(&format!("\n\n{rv}.Parent = targetContainer"));
    }

    // Wrap dependencies: dep[i] gets `local <prev.var> = require(script.Parent.<prev.mod>)` for j < i.
    let mut built_deps: Vec<(String, String)> = Vec::with_capacity(deps.len());
    for (idx, dep) in deps.iter().enumerate() {
        let mut prefix = String::new();
        for prev in &deps[..idx] {
            prefix.push_str(&format!(
                "local {} = require(script.Parent.{})\n",
                prev.variable_name, prev.module_name
            ));
        }
        let src = if prefix.is_empty() {
            dep.source.clone()
        } else {
            format!("{prefix}\n{}", dep.source)
        };
        built_deps.push((dep.module_name.clone(), src));
    }

    // Assemble the `--!strict` ProceduralModel Generator ModuleScript wrapper.
    let mut out = String::new();
    out.push_str("--!strict\n");
    out.push_str(&format!("-- generationId: {generation_id}\n"));
    for dep in deps {
        out.push_str(&format!(
            "local {} = require(script.Dependencies.{})\n",
            dep.variable_name, dep.module_name
        ));
    }
    out.push('\n');
    out.push_str(&format!("local {object_name} = {{}}\n\n"));
    out.push_str("type Parameters = {\n");
    out.push_str("\tSize: Vector3,\n");
    out.push_str("\tAttributes: {\n");
    for (k, ty) in &type_fields {
        if is_valid_luau_ident(k) {
            out.push_str(&format!("\t\t{k}: {ty}?,\n"));
        } else {
            out.push_str(&format!("\t\t[\"{}\"]: {ty}?,\n", k.replace('"', "\\\"")));
        }
    }
    out.push_str("\t},\n");
    out.push_str("}\n\n");
    out.push_str(&format!(
        "{object_name}.OnGenerate = function(parameters: Parameters, targetContainer: Instance)\n"
    ));
    for line in rewritten.lines() {
        if line.is_empty() {
            out.push('\n');
        } else {
            out.push('\t');
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str("\n\t-- Reposition generated parts and model pivots around ProceduralModel center\n");
    out.push_str("\tfor _, part in targetContainer:GetDescendants() do\n");
    out.push_str("\t\tif part:IsA(\"BasePart\") then\n");
    out.push_str("\t\t\tpart.CFrame -= Vector3.yAxis * parameters.Size.Y / 2\n");
    out.push_str("\t\tend\n");
    out.push_str("\tend\n");
    out.push_str("\tfor _, model in targetContainer:GetDescendants() do\n");
    out.push_str("\t\tif model:IsA(\"Model\") then\n");
    out.push_str("\t\t\tmodel.WorldPivot -= Vector3.yAxis * parameters.Size.Y / 2\n");
    out.push_str("\t\tend\n");
    out.push_str("\tend\n");
    out.push_str("end\n\n");
    out.push_str(&format!("return {object_name}\n"));

    BuiltProceduralModel {
        object_name: raw_name,
        smart_size,
        attributes,
        generator_source: out,
        dependencies: built_deps,
    }
}

/// Finds `local <var> = GP.model("<name>", nil)` in raw generated Luau.
fn extract_gp_model_binding(src: &str) -> (Option<String>, Option<String>) {
    for line in src.lines() {
        let t = line.trim();
        let Some(after_local) = t.strip_prefix("local") else {
            continue;
        };
        if !after_local.starts_with(char::is_whitespace) {
            continue;
        }
        let rest = after_local.trim_start();
        let var_len = rest
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count();
        if var_len == 0 {
            continue;
        }
        let var_name = &rest[..var_len];
        let after_var = rest[var_len..].trim_start();
        let Some(after_eq) = after_var.strip_prefix('=') else {
            continue;
        };
        let rhs = after_eq.trim_start();
        let Some(after_call) = rhs.strip_prefix("GP.model(") else {
            continue;
        };
        let inside = after_call.trim_start();
        let quote = inside.as_bytes().first().copied();
        if quote == Some(b'"') || quote == Some(b'\'') {
            let q = quote.unwrap() as char;
            if let Some(end_q) = inside[1..].find(q) {
                let model_name = &inside[1..1 + end_q];
                let after_str = inside[2 + end_q..].trim_start();
                if let Some(after_comma) = after_str.strip_prefix(',') {
                    if after_comma.trim_start().starts_with("nil") {
                        return (Some(var_name.to_string()), Some(model_name.to_string()));
                    }
                }
            }
        }
    }
    // Fallback: look for trailing `return <ident>` if GP.model had a different parent argument.
    for line in src.lines().rev() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("--") {
            continue;
        }
        if let Some(after_ret) = t.strip_prefix("return") {
            let ident = after_ret.trim();
            if is_valid_luau_ident(ident) {
                return (Some(ident.to_string()), None);
            }
        }
        break;
    }
    (None, None)
}

fn insert_world_pivot_fix(src: &str, root_var: &str) -> String {
    let mut out = String::with_capacity(src.len() + 64);
    let mut patched = false;
    for line in src.lines() {
        out.push_str(line);
        out.push('\n');
        if !patched
            && line.contains("GP.model(")
            && line.trim_start().starts_with(&format!("local {root_var}"))
        {
            out.push_str("-- Fix orientation of the model\n");
            out.push_str(&format!("{root_var}.WorldPivot = CFrame.identity\n"));
            patched = true;
        }
    }
    out
}

fn strip_trailing_return(src: &str) -> String {
    let trimmed = src.trim_end();
    if let Some(last_nl) = trimmed.rfind('\n') {
        let last_line = trimmed[last_nl + 1..].trim();
        if let Some(rest) = last_line.strip_prefix("return") {
            let ident = rest.trim().trim_end_matches(';').trim();
            if is_valid_luau_ident(ident) {
                return trimmed[..last_nl].to_string();
            }
        }
    }
    trimmed.to_string()
}

fn rewrite_so_get_attributes(
    src: &str,
    smart_size: &mut Vec3,
    attributes: &mut Attributes,
    type_fields: &mut Vec<(String, &'static str)>,
    seen_attrs: &mut std::collections::HashSet<String>,
) -> String {
    const NEEDLE: &str = "SO.getAttribute(";
    let mut out = String::with_capacity(src.len());
    let mut cursor = 0usize;
    while let Some(rel) = src[cursor..].find(NEEDLE) {
        let start = cursor + rel;
        out.push_str(&src[cursor..start]);
        let arg_start = start + NEEDLE.len();
        let Some(end_paren) = find_matching_paren(src, arg_start) else {
            out.push_str(&src[start..]);
            return out;
        };
        let args_str = &src[arg_start..end_paren];
        if let Some((attr_name, default_expr)) = split_first_luau_arg(args_str) {
            let default_trimmed = default_expr.map(str::trim).filter(|s| !s.is_empty());
            match attr_name.as_str() {
                "SmartWidth" | "smartWidth" => {
                    if let Some(v) = default_trimmed.and_then(parse_luau_number) {
                        smart_size.x = v;
                    }
                    out.push_str("parameters.Size.X");
                }
                "SmartHeight" | "smartHeight" => {
                    if let Some(v) = default_trimmed.and_then(parse_luau_number) {
                        smart_size.y = v;
                    }
                    out.push_str("parameters.Size.Y");
                }
                "SmartDepth" | "smartDepth" => {
                    if let Some(v) = default_trimmed.and_then(parse_luau_number) {
                        smart_size.z = v;
                    }
                    out.push_str("parameters.Size.Z");
                }
                _ => {
                    let ty = default_trimmed.map(infer_luau_type).unwrap_or("any");
                    if seen_attrs.insert(attr_name.clone()) {
                        type_fields.push((attr_name.clone(), ty));
                        if let Some(var) = default_trimmed.and_then(parse_luau_variant) {
                            attributes.insert(attr_name.clone(), var);
                        }
                    }
                    let access = if is_valid_luau_ident(&attr_name) {
                        format!("parameters.Attributes.{attr_name}")
                    } else {
                        format!(
                            "parameters.Attributes[\"{}\"]",
                            attr_name.replace('"', "\\\"")
                        )
                    };
                    if let Some(def) = default_trimmed {
                        out.push_str(&format!(
                            "(if {access} ~= nil then {access} else {def})"
                        ));
                    } else {
                        out.push_str(&access);
                    }
                }
            }
        } else {
            out.push_str(&src[start..=end_paren]);
        }
        cursor = end_paren + 1;
    }
    out.push_str(&src[cursor..]);
    out
}

fn find_matching_paren(s: &str, after_open: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 1usize;
    let mut i = after_open;
    let mut in_quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' => in_quote = Some(b),
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn split_first_luau_arg(args: &str) -> Option<(String, Option<&str>)> {
    let trimmed = args.trim_start();
    let q = trimmed.as_bytes().first().copied()?;
    if q != b'"' && q != b'\'' {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut i = 1;
    let mut name = String::new();
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            name.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        if bytes[i] == q {
            let rest = trimmed[i + 1..].trim_start();
            let second = rest.strip_prefix(',').map(str::trim);
            return Some((name, second));
        }
        name.push(bytes[i] as char);
        i += 1;
    }
    None
}

fn infer_luau_type(expr: &str) -> &'static str {
    let t = expr.trim();
    if t.starts_with("Color3") {
        "Color3"
    } else if t.starts_with("Vector3") {
        "Vector3"
    } else if t.starts_with("CFrame") {
        "CFrame"
    } else if t == "true" || t == "false" {
        "boolean"
    } else if t.starts_with('"') || t.starts_with('\'') {
        "string"
    } else if t.starts_with("math.")
        || t.starts_with('-')
        || t.bytes().next().is_some_and(|b| b.is_ascii_digit())
    {
        "number"
    } else {
        "any"
    }
}

fn parse_luau_number(expr: &str) -> Option<f32> {
    expr.trim().parse::<f32>().ok().filter(|v| v.is_finite())
}

fn parse_luau_variant(expr: &str) -> Option<Variant> {
    let t = expr.trim();
    if t == "true" {
        return Some(Variant::Bool(true));
    }
    if t == "false" {
        return Some(Variant::Bool(false));
    }
    if let Ok(n) = t.parse::<f64>() {
        if n.is_finite() {
            return Some(Variant::Float64(n));
        }
    }
    if (t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')) {
        if t.len() >= 2 {
            return Some(Variant::String(t[1..t.len() - 1].to_string()));
        }
    }
    if let Some(inner) = t
        .strip_prefix("Color3.fromRGB(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let nums: Vec<f32> = inner.split(',').filter_map(parse_luau_number).collect();
        if nums.len() == 3 {
            return Some(Variant::Color3(Color3::new(
                nums[0] / 255.0,
                nums[1] / 255.0,
                nums[2] / 255.0,
            )));
        }
    }
    if let Some(inner) = t
        .strip_prefix("Color3.new(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let nums: Vec<f32> = inner.split(',').filter_map(parse_luau_number).collect();
        if nums.len() == 3 {
            return Some(Variant::Color3(Color3::new(nums[0], nums[1], nums[2])));
        }
    }
    if let Some(inner) = t
        .strip_prefix("Vector3.new(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let nums: Vec<f32> = inner.split(',').filter_map(parse_luau_number).collect();
        if nums.len() == 3 {
            return Some(Variant::Vector3(RbxVec3::new(nums[0], nums[1], nums[2])));
        }
    }
    None
}

fn is_valid_luau_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn sanitize_luau_ident(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        }
    }
    if out.is_empty() || out.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
        format!("Model_{out}")
    } else {
        out
    }
}

// ---------------------------------------------------------------------------
// Editor insertion & placement helpers
// ---------------------------------------------------------------------------

fn ai_tracking_attributes(gen_type: &str, generation_id: &str, flow: Option<&str>) -> Attributes {
    let mut a = Attributes::new();
    a.insert("RBX_AI_GENERATED".into(), Variant::Bool(true));
    a.insert(
        "RBX_AI_GENERATION_TYPE".into(),
        Variant::String(gen_type.to_string()),
    );
    a.insert(
        "RBX_AI_GENERATION_ID".into(),
        Variant::String(generation_id.to_string()),
    );
    if let Some(f) = flow {
        a.insert("RBX_AI_MODEL_FLOW".into(), Variant::String(f.to_string()));
    }
    a
}

fn attach_ai_metadata(
    doc: &mut Document,
    r: Ref,
    gen_type: &str,
    generation_id: &str,
    flow: Option<&str>,
) {
    let mut attrs = match doc.prop(r, "Attributes") {
        Some(Variant::Attributes(a)) => a,
        _ => Attributes::new(),
    };
    for (k, v) in ai_tracking_attributes(gen_type, generation_id, flow).iter() {
        attrs.insert(k.clone(), v.clone());
    }
    let mut tags: Vec<String> = match doc.prop(r, "Tags") {
        Some(Variant::Tags(t)) => t.iter().map(str::to_string).collect(),
        _ => Vec::new(),
    };
    if !tags.iter().any(|t| t == "RBXAIGeneratedAsset") {
        tags.push("RBXAIGeneratedAsset".to_string());
    }
    doc.set_props(
        "Tag AI-generated asset",
        vec![
            (r, ustr("Attributes"), Variant::Attributes(attrs)),
            (r, ustr("Tags"), Variant::Tags(Tags::from(tags))),
        ],
        None,
    );
}

fn placement_origin(ed: &Editor) -> Vec3 {
    let cam = &ed.game.cam;
    let forward = cam.forward();
    let ahead = cam.pos + forward * 16.0;
    Vec3::new(ahead.x, 0.0, ahead.z)
}

/// Inserts a generated `ProceduralModel` into `Workspace`, evaluates its generator
/// `ModuleScript` in Edit mode, positions it on the ground, and selects it.
pub fn insert_generated_procedural_model(
    ed: &mut Editor,
    out: PrimitiveGenOutput,
    fallback_name: Option<&str>,
    requested_size: Option<SuggestedSize>,
) -> Result<String, String> {
    let ws = ed
        .game
        .doc
        .workspace()
        .ok_or("No Workspace in DataModel")?;
    let mut built = build_procedural_model_module(
        &out.generation_id,
        &out.script_source,
        &out.dependencies,
        fallback_name,
        requested_size,
    );
    // Merge tracking attributes onto the ProceduralModel's Attributes map.
    for (k, v) in ai_tracking_attributes(
        "GenerateProceduralModel",
        &out.generation_id,
        Some("procedural"),
    )
    .iter()
    {
        built.attributes.insert(k.clone(), v.clone());
    }

    let (pm_ref, _gen_ref) =
        rustudio_engine::runtime::domains::world::procedural_model::insert_procedural_model_tree(
            &mut ed.game.doc,
            ws,
            &built.object_name,
            Some(built.smart_size),
            built.attributes.clone(),
            &built.generator_source,
            &built.dependencies,
        );
    attach_ai_metadata(
        &mut ed.game.doc,
        pm_ref,
        "GenerateProceduralModel",
        &out.generation_id,
        Some("procedural"),
    );

    // Evaluate immediately in Edit VM (desktop/mobile) so the GeneratedFolder is populated right away.
    #[allow(unused_mut)]
    let mut gen_err = String::new();
    #[cfg(not(target_arch = "wasm32"))]
    if ed.game.play.is_none() {
        let doc_id = ed.game.doc.id;
        match ed.plugins.with_edit_vm(&mut ed.game.doc, |rt| {
            rustudio_engine::runtime::domains::world::procedural_model::evaluate_in_runtime(
                rt, pm_ref,
            )
        }) {
            Ok(Ok(_)) => {
                gen_err =
                    rustudio_engine::runtime::domains::world::procedural_model::generation_error(
                        doc_id, pm_ref,
                    );
                ed.game
                    .doc
                    .commit_pending_script_changes("Generate ProceduralModel (Assistant)");
            }
            Ok(Err(e)) | Err(e) => {
                gen_err = e;
            }
        }
    }

    // Position the generated ProceduralModel cleanly on the ground in front of the camera.
    let target_pos = placement_origin(ed);
    let boxes = ed.world_boxes();
    position_ref_on_ground(&mut ed.game.doc, pm_ref, target_pos, &boxes);
    ed.select_created(vec![pm_ref]);

    let path = tree::path(&ed.game.doc, pm_ref);
    let custom_attrs: Vec<String> = built
        .attributes
        .iter()
        .filter(|(k, _)| !k.starts_with("RBX_"))
        .map(|(k, _)| k.clone())
        .collect();
    let mut summary = format!(
        "Generated ProceduralModel '{}' at {} (Size: {:.1}×{:.1}×{:.1}, generationId: {}).",
        built.object_name,
        path,
        built.smart_size.x,
        built.smart_size.y,
        built.smart_size.z,
        out.generation_id
    );
    if !custom_attrs.is_empty() {
        summary.push_str(&format!(
            "\nEditable attributes: {}",
            custom_attrs.join(", ")
        ));
    }
    if !gen_err.is_empty() {
        summary.push_str(&format!("\nWarning — GenerationError: {gen_err}"));
    }
    Ok(summary)
}

/// Inserts a generated 3D mesh (`.rbxm` or `.glb`) into `Workspace`, unwrapping `"world"`
/// child models, scaling to `target_box` (or min 4 studs), and placing on the ground.
pub fn insert_generated_mesh(
    ed: &mut Editor,
    out: ModelGenOutput,
    prompt: &str,
    target_box: Option<(Vec3, Vec3)>,
) -> Result<String, String> {
    let ws = ed
        .game
        .doc
        .workspace()
        .ok_or("No Workspace in DataModel")?;
    let mut dom = if let Some(rbxm) = out.rbxm_bytes.as_deref() {
        Document::decode(rbxm).map_err(|e| format!("Failed to decode generated RBXM: {e}"))?
    } else if let Some(glb) = out.glb_bytes.as_deref() {
        rustudio_core::asset_import::import_local_bytes(
            "generated_mesh.glb",
            glb,
            None,
            rustudio_core::asset_import::TargetKind::Workspace,
        )
        .map_err(|e| format!("Failed to import generated GLB: {e}"))?
    } else {
        return Err("Generated mesh output contained no geometry bytes.".into());
    };

    unwrap_world_child_model(&mut dom);

    let roots = dom.root().children().to_vec();
    if roots.is_empty() {
        return Err("Generated mesh archive contained no instances.".into());
    }

    // Scale into selected bounding box (or ensure minimum extent >= MIN_SCALE_SIZE), then position on ground.
    if let Some((lo, hi)) = crate::toolbox::insert::aabb(&dom, &roots) {
        let cur_size = hi - lo;
        let max_dim = cur_size.x.max(cur_size.y).max(cur_size.z);
        if let Some((box_center, box_size)) = target_box {
            if max_dim > 1e-4 {
                let scale = (box_size.x / cur_size.x.max(1e-4))
                    .min(box_size.y / cur_size.y.max(1e-4))
                    .min(box_size.z / cur_size.z.max(1e-4));
                if scale.is_finite() && scale > 0.01 {
                    scale_dom_roots(&mut dom, &roots, (lo + hi) * 0.5, scale);
                }
            }
            if let Some((lo2, hi2)) = crate::toolbox::insert::aabb(&dom, &roots) {
                let delta = box_center - (lo2 + hi2) * 0.5;
                crate::toolbox::insert::translate(&mut dom, &roots, delta);
            }
        } else {
            if max_dim > 1e-4 && max_dim < MIN_SCALE_SIZE {
                let factor = MIN_SCALE_SIZE / max_dim;
                scale_dom_roots(&mut dom, &roots, (lo + hi) * 0.5, factor);
            }
            if let Some((lo2, hi2)) = crate::toolbox::insert::aabb(&dom, &roots) {
                let target = placement_origin(ed);
                let boxes = ed.world_boxes();
                let d = crate::toolbox::insert::move_to(lo2, hi2, target, &boxes);
                crate::toolbox::insert::translate(&mut dom, &roots, d);
            }
        }
    }

    // Give a clean name if the root was unnamed or generic "Model".
    if roots.len() == 1 {
        if let Some(inst) = dom.get_by_ref_mut(roots[0]) {
            if inst.name.is_empty() || inst.name == "Model" || inst.name == "generated_mesh" {
                let clean = make_short_asset_name(prompt, "GeneratedMesh");
                inst.name = clean;
            }
        }
    }

    let pasted = ed
        .game
        .doc
        .try_paste_dom(dom, ws, "Generate 3D Mesh (Assistant)");
    if pasted.is_empty() {
        return Err("Failed to insert generated mesh into Workspace.".into());
    }
    for &r in &pasted {
        attach_ai_metadata(
            &mut ed.game.doc,
            r,
            "GenerateMesh",
            &out.generation_id,
            None,
        );
    }
    ed.select_created(pasted.clone());

    let paths: Vec<String> = pasted.iter().map(|r| tree::path(&ed.game.doc, *r)).collect();
    let mut msg = format!("Generated 3D mesh inserted at {}", paths.join(", "));
    if let Some(aid) = out.asset_id {
        msg.push_str(&format!(" (published assetId: rbxassetid://{aid})"));
    } else if let Some(err) = out.publish_error {
        msg.push_str(&format!(" (local preview inserted; Roblox publish skipped: {err})"));
    }
    msg.push('.');
    Ok(msg)
}

/// Creates a `MaterialVariant` under `MaterialService` from uploaded PBR maps, and
/// optionally applies it to any selected `BasePart`s.
pub fn insert_generated_material(
    ed: &mut Editor,
    out: MaterialGenOutput,
    description: &str,
    base_material: Option<&str>,
    material_pattern: Option<&str>,
    material_id: Option<&str>,
    apply_to_selection: bool,
) -> Result<String, String> {
    insert_generated_material_with_options(
        ed,
        out,
        description,
        base_material,
        material_pattern,
        material_id,
        None,
        apply_to_selection,
    )
    .map(|(_, msg)| msg)
}

/// Like [`insert_generated_material`], also setting `StudsPerTile` and returning
/// `(material_variant_ref, summary_message)` for the Material Generator panel.
#[allow(clippy::too_many_arguments)]
pub fn insert_generated_material_with_options(
    ed: &mut Editor,
    out: MaterialGenOutput,
    description: &str,
    base_material: Option<&str>,
    material_pattern: Option<&str>,
    material_id: Option<&str>,
    studs_per_tile: Option<f32>,
    apply_to_selection: bool,
) -> Result<(Ref, String), String> {
    let root = ed.game.doc.dom.root_ref();
    let ms = match ed.game.doc.find_child(root, "MaterialService") {
        Some(r) => r,
        None => ed
            .game
            .doc
            .insert(root, InstanceBuilder::new("MaterialService").with_name("MaterialService")),
    };

    let (base_mat_name, base_mat_val) = resolve_base_material(base_material);
    let (pattern_name, pattern_val) = match material_pattern
        .map(str::trim)
        .unwrap_or("Regular")
        .to_ascii_lowercase()
        .as_str()
    {
        "organic" => ("Organic", 1u32),
        _ => ("Regular", 0u32),
    };

    let desired_name = material_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| make_short_asset_name(description, "GeneratedMaterial"));
    let unique_name = uniquify_child_name(&ed.game.doc, ms, &desired_name);

    let mut b = InstanceBuilder::new("MaterialVariant").with_name(unique_name.clone());
    b.add_property(
        ustr("BaseMaterial"),
        Variant::Enum(RbxEnum::from_u32(base_mat_val)),
    );
    b.add_property(
        ustr("MaterialPattern"),
        Variant::Enum(RbxEnum::from_u32(pattern_val)),
    );
    if let Some(spt) = studs_per_tile.filter(|v| v.is_finite() && *v > 0.0) {
        b.add_property(ustr("StudsPerTile"), Variant::Float32(spt));
    }
    if let Some(url) = out.material.color_map_url.as_deref() {
        b.add_property(ustr("ColorMap"), Variant::ContentId(ContentId::from(url)));
    }
    if let Some(url) = out.material.normal_map_url.as_deref() {
        b.add_property(ustr("NormalMap"), Variant::ContentId(ContentId::from(url)));
    }
    if let Some(url) = out.material.roughness_map_url.as_deref() {
        b.add_property(
            ustr("RoughnessMap"),
            Variant::ContentId(ContentId::from(url)),
        );
    }
    if let Some(url) = out.material.metalness_map_url.as_deref() {
        b.add_property(
            ustr("MetalnessMap"),
            Variant::ContentId(ContentId::from(url)),
        );
    }
    let mv_ref = ed.game.doc.insert(ms, b);
    attach_ai_metadata(
        &mut ed.game.doc,
        mv_ref,
        "GenerateMaterial",
        &out.operation_id,
        None,
    );

    let mut applied_parts = Vec::new();
    if apply_to_selection {
        let selected_parts: Vec<Ref> = ed
            .game
            .doc
            .selection
            .iter()
            .copied()
            .filter(|&r| {
                ed.game
                    .doc
                    .class_of(r)
                    .is_some_and(|c| doc::is_a(&c, "BasePart") && c != "Terrain")
            })
            .collect();
        if !selected_parts.is_empty() {
            let mut edits = Vec::new();
            for p in &selected_parts {
                edits.push((
                    *p,
                    ustr("Material"),
                    Variant::Enum(RbxEnum::from_u32(base_mat_val)),
                ));
                edits.push((
                    *p,
                    ustr("MaterialVariant"),
                    Variant::String(unique_name.clone()),
                ));
                applied_parts.push(tree::path(&ed.game.doc, *p));
            }
            ed.game
                .doc
                .set_props("Apply generated MaterialVariant", edits, None);
        }
    }
    if applied_parts.is_empty() {
        ed.select_created(vec![mv_ref]);
    }

    let path = tree::path(&ed.game.doc, mv_ref);
    let mut msg = format!(
        "Created MaterialVariant '{unique_name}' at {path} (BaseMaterial: {base_mat_name}, Pattern: {pattern_name})."
    );
    if let Some(c) = out.material.color_map_url.as_deref() {
        msg.push_str(&format!("\nColorMap: {c}"));
    }
    if let Some(n) = out.material.normal_map_url.as_deref() {
        msg.push_str(&format!("\nNormalMap: {n}"));
    }
    if let Some(r) = out.material.roughness_map_url.as_deref() {
        msg.push_str(&format!("\nRoughnessMap: {r}"));
    }
    if let Some(m) = out.material.metalness_map_url.as_deref() {
        msg.push_str(&format!("\nMetalnessMap: {m}"));
    }
    if !applied_parts.is_empty() {
        msg.push_str(&format!("\nApplied to: {}", applied_parts.join(", ")));
    }
    Ok((mv_ref, msg))
}

/// Applies or inserts the result of `/generate_texture` onto the target `MeshPart` / `Model`.
pub fn insert_generated_texture(
    ed: &mut Editor,
    out: TextureGenOutput,
    target_ref: Ref,
    prompt: &str,
) -> Result<String, String> {
    // Case 1: Backend returned a textured `.rbxm` or `.glb` model — import it at the target's location.
    if out.rbxm_bytes.is_some() || out.glb_bytes.is_some() {
        let target_box = if ed.game.doc.exists(target_ref) {
            let cls = ed.game.doc.class_of(target_ref).unwrap_or_default();
            if doc::is_a(&cls, "BasePart") {
                let sz = match ed.game.doc.prop(target_ref, "Size") {
                    Some(Variant::Vector3(v)) => Vec3::new(v.x, v.y, v.z),
                    _ => Vec3::splat(4.0),
                };
                let pos = match ed.game.doc.prop(target_ref, "CFrame") {
                    Some(Variant::CFrame(cf)) => {
                        Vec3::new(cf.position.x, cf.position.y, cf.position.z)
                    }
                    _ => placement_origin(ed),
                };
                Some((pos, sz))
            } else {
                None
            }
        } else {
            None
        };
        let model_out = ModelGenOutput {
            generation_id: out.generation_id,
            asset_id: out.asset_id,
            rbxm_bytes: out.rbxm_bytes,
            glb_bytes: out.glb_bytes,
            publish_error: out.publish_error,
        };
        return insert_generated_mesh(ed, model_out, prompt, target_box);
    }

    // Case 2: Backend returned PBR map URLs — attach/update a `SurfaceAppearance` on the target MeshPart(s).
    let has_any_map = out.color_map_url.is_some()
        || out.normal_map_url.is_some()
        || out.roughness_map_url.is_some()
        || out.metalness_map_url.is_some();
    if !has_any_map {
        return Err(
            "Texture generation completed, but returned neither a textured mesh nor PBR map URLs."
                .into(),
        );
    }

    if !ed.game.doc.exists(target_ref) {
        return Err("Target MeshPart no longer exists in the place.".into());
    }
    let mesh_parts: Vec<Ref> = if ed.game.doc.class_of(target_ref).as_deref() == Some("MeshPart") {
        vec![target_ref]
    } else {
        ed.game
            .doc
            .dom
            .descendants_of(target_ref)
            .filter(|i| i.class.as_str() == "MeshPart")
            .map(|i| i.referent())
            .collect()
    };
    if mesh_parts.is_empty() {
        return Err(format!(
            "No MeshPart found at '{}' to attach generated SurfaceAppearance.",
            tree::path(&ed.game.doc, target_ref)
        ));
    }

    let mut applied = Vec::new();
    for mp in mesh_parts {
        let existing_sa = ed
            .game
            .doc
            .dom
            .get_by_ref(mp)
            .and_then(|i| {
                i.children().iter().copied().find(|&c| {
                    ed.game.doc.class_of(c).as_deref() == Some("SurfaceAppearance")
                })
            });
        let sa_ref = match existing_sa {
            Some(r) => r,
            None => ed
                .game
                .doc
                .insert(mp, InstanceBuilder::new("SurfaceAppearance").with_name("SurfaceAppearance")),
        };
        let mut edits = Vec::new();
        if let Some(u) = out.color_map_url.as_deref() {
            edits.push((sa_ref, ustr("ColorMap"), Variant::ContentId(ContentId::from(u))));
        }
        if let Some(u) = out.normal_map_url.as_deref() {
            edits.push((sa_ref, ustr("NormalMap"), Variant::ContentId(ContentId::from(u))));
        }
        if let Some(u) = out.roughness_map_url.as_deref() {
            edits.push((
                sa_ref,
                ustr("RoughnessMap"),
                Variant::ContentId(ContentId::from(u)),
            ));
        }
        if let Some(u) = out.metalness_map_url.as_deref() {
            edits.push((
                sa_ref,
                ustr("MetalnessMap"),
                Variant::ContentId(ContentId::from(u)),
            ));
        }
        ed.game
            .doc
            .set_props("Apply generated SurfaceAppearance", edits, None);
        applied.push(tree::path(&ed.game.doc, mp));
    }

    Ok(format!(
        "Applied generated PBR texture (generationId: {}) to {}.",
        out.generation_id,
        applied.join(", ")
    ))
}

// ---------------------------------------------------------------------------
// DOM & geometry utilities
// ---------------------------------------------------------------------------

fn unwrap_world_child_model(dom: &mut WeakDom) {
    let roots = dom.root().children().to_vec();
    for root_r in roots {
        let world_child = dom.get_by_ref(root_r).and_then(|inst| {
            if inst.class.as_str() != "Model" {
                return None;
            }
            inst.children().iter().copied().find(|&c| {
                dom.get_by_ref(c)
                    .is_some_and(|ci| ci.class.as_str() == "Model" && ci.name == "world")
            })
        });
        if let Some(wc) = world_child {
            let grandchildren = dom
                .get_by_ref(wc)
                .map(|i| i.children().to_vec())
                .unwrap_or_default();
            for gc in grandchildren {
                dom.transfer_within(gc, root_r);
            }
            dom.destroy(wc);
        }
    }
}

fn scale_dom_roots(dom: &mut WeakDom, roots: &[Ref], pivot: Vec3, factor: f32) {
    let mut all = Vec::new();
    for &r in roots {
        all.push(r);
        for d in dom.descendants_of(r) {
            all.push(d.referent());
        }
    }
    for r in all {
        let Some(inst) = dom.get_by_ref_mut(r) else {
            continue;
        };
        if doc::is_a(&inst.class, "BasePart") {
            if let Some(Variant::Vector3(sz)) = inst.properties.get_mut(&ustr("Size")) {
                sz.x *= factor;
                sz.y *= factor;
                sz.z *= factor;
            }
            if let Some(Variant::CFrame(cf)) = inst.properties.get_mut(&ustr("CFrame")) {
                let p = Vec3::new(cf.position.x, cf.position.y, cf.position.z);
                let np = pivot + (p - pivot) * factor;
                cf.position = RbxVec3::new(np.x, np.y, np.z);
            }
        } else if inst.class.as_str() == "Model" {
            if let Some(Variant::CFrame(wp)) = inst.properties.get_mut(&ustr("WorldPivot")) {
                let p = Vec3::new(wp.position.x, wp.position.y, wp.position.z);
                let np = pivot + (p - pivot) * factor;
                wp.position = RbxVec3::new(np.x, np.y, np.z);
            }
        }
    }
}

fn position_ref_on_ground(
    doc: &mut Document,
    root_ref: Ref,
    target: Vec3,
    world_boxes: &[(Vec3, Vec3)],
) {
    let Some((lo, hi)) = crate::toolbox::insert::aabb(&doc.dom, &[root_ref]) else {
        // No generated BaseParts yet; set WorldPivot cleanly at target.
        let half_y = match doc.prop(root_ref, "Size") {
            Some(Variant::Vector3(v)) => v.y * 0.5,
            _ => 2.0,
        };
        let cf = CFrame::new(
            RbxVec3::new(target.x, target.y + half_y, target.z),
            Matrix3::identity(),
        );
        doc.set_props(
            "Position ProceduralModel",
            vec![(root_ref, ustr("WorldPivot"), Variant::CFrame(cf))],
            None,
        );
        return;
    };
    let delta = crate::toolbox::insert::move_to(lo, hi, target, world_boxes);
    if delta.length_squared() < 1e-6 {
        return;
    }
    let mut edits = Vec::new();
    let mut stack = vec![root_ref];
    while let Some(r) = stack.pop() {
        if let Some(inst) = doc.dom.get_by_ref(r) {
            for &c in inst.children() {
                stack.push(c);
            }
            if doc::is_a(&inst.class, "BasePart") {
                if let Some(Variant::CFrame(mut cf)) = doc.prop(r, "CFrame") {
                    cf.position.x += delta.x;
                    cf.position.y += delta.y;
                    cf.position.z += delta.z;
                    edits.push((r, ustr("CFrame"), Variant::CFrame(cf)));
                }
            } else if doc::is_a(&inst.class, "Model") {
                let mut cf = match doc.prop(r, "WorldPivot") {
                    Some(Variant::CFrame(cf)) => cf,
                    _ => CFrame::new(RbxVec3::new(0.0, 0.0, 0.0), Matrix3::identity()),
                };
                cf.position.x += delta.x;
                cf.position.y += delta.y;
                cf.position.z += delta.z;
                edits.push((r, ustr("WorldPivot"), Variant::CFrame(cf)));
            }
        }
    }
    if !edits.is_empty() {
        doc.set_props("Position generated model", edits, None);
    }
}

pub fn resolve_base_material(name: Option<&str>) -> (&'static str, u32) {
    const TABLE: &[(&str, u32)] = &[
        ("Plastic", 256),
        ("SmoothPlastic", 272),
        ("Wood", 512),
        ("WoodPlanks", 528),
        ("Slate", 800),
        ("Concrete", 816),
        ("CorrodedMetal", 1040),
        ("DiamondPlate", 1056),
        ("Foil", 1072),
        ("Metal", 1088),
        ("Grass", 1280),
        ("Sand", 1296),
        ("Fabric", 1312),
        ("Granite", 832),
        ("Marble", 784),
        ("Pebble", 848),
        ("Brick", 848),
        ("Cobblestone", 864),
        ("Rock", 896),
        ("Sandstone", 912),
        ("Basalt", 788),
        ("CrackedLava", 804),
        ("Glacier", 1552),
        ("Snow", 1328),
        ("Ice", 1536),
        ("Mud", 1344),
        ("Ground", 1360),
        ("Asphalt", 1376),
        ("Salt", 1392),
        ("Pavement", 1408),
        ("Limestone", 820),
        ("LeafyGrass", 1284),
        ("Cardboard", 2304),
        ("Carpet", 2305),
        ("CeramicTiles", 2306),
        ("ClayRoofTiles", 2307),
        ("RoofShingles", 2308),
        ("Leather", 2309),
        ("Plaster", 2310),
        ("Rubber", 2311),
    ];
    let Some(raw) = name.map(str::trim).filter(|s| !s.is_empty()) else {
        return ("Plastic", 256);
    };
    let clean = raw.strip_prefix("Enum.Material.").unwrap_or(raw);
    // Studio MaterialGenTool excludes Neon, Glass, ForceField, Air, Water.
    if matches!(
        clean.to_ascii_lowercase().as_str(),
        "neon" | "glass" | "forcefield" | "air" | "water"
    ) {
        return ("Plastic", 256);
    }
    if let Some(&(canonical, fallback_val)) = TABLE
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(clean))
    {
        // Prefer exact enum value from reflection table when available.
        let val = doc::enum_item_value("Material", canonical).unwrap_or(fallback_val);
        return (canonical, val);
    }
    ("Plastic", 256)
}

fn uniquify_child_name(doc: &Document, parent: Ref, base: &str) -> String {
    if doc.find_child(parent, base).is_none() {
        return base.to_string();
    }
    for i in 2..1000 {
        let cand = format!("{base}_{i}");
        if doc.find_child(parent, &cand).is_none() {
            return cand;
        }
    }
    base.to_string()
}

pub fn make_short_asset_name(prompt: &str, fallback: &str) -> String {
    let words: Vec<String> = prompt
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(3)
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => {
                    let mut s = first.to_uppercase().to_string();
                    s.push_str(&chars.as_str().to_ascii_lowercase());
                    s
                }
                None => String::new(),
            }
        })
        .collect();
    let joined = words.join("");
    if joined.is_empty() {
        fallback.to_string()
    } else {
        joined
    }
}

// ---------------------------------------------------------------------------
// Edit-mode debounced ProceduralModel auto-regeneration watcher (550 ms)
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
pub fn poll_edit_procedural_models(ed: &mut Editor, ctx: &egui::Context) {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::hash::{Hash, Hasher};
    use std::time::{Duration, Instant};

    const DEBOUNCE: Duration = Duration::from_millis(550);

    #[derive(Default)]
    struct WatchState {
        last_doc_id: u64,
        last_version: u64,
        /// `(pm_ref) -> (fingerprint, pending_fire_at)`
        tracked: HashMap<Ref, (u64, Option<Instant>)>,
    }

    thread_local! {
        static WATCH: RefCell<WatchState> = RefCell::new(WatchState::default());
    }

    if ed.game.play.is_some() || ed.place_loading() {
        return;
    }

    let doc_id = ed.game.doc.id;
    let doc_ver = ed.game.doc.place_revision;
    let now = Instant::now();

    let (due_refs, next_wait): (Vec<Ref>, Option<Duration>) = WATCH.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.last_doc_id != doc_id {
            st.last_doc_id = doc_id;
            st.last_version = u64::MAX;
            st.tracked.clear();
        }

        let has_pending = st.tracked.values().any(|(_, t)| t.is_some());
        if st.last_version == doc_ver && !has_pending {
            return (Vec::new(), None);
        }

        if st.last_version != doc_ver {
            st.last_version = doc_ver;
            let mut alive = std::collections::HashSet::new();
            if let Some(ws) = ed.game.doc.workspace() {
                for inst in ed.game.doc.dom.descendants_of(ws) {
                    if inst.class.as_str() != "ProceduralModel" {
                        continue;
                    }
                    let r = inst.referent();
                    alive.insert(r);
                    let fp = procedural_model_fingerprint(&ed.game.doc, r);
                    let has_gen = matches!(
                        ed.game.doc.prop(r, "Generator"),
                        Some(Variant::Ref(g)) if g.is_some()
                    );
                    let has_generated = inst.children().iter().any(|&c| {
                        ed.game.doc.class_of(c).as_deref() == Some("GeneratedFolder")
                    });
                    match st.tracked.get_mut(&r) {
                        Some((old_fp, pending)) => {
                            if *old_fp != fp {
                                *old_fp = fp;
                                *pending = has_gen.then_some(now + DEBOUNCE);
                            }
                        }
                        None => {
                            let initial_pending = (has_gen && !has_generated).then_some(now);
                            st.tracked.insert(r, (fp, initial_pending));
                        }
                    }
                }
            }
            st.tracked.retain(|r, _| alive.contains(r));
        }

        let mut due = Vec::new();
        let mut soonest: Option<Duration> = None;
        for (&r, (_, pending)) in st.tracked.iter_mut() {
            if let Some(at) = *pending {
                if now >= at {
                    *pending = None;
                    due.push(r);
                } else {
                    let rem = at.saturating_duration_since(now);
                    soonest = Some(soonest.map_or(rem, |s| s.min(rem)));
                }
            }
        }
        (due, soonest)
    });

    if let Some(wait) = next_wait {
        ctx.request_repaint_after(wait.max(Duration::from_millis(16)));
    }

    if due_refs.is_empty() {
        return;
    }

    for pm_ref in due_refs {
        if !ed.game.doc.exists(pm_ref) {
            continue;
        }
        let _ = ed.plugins.with_edit_vm(&mut ed.game.doc, |rt| {
            rustudio_engine::runtime::domains::world::procedural_model::evaluate_in_runtime(
                rt, pm_ref,
            )
        });
        ed.game
            .doc
            .commit_pending_script_changes("Regenerate ProceduralModel");
    }

    // Refresh fingerprints & version after regeneration so we don't re-trigger on our own swap.
    let new_ver = ed.game.doc.place_revision;
    WATCH.with(|cell| {
        let mut st = cell.borrow_mut();
        st.last_version = new_ver;
        for (&r, (fp, _)) in st.tracked.iter_mut() {
            if ed.game.doc.exists(r) {
                *fp = procedural_model_fingerprint(&ed.game.doc, r);
            }
        }
    });

    fn procedural_model_fingerprint(doc: &Document, r: Ref) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        if let Some(Variant::Vector3(v)) = doc.prop(r, "Size") {
            v.x.to_bits().hash(&mut h);
            v.y.to_bits().hash(&mut h);
            v.z.to_bits().hash(&mut h);
        }
        if let Some(Variant::Attributes(attrs)) = doc.prop(r, "Attributes") {
            for (k, v) in attrs.iter() {
                if k.starts_with('$') || k.starts_with("RBX_") {
                    continue;
                }
                k.hash(&mut h);
                format!("{v:?}").hash(&mut h);
            }
        }
        if let Some(Variant::Ref(gen_ref)) = doc.prop(r, "Generator") {
            gen_ref.hash(&mut h);
            if let Some(Variant::String(src)) = doc.prop(gen_ref, "Source") {
                src.hash(&mut h);
            }
        }
        h.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_builder_rewrites_smart_size_and_attributes_and_wraps_module() {
        let raw = r#"
local width = SO.getAttribute("SmartWidth", 8)
local height = SO.getAttribute("SmartHeight", 12)
local depth = SO.getAttribute("SmartDepth", 6)
local woodColor = SO.getAttribute("WoodColor", Color3.fromRGB(160, 100, 50))
local hasRoof = SO.getAttribute("HasRoof", true)
local tower = GP.model("Watchtower", nil)
local base = GP.part("Base", Vector3.new(width, height, depth), tower)
base.Color = woodColor
return tower
"#;
        let deps = vec![
            PrimitiveDependency {
                module_name: "GP".into(),
                variable_name: "GP".into(),
                source: "return {}".into(),
            },
            PrimitiveDependency {
                module_name: "SO".into(),
                variable_name: "SO".into(),
                source: "return {}".into(),
            },
        ];
        let built = build_procedural_model_module("gen-123", raw, &deps, None, None);
        assert_eq!(built.object_name, "Watchtower");
        assert_eq!(built.smart_size, Vec3::new(8.0, 12.0, 6.0));
        assert!(matches!(
            built.attributes.get("HasRoof"),
            Some(Variant::Bool(true))
        ));
        assert!(matches!(
            built.attributes.get("WoodColor"),
            Some(Variant::Color3(_))
        ));
        assert!(built
            .generator_source
            .contains("local GP = require(script.Dependencies.GP)"));
        assert!(built
            .generator_source
            .contains("local SO = require(script.Dependencies.SO)"));
        assert!(built.generator_source.contains("parameters.Size.X"));
        assert!(built.generator_source.contains("parameters.Size.Y"));
        assert!(built.generator_source.contains("parameters.Size.Z"));
        assert!(built
            .generator_source
            .contains("tower.WorldPivot = CFrame.identity"));
        assert!(built
            .generator_source
            .contains("tower.Parent = targetContainer"));
        assert!(!built.generator_source.contains("\treturn tower\n"));
        assert!(built
            .generator_source
            .contains("Watchtower.OnGenerate = function(parameters: Parameters, targetContainer: Instance)"));
        assert!(built.dependencies[1]
            .1
            .starts_with("local GP = require(script.Parent.GP)\n"));
    }

    #[test]
    fn slash_command_matching_and_hints() {
        let all = matching_slash_commands("/");
        assert_eq!(all.len(), 4);
        let mesh = matching_slash_commands("/generate_m");
        assert_eq!(mesh.len(), 2); // generate_mesh, generate_material
        assert!(matching_slash_commands("/generate_mesh a sword").is_empty());
        let hint = slash_command_context_hint("/generate_mesh a medieval sword").unwrap();
        assert!(hint.contains("generate_mesh"));
        assert!(hint.contains("a medieval sword"));
    }
}
