//! Unit tests for general Animation Graph expressions and StateMachineNode
//! transitions, crossfades, priorities, any-state transitions, and composition.

use super::{expression_probe, probe};

fn sm_probe(code: &str) {
    let setup = r#"
local function expression(dst, pin, text)
    local source = Instance.new("AnimationValueNodeDefinition", graph)
    source.NodeType = Enum.AnimationValueNodeType.Expression
    source:SetAttribute("Expression", text)
    local endpoint = Instance.new("AnimationValueOutputDefinition", source)
    return source, wire(dst, pin, endpoint)
end
local function transition(sm, fromState, toState, priority, duration, cond)
    local tr = Instance.new("StateMachineTransitionDefinition", sm)
    tr.From = fromState
    tr.To = toState
    if priority ~= nil then tr.Priority = priority end
    if duration ~= nil then tr:SetAttribute("Duration", duration) end
    if cond ~= nil then tr:SetAttribute("Condition", cond) end
    return tr
end
"#;
    probe(&format!("{setup}\n{code}"));
}

#[test]
fn graph_expression_arithmetic_precedence_and_math_helpers() {
    expression_probe(
        r#"
graph:SetAttribute("A", 2)
graph:SetAttribute("B", 3)
graph:SetAttribute("C", -4)
graph:SetAttribute("D", 0.5)
top.Value = over
-- (A + B * 2) / 4 = (2 + 6) / 4 = 2 -> base moves at speed 2 -> at 0.25s, X = 2
expression(base, "Speed", "(A + B * 2) / 4")
-- clamp(abs(C) - 3.75, 0, 1) = clamp(0.25, 0, 1) = 0.25
expression(over, "Weight", "clamp(abs(C) - 3.75, 0, 1)")
-- math.min(max(D, 1), 2) = 1 -> overlay moves at speed 1 -> at 0.25s, X = 9
expression(overlay, "Speed", "math.min(max(D, 1), 2)")
local t = load()
t:Play(0)
-- 0.75 * 2 + 0.25 * 9 = 1.5 + 2.25 = 3.75
step(0.25, 3.75)
-- Update parameters dynamically:
-- Speed of base: (1 + 1 * 2) / 4 = 0.75 -> +0.1875 -> 0.6875 -> X = 2.75
-- Weight of over: clamp(abs(-4.25) - 3.75, 0, 1) = 0.5
-- Speed of overlay: math.min(max(2, 1), 2) = 2 -> +0.5 -> 0.75 -> X = 11
t:SetParameter("A", 1)
t:SetParameter("B", 1)
t:SetParameter("C", -4.25)
t:SetParameter("D", 2)
-- 0.5 * 2.75 + 0.5 * 11 = 6.875
step(0.25, 6.875)
"#,
    );
}

#[test]
fn graph_expression_boolean_logic_and_comparisons_drive_reverse_and_trim() {
    expression_probe(
        r#"
graph:SetAttribute("SpeedVal", 1)
graph:SetAttribute("Limit", 2)
graph:SetAttribute("Invert", false)
graph:SetAttribute("UseTrim", true)
top.Value = base
-- Reverse = (SpeedVal >= Limit) or (Invert and not (SpeedVal == 0))
expression(base, "Reverse", "(SpeedVal >= Limit) or (Invert and not (SpeedVal == 0))")
-- Trim = UseTrim && (SpeedVal ~= 0) && !(SpeedVal < 0)
expression(base, "Trim", "UseTrim && (SpeedVal ~= 0) && !(SpeedVal < 0)")
expression(base, "TrimStart", "0.25")
expression(base, "TrimEnd", "0.75")
local t = load()
t:Play(0)
-- Trim=[0.25, 0.75], Reverse=false -> after 0.125s: t=0.375 -> X = 1.5
step(0.125, 1.5)
-- Flip Invert=true -> Reverse becomes true -> reflects 0.125 -> 0.375
-- Step 0.0625s -> elapsed = 0.4375 -> t = 0.75 - 0.4375 = 0.3125 -> X = 1.25
-- Step 0.0625s -> elapsed = 0.5 wraps to 0 -> t = 0.75 - 0 = 0.75 -> X = 3.0
t:SetParameter("Invert", true)
step(0.0625, 1.25)
step(0.0625, 3.0)
-- Test != and || operators too
local tr2 = Instance.new("AnimationValueNodeDefinition", graph)
tr2.NodeType = Enum.AnimationValueNodeType.Expression
tr2:SetAttribute("Expression", "(SpeedVal != 1) || (Limit > 1)")
local out2 = Instance.new("AnimationValueOutputDefinition", tr2)
wire(base, "Reverse", out2)
t:Stop(0)
local t2 = load()
t2:Play(0)
-- Reverse=true from start, Trim=[0.25, 0.75], after 0.125s -> t = 0.75 - 0.125 = 0.625 -> X = 2.5
step(0.125, 2.5)
"#,
    );
}

#[test]
fn graph_expression_div_by_zero_and_bad_clamp_keep_previous_value() {
    expression_probe(
        r#"
graph:SetAttribute("Denom", 2)
graph:SetAttribute("Lo", 0)
top.Value = base
base:SetAttribute("Speed", 1)
-- 4 / Denom = 2 initially; when Denom becomes 0, division by zero keeps speed = 2 (no NaN)
expression(base, "Speed", "4 / Denom")
local t = load()
t:Play(0)
step(0.125, 1)
t:SetParameter("Denom", 0)
step(0.125, 2)
t:Stop(0)
-- clamp(1, 0, 0.5) = 0.5 initially; when Lo becomes 2 (> 0.5), bad clamp preserves speed = 0.5
expression(base, "Speed", "clamp(1, Lo, 0.5)")
local t2 = load()
t2:Play(0)
step(0.25, 0.5)
t2:SetParameter("Lo", 2)
step(0.25, 1.0)
"#,
    );
}

#[test]
fn state_machine_entry_state_and_crossfade_transition() {
    sm_probe(
        r#"
graph:SetAttribute("Run", false)
local sm = node(kind.StateMachineNode)
sm:SetAttribute("DefaultState", "Idle")
top.Value = sm
-- Idle: X = 0..4 over 1s; Run: X = 8..12 over 1s
wire(sm, "Run", overlay)
wire(sm, "Idle", base)
transition(sm, base, overlay, 1, 0.4, "Run")
transition(sm, overlay, base, 1, 0, "not Run")

local t = load()
t:Play(0)
-- Starts in Idle (despite Run being wired first), after 0.25s -> X = 1
step(0.25, 1)
-- Trigger 0.4s crossfade to Run
t:SetParameter("Run", true)
-- Advance 0.2s: alpha = 0.5. Idle is at 0.45s (X = 1.8), Run reset to 0 and advanced 0.2s (X = 8.8)
-- Blend: 0.5 * 1.8 + 0.5 * 8.8 = 5.3
step(0.2, 5.3)
-- Advance 0.2s: transition finishes (alpha = 1.0). Run is at 0.4s (X = 9.6)
step(0.2, 9.6)
-- Instant transition back to Idle (Duration = 0): Idle resets to 0 and advances 0.25s (X = 1.0)
t:SetParameter("Run", false)
step(0.25, 1.0)
"#,
    );
}

#[test]
fn state_machine_priority_ordering_and_any_state_transitions() {
    sm_probe(
        r#"
graph:SetAttribute("Speed", 0)
graph:SetAttribute("Dead", false)
local sm = node(kind.StateMachineNode)
top.Value = sm
local walk = node(kind.ClipNode, sequence(4, nil, 0, nil))   -- X = 4..8
local run = node(kind.ClipNode, sequence(8, nil, 0, nil))    -- X = 8..12
local death = node(kind.ClipNode, sequence(20, nil, 0, nil)) -- X = 20..24
wire(sm, "Idle", base)
wire(sm, "Walk", walk)
wire(sm, "Run", run)
wire(sm, "Death", death)
wire(sm, "Entry", base)

-- Lower priority Idle -> Walk when Speed > 0.5
transition(sm, base, walk, 1, 0, "Speed > 0.5")
-- Higher priority Idle -> Run when Speed > 2 (both conditions true at Speed = 3 -> Run wins!)
transition(sm, base, run, 10, 0, "Speed > 2")
-- Any-State (From = nil) -> Death with highest priority 100
transition(sm, nil, death, 100, 0, "Dead")

local t = load()
t:Play(0)
step(0.25, 1)
-- Speed = 3 satisfies both Walk (prio 1) and Run (prio 10) -> transitions to Run
t:SetParameter("Speed", 3)
step(0.25, 9)
-- Any-State Death fires from Run
t:SetParameter("Dead", true)
step(0.25, 21)
-- Subsequent step while Dead stays true must NOT self-retrigger (reset clock to 0)
step(0.25, 22)
"#,
    );
}

#[test]
fn state_machine_wired_value_node_condition_and_dynamic_duration() {
    sm_probe(
        r#"
graph:SetAttribute("Velocity", 0)
graph:SetAttribute("Fade", 0.5)
local sm = node(kind.StateMachineNode)
sm:SetAttribute("DefaultState", "Idle")
top.Value = sm
wire(sm, "Idle", base)
wire(sm, "Run", overlay)
local tr = transition(sm, base, overlay, 1, 0)
expression(tr, "Condition", "Velocity >= 5 and Fade > 0")
expression(tr, "Duration", "Fade")

local t = load()
t:Play(0)
step(0.25, 1)
-- Change Fade to 0.2 and trigger transition
t:SetParameter("Fade", 0.2)
t:SetParameter("Velocity", 6)
-- Step 0.1s -> alpha = 0.5: Idle at 0.35s (X = 1.4), Run at 0.1s (X = 8.4) -> 4.9
step(0.1, 4.9)
-- Step 0.1s -> transition done -> Run at 0.2s (X = 8.8)
step(0.1, 8.8)
"#,
    );
}

#[test]
fn state_machine_transition_when_finished_and_non_interruptible() {
    sm_probe(
        r#"
graph:SetAttribute("Cancel", false)
local sm = node(kind.StateMachineNode)
sm:SetAttribute("DefaultState", "Attack")
top.Value = sm
local attack = node(kind.ClipNode, sequence(0, nil, 0, nil))
attack:SetAttribute("PlayMode", Enum.AnimationNodePlayMode.OnceAndHold)
local recover = node(kind.ClipNode, sequence(8, nil, 0, nil))
local dodge = node(kind.ClipNode, sequence(20, nil, 0, nil))
wire(sm, "Attack", attack)
wire(sm, "Recover", recover)
wire(sm, "Dodge", dodge)

-- Auto-transition Attack -> Recover when Attack finishes, 0.5s crossfade, non-interruptible
local tr1 = transition(sm, attack, recover, 1, 0.5)
tr1:SetAttribute("TransitionWhen", Enum.AnimationNodeTransitionWhen.Finished)
tr1:SetAttribute("Interruptible", Enum.AnimationNodeInterruptible.Finished)
-- Recover -> Dodge on Cancel
transition(sm, recover, dodge, 5, 0, "Cancel")

local t = load()
t:Play(0)
-- At 0.5s Attack is still playing (X = 2)
step(0.5, 2)
-- Advance 0.5s -> Attack reaches 1.0s (finished), triggers post-step transition to Recover (alpha = 0)
step(0.5, 4)
-- Set Cancel=true during non-interruptible transition: must NOT interrupt!
t:SetParameter("Cancel", true)
-- Advance 0.25s -> alpha = 0.5: Attack held at 4, Recover at 0.25s (X = 9) -> blend = 6.5
step(0.25, 6.5)
-- Advance 0.25s -> transition finishes -> Recover at 0.5s (X = 10)
step(0.25, 10)
-- Now transition is finished, so Cancel=true immediately transitions Recover -> Dodge!
step(0.25, 21)
"#,
    );
}

#[test]
fn state_machine_composes_with_speed_over_add_and_isolates_tracks_and_rollback() {
    sm_probe(
        r#"
graph:SetAttribute("Fast", false)
graph:SetAttribute("Rate", 2)
graph:SetAttribute("AddWeight", 0.5)

local sm = node(kind.StateMachineNode)
sm:SetAttribute("DefaultState", "Idle")
wire(sm, "Idle", base)      -- X = 0..4
wire(sm, "Fast", overlay)   -- X = 8..12
transition(sm, base, overlay, 1, 0.2, "Fast")

-- Wrap StateMachine under a SpeedNode, then Add a third clip on top
local spd = node(kind.SpeedNode)
spd:SetAttribute("Speed", "param::Rate")
wire(spd, "Pose", sm)

local additive = node(kind.ClipNode, sequence(4, nil, 0, nil)) -- X = 4..8
local addNode = node(kind.AddNode)
addNode:SetAttribute("Weight", "param::AddWeight")
wire(addNode, "Base", spd)
wire(addNode, "Additive", additive)
top.Value = addNode

local t1, id = load()
local t2 = load(id)
t1:Play(0)
-- Rate=2 on sm, additive at normal speed:
-- Step 0.125s: Idle at 0.25s (X = 1), additive at 0.125s (X = 4.5 * 0.5 = 2.25) -> 3.25
step(0.125, 3.25)

-- Save rollback snapshot before transitioning
local saved = snapshot(animator)
t1:SetParameter("Fast", true)
-- Step 0.1s: sm crossfade alpha = 0.5 (duration 0.2s, elapsed 0.1s).
-- Idle advances +0.2s -> 0.45s (X = 1.8), Fast advances +0.2s -> 0.2s (X = 8.8) -> sm = 5.3
-- Additive at 0.225s (X = 4.9 * 0.5 = 2.45) -> total = 7.75
step(0.1, 7.75)

-- Rollback restores pre-transition state (Idle, no transition)
saved()
t1:SetParameter("Fast", false)
-- Step 0.125s from restored 0.125s -> Idle at 0.5s (X = 2), additive at 0.25s (X = 5 * 0.5 = 2.5) -> 4.5
step(0.125, 4.5)

-- Second track stays independent
t1:Stop(0)
t2:Play(0)
step(0.125, 3.25)
"#,
    );
}

#[test]
fn state_machine_markers_only_fire_from_active_states() {
    sm_probe(
        r#"
local function marked_sequence(offset, marker_name)
    local seq = Instance.new("KeyframeSequence")
    seq.Priority = Enum.AnimationPriority.Idle
    seq.Loop = true
    for i = 0, 1 do
        local k = Instance.new("Keyframe", seq)
        k.Time = i
        local m = Instance.new("KeyframeMarker", k)
        m.Name, m.Value = marker_name, tostring(i)
        local p = Instance.new("Pose", k)
        p.Name = "Root"
        local q = Instance.new("Pose", p)
        q.Name = "Shared"
        q.CFrame = CFrame.new(offset + 4*i, 0, 0)
    end
    return provider:RegisterAnimationClip(seq)
end

graph:SetAttribute("GoB", false)
local clipA = node(kind.ClipNode, marked_sequence(0, "Tick"))
local clipB = node(kind.ClipNode, marked_sequence(8, "Tick"))
local sm = node(kind.StateMachineNode)
sm:SetAttribute("DefaultState", "A")
wire(sm, "A", clipA)
wire(sm, "B", clipB)
transition(sm, clipA, clipB, 1, 0, "GoB")
top.Value = sm

local t = load()
local log = {}
t:GetMarkerReachedSignal("Tick"):Connect(function(v)
    table.insert(log, v)
end)
t:Play(0)
-- Only A is active: 0.25s crosses departure 0 -> emits "0" once (NOT twice from inactive B!)
step(0.25, 1)
assert(#log == 1 and log[1] == "0", "expected 1 marker from A, got " .. #log)
-- Switch instantly to B: B starts at 0 and advances 0.25s -> emits "0" once
t:SetParameter("GoB", true)
step(0.25, 9)
assert(#log == 2 and log[2] == "0", "expected 1 marker from B, got " .. #log)
"#,
    );
}
