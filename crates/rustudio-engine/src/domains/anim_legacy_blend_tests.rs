//! Exercise the attribute as saved place data, with no script write to
//! a reserved attribute name. See checks/parity/animation-blending.md.

use crate::runtime::{security, RunMode, Runtime, World};
use rbx_dom_weak::types::{Attributes, Variant};
use rustudio_core::doc::Document;

fn probe(setting: Option<Variant>, legacy: bool) {
    let mut doc = Document::new_place();
    if let Some(value) = setting {
        let mut attrs = Attributes::new();
        attrs.insert("RbxLegacyAnimationBlending".into(), value);
        doc.set_prop_live(
            doc.workspace().unwrap(),
            rustudio_core::ukey!("Attributes"),
            Variant::Attributes(attrs),
        );
    }
    let rt = Runtime::new().unwrap();
    rt.enter(World::new(doc, RunMode::Edit));
    rt.bind_globals().unwrap();
    let code = r#"
local legacy = ...
local model = Instance.new("Model", workspace)
local animator = Instance.new("Animator", Instance.new("AnimationController", model))
local root = Instance.new("Part", model)
root.Name = "Root"
local function joint(name)
    local part = Instance.new("Part", model)
    part.Name = name
    local motor = Instance.new("Motor6D", part)
    motor.Part0, motor.Part1 = root, part
    return motor
end
local right, left = joint("Right"), joint("Left")
local function load(x, y, priority)
    local seq = Instance.new("KeyframeSequence")
    seq.Loop = true
    seq.Priority = priority or Enum.AnimationPriority.Action
    for i = 0, 1 do
        local key = Instance.new("Keyframe", seq)
        key.Time = i
        local p = Instance.new("Pose", key)
        p.Name = "Root"
        for name, value in { Right = x, Left = y } do
            local q = Instance.new("Pose", p)
            q.Name = name
            q.CFrame = CFrame.new(value, 0, 0)
        end
    end
    local a = Instance.new("Animation")
    a.AnimationId = game:GetService("KeyframeSequenceProvider"):RegisterKeyframeSequence(seq)
    return animator:LoadAnimation(a)
end
local function check(x, y, dt)
    animator:StepAnimations(dt or 1/60)
    local a, b = right.Transform.X, left.Transform.X
    assert(math.abs(x-a) < 0.0001 and math.abs(y-b) < 0.0001,
        ("expected %.4f,%.4f got %.4f,%.4f"):format(x,y,a,b))
end
-- Load and activate in opposite orders. The second track only affects Right.
local b, a = load(8), load(2, 3)
a:Play(0, 1, 0)
b:Play(0, 1, 0)
check(if legacy then 8 else 5, 3)
a:Play(0, 1, 0) -- already active, stays in its slot
check(if legacy then 8 else 5, 3)
b:AdjustWeight(0.0009, 0)
check(2, 3)
b:AdjustWeight(0.001, 0)
check(if legacy then 2.006 else 2.008 / 1.001, 3)
b:AdjustWeight(0.25, 0)
check(if legacy then 3.5 else 3.2, 3)
a:AdjustWeight(0.25, 0)
check(2.5, 0.75)
local c = load(-4, -8, Enum.AnimationPriority.Core)
c:Play(0, 1, 0)
check(0.5, -5.25)
c.Priority = Enum.AnimationPriority.Action4
check(-4, -8)
c:Stop(0)
a:AdjustWeight(1, 0)
b:AdjustWeight(1, 0)
check(if legacy then 8 else 5, 3)
b:Stop(0.2)
check(if legacy then 5 else 4, 3, 0.1)
check(2, 3, 0.1)
-- Re-activation after release appends a new slot.
a:Stop(0)
animator:StepAnimations(0.01)
animator:StepAnimations(0.01)
b:Play(0, 1, 0)
a:Play(0, 1, 0)
check(if legacy then 2 else 5, 3)
"#;
    let chunk = rt.lua.load(code).set_name("=legacy_blend").into_function().unwrap();
    let th = rt.lua.create_thread(chunk).unwrap();
    security::set(&th, security::PLUGIN_IDENT);
    let result = th.resume::<()>(legacy);
    let output = rt.leave().output;
    assert!(result.is_ok(), "{result:?} {output:?}");
}

#[test]
fn workspace_legacy_blending_consumes_ties_in_reverse_activation_order() {
    probe(Some(Variant::Bool(true)), true);
}

#[test]
fn default_blending_shares_each_priority_per_joint() {
    probe(None, false);
    probe(Some(Variant::Bool(false)), false);
    probe(Some(Variant::String("true".into())), false);
}

#[test]
fn legacy_rotation_uses_the_current_sum_to_choose_the_hemisphere() {
    use glam::{Mat3, Vec3};
    use rustudio_core::math::Xform;

    let sample = |rank, angle, weight| {
        (
            rank,
            Xform {
                rot: Mat3::from_rotation_x(angle),
                pos: Vec3::X,
            },
            weight,
        )
    };
    let angle = 170.0f32.to_radians();
    let mut poses = [sample(3, 0.0, 0.2), sample(2, angle, 0.4), sample(1, -angle, 0.4)];
    let cf = super::blend(&mut poses, true).unwrap();
    // The last quaternion changes sign against the first two together.
    // Its scalar cancels the second's, while their X components add.
    let expected = 2.0 * (0.8 * (angle * 0.5).sin()).atan2(0.2);
    assert!(cf.rot.abs_diff_eq(Mat3::from_rotation_x(expected), 1e-5));

    // Incoming weight > 1 consumes only the remaining half for position.
    // Its quaternion magnitude is preserved in that half share.
    let mut poses = [sample(2, 0.0, 0.5), sample(1, std::f32::consts::FRAC_PI_2, 2.0)];
    let cf = super::blend(&mut poses, true).unwrap();
    let a = std::f32::consts::FRAC_1_SQRT_2;
    assert!(cf.rot.abs_diff_eq(Mat3::from_rotation_x(2.0 * a.atan2(0.5 + a)), 1e-5));
    assert_eq!(cf.pos, Vec3::X);
}
