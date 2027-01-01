//! Blender bridge: lets an AI client that is connected to this rustudio MCP
//! endpoint drive a Blender running somewhere else (a PC, a server), watch
//! it, and bring what it makes into the open place.
//!
//! One endpoint URL, any transport. The Blender add-on
//! (`blender_addon/zenstudio_bridge.py`) is just another MCP client of the
//! same URL. It long-polls `blender_bridge_poll` for commands and answers
//! with `blender_bridge_result` / `_chunk` / `_frame`. So it works the same
//! on the desktop loopback server and through the mobile relay, with no
//! extra port. Everything here is polled from the UI thread's MCP tick and
//! never blocks it.
//!
//! The whole thing sits behind the `blender` tool group, which is off until
//! the person turns it on, so an AI only touches Blender when told to.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value as J};

use super::blender_view::{Scene, TexCache};
use super::server::ToolResult;

/// How long one `blender_bridge_poll` waits for a command.
const POLL_WAIT: Duration = Duration::from_secs(20);
/// The add-on counts as connected if it polled this recently.
const ALIVE: Duration = Duration::from_secs(45);
/// Studs per Blender unit when the caller gives no size or scale.
const DEFAULT_SCALE: f64 = 1.0;

pub const NOT_CONNECTED: &str = "Blender isn't connected. On the computer that runs Blender, install blender_addon/zenstudio_bridge.py (Edit > Preferences > Add-ons > Install), paste this rustudio MCP endpoint URL and token into its panel (3D View > sidebar > ZenStudio) and press Connect.";

struct Cmd {
    id: u64,
    op: String,
    args: J,
}

struct Frame {
    b64: String,
    seq: u64,
    width: u32,
    height: u32,
    label: String,
    at: Instant,
}

/// The newest complete scene the add-on pushed.
struct SceneSlot {
    seq: u64,
    scene: Arc<Scene>,
    label: String,
    at: Instant,
}

/// A scene push still arriving in pieces.
struct SceneAsm {
    sid: u64,
    parts: Vec<Option<String>>,
    label: String,
}

/// What a command nobody waits for (the viewer's own) does with its answer.
#[derive(Clone, Copy)]
enum Quiet {
    Scene,
    Shot,
}

#[derive(Default)]
struct Hub {
    scene: Option<SceneSlot>,
    scene_seq: u64,
    texcache: TexCache,
    asm: Option<SceneAsm>,
    quiet: HashMap<u64, Quiet>,
    next: u64,
    cmds: VecDeque<Cmd>,
    results: HashMap<u64, Result<J, String>>,
    files: HashMap<u64, Vec<u8>>,
    paths: HashMap<u64, PathBuf>,
    last_poll: Option<Instant>,
    info: J,
    frame: Option<Frame>,
    frame_seq: u64,
}

impl Hub {
    fn alive(&self) -> bool {
        self.last_poll.is_some_and(|t| t.elapsed() < ALIVE)
    }
}

fn hub() -> std::sync::MutexGuard<'static, Hub> {
    static H: OnceLock<Mutex<Hub>> = OnceLock::new();
    H.get_or_init(|| Mutex::new(Hub::default())).lock().unwrap_or_else(|e| e.into_inner())
}

/// What the add-on is waiting on, polled each tick by the editor.
pub struct Wait {
    id: u64,
    kind: Kind,
    until: Instant,
    args: J,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The add-on's long poll.
    Poll,
    /// Python, scene info, an export: the result is returned as is.
    Plain,
    /// A viewport capture: returned as an image.
    View,
    /// Export, then upload and place in the open place.
    Import,
}

pub enum Start {
    Now(ToolResult),
    Wait(Wait, Duration),
}

pub enum Poll {
    Pending,
    Done(ToolResult),
    /// The export is on this device: upload it and make the MeshPart
    /// (arguments for `blender_place_mesh`).
    Place(J),
}

fn s<'a>(a: &'a J, k: &str) -> Option<&'a str> {
    a.get(k).and_then(|v| v.as_str())
}

pub fn is_blender_tool(name: &str) -> bool {
    name.starts_with("blender_") && name != "blender_place_mesh"
}

fn enqueue(op: &str, args: J) -> Result<u64, String> {
    let mut h = hub();
    if !h.alive() {
        return Err(NOT_CONNECTED.into());
    }
    h.next += 1;
    let id = h.next;
    h.cmds.push_back(Cmd { id, op: op.into(), args });
    Ok(id)
}

fn wait_for(op: &str, args: J, kind: Kind, secs: u64, extra: u64) -> Result<Start, String> {
    let id = enqueue(op, args.clone())?;
    Ok(Start::Wait(Wait { id, kind, until: Instant::now() + Duration::from_secs(secs), args }, Duration::from_secs(secs + extra)))
}

/// Starts a `blender_*` tool.
pub fn start(tool: &str, a: &J) -> Result<Start, String> {
    match tool {
        "blender_bridge_poll" => {
            let mut h = hub();
            h.last_poll = Some(Instant::now());
            if let Some(info) = a.get("info").filter(|i| i.is_object()) {
                h.info = info.clone();
            }
            Ok(Start::Wait(Wait { id: 0, kind: Kind::Poll, until: Instant::now() + POLL_WAIT, args: J::Null }, POLL_WAIT + Duration::from_secs(10)))
        }
        "blender_bridge_scene" => {
            store_scene_part(a)?;
            Ok(Start::Now(ToolResult::text("ok")))
        }
        "blender_bridge_result" => {
            let id = a.get("id").and_then(|v| v.as_u64()).ok_or("id: a command id")?;
            let quiet = hub().quiet.remove(&id);
            if let Some(kind) = quiet {
                // The viewer asked, nobody waits: a shot becomes the picture, a scene push has
                // already arrived through blender_bridge_scene.
                if let (Quiet::Shot, true, Some(data)) = (kind, a.get("ok").and_then(|v| v.as_bool()).unwrap_or(false), a.get("result").and_then(|r| s(r, "data"))) {
                    store_frame(data.to_string(), a.get("result").unwrap_or(&J::Null));
                }
                return Ok(Start::Now(ToolResult::text("ok")));
            }
            let r = if a.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
                Ok(a.get("result").cloned().unwrap_or(J::Null))
            } else {
                Err(s(a, "error").unwrap_or("Blender reported an error").to_string())
            };
            hub().results.insert(id, r);
            Ok(Start::Now(ToolResult::text("ok")))
        }
        "blender_bridge_chunk" => {
            let id = a.get("id").and_then(|v| v.as_u64()).ok_or("id: a command id")?;
            let bytes = b64_decode(s(a, "data").unwrap_or("")).ok_or("data isn't base64")?;
            let last = a.get("last").and_then(|v| v.as_bool()).unwrap_or(false);
            let name = safe_name(s(a, "name").unwrap_or("blender_export.glb"));
            let mut h = hub();
            let buf = h.files.entry(id).or_default();
            if buf.len() + bytes.len() > MAX_FILE {
                h.files.remove(&id);
                return Err(format!("The export is over {} MB", MAX_FILE >> 20));
            }
            buf.extend_from_slice(&bytes);
            if last {
                let data = h.files.remove(&id).unwrap_or_default();
                let dir = export_dir();
                std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                let path = dir.join(format!("{id}-{name}"));
                std::fs::write(&path, data).map_err(|e| format!("{}: {e}", path.display()))?;
                h.paths.insert(id, path);
            }
            Ok(Start::Now(ToolResult::text("ok")))
        }
        "blender_bridge_frame" => {
            let b64 = s(a, "data").ok_or("data: a base64 JPEG")?.to_string();
            store_frame(b64, a);
            Ok(Start::Now(ToolResult::text("ok")))
        }
        "blender_status" => Ok(Start::Now(ToolResult::json(&status()))),
        "blender_execute" => {
            let code = s(a, "code").filter(|c| !c.trim().is_empty()).ok_or("code: Python to run in Blender")?;
            wait_for("exec", json!({ "code": code }), Kind::Plain, 120, 5)
        }
        "blender_scene" => wait_for("scene", json!({}), Kind::Plain, 30, 5),
        "blender_view" => wait_for("capture", a.clone(), Kind::View, 60, 5),
        "blender_export" => wait_for("export_glb", a.clone(), Kind::Plain, 180, 5),
        "blender_import" => wait_for("export_glb", a.clone(), Kind::Import, 180, 240),
        _ => Err(format!("Unknown tool {tool}")),
    }
}

impl Wait {
    pub fn poll(&mut self) -> Poll {
        let mut h = hub();
        if self.kind == Kind::Poll {
            if let Some(c) = h.cmds.pop_front() {
                return Poll::Done(ToolResult::json(&json!({ "cmd": { "id": c.id, "op": c.op, "args": c.args } })));
            }
            if Instant::now() >= self.until {
                return Poll::Done(ToolResult::json(&json!({ "cmd": null })));
            }
            return Poll::Pending;
        }
        let Some(r) = h.results.remove(&self.id) else {
            if !h.alive() {
                let id = self.id;
                h.cmds.retain(|c| c.id != id);
                return Poll::Done(ToolResult::error("Blender disconnected before it answered"));
            }
            return Poll::Pending;
        };
        let mut j = match r {
            Ok(j) => j,
            Err(e) => return Poll::Done(ToolResult::error(e)),
        };
        if let Some(p) = h.paths.remove(&self.id) {
            j["file"] = json!(p.display().to_string());
        }
        drop(h);
        match self.kind {
            Kind::View => Poll::Done(view_result(&j)),
            Kind::Import => match j.get("file").and_then(|f| f.as_str()) {
                Some(file) => Poll::Place(place_args(&self.args, &j, file)),
                None => Poll::Done(ToolResult::error("Blender exported nothing (no file arrived). Check that the objects exist and are meshes.")),
            },
            _ => Poll::Done(ToolResult::json(&j)),
        }
    }
}

fn view_result(j: &J) -> ToolResult {
    let Some(data) = s(j, "data") else { return ToolResult::error("Blender sent no image") };
    store_frame(data.to_string(), j);
    let note = format!(
        "Blender viewport {}x{}{}",
        j.get("width").and_then(|v| v.as_u64()).unwrap_or(0),
        j.get("height").and_then(|v| v.as_u64()).unwrap_or(0),
        s(j, "label").map(|l| format!(" ({l})")).unwrap_or_default()
    );
    ToolResult { content: vec![json!({ "type": "image", "data": data, "mimeType": "image/jpeg" }), json!({ "type": "text", "text": note })], is_error: false }
}

/// Arguments for `blender_place_mesh` from the import call and the export.
fn place_args(call: &J, export: &J, file: &str) -> J {
    let scale = call.get("scale").and_then(|v| v.as_f64()).filter(|v| *v > 0.0).unwrap_or(DEFAULT_SCALE);
    let size = call.get("size").filter(|v| v.is_array()).cloned().or_else(|| {
        let b = export.get("size")?.as_array()?;
        let v: Vec<f64> = b.iter().filter_map(|x| x.as_f64()).collect();
        (v.len() == 3).then(|| json!([v[0] * scale, v[1] * scale, v[2] * scale]))
    });
    let mut out = json!({
        "file": file,
        "name": s(call, "name").or_else(|| s(export, "name")).unwrap_or("BlenderMesh"),
    });
    for k in ["position", "parent"] {
        if let Some(v) = call.get(k) {
            out[k] = v.clone();
        }
    }
    if let Some(size) = size {
        out["size"] = size;
    }
    out
}

fn status() -> J {
    let h = hub();
    let alive = h.alive();
    json!({
        "connected": alive,
        "blender": if alive { h.info.clone() } else { J::Null },
        "last_poll_secs_ago": h.last_poll.map(|t| t.elapsed().as_secs()),
        "pending_commands": h.cmds.len(),
        "viewport_frame_age_secs": h.frame.as_ref().map(|f| f.at.elapsed().as_secs()),
        "help": if alive { J::Null } else { json!(NOT_CONNECTED) },
    })
}

fn store_frame(b64: String, a: &J) {
    let mut h = hub();
    h.frame_seq += 1;
    let seq = h.frame_seq;
    h.frame = Some(Frame {
        b64,
        seq,
        width: a.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
        height: a.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
        label: s(a, "label").unwrap_or("").to_string(),
        at: Instant::now(),
    });
}

/// What the MCP panel's Blender view draws: the latest frame if it is newer
/// than `seen`: (seq, JPEG bytes, label).
pub fn frame_since(seen: u64) -> Option<(u64, Vec<u8>, String)> {
    let h = hub();
    let f = h.frame.as_ref().filter(|f| f.seq != seen)?;
    Some((f.seq, b64_decode(&f.b64)?, f.label.clone()))
}

const MAX_PART: usize = 1 << 20;

/// One piece of a scene push; the last piece to arrive decodes the whole.
fn store_scene_part(a: &J) -> Result<(), String> {
    let num = |k: &str| a.get(k).and_then(|v| v.as_u64()).ok_or(format!("{k}: a number"));
    let (sid, part, parts) = (num("sid")?, num("part")? as usize, num("parts")? as usize);
    let data = s(a, "data").ok_or("data: base64")?;
    if parts == 0 || parts > 256 || part >= parts || data.len() > MAX_PART {
        return Err("bad scene part".into());
    }
    let mut h = hub();
    if h.asm.as_ref().is_none_or(|m| m.sid != sid || m.parts.len() != parts) {
        h.asm = Some(SceneAsm { sid, parts: vec![None; parts], label: String::new() });
    }
    let asm = h.asm.as_mut().expect("just set");
    asm.parts[part] = Some(data.to_string());
    if let Some(l) = s(a, "label") {
        asm.label = l.to_string();
    }
    if !asm.parts.iter().all(|p| p.is_some()) {
        return Ok(());
    }
    let asm = h.asm.take().expect("complete");
    drop(h);
    let b64: String = asm.parts.into_iter().flatten().collect();
    let raw = b64_decode(&b64).ok_or("the scene isn't base64")?;
    let mut cache = std::mem::take(&mut hub().texcache);
    let decoded = Scene::decode_with(&raw, &mut cache);
    let mut h = hub();
    h.texcache = cache;
    let scene = decoded?;
    let missing = scene.missing_tex;
    h.scene_seq += 1;
    let seq = h.scene_seq;
    h.scene = Some(SceneSlot { seq, scene: Arc::new(scene), label: asm.label, at: Instant::now() });
    drop(h);
    if missing {
        // The add-on sent some images by id only (we restarted or missed a push): ask for them all.
        if let Ok(id) = enqueue("scene_mesh", json!({ "full": true })) {
            hub().quiet.insert(id, Quiet::Scene);
        }
    }
    Ok(())
}

/// The viewer's geometry: the newest scene if it is newer than `seen`.
pub fn scene_since(seen: u64) -> Option<(u64, Arc<Scene>, String)> {
    let h = hub();
    let f = h.scene.as_ref().filter(|f| f.seq != seen)?;
    Some((f.seq, f.scene.clone(), f.label.clone()))
}

/// Seconds since the last scene push, if any.
pub fn scene_age_secs() -> Option<u64> {
    hub().scene.as_ref().map(|f| f.at.elapsed().as_secs())
}

/// Asks the add-on for fresh geometry now (the viewer's Refresh).
pub fn request_scene() -> Result<(), String> {
    let id = enqueue("scene_mesh", json!({}))?;
    hub().quiet.insert(id, Quiet::Scene);
    Ok(())
}

/// Asks Blender for its own render of the current view, `width` pixels wide; it arrives as the
/// panel's picture (`frame_since`).
pub fn request_shot(width: u32) -> Result<(), String> {
    let id = enqueue("capture", json!({ "width": width, "view": "current", "shading": "material" }))?;
    hub().quiet.insert(id, Quiet::Shot);
    Ok(())
}

/// One line for the panel: connected or not, and what Blender it is.
pub fn panel_line() -> (bool, String) {
    let h = hub();
    if !h.alive() {
        return (false, "Blender not connected".into());
    }
    let ver = s(&h.info, "version").unwrap_or("?");
    let file = s(&h.info, "file").filter(|f| !f.is_empty()).unwrap_or("unsaved scene");
    (true, format!("Blender {ver}: {file}"))
}

pub fn frame_size() -> Option<(u32, u32)> {
    hub().frame.as_ref().map(|f| (f.width, f.height))
}

const MAX_FILE: usize = 256 << 20;

pub fn export_dir() -> PathBuf {
    rustudio_core::assets::cache_dir().join("blender")
}

fn safe_name(n: &str) -> String {
    let base = n.rsplit(['/', '\\']).next().unwrap_or(n);
    let s: String = base.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
    let s = s.trim_start_matches('.').to_string();
    if s.is_empty() {
        "blender_export.glb".into()
    } else {
        s
    }
}

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hub is one per process: tests take turns and start from an empty one.
    fn reset() -> std::sync::MutexGuard<'static, ()> {
        static TURN: Mutex<()> = Mutex::new(());
        let g = TURN.lock().unwrap_or_else(|e| e.into_inner());
        *hub() = Hub::default();
        g
    }

    #[test]
    fn decodes_base64() {
        assert_eq!(b64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(b64_decode("aGVsbG8gd29ybGQ").unwrap(), b"hello world");
        assert!(b64_decode("a$b").is_none());
    }

    #[test]
    fn file_names_cannot_escape() {
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name("my model (1).glb"), "my_model__1_.glb");
        assert_eq!(safe_name(".."), "blender_export.glb");
    }

    #[test]
    fn tools_need_the_addon_first() {
        let _turn = reset();
        let Err(e) = start("blender_execute", &json!({ "code": "print(1)" })) else { panic!("should fail") };
        assert!(e.contains("isn't connected"));
    }

    #[test]
    fn command_round_trip() {
        let _turn = reset();
        let mut poll = match start("blender_bridge_poll", &json!({ "info": { "version": "4.2" } })).unwrap() {
            Start::Wait(w, _) => w,
            _ => panic!(),
        };
        assert!(matches!(poll.poll(), Poll::Pending));
        let mut call = match start("blender_execute", &json!({ "code": "x=1" })).unwrap() {
            Start::Wait(w, _) => w,
            _ => panic!(),
        };
        let Poll::Done(r) = poll.poll() else { panic!("poll should deliver the command") };
        let v: J = serde_json::from_str(&r.summary()).unwrap();
        assert_eq!(v["cmd"]["op"], "exec");
        let id = v["cmd"]["id"].as_u64().unwrap();
        assert!(matches!(call.poll(), Poll::Pending));
        start("blender_bridge_result", &json!({ "id": id, "ok": true, "result": { "stdout": "hi" } })).unwrap();
        let Poll::Done(r) = call.poll() else { panic!() };
        assert!(!r.is_error && r.summary().contains("hi"));
    }

    #[test]
    fn import_waits_for_the_file_then_places() {
        let _turn = reset();
        start("blender_bridge_poll", &json!({})).unwrap();
        let Start::Wait(mut w, _) = start("blender_import", &json!({ "name": "Rock", "scale": 2.0 })).unwrap() else { panic!() };
        let id = w.id;
        std::env::set_var("RUSTUDIO_CACHE_DIR", std::env::temp_dir().join("zs-test"));
        start("blender_bridge_chunk", &json!({ "id": id, "name": "rock.glb", "data": "Z2xURg==", "last": true })).unwrap();
        start("blender_bridge_result", &json!({ "id": id, "ok": true, "result": { "size": [1.0, 2.0, 3.0] } })).unwrap();
        let Poll::Place(p) = w.poll() else { panic!("expected a place step") };
        assert_eq!(p["name"], "Rock");
        assert_eq!(p["size"], json!([2.0, 4.0, 6.0]));
        assert!(std::fs::read(p["file"].as_str().unwrap()).unwrap().starts_with(b"glTF"));
    }

    fn cube_b64() -> String {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let raw = include_bytes!("testdata/cube.zsm");
        let mut out = String::new();
        for c in raw.chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                if i <= c.len() {
                    out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
                }
            }
        }
        out
    }

    #[test]
    fn a_scene_arrives_in_pieces_and_reaches_the_viewer_once() {
        let _turn = reset();
        let b = cube_b64();
        let (x, y) = b.split_at(b.len() / 2);
        // out of order, and an older push that never finishes is dropped
        start("blender_bridge_scene", &json!({ "sid": 1, "part": 0, "parts": 2, "data": "AAAA" })).unwrap();
        start("blender_bridge_scene", &json!({ "sid": 2, "part": 1, "parts": 2, "data": y, "label": "12 triangles" })).unwrap();
        assert!(scene_since(0).is_none());
        start("blender_bridge_scene", &json!({ "sid": 2, "part": 0, "parts": 2, "data": x })).unwrap();
        let (seq, scene, label) = scene_since(0).expect("complete");
        assert_eq!((scene.tris(), label.as_str()), (12, "12 triangles"));
        assert!(scene_since(seq).is_none());
        assert!(start("blender_bridge_scene", &json!({ "sid": 3, "part": 5, "parts": 2, "data": "A" })).is_err());
    }

    #[test]
    fn the_viewers_own_commands_leave_no_trace() {
        let _turn = reset();
        assert!(request_scene().is_err(), "not connected yet");
        start("blender_bridge_poll", &json!({})).unwrap();
        request_scene().unwrap();
        request_shot(1920).unwrap();
        let Start::Wait(mut poll, _) = start("blender_bridge_poll", &json!({})).unwrap() else { panic!() };
        let Poll::Done(r) = poll.poll() else { panic!() };
        let v: J = serde_json::from_str(&r.summary()).unwrap();
        assert_eq!(v["cmd"]["op"], "scene_mesh");
        let Start::Wait(mut poll, _) = start("blender_bridge_poll", &json!({})).unwrap() else { panic!() };
        let Poll::Done(r) = poll.poll() else { panic!() };
        let v: J = serde_json::from_str(&r.summary()).unwrap();
        assert_eq!((v["cmd"]["op"].as_str(), v["cmd"]["args"]["width"].as_u64()), (Some("capture"), Some(1920)));
        let id = v["cmd"]["id"].as_u64().unwrap();
        start("blender_bridge_result", &json!({ "id": id, "ok": true, "result": { "data": "aGk=", "width": 8, "height": 4, "label": "current, Solid" } })).unwrap();
        assert_eq!(frame_since(0).unwrap().1, b"hi");
        assert!(hub().results.is_empty() && hub().quiet.len() == 1, "only the unanswered scene request is left");
    }

    #[test]
    fn frames_reach_the_panel_once() {
        let _turn = reset();
        start("blender_bridge_frame", &json!({ "data": "aGk=", "width": 4, "height": 2, "label": "Solid" })).unwrap();
        let (seq, bytes, label) = frame_since(0).unwrap();
        assert_eq!((bytes.as_slice(), label.as_str()), (&b"hi"[..], "Solid"));
        assert!(frame_since(seq).is_none());
    }
}
