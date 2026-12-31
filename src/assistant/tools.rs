//! Roblox Studio Assistant tool definitions and execution adapters.
//!
//! Uses Roblox Studio's official Assistant tool names and argument schemas so
//! Roblox's server-managed `/v1/system-prompt` and LLM gateway work with full
//! accuracy, while delegating scene/Luau/play/capture work to Rustudio's
//! existing editor & MCP engine (`src/mcp/exec.rs`).

use std::collections::BTreeMap;

use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{ustr, InstanceBuilder};
use rustudio_account::assistant::ToolDefinition;
use rustudio_core::doc::Document;
use serde_json::{json, Value as J};

use crate::app::Editor;
use crate::mcp::server::ToolResult;
use crate::mcp::{tree, Op, Step};

use super::{AskQuestion, AskQuestionOption, PlanItem, PlanState};

/// Outcome of invoking a single Assistant tool on the editor UI thread.
pub(crate) enum ToolExec {
    /// Finished immediately with a tool result (array of content blocks + `is_error`).
    Done { content: Vec<J>, is_error: bool },
    /// Delegates to an async MCP editor operation (`run_luau`, `play`, `stop`, `screenshot`).
    McpOp { op: Op, timeout_secs: u64, is_screenshot: bool },
    /// Runs a Roblox web search on the Assistant background worker.
    BgSearchAsset { query: String, asset_type: String, limit: u32 },
    /// Downloads a Roblox asset on the Assistant background worker, then inserts it on UI thread.
    BgInsertAsset {
        asset_id: u64,
        asset_name: Option<String>,
        asset_type: Option<String>,
        parent_path: Option<String>,
    },
    /// Runs Roblox `/generate_procedural_model` (`primitive-generations`) on background worker.
    BgGenerateProceduralModel {
        request: rustudio_account::generation::PrimitiveGenRequest,
        fallback_name: Option<String>,
    },
    /// Runs Roblox `/generate_mesh` (`model-generations` + `asset-upload`) on background worker.
    BgGenerateMesh {
        request: rustudio_account::generation::ModelGenRequest,
        target_box: Option<(glam::Vec3, glam::Vec3)>,
    },
    /// Runs Roblox `/generate_material` (`material-generation/v2/*`) on background worker.
    BgGenerateMaterial {
        request: rustudio_account::generation::MaterialGenRequest,
        base_material: Option<String>,
        material_pattern: Option<String>,
        material_id: Option<String>,
        apply_to_selection: bool,
    },
    /// Runs Roblox `/generate_texture` (`texture-generations`) on background worker.
    BgGenerateTexture {
        request: rustudio_account::generation::TextureGenRequest,
        target_ref: Ref,
    },
    /// Pauses for the user to answer interactive questions in the chat panel.
    AwaitUserQuestions { questions: Vec<AskQuestion> },
}

impl ToolExec {
    pub fn ok_text(text: impl Into<String>) -> Self {
        Self::Done {
            content: vec![json!({ "type": "text", "text": text.into() })],
            is_error: false,
        }
    }

    pub fn ok_json(v: &J) -> Self {
        Self::ok_text(serde_json::to_string_pretty(v).unwrap_or_default())
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self::Done {
            content: vec![json!({ "type": "text", "text": msg.into() })],
            is_error: true,
        }
    }
}

/// Whether this tool mutates the place, runs arbitrary Luau, or toggles Play mode
/// (and therefore requires approval when Auto-Approve is off).
pub fn is_mutating_tool(name: &str) -> bool {
    if matches!(
        name,
        "execute_luau"
            | "multi_edit"
            | "insert_asset"
            | "start_stop_play"
            | "generate_procedural_model"
            | "generate_mesh"
            | "generate_material"
            | "generate_texture"
    ) {
        return true;
    }
    crate::mcp::tools::find(name).is_some_and(|t| t.write)
}

/// Returns the full tool suite for BYOK providers: every available Rustudio MCP tool
/// (filtered to read-only in Plan mode), plus Assistant-native planning, Q&A, `multi_edit`,
/// and (when signed in to Roblox) Creator Store asset search/insert.
pub fn byok_tool_definitions(plan_mode: bool, has_roblox_session: bool) -> Vec<ToolDefinition> {
    let mut tools = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for entry in crate::mcp::tools::list() {
        let Some(name) = entry.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        if plan_mode && crate::mcp::tools::find(name).is_some_and(|t| t.write) {
            continue;
        }
        let description = entry
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let input_schema = entry
            .get("inputSchema")
            .cloned()
            .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
        seen.insert(name.to_string());
        tools.push(ToolDefinition {
            name: name.to_string(),
            description,
            input_schema,
        });
    }

    // Add Assistant-native helpers that aren't in MCP (multi_edit, planning, ask_questions, Creator Store).
    for extra in tool_definitions(plan_mode) {
        let include = match extra.name.as_str() {
            "multi_edit" | "update_plan" | "complete_todo_items" | "finalize_plan" | "ask_questions"
            | super::skills::TOOL_NAME => true,
            "search_asset"
            | "insert_asset"
            | "generate_procedural_model"
            | "generate_mesh"
            | "generate_material"
            | "generate_texture" => has_roblox_session,
            _ => false,
        };
        if include && seen.insert(extra.name.clone()) {
            tools.push(extra);
        }
    }

    tools
}

/// Returns the tool definitions sent to Roblox's `/v1/system-prompt` and `/v1/conversation`.
/// In `Plan` mode, write/execution tools are withheld so the Assistant only inspects and plans.
pub fn tool_definitions(plan_mode: bool) -> Vec<ToolDefinition> {
    let mut tools = vec![
        ToolDefinition {
            name: "get_studio_state".into(),
            description: "Returns the current Studio state: Edit/Play/Run mode, available DataModels, open place name/IDs, active script, current Explorer selection, and instance count.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {},
                "required": []
            }),
        },
        ToolDefinition {
            name: "search_game_tree".into(),
            description: "Explore the Roblox game hierarchy tree with flat JSON output. Returns an array of objects with name, className, fullPath, parentName, and optional childSummary / unexploredChildCount when max_depth is reached.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Optional starting instance path (e.g. 'Workspace', 'ServerScriptService', 'game'). Defaults to 'game'." },
                    "instance_type": { "type": "string", "description": "Optional Roblox class name filter (supports IsA inheritance, e.g. 'BasePart', 'LuaSourceContainer')." },
                    "keywords": { "type": "string", "description": "Optional comma- or space-separated case-insensitive name keywords." },
                    "max_depth": { "type": "integer", "description": "Maximum traversal depth from start path (default 3, max 12)." },
                    "datamodel_type": { "type": "string", "enum": ["Edit", "Server", "Client"], "description": "Target DataModel ('Edit' in edit mode)." }
                },
                "required": []
            }),
        },
        ToolDefinition {
            name: "inspect_instance".into(),
            description: "Inspect a specific instance in detail: className, path, properties, attributes, tags, and immediate children.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Instance path (e.g. 'Workspace.SpawnLocation' or 'game.ServerScriptService.Main')." },
                    "datamodel_type": { "type": "string", "enum": ["Edit", "Server", "Client"] }
                },
                "required": ["path"]
            }),
        },
        ToolDefinition {
            name: "script_read".into(),
            description: "Read the Luau source code of a Script, LocalScript, or ModuleScript with 1-based line numbers.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "target_file": { "type": "string", "description": "Dot-separated path to the script (e.g. 'ServerScriptService.GameManager' or 'game.StarterPlayer.StarterPlayerScripts.Client')." },
                    "should_read_entire_file": { "type": "boolean", "description": "Whether to read the entire script (default true). Set false to use a line range." },
                    "start_line_one_indexed": { "type": "integer", "description": "1-based start line (inclusive)." },
                    "end_line_one_indexed_inclusive": { "type": "integer", "description": "1-based end line (inclusive)." }
                },
                "required": ["target_file"]
            }),
        },
        ToolDefinition {
            name: "script_search".into(),
            description: "Search for Script, LocalScript, and ModuleScript instances in the place by name or path keywords.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "keywords": { "type": "string", "description": "Space- or comma-separated keywords to match against script names and paths." }
                },
                "required": ["keywords"]
            }),
        },
        ToolDefinition {
            name: "script_grep".into(),
            description: "Search across all scripts' Source code in the place for a text substring, returning matching script paths and line numbers.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Text pattern to search for in script sources." }
                },
                "required": ["query"]
            }),
        },
        ToolDefinition {
            name: "get_console_output".into(),
            description: "Read recent lines from the Studio Output console (prints, warnings, errors).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "description": "Maximum number of recent lines to return (default 100)." }
                },
                "required": []
            }),
        },
        ToolDefinition {
            name: "screen_capture".into(),
            description: "Capture the current 3D viewport and visually analyze what is rendered on screen (colors, objects, lighting, 2D UI). Returns an accurate visual description of the captured viewport.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "question": {
                        "type": "string",
                        "description": "Optional specific visual question to focus on when analyzing the screenshot (e.g. 'What color is the baseplate?')."
                    }
                },
                "required": []
            }),
        },
        ToolDefinition {
            name: "search_asset".into(),
            description: "Search the Roblox Creator Store for free/verified models, meshes, decals, images, or audio assets.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search keywords (e.g. 'medieval sword', 'tree', 'coin sound')." },
                    "assetType": { "type": "string", "enum": ["Model", "Mesh", "Decal", "Image", "Audio"], "description": "Asset category (default 'Model')." },
                    "limit": { "type": "integer", "description": "Max results to return (default 10, max 25)." }
                },
                "required": ["query"]
            }),
        },
        ToolDefinition {
            name: "update_plan".into(),
            description: "Create or update a structured implementation plan with todo items visible to the user.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "planId": { "type": "string", "description": "Identifier for this plan." },
                    "title": { "type": "string", "description": "Short title for the plan." },
                    "summary": { "type": "string", "description": "Brief overview of the plan." },
                    "todo": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Ordered list of actionable todo steps."
                    },
                    "completeDescription": { "type": "string", "description": "Summary when the plan is complete." }
                },
                "required": ["planId"]
            }),
        },
        ToolDefinition {
            name: "complete_todo_items".into(),
            description: "Mark one or more todo items in the active plan as completed by their 1-based indices.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "indices": {
                        "type": "array",
                        "items": { "type": "integer" },
                        "description": "1-based indices of todo items to mark complete."
                    }
                },
                "required": ["indices"]
            }),
        },
        ToolDefinition {
            name: "ask_questions".into(),
            description: "Ask the user one or more clarifying questions with optional selectable choices.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "questions": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "question": { "type": "string" },
                                "options": {
                                    "type": "array",
                                    "items": { "type": "string" }
                                }
                            },
                            "required": ["question"]
                        }
                    }
                },
                "required": ["questions"]
            }),
        },
    ];

    if plan_mode {
        tools.push(ToolDefinition {
            name: "finalize_plan".into(),
            description: "Finalize and present the implementation plan for user review in Plan mode.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Plan name." },
                    "plan": {
                        "type": "object",
                        "properties": {
                            "title": { "type": "string" },
                            "summary": { "type": "string" },
                            "todo": { "type": "array", "items": { "type": "string" } }
                        },
                        "required": ["title", "summary"]
                    }
                },
                "required": ["name", "plan"]
            }),
        });
    } else {
        tools.extend([
            ToolDefinition {
                name: "multi_edit".into(),
                description: "Edit a script's source code via ordered exact string replacements (or create a new Script/LocalScript/ModuleScript if it does not exist yet when className is provided). Always prefer multi_edit over execute_luau for editing scripts.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "file_path": { "type": "string", "description": "Dot-separated path to the script (e.g. 'ServerScriptService.CoinManager')." },
                        "edits": {
                            "type": "array",
                            "description": "Ordered list of search-and-replace edits. Use old_string='' on a new or empty script to write initial contents.",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "old_string": { "type": "string", "description": "Exact existing text to replace (empty string when creating a new script)." },
                                    "new_string": { "type": "string", "description": "Replacement text." },
                                    "replace_all": { "type": "boolean", "description": "Replace all occurrences instead of requiring a unique match (default false)." }
                                },
                                "required": ["old_string", "new_string"]
                            }
                        },
                        "className": { "type": "string", "enum": ["Script", "LocalScript", "ModuleScript"], "description": "Required when creating a new script that does not yet exist." }
                    },
                    "required": ["file_path", "edits"]
                }),
            },
            ToolDefinition {
                name: "execute_luau".into(),
                description: "Execute Luau code inside Studio (like the Command Bar) to create/modify 3D parts, instances, lighting, UI, or run diagnostics. Returns printed output and return values. Must NOT be used to edit script Source — use multi_edit for scripts.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "code": { "type": "string", "description": "The Luau code to execute." },
                        "datamodel_type": { "type": "string", "enum": ["Edit", "Server", "Client"], "description": "Target DataModel (default 'Edit')." }
                    },
                    "required": ["code"]
                }),
            },
            ToolDefinition {
                name: "insert_asset".into(),
                description: "Insert a Roblox asset (Model, Mesh, Decal, Image, Audio) into the place by its numeric asset ID.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "assetId": { "type": "integer", "description": "Numeric Roblox asset ID." },
                        "assetName": { "type": "string", "description": "Name to assign to the inserted instance." },
                        "assetType": { "type": "string", "enum": ["Model", "Package", "Mesh", "MeshPart", "Image", "Decal", "Audio", "Video", "Animation"] },
                        "parentPath": { "type": "string", "description": "Parent instance path (default 'Workspace')." }
                    },
                    "required": ["assetId"]
                }),
            },
            ToolDefinition {
                name: "start_stop_play".into(),
                description: "Start or stop a Play / Run test session in Studio.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "is_start": { "type": "boolean", "description": "true to start Play mode, false to stop." },
                        "mode": { "type": "string", "enum": ["play", "run", "stop"], "description": "Optional explicit mode ('play' = server+client, 'run' = server only, 'stop')." }
                    },
                    "required": ["is_start"]
                }),
            },
        ]);
        tools.extend(super::gen_tools::generation_tool_definitions());
    }

    // Read-only, so Plan mode keeps it too.
    tools.extend(super::skills::tool_definition(&super::skills::enabled()));

    tools
}

/// Converts a Roblox MCP `ToolResult` (from `src/mcp/exec.rs`) into Assistant API content blocks.
pub fn mcp_result_to_content(res: ToolResult, is_screenshot: bool) -> (Vec<J>, bool) {
    if is_screenshot && !res.is_error {
        let mut out = Vec::new();
        for block in &res.content {
            if block.get("type").and_then(|v| v.as_str()) == Some("image") {
                if let Some(data) = block.get("data").and_then(|v| v.as_str()) {
                    let mime = block
                        .get("mimeType")
                        .and_then(|v| v.as_str())
                        .unwrap_or("image/png");
                    out.push(json!({
                        "type": "image",
                        "mimeType": mime,
                        "data": data
                    }));
                }
            } else {
                out.push(block.clone());
            }
        }
        if !out.is_empty() {
            return (out, false);
        }
    }
    (res.content, res.is_error)
}

/// Builds a concise system-reminder string describing the current Studio state,
/// matching `StudioLLMSystemReminder` in Roblox Studio.
pub fn build_studio_context_reminder(ed: &Editor) -> String {
    let mut lines = Vec::new();
    let mode = if ed.game.is_playing() { "Play" } else { "Edit" };
    lines.push(format!("- Current Studio Mode: {mode}"));
    if ed.game.is_playing() {
        lines.push("- Available DataModels: Client, Server".into());
    } else {
        lines.push("- Available DataModels: Edit".into());
    }
    if let Some(origin) = &ed.game.doc.cloud {
        lines.push(format!(
            "- Place: {} (placeId={}, universeId={})",
            origin.name, origin.place_id, origin.universe_id
        ));
    } else if let Some(p) = &ed.game.doc.path {
        lines.push(format!("- Local file: {}", p.display()));
    }
    if !ed.game.doc.selection.is_empty() {
        let sel: Vec<String> = ed
            .game
            .doc
            .selection
            .iter()
            .take(8)
            .map(|r| {
                let cls = ed
                    .game
                    .doc
                    .dom
                    .get_by_ref(*r)
                    .map(|i| i.class.as_str())
                    .unwrap_or("Instance");
                format!("{} ({cls})", tree::path(&ed.game.doc, *r))
            })
            .collect();
        let more = ed.game.doc.selection.len().saturating_sub(sel.len());
        let suffix = if more > 0 { format!(" (+{more} more)") } else { String::new() };
        lines.push(format!("- Current Selection: {}{suffix}", sel.join(", ")));
    }
    format!("<system-reminder>\n{}\n</system-reminder>", lines.join("\n"))
}

/// Executes one Assistant tool call against `Editor`.
pub(crate) fn execute_tool(ed: &mut Editor, ctx: &egui::Context, name: &str, args: &J) -> ToolExec {
    match name {
        "get_studio_state" => exec_get_studio_state(ed),
        "search_game_tree" => exec_search_game_tree(&ed.game.doc, args),
        "inspect_instance" => exec_inspect_instance(ed, ctx, args),
        "script_read" => exec_script_read(ed, ctx, args),
        "script_search" => exec_script_search(&ed.game.doc, args),
        "script_grep" => exec_script_grep(ed, ctx, args),
        "multi_edit" => exec_multi_edit(ed, args),
        "execute_luau" => exec_luau(ed, ctx, args),
        "get_console_output" => exec_console_output(ed, ctx, args),
        "start_stop_play" => exec_start_stop_play(ed, ctx, args),
        "screen_capture" => exec_screen_capture(ed, ctx),
        "search_asset" => exec_search_asset(args),
        "insert_asset" => exec_insert_asset(args),
        "generate_procedural_model" => exec_generate_procedural_model(ed, args),
        "generate_mesh" => exec_generate_mesh(ed, args),
        "generate_material" => exec_generate_material(ed, args),
        "generate_texture" => exec_generate_texture(ed, args),
        "update_plan" => exec_update_plan(ed, args),
        "complete_todo_items" => exec_complete_todo_items(ed, args),
        "finalize_plan" => exec_finalize_plan(ed, args),
        "ask_questions" => exec_ask_questions(args),
        super::skills::TOOL_NAME => match str_arg(args, &["skill_name"]) {
            Some(name) => match super::skills::load(name) {
                Ok(text) => ToolExec::ok_text(text),
                Err(e) => ToolExec::err(e),
            },
            None => ToolExec::err("Error: skill_name is required."),
        },
        other => {
            // Full Rustudio MCP passthrough for BYOK providers (40+ desktop / 24+ web tools).
            if crate::mcp::tools::find(other).is_some() {
                let is_screenshot = other == "screenshot";
                match ed.agent_call(ctx, other, args) {
                    Step::Done(r) => {
                        let (content, is_error) = mcp_result_to_content(r, is_screenshot);
                        ToolExec::Done { content, is_error }
                    }
                    Step::Wait(op, limit) => ToolExec::McpOp {
                        op,
                        timeout_secs: limit.as_secs().max(20),
                        is_screenshot,
                    },
                }
            } else {
                ToolExec::err(format!("Unsupported tool '{other}' in Rustudio Assistant."))
            }
        }
    }
}

fn str_arg<'a>(a: &'a J, keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(s) = a.get(*k).and_then(|v| v.as_str()) {
            return Some(s);
        }
    }
    None
}

fn resolve_path(doc: &Document, raw: &str) -> Result<Ref, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("game") {
        return Ok(doc.dom.root_ref());
    }
    tree::resolve(doc, trimmed).or_else(|_| {
        // Also tolerate leading "game." or "DataModel."
        let stripped = trimmed
            .strip_prefix("game.")
            .or_else(|| trimmed.strip_prefix("DataModel."))
            .unwrap_or(trimmed);
        tree::resolve(doc, stripped)
    })
}

fn exec_get_studio_state(ed: &Editor) -> ToolExec {
    let mode = if ed.game.is_playing() { "Play" } else { "Edit" };
    let place_name = ed
        .game
        .doc
        .cloud
        .as_ref()
        .map(|c| c.name.clone())
        .or_else(|| {
            ed.game
                .doc
                .path
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "Untitled".into());
    let selection: Vec<J> = ed
        .game
        .doc
        .selection
        .iter()
        .take(20)
        .filter_map(|r| {
            let inst = ed.game.doc.dom.get_by_ref(*r)?;
            Some(json!({
                "name": inst.name,
                "className": inst.class.as_str(),
                "path": tree::path(&ed.game.doc, *r),
            }))
        })
        .collect();
    ToolExec::ok_json(&json!({
        "mode": mode,
        "availableDataModels": if ed.game.is_playing() { vec!["Client", "Server"] } else { vec!["Edit"] },
        "placeName": place_name,
        "placeId": ed.game.doc.cloud.as_ref().map(|c| c.place_id).unwrap_or(0),
        "universeId": ed.game.doc.cloud.as_ref().map(|c| c.universe_id).unwrap_or(0),
        "instanceCount": ed.game.doc.dom.len(),
        "selection": selection,
    }))
}

fn exec_search_game_tree(doc: &Document, args: &J) -> ToolExec {
    let start_path = str_arg(args, &["path"]).unwrap_or("game");
    let start = match resolve_path(doc, start_path) {
        Ok(r) => r,
        Err(e) => return ToolExec::err(format!("Could not find instance at path '{start_path}': {e}")),
    };
    let max_depth = args
        .get("max_depth")
        .and_then(|v| v.as_u64())
        .unwrap_or(3)
        .clamp(1, 12) as usize;
    let instance_type = str_arg(args, &["instance_type", "class"]);
    let keywords: Vec<String> = str_arg(args, &["keywords", "name"])
        .unwrap_or("")
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let has_filter = instance_type.is_some() || !keywords.is_empty();

    const MAX_NODES: usize = 250;
    const MAX_VISITED: usize = 250_000;
    let mut nodes: Vec<J> = Vec::new();
    let mut visited: usize = 0;
    let mut truncated = false;

    // BFS queue: (ref, depth)
    let mut queue = std::collections::VecDeque::new();
    if start == doc.dom.root_ref() {
        for &c in doc.dom.root().children() {
            queue.push_back((c, 1usize));
        }
    } else {
        queue.push_back((start, 0usize));
    }

    while let Some((r, depth)) = queue.pop_front() {
        visited += 1;
        if visited > MAX_VISITED {
            truncated = true;
            break;
        }
        let Some(inst) = doc.dom.get_by_ref(r) else {
            continue;
        };
        let matches_type = instance_type
            .map(|t| rustudio_core::doc::is_a(inst.class.as_str(), t))
            .unwrap_or(true);
        let matches_kw = matches_type
            && (keywords.is_empty() || {
                let name_lc = inst.name.to_ascii_lowercase();
                keywords.iter().any(|k| name_lc.contains(k))
            });

        let children = inst.children();
        let at_limit = depth >= max_depth;

        if matches_type && matches_kw {
            if nodes.len() >= MAX_NODES {
                truncated = true;
                break;
            }
            let parent_name = doc
                .dom
                .get_by_ref(inst.parent())
                .map(|p| p.name.as_str())
                .unwrap_or("game");
            let mut obj = json!({
                "name": inst.name,
                "className": inst.class.as_str(),
                "fullPath": tree::path(doc, r),
                "parentName": parent_name,
            });
            if at_limit && !children.is_empty() {
                let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
                for &ch in children {
                    if let Some(ci) = doc.dom.get_by_ref(ch) {
                        *counts.entry(ci.class.as_str()).or_insert(0) += 1;
                    }
                }
                let summary: Vec<String> = counts
                    .iter()
                    .take(6)
                    .map(|(cls, n)| format!("{n} {cls}"))
                    .collect();
                obj["childSummary"] = json!(format!("{} children ({})", children.len(), summary.join(", ")));
                obj["unexploredChildCount"] = json!(children.len());
            }
            nodes.push(obj);
        }

        if !at_limit || has_filter {
            if depth < max_depth {
                for &ch in children {
                    queue.push_back((ch, depth + 1));
                }
            }
        }
    }

    if nodes.is_empty() {
        return ToolExec::ok_text("No instances found matching the specified filters.");
    }
    let mut text = serde_json::to_string_pretty(&nodes).unwrap_or_default();
    if truncated {
        text.push_str(&format!("\n\nNote: Output limited to {MAX_NODES} nodes (results truncated)."));
    }
    ToolExec::ok_text(text)
}

fn exec_inspect_instance(ed: &mut Editor, ctx: &egui::Context, args: &J) -> ToolExec {
    let Some(path) = str_arg(args, &["path"]) else {
        return ToolExec::err("Error: missing required 'path' argument.");
    };
    let clean = path
        .strip_prefix("game.")
        .or_else(|| path.strip_prefix("DataModel."))
        .unwrap_or(path);
    match ed.agent_call(ctx, "get_properties", &json!({ "path": clean })) {
        Step::Done(r) => {
            // Also append immediate children summary like Roblox's InspectInstanceTool
            if !r.is_error {
                if let Ok(inst_ref) = resolve_path(&ed.game.doc, path) {
                    if let Some(inst) = ed.game.doc.dom.get_by_ref(inst_ref) {
                        let children: Vec<J> = inst
                            .children()
                            .iter()
                            .take(50)
                            .filter_map(|&c| {
                                let ci = ed.game.doc.dom.get_by_ref(c)?;
                                Some(json!({
                                    "name": ci.name,
                                    "className": ci.class.as_str(),
                                    "path": tree::path(&ed.game.doc, c),
                                }))
                            })
                            .collect();
                        if let Some(first_text) = r.content.first().and_then(|v| v.get("text")).and_then(|v| v.as_str()) {
                            if let Ok(mut parsed) = serde_json::from_str::<J>(first_text) {
                                parsed["children"] = json!({
                                    "childrenCount": inst.children().len(),
                                    "immediateChildren": children,
                                });
                                return ToolExec::ok_json(&parsed);
                            }
                        }
                    }
                }
            }
            ToolExec::Done {
                content: r.content,
                is_error: r.is_error,
            }
        }
        Step::Wait(op, limit) => ToolExec::McpOp {
            op,
            timeout_secs: limit.as_secs().max(10),
            is_screenshot: false,
        },
    }
}

fn exec_script_read(ed: &mut Editor, ctx: &egui::Context, args: &J) -> ToolExec {
    let Some(path) = str_arg(args, &["target_file", "file_path", "path"]) else {
        return ToolExec::err("Error: missing required 'target_file' argument.");
    };
    let clean = path
        .strip_prefix("game.")
        .or_else(|| path.strip_prefix("DataModel."))
        .unwrap_or(path);
    let start_arg = args.get("start_line_one_indexed").or_else(|| args.get("start_line"));
    let end_arg = args.get("end_line_one_indexed_inclusive").or_else(|| args.get("end_line"));
    let has_line_bounds = start_arg.is_some() || end_arg.is_some();
    let entire = args
        .get("should_read_entire_file")
        .and_then(|v| v.as_bool())
        .unwrap_or(!has_line_bounds);
    let mut mcp_args = json!({
        "path": clean,
        "max_bytes": super::MAX_TOOL_RESULT_CHARS,
    });
    if !entire || has_line_bounds {
        if let Some(s) = start_arg {
            mcp_args["start_line"] = s.clone();
        }
        if let Some(e) = end_arg {
            mcp_args["end_line"] = e.clone();
        }
    }
    match ed.agent_call(ctx, "get_source", &mcp_args) {
        Step::Done(r) => ToolExec::Done {
            content: r.content,
            is_error: r.is_error,
        },
        Step::Wait(op, limit) => ToolExec::McpOp {
            op,
            timeout_secs: limit.as_secs().max(10),
            is_screenshot: false,
        },
    }
}

fn exec_script_search(doc: &Document, args: &J) -> ToolExec {
    let raw_kw = str_arg(args, &["keywords", "query", "pattern"]).unwrap_or("");
    let keywords: Vec<String> = raw_kw
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let mut matches = Vec::new();
    for inst in doc.dom.descendants() {
        if !rustudio_core::doc::is_a(inst.class.as_str(), "LuaSourceContainer") {
            continue;
        }
        let full = tree::path(doc, inst.referent());
        let hay = full.to_ascii_lowercase();
        if keywords.is_empty() || keywords.iter().any(|k| hay.contains(k)) {
            let line_count = inst
                .properties
                .get(&ustr("Source"))
                .and_then(|v| match v {
                    Variant::String(s) => Some(s.lines().count()),
                    _ => None,
                })
                .unwrap_or(0);
            matches.push(json!({
                "path": full,
                "name": inst.name,
                "className": inst.class.as_str(),
                "lines": line_count,
            }));
            if matches.len() >= 100 {
                break;
            }
        }
    }
    if matches.is_empty() {
        ToolExec::ok_text(format!("No scripts found matching '{raw_kw}'."))
    } else {
        ToolExec::ok_json(&json!(matches))
    }
}

fn exec_script_grep(ed: &mut Editor, ctx: &egui::Context, args: &J) -> ToolExec {
    let Some(query) = str_arg(args, &["query", "pattern"]) else {
        return ToolExec::err("Error: missing required 'query' argument.");
    };
    match ed.agent_call(ctx, "grep_scripts", &json!({ "pattern": query, "limit": 200 })) {
        Step::Done(r) => ToolExec::Done {
            content: r.content,
            is_error: r.is_error,
        },
        Step::Wait(op, limit) => ToolExec::McpOp {
            op,
            timeout_secs: limit.as_secs().max(10),
            is_screenshot: false,
        },
    }
}

fn exec_multi_edit(ed: &mut Editor, args: &J) -> ToolExec {
    if ed.game.is_playing() {
        return ToolExec::err("Cannot edit scripts while Play mode is running. Stop Play mode first.");
    }
    let Some(raw_path) = str_arg(args, &["file_path", "path", "target_file"]) else {
        return ToolExec::err("Error: missing required 'file_path' argument.");
    };
    let Some(edits) = args.get("edits").and_then(|v| v.as_array()) else {
        return ToolExec::err("Error: missing required 'edits' array.");
    };
    let class_opt = str_arg(args, &["className", "class_name"]);

    // Resolve existing script, or create it if className was supplied and parent exists.
    let script_ref = match resolve_path(&ed.game.doc, raw_path) {
        Ok(r) => {
            let cls = ed.game.doc.class_of(r).unwrap_or_default();
            if !rustudio_core::doc::is_a(cls.as_str(), "LuaSourceContainer") {
                return ToolExec::err(format!(
                    "'{}' is a {cls}, not a Script/LocalScript/ModuleScript.",
                    tree::path(&ed.game.doc, r)
                ));
            }
            r
        }
        Err(_) => {
            let Some(class_name) = class_opt else {
                return ToolExec::err(format!(
                    "Script '{raw_path}' does not exist. Pass className ('Script', 'LocalScript', or 'ModuleScript') to create it."
                ));
            };
            if !matches!(class_name, "Script" | "LocalScript" | "ModuleScript") {
                return ToolExec::err(format!(
                    "Invalid className '{class_name}'. Expected 'Script', 'LocalScript', or 'ModuleScript'."
                ));
            }
            let clean = raw_path
                .strip_prefix("game.")
                .or_else(|| raw_path.strip_prefix("DataModel."))
                .unwrap_or(raw_path);
            let parts = match tree::split(clean) {
                Ok(p) if p.len() >= 2 => p,
                _ => {
                    return ToolExec::err(format!(
                        "Cannot create script at '{raw_path}': specify parent service/instance and script name (e.g. 'ServerScriptService.MyScript')."
                    ));
                }
            };
            let script_name = parts.last().unwrap().clone();
            // Walk / create intermediate Folders if needed under an existing service
            let mut cur = ed.game.doc.dom.root_ref();
            for (idx, seg) in parts[..parts.len() - 1].iter().enumerate() {
                let next = ed
                    .game
                    .doc
                    .dom
                    .get_by_ref(cur)
                    .and_then(|i| {
                        i.children()
                            .iter()
                            .copied()
                            .find(|&c| ed.game.doc.dom.get_by_ref(c).is_some_and(|ci| ci.name == *seg))
                    });
                if let Some(found) = next {
                    cur = found;
                } else if idx == 0 {
                    return ToolExec::err(format!("Top-level service '{seg}' not found in DataModel."));
                } else {
                    let b = InstanceBuilder::new("Folder").with_name(seg.clone());
                    cur = ed.game.doc.insert(cur, b);
                }
            }
            let mut b = InstanceBuilder::new(class_name).with_name(script_name);
            b.add_property(ustr("Source"), Variant::String(String::new()));
            ed.game.doc.insert(cur, b)
        }
    };

    let mut source = ed
        .game
        .doc
        .prop(script_ref, "Source")
        .and_then(|v| match v {
            Variant::String(s) => Some(s),
            _ => None,
        })
        .unwrap_or_default();

    for (idx, edit) in edits.iter().enumerate() {
        let Some(old_s) = edit.get("old_string").and_then(|v| v.as_str()) else {
            return ToolExec::err(format!("Edit #{idx}: missing 'old_string'."));
        };
        let Some(new_s) = edit.get("new_string").and_then(|v| v.as_str()) else {
            return ToolExec::err(format!("Edit #{idx}: missing 'new_string'."));
        };
        let replace_all = edit
            .get("replace_all")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        if old_s.is_empty() {
            if source.is_empty() {
                source = new_s.to_string();
            } else {
                source.push_str(new_s);
            }
        } else {
            let count = source.matches(old_s).count();
            if count == 0 {
                return ToolExec::err(format!(
                    "Edit #{idx} failed: 'old_string' was not found in {}. Read the script first with script_read to verify exact lines.",
                    tree::path(&ed.game.doc, script_ref)
                ));
            }
            if count > 1 && !replace_all {
                return ToolExec::err(format!(
                    "Edit #{idx} failed: 'old_string' matched {count} times in {}. Provide more surrounding context or set replace_all=true.",
                    tree::path(&ed.game.doc, script_ref)
                ));
            }
            source = if replace_all {
                source.replace(old_s, new_s)
            } else {
                source.replacen(old_s, new_s, 1)
            };
        }
    }

    let full_path = tree::path(&ed.game.doc, script_ref);
    let line_count = source.lines().count();
    ed.game.doc.set_props(
        "Edit script (Assistant)",
        vec![(script_ref, ustr("Source"), Variant::String(source.clone()))],
        None,
    );
    if let Some(buf) = ed.scripts.bufs.get_mut(&script_ref) {
        buf.text = source;
    }
    let live_note = if ed.live_team_create_ids().is_some() {
        " (saved as a live Team Create draft)"
    } else {
        ""
    };
    ToolExec::ok_text(format!(
        "Applied {} edit(s) to {full_path} ({line_count} lines){live_note}.",
        edits.len()
    ))
}

fn exec_luau(ed: &mut Editor, ctx: &egui::Context, args: &J) -> ToolExec {
    let Some(code) = str_arg(args, &["code"]) else {
        return ToolExec::err("Error: missing required 'code' argument.");
    };
    let target = match str_arg(args, &["datamodel_type", "target"])
        .unwrap_or("Edit")
        .to_ascii_lowercase()
        .as_str()
    {
        "server" => "server",
        "client" => "client",
        _ => "edit",
    };
    let timeout = args.get("timeout").and_then(|v| v.as_f64()).unwrap_or(15.0);
    match ed.agent_call(ctx, "run_luau", &json!({ "code": code, "target": target, "timeout": timeout })) {
        Step::Done(r) => ToolExec::Done {
            content: r.content,
            is_error: r.is_error,
        },
        Step::Wait(op, limit) => ToolExec::McpOp {
            op,
            timeout_secs: limit.as_secs().max(15),
            is_screenshot: false,
        },
    }
}

fn exec_console_output(ed: &mut Editor, ctx: &egui::Context, args: &J) -> ToolExec {
    let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(100);
    match ed.agent_call(ctx, "read_output", &json!({ "limit": limit })) {
        Step::Done(r) => ToolExec::Done {
            content: r.content,
            is_error: r.is_error,
        },
        Step::Wait(op, limit) => ToolExec::McpOp {
            op,
            timeout_secs: limit.as_secs().max(10),
            is_screenshot: false,
        },
    }
}

fn exec_start_stop_play(ed: &mut Editor, ctx: &egui::Context, args: &J) -> ToolExec {
    let mode_str = str_arg(args, &["mode"]).map(|s| s.to_ascii_lowercase());
    let is_start = args
        .get("is_start")
        .and_then(|v| v.as_bool())
        .unwrap_or_else(|| !matches!(mode_str.as_deref(), Some("stop")));

    let step = if !is_start || mode_str.as_deref() == Some("stop") {
        ed.agent_call(ctx, "stop", &json!({}))
    } else {
        let play_mode = if mode_str.as_deref() == Some("run") {
            "run"
        } else {
            "play"
        };
        ed.agent_call(ctx, "play", &json!({ "mode": play_mode }))
    };
    match step {
        Step::Done(r) => ToolExec::Done {
            content: r.content,
            is_error: r.is_error,
        },
        Step::Wait(op, limit) => ToolExec::McpOp {
            op,
            timeout_secs: limit.as_secs().max(20),
            is_screenshot: false,
        },
    }
}

fn exec_screen_capture(ed: &mut Editor, ctx: &egui::Context) -> ToolExec {
    match ed.agent_call(ctx, "screenshot", &json!({})) {
        Step::Done(r) => {
            let (content, is_error) = mcp_result_to_content(r, true);
            ToolExec::Done { content, is_error }
        }
        Step::Wait(op, limit) => ToolExec::McpOp {
            op,
            timeout_secs: limit.as_secs().max(25),
            is_screenshot: true,
        },
    }
}

fn exec_search_asset(args: &J) -> ToolExec {
    let query = str_arg(args, &["query"]).unwrap_or("").trim().to_string();
    if query.is_empty() {
        return ToolExec::err("Error: 'query' must be non-empty.");
    }
    let asset_type = str_arg(args, &["assetType", "category"])
        .unwrap_or("Model")
        .to_string();
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(10)
        .clamp(1, 25) as u32;
    ToolExec::BgSearchAsset {
        query,
        asset_type,
        limit,
    }
}

fn exec_insert_asset(args: &J) -> ToolExec {
    let asset_id = args
        .get("assetId")
        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
    let Some(asset_id) = asset_id.filter(|&id| id > 0) else {
        return ToolExec::err("Error: missing valid numeric 'assetId'.");
    };
    ToolExec::BgInsertAsset {
        asset_id,
        asset_name: str_arg(args, &["assetName"]).map(str::to_string),
        asset_type: str_arg(args, &["assetType"]).map(str::to_string),
        parent_path: str_arg(args, &["parentPath"]).map(str::to_string),
    }
}

fn exec_generate_procedural_model(ed: &Editor, args: &J) -> ToolExec {
    use super::gen_tools;
    let prompt = str_arg(args, &["prompt", "textPrompt"]).unwrap_or("").trim().to_string();
    let image = gen_tools::resolve_attached_image(ed, str_arg(args, &["attachedImageUri", "hintImage"]));
    if prompt.is_empty() && image.is_none() {
        return ToolExec::err("Error: 'prompt' (or an attached reference image) is required for generate_procedural_model.");
    }
    let seg = str_arg(args, &["segmentation"]).unwrap_or("auto");
    let schema_definition = if seg.eq_ignore_ascii_case("none") {
        Vec::new()
    } else {
        gen_tools::parse_part_names(args)
    };
    let suggested_size = gen_tools::parse_suggested_size(args);
    let fallback_name = str_arg(args, &["name"]).map(str::to_string);
    ToolExec::BgGenerateProceduralModel {
        request: rustudio_account::generation::PrimitiveGenRequest {
            text_prompt: prompt,
            image,
            schema_definition,
            suggested_size,
            max_part_count: None,
            context: gen_tools::editor_generation_context(ed),
        },
        fallback_name,
    }
}

fn exec_generate_mesh(ed: &Editor, args: &J) -> ToolExec {
    use super::gen_tools;
    let prompt = str_arg(args, &["textPrompt", "prompt"]).unwrap_or("").trim().to_string();
    let image = gen_tools::resolve_attached_image(ed, str_arg(args, &["hintImage", "attachedImageUri"]));
    if prompt.is_empty() && image.is_none() {
        return ToolExec::err("Error: 'textPrompt' (or an attached reference image) is required for generate_mesh.");
    }
    let seg = str_arg(args, &["segmentation"]).unwrap_or("auto");
    let schema_definition = if seg.eq_ignore_ascii_case("none") {
        Vec::new()
    } else {
        gen_tools::parse_part_names(args)
    };
    let predefined_schema = if !schema_definition.is_empty() {
        None
    } else if seg.eq_ignore_ascii_case("none") {
        Some("Body1".to_string())
    } else {
        str_arg(args, &["predefinedSchema"]).map(str::to_string)
    };
    let target_box = gen_tools::selected_bounding_box(ed);
    let suggested_size = target_box
        .map(|(_, sz)| rustudio_account::generation::SuggestedSize {
            x: sz.x,
            y: sz.y,
            z: sz.z,
        })
        .or_else(|| gen_tools::parse_suggested_size(args));
    let max_triangle_count = args
        .get("maxTriangles")
        .or_else(|| args.get("maxTriangleCount"))
        .and_then(|v| v.as_u64())
        .map(|n| (n as u32).clamp(12, 20_000))
        .or(Some(10_000));
    let should_generate_texture = args
        .get("shouldGenerateTexture")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let style_hint = str_arg(args, &["styleHint"]).map(str::to_string);

    ToolExec::BgGenerateMesh {
        request: rustudio_account::generation::ModelGenRequest {
            text_prompt: prompt,
            style_hint,
            predefined_schema,
            schema_definition,
            suggested_size,
            max_triangle_count,
            should_generate_texture,
            image,
            context: gen_tools::editor_generation_context(ed),
        },
        target_box,
    }
}

fn exec_generate_material(ed: &Editor, args: &J) -> ToolExec {
    let desc = str_arg(args, &["materialDescription", "prompt", "textPrompt"])
        .unwrap_or("")
        .trim()
        .to_string();
    if desc.is_empty() {
        return ToolExec::err("Error: 'materialDescription' must be non-empty.");
    }
    let has_selected_parts = ed.game.doc.selection.iter().any(|&r| {
        ed.game
            .doc
            .class_of(r)
            .is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart") && c != "Terrain")
    });
    let apply_to_selection = args
        .get("applyToSelection")
        .and_then(|v| v.as_bool())
        .unwrap_or(has_selected_parts);
    ToolExec::BgGenerateMaterial {
        request: rustudio_account::generation::MaterialGenRequest {
            text_prompt: desc,
            samples: 4,
            upload_sample_index: 0,
        },
        base_material: str_arg(args, &["baseMaterial"]).map(str::to_string),
        material_pattern: str_arg(args, &["materialPattern"]).map(str::to_string),
        material_id: str_arg(args, &["materialId", "name"]).map(str::to_string),
        apply_to_selection,
    }
}

fn exec_generate_texture(ed: &Editor, args: &J) -> ToolExec {
    use super::gen_tools;
    let prompt = str_arg(args, &["prompt", "textPrompt", "textureDescription"])
        .unwrap_or("")
        .trim()
        .to_string();
    let image = gen_tools::resolve_attached_image(ed, str_arg(args, &["attachedImageUri", "hintImage"]));
    if prompt.is_empty() && image.is_none() {
        return ToolExec::err("Error: 'prompt' (or an attached reference image) is required for generate_texture.");
    }
    let target_path = str_arg(args, &["targetPath", "path"]);
    let (target_ref, glb_bytes, asset_id, _name) =
        match gen_tools::extract_target_mesh_for_texture(ed, target_path) {
            Ok(v) => v,
            Err(e) => return ToolExec::err(e),
        };
    let model = str_arg(args, &["model"]).map(str::to_string);
    ToolExec::BgGenerateTexture {
        request: rustudio_account::generation::TextureGenRequest {
            text_prompt: prompt,
            glb_bytes,
            asset_id,
            image,
            model,
            context: gen_tools::editor_generation_context(ed),
        },
        target_ref,
    }
}

/// Inserts downloaded asset bytes (or creates a Decal/Sound/Animation/MeshPart wrapper) into `doc`.
pub fn insert_downloaded_asset(
    doc: &mut Document,
    asset_id: u64,
    bytes: &[u8],
    asset_name: Option<&str>,
    asset_type: Option<&str>,
    parent_path: Option<&str>,
) -> Result<String, String> {
    let parent = match parent_path {
        Some(p) if !p.trim().is_empty() => resolve_path(doc, p)?,
        _ => doc.workspace().ok_or("No Workspace in DataModel")?,
    };
    // Try decoding as RBXM/RBXMX model first.
    if Document::decode(bytes).is_ok() {
        let refs = doc.paste(bytes, parent, "Insert asset (Assistant)");
        if let Some(name) = asset_name.filter(|n| !n.trim().is_empty()) {
            if refs.len() == 1 {
                doc.set_props(
                    "Rename inserted asset (Assistant)",
                    vec![(refs[0], ustr("Name"), Variant::String(name.to_string()))],
                    None,
                );
            }
        }
        let paths: Vec<String> = refs.iter().map(|r| tree::path(doc, *r)).collect();
        return Ok(format!(
            "Inserted asset {asset_id} into {}: {}",
            tree::path(doc, parent),
            paths.join(", ")
        ));
    }

    // Otherwise create an appropriate asset-referencing instance (Audio, Decal, Image, Animation).
    let name = asset_name
        .filter(|n| !n.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Asset_{asset_id}"));
    let uri = format!("rbxassetid://{asset_id}");
    let builder = match asset_type.unwrap_or("Model") {
        "Audio" => {
            let mut b = InstanceBuilder::new("Sound").with_name(name);
            b.add_property(ustr("SoundId"), Variant::ContentId(uri.into()));
            b
        }
        "Decal" | "Image" => {
            let mut b = InstanceBuilder::new("Decal").with_name(name);
            b.add_property(ustr("Texture"), Variant::ContentId(uri.into()));
            b
        }
        "Animation" => {
            let mut b = InstanceBuilder::new("Animation").with_name(name);
            b.add_property(ustr("AnimationId"), Variant::ContentId(uri.into()));
            b
        }
        _ => {
            return Err(format!(
                "Asset {asset_id} could not be decoded as a Roblox model (.rbxm/.rbxmx)."
            ));
        }
    };
    let r = doc.insert(parent, builder);
    Ok(format!("Inserted asset {asset_id} at {}.", tree::path(doc, r)))
}

fn exec_update_plan(ed: &mut Editor, args: &J) -> ToolExec {
    let plan_id = str_arg(args, &["planId"]).unwrap_or("plan").to_string();
    let title = str_arg(args, &["title"]).map(str::to_string);
    let summary = str_arg(args, &["summary"]).map(str::to_string);
    let todo = args.get("todo").and_then(|v| v.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|v| v.as_str().map(|s| PlanItem { text: s.to_string(), done: false }))
            .collect::<Vec<_>>()
    });
    if let Some(thread) = ed.assistant.active_thread_mut() {
        let plan = thread.plan.get_or_insert_with(|| PlanState {
            id: plan_id.clone(),
            title: "Plan".into(),
            summary: String::new(),
            items: Vec::new(),
            finalized: false,
        });
        plan.id = plan_id;
        if let Some(t) = title {
            plan.title = t;
        }
        if let Some(s) = summary {
            plan.summary = s;
        }
        if let Some(items) = todo {
            plan.items = items;
        }
    }
    ToolExec::ok_text("Plan updated.")
}

fn exec_complete_todo_items(ed: &mut Editor, args: &J) -> ToolExec {
    let indices: Vec<usize> = args
        .get("indices")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_u64().map(|n| n as usize)).collect())
        .unwrap_or_default();
    if let Some(plan) = ed.assistant.active_thread_mut().and_then(|t| t.plan.as_mut()) {
        for idx in &indices {
            // Accept 1-based indices (Roblox standard), falling back to 0-based if 0 is passed.
            let zero = if *idx == 0 { 0 } else { idx - 1 };
            if let Some(item) = plan.items.get_mut(zero) {
                item.done = true;
            }
        }
    }
    ToolExec::ok_text(format!("Marked {} todo item(s) completed.", indices.len()))
}

fn exec_finalize_plan(ed: &mut Editor, args: &J) -> ToolExec {
    let name = str_arg(args, &["name"]).unwrap_or("Plan").to_string();
    let plan_obj = args.get("plan").unwrap_or(&J::Null);
    let title = plan_obj
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or(&name)
        .to_string();
    let summary = plan_obj
        .get("summary")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let items: Vec<PlanItem> = plan_obj
        .get("todo")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| PlanItem { text: s.to_string(), done: false }))
                .collect()
        })
        .unwrap_or_default();
    if let Some(thread) = ed.assistant.active_thread_mut() {
        thread.plan = Some(PlanState {
            id: name,
            title,
            summary,
            items,
            finalized: true,
        });
    }
    ToolExec::ok_text("Plan finalized and presented to the user.")
}

fn exec_ask_questions(args: &J) -> ToolExec {
    let Some(arr) = args.get("questions").and_then(|v| v.as_array()) else {
        return ToolExec::err("Error: missing 'questions' array.");
    };
    let mut questions = Vec::new();
    for q in arr {
        let prompt = q
            .get("question")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if prompt.is_empty() {
            continue;
        }
        let options = q
            .get("options")
            .and_then(|v| v.as_array())
            .map(|opts| {
                opts.iter()
                    .filter_map(|o| {
                        o.as_str()
                            .or_else(|| o.get("label").and_then(|l| l.as_str()))
                            .map(|label| AskQuestionOption {
                                label: label.to_string(),
                            })
                    })
                    .collect()
            })
            .unwrap_or_default();
        questions.push(AskQuestion {
            question: prompt,
            options,
            answer: String::new(),
        });
    }
    if questions.is_empty() {
        return ToolExec::err("Error: no valid questions provided.");
    }
    ToolExec::AwaitUserQuestions { questions }
}

/// Runs a Creator Store asset search on a background thread using the Roblox session.
#[cfg(not(target_arch = "wasm32"))]
pub fn run_bg_asset_search(
    session: &rustudio_account::Session,
    query: &str,
    asset_type: &str,
    limit: u32,
) -> Result<String, String> {
    let (cat, url) = build_asset_search_url(query, asset_type, limit);
    let (status, body) = session
        .get_with_headers(&url, &[("User-Agent", rustudio_account::assistant::STUDIO_USER_AGENT)])
        .map_err(|e| format!("Asset search failed: {e}"))?;
    parse_asset_search_response(status, &body, query, cat, limit)
}

/// Runs a Creator Store asset search asynchronously on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub async fn run_bg_asset_search_async(
    session: &rustudio_account::Session,
    query: &str,
    asset_type: &str,
    limit: u32,
) -> Result<String, String> {
    let (cat, url) = build_asset_search_url(query, asset_type, limit);
    let cookie = session.cookie_value();
    let r = rustudio_account::web::web_http::rbx_fetch_with_headers(
        "GET",
        &url,
        Some(&cookie),
        None,
        None,
        None,
        &[("User-Agent", rustudio_account::assistant::STUDIO_USER_AGENT)],
    )
    .await
    .map_err(|e| format!("Asset search failed: {e}"))?;
    parse_asset_search_response(r.status, &r.text(), query, cat, limit)
}

fn build_asset_search_url(query: &str, asset_type: &str, limit: u32) -> (&'static str, String) {
    let cat = match asset_type {
        "Mesh" | "MeshPart" => "MeshPart",
        "Decal" | "Image" => "Decal",
        "Audio" => "Audio",
        _ => "Model",
    };
    let q_enc = percent_encode(query);
    let url = format!(
        "https://apis.roblox.com/toolbox-service/v2/assets:search?searchCategoryType={cat}&query={q_enc}&maxPageSize={limit}&includeOnlyVerifiedCreators=true"
    );
    (cat, url)
}

fn parse_asset_search_response(
    status: u16,
    body: &str,
    query: &str,
    cat: &str,
    limit: u32,
) -> Result<String, String> {
    if status != 200 {
        return Err(format!("Asset search returned HTTP {status}"));
    }
    let parsed: J = serde_json::from_str(body).map_err(|e| format!("Invalid search response: {e}"))?;
    let mut items = Vec::new();
    if let Some(arr) = parsed.get("creatorStoreAssets").and_then(|v| v.as_array()) {
        for entry in arr.iter().take(limit as usize) {
            let asset = entry.get("asset").unwrap_or(entry);
            let id = asset.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
            if id == 0 {
                continue;
            }
            let name = asset.get("name").and_then(|v| v.as_str()).unwrap_or("Asset");
            let creator = entry
                .pointer("/creator/name")
                .and_then(|v| v.as_str())
                .unwrap_or("Unknown");
            let desc = asset
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let desc_short: String = desc.chars().take(120).collect();
            items.push(json!({
                "assetId": id,
                "name": name,
                "assetType": cat,
                "creator": creator,
                "description": desc_short,
            }));
        }
    }
    if items.is_empty() {
        Ok(format!("No Creator Store {cat} assets found for '{query}'."))
    } else {
        Ok(serde_json::to_string_pretty(&items).unwrap_or_default())
    }
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push_str("%20");
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
