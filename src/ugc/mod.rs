//! Native Avatar ribbon tools. Build a detached draft, then insert a copy in
//! one history step. The preview never owns the user's source instances.
#[cfg(not(target_arch = "wasm32"))]
mod auto_setup;
mod body;
mod face;
pub(crate) mod glb;
#[cfg(not(target_arch = "wasm32"))]
mod generate;
#[cfg(not(target_arch = "wasm32"))]
mod marketplace;
mod rules;
#[cfg(test)]
mod tests;
pub(crate) mod ui;
mod validation;

use crate::app::Editor;
use crate::toolbox::preview::{PState, Previews};
use glam::{EulerRot, Mat3, Vec3};
use rbx_dom_weak::{
    types::{ContentId, Enum, Ref, Variant},
    ustr, InstanceBuilder, WeakDom,
};
use rules::RULES;
use rustudio_core::{
    doc::{self, Document},
    math::{cf_mul, rv3, Xform},
};
use rustudio_engine::{avatar, rig};

const MAPS: [&str; 4] = ["ColorMap", "NormalMap", "RoughnessMap", "MetalnessMap"];
const SCALE_TYPES: [&str; 3] = ["Classic", "ProportionsNormal", "ProportionsSlender"];
const IDENTITY: Xform = Xform {
    pos: Vec3::ZERO,
    rot: Mat3::IDENTITY,
};

fn children(dom: &WeakDom, parent: Ref) -> impl Iterator<Item = &rbx_dom_weak::Instance> {
    dom.get_by_ref(parent)
        .into_iter()
        .flat_map(|i| i.children())
        .filter_map(|r| dom.get_by_ref(*r))
}
fn named(dom: &WeakDom, parent: Ref, name: &str) -> Option<Ref> {
    children(dom, parent)
        .find(|c| c.name == name)
        .map(|c| c.referent())
}
fn frame(dom: &WeakDom, r: Ref, key: &str) -> Xform {
    match dom.get_by_ref(r).and_then(|i| i.properties.get(&ustr(key))) {
        Some(Variant::CFrame(cf)) => Xform::from_cframe(cf),
        _ => IDENTITY,
    }
}
fn uri(doc: &Document, r: Ref, key: &str) -> String {
    doc::content_twin(key)
        .and_then(|k| doc::content_string(doc.prop(r, k)))
        .or_else(|| doc::content_string(doc.prop(r, key)))
        .unwrap_or_default()
}
fn asset_input(s: &str) -> String {
    let s = s.trim();
    if let Ok(id) = s.parse::<u64>() {
        format!("rbxassetid://{id}")
    } else {
        s.into()
    }
}
fn mannequin(kind: rig::RigType) -> InstanceBuilder {
    rig::build_default(
        "Preview",
        kind,
        &rig::BodyColors {
            head: [170; 3],
            torso: [135; 3],
            left_arm: [160; 3],
            right_arm: [160; 3],
            left_leg: [120; 3],
            right_leg: [120; 3],
        },
        &Default::default(),
        InstanceBuilder::new("Humanoid").with_child(InstanceBuilder::new("Animator")),
    )
}
fn target_frame(dom: &WeakDom, model: Ref, name: &str) -> Option<Xform> {
    children(dom, model)
        .filter(|p| doc::is_a(&p.class, "BasePart"))
        .find_map(|p| {
            let a =
                children(dom, p.referent()).find(|a| a.class == "Attachment" && a.name == name)?;
            Some(cf_mul(
                &frame(dom, p.referent(), "CFrame"),
                &frame(dom, a.referent(), "CFrame"),
            ))
        })
}

#[derive(Clone, PartialEq, Default)]
struct Fit {
    name: String,
    category: usize,
    mount: usize,
    offset: Vec3,
    degrees: Vec3,
    size: Vec3,
    layered: bool,
    generated_cages: bool,
    inner: String,
    outer: String,
    order: i32,
    puff: f32,
    skin: u32,
    texture: String,
    maps: [String; 4],
    scale: String,
    thumbnail: Option<Xform>,
}

impl Fit {
    fn load(doc: &Document, source: Ref, layered: bool) -> Result<(Ref, Self), String> {
        let src = doc.dom.get_by_ref(source).ok_or("Select a mesh first.")?;
        let h = match src.class.as_str() {
            "MeshPart" => source,
            "Accessory" => named(&doc.dom, source, "Handle")
                .filter(|r| doc.class_of(*r).is_some_and(|c| c == "MeshPart"))
                .ok_or("The accessory needs a MeshPart named Handle.")?,
            "Model" | "Folder" => {
                let mut meshes = doc
                    .dom
                    .descendants_of(source)
                    .filter(|i| i.class == "MeshPart");
                let mesh = meshes.next().ok_or("This model contains no MeshPart.")?;
                if meshes.next().is_some() {
                    return Err("Select one render MeshPart inside this model.".into());
                }
                mesh.referent()
            }
            _ => return Err("Select a MeshPart, a single-mesh model or an Accessory.".into()),
        };
        let layer = doc.find_child(h, "WrapLayer");
        let mut fit = Self {
            name: src.name.clone(),
            size: doc::vec3_of(doc.prop(h, "Size")).unwrap_or(Vec3::ONE),
            texture: uri(doc, h, "TextureID"),
            order: 1,
            layered: layered || layer.is_some(),
            ..Default::default()
        };
        if let Some(surface) = doc.find_child(h, "SurfaceAppearance") {
            fit.maps = MAPS.map(|key| uri(doc, surface, key));
        }
        if let Some(v) = named(&doc.dom, h, "AvatarPartScaleType") {
            if let Some(Variant::String(scale)) = doc.prop(v, "Value") {
                fit.scale = scale;
            }
        }
        if let Some(v) = named(&doc.dom, source, "ThumbnailConfiguration")
            .and_then(|c| named(&doc.dom, c, "ThumbnailCameraValue"))
        {
            fit.thumbnail = Some(frame(&doc.dom, v, "Value"));
        }
        let value = doc::enum_u32(doc.prop(source, "AccessoryType"));
        let att = doc
            .find_child(h, "Attachment")
            .and_then(|a| doc.dom.get_by_ref(a));
        let matches = |m: &rules::Mount| att.is_some_and(|a| a.name == m.name);
        fit.category = RULES
            .categories
            .iter()
            .position(|c| Some(c.value) == value)
            .or_else(|| {
                RULES
                    .categories
                    .iter()
                    .position(|c| c.mounts.iter().any(matches))
            })
            .unwrap_or_else(|| {
                if fit.layered {
                    RULES
                        .categories
                        .iter()
                        .position(|c| c.name == "Shirt")
                        .unwrap()
                } else {
                    0
                }
            });
        fit.mount = fit.category().mounts.iter().position(matches).unwrap_or(0);
        fit.layered |= !fit.category().rigid;
        if let Some(a) = att {
            fit.set_pose(frame(&doc.dom, a.referent(), "CFrame").inverse());
        } else {
            fit.offset = fit.mount().offset;
        }
        if let Some(l) = layer {
            fit.inner = uri(doc, l, "ReferenceMeshId");
            fit.outer = uri(doc, l, "CageMeshId");
            fit.puff = doc::f32_of(doc.prop(l, "Puffiness")).unwrap_or_default();
            fit.skin = doc::enum_u32(doc.prop(l, "AutoSkin")).unwrap_or_default();
            if let Some(Variant::Int32(n)) = doc.prop(l, "Order") {
                fit.order = n;
            }
        }
        Ok((h, fit))
    }
    fn category(&self) -> &rules::Category {
        &RULES.categories[self.category]
    }
    fn mount(&self) -> &rules::Mount {
        &self.category().mounts[self.mount]
    }
    fn set_pose(&mut self, x: Xform) {
        self.offset = x.pos;
        let (x, y, z) = x.rot.to_euler(EulerRot::XYZ);
        self.degrees = Vec3::new(x, y, z).map(f32::to_degrees);
    }
    fn pose(&self) -> Xform {
        let r = self.degrees.map(f32::to_radians);
        Xform {
            pos: self.offset,
            rot: Mat3::from_euler(EulerRot::XYZ, r.x, r.y, r.z),
        }
    }
    fn build(&self, doc: &Document, h: Ref, preview: bool) -> Result<WeakDom, String> {
        if !doc.exists(h) || uri(doc, h, "MeshId").is_empty() {
            return Err("The render MeshPart needs a mesh ID.".into());
        }
        if self.name.trim().is_empty() {
            return Err("Give the accessory a name.".into());
        }
        if !self.size.is_finite()
            || self.size.min_element() <= 0.
            || !self.offset.is_finite()
            || !self.degrees.is_finite()
        {
            return Err("Check the fit values. Size must be positive.".into());
        }
        let cages = !self.inner.trim().is_empty() && !self.outer.trim().is_empty();
        if !preview && self.layered && !cages {
            return Err("Specify both inner and outer cage meshes.".into());
        }
        let mut out = WeakDom::new(InstanceBuilder::new("DataModel"));
        let acc = out.insert(
            out.root_ref(),
            InstanceBuilder::new("Accessory")
                .with_name(self.name.trim())
                .with_property("AccessoryType", Enum::from_u32(self.category().value)),
        );
        let handle = doc.dom.clone_multiple_into_external(&[h], &mut out)[0];
        out.transfer_within(handle, acc);
        // A copied Handle may have a live weld, scripts, or unrelated parts.
        // Retain only authored surface, skinning and wrap data.
        let remove: Vec<_> = out
            .descendants_of(handle)
            .filter(|i| {
                i.referent() != handle
                    && !(i.class == "Bone"
                        || i.parent() == handle
                            && (i.class == "SurfaceAppearance"
                                || i.class == "WrapLayer" && self.layered && cages))
            })
            .map(|i| i.referent())
            .collect();
        for r in remove {
            if out.get_by_ref(r).is_some() {
                out.destroy(r);
            }
        }
        let part = out.get_by_ref_mut(handle).unwrap();
        part.name = "Handle".into();
        for (key, b) in [
            ("Anchored", false),
            ("CanCollide", false),
            ("Massless", true),
            ("Locked", false),
            ("Archivable", true),
        ] {
            part.properties.insert(ustr(key), Variant::Bool(b));
        }
        part.properties
            .insert(ustr("Size"), Variant::Vector3(rv3(self.size)));
        if self.texture != uri(doc, h, "TextureID") {
            part.properties.remove(&ustr("TextureContent"));
            part.properties.insert(
                ustr("TextureID"),
                Variant::ContentId(ContentId::from(asset_input(&self.texture))),
            );
        }
        out.insert(
            handle,
            InstanceBuilder::new("Attachment")
                .with_name(&self.mount().name)
                .with_property("CFrame", self.pose().inverse().to_cframe()),
        );
        let original = doc.find_child(h, "SurfaceAppearance");
        if original.is_some() || self.maps.iter().any(|v| !v.trim().is_empty()) {
            let copied = children(&out, handle)
                .find(|i| i.class == "SurfaceAppearance")
                .map(|i| i.referent());
            let surface = copied
                .unwrap_or_else(|| out.insert(handle, InstanceBuilder::new("SurfaceAppearance")));
            let props = &mut out.get_by_ref_mut(surface).unwrap().properties;
            for (key, v) in MAPS.into_iter().zip(&self.maps) {
                if *v == original.map(|r| uri(doc, r, key)).unwrap_or_default() {
                    continue;
                }
                if let Some(twin) = doc::content_twin(key) {
                    props.remove(&ustr(twin));
                }
                props.insert(
                    ustr(key),
                    Variant::ContentId(ContentId::from(asset_input(v))),
                );
            }
        }
        if !self.scale.is_empty() {
            out.insert(
                handle,
                InstanceBuilder::new("StringValue")
                    .with_name("AvatarPartScaleType")
                    .with_property("Value", self.scale.as_str()),
            );
        }
        if !preview && !matches!(self.category().name.as_str(), "Eyebrow" | "Eyelash") {
            if let Some(camera) = self.thumbnail {
                out.insert(
                    acc,
                    InstanceBuilder::new("Configuration")
                        .with_name("ThumbnailConfiguration")
                        .with_child(
                            InstanceBuilder::new("ObjectValue")
                                .with_name("ThumbnailCameraTarget")
                                .with_property("Value", handle),
                        )
                        .with_child(
                            InstanceBuilder::new("CFrameValue")
                                .with_name("ThumbnailCameraValue")
                                .with_property("Value", camera.to_cframe()),
                        ),
                );
            }
        }
        if self.layered && cages {
            let old = children(&out, handle)
                .find(|i| i.class == "WrapLayer")
                .map(|i| i.referent());
            let l = old.unwrap_or_else(|| out.insert(handle, InstanceBuilder::new("WrapLayer")));
            let layer = out.get_by_ref_mut(l).unwrap();
            if self.generated_cages {
                for k in ["CageOrigin", "ReferenceOrigin", "ImportOrigin"] {
                    layer.properties.remove(&ustr(k));
                }
            }
            for (key, v) in [
                ("ReferenceMeshId", &self.inner),
                ("CageMeshId", &self.outer),
            ] {
                if let Some(twin) = doc::content_twin(key) {
                    layer.properties.remove(&ustr(twin));
                }
                layer.properties.insert(
                    ustr(key),
                    Variant::ContentId(ContentId::from(asset_input(v))),
                );
            }
            for (key, v) in [
                ("Enabled", Variant::Bool(true)),
                ("Order", Variant::Int32(self.order)),
                ("Puffiness", Variant::Float32(self.puff)),
                ("AutoSkin", Variant::Enum(Enum::from_u32(self.skin))),
            ] {
                layer.properties.insert(ustr(key), v);
            }
        }
        Ok(out)
    }
}

fn insert(
    doc: &mut Document,
    dom: WeakDom,
    rig: Option<Ref>,
    mount: &str,
) -> Result<Vec<Ref>, String> {
    if let Some(r) = rig {
        if !doc.exists(r) || target_frame(&doc.dom, r, mount).is_none() {
            return Err(format!("Choose a character with {mount}."));
        }
    }
    let roots = doc.try_paste_dom(
        dom,
        rig.unwrap_or_else(|| doc.default_parent()),
        "Create avatar item",
    );
    if roots.is_empty() {
        return Err("Could not insert the item.".into());
    }
    if let Some(r) = rig {
        avatar::weld_accessory(&mut doc.dom, r, roots[0]);
        doc.mark_tree(r);
    }
    Ok(roots)
}
