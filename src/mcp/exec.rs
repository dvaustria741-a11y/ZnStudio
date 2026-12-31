//! The MCP tools, run on the editor's UI thread (see mod.rs). Each returns a
//! result at once or an operation the editor polls every frame.

use std::path::{Path, PathBuf};

use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{ustr, InstanceBuilder};
use rustudio_core::time::{Duration, Instant};
use rustudio_engine::runtime::Side;
use serde_json::{json, Value as J};

use super::server::ToolResult;
#[cfg(not(target_arch = "wasm32"))]
use super::{project_apply, sessions, BatchUploadEntry, BatchUploadOutcome, UploadMeta};
use super::{clip_text, tree, Op, ProfileGuard, Step};
use crate::app::Editor;

type R<T> = Result<T, String>;
/// Resolved property values, and a new Name when one was given.
type Props = (Vec<(String, Variant)>, Option<String>);

pub(super) fn s<'a>(a: &'a J, k: &str) -> Option<&'a str> {
    a.get(k).and_then(|v| v.as_str())
}

pub(super) fn req<'a>(a: &'a J, k: &str) -> R<&'a str> {
    s(a, k).ok_or_else(|| format!("missing \"{k}\" (a string)"))
}

pub(super) fn num(a: &J, k: &str) -> Option<f64> {
    a.get(k).and_then(|v| v.as_f64())
}

fn flag(a: &J, k: &str, d: bool) -> bool {
    a.get(k).and_then(|v| v.as_bool()).unwrap_or(d)
}

pub(super) fn path_arg(a: &J, k: &str) -> R<PathBuf> {
    let p = PathBuf::from(req(a, k)?);
    if !p.is_absolute() {
        return Err(format!("\"{k}\" must be an absolute path (rustudio's working folder isn't the agent's)"));
    }
    Ok(p)
}

/// Base64 (standard alphabet, padded).
pub fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

fn class_exists(class: &str) -> bool {
    rustudio_core::doc::db().classes.contains_key(class)
}

/// How long a shot waits for the view to be drawn, then to load.
const VIEW_WAIT: Duration = Duration::from_secs(if cfg!(target_arch = "wasm32") { 12 } else { 20 });
pub(crate) const NOT_DRAWN: &str = "The 3D view isn't being drawn, so there is no new picture of it: the window is hidden or minimised, or another tab is in front of the 3D view. Show the view and retry.";

/// Counts the pictures really drawn on the view in front. `Game::frame_no`
/// won't do: a hidden window's ticks, and frames with another tab over the
/// view, count in it.
pub(crate) struct DrawnViews {
    /// The last picture: whose (None: the main view), a number that changes
    /// when it is drawn again, and its size.
    last: Option<(Option<u64>, u64, [u32; 2])>,
    count: u64,
    /// `Game::frame_no` when it was seen.
    frame: u64,
    /// When it was seen, or a new one last asked for.
    at: Instant,
}

impl Default for DrawnViews {
    fn default() -> Self {
        DrawnViews { last: None, count: 0, frame: 0, at: Instant::now() }
    }
}

impl DrawnViews {
    /// `stamp` is None when the view isn't drawn.
    fn tick(&mut self, stamp: Option<(Option<u64>, u64, [u32; 2])>, frame: u64) {
        if stamp.is_some() && stamp != self.last {
            *self = DrawnViews { last: stamp, count: self.count + 1, frame, at: Instant::now() };
        }
    }
}

impl Editor {
    pub(crate) fn mcp_call(&mut self, ctx: &egui::Context, tool: &str, a: &J) -> Step {
        let r: R<Step> = match tool {
            "bee_inspect" | "bee_open" | "bee_edit" | "bee_sample" | "bee_seek" | "bee_clip" =>
                self.mcp_writable().and_then(|_| self.mcp_bee(tool, a)).map(|j| ToolResult::text(j.to_string()).into()),
            "session_info" => Ok(self.mcp_session_info().into()),
            "gpu_memory" => self.mcp_gpu_memory(a).map(Into::into),
            "mesh_cost" => self.mcp_mesh_cost(a).map(Into::into),
            "get_tree" => self.mcp_get_tree(a).map(Into::into),
            "get_properties" => self.mcp_get_properties(a).map(Into::into),
            "get_source" => self.mcp_get_source(a).map(Into::into),
            "get_bytecode" => self.mcp_get_bytecode(a).map(Into::into),
            "grep_scripts" => self.mcp_grep(a).map(Into::into),
            "read_output" => Ok(self.mcp_read_output(a).into()),
            "screenshot" => Ok(Step::Wait(
                Op::Shot {
                    save: s(a, "path").map(PathBuf::from),
                    requested: false,
                    settled: false,
                    asked: Instant::now(),
                    after: self.mcp_views_asked(),
                    aimed: false,
                    #[cfg(target_arch = "wasm32")]
                    readback: None,
                },
                Duration::from_secs(40),
            )),
            "record_view" => self.mcp_record_view(a),
            #[cfg(not(target_arch = "wasm32"))]
            "list_plugins" => Ok(ToolResult::json(&self.plugins.result_json()).into()),
            "team_create_status" => {
                self.mcp_flush_live_edits();
                Ok(ToolResult::json(&self.mcp_live_status()).into())
            }
            "capture_profile" => self.mcp_capture_profile(a),
            #[cfg(not(target_arch = "wasm32"))]
            "profile_diff" => self.mcp_profile_diff(a).map(Into::into),
            "inspect_pixel" => self.mcp_inspect_pixel(a),
            "run_luau" => self.mcp_run_luau(a),
            "set_properties" => self.mcp_writable().and_then(|_| self.mcp_set_properties(a)).map(Into::into),
            "set_source" => self.mcp_writable().and_then(|_| self.mcp_set_source(a)).map(Into::into),
            "create_instance" => self.mcp_writable().and_then(|_| self.mcp_create(a)).map(Into::into),
            "clone_instance" => self.mcp_writable().and_then(|_| self.mcp_clone(a)).map(Into::into),
            "delete_instances" => self.mcp_writable().and_then(|_| self.mcp_delete(a)).map(Into::into),
            "move_instance" => self.mcp_writable().and_then(|_| self.mcp_move(a)).map(Into::into),
            #[cfg(not(target_arch = "wasm32"))]
            "insert_model" => self.mcp_writable().and_then(|_| self.mcp_insert_model(a)).map(Into::into),
            "import_asset" => self.mcp_writable().and_then(|_| self.mcp_import_asset(a)),
            #[cfg(not(target_arch = "wasm32"))]
            "apply_project" => self.mcp_apply_project(a).map(Into::into),
            "undo" | "redo" => self.mcp_writable().and_then(|_| self.mcp_undo(tool == "undo")).map(Into::into),
            #[cfg(not(target_arch = "wasm32"))]
            "load_plugin" | "reload_plugin" | "unload_plugin" => self.mcp_plugin(tool, a).map(Into::into),
            "ui_action" => self.mcp_ui_action(ctx, a).map(Into::into),
            "play" => self.mcp_play(a),
            "stop" => self.mcp_stop(),
            #[cfg(not(target_arch = "wasm32"))]
            "send_input" => self.mcp_send_input(a),
            "set_camera" => self.mcp_set_camera(a).map(Into::into),
            #[cfg(not(target_arch = "wasm32"))]
            "shot_path" => self.mcp_shot_path(a),
            "frame_shot" => (|| -> R<Step> {
                let save = if a.get("path").is_some_and(|v| !v.is_null()) {
                    Some(path_arg(a, "path")?)
                } else {
                    None
                };
                self.mcp_frame_shot(a)?;
                Ok(Step::Wait(
                    Op::Shot {
                        save,
                        requested: false,
                        settled: false,
                        asked: Instant::now(),
                        after: self.mcp_views_asked(),
                        aimed: true,
                        #[cfg(target_arch = "wasm32")]
                        readback: None,
                    },
                    Duration::from_secs(40),
                ))
            })(),
            #[cfg(not(target_arch = "wasm32"))]
            "open_place" => self.mcp_open_place(a),
            "open_roblox_place" => self.mcp_open_roblox(a),
            "join_team_create" => self.mcp_join(a),
            #[cfg(not(target_arch = "wasm32"))]
            "save_place" => self.mcp_save_place(a).map(Into::into),
            #[cfg(not(target_arch = "wasm32"))]
            "upload_asset" => self.mcp_upload_asset(a),
            #[cfg(not(target_arch = "wasm32"))]
            "upload_assets" => self.mcp_upload_assets(a),
            #[cfg(not(target_arch = "wasm32"))]
            "get_badge" => self.mcp_get_badge(a),
            #[cfg(not(target_arch = "wasm32"))]
            "list_badges" => self.mcp_list_badges(a),
            #[cfg(not(target_arch = "wasm32"))]
            "get_badge_metadata" => self.mcp_get_badge_metadata(a),
            #[cfg(not(target_arch = "wasm32"))]
            "get_user_badges" => self.mcp_get_user_badges(a),
            #[cfg(not(target_arch = "wasm32"))]
            "get_badge_icons" => self.mcp_get_badge_icons(a),
            #[cfg(not(target_arch = "wasm32"))]
            "get_badge_localizations" => self.mcp_get_badge_localizations(a),
            #[cfg(not(target_arch = "wasm32"))]
            "create_badge" => self.mcp_create_badge(a),
            #[cfg(not(target_arch = "wasm32"))]
            "update_badge" => self.mcp_update_badge(a),
            #[cfg(not(target_arch = "wasm32"))]
            "reorder_badges" => self.mcp_reorder_badges(a),
            #[cfg(not(target_arch = "wasm32"))]
            "manage_badge_localization" => self.mcp_manage_badge_localization(a),
            #[cfg(not(target_arch = "wasm32"))]
            "remove_user_badge" => self.mcp_remove_user_badge(a),
            #[cfg(not(target_arch = "wasm32"))]
            "list_game_passes" => self.mcp_list_game_passes(a),
            #[cfg(not(target_arch = "wasm32"))]
            "get_game_pass" => self.mcp_get_game_pass(a),
            #[cfg(not(target_arch = "wasm32"))]
            "create_game_pass" => self.mcp_create_game_pass(a),
            #[cfg(not(target_arch = "wasm32"))]
            "update_game_pass" => self.mcp_update_game_pass(a),
            #[cfg(not(target_arch = "wasm32"))]
            "list_developer_products" => self.mcp_list_developer_products(a),
            #[cfg(not(target_arch = "wasm32"))]
            "get_developer_product" => self.mcp_get_developer_product(a),
            #[cfg(not(target_arch = "wasm32"))]
            "create_developer_product" => self.mcp_create_developer_product(a),
            #[cfg(not(target_arch = "wasm32"))]
            "update_developer_product" => self.mcp_update_developer_product(a),
            #[cfg(not(target_arch = "wasm32"))]
            "list_subscriptions" => self.mcp_list_subscriptions(a),
            #[cfg(not(target_arch = "wasm32"))]
            "get_subscription" => self.mcp_get_subscription(a),
            #[cfg(not(target_arch = "wasm32"))]
            "get_monetization_settings" => self.mcp_get_monetization_settings(a),
            #[cfg(not(target_arch = "wasm32"))]
            "update_monetization_settings" => self.mcp_update_monetization_settings(a),
            "team_create_commit_drafts" => self.mcp_drafts(a, true).map(Into::into),
            "team_create_discard_drafts" => self.mcp_drafts(a, false).map(Into::into),
            "team_create_wait" => self.mcp_tc_wait(a),
            #[cfg(not(target_arch = "wasm32"))]
            "file_sync_status" => Ok(ToolResult::json(&self.file_sync_mcp_status(a)).into()),
            #[cfg(not(target_arch = "wasm32"))]
            "file_sync_diff" => self.file_sync_mcp_diff(a).map(|j| ToolResult::json(&j).into()),
            #[cfg(not(target_arch = "wasm32"))]
            "file_sync_attach" => self.mcp_writable().and_then(|_| self.file_sync_mcp_attach(a)).map(|j| ToolResult::json(&j).into()),
            #[cfg(not(target_arch = "wasm32"))]
            "file_sync_apply" => self.mcp_writable().and_then(|_| self.file_sync_mcp_apply(a)).map(|j| ToolResult::json(&j).into()),
            #[cfg(not(target_arch = "wasm32"))]
            "file_sync_detach" => self.file_sync_mcp_detach(a).map(|j| ToolResult::json(&j).into()),
            #[cfg(not(target_arch = "wasm32"))]
            t if super::blender::is_blender_tool(t) => super::blender::start(t, a).map(|st| match st {
                super::blender::Start::Now(r) => r.into(),
                super::blender::Start::Wait(w, d) => Step::Wait(Op::Blender(w), d),
            }),
            #[cfg(not(target_arch = "wasm32"))]
            "blender_place_mesh" => self.mcp_writable().and_then(|_| self.mcp_blender_place(a)),
            _ => Err(format!("Unknown tool {tool}")),
        };
        r.unwrap_or_else(|e| Step::Done(ToolResult::error(e)))
    }

    /// Edit-DataModel writes need edit mode.
    pub(super) fn mcp_writable(&self) -> R<()> {
        if self.game.play.is_some() {
            return Err("Play is running: an edit now would land in the Play DataModel and be lost at Stop. Call stop first, or use run_luau with target \"server\" / \"client\" to change the running game.".into());
        }
        if self.place_loading() {
            return Err("A place is still loading; try again when it has opened.".into());
        }
        Ok(())
    }

    pub(super) fn mcp_resolve(&self, p: &str) -> R<Ref> {
        tree::resolve(&self.game.doc, p)
    }

    fn mcp_datamodel(&self) -> String {
        match self.game.play.as_ref() {
            None => "edit".into(),
            Some(p) => format!("{} ({:?} shown)", self.mcp_mode(), p.showing).to_lowercase(),
        }
    }

    // ---------------------------------------------------------------- read

    fn mcp_session_info(&self) -> ToolResult {
        let doc = &self.game.doc;
        #[cfg(not(target_arch = "wasm32"))]
        let me = std::process::id() as u64;
        #[cfg(target_arch = "wasm32")]
        let me = 0u64;
        #[cfg(not(target_arch = "wasm32"))]
        let others: Vec<J> = sessions::list().into_iter().filter(|v| v.get("pid").and_then(|p| p.as_u64()) != Some(me)).collect();
        #[cfg(target_arch = "wasm32")]
        let others: Vec<J> = Vec::new();
        let groups: Vec<&str> = super::settings::Group::ALL.iter().filter(|g| self.mcp.settings.groups.allows(**g)).map(|g| g.key()).collect();
        let live = self.mcp_live_activity().map(|l| if l.joined { "connected" } else { "joining" });
        #[cfg(not(target_arch = "wasm32"))]
        let project = self.project.as_ref().map(|p| p.file.display().to_string());
        #[cfg(target_arch = "wasm32")]
        let project: Option<String> = None;
        ToolResult::json(&json!({
            "pid": me,
            "platform": if cfg!(target_arch = "wasm32") {
                "web"
            } else if cfg!(target_os = "ios") {
                "ios"
            } else if cfg!(target_os = "android") {
                "android"
            } else {
                "desktop"
            },
            "title": doc.title,
            "file": doc.path.as_ref().map(|p| p.display().to_string()),
            "roblox_place": doc.cloud.as_ref().map(|o| {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    json!({ "place_id": o.place_id, "universe_id": o.universe_id, "name": o.name, "experience": o.experience, "version": o.version, "local_copy": o.local_copy })
                }
                #[cfg(target_arch = "wasm32")]
                {
                    json!({ "place_id": o.place_id, "universe_id": o.universe_id, "name": o.name, "experience": o.experience, "version": o.version })
                }
            }),
            "team_create": live,
            "project": project,
            "mode": self.mcp_mode(),
            "datamodel": self.mcp_datamodel(),
            "loading": self.place_loading(),
            "unsaved_changes": doc.dirty(),
            "can_undo": doc.can_undo(),
            "instances": doc.dom.descendants().count(),
            "game_name": doc.dom.get_by_ref(doc.dom.root_ref()).map(|i| i.name.clone()),
            "mcp": { "url": self.mcp.url(), "groups": groups, "confirm": format!("{:?}", self.mcp.settings.confirm).to_lowercase() },
            "other_windows": others,
        }))
    }

    fn mcp_get_tree(&self, a: &J) -> R<ToolResult> {
        let root = self.mcp_resolve(s(a, "path").unwrap_or("game"))?;
        let q = tree::TreeQuery {
            depth: num(a, "depth").map_or(0, |d| d.clamp(1.0, 64.0) as usize),
            class: s(a, "class"),
            name: s(a, "name").map(String::from),
            offset: num(a, "offset").map_or(0, |o| o.max(0.0) as usize),
            limit: num(a, "limit").map_or(200, |l| l.clamp(1.0, 2000.0) as usize),
        };
        if let Some(c) = q.class {
            if !class_exists(c) {
                return Err(format!("{c:?} isn't a class name"));
            }
        }
        let mut out = tree::list(&self.game.doc, root, &q);
        out["datamodel"] = json!(self.mcp_datamodel());
        Ok(ToolResult::json(&out))
    }

    fn mcp_get_properties(&self, a: &J) -> R<ToolResult> {
        let r = self.mcp_resolve(req(a, "path")?)?;
        let doc = &self.game.doc;
        let inst = doc.dom.get_by_ref(r).ok_or("gone")?;
        let class = inst.class.to_string();
        let mut props = serde_json::Map::new();
        let mut attributes = J::Null;
        let mut tags = J::Null;
        let wanted: Option<Vec<String>> = a.get("properties").and_then(|p| p.as_array()).map(|v| v.iter().filter_map(|x| x.as_str().map(String::from)).collect());
        match &wanted {
            Some(names) => {
                for n in names {
                    let v = self
                        .live_sound_prop(r, n)
                        .or_else(|| doc.prop(r, n))
                        .map(|v| tree::value_json(&class, n, &v))
                        .unwrap_or(J::Null);
                    props.insert(n.clone(), v);
                }
            }
            None => {
                let mut names: Vec<_> = inst.properties.keys().copied().collect();
                names.sort_by(|x, y| x.as_str().cmp(y.as_str()));
                for n in names {
                    let v = &inst.properties[&n];
                    match (n.as_str(), v) {
                        ("Source", Variant::String(src)) => {
                            props.insert("Source".into(), json!(format!("<{} lines, {} bytes: get_source>", src.lines().count(), src.len())));
                        }
                        ("Attributes" | "Tags", _) => {}
                        _ => {
                            let val = self.live_sound_prop(r, n.as_str()).unwrap_or_else(|| v.clone());
                            props.insert(n.to_string(), tree::value_json(&class, n.as_str(), &val));
                        }
                    }
                }
                #[cfg(not(target_arch = "wasm32"))]
                if self.game.play.is_none() {
                    let ea = &self.game.edit_audio;
                    if class == "Sound"
                        && (ea.is_loaded(r) || matches!(doc.prop(r, "Playing"), Some(Variant::Bool(true))))
                    {
                        for k in ["IsLoaded", "TimeLength", "IsPlaying", "IsPaused"] {
                            if let Some(val) = self.live_sound_prop(r, k) {
                                props.insert(k.to_string(), tree::value_json(&class, k, &val));
                            }
                        }
                    } else if class == "AudioPlayer" && (ea.is_loaded(r) || ea.preview_ref() == Some(r)) {
                        for k in ["IsReady", "TimeLength", "IsPlaying", "TimePosition"] {
                            if let Some(val) = self.live_sound_prop(r, k) {
                                props.insert(k.to_string(), tree::value_json(&class, k, &val));
                            }
                        }
                    }
                }
            }
        }
        if let Some(Variant::Attributes(at)) = inst.properties.get(&ustr("Attributes")) {
            let mut m = serde_json::Map::new();
            for (k, v) in at.iter() {
                m.insert(k.clone(), tree::attribute_json(v));
            }
            attributes = J::Object(m);
        }
        if let Some(Variant::Tags(t)) = inst.properties.get(&ustr("Tags")) {
            tags = json!(t.iter().collect::<Vec<_>>());
        }
        Ok(ToolResult::json(&json!({
            "path": tree::path(doc, r),
            "id": tree::id(r),
            "class": class,
            "name": inst.name,
            "children": inst.children().len(),
            "properties": props,
            "attributes": attributes,
            "tags": tags,
        })))
    }

    fn mcp_get_source(&self, a: &J) -> R<ToolResult> {
        let r = self.mcp_resolve(req(a, "path")?)?;
        let doc = &self.game.doc;
        // Borrow `&str` directly from the DOM when present so reading a huge
        // script (especially on memory-constrained iOS) never clones the full
        // source string before slicing/capping it.
        let owned_fallback;
        let src: &str = match doc
            .dom
            .get_by_ref(r)
            .and_then(|inst| inst.properties.get(&ustr("Source")))
        {
            Some(Variant::String(s)) => s.as_str(),
            _ => match doc.prop(r, "Source") {
                Some(Variant::String(s)) => {
                    owned_fallback = s;
                    owned_fallback.as_str()
                }
                _ => {
                    return Err(format!(
                        "{} has no Source (a {})",
                        tree::path(doc, r),
                        doc.class_of(r).map(|c| c.to_string()).unwrap_or_default()
                    ));
                }
            },
        };
        let path_str = tree::path(doc, r);
        let default_cap: usize = if cfg!(target_os = "ios") {
            256 * 1024
        } else {
            2 * 1024 * 1024
        };
        let max_bytes = num(a, "max_bytes")
            .map(|n| (n.max(1024.0) as usize).min(default_cap))
            .unwrap_or(default_cap);
        let first = num(a, "start_line").map_or(1, |n| n.max(1.0) as usize);
        let last = num(a, "end_line").map(|n| n.max(0.0) as usize);
        Ok(ToolResult::text(format_script_source_window(
            &path_str, src, first, last, max_bytes,
        )))
    }

    fn mcp_get_bytecode(&self, a: &J) -> R<ToolResult> {
        use rustudio_engine::bytecode_dump::{self, BytecodeDumpOptions, NativeTarget};

        let (script_label, chunk_name, src) = if let Some(inline) = s(a, "source") {
            let label = s(a, "path").unwrap_or("<inline>").to_string();
            let chunk = label.rsplit('.').next().unwrap_or("inline").to_string();
            (label, chunk, inline.to_string())
        } else {
            let p = req(a, "path")?;
            let r = self.mcp_resolve(p)?;
            let doc = &self.game.doc;
            let full = tree::path(doc, r);
            let name = doc
                .dom
                .get_by_ref(r)
                .map(|i| i.name.clone())
                .unwrap_or_else(|| "Script".to_string());
            let text = if let Some(buf) = self.scripts.bufs.get(&r) {
                buf.text.clone()
            } else if let Some(Variant::String(s)) = doc.prop(r, "Source") {
                s
            } else {
                return Err(format!(
                    "{full} has no Source (a {})",
                    doc.class_of(r).map(|c| c.to_string()).unwrap_or_default()
                ));
            };
            (full, name, text)
        };

        let mode = s(a, "mode").unwrap_or("bytecode");
        if !matches!(mode, "bytecode" | "remarks" | "ir" | "asm" | "hex") {
            return Err(format!(
                "unknown mode \"{mode}\" (expected bytecode, remarks, ir, asm, or hex)"
            ));
        }

        let opt_level = num(a, "opt_level").map_or(2, |n| (n.round() as i64).clamp(0, 2) as u8);
        let debug_level = num(a, "debug_level").map_or(1, |n| (n.round() as i64).clamp(0, 2) as u8);
        let type_info_level =
            num(a, "type_info_level").map_or(1, |n| (n.round() as i64).clamp(0, 1) as u8);
        let target = match s(a, "target").unwrap_or("host") {
            "host" => NativeTarget::Host,
            "x64_sysv" => NativeTarget::X64SystemV,
            "x64_win" => NativeTarget::X64Windows,
            "arm64" => NativeTarget::Arm64,
            other => {
                return Err(format!(
                    "unknown target \"{other}\" (expected host, x64_sysv, x64_win, or arm64)"
                ));
            }
        };

        let opts = BytecodeDumpOptions {
            opt_level,
            debug_level,
            type_info_level,
            dump_code: true,
            dump_lines: true,
            dump_source: flag(a, "include_source", true),
            dump_locals: flag(a, "include_locals", false),
            dump_remarks: flag(a, "include_remarks", true),
            dump_types: flag(a, "include_types", false),
            dump_constants: flag(a, "include_constants", false),
        };

        let o0_insns = if opt_level > 0 {
            let o0_opts = BytecodeDumpOptions {
                opt_level: 0,
                debug_level,
                type_info_level,
                dump_code: false,
                dump_lines: false,
                dump_source: false,
                dump_locals: false,
                dump_remarks: false,
                dump_types: false,
                dump_constants: false,
            };
            bytecode_dump::compile_dump(&src, &o0_opts)
                .ok()
                .map(|o| o.instruction_count)
        } else {
            None
        };

        let compiled = match mode {
            "bytecode" => bytecode_dump::compile_dump(&src, &opts).map(|out| {
                let text = out.dump.clone();
                (out, text)
            }),
            "remarks" => {
                let mut r_opts = opts;
                r_opts.dump_source = true;
                r_opts.dump_remarks = true;
                bytecode_dump::compile_dump(&src, &r_opts).map(|out| {
                    let text = out.remarks.clone();
                    (out, text)
                })
            }
            "hex" => bytecode_dump::compile_dump(&src, &opts).map(|out| {
                let text = bytecode_dump::format_hex_dump(&out.bytecode);
                (out, text)
            }),
            "ir" | "asm" => {
                let include_ir = mode == "ir";
                let include_asm = mode == "asm";
                match bytecode_dump::compile_native_disasm_annotated(
                    &src,
                    &opts,
                    &chunk_name,
                    target,
                    include_ir,
                    include_asm,
                    opts.dump_types || include_ir,
                ) {
                    Ok((out, Ok(text))) => Ok((out, text)),
                    Ok((_, Err(err))) => return Err(err),
                    Err(e) => Err(e),
                }
            }
            _ => unreachable!(),
        };

        let (out, raw_text) = match compiled {
            Ok(v) => v,
            Err(err) => {
                return Ok(ToolResult::json(&json!({
                    "ok": false,
                    "script": script_label,
                    "mode": mode,
                    "opt_level": opt_level,
                    "error": {
                        "line": err.line,
                        "message": err.message,
                    }
                })));
            }
        };

        // Discover function headers and optionally slice to matching functions.
        let is_header = |line: &str| {
            line.starts_with("Function ") || line.starts_with("; function ")
        };
        let functions: Vec<&str> = raw_text.lines().filter(|l| is_header(l)).collect();

        let filtered_lines: Vec<&str> = if let Some(fn_q) = s(a, "function").map(str::trim).filter(|q| !q.is_empty()) {
            let needle = fn_q.to_ascii_lowercase();
            let mut keep = false;
            let mut acc = Vec::new();
            for line in raw_text.lines() {
                if is_header(line) {
                    keep = line.to_ascii_lowercase().contains(&needle);
                }
                if keep {
                    acc.push(line);
                }
            }
            acc
        } else {
            raw_text.lines().collect()
        };

        let max_lines = num(a, "max_lines").map_or(400, |n| (n.round() as usize).clamp(1, 10000));
        let total_lines = filtered_lines.len();
        let truncated = total_lines > max_lines;
        let output = filtered_lines
            .into_iter()
            .take(max_lines)
            .collect::<Vec<_>>()
            .join("\n");

        let mut stats = json!({
            "bytecode_bytes": out.bytecode.len(),
            "functions": out.function_count,
            "instructions": out.instruction_count,
            "compile_us": out.compile_us,
        });
        if let Some(o0) = o0_insns {
            stats["o0_instructions"] = json!(o0);
            stats["o0_delta"] = json!(out.instruction_count as isize - o0 as isize);
        }

        Ok(ToolResult::json(&json!({
            "ok": true,
            "script": script_label,
            "mode": mode,
            "opt_level": opt_level,
            "debug_level": debug_level,
            "target": if matches!(mode, "ir" | "asm") { Some(target.label()) } else { None },
            "stats": stats,
            "functions": functions,
            "total_lines": total_lines,
            "truncated": truncated,
            "output": output,
        })))
    }

    fn mcp_grep(&self, a: &J) -> R<ToolResult> {
        let pattern = req(a, "pattern")?;
        let limit = num(a, "limit").map_or(200, |l| l.clamp(1.0, 2000.0) as usize);
        let doc = &self.game.doc;
        let mut hits = Vec::new();
        let mut total = 0;
        for inst in doc.dom.descendants() {
            if !rustudio_core::doc::is_a(inst.class.as_str(), "LuaSourceContainer") {
                continue;
            }
            let Some(Variant::String(src)) = inst.properties.get(&ustr("Source")) else { continue };
            if !src.contains(pattern) {
                continue;
            }
            let p = tree::path(doc, inst.referent());
            for (n, l) in src.lines().enumerate() {
                if l.contains(pattern) {
                    total += 1;
                    if hits.len() < limit {
                        let mut t = l.trim().to_string();
                        clip_text(&mut t, 200);
                        hits.push(format!("{p}:{}: {t}", n + 1));
                    }
                }
            }
        }
        let more = if total > hits.len() { format!("\n… {} more matches (raise limit)", total - hits.len()) } else { String::new() };
        Ok(ToolResult::text(if hits.is_empty() { format!("No script contains {pattern:?}") } else { hits.join("\n") + &more }))
    }

    fn mcp_read_output(&self, a: &J) -> ToolResult {
        let out = &self.mcp.output;
        let limit = num(a, "limit").map_or(200, |l| l.clamp(1.0, 5000.0) as usize);
        let levels: Option<Vec<String>> = a.get("levels").and_then(|l| l.as_array()).map(|v| v.iter().filter_map(|x| x.as_str().map(str::to_lowercase)).collect());
        let contains = s(a, "contains").map(str::to_lowercase);
        let since = a.get("since").and_then(|v| v.as_u64());
        let first = out.lines.front().map_or(out.next, |l| l.seq);
        let pick = |l: &&super::OutLine| {
            levels.as_ref().is_none_or(|lv| lv.iter().any(|x| x == l.kind)) && contains.as_ref().is_none_or(|c| l.text.to_lowercase().contains(c))
        };
        let lines: Vec<&super::OutLine> = match since {
            Some(seq) => out.since(seq).filter(pick).take(limit).collect(),
            None => {
                let all: Vec<&super::OutLine> = out.lines.iter().filter(pick).collect();
                all[all.len().saturating_sub(limit)..].to_vec()
            }
        };
        let next = match (since, lines.last()) {
            (Some(_), Some(l)) if lines.len() == limit => l.seq + 1,
            _ => out.next,
        };
        ToolResult::json(&json!({
            "lines": lines.iter().map(|l| json!({ "seq": l.seq, "at": l.at, "level": l.kind, "text": l.text })).collect::<Vec<_>>(),
            "next": next,
            "dropped": since.is_some_and(|s| s < first),
        }))
    }

    // ---------------------------------------------------------------- Luau

    fn mcp_run_luau(&mut self, a: &J) -> R<Step> {
        let code = req(a, "code")?.to_string();
        let target = s(a, "target").unwrap_or("edit");
        let timeout = Duration::from_secs_f64(num(a, "timeout").unwrap_or(15.0).clamp(0.1, 600.0));
        let id = self.mcp.next_eval_id();
        let out_from = self.mcp.output.next;
        let side = match target {
            "edit" => None,
            "server" => Some(Side::Server),
            "client" => Some(Side::Client),
            t => return Err(format!("target must be edit, server or client (not {t:?})")),
        };
        let done = match side {
            None => {
                #[cfg(target_arch = "wasm32")]
                {
                    return Err("Edit-mode Luau eval isn't available in Rustudio Web yet. Use set_properties / set_source / create_instance in edit mode, or start play and pass target \"server\" or \"client\".".into());
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    if self.game.play.is_some() {
                        return Err("Play is running; the edit DataModel is put away until Stop. Use target \"server\" or \"client\", or call stop first.".into());
                    }
                    if self.place_loading() {
                        return Err("A place is still loading; try again when it has opened.".into());
                    }
                    let identity = rustudio_engine::runtime::security::COMMAND;
                    self.edit_audio_tick();
                    let ea_len = self.game.edit_audio.lengths.clone();
                    let sync_done = self.plugins.with_edit_vm(&mut self.game.doc, |rt| -> R<Option<J>> {
                        if let Ok(mut w) = rustudio_engine::runtime::world(&rt.lua) {
                            for (&r, &len) in &ea_len {
                                w.input.sound_len.insert(r, len);
                            }
                        }
                        rustudio_player::luau_eval::start(&rt.lua, &code, id, identity)?;
                        rt.dispatch();
                        Ok(rustudio_player::luau_eval::poll(&rt.lua, id))
                    })??;
                    self.edit_audio_tick();
                    if sync_done.is_some() {
                        self.game.doc.commit_pending_script_changes("Run Luau (MCP)");
                    }
                    sync_done.map(|v| (v, 0))
                }
            }
            Some(side) => {
                if !self.game.is_playing() {
                    return Err(format!("Play isn't running: start it with play (mode \"play\" for a client, \"run\" for the server alone) to run Luau on the {side:?}."));
                }
                if side == Side::Client && !self.game.play_sides().contains(&Side::Client) {
                    return Err("This Play session has no client (Run mode): use target \"server\".".into());
                }
                self.game.mcp_eval_start(side, &code, id)?;
                None
            }
        };
        Ok(Step::Wait(Op::Eval { side, id, out_from, done }, timeout))
    }

    fn mcp_eval_poll(&mut self, side: Option<Side>, id: u64) -> Option<J> {
        match side {
            None => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    match self.plugins.with_edit_vm(&mut self.game.doc, |rt| rustudio_player::luau_eval::poll(&rt.lua, id)) {
                        Ok(r) => r,
                        Err(e) => Some(json!({ "ok": false, "error": e })),
                    }
                }
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = id;
                    Some(json!({ "ok": false, "error": "Edit-mode Luau eval is unavailable on web" }))
                }
            }
            Some(side) => self.game.mcp_eval_poll(side, id),
        }
    }

    // ---------------------------------------------------------------- edits

    /// Property JSON → (name, value) for `class`, all checked before use.
    fn mcp_resolve_props(class: &str, props: &serde_json::Map<String, J>) -> R<Props> {
        let mut out = Vec::new();
        let mut rename = None;
        let mut errors = Vec::new();
        for (k, v) in props {
            match k.as_str() {
                "Name" => match v.as_str() {
                    Some(n) => rename = Some(n.to_string()),
                    None => errors.push("Name: a string".to_string()),
                },
                "Parent" => errors.push("Parent: use move_instance".into()),
                "ClassName" => errors.push("ClassName can't change".into()),
                _ => match rustudio_core::project_values::resolve(class, k, v) {
                    Ok(x) => out.push(x),
                    Err(e) => errors.push(format!("{k}: {e}")),
                },
            }
        }
        if errors.is_empty() {
            Ok((out, rename))
        } else {
            Err(format!("Nothing was changed. {}", errors.join("; ")))
        }
    }

    fn mcp_set_properties(&mut self, a: &J) -> R<ToolResult> {
        let r = self.mcp_resolve(req(a, "path")?)?;
        let class = self.game.doc.class_of(r).ok_or("gone")?.to_string();
        let empty = serde_json::Map::new();
        let props = a.get("properties").and_then(|p| p.as_object()).unwrap_or(&empty);
        let (mut sets, rename) = Self::mcp_resolve_props(&class, props)?;
        if let Some(attrs) = a.get("attributes").and_then(|p| p.as_object()) {
            let mut cur = match self.game.doc.prop(r, "Attributes") {
                Some(Variant::Attributes(at)) => at,
                _ => Default::default(),
            };
            for (k, v) in attrs {
                if v.is_null() {
                    cur.remove(k.as_str());
                    continue;
                }
                match rustudio_core::project_values::resolve(&class, "Attributes", &json!({ "Attributes": { k.clone(): v } })) {
                    Ok((_, Variant::Attributes(one))) => {
                        if let Some(x) = one.get(k.as_str()) {
                            cur.insert(k.clone(), x.clone());
                        }
                    }
                    Ok(_) => return Err(format!("Nothing was changed. Attribute {k}: not an attribute value")),
                    Err(e) => return Err(format!("Nothing was changed. Attribute {k}: {e}")),
                }
            }
            sets.push(("Attributes".into(), Variant::Attributes(cur)));
        }
        if let Some(tags) = a.get("tags").and_then(|t| t.as_array()) {
            let mut t = rbx_dom_weak::types::Tags::default();
            for x in tags {
                t.push(x.as_str().ok_or("Nothing was changed. tags: strings")?);
            }
            sets.push(("Tags".into(), Variant::Tags(t)));
        }
        let n = sets.len();
        let source = sets.iter().find(|(k, _)| k == "Source").and_then(|(_, v)| if let Variant::String(s) = v { Some(s.clone()) } else { None });
        if !sets.is_empty() {
            self.game.doc.set_props("Set properties (MCP)", sets.into_iter().map(|(k, v)| (r, ustr(&k), v)).collect(), None);
        }
        if let Some(src) = source {
            self.mcp_sync_buffer(r, src);
            self.mcp_flush_live_edits();
        }
        let renamed = rename.as_ref().map(|name| {
            self.game.doc.rename(r, name);
            self.game.doc.dom.get_by_ref(r).is_some_and(|i| &i.name == name)
        });
        let note = match renamed {
            Some(true) => " and renamed it",
            Some(false) => " (its name is fixed)",
            None => "",
        };
        Ok(ToolResult::text(format!("Set {n} value(s){note} on {}", tree::path(&self.game.doc, r))))
    }

    /// An open script tab shows the new Source.
    fn mcp_sync_buffer(&mut self, r: Ref, src: String) {
        if let Some(buf) = self.scripts.bufs.get_mut(&r) {
            buf.text = src;
        }
    }

    fn mcp_set_source(&mut self, a: &J) -> R<ToolResult> {
        let r = self.mcp_resolve(req(a, "path")?)?;
        let src = req(a, "source")?.to_string();
        let class = self.game.doc.class_of(r).ok_or("gone")?;
        if !rustudio_core::doc::is_a(class.as_str(), "LuaSourceContainer") {
            return Err(format!("{} is a {class}, not a script", tree::path(&self.game.doc, r)));
        }
        let lines = src.lines().count();
        self.game.doc.set_props("Edit script (MCP)", vec![(r, ustr("Source"), Variant::String(src.clone()))], None);
        self.mcp_sync_buffer(r, src);
        self.mcp_flush_live_edits();
        let live = if self.live_team_create_ids().is_some() {
            if self.live_collab_editing_enabled() {
                " (a live draft: team_create_commit_drafts sends it)"
            } else {
                " (synced live via Live Scripting; no draft commit needed)"
            }
        } else {
            ""
        };
        Ok(ToolResult::text(format!("Wrote {lines} lines to {}{live}", tree::path(&self.game.doc, r))))
    }

    fn mcp_create(&mut self, a: &J) -> R<ToolResult> {
        let parent = self.mcp_resolve(req(a, "parent")?)?;
        let class = req(a, "class")?;
        if !class_exists(class) {
            return Err(format!("{class:?} isn't a class name"));
        }
        let empty = serde_json::Map::new();
        let (props, rename) = Self::mcp_resolve_props(class, a.get("properties").and_then(|p| p.as_object()).unwrap_or(&empty))?;
        let name = s(a, "name").map(String::from).or(rename).unwrap_or_else(|| class.to_string());
        let mut b = InstanceBuilder::new(class).with_name(name);
        for (k, v) in props {
            b.add_property(ustr(&k), v);
        }
        let r = self.game.doc.insert(parent, b);
        if self.game.doc.dom.get_by_ref(r).map(|i| i.parent()) != Some(parent) {
            return Err("The instance couldn't be made there".into());
        }
        Ok(ToolResult::json(&json!({ "path": tree::path(&self.game.doc, r), "id": tree::id(r) })))
    }

    fn mcp_clone(&mut self, a: &J) -> R<ToolResult> {
        let r = self.mcp_resolve(req(a, "path")?)?;
        let parent = match s(a, "parent") {
            Some(p) => self.mcp_resolve(p)?,
            None => self.game.doc.dom.get_by_ref(r).map(|i| i.parent()).ok_or("gone")?,
        };
        let bytes = self.game.doc.copy(&[r]).ok_or_else(|| format!("{} can't be copied (a service?)", tree::path(&self.game.doc, r)))?;
        let refs = self.game.doc.paste(&bytes, parent, "Clone (MCP)");
        let c = *refs.first().ok_or("The copy couldn't be placed there")?;
        Ok(ToolResult::json(&json!({ "path": tree::path(&self.game.doc, c), "id": tree::id(c) })))
    }

    fn mcp_delete(&mut self, a: &J) -> R<ToolResult> {
        let paths: Vec<&str> = a.get("paths").and_then(|p| p.as_array()).map(|v| v.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
        if paths.is_empty() {
            return Err("paths: a list of instance paths".into());
        }
        let mut refs = Vec::new();
        let mut errors = Vec::new();
        for p in &paths {
            match self.mcp_resolve(p) {
                Ok(r) if self.game.doc.can_edit_structure(r) => refs.push(r),
                Ok(_) => errors.push(format!("{p}: can't be deleted (a service or the DataModel)")),
                Err(e) => errors.push(e),
            }
        }
        if !errors.is_empty() {
            return Err(format!("Nothing was deleted. {}", errors.join("; ")));
        }
        let n = self.game.doc.remove(&refs);
        Ok(ToolResult::text(format!("Deleted {n} instance(s) (with their descendants)")))
    }

    fn mcp_move(&mut self, a: &J) -> R<ToolResult> {
        let r = self.mcp_resolve(req(a, "path")?)?;
        let parent = s(a, "parent").map(|p| self.mcp_resolve(p)).transpose()?;
        let name = s(a, "name");
        if parent.is_none() && name.is_none() {
            return Err("give a parent and/or a name".into());
        }
        if let Some(p) = parent {
            if p == r || self.game.doc.is_ancestor(r, p) {
                return Err("Nothing was moved: the new parent is inside the instance".into());
            }
            if !self.game.doc.can_edit_structure(r) {
                return Err("Nothing was moved: services and the DataModel stay where they are".into());
            }
            if self.game.doc.dom.get_by_ref(r).map(|i| i.parent()) != Some(p) && self.game.doc.reparent(&[r], p) == 0 {
                return Err("Nothing was moved: rustudio refused that parent".into());
            }
        }
        if let Some(n) = name {
            self.game.doc.rename(r, n);
        }
        Ok(ToolResult::json(&json!({ "path": tree::path(&self.game.doc, r), "id": tree::id(r) })))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_insert_model(&mut self, a: &J) -> R<ToolResult> {
        let file = path_arg(a, "file")?;
        let parent = match s(a, "parent") {
            Some(p) => self.mcp_resolve(p)?,
            None => self.game.doc.workspace().ok_or("no Workspace")?,
        };
        let bytes = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        rustudio_core::doc::Document::decode(&bytes).map_err(|e| format!("{}: {e}", file.display()))?;
        let refs = self.game.doc.paste(&bytes, parent, "Insert model (MCP)");
        Ok(ToolResult::json(&json!({ "inserted": refs.iter().map(|r| tree::path(&self.game.doc, *r)).collect::<Vec<_>>() })))
    }

    /// `blender_place_mesh`: uploads an exported model (GLB / FBX / OBJ) with
    /// the person's Roblox account, then makes a MeshPart from it in the open
    /// place when the upload finishes.
    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_blender_place(&mut self, a: &J) -> R<Step> {
        let g = &self.mcp.settings.groups;
        if !g.edit || !g.places {
            return Err("Importing from Blender edits the place and uploads to Roblox: turn on \"Edit the place\" and \"Open and save places\" (top bar > MCP > Allowed tools).".into());
        }
        let up = json!({ "file": req(a, "file")?, "display_name": s(a, "name").unwrap_or("BlenderMesh") });
        match self.mcp_upload_asset(&up)? {
            Step::Wait(Op::Upload { rx, mut meta }, d) => {
                meta.place = Some(a.clone());
                Ok(Step::Wait(Op::Upload { rx, meta }, d))
            }
            other => Ok(other),
        }
    }

    /// The MeshPart for an uploaded model: anchored, sized from the export,
    /// in front of the editor camera unless `position` says where.
    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_place_mesh(&mut self, asset_id: u64, image_id: Option<u64>, p: &J) -> R<J> {
        let pos: Vec<f64> = p.get("position").and_then(|v| v.as_array()).map(|v| v.iter().filter_map(|x| x.as_f64()).collect()).unwrap_or_default();
        let pos = if pos.len() == 3 {
            pos
        } else {
            let c = &self.game.cam;
            let f = c.pos + c.forward() * 25.0;
            vec![f.x as f64, f.y as f64, f.z as f64]
        };
        let mut props = serde_json::Map::new();
        props.insert("MeshId".into(), json!(format!("rbxassetid://{asset_id}")));
        props.insert("CFrame".into(), json!([pos[0], pos[1], pos[2], 1, 0, 0, 0, 1, 0, 0, 0, 1]));
        props.insert("Anchored".into(), json!(true));
        if let Some(size) = p.get("size").filter(|v| v.is_array()) {
            props.insert("Size".into(), size.clone());
        }
        if let Some(img) = image_id {
            props.insert("TextureID".into(), json!(format!("rbxassetid://{img}")));
        }
        let r = self.mcp_create(&json!({
            "parent": s(p, "parent").unwrap_or("game.Workspace"),
            "class": "MeshPart",
            "name": s(p, "name").unwrap_or("BlenderMesh"),
            "properties": props,
        }))?;
        Ok(serde_json::from_str(&r.summary()).unwrap_or(J::Null))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_apply_project(&mut self, a: &J) -> R<ToolResult> {
        let dry = flag(a, "dry_run", true);
        if !dry {
            self.mcp_writable()?;
        }
        let file = project_apply::project_file(&path_arg(a, "project")?)?;
        let (snap, warnings) = project_apply::read(&file)?;
        let plan = project_apply::plan(&self.game.doc, &snap, flag(a, "delete_extra", false));
        let mut report = project_apply::report(&self.game.doc, &plan);
        report["project"] = json!(file.display().to_string());
        report["warnings"] = json!(warnings);
        report["dry_run"] = json!(dry);
        if !dry {
            let (made, set, gone) = project_apply::apply(&mut self.game.doc, plan)?;
            for r in self.game.doc.dom.descendants().filter(|i| rustudio_core::doc::is_a(i.class.as_str(), "LuaSourceContainer")).map(|i| i.referent()).collect::<Vec<_>>() {
                if let (Some(buf), Some(Variant::String(src))) = (self.scripts.bufs.get_mut(&r), self.game.doc.prop(r, "Source")) {
                    buf.text = src;
                }
            }
            self.mcp_flush_live_edits();
            report["applied"] = json!({ "instances_created": made, "properties_set": set, "instances_deleted": gone });
            if self.live_team_create_ids().is_some() {
                report["next"] = if self.live_collab_editing_enabled() {
                    json!("Script Source changes are live drafts: team_create_commit_drafts, then team_create_wait.")
                } else {
                    json!("Live Scripting is active (script edits sync automatically without drafts): call team_create_wait to verify sync.")
                };
            }
        }
        Ok(ToolResult::json(&report))
    }

    fn mcp_undo(&mut self, undo: bool) -> R<ToolResult> {
        let label = if undo { self.game.doc.can_undo() } else { self.game.doc.can_redo() }.map(String::from);
        let Some(label) = label else {
            return Err(format!("Nothing to {}", if undo { "undo" } else { "redo" }));
        };
        self.run_action(if undo { "undo" } else { "redo" });
        Ok(ToolResult::text(format!("{} {label}", if undo { "Undid" } else { "Redid" })))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_plugin(&mut self, tool: &str, a: &J) -> R<ToolResult> {
        if tool == "load_plugin" {
            let file = path_arg(a, "file")?;
            if !file.is_file() {
                return Err(format!("{} isn't a file", file.display()));
            }
            let id = self.plugins.load(crate::plugin_host::PluginSource::File(file.clone()))?;
            return Ok(ToolResult::json(&json!({ "id": id.0, "file": file.display().to_string(), "note": "It starts at the next frame; list_plugins shows its errors, read_output its prints." })));
        }
        let want = a.get("plugin").ok_or("plugin: an id or a name")?;
        let list = self.plugins.loaded();
        let found = list.iter().find(|p| match want {
            J::Number(n) => n.as_u64() == Some(p.id.0 as u64),
            J::String(s) => p.name == *s || s.parse::<u64>().ok() == Some(p.id.0 as u64) || p.source.path().is_some_and(|f| f.display().to_string() == *s),
            _ => false,
        });
        let p = found.ok_or_else(|| format!("No loaded plugin is {want} (loaded: {})", list.iter().map(|p| format!("{} {}", p.id.0, p.name)).collect::<Vec<_>>().join(", ")))?;
        if tool == "reload_plugin" {
            self.plugins.reload(p.id);
            Ok(ToolResult::text(format!("Reloading {} at the next frame", p.name)))
        } else {
            self.plugins.unload(p.id);
            Ok(ToolResult::text(format!("Unloading {} at the next frame", p.name)))
        }
    }

    fn mcp_mesh_cost(&self, a: &J) -> R<ToolResult> {
        let renderer = self.game.renderer.as_ref().ok_or("The viewport has no renderer yet")?;
        let top = a.get("top").and_then(|t| t.as_u64()).unwrap_or(30) as usize;
        struct Row {
            parts: u64,
            lods: Vec<u32>,
            example: Ref,
        }
        let mut meshes: std::collections::HashMap<&str, Row> = Default::default();
        for part in &self.game.scene.parts {
            let Some(asset) = &part.mesh_asset else { continue };
            let row = meshes.entry(asset.id.as_str()).or_insert_with(|| Row {
                parts: 0,
                lods: self.game.meshes.loaded(&asset.id).map(|m| renderer.mesh_lod_triangles(m.index)).unwrap_or_default(),
                example: part.r,
            });
            row.parts += 1;
        }
        let full = |row: &Row| row.parts * u64::from(row.lods.first().copied().unwrap_or(0));
        let unloaded = meshes.values().filter(|row| row.lods.is_empty()).count();
        let total: u64 = meshes.values().map(full).sum();
        let mut rows: Vec<_> = meshes.iter().filter(|(_, row)| !row.lods.is_empty()).collect();
        rows.sort_by_key(|(_, row)| std::cmp::Reverse(full(row)));
        Ok(ToolResult::json(&json!({
            "meshes": meshes.len(),
            "unloaded": unloaded,
            "mesh_parts": meshes.values().map(|row| row.parts).sum::<u64>(),
            "triangles_at_full_detail": total,
            "top": rows.iter().take(top).map(|(id, row)| json!({
                "mesh": id,
                "example": tree::path(&self.game.doc, row.example),
                "parts": row.parts,
                "triangles": row.lods[0],
                "coarser_levels": row.lods[1..],
                "parts_x_triangles": full(row),
            })).collect::<Vec<_>>(),
        })))
    }

    fn mcp_gpu_memory(&self, a: &J) -> R<ToolResult> {
        let rs = self.game.render_state.as_ref().ok_or("The viewport has no GPU device yet")?;
        let report = rs.device.generate_allocator_report().ok_or("This graphics backend doesn't report its allocations")?;
        let top = a.get("top").and_then(|t| t.as_u64()).unwrap_or(30) as usize;
        // (labels that differ only by a trailing number are one kind: "shadow map 3")
        let mut groups: std::collections::HashMap<&str, (u64, u64)> = Default::default();
        for alloc in &report.allocations {
            let kind = alloc.name.trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ' || c == '#');
            let g = groups.entry(if kind.is_empty() { "(unlabelled)" } else { kind }).or_default();
            g.0 += 1;
            g.1 += alloc.size;
        }
        let mut groups: Vec<_> = groups.into_iter().collect();
        groups.sort_by_key(|(_, (_, bytes))| std::cmp::Reverse(*bytes));
        let mb = |b: u64| (b as f64 / 1048576.0 * 10.0).round() / 10.0;
        Ok(ToolResult::json(&json!({
            "allocated_mb": mb(report.total_allocated_bytes),
            "reserved_mb": mb(report.total_reserved_bytes),
            "allocations": report.allocations.len(),
            "groups": groups.iter().take(top).map(|(name, (count, bytes))| json!({ "label": name, "count": count, "mb": mb(*bytes) })).collect::<Vec<_>>(),
        })))
    }

    fn mcp_ui_action(&mut self, ctx: &egui::Context, a: &J) -> R<ToolResult> {
        let name = req(a, "action")?;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(t) = crate::plugin_host::Trigger::parse(name) {
            match t {
                crate::plugin_host::Trigger::Button(tb, b) => self.plugin_harness_click(&tb, &b),
                t => self.plugins.trigger(t),
            }
            return Ok(ToolResult::text(format!("Fired {name}")));
        }
        let (enabled, _) = self.action_state(name);
        if !enabled {
            return Err(format!("{name:?} isn't available now (unknown, or greyed out in this state)"));
        }
        self.ui_action(ctx, name);
        Ok(ToolResult::text(format!("Ran {name}")))
    }

    // ---------------------------------------------------------------- play

    fn mcp_play(&mut self, a: &J) -> R<Step> {
        use crate::studio_ui::RunType;
        if self.game.play.is_some() {
            return Err(format!("Already running ({}); call stop first", self.mcp_mode()));
        }
        let t = match s(a, "mode").unwrap_or("play") {
            "play" => RunType::Test,
            "run" => RunType::Run,
            "server_clients" => {
                if let Some(n) = a.get("clients").and_then(|v| v.as_u64()) {
                    self.ui.server_client_count = n.min(8) as u8;
                }
                RunType::ServerClients
            }
            m => return Err(format!("mode must be play, run, or server_clients (not {m:?})")),
        };
        self.start_session(t);
        Ok(Step::Wait(Op::Play { want: true }, Duration::from_secs(120)))
    }

    fn mcp_stop(&mut self) -> R<Step> {
        if self.game.play.is_none() {
            if !self.mcp_cancel_play_start() {
                return Ok(Step::Done(ToolResult::text("Not playing")));
            }
            return Ok(Step::Done(ToolResult::json(&self.mcp_play_state())));
        }
        // As the Stop button: BindToClose callbacks get up to the shutdown
        // deadline (30 s) before the session ends; past it, mcp_timeout ends it.
        self.request_stop();
        Ok(Step::Wait(Op::Play { want: false }, rustudio_player::game::Game::CLOSE_DEADLINE + Duration::from_secs(5)))
    }

    /// Stops a Play that hasn't begun: still starting, or held until the
    /// place has loaded. Left alone it would run after `stop` had answered.
    fn mcp_cancel_play_start(&mut self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        let held = self.mcp_drop_held_play();
        #[cfg(target_arch = "wasm32")]
        let held = false;
        let starting = self.game.is_play_starting();
        if starting {
            self.stop_play();
        }
        if starting || held {
            let (waiting, rest) = std::mem::take(&mut self.mcp.pending).into_iter().partition(|p| matches!(p.op, Op::Play { want: true }));
            self.mcp.pending = rest;
            let waiting: Vec<super::Pending> = waiting;
            for p in waiting {
                self.mcp_finish(p.reply, p.act, ToolResult::error("Play was stopped before it had started"));
            }
        }
        starting || held
    }

    /// Whose view the person has in front in Play. The desktop's docked client
    /// is in front while `datamodel` (what get_tree reads) stays the server's.
    pub(super) fn mcp_view(&self) -> Option<&'static str> {
        self.game.play.as_ref()?;
        Some(if self.game.focused_play_client().is_some() { "client" } else { "server" })
    }

    /// Whether Play shows what it settles on. It runs before the local player
    /// joins, and only then does its client come in front as Studio's; a
    /// session where none does (all kicked) is answered as it is.
    fn mcp_client_in_view(&self) -> bool {
        /// Session seconds; an estimate, the join itself takes under 0.2.
        const JOIN_LIMIT_S: f64 = 10.0;
        self.game.play.as_ref().is_some_and(|p| {
            p.mode != rustudio_engine::runtime::RunMode::Play
                || p.multi_client
                || !self.game.play_shows_client
                || self.game.focused_play_client().is_some()
                || p.time > JOIN_LIMIT_S
        })
    }

    fn mcp_play_state(&self) -> J {
        json!({
            "mode": self.mcp_mode(),
            "datamodel": self.mcp_datamodel(),
            "view": self.mcp_view(),
            "sides": self.game.play_sides().iter().map(|s| format!("{s:?}").to_lowercase()).collect::<Vec<_>>(),
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_send_input(&mut self, a: &J) -> R<Step> {
        use crate::app::HarnessAction as H;
        let steps = a.get("steps").and_then(|s| s.as_array()).ok_or("steps: a list")?;
        let now = self.harness.run.now().ok_or("The input clock isn't running (a --from-play run before Play)")?;
        let mut out = Vec::new();
        let mut until = now;
        for (i, st) in steps.iter().enumerate() {
            let at = now + num(st, "at").unwrap_or(0.0).max(0.0) as f32;
            let bad = |what: &str| format!("Nothing was sent. step {}: {what}", i + 1);
            if let Some(k) = s(st, "key") {
                let (key, mods) = rustudio_player::run_harness::parse_harness_key(k).ok_or_else(|| bad(&format!("{k:?} isn't a key name (egui names: A, Space, Enter, ArrowUp, F1, ctrl+a…)")))?;
                match num(st, "hold") {
                    Some(h) if h > 0.0 => {
                        out.push((at, H::KeyState(key, mods, true)));
                        out.push((at + h as f32, H::KeyState(key, mods, false)));
                        until = until.max(at + h as f32);
                    }
                    _ => out.push((at, H::Key(key, mods))),
                }
            } else if let Some(xy) = st.get("click").and_then(|c| c.as_array()) {
                let v: Vec<f32> = xy.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect();
                let [x, y] = v[..] else { return Err(bad("click: [x, y]")) };
                out.push((at, H::Click(x, y)));
            } else if let Some(t) = s(st, "type") {
                out.push((at, H::Text(t.to_string())));
            } else if let Some(n) = num(st, "wheel") {
                out.push((at, H::Wheel(n as f32, None)));
            } else if let Some(m) = st.get("move").and_then(|c| c.as_array()) {
                let v: Vec<f32> = m.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect();
                let [dx, dy] = v[..] else { return Err(bad("move: [dx, dy]")) };
                out.push((at, H::MouseMotion(dx, dy)));
            } else {
                return Err(bad("each step needs key, click, type, wheel or move"));
            }
            until = until.max(at);
        }
        self.harness.run.input.actions.extend(out);
        Ok(Step::Wait(Op::Input { until: until + 0.1 }, Duration::from_secs_f32(until - now + 30.0)))
    }

    fn mcp_set_camera(&mut self, a: &J) -> R<ToolResult> {
        let p: Vec<f32> = a.get("position").and_then(|p| p.as_array()).map(|v| v.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect()).unwrap_or_default();
        let [x, y, z] = p[..] else { return Err("position: [x, y, z]".into()) };
        let cam = &mut self.game.cam;
        cam.pos = glam::Vec3::new(x, y, z);
        if let Some(yaw) = num(a, "yaw") {
            cam.yaw = (yaw as f32).to_radians();
        }
        if let Some(pitch) = num(a, "pitch") {
            cam.pitch = (pitch as f32).to_radians();
        }
        if let Some(fov) = num(a, "fov") {
            cam.fov_deg = (fov as f32).clamp(1.0, 179.0);
        }
        cam.focus = cam.pos + cam.forward() * 50.0;
        Ok(ToolResult::text("Camera moved"))
    }

    /// Places the editor camera where it sees the target (`frame_shot`): the
    /// first of 4 elevations x 12 bearings, starting at the preferred bearing,
    /// from which the target's centre and most of its corners aren't hidden by
    /// another visible part or by solid terrain. Falls back to the view that
    /// saw the most.
    fn mcp_frame_shot(&mut self, a: &J) -> R<()> {
        use glam::Vec3;
        let doc = &self.game.doc;
        let (lo, hi, own) = match (s(a, "target"), a.get("point").and_then(|p| p.as_array())) {
            (Some(path), _) => {
                let r = self.mcp_resolve(path)?;
                let (lo, hi) = crate::toolbox::insert::aabb(&doc.dom, &[r]).ok_or("the target has no parts to frame")?;
                let mut own = std::collections::HashSet::new();
                let mut stack = vec![r];
                while let Some(x) = stack.pop() {
                    own.insert(x);
                    if let Some(i) = doc.dom.get_by_ref(x) {
                        stack.extend_from_slice(i.children());
                    }
                }
                (lo, hi, own)
            }
            (None, Some(p)) => {
                let v: Vec<f32> = p.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect();
                let [x, y, z] = v[..] else { return Err("point: [x, y, z]".into()) };
                let r = num(a, "radius").unwrap_or(8.0).max(0.5) as f32;
                (Vec3::new(x, y, z) - r, Vec3::new(x, y, z) + r, Default::default())
            }
            _ => return Err("give target (an instance path) or point ([x, y, z])".into()),
        };
        let centre = (lo + hi) * 0.5;
        let half = (hi - lo) * 0.5;
        let radius = half.length().max(1.0);
        let dist = (radius * 2.4 + 10.0).clamp(14.0, 900.0);
        let fov = self.game.cam.fov_deg.to_radians();
        let dist = dist.max(radius / (fov * 0.5).tan() * 1.15);
        let samples = [
            centre,
            centre + Vec3::new(half.x, half.y, half.z) * 0.7,
            centre + Vec3::new(-half.x, half.y, -half.z) * 0.7,
            centre + Vec3::new(half.x, half.y, -half.z) * 0.7,
            centre + Vec3::new(-half.x, half.y, half.z) * 0.7,
        ];
        let voxels = self.game.terrain_drawn.as_ref().map(|(_, _, v)| v);
        let hidden = |from: Vec3, to: Vec3| -> bool {
            let d = to - from;
            let len = d.length();
            if len < 1e-3 {
                return false;
            }
            let dir = d / len;
            let ray = rustudio_core::math::Ray { origin: from, dir };
            let mut blocked = false;
            self.game.scene.raycast_candidates(from, dir, len - 0.5, |_i, sp, max_t| {
                if blocked || own.contains(&sp.r) || sp.draw.alpha <= 0.02 {
                    return max_t;
                }
                if let Some((t, _)) = self.ray_part(&ray, sp) {
                    if t > 0.0 && t < len - 0.5 {
                        blocked = true;
                        return 0.0;
                    }
                }
                max_t
            });
            if blocked {
                return true;
            }
            // Terrain: a march through the voxels, past the target's own volume.
            let Some(v) = voxels else { return false };
            let start = radius.min(len) * 0.6;
            let mut t = start;
            while t < len - 1.0 {
                let p = from + dir * t;
                let c = (p / rustudio_core::terrain::VOXEL).floor();
                let (m, occ) = v.get(c.x as i32, c.y as i32, c.z as i32);
                if m != 0 && !rustudio_core::terrain::is_water(m) && occ > 0.5 {
                    return true;
                }
                t += 2.0;
            }
            false
        };
        let cur = self.game.cam.forward();
        let bearing0 = num(a, "bearing").map(|b| (b as f32).to_radians()).unwrap_or_else(|| (-cur.x).atan2(-cur.z));
        let mut best: Option<(usize, Vec3)> = None;
        'search: for elev in [32.0f32, 52.0, 16.0, 72.0] {
            for k in 0..12 {
                // The preferred bearing first, then 30 degrees either side, then 60, ...
                let step = ((k + 1) / 2) as f32 * std::f32::consts::TAU / 12.0;
                let b = bearing0 + if k % 2 == 1 { step } else { -step };
                let e = elev.to_radians();
                // The camera looks along (-sin b, ., -cos b), so it sits the other way.
                let back = Vec3::new(b.sin() * e.cos(), e.sin(), b.cos() * e.cos());
                let eye = centre + back * dist;
                if !hidden(centre, eye) {
                    let seen = 1 + samples[1..].iter().filter(|p| !hidden(**p, eye)).count();
                    if best.is_none_or(|(n, _)| seen > n) {
                        best = Some((seen, eye));
                    }
                    if seen >= 4 {
                        break 'search;
                    }
                }
            }
        }
        let eye = best.map(|(_, e)| e).unwrap_or(centre + Vec3::new(0.0, 0.6, 0.8).normalize() * dist);
        self.aim_camera(eye, centre);
        Ok(())
    }

    /// Puts the editor camera at `eye` looking at `at`.
    fn aim_camera(&mut self, eye: glam::Vec3, at: glam::Vec3) {
        let look = (at - eye).normalize_or(glam::Vec3::NEG_Z);
        let cam = &mut self.game.cam;
        cam.pos = eye;
        cam.yaw = (-look.x).atan2(-look.z);
        cam.pitch = look.y.clamp(-1.0, 1.0).asin();
        cam.focus = at;
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_shot_path(&mut self, a: &J) -> R<Step> {
        let v3 = |p: Option<&J>| -> Option<glam::Vec3> {
            let v: Vec<f32> = p?.as_array()?.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect();
            let [x, y, z] = v[..] else { return None };
            Some(glam::Vec3::new(x, y, z))
        };
        let list = a.get("poses").and_then(|p| p.as_array()).ok_or("poses: a list of {position, look_at}")?;
        let poses: Vec<(glam::Vec3, glam::Vec3)> = list
            .iter()
            .enumerate()
            .map(|(i, p)| match (v3(p.get("position")), v3(p.get("look_at"))) {
                (Some(e), Some(l)) => Ok((e, l)),
                _ => Err(format!("pose {i}: needs position and look_at, each [x, y, z]")),
            })
            .collect::<R<_>>()?;
        if poses.is_empty() || poses.len() > 3000 {
            return Err("give 1 to 3000 poses".into());
        }
        let dir = path_arg(a, "dir")?;
        let overwrite = flag(a, "overwrite", false);
        if !overwrite && dir.exists() {
            if let Some(existing) = (0..poses.len()).map(|i| dir.join(format!("{i:04}.png"))).find(|p| p.exists()) {
                return Err(format!(
                    "{} already exists; pass overwrite: true or use a fresh folder",
                    existing.display()
                ));
            }
        }
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let (eye, at) = poses[0];
        self.aim_camera(eye, at);
        let wait = Duration::from_secs(60 + 3 * poses.len() as u64);
        Ok(Step::Wait(Op::ShotPath { poses, dir, next: 0, after: self.mcp_views_asked() }, wait))
    }

    /// One `shot_path` step: saves the pose on screen once it is drawn, then
    /// moves to the next; the summary when the last is saved.
    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_poll_shot_path(&mut self, ctx: &egui::Context, poses: &[(glam::Vec3, glam::Vec3)], dir: &Path, next: &mut usize, after: &mut u64) -> Option<ToolResult> {
        if self.app_suspended || !self.mcp_new_view(*after + 2) {
            if !self.app_suspended && self.mcp.views.at.elapsed() > VIEW_WAIT {
                return Some(ToolResult::error(format!("shot_path stopped after {next} of {} frames (saved in {}): {NOT_DRAWN}", poses.len(), dir.display())));
            }
            ctx.request_repaint();
            return None;
        }
        let frame = self.mcp_read_view(|r, rs| r.read_frame(rs));
        let Some((w, h, mut rgba)) = frame else {
            return Some(ToolResult::error("The view's pixels couldn't be read back"));
        };
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
        let file = dir.join(format!("{:04}.png", *next));
        match image::RgbaImage::from_raw(w, h, rgba).map(|img| img.save(&file)) {
            Some(Ok(())) => {}
            Some(Err(e)) => return Some(ToolResult::error(format!("{}: {e}", file.display()))),
            None => return Some(ToolResult::error("The view's pixels didn't make an image")),
        }
        *next += 1;
        if *next == poses.len() {
            let note = self.mcp_client_camera_note().unwrap_or_default();
            return Some(ToolResult::text(format!("{} frames of {w}x{h} saved to {}{note}", poses.len(), dir.display())));
        }
        let (eye, at) = poses[*next];
        self.aim_camera(eye, at);
        *after = self.mcp_views_asked();
        ctx.request_repaint();
        None
    }

    // ---------------------------------------------------------------- places

    fn mcp_may_replace(&mut self, a: &J) -> R<()> {
        if flag(a, "discard_changes", false) {
            return Ok(());
        }
        if self.game.doc.dirty() && self.live_team_create_ids().is_none() {
            return Err("The open place has unsaved changes. Save them (save_place / ui_action \"save\") or pass discard_changes: true.".into());
        }
        self.mcp_flush_live_edits();
        if let Some(l) = self.mcp_live_activity() {
            if l.pending_commits > 0 || !self.mcp_live_drafts().is_empty() || l.unsynced > 0 || l.sync_failed {
                return Err("The live Team Create session has drafts, commits in flight or edits that didn't reach the server (team_create_status). Commit or discard them, or pass discard_changes: true.".into());
            }
        }
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_open_place(&mut self, a: &J) -> R<Step> {
        let file = path_arg(a, "file")?;
        if !file.exists() {
            return Err(format!("{} doesn't exist", file.display()));
        }
        self.mcp_may_replace(a)?;
        if self.game.play.is_some() {
            self.stop_play();
        }
        let before = self.game.doc.id;
        self.open_path(file.clone());
        if self.game.doc.id == before {
            return Err(format!("{} didn't open (read_output has the reason)", file.display()));
        }
        Ok(Step::Done(self.mcp_session_info()))
    }

    fn mcp_open_roblox(&mut self, a: &J) -> R<Step> {
        let place = a.get("place_id").and_then(|p| p.as_u64()).ok_or("place_id: a number")?;
        self.mcp_may_replace(a)?;
        if self.game.play.is_some() {
            self.stop_play();
        }
        self.cloud.open_error = None;
        rustudio_account::session::set_place_context(place);
        self.perform_open_cloud(place, a.get("version").and_then(|v| v.as_u64()), flag(a, "local_copy", false));
        Ok(Step::Wait(Op::Load { live: false, frames: 0 }, Duration::from_secs(300)))
    }

    fn mcp_join(&mut self, a: &J) -> R<Step> {
        let universe = a.get("universe_id").and_then(|p| p.as_u64()).ok_or("universe_id: a number")?;
        let place = a.get("place_id").and_then(|p| p.as_u64()).ok_or("place_id: a number")?;
        let read_only = a
            .get("read_only")
            .and_then(|v| v.as_bool())
            .unwrap_or_else(rustudio_core::rustudio_settings::team_create_read_only);
        if self.live_team_create_ids() == Some((universe, place)) && self.live_team_create_read_only() == read_only {
            return Ok(Step::Done(ToolResult::text("Already in that Team Create session")));
        }
        self.mcp_may_replace(a)?;
        if self.game.play.is_some() {
            self.stop_play();
        }
        self.cloud.open_error = None;
        self.open_team_create_with_mode(universe, place, read_only);
        Ok(Step::Wait(Op::Load { live: true, frames: 0 }, Duration::from_secs(180)))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_save_place(&mut self, a: &J) -> R<ToolResult> {
        let file = path_arg(a, "file")?;
        if self.game.play.is_some() {
            return Err("Play is running: stop first (the edit DataModel is put away while Play runs)".into());
        }
        let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let xml = match ext.as_str() {
            "rbxl" | "rbxm" => false,
            "rbxlx" | "rbxmx" => true,
            _ => return Err("file must end in .rbxl or .rbxlx (.rbxm / .rbxmx for a model)".into()),
        };
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        if flag(a, "copy", true) {
            let bytes = self.game.doc.encode_all(xml)?;
            std::fs::write(&file, &bytes).map_err(|e| format!("{}: {e}", file.display()))?;
            return Ok(ToolResult::text(format!("Saved a copy ({} bytes, {} instances) to {}; the window's place is unchanged", bytes.len(), self.game.doc.dom.descendants().count(), file.display())));
        }
        if self.live_team_create_ids().is_some() {
            return Err("A live Team Create place can't become a file's place; save a copy (copy: true)".into());
        }
        self.game.doc.save_to(&file)?;
        Ok(ToolResult::text(format!("Saved to {} (now the place's file)", file.display())))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_upload_asset(&mut self, a: &J) -> R<Step> {
        let mut item = super::upload_source::item(req(a, "file")?)?;
        if let Some(name) = s(a, "display_name").map(str::trim).filter(|n| !n.is_empty()) {
            item.display_name = name.to_string();
        }
        if let Some(desc) = s(a, "description") {
            item.description = desc.to_string();
        }
        if let Some(at) = s(a, "asset_type") {
            let (asset_type, kind) = parse_asset_type(at)?;
            item.asset_type = asset_type;
            item.kind = kind;
        }
        let group_id = match a.get("group_id") {
            None | Some(J::Null) => None,
            Some(v) => {
                let g = v.as_u64().filter(|&id| id > 0).ok_or("group_id must be a positive integer")?;
                Some(g)
            }
        };
        let asset_id = match a.get("asset_id") {
            None | Some(J::Null) => None,
            Some(v) => {
                let id = v.as_u64().filter(|&id| id > 0).ok_or("asset_id must be a positive integer")?;
                Some(id)
            }
        };
        let expected_price = match a.get("expected_price") {
            None | Some(J::Null) => None,
            Some(v) => Some(v.as_u64().ok_or("expected_price must be a non-negative integer")?),
        };
        let resolve_image_id = flag(a, "resolve_image_id", true);
        let (session, user_id) = if std::env::var_os("RUSTUDIO_NO_SESSION").is_some() {
            None
        } else {
            self.game
                .account
                .shared_client()
                .and_then(|c| c.lock().ok().and_then(|g| g.as_ref().map(|c| (c.session.downloader(), c.user_id()))))
        }
        .ok_or("Not signed in to a Roblox account (sign in via the account button in the top-right corner).")?;
        let meta = UploadMeta {
            display_name: item.display_name.clone(),
            description: item.description.clone(),
            asset_type: item.asset_type,
            kind: item.kind,
            group_id,
            user_id,
            updated: asset_id.is_some(),
            place: None,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("rustudio-mcp-upload".into())
            .spawn(move || {
                let res = super::upload_source::upload(
                    &session,
                    &item,
                    group_id,
                    asset_id,
                    expected_price,
                    resolve_image_id,
                );
                let _ = tx.send(res);
            })
            .map_err(|e| format!("Could not start upload thread: {e}"))?;
        Ok(Step::Wait(Op::Upload { rx, meta }, Duration::from_secs(180)))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_upload_assets(&mut self, a: &J) -> R<Step> {
        let (jobs, skipped) = collect_batch_upload_items(a)?;
        if jobs.is_empty() {
            return Err(format!(
                "No supported asset files to upload{}",
                if skipped.is_empty() { String::new() } else { format!(" (skipped {} unsupported file(s))", skipped.len()) }
            ));
        }
        let group_id = match a.get("group_id") {
            None | Some(J::Null) => None,
            Some(v) => Some(v.as_u64().filter(|&id| id > 0).ok_or("group_id must be a positive integer")?),
        };
        let expected_price = match a.get("expected_price") {
            None | Some(J::Null) => None,
            Some(v) => Some(v.as_u64().ok_or("expected_price must be a non-negative integer")?),
        };
        let resolve_image_id = flag(a, "resolve_image_id", true);
        let concurrency = num(a, "concurrency").unwrap_or(12.0).clamp(1.0, 32.0) as usize;
        let manifest_path = match a.get("manifest_path") {
            None | Some(J::Null) => None,
            Some(_) => Some(path_arg(a, "manifest_path")?),
        };
        let (session, user_id) = if std::env::var_os("RUSTUDIO_NO_SESSION").is_some() {
            None
        } else {
            self.game
                .account
                .shared_client()
                .and_then(|c| c.lock().ok().and_then(|g| g.as_ref().map(|c| (c.session.downloader(), c.user_id()))))
        }
        .ok_or("Not signed in to a Roblox account (sign in via the account button in the top-right corner).")?;

        let total = jobs.len();
        let timeout_secs = (total as u64 * 15).clamp(180, 1140);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("rustudio-mcp-upload-batch".into())
            .spawn(move || {
                use std::sync::atomic::{AtomicUsize, Ordering};
                use std::sync::{Arc, Mutex};

                let started = Instant::now();
                let slots: Arc<Mutex<Vec<Option<BatchUploadEntry>>>> =
                    Arc::new(Mutex::new((0..total).map(|_| None).collect()));
                let jobs = Arc::new(jobs);

                let run_one = |sess: &rustudio_account::session::Session, idx: usize| -> BatchUploadEntry {
                    let (item, asset_id) = &jobs[idx];
                    let t0 = Instant::now();
                    let result = super::upload_source::upload(
                        sess,
                        item,
                        group_id,
                        *asset_id,
                        expected_price,
                        resolve_image_id,
                    );
                    BatchUploadEntry {
                        file: item.path.clone(),
                        display_name: item.display_name.clone(),
                        description: item.description.clone(),
                        asset_type: item.asset_type,
                        kind: item.kind,
                        updated: asset_id.is_some(),
                        ms: t0.elapsed().as_millis(),
                        result,
                    }
                };

                // Warm CSRF on the first item if the session doesn't hold a token yet so the
                // worker pool doesn't all race into duplicate 403 uploads simultaneously.
                let start_idx = if !session.csrf_token_held() && total > 1 {
                    let entry = run_one(&session, 0);
                    slots.lock().unwrap()[0] = Some(entry);
                    1
                } else {
                    0
                };

                let remaining = total.saturating_sub(start_idx);
                let workers = concurrency.min(remaining.max(1));
                let next = Arc::new(AtomicUsize::new(start_idx));
                let mut handles = Vec::with_capacity(workers);
                for w in 0..workers {
                    let sess = session.downloader();
                    let jobs = jobs.clone();
                    let slots = slots.clone();
                    let next = next.clone();
                    let builder = std::thread::Builder::new().name(format!("rustudio-mcp-up-{w}"));
                    if let Ok(h) = builder.spawn(move || loop {
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        if idx >= jobs.len() {
                            break;
                        }
                        let (item, asset_id) = &jobs[idx];
                        let t0 = Instant::now();
                        let result = super::upload_source::upload(
                            &sess,
                            item,
                            group_id,
                            *asset_id,
                            expected_price,
                            resolve_image_id,
                        );
                        let entry = BatchUploadEntry {
                            file: item.path.clone(),
                            display_name: item.display_name.clone(),
                            description: item.description.clone(),
                            asset_type: item.asset_type,
                            kind: item.kind,
                            updated: asset_id.is_some(),
                            ms: t0.elapsed().as_millis(),
                            result,
                        };
                        slots.lock().unwrap()[idx] = Some(entry);
                    }) {
                        handles.push(h);
                    }
                }
                for h in handles {
                    let _ = h.join();
                }

                let entries: Vec<BatchUploadEntry> = slots
                    .lock()
                    .unwrap()
                    .iter_mut()
                    .filter_map(Option::take)
                    .collect();
                let _ = tx.send(BatchUploadOutcome {
                    entries,
                    skipped,
                    elapsed_s: started.elapsed().as_secs_f64(),
                    group_id,
                    user_id,
                    manifest_path,
                });
            })
            .map_err(|e| format!("Could not start batch upload thread: {e}"))?;
        Ok(Step::Wait(Op::UploadBatch { rx }, Duration::from_secs(timeout_secs)))
    }

    // ---------------------------------------------------------------- profiling

    fn mcp_capture_profile(&mut self, a: &J) -> R<Step> {
        if self.mcp.pending.iter().any(|p| matches!(p.op, Op::Profile { .. })) {
            return Err("A profile capture is already in progress in this window.".into());
        }
        let seconds = num(a, "seconds").unwrap_or(3.0).clamp(0.2, 60.0);
        let exact = flag(a, "exact", false);
        let capture_scripts = flag(a, "scripts", true) || exact;
        let sample_hz = num(a, "sample_hz").map(|h| h.clamp(50.0, 10_000.0) as u32);
        let instr = flag(a, "instr", false);
        let gpu = flag(a, "gpu", true);
        let top = num(a, "top").unwrap_or(25.0).clamp(1.0, 200.0) as usize;
        let spikes = num(a, "spikes").unwrap_or(5.0).clamp(0.0, 50.0) as usize;
        let save_path = match a.get("save_path") {
            None | Some(J::Null) => None,
            Some(_) => Some(path_arg(a, "save_path")?),
        };

        let prev_cfg = rustudio_core::profiler::config();
        let was_paused = rustudio_core::profiler::status().paused;
        let prev_script_live = rustudio_engine::script_profiler::live();
        let prev_script_recording = rustudio_engine::script_profiler::recording();
        let prev_script_exact = rustudio_engine::script_profiler::exact();
        let prev_sample_hz = rustudio_engine::script_profiler::sample_hz();

        let mut cfg = prev_cfg.clone();
        cfg.history_secs = cfg.history_secs.max(seconds as f32 + 2.0);
        cfg.instr_mode = instr;
        cfg.gpu_timing = gpu;
        rustudio_core::profiler::set_context(&format!("{} · {}", self.mcp_mode(), self.game.doc.title));
        rustudio_core::profiler::set_config(cfg);
        rustudio_core::profiler::enable();
        rustudio_core::profiler::resume();
        rustudio_core::profiler::clear();

        if capture_scripts {
            if let Some(hz) = sample_hz {
                rustudio_engine::script_profiler::set_sample_hz(hz);
            }
            if exact {
                rustudio_engine::script_profiler::set_exact(true);
                rustudio_engine::script_profiler::clear_recording();
            } else {
                rustudio_engine::script_profiler::set_exact(false);
                rustudio_engine::script_profiler::start_recording(true);
            }
        }

        let guard = ProfileGuard::new(
            prev_cfg,
            was_paused,
            capture_scripts,
            prev_script_live,
            prev_script_recording,
            prev_script_exact,
            prev_sample_hz,
        );
        Ok(Step::Wait(
            Op::Profile {
                started: Instant::now(),
                duration: Duration::from_secs_f64(seconds),
                top,
                spikes,
                save_path,
                capture_scripts,
                guard,
            },
            Duration::from_secs_f64(seconds + 30.0),
        ))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_profile_diff(&self, a: &J) -> R<ToolResult> {
        profile_diff(a)
    }

    // ---------------------------------------------------------------- live

    fn mcp_drafts(&mut self, a: &J, commit: bool) -> R<ToolResult> {
        if self.live_team_create_ids().is_none() {
            return Err("This window isn't in a live Team Create session".into());
        }
        self.mcp_flush_live_edits();
        let collab = self.live_collab_editing_enabled();
        let refs: Vec<Ref> = match a.get("paths").and_then(|p| p.as_array()) {
            Some(v) => v.iter().filter_map(|x| x.as_str()).map(|p| self.mcp_resolve(p)).collect::<R<Vec<_>>>()?,
            None => self.mcp_live_drafts(),
        };
        if refs.is_empty() {
            return Ok(ToolResult::text(if collab {
                "No script drafts"
            } else if commit {
                "Live Scripting is active: script edits sync automatically without drafts (no drafts to commit)."
            } else {
                "Live Scripting is active: script edits sync automatically without drafts (no drafts to discard)."
            }));
        }
        let live_drafts = (!commit).then(|| self.mcp_live_drafts());
        let mut results = Vec::new();
        let mut any_ok = false;
        let mut failed = false;
        for r in refs {
            let p = tree::path(&self.game.doc, r);
            if commit {
                match self.mcp_commit_draft(r) {
                    Ok(m) => {
                        any_ok = true;
                        results.push(json!({ "path": p, "result": m }));
                    }
                    Err(e) => {
                        failed = true;
                        results.push(json!({ "path": p, "error": e }));
                    }
                }
            } else if live_drafts.as_ref().is_some_and(|ds| ds.contains(&r)) {
                self.discard_live_draft(r);
                any_ok = true;
                results.push(json!({ "path": p, "result": "discarded; the server's Source is back" }));
            } else if !collab {
                results.push(json!({ "path": p, "result": "Live Scripting is active; no draft to discard" }));
            } else {
                failed = true;
                results.push(json!({ "path": p, "error": "That script has no draft" }));
            }
        }
        let mut r = ToolResult::json(&json!({
            "scripts": results,
            "next": if commit && any_ok { "team_create_wait, then team_create_status" } else { "" },
        }));
        r.is_error = failed;
        Ok(r)
    }

    fn mcp_tc_wait(&mut self, a: &J) -> R<Step> {
        self.mcp_flush_live_edits();
        let Some(l) = self.mcp_live_activity() else {
            return Err("This window isn't in a live Team Create session".into());
        };
        let quiet = num(a, "quiet").unwrap_or(3.0).clamp(0.0, 60.0) as f32;
        let timeout = Duration::from_secs_f64(num(a, "timeout").unwrap_or(30.0).clamp(1.0, 600.0));
        Ok(Step::Wait(Op::TcWait { quiet, out_from: self.mcp.output.next, failed_before: l.sync_failed }, timeout))
    }

    /// Warnings and errors in the Output since `seq` (the live sync reports
    /// edits it couldn't send there).
    fn mcp_tc_problems(&self, seq: u64) -> Vec<String> {
        self.mcp
            .output
            .since(seq)
            .filter(|l| l.kind == "warn" || l.kind == "error")
            .map(|l| l.text.clone())
            .take(100)
            .collect()
    }

    // ---------------------------------------------------------------- polling

    /// One frame of a waiting call: Some(answer) when it's done.
    pub(crate) fn mcp_poll(&mut self, op: &mut Op, ctx: &egui::Context) -> Option<ToolResult> {
        match op {
            Op::Eval { side, id, out_from, done } => {
                if done.is_none() {
                    *done = self.mcp_eval_poll(*side, *id).map(|v| (v, 0));
                    if done.is_some() && side.is_none() {
                        self.game.doc.commit_pending_script_changes("Run Luau (MCP)");
                    }
                }
                // Prints reach the Output a frame or two after the chunk.
                let (v, frames) = done.as_mut()?;
                *frames += 1;
                if *frames < 3 {
                    return None;
                }
                if side.is_none() {
                    self.game.doc.commit_pending_script_changes("Run Luau (MCP)");
                }
                let output = self.mcp.output.text_since(*out_from, 400);
                let ok = v["ok"].as_bool().unwrap_or(false);
                let mut body = json!({ "output": output });
                if ok {
                    body["returned"] = v["values"].clone();
                } else {
                    body["error"] = v["error"].clone();
                }
                let mut r = ToolResult::json(&body);
                r.is_error = !ok;
                Some(r)
            }
            #[cfg(not(target_arch = "wasm32"))]
            Op::Shot { save, requested, settled, asked, after, aimed } => {
                let shot = self.mcp_poll_shot(ctx, save.clone(), requested, settled, *asked, *after);
                shot.map(|r| self.mcp_shot_note(r, *aimed))
            }
            #[cfg(not(target_arch = "wasm32"))]
            Op::ShotPath { poses, dir, next, after } => self.mcp_poll_shot_path(ctx, poses, dir, next, after),
            #[cfg(target_arch = "wasm32")]
            Op::Shot { save, requested, settled, asked, after, aimed, readback } => {
                let shot = self.mcp_poll_shot_web(ctx, save.clone(), requested, settled, *asked, *after, readback);
                shot.map(|r| self.mcp_shot_note(r, *aimed))
            }
            Op::Record(rec) => self.mcp_poll_record(ctx, rec),
            Op::Play { want } => {
                let playing = self.game.play.is_some();
                if playing == *want && (!*want || (!self.place_loading() && self.mcp_client_in_view())) {
                    let mut st = self.mcp_play_state();
                    st["output_errors"] = json!(self.mcp.output.lines.iter().rev().take(200).filter(|l| l.kind == "error").map(|l| l.text.clone()).take(10).collect::<Vec<_>>());
                    return Some(ToolResult::json(&st));
                }
                None
            }
            #[cfg(not(target_arch = "wasm32"))]
            Op::Input { until } => (self.harness.run.now().unwrap_or(f32::MAX) >= *until).then(|| ToolResult::text("Input sent")),
            #[cfg(target_arch = "wasm32")]
            Op::Input { .. } => Some(ToolResult::error("send_input is unavailable on web")),
            Op::Load { live, frames } => {
                if let Some(e) = self.cloud.open_error.clone() {
                    return Some(ToolResult::error(format!("The place didn't open: {e}")));
                }
                let ready = if *live { self.live_team_create_ids().is_some() } else { !self.place_loading() };
                if !ready {
                    *frames = 0;
                    return None;
                }
                *frames += 1;
                (*frames > 2).then(|| self.mcp_session_info())
            }
            Op::Import { rx, parent, doc_id, name } => match rx.try_recv() {
                Ok(done) => Some(done.and_then(|dom| self.mcp_paste_import(dom, *parent, *doc_id, name)).unwrap_or_else(ToolResult::error)),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(ToolResult::error(format!("{name}: the import stopped unexpectedly"))),
            },
            Op::TcWait { quiet, out_from, failed_before } => {
                let Some(l) = self.mcp_live_activity() else {
                    return Some(ToolResult::error(format!(
                        "The Team Create session ended. {}",
                        self.mcp_tc_problems(*out_from).join("\n")
                    )));
                };
                // The last edit queued (else the document's last change).
                let last = l.last_sent.map_or(self.mcp.doc_rev.2, |t| t.max(self.mcp.doc_rev.2));
                let calm = last.elapsed().as_secs_f32() >= *quiet && l.pending_commits == 0;
                if !calm {
                    return None;
                }
                let problems = self.mcp_tc_problems(*out_from);
                let mut st = self.mcp_live_status();
                let failed = l.sync_failed && !*failed_before;
                let ok = !failed && !problems.iter().any(|p| p.contains("Team Create") || p.contains("synchroniz"));
                st["settled"] = json!(true);
                st["sync_failed_during_wait"] = json!(failed);
                st["warnings_since_call"] = json!(problems);
                let mut r = ToolResult::json(&st);
                r.is_error = !ok;
                Some(r)
            }
            #[cfg(not(target_arch = "wasm32"))]
            Op::Blender(w) => match w.poll() {
                super::blender::Poll::Pending => None,
                super::blender::Poll::Done(r) => Some(r),
                // The export has arrived: upload it and make the MeshPart. The
                // same pending call carries on as the upload.
                super::blender::Poll::Place(args) => match self.mcp_writable().and_then(|_| self.mcp_blender_place(&args)) {
                    Ok(Step::Wait(next, _)) => {
                        *op = next;
                        None
                    }
                    Ok(Step::Done(r)) => Some(r),
                    Err(e) => Some(ToolResult::error(e)),
                },
            },
            #[cfg(not(target_arch = "wasm32"))]
            Op::Upload { rx, meta } => match rx.try_recv() {
                Ok(Ok(uploaded)) => {
                    let asset_id = uploaded.asset_id;
                    self.asset_manager.record_upload(
                        asset_id,
                        meta.display_name.clone(),
                        meta.description.clone(),
                        meta.kind,
                        meta.group_id,
                    );
                    self.info(format!(
                        "{} \"{}\" (rbxassetid://{asset_id})",
                        if meta.updated { "Updated" } else { "Uploaded" },
                        meta.display_name
                    ));
                    let creator = match meta.group_id {
                        Some(gid) => json!({ "group_id": gid }),
                        None => json!({ "user_id": meta.user_id }),
                    };
                    let mut body = json!({
                        "asset_id": asset_id,
                        "content_id": format!("rbxassetid://{asset_id}"),
                        "asset_type": meta.asset_type,
                        "display_name": meta.display_name,
                        "updated": meta.updated,
                        "creator": creator,
                    });
                    if let Some(rev) = uploaded.revision_id {
                        body["revision_id"] = json!(rev);
                    }
                    if let Some(img_id) = uploaded.image_asset_id {
                        body["image_asset_id"] = json!(img_id);
                        body["image_content_id"] = json!(format!("rbxassetid://{img_id}"));
                    }
                    if let Some(place) = meta.place.clone() {
                        match self.mcp_place_mesh(asset_id, uploaded.image_asset_id, &place) {
                            Ok(j) => body["placed"] = j,
                            Err(e) => body["place_error"] = json!(e),
                        }
                    }
                    Some(ToolResult::json(&body))
                }
                Ok(Err(e)) => {
                    self.error(format!("Upload failed for \"{}\": {e}", meta.display_name));
                    Some(ToolResult::error(e))
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(ToolResult::error("Asset upload thread stopped unexpectedly"))
                }
            },
            #[cfg(not(target_arch = "wasm32"))]
            Op::UploadBatch { rx } => match rx.try_recv() {
                Ok(outcome) => {
                    let mut assets = Vec::new();
                    let mut errors = Vec::new();
                    for e in outcome.entries {
                        match e.result {
                            Ok(uploaded) => {
                                self.asset_manager.record_upload(
                                    uploaded.asset_id,
                                    e.display_name.clone(),
                                    e.description.clone(),
                                    e.kind,
                                    outcome.group_id,
                                );
                                let mut row = json!({
                                    "file": e.file.display().to_string(),
                                    "display_name": e.display_name,
                                    "asset_type": e.asset_type,
                                    "asset_id": uploaded.asset_id,
                                    "content_id": format!("rbxassetid://{}", uploaded.asset_id),
                                    "updated": e.updated,
                                    "ms": e.ms,
                                });
                                if let Some(rev) = uploaded.revision_id {
                                    row["revision_id"] = json!(rev);
                                }
                                if let Some(img_id) = uploaded.image_asset_id {
                                    row["image_asset_id"] = json!(img_id);
                                    row["image_content_id"] = json!(format!("rbxassetid://{img_id}"));
                                }
                                assets.push(row);
                            }
                            Err(err) => {
                                errors.push(json!({
                                    "file": e.file.display().to_string(),
                                    "display_name": e.display_name,
                                    "error": err,
                                    "ms": e.ms,
                                }));
                            }
                        }
                    }
                    let succeeded = assets.len();
                    let failed = errors.len();
                    let total = succeeded + failed;
                    if failed == 0 {
                        self.info(format!("Uploaded {succeeded}/{total} assets in {:.2}s", outcome.elapsed_s));
                    } else {
                        self.warn(format!("Uploaded {succeeded}/{total} assets ({failed} failed) in {:.2}s", outcome.elapsed_s));
                    }
                    let creator = match outcome.group_id {
                        Some(gid) => json!({ "group_id": gid }),
                        None => json!({ "user_id": outcome.user_id }),
                    };
                    let mut body = json!({
                        "total": total,
                        "succeeded": succeeded,
                        "failed": failed,
                        "skipped": outcome.skipped,
                        "elapsed_s": (outcome.elapsed_s * 100.0).round() / 100.0,
                        "creator": creator,
                        "assets": assets,
                        "errors": errors,
                    });
                    if let Some(p) = outcome.manifest_path.as_deref() {
                        if let Some(dir) = p.parent() {
                            if let Err(e) = std::fs::create_dir_all(dir) {
                                return Some(ToolResult::error(format!("{}: {e}", dir.display())));
                            }
                        }
                        match serde_json::to_string_pretty(&body)
                            .map_err(|e| e.to_string())
                            .and_then(|txt| std::fs::write(p, txt).map_err(|e| e.to_string()))
                        {
                            Ok(()) => body["manifest_path"] = json!(p.display().to_string()),
                            Err(e) => body["manifest_error"] = json!(e),
                        }
                    }
                    let mut r = ToolResult::json(&body);
                    r.is_error = succeeded == 0 && failed > 0;
                    Some(r)
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(ToolResult::error("Batch asset upload thread stopped unexpectedly"))
                }
            },
            #[cfg(not(target_arch = "wasm32"))]
            Op::BgJson { rx, label } => match rx.try_recv() {
                Ok(Ok(val)) => Some(ToolResult::json(&val)),
                Ok(Err(e)) => Some(ToolResult::error(e)),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(ToolResult::error(format!("{label} thread stopped unexpectedly")))
                }
            },
            Op::Profile { started, duration, top, spikes, save_path, capture_scripts, guard } => {
                ctx.request_repaint();
                if started.elapsed() < *duration {
                    return None;
                }
                rustudio_core::profiler::pause();
                let mut cap = rustudio_core::profiler::snapshot();
                if *capture_scripts && !cap.extensions.contains_key("scripts") {
                    let snap = rustudio_engine::script_profiler::snapshot();
                    if !snap.scripts.is_empty() || snap.samples > 0 {
                        cap.extensions.insert("scripts".into(), snap.to_json());
                    }
                }
                guard.restore();
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(p) = save_path.as_deref() {
                    if let Some(dir) = p.parent() {
                        if let Err(e) = std::fs::create_dir_all(dir) {
                            return Some(ToolResult::error(format!("{}: {e}", dir.display())));
                        }
                    }
                    if let Err(e) = rustudio_core::profiler::export::save(&cap, p) {
                        return Some(ToolResult::error(format!("{}: {e}", p.display())));
                    }
                }
                let mut report = rustudio_core::profiler::report::report_json(&cap, *top, *spikes);
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(p) = save_path.as_deref() {
                    report["saved_to"] = json!(p.display().to_string());
                }
                #[cfg(target_arch = "wasm32")]
                let _ = save_path;
                Some(ToolResult::json(&report))
            }
            Op::PixelInspect { uv, include_shader_probe, requested, start_seq } => {
                if self.app_suspended {
                    return Some(ToolResult::error(
                        "inspect_pixel is unavailable while Rustudio is in the background",
                    ));
                }
                if !*requested {
                    *requested = true;
                    rustudio_core::profiler::pixel_inspect::request_pick(
                        rustudio_core::profiler::pixel_inspect::PixelPickRequest {
                            uv: *uv,
                            include_shader_probe: *include_shader_probe,
                        },
                    );
                    ctx.request_repaint();
                    return None;
                }
                if let Some(res) = rustudio_core::profiler::pixel_inspect::latest_result() {
                    if res.seq > *start_seq {
                        return Some(ToolResult::json(&json!(res)));
                    }
                }
                ctx.request_repaint();
                None
            }
        }
    }

    pub(crate) fn mcp_timeout(&mut self, op: &Op) -> ToolResult {
        match op {
            Op::Eval { side, id, out_from, .. } => {
                match side {
                    None => {
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            let _ = self.plugins.with_edit_vm(&mut self.game.doc, |rt| rustudio_player::luau_eval::forget(&rt.lua, *id));
                            self.game.doc.commit_pending_script_changes("Run Luau (MCP)");
                        }
                    }
                    Some(side) if self.game.is_playing() => self.game.mcp_eval_forget(*side, *id),
                    Some(_) => {}
                }
                let output = self.mcp.output.text_since(*out_from, 200);
                let mut r = ToolResult::json(&json!({ "error": "still running at the timeout; it keeps running in rustudio, its return values are dropped", "output": output }));
                r.is_error = true;
                r
            }
            #[cfg(not(target_arch = "wasm32"))]
            Op::ShotPath { next, poses, dir, .. } => ToolResult::error(format!("shot_path ran out of time after {next} of {} frames (saved in {})", poses.len(), dir.display())),
            Op::Shot { .. } => ToolResult::error(if self.app_suspended {
                "The screenshot didn't come back because Rustudio is in the background; bring Rustudio to the foreground and retry"
            } else {
                "The screenshot didn't come back"
            }),
            Op::Record(_) => ToolResult::error(if self.app_suspended {
                "The recording stopped because Rustudio is in the background; bring Rustudio to the foreground and retry"
            } else {
                "The recording didn't finish in time"
            }),
            Op::Play { want: true } => ToolResult::error(format!("Play didn't start in 2 minutes ({}); read_output may say why", self.mcp_mode())),
            // Nothing steps the session (a hidden window that pauses Play), so
            // it can't see its own deadline: end it as a second Stop would.
            Op::Play { want: false } => {
                self.stop_play();
                let mut st = self.mcp_play_state();
                st["note"] = json!("The close didn't finish in time (BindToClose callbacks, or a hidden window that pauses Play): the session was ended at once");
                ToolResult::json(&st)
            }
            Op::Input { .. } => ToolResult::error("The input wasn't all sent in time"),
            Op::Load { live, .. } => ToolResult::error(if *live { "Still joining the Team Create session (it keeps going; session_info shows when it's in)" } else { "The place is still loading (it keeps going; session_info shows when it's in)" }),
            Op::Import { name, .. } => ToolResult::error(format!("{name}: the import took too long; nothing was inserted")),
            Op::TcWait { out_from, .. } => {
                let mut st = self.mcp_live_status();
                st["settled"] = json!(false);
                st["warnings_since_call"] = json!(self.mcp_tc_problems(*out_from));
                let mut r = ToolResult::json(&st);
                r.is_error = true;
                r
            }
            #[cfg(not(target_arch = "wasm32"))]
            Op::Blender(_) => ToolResult::error("Blender didn't answer in time. Check that it is still open and connected (blender_status)."),
            #[cfg(not(target_arch = "wasm32"))]
            Op::Upload { .. } => ToolResult::error("Asset upload timed out after 3 minutes"),
            #[cfg(not(target_arch = "wasm32"))]
            Op::UploadBatch { .. } => ToolResult::error("Batch asset upload timed out"),
            #[cfg(not(target_arch = "wasm32"))]
            Op::BgJson { label, .. } => ToolResult::error(format!("{label} timed out")),
            Op::Profile { .. } => ToolResult::error("Profile capture timed out"),
            Op::PixelInspect { .. } => ToolResult::error(if self.app_suspended {
                "Pixel inspect timed out because Rustudio is in the background"
            } else {
                "Pixel inspect timed out waiting for the viewport frame"
            }),
        }
    }

    /// The client in front in Play when each has a view of its own (a tab or
    /// a window): the focused one, or the one shown in place of the server
    /// while the window itself has no focus.
    pub(super) fn mcp_front_client(&self) -> Option<&rustudio_player::play::ClientWindowState> {
        let play = self.game.play.as_ref().filter(|p| p.multi_window)?;
        let shown = || self.ui.play_client_main_drawn.first().copied().filter(|_| !self.ui.play_server_drawn);
        play.client_windows.get(self.game.focused_play_client().or_else(shown)?)
    }

    /// Whether the client in front still waits for meshes of its own.
    pub(super) fn mcp_client_loading(&self) -> bool {
        self.mcp_front_client().is_some_and(|c| !c.draw_cache.waiting.is_empty() || c.draw_cache.has_deferred())
    }

    /// Notes the picture on the view in front, when it is a new one.
    fn mcp_views_tick(&mut self) {
        let stamp = match self.mcp_front_client() {
            Some(c) => Some((Some(c.client_id), c.painted_frames as u64, c.last_paint_size)),
            None => self.hud.viewport_drawn.then_some((None, self.game.frame_no, [0; 2])),
        };
        self.mcp.views.tick(stamp, self.game.frame_no);
    }

    /// Starts waiting for new pictures of the view: how many there were.
    fn mcp_views_asked(&mut self) -> u64 {
        self.mcp_views_tick();
        self.mcp.views.at = Instant::now();
        self.mcp.views.count
    }

    /// Whether this frame drew the view in front, and `count` pictures of it
    /// have been seen.
    pub(crate) fn mcp_new_view(&mut self, count: u64) -> bool {
        self.mcp_views_tick();
        self.mcp.views.count >= count && self.mcp.views.frame == self.game.frame_no
    }

    /// Reads the view in front, as last drawn, with `read`.
    pub(crate) fn mcp_read_view<T>(
        &mut self,
        read: impl FnOnce(&rustudio_render::render::Renderer, &egui_wgpu::RenderState) -> Option<T>,
    ) -> Option<T> {
        let slot = self.mcp_front_client().map(|c| c.client_id);
        let (r, rs) = self.game.renderer.as_mut().zip(self.game.render_state.as_ref())?;
        let Some(slot) = slot else { return read(r, rs) };
        // A client's picture is in its own slot, the main one being the server's.
        r.extra_viewport_size(slot)?;
        // (the frame's commands are submitted before its buffers are swapped)
        rustudio_render::render_thread::wait();
        r.begin_extra_viewport(&rs.device, slot);
        let out = read(r, rs);
        r.end_extra_viewport(slot);
        out
    }

    /// What `frame_shot` and `shot_path` say when a client is in front: its
    /// camera is the game's, so theirs isn't the one in the picture.
    fn mcp_client_camera_note(&self) -> Option<&'static str> {
        (self.mcp_front_client().is_some() || self.mcp_view() == Some("client")).then_some(
            " (this is the client's view, whose camera the game moves: the camera asked for only applies to the server's view; put that in front, or stop Play)",
        )
    }

    fn mcp_shot_note(&self, mut r: ToolResult, aimed: bool) -> ToolResult {
        let note = self.mcp_client_camera_note().filter(|_| aimed && !r.is_error);
        if let (Some(note), Some(J::String(text))) = (note, r.content.last_mut().and_then(|c| c.get_mut("text"))) {
            text.push_str(note);
        }
        r
    }

    fn mcp_inspect_pixel(&mut self, a: &J) -> R<Step> {
        if self.app_suspended {
            return Err("Rustudio is in the background; bring it to the foreground and retry".into());
        }
        let disp = self
            .game
            .renderer
            .as_ref()
            .and_then(|r| r.display_size());
        let mut u = a.get("u").and_then(|v| v.as_f64()).unwrap_or(0.5) as f32;
        let mut v = a.get("v").and_then(|v| v.as_f64()).unwrap_or(0.5) as f32;
        if let Some(x) = a.get("x").and_then(|v| v.as_u64()) {
            let [w, _] = disp.ok_or("The 3D viewport has not rendered yet")?;
            u = ((x as f32 + 0.5) / w.max(1) as f32).clamp(0.0, 1.0);
        }
        if let Some(y) = a.get("y").and_then(|v| v.as_u64()) {
            let [_, h] = disp.ok_or("The 3D viewport has not rendered yet")?;
            v = ((y as f32 + 0.5) / h.max(1) as f32).clamp(0.0, 1.0);
        }
        let include_shader_probe = a
            .get("include_shader_probe")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let start_seq = rustudio_core::profiler::pixel_inspect::latest_result()
            .map_or(0, |r| r.seq);
        Ok(Step::Wait(
            Op::PixelInspect {
                uv: [u.clamp(0.0, 1.0), v.clamp(0.0, 1.0)],
                include_shader_probe,
                requested: false,
                start_seq,
            },
            Duration::from_secs(15),
        ))
    }

    /// Whether everything in sight has loaded.
    pub(super) fn mcp_view_ready(&self) -> bool {
        self.game.viewport_rect.is_positive()
            && !self.place_loading()
            && self.game.draw_cache.waiting.is_empty()
            && !self.game.draw_cache.has_deferred()
            && !self.mcp_client_loading()
            && rustudio_core::assets::content_queue_size() == 0
            && !self.game.assets.busy()
            && !self.game.textures.decoding()
            && !self.game.materials_busy()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_poll_shot(&mut self, ctx: &egui::Context, save: Option<PathBuf>, requested: &mut bool, settled: &mut bool, asked: Instant, after: u64) -> Option<ToolResult> {
        // Never submit GPU readback / screenshot commands while iOS or Android
        // is suspended with no surface.
        if self.app_suspended {
            return None;
        }
        if !*requested {
            // read_frame returns the last frame drawn: wait for two drawn after
            // the request, so a change made in the same call is in it.
            let new = self.mcp_new_view(after + 2);
            if !new && self.mcp.views.at.elapsed() > VIEW_WAIT {
                return Some(ToolResult::error(NOT_DRAWN));
            }
            let loading = self.mcp_client_loading();
            if !new || (loading && asked.elapsed() < VIEW_WAIT) {
                ctx.request_repaint();
                return None;
            }
            let ready = self.mcp_view_ready();
            if !ready && asked.elapsed() < Duration::from_secs(20) {
                ctx.request_repaint();
                return None;
            }
            *requested = true;
            *settled = ready && !loading;
            let direct = self.mcp_read_view(|r, rs| r.read_frame(rs));
            if let Some((w, h, rgba)) = direct {
                return Some(shot_result(w, h, rgba, save.as_deref(), *settled));
            }
            if self.mcp_front_client().is_some() {
                return Some(ToolResult::error("The client's view couldn't be read back"));
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
            return None;
        }
        let image = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        let image = image?;
        let ppp = ctx.pixels_per_point();
        let (x0, y0, w, h) = crate::app::view_pixels(self.game.viewport_rect, ppp, image.size);
        let mut rgba = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let p = image.pixels[(y0 + y) * image.size[0] + x0 + x];
                rgba.extend_from_slice(&[p.r(), p.g(), p.b(), 255]);
            }
        }
        Some(shot_result(w as u32, h as u32, rgba, save.as_deref(), *settled))
    }

    #[cfg(target_arch = "wasm32")]
    fn mcp_poll_shot_web(
        &mut self,
        ctx: &egui::Context,
        _save: Option<PathBuf>,
        requested: &mut bool,
        settled: &mut bool,
        asked: Instant,
        after: u64,
        readback: &mut Option<std::sync::mpsc::Receiver<Result<(u32, u32, Vec<u8>), String>>>,
    ) -> Option<ToolResult> {
        if !*requested {
            let new = self.mcp_new_view(after + 2);
            if !new && self.mcp.views.at.elapsed() > VIEW_WAIT {
                return Some(ToolResult::error(NOT_DRAWN));
            }
            let loading = self.mcp_client_loading();
            if !new || (loading && asked.elapsed() < VIEW_WAIT) {
                ctx.request_repaint();
                return None;
            }
            let ready = self.mcp_view_ready();
            if !ready && asked.elapsed() < Duration::from_secs(12) {
                ctx.request_repaint();
                return None;
            }
            *requested = true;
            *settled = ready && !loading;
            let rx = self.mcp_read_view(|r, rs| r.read_frame_async(rs));
            match rx {
                Some(rx) => {
                    *readback = Some(rx);
                    ctx.request_repaint();
                    return None;
                }
                None => {
                    return Some(ToolResult::error(
                        "No rendered 3D viewport frame yet (open a place so the 3D view is visible).",
                    ));
                }
            }
        }
        if let Some(rs) = self.game.render_state.as_ref() {
            let _ = rs.device.poll(egui_wgpu::wgpu::PollType::Poll);
        }
        let rx = readback.as_ref()?;
        match rx.try_recv() {
            Ok(Ok((w, h, rgba))) => {
                *readback = None;
                Some(shot_result(w, h, rgba, None, *settled))
            }
            Ok(Err(e)) => {
                *readback = None;
                Some(ToolResult::error(e))
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint();
                None
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                *readback = None;
                Some(ToolResult::error("GPU screenshot readback cancelled"))
            }
        }
    }
}

/// The view as an MCP image (scaled to at most 1600 wide on desktop, 1280 on web), saved too when asked.
fn shot_result(w: u32, h: u32, mut rgba: Vec<u8>, save: Option<&Path>, settled: bool) -> ToolResult {
    for px in rgba.chunks_exact_mut(4) {
        px[3] = 255;
    }
    let Some(img) = image::RgbaImage::from_raw(w, h, rgba) else {
        return ToolResult::error("The view's pixels didn't make an image");
    };
    #[allow(unused_mut)]
    let mut note = format!("{w}x{h}{}", if settled { "" } else { " (taken before everything had loaded)" });
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(p) = save {
        match img.save(p) {
            Ok(()) => note += &format!(", saved to {}", p.display()),
            Err(e) => return ToolResult::error(format!("{}: {e}", p.display())),
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = save;
    let max_w: u32 = if cfg!(target_arch = "wasm32") { 1280 } else { 1600 };
    let img = if w > max_w {
        image::imageops::resize(&img, max_w, (h as f32 * max_w as f32 / w as f32) as u32, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let mut png = std::io::Cursor::new(Vec::new());
    if let Err(e) = img.write_to(&mut png, image::ImageFormat::Png) {
        return ToolResult::error(format!("PNG: {e}"));
    }
    ToolResult {
        content: vec![json!({ "type": "image", "data": base64(png.get_ref()), "mimeType": "image/png" }), json!({ "type": "text", "text": note })],
        is_error: false,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn profile_diff(a: &J) -> R<ToolResult> {
    let before = path_arg(a, "before")?;
    let after = path_arg(a, "after")?;
    let top = num(a, "top").unwrap_or(25.0).clamp(1.0, 200.0) as usize;
    let ca = rustudio_core::profiler::export::open(&before).map_err(|e| format!("{}: {e}", before.display()))?;
    let cb = rustudio_core::profiler::export::open(&after).map_err(|e| format!("{}: {e}", after.display()))?;
    Ok(ToolResult::json(&rustudio_core::profiler::report::diff_json(&ca, &cb, top)))
}

#[cfg(not(target_arch = "wasm32"))]
fn collect_dir_files(dir: &Path, recursive: bool, out: &mut Vec<PathBuf>) -> R<()> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        if p.is_dir() {
            if recursive {
                collect_dir_files(&p, true, out)?;
            }
        } else if p.is_file() {
            out.push(p);
        }
    }
    Ok(())
}

/// Parses `dir` and/or `files` for `upload_assets` into `(upload_jobs, skipped_files)`.
#[cfg(not(target_arch = "wasm32"))]
fn collect_batch_upload_items(a: &J) -> R<(Vec<(crate::asset_manager::ImportItem, Option<u64>)>, Vec<String>)> {
    let has_dir = a.get("dir").is_some_and(|v| !v.is_null());
    let has_files = a.get("files").is_some_and(|v| !v.is_null());
    if !has_dir && !has_files {
        return Err("Provide \"dir\" and/or \"files\" to upload_assets".into());
    }
    let mut jobs = Vec::new();
    let mut skipped = Vec::new();
    if has_dir {
        let dir = path_arg(a, "dir")?;
        super::upload_source::check_dir(&dir)?;
        let recursive = flag(a, "recursive", false);
        let mut found = Vec::new();
        collect_dir_files(&dir, recursive, &mut found)?;
        for p in found {
            match crate::asset_manager::api::classify_import_file(&p) {
                Some(item) => jobs.push((item, None)),
                None => skipped.push(p.display().to_string()),
            }
        }
    }
    if has_files {
        let arr = a
            .get("files")
            .and_then(|v| v.as_array())
            .ok_or("\"files\" must be an array of file paths or objects")?;
        for entry in arr {
            let (file, display_name, description, asset_type, asset_id) = match entry {
                J::String(p) => (p.as_str(), None, None, None, None),
                J::Object(_) => {
                    let file = req(entry, "file")?;
                    let dn = s(entry, "display_name").map(str::trim).filter(|n| !n.is_empty()).map(str::to_string);
                    let desc = s(entry, "description").map(str::to_string);
                    let at = s(entry, "asset_type").map(str::to_string);
                    let aid = match entry.get("asset_id") {
                        None | Some(J::Null) => None,
                        Some(v) => Some(v.as_u64().filter(|&id| id > 0).ok_or("asset_id must be a positive integer")?),
                    };
                    (file, dn, desc, at, aid)
                }
                _ => return Err("Each entry in \"files\" must be a string path or an object with \"file\"".into()),
            };
            let mut item = super::upload_source::item(file)?;
            if let Some(name) = display_name {
                item.display_name = name;
            }
            if let Some(desc) = description {
                item.description = desc;
            }
            if let Some(at) = asset_type {
                let (t, k) = parse_asset_type(&at)?;
                item.asset_type = t;
                item.kind = k;
            }
            jobs.push((item, asset_id));
        }
    }
    Ok((jobs, skipped))
}

/// Maps an explicit `asset_type` override to the Roblox Assets API type and
/// Asset Manager kind.
#[cfg(not(target_arch = "wasm32"))]
fn parse_asset_type(s: &str) -> R<(&'static str, crate::asset_manager::AssetKind)> {
    use crate::asset_manager::AssetKind;
    match s {
        "Decal" | "Image" => Ok(("Decal", AssetKind::Image)),
        "Audio" => Ok(("Audio", AssetKind::Audio)),
        "Model" => Ok(("Model", AssetKind::Model)),
        "Animation" => Ok(("Animation", AssetKind::Animation)),
        other => Err(format!("Unsupported asset_type {other:?} (expected Decal, Image, Audio, Model, or Animation)")),
    }
}

/// Formats a line-numbered window of `src` without cloning the full script or
/// exceeding `max_bytes` (so reading gigantic or minified scripts on iOS never
/// spikes RAM). When truncated, appends a pagination hint with exact line info.
fn format_script_source_window(
    path: &str,
    src: &str,
    first_line: usize,
    last_line: Option<usize>,
    max_bytes: usize,
) -> String {
    use std::fmt::Write as _;

    let total_lines = src.lines().count();
    let first = first_line.max(1);
    let last = last_line.map_or(total_lines, |n| n.min(total_lines));
    let budget = max_bytes.max(512);
    let mut out = String::with_capacity(src.len().min(budget).saturating_add(256));
    let _ = writeln!(out, "-- {path} ({total_lines} lines)");

    let mut shown_lines = 0usize;
    let mut last_shown_line = 0usize;
    let mut truncated_next_line: Option<usize> = None;
    let mut truncated_single_line: Option<(usize, usize)> = None;

    for (i, line) in src.lines().enumerate() {
        let line_no = i + 1;
        if line_no < first {
            continue;
        }
        if line_no > last {
            break;
        }
        let prefix_len = if line_no >= 100_000 { 8 } else { 6 };
        let needed = prefix_len + line.len() + 1;
        let remaining = budget.saturating_sub(out.len());
        if needed <= remaining {
            let _ = writeln!(out, "{line_no:5}\t{line}");
            shown_lines += 1;
            last_shown_line = line_no;
        } else if shown_lines == 0 {
            // Single oversized line (e.g. minified Luau bundle / serialized data):
            // return a UTF-8-safe prefix rather than allocating megabytes.
            let slice_cap = remaining.saturating_sub(prefix_len + 24);
            let cut = line.floor_char_boundary(slice_cap);
            let _ = writeln!(out, "{line_no:5}\t{}… [line truncated]", &line[..cut]);
            truncated_single_line = Some((line_no, line.len()));
            break;
        } else {
            truncated_next_line = Some(line_no);
            break;
        }
    }

    if let Some((line_no, line_len)) = truncated_single_line {
        let _ = writeln!(
            out,
            "-- [Truncated line {line_no} of {total_lines} ({line_len} bytes; limit {budget} bytes). Use script_grep to search within this script.]"
        );
    } else if let Some(next_line) = truncated_next_line {
        let _ = writeln!(
            out,
            "-- [Truncated at line {last_shown_line} of {total_lines} ({} bytes total; limit {budget} bytes). Pass should_read_entire_file=false with start_line_one_indexed={next_line} to read further lines, or use script_grep.]",
            src.len()
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(super::base64(b""), "");
        assert_eq!(super::base64(b"f"), "Zg==");
        assert_eq!(super::base64(b"fo"), "Zm8=");
        assert_eq!(super::base64(b"foo"), "Zm9v");
        assert_eq!(super::base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn parse_asset_type_maps_known_types_and_rejects_unknown() {
        use crate::asset_manager::AssetKind;
        assert_eq!(super::parse_asset_type("Decal").unwrap(), ("Decal", AssetKind::Image));
        assert_eq!(super::parse_asset_type("Image").unwrap(), ("Decal", AssetKind::Image));
        assert_eq!(super::parse_asset_type("Audio").unwrap(), ("Audio", AssetKind::Audio));
        assert_eq!(super::parse_asset_type("Model").unwrap(), ("Model", AssetKind::Model));
        assert_eq!(super::parse_asset_type("Animation").unwrap(), ("Animation", AssetKind::Animation));
        assert!(super::parse_asset_type("Place").is_err());
    }

    #[test]
    fn profile_diff_compares_saved_rsprof_captures() {
        let dir = std::env::temp_dir().join(format!("rustudio-mcp-prof-diff-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let a_path = dir.join("a.rsprof");
        let b_path = dir.join("b.rsprof");
        let cap = rustudio_core::profiler::Capture::new();
        rustudio_core::profiler::export::save(&cap, &a_path).unwrap();
        rustudio_core::profiler::export::save(&cap, &b_path).unwrap();

        let res = super::profile_diff(&json!({
            "before": a_path.display().to_string(),
            "after": b_path.display().to_string(),
            "top": 5
        }))
        .unwrap();
        assert!(!res.is_error);
        let text = res.summary();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["schema"].as_str(), Some("rustudio-profile-diff/1"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn profile_guard_restores_profiler_on_drop() {
        let prev_cfg = rustudio_core::profiler::config();
        let was_enabled = rustudio_core::profiler::is_enabled();
        let was_paused = rustudio_core::profiler::status().paused;
        let prev_live = rustudio_engine::script_profiler::live();
        let prev_rec = rustudio_engine::script_profiler::recording();
        let prev_exact = rustudio_engine::script_profiler::exact();
        let prev_hz = rustudio_engine::script_profiler::sample_hz();

        rustudio_core::profiler::enable();
        rustudio_engine::script_profiler::set_sample_hz(500);
        rustudio_engine::script_profiler::start_recording(true);
        {
            let _guard = super::ProfileGuard::new(
                prev_cfg.clone(),
                was_paused,
                true,
                prev_live,
                prev_rec,
                prev_exact,
                prev_hz,
            );
            assert!(rustudio_core::profiler::is_enabled());
            assert!(rustudio_engine::script_profiler::recording());
        }
        assert_eq!(rustudio_core::profiler::is_enabled(), was_enabled);
        assert_eq!(rustudio_engine::script_profiler::recording(), prev_rec);
        assert_eq!(rustudio_engine::script_profiler::live(), prev_live);
        assert_eq!(rustudio_engine::script_profiler::exact(), prev_exact);
        assert_eq!(rustudio_engine::script_profiler::sample_hz(), prev_hz);
    }

    #[test]
    fn collect_batch_upload_items_scans_dir_and_parses_file_objects() {
        let dir = std::env::temp_dir().join(format!("rustudio-mcp-batch-{}", std::process::id()));
        let sub = dir.join("nested");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&sub).unwrap();
        let a_png = dir.join("a.png");
        let b_txt = dir.join("notes.txt");
        let c_glb = sub.join("c.glb");
        std::fs::write(&a_png, b"png").unwrap();
        std::fs::write(&b_txt, b"ignore").unwrap();
        std::fs::write(&c_glb, b"glb").unwrap();

        // Non-recursive scan skips notes.txt and nested/c.glb
        let (jobs, skipped) = super::collect_batch_upload_items(&json!({
            "dir": dir.display().to_string(),
        }))
        .unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].0.display_name, "a");
        assert_eq!(skipped.len(), 1);

        // Recursive scan picks up nested/c.glb too
        let (jobs, skipped) = super::collect_batch_upload_items(&json!({
            "dir": dir.display().to_string(),
            "recursive": true,
        }))
        .unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!(skipped.len(), 1);

        // Explicit files array with object overrides
        let (jobs, _) = super::collect_batch_upload_items(&json!({
            "files": [
                a_png.display().to_string(),
                { "file": c_glb.display().to_string(), "display_name": "HeroMesh", "asset_id": 42 }
            ]
        }))
        .unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[1].0.display_name, "HeroMesh");
        assert_eq!(jobs[1].1, Some(42));

        assert!(super::collect_batch_upload_items(&json!({})).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn uploads_take_data_uris_beside_paths() {
        let (jobs, _) = super::collect_batch_upload_items(&json!({ "files": [
            "data:image/png;base64,iVBORw0KGgo=",
            { "file": "data:audio/ogg;base64,T2dnUw==", "display_name": "Bell" },
            { "file": "https://example.com/gem.png", "display_name": "Gem" },
        ] }))
        .unwrap();
        assert_eq!(jobs.len(), 3);
        assert_eq!(jobs[0].0.bytes.as_deref().map(<[u8]>::len), Some(8));
        assert_eq!((jobs[1].0.display_name.as_str(), jobs[1].0.asset_type), ("Bell", "Audio"));
        assert_eq!((jobs[2].0.display_name.as_str(), &jobs[2].0.bytes), ("Gem", &None));
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, crate::app::Harness::test_empty(), false);
        let mut error = |file: &str| match app.ed.mcp_call(&ctx, "upload_asset", &json!({ "file": file })) {
            super::Step::Done(r) if r.is_error => r.summary(),
            _ => panic!("{file}: expected a refusal"),
        };
        let missing = std::env::temp_dir().join("rustudio-nowhere-missing-gem.png");
        let e = error(&missing.to_string_lossy());
        assert!(e.contains("on the device rustudio runs on"), "{e}");
        // Read, and stopped only by the missing account.
        let e = error("data:image/png;base64,iVBORw0KGgo=");
        assert!(e.contains("Not signed in"), "{e}");
    }

    /// `play` answers with the client in front, not with the server Play
    /// shows for the moment before the player joins.
    #[test]
    fn play_answers_once_the_client_is_in_view() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, crate::app::Harness::test_empty(), false);
        app.ed.game.fixed_dt = Some(1.0 / 60.0);
        for (mode, view) in [("play", "client"), ("run", "server")] {
            let super::Step::Wait(mut op, _) = app.ed.mcp_call(&ctx, "play", &json!({ "mode": mode })) else { panic!("expected a wait") };
            let r = (0..120)
                .find_map(|_| {
                    let r = app.ed.mcp_poll(&mut op, &ctx);
                    if r.is_none() {
                        app.ed.play_tick(&ctx, 1.0 / 60.0);
                    }
                    r
                })
                .expect("play answered");
            let st: serde_json::Value = serde_json::from_str(r.content[0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(st["view"], view, "{st}");
            assert_eq!(st["datamodel"], format!("{mode} ({view} shown)"));
            app.ed.stop_play();
        }
    }

    #[test]
    fn mcp_get_bytecode_inline_filter_and_error() {
        let ctx = egui::Context::default();
        let app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        let src = "--!native\nlocal function add(a: number, b: number): number\n    return a + b\nend\nreturn add(2, 3)\n";
        let res = app
            .ed
            .mcp_get_bytecode(&json!({
                "source": src,
                "mode": "bytecode",
                "opt_level": 2,
                "function": "add",
            }))
            .expect("ok");
        assert!(!res.is_error);
        let body: serde_json::Value =
            serde_json::from_str(res.content[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["ok"], true);
        assert!(body["stats"]["instructions"].as_u64().unwrap() > 0);
        assert!(body["output"].as_str().unwrap().contains("Function 0 (add):"));

        // Syntax error returns structured ok: false with line number
        let err_res = app
            .ed
            .mcp_get_bytecode(&json!({ "source": "local x = 1\nlocal y = )\n" }))
            .expect("structured err");
        let err_body: serde_json::Value =
            serde_json::from_str(err_res.content[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(err_body["ok"], false);
        assert_eq!(err_body["error"]["line"], 2);
    }

    #[test]
    fn format_script_source_window_bounds_large_and_minified_scripts() {
        // Normal small script is returned intact with standard header.
        let small = "local a = 1\nlocal b = 2\n";
        let out = super::format_script_source_window("ServerScriptService.Main", small, 1, None, 4096);
        assert!(out.starts_with("-- ServerScriptService.Main (2 lines)\n"));
        assert!(out.contains("    1\tlocal a = 1\n"));
        assert!(out.contains("    2\tlocal b = 2\n"));
        assert!(!out.contains("Truncated"));

        // Large multi-line script stops cleanly at budget and reports next line.
        let big = (1..=500).map(|i| format!("local v{i} = \"{}\"\n", "x".repeat(40))).collect::<String>();
        let capped = super::format_script_source_window("ReplicatedStorage.Big", &big, 1, None, 2048);
        assert!(capped.len() < 2600, "output must stay bounded, got {} bytes", capped.len());
        assert!(capped.contains("Truncated at line"));
        assert!(capped.contains("start_line_one_indexed="));

        // Single huge minified UTF-8 line truncates cleanly on a char boundary.
        let minified = format!("local s = \"{}\"", "😀".repeat(2000));
        let min_out = super::format_script_source_window("ReplicatedStorage.Min", &minified, 1, None, 1024);
        assert!(min_out.len() < 1500, "minified output must stay bounded, got {} bytes", min_out.len());
        assert!(min_out.contains("[line truncated]"));
        assert!(min_out.contains("Truncated line 1 of 1"));
    }

    #[test]
    fn frame_shot_rejects_relative_path_and_frames_point() {
        use crate::mcp::{Op, Step};
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        let before = app.ed.game.cam.pos;
        match app.ed.mcp_call(&ctx, "frame_shot", &json!({ "point": [10, 5, -20], "path": "relative.png" })) {
            Step::Done(r) => {
                assert!(r.is_error, "relative path must fail");
                assert!(r.content[0]["text"].as_str().unwrap_or("").contains("absolute path"));
            }
            Step::Wait(..) => panic!("relative path should not queue a shot"),
        }
        assert_eq!(app.ed.game.cam.pos, before, "camera must not move on invalid path");

        match app.ed.mcp_call(&ctx, "frame_shot", &json!({ "point": [10, 5, -20], "radius": 6 })) {
            Step::Wait(Op::Shot { .. }, _) => {}
            Step::Done(r) => panic!("expected Wait(Op::Shot), got Done: {r:?}"),
            Step::Wait(..) => panic!("expected Wait(Op::Shot)"),
        }
        assert_eq!(app.ed.game.cam.focus, glam::Vec3::new(10.0, 5.0, -20.0));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn shot_path_refuses_overwrite_by_default() {
        use crate::mcp::{Op, Step};
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        let dir = std::env::temp_dir().join(format!("rustudio-shot-path-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("0000.png"), b"existing").unwrap();

        let poses = json!([{ "position": [0, 10, 20], "look_at": [0, 0, 0] }]);
        let err = app.ed.mcp_shot_path(&json!({ "poses": poses, "dir": dir.to_string_lossy() })).err().expect("should refuse overwrite");
        assert!(err.contains("already exists"), "{err}");

        let ok = app.ed.mcp_shot_path(&json!({ "poses": poses, "dir": dir.to_string_lossy(), "overwrite": true }));
        assert!(matches!(ok, Ok(Step::Wait(Op::ShotPath { .. }, _))), "expected ShotPath with overwrite=true");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A window with one Play client, whose tab covers the server's.
    fn client_in_front(ctx: &egui::Context) -> crate::app::RustudioApp {
        let mut app = crate::app::RustudioApp::new_in(ctx, None, None, None, crate::app::Harness::test_empty(), false);
        app.ed.game.fixed_dt = Some(1.0 / 60.0);
        app.ed.start_play_multi(1);
        let s = app.ed.game.play.as_mut().expect("play session");
        s.multi_window = true;
        s.client_windows = vec![rustudio_player::play::ClientWindowState::new(7, "Player1".into())];
        s.focused_client = Some(0);
        app
    }

    #[test]
    fn the_view_in_front_is_the_clients_or_the_servers() {
        let ctx = egui::Context::default();
        let mut app = client_in_front(&ctx);
        let ed = &mut app.ed;
        let front = |ed: &crate::app::Editor| ed.mcp_front_client().map(|c| c.client_id);
        assert_eq!(front(ed), Some(7));
        assert!(ed.mcp_client_camera_note().is_some());
        // The window lost the focus: the client is still what shows...
        ed.game.play.as_mut().unwrap().focused_client = None;
        ed.ui.play_client_main_drawn = vec![0];
        ed.ui.play_server_drawn = false;
        assert_eq!(front(ed), Some(7));
        // ... unless the server's view is beside it.
        ed.ui.play_server_drawn = true;
        assert_eq!(front(ed), None);
        assert!(ed.mcp_client_camera_note().is_none());
        // One view for all (phones): it is the main one.
        let s = ed.game.play.as_mut().unwrap();
        (s.multi_window, s.focused_client) = (false, Some(0));
        assert_eq!(front(ed), None);
        ed.stop_play();
        assert_eq!(front(ed), None);
    }

    #[test]
    fn a_client_that_is_not_painted_has_no_new_view() {
        let ctx = egui::Context::default();
        let mut app = client_in_front(&ctx);
        let ed = &mut app.ed;
        let after = ed.mcp_views_asked();
        // The server's frames go on behind it.
        for _ in 0..5 {
            ed.game.frame_no += 1;
            ed.hud.viewport_drawn = true;
            assert!(!ed.mcp_new_view(after + 1));
        }
        ed.game.frame_no += 1;
        ed.game.play.as_mut().unwrap().client_windows[0].painted_frames += 1;
        assert!(ed.mcp_new_view(after + 1));
        ed.stop_play();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_hidden_window_gives_an_error_not_an_old_picture() {
        use crate::mcp::Step;
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, crate::app::Harness::test_empty(), false);
        let ed = &mut app.ed;
        let dir = std::env::temp_dir().join(format!("rustudio-hidden-shot-test-{}", std::process::id()));
        let path = json!({ "poses": [{ "position": [0, 10, 20], "look_at": [0, 0, 0] }], "dir": dir.to_string_lossy() });
        for (tool, args) in [("screenshot", json!({})), ("frame_shot", json!({ "point": [0, 0, 0] })), ("shot_path", path)] {
            // As a drawn frame, then as `hidden_tick`, leave them.
            ed.game.frame_no += 1;
            ed.hud.viewport_drawn = true;
            let Step::Wait(mut op, _) = ed.mcp_call(&ctx, tool, &args) else { panic!("{tool} should wait") };
            ed.hud.viewport_drawn = false;
            for _ in 0..5 {
                ed.game.frame_no += 1;
                assert!(ed.mcp_poll(&mut op, &ctx).is_none(), "{tool}");
            }
            ed.mcp.views.at = super::Instant::now() - super::VIEW_WAIT - super::Duration::from_secs(1);
            let r = ed.mcp_poll(&mut op, &ctx).expect("an answer");
            assert!(r.is_error && r.content[0]["text"].as_str().unwrap().contains("isn't being drawn"), "{tool}: {:?}", r.content);
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "no picture saved");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
