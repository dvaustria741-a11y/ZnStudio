//! Submit a reviewed immutable avatar item to Roblox. The upload fee is
//! distinct from the later publishing advance and sale configuration.
use super::*;
use rustudio_account::{cloud::AssetUploadRequest, CloudApi, Endpoints};
use serde_json::{json, Value};
use std::{sync::mpsc, time::Duration};

const ITEMS: &str = "https://itemconfiguration.roblox.com/v1";
struct Part {
    kind: String,
    bytes: Vec<u8>,
}
struct Item {
    kind: String,
    bundle: bool,
    name: String,
    description: String,
    group: Option<u64>,
    parts: Vec<Part>,
    scale: Option<Value>,
    colors: Option<Value>,
}

fn package(doc: &Document, refs: &[Ref], folder: bool) -> Result<Vec<u8>, String> {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let target = if folder {
        dom.insert(
            root,
            InstanceBuilder::new("Folder").with_name("R15ArtistIntent"),
        )
    } else {
        root
    };
    for p in doc.dom.clone_multiple_into_external(refs, &mut dom) {
        dom.transfer_within(p, target);
    }
    // Strip rig connections, which may refer to objects outside the package.
    let joints: Vec<_> = dom
        .descendants()
        .filter(|i| doc::is_a(&i.class, "JointInstance") || i.class == "WeldConstraint")
        .map(|i| i.referent())
        .collect();
    for r in joints {
        if dom.get_by_ref(r).is_some() {
            dom.destroy(r);
        }
    }
    for i in dom.descendants() {
        if !matches!(
            i.class.as_str(),
            "DataModel"
                | "Folder"
                | "Accessory"
                | "MeshPart"
                | "Attachment"
                | "Bone"
                | "WrapTarget"
                | "WrapLayer"
                | "SurfaceAppearance"
                | "FaceControls"
                | "Decal"
                | "StringValue"
                | "Vector3Value"
                | "Configuration"
                | "CFrameValue"
                | "ObjectValue"
                | "NumberValue"
                | "IntValue"
                | "BoolValue"
        ) {
            return Err(format!(
                "Remove {} ({}) before submission.",
                i.name, i.class
            ));
        }
    }
    if folder {
        let fixed = dom.clone_within(target);
        dom.get_by_ref_mut(fixed).unwrap().name = "R15Fixed".into();
        dom.transfer_within(fixed, root);
        dom.insert(root, InstanceBuilder::new("Folder").with_name("R6"));
    }
    let parts: Vec<_> = dom
        .descendants()
        .filter(|i| i.class == "MeshPart")
        .map(|i| i.referent())
        .collect();
    for part in parts {
        dom.get_by_ref_mut(part)
            .unwrap()
            .properties
            .remove(&ustr("CollisionFidelity"));
    }
    let refs = dom.root().children().to_vec();
    let d = Document::from_weak_dom(dom);
    if !rustudio_core::local_assets::scan(&d.save_snapshot_async()).is_empty() {
        return Err("Resolve the remaining local dependencies in Local Assets.".into());
    }
    d.encode(&refs, false)
}

impl Item {
    fn prepare(doc: &Document, r: Ref) -> Result<Self, String> {
        let report = validation::check(doc, r);
        if report.local || !report.errors.is_empty() {
            return Err("Fix local validation errors and upload local assets first.".into());
        }
        let i = doc.dom.get_by_ref(r).ok_or("Item removed.")?;
        let mut item = Self {
            kind: String::new(),
            bundle: i.class != "Accessory",
            name: i.name.clone(),
            description: String::new(),
            group: None,
            parts: vec![],
            scale: None,
            colors: None,
        };
        if !item.bundle {
            let (_, f) = Fit::load(doc, r, false)?;
            let name = &f.category().name;
            match name.as_str() {
                "LeftShoe" | "RightShoe" => {
                    return Err(
                        "Group the left and right shoes in a Model, then validate the pair.".into(),
                    )
                }
                "Eyebrow" | "Eyelash" => return Err(
                    "Group this accessory and a dynamic Head in a Model, then validate the model."
                        .into(),
                ),
                _ => {}
            }
            item.kind = if name == "Hat" {
                name.clone()
            } else {
                format!("{name}Accessory")
            };
            item.parts.push(Part {
                kind: item.kind.clone(),
                bytes: package(doc, &[r], false)?,
            });
        } else {
            let (kind, accessories) = validation::bundle(doc, r);
            item.kind = kind.into();
            for (a, name) in accessories {
                item.parts.push(Part {
                    kind: format!("{name}Accessory"),
                    bytes: package(doc, &[a], false)?,
                });
            }
            if kind == "Shoes" {
                return Ok(item);
            }
            for rule in &RULES.bodies {
                if kind == "DynamicHead" && rule.name != "DynamicHead" {
                    continue;
                }
                let refs = if i.class == "MeshPart" {
                    vec![r]
                } else {
                    rule.parts
                        .keys()
                        .map(|n| named(&doc.dom, r, n).ok_or_else(|| format!("Missing {n}.")))
                        .collect::<Result<Vec<_>, _>>()?
                };
                item.parts.push(Part {
                    kind: rule.name.clone(),
                    bytes: package(doc, &refs, rule.name != "DynamicHead")?,
                });
            }
            if let Some(h) = doc.find_child(r, "Humanoid") {
                let scalar = |n: &str, default: f32| {
                    named(&doc.dom, h, n)
                        .and_then(|v| doc::f32_of(doc.prop(v, "Value")))
                        .unwrap_or(default)
                };
                item.scale = Some(
                    json!({"height":scalar("BodyHeightScale",1.),"width":scalar("BodyWidthScale",1.),"head":scalar("HeadScale",1.),"bodyType":scalar("BodyTypeScale",0.),"proportion":scalar("BodyProportionScale",0.)}),
                );
            }
            if let Some(c) = doc.find_child(r, "BodyColors") {
                let mut colors = json!({});
                for part in [
                    "Head", "Torso", "LeftArm", "RightArm", "LeftLeg", "RightLeg",
                ] {
                    let key = format!("{part}Color3");
                    if let Some(Variant::Color3(v)) = doc.prop(c, &key) {
                        let rgb = [v.r, v.g, v.b].map(|v| (v * 255.).round() as u8);
                        colors[format!("{}{}", key[..1].to_lowercase(), &key[1..])] =
                            json!(format!("{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]));
                    }
                }
                item.colors = Some(colors);
            }
        }
        Ok(item)
    }
    fn request<'a>(
        &'a self,
        part: &'a Part,
        name: &'a str,
        price: Option<u64>,
    ) -> AssetUploadRequest<'a> {
        AssetUploadRequest {
            asset_type: &part.kind,
            display_name: name,
            description: &self.description,
            group_id: self.group,
            asset_id: None,
            expected_price: price,
            filename: "item.rbxm",
            mime: "model/x-rbxm",
            bytes: &part.bytes,
            resolve_image_id: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Quote {
    user: u64,
    account: String,
    group: Option<u64>,
    fee: u64,
}
struct Service<'a> {
    api: CloudApi,
    items: &'a str,
}
fn service() -> Result<Service<'static>, String> {
    Ok(Service {
        api: CloudApi::new(
            crate::save_to_roblox::open_session()?.with_timeout(Duration::from_secs(60)),
            Endpoints::default(),
            None,
        ),
        items: ITEMS,
    })
}
fn opaque(v: &Value) -> Result<String, String> {
    let id = v
        .as_str()
        .map(str::to_owned)
        .or_else(|| v.as_u64().map(|n| n.to_string()))
        .unwrap_or_default();
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err("Missing or invalid Roblox operation ID.".into());
    }
    Ok(id)
}
impl Service<'_> {
    fn call(&self, path: &str, payload: Option<Value>) -> Result<Value, String> {
        let url = format!("{}{path}", self.items);
        let session = &self.api.session;
        let (status, body) = match payload {
            Some(body) => session.post_csrf_with_timeout(
                &url,
                "application/json",
                body.to_string().as_bytes(),
                &[],
                Some(Duration::from_secs(60)),
            ),
            None => session.get(&url),
        }
        .map_err(|_| {
            "Could not reach Roblox. Check the Creator Dashboard before retrying a submission."
        })?;
        let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        if !(200..300).contains(&status) {
            let msg = value
                .pointer("/errors/0/message")
                .or_else(|| value.get("message"))
                .and_then(Value::as_str)
                .filter(|s| !session.cookie().appears_in(s))
                .unwrap_or("Request rejected");
            return Err(format!(
                "Roblox HTTP {status} — {}",
                msg.chars().take(280).collect::<String>()
            ));
        }
        if !value.is_object() {
            return Err("Invalid Roblox response.".into());
        }
        Ok(value)
    }
    fn quote(&self, item: &Item) -> Result<Quote, String> {
        let key = if item.bundle {
            "bundleType"
        } else {
            "assetType"
        };
        let mut path = format!("/items/upload-fee?{key}={}", item.kind);
        if let Some(g) = item.group {
            path.push_str(&format!("&groupId={g}"));
        }
        let v = self.call(&path, None)?;
        let fee = v["price"]
            .as_u64()
            .ok_or("Roblox did not return an upload fee.")?;
        if v["canAfford"] != true {
            return Err(format!(
                "Roblox did not confirm sufficient funds for the {fee} Robux fee."
            ));
        }
        let profile = &self.api.session.profile;
        Ok(Quote {
            user: profile.id,
            account: profile.display(),
            group: item.group,
            fee,
        })
    }
    fn submit(&self, item: &Item, quote: &Quote) -> Result<u64, String> {
        if self.quote(item)? != *quote {
            return Err("The account or fee changed. Request a new quote.".into());
        }
        if !item.bundle {
            let out = self
                .api
                .upload_asset_ex_once(&item.request(&item.parts[0], &item.name, Some(quote.fee)))
                .map_err(|e| e.0)?;
            return Ok(out.asset_id);
        }
        let mut quantities = json!({});
        for p in &item.parts {
            quantities[&p.kind] = json!(1);
        }
        let mut input = json!({
            "bundleType":item.kind, "bundleName":item.name, "bundleDescription":item.description,
            "assetQuantities":quantities, "isEmissive":false
        });
        if let Some(g) = item.group {
            input["groupId"] = json!(g);
        }
        if let Some(v) = &item.scale {
            input["bodyScale"] = v.clone();
        }
        if let Some(v) = &item.colors {
            input["bodyColorSet"] = v.clone();
        }
        let context = self.call("/bundles/create-context", Some(input))?;
        let op = opaque(&context["operationId"])?;
        let mut ids = vec![];
        for p in &item.parts {
            let name = format!("{} - {}", item.name, p.kind);
            let id = self
                .api
                .upload_avatar_part(&op, &item.request(p, &name, None))
                .map_err(|e| {
                    format!(
                        "{} — {}. Bundle operation {op}. Completed parts {ids:?}",
                        p.kind, e.0
                    )
                })?;
            ids.push(id);
        }
        let result = self
            .call(
                "/bundles",
                Some(json!({
                    "bundleType":item.kind, "name":item.name, "description":item.description,
                    "assetIds":ids, "operationId":op, "agreedCreationFee":quote.fee
                })),
            )
            .map_err(|e| format!("{e} Bundle operation {op}. Completed parts {ids:?}"))?;
        let status = opaque(&result["creationStatusId"])?;
        for attempt in 0..60 {
            if attempt != 0 {
                std::thread::sleep(Duration::from_secs(2));
            }
            let v = self
                .call(&format!("/bundles/status/{status}"), None)
                .map_err(|e| format!("{e} Bundle status {status}."))?;
            match v["status"].as_u64() {
                Some(1) => continue,
                Some(2) => {
                    return v["bundleId"]
                        .as_u64()
                        .or_else(|| v["bundleId"].as_str()?.parse().ok())
                        .filter(|n| *n > 0)
                        .ok_or_else(|| format!("No bundle ID returned. Status {status}"))
                }
                code => {
                    let detail = match code {
                        Some(3) => "Validation failed",
                        Some(4) => "Insufficient funds",
                        Some(5) => "Creation failed",
                        Some(6) => "Creation fee changed",
                        _ => "Unknown Roblox response",
                    };
                    return Err(format!("{detail}. Bundle status {status}."));
                }
            }
        }
        Err(format!("Bundle status still pending. Check the Creator Dashboard before retrying. Status {status}"))
    }
}

enum Response {
    Fee(Quote),
    Submitted(u64),
}
pub(super) struct Review {
    item: std::sync::Arc<Item>,
    group: String,
    fee: Option<Quote>,
    confirmed: bool,
    waiting: Option<mpsc::Receiver<Result<Response, String>>>,
    sent: bool,
    result: Option<u64>,
    error: Option<String>,
}
impl Review {
    pub fn new(doc: &Document, r: Ref) -> Result<Self, String> {
        Ok(Self {
            item: std::sync::Arc::new(Item::prepare(doc, r)?),
            group: String::new(),
            fee: None,
            confirmed: false,
            waiting: None,
            sent: false,
            result: None,
            error: None,
        })
    }
    fn run(&mut self, ctx: &egui::Context, quote: Option<Quote>) {
        let (tx, rx) = mpsc::channel();
        self.waiting = Some(rx);
        self.sent = quote.is_some();
        self.error = None;
        let ctx = ctx.clone();
        let item = self.item.clone();
        std::thread::spawn(move || {
            let res = service().and_then(|s| match quote {
                None => s.quote(&item).map(Response::Fee),
                Some(q) => s.submit(&item, &q).map(Response::Submitted),
            });
            drop(item);
            let _ = tx.send(res);
            ctx.request_repaint();
        });
    }
    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        if let Some(rx) = &self.waiting {
            match rx.try_recv() {
                Ok(msg) => {
                    self.waiting = None;
                    match msg {
                        Ok(Response::Fee(q)) => self.fee = Some(q),
                        Ok(Response::Submitted(id)) => self.result = Some(id),
                        Err(e) => self.error = Some(e),
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.waiting = None;
                    self.error = Some("Marketplace worker stopped.".into());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let mut keep = true;
        egui::Window::new("Marketplace submission")
            .default_width(450.)
            .collapsible(false)
            .vscroll(true)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| keep = self.contents(ui, ctx));
        keep
    }
    fn contents(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) -> bool {
        ui.set_max_width(450.);
        ui.heading(format!(
            "{} • {}",
            self.item.kind,
            if self.item.bundle {
                "Bundle"
            } else {
                "Accessory"
            }
        ));
        ui.label(
            "This snapshot includes only the item and parts listed below. Reopen to include edits.",
        );
        for p in &self.item.parts {
            ui.label(format!("{}   •   {} bytes", p.kind, p.bytes.len()));
        }
        ui.separator();
        if let Some(e) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
            if self.sent {
                ui.label("Check the Creator Dashboard before submitting again. An upload may have completed.");
            }
        }
        if let Some(id) = self.result {
            ui.strong(format!("Submitted {} • ID {id}", self.item.name));
            ui.label("Check moderation and configure sale and publishing separately.");
            let kind = if self.item.bundle {
                "bundle"
            } else {
                "catalog"
            };
            ui.hyperlink_to(
                "View in Creator Dashboard",
                format!("https://create.roblox.com/dashboard/creations/{kind}/{id}/configure"),
            );
        } else if self.waiting.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(if self.sent {
                    "Submitting to Roblox… Keep Rustudio open."
                } else {
                    "Checking the upload fee…"
                });
            });
        } else if !self.sent {
            if let Some(q) = &self.fee {
                ui.strong(&self.item.name);
                ui.label(&self.item.description);
                ui.label(format!("Signed in as {} ({})", q.account, q.user));
                ui.label(
                    self.item
                        .group
                        .map(|g| format!("Creator group {g}"))
                        .unwrap_or_else(|| "Creator is the signed-in user.".into()),
                );
                ui.strong(format!("Upload fee   {} Robux", q.fee));
                ui.checkbox(
                    &mut self.confirmed,
                    "I have the rights to this item and approve the upload and fee.",
                );
                let quote = q.clone();
                ui.horizontal(|ui| {
                    if ui.button("Edit details").clicked() {
                        self.fee = None;
                        self.confirmed = false;
                    }
                    if ui
                        .add_enabled(
                            self.confirmed,
                            egui::Button::new(format!("Submit for {} Robux", quote.fee)),
                        )
                        .clicked()
                    {
                        self.run(ctx, Some(quote));
                    }
                });
            } else if let Some(item) = std::sync::Arc::get_mut(&mut self.item) {
                ui.label("Item name");
                ui.text_edit_singleline(&mut item.name);
                ui.label("Description");
                ui.text_edit_multiline(&mut item.description);
                ui.label("Creator group ID (leave blank for your account)");
                ui.text_edit_singleline(&mut self.group);
                item.group = self.group.trim().parse::<u64>().ok().filter(|v| *v != 0);
                let valid = !item.name.trim().is_empty()
                    && (self.group.trim().is_empty() || item.group.is_some());
                if ui
                    .add_enabled(valid, egui::Button::new("Check upload fee"))
                    .clicked()
                {
                    self.run(ctx, None);
                }
            }
        }
        ui.hyperlink_to(
            "Marketplace requirements and fees",
            "https://create.roblox.com/docs/marketplace/publish-to-marketplace",
        );
        self.waiting.is_some() || !ui.button("Close").clicked()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustudio_account::{
        mock::{MockReply, MockServer},
        Cookie, Profile, Session,
    };
    use std::sync::Arc;

    fn server() -> MockServer {
        MockServer::start(Arc::new(|r| {
            let reply = match r.path.as_str() {
                "/items/upload-fee?assetType=Hat"
                | "/items/upload-fee?bundleType=DynamicHead"
                | "/items/upload-fee?bundleType=DynamicHead&groupId=42" => {
                    r#"{"price":750,"canAfford":true}"#
                }
                "/bundles/create-context" => r#"{"operationId":"test-op"}"#,
                "/apis/assets/user-auth/v1/assets" => {
                    r#"{"done":true,"response":{"assetId":"1234"}}"#
                }
                "/bundles" => r#"{"creationStatusId":"test-status"}"#,
                "/bundles/status/test-status" => r#"{"status":2,"bundleId":77}"#,
                _ => return MockReply::json(404, "{}"),
            };
            MockReply::json(200, reply)
        }))
        .unwrap()
    }
    fn client(server: &MockServer) -> Service<'_> {
        let session = Session::unchecked(
            Cookie::new("mock-session-not-a-real-cookie").unwrap(),
            Profile {
                id: 88,
                name: "builder".into(),
                display_name: "Builder".into(),
            },
        );
        Service {
            api: CloudApi::new(session, Endpoints::mock(&server.base), None),
            items: &server.base,
        }
    }
    fn item(bundle: bool) -> Item {
        let kind = if bundle { "DynamicHead" } else { "Hat" }.to_string();
        Item {
            parts: vec![Part {
                kind: kind.clone(),
                bytes: b"test item".to_vec(),
            }],
            kind,
            bundle,
            name: "Test".into(),
            description: "Test description".into(),
            group: None,
            scale: None,
            colors: None,
        }
    }

    #[test]
    fn changed_fee_or_account_prevents_submission() {
        let server = server();
        let s = client(&server);
        let item = item(false);
        let mut q = s.quote(&item).unwrap();
        q.fee += 1;
        assert!(s.submit(&item, &q).is_err());
        q.fee -= 1;
        q.user += 1;
        assert!(s.submit(&item, &q).is_err());
        q.user -= 1;
        q.group = Some(42);
        assert!(s.submit(&item, &q).is_err());
        assert!(server.requests().iter().all(|r| r.method == "GET"));
    }

    #[test]
    fn accessory_submission_uses_avatar_type_and_agreed_fee() {
        let server = server();
        let s = client(&server);
        let item = item(false);
        let q = s.quote(&item).unwrap();
        assert_eq!(s.submit(&item, &q).unwrap(), 1234);
        let requests = server.requests();
        assert_eq!(requests.len(), 3);
        let body = String::from_utf8_lossy(&requests[2].body);
        for field in [
            r#""assetType":"Hat""#,
            r#""expectedPrice":750"#,
            r#""userId":"88""#,
            "test item",
        ] {
            assert!(body.contains(field), "{body}");
        }
    }

    #[test]
    fn head_submission_links_part_and_polls_bundle() {
        let server = server();
        let s = client(&server);
        let mut item = item(true);
        item.group = Some(42);
        let q = s.quote(&item).unwrap();
        assert_eq!(q.group, Some(42));
        assert_eq!(s.submit(&item, &q).unwrap(), 77);
        let requests = server.requests();
        assert_eq!(
            requests[0].path,
            "/items/upload-fee?bundleType=DynamicHead&groupId=42"
        );
        assert_eq!(
            requests[1].path,
            "/items/upload-fee?bundleType=DynamicHead&groupId=42"
        );
        let context: Value = serde_json::from_slice(&requests[2].body).unwrap();
        assert_eq!(context["assetQuantities"], json!({"DynamicHead":1}));
        assert_eq!(context["groupId"], 42);
        assert_eq!(requests[3].header("x-parent-operation-id"), Some("test-op"));
        let body: Value = serde_json::from_slice(&requests[4].body).unwrap();
        assert_eq!(body["assetIds"], json!([1234]));
        assert_eq!(body["operationId"], "test-op");
        assert_eq!(body["agreedCreationFee"], 750);
        assert_eq!(requests[5].method, "GET");
    }

    #[test]
    fn limb_package_has_both_r15_folders_without_motors() {
        let mut d = Document::new_place();
        let p = d.dom.insert(
            d.default_parent(),
            InstanceBuilder::new("MeshPart")
                .with_name("RightHand")
                .with_child(InstanceBuilder::new("Motor6D")),
        );
        let dom = Document::decode(&package(&d, &[p], true).unwrap()).unwrap();
        for (name, count) in [("R15ArtistIntent", 1), ("R15Fixed", 1), ("R6", 0)] {
            let folder = named(&dom, dom.root_ref(), name).unwrap();
            assert_eq!(children(&dom, folder).count(), count);
        }
        assert!(!dom.descendants().any(|i| i.class == "Motor6D"));
        assert!(d.find_child(p, "Motor6D").is_some());
    }
}
