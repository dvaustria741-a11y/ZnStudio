//! RobustRetargeter joint merging. See checks/retargeting/robust.md.
use super::tests::{model, probe, source};
use super::*;

fn sample(channel: &Channel, primary: Option<Xform>, extra: impl Fn(Ustr) -> Option<Xform>) -> Option<Xform> {
    let Ok(pose) = channel.evaluate(primary, |(_, name)| Ok::<_, std::convert::Infallible>(extra(name)));
    pose
}

fn pose(rot: Mat3) -> Xform {
    Xform {
        rot,
        pos: Vec3::new(0.2, 0.5, -0.7),
    }
}

#[test]
fn merged_rotations_use_world_bases_and_remove_local_t_poses() {
    let rig = |labels: &[u32]| {
        let mut rig = Rig::default();
        rig.meta.described = true;
        for (i, &label) in labels.iter().enumerate() {
            rig.nodes.push(Node {
                name: LABELS.iter().find(|x| x.0 == label).unwrap().1.into(),
                label,
                parent: i.checked_sub(1),
                pre: Tq {
                    q: Quat::from_rotation_x(i as f32 * 0.1),
                    p: Vec3::ONE,
                },
                post: TQ_ID,
                t: Tq {
                    q: Quat::from_rotation_y(-0.08 * (i + 1) as f32),
                    p: Vec3::X,
                },
            });
            rig.meta.targets.push(Ref::new());
        }
        rig
    };
    let src = rig(&[2, 11, 23, 24, 20, 25]);
    let tgt = rig(&[2, 11, 20]);
    let rt = initialize(&src, &tgt);
    let neck = rt.channel(tgt.meta.targets[2]).unwrap();
    assert!(sample(neck, None, |_| None).is_none());

    let motions = [
        (23, Mat3::from_rotation_z(0.3)),
        (24, Mat3::from_rotation_x(-0.8)),
        (20, Mat3::from_rotation_y(0.7)),
        (25, Mat3::from_rotation_x(0.9)),
    ];
    let primary = pose(motions[2].1);
    let result = sample(neck, Some(primary), |name| {
        // The target Waist is present. Traversal stops there.
        let rot = match name.as_str() {
            "Spine" => motions[0].1,
            "Chest" => motions[1].1,
            "HeadBase" => motions[3].1,
            other => panic!("unexpected source {other}"),
        };
        Some(Xform {
            rot,
            pos: Vec3::splat(100.0),
        })
    })
    .unwrap();
    // Independent matrix check. Accumulate all source deltas in world
    // space, then express them on the target. The runtime instead caches
    // a pair of local quaternion corrections per collapsed input.
    let mut delta = Mat3::IDENTITY;
    for (label, motion) in motions {
        let i = src.by_label(label).unwrap();
        let w = Mat3::from_quat(src.rest_frame(i).q);
        let t = Mat3::from_quat(src.nodes[i].t.q);
        delta = delta * w * t.transpose() * motion * w.transpose();
    }
    let w = Mat3::from_quat(tgt.rest_frame(2).q);
    let expected = Mat3::from_quat(tgt.nodes[2].t.q) * w.transpose() * delta * w;
    assert!(result.rot.abs_diff_eq(expected, 1e-5), "{result:?} {expected:?}");
    assert_eq!(result.pos, neck.apply(primary).pos);

    // Equal segmentation uses the original single-channel path.
    let same = initialize(&src, &src);
    assert!(same.channel(src.meta.targets[4]).unwrap().merge.is_none());
}

#[test]
fn merged_keyframes_and_curves_sample_missing_ancestors_during_replay() {
    probe(
        r#"
local snapshot = ...
local model = Instance.new("Model", workspace)
local humanoid = Instance.new("Humanoid", model)
humanoid.RigType = Enum.HumanoidRigType.R15
local animator = Instance.new("Animator", humanoid)
local root = Instance.new("Part", model)
root.Name = "HumanoidRootPart"
local function add(part, name)
    local child = Instance.new("Part", model)
    child.Name = name
    local motor = Instance.new("Motor6D", child)
    motor.Part0, motor.Part1 = part, child
    motor.C0 = CFrame.new(0, 1, 0)
    return motor
end
local pelvis = add(root, "Pelvis")
local neck = add(pelvis.Part1, "Cap")
local desc = Instance.new("HumanoidRigDescription", model)
desc:SetJoint(Enum.RigLabel.Root, pelvis)
desc:SetJoint(Enum.RigLabel.Neck, neck)
local provider = game:GetService("AnimationClipProvider")
local rig = game.ReplicatedStorage:FindFirstChildOfClass("AnimationRigData")
local function play(clip)
    local a = Instance.new("Animation")
    a.AnimationId = provider:RegisterAnimationClip(clip)
    local t = animator:LoadAnimation(a)
    t:Play(0)
    return t
end
local function check(cf)
    local got = neck.Transform
    assert((got.RightVector-cf.RightVector).Magnitude < 0.0002, tostring(got))
    assert((got.UpVector-cf.UpVector).Magnitude < 0.0002, tostring(got))
    assert(got.Position.Magnitude < 1e-5, tostring(got))
end
-- The ordinary source has a Waist channel. The target goes straight
-- from Root to Neck. Fold Waist into Neck and leave Root independent.
local seq = Instance.new("KeyframeSequence")
rig:Clone().Parent = seq
for i = 0, 1 do
    local k = Instance.new("Keyframe", seq)
    k.Time = i
    local r = Instance.new("Pose", k)
    r.Name = "HumanoidRootPart"
    local p = Instance.new("Pose", r)
    p.Name, p.CFrame = "LowerTorso", CFrame.Angles(0, 0, 1)
    local q = Instance.new("Pose", p)
    q.Name, q.CFrame = "UpperTorso", CFrame.new(13, 0, 0) * CFrame.Angles(0.6*i, 0, 0)
    local s = Instance.new("Pose", q)
    s.Name, s.CFrame = "Head", CFrame.Angles(0, -0.4, 0)
end
local t = play(seq)
animator:StepAnimations(0.25)
local rewind = snapshot(animator)
local expected = CFrame.Angles(0.3, -0.4, 0)
animator:StepAnimations(0.25)
check(expected)
rewind()
animator:StepAnimations(0.25)
check(expected)
t:Stop(0)
-- A flat curve with no Head sample must still pose the destination.
local curve = Instance.new("CurveAnimation")
rig.Parent = curve
local folder = Instance.new("Folder", curve)
folder.Name = "UpperTorso"
local rotation = Instance.new("RotationCurve", folder)
rotation.Name = "Rotation"
local cf = CFrame.Angles(0, 0, 0.7)
for i = 0, 1 do
    rotation:InsertKey(RotationCurveKey.new(i, cf, Enum.KeyInterpolationMode.Linear))
end
local c = play(curve)
animator:StepAnimations(0.25)
check(cf)
"#,
        |_, _| {},
    );
}

#[test]
#[ignore = "set RUSTUDIO_R15PLUS_TEST_RIG to CurveAnimTemplateRigR15Plus.rbxm"]
fn studio_template_merges_spine_clavicle_and_head_base() {
    let data = std::fs::read(std::env::var_os("RUSTUDIO_R15PLUS_TEST_RIG").unwrap()).unwrap();
    let d = model(&data);
    let find = |name: &str| d.dom.descendants().find(|i| i.name == name).unwrap().referent();
    let src = build_character_rig(&d, find("Roxie"), find("HumanoidRootPart"));
    let mut tgt = source();
    tgt.meta.targets = tgt.nodes.iter().map(|_| Ref::new()).collect();
    let rt = initialize(&src, &tgt);
    for (label, axis) in [
        (12, Vec3::new(-0.568857, -0.430703, 0.700640)),
        (20, Vec3::new(-0.504352, 0.331247, 0.797436)),
    ] {
        let channel = rt.channel(tgt.meta.targets[tgt.by_label(label).unwrap()]).unwrap();
        let result = sample(channel, Some(pose(Mat3::from_rotation_y(-0.27))), |name| {
            Some(pose(match name.as_str() {
                "Spine" => Mat3::from_rotation_x(0.37),
                "Chest" => Mat3::from_rotation_y(-0.41),
                "LeftClavicle" => Mat3::from_rotation_z(0.7),
                "HeadBase" => Mat3::from_rotation_x(-0.64),
                other => panic!("unexpected input {other}"),
            }))
        })
        .unwrap();
        assert!(result.rot.z_axis.abs_diff_eq(axis, 1e-4), "{label} {result:?}");
        assert!(
            result.pos.abs_diff_eq(Vec3::new(0.151723, 0.379308, -0.531032), 1e-4),
            "{result:?}"
        );
    }
}
