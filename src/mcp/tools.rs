//! The tools the MCP server offers: name, group, whether a call changes
//! something, the description an agent reads and the input schema. Every
//! tool is always listed (a client may cache the list); a call to one whose
//! group is off in the panel fails with a message saying which switch.

use serde_json::{json, Value as J};

use super::settings::Group;

pub struct ToolDef {
    pub name: &'static str,
    pub group: Group,
    /// Changes the place, the session or the files (confirmation applies).
    pub write: bool,
    /// Writes the edit DataModel: refused during Play, and needs the live
    /// group when the open place is a Team Create session.
    pub doc_write: bool,
    pub description: &'static str,
    /// The `properties` of the input object schema, as JSON text.
    pub props: &'static str,
    pub required: &'static [&'static str],
}

const PATH: &str = r##"{"type": "string", "description": "An instance path as GetFullName gives it (\"Workspace.Map.Door\", \"game.ServerScriptService.Main\"; a name with dots or brackets is written [\"a.b\"]), or an id from get_tree (\"#1a2b…\")"}"##;

macro_rules! tool {
    ($name:literal, $group:ident, $write:literal, $doc:literal, $desc:literal, $props:expr, [$($req:literal),*]) => {
        ToolDef { name: $name, group: Group::$group, write: $write, doc_write: $doc, description: $desc, props: $props, required: &[$($req),*] }
    };
}

pub static TOOLS: &[ToolDef] = &[
    // ---- read
    tool!("bee_inspect", Read, false, false,
        "Inspect a rig before animating (rig path/id, defaults to focused Clip Editor+ actor). Returns exact part names, parent joints, rest transforms, saved clips, actors, and active tracks, frames, markers and event module. Use get_tree to locate Models. Edit mode only.",
        r#"{"rig":PATH}"#, []),
    tool!("bee_open", Edit, true, true,
        "Open Clip Editor+ and focus a rig, retaining other actors. Pass new_clip to create a named clip, saved_clip for an AnimSaves path/id, or neither to focus without replacing. Save dirty work before switching clips. Returns clip_id for edits.",
        r#"{"rig":PATH,"new_clip":{"type":"string"},"saved_clip":PATH,"fps":{"type":"integer","minimum":1,"maximum":120,"description":"New clips only, default 30."}}"#, ["rig"]),
    tool!("bee_edit", Edit, true, true,
        "One undoable Clip Editor+ batch on the focused clip. Poses run in list order. copy_frame copies sampled tracks, mirror swaps Left/Right and reflects X. Then key joints in order. Local position in unscaled studs and XYZ Euler rotation in degrees (omitted components keep sampled values). ik_target solves the limb to a world position in studs, optional rotation is world XYZ. Easing is applied to the written keys. Markers share the linked event ModuleScript; edit its source with set_source. Follow with bee_sample to measure motion.",
        r#"{"clip_id":{"type":"string"},"looping":{"type":"boolean"},"poses":{"type":"array","maxItems":256,"items":{"type":"object","required":["frame"],"properties":{"frame":{"type":"integer","minimum":0},"copy_frame":{"type":"integer","minimum":0},"mirror":{"type":"boolean"},"easing":{"enum":["Linear","Smooth","Snappy","EaseIn","EaseOut","Bounce","Elastic","Constant"]},"joints":{"type":"array","items":{"type":"object","required":["part"],"properties":{"part":{"type":"string"},"position":VEC3,"rotation":VEC3,"ik_target":VEC3,"delete":{"type":"boolean"},"easing":{"enum":["Linear","Smooth","Snappy","EaseIn","EaseOut","Bounce","Elastic","Constant"]}}}}}}},"markers":{"type":"array","maxItems":256,"items":{"type":"object","required":["frame","name"],"properties":{"frame":{"type":"integer","minimum":0},"name":{"type":"string"},"parameter":{"type":"string"},"delete":{"type":"boolean"}}}}}"#, ["clip_id"]),
    tool!("bee_sample", Read, false, false,
        "Sample the focused clip at increasing frame numbers without moving the playhead. Returns local and world transforms (XYZ degrees), displacement from first sample, largest step, and endpoint errors. Sample planted feet across stance for slide, first and last frames for loop seams. World transforms are unavailable for bones.",
        r#"{"clip_id":{"type":"string"},"frames":{"type":"array","minItems":1,"maxItems":128,"items":{"type":"integer","minimum":0}},"parts":{"type":"array","minItems":1,"maxItems":64,"items":{"type":"string"}}}"#, ["clip_id","frames","parts"]),
    tool!("bee_seek", Edit, true, true,
        "Pause and pose all Clip Editor+ actors and scene tracks at a focused clip frame without firing marker scripts. Use screenshot next for visual review.",
        r#"{"clip_id":{"type":"string"},"frame":{"type":"integer","minimum":0}}"#, ["clip_id","frame"]),
    tool!("bee_clip", Edit, true, true,
        "Undo or redo a focused clip edit, or save the clip into the rig's AnimSaves. Save updates a previously opened clip; replacing another same-name save needs overwrite. Use save_place separately to persist the place.",
        r#"{"clip_id":{"type":"string"},"action":{"enum":["undo","redo","save"]},"overwrite":{"type":"boolean"}}"#, ["clip_id","action"]),
    tool!("session_info", Read, false, false,
        "This rustudio window: pid, title, the open place (file, Roblox place, live Team Create session), mode (edit / play / run and the side shown), whether it has unsaved changes, instance count, which MCP tool groups are on, and the other rustudio windows with MCP on (their URLs).",
        "{}", []),
    tool!("get_tree", Read, false, false,
        "Lists instances under a path, paged: path, class, id and child count each. Without filters it lists `depth` levels (default 1); with `class` / `name` it searches the whole subtree. Use `offset` with the returned `next_offset` for more.",
        r#"{"path": {"type": "string", "description": "Where to start (default \"game\"); a path or an id"},
            "depth": {"type": "integer", "minimum": 1, "maximum": 64},
            "class": {"type": "string", "description": "Only instances of this class or a subclass (IsA), e.g. \"LuaSourceContainer\", \"BasePart\""},
            "name": {"type": "string", "description": "Only names containing this (case-insensitive)"},
            "offset": {"type": "integer", "minimum": 0},
            "limit": {"type": "integer", "minimum": 1, "maximum": 2000, "description": "Default 200"}}"#, []),
    tool!("get_properties", Read, false, false,
        "An instance's class, path, properties (as project-file JSON: [x, y, z], enum names, …), attributes and tags. Lists the properties the instance has stored, or the ones named in `properties` (with defaults). Script Source is left out unless named (its length is given): use get_source.",
        r#"{"path": PATH, "properties": {"type": "array", "items": {"type": "string"}}}"#, ["path"]),
    tool!("get_source", Read, false, false,
        "A script's Source, optionally a line range (1-based, inclusive). Lines come back numbered.",
        r#"{"path": PATH, "start_line": {"type": "integer", "minimum": 1}, "end_line": {"type": "integer", "minimum": 1}}"#, ["path"]),
    tool!("get_bytecode", Read, false, false,
        "Compiles a script (by `path` in the open place, using its live editor buffer if open, or inline `source`) with Roblox Studio's Luau compiler and returns disassembled Luau bytecode, compiler optimization remarks, annotated CodeGen IR or native x86_64/ARM64 assembly, or raw hex, plus instruction/size stats and O0 optimization delta. Useful for verifying inlining, FASTCALL lowering, closure captures, and `--!native` type specialization.",
        r#"{"path": PATH,
            "source": {"type": "string", "description": "Inline Luau source to compile instead of reading a script from the place"},
            "mode": {"enum": ["bytecode", "remarks", "ir", "asm", "hex"], "description": "Output view (default \"bytecode\")"},
            "opt_level": {"type": "integer", "minimum": 0, "maximum": 2, "description": "Luau optimization level: 0 none, 1 baseline (Studio edit), 2 full + inlining (default 2)"},
            "debug_level": {"type": "integer", "minimum": 0, "maximum": 2, "description": "Debug info level: 0 none, 1 lines + names (default), 2 full locals"},
            "type_info_level": {"type": "integer", "minimum": 0, "maximum": 1, "description": "Type info level: 0 native modules only, 1 all modules (default 1)"},
            "target": {"enum": ["host", "x64_sysv", "x64_win", "arm64"], "description": "Native CodeGen target for ir/asm modes (default \"host\")"},
            "include_source": {"type": "boolean", "description": "Interleave source lines (default true)"},
            "include_remarks": {"type": "boolean", "description": "Include compiler optimization remarks (default true)"},
            "include_constants": {"type": "boolean", "description": "Include constants table (default false)"},
            "include_locals": {"type": "boolean", "description": "Include local variable live ranges (default false)"},
            "include_types": {"type": "boolean", "description": "Include bytecode type annotations (default false)"},
            "function": {"type": "string", "description": "Optional case-insensitive substring filter on function headers (e.g. \"stepVelocity\") to return only matching functions"},
            "max_lines": {"type": "integer", "minimum": 1, "maximum": 10000, "description": "Maximum output lines returned (default 400)"}}"#, []),
    tool!("grep_scripts", Read, false, false,
        "Searches every script's Source for a substring (case-sensitive); returns path:line: text for each match.",
        r#"{"pattern": {"type": "string"}, "limit": {"type": "integer", "minimum": 1, "maximum": 2000, "description": "Default 200 matches"}}"#, ["pattern"]),
    tool!("read_output", Read, false, false,
        "The Output panel's lines since a cursor (each line has a `seq`; pass the returned `next` back as `since` to tail). Filter by level and text. The first call without `since` returns the last `limit` lines.",
        r#"{"since": {"type": "integer", "minimum": 0}, "levels": {"type": "array", "items": {"enum": ["print", "info", "warn", "error"]}}, "contains": {"type": "string"}, "limit": {"type": "integer", "minimum": 1, "maximum": 5000, "description": "Default 200"}}"#, []),
    tool!("screenshot", Read, false, false,
        "A PNG of the 3D view once everything in sight has loaded (or after 20 s). Returned as an image; with `path` it is also saved there.",
        r#"{"path": {"type": "string", "description": "Also save the PNG here (absolute path)"}}"#, []),
    tool!("record_view", Read, false, false,
        "Records the 3D view for `seconds` and returns its frames on one contact-sheet PNG (left to right, top to bottom), to see an animation, an effect or the game playing. Records what is in view: the edit view (a clip preview or a plugin's animation too), or the client or server in front in Play. The JSON gives each frame's measured time (times_s), the size of one frame, columns, rows and the mode; a slow machine takes fewer frames and says so. Waits once for what is in sight to load (up to 20 s), then records.",
        r#"{"seconds": {"type": "number", "minimum": 0.1, "maximum": 20, "description": "How long to record (default 2)"},
            "frames": {"type": "integer", "minimum": 1, "maximum": 48, "description": "How many frames, evenly spaced: the first at once, the last at the end (default 12)"},
            "path": {"type": "string", "description": "Also save the frames, at most 800 px on their longest side (absolute path): ending in .gif, an animated GIF at the real speed; without an extension, a folder of 0000.png, 0001.png, ... (made if missing; refuses to overwrite). Not on the web"}}"#, []),
    tool!("list_plugins", Read, false, false,
        "The Studio plugins loaded in this window: id, name, file, whether running, errors.",
        "{}", []),
    tool!("file_sync_status", Read, false, false,
        "File Sync (the File Sync button): the Rojo / Argon project attached to this window's place, if any — project file, place, mapped paths and whether the place has them, changes waiting for an OK (with the reason: threshold, live guard, attach preview), live script commits being followed (sent / conflict), the last sync, the error, the settings that matter, and the last `log_lines` log entries (each change with its file and, in live places, sent / confirmed / failed).",
        r#"{"log_lines": {"type": "integer", "minimum": 0, "maximum": 500, "description": "Default 30"}}"#, []),
    tool!("file_sync_diff", Read, false, false,
        "Compares every file of the attached project with the open place and lists what \"files win\" would change now (create / set / delete, with the file each comes from); changes nothing. Use it to see whether the window has what's on disk. source_diffs adds line diffs of script sources.",
        r#"{"source_diffs": {"type": "boolean", "description": "Default false"}, "diff_lines": {"type": "integer", "minimum": 1, "maximum": 5000, "description": "Lines per script diff, default 200"}}"#, []),
    tool!("team_create_status", Read, false, false,
        "The live Team Create session of this window, if any: joining / connected, place and universe, script_editing_mode (\"live\" for Live Scripting vs \"drafts\" for Collaborative Editing), instance count, edits that could not be sent (unsynced) and why, the edits sent in the last 10 s (a disconnect may still drop those), script drafts (path, submitted, conflicting) and script commits waiting for the server. The server doesn't acknowledge plain edits: a rejected one ends the connection, and edits that can't be sent are warned about in the Output (team_create_wait collects them).",
        "{}", []),
    tool!("gpu_memory", Read, false, false,
        "What this window holds in graphics memory (on an integrated GPU that is system RAM): bytes allocated and reserved, and the allocations grouped by label, largest first (count, bytes). Use it to find what a place costs before and after a change.",
        r#"{"top": {"type": "integer", "minimum": 1, "maximum": 200, "description": "Groups to list (default 30)"}}"#, []),
    tool!("mesh_cost", Read, false, false,
        "Which meshes the place spends its triangles on: per mesh asset the parts that use it, its triangles at full detail and at each coarser level it carries (none: it draws at full detail from any distance), and parts x triangles, largest first, with one part as an example. Meshes not loaded yet are counted as unloaded.",
        r#"{"top": {"type": "integer", "minimum": 1, "maximum": 500, "description": "Meshes to list (default 30)"}}"#, []),
    tool!("capture_profile", Read, false, false,
        "Records a live MicroProfiler + Luau Script Profiler capture from this window for `seconds` (default 3) and returns the structured JSON report (frame times, lanes, hottest scopes with self/incl ms & source locations, frame spikes with culprits, counters, and top Luau scripts/functions). Works in Edit or Play mode. Pass `save_path` to also write a `.rsprof` (opens in View > MicroProfiler or profile_diff) or `.json` Chrome trace.",
        r#"{"seconds": {"type": "number", "minimum": 0.2, "maximum": 60, "description": "Duration to record in seconds (default 3)"},
            "scripts": {"type": "boolean", "description": "Also run the Luau Script Profiler during the capture (default true)"},
            "exact": {"type": "boolean", "description": "Exact per-function Luau timing instead of sampling (slower; implies scripts, default false)"},
            "sample_hz": {"type": "integer", "minimum": 50, "maximum": 10000, "description": "Luau Script Profiler sampling frequency in Hz (default 1000)"},
            "instr": {"type": "boolean", "description": "Also count retired CPU instructions (Linux) / cycles (Windows) per scope (default false)"},
            "gpu": {"type": "boolean", "description": "Include GPU pass timing (default true)"},
            "top": {"type": "integer", "minimum": 1, "maximum": 200, "description": "Top scopes / scripts / functions to include (default 25)"},
            "spikes": {"type": "integer", "minimum": 0, "maximum": 50, "description": "Worst display frames to include with culprits (default 5)"},
            "save_path": {"type": "string", "description": "Optional absolute path to also save the capture (.rsprof native or .json Chrome trace)"}}"#, []),
    tool!("profile_diff", Read, false, false,
        "Compares two saved profiler captures (.rsprof or Chrome trace) and returns frame deltas, verdicts, and the top changed scopes.",
        r#"{"before": {"type": "string", "description": "Absolute path to the baseline capture file"},
            "after": {"type": "string", "description": "Absolute path to the new capture file"},
            "top": {"type": "integer", "minimum": 1, "maximum": 200, "description": "Top changed scopes to include (default 25)"}}"#, ["before", "after"]),
    tool!("inspect_pixel", Read, false, false,
        "Inspects one pixel in the 3D viewport and returns every path that produced it: pass-by-pass HDR/sRGB color waterfall (scene, split water/glass, SSAO, WorldGui/FX, ForceField, DoF, Bloom, SunRays, Blur, tonemap, adornments, highlights), per-fragment WGSL shading math and overdraw count, multi-hit 3D world geometry/terrain stack, lighting/shadow/lightgrid/local-light attribution, and 2D GUI layers. Pass normalized `u`/`v` (0..1) or display pixel `x`/`y` (defaults to viewport center).",
        r#"{"u": {"type": "number", "minimum": 0, "maximum": 1, "description": "Normalized horizontal viewport coordinate (0=left, 1=right)"},
            "v": {"type": "number", "minimum": 0, "maximum": 1, "description": "Normalized vertical viewport coordinate (0=top, 1=bottom)"},
            "x": {"type": "integer", "minimum": 0, "description": "Display texture X pixel coordinate (overrides u when set)"},
            "y": {"type": "integer", "minimum": 0, "description": "Display texture Y pixel coordinate (overrides v when set)"},
            "include_shader_probe": {"type": "boolean", "description": "Also capture WGSL @group(3) shading terms and overdraw count when supported (default true)"}}"#, []),
    tool!("get_badge", Read, false, false,
        "Gets full details for a Roblox badge by `badge_id` (name, description, displayName, displayDescription, enabled, iconImageId, icon_content_id, created, updated, award statistics, and awardingUniverse). Optionally also fetches all localizations (`include_localizations`) and thumbnail URL (`include_thumbnail`).",
        r#"{"badge_id": {"type": "integer", "minimum": 1, "description": "Roblox badge ID"},
            "include_localizations": {"type": "boolean", "description": "Also fetch localized names, descriptions, and icons (default false)"},
            "include_thumbnail": {"type": "boolean", "description": "Also fetch the badge icon thumbnail URL (default false)"}}"#, ["badge_id"]),
    tool!("list_badges", Read, false, false,
        "Lists badges belonging to a Roblox experience (`universe_id`, defaulting to the open cloud place's universe). Supports sorting by `Rank` or `DateCreated`, pagination (`limit`, `cursor`), or `all: true` to fetch every page automatically.",
        r#"{"universe_id": {"type": "integer", "minimum": 1, "description": "Experience universe ID (defaults to the open Roblox place's universe)"},
            "sort_by": {"enum": ["Rank", "DateCreated"], "description": "Sort key"},
            "sort_order": {"enum": ["Asc", "Desc"], "description": "Sort direction"},
            "limit": {"type": "integer", "minimum": 10, "maximum": 100, "description": "Page size: 10, 25, 50, or 100 (default 50)"},
            "cursor": {"type": "string", "description": "Pagination cursor from a previous call"},
            "all": {"type": "boolean", "description": "Auto-paginate through all pages (default false)"}}"#, []),
    tool!("get_badge_metadata", Read, false, false,
        "Gets Roblox badge system metadata (creation price, max name/description lengths, default badge icon asset ID) plus, when `universe_id` is passed or a Roblox place is open, the experience's remaining daily free-badge quota (`free_badges_quota`) and whether the signed-in user is authorized to reorder badges (`reorder_authorization`).",
        r#"{"universe_id": {"type": "integer", "minimum": 1, "description": "Optional experience universe ID (defaults to the open Roblox place's universe if one is open)"}}"#, []),
    tool!("get_user_badges", Read, false, false,
        "Queries a Roblox user's awarded badges (`user_id`, defaulting to the signed-in account). With neither `badge_id` nor `badge_ids`, lists all badges awarded to the user (paged or `all: true`). With `badge_id`, returns whether/when that single badge was awarded. With `badge_ids`, batch-checks awarded dates (auto-chunked in batches of 100).",
        r#"{"user_id": {"type": "integer", "minimum": 1, "description": "Roblox user ID (defaults to the signed-in user)"},
            "badge_id": {"type": "integer", "minimum": 1, "description": "Check awarded status/date for a single badge"},
            "badge_ids": {"type": "array", "items": {"type": "integer", "minimum": 1}, "description": "Batch-check awarded dates for multiple badge IDs"},
            "limit": {"type": "integer", "minimum": 10, "maximum": 100, "description": "Page size when listing user badges: 10, 25, 50, or 100 (default 50)"},
            "cursor": {"type": "string", "description": "Pagination cursor when listing user badges"},
            "sort_order": {"enum": ["Asc", "Desc"], "description": "Sort direction when listing user badges"},
            "all": {"type": "boolean", "description": "Auto-paginate through all pages when listing user badges (default false)"}}"#, []),
    tool!("get_badge_icons", Read, false, false,
        "Gets badge icon thumbnail URLs (`thumbnails.roblox.com/v1/badges/icons`) for `badge_ids` (auto-chunked in batches of 100) and/or localized badge icons (`gameinternationalization.roblox.com/v1/badges/{badgeId}/icons`) for `badge_id`.",
        r#"{"badge_ids": {"type": "array", "items": {"type": "integer", "minimum": 1}, "description": "Badge IDs to fetch thumbnail URLs for"},
            "size": {"enum": ["150x150"], "description": "Thumbnail size (default \"150x150\")"},
            "format": {"enum": ["Png", "Webp"], "description": "Thumbnail format (default \"Png\")"},
            "is_circular": {"type": "boolean", "description": "Circular badge thumbnail (default false)"},
            "badge_id": {"type": "integer", "minimum": 1, "description": "Badge ID to fetch all localized icons for"},
            "width": {"type": "integer", "minimum": 1, "description": "Optional width filter for localized icons"},
            "height": {"type": "integer", "minimum": 1, "description": "Optional height filter for localized icons"}}"#, []),
    tool!("get_badge_localizations", Read, false, false,
        "Gets all localized names, descriptions, and (by default) localized icons configured for a Roblox badge (`badge_id`).",
        r#"{"badge_id": {"type": "integer", "minimum": 1, "description": "Roblox badge ID"},
            "include_icons": {"type": "boolean", "description": "Also fetch localized icon entries (default true)"},
            "width": {"type": "integer", "minimum": 1, "description": "Optional width filter for localized icons"},
            "height": {"type": "integer", "minimum": 1, "description": "Optional height filter for localized icons"}}"#, ["badge_id"]),
    tool!("list_game_passes", Read, false, false,
        "Lists Game Passes belonging to a Roblox experience (`universe_id`, defaulting to the open cloud place's universe). Supports pagination (`page_size` 1..=100, `page_token`) or `fetch_all: true` to fetch every page automatically.",
        r#"{"universe_id": {"type": "integer", "minimum": 1, "description": "Experience universe ID (defaults to the open Roblox place's universe)"},
            "page_size": {"type": "integer", "minimum": 1, "maximum": 100, "description": "Page size: 1..=100 (default 50)"},
            "page_token": {"type": "string", "description": "Pagination token from a previous call"},
            "fetch_all": {"type": "boolean", "description": "Auto-paginate through all pages (default false)"}}"#, []),
    tool!("get_game_pass", Read, false, false,
        "Gets full creator details for a Roblox Game Pass (`game_pass_id`) in an experience (`universe_id`, defaulting to the open cloud place's universe), optionally including its thumbnail URL (`include_thumbnail`).",
        r#"{"game_pass_id": {"type": "integer", "minimum": 1, "description": "Roblox Game Pass ID"},
            "universe_id": {"type": "integer", "minimum": 1, "description": "Experience universe ID (defaults to the open Roblox place's universe)"},
            "include_thumbnail": {"type": "boolean", "description": "Also fetch the Game Pass icon thumbnail URL (default false)"}}"#, ["game_pass_id"]),
    tool!("list_developer_products", Read, false, false,
        "Lists Developer Products belonging to a Roblox experience (`universe_id`, defaulting to the open cloud place's universe). Supports pagination (`page_size` 1..=100, `page_token`) or `fetch_all: true` to fetch every page automatically.",
        r#"{"universe_id": {"type": "integer", "minimum": 1, "description": "Experience universe ID (defaults to the open Roblox place's universe)"},
            "page_size": {"type": "integer", "minimum": 1, "maximum": 100, "description": "Page size: 1..=100 (default 50)"},
            "page_token": {"type": "string", "description": "Pagination token from a previous call"},
            "fetch_all": {"type": "boolean", "description": "Auto-paginate through all pages (default false)"}}"#, []),
    tool!("get_developer_product", Read, false, false,
        "Gets full creator details for a Roblox Developer Product (`product_id`) in an experience (`universe_id`, defaulting to the open cloud place's universe).",
        r#"{"product_id": {"type": "integer", "minimum": 1, "description": "Roblox Developer Product ID"},
            "universe_id": {"type": "integer", "minimum": 1, "description": "Experience universe ID (defaults to the open Roblox place's universe)"}}"#, ["product_id"]),
    tool!("list_subscriptions", Read, false, false,
        "Lists Experience Subscriptions belonging to a Roblox experience (`universe_id`, defaulting to the open cloud place's universe). Supports pagination (`page_token`) or `fetch_all: true` to fetch every page automatically.",
        r#"{"universe_id": {"type": "integer", "minimum": 1, "description": "Experience universe ID (defaults to the open Roblox place's universe)"},
            "page_token": {"type": "string", "description": "Pagination token from a previous call"},
            "fetch_all": {"type": "boolean", "description": "Auto-paginate through all pages (default false)"}}"#, []),
    tool!("get_subscription", Read, false, false,
        "Gets full details for an Experience Subscription (`subscription_id`) in a Roblox experience (`universe_id`, defaulting to the open cloud place's universe).",
        r#"{"subscription_id": {"type": "string", "description": "Roblox Experience Subscription ID"},
            "universe_id": {"type": "integer", "minimum": 1, "description": "Experience universe ID (defaults to the open Roblox place's universe)"}}"#, ["subscription_id"]),
    tool!("get_monetization_settings", Read, false, false,
        "Gets an experience's monetization settings and summary: Paid Access (`is_for_sale`, `price`), Private/VIP Servers (`allow_private_servers`, `private_server_price`, `active_vip_servers`, `active_vip_subscriptions`), `allow_third_party_sales`, `allow_rewarded_ads`, `rewarded_ads_eligible`, marketplace `tax_rate` / `minimum_fee`, and counts for `game_passes`, `dev_products`, `subscriptions`, and `badges`.",
        r#"{"universe_id": {"type": "integer", "minimum": 1, "description": "Experience universe ID (defaults to the open Roblox place's universe)"}}"#, []),
    // ---- edit
    tool!("run_luau", Edit, true, false,
        "Runs Luau like the Command Bar and returns the chunk's return values (as JSON; Instances as full names) and the Output printed while it ran. target \"edit\" (default) runs in the edit DataModel (needs no Play; on a live Team Create place its writes reach the server and need the live group); \"server\" / \"client\" run in the Play DataModels (Play group). The chunk may yield (task.wait); it is waited for up to `timeout` seconds.",
        r#"{"code": {"type": "string"}, "target": {"enum": ["edit", "server", "client"]}, "timeout": {"type": "number", "minimum": 0.1, "maximum": 600, "description": "Seconds, default 15"}}"#, ["code"]),
    tool!("set_properties", Edit, true, true,
        "Sets properties, attributes and tags of one instance as one undo step. Values are project-file JSON (Rojo): true, 4, \"Neon\", [1, 2, 3], [r, g, b] (0-1, or 0-255 when a part's Color has a component above 1), {\"Vector3\": [1,2,3]} for an explicit type. Name renames. Attributes: {name: value or null to remove}. Everything is checked before anything changes.",
        r#"{"path": PATH, "properties": {"type": "object"}, "attributes": {"type": "object"}, "tags": {"type": "array", "items": {"type": "string"}, "description": "Replaces the instance's tags"}}"#, ["path"]),
    tool!("set_source", Edit, true, true,
        "Replaces a script's Source (one undo step). On a live Team Create place this syncs automatically in Live Scripting mode, or makes a private draft when Collaborative Editing is enabled (commit drafts with team_create_commit_drafts).",
        r#"{"path": PATH, "source": {"type": "string"}}"#, ["path", "source"]),
    tool!("create_instance", Edit, true, true,
        "Creates an instance under `parent` with optional name and properties (project-file JSON values). Returns its path and id.",
        r#"{"parent": PATH, "class": {"type": "string"}, "name": {"type": "string"}, "properties": {"type": "object"}}"#, ["parent", "class"]),
    tool!("clone_instance", Edit, true, true,
        "Copies an instance (with its descendants) under `parent` (default: its own parent). Returns the copy's path and id.",
        r#"{"path": PATH, "parent": PATH}"#, ["path"]),
    tool!("delete_instances", Edit, true, true,
        "Deletes instances (and their descendants) in one undo step. Services and the DataModel can't be deleted.",
        r#"{"paths": {"type": "array", "items": PATH}}"#, ["paths"]),
    tool!("move_instance", Edit, true, true,
        "Moves an instance under a new parent and/or renames it.",
        r#"{"path": PATH, "parent": PATH, "name": {"type": "string"}}"#, ["path"]),
    tool!("insert_model", Edit, true, true,
        "Inserts the instances of a .rbxm / .rbxmx file under `parent` (default Workspace).",
        r#"{"file": {"type": "string", "description": "Absolute path"}, "parent": PATH}"#, ["file"]),
    tool!("import_asset", Edit, true, true,
        "Imports a local model (.fbx, .obj, .gltf, .glb, .mesh), image (.png, .jpg, .bmp, .tga, .dds), sound (.mp3, .ogg, .wav, .flac) or .rbxm / .rbxmx as the editor's Import does, without uploading it: meshes with their UVs, textures and PBR maps become MeshParts, an image a Decal (an ImageLabel under a GuiObject or ScreenGui). Give `file`, or `data` with `name` when rustudio can't read the file (Android, web). Textures and buffers beside `file` are found by themselves; with `data`, send a .glb or a .zip that holds the model and its files. Returns the inserted instances' paths and ids, and the local asset references they use (instance, property, content); a published place needs those uploaded (Asset Manager > Local Assets). One undo step.",
        r#"{"file": {"type": "string", "description": "Absolute path on the device rustudio runs on"}, "data": {"type": "string", "description": "The file's bytes in base64 instead of `file` (at most 20 MiB decoded)"}, "name": {"type": "string", "description": "With `data`: the file name with its extension (\"crate.fbx\")"}, "parent": PATH}"#, []),
    tool!("apply_project", Edit, true, true,
        "Pushes a Rojo / Argon project into the open place: reads the project file (or the folder's default.project.json), compares every instance it maps with the place, and creates what's missing, sets what differs (script Source included) and, with delete_extra, deletes what the project's folders no longer have. dry_run (the default) only reports the plan. Applied as one undo step; on a live Team Create place script changes sync automatically in Live Scripting mode or become drafts to commit when Collaborative Editing is enabled.",
        r#"{"project": {"type": "string", "description": "A *.project.json or a folder with one"}, "dry_run": {"type": "boolean", "description": "Default true"}, "delete_extra": {"type": "boolean", "description": "Delete place instances under mapped folders that the project doesn't have (default false)"}}"#, ["project"]),
    tool!("file_sync_attach", Edit, true, true,
        "Attaches a Rojo / Argon project to the open place (any place: a file, a Roblox place, a live Team Create session) as the File Sync button does: files saved on disk from then on reach the place (and the Team Create server). on_attach: \"preview\" (default: the differences wait, see file_sync_status; file_sync_apply makes the files win), \"files\" (applied at once, still waiting over the threshold / in live places), \"place\" (the place is kept; only later file changes sync). remember (default true) attaches it again when this place opens.",
        r#"{"project": {"type": "string", "description": "A *.project.json or a folder with one (absolute)"}, "on_attach": {"enum": ["preview", "files", "place"]}, "remember": {"type": "boolean"}}"#, ["project"]),
    tool!("file_sync_apply", Edit, true, true,
        "Applies the File Sync changes waiting for an OK (planned again against the files and the place as they are now), or with all=true makes the whole place match every file now; skip=true drops the waiting changes instead. Returns the log of what changed. In a live place, script sources are committed and followed (file_sync_status).",
        r#"{"all": {"type": "boolean"}, "skip": {"type": "boolean"}}"#, []),
    tool!("file_sync_detach", Edit, true, false,
        "Detaches the File Sync project (files stop syncing). forget=true also stops it attaching again when this place opens.",
        r#"{"forget": {"type": "boolean"}}"#, []),
    tool!("undo", Edit, true, true, "Undoes the last change (as Ctrl+Z).", "{}", []),
    tool!("redo", Edit, true, true, "Redoes the last undone change (as Ctrl+Y).", "{}", []),
    tool!("load_plugin", Edit, true, false,
        "Loads a Studio plugin file (.rbxm / .rbxmx / .lua / .luau) into the open window, as if it were in the Plugins folder (it runs at once).",
        r#"{"file": {"type": "string", "description": "Absolute path"}}"#, ["file"]),
    tool!("reload_plugin", Edit, true, false,
        "Reads a loaded plugin's file again and restarts it (by id or name from list_plugins).",
        r#"{"plugin": {"type": ["string", "integer"]}}"#, ["plugin"]),
    tool!("unload_plugin", Edit, true, false,
        "Stops and removes a loaded plugin (by id or name).",
        r#"{"plugin": {"type": ["string", "integer"]}}"#, ["plugin"]),
    tool!("ui_action", Edit, true, false,
        "Runs an editor menu / ribbon action by id, as clicking it: e.g. \"save\", \"test\", \"stop\", \"group\", \"panel_output\", or a plugin's \"plugin-button:TOOLBAR/BUTTON\" / \"plugin-action:ID\".",
        r#"{"action": {"type": "string"}}"#, ["action"]),
    // ---- play
    tool!("play", Play, true, false,
        "Starts a test session and waits until it runs: mode \"play\" (Play: server + your client, the default) or \"run\" (server only). Returns the session's state.",
        r#"{"mode": {"enum": ["play", "run"]}}"#, []),
    tool!("stop", Play, true, false, "Stops Play / Run, or one that is still starting, and waits until the editor is back in edit mode. The game's BindToClose callbacks get up to 30 seconds, then the session is ended anyway; a second stop meanwhile ends it at once.", "{}", []),
    tool!("send_input", Play, true, false,
        "Sends keyboard and mouse input to the window as a person would (in Play the game gets it). Each step: {\"key\": \"W\", \"hold\": 0.5} (egui key names: A-Z, Num0-9, Space, Enter, Escape, Tab, ArrowUp…, F1…), {\"click\": [x, y]} (3D view pixels), {\"type\": \"text\"}, {\"wheel\": notches}, {\"move\": [dx, dy]} (raw mouse motion), with optional \"at\" seconds from now. Waits until the last step has happened.",
        r#"{"steps": {"type": "array", "items": {"type": "object"}}}"#, ["steps"]),
    tool!("frame_shot", Play, true, false,
        "Frames an instance (or a point and radius) and returns a screenshot of it: tries camera positions round it (elevation and bearing), keeps the first from which parts and terrain don't hide it, and moves the editor camera there. For checking one spot in a big place without placing the camera by hand. Returns the PNG; with `path` it is also saved there.",
        r#"{"target": {"type": "string", "description": "Instance path (GetFullName) or id; its parts' bounds are framed"}, "point": {"type": "array", "items": {"type": "number"}, "description": "[x, y, z] to frame instead of a target"}, "radius": {"type": "number", "description": "Studs round `point` to keep in view (default 8)"}, "bearing": {"type": "number", "description": "Preferred compass bearing in degrees to look from (default: the current camera's)"}, "path": {"type": "string", "description": "Also save the PNG here (absolute path)"}}"#, []),
    tool!("shot_path", Play, true, false,
        "Renders one frame per camera pose into a folder (0000.png, 0001.png, ...): a flight, a ride line or a turntable for review or a video. Each pose is {\"position\": [x, y, z], \"look_at\": [x, y, z]}; each frame is drawn after its pose is set. At most 3000 poses. Refuses to overwrite existing target PNGs unless `overwrite` is true.",
        r#"{"poses": {"type": "array", "items": {"type": "object"}}, "dir": {"type": "string", "description": "Folder for the PNGs (absolute path; made if missing)"}, "overwrite": {"type": "boolean", "description": "Allow overwriting existing 0000.png.. files in dir (default false)"}}"#, ["poses", "dir"]),
    tool!("set_camera", Play, true, false,
        "Moves the editor camera (edit mode or the server view): position [x, y, z], yaw and pitch in degrees, optional vertical fov.",
        r#"{"position": {"type": "array", "items": {"type": "number"}}, "yaw": {"type": "number"}, "pitch": {"type": "number"}, "fov": {"type": "number"}}"#, ["position"]),
    // ---- places
    tool!("open_place", Places, true, false,
        "Opens a place or model file (.rbxl / .rbxlx / .rbxm / .rbxmx) or a project folder / *.project.json, replacing the open place. Refuses when the open place has unsaved changes unless discard_changes is true.",
        r#"{"file": {"type": "string"}, "discard_changes": {"type": "boolean"}}"#, ["file"]),
    tool!("open_roblox_place", Places, true, false,
        "Opens a place from Roblox (as File > Open from Roblox), optionally a version or as a local copy, and waits until it has loaded.",
        r#"{"place_id": {"type": "integer"}, "version": {"type": "integer"}, "local_copy": {"type": "boolean"}, "discard_changes": {"type": "boolean"}}"#, ["place_id"]),
    tool!("join_team_create", Places, true, false,
        "Joins a Team Create session (universe and place ids) and waits until its DataModel is in (up to 3 minutes). Pass read_only: true to join in Read-Only safe mode (no outgoing edits, script commits, comments, or cloud saves).",
        r#"{"universe_id": {"type": "integer"}, "place_id": {"type": "integer"}, "read_only": {"type": "boolean"}, "discard_changes": {"type": "boolean"}}"#, ["universe_id", "place_id"]),
    tool!("save_place", Places, true, false,
        "Writes the open place to a file (.rbxl binary or .rbxlx XML by extension). By default a copy: the window keeps its place (a live Team Create session stays live). copy=false makes the file the place's own (as File > Save As), not allowed for live places.",
        r#"{"file": {"type": "string", "description": "Absolute path"}, "copy": {"type": "boolean", "description": "Default true"}}"#, ["file"]),
    tool!("upload_asset", Places, true, false,
        "Uploads an asset file to Roblox (a path on the device rustudio runs on, a base64 data: URI, or an https URL rustudio downloads; the last two up to 20 MiB, and URLs only from public hosts) using the signed-in account (or a group) and returns its asset_id, content_id (rbxassetid://<id>), optional revision_id, and for Decal/Image uploads the resolved image_asset_id / image_content_id usable directly in ImageLabel.Image / Decal.Texture / SurfaceAppearance. Pass `asset_id` to push a new version of an existing asset (PATCH). Uses chunked multipart upload automatically above 7 MiB and retries HTTP 429/5xx automatically. Supported formats: images (.png, .jpg, .jpeg, .bmp, .tga -> Decal), audio (.mp3, .ogg, .wav, .flac -> Audio), models/animations/meshes (.rbxm, .rbxmx, .fbx, .obj, .gltf, .glb -> Model or Animation).",
        r#"{"file": {"type": "string", "description": "Absolute path to the local asset file; or data:<type>;base64,<content> when rustudio can't read the file (Android); or an https URL whose path ends in the file's name"},
            "display_name": {"type": "string", "description": "Asset name on Roblox (defaults to the file stem)"},
            "description": {"type": "string", "description": "Asset description (default empty)"},
            "asset_type": {"enum": ["Decal", "Image", "Audio", "Model", "Animation"], "description": "Optional Roblox asset type override (inferred from file extension by default; Image maps to Decal)"},
            "group_id": {"type": "integer", "minimum": 1, "description": "Optional Roblox group ID to upload under when creating a new asset (omit for your personal account)"},
            "asset_id": {"type": "integer", "minimum": 1, "description": "Optional existing asset ID to update via PATCH instead of creating a new asset"},
            "expected_price": {"type": "integer", "minimum": 0, "description": "Optional expected Robux price (creationContext.expectedPrice)"},
            "resolve_image_id": {"type": "boolean", "description": "For Decal/Image uploads, also resolve the underlying Image asset ID (default true)"}}"#, ["file"]),
    tool!("upload_assets", Places, true, false,
        "Batch-uploads a folder (`dir`) and/or a list of local asset files (`files`) to Roblox in parallel using a bounded worker pool with shared CSRF and automatic HTTP 429/5xx retry. Returns a manifest mapping every file to its asset_id, content_id, optional revision_id, and resolved image_asset_id / image_content_id (for Decals), plus any per-file errors. Pass `manifest_path` to also write the JSON manifest to disk.",
        r#"{"dir": {"type": "string", "description": "Optional absolute path to a folder of asset files to upload (unsupported files in the folder are skipped and reported)"},
            "recursive": {"type": "boolean", "description": "When `dir` is set, also scan subdirectories (default false)"},
            "files": {"type": "array", "description": "Optional list of files (absolute paths, data: URIs or https URLs, as upload_asset's `file`) or objects {file, display_name?, description?, asset_type?, asset_id?}", "items": {"oneOf": [{"type": "string"}, {"type": "object", "properties": {"file": {"type": "string"}, "display_name": {"type": "string"}, "description": {"type": "string"}, "asset_type": {"enum": ["Decal", "Image", "Audio", "Model", "Animation"]}, "asset_id": {"type": "integer", "minimum": 1}}, "required": ["file"]}]}},
            "group_id": {"type": "integer", "minimum": 1, "description": "Optional Roblox group ID to upload new assets under (omit for your personal account)"},
            "expected_price": {"type": "integer", "minimum": 0, "description": "Optional expected Robux price (creationContext.expectedPrice)"},
            "resolve_image_id": {"type": "boolean", "description": "For Decal/Image uploads, also resolve the underlying Image asset ID (default true)"},
            "concurrency": {"type": "integer", "minimum": 1, "maximum": 32, "description": "Parallel upload workers (default 12)"},
            "manifest_path": {"type": "string", "description": "Optional absolute path to also save the resulting JSON manifest"}}"#, []),
    tool!("create_badge", Places, true, false,
        "Creates a new Roblox badge under an experience (`universe_id`, defaulting to the open Roblox place's universe). Pass `icon_file` (absolute path to .png/.jpg/.jpeg/.bmp/.tga) or omit it to use Roblox's default badge icon. `expected_cost` defaults to 0 so it uses the daily free quota and will not spend Robux unless you explicitly pass the expected Robux cost (check `get_badge_metadata` first).",
        r#"{"universe_id": {"type": "integer", "minimum": 1, "description": "Experience universe ID (defaults to the open Roblox place's universe)"},
            "name": {"type": "string", "description": "Badge name (up to 50 characters)"},
            "description": {"type": "string", "description": "Badge description (default empty)"},
            "icon_file": {"type": "string", "description": "Optional absolute path to a local icon image (.png, .jpg, .jpeg, .bmp, .tga); omit for Roblox's default badge icon"},
            "payment_source": {"enum": ["User", "Group"], "description": "Funds source if creation costs Robux (default \"User\")"},
            "expected_cost": {"type": "integer", "minimum": 0, "description": "Expected Robux cost (default 0; protects against unintended charges when daily free quota is 0)"},
            "is_active": {"type": "boolean", "description": "Whether the badge is enabled on creation (default true)"},
            "idempotency_key": {"type": "string", "description": "Optional UUID idempotency key to prevent duplicate charges on retries"}}"#, ["name"]),
    tool!("update_badge", Places, true, false,
        "Updates an existing Roblox badge's configuration (`name`, `description`, `enabled`) and/or overwrites its icon (`icon_file`). Omitted metadata fields are preserved automatically by reading the current badge first.",
        r#"{"badge_id": {"type": "integer", "minimum": 1, "description": "Roblox badge ID to update"},
            "name": {"type": "string", "description": "New badge name"},
            "description": {"type": "string", "description": "New badge description"},
            "enabled": {"type": "boolean", "description": "Enable or disable the badge"},
            "icon_file": {"type": "string", "description": "Optional absolute path to a local image (.png, .jpg, .jpeg, .bmp, .tga) to overwrite the badge icon"}}"#, ["badge_id"]),
    tool!("reorder_badges", Places, true, false,
        "Reorders badges for a Roblox experience (`universe_id`, defaulting to the open Roblox place's universe). Pass either a flat `badge_ids` list (with optional `upper_bound` / `lower_bound` neighbor badge IDs) or raw `ordering_bins` ({ids, upper_bound?, lower_bound?}).",
        r#"{"universe_id": {"type": "integer", "minimum": 1, "description": "Experience universe ID (defaults to the open Roblox place's universe)"},
            "badge_ids": {"type": "array", "items": {"type": "integer", "minimum": 1}, "description": "Ordered list of badge IDs to move into one ordering bin"},
            "upper_bound": {"type": "integer", "minimum": 1, "description": "Optional badge ID immediately above `badge_ids`"},
            "lower_bound": {"type": "integer", "minimum": 1, "description": "Optional badge ID immediately below `badge_ids`"},
            "ordering_bins": {"type": "array", "items": {"type": "object", "required": ["ids"], "properties": {"ids": {"type": "array", "items": {"type": "integer", "minimum": 1}}, "upper_bound": {"type": "integer", "minimum": 1}, "lower_bound": {"type": "integer", "minimum": 1}}}, "description": "Explicit multi-bin ordering payload for PATCH /v1/universes/{universeId}/badges"}}"#, []),
    tool!("manage_badge_localization", Places, true, false,
        "Sets or deletes localized name, description, and/or icon for a Roblox badge in a given `language_code` (e.g. \"es\", \"fr\", \"ja\", \"pt-br\").",
        r#"{"badge_id": {"type": "integer", "minimum": 1, "description": "Roblox badge ID"},
            "language_code": {"type": "string", "description": "Target locale code (e.g. \"es\", \"fr\", \"de\", \"ja\", \"pt-br\")"},
            "action": {"enum": ["set", "delete"], "description": "Whether to set or delete the localization (default \"set\")"},
            "name": {"type": "string", "description": "Localized badge name (for action \"set\")"},
            "description": {"type": "string", "description": "Localized badge description (for action \"set\")"},
            "icon_file": {"type": "string", "description": "Absolute path to a localized badge icon image (.png/.jpg/.jpeg/.bmp/.tga, for action \"set\")"},
            "target": {"enum": ["text", "icon", "all"], "description": "What to delete when action is \"delete\" (default \"all\")"}}"#, ["badge_id", "language_code"]),
    tool!("remove_user_badge", Places, true, false,
        "Removes a badge (`badge_id`) from the signed-in Roblox user's own inventory (`DELETE /v1/user/badges/{badgeId}`).",
        r#"{"badge_id": {"type": "integer", "minimum": 1, "description": "Roblox badge ID to remove from the signed-in user"}}"#, ["badge_id"]),
    tool!("create_game_pass", Places, true, false,
        "Creates a new Game Pass under a Roblox experience (`universe_id`, defaulting to the open Roblox place's universe). `is_for_sale` defaults to true when `price_in_robux` is provided and false otherwise; when `is_for_sale` is true, `price_in_robux` must be at least 1 Robux.",
        r#"{"name": {"type": "string", "description": "Game Pass name (non-empty)"},
            "description": {"type": "string", "description": "Game Pass description (default empty)"},
            "price_in_robux": {"type": "integer", "minimum": 0, "description": "Price in Robux (must be >= 1 when is_for_sale is true)"},
            "is_for_sale": {"type": "boolean", "description": "Whether the Game Pass is for sale (default true if price_in_robux is given, else false)"},
            "is_regional_pricing_enabled": {"type": "boolean", "description": "Enable Roblox regional pricing (default false)"},
            "icon_path": {"type": "string", "description": "Optional absolute path to a local icon image (.png, .jpg, .jpeg, .bmp, .tga)"},
            "universe_id": {"type": "integer", "minimum": 1, "description": "Experience universe ID (defaults to the open Roblox place's universe)"}}"#, ["name"]),
    tool!("update_game_pass", Places, true, false,
        "Updates an existing Roblox Game Pass (`game_pass_id`). Provide at least one field to update (`name`, `description`, `price_in_robux`, `is_for_sale`, `is_regional_pricing_enabled`, or `icon_path`).",
        r#"{"game_pass_id": {"type": "integer", "minimum": 1, "description": "Roblox Game Pass ID to update"},
            "universe_id": {"type": "integer", "minimum": 1, "description": "Experience universe ID (defaults to the open Roblox place's universe)"},
            "name": {"type": "string", "description": "New Game Pass name"},
            "description": {"type": "string", "description": "New Game Pass description"},
            "price_in_robux": {"type": "integer", "minimum": 1, "description": "New price in Robux (>= 1)"},
            "is_for_sale": {"type": "boolean", "description": "Enable or disable Game Pass sales"},
            "is_regional_pricing_enabled": {"type": "boolean", "description": "Enable or disable Roblox regional pricing"},
            "icon_path": {"type": "string", "description": "Optional absolute path to a local icon image (.png, .jpg, .jpeg, .bmp, .tga)"}}"#, ["game_pass_id"]),
    tool!("create_developer_product", Places, true, false,
        "Creates a new Developer Product under a Roblox experience (`universe_id`, defaulting to the open Roblox place's universe). `price_in_robux` must be at least 1 Robux when `is_for_sale` is true (default true).",
        r#"{"name": {"type": "string", "description": "Developer Product name (non-empty)"},
            "price_in_robux": {"type": "integer", "minimum": 0, "description": "Price in Robux (must be >= 1 when is_for_sale is true)"},
            "description": {"type": "string", "description": "Developer Product description (default empty)"},
            "is_for_sale": {"type": "boolean", "description": "Whether the Developer Product is for sale (default true)"},
            "is_regional_pricing_enabled": {"type": "boolean", "description": "Enable Roblox regional pricing (default false)"},
            "store_page_enabled": {"type": "boolean", "description": "Show Developer Product on the experience store page (default false)"},
            "icon_path": {"type": "string", "description": "Optional absolute path to a local icon image (.png, .jpg, .jpeg, .bmp, .tga)"},
            "universe_id": {"type": "integer", "minimum": 1, "description": "Experience universe ID (defaults to the open Roblox place's universe)"}}"#, ["name", "price_in_robux"]),
    tool!("update_developer_product", Places, true, false,
        "Updates an existing Roblox Developer Product (`product_id`). Provide at least one field to update (`name`, `price_in_robux`, `description`, `is_for_sale`, `is_regional_pricing_enabled`, `store_page_enabled`, or `icon_path`).",
        r#"{"product_id": {"type": "integer", "minimum": 1, "description": "Roblox Developer Product ID to update"},
            "universe_id": {"type": "integer", "minimum": 1, "description": "Experience universe ID (defaults to the open Roblox place's universe)"},
            "name": {"type": "string", "description": "New Developer Product name"},
            "price_in_robux": {"type": "integer", "minimum": 0, "description": "New price in Robux (>= 1 when for sale)"},
            "description": {"type": "string", "description": "New Developer Product description"},
            "is_for_sale": {"type": "boolean", "description": "Enable or disable Developer Product sales"},
            "is_regional_pricing_enabled": {"type": "boolean", "description": "Enable or disable Roblox regional pricing"},
            "store_page_enabled": {"type": "boolean", "description": "Show or hide on the experience store page"},
            "icon_path": {"type": "string", "description": "Optional absolute path to a local icon image (.png, .jpg, .jpeg, .bmp, .tga)"}}"#, ["product_id"]),
    tool!("update_monetization_settings", Places, true, false,
        "Updates an experience's monetization settings via `PATCH develop/v2/universes/{universeId}/configuration`: Paid Access (`is_for_sale`, `price` 25..=1000 Robux), Private/VIP Servers (`allow_private_servers`, `private_server_price` 0 for free or >= 10 Robux), `allow_third_party_sales`, and `allow_rewarded_ads`. Returns structured `vip_price_cooldown` info if Roblox rejects a VIP server price change during cooldown.",
        r#"{"universe_id": {"type": "integer", "minimum": 1, "description": "Experience universe ID (defaults to the open Roblox place's universe)"},
            "is_for_sale": {"type": "boolean", "description": "Enable or disable Paid Access"},
            "price": {"type": "integer", "minimum": 25, "maximum": 1000, "description": "Paid Access price in Robux (25..=1000)"},
            "allow_private_servers": {"type": "boolean", "description": "Enable or disable Private/VIP Servers"},
            "private_server_price": {"type": "integer", "minimum": 0, "description": "Private server monthly price in Robux (0 for free, or >= 10)"},
            "allow_third_party_sales": {"type": "boolean", "description": "Allow third-party in-experience sales"},
            "allow_rewarded_ads": {"type": "boolean", "description": "Allow rewarded on-demand video ads"}}"#, []),
    // ---- live
    tool!("team_create_commit_drafts", Live, true, false,
        "Commits live script drafts to the Team Create server (all of them, or the given scripts), as the script tab's Commit button. Only needed when Collaborative Editing (Drafts) is enabled; in Live Scripting mode script edits sync automatically. Reports what was sent; the server confirms commits asynchronously (see team_create_status).",
        r#"{"paths": {"type": "array", "items": PATH}}"#, []),
    tool!("team_create_discard_drafts", Live, true, false,
        "Throws away live script drafts (all, or the given scripts) and puts the server's Source back (only applies when Collaborative Editing / Drafts mode is enabled).",
        r#"{"paths": {"type": "array", "items": PATH}}"#, []),
    tool!("team_create_wait", Live, false, false,
        "Waits until the live session has had no edit sent for `quiet` seconds (default 3) and no pending script commits, or `timeout` (default 30). Reports whether the connection is still up, edits that failed or were not sent since `since` (a seq from team_create_status), and the drafts left. Use after a batch of writes before verifying.",
        r#"{"quiet": {"type": "number", "minimum": 0, "maximum": 60}, "timeout": {"type": "number", "minimum": 1, "maximum": 600}}"#, []),
    // ---- Blender (group "blender": off until the person turns it on)
    tool!("blender_status", Blender, false, false,
        "Whether a Blender is connected through the rustudio Blender add-on (and which: version, open file), and how old its latest viewport frame is. Use Blender ONLY when the person asked for it: it exists for models and VFX that are hard to build from parts in Studio. If not connected, tell the person to open the add-on panel in Blender and press Connect.",
        "{}", []),
    tool!("blender_execute", Blender, true, false,
        "Runs Python (bpy) in the connected Blender's main thread and returns what it printed and the value of the last expression, or the traceback. Build, edit, material, rig and animate there. Units are metres, Z up; the export converts to Y up. Keep objects as meshes with applied modifiers (Roblox imports ONE texture per mesh, so bake textures to a single albedo). TEXTURING: a preloaded helper `zs` does it in a few lines — run `zs.help()` first to see it. zs.fetch(url) / zs.image_from_b64 get images in; zs.unwrap does UVs; zs.material(name, image=…, normal=…, roughness=…, assign=obj) and zs.procedural(name, 'checker|bricks|noise|voronoi|wood|marble', assign=obj) make materials; zs.bake(objs, maps=('color','normal')) turns any material setup into one image per object that blender_import uploads. `np` is also preloaded. Look at the result with blender_view after each big step.",
        r#"{"code":{"type":"string","description":"Python to run in Blender"}}"#, ["code"]),
    tool!("blender_scene", Blender, false, false,
        "The open Blender scene: objects (name, type, location, dimensions, triangles, materials), selection, active object, frame range and file path.",
        "{}", []),
    tool!("blender_view", Blender, false, false,
        "A JPEG of Blender's 3D viewport so you (and the person, who also sees it live in rustudio's MCP panel) can check the model. Optional view: perspective, front, back, left, right, top, bottom, camera; shading: solid (flat material colours), material (shows image textures), rendered (Cycles, lit); frame: all, selected; width up to 2560; or image: the name of a Blender image (a baked texture, or zs.uv_layout's result) to see it flat.",
        r#"{"view":{"enum":["current","perspective","front","back","left","right","top","bottom","camera"]},"shading":{"enum":["solid","material","rendered"]},"frame":{"enum":["all","selected"]},"width":{"type":"integer","minimum":160,"maximum":2560},"image":{"type":"string","description":"Name of a Blender image to show instead of the viewport"}}"#, []),
    tool!("blender_export", Blender, true, false,
        "Exports objects from Blender to a .glb on this device (path returned, with the bounding-box size). No upload, nothing changes in the place. blender_import does export + upload + placement in one go.",
        r#"{"objects":{"type":"array","items":{"type":"string"},"description":"Object names (their children are included). Default: the selection, else every visible mesh."},"name":{"type":"string"},"apply_modifiers":{"type":"boolean","description":"Default true"}}"#, []),
    tool!("blender_import", Blender, true, true,
        "One call from Blender into the open place: exports the objects as GLB, uploads the mesh with the person's signed-in Roblox account, and creates an anchored MeshPart in Workspace (or `parent`) at `position` (default: in front of the editor camera), sized from the model's bounding box times `scale` (default 1 stud per Blender unit; pass size [x,y,z] in studs to set it). Needs the Edit and Places groups and edit mode. Returns the asset id and the new part's path. Use for hero props, characters' meshes, VFX meshes; for textured particles upload an image and use a ParticleEmitter instead.",
        r#"{"objects":{"type":"array","items":{"type":"string"}},"name":{"type":"string","description":"Name of the MeshPart"},"position":VEC3,"size":VEC3,"scale":{"type":"number","exclusiveMinimum":0,"description":"Studs per Blender unit, default 1"},"parent":PATH,"apply_modifiers":{"type":"boolean"}}"#, []),
    tool!("blender_place_mesh", Edit, true, true,
        "Uploads a model file on this device (.glb/.fbx/.obj, e.g. from blender_export) with the signed-in Roblox account and creates an anchored MeshPart from it in the open place. Same placement arguments as blender_import.",
        r#"{"file":{"type":"string","description":"Absolute path of the model file"},"name":{"type":"string"},"position":VEC3,"size":VEC3,"parent":PATH}"#, ["file"]),
    // The add-on's own calls (not listed to clients).
    tool!("blender_bridge_poll", Blender, false, false, "Internal: the Blender add-on's command long-poll.", r#"{"info":{"type":"object"}}"#, []),
    tool!("blender_bridge_result", Blender, false, false, "Internal: the Blender add-on's answer to a command.", r#"{"id":{"type":"integer"},"ok":{"type":"boolean"},"result":{},"error":{"type":"string"}}"#, ["id", "ok"]),
    tool!("blender_bridge_chunk", Blender, false, false, "Internal: a base64 piece of an exported file.", r#"{"id":{"type":"integer"},"name":{"type":"string"},"data":{"type":"string"},"last":{"type":"boolean"}}"#, ["id", "data"]),
    tool!("blender_bridge_scene", Blender, false, false, "Internal: a piece of the scene geometry for the fullscreen viewer.", r#"{"sid":{"type":"integer"},"part":{"type":"integer"},"parts":{"type":"integer"},"data":{"type":"string"},"label":{"type":"string"}}"#, ["sid", "part", "parts", "data"]),
    tool!("blender_bridge_frame", Blender, false, false, "Internal: a viewport frame for the live view.", r#"{"data":{"type":"string"},"width":{"type":"integer"},"height":{"type":"integer"},"label":{"type":"string"}}"#, ["data"]),
];

/// Tools that require native disk/plugin access are hidden on `wasm32`.
pub fn available_on_target(name: &str) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        !matches!(
            name,
            "file_sync_status"
                | "file_sync_diff"
                | "file_sync_attach"
                | "file_sync_apply"
                | "file_sync_detach"
                | "insert_model"
                | "apply_project"
                | "load_plugin"
                | "reload_plugin"
                | "unload_plugin"
                | "list_plugins"
                | "profile_diff"
                | "send_input"
                | "shot_path"
                | "open_place"
                | "save_place"
                | "upload_asset"
                | "upload_assets"
                | "blender_place_mesh"
                | "get_badge"
                | "list_badges"
                | "get_badge_metadata"
                | "get_user_badges"
                | "get_badge_icons"
                | "get_badge_localizations"
                | "create_badge"
                | "update_badge"
                | "reorder_badges"
                | "manage_badge_localization"
                | "remove_user_badge"
                | "list_game_passes"
                | "get_game_pass"
                | "create_game_pass"
                | "update_game_pass"
                | "list_developer_products"
                | "get_developer_product"
                | "create_developer_product"
                | "update_developer_product"
                | "list_subscriptions"
                | "get_subscription"
                | "get_monetization_settings"
                | "update_monetization_settings"
        ) && !name.starts_with("blender_")
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = name;
        true
    }
}

pub fn find(name: &str) -> Option<&'static ToolDef> {
    TOOLS.iter().find(|t| t.name == name && available_on_target(t.name))
}

/// The `tools/list` entries.
pub fn list() -> Vec<J> {
    TOOLS
        .iter()
        .filter(|t| available_on_target(t.name) && !t.name.starts_with("blender_bridge_"))
        .map(|t| {
            let props: J = serde_json::from_str(&t.props.replace("PATH", PATH).replace("VEC3", r#"{"type":"array","items":{"type":"number"},"minItems":3,"maxItems":3}"#)).expect("tool schema JSON");
            let mut schema = json!({ "type": "object", "properties": props });
            if !t.required.is_empty() {
                schema["required"] = json!(t.required);
            }
            json!({
                "name": t.name,
                "description": format!("[{}] {}", t.group.key(), t.description),
                "inputSchema": schema,
                "annotations": {
                    "readOnlyHint": !t.write,
                    "destructiveHint": t.write,
                    "openWorldHint": matches!(t.group, Group::Live | Group::Places),
                },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_schema_parses_and_names_are_unique() {
        let list = list();
        assert_eq!(list.len(), TOOLS.iter().filter(|t| !t.name.starts_with("blender_bridge_")).count());
        let mut names: Vec<&str> = TOOLS.iter().map(|t| t.name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), TOOLS.len());
        for t in &list {
            let props = t["inputSchema"]["properties"].as_object().unwrap();
            for r in t["inputSchema"]["required"].as_array().into_iter().flatten() {
                assert!(props.contains_key(r.as_str().unwrap()), "{}: required {r} isn't a property", t["name"]);
            }
        }
        // Read tools never write; live tools are the live group's.
        assert!(TOOLS.iter().filter(|t| t.group == Group::Read).all(|t| !t.write && !t.doc_write));
        assert!(find("team_create_commit_drafts").is_some_and(|t| t.group == Group::Live));
        // Blender tools are the blender group's, and the add-on's own calls stay unlisted.
        assert!(find("blender_execute").is_some_and(|t| t.group == Group::Blender));
        assert!(list.iter().all(|t| !t["name"].as_str().unwrap().starts_with("blender_bridge_")));
        assert!(!crate::mcp::settings::Groups::default().allows(Group::Blender));
    }
}
