//! AvatarCompatibilityPreviewer, including local GLB import. Keep all writes off
//! the document until the user accepts the returned model.
use super::*;
mod character_hash;
use rustudio_account::{cloud::AssetUploadRequest, CloudApi, Endpoints};
use rustudio_core::{
    local_assets::{self, Kind, LocalAsset},
    mech::*,
};
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

const PATH: &str = "/avatar-auto-setup-api/v1";

struct Input {
    center: Vec3,
    dom: WeakDom,
    root: Ref,
    files: Vec<LocalAsset>,
    group: Option<u64>,
}

fn shift(dom: &mut WeakDom, delta: Vec3) {
    let parts: Vec<_> = dom
        .descendants()
        .filter(|p| doc::is_a(&p.class, "BasePart"))
        .map(|p| p.referent())
        .collect();
    for p in parts {
        let mut cf = frame(dom, p, "CFrame");
        cf.pos += delta;
        dom.get_by_ref_mut(p)
            .unwrap()
            .properties
            .insert(ustr("CFrame"), Variant::CFrame(cf.to_cframe()));
    }
}

// AutoSetupUtils.setPivotOffset places the pivot at the feet. Place the copy
// at the current view target using Rustudio's existing scene collision checks.
pub(super) fn place(editor: &mut Editor, dom: &mut WeakDom) {
    use crate::toolbox::insert::{aabb, move_to, translate};
    let roots = dom.root().children().to_vec();
    let Some((lo, hi)) = aabb(dom, &roots) else {
        return;
    };
    let center = (lo + hi) * 0.5;
    let feet = Vec3::new(center.x, lo.y, center.z);
    let primary = dom
        .get_by_ref(roots[0])
        .and_then(|i| match i.properties.get(&ustr("PrimaryPart")) {
            Some(Variant::Ref(r)) if dom.get_by_ref(*r).is_some() => Some(*r),
            _ => None,
        })
        .or_else(|| named(dom, roots[0], "HumanoidRootPart"));
    if let Some(primary) = primary {
        let part = frame(dom, primary, "CFrame");
        let pivot = Xform {
            pos: part.rot.transpose() * (feet - part.pos),
            rot: Mat3::IDENTITY,
        };
        dom.get_by_ref_mut(primary)
            .unwrap()
            .properties
            .insert(ustr("PivotOffset"), Variant::CFrame(pivot.to_cframe()));
    }
    let to = editor.spawn_point(hi - lo);
    let delta = move_to(lo, hi, to, &editor.world_boxes());
    translate(dom, &roots, delta);
}

impl Input {
    fn prepare(doc: &Document, source: Ref) -> Result<Self, String> {
        let item = doc
            .dom
            .get_by_ref(source)
            .ok_or("Select a model or MeshPart.")?;
        if !matches!(item.class.as_str(), "Model" | "MeshPart") {
            return Err("Select one character model or MeshPart.".into());
        }
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let copy = doc.dom.clone_multiple_into_external(&[source], &mut dom)[0];
        let root = if item.class == "MeshPart" {
            let parent = dom.insert(
                dom.root_ref(),
                InstanceBuilder::new("Model").with_name(item.name.clone()),
            );
            dom.transfer_within(copy, parent);
            parent
        } else {
            dom.transfer_within(copy, dom.root_ref());
            copy
        };
        let draft = Document::from_weak_dom(dom);
        let dom = &draft.dom;
        let rot = match draft.prop(root, "PrimaryPart") {
            Some(Variant::Ref(r)) if draft.exists(r) => frame(dom, r, "CFrame").rot,
            _ => Mat3::IDENTITY,
        };
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = -min;
        let mut mesh = false;
        for i in dom.descendants() {
            if doc::is_a(&i.class, "LuaSourceContainer") {
                return Err(
                    "Remove scripts from the selection before sending it to Roblox.".into(),
                );
            }
            if !doc::is_a(&i.class, "BasePart") {
                continue;
            }
            let p = i.referent();
            mesh |= i.class == "MeshPart" && !uri(&draft, p, "MeshId").is_empty();
            let cf = frame(dom, p, "CFrame");
            let size = doc::vec3_of(draft.prop(p, "Size")).unwrap_or(Vec3::ONE);
            let axes = rot.transpose() * cf.rot;
            let half = (axes.x_axis.abs() * size.x
                + axes.y_axis.abs() * size.y
                + axes.z_axis.abs() * size.z)
                * 0.5;
            let pos = rot.transpose() * cf.pos;
            if !pos.is_finite() || !half.is_finite() {
                return Err("Invalid character dimensions.".into());
            }
            min = min.min(pos - half);
            max = max.max(pos + half);
        }
        if !mesh {
            return Err("Auto Setup requires a MeshPart with mesh data.".into());
        }
        let offset = rot * ((min + max) * 0.5);
        let files = local_assets::scan_in(
            &draft.save_snapshot_async(),
            doc.path.as_deref().and_then(|p| p.parent()),
        );
        for file in &files {
            if !matches!(file.kind, Ok(Kind::Mesh | Kind::Image)) {
                return Err(format!(
                    "Cannot upload {}. Auto Setup supports meshes and images.",
                    file.name
                ));
            }
        }
        let group = doc
            .cloud
            .as_ref()
            .filter(|c| c.creator_type == rustudio_account::CreatorKind::Group && c.creator_id > 0)
            .map(|c| c.creator_id);
        Ok(Self {
            center: offset,
            dom: draft.dom,
            root,
            files,
            group,
        })
    }

    fn center(&mut self) {
        shift(&mut self.dom, -self.center);
        self.center = Vec3::ZERO;
    }
    #[cfg(test)]
    fn encode(self, api: &CloudApi, job: &Worker) -> Result<Vec<u8>, String> {
        self.encode_inner(api, job, false).map(|(bytes, _)| bytes)
    }
    fn encode_for_setup(
        self,
        api: &CloudApi,
        job: &Worker,
    ) -> Result<(Vec<u8>, Option<Result<String, String>>), String> {
        self.encode_inner(api, job, true)
    }
    fn encode_inner(
        mut self,
        api: &CloudApi,
        job: &Worker,
        compute_hash_if_inline: bool,
    ) -> Result<(Vec<u8>, Option<Result<String, String>>), String> {
        if self.files.iter().any(|r| !r.current()) {
            return Err("A local file changed. Review the selection again.".into());
        }
        let files = std::mem::take(&mut self.files);
        let mut uploads = Vec::new();
        for file in &files {
            job.check()?;
            job.progress(format!("Uploading {}", file.name));
            uploads.push(crate::asset_manager::publish_setup_dependency(
                api, file, self.group, &job.stop,
            )?);
        }
        job.check()?;
        // Snapshot the few properties mutated by centering and resolved uploads so
        // pre-center character hashing can be skipped unless the payload is inline.
        let orig_cframes: Vec<(Ref, Option<Variant>)> = if compute_hash_if_inline {
            self.dom
                .descendants()
                .filter(|p| doc::is_a(&p.class, "BasePart"))
                .map(|p| (p.referent(), p.properties.get(&ustr("CFrame")).cloned()))
                .collect()
        } else {
            Vec::new()
        };
        let orig_props = if compute_hash_if_inline {
            let mut seen = std::collections::HashSet::new();
            let mut saved = Vec::new();
            for file in &files {
                for &r in &file.usages {
                    if seen.insert(r) {
                        if let Some(inst) = self.dom.get_by_ref(r) {
                            saved.push((r, inst.properties.clone()));
                        }
                    }
                }
            }
            saved
        } else {
            Vec::new()
        };
        self.center();
        let mut d = Document::from_weak_dom(self.dom);
        local_assets::apply_resolved(&mut d, &uploads);
        local_assets::validate_snapshot(&d.save_snapshot_async())?;
        let bytes = d.encode(&[self.root], false)?;
        job.check()?;
        let hash = if compute_hash_if_inline && inline(bytes.len()) {
            for (r, props) in orig_props {
                if let Some(inst) = d.dom.get_by_ref_mut(r) {
                    inst.properties = props;
                }
            }
            for (r, cf) in orig_cframes {
                if let Some(inst) = d.dom.get_by_ref_mut(r) {
                    match cf {
                        Some(v) => {
                            inst.properties.insert(ustr("CFrame"), v);
                        }
                        None => {
                            inst.properties.remove(&ustr("CFrame"));
                        }
                    }
                }
            }
            // Studio hashes the original selection before centering or resolving uploads.
            Some(character_hash::compute(&d.dom, self.root))
        } else {
            None
        };
        Ok((bytes, hash))
    }
}

#[derive(Clone)]
struct Options {
    client_import: bool,
    avatar: &'static str,
    reduce: bool,
    extra_joints: bool,
    face: bool,
    decal: bool,
    stages: bool,
    cage: bool,
    split: bool,
    facs: bool,
    improve: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            avatar: "Platform",
            client_import: false,
            reduce: true,
            extra_joints: false,
            face: true,
            decal: false,
            stages: false,
            cage: true,
            split: true,
            facs: true,
            improve: true,
        }
    }
}

impl Options {
    fn payload(&self) -> Value {
        let mut options = json!({
            "avatarType":self.avatar,
            "decimationOptions":if self.reduce {"EverythingEnabled"}else{"Unspecified"},
            "R15Plus":self.extra_joints,
            "alignFrontAngle":false,
            "enableAdditionalHeadProcessing":self.face,
            "useDecalToDynamicHead":self.decal,
            "serverSideUpload":!self.client_import
        });
        if self.stages {
            options["pipelineStageSelect"] = json!({
                "enableCaging":self.cage,"enableR15Split":self.split,
                "enableFACSShim":self.facs,"enableImproveFacialCaging":self.improve
            });
        }
        options
    }
}

fn service() -> Result<CloudApi, String> {
    Ok(CloudApi::new(
        crate::save_to_roblox::open_session()?.with_timeout(Duration::from_secs(60)),
        Endpoints::default(),
        None,
    ))
}

fn request(api: &CloudApi, path: &str, body: Option<Value>) -> Result<Value, String> {
    let url = format!("{}{PATH}/{path}", api.ep.apis);
    let session = &api.session;
    let uid = session.profile.id.to_string();
    let headers = [("robloxctx-authenticated-userid", uid.as_str())];
    let (code, text) = match body {
        Some(value) => session.post_csrf_with(
            &url,
            "application/json",
            value.to_string().as_bytes(),
            &headers,
        ),
        None => session.get_with_headers(&url, &headers),
    }
    .map_err(|_| "Could not reach Roblox Auto Setup. Check your connection.")?;
    if session.cookie().appears_in(&text) {
        return Err("Invalid Auto Setup response.".into());
    }
    let value: Value = serde_json::from_str(&text).unwrap_or_default();
    if !(200..300).contains(&code) {
        let msg = value
            .pointer("/errors/0/message")
            .or_else(|| value.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("Request rejected");
        return Err(format!("Roblox Auto Setup (HTTP {code}) — {msg}"));
    }
    if !value.is_object() && path != "cancel" {
        return Err("Roblox returned an invalid Auto Setup response.".into());
    }
    Ok(value)
}

fn inline(len: usize) -> bool {
    len.div_ceil(3) <= AVATAR_SETUP_INLINE_BYTES / 4
}

fn payload(
    api: &CloudApi,
    bytes: &[u8],
    group: Option<u64>,
    opts: &Options,
    hash: Option<&str>,
) -> Result<Value, String> {
    let options = opts.payload();
    if inline(bytes.len()) {
        let owner = group.unwrap_or(api.session.profile.id);
        let mut body = json!({
            "model_binary":{"data":crate::mcp::base64(bytes),"permissions":{
                "ownerId":owner,"assetCreatorType":u8::from(group.is_some())
            }},
            "options":options
        });
        if let Some(hash) = hash {
            body["telemetry_metadata"] = json!({"asset_data_hash":hash});
        }
        Ok(body)
    } else {
        uploaded_payload(api, bytes, group, options)
    }
}

fn uploaded_payload(
    api: &CloudApi,
    bytes: &[u8],
    group: Option<u64>,
    options: Value,
) -> Result<Value, String> {
    let request = AssetUploadRequest {
        asset_type: "Model",
        display_name: "Auto-setup character model",
        description: "Auto-setup character model",
        group_id: group,
        asset_id: None,
        expected_price: None,
        filename: "model.rbxm",
        mime: "model/x-rbxm",
        bytes,
        resolve_image_id: false,
    };
    let id = api
        .upload_asset_ex_once(&request)
        .map_err(|_| {
            "Could not confirm the model upload. Check Creator Dashboard before retrying."
        })?
        .asset_id;
    Ok(json!({"model_asset":{"model_asset_id":id.to_string()},"options":options}))
}

// A completed Auto Setup job and a completed model upload have distinct IDs.
// Keep the creator from the reviewed input even after the snapshot is consumed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Retrieval {
    Server,
    Client { group: Option<u64> },
    UploadPending,
    Uploaded { asset: u64, expected: RigContents },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RigContents {
    parts: usize,
    cages: usize,
    faces: usize,
}

impl RigContents {
    fn read(dom: &WeakDom) -> Self {
        let count = |class: &str| dom.descendants().filter(|i| i.class == class).count();
        Self {
            parts: count("MeshPart"),
            cages: count("WrapTarget") + count("WrapLayer"),
            faces: count("FaceControls"),
        }
    }

    fn verify(self, dom: &WeakDom) -> Result<(), String> {
        let actual = Self::read(dom);
        if actual.parts != self.parts
            || actual.cages < self.cages
            || actual.faces < self.faces
            || generated_meshes(dom).count() != actual.parts + actual.cages
        {
            return Err("The uploaded avatar is missing generated parts, cages, facial controls or asset IDs.".into());
        }
        Ok(())
    }
}

enum Update {
    Progress(String),
    Job(String, Retrieval),
    Warning(String),
    Done(Result<WeakDom, String>),
}

struct Worker {
    stop: Arc<AtomicBool>,
    tx: mpsc::Sender<Update>,
    ctx: egui::Context,
}

impl Worker {
    fn send(&self, u: Update) {
        let _ = self.tx.send(u);
        self.ctx.request_repaint();
    }
    fn progress(&self, s: String) {
        self.send(Update::Progress(s))
    }
    fn check(&self) -> Result<(), String> {
        if self.stop.load(Ordering::Relaxed) {
            Err("Auto Setup stopped. Any uploaded assets remain on Roblox.".into())
        } else {
            Ok(())
        }
    }
    fn run(&self, api: &CloudApi, input: Input, opts: &Options) -> Result<WeakDom, String> {
        self.run_with_timing(
            api,
            input,
            opts,
            Duration::from_secs(AVATAR_SETUP_POLL_DELAY_S),
            Duration::from_secs(AVATAR_SETUP_POLL_INTERVAL_S),
        )
    }

    fn run_with_timing(
        &self,
        api: &CloudApi,
        input: Input,
        opts: &Options,
        delay: Duration,
        interval: Duration,
    ) -> Result<WeakDom, String> {
        self.check()?;
        let group = input.group;
        let (bytes, hash) = input.encode_for_setup(api, self)?;
        self.check()?;
        if !inline(bytes.len()) {
            self.progress("Uploading input model…".into());
        } else if let Some(Err(e)) = &hash {
            self.send(Update::Warning(format!("Character telemetry omitted. {e}")));
        }
        let hash_str = hash.and_then(Result::ok);
        let body = payload(api, &bytes, group, opts, hash_str.as_deref())?;
        self.check()?;
        self.progress("Starting Roblox Auto Setup…".into());
        let initial = request(api, "auto-setup", Some(body))?;
        let id = initial
            .get("job_id")
            .and_then(Value::as_str)
            .filter(|s| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            })
            .ok_or_else(|| failure(&initial))?
            .to_owned();
        let retrieval = if opts.client_import {
            Retrieval::Client { group }
        } else {
            Retrieval::Server
        };
        self.send(Update::Job(id.clone(), retrieval));
        self.poll(api, &id, retrieval, initial, delay, interval)
    }

    fn resume(&self, api: &CloudApi, id: &str, retrieval: Retrieval) -> Result<WeakDom, String> {
        self.check()?;
        match retrieval {
            Retrieval::Uploaded { asset, expected } => {
                self.download_model(api, asset, Some(expected))
            }
            Retrieval::UploadPending => Err(
                "Upload unconfirmed. Check Creator Dashboard before starting another job.".into(),
            ),
            Retrieval::Client { .. } | Retrieval::Server => {
                let current = request(api, &format!("auto-setup-assets?jobId={id}"), None)?;
                let interval = Duration::from_secs(AVATAR_SETUP_POLL_INTERVAL_S);
                self.poll(api, id, retrieval, current, interval, interval)
            }
        }
    }

    fn download_model(
        &self,
        api: &CloudApi,
        asset: u64,
        expected: Option<RigContents>,
    ) -> Result<WeakDom, String> {
        self.check()?;
        self.progress(format!("Downloading Roblox model {asset}…"));
        let (bytes, _) = api.download(asset, None).map_err(|_| {
            format!("Could not download model {asset}. Check your asset permissions.")
        })?;
        self.check()?;
        let mut dom = Document::decode(&bytes)?;
        let scripts: Vec<_> = dom
            .descendants()
            .filter(|i| doc::is_a(&i.class, "LuaSourceContainer"))
            .map(|i| i.referent())
            .collect();
        if !scripts.is_empty() {
            self.send(Update::Warning(
                "Removed scripts from the returned model.".into(),
            ));
        }
        for r in scripts {
            if dom.get_by_ref(r).is_some() {
                dom.destroy(r);
            }
        }
        if dom.root().children().len() != 1
            || !children(&dom, dom.root_ref()).any(|i| i.class == "Model")
            || !dom.descendants().any(|i| i.class == "MeshPart")
        {
            return Err("Roblox returned an empty or invalid avatar model.".into());
        }
        if let Some(expected) = expected {
            expected.verify(&dom)?;
        }
        self.progress(format!("Roblox model {asset} is ready."));
        Ok(dom)
    }

    fn import_result(
        &self,
        api: &CloudApi,
        id: &str,
        group: Option<u64>,
    ) -> Result<WeakDom, String> {
        self.progress("Downloading Auto Setup GLB…".into());
        let url = format!("{}{PATH}/result/{id}?fileType=glb", api.ep.apis);
        let (code, data) = api
            .session
            .fetch_auto_setup_result(&url)
            .map_err(|_| "Could not download the Auto Setup GLB.")?;
        if code != 200 {
            return Err(format!("Auto Setup GLB download failed (HTTP {code})."));
        }
        self.check()?;
        self.progress("Checking the generated rig…".into());
        let expected = RigContents::read(&glb::inspect(&data)?);
        self.check()?;
        // Send the complete scene once. Uploading individual static meshes
        // would discard skin weights, cage correspondence and facial poses.
        self.progress("Uploading the generated avatar to Roblox…".into());
        self.send(Update::Job(id.to_owned(), Retrieval::UploadPending));
        let request = AssetUploadRequest {
            asset_type: "Model",
            display_name: "Auto Setup",
            description: "Auto Setup character",
            group_id: group,
            asset_id: None,
            expected_price: None,
            filename: "avatar.glb",
            mime: "model/gltf-binary",
            bytes: &data,
            resolve_image_id: false,
        };
        let asset = api.upload_asset_ex_once(&request).map_err(|e| {
            format!("Could not confirm the generated avatar upload. Check Creator Dashboard before starting another job. {e}")
        })?.asset_id;
        let receipt = Retrieval::Uploaded { asset, expected };
        self.send(Update::Job(id.to_owned(), receipt));
        self.resume(api, id, receipt)
    }

    fn poll(
        &self,
        api: &CloudApi,
        id: &str,
        retrieval: Retrieval,
        mut status: Value,
        mut delay: Duration,
        interval: Duration,
    ) -> Result<WeakDom, String> {
        let deadline = Instant::now() + Duration::from_secs(AVATAR_SETUP_TIMEOUT_S);
        loop {
            if let Some(warnings) = status["warnings"].as_array() {
                for warning in warnings {
                    let text = warning
                        .as_str()
                        .or_else(|| warning["message"].as_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| warning.to_string());
                    self.send(Update::Warning(text));
                }
            }
            match status["job_status"].as_str() {
                Some("Completed") => {
                    self.check()?;
                    if let Retrieval::Client { group } = retrieval {
                        return self.import_result(api, id, group);
                    }
                    let field = &status["model_asset_id"];
                    let asset = field
                        .as_u64()
                        .or_else(|| {
                            let raw = field.as_str()?;
                            raw.parse()
                                .ok()
                                .or_else(|| rustudio_core::assets::asset_ref(raw).map(|a| a.id))
                        })
                        .filter(|n| *n > 0)
                        .ok_or("Roblox finished without a model asset.")?;
                    return self.download_model(api, asset, None);
                }
                Some("Created" | "Pending" | "Running" | "InProgress") => {
                    let p = &status["progress"];
                    let stage = p["progress_status"]
                        .as_str()
                        .unwrap_or("Waiting for Roblox");
                    let percent = p["progress_percentage"]
                        .as_f64()
                        .or_else(|| p["completion_percentage"]["starting"].as_f64());
                    self.progress(if let Some(n) = percent {
                        format!("{stage} · {n:.0}%")
                    } else if let Some(s) = status["estimated_wait_duration_seconds"].as_u64() {
                        format!("{stage} · estimated wait {s} seconds")
                    } else {
                        stage.to_string()
                    });
                }
                _ => return Err(failure(&status)),
            }
            let next = (Instant::now() + delay).min(deadline);
            while Instant::now() < next && !self.stop.load(Ordering::Relaxed) {
                std::thread::park_timeout(next.saturating_duration_since(Instant::now()));
            }
            if self.stop.load(Ordering::Relaxed) {
                request(api, "cancel", Some(json!({"job_id":id})))
                    .map_err(|e| format!("Cancellation could not be confirmed. {e}"))?;
                return Err("Cancellation requested. Uploaded assets remain on Roblox.".into());
            }
            if Instant::now() >= deadline {
                return Err(
                    "Timed out waiting for Roblox. The remote job may still finish.".into(),
                );
            }
            delay = interval;
            status = request(api, &format!("auto-setup-assets?jobId={id}"), None)?;
        }
    }
}

fn generated_meshes(dom: &WeakDom) -> impl Iterator<Item = (u64, bool)> + '_ {
    dom.descendants().filter_map(|i| {
        let keys = match i.class.as_str() {
            "MeshPart" => ["MeshContent", "MeshId"],
            "WrapTarget" | "WrapLayer" => ["CageMeshContent", "CageMeshId"],
            _ => return None,
        };
        let asset = keys
            .into_iter()
            .filter_map(|key| doc::content_string(i.properties.get(&ustr(key)).cloned()))
            .find_map(|uri| rustudio_core::assets::asset_ref(&uri))?;
        Some((asset.id, i.class == "MeshPart" && i.name == "Head"))
    })
}

fn failure(v: &Value) -> String {
    let message = v["message"]
        .as_str()
        .or_else(|| v["job_status"].as_str())
        .unwrap_or("Missing job information");
    format!("Roblox Auto Setup failed — {message}")
}

pub(super) struct Panel {
    document: u64,
    input: Option<Input>,
    options: Options,
    account: Option<(u64, String)>,
    lookup: Option<mpsc::Receiver<Result<(u64, String), String>>>,
    running: Option<(mpsc::Receiver<Update>, Arc<AtomicBool>, std::thread::Thread)>,
    status: String,
    job: Option<(String, Retrieval)>,
    error: Option<String>,
    warnings: Vec<String>,
    result: Option<WeakDom>,
}

impl Panel {
    pub(super) fn new(doc: &Document, r: Ref, ctx: egui::Context) -> Result<Self, String> {
        let input = Input::prepare(doc, r)?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx
                .send(service().map(|api| (api.session.profile.id, api.session.profile.display())));
            ctx.request_repaint();
        });
        Ok(Self {
            document: doc.id,
            input: Some(input),
            options: Options::default(),
            account: None,
            lookup: Some(rx),
            running: None,
            status: String::new(),
            job: None,
            error: None,
            warnings: vec![],
            result: None,
        })
    }
    fn start(&mut self, ctx: egui::Context) {
        let Some((uid, _)) = &self.account else {
            return;
        };
        let uid = *uid;
        let input = self.input.take();
        let resume = self.job.clone();
        self.error = None;
        let opts = self.options.clone();
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let job = Worker {
            ctx,
            tx,
            stop: stop.clone(),
        };
        self.status = if resume.is_some() {
            "Checking job…"
        } else {
            "Preparing character…"
        }
        .into();
        let thread = std::thread::spawn(move || {
            let result = service().and_then(|api| {
                if api.session.profile.id != uid {
                    return Err("The signed-in account changed. Review the selection again.".into());
                }
                if let Some((id, retrieval)) = resume {
                    job.resume(&api, &id, retrieval)
                } else {
                    job.run(&api, input.ok_or("Missing Auto Setup input.")?, &opts)
                }
            });
            // Invisible cage meshes are not fetched by the viewport. Queue
            // them with the render meshes so validation can read them too.
            if let Ok(dom) = &result {
                let mut head = None;
                for (id, is_head) in generated_meshes(dom) {
                    if job.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let _ = rustudio_core::assets::public_prefetch(id);
                    if is_head {
                        head = Some(id);
                    }
                }
                // Offer the authored controls on the first validation report.
                if let Some(id) = head.filter(|_| !job.stop.load(Ordering::Relaxed)) {
                    let _ = rustudio_core::assets::remote_cached(id);
                }
            }
            job.send(Update::Done(
                result.and_then(|dom| job.check().map(|_| dom)),
            ));
        });
        self.running = Some((rx, stop, thread.thread().clone()));
    }
    fn receive(&mut self) {
        if let Some(rx) = &self.lookup {
            match rx.try_recv() {
                Ok(Ok(info)) => self.account = Some(info),
                Ok(Err(e)) => self.error = Some(e),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.error = Some("Could not check your Roblox account.".into())
                }
                Err(mpsc::TryRecvError::Empty) => return,
            }
            self.lookup = None;
        }
        while let Some((rx, _, _)) = &self.running {
            match rx.try_recv() {
                Ok(Update::Progress(s)) => self.status = s,
                Ok(Update::Job(id, retrieval)) => self.job = Some((id, retrieval)),
                Ok(Update::Warning(w)) => {
                    if !self.warnings.contains(&w) {
                        self.warnings.push(w)
                    }
                }
                Ok(Update::Done(result)) => {
                    match result {
                        Ok(dom) => self.result = Some(dom),
                        Err(e) => self.error = Some(e),
                    }
                    self.running = None;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.error = Some("Auto Setup worker stopped.".into());
                    self.running = None;
                }
            }
        }
    }
    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        editable: Option<u64>,
    ) -> (bool, Option<WeakDom>) {
        self.receive();
        egui::Window::new("Roblox Auto Setup")
            .default_width(460.)
            .vscroll(true)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| self.contents(ui, editable == Some(self.document)))
            .and_then(|window| window.inner)
            .unwrap_or((true, None))
    }

    fn contents(&mut self, ui: &mut egui::Ui, same: bool) -> (bool, Option<WeakDom>) {
        let ctx = ui.ctx().clone();
        ui.set_max_width(460.);

        if !same {
            ui.label("Return to the original place in edit mode to continue.");
        }
        if let Some(input) = &self.input {
            ui.heading(&input.dom.get_by_ref(input.root).unwrap().name);
            ui.label("Roblox will process this copy and store generated assets. This can use Auto Setup quota.");
            ui.weak("Inputs over 25 MB after Base64 encoding also create a model asset.");
            if let Some((_, name)) = &self.account {
                ui.label(format!("Signed in as {name}"));
            } else if self.lookup.is_some() {
                ui.label("Checking Roblox sign-in…");
            }
            if let Some(group) = input.group {
                ui.label(format!("Assets will belong to group {group}."));
            }
            if !input.files.is_empty() {
                ui.strong(format!(
                    "Local files to upload first ({})",
                    input.files.len()
                ));
                egui::ScrollArea::vertical()
                    .max_height(118.)
                    .show(ui, |ui| {
                        for f in &input.files {
                            let label = f
                                .path()
                                .map(|p| p.display().to_string())
                                .unwrap_or_else(|| format!("Embedded asset • {}", f.name));
                            ui.label(label);
                        }
                    });
            }
            ui.separator();
            let o = &mut self.options;
            ui.horizontal(|ui| {
                ui.label("Avatar type");
                for name in ["Platform", "Development", "Unspecified"] {
                    ui.selectable_value(&mut o.avatar, name, name);
                }
            });
            ui.checkbox(&mut o.client_import, "Import and upload GLB in Rustudio")
                .on_hover_text("Download the generated GLB and upload it as a Roblox model instead of having the Auto Setup server create the model.");
            if o.client_import {
                ui.label("Rustudio will upload the generated model, meshes and textures to Roblox before insertion. This does not list them on Marketplace.");
            }
            ui.checkbox(&mut o.reduce, "Reduce triangle count");
            ui.checkbox(&mut o.extra_joints, "Additional R15 joints");
            ui.checkbox(&mut o.face, "Additional head processing");
            ui.checkbox(&mut o.decal, "Convert face decal to dynamic head");
            ui.checkbox(&mut o.stages, "Choose pipeline stages");
            if o.stages {
                ui.indent("pipeline", |ui| {
                    ui.checkbox(&mut o.cage, "Generate cages");
                    ui.checkbox(&mut o.split, "Split into R15 parts");
                    ui.checkbox(&mut o.facs, "Generate facial controls");
                    ui.checkbox(&mut o.improve, "Improve facial cages");
                });
            }
            ui.separator();
            if ui
                .add_enabled(
                    same && self.account.is_some(),
                    egui::Button::new("Send to Roblox"),
                )
                .clicked()
            {
                self.start(ctx.clone());
            }
        }
        if let Some((id, retrieval)) = &self.job {
            ui.label(format!("Job {id}"));
            if let Retrieval::Uploaded { asset, .. } = retrieval {
                ui.label(format!("Uploaded model {asset}"));
            }
        }
        if !self.status.is_empty() && self.error.is_none() {
            ui.label(&self.status);
        }
        for w in &self.warnings {
            ui.colored_label(ui.visuals().warn_fg_color, w);
        }
        if let Some(e) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        if let Some((_, stop, thread)) = &self.running {
            ui.horizontal(|ui| {
                ui.spinner();
                if stop.load(Ordering::Relaxed) {
                    ui.label("Cancelling…");
                } else if ui.button("Cancel job").clicked() {
                    stop.store(true, Ordering::Relaxed);
                    thread.unpark();
                }
            });
        } else {
            if self.result.is_some()
                && ui
                    .add_enabled(same, egui::Button::new("Insert result as a copy"))
                    .clicked()
            {
                return (false, self.result.take());
            }
            if self.error.is_some() {
                let retry = match &self.job {
                    None | Some((_, Retrieval::UploadPending)) => None,
                    Some((_, Retrieval::Uploaded { .. })) => Some("Retry model download"),
                    _ => Some("Check existing job again"),
                };
                if retry
                    .is_some_and(|label| ui.add_enabled(same, egui::Button::new(label)).clicked())
                {
                    self.start(ctx);
                }
            }
            if ui.button("Close").clicked() {
                return (false, None);
            }
        }
        (true, None)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use rustudio_account::{
        mock::{MockReply, MockServer},
        Cookie, Profile, Session,
    };
    use std::sync::atomic::AtomicUsize;
    fn client(server: &MockServer) -> CloudApi {
        CloudApi::new(
            Session::unchecked(
                Cookie::new("fake-auto-setup-cookie").unwrap(),
                Profile {
                    id: 123,
                    name: "test".into(),
                    display_name: "Test".into(),
                },
            ),
            Endpoints::mock(&server.base),
            None,
        )
    }
    fn worker() -> (Worker, mpsc::Receiver<Update>) {
        let (tx, rx) = mpsc::channel();
        (
            Worker {
                tx,
                ctx: Default::default(),
                stop: Default::default(),
            },
            rx,
        )
    }
    pub(super) fn source() -> (Document, Ref, Ref) {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.insert(
            dom.root_ref(),
            InstanceBuilder::new("Model").with_name("Character"),
        );
        let mesh = dom.insert(
            root,
            InstanceBuilder::new("MeshPart")
                .with_name("Head")
                .with_property(
                    "CFrame",
                    Variant::CFrame(
                        Xform {
                            pos: Vec3::new(-4., 5., 6.),
                            rot: Mat3::from_rotation_y(0.5),
                        }
                        .to_cframe(),
                    ),
                )
                .with_property("Size", Variant::Vector3(rv3(Vec3::ONE)))
                .with_property(
                    "MeshId",
                    Variant::ContentId(ContentId::from("rbxassetid://4321")),
                ),
        );
        dom.insert(
            dom.root_ref(),
            InstanceBuilder::new("Script").with_name("Unrelated"),
        );
        (Document::from_weak_dom(dom), root, mesh)
    }

    #[test]
    fn isolates_and_centers_the_selection_preserving_rotation() {
        let (mut d, root, part) = source();
        let original = frame(&d.dom, part, "CFrame");
        for r in [root, part] {
            let mut input = Input::prepare(&d, r).unwrap();
            input.center();
            assert!(input.files.is_empty());
            assert_eq!(input.dom.root().children(), &[input.root]);
            assert!(!input.dom.descendants().any(|i| i.class == "Script"));
            let centered = frame(
                &input.dom,
                named(&input.dom, input.root, "Head").unwrap(),
                "CFrame",
            );
            assert!(centered.pos.length() < 1e-5);
            assert_eq!(centered.rot, original.rot);
        }
        assert_eq!(frame(&d.dom, part, "CFrame").pos, original.pos);
        d.dom.insert(part, InstanceBuilder::new("ModuleScript"));
        assert!(Input::prepare(&d, root).is_err());
    }

    #[test]
    fn local_mesh_is_uploaded_only_for_the_reviewed_copy() {
        use rustudio_core::asset_import::{import_local_bytes, TargetKind};
        let mesh = import_local_bytes(
            "head.obj",
            b"v 0 0 0\nv 1 0 0\nv 0 1 1\nf 1 2 3\n",
            None,
            TargetKind::Workspace,
        )
        .unwrap();
        let mut source = Document::new_place();
        let root = source.try_paste_dom(mesh, source.default_parent(), "Import")[0];
        let (head, _) = Fit::load(&source, root, false).unwrap();
        let original = uri(&source, head, "MeshId");
        let input = Input::prepare(&source, head).unwrap();
        assert_eq!(input.files.len(), 1);
        let server=MockServer::start(Arc::new(|r| match r.path.as_str(){
            "/apis/assets/user-auth/v1/assets"=>MockReply::json(200,r#"{"done":true,"response":{"assetId":"800"}}"#),
            "/assetdelivery/v2/assetId/800"=>MockReply::json(200,&json!({"locations":[{"location":format!("http://{}/model",r.header("host").unwrap())}]}).to_string()),
            "/model"=>MockReply{status:200,headers:vec![],body:br#"<roblox version="4"><Item class="MeshPart"><Properties><Content name="MeshId"><url>rbxassetid://801</url></Content></Properties></Item></roblox>"#.to_vec()},
            _=>MockReply::json(404,"{}")
        })).unwrap();
        let bytes = input.encode(&client(&server), &worker().0).unwrap();
        let copy = Document::from_weak_dom(Document::decode(&bytes).unwrap());
        let part = copy
            .dom
            .descendants()
            .find(|p| p.class == "MeshPart")
            .unwrap()
            .referent();
        assert_eq!(uri(&copy, part, "MeshId"), "rbxassetid://801");
        assert_eq!(uri(&source, head, "MeshId"), original);
        assert_eq!(server.requests().len(), 3);
    }

    #[test]
    fn uploaded_model_uses_the_created_id_once() {
        let server = MockServer::start(Arc::new(|_| {
            MockReply::json(200, r#"{"done":true,"response":{"assetId":"8765"}}"#)
        }))
        .unwrap();
        let api = client(&server);
        let options = Options::default().payload();
        let body = uploaded_payload(&api, b"binary-model", None, options.clone()).unwrap();
        assert_eq!(
            body,
            json!({"model_asset":{"model_asset_id":"8765"},"options":options})
        );
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, "/apis/assets/user-auth/v1/assets");
        assert!(String::from_utf8_lossy(&requests[0].body).contains("binary-model"));
    }

    #[test]
    fn encoded_limit_and_creator_permissions() {
        assert!(inline(18_750_000));
        assert!(!inline(18_750_001));
        let server = MockServer::start(Arc::new(|_| MockReply::json(500, "{}"))).unwrap();
        let api = client(&server);
        for (group, owner, kind) in [(None, 123, 0), (Some(987), 987, 1)] {
            let body = payload(
                &api,
                b"foobar",
                group,
                &Options {
                    stages: true,
                    split: false,
                    ..Options::default()
                },
                Some("studio-hash"),
            )
            .unwrap();
            assert_eq!(body["telemetry_metadata"]["asset_data_hash"], "studio-hash");
            assert_eq!(body["model_binary"]["data"], "Zm9vYmFy");
            assert_eq!(
                body["model_binary"]["permissions"],
                json!({"ownerId":owner,"assetCreatorType":kind})
            );
            assert_eq!(
                body["options"]["pipelineStageSelect"]["enableR15Split"],
                false
            );
            assert_eq!(body["options"]["serverSideUpload"], true);
        }
        assert!(server.requests().is_empty());
    }

    #[test]
    fn created_pending_completed_preserves_rig_and_sanitizes_scripts() {
        let (d, root, _) = source();
        let input = Input::prepare(&d, root).unwrap();
        let mut output = input.dom.clone();
        shift(&mut output, -input.center);
        let head = named(&output, input.root, "Head").unwrap();
        output.insert(
            head,
            InstanceBuilder::new("WrapTarget").with_property(
                "CageMeshId",
                Variant::ContentId(ContentId::from("rbxassetid://4322")),
            ),
        );
        for class in ["FaceControls", "Bone", "Script"] {
            output.insert(head, InstanceBuilder::new(class));
        }
        let bytes = Document::from_weak_dom(output)
            .encode(&[input.root], false)
            .unwrap();
        let polls = AtomicUsize::new(0);
        let server=MockServer::start(Arc::new(move|req|{
            match req.path.as_str(){
                "/apis/avatar-auto-setup-api/v1/auto-setup"=>MockReply::json(200,r#"{"job_status":"Created","job_id":"abc-123"}"#),
                "/apis/avatar-auto-setup-api/v1/auto-setup-assets?jobId=abc-123" if polls.fetch_add(1,Ordering::Relaxed)==0=>
                    MockReply::json(200,r#"{"job_status":"Pending","progress":{"progress_status":"Caging","progress_percentage":55}}"#),
                "/apis/avatar-auto-setup-api/v1/auto-setup-assets?jobId=abc-123"=>MockReply::json(200,r#"{"job_status":"Completed","model_asset_id":"54321","warnings":["Check seams"]}"#),
                "/assetdelivery/v2/assetId/54321"=>MockReply::json(200,&json!({"locations":[{"location":format!("http://{}/model",req.header("host").unwrap())}]}).to_string()),
                "/model"=>MockReply{status:200,headers:vec![],body:bytes.clone()},
                _=>MockReply::json(404,"{}"),
            }
        })).unwrap();
        let api = client(&server);
        let (job, rx) = worker();
        let dom = job
            .run_with_timing(
                &api,
                input,
                &Options::default(),
                Duration::ZERO,
                Duration::ZERO,
            )
            .unwrap();
        for class in ["FaceControls", "WrapTarget", "Bone"] {
            assert!(dom.descendants().any(|i| i.class == class));
        }
        assert!(!dom.descendants().any(|i| i.class == "Script"));
        let mut queued = generated_meshes(&dom).collect::<Vec<_>>();
        queued.sort_unstable();
        assert_eq!(queued, [(4321, true), (4322, false)]);
        let head = named(&dom, dom.root().children()[0], "Head").unwrap();
        assert!(frame(&dom, head, "CFrame").pos.length() < 1e-5);
        let messages: Vec<_> = rx.try_iter().collect();
        assert!(messages
            .iter()
            .any(|x| matches!(x,Update::Progress(s) if s.contains("Caging"))));
        assert!(messages
            .iter()
            .any(|x| matches!(x,Update::Warning(s) if s=="Check seams")));
        let requests = server.requests();
        assert_eq!(requests.len(), 5);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(
            requests[0].header("robloxctx-authenticated-userid"),
            Some("123")
        );
        assert_eq!(requests[1].method, "GET");
        assert!(requests[4].header("cookie").is_none());
    }

    #[test]
    fn client_result_retries_only_the_glb_download() {
        let server = MockServer::start(Arc::new(|req| match req.path.as_str() {
            "/apis/avatar-auto-setup-api/v1/result/abc-123?fileType=glb" => {
                MockReply::json(200, "{}")
            }
            _ => MockReply::json(404, "{}"),
        }))
        .unwrap();
        let api = client(&server);
        let options = Options {
            client_import: true,
            ..Default::default()
        };
        let body = payload(&api, b"model", None, &options, None).unwrap();
        assert_eq!(body["options"]["serverSideUpload"], false);
        assert!(body.get("telemetry_metadata").is_none());
        let (job, _) = worker();
        for _ in 0..2 {
            let err = job
                .poll(
                    &api,
                    "abc-123",
                    Retrieval::Client { group: None },
                    json!({"job_status":"Completed"}),
                    Duration::ZERO,
                    Duration::ZERO,
                )
                .err()
                .unwrap();
            assert!(err.contains("invalid header"), "{err}");
        }
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert!(requests
            .iter()
            .all(|r| r.method == "GET" && r.header("cookie").is_some()));
    }

    fn head_glb() -> Vec<u8> {
        let mesh = rustudio_core::mesh::MeshData {
            positions: vec![Vec3::ZERO, Vec3::X, Vec3::ONE],
            normals: vec![Vec3::Z; 3],
            uvs: vec![glam::Vec2::ZERO; 3],
            colors: vec![],
            colors_tint: false,
            projection_tags: vec![],
            min: Vec3::ZERO,
            max: Vec3::ONE,
            skin: None,
        };
        crate::mesh_export::local_mesh_pack_glb(&[("Head_Geo", &mesh), ("Head_OuterCage", &mesh)])
            .unwrap()
    }

    fn upload_and_resume(glb: Vec<u8>, model: Vec<u8>, group: Option<u64>) -> WeakDom {
        let response = glb.clone();
        let attempts = AtomicUsize::new(0);
        let server = MockServer::start(Arc::new(move |r| {
            match r.path.as_str() {
            "/apis/avatar-auto-setup-api/v1/auto-setup-assets?jobId=abc" =>
                MockReply::json(200, r#"{"job_status":"Completed","model_asset_id":0}"#),
            "/apis/avatar-auto-setup-api/v1/result/abc?fileType=glb" =>
                MockReply { status: 200, headers: vec![], body: response.clone() },
            "/apis/assets/user-auth/v1/assets" =>
                MockReply::json(200, r#"{"done":true,"response":{"assetId":"789"}}"#),
            "/assetdelivery/v2/assetId/789" if attempts.fetch_add(1, Ordering::Relaxed) == 0 =>
                MockReply::json(403, "{}"),
            "/assetdelivery/v2/assetId/789" => MockReply::json(200, &json!({
                "locations":[{"location":format!("http://{}/result", r.header("host").unwrap())}]
            }).to_string()),
            "/result" => MockReply { status: 200, headers: vec![], body: model.clone() },
            _ => MockReply::json(404, "{}"),
        }
        }))
        .unwrap();
        let (job, rx) = worker();
        let api = client(&server);
        let err = job
            .resume(&api, "abc", Retrieval::Client { group })
            .err()
            .unwrap();
        assert!(err.contains("download model 789"), "{err}");
        let states: Vec<_> = rx
            .try_iter()
            .filter_map(|u| match u {
                Update::Job(id, state) if id == "abc" => Some(state),
                _ => None,
            })
            .collect();
        assert!(matches!(
            states.as_slice(),
            [
                Retrieval::UploadPending,
                Retrieval::Uploaded { asset: 789, .. }
            ]
        ));
        let dom = job.resume(&api, "abc", states[1]).unwrap();
        let requests = server.requests();
        assert_eq!(requests.iter().filter(|r| r.method == "POST").count(), 1);
        let upload = &requests[2];
        assert_eq!(upload.path, "/apis/assets/user-auth/v1/assets");
        let form = String::from_utf8_lossy(&upload.body);
        let creator = match group {
            Some(id) => format!(r#""groupId":"{id}""#),
            None => r#""userId":"123""#.to_owned(),
        };
        assert!(
            form.contains(&creator)
                && form.contains("avatar.glb")
                && form.contains("model/gltf-binary")
        );
        let start = upload.body.windows(4).position(|w| w == b"glTF").unwrap();
        assert_eq!(&upload.body[start..start + glb.len()], glb);
        assert!(requests[3..]
            .iter()
            .all(|r| r.path.starts_with("/assetdelivery/") || r.path == "/result"));
        dom
    }

    #[test]
    fn client_upload_uses_reviewed_owner_and_retries_only_delivery() {
        let (doc, root, _) = source();
        let mut input = Input::prepare(&doc, root).unwrap();
        let part = named(&input.dom, input.root, "Head").unwrap();
        let cage = input.dom.insert(
            part,
            InstanceBuilder::new("WrapTarget").with_property(
                "CageMeshId",
                Variant::ContentId(ContentId::from("rbxassetid://4322")),
            ),
        );
        let expected = RigContents::read(&input.dom);
        let model = Document::from_weak_dom(input.dom.clone())
            .encode(&[input.root], false)
            .unwrap();
        for group in [None, Some(984)] {
            let dom = upload_and_resume(head_glb(), model.clone(), group);
            expected.verify(&dom).unwrap();
        }
        input.dom.get_by_ref_mut(cage).unwrap().properties.clear();
        assert!(expected.verify(&input.dom).is_err());
        input.dom.destroy(cage);
        assert!(expected.verify(&input.dom).is_err());
    }

    #[test]
    fn uncertain_client_upload_is_never_replayed() {
        let glb = head_glb();
        let server = MockServer::start(Arc::new(move |r| match r.method.as_str() {
            "GET" => MockReply {
                status: 200,
                headers: vec![],
                body: glb.clone(),
            },
            _ => MockReply::json(503, "{}"),
        }))
        .unwrap();
        let (job, rx) = worker();
        let api = client(&server);
        let error = job.import_result(&api, "abc", None).err().unwrap();
        assert!(error.contains("Creator Dashboard"), "{error}");
        assert!(rx
            .try_iter()
            .any(|u| matches!(u, Update::Job(_, Retrieval::UploadPending))));
        assert!(job.resume(&api, "abc", Retrieval::UploadPending).is_err());
        assert_eq!(server.requests().len(), 2);
    }

    #[test]
    #[ignore = "replay a saved mannequin GLB and its uploaded Roblox model with a loopback server"]
    fn saved_client_upload() {
        let (Some(glb), Some(model)) = (
            std::env::var_os("RUSTUDIO_AUTO_SETUP_GLB"),
            std::env::var_os("RUSTUDIO_AUTO_SETUP_UPLOADED"),
        ) else {
            return;
        };
        let dom = upload_and_resume(
            std::fs::read(glb).unwrap(),
            std::fs::read(model).unwrap(),
            None,
        );
        assert_eq!(generated_meshes(&dom).count(), 30);
        assert_eq!(
            RigContents::read(&dom),
            RigContents {
                parts: 15,
                cages: 15,
                faces: 1
            }
        );
    }

    #[test]
    fn cancel_and_failures_never_create_another_job() {
        let server = MockServer::start(Arc::new(|r| {
            if r.path.ends_with("/cancel") {
                MockReply::json(200, "{}")
            } else {
                MockReply::json(403, r#"{"errors":[{"message":"Access denied"}]}"#)
            }
        }))
        .unwrap();
        let api = client(&server);
        let (job, _) = worker();
        let poll = |v| {
            job.poll(
                &api,
                "test-id",
                Retrieval::Server,
                v,
                Duration::ZERO,
                Duration::ZERO,
            )
            .err()
            .unwrap()
        };
        assert!(poll(json!({"job_status":"Failed","message":"No mesh"})).contains("No mesh"));
        assert!(poll(json!({"job_status":"Completed"})).contains("without a model"));
        assert!(poll(json!({"job_status":"Pending"})).contains("Access denied"));
        job.stop.store(true, Ordering::Relaxed);
        assert!(poll(json!({"job_status":"Created"})).contains("Cancellation requested"));
        let reqs = server.requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[1].path, "/apis/avatar-auto-setup-api/v1/cancel");
        assert_eq!(
            serde_json::from_slice::<Value>(&reqs[1].body).unwrap(),
            json!({"job_id":"test-id"})
        );
    }
}
