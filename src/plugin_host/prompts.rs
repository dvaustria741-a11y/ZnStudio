//! Dialogs a plugin call opens. Studio shows a native dialog and the call
//! yields until it closes (measured in Studio, checks/plugins/services/
//! captures/dialogs.txt); here the call registers a prompt, yields (its
//! Luau side polls each frame), and the editor shows the dialog
//! (glue.rs) or the harness answers it: `--action plugin-prompt:<answer>@S`
//! answers the oldest open prompt. Answers: `cancel`, or the dialog's
//! value: a file path (several joined with `|`) for the file dialogs, a
//! number for the asset-id picker, `ok` for a confirmation.
//! `plugin-prompt:queue:<answer>` answers the oldest open prompt, or, with
//! none open, the next one this thread's plugins open (a run that answers
//! many dialogs in turn without timing them).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

#[cfg(any(target_os = "ios", target_os = "android"))]
use rustudio_core::ios_dialog as rfd;

#[derive(Clone, Debug, PartialEq)]
pub enum PromptKind {
    /// StudioService:PromptImportFile(s): an Open dialog (`multi`: several
    /// files), `filters` the extensions asked for (empty: all files).
    ImportFile { filters: Vec<String>, multi: bool },
    /// Plugin:ImportFbxRig / ImportFbxAnimation: Studio's "Open 3D File
    /// (FBX, OBJ, GLB, GLTF)" dialog.
    Import3d { rig: bool },
    /// Plugin:PromptForExistingAssetId: Studio's Asset Configuration
    /// window ("Choose an asset to import").
    ExistingAssetId { asset_type: String },
    /// Plugin:PromptSaveSelection: a Save As dialog for the selection.
    SaveSelection { name: String },
    /// PluginManager():ExportPlace / ExportSelection (Studio's "Export
    /// Place" / "Export Selection" save dialogs, .obj).
    Export { selection: bool },
    /// Plugin:SaveSelectedToRoblox: Studio's Asset Configuration window
    /// (Title = the first selected instance's name, Description, Save /
    /// Cancel). Snapshots the selected instances' kind and encoded `.rbxm`
    /// bytes at call time so plugins that clear Selection or Destroy temporary
    /// clips immediately afterward still upload the selected asset.
    SaveToRoblox {
        name: String,
        kind: crate::save_to_roblox::SaveAssetKind,
        bytes: Vec<u8>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Cancel,
    Paths(Vec<PathBuf>),
    Text(String),
}

struct Open {
    id: u64,
    kind: PromptKind,
    /// Whether the editor took it yet.
    shown: bool,
    /// The thread whose plugin VM opened it: its editor (or harness) shows
    /// and answers it. Plugin VMs never leave the thread that runs them,
    /// so two editors in one process (tests run in parallel) never see or
    /// answer each other's dialogs. Answers by id (a native dialog's
    /// worker thread) are not restricted.
    owner: std::thread::ThreadId,
}

#[derive(Default)]
struct State {
    next: u64,
    /// Open prompts, oldest first.
    open: Vec<Open>,
    answers: HashMap<u64, Answer>,
    /// `queue:` answers given while no prompt was open, oldest first.
    queued: Vec<(std::thread::ThreadId, String)>,
}

fn me() -> std::thread::ThreadId {
    std::thread::current().id()
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

/// Opens a prompt; poll it with [`poll`].
pub fn open(kind: PromptKind) -> u64 {
    let me = me();
    let (id, queued) = with(|s| {
        s.next += 1;
        let id = s.next;
        s.open.push(Open { id, kind: kind.clone(), shown: false, owner: me });
        let q = s.queued.iter().position(|(t, _)| *t == me).map(|i| s.queued.remove(i).1);
        (id, q)
    });
    if let Some(text) = queued {
        answer(id, answer_for(&kind, &text));
    }
    id
}

/// The answer, once given (the prompt is closed then).
pub fn poll(id: u64) -> Option<Answer> {
    with(|s| s.answers.remove(&id))
}

/// Prompts this thread's plugins opened that its editor hasn't shown yet.
pub fn take_new() -> Vec<(u64, PromptKind)> {
    let me = me();
    with(|s| {
        let mut out = Vec::new();
        for p in s.open.iter_mut().filter(|p| p.owner == me) {
            if !p.shown {
                p.shown = true;
                out.push((p.id, p.kind.clone()));
            }
        }
        out
    })
}

pub fn answer(id: u64, a: Answer) {
    with(|s| {
        if let Some(i) = s.open.iter().position(|p| p.id == id) {
            s.open.remove(i);
            s.answers.insert(id, a);
        }
    })
}

/// Whether any prompt this thread's plugins opened is open (the editor
/// keeps redrawing).
pub fn any_open() -> bool {
    let me = me();
    with(|s| s.open.iter().any(|p| p.owner == me))
}

/// The oldest prompt this thread's plugins opened.
fn oldest() -> Option<(u64, PromptKind)> {
    let me = me();
    with(|s| s.open.iter().find(|p| p.owner == me).map(|p| (p.id, p.kind.clone())))
}

/// The harness's `plugin-prompt:<answer>`: answers the oldest prompt this
/// thread's plugins opened.
pub fn answer_oldest(text: &str) {
    let (text, queue) = match text.strip_prefix("queue:") {
        Some(t) => (t, true),
        None => (text, false),
    };
    let open = oldest();
    if queue && open.is_none() {
        let me = me();
        with(|s| s.queued.push((me, text.to_string())));
        return;
    }
    let id = open.as_ref().map(|p| p.0);
    let Some(id) = id else {
        // No dialog of ours: the plugin store's permission prompt (HTTP to a
        // domain, script injection), answered allow / deny.
        if let Ok(mut g) = crate::plugin_store::permissions::global().lock() {
            if !g.prompts.is_empty() {
                let p = g.prompts.remove(0);
                let allow = matches!(text.to_ascii_lowercase().as_str(), "allow" | "yes" | "ok");
                g.answer(&p, allow);
            }
        }
        return;
    };
    let a = answer_for(&open.map(|p| p.1).unwrap_or(PromptKind::Import3d { rig: false }), text);
    answer(id, a);
}

/// A harness answer's text as the answer to a prompt of `kind`.
fn answer_for(kind: &PromptKind, text: &str) -> Answer {
    if text.eq_ignore_ascii_case("cancel") {
        return Answer::Cancel;
    }
    match kind {
        // (SaveToRoblox: the harness never uploads; any answer but
        // cancel is "save" with the request built and logged by the host.)
        PromptKind::ImportFile { .. } | PromptKind::Import3d { .. } | PromptKind::SaveSelection { .. } | PromptKind::Export { .. } => {
            Answer::Paths(text.split('|').filter(|p| !p.is_empty()).map(PathBuf::from).collect())
        }
        _ => Answer::Text(text.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_to_roblox_builds_a_model_upload() {
        let (m, url, req) = model_upload("My Model", "desc", 42);
        assert_eq!(m, "POST");
        assert_eq!(url, "https://apis.roblox.com/assets/user-auth/v1/assets");
        assert_eq!(req["assetType"], "Model");
        assert_eq!(req["displayName"], "My Model");
        assert_eq!(req["creationContext"]["creator"]["userId"], "42");
        assert_eq!(req["creationContext"]["expectedPrice"], 0);
    }

    #[test]
    fn prompts_answer_in_order() {
        let a = open(PromptKind::ExistingAssetId { asset_type: "Animation".into() });
        let b = open(PromptKind::ImportFile { filters: vec![], multi: false });
        assert!(poll(a).is_none());
        answer_oldest("123");
        assert_eq!(poll(a), Some(Answer::Text("123".into())));
        answer_oldest("C:/x.png|C:/y.txt");
        assert_eq!(poll(b), Some(Answer::Paths(vec!["C:/x.png".into(), "C:/y.txt".into()])));
        assert!(poll(b).is_none());
    }
}

// ------------------------------------------------------------ the editor

use std::cell::RefCell;

thread_local! {
    /// Open asset-id pickers: (prompt, asset type, text typed).
    static PICKERS: RefCell<Vec<(u64, String, String)>> = const { RefCell::new(Vec::new()) };
    /// Open Asset Configuration windows (SaveSelectedToRoblox).
    static CONFIGS: RefCell<Vec<AssetConfig>> = const { RefCell::new(Vec::new()) };
}

struct AssetConfig {
    id: u64,
    answered: bool,
    dlg: crate::save_to_roblox::SaveToRobloxDialog,
}

/// Pages plugins asked the browser for (OpenWikiPage), opened by `ui`.
static URLS: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn open_url_later(url: String) {
    URLS.lock().unwrap_or_else(|e| e.into_inner()).push(url);
}

/// The upload SaveSelectedToRoblox's Save makes (the Toolbox's asset upload
/// over the session, as Publish as Plugin's, with assetType Model): the
/// method, URL and `request` JSON. Kept off sale (expectedPrice 0).
pub fn model_upload(title: &str, description: &str, user_id: u64) -> (&'static str, String, serde_json::Value) {
    (
        "POST",
        rustudio_account::plugins::USER_AUTH_ASSETS_URL.to_string(),
        serde_json::json!({
            "assetType": "Model",
            "displayName": title,
            "description": description,
            "creationContext": {"creator": {"userId": user_id.to_string()}, "expectedPrice": 0},
        }),
    )
}

/// The Asset Configuration windows: Save uploads the selection on a worker
/// thread (only from a person's click: harness answers never upload).
fn asset_config_ui(ctx: &egui::Context, _doc: &rustudio_core::doc::Document) {
    CONFIGS.with(|c| {
        let mut close = Vec::new();
        for cfg in c.borrow_mut().iter_mut() {
            if !cfg.answered && !with(|s| s.open.iter().any(|o| o.id == cfg.id)) {
                close.push(cfg.id);
                continue;
            }
            match cfg.dlg.show(ctx, egui::Id::new(("plugin_asset_config", cfg.id))) {
                crate::save_to_roblox::DialogEvent::Submitted => {
                    if !cfg.answered {
                        cfg.answered = true;
                        answer(cfg.id, Answer::Text("save".into()));
                    }
                }
                crate::save_to_roblox::DialogEvent::Closed => {
                    if !cfg.answered {
                        cfg.answered = true;
                        answer(cfg.id, Answer::Cancel);
                    }
                    close.push(cfg.id);
                }
                crate::save_to_roblox::DialogEvent::Open
                | crate::save_to_roblox::DialogEvent::Published { .. }
                | crate::save_to_roblox::DialogEvent::Failed(_) => {}
            }
        }
        c.borrow_mut().retain(|x| !close.contains(&x.id));
    });
}

/// Shows the dialogs plugins opened (call once a frame with the UI's
/// context; `doc` answers ExportPlace / ExportSelection). File dialogs are
/// native (rfd), awaited off the UI thread; the asset-id picker is a
/// window like Studio's Asset Configuration.
pub fn ui(ctx: &egui::Context, doc: &rustudio_core::doc::Document) {
    for (id, kind) in take_new() {
        match kind {
            PromptKind::ImportFile { filters, multi } => {
                let mut d = rfd::AsyncFileDialog::new().set_title("Open");
                if !filters.is_empty() {
                    let f: Vec<&str> = filters.iter().map(String::as_str).collect();
                    d = d.add_filter("Files", &f);
                }
                spawn(ctx, id, d, if multi { Pick::Files } else { Pick::File }, None);
            }
            PromptKind::Import3d { .. } => {
                let d = rfd::AsyncFileDialog::new()
                    .set_title("Open 3D File (FBX, OBJ, GLB, GLTF)")
                    .add_filter("3D Files", &["fbx", "obj", "glb", "gltf"]);
                spawn(ctx, id, d, Pick::File, None);
            }
            PromptKind::SaveSelection { name } => {
                #[cfg(target_arch = "wasm32")]
                {
                    let base = if name.trim().is_empty() { "model" } else { name.trim() };
                    let filename = if base.ends_with(".rbxm") || base.ends_with(".rbxmx") {
                        base.to_string()
                    } else {
                        format!("{base}.rbxm")
                    };
                    let xml = filename.ends_with(".rbxmx");
                    let sel = doc.top_level(&doc.selection);
                    match doc.encode_local(&sel, xml) {
                        Ok(bytes) => {
                            crate::file_dialog::download_bytes(&filename, &bytes);
                            answer(id, Answer::Paths(vec![PathBuf::from(filename)]));
                        }
                        Err(_) => {
                            answer(id, Answer::Cancel);
                        }
                    }
                    ctx.request_repaint();
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let mut d = rfd::AsyncFileDialog::new().set_title("Save As").add_filter("Roblox Model", &["rbxm", "rbxmx"]);
                    if !name.is_empty() {
                        d = d.set_file_name(format!("{name}.rbxm"));
                    }
                    spawn(ctx, id, d, Pick::Save, None);
                }
            }
            PromptKind::Export { selection } => {
                let title = if selection { "Export Selection" } else { "Export Place" };
                let d = rfd::AsyncFileDialog::new().set_title(title).add_filter("OBJ", &["obj"]);
                let refs = if selection {
                    doc.selection.clone()
                } else {
                    doc.workspace().map(|w| vec![w]).unwrap_or_default()
                };
                let job = ObjJob(obj_text(doc, &refs));
                spawn(ctx, id, d, Pick::Save, Some(job));
            }
            PromptKind::ExistingAssetId { asset_type } => PICKERS.with(|p| p.borrow_mut().push((id, asset_type, String::new()))),
            PromptKind::SaveToRoblox { name, kind, bytes } => CONFIGS.with(|c| {
                let dlg = crate::save_to_roblox::SaveToRobloxDialog::open(kind, name, bytes);
                c.borrow_mut().push(AssetConfig { id, answered: false, dlg });
            }),
        }
    }
    for url in std::mem::take(&mut *URLS.lock().unwrap_or_else(|e| e.into_inner())) {
        ctx.open_url(egui::OpenUrl::new_tab(url));
    }
    asset_config_ui(ctx, doc);
    PICKERS.with(|p| {
        let mut done = Vec::new();
        for (id, ty, text) in p.borrow_mut().iter_mut() {
            egui::Window::new("Asset Configuration")
                .id(egui::Id::new(("plugin_asset_picker", *id)))
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label("Choose an asset to import");
                    ui.horizontal(|ui| {
                        ui.label(format!("{ty} ID"));
                        ui.text_edit_singleline(text);
                    });
                    ui.horizontal(|ui| {
                        if ui.button("Import").clicked() {
                            done.push((*id, Answer::Text(text.trim().to_string())));
                        }
                        if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            done.push((*id, Answer::Cancel));
                        }
                    });
                });
        }
        for (id, a) in done {
            p.borrow_mut().retain(|x| x.0 != id);
            answer(id, a);
        }
        // (Answered by the harness meanwhile: the window goes.)
        p.borrow_mut().retain(|x| with(|s| s.open.iter().any(|o| o.id == x.0)));
    });
}

enum Pick {
    File,
    Files,
    Save,
}

/// What a save dialog writes once a path is chosen.
struct ObjJob(String);

fn spawn(ctx: &egui::Context, id: u64, d: rfd::AsyncFileDialog, pick: Pick, job: Option<ObjJob>) {
    #[cfg(target_arch = "wasm32")]
    {
        let ctx = ctx.clone();
        wasm_bindgen_futures::spawn_local(async move {
            match pick {
                Pick::File => {
                    if let Some(h) = d.pick_file().await {
                        let name = h.file_name();
                        let bytes = h.read().await;
                        let p = PathBuf::from(format!("/tmp/plugin-prompt/{id}/{name}"));
                        crate::plugin_store::web_fs::write(&p, bytes, false);
                        answer(id, Answer::Paths(vec![p]));
                    } else {
                        answer(id, Answer::Cancel);
                    }
                }
                Pick::Files => {
                    if let Some(handles) = d.pick_files().await {
                        let mut paths = Vec::new();
                        for h in handles {
                            let name = h.file_name();
                            let bytes = h.read().await;
                            let p = PathBuf::from(format!("/tmp/plugin-prompt/{id}/{name}"));
                            crate::plugin_store::web_fs::write(&p, bytes, false);
                            paths.push(p);
                        }
                        answer(id, if paths.is_empty() { Answer::Cancel } else { Answer::Paths(paths) });
                    } else {
                        answer(id, Answer::Cancel);
                    }
                }
                Pick::Save => {
                    if let Some(ObjJob(text)) = job {
                        crate::file_dialog::download_bytes("export.obj", text.as_bytes());
                        answer(id, Answer::Paths(vec![PathBuf::from("export.obj")]));
                    } else {
                        answer(id, Answer::Cancel);
                    }
                }
            }
            ctx.request_repaint();
        });
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        type Fut = std::pin::Pin<Box<dyn std::future::Future<Output = Vec<PathBuf>> + Send>>;
        let fut: Fut = match pick {
            Pick::File => Box::pin(async move { d.pick_file().await.map(|h| vec![h.path().to_path_buf()]).unwrap_or_default() }),
            Pick::Files => Box::pin(async move {
                d.pick_files().await.map(|v| v.iter().map(|h| h.path().to_path_buf()).collect()).unwrap_or_default()
            }),
            Pick::Save => Box::pin(async move { d.save_file().await.map(|h| vec![h.path().to_path_buf()]).unwrap_or_default() }),
        };
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new().name("plugin-dialog".into()).spawn(move || {
            let paths = pollster::block_on(fut);
            if let (Some(ObjJob(text)), Some(p)) = (&job, paths.first()) {
                let _ = std::fs::write(p, text);
            }
            answer(id, if paths.is_empty() { Answer::Cancel } else { Answer::Paths(paths) });
            ctx.request_repaint();
        });
    }
}

/// Wavefront OBJ of the parts under `refs` (each part as its box; a
/// MeshPart / union as its bounding box).
pub fn obj_text(doc: &rustudio_core::doc::Document, refs: &[rbx_dom_weak::types::Ref]) -> String {
    use rbx_dom_weak::types::Variant;
    let mut out = String::from("# Exported by rustudio\n");
    let mut base = 1;
    let mut seen = std::collections::HashSet::new();
    for r in refs {
        for i in doc.dom.descendants_of(*r) {
            if !seen.insert(i.referent()) || !rustudio_core::doc::is_a(i.class.as_str(), "BasePart") {
                continue;
            }
            let (Some(Variant::CFrame(cf)), Some(Variant::Vector3(size))) =
                (doc.prop(i.referent(), "CFrame"), doc.prop(i.referent(), "Size"))
            else {
                continue;
            };
            out.push_str(&format!("o {}\n", i.name));
            let h = [size.x / 2.0, size.y / 2.0, size.z / 2.0];
            let m = cf.orientation;
            for k in 0..8 {
                let l = [
                    if k & 1 == 0 { -h[0] } else { h[0] },
                    if k & 2 == 0 { -h[1] } else { h[1] },
                    if k & 4 == 0 { -h[2] } else { h[2] },
                ];
                let w = [
                    cf.position.x + m.x.x * l[0] + m.x.y * l[1] + m.x.z * l[2],
                    cf.position.y + m.y.x * l[0] + m.y.y * l[1] + m.y.z * l[2],
                    cf.position.z + m.z.x * l[0] + m.z.y * l[1] + m.z.z * l[2],
                ];
                out.push_str(&format!("v {} {} {}\n", w[0], w[1], w[2]));
            }
            for f in [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]] {
                out.push_str(&format!("f {} {} {} {}\n", base + f[0], base + f[1], base + f[2], base + f[3]));
            }
            base += 8;
        }
    }
    out
}
