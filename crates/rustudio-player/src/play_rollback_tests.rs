//! Verification tests for Server Authority:
//! - Network ownership errors
//! - `GetCameraState` client non-LocalPlayer error
//! - `SetPredictionMode` warnings & assembly root propagation
//! - `SimulationAccess` unparented client speculative check
//! - NGR attribute limits (UTF-8 bytes, `CFrame = 49`, sequences, `TestService` exemption)
//! - Client-authority leak prevention (`follow_client`, `game_requests`)
//! - `Clone` `Archivable = false`, same-frame chained stitching, default-reset & `Tags`
//! - Aurora `Misprediction`, `Rollback`, `IsResimulating`, physics tolerances,
//!  multi-frame latency resimulation, and speculative recycling.

use crate::game::Game;
use rbx_dom_weak::types::Variant;
use rbx_dom_weak::InstanceBuilder;
use rustudio_engine::runtime::security::{GAME, PLUGIN_IDENT};
use rustudio_engine::runtime::Side;

fn sa_game() -> Game {
    let mut game = Game::new(None);
    rustudio_core::authority::set_server(&mut game.doc);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_joined();
    tick(&mut game, 30);
    game
}

fn tick(game: &mut Game, n: usize) {
    let ctx = egui::Context::default();
    for _ in 0..n {
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
    }
}

fn run(game: &mut Game, side: Side, code: &str) {
    assert_eq!(game.run_luau_as(side, code, GAME), None, "{side:?}: {code}");
}

fn run_plugin(game: &mut Game, side: Side, code: &str) {
    assert_eq!(game.run_luau_as(side, code, PLUGIN_IDENT), None, "{side:?} (PLUGIN): {code}");
}

fn read(game: &mut Game, side: Side, expr: &str) -> String {
    let e = game
        .run_luau_as(side, &format!("error('V[' .. tostring({expr}) .. ']', 0)"), GAME)
        .unwrap_or_default();
    let start = e.find("V[").map(|i| i + 2).unwrap_or(0);
    let end = e.rfind(']').unwrap_or(e.len());
    e[start..end].to_string()
}

fn last_warnings(game: &Game, side: Side) -> Vec<String> {
    let Some(s) = game.play.as_ref() else { return Vec::new() };
    let side_state = match side {
        Side::Server => s.server.as_ref(),
        Side::Client => s.client.as_ref(),
    };
    let mut out: Vec<String> = side_state
        .and_then(|st| st.world.as_ref())
        .map(|w| w.output.iter().map(|(_, m)| m.clone()).collect())
        .unwrap_or_default();
    // Play moves flushed output to Game::log during ticks; include both.
    out.extend(game.log.iter().map(|e| e.text.clone()));
    out
}

#[test]
fn set_network_owner_errors_under_server_authority() {
    let mut game = sa_game();
    run(
        &mut game,
        Side::Server,
        "local p = Instance.new('Part') p.Name = 'NetPart' p.Anchored = false p.Parent = workspace",
    );
    let e_owner = read(
        &mut game,
        Side::Server,
        "(function() local ok, e = pcall(function() workspace.NetPart:SetNetworkOwner(game.Players:GetPlayers()[1]) end) return tostring(ok) .. '|' .. tostring(e) end)()",
    );
    assert_eq!(
        e_owner,
        "false|Can not call BasePart:SetNetworkOwner() when workspace.AuthorityMode = Enums.AuthorityMode.Server."
    );
    let e_nil = read(
        &mut game,
        Side::Server,
        "(function() local ok, e = pcall(function() workspace.NetPart:SetNetworkOwner(nil) end) return tostring(ok) .. '|' .. tostring(e) end)()",
    );
    assert_eq!(
        e_nil,
        "false|Can not call BasePart:SetNetworkOwner() when workspace.AuthorityMode = Enums.AuthorityMode.Server."
    );
    let e_auto = read(
        &mut game,
        Side::Server,
        "(function() local ok, e = pcall(function() workspace.NetPart:SetNetworkOwnershipAuto() end) return tostring(ok) .. '|' .. tostring(e) end)()",
    );
    assert_eq!(
        e_auto,
        "false|Can not call Network Ownership API when workspace.AuthorityMode = Enums.AuthorityMode.Server."
    );
    let can_set = read(
        &mut game,
        Side::Server,
        "(function() local ok, msg = workspace.NetPart:CanSetNetworkOwnership() return tostring(ok) .. '|' .. tostring(msg) end)()",
    );
    assert_eq!(
        can_set,
        "false|Can not call Network Ownership API when workspace.AuthorityMode = Enums.AuthorityMode.Server."
    );
}

#[test]
fn get_camera_state_client_non_local_player_exact_error() {
    let mut game = sa_game();
    // Create a second Player on the server with CORE security so it replicates to the client.
    assert_eq!(
        game.run_luau_as(
            Side::Server,
            "local p = Instance.new('Player') p.Name = 'OtherPlayer' p.Parent = game.Players",
            rustudio_engine::runtime::security::CORE,
        ),
        None
    );
    tick(&mut game, 3);

    let e = read(
        &mut game,
        Side::Client,
        r#"(function()
            local other = game.Players:FindFirstChild("OtherPlayer")
            assert(other ~= nil, "OtherPlayer missing")
            local ok, err = pcall(function() return other:GetCameraState() end)
            return tostring(ok) .. '|' .. tostring(err)
        end)()"#,
    );
    assert_eq!(
        e,
        "false|GetCameraState can only be called on the local player from the client"
    );
}

#[test]
fn set_prediction_mode_warnings_and_assembly_propagation() {
    let mut game = sa_game();
    // 1. Server call warns
    run(
        &mut game,
        Side::Server,
        "local p = Instance.new('Part') p.Name = 'SrvP' p.Parent = workspace game:GetService('RunService'):SetPredictionMode(p, Enum.PredictionMode.On)",
    );
    let srv_warns = last_warnings(&game, Side::Server);
    assert!(
        srv_warns.iter().any(|w| w.contains("RunService:setPredictionMode() should not be called on the server.")),
        "{srv_warns:?}"
    );

    // 2. Non-predictable class warns on client and stays None
    run(
        &mut game,
        Side::Server,
        "local s = Instance.new('Sound') s.Name = 'Beep' s.Parent = workspace",
    );
    tick(&mut game, 3);
    run(
        &mut game,
        Side::Client,
        "game:GetService('RunService'):SetPredictionMode(workspace.Beep, Enum.PredictionMode.On)",
    );
    let cli_warns = last_warnings(&game, Side::Client);
    assert!(
        cli_warns.iter().any(|w| w.contains("Workspace.Beep cannot be predicted because it is of type Sound.")),
        "{cli_warns:?}"
    );
    assert_eq!(
        read(&mut game, Side::Client, "game:GetService('RunService'):GetPredictionStatus(workspace.Beep).Name"),
        "None"
    );

    // 3. Assembly propagation: setting Off on a welded non-root part turns Off the assembly root too
    run(
        &mut game,
        Side::Server,
        r#"
            local a = Instance.new('Part') a.Name = 'PA' a.Position = Vector3.new(2, 5, 0) a.Parent = workspace
            local b = Instance.new('Part') b.Name = 'PB' b.Position = Vector3.new(2, 6, 0) b.Parent = workspace
            local w = Instance.new('WeldConstraint') w.Part0 = a w.Part1 = b w.Parent = a
        "#,
    );
    tick(&mut game, 120);
    let root = read(&mut game, Side::Client, "workspace.PA.AssemblyRootPart.Name");
    let other = if root == "PA" { "PB" } else { "PA" };
    assert_eq!(
        read(&mut game, Side::Client, &format!("game:GetService('RunService'):GetPredictionStatus(workspace.{root}).Name")),
        "Predicted"
    );
    run(
        &mut game,
        Side::Client,
        &format!("game:GetService('RunService'):SetPredictionMode(workspace.{other}, Enum.PredictionMode.Off)"),
    );
    assert_eq!(
        read(&mut game, Side::Client, &format!("game:GetService('RunService'):GetPredictionStatus(workspace.{root}).Name")),
        "None"
    );

    // 4. Non-SA place warns on SetPredictionMode
    let mut classic = Game::new(None);
    classic.fixed_dt = Some(1.0 / 60.0);
    classic.start_play_joined();
    tick(&mut classic, 10);
    run(
        &mut classic,
        Side::Client,
        "local p = Instance.new('Part') p.Parent = workspace game:GetService('RunService'):SetPredictionMode(p, Enum.PredictionMode.On)",
    );
    let classic_warns = last_warnings(&classic, Side::Client);
    assert!(
        classic_warns
            .iter()
            .any(|w| w.contains("Workspace.AuthorityMode must be set to Server to enable prediction.")),
        "{classic_warns:?}"
    );
}

#[test]
fn simulation_access_client_unparented_requires_speculative() {
    let mut game = Game::new(None);
    rustudio_core::authority::set_server(&mut game.doc);
    // A pre-existing unparented client Part created OUTSIDE a simulation callback
    // must NOT be writable for non-SimulationAccess properties inside BindToSimulation.
    let root = game.doc.dom.root_ref();
    let rs = game.doc.find_child(root, "ReplicatedStorage").unwrap();
    let mod_src = r#"
        local M = {}
        local pre = Instance.new("Part")
        function M.check()
            local done = false
            game:GetService("RunService"):BindToSimulation(function()
                if done then return end
                done = true
                local ok_pre, err_pre = pcall(function() pre.Name = "Denied" end)
                local spec = Instance.new("Part")
                local ok_spec, err_spec = pcall(function() spec.Name = "Allowed" end)
                _G.sim_unparented = tostring(ok_pre) .. "|" .. tostring(err_pre) .. "|" .. tostring(ok_spec) .. "|" .. tostring(err_spec)
            end, Enum.StepFrequency.Hz60)
        end
        return M
    "#;
    game.doc.dom.insert(
        rs,
        InstanceBuilder::new("ModuleScript")
            .with_name("UnparentedCheck")
            .with_property("Source", Variant::String(mod_src.into())),
    );
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_joined();
    tick(&mut game, 30);
    run(&mut game, Side::Client, "require(game.ReplicatedStorage.UnparentedCheck).check()");
    tick(&mut game, 2);
    let got = read(&mut game, Side::Client, "_G.sim_unparented");
    assert!(
        got.starts_with("false|Writing to Instance.Name is not allowed for simulation callbacks on Instances in the DataModel|true|nil"),
        "got: {got}"
    );
}

#[test]
fn ngr_attribute_limits_utf8_bytes_cframe49_sequences_and_testservice() {
    let mut game = sa_game();
    // 1. UTF-8 byte length (> 50 bytes errors even when char count <= 50: 26 x "é" = 52 bytes)
    let got_utf8 = read(
        &mut game,
        Side::Server,
        r#"(function()
            local p = Instance.new("Part") p.Parent = workspace
            local ok, e = pcall(function() p:SetAttribute("u", string.rep("é", 26)) end)
            return tostring(ok) .. "|" .. tostring(e)
        end)()"#,
    );
    assert_eq!(got_utf8, "false|Attribute string value exceeds 50 character limit (\"u\")");

    // 2. Exact CFrame = 49 bytes:
    //  17 CFrames with 3-byte names => 17 * (3 + 6 + 49) = 986 bytes.
    //  Adding 1 bool with 31-byte name => 986 + (31 + 6 + 1) = 1024 bytes (fits!).
    //  Adding 1 bool with 32-byte name => 986 + (32 + 6 + 1) = 1025 bytes (errors!).
    let got_cf49 = read(
        &mut game,
        Side::Server,
        r#"(function()
            local p = Instance.new("Part") p.Parent = workspace
            for i = 1, 17 do p:SetAttribute(string.format("c%02d", i), CFrame.new(i, 0, 0)) end
            local ok31 = pcall(function() p:SetAttribute(string.rep("a", 31), true) end)
            p:SetAttribute(string.rep("a", 31), nil)
            local ok32, err32 = pcall(function() p:SetAttribute(string.rep("a", 32), true) end)
            return tostring(ok31) .. "|" .. tostring(ok32) .. "|" .. tostring(err32)
        end)()"#,
    );
    assert_eq!(got_cf49, "true|false|Attribute total payload exceeds 1024 bytes");

    // 3. ColorSequence (4 + 20*k) & NumberSequence (4 + 12*k) byte sizes
    //  A 2-keypoint ColorSequence = 44 bytes; with 3-byte name + 6 overhead = 53 bytes.
    //  19 * 53 = 1007 <= 1024; 20 * 53 = 1060 > 1024!
    let got_seq = read(
        &mut game,
        Side::Server,
        r#"(function()
            local p = Instance.new("Part") p.Parent = workspace
            local cs = ColorSequence.new(Color3.new(1, 0, 0), Color3.new(0, 0, 1))
            local n = 0
            for i = 1, 22 do
                local ok = pcall(function() p:SetAttribute(string.format("q%02d", i), cs) end)
                if ok then n += 1 else break end
            end
            return n
        end)()"#,
    );
    assert_eq!(got_seq, "19");

    // 4. TestService and its descendants are exempt
    let got_ts = read(
        &mut game,
        Side::Server,
        r#"(function()
            local ts = game:GetService("TestService")
            local f = Instance.new("Folder") f.Name = "Exempt" f.Parent = ts
            for i = 1, 70 do f:SetAttribute(string.format("k%02d", i), string.rep("x", 60)) end
            return #f:GetAttribute("k70")
        end)()"#,
    );
    assert_eq!(got_ts, "60");
}

#[test]
fn client_authority_leaks_blocked_under_server_authority() {
    let mut game = sa_game();
    run(
        &mut game,
        Side::Server,
        r#"
            local p = Instance.new("Part") p.Name = "Locked" p.Anchored = true
            p.CFrame = CFrame.new(0, 10, 0) p.Parent = workspace
        "#,
    );
    tick(&mut game, 3);
    // Client tries to move Locked and call Humanoid:MoveTo / ChangeState on its own character.
    run(
        &mut game,
        Side::Client,
        r#"
            workspace.Locked.CFrame = CFrame.new(100, 10, 0)
            local h = game.Players.LocalPlayer.Character:FindFirstChildOfClass("Humanoid")
            h:MoveTo(Vector3.new(50, 0, 0))
            h:ChangeState(Enum.HumanoidStateType.Physics)
        "#,
    );
    tick(&mut game, 5);
    let srv_x: f64 = read(&mut game, Side::Server, "workspace.Locked.Position.X").parse().unwrap();
    assert!(srv_x.abs() < 0.01, "client move leaked to server: {srv_x}");
    assert!(game.play.as_ref().unwrap().game.move_target.is_none());
    assert!(game.play.as_ref().unwrap().game.forced_state.is_none());
}

#[test]
fn clone_archivable_false_chained_stitch_and_tags_reconcile() {
    let mut game = Game::new(None);
    rustudio_core::authority::set_server(&mut game.doc);
    let root = game.doc.dom.root_ref();
    let rs = game.doc.find_child(root, "ReplicatedStorage").unwrap();
    let tpl = game.doc.dom.insert(rs, InstanceBuilder::new("Model").with_name("ArchTpl"));
    game.doc.dom.insert(tpl, InstanceBuilder::new("Part").with_name("Keep").with_property("Anchored", Variant::Bool(true)));
    game.doc.dom.insert(
        tpl,
        InstanceBuilder::new("Part")
            .with_name("Skip")
            .with_property("Anchored", Variant::Bool(true))
            .with_property("Archivable", Variant::Bool(false)),
    );
    game.doc.dom.insert(tpl, InstanceBuilder::new("Part").with_name("After").with_property("Anchored", Variant::Bool(true)));

    let mod_src = r#"
        local M = {}
        function M.run(side)
            local done = false
            game:GetService("RunService"):BindToSimulation(function()
                if done then return end
                done = true
                -- 1. Clone with Archivable=false middle child
                local m = game.ReplicatedStorage.ArchTpl:Clone()
                m.Name = "ArchCloned"
                m.Parent = workspace
                _G.cloned_after = m.After

                -- 2. Same-frame chained Instance.new -> Clone
                local a = Instance.new("Part")
                a.Name = "ChainA"
                a.Anchored = true
                if side == "C" then
                    a.Transparency = 0.75 -- client-only non-default, server leaves default 0
                end
                a.Parent = workspace
                local b = a:Clone()
                b.Name = "ChainB"
                b.Parent = workspace
                _G.chain_a = a
                _G.chain_b = b
            end, Enum.StepFrequency.Hz60)
        end
        return M
    "#;
    game.doc.dom.insert(
        rs,
        InstanceBuilder::new("ModuleScript")
            .with_name("ChainMod")
            .with_property("Source", Variant::String(mod_src.into())),
    );
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_joined();
    tick(&mut game, 30);
    run(&mut game, Side::Server, "require(game.ReplicatedStorage.ChainMod).run('S')");
    run(&mut game, Side::Client, "require(game.ReplicatedStorage.ChainMod).run('C')");
    tick(&mut game, 3);

    // Clone stitched even with Archivable=false child omitted!
    assert_eq!(read(&mut game, Side::Client, "#workspace.ArchCloned:GetChildren()"), "2");
    assert_eq!(read(&mut game, Side::Client, "workspace.ArchCloned.After == _G.cloned_after"), "true");
    // Same-frame chained Instance.new -> Clone stitched BOTH instances with client identity preserved!
    assert_eq!(read(&mut game, Side::Client, "workspace.ChainA == _G.chain_a"), "true");
    assert_eq!(read(&mut game, Side::Client, "workspace.ChainB == _G.chain_b"), "true");
    // Client-only non-default Transparency reset back to server default 0 on stitch!
    assert_eq!(read(&mut game, Side::Client, "workspace.ChainA.Transparency"), "0");
}

#[test]
fn excessive_simulated_latency_keeps_confirming_frames_after_rollback() {
    use rustudio_core::mech;
    let mut game = sa_game();
    game.set_sa_latency_frames(u32::MAX);
    let delay = game.play.as_ref().unwrap().sa_latency_frames;
    assert_eq!(delay, mech::SA_MAX_RESIM_FRAMES);
    assert!((delay as usize) < mech::SA_HISTORY_FRAMES);
    run(&mut game, Side::Server, r#"
        local p = Instance.new("NumberValue", workspace)
        p.Name = "Score"
        p.Value = 10
    "#);
    tick(&mut game, 2);
    run_plugin(&mut game, Side::Client, r#"
        local rs = game:GetService("RunService")
        local score = workspace.Score
        rs:SetPredictionMode(score, Enum.PredictionMode.On)
        _G.rewinds = 0
        rs.Rollback:Connect(function() _G.rewinds += 1 end)
        rs:BindToSimulation(function()
            score.Value = 99
        end, Enum.StepFrequency.Hz60)
    "#);
    tick(&mut game, delay as usize + 5);
    let s = game.play.as_ref().unwrap();
    assert_eq!(s.sa_confirmed_frame + u64::from(delay), s.sa_client_frame);
    assert!(s.sa_input_queue.len() <= delay as usize);
    assert!(read(&mut game, Side::Client, "_G.rewinds").parse::<u32>().unwrap() >= 5);
}

#[test]
fn predicted_values_without_serialized_defaults_reconcile_like_explicit_values() {
    for delay in [0, 3] {
        let mut game = Game::new(None);
        rustudio_core::authority::set_server(&mut game.doc);
        game.fixed_dt = Some(1.0 / 60.0);
        let ws = game.doc.workspace().unwrap();
        for (class, name) in [
            ("NumberValue", "Points"), ("BoolValue", "Claimed"), ("ObjectValue", "Target"),
            ("VectorForce", "Motor"), ("HingeConstraint", "Hinge"),
        ] {
            game.doc.dom.insert(ws, InstanceBuilder::new(class).with_name(name));
        }
        game.doc.dom.insert(ws, InstanceBuilder::new("Part").with_name("Block").with_property("Anchored", true));
        game.start_play_joined();
        game.set_sa_latency_frames(delay);
        tick(&mut game, 30);
        run_plugin(&mut game, Side::Client, r#"
            local rs = game:GetService("RunService")
            local p, c = workspace.Points, workspace.Claimed
            assert(p.Value == 0 and c.Value == false)
            rs:SetPredictionMode(p, Enum.PredictionMode.On)
            rs:SetPredictionMode(c, Enum.PredictionMode.On)
            local block, target = workspace.Block, workspace.Target
            local motor, hinge = workspace.Motor, workspace.Hinge
            for _, obj in {block, target, motor, hinge} do
                rs:SetPredictionMode(obj, Enum.PredictionMode.On)
            end
            block:SetAttribute("LocalVisual", 42)
            block.LocalTransparencyModifier = 0.5
            _G.seen = 0
            rs.Misprediction:Connect(function(_, list)
                for _, entry in list do
                    local v = entry.Properties.Value
                    if entry.Instance == p and v and v.Predicted == 27 and v.Authoritative == 0 then
                        _G.seen += 1
                    elseif entry.Instance == c and v and v.Predicted == true and v.Authoritative == false then
                        _G.seen += 2
                    elseif entry.Instance == target and v and v.Predicted == p and v.Authoritative == nil then
                        _G.seen += 4
                    elseif entry.Instance == block and entry.Properties.CanCollide
                        and entry.Properties.CanCollide.Authoritative == true then
                        _G.seen += 8
                    elseif entry.Instance == motor and entry.Properties.Force
                        and entry.Properties.Force.Authoritative == Vector3.new(1000, 0, 0) then
                        _G.seen += 16
                    elseif entry.Instance == hinge and entry.Properties.TargetAngle
                        and entry.Properties.TargetAngle.Authoritative == 0 then
                        _G.seen += 32
                    end
                end
            end)
            local once = false
            rs:BindToSimulation(function()
                if not once and not rs:IsResimulating() then
                    once = true
                    p.Value = 27
                    c.Value = true
                    target.Value = p
                    block.CanCollide = false
                    block.CFrame = CFrame.new(20, 50, 60)
                    motor.Force = Vector3.new(1, 2, 3)
                    hinge.TargetAngle = 37
                end
            end, Enum.StepFrequency.Hz60)
        "#);
        tick(&mut game, 10);
        let values = read(&mut game, Side::Client,
            "tostring(workspace.Points.Value)..'|'..tostring(workspace.Claimed.Value)..'|'..tostring(_G.seen)");
        assert_eq!(values, "0|false|63", "delay {delay}");
        run(&mut game, Side::Client, r#"
            assert(workspace.Target.Value == nil)
            assert(workspace.Block.CanCollide)
            assert(workspace.Block.CFrame == CFrame.identity)
            assert(workspace.Motor.Force == Vector3.new(1000, 0, 0))
            assert(workspace.Hinge.TargetAngle == 0)
            assert(workspace.Block:GetAttribute("LocalVisual") == 42)
            assert(workspace.Block.LocalTransparencyModifier == 0.5)
        "#);
        game.stop_play(&mut ());
    }
}

#[test]
fn misprediction_and_rollback_fire_with_exact_studio_payload() {
    let mut game = sa_game();
    run(
        &mut game,
        Side::Server,
        r#"
            local p = Instance.new("Part") p.Name = "PredPart" p.Anchored = true
            p.CFrame = CFrame.new(0, 10, 0) p:SetAttribute("score", 42) p.Parent = workspace
            local nv = Instance.new("NumberValue") nv.Name = "PredVal" nv.Value = 10 nv.Parent = workspace
        "#,
    );
    tick(&mut game, 3);

    // Mark both Predicted on client and hook Misprediction (PLUGIN) + Rollback (GAME).
    run(
        &mut game,
        Side::Client,
        r#"
            local rs = game:GetService("RunService")
            rs:SetPredictionMode(workspace.PredPart, Enum.PredictionMode.On)
            rs:SetPredictionMode(workspace.PredVal, Enum.PredictionMode.On)
            _G.rollbacks = {}
            rs.Rollback:Connect(function(t)
                table.insert(_G.rollbacks, t)
            end)
        "#,
    );
    run_plugin(
        &mut game,
        Side::Client,
        r#"
            _G.mispreds = {}
            game:GetService("RunService").Misprediction:Connect(function(t, list, info)
                table.insert(_G.mispreds, { t = t, list = list, resim = info.ResimulationTime })
            end)
        "#,
    );

    // 1. Small delta within 0.1 stud tolerance => NO misprediction!
    run(
        &mut game,
        Side::Client,
        r#"
            local done = false
            game:GetService("RunService"):BindToSimulation(function()
                if done then return end
                done = true
                workspace.PredPart.CFrame = CFrame.new(0.05, 10, 0)
            end, Enum.StepFrequency.Hz60)
        "#,
    );
    tick(&mut game, 2);
    assert_eq!(read(&mut game, Side::Client, "#_G.mispreds"), "0");
    assert_eq!(read(&mut game, Side::Client, "#_G.rollbacks"), "0");

    // 2. Diverge beyond tolerance on CFrame, NumberValue.Value, and server-owned Attribute "score".
    run(
        &mut game,
        Side::Client,
        r#"
            local done = false
            game:GetService("RunService"):BindToSimulation(function()
                if done then return end
                done = true
                workspace.PredPart.CFrame = CFrame.new(5, 10, 0)
                workspace.PredPart:SetAttribute("score", 1)
                workspace.PredVal.Value = 99
            end, Enum.StepFrequency.Hz60)
        "#,
    );
    tick(&mut game, 2);

    assert_eq!(read(&mut game, Side::Client, "#_G.mispreds"), "1");
    assert_eq!(read(&mut game, Side::Client, "#_G.rollbacks"), "1");
    // Exact Studio Misprediction table fields: Instance, Properties.{prop}.{Predicted,Authoritative},
    // Attributes.{attr}.{Predicted,Authoritative}, info.ResimulationTime.
    let summary = read(
        &mut game,
        Side::Client,
        r#"(function()
            local m = _G.mispreds[1]
            local saw_cf, saw_attr, saw_val = false, false, false
            for _, e in m.list do
                if e.Instance == workspace.PredPart then
                    if e.Properties.CFrame and math.abs(e.Properties.CFrame.Predicted.X - 5) < 0.01 and math.abs(e.Properties.CFrame.Authoritative.X - 0) < 0.01 then
                        saw_cf = true
                    end
                    if e.Attributes.score and e.Attributes.score.Predicted == 1 and e.Attributes.score.Authoritative == 42 then
                        saw_attr = true
                    end
                elseif e.Instance == workspace.PredVal then
                    if e.Properties.Value and e.Properties.Value.Predicted == 99 and e.Properties.Value.Authoritative == 10 then
                        saw_val = true
                    end
                end
            end
            return tostring(saw_cf) .. "|" .. tostring(saw_attr) .. "|" .. tostring(saw_val) .. "|" .. tostring(m.resim) .. "|" .. tostring(m.t == _G.rollbacks[1])
        end)()"#,
    );
    assert_eq!(summary, "true|true|true|0|true");
    // Client reconciled to server authoritative values!
    assert_eq!(read(&mut game, Side::Client, "workspace.PredVal.Value"), "10");
    assert_eq!(read(&mut game, Side::Client, "workspace.PredPart:GetAttribute('score')"), "42");
    assert_eq!(read(&mut game, Side::Client, "math.round(workspace.PredPart.Position.X)"), "0");
}

#[test]
fn multi_frame_latency_rollback_resimulation_and_speculative_recycling() {
    let mut game = Game::new(None);
    rustudio_core::authority::set_server(&mut game.doc);
    let root = game.doc.dom.root_ref();
    let rs = game.doc.find_child(root, "ReplicatedStorage").unwrap();
    let ws = game.doc.workspace().unwrap();
    game.doc.dom.insert(
        ws,
        InstanceBuilder::new("NumberValue")
            .with_name("SimVal")
            .with_property("Value", Variant::Float64(0.0)),
    );
    let mod_src = r#"
        local M = {}
        local RS = game:GetService("RunService")
        function M.start(side, trigger_frame)
            _G.resim_seen = {}
            _G.normal_resim = false
            RS:BindToSimulation(function()
                local f = math.round(time() * 60)
                if RS:IsResimulating() then
                    table.insert(_G.resim_seen, f)
                    table.insert(_G.track_frames, math.round(_G.predictedClip.TimePosition * 60))
                end
                if f == trigger_frame then
                    if side == "S" then
                        workspace.SimVal.Value = 50
                    elseif side == "C" and not RS:IsResimulating() then
                        -- Intentionally mispredict on initial client pass
                        workspace.SimVal.Value = 999
                    end
                elseif f == trigger_frame + 1 and side == "C" then
                    -- Speculatively created on the client ahead of server confirmation
                    -- for trigger_frame + 1; rollback at trigger_frame + 3 preserves it
                    -- (Parent = nil) and resimulation recycles the exact same Instance!
                    local p = Instance.new("Part")
                    p.Name = "SpecRecycle"
                    p.Anchored = true
                    p.Parent = workspace
                    if RS:IsResimulating() then
                        _G.recycled_part = p
                    else
                        _G.initial_part = p
                    end
                end
            end, Enum.StepFrequency.Hz60)
        end
        return M
    "#;
    game.doc.dom.insert(
        rs,
        InstanceBuilder::new("ModuleScript")
            .with_name("ResimMod")
            .with_property("Source", Variant::String(mod_src.into())),
    );
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_joined();
    tick(&mut game, 30);

    // Enable 3 frames of simulated latency (~50 ms RTT)
    game.set_sa_latency_frames(3);
    let now_frame = game.play.as_ref().unwrap().fixed.as_ref().unwrap().frame();
    let trigger_frame = now_frame + 2;

    run(
        &mut game,
        Side::Client,
        r#"
            local rs = game:GetService("RunService")
            rs:SetPredictionMode(workspace.SimVal, Enum.PredictionMode.On)
            -- (an Animator steps a rig with a joint to pose)
            local function rig()
                local m = Instance.new("Model", workspace)
                local base, limb = Instance.new("Part", m), Instance.new("Part", m)
                base.Anchored = true
                local joint = Instance.new("Motor6D", base)
                joint.Part0, joint.Part1 = base, limb
                return m
            end
            -- This unpredicted, local track must not count replay as
            -- three additional live frames or emit a future marker.
            local model = rig()
            local animator = Instance.new("Animator", Instance.new("AnimationController", model))
            local seq = Instance.new("KeyframeSequence")
            for _, t in {0, 7 / 60, 1} do
                local key = Instance.new("Keyframe", seq)
                key.Time = t
                if t == 7 / 60 then
                    local marker = Instance.new("KeyframeMarker", key)
                    marker.Name = "Future"
                end
            end
            local anim = Instance.new("Animation")
            anim.AnimationId = game:GetService("KeyframeSequenceProvider"):RegisterKeyframeSequence(seq)
            _G.clip = animator:LoadAnimation(anim)
            _G.hits = 0
            _G.clip:GetMarkerReachedSignal("Future"):Connect(function() _G.hits += 1 end)
            _G.clip:Play(0)
            local predicted = Instance.new("Animator", Instance.new("AnimationController", rig()))
            rs:SetPredictionMode(predicted, Enum.PredictionMode.On)
            local frame = Instance.new("Keyframe", seq)
            frame.Time = 4.5 / 60
            Instance.new("KeyframeMarker", frame).Name = "Crossed"
            local active = Instance.new("Animation")
            active.AnimationId = game:GetService("KeyframeSequenceProvider"):RegisterKeyframeSequence(seq)
            _G.predictedClip = predicted:LoadAnimation(active)
            _G.crossings, _G.track_frames = 0, {}
            _G.predictedClip:GetMarkerReachedSignal("Crossed"):Connect(function() _G.crossings += 1 end)
            _G.predictedClip:Play(0.2)
            _G.rb_times = {}
            rs.Rollback:Connect(function(t) table.insert(_G.rb_times, t) end)
        "#,
    );
    run_plugin(
        &mut game,
        Side::Client,
        r#"
            _G.mp = {}
            game:GetService("RunService").Misprediction:Connect(function(t, list, info)
                table.insert(_G.mp, { t = t, resim = info.ResimulationTime, n = #list })
            end)
        "#,
    );
    run(&mut game, Side::Server, &format!("require(game.ReplicatedStorage.ResimMod).start('S', {trigger_frame})"));
    run(&mut game, Side::Client, &format!("require(game.ReplicatedStorage.ResimMod).start('C', {trigger_frame})"));

    // Step exactly to client_frame == trigger_frame + 3 so server_frame == trigger_frame
    // triggers rollback + 3-frame forward resimulation, while trigger_frame + 1 is still unconfirmed!
    tick(&mut game, 6);

    // 1. IsResimulating() is false outside resimulation, and was true for the 3 resimulated frames!
    assert_eq!(read(&mut game, Side::Client, "game:GetService('RunService'):IsResimulating()"), "false");
    let resim_info = read(
        &mut game,
        Side::Client,
        r#"(function()
            local m = _G.mp[1]
            assert(m ~= nil, "expected Misprediction")
            return string.format("%d|%.4f|%.4f|%d", #_G.mp, m.t, m.resim, #_G.resim_seen)
        end)()"#,
    );
    let want_t = (trigger_frame as f64) / 60.0;
    let want_resim = 3.0 / 60.0;
    assert_eq!(
        resim_info,
        format!("1|{want_t:.4}|{want_resim:.4}|3"),
        "expected 1 misprediction with ResimulationTime=3/60 and 3 resimulated frames"
    );
    assert_eq!(read(&mut game, Side::Client, "math.round(_G.clip.TimePosition * 60)"), "6");
    assert_eq!(read(&mut game, Side::Client, "_G.hits"), "0");
    assert_eq!(read(&mut game, Side::Client, "table.concat(_G.track_frames, ',')"), "4,5,6");
    assert_eq!(read(&mut game, Side::Client, "math.round(_G.predictedClip.WeightCurrent * 100)"), "50");
    assert_eq!(read(&mut game, Side::Client, "_G.crossings"), "2");
    // 2. Speculative Part created at trigger_frame + 1 was preserved on rollback and
    // RECYCLED with exact same Lua object identity!
    assert_eq!(
        read(&mut game, Side::Client, "_G.initial_part ~= nil and _G.recycled_part == _G.initial_part"),
        "true"
    );
    // 3. Reconciled value matches server (50), and the recycled speculative part is still
    //  live in Workspace before server confirms trigger_frame + 1.
    assert_eq!(read(&mut game, Side::Client, "workspace.SimVal.Value"), "50");
    assert_eq!(
        read(&mut game, Side::Client, "workspace:FindFirstChild('SpecRecycle') == _G.initial_part"),
        "true"
    );
    // 4. Advance past confirmation of trigger_frame + 1: server never created SpecRecycle,
    // so confirmed-frame cleanup removes it from Workspace!
    tick(&mut game, 2);
    assert_eq!(read(&mut game, Side::Client, "_G.hits"), "1");
    assert_eq!(
        read(&mut game, Side::Client, "workspace:FindFirstChild('SpecRecycle') == nil"),
        "true"
    );
}

#[test]
fn delayed_retime_replays_fixed_binds_without_rewinding_live_edits() {
    let mut game = sa_game();
    run(&mut game, Side::Server, r#"Instance.new("NumberValue", workspace).Name = "Score""#);
    tick(&mut game, 2);
    game.set_sa_latency_frames(3);
    let trigger = game.play.as_ref().unwrap().fixed.as_ref().unwrap().frame() + 2;
    run(&mut game, Side::Client, &format!("_G.trigger = {trigger}"));
    run(&mut game, Side::Client, r#"
        local rs = game:GetService("RunService")
        -- (an Animator steps a rig with a joint to pose)
        local model = Instance.new("Model", workspace)
        local base, limb = Instance.new("Part", model), Instance.new("Part", model)
        base.Anchored = true
        local joint = Instance.new("Motor6D", base)
        joint.Part0, joint.Part1 = base, limb
        local animator = Instance.new("Animator", Instance.new("AnimationController", model))
        rs:SetPredictionMode(animator, Enum.PredictionMode.On)
        rs:SetPredictionMode(workspace.Score, Enum.PredictionMode.On)
        local seq = Instance.new("KeyframeSequence")
        for _, t in {0, 5.5/60, 1} do
            local key = Instance.new("Keyframe", seq)
            key.Time = t
            if t == 5.5/60 then Instance.new("KeyframeMarker", key).Name = "Beat" end
        end
        local anim = Instance.new("Animation")
        anim.AnimationId = game:GetService("KeyframeSequenceProvider"):RegisterKeyframeSequence(seq)
        local function track()
            local t = animator:LoadAnimation(anim)
            t:Play(0.5)
            return t
        end
        local a, b, live = track(), track(), track()
        _G.live, _G.a = live, a
        _G.beats, _G.original, _G.replay, _G.external = 0, {}, {}, {}
        a:GetMarkerReachedSignal("Beat"):Connect(function() _G.beats += 1 end)
        local function sample(t)
            return string.format("%d/%.4f/%.4f/%.4f", math.round(t.TimePosition*60),
                t.Speed, t.WeightCurrent, t.WeightTarget)
        end
        rs:BindToAnimation(function()
            local f = math.round(time()*60) - _G.trigger
            if f == 1 then
                b:AdjustSpeed(0)
                b:AdjustWeight(1, 0.5) -- same target/duration, new fade origin
            elseif f == 2 then
                b:AdjustSpeed(-1)
            end
        end, Enum.StepFrequency.Hz60)
        rs:BindToSimulation(function()
            local f = math.round(time()*60) - _G.trigger
            if f == 0 and not rs:IsResimulating() then workspace.Score.Value = 99 end
            if f >= 1 and f <= 3 then
                local entry = sample(a) .. "|" .. sample(b)
                if rs:IsResimulating() then
                    table.insert(_G.replay, entry)
                    table.insert(_G.external, math.round(live.TimePosition*60))
                else
                    table.insert(_G.original, entry)
                end
            end
            if f == 2 then
                a:AdjustSpeed(2)
                a:AdjustWeight(0.5, 0.05)
            end
        end, Enum.StepFrequency.Hz60)
    "#);
    tick(&mut game, 4);
    run(&mut game, Side::Client, "_G.live:AdjustSpeed(3) _G.live:AdjustWeight(0.6, 0.1)");
    tick(&mut game, 2);
    assert_eq!(read(&mut game, Side::Client, "#_G.original"), "3");
    assert_eq!(
        read(&mut game, Side::Client, "table.concat(_G.replay, ',')"),
        read(&mut game, Side::Client, "table.concat(_G.original, ',')"),
    );
    assert_eq!(read(&mut game, Side::Client, "table.concat(_G.external, ',')"), "10,10,10");
    assert_eq!(read(&mut game, Side::Client, "_G.beats"), "2");
    tick(&mut game, 1);
    assert_eq!(read(&mut game, Side::Client, "math.round(_G.a.TimePosition*60)"), "9");
    assert_eq!(read(&mut game, Side::Client, "math.round(_G.a.WeightCurrent*10000)"), "3889");
}

#[test]
fn nonpredicted_free_platform_carries_the_predicted_box_through_replay() {
    let mut game = sa_game();
    run(&mut game, Side::Server, r#"
        local p = Instance.new("Part")
        p.Name, p.Size = "Platform", Vector3.new(80, 2, 80)
        p.Position, p.Parent = Vector3.new(60, 30, 0), workspace
        local lift = Instance.new("BodyForce", p)
        lift.Force = Vector3.new(0, workspace.Gravity * p.AssemblyMass, 0)
        p.AssemblyLinearVelocity = Vector3.new(10, 0, 0)
        local b = Instance.new("Part")
        b.Name, b.Size = "Box", Vector3.one * 2
        b.Position, b.Parent = Vector3.new(50, 32, 0), workspace
        local rotor = Instance.new("Part")
        rotor.Name, rotor.Position, rotor.Parent = "Rotor", Vector3.new(160, 100, 0), workspace
        rotor.AssemblyAngularVelocity = Vector3.yAxis
        Instance.new("NumberValue", workspace).Name = "Score"
    "#);
    tick(&mut game, 2);
    game.set_sa_latency_frames(3);
    run(&mut game, Side::Client, r#"
        local rs = game:GetService("RunService")
        rs:SetPredictionMode(workspace.Platform, Enum.PredictionMode.Off)
        rs:SetPredictionMode(workspace.Rotor, Enum.PredictionMode.Off)
        rs:SetPredictionMode(workspace.Box, Enum.PredictionMode.On)
        rs:SetPredictionMode(workspace.Score, Enum.PredictionMode.On)
        _G.frames = {}
        rs:BindToSimulation(function()
            if rs:IsResimulating() then
                table.insert(_G.frames, {
                    workspace.Platform.Position.X, workspace.Box.AssemblyLinearVelocity.X,
                    workspace.Rotor.AssemblyAngularVelocity.Y,
                })
            end
        end, Enum.StepFrequency.Hz60)
    "#);
    tick(&mut game, 24);
    let speed = |game: &mut Game, side| read(game, side, "workspace.Box.AssemblyLinearVelocity.X").parse::<f32>().unwrap();
    let server = speed(&mut game, Side::Server);
    assert!((server - 10.).abs() < 0.2, "server {server}");
    let client = speed(&mut game, Side::Client);
    assert!((client - server).abs() < 0.2, "client {client}, server {server}");
    run(&mut game, Side::Client, "_G.frames = {} workspace.Score.Value = 99");
    tick(&mut game, 4);
    assert_eq!(read(&mut game, Side::Client, "#_G.frames"), "3");
    let first = read(&mut game, Side::Client, "_G.frames[1][1]");
    let spin = read(&mut game, Side::Client, "_G.frames[1][3]");
    // The live mirror has slowed below the initial property value of 1.
    let omega = spin.parse::<f32>().unwrap();
    assert!(omega > 0. && omega < 1., "rotor spin {spin}");
    for i in 1..=3 {
        assert_eq!(read(&mut game, Side::Client, &format!("_G.frames[{i}][3]")), spin);
        // Replay advances the box only. The support keeps its replicated pose.
        assert_eq!(read(&mut game, Side::Client, &format!("_G.frames[{i}][1]")), first);
        let vx = read(&mut game, Side::Client, &format!("_G.frames[{i}][2]")).parse::<f32>().unwrap();
        assert!((vx - server).abs() < 0.2, "replayed frame {i}: {vx}");
    }
}

#[test]
fn predicted_boxes_ride_opposite_sides_of_a_welded_turntable() {
    let mut game = sa_game();
    run(&mut game, Side::Server, r#"
        local function part(name, size, x, y)
            local p = Instance.new("Part")
            p.Name, p.Size, p.Position = name, size, Vector3.new(x, y, 0)
            p.Parent = workspace
            return p
        end
        local a = part("LeftDeck", Vector3.new(20, 2, 20), 50, 30)
        local b = part("RightDeck", a.Size, 70, 30)
        local weld = Instance.new("WeldConstraint")
        weld.Part0, weld.Part1, weld.Parent = a, b, a
        local lift = Instance.new("BodyForce", a)
        lift.Force = Vector3.new(0, workspace.Gravity * a.AssemblyMass, 0)
        a.AssemblyAngularVelocity = Vector3.yAxis
        part("LeftBox", Vector3.one * 2, 50, 32)
        part("RightBox", Vector3.one * 2, 70, 32)
        Instance.new("NumberValue", workspace).Name = "Score"
    "#);
    tick(&mut game, 2);
    game.set_sa_latency_frames(3);
    run(&mut game, Side::Client, r#"
        local rs = game:GetService("RunService")
        for _, p in {workspace.LeftDeck, workspace.RightDeck} do
            rs:SetPredictionMode(p, Enum.PredictionMode.Off)
        end
        for _, p in {workspace.LeftBox, workspace.RightBox, workspace.Score} do
            rs:SetPredictionMode(p, Enum.PredictionMode.On)
        end
        _G.frames = {}
        rs:BindToSimulation(function()
            if rs:IsResimulating() then
                table.insert(_G.frames, {
                    workspace.LeftBox.AssemblyLinearVelocity.Z,
                    workspace.RightBox.AssemblyLinearVelocity.Z,
                })
            end
        end, Enum.StepFrequency.Hz60)
    "#);
    tick(&mut game, 24);
    for (part, sign) in [("LeftBox", 1.), ("RightBox", -1.)] {
        let expr = format!("workspace.{part}.AssemblyLinearVelocity.Z");
        let server = read(&mut game, Side::Server, &expr).parse::<f32>().unwrap();
        let client = read(&mut game, Side::Client, &expr).parse::<f32>().unwrap();
        assert!(server * sign > 8., "{part} server {server}");
        assert!((server - client).abs() < 0.2, "{part} server {server}, client {client}");
    }
    run(&mut game, Side::Client, "_G.frames = {} workspace.Score.Value = 99");
    tick(&mut game, 4);
    assert_eq!(read(&mut game, Side::Client, "#_G.frames"), "3");
    for i in 1..=3 {
        let mut speed = |j| read(&mut game, Side::Client, &format!("_G.frames[{i}][{j}]")).parse::<f32>().unwrap();
        let (left, right) = (speed(1), speed(2));
        assert!(left > 8. && right < -8. && (left + right).abs() < 0.2, "replay {i}: {left}, {right}");
    }
}

#[test]
fn fixed_conveyors_drive_predicted_contacts_during_live_and_replayed_steps() {
    let mut game = sa_game();
    run(&mut game, Side::Server, r#"
        local function box(name, x, y, z, size)
            local p = Instance.new("Part")
            p.Name, p.Anchored, p.Size = name, true, size
            p.CFrame, p.Parent = CFrame.new(x, y, z), workspace
            return p
        end
        for i, name in {"Belt", "Turn", "Still"} do
            box(name, 50, 30, (i-2)*34, Vector3.new(36, 2, 30))
            box(name.."Box", 40, 32, (i-2)*34, Vector3.one * 2)
        end
        Instance.new("NumberValue", workspace).Name = "Score"
    "#);
    tick(&mut game, 2);
    game.set_sa_latency_frames(3);
    run(&mut game, Side::Server, r#"
        workspace.Belt.AssemblyLinearVelocity = Vector3.new(10, 0, 0)
        workspace.Turn.AssemblyAngularVelocity = Vector3.new(0, 1, 0)
        for _, p in {workspace.BeltBox, workspace.TurnBox, workspace.StillBox} do
            p.Anchored = false
            p.AssemblyLinearVelocity = Vector3.new(0, -0.01, 0)
        end
    "#);
    tick(&mut game, 1);
    run(&mut game, Side::Client, r#"
        local rs = game:GetService("RunService")
        local a, b, c = workspace.BeltBox, workspace.TurnBox, workspace.StillBox
        for _, p in {workspace.Belt, workspace.Turn, workspace.Still} do
            rs:SetPredictionMode(p, Enum.PredictionMode.Off)
        end
        for _, p in {a, b, c, workspace.Score} do
            rs:SetPredictionMode(p, Enum.PredictionMode.On)
        end
        _G.replayed = {}
        rs:BindToSimulation(function()
            if rs:IsResimulating() then
                table.insert(_G.replayed, {a.AssemblyLinearVelocity.X, b.AssemblyLinearVelocity.Z, c.AssemblyLinearVelocity.X})
            end
        end, Enum.StepFrequency.Hz60)
    "#);
    let speed = |game: &mut Game, side, expr: &str| read(game, side, expr).parse::<f32>().unwrap();
    tick(&mut game, 6);
    for side in [Side::Server, Side::Client] {
        assert!(speed(&mut game, side, "workspace.BeltBox.AssemblyLinearVelocity.X") > 4.);
        assert!(speed(&mut game, side, "workspace.TurnBox.AssemblyLinearVelocity.Z") > 4.);
    }
    tick(&mut game, 12);
    run(&mut game, Side::Client, "_G.replayed = {} workspace.Score.Value = 99");
    tick(&mut game, 4);
    assert!(speed(&mut game, Side::Client, "#_G.replayed") >= 3.);
    for i in 1..=3 {
        let mut replay = |j| speed(&mut game, Side::Client, &format!("_G.replayed[{i}][{j}]"));
        assert!((replay(1) - 10.).abs() < 0.1);
        assert!(replay(2) > 8.);
        assert!(replay(3).abs() < 0.01);
    }
    run(&mut game, Side::Server, r#"
        workspace.Belt.AssemblyLinearVelocity = Vector3.zero
        workspace.Turn.AssemblyAngularVelocity = Vector3.zero
    "#);
    tick(&mut game, 16);
    for side in [Side::Server, Side::Client] {
        assert!(speed(&mut game, side, "workspace.BeltBox.AssemblyLinearVelocity.X").abs() < 0.1);
        assert!(speed(&mut game, side, "workspace.TurnBox.AssemblyLinearVelocity.Z").abs() < 0.1);
    }
}

#[test]
fn delayed_correction_resteps_bodies_and_humanoids_without_advancing_server() {
    let mut game = sa_game();
    run(&mut game, Side::Server, r#"
        local p = Instance.new("Part")
        p.Name = "Ball"
        p.CFrame = CFrame.new(50, 100, 0)
        p.Parent = workspace
        p.AssemblyLinearVelocity = Vector3.new(12, 0, 0)
        local n = Instance.new("NumberValue")
        n.Name = "Score"
        n.Value = 10
        n.Parent = workspace
    "#);
    tick(&mut game, 3);
    let start = game.play.as_ref().unwrap().fixed.as_ref().unwrap().frame();
    game.set_sa_latency_frames(3);
    run(&mut game, Side::Client, &format!(r#"
        local rs = game:GetService("RunService")
        local p, n = workspace.Ball, workspace.Score
        local ch = game.Players.LocalPlayer.Character
        local h, root = ch.Humanoid, ch.HumanoidRootPart
        rs:SetPredictionMode(p, Enum.PredictionMode.On)
        rs:SetPredictionMode(n, Enum.PredictionMode.On)
        _G.frames = {{}}
        _G.heartbeats, _G.post = 0, 0
        rs.Heartbeat:Connect(function() _G.heartbeats += 1 end)
        rs.PostSimulation:Connect(function() _G.post += 1 end)
        rs:BindToAnimation(function()
            if rs:IsResimulating() and math.round(time()*60) == {start}+1 then
                h:ChangeState(Enum.HumanoidStateType.Physics)
            end
        end, Enum.StepFrequency.Hz60)
        rs:BindToSimulation(function()
            local f = math.round(time()*60)
            if f == {start} then n.Value = 99 end
            if rs:IsResimulating() then
                table.insert(_G.frames, {{ p.Position, p.AssemblyLinearVelocity, root.Position, h:GetState().Name, n.Value }})
                if f == {start}+1 then
                    p.AssemblyLinearVelocity = Vector3.new(30, 0, 0)
                    root.AssemblyLinearVelocity = Vector3.new(0, 50, 0)
                end
            end
        end, Enum.StepFrequency.Hz60)
    "#));
    tick(&mut game, 1);
    let number = |game: &mut Game, side: Side, expr: &str| -> f32 {
        let s = read(game, side, expr);
        s.parse().unwrap_or_else(|_| panic!("{expr} returned {s}"))
    };
    let first_x = number(&mut game, Side::Server, "workspace.Ball.Position.X");
    let first_y = number(&mut game, Side::Server, "workspace.Ball.Position.Y");
    let root_y = "game.Players:GetPlayers()[1].Character.HumanoidRootPart.Position.Y";
    let server_y = number(&mut game, Side::Server, root_y);
    tick(&mut game, 3);
    assert_eq!(read(&mut game, Side::Client, "#_G.frames"), "3");
    assert_eq!(read(&mut game, Side::Client, "_G.heartbeats .. '|' .. _G.post"), "4|4");
    assert_eq!(read(&mut game, Side::Client, "_G.frames[1][5]"), "10");
    let near = |actual: f32, expected: f32| {
        assert!((actual - expected).abs() < 0.025, "got {actual}, expected {expected}");
    };
    near(number(&mut game, Side::Client, "_G.frames[1][1].X"), first_x);
    near(number(&mut game, Side::Client, "_G.frames[1][1].Y"), first_y);
    near(number(&mut game, Side::Client, "_G.frames[2][1].X"), first_x + 0.5);
    near(number(&mut game, Side::Client, "_G.frames[3][2].Y"), -196.2 / 30.0);
    near(number(&mut game, Side::Client, "workspace.Ball.Position.X"), first_x + 1.5);
    near(number(&mut game, Side::Server, "workspace.Ball.Position.X"), first_x + 0.6);
    assert_eq!(read(&mut game, Side::Client, "_G.frames[1][4]"), "Physics");
    assert_eq!(read(&mut game, Side::Client, "game.Players.LocalPlayer.Character.Humanoid:GetState().Name"), "Physics");
    assert!(number(&mut game, Side::Client, "_G.frames[3][3].Y") > server_y + 1.0);
    assert!(number(&mut game, Side::Client, root_y) > server_y + 2.0);
    near(number(&mut game, Side::Server, root_y), server_y);
}

#[test]
fn delayed_catch_up_compares_each_fixed_frame_and_skips_idle_displays() {
    let mut game = sa_game();
    run(&mut game, Side::Server, r#"
        local p = Instance.new("Part")
        p.Name = "Fast"
        p.CFrame = CFrame.new(30, 100, 0)
        p.Parent = workspace
        p.AssemblyLinearVelocity = Vector3.new(30, 0, 0)
    "#);
    tick(&mut game, 2);
    game.set_sa_latency_frames(2);
    run(&mut game, Side::Client, r#"
        local rs, p = game:GetService("RunService"), workspace.Fast
        rs:SetPredictionMode(p, Enum.PredictionMode.On)
        _G.replayed, _G.rollbacks = 0, 0
        rs.Rollback:Connect(function() _G.rollbacks += 1 end)
        rs:BindToSimulation(function()
            if rs:IsResimulating() then
                _G.replayed += 1
            elseif _G.teleport then
                p.CFrame += Vector3.new(10,0,0)
                _G.teleport = false
            end
        end, Enum.StepFrequency.Hz60)
    "#);
    let ctx = egui::Context::default();
    for _ in 0..2 {
        game.play_tick(&ctx, 4.0 / 60.0, &mut (), true, false);
    }
    assert_eq!(read(&mut game, Side::Client, "_G.rollbacks"), "0");
    run(&mut game, Side::Client, "_G.teleport = true");
    game.play_tick(&ctx, 4.0 / 60.0, &mut (), true, false);
    assert_eq!(read(&mut game, Side::Client, "_G.rollbacks"), "1");
    assert_eq!(read(&mut game, Side::Client, "_G.replayed"), "2");
    let pos = "workspace.Fast.Position.X";
    let x: f64 = read(&mut game, Side::Server, pos).parse().unwrap();
    let predicted: f64 = read(&mut game, Side::Client, pos).parse().unwrap();
    assert!((predicted - x).abs() < 0.001, "{predicted} vs {x}");
    game.play_tick(&ctx, 0.0, &mut (), true, false);
    assert_eq!(read(&mut game, Side::Client, "_G.rollbacks"), "1");
    assert_eq!(read(&mut game, Side::Client, pos).parse::<f64>().unwrap(), predicted);
}

#[test]
fn replay_reads_recorded_input_without_firing_live_edges_again() {
    let mut game = sa_game();
    run(&mut game, Side::Server, r#"
        local player = game.Players:GetPlayers()[1]
        local ctx = Instance.new("InputContext")
        ctx.Name = "Probe"
        local action = Instance.new("InputAction")
        action.Name = "Press"
        action.Type = Enum.InputActionType.Bool
        action.Parent = ctx
        ctx.Parent = player
        local ctrl = Instance.new("ControlState")
        ctrl.Name = "ReplayInput"
        ctrl.Owner = player
        ctrl:AddIntField("Seq", 0)
        ctrl.Parent = workspace
        local score = Instance.new("NumberValue")
        score.Name = "Score"
        score.Value = 10
        score.Parent = workspace
    "#);
    tick(&mut game, 3);
    game.set_sa_latency_frames(3);
    run(&mut game, Side::Client, r#"
        local rs = game:GetService("RunService")
        local a, c = game.Players.LocalPlayer.Probe.Press, workspace.ReplayInput
        _G.edges, _G.changes, _G.log = 0, 0, ""
        a.StateChanged:Connect(function() _G.edges += 1 end)
        c.OnStateChanged:Connect(function() _G.changes += 1 end)
        rs:SetPredictionMode(workspace.Score, Enum.PredictionMode.On)
        local first = true
        rs:BindToSimulation(function()
            if first then
                workspace.Score.Value = 99
                first = false
            end
            if rs:IsResimulating() then
                local prev = c:GetState(Enum.StateReferenceFrame.PreviousState).Seq
                _G.log ..= tostring(a:GetState()) .. ":" .. c:GetState().Seq .. "/" .. prev .. ";"
            end
        end, Enum.StepFrequency.Hz60)
    "#);
    tick(&mut game, 1);
    for (index, down) in [false, true, false].into_iter().enumerate() {
        run(&mut game, Side::Client, &format!(
            "game.Players.LocalPlayer.Probe.Press:Fire({down}) workspace.ReplayInput:SetField('Seq', {})", index + 1
        ));
        tick(&mut game, 1);
    }
    assert_eq!(read(&mut game, Side::Client, "_G.log"), "false:1/0;true:2/1;false:3/2;");
    assert_eq!(read(&mut game, Side::Client, "_G.edges"), "2");
    assert_eq!(read(&mut game, Side::Client, "_G.changes"), "3");
    assert_eq!(read(&mut game, Side::Client, "workspace.ReplayInput:GetState().Seq"), "3");
}

#[test]
fn explicitly_predicted_limbs_never_teleport_the_body_on_rewind() {
    let mut game = sa_game();
    run(&mut game, Side::Server, r#"
        game.Players:GetPlayers()[1].Character.Head:SetAttribute("Score", 10)
    "#);
    tick(&mut game, 3);
    game.set_sa_latency_frames(2);
    run(&mut game, Side::Client, r#"
        local rs = game:GetService("RunService")
        local ch = game.Players.LocalPlayer.Character
        for _, limb in ch:GetChildren() do
            if limb:IsA("BasePart") and limb ~= ch.HumanoidRootPart then
                rs:SetPredictionMode(limb, Enum.PredictionMode.On)
            end
        end
        local first = true
        rs:BindToSimulation(function()
            if first then
                ch.Head:SetAttribute("Score", 99)
                first = false
            end
            if rs:IsResimulating() and not _G.root then
                _G.root = ch.HumanoidRootPart.Position
                _G.head = ch.Head.Position
                _G.score = ch.Head:GetAttribute("Score")
            end
        end, Enum.StepFrequency.Hz60)
    "#);
    tick(&mut game, 1);
    let root = "game.Players:GetPlayers()[1].Character.HumanoidRootPart.Position";
    let position = read(&mut game, Side::Server, root);
    tick(&mut game, 2);
    assert_eq!(read(&mut game, Side::Client, "_G.score"), "10");
    let delta = read(&mut game, Side::Client, &format!("(_G.root - Vector3.new({position})).Magnitude"));
    assert!(delta.parse::<f32>().unwrap() < 0.001, "displaced root by {delta}");
    assert_eq!(read(&mut game, Side::Client, "_G.head.Y > _G.root.Y + 0.5"), "true");
}

#[test]
fn rollback_replay_tracks_scripted_moving_platform_without_drift() {
    let mut game = sa_game();
    run(&mut game, Side::Server, r#"
        local p = Instance.new("Part")
        p.Name, p.Anchored, p.Size = "Platform", true, Vector3.new(16, 2, 16)
        p.CFrame, p.Parent = CFrame.new(50, 20, 0), workspace
        p.AssemblyLinearVelocity = Vector3.new(10, 6, 0)
        local b = Instance.new("Part")
        b.Name, b.Anchored, b.Size = "Box", false, Vector3.one * 2
        b.CFrame, b.Parent = CFrame.new(50, 22, 0), workspace
        b.AssemblyLinearVelocity = Vector3.new(10, 6, 0)
        local s = Instance.new("NumberValue", workspace)
        s.Name, s.Value = "Score", 10
    "#);
    tick(&mut game, 2);
    game.set_sa_latency_frames(3);
    run(&mut game, Side::Server, r#"
        local rs = game:GetService("RunService")
        local p = workspace.Platform
        rs:BindToSimulation(function()
            p.CFrame += Vector3.new(10 / 60, 6 / 60, 0)
            p.AssemblyLinearVelocity = Vector3.new(10, 6, 0)
        end, Enum.StepFrequency.Hz60)
    "#);
    run(&mut game, Side::Client, r#"
        local rs = game:GetService("RunService")
        rs:SetPredictionMode(workspace.Platform, Enum.PredictionMode.Off)
        rs:SetPredictionMode(workspace.Box, Enum.PredictionMode.On)
        rs:SetPredictionMode(workspace.Score, Enum.PredictionMode.On)
        _G.rollbacks, _G.live = 0, 0
        rs.Rollback:Connect(function() _G.rollbacks += 1 end)
        rs:BindToSimulation(function()
            if rs:IsResimulating() then return end
            _G.live += 1
            if _G.live >= 10 and _G.live % 4 == 0 then
                workspace.Score.Value = 99
            end
        end, Enum.StepFrequency.Hz60)
    "#);
    tick(&mut game, 36);
    let rollbacks: u32 = read(&mut game, Side::Client, "_G.rollbacks").parse().unwrap();
    assert!(rollbacks >= 5, "expected repeated forced rollbacks, got {rollbacks}");
    let num = |game: &mut Game, side, expr: &str| read(game, side, expr).parse::<f32>().unwrap();
    let sx = num(&mut game, Side::Server, "workspace.Box.Position.X");
    let sy = num(&mut game, Side::Server, "workspace.Box.Position.Y");
    let cx = num(&mut game, Side::Client, "workspace.Box.Position.X");
    let cy = num(&mut game, Side::Client, "workspace.Box.Position.Y");
    let py = num(&mut game, Side::Server, "workspace.Platform.Position.Y");
    assert!(
        (cx - sx).abs() < 0.35 && (cy - sy).abs() < 0.25,
        "moving platform drift after {rollbacks} rollbacks: client=({cx:.3}, {cy:.3}) vs server=({sx:.3}, {sy:.3}), platform_y={py:.3}"
    );
    assert!(
        (cy - (py + 2.0)).abs() < 0.3,
        "box detached from climbing platform: client_y={cy:.3}, platform_top+1={:.3}",
        py + 2.0
    );
}

#[test]
fn rollback_replay_collides_with_historical_unpredicted_gate_pose() {
    let mut game = sa_game();
    run(&mut game, Side::Server, r#"
        local floor = Instance.new("Part")
        floor.Name, floor.Anchored, floor.Size = "Floor", true, Vector3.new(80, 2, 20)
        floor.CFrame, floor.Parent = CFrame.new(50, 20, 0), workspace
        local gate = Instance.new("Part")
        gate.Name, gate.Anchored, gate.Size = "Gate", true, Vector3.new(2, 10, 10)
        gate.CFrame, gate.Parent = CFrame.new(55, 26, 0), workspace
        local ball = Instance.new("Part")
        ball.Name, ball.Anchored, ball.Size = "Ball", false, Vector3.one * 2
        ball.CFrame, ball.Parent = CFrame.new(52.0, 22, 0), workspace
        local s = Instance.new("NumberValue", workspace)
        s.Name, s.Value = "Score", 10
    "#);
    tick(&mut game, 2);
    game.set_sa_latency_frames(3);
    let trigger = game.play.as_ref().unwrap().fixed.as_ref().unwrap().frame() + 2;
    run(&mut game, Side::Server, &format!(r#"
        local rs = game:GetService("RunService")
        rs:BindToSimulation(function()
            local f = math.round(time() * 60)
            if f == {trigger} + 1 then
                workspace.Ball.AssemblyLinearVelocity = Vector3.new(90, 0, 0)
            elseif f == {trigger} + 2 then
                workspace.Gate.CFrame = CFrame.new(55, 50, 0)
            end
        end, Enum.StepFrequency.Hz60)
    "#));
    run(&mut game, Side::Client, &format!(r#"
        local rs = game:GetService("RunService")
        rs:SetPredictionMode(workspace.Floor, Enum.PredictionMode.Off)
        rs:SetPredictionMode(workspace.Gate, Enum.PredictionMode.Off)
        rs:SetPredictionMode(workspace.Ball, Enum.PredictionMode.On)
        rs:SetPredictionMode(workspace.Score, Enum.PredictionMode.On)
        _G.rollbacks, _G.replayed = 0, 0
        rs.Rollback:Connect(function() _G.rollbacks += 1 end)
        rs:BindToSimulation(function()
            local f = math.round(time() * 60)
            if rs:IsResimulating() then
                _G.replayed += 1
            elseif f == {trigger} then
                workspace.Score.Value = 99
            end
            if f == {trigger} + 1 then
                workspace.Ball.AssemblyLinearVelocity = Vector3.new(90, 0, 0)
            end
        end, Enum.StepFrequency.Hz60)
    "#));
    // Advance to trigger + 3 so the rollback replays trigger+1..=trigger+3 after
    // Gate has already replicated as OPEN at Y = 50.
    tick(&mut game, 6);
    assert_eq!(read(&mut game, Side::Client, "_G.rollbacks"), "1");
    assert_eq!(read(&mut game, Side::Client, "_G.replayed"), "3");
    let srv_x: f32 = read(&mut game, Side::Server, "workspace.Ball.Position.X").parse().unwrap();
    let cli_x: f32 = read(&mut game, Side::Client, "workspace.Ball.Position.X").parse().unwrap();
    // Gate was CLOSED at X=55 (left face X=54) on trigger+1, so Ball must have been
    // stopped before X=54 on both server and replayed client.
    assert!(srv_x < 53.6, "server ball should be stopped by closed gate: {srv_x}");
    assert!(cli_x < 53.6, "replayed client ball passed through historical closed gate: {cli_x}");

    // Verify Gate's current OPEN pose (Y=50) was restored after replay: launching the
    // ball again must now pass cleanly past X=55.
    run(&mut game, Side::Server, "workspace.Ball.AssemblyLinearVelocity = Vector3.new(90, 0, 0)");
    run(&mut game, Side::Client, "workspace.Ball.AssemblyLinearVelocity = Vector3.new(90, 0, 0)");
    tick(&mut game, 6);
    let cli_after: f32 = read(&mut game, Side::Client, "workspace.Ball.Position.X").parse().unwrap();
    assert!(cli_after > 55.5, "gate should be restored to open pose after replay: {cli_after}");
}

#[test]
fn local_character_hrp_is_auto_predicted_on_character_added_and_respawn() {
    let mut game = Game::new(None);
    rustudio_core::authority::set_server(&mut game.doc);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_joined();

    // Connect BEFORE initial character spawn so CharacterAdded fires immediately
    // on replicate (before the next fixed-step copy_inputs).
    run(
        &mut game,
        Side::Client,
        r#"
            local Players = game:GetService("Players")
            local RunService = game:GetService("RunService")
            local player = Players.LocalPlayer
            _G.spawn_results = {}
            local function check(char)
                local hrp = char:WaitForChild("HumanoidRootPart")
                local init = RunService:GetPredictionStatus(hrp).Name
                RunService:SetPredictionMode(hrp, Enum.PredictionMode.Off)
                local off = RunService:GetPredictionStatus(hrp).Name
                RunService:SetPredictionMode(hrp, Enum.PredictionMode.On)
                local on = RunService:GetPredictionStatus(hrp).Name
                table.insert(_G.spawn_results, init .. "|" .. off .. "|" .. on)
            end
            player.CharacterAdded:Connect(check)
            if player.Character then
                check(player.Character)
            end
        "#,
    );

    // Advance past initial_spawn_frames (6) so the initial character spawns.
    tick(&mut game, 12);
    assert_eq!(
        read(&mut game, Side::Client, "#_G.spawn_results .. ':' .. (_G.spawn_results[1] or '')"),
        "1:Predicted|None|Predicted",
        "initial CharacterAdded must see HumanoidRootPart auto-Predicted immediately"
    );

    // Respawn on the server: the new character's HumanoidRootPart must also be
    // auto-Predicted immediately on CharacterAdded.
    run(&mut game, Side::Server, "game.Players:GetPlayers()[1]:LoadCharacter()");
    tick(&mut game, 4);
    assert_eq!(
        read(&mut game, Side::Client, "#_G.spawn_results .. ':' .. (_G.spawn_results[2] or '')"),
        "2:Predicted|None|Predicted",
        "respawned CharacterAdded must see new HumanoidRootPart auto-Predicted immediately"
    );
}

#[test]
fn zero_latency_local_play_misprediction_replays_with_is_resimulating() {
    let mut game = sa_game();
    // 0-latency local Play Solo (default sa_latency_frames == 0).
    assert_eq!(game.play.as_ref().unwrap().sa_latency_frames, 0);

    run(
        &mut game,
        Side::Server,
        r#"
            local s = Instance.new("NumberValue")
            s.Name = "Score"
            s.Value = 42
            s.Parent = workspace
        "#,
    );
    tick(&mut game, 3);

    run(
        &mut game,
        Side::Client,
        r#"
            local rs = game:GetService("RunService")
            local Score = workspace.Score
            rs:SetPredictionMode(Score, Enum.PredictionMode.On)
            _G.rbCount = 0
            _G.rbIsResim = false
            _G.sawResimInSim = false
            _G.valAfterWrite = -1
            rs.Rollback:Connect(function()
                _G.rbCount += 1
                if rs:IsResimulating() then _G.rbIsResim = true end
            end)
            local wrote = false
            rs:BindToSimulation(function()
                if rs:IsResimulating() then
                    _G.sawResimInSim = true
                end
                if not wrote then
                    Score.Value = 999
                    _G.valAfterWrite = Score.Value
                    wrote = true
                end
            end, Enum.StepFrequency.Hz60)
        "#,
    );
    tick(&mut game, 4);

    assert_eq!(
        read(
            &mut game,
            Side::Client,
            "tostring(_G.valAfterWrite) .. ' ' .. tostring(workspace.Score.Value) .. ' ' .. tostring(_G.rbCount > 0) .. ' ' .. tostring(_G.sawResimInSim) .. ' ' .. tostring(_G.rbIsResim) .. ' ' .. tostring(game:GetService('RunService'):IsResimulating())"
        ),
        "999 42 true true false false",
        "0-latency Play Solo misprediction must match Studio C_MISPRED_RESULT (999 42 true true false) and restore IsResimulating() to false"
    );
}
