//! Blender-style targets driving standard R6 motors. See checks/parity/r6-ik.md.
//! The hidden knee controls the orientation of one solid leg. No helper parts
//! or bones are inserted into the user's model or animation.
use super::{effective_pinned_parts, ident, read_cframe, IkSolveResult};
use crate::anim_editor::state::{IkState, RigCache, RigJointKind};
use glam::{Mat3, Vec3};
use rustudio_core::{
    doc::{vec3_of, xform_of, Document},
    math::{cf_mul, Xform},
    mech::{
        R6_IK_ARM_LENGTHS, R6_IK_FOOT_HEIGHT, R6_IK_HAND_Y, R6_IK_HIP_INSET, R6_IK_LEG_LENGTHS,
        R6_IK_POLE, R6_IK_TORSO_PIVOT,
    },
};

pub(crate) const CONTROLS: [&str; 5] = ["Torso", "Left Leg", "Right Leg", "Left Arm", "Right Arm"];
pub(crate) const LEGS: [&str; 2] = ["Left Leg", "Right Leg"];

pub(crate) fn supported(rig: &RigCache) -> bool {
    // Preserve the physical behavior of rigs with authored constraints.
    if rig.ik.supported() || rig.root_part_name.as_deref() != Some("HumanoidRootPart") {
        return false;
    }
    let Some(torso) = rig.part_refs.get("Torso") else {
        return false;
    };
    [
        "Torso",
        "Head",
        "Left Arm",
        "Right Arm",
        "Left Leg",
        "Right Leg",
    ]
    .iter()
    .all(|&name| {
        let parent = if name == "Torso" {
            rig.root_part_ref
        } else {
            Some(*torso)
        };
        rig.joints_by_part.get(name).is_some_and(|j| {
            j.kind == RigJointKind::Motor6D
                && parent.is_some()
                && j.part0_ref == parent
                && j.part1_ref.is_some()
                && j.part1_ref.as_ref() == rig.part_refs.get(name)
        })
    })
}

fn half_height(doc: &Document, rig: &RigCache, name: &str) -> Option<f32> {
    let h = vec3_of(doc.prop(*rig.part_refs.get(name)?, "Size"))?.y * 0.5;
    (h.is_finite() && h > 0.0).then_some(h)
}

/// Relative to the part, so gizmos and baked poses use the same target.
pub(crate) fn offset(doc: &Document, rig: &RigCache, ik: &IkState, name: &str) -> Option<Vec3> {
    let local = if name == "Torso" {
        Vec3::Y * R6_IK_TORSO_PIVOT
    } else {
        Limb::for_part(name, ik)?.tip
    };
    Some(local * half_height(doc, rig, name)?)
}

// Preview writes only part frames. Read the original local motors so every
// pointer update starts from the same pose, including after a reach clamp.
fn posed(doc: &Document, rig: &RigCache, name: &str, parent: Xform) -> Option<Xform> {
    let j = rig.joints_by_part.get(name)?;
    let transform = read_cframe(doc, j.joint_ref, "Transform").unwrap_or_else(ident);
    Some(cf_mul(
        &cf_mul(&cf_mul(&parent, &j.c0), &transform),
        &j.c1.inverse(),
    ))
}

struct Limb {
    tip: Vec3,
    lengths: [f32; 2],
    start_y: f32,
    bend: f32,
}

impl Limb {
    fn for_part(name: &str, ik: &IkState) -> Option<Self> {
        match name {
            "Left Leg" | "Right Leg" => Some(Self {
                tip: Vec3::Y * (R6_IK_FOOT_HEIGHT - 1.0),
                lengths: R6_IK_LEG_LENGTHS,
                start_y: 1.0 - R6_IK_HIP_INSET,
                bend: -1.0,
            }),
            "Left Arm" | "Right Arm" if ik.r6_hand_targets => Some(Self {
                tip: Vec3::Y * R6_IK_HAND_Y,
                lengths: R6_IK_ARM_LENGTHS,
                start_y: R6_IK_HAND_Y + R6_IK_ARM_LENGTHS.iter().sum::<f32>(),
                bend: 1.0,
            }),
            _ => None,
        }
    }

    /// A hidden two-link chain drives the rigid block from its lower link.
    fn lower_frame(&self, reach: Vec3, base: Mat3) -> (Mat3, Vec3) {
        let [upper, lower] = self.lengths;
        let d = reach.length().clamp((lower - upper).abs(), lower + upper);
        let cosine = if d == 0.0 {
            0.0
        } else {
            ((d * d + lower * lower - upper * upper) / (2.0 * d * lower)).clamp(-1.0, 1.0)
        };
        let up = (-reach).try_normalize().unwrap_or(base.y_axis);
        let pole = if self.bend < 0.0 {
            base * Vec3::new(0.0, R6_IK_POLE[0], R6_IK_POLE[1])
        } else {
            -base.z_axis
        };
        let side = pole
            .cross(up)
            .try_normalize()
            .or_else(|| base.y_axis.cross(up).try_normalize())
            .unwrap_or(base.x_axis);
        let frame = Mat3::from_cols(side, up, side.cross(up))
            * Mat3::from_rotation_x(self.bend * cosine.acos());
        (frame, -up * d)
    }
}

struct Pose<'a> {
    doc: &'a Document,
    rig: &'a RigCache,
    torso: Xform,
    base: Mat3,
}

impl Pose<'_> {
    fn solve_limb(
        &self,
        name: &str,
        limb: &Limb,
        new_torso: Xform,
        target: Option<Xform>,
    ) -> Option<Xform> {
        let j = self.rig.joints_by_part.get(name)?;
        let scale = half_height(self.doc, self.rig, name)?;
        let tip = limb.tip * scale;
        let original = posed(self.doc, self.rig, name, self.torso)?;
        let goal = target.unwrap_or(original);
        // Classic R6 hips sit on the outer edge. Use the neutral part centre
        // to support both those offsets and centred shoulder/hip motors.
        let socket = cf_mul(&j.c0, &j.c1.inverse()).apply(Vec3::Y * (limb.start_y * scale));
        let origin = new_torso.apply(socket);
        let reach = (goal.apply(tip) - origin) / scale;
        let start = (original.apply(tip) - self.torso.apply(socket)) / scale;
        // A turned foot also turns its pole. Recover the heading from the
        // keyed part so a second drag bends in the plane chosen by the artist.
        let heading = original
            .rot
            .x_axis
            .cross(self.base.y_axis)
            .try_normalize()
            .unwrap_or(self.base.z_axis);
        let base = Mat3::from_cols(self.base.y_axis.cross(heading), self.base.y_axis, heading);
        let (from, _) = limb.lower_frame(start, base);
        let (to, clamped) = limb.lower_frame(reach, base);
        // Carry any previously keyed orientation offset through the solve.
        // This also removes the small pre-bend in the Blender rest pose.
        let rot = to * from.transpose() * goal.rot;
        Some(Xform {
            pos: origin + clamped * scale - rot * tip,
            rot,
        })
    }
}

pub(super) fn solve(
    doc: &Document,
    rig: &RigCache,
    ik: &IkState,
    name: &str,
    target: Xform,
) -> Option<IkSolveResult> {
    let root = xform_of(doc, rig.root_part_ref?)?;
    let torso = posed(doc, rig, "Torso", root)?;
    let pose = Pose {
        doc,
        rig,
        torso,
        base: root.rot,
    };
    let mut joint_transforms = Vec::new();
    let mut key = |part: &str, parent: Xform, world: Xform| -> Option<()> {
        let j = rig.joints_by_part.get(part)?;
        let local = cf_mul(&parent, &j.c0)
            .to_local(&cf_mul(&world, &j.c1))
            .orthonormalized();
        if !local.pos.is_finite() || !local.rot.is_finite() {
            return None;
        }
        joint_transforms.push((part.to_owned(), local));
        Some(())
    };
    let mut actual = target;
    if name == "Torso" {
        key(name, root, target)?;
        let pins = effective_pinned_parts(rig, ik, name);
        for child in rig.children_map.get("Torso")? {
            let pinned = pins.contains(child);
            let world = if pinned {
                if let Some(limb) = Limb::for_part(child, ik) {
                    pose.solve_limb(child, &limb, target, None)?
                } else {
                    posed(doc, rig, child, torso)?
                }
            } else if child == "Head" && !torso.rot.abs_diff_eq(target.rot, 1e-6) {
                // The head follows the neck position without inheriting torso roll.
                let head = posed(doc, rig, child, torso)?;
                let neck = rig.joints_by_part.get(child)?.c1.pos;
                let pivot = target.apply(torso.to_local_point(head.apply(neck)));
                Xform {
                    pos: pivot - head.rot * neck,
                    rot: head.rot,
                }
            } else {
                continue;
            };
            key(child, target, world)?;
        }
    } else {
        let j = rig.joints_by_part.get(name)?;
        if j.kind == RigJointKind::Bone {
            return None;
        }
        let parent = xform_of(doc, j.part0_ref?)?;
        if let Some(limb) = Limb::for_part(name, ik) {
            actual = pose.solve_limb(name, &limb, torso, Some(target))?;
        }
        key(name, parent, actual)?;
    }
    Some(IkSolveResult {
        joint_transforms,
        actual_effector_world: actual,
    })
}
