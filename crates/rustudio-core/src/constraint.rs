//! Studio's Model > Constraint menu, natively: join two selected parts (or
//! two attachments) with one of Roblox's mechanical constraints.
//!
//! Studio's ConstraintTool makes an Attachment in each part at the joint and
//! puts the constraint beside the parts with Attachment0 / Attachment1 set.
//! With two parts selected it inserts at once; the attachments meet at the
//! closest points of the two parts, so the joint starts where they touch
//! (or halfway across the gap), and both share one world frame so creating
//! the constraint does not move them.

use std::collections::HashSet;

use glam::{Mat3, Vec3};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::InstanceBuilder;

use crate::doc::{self, Document};
use crate::math::Xform;

/// Single-attachment mover constraints (`ConstraintData`: only `Attachment0`, never `Attachment1`).
pub fn is_one_attachment_constraint(class: &str) -> bool {
    matches!(class, "VectorForce" | "Torque" | "AngularVelocity" | "LinearVelocity")
}

/// Two-part constraints (`Part0`/`Part1`, parented directly under `Part0`).
pub fn is_two_part_constraint(class: &str) -> bool {
    matches!(class, "WeldConstraint" | "NoCollisionConstraint")
}

/// Constraints that allow both attachments on the same part (`IgnoreSamePartCheck = true`).
pub fn allows_same_part(class: &str) -> bool {
    matches!(class, "RopeConstraint" | "SpringConstraint")
}

/// The closest point to `p` on the oriented box `xf` × `size`.
fn closest_on_box(xf: &Xform, size: Vec3, p: Vec3) -> Vec3 {
    let inv = xf.inverse();
    let local = inv.apply(p);
    let h = size * 0.5;
    xf.apply(Vec3::new(
        local.x.clamp(-h.x, h.x),
        local.y.clamp(-h.y, h.y),
        local.z.clamp(-h.z, h.z),
    ))
}

/// 15-axis SAT OBB overlap test growing each half-extent by `tol` studs.
fn obb_overlap(xf0: &Xform, size0: Vec3, xf1: &Xform, size1: Vec3, tol: f32) -> bool {
    let ha = size0 * 0.5 + Vec3::splat(tol);
    let hb = size1 * 0.5 + Vec3::splat(tol);
    let ax = [xf0.rot.x_axis, xf0.rot.y_axis, xf0.rot.z_axis];
    let bx = [xf1.rot.x_axis, xf1.rot.y_axis, xf1.rot.z_axis];
    let t = xf1.pos - xf0.pos;
    let proj = |axis: Vec3, h: Vec3, xs: &[Vec3; 3]| {
        h.x * xs[0].dot(axis).abs() + h.y * xs[1].dot(axis).abs() + h.z * xs[2].dot(axis).abs()
    };
    for axis in ax.into_iter().chain(bx) {
        if t.dot(axis).abs() > proj(axis, ha, &ax) + proj(axis, hb, &bx) {
            return false;
        }
    }
    for i in ax {
        for j in bx {
            let c = i.cross(j);
            if c.length_squared() > 1e-8 {
                let axis = c.normalize();
                if t.dot(axis).abs() > proj(axis, ha, &ax) + proj(axis, hb, &bx) {
                    return false;
                }
            }
        }
    }
    true
}

/// `world` as a frame local to `part`.
fn to_local(part: &Xform, world: &Xform) -> Xform {
    let inv = part.inverse();
    Xform {
        pos: inv.apply(world.pos),
        rot: inv.rot * world.rot,
    }
}

fn is_attachment(doc: &Document, r: Ref) -> bool {
    doc.class_of(r).is_some_and(|c| doc::is_a(&c, "Attachment"))
}

fn is_part(doc: &Document, r: Ref) -> bool {
    doc.class_of(r).is_some_and(|c| doc::is_a(&c, "BasePart") && c != "Terrain")
}

fn parent_of(doc: &Document, r: Ref) -> Ref {
    doc.dom
        .get_by_ref(r)
        .map(|i| i.parent())
        .filter(|p| p.is_some())
        .unwrap_or_else(|| doc.default_parent())
}

fn build_two_part(doc: &mut Document, class: &str, p0: Ref, p1: Ref) -> Option<Ref> {
    if p0 == p1 || !is_two_part_constraint(class) || !is_part(doc, p0) || !is_part(doc, p1) {
        return None;
    }
    let mut b = InstanceBuilder::new(class)
        .with_name(doc::default_instance_name(class))
        .with_property("Part0", Variant::Ref(p0))
        .with_property("Part1", Variant::Ref(p1));
    if class == "WeldConstraint" {
        let xf0 = doc::xform_of(doc, p0)?;
        let xf1 = doc::xform_of(doc, p1)?;
        b = b
            .with_property("Enabled", Variant::Bool(true))
            .with_property("State", Variant::Int32(3))
            .with_property("CFrame0", Variant::CFrame(to_local(&xf0, &xf1).to_cframe()));
    }
    Some(doc.dom.insert(p0, b))
}

/// Inserts a 1-attachment mover constraint (`VectorForce`, `Torque`, `AngularVelocity`,
/// `LinearVelocity`) onto `target` (either a `BasePart` or an existing `Attachment`/`Bone`),
/// setting ONLY `Attachment0`.
pub fn insert_one_attachment(doc: &mut Document, class: &str, target: Ref) -> Option<Ref> {
    if !is_one_attachment_constraint(class) || !doc.exists(target) {
        return None;
    }
    let (a0, parent, made) = if is_attachment(doc, target) {
        let parent = crate::body::attachment_part(doc, target)
            .map(|p| parent_of(doc, p))
            .unwrap_or_else(|| parent_of(doc, target));
        (target, parent, Vec::new())
    } else if is_part(doc, target) {
        let ident = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
        let a0 = doc.dom.insert(
            target,
            InstanceBuilder::new("Attachment")
                .with_name(doc::default_instance_name("Attachment"))
                .with_property("CFrame", Variant::CFrame(ident.to_cframe())),
        );
        (a0, parent_of(doc, target), vec![(a0, target)])
    } else {
        return None;
    };
    let c = doc.dom.insert(
        parent,
        InstanceBuilder::new(class)
            .with_name(doc::default_instance_name(class))
            .with_property("Attachment0", Variant::Ref(a0)),
    );
    let mut created = made;
    created.push((c, parent));
    doc.record_drag(&format!("Insert {class}"), Vec::new(), created);
    Some(c)
}

/// Inserts `class` between `a` and `b`:
/// - 1-attachment classes (`VectorForce`, `Torque`, `AngularVelocity`, `LinearVelocity`):
///   creates/reuses one `Attachment` on `a` and sets ONLY `Attachment0`.
/// - 2-part classes (`WeldConstraint`, `NoCollisionConstraint`):
///   parents directly under `a` (`Part0 = a, Part1 = b`), setting `Enabled=true, State=3, CFrame0`
///   for `WeldConstraint`.
/// - 2-attachment `Constraint` subclasses:
///   creates meeting attachments on two parts (or reuses two attachments/Bones).
///   `RopeConstraint` & `SpringConstraint` allow both endpoints on the same part.
/// The whole creation is one undo step.
pub fn insert_between(doc: &mut Document, class: &str, a: Ref, b: Ref) -> Option<Ref> {
    if !doc.exists(a) {
        return None;
    }
    if is_one_attachment_constraint(class) {
        return insert_one_attachment(doc, class, a);
    }
    if !doc.exists(b) {
        return None;
    }
    if is_two_part_constraint(class) {
        let c = build_two_part(doc, class, a, b)?;
        doc.record_drag(&format!("Insert {class}"), Vec::new(), vec![(c, a)]);
        return Some(c);
    }
    if !doc::is_a(class, "Constraint") {
        return None;
    }
    let same_ok = allows_same_part(class);
    let (a0, a1, parent, made): (Ref, Ref, Ref, Vec<(Ref, Ref)>) =
        if is_attachment(doc, a) && is_attachment(doc, b) {
            if a == b {
                return None;
            }
            let p0 = crate::body::attachment_part(doc, a)?;
            let p1 = crate::body::attachment_part(doc, b)?;
            if p0 == p1 && !same_ok {
                return None;
            }
            (a, b, parent_of(doc, p0), Vec::new())
        } else if is_part(doc, a) && is_part(doc, b) {
            if a == b && !same_ok {
                return None;
            }
            let xf0 = doc::xform_of(doc, a)?;
            let xf1 = doc::xform_of(doc, b)?;
            let size0 = doc::vec3_of(doc.prop(a, "Size"))?;
            let size1 = doc::vec3_of(doc.prop(b, "Size"))?;
            let attach = |doc: &mut Document, part: Ref, local: Xform| {
                doc.dom.insert(
                    part,
                    InstanceBuilder::new("Attachment")
                        .with_name(doc::default_instance_name("Attachment"))
                        .with_property("CFrame", Variant::CFrame(local.to_cframe())),
                )
            };
            if a == b {
                let ident = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
                let a0 = attach(doc, a, ident);
                let a1 = attach(doc, a, ident);
                (a0, a1, parent_of(doc, a), vec![(a0, a), (a1, a)])
            } else {
                let p0 = closest_on_box(&xf0, size0, xf1.pos);
                let p1 = closest_on_box(&xf1, size1, xf0.pos);
                let joint = Xform {
                    pos: (p0 + p1) * 0.5,
                    rot: xf0.rot,
                };
                let a0 = attach(doc, a, to_local(&xf0, &joint));
                let a1 = attach(doc, b, to_local(&xf1, &joint));
                (a0, a1, parent_of(doc, a), vec![(a0, a), (a1, b)])
            }
        } else {
            return None;
        };
    let c = doc.dom.insert(
        parent,
        InstanceBuilder::new(class)
            .with_name(doc::default_instance_name(class))
            .with_property("Attachment0", Variant::Ref(a0))
            .with_property("Attachment1", Variant::Ref(a1)),
    );
    let mut created = made;
    created.push((c, parent));
    doc.record_drag(&format!("Insert {class}"), Vec::new(), created);
    Some(c)
}

/// Inserts `class` for an arbitrary editor `selection`, matching Studio's
/// `ConstraintTool.rbxm` (`ConstraintData` + `WeldInitiator`):
/// - 1-attachment classes: attaches to the first selected `Attachment`/`Bone` or `BasePart`.
/// - `WeldConstraint`: exact 2-part fast path when 2 `BasePart`s are directly selected;
///   otherwise expands Models/descendants to `BasePart`s and batch-welds all overlapping
///   pairs within `0.001` studs (skipping pairs already connected by an enabled rigid joint).
/// - `NoCollisionConstraint`: exact 2-part fast path only.
/// - 2-attachment classes: joins the first two selected items (or 1 part for `RopeConstraint` / `SpringConstraint`).
pub fn insert_constraint_for_selection(doc: &mut Document, class: &str, selection: &[Ref]) -> Vec<Ref> {
    if is_one_attachment_constraint(class) {
        let target = selection.iter().copied().find(|&r| is_attachment(doc, r) || is_part(doc, r)).or_else(|| {
            selection.iter().copied().find_map(|r| {
                doc.dom
                    .descendants_of(r)
                    .find(|i| is_part(doc, i.referent()))
                    .map(|i| i.referent())
            })
        });
        return target.and_then(|t| insert_one_attachment(doc, class, t)).into_iter().collect();
    }
    if is_two_part_constraint(class) {
        if selection.len() == 2 && is_part(doc, selection[0]) && is_part(doc, selection[1]) {
            return insert_between(doc, class, selection[0], selection[1]).into_iter().collect();
        }
        if class != "WeldConstraint" {
            return Vec::new();
        }
        // Expand selection (BaseParts, Models, Folders) into unique BaseParts.
        let mut parts = Vec::new();
        let mut seen = HashSet::new();
        for &r in selection {
            if !doc.exists(r) {
                continue;
            }
            for inst in doc.dom.descendants_of(r) {
                let pr = inst.referent();
                if is_part(doc, pr) && seen.insert(pr) {
                    parts.push(pr);
                }
            }
        }
        if parts.len() < 2 {
            return Vec::new();
        }
        // Collect already-connected enabled rigid pairs so we never duplicate welds.
        let mut connected: HashSet<(Ref, Ref)> = HashSet::new();
        for inst in doc.dom.descendants() {
            let jr = inst.referent();
            if crate::body::is_rigid_joint_inst(doc, jr) && crate::body::joint_enabled(doc, jr) {
                if let Some((p0, p1)) = crate::body::joint_parts(doc, jr) {
                    connected.insert((p0, p1));
                    connected.insert((p1, p0));
                }
            }
        }
        let geom: Vec<(Ref, Xform, Vec3)> = parts
            .into_iter()
            .filter_map(|p| Some((p, doc::xform_of(doc, p)?, doc::vec3_of(doc.prop(p, "Size"))?)))
            .collect();
        let mut out = Vec::new();
        let mut created = Vec::new();
        for i in 0..geom.len() {
            let (p0, xf0, s0) = geom[i];
            for &(p1, xf1, s1) in &geom[i + 1..] {
                if connected.contains(&(p0, p1)) {
                    continue;
                }
                if obb_overlap(&xf0, s0, &xf1, s1, 0.001) {
                    if let Some(w) = build_two_part(doc, "WeldConstraint", p0, p1) {
                        connected.insert((p0, p1));
                        connected.insert((p1, p0));
                        created.push((w, p0));
                        out.push(w);
                    }
                }
            }
        }
        if !created.is_empty() {
            doc.record_drag("Insert WeldConstraint", Vec::new(), created);
        }
        return out;
    }
    if selection.len() >= 2 {
        return insert_between(doc, class, selection[0], selection[1]).into_iter().collect();
    }
    if selection.len() == 1 && allows_same_part(class) && is_part(doc, selection[0]) {
        return insert_between(doc, class, selection[0], selection[0]).into_iter().collect();
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::CFrame;

    fn part(doc: &mut Document, parent: Ref, name: &str, x: f32) -> Ref {
        doc.insert(
            parent,
            doc::new_part(name, 1, Vec3::new(x, 0.0, 0.0), Vec3::splat(4.0), [128; 3]),
        )
    }

    #[test]
    fn two_parts_get_meeting_attachments_in_one_undo_step() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let a = part(&mut doc, ws, "A", 0.0);
        let b = part(&mut doc, ws, "B", 6.0);
        let undo = doc.undo_len();
        let c = insert_between(&mut doc, "HingeConstraint", a, b).expect("hinge");
        assert_eq!(doc.class_of(c).as_deref(), Some("HingeConstraint"));
        assert_eq!(doc.dom.get_by_ref(c).unwrap().parent(), ws);
        assert_eq!(doc.undo_len(), undo + 1, "one undo step");
        let a0 = match doc.prop(c, "Attachment0") {
            Some(Variant::Ref(r)) => r,
            v => panic!("Attachment0: {v:?}"),
        };
        let a1 = match doc.prop(c, "Attachment1") {
            Some(Variant::Ref(r)) => r,
            v => panic!("Attachment1: {v:?}"),
        };
        assert_eq!(doc.dom.get_by_ref(a0).unwrap().parent(), a);
        assert_eq!(doc.dom.get_by_ref(a1).unwrap().parent(), b);
        // The faces touch at x = 2 and x = 4; the attachments meet halfway.
        let w0 = crate::attachment::world(&doc, a0, true).unwrap();
        let w1 = crate::attachment::world(&doc, a1, true).unwrap();
        assert!((w0.pos - w1.pos).length() < 1e-4, "{:?} vs {:?}", w0.pos, w1.pos);
        assert!((w0.pos - Vec3::new(3.0, 0.0, 0.0)).length() < 1e-4, "{:?}", w0.pos);
        // Undo removes the attachments too; redo brings the three back.
        doc.undo();
        assert!(doc.dom.get_by_ref(c).is_none());
        assert!(doc.dom.get_by_ref(a0).is_none());
        assert!(doc.dom.get_by_ref(a1).is_none());
        doc.redo();
        assert!(doc.dom.get_by_ref(c).is_some());
        let a0b = match doc.prop(c, "Attachment0") {
            Some(Variant::Ref(r)) => r,
            v => panic!("Attachment0 after redo: {v:?}"),
        };
        assert!(doc.dom.get_by_ref(a0b).is_some());
    }

    #[test]
    fn selected_attachments_are_joined_as_they_are() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let a = part(&mut doc, ws, "A", 0.0);
        let b = part(&mut doc, ws, "B", 10.0);
        let attach = |doc: &mut Document, parent: Ref, x: f32| {
            doc.insert(
                parent,
                InstanceBuilder::new("Attachment")
                    .with_name("Attachment")
                    .with_property(
                        "CFrame",
                        Variant::CFrame(Xform { pos: Vec3::new(x, 0.0, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe()),
                    ),
            )
        };
        let a0 = attach(&mut doc, a, 2.0);
        let a1 = attach(&mut doc, b, -2.0);
        let attachments = doc.count_class("Attachment");
        let undo = doc.undo_len();
        let c = insert_between(&mut doc, "RigidConstraint", a0, a1).expect("rigid");
        assert_eq!(doc.count_class("Attachment"), attachments, "no new attachments");
        assert_eq!(doc.undo_len(), undo + 1, "one undo step");
        assert!(matches!(doc.prop(c, "Attachment0"), Some(Variant::Ref(r)) if r == a0));
        assert!(matches!(doc.prop(c, "Attachment1"), Some(Variant::Ref(r)) if r == a1));
    }

    #[test]
    fn a_part_and_an_attachment_are_not_a_joint() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let a = part(&mut doc, ws, "A", 0.0);
        let b = part(&mut doc, ws, "B", 6.0);
        let a0 = doc.insert(
            a,
            InstanceBuilder::new("Attachment")
                .with_property("CFrame", Variant::CFrame(CFrame::identity())),
        );
        assert!(insert_between(&mut doc, "HingeConstraint", a, a0).is_none());
        assert!(insert_between(&mut doc, "HingeConstraint", a, a).is_none());
        // RopeConstraint / SpringConstraint allow same-part attachments.
        assert!(insert_between(&mut doc, "RopeConstraint", a, a).is_some());
        assert!(insert_between(&mut doc, "SpringConstraint", a, a).is_some());
        // 1-attachment mover sets ONLY Attachment0 (never Attachment1).
        let vf = insert_constraint_for_selection(&mut doc, "VectorForce", &[a])[0];
        assert!(matches!(doc.prop(vf, "Attachment0"), Some(Variant::Ref(r)) if r.is_some()));
        assert!(doc.dom.get_by_ref(vf).unwrap().properties.get(&crate::ukey!("Attachment1")).is_none());
        // 2-part WeldConstraint & NoCollisionConstraint parent directly under Part0.
        let wc = insert_between(&mut doc, "WeldConstraint", a, b).expect("weld");
        assert_eq!(doc.dom.get_by_ref(wc).unwrap().parent(), a);
        assert_eq!(doc.prop(wc, "State"), Some(Variant::Int32(3)));
        assert_eq!(doc.prop(wc, "Enabled"), Some(Variant::Bool(true)));
        let nc = insert_between(&mut doc, "NoCollisionConstraint", a, b).expect("nocoll");
        assert_eq!(doc.dom.get_by_ref(nc).unwrap().parent(), a);
        // Batch weld (>2 parts) welds overlapping pairs within 0.001 studs and skips already-welded.
        let c = part(&mut doc, ws, "C", 4.0); // touches A (x in [-2,2]) at x=2 (C in [2,6])
        let far = part(&mut doc, ws, "Far", 20.0);
        let batch = insert_constraint_for_selection(&mut doc, "WeldConstraint", &[a, b, c, far]);
        // (A, B) already welded; (A, C) touches; (B, C) overlaps (B in [4,8], C in [2,6]); Far touches nothing.
        assert_eq!(batch.len(), 2);
    }
}
