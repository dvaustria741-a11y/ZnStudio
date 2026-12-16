//! Synthetic AnimationGraphEditor wiring. Use plugin identity so that
//! Animator:StepAnimations is the only source of elapsed time.

use crate::runtime::{security, RunMode, Runtime, World};
use mlua::Value;
use rustudio_core::doc::Document;

fn probe(code: &str) {
    run_probe(code, false);
}

fn run_probe(code: &str, immediate: bool) {
    let rt = Runtime::new().unwrap();
    let mut doc = Document::new_place();
    if immediate {
        let ws = doc.workspace().unwrap();
        for key in ["SignalBehavior", "SignalBehavior2"] {
            doc.dom.get_by_ref_mut(ws).unwrap().properties.insert(
                rbx_dom_weak::ustr(key),
                rbx_dom_weak::types::Variant::Enum(rbx_dom_weak::types::Enum::from_u32(1)),
            );
        }
    }
    let mut world = World::new(doc, RunMode::Edit);
    world.side = crate::runtime::Side::Client; // FaceControls animate on the client.
    rt.enter(world);
    rt.bind_globals().unwrap();
    let setup = r#"
local snapshot, defer, ready = ...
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
local shared, left, right = joint("Shared"), joint("Left"), joint("Right")
local fc = Instance.new("FaceControls", Instance.new("MeshPart", model))
local provider = game:GetService("AnimationClipProvider")
local function sequence(offset, side, angle, jaw)
    local seq = Instance.new("KeyframeSequence")
    seq.Priority = Enum.AnimationPriority.Idle
    seq.Loop = true
    for i = 0, 1 do
        local k = Instance.new("Keyframe", seq)
        k.Time = i
        local p = Instance.new("Pose", k)
        p.Name = "Root"
        local q = Instance.new("Pose", p)
        q.Name = "Shared"
        local rot = if typeof(angle) == "CFrame" then angle else CFrame.Angles(0, 0, math.rad(angle))
        q.CFrame = CFrame.new(offset + 4*i, 0, 0)*rot
        if side then
            local r = Instance.new("Pose", p)
            r.Name, r.CFrame = side, CFrame.new(offset + 3, 0, 0)
        end
        if jaw then
            local channel = Instance.new("NumberPose", k)
            channel.Name, channel.Weight, channel.Value = "JawDrop", 1, jaw
        end
    end
    return provider:RegisterAnimationClip(seq)
end
local graph = Instance.new("AnimationGraphDefinition")
graph.Priority = Enum.AnimationPriority.Action
local kind = Enum.AnimationNodeType
local function node(t, id)
    local n = Instance.new("AnimationNodeDefinition", graph)
    n.NodeType = t
    if id then n:SetAttribute("AnimationId", id) end
    return n
end
local function wire(dst, key, src)
    local v = Instance.new("ObjectValue", dst)
    v.Name, v.Value = key, src
    return v
end
local overlay = node(kind.ClipNode, sequence(8, "Right", 120, 0.8))
local output = node(kind.GraphOutput)
local over = node(kind.OverNode)
local base = node(kind.ClipNode, sequence(0, "Left", 0, 0.2))
local top = wire(output, "Pose", over)
local ow = wire(over, "Over", overlay)
local bw = wire(over, "Base", base)
local function load(id)
    local a = Instance.new("Animation")
    a.AnimationId = id or provider:RegisterAnimationClip(graph)
    local t = animator:LoadAnimation(a)
    -- A manual step can hit the clip-loading budget. Allow one step
    -- for the definition and one per input before measuring a pose.
    for i = 1, 1 + #graph:GetChildren() do
        if ready(t) then break end
        animator:StepAnimations(0)
    end
    assert(ready(t), "registered graph inputs are still pending")
    return t, a.AnimationId
end
local function near(actual, expected)
    -- Packed 15-bit translations can lose up to 24 / 32767 studs.
    assert(math.abs(actual-expected) < 0.0008, ("got %.6f expected %.6f"):format(actual,expected))
end
local function step(dt, x)
    animator:StepAnimations(dt)
    near(shared.Transform.X, x)
end
"#;
    let f = rt
        .lua
        .load(format!("{setup}\n{code}"))
        .set_name("=over_node")
        .into_function()
        .unwrap();
    let thread = rt.lua.create_thread(f).unwrap();
    security::set(&thread, security::PLUGIN_IDENT);
    let save = rt.lua.create_function(super::test_clock_snapshot).unwrap();
    let defer = rt.lua.create_function(super::defer_registered_clip).unwrap();
    let ready = rt
        .lua
        .create_function(|lua, track: Value| {
            let tracks = super::tracks(lua);
            let t = &tracks.all[&super::me_ref(&track).unwrap()];
            Ok(t.pending.is_none() && t.graph.as_ref().is_none_or(|g| g.pending_inputs().is_none()))
        })
        .unwrap();
    let result = thread.resume::<()>((save, defer, ready));
    let output = rt.leave().output;
    assert!(result.is_ok(), "{result:?}\n{output:?}");
}

#[test]
fn over_node_sparse_pose_and_single_priority_contribution() {
    probe(
        r#"
graph:SetAttribute("Alpha", 0)
over:SetAttribute("Weight", "param::Alpha")
local t, id = load()
local other = load(id)
right.Transform = CFrame.new(99, 0, 0)
t:Play(0)
step(0.25, 1)
near(left.Transform.X, 3)
near(right.Transform.X, 99)
near(fc.JawDrop, 0.2)
t:SetParameter("Alpha", 0.25)
near(other:GetParameter("Alpha"), 0)
step(0.25, 4) -- both clips at t=0.5 even though the first step omitted Over
near(left.Transform.X, 3)
near(right.Transform.X, 11)
near(fc.JawDrop, 0.35)
-- NLERP(0, 120 degrees, 0.25) differs from SLERP's 30 degrees.
near(shared.Transform.RightVector.X, 23/26)
t:SetParameter("Alpha", 1.25)
step(0, 12)
t:SetParameter("Alpha", -0.25)
step(0, 0)
t:SetParameter("Alpha", 1e38)
step(0, 2) -- overflow would put a non-finite transform on the rig
t:SetParameter("Alpha", 0.25)
local idle = load(sequence(20, nil, 0))
idle:Play(0)
t:AdjustWeight(0.5, 0)
step(0, 12) -- one graph at 0.5 plus the Idle remainder
near(right.Transform.X, 5.5)
"#,
    );
}

#[test]
fn over_node_speed_chains_seek_rewind_and_deferred_overrides() {
    probe(
        r#"
graph:SetAttribute("Alpha", 1)
graph:SetAttribute("Rate", 1)
over:SetAttribute("Weight", "param::Alpha")
local speed = node(kind.SpeedNode)
speed:SetAttribute("Speed", "param::Rate")
top.Value = speed
wire(speed, "Pose", over)
local slow = node(kind.SpeedNode)
slow:SetAttribute("Speed", 0.5)
ow.Value = slow
wire(slow, "Pose", overlay)
local t, id = load()
defer(t, id)
t:SetParameter("Alpha", 0.5)
t:SetParameter("Rate", 2)
t:Play(0)
t.TimePosition = 0.125
step(0, 4.75)
t:SetParameter("Rate", 1)
step(0.25, 5.5)
local rewind = snapshot(animator)
step(0.25, 6.25)
rewind()
step(0.25, 6.25)
t:Play(0)
step(0.25, 4.75)
"#,
    );
}

#[test]
fn over_node_curve_and_disconnected_inputs() {
    probe(
        r#"
local clip = Instance.new("CurveAnimation")
local f = Instance.new("Folder", clip)
f.Name = "Root"
local child = Instance.new("Folder", f)
child.Name = "Shared"
local pos = Instance.new("Vector3Curve", child)
pos.Name = "Position"
local x = pos:X()
x:InsertKey(FloatCurveKey.new(0, 8, Enum.KeyInterpolationMode.Linear))
x:InsertKey(FloatCurveKey.new(1, 12, Enum.KeyInterpolationMode.Linear))
overlay:SetAttribute("AnimationId", provider:RegisterAnimationClip(clip))
local function check(expected)
    local t = load()
    t:Play(0)
    step(0.25, expected)
    t:Stop(0)
end
check(9) -- default Weight is 1
over:SetAttribute("Weight", 0.25)
check(3)
bw.Value = nil
check(9)
bw.Value = base
ow:Destroy()
check(1)
"#,
    );
}

#[test]
fn over_node_rejects_unsupported_branches_and_excess_depth() {
    probe(
        r#"
local function check(expected)
    local t = load()
    shared.Transform = CFrame.new(27, 0, 0)
    t:Play(0)
    step(0.25, expected or 27)
    t:Stop(0)
end
ow.Value = over
check()
ow.Value = node(kind.OverNode)
check(1) -- empty nested pose leaves the first input intact
ow.Value = node(kind.MaskNode)
check()
ow.Value = root
check()
ow.Value = overlay
overlay.Parent = Instance.new("AnimationGraphDefinition")
check()
overlay.Parent = graph
local chain = overlay
for i = 1, 14 do
    local speed = node(kind.SpeedNode)
    wire(speed, "Pose", chain)
    chain = speed
end
ow.Value = chain
check(9) -- GraphOutput depth 0, Over 1, leaf 16
local speed = node(kind.SpeedNode)
local edge = wire(speed, "Pose", chain)
ow.Value = speed
check()
edge.Value = speed
check()
ow:Destroy()
Instance.new("Folder", over).Name = "Over"
check()
"#,
    );
}

#[test]
fn weighted_nodes_rotation_order_signed_weights_and_sparse_channels() {
    probe(
        r#"
local a = CFrame.Angles(0.6, 0.2, 0)
base:SetAttribute("AnimationId", sequence(0, "Left", a, 0.6))
graph:SetAttribute("Blend", 0)
over:SetAttribute("Weight", "param::Blend")
for _, add in {true, false} do
    over.NodeType = if add then kind.AddNode else kind.SubtractNode
    bw.Name = if add then "Base" else "A"
    ow.Name = if add then "Additive" else "B"
    local t, id = load()
    local other = load(id)
    right.Transform = CFrame.new(90, 0, 0)
    t:Play(0)
    step(0.25, 1)
    near(right.Transform.X, 90)
    local function check(w, dt)
        t:SetParameter("Blend", w)
        local signed = if add then w else -w
        step(dt, 2 + 10*signed) -- both clocks reach 0.5
        near(left.Transform.X, 3)
        near(right.Transform.X, 11*signed)
        near(fc.JawDrop, math.clamp(0.6 + 0.8*signed, 0, 1))
        local delta = CFrame.Angles(0, 0, math.rad(120*signed))
        local expected = if add then a * delta else delta * a
        near((shared.Transform.RightVector-expected.RightVector).Magnitude, 0)
        near((shared.Transform.UpVector-expected.UpVector).Magnitude, 0)
    end
    check(0.25, 0.25)
    check(-0.5, 0)
    check(1.25, 0)
    near(other:GetParameter("Blend"), 0)
    t:Stop(0)
end
"#,
    );
}

#[test]
fn weighted_nodes_disconnected_inputs_and_default_weight() {
    probe(
        r#"
for _, add in {true, false} do
    over.NodeType = if add then kind.AddNode else kind.SubtractNode
    bw.Name = if add then "Base" else "A"
    ow.Name = if add then "Additive" else "B"
    local sign = if add then 1 else -1
    local function check(x)
        local t = load()
        shared.Transform = CFrame.new(77, 0, 0)
        t:Play(0)
        step(0.25, x)
        t:Stop(0)
    end
    over:SetAttribute("Weight", nil)
    bw.Value, ow.Value = base, overlay
    check(1 + 9*sign)
    ow.Value = nil
    check(1)
    bw.Value, ow.Value = nil, overlay
    over:SetAttribute("Weight", 0.25)
    check(2.25*sign) -- the second input alone still scales
    near(shared.Transform.RightVector.Y, 0.5*sign)
    near(fc.JawDrop, if add then 0.2 else 0)
    over:SetAttribute("Weight", 0)
    check(77)
    -- A missing nested branch is empty even at nonzero Weight.
    over:SetAttribute("Weight", 1)
    bw.Value, ow.Value = base, node(kind.OverNode)
    check(1)
end
"#,
    );
}

#[test]
fn weighted_nodes_small_rotation_uses_normalized_linear_delta() {
    probe(
        r#"
-- cos(2 degrees) exceeds .999. Extrapolate to distinguish NLERP from SLERP.
local half = math.rad(2)
local angle = 2*math.atan2(8*math.sin(half), 1+8*(math.cos(half)-1))
overlay:SetAttribute("AnimationId", sequence(0, nil, 4))
over:SetAttribute("Weight", 8)
for _, add in {true, false} do
    over.NodeType = if add then kind.AddNode else kind.SubtractNode
    bw.Name = if add then "Base" else "A"
    ow.Name = if add then "Additive" else "B"
    local t = load()
    t:Play(0)
    step(0, 0)
    near(shared.Transform.RightVector.Y, math.sin(if add then angle else -angle))
    t:Stop(0)
end
"#,
    );
}

#[test]
fn weighted_nodes_curve_short_arc_deferred_seek_and_rollback() {
    probe(
        r#"
local clip = Instance.new("CurveAnimation")
local folder = Instance.new("Folder", clip)
folder.Name = "Shared"
local r = Instance.new("RotationCurve", folder)
r.Name = "Rotation"
local pos = Instance.new("Vector3Curve", folder)
pos.Name = "Position"
for i = 0, 1 do
    r:InsertKey(RotationCurveKey.new(i, CFrame.Angles(0, math.rad(210), 0), Enum.KeyInterpolationMode.Linear))
    pos:X():InsertKey(FloatCurveKey.new(i, 8 + i*4, Enum.KeyInterpolationMode.Linear))
end
overlay:SetAttribute("AnimationId", provider:RegisterAnimationClip(clip))
graph:SetAttribute("Factor", 1)
over:SetAttribute("Weight", "param::Factor")
for _, add in {true, false} do
    over.NodeType = if add then kind.AddNode else kind.SubtractNode
    bw.Name = if add then "Base" else "A"
    ow.Name = if add then "Additive" else "B"
    local sign = if add then 1 else -1
    local t, id = load()
    defer(t, id)
    t:SetParameter("Factor", 0.25)
    t:Play(0)
    t.TimePosition = 0.25
    step(0, 1 + 2.25*sign)
    local expected = CFrame.Angles(0, math.rad(-37.5*sign), 0)
    near((shared.Transform.RightVector-expected.RightVector).Magnitude, 0)
    local rewind = snapshot(animator)
    step(0.25, 2 + 2.5*sign)
    rewind()
    step(0.25, 2 + 2.5*sign)
    t:Stop(0)
end
"#,
    );
}

fn marker_probe(code: &str) {
    let setup = r#"
local function marked(prefix, times)
    local seq = Instance.new("KeyframeSequence")
    for i, time in times or {0, 0.5, 1} do
        local k = Instance.new("Keyframe", seq)
        k.Name, k.Time = "Named" .. i, time
        local m = Instance.new("KeyframeMarker", k)
        m.Name, m.Value = "Beat", prefix .. i
        local p = Instance.new("Pose", k)
        p.Name = "Root"
        local q = Instance.new("Pose", p)
        q.Name, q.CFrame = "Shared", CFrame.new(4*time, 0, 0)
    end
    return provider:RegisterAnimationClip(seq)
end
base:SetAttribute("AnimationId", marked("a"))
overlay:SetAttribute("AnimationId", marked("b"))
local function watch(t)
    local got = {}
    t:GetMarkerReachedSignal("Beat"):Connect(function(value) table.insert(got, value) end)
    t:GetMarkerReachedSignal("Other"):Connect(function() table.insert(got, "wrong marker") end)
    t.KeyframeReached:Connect(function(name) table.insert(got, "key:" .. name) end)
    t.DidLoop:Connect(function() table.insert(got, "loop") end)
    t.Stopped:Connect(function() table.insert(got, "stopped") end)
    return function(dt, expected)
        animator:StepAnimations(dt)
        local actual = table.concat(got, ",")
        assert(actual == expected, ("dt %g got [%s] expected [%s]"):format(dt, actual, expected))
        table.clear(got)
    end
end
"#;
    run_probe(&format!("{setup}\n{code}"), true);
}

#[test]
fn graph_markers_follow_input_clock_seek_and_rollback() {
    marker_probe(
        r#"
top.Value = base
local t = load()
local advance = watch(t)
t:Play(0)
advance(0, "")
advance(0.5, "a1")
local rewind = snapshot(animator)
advance(0.25, "a2")
rewind()
advance(0.25, "a2")
advance(0.25, "a3")
advance(0.125, "a1")
t.TimePosition = 0.75
advance(0, "")
t:AdjustSpeed(-1)
advance(0.25, "")
advance(0.25, "a2")
advance(0.375, "a1,a3")
t:AdjustSpeed(0)
advance(1, "")
t:Stop(0)
-- A late graph starts at the seek position without playing skipped markers.
local rate = node(kind.SpeedNode)
rate:SetAttribute("Speed", 2)
wire(rate, "Pose", base)
top.Value = rate
local u, id = load()
defer(u, id)
local step = watch(u)
u:Play(0)
u.TimePosition = 0.25
step(0, "")
step(0.125, "a2")
"#,
    );
}

#[test]
fn graph_markers_use_event_weights_independently_of_pose_weights() {
    marker_probe(
        r#"
graph:SetAttribute("Alpha", 0)
over:SetAttribute("Weight", "param::Alpha")
for _, op in {kind.OverNode, kind.AddNode, kind.SubtractNode} do
    local isOver = op == kind.OverNode
    over.NodeType = op
    bw.Name = if op == kind.SubtractNode then "A" else "Base"
    ow.Name = if isOver then "Over" elseif op == kind.AddNode then "Additive" else "B"
    local t = load()
    local advance = watch(t)
    t:Play(0)
    -- Unordered pins update lexically, so Additive precedes Base.
    local function both(i)
        if op == kind.AddNode then return "b"..i..",a"..i end
        return "a"..i..",b"..i
    end
    advance(0.25, if isOver then "a1" else both(1))
    t:SetParameter("Alpha", -0.5)
    advance(0.5, if isOver then "a2" else both(2))
    t:SetParameter("Alpha", 0.001)
    advance(0.25, both(3))
    t:SetParameter("Alpha", 1)
    advance(0.25, both(1))
    t:Stop(0)
end
"#,
    );
}

#[test]
fn graph_markers_once_endpoint_trim_and_curve() {
    marker_probe(
        r#"
top.Value = base
base:SetAttribute("PlayMode", Enum.AnimationNodePlayMode.OnceAndHold)
base:SetAttribute("AnimationId", marked("a", {0, 0.25, 1}))
local t = load()
local advance = watch(t)
t:Play(0)
advance(1, "a1,a2")
local rewind = snapshot(animator)
advance(0.125, "a3")
advance(1, "")
rewind()
advance(0.125, "a3")
t:Play(0)
advance(1.5, "a1,a2,a3")
t:Stop(0)
base:SetAttribute("Trim", true)
base:SetAttribute("TrimStart", 0.25)
base:SetAttribute("TrimEnd", 0.75)
local u = load()
local step = watch(u)
u:Play(0)
step(0.75, "a2")
u:Stop(0)
base:SetAttribute("Trim", false)
local curve = Instance.new("CurveAnimation")
for _, name in {"Beat", "NamedKeyframeEvent"} do
    local m = Instance.new("MarkerCurve", curve)
    m.Name = name
    m:InsertMarkerAtTime(0.25, "middle")
    m:InsertMarkerAtTime(1, "last")
end
base:SetAttribute("AnimationId", provider:RegisterAnimationClip(curve))
local v = load()
local check = watch(v)
v:Play(0)
check(0.25, "")
check(0.125, "middle")
check(1, "last")
v:Stop(0)
-- A nonzero first key on an uneven sequence is delivered by the
-- reverse endpoint query, even if we already passed its time.
base:SetAttribute("AnimationId", marked("r", {0.125, 0.25, 1}))
base:SetAttribute("Reverse", true)
local rev = load()
local backwards = watch(rev)
rev:Play(0)
backwards(1, "r3,r2")
backwards(0.125, "r1")
"#,
    );
}

#[test]
fn graph_markers_restart_discards_old_playback_events() {
    marker_probe(
        r#"
local t = load()
local advance = watch(t)
local restarted = false
t:GetMarkerReachedSignal("Beat"):Connect(function()
    if not restarted then
        restarted = true
        t:Play(0)
    end
end)
t:Play(0)
advance(0.75, "a1")
assert(restarted and t.IsPlaying)
advance(0.75, "a1,a2,b1,b2")
"#,
    );
}

#[test]
fn graph_markers_one_source_query_per_update() {
    marker_probe(
        r#"
top.Value = base
local t = load()
local advance = watch(t)
t:Play(0)
-- A wrapped update with identical sample times has an empty interval.
advance(1, "")
advance(2.125, "a1")
t:Stop(0)
-- Uneven keyframes use the unpacked range query. On a ping-pong
-- reflection both mapped times use the updated leg. Later steps on
-- that leg do not set the wrap bit until the next reflection.
base:SetAttribute("AnimationId", marked("a", {0, 0.25, 1}))
base:SetAttribute("PlayMode", Enum.AnimationNodePlayMode.PingPong)
local u = load()
local step = watch(u)
u:Play(0)
step(0.875, "a1,a2")
step(0.25, "a2")
step(0.5, "")
step(0.25, "")
"#,
    );
}

#[test]
fn graph_markers_ping_pong_keeps_return_leg_across_trim_and_rewind() {
    marker_probe(
        r#"
top.Value = base
base:SetAttribute("AnimationId", marked("a", {0, 0.25, 1}))
base:SetAttribute("PlayMode", Enum.AnimationNodePlayMode.PingPong)
graph:SetAttribute("Limit", 0.5)
graph:SetAttribute("Back", false)
base:SetAttribute("Trim", true)
base:SetAttribute("TrimEnd", "param::Limit")
base:SetAttribute("Reverse", "param::Back")
local t = load()
local advance = watch(t)
t:Play(0)
advance(0.375, "a1,a2")
advance(0.25, "a2")
near(shared.Transform.X, 4 * 0.375)
local rewind = snapshot(animator)
-- 0.125 into the return leg. Extending the interval moves the
-- endpoint, but leaves the per-leg clock and its sign intact.
t:SetParameter("Limit", 1)
advance(0.0625, "")
near(shared.Transform.X, 4 * 0.8125)
advance(0.875, "a2,a3,a1")
near(shared.Transform.X, 4 * 0.0625)
rewind()
-- Parameter changes persist across clock restore. Direction changes
-- reflect about the previous interval before the new trim is applied.
t:SetParameter("Back", true)
advance(0.0625, "")
near(shared.Transform.X, 4 * 0.4375)
t:SetParameter("Back", false)
t.TimePosition = 0.25
advance(0.125, "a2")
near(shared.Transform.X, 4 * 0.375)
"#,
    );
}

#[test]
fn graph_markers_ping_pong_reversal_maps_both_ends_of_a_packed_range() {
    marker_probe(
        r#"
top.Value = base
base:SetAttribute("PlayMode", Enum.AnimationNodePlayMode.PingPong)
local t = load()
local advance = watch(t)
t:Play(0)
advance(0.875, "a1,a2")
advance(0.25, "a2")
near(shared.Transform.X, 4 * 0.875)
-- Packed reverse range query 0.875 -> 0.9375, with the return leg
-- still active. The packed sampler infers a wrap from the endpoints.
t:AdjustSpeed(-1)
advance(0.0625, "a2,a1,a3")
near(shared.Transform.X, 4 * 0.9375)
"#,
    );
}

#[test]
fn graph_ping_pong_counts_complete_legs_after_paused_trim() {
    probe(
        r#"
top.Value = base
base:SetAttribute("PlayMode", Enum.AnimationNodePlayMode.PingPong)
base:SetAttribute("Trim", true)
graph:SetAttribute("Limit", 1)
base:SetAttribute("TrimEnd", "param::Limit")
local t = load()
t:Play(0)
step(1.375, 2.5)
t:AdjustSpeed(0)
t:SetParameter("Limit", 0.5)
step(0.125, 0.5) -- still 0.375 into the return leg
t:AdjustSpeed(1)
step(0.25, 0.5) -- one crossing, outbound at 0.125
step(1.125, 1) -- two crossings, outbound at 0.25
step(1.375, 1.5) -- three crossings, returning at 0.125
step(0.375, 0) -- exact boundary
step(0.125, 0.5)
t:Play(0)
step(0.25, 1)
"#,
    );
}

#[test]
fn graph_once_modes_stop_at_the_near_endpoint_after_paused_trim_and_reversal() {
    probe(
        r#"
top.Value = base
base:SetAttribute("Trim", true)
graph:SetAttribute("Limit", 1)
base:SetAttribute("TrimEnd", "param::Limit")
for _, mode in {Enum.AnimationNodePlayMode.OnceAndHold, Enum.AnimationNodePlayMode.OnceAndReset} do
    base:SetAttribute("PlayMode", mode)
    local t = load()
    t:Play(0)
    step(0.75, 3)
    t:AdjustSpeed(0)
    t:SetParameter("Limit", 0.5)
    step(0.125, 3)
    -- Reflection yields -0.25. Adding 0.125 still leaves the clock
    -- outside the shortened interval, so both once modes stop at zero.
    t:AdjustSpeed(-1)
    step(0.125, 2)
    step(0.25, 2)
    t:Stop(0)
end
"#,
    );
}

fn expression_probe(code: &str) {
    let setup = r#"
local function expression(dst, pin, text)
    local source = Instance.new("AnimationValueNodeDefinition", graph)
    source.NodeType = Enum.AnimationValueNodeType.Expression
    source:SetAttribute("Expression", text)
    local endpoint = Instance.new("AnimationValueOutputDefinition", source)
    return source, wire(dst, pin, endpoint)
end
"#;
    probe(&format!("{setup}\n{code}"));
}

#[test]
fn graph_expression_numeric_atoms_use_track_local_values_and_saved_wires() {
    expression_probe(
        r#"
graph:SetAttribute("Mix", 0.25)
graph:SetAttribute("Rate_2", 2)
local weight = expression(over, "Weight", " Mix ")
local speed = node(kind.SpeedNode)
wire(speed, "Pose", over)
top.Value = speed
expression(speed, "Speed", "Rate_2")
expression(base, "Speed", "0.5")
local t, id = load()
local other = load(id)
weight:SetAttribute("Expression", "0")
t:Play(0)
-- Base at .25, overlay at .5. One quarter of 10 plus three quarters of 1.
step(0.25, 3.25)
t:SetParameter("Mix", 0.5)
t:SetParameter("Rate_2", 1)
step(0.25, 6.25)
assert(other:GetParameter("Mix") == 0.25 and other:GetParameter("Rate_2") == 2)
t:Stop(0)
other:Play(0)
step(0.25, 3.25)
"#,
    );
}

#[test]
fn graph_expression_signed_literal_and_trim_parameter() {
    expression_probe(
        r#"
top.Value = base
graph:SetAttribute("Finish", 0.75)
base:SetAttribute("Trim", true)
expression(base, "TrimStart", "0.25")
expression(base, "TrimEnd", "Finish")
expression(base, "Speed", "-0.5")
local t = load()
t:Play(0)
step(0.25, 2.5)
t:SetParameter("Finish", 1)
step(0.25, 3)
"#,
    );
}

#[test]
fn graph_expression_last_wire_and_zero_override_the_authored_property() {
    expression_probe(
        r#"
top.Value = base
base:SetAttribute("Speed", 0.5)
expression(base, "Speed", "1")
local src = expression(base, "Speed", "2")
local t = load()
t:Play(0)
step(0.25, 2)
t:Stop(0)
src:SetAttribute("Expression", "0")
local frozen = load()
frozen:Play(0)
step(0.25, 0)
"#,
    );
}

#[test]
fn graph_expression_invalid_or_unsupported_inputs_preserve_the_authored_property() {
    expression_probe(
        r#"
top.Value = base
base:SetAttribute("Speed", 2)
graph:SetAttribute("math", 1)
graph:SetAttribute("return", 1)
graph:SetAttribute("Flag", true)
local src, pin = expression(base, "Speed", "")
local function check()
    local t = load()
    t:Play(0)
    step(0.125, 1)
    t:Stop(0)
end
for _, text in {
    "", "math", "return", "Flag", "Missing", "1; error('bad')", "0x1",
    "return 1", "1e0", string.rep("9", 40), string.rep("1", 256)
} do
    src:SetAttribute("Expression", text)
    check()
end
src:SetAttribute("Expression", 1)
check()
src:SetAttribute("Expression", "1")
src.Parent = Instance.new("AnimationGraphDefinition")
check()
src.Parent = graph
pin.Value = src -- no output endpoint
check()
"#,
    );
}

#[path = "anim_nested_tests.rs"]
mod nested;

#[path = "anim_state_machine_tests.rs"]
mod state_machine;
