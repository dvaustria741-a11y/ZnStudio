//! `import_asset`: the editor's Import (app.rs `insert_model_file`) for an
//! agent, from a path or from bytes sent in the call.

use std::path::Path;

use rbx_dom_weak::types::Ref;
use rbx_dom_weak::WeakDom;
use rustudio_core::asset_import;
use rustudio_core::time::Duration;
use serde_json::{json, Value as J};

use super::exec::{path_arg, req, s};
use super::server::ToolResult;
use super::{tree, Op, Step};
use crate::app::Editor;

/// The most bytes a call may carry, decoded. In base64 it stays under the
/// 32 MiB the web relay takes in one message (scripts/mcp-relay.mjs).
const MAX_DATA: usize = 20 << 20;
/// Instances and references listed in an answer; the rest is counted.
const MAX_LISTED: usize = 200;

/// The bytes and file name of a call's `data` and `name`.
fn inline_file(a: &J) -> Result<(String, Vec<u8>), String> {
    let name = req(a, "name").map_err(|_| "\"data\" needs \"name\": the file name with its extension, as \"crate.fbx\"")?;
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    if !Path::new(name).extension().and_then(|e| e.to_str()).is_some_and(asset_import::is_supported_import_ext) {
        return Err(format!("{name:?} can't be imported (supported: {})", asset_import::ALL_IMPORT_EXTENSIONS.join(", ")));
    }
    let text = req(a, "data")?;
    let too_big = || format!("{name} is over the {} MiB a call can carry; put it on the device and pass \"file\"", MAX_DATA >> 20);
    // (before decoding it; line breaks don't count)
    if text.bytes().filter(|b| !b.is_ascii_whitespace()).count() > MAX_DATA.div_ceil(3) * 4 {
        return Err(too_big());
    }
    let bytes = asset_import::decode_base64(text).ok_or("\"data\" isn't valid base64")?;
    if bytes.len() > MAX_DATA {
        return Err(too_big());
    }
    Ok((name.to_string(), bytes))
}

impl Editor {
    pub(super) fn mcp_import_asset(&mut self, a: &J) -> Result<Step, String> {
        let parent = match s(a, "parent") {
            Some(p) => self.mcp_resolve(p)?,
            None => self.game.doc.workspace().ok_or("no Workspace")?,
        };
        let target = self.import_target_kind(parent);
        let given = |k: &str| a.get(k).is_some_and(|v| !v.is_null());
        let (tx, rx) = std::sync::mpsc::channel();
        let (name, run): (String, Box<dyn FnOnce() + Send>) = match (given("file"), given("data")) {
            (true, true) => return Err("Pass \"file\" or \"data\", not both".into()),
            (false, false) => return Err("Pass \"file\" (an absolute path) or \"data\" with \"name\"".into()),
            (true, false) => {
                if cfg!(target_arch = "wasm32") {
                    return Err("rustudio in a browser has no files: pass \"data\" and \"name\"".into());
                }
                let file = path_arg(a, "file")?;
                let run = {
                    let file = file.clone();
                    move || {
                        // (opened first: Android lists files it won't let an app read)
                        let res = match std::fs::metadata(&file).and_then(|m| if m.is_file() { std::fs::File::open(&file).map(|_| true) } else { Ok(false) }) {
                            Ok(true) => asset_import::import_local_file(&file, target),
                            Ok(false) => Err(format!("{} isn't a file", file.display())),
                            Err(e) => Err(format!("{}: {e}. The path is read by rustudio on the device it runs on; pass \"data\" and \"name\" if it can't reach the file", file.display())),
                        };
                        let _ = tx.send(res);
                    }
                };
                (file.display().to_string(), Box::new(run))
            }
            (false, true) => {
                let (name, bytes) = inline_file(a)?;
                let file = name.clone();
                (name, Box::new(move || {
                    let _ = tx.send(asset_import::import_local_bytes(&file, &bytes, None, target));
                }))
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::Builder::new()
            .name("rustudio-mcp-import".into())
            .spawn(run)
            .map_err(|e| format!("Could not start the import: {e}"))?;
        #[cfg(target_arch = "wasm32")]
        run();
        Ok(Step::Wait(Op::Import { rx, parent, doc_id: self.game.doc.id, name }, Duration::from_secs(120)))
    }

    /// Inserts a decoded import, unless the place changed under it.
    pub(super) fn mcp_paste_import(&mut self, mut dom: WeakDom, parent: Ref, doc_id: u64, name: &str) -> Result<ToolResult, String> {
        self.mcp_writable()?;
        if self.game.doc.id != doc_id || !self.game.doc.exists(parent) {
            return Err(format!("{name}: the place or the parent went away during the import; nothing was inserted"));
        }
        let roots = dom.root().children().to_vec();
        crate::toolbox::insert::pose_rigs(&mut dom, &roots);
        let refs = self.game.doc.try_paste_dom(dom, parent, "Import asset (MCP)");
        if refs.is_empty() {
            return Err(format!("{name}: the file contained no objects"));
        }
        let doc = &self.game.doc;
        let assets = asset_import::local_references(&doc.dom, &refs);
        let body = json!({
            "inserted": refs.iter().take(MAX_LISTED).map(|&r| json!({
                "path": tree::path(doc, r),
                "id": tree::id(r),
                "class": doc.class_of(r).map(|c| c.to_string()),
            })).collect::<Vec<_>>(),
            "inserted_total": refs.len(),
            "local_assets": assets.iter().take(MAX_LISTED).map(|l| json!({
                "path": tree::path(doc, l.instance),
                "id": tree::id(l.instance),
                "property": l.property,
                "content": l.uri,
            })).collect::<Vec<_>>(),
            "local_assets_total": assets.len(),
        });
        self.info(format!("Imported {name} (MCP)"));
        Ok(ToolResult::json(&body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Harness, RustudioApp};

    const OBJ: &[u8] = b"v 0 0 0\nv 2 0 0\nv 0 4 0\nvt 0 0\nvt 1 0\nvt 0 1\nf 1/1 2/2 3/3\n";
    const OBJ_MTL: &[u8] = b"mtllib tri.mtl\nusemtl m\nv 0 0 0\nv 2 0 0\nv 0 4 0\nvt 0 0\nvt 1 0\nvt 0 1\nf 1/1 2/2 3/3\n";

    fn app(ctx: &egui::Context) -> RustudioApp {
        RustudioApp::new_in(ctx, None, None, None, Harness::test_empty(), false)
    }

    fn png() -> Vec<u8> {
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(2, 2, image::Rgba([120, 40, 220, 255])))
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    /// The call's answer: Ok(its JSON) or Err(its text).
    fn call(ed: &mut Editor, ctx: &egui::Context, args: J) -> Result<J, String> {
        let r = match ed.mcp_call(ctx, "import_asset", &args) {
            Step::Done(r) => r,
            Step::Wait(mut op, _) => {
                let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
                loop {
                    if let Some(r) = ed.mcp_poll(&mut op, ctx) {
                        break r;
                    }
                    assert!(std::time::Instant::now() < end, "the import never ended");
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        };
        let text = r.content[0]["text"].as_str().unwrap().to_string();
        if r.is_error { Err(text) } else { Ok(serde_json::from_str(&text).unwrap()) }
    }

    /// Every path and id answered names an instance, whose property holds the
    /// reference, whose bytes are there.
    fn check(ed: &Editor, body: &J) {
        for i in body["inserted"].as_array().unwrap() {
            let r = tree::resolve(&ed.game.doc, i["id"].as_str().unwrap()).unwrap();
            assert_eq!(tree::path(&ed.game.doc, r), i["path"].as_str().unwrap());
            tree::resolve(&ed.game.doc, i["path"].as_str().unwrap()).unwrap();
        }
        let assets = body["local_assets"].as_array().unwrap();
        assert!(!assets.is_empty(), "{body}");
        for l in assets {
            let r = tree::resolve(&ed.game.doc, l["id"].as_str().unwrap()).unwrap();
            let held = rustudio_core::doc::content_string(ed.game.doc.prop(r, l["property"].as_str().unwrap()));
            assert_eq!(held.as_deref(), l["content"].as_str());
            assert!(rustudio_core::assets::generated(l["content"].as_str().unwrap()).is_some());
        }
    }

    #[test]
    fn imports_models_and_images_from_bytes_as_one_undo_step() {
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        let ed = &mut app.ed;
        let fbx = rustudio_core::fbx::sample([230., 170., 110.], [0., 130., 0.]);
        let wave = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/checks/plugins/services/fixtures/fbxanim/wave.fbx")).unwrap();
        for (name, bytes, class) in [("Tri.obj", OBJ, "MeshPart"), ("Crate.fbx", &fbx[..], "MeshPart"), ("Purple.png", &png()[..], "Decal")] {
            let before = ed.game.doc.dom.descendants().count();
            let body = call(ed, &ctx, json!({ "name": name, "data": super::super::exec::base64(bytes) })).unwrap();
            check(ed, &body);
            let r = tree::resolve(&ed.game.doc, body["inserted"][0]["path"].as_str().unwrap()).unwrap();
            assert!(ed.game.doc.dom.descendants_of(r).any(|i| i.class == class), "{body}");
            assert!(matches!(ed.mcp_call(&ctx, "undo", &json!({})), Step::Done(r) if !r.is_error));
            assert_eq!(ed.game.doc.dom.descendants().count(), before, "{name}: one undo takes all of it back");
        }
        // An animation-only FBX comes in as the editor has it.
        let body = call(ed, &ctx, json!({ "name": "wave.fbx", "data": super::super::exec::base64(&wave) })).unwrap();
        assert_eq!(body["inserted_total"], 1);
        tree::resolve(&ed.game.doc, body["inserted"][0]["path"].as_str().unwrap()).unwrap();
    }

    #[test]
    fn imports_from_a_path_with_the_textures_beside_it() {
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        let ed = &mut app.ed;
        let dir = std::env::temp_dir().join(format!("rustudio-mcp-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tri.obj"), OBJ_MTL).unwrap();
        std::fs::write(dir.join("tri.mtl"), "newmtl m\nKd 1 1 1\nmap_Kd skin.png\n").unwrap();
        std::fs::write(dir.join("skin.png"), png()).unwrap();
        let body = call(ed, &ctx, json!({ "file": dir.join("tri.obj") })).unwrap();
        check(ed, &body);
        assert_eq!(body["local_assets_total"], 2, "the mesh and its texture: {body}");
        let gui = ed.game.doc.insert(
            ed.game.doc.find_child(ed.game.doc.dom.root_ref(), "StarterGui").unwrap(),
            rbx_dom_weak::InstanceBuilder::new("ScreenGui").with_name("Hud"),
        );
        let body = call(ed, &ctx, json!({ "file": dir.join("skin.png"), "parent": tree::path(&ed.game.doc, gui) })).unwrap();
        check(ed, &body);
        assert_eq!(body["inserted"][0]["class"], "ImageLabel");
        assert_eq!(body["inserted"][0]["path"], "StarterGui.Hud.skin");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refuses_bad_calls_and_inserts_nothing() {
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        let ed = &mut app.ed;
        let before = ed.game.doc.dom.descendants().count();
        let over = "A".repeat((MAX_DATA + 3).div_ceil(3) * 4);
        let missing = std::env::temp_dir().join("rustudio-nowhere-missing-a.obj");
        for (args, says) in [
            (json!({}), "Pass \"file\""),
            (json!({ "file": missing, "data": "AA==", "name": "a.obj" }), "not both"),
            (json!({ "file": "a.obj" }), "absolute path"),
            (json!({ "file": missing }), "on the device it runs on"),
            (json!({ "data": "AA==" }), "needs \"name\""),
            (json!({ "data": "AA==", "name": "a.exe" }), "can't be imported"),
            (json!({ "data": "not base64!", "name": "a.obj" }), "valid base64"),
            (json!({ "data": "AA==garbage", "name": "a.obj" }), "valid base64"),
            (json!({ "data": "A", "name": "a.obj" }), "valid base64"),
            (json!({ "data": over, "name": "a.obj" }), "over the 20 MiB"),
            (json!({ "data": "AAAA", "name": "a.png" }), ""),
            (json!({ "data": "AAAA", "name": "a.obj", "parent": "Workspace.Missing" }), "no child named"),
        ] {
            let e = call(ed, &ctx, args).unwrap_err();
            assert!(e.contains(says), "{e}");
        }
        assert_eq!(ed.game.doc.dom.descendants().count(), before);
    }

    #[test]
    fn an_import_that_ends_during_play_is_refused() {
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        let ed = &mut app.ed;
        let args = json!({ "name": "Tri.obj", "data": super::super::exec::base64(OBJ) });
        let Step::Wait(mut op, _) = ed.mcp_call(&ctx, "import_asset", &args) else { panic!("expected a wait") };
        ed.game.fixed_dt = Some(1.0 / 60.0);
        ed.start_play(rustudio_engine::runtime::RunMode::Run);
        let r = loop {
            if let Some(r) = ed.mcp_poll(&mut op, &ctx) {
                break r;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(r.is_error && r.summary().contains("Play is running"), "{r:?}");
        ed.stop_play();
    }

    #[test]
    fn local_references_keeps_distinct_pbr_slots_sharing_one_uri() {
        use rbx_dom_weak::types::{Content, ContentId, Variant};
        use rbx_dom_weak::InstanceBuilder;
        let uri = "rbxtemp://rustudio/import/deadbeef/shared-tex.png";
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let sa = dom.insert(
            root,
            InstanceBuilder::new("SurfaceAppearance")
                .with_property("ColorMap", Variant::ContentId(ContentId::from(uri)))
                .with_property("ColorMapContent", Variant::Content(Content::from_uri(uri)))
                .with_property("EmissiveMaskContent", Variant::Content(Content::from_uri(uri))),
        );
        let refs = asset_import::local_references(&dom, &[sa]);
        let props: Vec<&str> = refs.iter().map(|r| r.property.as_str()).collect();
        assert_eq!(props, vec!["ColorMap", "EmissiveMaskContent"]);
    }
}
