//! On-demand checks only. Never equate an uncached asset with a passing check.
use super::*;
use rustudio_core::{assets, mesh, texture};

fn texture_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if let Ok(reader) = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format() {
        if let Ok(dims) = reader.into_dimensions() {
            return Some(dims);
        }
    }
    // KTX2 header: 12-byte identifier, vkFormat (u32), typeSize (u32), pixelWidth (u32), pixelHeight (u32).
    if bytes.len() >= 28 && &bytes[..12] == b"\xABKTX 20\xBB\r\n\x1A\n" {
        let w = u32::from_le_bytes(bytes[20..24].try_into().ok()?);
        let h = u32::from_le_bytes(bytes[24..28].try_into().ok()?);
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }
    texture::decode_with_orig_size(bytes, 0)
        .ok()
        .map(|(_, [w, h])| (w, h))
}

fn part_scale_type(doc: &Document, p: Ref) -> Option<String> {
    named(&doc.dom, p, "AvatarPartScaleType").and_then(|v| match doc.prop(v, "Value") {
        Some(Variant::String(s)) if SCALE_TYPES.contains(&s.as_str()) => Some(s),
        _ => None,
    })
}

#[derive(Default)]
pub(super) struct Report {
    pub errors: Vec<String>,
    pub notes: Vec<String>,
    pub triangles: usize,
    pub meshes: usize,
    pub local: bool,
    pub expressions: Vec<String>,
}

impl Report {
    fn bytes(&mut self, doc: &Document, r: Ref, key: &str) -> Option<Vec<u8>> {
        let id = uri(doc, r, key);
        let name = &doc.dom.get_by_ref(r)?.name;
        if id.is_empty() || id == "rbxassetid://0" {
            self.errors.push(format!("{name} needs {key}."));
            return None;
        }
        if assets::asset_ref(&id).is_none_or(|a| assets::local_store_path(a.id).is_some()) {
            self.local = true;
        }
        let bytes = assets::place_content_ok(&id)
            .then(|| assets::cached_bytes(&id, doc.path.as_deref().and_then(|p| p.parent())))
            .flatten();
        if bytes.is_none() {
            self.notes.push(format!(
                "{name}.{key} is unavailable locally and was not checked."
            ))
        }
        bytes
    }
    fn geometry(&mut self, doc: &Document, r: Ref, key: &str) -> Option<mesh::MeshData> {
        let bytes = self.bytes(doc, r, key)?;
        match mesh::parse(&bytes) {
            Ok(m) if !m.positions.is_empty() && m.positions.iter().all(|p| p.is_finite()) => {
                Some(m)
            }
            _ => {
                self.errors
                    .push(format!("Could not read valid geometry for {key}."));
                None
            }
        }
    }
    fn part(&mut self, doc: &Document, p: Ref, max_texture: u32) -> Option<mesh::MeshData> {
        let name = &doc.dom.get_by_ref(p).unwrap().name;
        if !doc.class_of(p).is_some_and(|c| c == "MeshPart") {
            self.errors.push(format!("{name} must be a MeshPart."));
            return None;
        }
        let geometry = self.geometry(doc, p, "MeshId");
        if let Some(m) = &geometry {
            self.triangles += m.positions.len() / 3;
            self.meshes += 1;
            if m.uvs.len() != m.positions.len() || m.uvs.iter().any(|uv| !uv.is_finite()) {
                self.errors.push(format!("{name} has invalid UVs."));
            }
            if m.positions
                .chunks_exact(3)
                .any(|t| (t[1] - t[0]).cross(t[2] - t[0]).length_squared() == 0.)
            {
                self.notes
                    .push(format!("{name} contains zero-area triangles."));
            }
        }
        let mut maps = vec![(p, "TextureID")];
        if let Some(s) = doc.find_child(p, "SurfaceAppearance") {
            for key in MAPS {
                maps.push((s, key));
            }
        }
        let mut textured = false;
        for (r, k) in maps {
            if uri(doc, r, k).is_empty() {
                continue;
            }
            textured |= matches!(k, "TextureID" | "ColorMap");
            if let Some(bytes) = self.bytes(doc, r, k) {
                match texture_dimensions(&bytes) {
                    Some((w, h)) if w.max(h) > max_texture => self.errors.push(format!(
                        "{name} {k} is {w} × {h}. Maximum side is {max_texture} px."
                    )),
                    None => self
                        .notes
                        .push(format!("Could not check {name} {k} image dimensions.")),
                    _ => {}
                }
            }
        }
        if !textured {
            self.notes.push(format!("{name} has no color texture."));
        }
        geometry
    }
    fn accessory(&mut self, doc: &Document, r: Ref) {
        let Some(h) = named(&doc.dom, r, "Handle") else {
            self.errors.push("Add a MeshPart named Handle.".into());
            return;
        };
        let value = doc::enum_u32(doc.prop(r, "AccessoryType"));
        let Some(cat) = RULES.categories.iter().find(|c| Some(c.value) == value) else {
            self.errors
                .push("Set AccessoryType in the fitting tool.".into());
            return;
        };
        if doc
            .dom
            .descendants_of(r)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .count()
            != 1
        {
            self.errors
                .push("Use exactly one MeshPart for the accessory.".into());
        }
        for class in ["WrapLayer", "SurfaceAppearance"] {
            if children(&doc.dom, h).filter(|c| c.class == class).count() > 1 {
                self.errors.push(format!("Use only one {class} on Handle."));
            }
        }
        let mesh = self.part(doc, h, cat.texture);
        if let Some(config) = named(&doc.dom, r, "ThumbnailConfiguration") {
            if !matches!(cat.name.as_str(), "Eyebrow" | "Eyelash") {
                let target = named(&doc.dom, config, "ThumbnailCameraTarget")
                    .and_then(|v| doc.prop(v, "Value"));
                let camera = named(&doc.dom, config, "ThumbnailCameraValue")
                    .and_then(|v| doc.prop(v, "Value"));
                if target != Some(Variant::Ref(h)) || !matches!(camera, Some(Variant::CFrame(_))) {
                    self.errors.push(
                        "The thumbnail needs a camera transform and a target pointing to Handle."
                            .into(),
                    );
                }
            }
        }
        if let Some(scale) = named(&doc.dom, h, "AvatarPartScaleType") {
            if !matches!(doc.prop(scale,"Value"),Some(Variant::String(s)) if SCALE_TYPES.contains(&s.as_str()))
            {
                self.errors
                    .push("Choose a valid AvatarPartScaleType.".into());
            }
        }
        if self.triangles > RULES.triangles {
            self.errors.push(format!(
                "{} triangles exceed the accessory limit of {}.",
                self.triangles, RULES.triangles
            ));
        }
        for key in ["Anchored", "CanCollide"] {
            if matches!(doc.prop(h, key), Some(Variant::Bool(true))) {
                self.errors.push(format!("Turn off Handle.{key}."));
            }
        }
        let mounts: Vec<_> = children(&doc.dom, h)
            .filter(|a| a.class == "Attachment")
            .collect();
        if mounts.len() != 1 {
            self.errors
                .push("Handle needs exactly one fitting attachment.".into())
        } else if let Some(m) = cat.mounts.iter().find(|m| m.name == mounts[0].name) {
            let pose = frame(&doc.dom, mounts[0].referent(), "CFrame").inverse();
            let size = doc::vec3_of(doc.prop(h, "Size")).unwrap_or_default();
            let limit = m.size + Vec3::splat(1e-5);
            // MeshBoundsValid checks the part and the vertices separately.
            // Local imports can have a nonzero mesh center, as in the renderer.
            let outside = mesh.as_ref().is_some_and(|mesh| {
                let center = (mesh.min + mesh.max) * 0.5;
                let scale = size / (mesh.max - mesh.min).max(Vec3::splat(f32::EPSILON));
                mesh.positions.iter().any(|v| {
                    ((pose.apply((*v - center) * scale) - m.offset).abs() * 2.)
                        .cmpgt(limit)
                        .any()
                })
            });
            let half = (pose.rot.x_axis.abs() * size.x
                + pose.rot.y_axis.abs() * size.y
                + pose.rot.z_axis.abs() * size.z)
                * 0.5;
            let box_outside = ((pose.pos - m.offset).abs() + half)
                .cmpgt(limit * 0.5)
                .any();
            if !size.is_finite()
                || size.min_element() <= 0.
                || !pose.pos.is_finite()
                || !pose.rot.is_finite()
                || box_outside
                || outside
            {
                self.errors.push(format!("Handle extends outside the {} box ({:.2} × {:.2} × {:.2} studs). Adjust size or offset.",m.name,m.size.x,m.size.y,m.size.z));
            }
        } else {
            self.errors.push(format!(
                "{} needs {}.",
                cat.name,
                cat.mounts
                    .iter()
                    .map(|m| m.name.as_str())
                    .collect::<Vec<_>>()
                    .join(" or ")
            ));
        }
        if let Some(layer) = doc.find_child(h, "WrapLayer") {
            if matches!(doc.prop(layer, "Enabled"), Some(Variant::Bool(false))) {
                self.errors.push("Enable the WrapLayer.".into());
            }
            let inner = self.geometry(doc, layer, "ReferenceMeshId");
            let outer = self.geometry(doc, layer, "CageMeshId");
            if let (Some(a), Some(b)) = (inner, outer) {
                if a.positions.len() != b.positions.len() {
                    self.errors
                        .push("Inner and outer cage triangle counts differ.".into());
                } else if a.uvs != b.uvs {
                    self.notes
                        .push("Cage UVs differ. Check correspondence in Studio.".into());
                }
            }
        } else if !cat.rigid {
            self.errors
                .push(format!("{} requires a WrapLayer.", cat.name));
        }
    }
    fn body(&mut self, doc: &Document, r: Ref, head: bool) {
        if !head && doc.find_child(r, "Humanoid").is_none() {
            self.errors.push("The character needs a Humanoid.".into());
        }
        let root_rot = if head {
            frame(&doc.dom, r, "CFrame").rot
        } else {
            match doc.prop(r, "PrimaryPart") {
                Some(Variant::Ref(p)) if doc.exists(p) => frame(&doc.dom, p, "CFrame").rot,
                _ => named(&doc.dom, r, "HumanoidRootPart")
                    .map(|p| frame(&doc.dom, p, "CFrame").rot)
                    .unwrap_or(Mat3::IDENTITY),
            }
        };
        let mut body_min = Vec3::splat(f32::INFINITY);
        let mut body_max = Vec3::splat(f32::NEG_INFINITY);
        let mut body_complete = true;
        let mut body_scale: Option<String> = None;
        for rule in &RULES.bodies {
            if head && rule.name != "DynamicHead" {
                continue;
            }
            let before = self.triangles;
            let mut group_min = Vec3::splat(f32::INFINITY);
            let mut group_max = Vec3::splat(f32::NEG_INFINITY);
            let mut group_complete = true;
            let mut group_scale: Option<String> = None;
            for (name, points) in &rule.parts {
                let Some(p) = (if head {
                    Some(r)
                } else {
                    named(&doc.dom, r, name)
                }) else {
                    self.errors.push(format!("Missing {name}."));
                    group_complete = false;
                    body_complete = false;
                    continue;
                };
                if group_scale.is_none() {
                    group_scale = part_scale_type(doc, p);
                }
                if body_scale.is_none() {
                    body_scale = part_scale_type(doc, p);
                }
                let geometry = self.part(doc, p, rule.texture);
                let size = doc::vec3_of(doc.prop(p, "Size")).unwrap_or_default();
                if !size.is_finite() || size.min_element() <= 0. {
                    self.errors
                        .push(format!("{name} must have positive finite Size."));
                    group_complete = false;
                    body_complete = false;
                } else {
                    let cf = frame(&doc.dom, p, "CFrame");
                    let axes = root_rot.transpose() * cf.rot;
                    let half = (axes.x_axis.abs() * size.x
                        + axes.y_axis.abs() * size.y
                        + axes.z_axis.abs() * size.z)
                        * 0.5;
                    let pos = root_rot.transpose() * cf.pos;
                    if pos.is_finite() && half.is_finite() {
                        group_min = group_min.min(pos - half);
                        group_max = group_max.max(pos + half);
                        body_min = body_min.min(pos - half);
                        body_max = body_max.max(pos + half);
                    } else {
                        group_complete = false;
                        body_complete = false;
                    }
                }
                let mut missing = Vec::new();
                for pt in points {
                    let Some(att) = children(&doc.dom, p)
                        .find(|c| c.class == "Attachment" && c.name == pt.name)
                    else {
                        missing.push(pt.name.as_str());
                        continue;
                    };
                    if size.is_finite() && size.min_element() > 0. {
                        let pos = frame(&doc.dom, att.referent(), "CFrame").pos;
                        let half = size * 0.5;
                        let eps = Vec3::splat(1e-4);
                        let lo = pt.lower * half - eps;
                        let hi = pt.upper * half + eps;
                        if !pos.is_finite() || pos.cmplt(lo).any() || pos.cmpgt(hi).any() {
                            self.errors.push(format!(
                                "{name}.{} is outside allowed attachment bounds.",
                                pt.name
                            ));
                        }
                    }
                }
                if !missing.is_empty() {
                    self.errors
                        .push(format!("{name} needs {}.", missing.join(", ")));
                }
                if name == "Head" && doc.find_child(p, "FaceControls").is_none() {
                    self.errors.push(
                        "A dynamic head needs FaceControls and facial animation data.".into(),
                    );
                }
                if name == "Head" && geometry.is_some() {
                    let bytes = assets::cached_bytes(
                        &uri(doc, p, "MeshId"),
                        doc.path.as_deref().and_then(|p| p.parent()),
                    );
                    if let Some(f) = bytes
                        .as_deref()
                        .and_then(mesh::parse_mesh_facs)
                        .filter(|_| geometry.as_ref().is_some_and(|m| m.skin.is_some()))
                    {
                        self.expressions = f
                            .controls
                            .iter()
                            .map(|c| mesh::control_property(c).to_owned())
                            .collect();
                        let missing: Vec<_> = face::CONTROLS
                            .iter()
                            .map(|c| mesh::control_property(c))
                            .filter(|required| {
                                !f.controls
                                    .iter()
                                    .any(|c| mesh::control_property(c) == *required)
                            })
                            .collect();
                        if !missing.is_empty() {
                            self.errors
                                .push(format!("Missing facial controls — {}.", missing.join(", ")));
                        }
                    } else {
                        self.errors.push("Head needs a skinned mesh with facial animation data. Use Roblox Auto Setup or Set up locally.".into());
                    }
                }
                if let Some(w) = doc.find_child(p, "WrapTarget") {
                    self.geometry(doc, w, "CageMeshId");
                } else {
                    self.errors.push(format!("{name} has no WrapTarget cage."));
                }
            }
            if group_complete && group_min.is_finite() && group_max.is_finite() {
                let group_size = group_max - group_min;
                let scale = group_scale.as_deref().unwrap_or("Classic");
                if let Some(b) = rule.bounds.get(scale).or_else(|| rule.bounds.get("Classic")) {
                    let eps = Vec3::splat(1e-4);
                    if group_size.cmplt(b.min - eps).any() || group_size.cmpgt(b.max + eps).any() {
                        self.errors.push(format!(
                            "{} bounds ({:.2} × {:.2} × {:.2} studs) must be within {:.2} × {:.2} × {:.2} to {:.2} × {:.2} × {:.2} studs.",
                            rule.name,
                            group_size.x, group_size.y, group_size.z,
                            b.min.x, b.min.y, b.min.z,
                            b.max.x, b.max.y, b.max.z
                        ));
                    }
                }
            }
            let limit = rule.triangles
                * (100 + rustudio_core::mech::UGC_BODY_TRIANGLE_TOLERANCE_PERCENT)
                / 100;
            if self.triangles - before > limit {
                self.errors
                    .push(format!("{} exceeds {} triangles.", rule.name, limit));
            }
        }
        if !head && body_complete && body_min.is_finite() && body_max.is_finite() {
            let body_size = body_max - body_min;
            let scale = body_scale.as_deref().unwrap_or("Classic");
            if let Some(b) = RULES
                .full_body
                .get(scale)
                .or_else(|| RULES.full_body.get("Classic"))
            {
                let eps = Vec3::splat(1e-4);
                if body_size.cmplt(b.min - eps).any() || body_size.cmpgt(b.max + eps).any() {
                    self.errors.push(format!(
                        "Full body bounds ({:.2} × {:.2} × {:.2} studs) must be within {:.2} × {:.2} × {:.2} to {:.2} × {:.2} × {:.2} studs.",
                        body_size.x, body_size.y, body_size.z,
                        b.min.x, b.min.y, b.min.z,
                        b.max.x, b.max.y, b.max.z
                    ));
                }
            }
        }
    }
}

/// Body and head bundles can include eyebrows and eyelashes. Shoes
/// are a separate bundle, one Accessory for each foot.
pub(super) fn bundle(doc: &Document, r: Ref) -> (&'static str, Vec<(Ref, &'static str)>) {
    let accessories: Vec<_> = children(&doc.dom, r)
        .filter(|i| i.class == "Accessory")
        .filter_map(|i| {
            let value = doc::enum_u32(doc.prop(i.referent(), "AccessoryType"))?;
            let cat = RULES.categories.iter().find(|c| c.value == value)?;
            matches!(
                cat.name.as_str(),
                "LeftShoe" | "RightShoe" | "Eyebrow" | "Eyelash"
            )
            .then_some((i.referent(), cat.name.as_str()))
        })
        .collect();
    let kind = if doc.class_of(r).is_some_and(|c| c == "MeshPart") {
        "DynamicHead"
    } else if !children(&doc.dom, r).any(|i| i.class == "MeshPart")
        && accessories.iter().any(|(_, n)| n.ends_with("Shoe"))
    {
        "Shoes"
    } else if named(&doc.dom, r, "Head")
        .is_some_and(|h| doc.class_of(h).as_deref() == Some("MeshPart"))
        && children(&doc.dom, r)
            .filter(|i| i.class == "MeshPart")
            .count()
            == 1
    {
        "DynamicHead"
    } else {
        "Body"
    };
    (kind, accessories)
}

fn check_model(doc: &Document, r: Ref, report: &mut Report) {
    let (kind, accessories) = bundle(doc, r);
    match kind {
        "Shoes" => {
            for side in ["LeftShoe", "RightShoe"] {
                if !accessories.iter().any(|(_, n)| *n == side) {
                    report.errors.push(format!("Add a {side} accessory."));
                }
            }
        }
        "DynamicHead" => report.body(doc, named(&doc.dom, r, "Head").unwrap(), true),
        _ => report.body(doc, r, false),
    }
    let allowed_refs: std::collections::HashSet<Ref> =
        accessories.iter().map(|(a, _)| *a).collect();
    for child in children(&doc.dom, r).filter(|i| i.class == "Accessory") {
        if !allowed_refs.contains(&child.referent()) {
            report.errors.push(format!(
                "Unexpected accessory \"{}\" in {kind} bundle.",
                child.name
            ));
        }
    }
    let mut seen = std::collections::HashSet::new();
    for (a, name) in accessories {
        if !seen.insert(name) || name.ends_with("Shoe") != (kind == "Shoes") {
            report
                .errors
                .push(format!("Unexpected or duplicate {name} in {kind} bundle."));
        }
        let mut accessory = Report::default();
        accessory.accessory(doc, a);
        report.triangles += accessory.triangles;
        report.meshes += accessory.meshes;
        report.local |= accessory.local;
        report.errors.extend(
            accessory
                .errors
                .into_iter()
                .map(|s| format!("{name} — {s}")),
        );
        report.notes.extend(accessory.notes);
    }
}

pub(super) fn check(doc: &Document, root: Ref) -> Report {
    let mut report = Report::default();
    match doc.class_of(root).as_deref() {
        Some("Accessory") => report.accessory(doc, root),
        Some("MeshPart") if doc.dom.get_by_ref(root).is_some_and(|i| i.name == "Head") => {
            report.body(doc, root, true)
        }
        Some("Model") => check_model(doc, root, &mut report),
        _ => {
            report
                .errors
                .push("Select one Accessory, R15 model or dynamic Head MeshPart.".into());
            return report;
        }
    }
    if doc
        .dom
        .descendants_of(root)
        .any(|i| doc::is_a(&i.class, "LuaSourceContainer"))
    {
        report.errors.push("Remove scripts from the item.".into());
    }
    report
}
