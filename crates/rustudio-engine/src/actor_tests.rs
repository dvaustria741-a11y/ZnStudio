use super::*;

const DATATYPE_MATRIX_SCRIPT: &str = r#"
-- The same Script is the producer and (when cloned under an Actor) receiver.
-- Check the actual fields in each VM, not tostring of an opaque wrapper.
local cases = {}
local function case(name, make, check, kind)
    table.insert(cases, {name = name, make = make, check = check, kind = kind or name})
end
local v2, v3, cf, rgb = Vector2.new, Vector3.new, CFrame.new, Color3.new
local function same(name, make)
    case(name, make, function(v) return v == make() end)
end
same("Vector2", function() return v2(-3, 7) end)
same("Vector3", function() return v3(-3, 7, 11) end)
same("Vector2int16", function() return Vector2int16.new(-17, 4095) end)
same("Vector3int16", function() return Vector3int16.new(-17, 4095, 2) end)
same("CFrame", function() return cf(2, 3, 4) * CFrame.Angles(0, 0.5, 0) end)
same("Color3", function() return rgb(0.25, 0.5, 0.75) end)
same("BrickColor", function() return BrickColor.new(21) end)
same("UDim", function() return UDim.new(0.5, -7) end)
same("UDim2", function() return UDim2.new(0.5, -7, 0.25, 31) end)
same("Rect", function() return Rect.new(-4, -3, 8, 11) end)
same("Ray", function() return Ray.new(v3(2, 3, 4), v3(-1, 5, 7)) end)
same("Region3", function() return Region3.new(v3(-1, -2, -3), v3(3, 4, 5)) end)
same("Region3int16", function() return Region3int16.new(Vector3int16.new(-3, -2, -1), Vector3int16.new(3, 4, 5)) end)
case("NumberRange", function() return NumberRange.new(3, 7) end, function(v) return v.Min == 3 and v.Max == 7 end)
same("NumberSequenceKeypoint", function() return NumberSequenceKeypoint.new(0.5, 4, 2) end)
same("NumberSequence", function()
    return NumberSequence.new({NumberSequenceKeypoint.new(0, 3), NumberSequenceKeypoint.new(0.5, 4, 2), NumberSequenceKeypoint.new(1, 7)})
end)
same("ColorSequenceKeypoint", function() return ColorSequenceKeypoint.new(0.5, rgb(0.25, 0.5, 0.75)) end)
same("ColorSequence", function() return ColorSequence.new(rgb(1, 0, 0), rgb(0, 1, 0)) end)
same("TweenInfo", function() return TweenInfo.new(2, Enum.EasingStyle.Sine, Enum.EasingDirection.In, 3, true, 0.5) end)
same("PhysicalProperties", function() return PhysicalProperties.new(1.5, 0.3, 0.4, 3, 4) end)
same("Faces", function() return Faces.new(Enum.NormalId.Top, Enum.NormalId.Left) end)
same("Axes", function() return Axes.new(Enum.Axis.X, Enum.Axis.Z) end)
same("Font", function() return Font.new("rbxasset://fonts/families/Arial.json", Enum.FontWeight.Bold) end)
case("DateTime", function() return DateTime.fromUnixTimestampMillis(123456789) end, function(v) return v.UnixTimestampMillis == 123456789 end)
case("Random", function() return Random.new(73) end, function(v) return v:Clone():NextNumber() == Random.new(73):NextNumber() end)
case("RaycastParams", function()
    local r = RaycastParams.new()
    r.FilterDescendantsInstances = {workspace.MatrixTarget}
    r.IgnoreWater = true
    return r
end, function(r) return r.IgnoreWater and r.FilterDescendantsInstances[1] == workspace.MatrixTarget end)
case("OverlapParams", function()
    local r = OverlapParams.new()
    r.FilterDescendantsInstances = {workspace.MatrixTarget}
    r.MaxParts = 17
    return r
end, function(r) return r.MaxParts == 17 and r.FilterDescendantsInstances[1] == workspace.MatrixTarget end)
case("RaycastResult", function() return workspace:Raycast(v3(800, 45, 0), v3(0, -30, 0)) end,
    function(v) return v.Instance == workspace.MatrixTarget and v.Distance == 13 and v.Normal == v3(0, 1, 0) end)
case("CatalogSearchParams", function()
    local r = CatalogSearchParams.new()
    r.SearchKeyword = "matrix"
    r.AssetTypes = {Enum.AvatarAssetType.Hat}
    return r
end, function(v) return v.SearchKeyword == "matrix" and v.AssetTypes[1] == Enum.AvatarAssetType.Hat end)
same("PathWaypoint", function() return PathWaypoint.new(v3(4, 5, 6), Enum.PathWaypointAction.Jump, "gate") end)
same("DockWidgetPluginGuiInfo", function() return DockWidgetPluginGuiInfo.new(Enum.InitialDockState.Float, true, false, 200, 300, 150, 150) end)
case("Content", function() return Content.fromUri("rbxassetid://77") end, function(v) return v.Uri == "rbxassetid://77" end)
case("RBXScriptSignal", function() return workspace.MatrixTarget.Changed end, function(v) return type(v.Connect) == "function" end)
case("RBXScriptConnection", function() return workspace.MatrixTarget.Changed:Connect(function() end) end, function(v) return v.Connected end)
case("ReceiptConnection", function()
    return game:GetService("MarketplaceService"):BindReceiptHandler(Enum.ReceiptType.DeveloperProduct, function() end, {71})
end, function(v) return v.Connected and type(v.Disconnect) == "function" end, "RBXScriptConnection")
case("EnumItem", function() return Enum.Material.Slate end, function(v) return v == Enum.Material.Slate end)
case("Enum", function() return Enum.Material end, function(v) return v.Slate == Enum.Material.Slate end)
case("Enums", function() return Enum end, function(v) return v.Material.Slate == Enum.Material.Slate end)
case("Instance", function() return workspace.MatrixTarget end, function(v) return v == workspace.MatrixTarget end)
case("InstanceHandle", function() return InstanceHandle.new(workspace.MatrixTarget) end,
    function(v) return v:Get() == workspace.MatrixTarget end)
case("SharedTable", function() return SharedTable.new({a = 7}) end, function(v) return v.a == 7 end)
case("buffer", function() return buffer.fromstring("a\0z") end, function(v) return buffer.tostring(v) == "a\0z" end)
case("table", function() return {nested = {range = NumberRange.new(2, 8)}, child = workspace.MatrixTarget} end,
    function(v) return v.nested.range.Min == 2 and v.nested.range.Max == 8 and v.child == workspace.MatrixTarget end)
case("FloatCurveKey", function() return FloatCurveKey.new(1, 7, Enum.KeyInterpolationMode.Linear) end,
    function(v) return v.Time == 1 and v.Value == 7 and v.Interpolation == Enum.KeyInterpolationMode.Linear end)
same("RotationCurveKey", function() return RotationCurveKey.new(1, cf(), Enum.KeyInterpolationMode.Linear) end)
case("ValueCurveKey", function() return ValueCurveKey.new(2, NumberRange.new(3, 7)) end,
    function(v) return v.Time == 2 and v.Value.Min == 3 and v.Value.Max == 7 end)
same("Path2DControlPoint", function() return Path2DControlPoint.new(UDim2.fromOffset(3, 7)) end)
case("SecurityCapabilities", function() return SecurityCapabilities.new(Enum.SecurityCapability.Physics) end,
    function(v) return v:Contains(Enum.SecurityCapability.Physics) end)
case("User", function() return User.fromId(31, Enum.DomainType.EXPERIENCE, 17) end,
    function(v) return v.Id == 31 and v.DomainId == 17 and v.DomainType == Enum.DomainType.EXPERIENCE end)
case("AdReward", function() return game:GetService("AdService"):CreateAdRewardFromDevProductId(77) end,
    function(v) return tostring(v):find("77", 1, true) ~= nil end)
case("Object", function() return game:GetService("UserInputService"):CreateVirtualInput() end,
    function(v) return v.ClassName == "VirtualInput" and v:IsA("VirtualInput") end)
case("InputObject", function()
    local uis = game:GetService("UserInputService")
    local input
    local c = uis.InputBegan:Connect(function(io) input = io end)
    uis:CreateVirtualInput():SendKey(true, Enum.KeyCode.F)
    for _ = 1, 4 do if input then break end task.wait() end
    c:Disconnect()
    return assert(input, "no input event")
end, function(v) return v.KeyCode == Enum.KeyCode.F and v.UserInputState == Enum.UserInputState.Begin end, "Instance")
same("boolean", function() return false end)
same("number", function() return -123.125 end)
same("string", function() return "z\0x" end)
same("nil", function() return nil end)

local function row(phase, i, value)
    local c = cases[i]
    local want = if phase:find("store", 1, true) and c.name == "table" then "SharedTable" else c.kind
    local ok, result = pcall(function() return typeof(value) == want and c.check(value) end)
    print("MATRIX|" .. phase .. "|" .. c.name .. "|" .. (if ok and result then "PASS" else "FAIL:" .. typeof(value) .. ":" .. tostring(result)))
end
local actor = script:GetActor()
if actor then
    actor:BindToMessage("policy", function(label, v) print("POLICY|receive|" .. label .. "|" .. type(v)) end)
    actor:BindToMessage("serial", function(i, v, t) row("serial", i, v); row("serial-store", i, t[i]) end)
    actor:BindToMessageParallel("parallel", function(i, v, t) row("parallel", i, v); row("parallel-store", i, t[i]) end)
    actor:BindToMessage("disconnect", function(c, graph)
        assert(graph.a[1] == 123 and graph.b.c == "d", "table copy lost a field")
        c:Disconnect()
        workspace:SetAttribute("MatrixDisconnected", true)
    end)
    workspace:SetAttribute("MatrixReady", true)
    return
end
local target = Instance.new("Part")
target.Name, target.Size, target.Position, target.Anchored = "MatrixTarget", v3(4, 4, 4), v3(800, 30, 0), true
target.Parent = workspace
local values, store = {}, SharedTable.new()
local original = RaycastParams.new()
local opaque = newproxy(true)
store.opaque = opaque
assert(rawequal(opaque, store.opaque), "lost VM-local opaque userdata")
store.opaque = nil
store.mutable = original
original.IgnoreWater = true
assert(rawequal(original, store.mutable) and store.mutable.IgnoreWater, "SharedTable lost the assigning VM's mutable object")
for i, c in cases do
    local ok, v = pcall(c.make)
    if not ok then error("matrix constructor " .. c.name .. ": " .. tostring(v)) end
    values[i] = v
    local stored, err = pcall(function() store[i] = v; row("store", i, store[i]) end)
    if not stored then print("MATRIX|store|" .. c.name .. "|FAIL:" .. tostring(err)) end
end
local receiver = Instance.new("Actor")
receiver.Parent = script.Parent
script:Clone().Parent = receiver
for _ = 1, 60 do
    if workspace:GetAttribute("MatrixReady") then break end
    task.wait()
end
assert(workspace:GetAttribute("MatrixReady"), "receiver did not bind")
for label, v in {closure = function() end, coroutine = coroutine.create(function() end), opaque = opaque} do
    local ok = pcall(function() receiver:SendMessage("policy", label, v) end)
    print("POLICY|send|" .. label .. "|" .. (if ok then "accepted" else "rejected"))
end
for i, c in cases do
    for _, phase in {"serial", "parallel"} do
        local ok, err = pcall(function() receiver:SendMessage(phase, i, values[i], store) end)
        if not ok then print("MATRIX|" .. phase .. "|" .. c.name .. "|FAIL:" .. tostring(err)) end
    end
end
local event = Instance.new("BindableEvent")
local calls = 0
local connection = event.Event:Connect(function() calls += 1 end)
-- (Studio copies message tables: a cyclic one is refused.)
local cyclic = {}
cyclic.self = cyclic
print("POLICY|cyclic|" .. (if pcall(function() receiver:SendMessage("disconnect", connection, cyclic) end) then "accepted" else "rejected"))
receiver:SendMessage("disconnect", connection, {a = {123}, b = {c = "d"}})
for _ = 1, 60 do if workspace:GetAttribute("MatrixDisconnected") then break end task.wait() end
assert(workspace:GetAttribute("MatrixDisconnected") and not connection.Connected, "foreign disconnect did not reach its owner")
event:Fire()
assert(calls == 0, "disconnected callback fired")
print("MATRIX_CONTROL|mutable-alias-and-foreign-disconnect|PASS")
"#;

const WRITE_PROBE_SCRIPT: &str = r#"
assert(script:GetActor(), "install WriteProbe under an Actor")
local part = Instance.new("Part")
part.Name = "Before"
part.Parent = workspace

task.desynchronize()
local ok, message = pcall(function()
	part.Name = "During"
end)
task.synchronize()

local after = part.Name
part.Name = "After"
assert(part.Name == "After", "serial write did not resume")
part:Destroy()
assert(not ok, "parallel write unexpectedly succeeded")
assert(after == "Before", "parallel write changed Name before raising")
assert(type(message) == "string" and #message > 0, "missing write error")
print("ACTOR_WRITE|" .. message)
"#;

fn actor_script(doc: &mut Document, name: &str, source: &str) -> Ref {
    let sss = doc.find_child(doc.dom.root_ref(), "ServerScriptService").unwrap();
    let actor = doc.dom.insert(sss, InstanceBuilder::new("Actor").with_name(name));
    doc.dom.insert(actor, InstanceBuilder::new("Script").with_property("Source", source))
}

fn watchdog(run: impl FnOnce() + Send + 'static) {
    let (done, finished) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || { run(); done.send(()).unwrap(); });
    match finished.recv_timeout(Duration::from_secs(30)) {
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!("Actor phase deadlock"),
        _ => handle.join().unwrap(),
    }
}

fn check_output(rt: Runtime, prefix: &str, count: usize) {
    let out = rt.leave().output;
    assert!(!out.iter().any(|(level, _)| *level == Level::Error), "{out:?}");
    assert_eq!(out.iter().filter(|(_, s)| s.starts_with(prefix)).count(), count, "{out:?}");
}

#[test]
fn actor_only_remote_receives_live_and_early_invocations_in_order() {
    watchdog(|| {
        let mut d = Document::new_place();
        let rs = d.find_child(d.dom.root_ref(), "ReplicatedStorage").unwrap();
        let remote = d.dom.insert(rs, InstanceBuilder::new("RemoteEvent").with_name("Interact"));
        let player = d.dom.insert(d.find_child(d.dom.root_ref(), "Players").unwrap(),
            InstanceBuilder::new("Player").with_name("Sender"));
        let script = actor_script(&mut d, "Match", r#"
            local event = game.ReplicatedStorage.Interact.OnServerEvent
            local n = 0
            local function receive(player, index, target)
                n += 1
                assert(player == game.Players.Sender and target == workspace)
                assert(index == n, tostring(index) .. " expected " .. tostring(n))
                print("MATCH received", index)
            end
            event:Once(receive)
            event:Connect(receive)
        "#);
        let workspace = d.workspace().unwrap();
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        let send = |n| rt.deliver_event(remote, "OnServerEvent", Some(player),
            &[Xfer::Num(n), Xfer::Inst(remote)], &|r| (r == remote).then_some(workspace));
        send(1.0);
        send(2.0);
        rt.run_script(script);
        rt.step(1.0 / 60.0);
        send(3.0);
        for _ in 0..3 { rt.step(1.0 / 60.0); }
        check_output(rt, "MATCH received", 3);
    });
}

#[test]
fn actor_remote_copies_tables_and_buffers_for_each_listener() {
    watchdog(|| {
        let mut d = Document::new_place();
        let rs = d.find_child(d.dom.root_ref(), "ReplicatedStorage").unwrap();
        let remote = d.dom.insert(rs, InstanceBuilder::new("RemoteEvent").with_name("Test"));
        let source = r#"
            game.ReplicatedStorage.Test.OnServerEvent:Connect(function(t, b)
                assert(t[1] == 42 and buffer.readu8(b, 0) == 7)
                t[1] = 0
                buffer.writeu8(b, 0, 0)
                print("COPIED")
            end)
        "#;
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let main = d.dom.insert(sss, InstanceBuilder::new("Script").with_property("Source", source));
        let actor = actor_script(&mut d, "Match", &source.repeat(2));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script(main);
        rt.run_script(actor);
        rt.deliver_event(remote, "OnServerEvent", None,
            &[Xfer::Array(Box::new([Xfer::Num(42.0)])), Xfer::Buffer(Box::new([7]))], &Some);
        for _ in 0..3 { rt.step(1.0 / 60.0); }
        check_output(rt, "COPIED", 3);
    });
}

#[test]
fn actor_parallel_datatype_matrix_matches_parent_values() {
    watchdog(|| {
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let script = d.dom.insert(sss, InstanceBuilder::new("Script").with_name("T").with_property(
            "Source", DATATYPE_MATRIX_SCRIPT));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(script);
        for _ in 0..90 { rt.step(1.0 / 60.0); }

        // Core metatables plus native/domain globals outside dtmeta. Every
        // path must report exactly once.
        let types = crate::dtmeta::TYPES.iter().map(|t| t.name).chain([
            "EnumItem", "Enum", "Enums", "Instance", "SharedTable", "buffer", "table",
            "FloatCurveKey", "RotationCurveKey", "ValueCurveKey", "Path2DControlPoint",
            "SecurityCapabilities", "User", "AdReward", "Object", "InputObject",
            "boolean", "number", "string", "nil", "ReceiptConnection",
        ]);
        let mut remaining: std::collections::BTreeSet<_> = types.flat_map(|t|
            ["store", "serial", "parallel", "serial-store", "parallel-store"].map(|p| format!("MATRIX|{p}|{t}|PASS"))).collect();
        remaining.insert("MATRIX_CONTROL|mutable-alias-and-foreign-disconnect|PASS".into());
        // Studio's SendMessage sends functions, threads and plain userdata
        // as nil; a cyclic table is refused.
        remaining.extend(["closure", "coroutine", "opaque"].map(|k| format!("POLICY|send|{k}|accepted")));
        remaining.extend(["closure", "coroutine", "opaque"].map(|k| format!("POLICY|receive|{k}|nil")));
        remaining.insert("POLICY|cyclic|rejected".into());
        for (level, line) in rt.leave().output {
            assert_ne!(level, Level::Error, "{line}");
            if line.starts_with("MATRIX|") || line.starts_with("MATRIX_CONTROL|") || line.starts_with("POLICY|") {
                let row = line.split("  —  ").next().unwrap();
                assert!(remaining.remove(row), "unexpected or duplicate {line}");
            }
        }
        assert!(remaining.is_empty(), "missing {remaining:?}");
    });
}

#[test]
fn actor_parallel_write_rejects_without_mutation_then_synchronizes() {
    watchdog(|| {
        let mut d = Document::new_place();
        let script = actor_script(&mut d, "Writer", WRITE_PROBE_SCRIPT);
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(script);
        rt.step(1.0 / 60.0);
        check_output(rt, "ACTOR_WRITE|", 1);
    });
}

#[test]
fn actor_parallel_messages_overlap_and_share_handles_not_vm_globals() {
    watchdog(|| {
        let mut d = Document::new_place();
        let scripts = ["Left", "Right"].map(|name| actor_script(&mut d, name, r#"
            local actor = script:GetActor()
            shared.owner = actor.Name
            local registry = game:GetService("SharedTableRegistry")
            actor:BindToMessageParallel("go", function(packet)
                local latch = registry:GetSharedTable("latch")
                assert(packet.latch == latch and shared.owner == actor.Name)
                SharedTable.increment(latch, "arrived", 1)
                -- Neither callback yields. Serial dispatch cannot pass this rendezvous.
                local deadline = os.clock() + 8
                while latch.arrived ~= 2 do assert(os.clock() < deadline, "Actors did not overlap") end
                task.synchronize()
                workspace:SetAttribute(shared.owner, true)
                print("arrived:" .. shared.owner)
            end)
        "#));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        for script in scripts { rt.run_script(script); }
        rt.lua.load(r#"
            local s = game:GetService("SharedTableRegistry"):GetSharedTable("latch")
            s.arrived = 0
            local actors = game:GetService("ServerScriptService")
            actors.Left:SendMessage("go", {latch=s})
            actors.Right:SendMessage("go", {latch=s})
        "#).exec().unwrap();
        rt.dispatch();
        rt.lua.load(r#"assert(workspace:GetAttribute("Left") and workspace:GetAttribute("Right"))"#).exec().unwrap();
        check_output(rt, "arrived:", 2);
    });
}

#[test]
fn actor_parallel_signal_preserves_phase_after_wait_and_defer() {
    watchdog(|| {
        let mut d = Document::new_place();
        let script = actor_script(&mut d, "Observer", r#"
            local event = workspace.PhaseEvent
            event.Event:ConnectParallel(function(value)
                assert(value == "signal" and workspace.Name == "Workspace")
                assert(not pcall(function() workspace:SetAttribute("bad", true) end))
                task.defer(function()
                    assert(not pcall(function() workspace.Name = "bad" end))
                    task.synchronize()
                    workspace:SetAttribute("deferred", true)
                end)
                task.wait()
                assert(not pcall(function() workspace:Destroy() end))
                task.synchronize()
                workspace:SetAttribute("waited", true)
                print("signal resumed")
            end)
        "#);
        let ws = d.workspace().unwrap();
        d.dom.insert(ws, InstanceBuilder::new("BindableEvent").with_name("PhaseEvent"));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(script);
        rt.lua.load("workspace.PhaseEvent:Fire('signal')").exec().unwrap();
        for _ in 0..3 { rt.step(1.0 / 60.0); }
        rt.lua.load(r#"assert(workspace:GetAttribute("waited") and workspace:GetAttribute("deferred") and not workspace:GetAttribute("bad"))"#).exec().unwrap();
        check_output(rt, "signal resumed", 1);
    });
}

#[test]
fn actor_parallel_destroy_retires_worker_before_parked_write() {
    watchdog(|| {
        let mut d = Document::new_place();
        let script = actor_script(&mut d, "Retired", r#"
            task.desynchronize()
            task.synchronize()
            workspace:SetAttribute("zombie", true)
        "#);
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(script);
        rt.lua.load("game:GetService('ServerScriptService').Retired:Destroy()").exec().unwrap();
        rt.step(1.0 / 60.0);
        rt.lua.load("assert(not workspace:GetAttribute('zombie'))").exec().unwrap();
        check_output(rt, "zombie", 0);
    });
}

/// The menu asks the client's own VM what its reset does, so that VM has to
/// see a SetCore of ResetButtonCallback made in an Actor's. The BindableEvent
/// has to outlive the script that made it.
#[test]
fn a_reset_callback_set_in_an_actor_reaches_the_menu() {
    use crate::runtime::ext::{reset_button, ResetButton};
    watchdog(|| {
        let mut d = Document::new_place();
        let set = |d: &mut Document, name: &str, value: &str| {
            let code = format!("game:GetService('StarterGui'):SetCore('ResetButtonCallback', {value})");
            let ws = d.workspace().unwrap();
            let actor = d.dom.insert(ws, InstanceBuilder::new("Actor").with_name(name));
            d.dom.insert(actor, InstanceBuilder::new("LocalScript").with_property("Source", code))
        };
        let off = set(&mut d, "Off", "false");
        let event = set(&mut d, "Event", "Instance.new('BindableEvent')");
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.run_script(off);
        rt.step(1.0 / 60.0);
        assert_eq!(reset_button(&rt.lua), ResetButton::Off);
        rt.run_script(event);
        for _ in 0..3 { rt.step(1.0 / 60.0); }
        let ResetButton::Fire(event) = reset_button(&rt.lua) else { panic!("no event") };
        rt.lua.load("game.Workspace.Event:Destroy()").exec().unwrap();
        for _ in 0..3 { rt.step(1.0 / 60.0); }
        rt.lua.gc_collect().unwrap();
        rt.lua.gc_collect().unwrap();
        rt.collect(&|_| false, 1000);
        assert!(rt.world_mut().unwrap().d().dom.get_by_ref(event).is_some(), "the event was freed");
        rt.leave();
    });
}

/// An engine panic inside one Actor's VM stops that Actor only: the side's
/// DataModel comes back, the failure is reported, the worker is dropped
/// (its thread joined), and other Actors and the side's VM keep running.
#[test]
fn actor_worker_panic_stops_only_that_actor() {
    watchdog(|| {
        let mut d = Document::new_place();
        let broken = actor_script(&mut d, "Broken", r#"
            task.wait()
            __rs_actor_test_panic()
        "#);
        let healthy = actor_script(&mut d, "Healthy", r#"
            for i = 1, 4 do
                task.wait()
                workspace:SetAttribute("healthy", i)
            end
        "#);
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(broken);
        rt.run_script(healthy);
        assert_eq!(actor_scheduler::workers(&rt.lua), 2);
        for _ in 0..8 { rt.step(1.0 / 60.0); }
        rt.lua.load(r#"workspace:SetAttribute("host", true)"#).exec().unwrap();
        rt.lua.load(r#"assert(workspace:GetAttribute("healthy") == 4 and workspace:GetAttribute("host"))"#).exec().unwrap();
        assert_eq!(actor_scheduler::workers(&rt.lua), 1, "the failed worker is dropped");
        let out = rt.leave().output;
        assert!(out.iter().any(|(level, line)| *level == Level::Error && line.contains("Broken") && line.contains("internal error")), "{out:?}");
    });
}

/// Destroying Actors ends their VMs: no worker (thread) outlives its Actor.
#[test]
fn actor_destroy_joins_its_worker() {
    watchdog(|| {
        let mut d = Document::new_place();
        let scripts: Vec<Ref> = (0..6).map(|i| actor_script(&mut d, &format!("A{i}"), "task.wait(60)")).collect();
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        for s in scripts { rt.run_script(s); }
        rt.step(1.0 / 60.0);
        assert_eq!(actor_scheduler::workers(&rt.lua), 6);
        rt.lua.load(r#"
            for _, a in game:GetService("ServerScriptService"):GetChildren() do
                if a:IsA("Actor") then a:Destroy() end
            end
        "#).exec().unwrap();
        rt.step(1.0 / 60.0);
        assert_eq!(actor_scheduler::workers(&rt.lua), 0);
        check_output(rt, "", 0);
    });
}

/// EditableMesh (an `LObj` non-Instance Object) and `Content.fromObject(em)`
/// cross `Actor:SendMessage` intact, allow ThreadSafety=Safe reads in parallel,
/// reject unsafe mutations (including fast-path `SetColor`) in parallel, and
/// apply mutations to the shared mesh once synchronized.
#[test]
fn actor_transfers_editable_mesh_and_enforces_parallel_writes() {
    watchdog(|| {
        let mut d = Document::new_place();
        let worker = actor_script(&mut d, "OceanWorker", r#"
            local actor = script:GetActor()
            actor:BindToMessage("Compute", function(em, content, vid, cid)
                assert(typeof(em) == "Object", "expected Object, got " .. typeof(em))
                assert(em.ClassName == "EditableMesh", "expected EditableMesh, got " .. tostring(em.ClassName))
                assert(typeof(content) == "Content" and content.Object == em, "Content.fromObject must keep target")
                task.desynchronize()
                local pos = em:GetPosition(vid)
                assert(math.abs(pos.X - 1) < 1e-4 and math.abs(pos.Y - 2) < 1e-4 and math.abs(pos.Z - 3) < 1e-4)
                local ok_color = pcall(function() em:SetColor(cid, Color3.new(1, 0, 0)) end)
                assert(not ok_color, "SetColor must require the serial Actor phase")
                local ok_pos = pcall(function() em:SetPosition(vid, Vector3.new(9, 9, 9)) end)
                assert(not ok_pos, "SetPosition must require the serial Actor phase")
                task.synchronize()
                em:SetPosition(vid, Vector3.new(4, 5, 6))
                em:SetColor(cid, Color3.new(0.2, 0.4, 0.6))
                workspace:SetAttribute("done", true)
            end)
        "#);
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(worker);
        rt.step(1.0 / 60.0);
        rt.lua.load(r#"
            local AS = game:GetService("AssetService")
            local em = AS:CreateEditableMesh()
            local v1 = em:AddVertex(Vector3.new(1, 2, 3))
            local v2 = em:AddVertex(Vector3.new(2, 2, 3))
            local v3 = em:AddVertex(Vector3.new(1, 3, 3))
            em:AddTriangle(v1, v2, v3)
            local cid = em:GetColors()[1]
            _G.test_em = em
            _G.test_v1 = v1
            _G.test_cid = cid
            local actor = game:GetService("ServerScriptService"):FindFirstChild("OceanWorker")
            actor:SendMessage("Compute", em, Content.fromObject(em), v1, cid)
        "#).exec().unwrap();
        for _ in 0..8 { rt.step(1.0 / 60.0); }
        rt.lua.load(r#"
            assert(workspace:GetAttribute("done") == true, "worker must finish Compute")
            local p = _G.test_em:GetPosition(_G.test_v1)
            assert(math.abs(p.X - 4) < 1e-4 and math.abs(p.Y - 5) < 1e-4 and math.abs(p.Z - 6) < 1e-4, tostring(p))
            local c = _G.test_em:GetColor(_G.test_cid)
            assert(math.abs(c.R - 0.2) < 1e-3 and math.abs(c.G - 0.4) < 1e-3 and math.abs(c.B - 0.6) < 1e-3, tostring(c))
        "#).exec().unwrap();
        check_output(rt, "", 0);
    });
}

/// Regression: when a match Actor connects to a shared RemoteEvent (like
/// `ReplicatedStorage.Gobblegum.OnServerEvent`) and is later destroyed or
/// disconnects, pruning the Actor's listeners must NOT remove the instance from
/// `World::listening` while the main VM (or another Actor) still listens to it.
#[test]
fn actor_destroy_and_disconnect_preserve_shared_remote_listeners() {
    watchdog(|| {
        let mut d = Document::new_place();
        let rs = d.find_child(d.dom.root_ref(), "ReplicatedStorage").unwrap();
        let remote = d.dom.insert(rs, InstanceBuilder::new("RemoteEvent").with_name("Gobblegum"));
        let player = d.dom.insert(
            d.find_child(d.dom.root_ref(), "Players").unwrap(),
            InstanceBuilder::new("Player").with_name("Player1"),
        );
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let main = d.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("Lobby")
                .with_property(
                    "Source",
                    r#"
                        local re = game.ReplicatedStorage.Gobblegum
                        re.OnServerEvent:Connect(function(p, kind, n)
                            print("LOBBY", p.Name, kind, n)
                        end)
                        local onceConn = re.OnServerEvent:Once(function()
                            print("LOBBY_ONCE")
                        end)
                        workspace:GetAttributeChangedSignal("CheckOnce"):Connect(function()
                            workspace:SetAttribute("OnceConnected", onceConn.Connected)
                        end)
                    "#,
                ),
        );
        let match_actor = actor_script(
            &mut d,
            "Match1",
            r#"
                local re = game.ReplicatedStorage.Gobblegum
                re.OnServerEvent:Connect(function(p, kind, n)
                    print("MATCH1", p.Name, kind, n)
                end)
            "#,
        );
        let match2_actor = actor_script(
            &mut d,
            "Match2",
            r#"
                local re = game.ReplicatedStorage.Gobblegum
                local c = re.OnServerEvent:Connect(function(p, kind, n)
                    print("MATCH2", p.Name, kind, n)
                end)
                script:GetActor():BindToMessage("Drop", function()
                    c:Disconnect()
                end)
            "#,
        );

        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script(main);
        rt.run_script(match_actor);
        rt.run_script(match2_actor);
        rt.step(1.0 / 60.0);

        // Destroy Match1 (runs stop_script_callbacks + prune_listener inside Match1's VM)
        // and explicitly Disconnect Match2's connection (fast namecall path).
        rt.lua
            .load(r#"
                game.ServerScriptService.Match1:Destroy()
                game.ServerScriptService.Match2:SendMessage("Drop")
            "#)
            .exec()
            .unwrap();
        for _ in 0..4 {
            rt.step(1.0 / 60.0);
        }

        // The lobby's Once connection must still report Connected == true, and
        // `Gobblegum` must still be in `World::listening`.
        rt.lua
            .load(r#"workspace:SetAttribute("CheckOnce", true)"#)
            .exec()
            .unwrap();
        rt.step(1.0 / 60.0);
        rt.lua
            .load(r#"assert(workspace:GetAttribute("OnceConnected") == true, "lobby Once connection was clobbered")"#)
            .exec()
            .unwrap();
        assert!(
            rt.world_mut().unwrap().listening.contains(&remote),
            "shared RemoteEvent was pruned from World::listening while main VM still listened"
        );

        // Fire OnServerEvent after Match1 was destroyed and Match2 disconnected:
        // the lobby handler and Once handler must still receive it.
        rt.deliver_event(
            remote,
            "OnServerEvent",
            Some(player),
            &[Xfer::Str(Box::from(*b"spin")), Xfer::Num(3.0)],
            &Some,
        );
        for _ in 0..4 {
            rt.step(1.0 / 60.0);
        }

        let out = rt.leave().output;
        assert!(!out.iter().any(|(level, _)| *level == Level::Error), "{out:?}");
        assert_eq!(
            out.iter().filter(|(_, s)| s.starts_with("LOBBY Player1 spin 3")).count(),
            1,
            "expected lobby handler to receive spin after Actor destroy/disconnect: {out:?}"
        );
        assert_eq!(
            out.iter().filter(|(_, s)| s.starts_with("LOBBY_ONCE")).count(),
            1,
            "expected lobby Once handler to fire: {out:?}"
        );
        assert_eq!(out.iter().filter(|(_, s)| s.starts_with("MATCH1")).count(), 0, "{out:?}");
        assert_eq!(out.iter().filter(|(_, s)| s.starts_with("MATCH2")).count(), 0, "{out:?}");
    });
}

/// When two Actors listen to the same RemoteEvent (and the main VM does not),
/// destroying one Actor keeps the other receiving events; destroying both
/// prunes the RemoteEvent from `World::listening`.
#[test]
fn actor_destroy_preserves_sibling_actor_listener_and_prunes_when_all_gone() {
    watchdog(|| {
        let mut d = Document::new_place();
        let rs = d.find_child(d.dom.root_ref(), "ReplicatedStorage").unwrap();
        let remote = d.dom.insert(rs, InstanceBuilder::new("RemoteEvent").with_name("Shared"));
        let a1 = actor_script(
            &mut d,
            "A1",
            r#"game.ReplicatedStorage.Shared.OnServerEvent:Connect(function(v) print("A1", v) end)"#,
        );
        let a2 = actor_script(
            &mut d,
            "A2",
            r#"game.ReplicatedStorage.Shared.OnServerEvent:Connect(function(v) print("A2", v) end)"#,
        );

        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script(a1);
        rt.run_script(a2);
        rt.step(1.0 / 60.0);

        rt.lua.load(r#"game.ServerScriptService.A1:Destroy()"#).exec().unwrap();
        for _ in 0..3 {
            rt.step(1.0 / 60.0);
        }
        assert!(
            rt.world_mut().unwrap().listening.contains(&remote),
            "sibling Actor still listens"
        );

        rt.deliver_event(remote, "OnServerEvent", None, &[Xfer::Num(7.0)], &Some);
        for _ in 0..3 {
            rt.step(1.0 / 60.0);
        }

        rt.lua.load(r#"game.ServerScriptService.A2:Destroy()"#).exec().unwrap();
        for _ in 0..3 {
            rt.step(1.0 / 60.0);
        }
        assert!(
            !rt.world_mut().unwrap().listening.contains(&remote),
            "once every VM stops listening, the instance should be pruned from World::listening"
        );

        let out = rt.leave().output;
        assert!(!out.iter().any(|(level, _)| *level == Level::Error), "{out:?}");
        assert_eq!(out.iter().filter(|(_, s)| s.starts_with("A2 7")).count(), 1, "{out:?}");
        assert_eq!(out.iter().filter(|(_, s)| s.starts_with("A1")).count(), 0, "{out:?}");
    });
}

/// TweenService:Create(...):Play() started inside an Actor VM must advance on
/// frame steps and fire Completed, matching main-VM TweenService behavior.
#[test]
fn actor_tween_service_steps_and_completes() {
    watchdog(|| {
        let mut d = Document::new_place();
        let ws = d.find_child(d.dom.root_ref(), "Workspace").unwrap();
        let rs = d.dom.insert(d.dom.root_ref(), InstanceBuilder::new("RunService").with_name("RunService"));
        let door = d.dom.insert(ws, InstanceBuilder::new("Part").with_name("Door"));
        let script = actor_script(
            &mut d,
            "MatchActor",
            r#"
                local TweenService = game:GetService("TweenService")
                local door = workspace:WaitForChild("Door")
                door.CFrame = CFrame.new(0, 5, 0)
                local tw = TweenService:Create(
                    door,
                    TweenInfo.new(0.1, Enum.EasingStyle.Quad, Enum.EasingDirection.InOut),
                    { CFrame = CFrame.new(0, 5, -7) }
                )
                tw.Completed:Connect(function(state)
                    print("DONE", tostring(state), math.round(door.Position.Z))
                end)
                tw:Play()
            "#,
        );

        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script(script);
        for _ in 0..12 {
            rt.step(1.0 / 60.0);
            rt.fire_event_now_then_dispatch(rs, "Heartbeat", vec![Value::Number(1.0 / 60.0)]);
        }

        let w = rt.leave();
        let pos = match w.doc.as_ref().unwrap().prop(door, "CFrame") {
            Some(rbx_dom_weak::types::Variant::CFrame(cf)) => cf.position,
            other => panic!("expected CFrame on Door, got {other:?}; output={:?}", w.output),
        };
        assert!(
            (pos.z - -7.0).abs() < 0.01,
            "expected Actor tween to move Door to Z=-7, got {pos:?}; output={:?}",
            w.output
        );
        assert!(
            w.output.iter().any(|(_, s)| s.starts_with("DONE Enum.PlaybackState.Completed -7")),
            "expected Completed callback in Actor VM, got {:?}",
            w.output
        );
    });
}

/// Debris:AddItem called inside an Actor VM must destroy the part once its
/// lifetime elapses.
#[test]
fn actor_debris_add_item_destroys_part() {
    watchdog(|| {
        let mut d = Document::new_place();
        let script = actor_script(
            &mut d,
            "DebrisActor",
            r#"
                local Debris = game:GetService("Debris")
                local p = Instance.new("Part")
                p.Name = "TempPiece"
                p.Parent = workspace
                Debris:AddItem(p, 0.05)
            "#,
        );

        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();
        rt.run_script(script);
        for _ in 0..10 {
            rt.step(1.0 / 60.0);
        }

        let w = rt.leave();
        let doc = w.doc.as_ref().unwrap();
        let ws = doc.find_child(doc.dom.root_ref(), "Workspace").unwrap();
        assert!(
            doc.find_child(ws, "TempPiece").is_none(),
            "expected Debris:AddItem in Actor VM to destroy TempPiece; output={:?}",
            w.output
        );
    });
}




