//! Trees of the four supported operator kinds. Share the single-operator
//! rig and step its Animator explicitly so every clock has a known phase.

use super::{marker_probe, probe};

#[test]
fn graph_nested_mixed_operands_sparse_channels_and_outer_priority() {
    probe(
        r#"
local a = CFrame.Angles(0.6, 0.2, 0)
local c = CFrame.Angles(0, 0.7, 0)
base:SetAttribute("AnimationId", sequence(0, "Left", a, 0.2))
local add = node(kind.AddNode)
wire(add, "Base", base)
wire(add, "Additive", overlay)
add:SetAttribute("Weight", 0.5)
local sub = node(kind.SubtractNode)
wire(sub, "A", node(kind.ClipNode, sequence(4, "Left", c, 0.1)))
wire(sub, "B", node(kind.ClipNode, sequence(2, "Right", CFrame.Angles(0.8,0,0), 0.4)))
sub:SetAttribute("Weight", 0.25)
bw.Value, ow.Value = add, sub
graph:SetAttribute("Blend", 0.25)
over:SetAttribute("Weight", "param::Blend")
local t = load()
t:Play(0)
step(0.25, 5.1875) -- Over(1 + 9*0.5, 5 - 3*0.25, 0.25)
near(left.Transform.X, 4)
near(right.Transform.X, 3.8125)
near(fc.JawDrop, 0.45)
t:SetParameter("Blend", 0)
step(0, 5.5)
local expectedA = a * CFrame.Angles(0, 0, math.rad(60))
near((shared.Transform.UpVector-expectedA.UpVector).Magnitude, 0)
t:SetParameter("Blend", 1)
step(0, 4.25)
local expectedB = CFrame.Angles(-0.2,0,0) * c
near((shared.Transform.UpVector-expectedB.UpVector).Magnitude, 0)
local idle = load(sequence(20, nil, 0))
idle:Play(0)
t:AdjustWeight(0.5, 0)
step(0, 12.125)
"#,
    );
}

#[test]
fn graph_nested_curve_speeds_deferred_bindings_and_hidden_clocks() {
    probe(
        r#"
local clip = Instance.new("CurveAnimation")
local f = Instance.new("Folder", clip)
f.Name = "Shared"
local pos = Instance.new("Vector3Curve", f)
pos.Name = "Position"
for i = 0, 1 do pos:X():InsertKey(FloatCurveKey.new(i, 2 + 4*i, Enum.KeyInterpolationMode.Linear)) end
local curve = node(kind.ClipNode, provider:RegisterAnimationClip(clip))
local speed = node(kind.SpeedNode)
speed:SetAttribute("Speed", 0.5)
wire(speed, "Pose", curve)
local sub = node(kind.SubtractNode)
wire(sub, "A", overlay)
wire(sub, "B", speed)
ow.Value = sub
local outer = node(kind.SpeedNode)
outer:SetAttribute("Speed", "param::Rate")
wire(outer, "Pose", over)
top.Value = outer
graph:SetAttribute("Rate", 1)
graph:SetAttribute("Alpha", 1)
sub:SetAttribute("Weight", "param::Alpha")
over:SetAttribute("Weight", "param::Alpha")
local t, id = load()
local other = load(id)
defer(t, id)
t:SetParameter("Alpha", 0)
t:SetParameter("Rate", 2)
t:Play(0)
t.TimePosition = 0.125
step(0, 1)
step(0.125, 2)
-- Both hidden clocks advanced. Shared weights change in one call.
t:SetParameter("Alpha", 0.5)
step(0, 5.25) -- Over(2, 10 - 3*0.5, 0.5)
local rewind = snapshot(animator)
step(0.125, 6.125)
rewind()
step(0.125, 6.125)
t:SetParameter("Rate", -1)
step(0.25, 5.25)
t:Stop(0)
other:Play(0)
step(0.25, 6.5)
"#,
    );
}

#[test]
fn graph_nested_markers_gate_at_each_over_and_preserve_update_order() {
    marker_probe(
        r#"
local inner = node(kind.OverNode)
wire(inner, "Base", overlay)
local slow = node(kind.SpeedNode)
slow:SetAttribute("Speed", 0.5)
wire(slow, "Pose", node(kind.ClipNode, marked("c")))
wire(inner, "Over", slow)
ow.Value = inner
graph:SetAttribute("Outer", -1)
graph:SetAttribute("Inner", -1)
over:SetAttribute("Weight", "param::Outer")
inner:SetAttribute("Weight", "param::Inner")
local t = load()
local advance = watch(t)
t:Play(0)
advance(0.25, "a1") -- two negative weights cannot resurrect the event
t:SetParameter("Outer", 1)
advance(0.375, "a2,b2")
t:SetParameter("Inner", 1)
advance(0.25, "")
local rewind = snapshot(animator)
advance(0.25, "a3,a1,b3,b1,c2")
rewind()
advance(0.25, "a3,a1,b3,b1,c2")
t:Play(0)
t:SetParameter("Outer", 1e-30)
t:SetParameter("Inner", 1e-30)
advance(0.25, "a1,b1") -- positive weights underflow in the f32 event path
"#,
    );
}

#[test]
fn graph_nested_validation_and_definition_bound() {
    probe(
        r#"
local function check(expected)
    local t = load()
    shared.Transform = CFrame.new(27, 0, 0)
    t:Play(0)
    step(0.25, expected or 27)
    t:Stop(0)
end
local inner = node(kind.AddNode)
wire(inner, "Base", overlay)
local edge = wire(inner, "Additive", over)
ow.Value = inner
over:SetAttribute("Weight", 0)
check() -- cycle in a hidden subtree
edge.Value = node(kind.Blend1DNode)
check()
edge.Value = base
check(1) -- only the later reference to base is disconnected
edge.Value = node(kind.ClipNode, sequence(2, nil, 0))
check(1)
-- Distinct nodes can reuse one immutable clip asset. The full tree
-- has 128 leaves, 127 compositors and GraphOutput.
for _, n in graph:GetChildren() do
    if n ~= output then n.Parent = nil end
end
local id = sequence(0, nil, 0)
local function tree(depth)
    if depth == 0 then return node(kind.ClipNode, id) end
    local parent = node(kind.OverNode)
    parent:SetAttribute("Weight", 0.5)
    wire(parent, "Base", tree(depth-1))
    wire(parent, "Over", tree(depth-1))
    return parent
end
local full = tree(7)
top.Value = full
check(1)
local speed = node(kind.SpeedNode)
check() -- disconnected definitions count too
wire(speed, "Pose", full)
top.Value = speed
check()
"#,
    );
}

#[test]
fn graph_shared_definition_keeps_first_connection_by_pin_order() {
    probe(
        r#"
local function check(x)
    local t = load()
    t:Play(0)
    step(0.25, x)
    t:Stop(0)
end
local fast = node(kind.SpeedNode)
fast:SetAttribute("Speed", 2)
wire(fast, "Pose", base)
bw.Value, ow.Value = fast, base
over:SetAttribute("Weight", 0.25)
check(2) -- Base precedes Over even though Over was created first
over:SetOrderedInputPinNames({"Over"})
check(1) -- the direct connection wins and the speed path is empty
over:SetOrderedInputPinNames({"Base", "Over", "Base"})
check(1) -- last index wins
over:SetOrderedInputPinNames({})
bw.Value = base
over.NodeType, ow.Name = kind.AddNode, "Additive"
check(0.25) -- Additive precedes Base
over:SetOrderedInputPinNames({"Base"})
check(1)
over.NodeType, bw.Name, ow.Name = kind.SubtractNode, "A", "B"
check(1)
over:SetOrderedInputPinNames({"B", "A"})
check(-0.25) -- notification order does not swap A and B
"#,
    );
}

#[test]
fn graph_shared_subtree_preserves_siblings_and_parameter_bindings() {
    probe(
        r#"
local inner = node(kind.AddNode)
wire(inner, "Base", base)
wire(inner, "Additive", overlay)
inner:SetAttribute("Weight", 0.5)
local sub = node(kind.SubtractNode)
wire(sub, "A", node(kind.ClipNode, sequence(2, nil, 0)))
wire(sub, "B", inner)
bw.Value, ow.Value = inner, sub
graph:SetAttribute("Alpha", 0.5)
over:SetAttribute("Weight", "param::Alpha")
local t = load()
t:Play(0)
step(0.25, 4.25) -- Over(1 + 9*0.5, 3, 0.5)
t:SetParameter("Alpha", 1)
step(0.25, 4)
t:Stop(0)
over:SetOrderedInputPinNames({"Over"})
local other = load()
other:Play(0)
step(0.25, -2.5) -- Over(empty, 3 - (1 + 9*0.5), 0.5)
"#,
    );
}

#[test]
fn graph_shared_markers_distinguish_nodes_from_assets() {
    marker_probe(
        r#"
local fast = node(kind.SpeedNode)
fast:SetAttribute("Speed", 2)
wire(fast, "Pose", base)
bw.Value, ow.Value = fast, base
local t = load()
local advance = watch(t)
t:Play(0)
advance(0.375, "a1,a2")
t:Stop(0)
over:SetOrderedInputPinNames({"Over"})
over:SetAttribute("Weight", 0)
t = load()
advance = watch(t)
t:Play(0)
advance(0.25, "") -- a silent edge can still claim a node
t:Stop(0)
over:SetAttribute("Weight", 1)
ow.Value = node(kind.ClipNode, base:GetAttribute("AnimationId"))
t = load()
advance = watch(t)
t:Play(0)
advance(0.375, "a1,a1,a2") -- two clocks, the direct connection updates first
"#,
    );
}
