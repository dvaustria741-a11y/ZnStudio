//! Studio 0.750 RobustRetargeter, the common-label FK pass (mode 4)
//! and source-only joint merging. Limb IK is a separate operation.
//! See checks/retargeting/robust.md for the dispatch and frame conventions.

use super::*;
use rbx_dom_weak::{ustr, Ustr};
use rustc_hash::{FxHashMap, FxHashSet};

// The order in HumanoidRigDescription:GetJointNames(), also the table
// walked by Studio's rig builder. The gaps are other RigLabel values.
const LABELS: [(u32, &str); 22] = [
    (2, "Root"),
    (11, "Waist"),
    (23, "Spine"),
    (24, "Chest"),
    (20, "Neck"),
    (25, "HeadBase"),
    (26, "LeftClavicle"),
    (12, "LeftShoulder"),
    (13, "LeftElbow"),
    (14, "LeftWrist"),
    (27, "RightClavicle"),
    (16, "RightShoulder"),
    (17, "RightElbow"),
    (18, "RightWrist"),
    (3, "LeftHip"),
    (4, "LeftKnee"),
    (5, "LeftAnkle"),
    (28, "LeftToeBase"),
    (7, "RightHip"),
    (8, "RightKnee"),
    (9, "RightAnkle"),
    (29, "RightToeBase"),
];

#[derive(Clone, Debug, Default)]
pub(super) struct Metadata {
    pub described: bool,
    hip_height: f32,
    scale: f32,
    /// Animated instances indexed like Rig::nodes. The root has no joint.
    pub targets: Vec<Ref>,
}

impl Metadata {
    pub fn decode(generic: &[u8]) -> Self {
        // AnimationRigData.Generic v2/v3: version, hip height, extents,
        // origin (quaternion + position), described. Only v3 appends
        // the independent completeness bit.
        if generic.len() < 8 || !matches!(u32::from_le_bytes(generic[..4].try_into().unwrap()), 2 | 3) {
            return Self::default();
        }
        Self {
            described: generic.get(48).is_some_and(|byte| *byte != 0),
            hip_height: f32::from_le_bytes(generic[4..8].try_into().unwrap()),
            ..Self::default()
        }
    }

    pub fn model(doc: &Document, model: Ref, humanoid: Option<Ref>) -> Self {
        let number = |r, key| match doc.prop(r, key) {
            Some(Variant::Float32(v)) => v,
            Some(Variant::Float64(v)) => v as f32,
            _ => 0.0,
        };
        Self {
            targets: vec![Ref::none()],
            hip_height: humanoid.map_or(0.0, |r| number(r, "HipHeight")),
            scale: number(model, "Scale"),
            ..Self::default()
        }
    }
}

/// An AnimationConstraint's parent attachment may be on a clavicle, a
/// chest bone, etc. Stop at that Bone so its T-pose participates exactly
/// once. Live Transform properties do not enter the rest rig.
fn attachment_parent(doc: &Document, a: Ref) -> Option<(Ref, Tq)> {
    let mut r = a;
    let mut offset = TQ_ID;
    while let Some(i) = doc.dom.get_by_ref(r) {
        if i.class == "Bone" || rustudio_core::doc::is_a(&i.class, "BasePart") {
            return Some((r, offset));
        }
        offset = comp(tq_of(&rustudio_core::attachment::local(doc, r, false)), offset);
        r = i.parent();
    }
    None
}

fn edge(doc: &Document, i: &rbx_dom_weak::Instance) -> Option<(Ref, Ref, Tq, Tq)> {
    let r = i.referent();
    match i.class.as_str() {
        "Bone" => {
            let (parent, offset) = attachment_parent(doc, i.parent())?;
            Some((
                parent,
                r,
                comp(offset, tq_of(&rustudio_core::attachment::local(doc, r, false))),
                TQ_ID,
            ))
        }
        "AnimationConstraint" => {
            let a = |key| match doc.prop(r, key)? {
                Variant::Ref(a) => attachment_parent(doc, a),
                _ => None,
            };
            let (p0, c0) = a("Attachment0")?;
            let (p1, c1) = a("Attachment1")?;
            Some((p0, p1, c0, c1))
        }
        "Motor6D" => {
            let (p0, p1, c0, c1) = rustudio_core::body::joint_frames_for(doc, i)?;
            Some((p0, p1, tq_of(&c0), tq_of(&c1)))
        }
        _ => None,
    }
}

pub(super) fn build(doc: &Document, model: Ref, root: Ref, desc: Ref, mut meta: Metadata) -> Rig {
    meta.described = true;
    let mut edges = FxHashMap::<Ref, Vec<_>>::default();
    for i in doc.dom.descendants_of(model) {
        if let Some((p0, p1, c0, c1)) = edge(doc, i) {
            edges.entry(p0).or_default().push((p1, i.referent(), c0, c1));
        }
    }
    let name = |r| doc.dom.get_by_ref(r).map(|i| i.name.clone()).unwrap_or_default();
    let mut nodes = vec![Node {
        name: name(root),
        label: 0,
        parent: None,
        pre: TQ_ID,
        post: TQ_ID,
        t: TQ_ID,
    }];
    let mut placed = FxHashSet::default();
    placed.insert(root);
    let mut parts = vec![(root, TQ_ID)];
    let mut idx = 0;
    while idx < parts.len() {
        let (p0, parent_offset) = parts[idx];
        for (p1, channel, c0, c1) in edges.remove(&p0).unwrap_or_default() {
            if !placed.insert(p1) {
                continue;
            }
            nodes.push(Node {
                name: name(p1),
                label: 0,
                parent: Some(idx),
                pre: comp(parent_offset, c0),
                post: TQ_ID,
                t: TQ_ID,
            });
            meta.targets.push(channel);
            parts.push((p1, tinv(c1)));
        }
        idx += 1;
    }

    // A Bone is normally named for its own channel. An AnimationConstraint
    // is often named for the label and parented to the part it drives.
    for (label, key) in LABELS {
        let Some(Variant::Ref(r)) = doc.prop(desc, key) else {
            continue;
        };
        let Some(joint) = doc.dom.get_by_ref(r) else { continue };
        let by_name = |name: &str| nodes.iter().position(|n| n.name == name);
        let index = by_name(&joint.name).or_else(|| by_name(&doc.dom.get_by_ref(joint.parent())?.name));
        let Some(i) = index else { continue };
        nodes[i].label = label;
        nodes[i].t = match doc.prop(desc, &format!("{key}TposeAdjustment")) {
            Some(Variant::CFrame(cf)) => tq_of(&Xform::from_cframe(&cf)),
            _ => TQ_ID,
        };
    }
    Rig { nodes, meta }
}

/// World joint frames after the local T adjustment and before the
/// joint's own post. Both rigs use HumanoidRootPart-relative frames.
fn frames(rig: &Rig) -> Option<Vec<Tq>> {
    let mut frames = vec![None; rig.nodes.len()];
    let mut path = Vec::new();
    for idx in 0..rig.nodes.len() {
        let mut i = Some(idx);
        while let Some(j) = i {
            if frames.get(j)?.is_some() {
                break;
            }
            if path.len() >= rig.nodes.len() {
                return None;
            }
            path.push(j);
            i = rig.nodes[j].parent;
        }
        while let Some(j) = path.pop() {
            let n = &rig.nodes[j];
            let parent = match n.parent {
                Some(p) => comp(frames[p]?, rig.nodes[p].post),
                None => TQ_ID,
            };
            frames[j] = Some(comp(parent, comp(n.pre, n.t)));
        }
    }
    frames.into_iter().collect()
}

fn identity(t: Tq) -> bool {
    t.p == Vec3::ZERO && t.q.xyz() == Vec3::ZERO && t.q.w.abs() == 1.0
}

fn size(meta: &Metadata, frames: impl Iterator<Item = Tq>) -> f32 {
    let (mut min, mut max) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
    for t in frames {
        if identity(t) {
            continue;
        }
        min = min.min(t.p);
        max = max.max(t.p);
    }
    let height = if max.x > min.x && max.y > min.y {
        max.y - min.y
    } else {
        5.0
    };
    let hip = if meta.hip_height.is_finite() && meta.hip_height > 0.0 {
        meta.hip_height
    } else {
        height * 0.4
    };
    let scale = if meta.scale.is_finite() && meta.scale > 0.0 {
        meta.scale
    } else {
        1.0
    };
    (height + hip) * 0.5 / scale
}

#[derive(Clone, Debug)]
pub(crate) struct Channel {
    pub source: (Ustr, Ustr),
    a: Quat,
    b: Quat,
    from: Vec3,
    to: Vec3,
    scale: f32,
    merge: Option<Box<Merge>>,
}

// Studio, parent RigLabel table.
// This is independent of the names and hierarchy of the authored rig.
const PARENT: [u32; 30] = [
    0, 0, 0, 2, 3, 4, 0, 2, 7, 8, 0, 2, 26, 12, 13, 0, 27, 16, 17, 0, 24, 0, 0, 11, 23, 20, 24, 24, 5, 9,
];

fn source_name(src: &Rig, node: &Node) -> (Ustr, Ustr) {
    let parent = node.parent.map_or("", |p| &src.nodes[p].name);
    (ustr(parent), ustr(&node.name))
}

#[derive(Clone, Debug)]
struct Extra {
    source: (Ustr, Ustr),
    left: Quat,
    right: Quat,
}

impl Extra {
    fn rotation(&self, pose: Xform) -> Quat {
        qmul(qmul(self.left, Quat::from_mat3(&pose.rot)), self.right)
    }
}

#[derive(Clone, Debug)]
struct Merge {
    before: Vec<Extra>,
    after: Option<Extra>,
    target: Quat,
    inv_t: Quat,
}

impl Merge {
    fn plan(
        src: &Rig,
        tgt: &Rig,
        frames: &[Option<(usize, Tq)>],
        node: &Node,
        world: Quat,
        target: Quat,
    ) -> Option<Box<Self>> {
        // Studio changes each additional rotation into the shared
        // source joint's basis, removing its own authored T adjustment.
        let extra = |label| {
            let (i, frame) = frames[LABELS.iter().position(|&(l, _)| l == label)?]?;
            let n = &src.nodes[i];
            let right = qmul(frame.q.conjugate(), world);
            Some(Extra {
                source: source_name(src, n),
                left: qmul(right.conjugate(), n.t.q.conjugate()),
                right,
            })
        };
        // Studio stops at the first label on the target. Missing
        // ancestors compose from the top down. Only Neck also consumes
        // a missing descendant (HeadBase), after its own rotation.
        let mut before = Vec::new();
        let mut label = PARENT[node.label as usize];
        while label != 0 && tgt.by_label(label).is_none() {
            if let Some(term) = extra(label) {
                before.push(term);
            }
            label = PARENT[label as usize];
        }
        let after = if node.label == 20 && tgt.by_label(25).is_none() {
            extra(25)
        } else {
            None
        };
        if before.is_empty() && after.is_none() {
            return None;
        }
        before.reverse();
        Some(Box::new(Self { before, after, target, inv_t: node.t.q.conjugate() }))
    }
}

impl Channel {
    fn translation(&self, p: Vec3) -> Vec3 {
        qrot(self.a, (p - self.from) * self.scale) + self.to
    }

    pub fn apply(&self, pose: Xform) -> Xform {
        Xform {
            rot: Mat3::from_quat(qmul(qmul(self.a, Quat::from_mat3(&pose.rot)), self.b)),
            pos: self.translation(pose.pos),
        }
    }

    #[inline]
    pub fn evaluate<E>(
        &self,
        pose: Option<Xform>,
        sample: impl Fn((Ustr, Ustr)) -> Result<Option<Xform>, E>,
    ) -> Result<Option<Xform>, E> {
        let Some(merge) = &self.merge else {
            return Ok(pose.map(|p| self.apply(p)));
        };
        self.evaluate_merge(merge, pose, sample)
    }

    // Keep the extra samples and quaternion products out of the ordinary
    // keyframe loop, including described joints with equal segmentation.
    #[inline(never)]
    fn evaluate_merge<E>(
        &self,
        merge: &Merge,
        pose: Option<Xform>,
        sample: impl Fn((Ustr, Ustr)) -> Result<Option<Xform>, E>,
    ) -> Result<Option<Xform>, E> {
        // Studio. The shared pose can be absent
        // while the collapsed joints animate. Only it supplies translation.
        let mut active = pose.is_some();
        let mut before = Quat::IDENTITY;
        for term in &merge.before {
            if let Some(p) = sample(term.source)? {
                before = qmul(before, term.rotation(p));
                active = true;
            }
        }
        let mut q = qmul(qmul(merge.target, before), merge.inv_t);
        if let Some(p) = pose {
            q = qmul(q, Quat::from_mat3(&p.rot));
        }
        if let Some(term) = &merge.after {
            if let Some(p) = sample(term.source)? {
                q = qmul(q, term.rotation(p));
                active = true;
            }
        }
        Ok(active.then(|| Xform {
            rot: Mat3::from_quat(qmul(q, self.b).normalize()),
            pos: self.translation(pose.map_or(Vec3::ZERO, |p| p.pos)),
        }))
    }
}

pub(super) type Channels = FxHashMap<Ref, Channel>;

pub(super) fn bind(src: &Rig, tgt: &Rig) -> Retargeter {
    let (Some(sf), Some(tf)) = (frames(src), frames(tgt)) else {
        return Retargeter {
            root_scale: 1.0,
            ..Retargeter::default()
        };
    };
    let root = |rig: &Rig| rig.nodes.iter().position(|n| n.name == "HumanoidRootPart");
    let (so, to) = match (root(src), root(tgt)) {
        (Some(s), Some(t)) => (tinv(sf[s]), tinv(tf[t])),
        _ => (TQ_ID, TQ_ID),
    };
    let world =
        |rig: &Rig, fs: &[Tq], base| LABELS.map(|(label, _)| rig.by_label(label).map(|i| (i, comp(base, fs[i]))));
    let s = world(src, &sf, so);
    let t = world(tgt, &tf, to);
    let scale = size(&tgt.meta, t.iter().flatten().map(|x| x.1)) / size(&src.meta, s.iter().flatten().map(|x| x.1));
    let mut channels = Channels::default();
    for (source, target) in s.into_iter().zip(t) {
        let (Some((i, ws)), Some((j, wt))) = (source, target) else {
            continue;
        };
        let Some(&instance) = tgt.meta.targets.get(j).filter(|r| r.is_some()) else {
            continue;
        };
        let (n, m) = (&src.nodes[i], &tgt.nodes[j]);
        // B changes the joint's world basis. A sends the source's local
        // T to the target's local T, so A * Tsrc * B = Ttgt.
        let b = if identity(ws) || identity(wt) {
            Quat::IDENTITY
        } else {
            qmul(ws.q.conjugate(), wt.q)
        };
        let target = qmul(m.t.q, b.conjugate());
        let a = qmul(target, n.t.q.conjugate());
        channels.insert(
            instance,
            Channel {
                source: source_name(src, n),
                a,
                b,
                from: n.t.p,
                to: m.t.p,
                scale,
                merge: Merge::plan(src, tgt, &s, n, ws.q, target),
            },
        );
    }
    Retargeter {
        robust: Some(channels),
        root_scale: 1.0,
        ..Retargeter::default()
    }
}

#[cfg(test)]
#[path = "anim_merge_tests.rs"]
mod merge_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;

    fn cf(pos: Vec3, rot: Quat) -> Variant {
        Variant::CFrame(
            Xform {
                pos,
                rot: Mat3::from_quat(rot),
            }
            .to_cframe(),
        )
    }

    pub(super) fn model(data: &[u8]) -> Document {
        Document::from_weak_dom(rbx_binary::from_reader(data).unwrap())
    }

    const SOURCE: &[u8] = include_bytes!("../../../../checks/retargeting/studio/loadfrommodel-player-character.rbxm");

    pub(super) fn source() -> Rig {
        let doc = model(SOURCE);
        let rig = doc.dom.descendants().find(|i| i.class == "AnimationRigData").unwrap();
        clip_rig(&doc, rig.referent()).expect("Studio character dump")
    }

    #[test]
    fn partial_description_takes_over_labels_and_t_pose() {
        let mut d = Document::empty();
        let model = d.dom.insert(d.dom.root_ref(), InstanceBuilder::new("Model"));
        let root = d
            .dom
            .insert(model, InstanceBuilder::new("Part").with_name("HumanoidRootPart"));
        let child = d
            .dom
            .insert(model, InstanceBuilder::new("Part").with_name("LowerTorso"));
        let motor = d.dom.insert(
            child,
            InstanceBuilder::new("Motor6D")
                .with_name("Root")
                .with_property("Part0", root)
                .with_property("Part1", child)
                .with_property("C0", cf(Vec3::Y, Quat::IDENTITY)),
        );
        let bone = d.dom.insert(
            child,
            InstanceBuilder::new("Bone")
                .with_name("BentLink")
                .with_property("CFrame", cf(Vec3::X, Quat::IDENTITY))
                .with_property("Transform", cf(Vec3::Y * 99.0, Quat::IDENTITY)),
        );
        let src = source();
        assert!(!src.meta.described);
        assert!((src.meta.hip_height - 2.192423).abs() < 1e-5);
        let ordinary = build_character_rig(&d, model, root);
        assert!(ordinary.by_label(2).is_some());
        assert!(!initialize(&src, &ordinary).described());

        let desc = d.dom.insert(model, InstanceBuilder::new("HumanoidRigDescription"));
        let empty = build_character_rig(&d, model, root);
        assert!(initialize(&src, &empty).described());
        assert!(empty.by_label(2).is_none());

        d.set_prop_live(desc, ustr("Root"), Variant::Ref(motor));
        d.set_prop_live(desc, ustr("LeftElbow"), Variant::Ref(bone));
        let z = Quat::from_rotation_z(0.05); // below the legacy FK threshold
        let offset = Vec3::new(0.25, 0.0, 0.0);
        d.set_prop_live(desc, ustr("LeftElbowTposeAdjustment"), cf(offset, z));
        let target = build_character_rig(&d, model, root);
        let i = target.by_label(13).unwrap();
        assert_eq!(target.nodes[i].name, "BentLink");
        assert_eq!(target.rest_frame(i).p, Vec3::X + Vec3::Y + offset);
        let rt = initialize(&src, &target);
        assert!(rt.channel(motor).is_some());
        let ch = rt.channel(bone).unwrap();
        assert_eq!(ch.source, (ustr("LeftUpperArm"), ustr("LeftLowerArm")));
        let t = src.nodes[src.by_label(13).unwrap()].t;
        let pose = ch.apply(Xform {
            pos: t.p,
            rot: Mat3::from_quat(t.q),
        });
        assert!(pose.rot.abs_diff_eq(Mat3::from_quat(z), 1e-5));
        assert_eq!(pose.pos, offset);
    }

    #[test]
    fn clip_description_bit_is_independent_of_completeness() {
        let mut generic = [0u8; 50];
        generic[..4].copy_from_slice(&3u32.to_le_bytes());
        generic[49] = 1;
        assert!(!Metadata::decode(&generic).described);
        generic[48] = 1;
        generic[49] = 0;
        let mut src = source();
        let tgt = src.clone();
        src.meta = Metadata::decode(&generic);
        let arm = src.by_label(12).unwrap();
        src.nodes[arm].t = TQ_ID;
        tposer(&mut src);
        assert_eq!(src.nodes[arm].t, TQ_ID);
        assert!(initialize(&src, &tgt).described());
        assert!(!Metadata::decode(&generic[..48]).described);
        generic[..4].copy_from_slice(&2u32.to_le_bytes());
        assert!(Metadata::decode(&generic[..49]).described);
        generic[..4].copy_from_slice(&4u32.to_le_bytes());
        assert!(!Metadata::decode(&generic).described);
    }

    pub(super) fn probe(code: &str, setup: impl FnOnce(&mut Document, Ref)) {
        use crate::runtime::{security, RunMode, Runtime, World};
        let mut doc = Document::new_place();
        let parent = doc.find_child(doc.dom.root_ref(), "ReplicatedStorage").unwrap();
        let mut clip = rbx_binary::from_reader(SOURCE).unwrap();
        let rig = clip
            .descendants()
            .find(|i| i.class == "AnimationRigData")
            .unwrap()
            .referent();
        clip.transfer(rig, &mut doc.dom, parent);
        setup(&mut doc, rig);
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(doc, RunMode::Edit));
        rt.bind_globals().unwrap();
        let chunk = rt.lua.load(code).set_name("=retarget_probe").into_function().unwrap();
        let th = rt.lua.create_thread(chunk).unwrap();
        security::set(&th, security::PLUGIN_IDENT);
        let save = rt.lua.create_function(super::super::super::anim_tracks::test_clock_snapshot).unwrap();
        let result = th.resume::<()>(save);
        let output = rt.leave().output;
        assert!(result.is_ok(), "{result:?} {output:?}");
    }

    #[test]
    fn animated_description_rebinds_motor_and_bone() {
        let code = r#"
local model = Instance.new("Model", workspace)
local humanoid = Instance.new("Humanoid", model)
humanoid.RigType = Enum.HumanoidRigType.R15
local animator = Instance.new("Animator", humanoid)
local root = Instance.new("Part", model)
root.Name = "HumanoidRootPart"
local part = Instance.new("Part", model)
part.Name = "Pelvis"
local joint = Instance.new("Motor6D", part)
joint.Part0 = root
joint.Part1 = part
joint.C0 = CFrame.new(0, 1, 0)
local bone = Instance.new("Bone", part)
bone.Name = "BackBone"
bone.CFrame = CFrame.new(0, 1, 0)
local head = Instance.new("Part", model)
head.Name = "Cap"
local neck = Instance.new("AnimationConstraint", head)
local pivot = Instance.new("Attachment", bone)
neck.Attachment0 = pivot
neck.Attachment1 = Instance.new("Attachment", head)
local desc = Instance.new("HumanoidRigDescription", model)
desc:SetJoint(Enum.RigLabel.Root, joint)
desc:SetJoint(Enum.RigLabel.Waist, bone)
desc:SetJoint(Enum.RigLabel.Neck, neck)
desc:SetTposeAdjustment(Enum.RigLabel.Root, CFrame.Angles(0, 0, 0.05))
desc:SetTposeAdjustment(Enum.RigLabel.Waist, CFrame.Angles(0, 0, 0.3))
local seq = Instance.new("KeyframeSequence")
game.ReplicatedStorage:FindFirstChildOfClass("AnimationRigData").Parent = seq
for i = 0, 1 do
    local k = Instance.new("Keyframe", seq)
    k.Time = i
    local p = Instance.new("Pose", k)
    p.Name = "HumanoidRootPart"
    local q = Instance.new("Pose", p)
    q.Name = "LowerTorso"
    local r = Instance.new("Pose", q)
    r.Name = "UpperTorso"
    local s = Instance.new("Pose", r)
    s.Name = "Head"
    s.CFrame = CFrame.Angles(0.4, 0, 0)
end
local clip = Instance.new("Animation")
clip.AnimationId = game:GetService("KeyframeSequenceProvider"):RegisterKeyframeSequence(seq)
local track = animator:LoadAnimation(clip)
track:Play(0, 1, 0)
track.TimePosition = 0.5
local function check(instance, angle)
    local _, _, z = instance.Transform:ToEulerAnglesXYZ()
    assert(math.abs(z - angle) < 1e-4, instance.Name .. " got " .. z .. " expected " .. angle)
end
local function checkNeck(angle)
    -- Conjugate the head motion by the authored rest chain.
    -- An animated ancestor's live Transform must not enter it again.
    local basis = CFrame.Angles(0, 0, angle)
    local expected = basis:Inverse() * CFrame.Angles(0.4, 0, 0) * basis
    assert((neck.Transform.UpVector - expected.UpVector).Magnitude < 1e-4, tostring(neck.Transform))
end
workspace.Retargeting = Enum.AnimatorRetargetingMode.Disabled
animator:StepAnimations(0.01)
check(joint, 0)
check(bone, 0)
workspace.Retargeting = Enum.AnimatorRetargetingMode.Default
animator:StepAnimations(0.01)
check(joint, 0.05)
check(bone, 0.3)
checkNeck(0.35)
desc:SetTposeAdjustment(Enum.RigLabel.Waist, CFrame.Angles(0, 0, 0.6))
animator:StepAnimations(0.01)
check(bone, 0.6)
checkNeck(0.65)
pivot.CFrame = CFrame.Angles(0, 0, -0.65)
animator:StepAnimations(0.01)
checkNeck(0)
"#;
        probe(code, |_, _| {});
    }

    #[test]
    fn described_curve_binds_a_renamed_source_to_an_ordinary_target() {
        let code = r#"
local model = Instance.new("Model", workspace)
local humanoid = Instance.new("Humanoid", model)
humanoid.RigType = Enum.HumanoidRigType.R15
local animator = Instance.new("Animator", humanoid)
local root = Instance.new("Part", model)
root.Name = "HumanoidRootPart"
local part = Instance.new("Part", model)
part.Name = "LowerTorso"
local joint = Instance.new("Motor6D", part)
joint.Part0 = root
joint.Part1 = part
joint.C0 = CFrame.new(0, 1, 0)
local curve = Instance.new("CurveAnimation")
game.ReplicatedStorage:FindFirstChildOfClass("AnimationRigData").Parent = curve
local folder = Instance.new("Folder", curve)
folder.Name = "HipControl"
local rot = Instance.new("RotationCurve", folder)
rot.Name = "Rotation"
for i = 0, 1 do
    rot:InsertKey(RotationCurveKey.new(i, CFrame.Angles(0, 0, 0.3), Enum.KeyInterpolationMode.Linear))
end
local clip = Instance.new("Animation")
clip.AnimationId = game:GetService("AnimationClipProvider"):RegisterAnimationClip(curve)
local track = animator:LoadAnimation(clip)
track:Play(0, 1, 0)
track.TimePosition = 0.5
animator:StepAnimations(0.01)
local _, _, z = joint.Transform:ToEulerAnglesXYZ()
assert(math.abs(z - 0.3) < 1e-4, z)
"#;
        probe(code, |d, r| {
            // Synthesize a v2 described clip in memory, leaving the
            // existing rig's lengths and label indices intact.
            let mut generic = vec![0u8; 49];
            generic[..4].copy_from_slice(&2u32.to_le_bytes());
            generic[48] = 1;
            d.set_prop_live(r, ustr("Generic"), Variant::BinaryString(generic.into()));
            let Some(Variant::BinaryString(names)) = d.prop(r, "name") else {
                panic!("missing rig names")
            };
            let mut bytes = AsRef::<[u8]>::as_ref(&names).to_vec();
            let i = bytes.windows(10).position(|x| x == b"LowerTorso").unwrap();
            bytes[i..i + 10].copy_from_slice(b"HipControl");
            d.set_prop_live(r, ustr("name"), Variant::BinaryString(bytes.into()));
        });
    }

    // The template is shipped with Studio. Run this extra check against
    // a local installation, without copying it into the repository.
    #[test]
    #[ignore = "set RUSTUDIO_R15PLUS_TEST_RIG to CurveAnimTemplateRigR15Plus.rbxm"]
    fn studio_template_r15plus() {
        let data = std::fs::read(std::env::var_os("RUSTUDIO_R15PLUS_TEST_RIG").unwrap()).unwrap();
        let d = model(&data);
        let find = |name: &str| d.dom.descendants().find(|i| i.name == name).unwrap().referent();
        let tgt = build_character_rig(&d, find("Roxie"), find("HumanoidRootPart"));
        assert!(tgt.meta.described);
        assert!(LABELS.iter().all(|(label, _)| tgt.by_label(*label).is_some()));
        assert_eq!(tgt.nodes[tgt.by_label(23).unwrap()].name, "Spine");
        let p = tgt.rest_frame(tgt.by_label(12).unwrap()).p;
        assert!(p.abs_diff_eq(Vec3::new(-0.472, 0.516910, 0.099214), 1e-5), "{p:?}");
        let rt = initialize(&source(), &tgt);
        let channel = rt.channel(find("RightElbow")).unwrap();
        assert!((channel.scale - 1.318189).abs() < 1e-5, "{}", channel.scale);
        let pose = channel.apply(Xform {
            pos: Vec3::new(0.2, 0.5, -0.7),
            rot: Mat3::from_rotation_y(std::f32::consts::FRAC_PI_2),
        });
        // The independent matrix calculation uses the clip's saved T.
        // Re-solving the source T-pose changes this axis by about 2e-5.
        assert!(
            pose.rot
                .z_axis
                .abs_diff_eq(Vec3::new(0.973003, 0.046693, 0.226018), 3e-5),
            "{pose:?}"
        );
        assert!(
            pose.pos.abs_diff_eq(Vec3::new(0.248207, 0.657647, -0.928030), 1e-5),
            "{pose:?}"
        );
    }
}
