//! Body parts, rigid joints and humanoid states: the little that the physics
//! simulation, the renderer's skinning and the Engine's rigs all read. Part
//! names are Roblox's, joints hold two parts by Part0 / Part1 (or by
//! attachments), and a Humanoid is in one state at a time.

use glam::{Mat3, Vec3};
use rbx_dom_weak::types::{Ref, Variant};

use crate::doc::{self, Document};
use crate::math::Xform;

/// Which body colour a part takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limb {
    Head,
    Torso,
    LeftArm,
    RightArm,
    LeftLeg,
    RightLeg,
    Root,
}

/// Which body colour an R6 / R15 part name takes.
/// A character body part's name (R6 or R15, Head included).
pub fn is_body_part_name(name: &str) -> bool {
    limb_of(name).is_some()
}

pub fn limb_of(name: &str) -> Option<Limb> {
    Some(match name {
        "Head" => Limb::Head,
        "Torso" | "UpperTorso" | "LowerTorso" => Limb::Torso,
        "Left Arm" | "LeftUpperArm" | "LeftLowerArm" | "LeftHand" => Limb::LeftArm,
        "Right Arm" | "RightUpperArm" | "RightLowerArm" | "RightHand" => Limb::RightArm,
        "Left Leg" | "LeftUpperLeg" | "LeftLowerLeg" | "LeftFoot" => Limb::LeftLeg,
        "Right Leg" | "RightUpperLeg" | "RightLowerLeg" | "RightFoot" => Limb::RightLeg,
        _ => return None,
    })
}

/// The CanCollide a Humanoid gives the character part of this name as it
/// enters the Workspace: its torso collides, its arms and legs don't. None
/// for the parts it leaves alone (Head, HumanoidRootPart, anything else).
pub fn humanoid_can_collide(name: &str) -> Option<bool> {
    match limb_of(name)? {
        Limb::Head | Limb::Root => None,
        Limb::Torso => Some(true),
        Limb::LeftArm | Limb::RightArm | Limb::LeftLeg | Limb::RightLeg => Some(false),
    }
}

/// Joint classes that can hold two parts rigidly together (one assembly).
/// Note: `AnimationConstraint` is only rigid when `IsKinematic == true`;
/// prefer [`is_rigid_joint_inst`] when a [`Document`] is available.
pub fn is_rigid_joint(class: &str) -> bool {
    matches!(
        class,
        "RigidConstraint"
            | "WeldConstraint"
            | "Weld"
            | "ManualWeld"
            | "Motor6D"
            | "Motor"
            | "AnimationConstraint"
            | "Snap"
            | "Glue"
            | "ManualGlue"
    )
}

/// Whether joint instance `j` holds its two parts rigidly together right now.
/// Unlike [`is_rigid_joint`], checks `AnimationConstraint.IsKinematic == true`
/// (in Studio `AnimationConstraint.IsKinematic` defaults to `false`).
pub fn is_rigid_joint_inst(doc: &Document, j: Ref) -> bool {
    let Some(class) = doc.class_of(j) else { return false };
    if class == "AnimationConstraint" {
        return matches!(doc.prop(j, "IsKinematic"), Some(Variant::Bool(true)));
    }
    is_rigid_joint(class.as_str())
}

/// Whether a joint or constraint is on. WeldConstraint never saves or
/// replicates `Enabled`: a file and the Team Create wire carry `State`
/// (Studio saves 3 for an enabled weld and 0 for a disabled one; the live
/// wire sends 1), so bit 0 is Enabled. A script's write lands in `Enabled`.
pub fn joint_enabled(doc: &Document, j: Ref) -> bool {
    let Some(i) = doc.dom.get_by_ref(j) else { return false };
    match i.properties.get(&crate::ukey!("Enabled")) {
        Some(Variant::Bool(b)) => return *b,
        _ => {}
    }
    match i.properties.get(&crate::ukey!("State")) {
        Some(Variant::Int32(s)) if i.class == "WeldConstraint" => s & 1 != 0,
        _ if i.class == "WeldConstraint" => true,
        _ => !matches!(doc.prop(j, "Enabled"), Some(Variant::Bool(false))),
    }
}

/// Joint class priority for multi-anchor claiming and spanning-tree selection
/// (adapted from roblox-engine-emulator src/world/joints.rs). The JointInstance
/// welds share one rank: the later-made one wins between them (REE
/// tools/parity/expected/assembly_roots.txt "k Weld-ManualWeld U=B").
pub fn union_rank(class: &str) -> u8 {
    match class {
        "Weld" | "ManualWeld" | "Snap" | "Glue" | "ManualGlue" => 0,
        "RigidConstraint" => 1,
        "WeldConstraint" => 2,
        "Motor" => 3,
        "Motor6D" => 4,
        "AnimationConstraint" => 5,
        _ => 6,
    }
}

/// Whether one of `incident` (the live rigid joints at one of `joint`'s parts)
/// joins the same two parts and ranks ahead of `joint` (`union_rank`). That one
/// then holds the parts, and `joint` moves neither of them. A Weld added
/// between a Motor6D's two parts takes over in the same frame, even while the
/// motor's Transform is still changing [Studio Play 2026-12-22, a dead R6
/// character given a Weld beside its RootJoint: root and torso meet in that
/// frame on the server and the client, and the Transform takes another 0.1 s to
/// fade from 1.40 rad].
pub fn outranked_joint(doc: &Document, joint: Ref, mut incident: impl Iterator<Item = Ref>) -> bool {
    let Some(rank) = doc.class_of(joint).map(|c| union_rank(c.as_str())).filter(|r| *r > 0) else { return false };
    let Some((a, b)) = joint_parts(doc, joint) else { return false };
    incident.any(|j| {
        j != joint
            && doc.class_of(j).is_some_and(|c| union_rank(c.as_str()) < rank)
            && joint_parts(doc, j).is_some_and(|ends| ends == (a, b) || ends == (b, a))
    })
}

/// A saved ManualWeld can close a loop through a scripted Weld (the Racing
/// car's rear suspension). If the Weld's other side is already reachable,
/// let it place this part, independent of the order of siblings in the file.
/// Only consider live edges from the caller's assembly graph.
pub fn redundant_manual_weld(
    doc: &Document,
    joint: Ref,
    child: Ref,
    incident: &[Ref],
    reached: impl Fn(Ref) -> bool,
) -> bool {
    incident.len() > 1
        && doc.class_of(joint).is_some_and(|c| c == "ManualWeld")
        && incident.iter().any(|&j| {
            doc.class_of(j).is_some_and(|c| c == "Weld")
                && joint_parts(doc, j).is_some_and(|(a, b)| {
                    (a == child && reached(b)) || (b == child && reached(a))
                })
        })
}

/// The part an attachment belongs to (its nearest BasePart ancestor).
pub fn attachment_part(doc: &Document, a: Ref) -> Option<Ref> {
    let mut cur = doc.dom.get_by_ref(a)?.parent();
    while let Some(i) = doc.dom.get_by_ref(cur) {
        if doc::is_a(&i.class, "BasePart") {
            return Some(cur);
        }
        cur = i.parent();
    }
    None
}

/// The two parts a rigid joint holds: Part0 / Part1 (alias-aware: files and
/// the live wire keep a WeldConstraint's as Part0Internal / Part1Internal),
/// a RigidConstraint's attachments' parts, or an AnimationConstraint's
/// (`joint_frames`: its Part0 / Part1 are derived from its attachments and
/// neither saved nor replicated, api-dump.json; R15 rigs with
/// StarterPlayer.AvatarJointUpgrade are jointed with them). None while
/// either part is not in the DOM (a reference whose instance was removed,
/// or hasn't arrived): such a joint holds nothing.
pub fn joint_parts(doc: &Document, j: Ref) -> Option<(Ref, Ref)> {
    let class = doc.class_of(j)?;
    let pr = |k: rbx_dom_weak::Ustr| match doc.prop_key(j, k) {
        Some(Variant::Ref(x)) if x.is_some() && doc.dom.get_by_ref(x).is_some() => Some(x),
        _ => None,
    };
    if class == "RigidConstraint" {
        return Some((
            attachment_part(doc, pr(crate::ukey!("Attachment0"))?)?,
            attachment_part(doc, pr(crate::ukey!("Attachment1"))?)?,
        ));
    }
    if class == "AnimationConstraint" {
        return joint_frames(doc, j).map(|(p0, p1, _, _)| (p0, p1));
    }
    Some((pr(crate::ukey!("Part0"))?, pr(crate::ukey!("Part1"))?))
}

/// A joint's two parts and frames, for every class that holds parts by a
/// C0 / C1 pair: JointInstances by Part0 / Part1 / C0 / C1, an
/// AnimationConstraint by its attachments (Studio derives its Part0 /
/// Part1 / C0 / C1 from them).
pub fn joint_frames(doc: &Document, r: Ref) -> Option<(Ref, Ref, Xform, Xform)> {
    joint_frames_for(doc, doc.dom.get_by_ref(r)?)
}

/// Resolve joint frames when the joint instance is already available.
pub fn joint_frames_for(doc: &Document, i: &rbx_dom_weak::Instance) -> Option<(Ref, Ref, Xform, Xform)> {
    let refp = |k: rbx_dom_weak::Ustr| match i.properties.get(&k) {
        Some(Variant::Ref(x)) if x.is_some() && doc.dom.get_by_ref(*x).is_some() => Some(*x),
        _ => None,
    };
    let cf_of = |x: &rbx_dom_weak::Instance, k: rbx_dom_weak::Ustr| match x.properties.get(&k) {
        Some(Variant::CFrame(c)) => Xform::from_cframe(c),
        _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
    };
    if matches!(i.class.as_str(), "AnimationConstraint" | "RigidConstraint") {
        if let (Some(a0), Some(a1)) = (refp(crate::ukey!("Attachment0")), refp(crate::ukey!("Attachment1"))) {
            let (p0, c0) = crate::attachment::in_part(doc, a0, true)?;
            let (p1, c1) = crate::attachment::in_part(doc, a1, true)?;
            return Some((p0, p1, c0, c1));
        }
        return None;
    }
    Some((refp(crate::ukey!("Part0"))?, refp(crate::ukey!("Part1"))?, cf_of(i, crate::ukey!("C0")), cf_of(i, crate::ukey!("C1"))))
}

/// A `WeldConstraint`'s latched offset (`Part0⁻¹ · Part1`) if it has one:
/// once a weld has been active, Roblox stores the offset in `CFrame0` and sets
/// `State` bit 2 (saved: 3 enabled, 0 disabled; a weld that was never in the
/// Workspace saves `State` 1 and an identity `CFrame0`, which holds nothing).
/// A stored non-identity `CFrame0` counts too (the live wire carries `State` 1).
pub fn weld_offset(doc: &Document, j: Ref) -> Option<Xform> {
    let i = doc.dom.get_by_ref(j)?;
    let stored = match i.properties.get(&crate::ukey!("CFrame0")) {
        Some(Variant::CFrame(c)) => Some(Xform::from_cframe(c)),
        _ => None,
    };
    let active = matches!(i.properties.get(&crate::ukey!("State")), Some(Variant::Int32(s)) if s & 2 != 0);
    let ident = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
    match stored {
        Some(x) if active => Some(x),
        None if active => Some(ident),
        Some(x) if !(x.pos.length() < 1e-6 && x.rot.abs_diff_eq(ident.rot, 1e-6)) => Some(x),
        _ => None,
    }
}

/// Humanoid states this simulation produces (Enum.HumanoidStateType names).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]

pub enum State {
    Running,
    Jumping,
    Freefall,
    Landed,
    Dead,
    Seated,
    Climbing,
    Swimming,
    FallingDown,
    GettingUp,
    PlatformStanding,
    Ragdoll,
    Physics,
}

impl State {
    /// From an Enum.HumanoidStateType name (the states this simulation has).
    pub fn from_name(n: &str) -> Option<State> {
        Some(match n {
            "Running" | "RunningNoPhysics" => State::Running,
            "Jumping" => State::Jumping,
            "Freefall" => State::Freefall,
            "Landed" => State::Landed,
            "Dead" => State::Dead,
            "Seated" => State::Seated,
            "Climbing" => State::Climbing,
            "Swimming" => State::Swimming,
            "FallingDown" => State::FallingDown,
            "GettingUp" => State::GettingUp,
            "PlatformStanding" => State::PlatformStanding,
            "Ragdoll" => State::Ragdoll,
            "Physics" => State::Physics,
            _ => return None,
        })
    }

    pub fn enum_name(self) -> &'static str {
        match self {
            State::Running => "Running",
            State::Jumping => "Jumping",
            State::Freefall => "Freefall",
            State::Landed => "Landed",
            State::Dead => "Dead",
            State::Seated => "Seated",
            State::Climbing => "Climbing",
            State::Swimming => "Swimming",
            State::FallingDown => "FallingDown",
            State::GettingUp => "GettingUp",
            State::PlatformStanding => "PlatformStanding",
            State::Ragdoll => "Ragdoll",
            State::Physics => "Physics",
        }
    }
}
