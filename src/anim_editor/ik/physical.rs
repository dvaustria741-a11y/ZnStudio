//! AnimationClipEditor constraint drags. See checks/parity/clip-ik.md.
//! Build the temporary mechanism in a private DOM. Destroying live motors or
//! changing live attachments would leak preview state into saves and undo.
use super::{effective_pinned_parts, read_ref, IkSolveResult};
use crate::anim_editor::{
    constants::{
        part_ik_constraint, IkConstraintKind, MIN_ROTATION_STIFFNESS, MIN_TRANSLATION_STIFFNESS,
        R15_LINKS, ROTATION_STIFFNESS, TRANSLATION_STIFFNESS,
    },
    state::{IkState, RigCache, RigJointKind},
};
use glam::Vec3;
use rbx_dom_weak::{types::Ref, InstanceBuilder};
use rustudio_core::{
    body::{is_rigid_joint, joint_enabled, joint_parts},
    doc::{xform_of, Document},
    math::{cf32, cf_mul, Xform},
};
use rustudio_physics::ik::IkDragger;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug)]
struct Constraint {
    original: Option<Ref>,
    attachments: [Ref; 2],
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PhysicalRig {
    pub(super) temporary: bool,
    links: HashMap<String, Constraint>,
    welds: Vec<(Ref, Ref)>,
}

impl PhysicalRig {
    pub(super) fn supported(&self) -> bool {
        !self.links.is_empty()
    }

    pub(crate) fn discover(doc: &Document, rig: &RigCache) -> Self {
        let Some(model) = rig.root_ref else {
            return Self::default();
        };
        let mut links = HashMap::new();
        let mut welds = Vec::new();
        for inst in doc.dom.descendants_of(model) {
            let class = inst.class.as_str();
            if is_rigid_joint(class) && !matches!(class, "Motor6D" | "AnimationConstraint") {
                if joint_enabled(doc, inst.referent()) {
                    if let Some((a, b)) = joint_parts(doc, inst.referent()) {
                        if rig.initial_part_cframes.contains_key(&a)
                            && rig.initial_part_cframes.contains_key(&b)
                        {
                            welds.push((a, b));
                        }
                    }
                }
                continue;
            }
            if !matches!(
                inst.class.as_str(),
                "BallSocketConstraint" | "HingeConstraint"
            ) {
                continue;
            }
            let r = inst.referent();
            let (Some(a), Some(b)) = (
                read_ref(doc, r, "Attachment0"),
                read_ref(doc, r, "Attachment1"),
            ) else {
                continue;
            };
            // Upgraded R15 shoulders use JointRotation attachments nested
            // beneath the rig attachments. Match by owning body part.
            let (Some((p, _)), Some((q, _))) = (
                rustudio_core::attachment::in_part(doc, a, true),
                rustudio_core::attachment::in_part(doc, b, true),
            ) else {
                continue;
            };
            for (parent, child) in [(p, q), (q, p)] {
                let Some(part) = doc.dom.get_by_ref(child) else {
                    continue;
                };
                let Some(joint) = rig.joints_by_part.get(&part.name) else {
                    continue;
                };
                if joint.part0_ref == Some(parent) && joint.part1_ref == Some(child) {
                    links.insert(
                        part.name.clone(),
                        Constraint {
                            original: Some(r),
                            attachments: [a, b],
                        },
                    );
                    break;
                }
            }
        }
        // Authored constraints take precedence over the temporary R15 set.
        if !links.is_empty() {
            return Self {
                temporary: false,
                links,
                welds,
            };
        }
        Self::r15(doc, rig, model, welds).unwrap_or_default()
    }

    fn r15(doc: &Document, rig: &RigCache, model: Ref, welds: Vec<(Ref, Ref)>) -> Option<Self> {
        let mut links = HashMap::new();
        for &(child, parent) in R15_LINKS {
            let j = rig.joints_by_part.get(child)?;
            let (p, q) = (j.part0_ref?, j.part1_ref?);
            if j.kind == RigJointKind::Bone
                || j.part0_name.as_deref() != Some(parent)
                || doc.dom.get_by_ref(p)?.parent() != model
                || doc.dom.get_by_ref(q)?.parent() != model
            {
                return None;
            }
            let (a, b) =
                doc.dom.get_by_ref(p)?.children().iter().find_map(|&a| {
                    let att = doc.dom.get_by_ref(a)?;
                    if att.class.as_str() != "Attachment" {
                        return None;
                    }
                    let b =
                        *doc.dom.get_by_ref(q)?.children().iter().find(|&&r| {
                            doc.dom.get_by_ref(r).is_some_and(|i| i.name == att.name)
                        })?;
                    (doc.class_of(b)?.as_str() == "Attachment").then_some((a, b))
                })?;
            // The root motor is removed too, but there is no pelvis constraint.
            if part_ik_constraint(child).is_some() {
                links.insert(
                    child.to_owned(),
                    Constraint {
                        original: None,
                        attachments: [a, b],
                    },
                );
            }
        }
        Some(Self {
            temporary: true,
            links,
            welds,
        })
    }
}

/// The editor detaches the union of the effector and pin paths, even above
/// anchored links. The remaining limbs stay rigid and contribute inertia.
pub(super) fn active_paths(
    rig: &RigCache,
    effector: &str,
    pins: &HashSet<String>,
) -> HashSet<String> {
    let mut active = HashSet::new();
    for tip in std::iter::once(effector).chain(pins.iter().map(String::as_str)) {
        let mut name = tip;
        while let Some(j) = rig.joints_by_part.get(name) {
            if j.kind == RigJointKind::Bone || !active.insert(name.to_owned()) {
                break;
            }
            let Some(parent) = j.part0_name.as_deref() else {
                break;
            };
            name = parent;
        }
    }
    active
}

fn rest_axis(rig: &RigCache, parent: &str, child: &str) -> Option<Vec3> {
    let pos = |s: &str| rig.starting_pose.get(s).map(|cf| cf.pos);
    let here = pos(child)?;
    let next = rig.children_map.get(child).and_then(|children| {
        children
            .iter()
            .find(|name| rig.ik.links.contains_key(*name))
    });
    let direction = match next {
        Some(name) => pos(name)? - here,
        None => here - pos(parent)?,
    };
    direction.try_normalize()
}

fn add_constraint(
    doc: &Document,
    scratch: &mut Document,
    name: &str,
    link: &Constraint,
    axis: Option<Vec3>,
) -> Option<()> {
    let builder = if let Some(r) = link.original {
        let inst = doc.dom.get_by_ref(r)?;
        InstanceBuilder::new(inst.class).with_prop_map(inst.properties.clone())
    } else {
        let cfg = part_ik_constraint(name)?;
        let class = match cfg.kind {
            IkConstraintKind::Hinge => "HingeConstraint",
            IkConstraintKind::BallSocket => "BallSocketConstraint",
        };
        InstanceBuilder::new(class)
            .with_property("LimitsEnabled", cfg.limits_enabled)
            .with_property("LowerAngle", cfg.lower_angle)
            .with_property("UpperAngle", cfg.upper_angle)
            .with_property("TwistLimitsEnabled", cfg.twist_limits_enabled)
            .with_property("TwistLowerAngle", cfg.twist_lower_angle)
            .with_property("TwistUpperAngle", cfg.twist_upper_angle)
    };
    let mut att = [Ref::none(); 2];
    for (i, &a) in link.attachments.iter().enumerate() {
        let (part, mut frame) = rustudio_core::attachment::in_part(doc, a, true)?;
        scratch.dom.get_by_ref(part)?;
        // The plugin fixes axes on direct attachments only. Keep the
        // authored local rotation on nested sockets.
        if let Some(direction) =
            axis.filter(|_| doc.dom.get_by_ref(a).is_some_and(|i| i.parent() == part))
        {
            frame = cf32::with_axis(frame, direction);
        }
        att[i] = scratch.dom.insert(
            part,
            InstanceBuilder::new("Attachment").with_property("CFrame", frame.to_cframe()),
        );
    }
    let r = scratch.dom.insert(scratch.workspace()?, builder);
    let props = &mut scratch.dom.get_by_ref_mut(r)?.properties;
    props.insert("Attachment0".into(), att[0].into());
    props.insert("Attachment1".into(), att[1].into());
    props.insert("Enabled".into(), true.into());
    Some(())
}

pub fn solve_ik_drag(
    doc: &Document,
    rig: &RigCache,
    ik: &IkState,
    effector: &str,
    target: Xform,
    rotate: bool,
) -> Option<IkSolveResult> {
    if !rig.ik.supported() || !target.pos.is_finite() || !target.rot.is_finite() {
        return None;
    }
    let pins = effective_pinned_parts(rig, ik, effector);
    let active = active_paths(rig, effector, &pins);
    if !active.contains(effector) {
        return None;
    }
    let handle = *rig.part_refs.get(effector)?;
    let mut scratch = Document::empty();
    let ws = scratch
        .dom
        .insert(scratch.dom.root_ref(), InstanceBuilder::new("Workspace"));
    let mut world = HashMap::new();
    let mut copy_body = |r: Ref, pinned: bool| -> Option<()> {
        if world.contains_key(&r) {
            return Some(());
        }
        let frame = xform_of(doc, r)?;
        world.insert(r, frame);
        let mut body = InstanceBuilder::new(doc.class_of(r)?)
            .with_referent(r)
            .with_property("Anchored", Some(r) == rig.root_part_ref || pinned)
            .with_property("CanCollide", false)
            .with_property("CFrame", frame.to_cframe());
        for key in [
            "Size",
            "Shape",
            "Material",
            "CustomPhysicalProperties",
            "Massless",
        ] {
            if let Some(value) = doc.prop(r, key) {
                body = body.with_property(key, value);
            }
        }
        scratch.dom.insert(ws, body);
        Some(())
    };
    for name in &rig.hierarchy_order {
        if !rig.bone_map.contains_key(name) {
            copy_body(*rig.part_refs.get(name)?, pins.contains(name))?;
        }
    }
    // Welded props and accessories contribute to the limb's inertia.
    for &(a, b) in &rig.ik.welds {
        copy_body(a, false)?;
        copy_body(b, false)?;
    }
    for &(a, b) in &rig.ik.welds {
        scratch.dom.insert(
            ws,
            InstanceBuilder::new("Weld")
                .with_property("Part0", a)
                .with_property("Part1", b),
        );
    }
    for name in &rig.hierarchy_order {
        let Some(j) = rig.joints_by_part.get(name) else {
            continue;
        };
        if j.kind == RigJointKind::Bone {
            continue;
        }
        if !active.contains(name) {
            scratch.dom.insert(
                ws,
                InstanceBuilder::new("Weld")
                    .with_property("Part0", j.part0_ref?)
                    .with_property("Part1", j.part1_ref?),
            );
        } else if let Some(link) = rig.ik.links.get(name) {
            let parent = j.part0_name.as_deref()?;
            let ball = match link.original {
                Some(r) => doc.class_of(r)?.as_str() == "BallSocketConstraint",
                None => part_ik_constraint(name)?.kind == IkConstraintKind::BallSocket,
            };
            let axis = if ball && active.contains(parent) {
                rest_axis(rig, parent, name)
            } else {
                None
            };
            add_constraint(doc, &mut scratch, name, link, axis)?;
        }
    }
    let orig = *world.get(&handle)?;
    let mut solver = IkDragger::with_terrain(&scratch, &[handle], orig.pos, None);
    let (linear, angular) = if rotate {
        (TRANSLATION_STIFFNESS, ROTATION_STIFFNESS)
    } else {
        (MIN_TRANSLATION_STIFFNESS, MIN_ROTATION_STIFFNESS)
    };
    let moved = solver.move_clip_to(cf_mul(&target, &orig.inverse()), linear, angular);
    world.extend(moved);
    let mut joint_transforms = Vec::new();
    for name in rig
        .hierarchy_order
        .iter()
        .filter(|name| active.contains(*name))
    {
        let j = rig.joints_by_part.get(name)?;
        let p0 = world.get(&j.part0_ref?)?;
        let p1 = world.get(&j.part1_ref?)?;
        let local = cf_mul(&cf_mul(&cf_mul(&j.c0.inverse(), &p0.inverse()), p1), &j.c1);
        if !local.pos.is_finite() || !local.rot.is_finite() {
            return None;
        }
        joint_transforms.push((name.clone(), local.orthonormalized()));
    }
    Some(IkSolveResult {
        joint_transforms,
        actual_effector_world: world[&handle],
    })
}
