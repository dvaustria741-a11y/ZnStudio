//! Local setup for a segmented R15 import. The imported rest pose defines
//! joint frames. Preserve authored attachments, skins, faces and cages.
use super::*;
use std::collections::HashMap;

pub(super) fn prepare(doc: &Document, source: Ref) -> Result<WeakDom, String> {
    let src = doc
        .dom
        .get_by_ref(source)
        .ok_or("Select an R15 model or a head mesh.")?;
    let head = src.class == "MeshPart";
    if !head && src.class != "Model" {
        return Err("Choose a Model with named R15 meshes or one head MeshPart.".into());
    }
    let mut template = WeakDom::new(InstanceBuilder::new("DataModel"));
    let model = template.insert(template.root_ref(), mannequin(rig::RigType::R15));
    let mut out = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = if head {
        out.root_ref()
    } else {
        out.insert(
            out.root_ref(),
            InstanceBuilder::new("Model")
                .with_name(format!("{} R15", src.name))
                .with_child(
                    InstanceBuilder::new("Humanoid")
                        .with_property("RigType", Enum::from_u32(1))
                        .with_property("HipHeight", rustudio_core::mech::R15_HIP_HEIGHT)
                        .with_child(InstanceBuilder::new("Animator")),
                ),
        )
    };
    let mut parts = HashMap::new();
    for part in children(&template, model).filter(|i| i.class == "Part") {
        if head && part.name != "Head" {
            continue;
        }
        let r = if part.name == "HumanoidRootPart" {
            let lower = named(&doc.dom, source, "LowerTorso")
                .ok_or("The model needs a LowerTorso mesh.")?;
            let origin = named(&doc.dom, source, "HumanoidRootPart").unwrap_or(lower);
            out.insert(
                root,
                InstanceBuilder::new("Part")
                    .with_name(&part.name)
                    .with_property("CFrame", frame(&doc.dom, origin, "CFrame").to_cframe())
                    .with_property("Size", part.properties[&ustr("Size")].clone())
                    .with_property("Transparency", 1f32)
                    .with_property("CanCollide", false)
                    .with_property("Anchored", true),
            )
        } else {
            let mesh = if head {
                source
            } else {
                let mut matches = children(&doc.dom, source)
                    .filter(|i| i.name == part.name && i.class == "MeshPart");
                let Some(mesh) = matches.next() else {
                    return Err(format!(
                        "Add a MeshPart named {} directly under the model.",
                        part.name
                    ));
                };
                if matches.next().is_some() {
                    return Err(format!("More than one {} mesh.", part.name));
                }
                mesh.referent()
            };
            let r = doc.dom.clone_multiple_into_external(&[mesh], &mut out)[0];
            out.transfer_within(r, root);
            let remove: Vec<_> = out
                .descendants_of(r)
                .filter(|i| {
                    i.referent() != r
                        && !matches!(
                            i.class.as_str(),
                            "Attachment"
                                | "Bone"
                                | "WrapTarget"
                                | "SurfaceAppearance"
                                | "FaceControls"
                                | "Decal"
                                | "StringValue"
                                | "Vector3Value"
                        )
                })
                .map(|i| i.referent())
                .collect();
            for old in remove {
                if out.get_by_ref(old).is_some() {
                    out.destroy(old)
                }
            }
            let i = out.get_by_ref_mut(r).unwrap();
            i.name = part.name.clone();
            i.properties.insert(ustr("Anchored"), Variant::Bool(false));
            let scale = doc::vec3_of(doc.prop(mesh, "Size")).unwrap_or(Vec3::ONE)
                / doc::vec3_of(part.properties.get(&ustr("Size")).cloned()).unwrap_or(Vec3::ONE);
            for a in children(&template, part.referent()).filter(|i| i.class == "Attachment") {
                if named(&out, r, &a.name).is_some() {
                    continue;
                }
                let mut cf = frame(&template, a.referent(), "CFrame");
                cf.pos *= scale;
                out.insert(
                    r,
                    InstanceBuilder::new("Attachment")
                        .with_name(&a.name)
                        .with_property("CFrame", cf.to_cframe()),
                );
            }
            r
        };
        parts.insert(part.referent(), r);
    }
    if !head {
        let hrp = named(&out, root, "HumanoidRootPart").unwrap();
        out.get_by_ref_mut(root)
            .unwrap()
            .properties
            .insert(ustr("PrimaryPart"), Variant::Ref(hrp));
        for m in template
            .descendants_of(model)
            .filter(|i| i.class == "Motor6D")
        {
            let part = |key| match &m.properties[&ustr(key)] {
                Variant::Ref(r) => parts[r],
                _ => unreachable!(),
            };
            let (p0, p1) = (part("Part0"), part("Part1"));
            let joint = format!("{}RigAttachment", m.name);
            let (x0, x1) = (frame(&out, p0, "CFrame"), frame(&out, p1, "CFrame"));
            let c1 = named(&out, p1, &joint)
                .map(|a| frame(&out, a, "CFrame"))
                .unwrap_or(IDENTITY);
            let c0 = x0.to_local(&cf_mul(&x1, &c1));
            if let Some(a) = named(&out, p0, &joint) {
                out.get_by_ref_mut(a)
                    .unwrap()
                    .properties
                    .insert(ustr("CFrame"), Variant::CFrame(c0.to_cframe()));
            } else {
                out.insert(
                    p0,
                    InstanceBuilder::new("Attachment")
                        .with_name(&joint)
                        .with_property("CFrame", c0.to_cframe()),
                );
            }
            out.insert(
                p1,
                InstanceBuilder::new("Motor6D")
                    .with_name(&m.name)
                    .with_property("Part0", p0)
                    .with_property("Part1", p1)
                    .with_property("C0", c0.to_cframe())
                    .with_property("C1", c1.to_cframe()),
            );
        }
    }
    Ok(out)
}
