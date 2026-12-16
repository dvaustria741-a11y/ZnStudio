//! Play with Workspace.AuthorityMode Server: the player's inputs, camera
//! and ControlState reach the server, which moves the character
//! (input_stream.rs, play_fixed_sim.rs), and the prediction calls
//! (prediction.rs).

use crate::game::Game;
use rustudio_engine::runtime::security::GAME;
use rustudio_engine::runtime::Side;

/// A Server Authority Play stepping on the calling thread, joined, its
/// character spawned (ticks with the window focused: the game hears keys).
fn playing() -> (Game, egui::Context) {
    let mut game = Game::new(None);
    rustudio_core::authority::set_server(&mut game.doc);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_joined();
    let ctx = egui::Context::default();
    tick(&mut game, &ctx, 90);
    (game, ctx)
}

fn tick(game: &mut Game, ctx: &egui::Context, n: usize) {
    for _ in 0..n {
        ctx.begin_pass(egui::RawInput { focused: true, ..Default::default() });
        game.play_tick(ctx, 1.0 / 60.0, &mut (), true, false);
        let mut out = ctx.end_pass();
        out.textures_delta.clear();
    }
}

fn key(game: &mut Game, key: egui::Key, down: bool) {
    game.phys.ingest(&egui::RawInput {
        events: vec![egui::Event::Key { key, physical_key: Some(key), pressed: down, repeat: false, modifiers: Default::default() }],
        ..Default::default()
    });
}

fn run(game: &mut Game, side: Side, code: &str) {
    assert_eq!(game.run_luau_as(side, code, GAME), None, "{side:?}: {code}");
}

/// A Luau expression's value on one side, as text.
fn read(game: &mut Game, side: Side, expr: &str) -> String {
    let e = game.run_luau_as(side, &format!("error('V[' .. tostring({expr}) .. ']', 0)"), GAME).unwrap_or_default();
    let start = e.find("V[").map(|i| i + 2).unwrap_or(0);
    let end = e.rfind(']').unwrap_or(e.len());
    e[start..end].to_string()
}

fn num(game: &mut Game, side: Side, expr: &str) -> f64 {
    let v = read(game, side, expr);
    v.parse().unwrap_or_else(|_| panic!("{side:?} {expr} = {v}"))
}

/// Roblox's PlayerModule comes from the Studio install.
fn studio() -> bool {
    rustudio_core::default_scripts::studio_dir().is_some()
}

const ROOT_X: &str = "game.Players:GetPlayers()[1].Character.HumanoidRootPart.Position.X";
const ROOT_Z: &str = "game.Players:GetPlayers()[1].Character.HumanoidRootPart.Position.Z";

fn root_xz(game: &mut Game) -> (f64, f64) {
    (num(game, Side::Server, ROOT_X), num(game, Side::Server, ROOT_Z))
}

fn moved(a: (f64, f64), b: (f64, f64)) -> f64 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

// ------------------------------------------------------------------ inputs

/// Roblox's docs: input actions under a Player replicate to the server.
/// The client's state of an action under its Player is the server copy's
/// a frame later, and the server's Pressed fires once.
#[test]
fn server_reads_the_players_input_action() {
    let (mut game, ctx) = playing();
    run(&mut game, Side::Server, r#"
        local plr = game.Players:GetPlayers()[1]
        local ctx = Instance.new("InputContext") ctx.Name = "Probe"
        local a = Instance.new("InputAction") a.Name = "Use" a.Type = Enum.InputActionType.Bool a.Parent = ctx
        ctx.Parent = plr
        _G.pressed = 0
        a.Pressed:Connect(function() _G.pressed += 1 end)
    "#);
    tick(&mut game, &ctx, 3);
    run(&mut game, Side::Client, "game.Players.LocalPlayer.Probe.Use:Fire(true)");
    tick(&mut game, &ctx, 2);
    let get = "game.Players:GetPlayers()[1].Probe.Use:GetState()";
    assert_eq!(read(&mut game, Side::Server, get), "true");
    assert_eq!(read(&mut game, Side::Server, "_G.pressed"), "1");
    run(&mut game, Side::Client, "game.Players.LocalPlayer.Probe.Use:Fire(false)");
    tick(&mut game, &ctx, 2);
    assert_eq!(read(&mut game, Side::Server, get), "false");
}

/// Only actions under the Player cross.
#[test]
fn actions_outside_the_player_stay_local() {
    let (mut game, ctx) = playing();
    run(&mut game, Side::Server, r#"
        local ctx = Instance.new("InputContext") ctx.Name = "Probe"
        local a = Instance.new("InputAction") a.Name = "Use" a.Type = Enum.InputActionType.Bool a.Parent = ctx
        ctx.Parent = game.ReplicatedStorage
    "#);
    tick(&mut game, &ctx, 3);
    run(&mut game, Side::Client, "game.ReplicatedStorage.Probe.Use:Fire(true)");
    tick(&mut game, &ctx, 3);
    assert_eq!(read(&mut game, Side::Client, "game.ReplicatedStorage.Probe.Use:GetState()"), "true");
    assert_eq!(read(&mut game, Side::Server, "game.ReplicatedStorage.Probe.Use:GetState()"), "false");
}

/// Holding W, the server's copy of the character's ControlState carries the
/// client's Move (Roblox's PlayerModule writes it on the client).
#[test]
fn server_reads_the_owners_control_state() {
    if !studio() {
        return;
    }
    let (mut game, ctx) = playing();
    key(&mut game, egui::Key::W, true);
    tick(&mut game, &ctx, 10);
    let mv = num(
        &mut game,
        Side::Server,
        "game.Players:GetPlayers()[1].Character:FindFirstChildWhichIsA('ControlState'):GetState().Move.Magnitude",
    );
    assert!(mv > 0.9, "Move {mv}");
}

/// Review Focus 5: a new character gets a new ControlState and the inputs
/// follow it.
#[test]
fn inputs_follow_a_new_character() {
    if !studio() {
        return;
    }
    let (mut game, ctx) = playing();
    run(&mut game, Side::Server, r#"
        _G.old = game.Players:GetPlayers()[1].Character
        _G.old.Humanoid.Health = 0
    "#);
    // (Players.RespawnTime's default 5 s, then the new character lands.)
    tick(&mut game, &ctx, 60 * 7);
    assert_eq!(read(&mut game, Side::Server, "game.Players:GetPlayers()[1].Character ~= _G.old"), "true");
    let p0 = root_xz(&mut game);
    key(&mut game, egui::Key::W, true);
    tick(&mut game, &ctx, 30);
    let cs = "game.Players:GetPlayers()[1].Character:FindFirstChildWhichIsA('ControlState'):GetState().Move.Magnitude";
    assert!(num(&mut game, Side::Server, cs) > 0.9);
    assert!(moved(p0, root_xz(&mut game)) > 3.0);
}

// ------------------------------------------------------------------ camera

#[test]
fn camera_state_on_the_server_is_the_clients_camera() {
    let (mut game, ctx) = playing();
    run(&mut game, Side::Client, r#"
        local cam = workspace.CurrentCamera
        cam.CameraType = Enum.CameraType.Scriptable
        cam.CFrame = CFrame.lookAt(Vector3.new(3, 20, 7), Vector3.new(0, 0, -50))
    "#);
    tick(&mut game, &ctx, 2);
    run(&mut game, Side::Client, r#"
        local cam = workspace.CurrentCamera
        cam.CFrame = CFrame.lookAt(Vector3.new(3, 20, 7), Vector3.new(0, 0, -50))
        _G.want = cam.CFrame
        local s = game.Players.LocalPlayer:GetCameraState()
        assert(s.CFrame == cam.CFrame and s.FieldOfView == cam.FieldOfView and s.ViewportSize == cam.ViewportSize)
    "#);
    tick(&mut game, &ctx, 2);
    let server = r#"(function()
        local s = game.Players:GetPlayers()[1]:GetCameraState()
        local want = CFrame.lookAt(Vector3.new(3, 20, 7), Vector3.new(0, 0, -50))
        local d = (s.CFrame.Position - want.Position).Magnitude + (s.CFrame.LookVector - want.LookVector).Magnitude
        return d < 1e-3 and s.FieldOfView == 70 and s.ViewportSize.X > 1
    end)()"#;
    assert_eq!(read(&mut game, Side::Server, server), "true");
}

/// Without Server Authority, the error Studio gives.
#[test]
fn camera_state_needs_server_authority() {
    let mut game = Game::new(None);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_joined();
    let ctx = egui::Context::default();
    tick(&mut game, &ctx, 10);
    let e = game.run_luau_as(Side::Server, "game.Players:GetPlayers()[1]:GetCameraState()", GAME).unwrap_or_default();
    assert!(e.contains("GetCameraState requires Server Authority to be enabled"), "{e}");
}

// ------------------------------------------------------------------ the character

/// The server's Humanoid moves the character: with the client's own
/// MoveDirection zeroed every simulation frame (a client BindToAnimation at
/// priority 5000, after the PlayerModule's own client callback),
/// the character still walks from the ControlState the server reads.
#[test]
fn server_humanoid_drives_the_character() {
    if !studio() {
        return;
    }
    let (mut game, ctx) = playing();
    run(&mut game, Side::Client, r#"
        local hum = game.Players.LocalPlayer.Character:FindFirstChildOfClass("Humanoid")
        _G.zeroed = 0
        game:GetService("RunService"):BindToAnimation(function()
            hum:Move(Vector3.zero)
            if hum.MoveDirection.Magnitude == 0 then _G.zeroed += 1 end
        end, Enum.StepFrequency.Hz60, 5000)
    "#);
    let p0 = root_xz(&mut game);
    key(&mut game, egui::Key::W, true);
    tick(&mut game, &ctx, 30);
    let d = moved(p0, root_xz(&mut game));
    assert!(d > 3.0, "moved {d}");
    assert!(num(&mut game, Side::Client, "_G.zeroed") >= 25.0);
}

/// A LocalScript's WalkSpeed doesn't change the speed (the server's
/// Humanoid counts).
#[test]
fn a_local_walkspeed_change_does_not_move_faster() {
    if !studio() {
        return;
    }
    let (mut game, ctx) = playing();
    run(&mut game, Side::Client, "game.Players.LocalPlayer.Character.Humanoid.WalkSpeed = 50");
    key(&mut game, egui::Key::W, true);
    tick(&mut game, &ctx, 20);
    let p0 = root_xz(&mut game);
    tick(&mut game, &ctx, 60);
    let speed = moved(p0, root_xz(&mut game));
    assert!((speed - 16.0).abs() <= 1.6, "{speed} studs/s");
}

/// Each side's server-authority Animate plays its own tracks;
/// the server's aren't mirrored onto the client's predicted Animator too
/// (Studio 0.749: the same tracks on each side). Only tracks
/// still heading somewhere count: one fading out to 0 lingers for a frame or
/// two more on whichever side loaded its clips later (clips load on a
/// background thread, at wall-clock time, outside RUSTUDIO_DETERMINISTIC).
#[test]
fn the_character_has_one_set_of_tracks() {
    if !studio() {
        return;
    }
    let (mut game, ctx) = playing();
    key(&mut game, egui::Key::W, true);
    tick(&mut game, &ctx, 120);
    let ids = r#"(function()
        local plr = game.Players.LocalPlayer or game.Players:GetPlayers()[1]
        local an = plr.Character.Humanoid:FindFirstChildOfClass("Animator")
        local seen, n, dup = {}, 0, false
        for _, t in an:GetPlayingAnimationTracks() do
            if t.WeightTarget <= 0 then continue end
            local id = t.Animation and t.Animation.AnimationId:match("%d+$") or "?"
            if seen[id] then dup = true end
            seen[id] = true
            n += 1
        end
        return n .. (if dup then " dup" else "")
    end)()"#;
    let (s, c) = (read(&mut game, Side::Server, ids), read(&mut game, Side::Client, ids));
    assert_eq!(s, c);
    assert!(!c.contains("dup") && c != "0", "{c}");
}

// ------------------------------------------------------------------ prediction

/// Studio 0.749: per instance; the server is
/// authoritative.
#[test]
fn prediction_status_is_per_instance() {
    let (mut game, ctx) = playing();
    run(&mut game, Side::Server, r#"
        local m = Instance.new("Model") m.Name = "Pair"
        local a = Instance.new("Part") a.Name = "A" a.Size = Vector3.new(2, 2, 2) a.Position = Vector3.new(6, 1, 0) a.Parent = m
        local b = Instance.new("Part") b.Name = "B" b.Size = Vector3.new(4, 2, 2) b.Position = Vector3.new(6, 3, 0) b.Parent = m
        local w = Instance.new("WeldConstraint") w.Part0 = a w.Part1 = b w.Parent = a
        m.Parent = workspace
        local s = Instance.new("Part") s.Name = "Fixed" s.Anchored = true s.Position = Vector3.new(-6, 1, 0) s.Parent = workspace
    "#);
    tick(&mut game, &ctx, 240);
    let status = |game: &mut Game, side: Side, x: &str| read(game, side, &format!("game:GetService('RunService'):GetPredictionStatus({x}).Name"));
    let ch = "game.Players:GetPlayers()[1].Character";
    for x in [format!("{ch}.HumanoidRootPart"), "workspace.Fixed".into(), "workspace.Pair.A".into()] {
        assert_eq!(status(&mut game, Side::Server, &x), "Authoritative", "{x}");
    }
    let lch = "game.Players.LocalPlayer.Character";
    for (x, want) in [
        (format!("{lch}.HumanoidRootPart"), "Predicted"),
        (format!("{lch}.Humanoid"), "Predicted"),
        (lch.to_string(), "Predicted"),
        (format!("{lch}.Head"), "None"),
        ("workspace.Fixed".into(), "None"),
        ("workspace".into(), "None"),
        ("workspace.Terrain".into(), "None"),
    ] {
        assert_eq!(status(&mut game, Side::Client, &x), want, "{x}");
    }
    // The loose pair, inside the grown radius: its root part and Model.
    let root = read(&mut game, Side::Client, "workspace.Pair.A.AssemblyRootPart.Name");
    let other = if root == "A" { "B" } else { "A" };
    assert_eq!(status(&mut game, Side::Client, &format!("workspace.Pair.{root}")), "Predicted");
    assert_eq!(status(&mut game, Side::Client, "workspace.Pair"), "Predicted");
    assert_eq!(status(&mut game, Side::Client, &format!("workspace.Pair.{other}")), "None");
    // The client's own part.
    run(&mut game, Side::Client, "local p = Instance.new('Part') p.Name = 'Mine' p.Position = Vector3.new(0, 10, 4) p.Parent = workspace");
    assert_eq!(status(&mut game, Side::Client, "workspace.Mine"), "None");
}

/// Studio 0.749: the radius grows ~5.3 studs/s from the spawn.
#[test]
fn the_radius_grows_from_spawn() {
    let mut game = Game::new(None);
    rustudio_core::authority::set_server(&mut game.doc);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_joined();
    let ctx = egui::Context::default();
    tick(&mut game, &ctx, 30);
    run(&mut game, Side::Server, "local p = Instance.new('Part') p.Name = 'Far' p.Position = Vector3.new(0, 1, -30) p.Parent = workspace");
    tick(&mut game, &ctx, 10);
    let status = "game:GetService('RunService'):GetPredictionStatus(workspace.Far).Name";
    assert_eq!(read(&mut game, Side::Client, status), "None");
    tick(&mut game, &ctx, 60 * 7);
    assert_eq!(read(&mut game, Side::Client, status), "Predicted");
}

#[test]
fn set_prediction_mode_on_and_off() {
    let (mut game, ctx) = playing();
    run(&mut game, Side::Server, r#"
        local a = Instance.new("Part") a.Name = "A" a.Position = Vector3.new(8, 1, 0) a.Parent = workspace
        local b = Instance.new("Part") b.Name = "B" b.Position = Vector3.new(8, 2, 0) b.Parent = workspace
        local w = Instance.new("WeldConstraint") w.Part0 = a w.Part1 = b w.Parent = a
    "#);
    tick(&mut game, &ctx, 60);
    let rs = "game:GetService('RunService')";
    let root = read(&mut game, Side::Client, "workspace.A.AssemblyRootPart.Name");
    let other = if root == "A" { "B" } else { "A" };
    run(&mut game, Side::Client, &format!("{rs}:SetPredictionMode(workspace.{root}, Enum.PredictionMode.Off)"));
    assert_eq!(read(&mut game, Side::Client, &format!("{rs}:GetPredictionStatus(workspace.{root}).Name")), "None");
    run(&mut game, Side::Client, &format!("{rs}:SetPredictionMode(workspace.{other}, Enum.PredictionMode.On)"));
    assert_eq!(read(&mut game, Side::Client, &format!("{rs}:GetPredictionStatus(workspace.{other}).Name")), "Predicted");
    run(&mut game, Side::Client, &format!("{rs}:SetPredictionMode(workspace.{root}, Enum.PredictionMode.Automatic)"));
    assert_eq!(read(&mut game, Side::Client, &format!("{rs}:GetPredictionStatus(workspace.{root}).Name")), "Predicted");
}

/// Studio 0.749: on the server it does nothing and doesn't error.
#[test]
fn set_prediction_mode_on_the_server_is_ignored() {
    let (mut game, _ctx) = playing();
    run(&mut game, Side::Server, r#"
        local rs = game:GetService("RunService")
        local hrp = game.Players:GetPlayers()[1].Character.HumanoidRootPart
        rs:SetPredictionMode(hrp, Enum.PredictionMode.Off)
        assert(rs:GetPredictionStatus(hrp) == Enum.PredictionStatus.Authoritative)
    "#);
}

/// Studio 0.749: a client-only attribute write on a predicted part is
/// never corrected while the server leaves that attribute alone; a server
/// change still reaches the client's copy.
#[test]
fn a_client_only_write_stays_and_a_server_change_arrives() {
    let (mut game, ctx) = playing();
    run(&mut game, Side::Client, "game.Players.LocalPlayer.Character.HumanoidRootPart:SetAttribute('x', 1)");
    tick(&mut game, &ctx, 120);
    assert_eq!(read(&mut game, Side::Client, "game.Players.LocalPlayer.Character.HumanoidRootPart:GetAttribute('x')"), "1");
    run(&mut game, Side::Server, "game.Players:GetPlayers()[1].Character.HumanoidRootPart:SetAttribute('y', 2)");
    tick(&mut game, &ctx, 3);
    assert_eq!(read(&mut game, Side::Client, "game.Players.LocalPlayer.Character.HumanoidRootPart:GetAttribute('y')"), "2");
}

/// Server Authority adds at most one frame
/// between a key press and the character's first move.
#[test]
fn server_authority_adds_at_most_a_frame_of_input_delay() {
    if !studio() {
        return;
    }
    let frames_to_move = |server: bool| {
        let mut game = Game::new(None);
        if server {
            rustudio_core::authority::set_server(&mut game.doc);
        } else {
            // The same player scripts (the Input Action System layout).
            let ws = game.doc.workspace().unwrap();
            game.doc.dom.get_by_ref_mut(ws).unwrap().properties.insert(
                rbx_dom_weak::ustr("PlayerScriptsUseInputActionSystem"),
                rbx_dom_weak::types::Variant::Enum(rbx_dom_weak::types::Enum::from_u32(2)),
            );
        }
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_joined();
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 120);
        let p0 = root_xz(&mut game);
        key(&mut game, egui::Key::W, true);
        for n in 1..=30 {
            tick(&mut game, &ctx, 1);
            if moved(p0, root_xz(&mut game)) > 0.01 {
                return n;
            }
        }
        99
    };
    let (classic, server) = (frames_to_move(false), frames_to_move(true));
    eprintln!("frames from W to the first move: classic {classic}, Server Authority {server}");
    assert!(server <= classic + 1, "classic {classic} frames, Server Authority {server}");
}

/// Seat:Sit seats a character in a Disabled seat and it stays there
/// (Disabled only stops touch-sitting): Studio 0.749 (a racing
/// template keeps its driver's seat Disabled and seats the driver with Sit).
#[test]
fn sit_works_on_a_disabled_seat() {
    for server in [false, true] {
        let mut game = Game::new(None);
        if server {
            rustudio_core::authority::set_server(&mut game.doc);
        }
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_joined();
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 60);
        run(&mut game, Side::Server, r#"
            local s = Instance.new("Seat") s.Name = "Bench" s.Anchored = true s.Disabled = true
            s.Position = Vector3.new(12, 1, 12) s.Parent = workspace
            s:Sit(game.Players:GetPlayers()[1].Character.Humanoid)
        "#);
        tick(&mut game, &ctx, 30);
        let seated = "game.Players:GetPlayers()[1].Character.Humanoid.SeatPart == workspace.Bench and workspace.Bench.Occupant ~= nil";
        assert_eq!(read(&mut game, Side::Server, seated), "true", "server authority {server}");
    }
}

/// A server BindToSimulation callback walks the Anchored root along a path
/// every frame: the root is where
/// the callback put it, on the server and on the owner's client. It stood
/// still at the first spot (the step and the pose put back the root
/// stepHumanoid had).
#[test]
fn a_simulation_callback_moves_the_anchored_root() {
    let (mut game, ctx) = playing();
    run(&mut game, Side::Server, r#"
        local root = game.Players:GetPlayers()[1].Character.HumanoidRootPart
        root.Anchored = true
        _G.pathFrames = 0
        game:GetService("RunService"):BindToSimulation(function()
            _G.pathFrames += 1
            root.CFrame = CFrame.new(0, 10, -20 + _G.pathFrames * 0.25)
        end)
    "#);
    tick(&mut game, &ctx, 40);
    let frames = num(&mut game, Side::Server, "_G.pathFrames");
    assert!(frames >= 15.0, "{frames} callbacks");
    let want = -20.0 + frames * 0.25;
    let server = num(&mut game, Side::Server, ROOT_Z);
    assert!((server - want).abs() < 0.3, "server root z {server}, the callback put it at {want}");
    tick(&mut game, &ctx, 2);
    let frames = num(&mut game, Side::Server, "_G.pathFrames");
    let client = num(&mut game, Side::Client, "game.Players.LocalPlayer.Character.HumanoidRootPart.Position.Z");
    assert!((client - (-20.0 + frames * 0.25)).abs() < 1.0, "client root z {client}");
}

#[test]
fn controller_manager_drives_character_with_evaluate_state_machine_false() {
    let (mut game, ctx) = playing();
    run(&mut game, Side::Server, r#"
        local ch = game.Players:GetPlayers()[1].Character
        local hum = ch:FindFirstChildOfClass("Humanoid")
        local root = ch.HumanoidRootPart
        hum.EvaluateStateMachine = false

        local sensor = Instance.new("ControllerPartSensor")
        sensor.Name = "GroundSensor"
        sensor.SearchDistance = 5
        sensor.Parent = root

        local cm = Instance.new("ControllerManager")
        cm.RootPart = root
        cm.GroundSensor = sensor
        cm.BaseMoveSpeed = 16
        cm.BaseTurnSpeed = 8
        cm.MovingDirection = Vector3.new(1, 0, 0)
        cm.FacingDirection = Vector3.new(1, 0, 0)
        cm.Parent = ch

        local gc = Instance.new("GroundController")
        gc.GroundOffset = 3
        gc.Parent = cm

        local ac = Instance.new("AirController")
        ac.Parent = cm

        cm.ActiveController = gc
        _G.cm, _G.gc, _G.ac, _G.sensor = cm, gc, ac, sensor
    "#);
    let p0 = root_xz(&mut game);
    tick(&mut game, &ctx, 45);
    let p1 = root_xz(&mut game);
    assert!(p1.0 > p0.0 + 4.0, "expected ControllerManager walk along +X: {p0:?} -> {p1:?}");
    assert_eq!(read(&mut game, Side::Server, "_G.gc.Active"), "true");
    assert_eq!(read(&mut game, Side::Server, "_G.sensor.SensedPart ~= nil"), "true");
    assert!(num(&mut game, Side::Server, "_G.sensor.HitNormal.Y") > 0.9);
    assert!(num(&mut game, Side::Server, "game.Players:GetPlayers()[1].Character.HumanoidRootPart.CFrame.UpVector.Y") > 0.95);

    // Jump via AirController.LinearImpulse
    let y0 = num(&mut game, Side::Server, "game.Players:GetPlayers()[1].Character.HumanoidRootPart.Position.Y");
    run(&mut game, Side::Server, r#"
        local root = game.Players:GetPlayers()[1].Character.HumanoidRootPart
        _G.ac.LinearImpulse = Vector3.new(0, root.AssemblyMass * 50, 0)
        _G.cm.ActiveController = _G.ac
    "#);
    tick(&mut game, &ctx, 12);
    let y1 = num(&mut game, Side::Server, "game.Players:GetPlayers()[1].Character.HumanoidRootPart.Position.Y");
    assert!(y1 > y0 + 2.0, "expected AirController jump: y0={y0} y1={y1}");
}

/// Studio 0.750 parity (`ServerAuthorityPhysics.rbxlx` `S_CHAR` / `S_JUMP_APEX`):
/// Under `AuthorityMode = Server`, PlayerModule's `ControlModule:ProcessInputs`
/// runs in `BindToAnimation` (before `stepHumanoid`) and writes
/// `humanoid.Jump = jumpTrigger or false` from `ControlState`. A server script
/// setting `hum.Jump = true` inside `BindToSimulation` is overwritten back to
/// `false` on the next frame before `stepHumanoid` reads it, so the character
/// does not jump. Player Spacebar input (`ControlState.Jump`) and classic Play
/// `hum.Jump = true` still jump normally.
#[test]
fn server_bind_to_simulation_jump_overwritten_by_player_module() {
    if studio() {
        let (mut game, ctx) = playing();
        let rest_y = num(&mut game, Side::Server, "game.Players:GetPlayers()[1].Character.HumanoidRootPart.Position.Y");
        run(&mut game, Side::Server, r#"
            local RunService = game:GetService("RunService")
            local hum = game.Players:GetPlayers()[1].Character.Humanoid
            local hrp = game.Players:GetPlayers()[1].Character.HumanoidRootPart
            _G.step = 0
            _G.maxY = hrp.Position.Y
            _G.conn = RunService:BindToSimulation(function()
                _G.step += 1
                if _G.step == 1 or _G.step == 2 then
                    hum.Jump = true
                elseif _G.step == 3 then
                    hum.Jump = false
                end
                if hrp.Position.Y > _G.maxY then
                    _G.maxY = hrp.Position.Y
                end
            end, Enum.StepFrequency.Hz60)
        "#);
        tick(&mut game, &ctx, 40);
        let max_y = num(&mut game, Side::Server, "_G.maxY");
        assert!(
            max_y - rest_y < 0.25,
            "BindToSimulation hum.Jump = true should be overwritten by PlayerModule in BindToAnimation: rest={rest_y} max={max_y}"
        );
        run(&mut game, Side::Server, "_G.conn:Disconnect()");

        // Spacebar via ControlState under Server Authority still jumps.
        key(&mut game, egui::Key::Space, true);
        let mut space_max_y = rest_y;
        for _ in 0..30 {
            tick(&mut game, &ctx, 1);
            let y = num(&mut game, Side::Server, "game.Players:GetPlayers()[1].Character.HumanoidRootPart.Position.Y");
            if y > space_max_y {
                space_max_y = y;
            }
        }
        key(&mut game, egui::Key::Space, false);
        assert!(
            space_max_y > rest_y + 3.0,
            "Spacebar jump under Server Authority must still jump: rest={rest_y} max={space_max_y}"
        );
    }

    // Classic Play (AuthorityMode = Client): script setting Humanoid.Jump = true still jumps.
    let mut classic = Game::new(None);
    classic.fixed_dt = Some(1.0 / 60.0);
    classic.start_play_joined();
    let ctx = egui::Context::default();
    tick(&mut classic, &ctx, 90);
    let rest_y = num(&mut classic, Side::Client, "game.Players.LocalPlayer.Character.HumanoidRootPart.Position.Y");
    run(&mut classic, Side::Client, "game.Players.LocalPlayer.Character.Humanoid.Jump = true");
    let mut classic_max_y = rest_y;
    for _ in 0..30 {
        tick(&mut classic, &ctx, 1);
        let y = num(&mut classic, Side::Client, "game.Players.LocalPlayer.Character.HumanoidRootPart.Position.Y");
        if y > classic_max_y {
            classic_max_y = y;
        }
    }
    assert!(
        classic_max_y > rest_y + 3.0,
        "classic Play hum.Jump = true must still jump: rest={rest_y} max={classic_max_y}"
    );
}

/// Studio 0.750 parity (`Workspace::joinAll` / `BasePart::applyImpulse`):
/// 1. Parts with default `Studs`/`Inlet` surfaces touching at Play start get a
///    `Snap` joint, so unanchoring `ImpulseBox` leaves it grounded to `Floor`
///    and `ApplyImpulse` produces zero motion (`ServerAuthorityPhysics.rbxlx`).
/// 2. Truly unjoined (`Smooth`) parts unanchored and given `ApplyImpulse` in
///    the same `BindToSimulation` frame still receive the impulse and move.
/// 3. Non-finite (`math.huge` / `NaN`) impulses are ignored without corrupting velocity.
#[test]
fn surface_auto_join_snap_and_same_frame_apply_impulse() {
    use rbx_dom_weak::{InstanceBuilder, types::{CFrame, Enum, Matrix3, Variant, Vector3}};

    let mut game = Game::new(None);
    rustudio_core::authority::set_server(&mut game.doc);
    game.fixed_dt = Some(1.0 / 60.0);
    let ws = game.doc.workspace().unwrap();
    let cf = |x, y, z| Variant::CFrame(CFrame::new(Vector3::new(x, y, z), Matrix3::identity()));
    let sz = |x, y, z| Variant::Vector3(Vector3::new(x, y, z));

    // Floor & ImpulseBox with omitted TopSurface/BottomSurface (defaults: Studs / Inlet).
    game.doc.dom.insert(
        ws,
        InstanceBuilder::new("Part")
            .with_name("Floor")
            .with_property("Anchored", Variant::Bool(true))
            .with_property("CFrame", cf(0.0, 10.0, 0.0))
            .with_property("Size", sz(100.0, 2.0, 100.0)),
    );
    game.doc.dom.insert(
        ws,
        InstanceBuilder::new("Part")
            .with_name("ImpulseBox")
            .with_property("Anchored", Variant::Bool(true))
            .with_property("CFrame", cf(20.0, 13.0, -20.0))
            .with_property("Size", sz(4.0, 4.0, 4.0)),
    );
    // SmoothBox: explicit Smooth surfaces (0) so Workspace::joinAll does NOT snap it to Floor.
    game.doc.dom.insert(
        ws,
        InstanceBuilder::new("Part")
            .with_name("SmoothBox")
            .with_property("Anchored", Variant::Bool(true))
            .with_property("TopSurface", Variant::Enum(Enum::from_u32(0)))
            .with_property("BottomSurface", Variant::Enum(Enum::from_u32(0)))
            .with_property("CFrame", cf(-20.0, 13.0, -20.0))
            .with_property("Size", sz(4.0, 4.0, 4.0)),
    );

    game.start_play_joined();
    let ctx = egui::Context::default();
    tick(&mut game, &ctx, 10);

    // Same-frame Anchored = false + ApplyImpulse inside BindToSimulation.
    run(&mut game, Side::Server, r#"
        local RunService = game:GetService("RunService")
        local imp = workspace.ImpulseBox
        local smooth = workspace.SmoothBox
        _G.fired = false
        _G.conn = RunService:BindToSimulation(function()
            if _G.fired then return end
            _G.fired = true
            imp.Anchored = false
            imp.AssemblyLinearVelocity = Vector3.zero
            imp:ApplyImpulse(Vector3.new(0, 0, imp.AssemblyMass * 20))

            smooth.Anchored = false
            smooth.AssemblyLinearVelocity = Vector3.zero
            smooth:ApplyImpulse(Vector3.new(0, 0, smooth.AssemblyMass * 20))
            -- Non-finite impulse must be ignored.
            smooth:ApplyImpulse(Vector3.new(0, 0, math.huge))
            smooth:ApplyImpulse(Vector3.new(0/0, 0, 0))
        end, Enum.StepFrequency.Hz60)
    "#);
    tick(&mut game, &ctx, 20);
    run(&mut game, Side::Server, "_G.conn:Disconnect()");

    let imp_z = num(&mut game, Side::Server, "workspace.ImpulseBox.Position.Z");
    let imp_vz = num(&mut game, Side::Server, "workspace.ImpulseBox.AssemblyLinearVelocity.Z");
    assert!(
        (imp_z - (-20.0)).abs() < 0.01 && imp_vz.abs() < 0.01,
        "Studs/Inlet-snapped ImpulseBox must stay stationary: Z={imp_z} Vz={imp_vz}"
    );

    let smooth_z = num(&mut game, Side::Server, "workspace.SmoothBox.Position.Z");
    assert!(
        smooth_z.is_finite() && smooth_z > -18.5,
        "Unwelded SmoothBox same-frame unanchor + ApplyImpulse must still move: Z={smooth_z}"
    );
}
