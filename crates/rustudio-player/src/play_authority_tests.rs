//! Play with Workspace.AuthorityMode Server (rustudio_core::authority):
//! the settings it plays with.

use crate::game::Game;
use rbx_dom_weak::types::{Enum, Variant};
use rbx_dom_weak::ustr;
use rustudio_engine::runtime::security::GAME;
use rustudio_engine::runtime::Side;

fn tick(game: &mut Game, n: usize) {
    let ctx = egui::Context::default();
    for _ in 0..n {
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
    }
}

fn server_place() -> Game {
    let mut game = Game::new(None);
    rustudio_core::authority::set_server(&mut game.doc);
    game
}

/// Studio 0.749: game scripts read Workspace.AuthorityMode on
/// both sides; a script can't write it.
#[test]
fn game_scripts_can_read_authority_mode() {
    for (server, want) in [(true, "Server"), (false, "Automatic")] {
        let mut game = if server { server_place() } else { Game::new(None) };
        game.start_play_joined();
        tick(&mut game, 3);
        for side in [Side::Server, Side::Client] {
            let code = format!(
                r#"assert(workspace.AuthorityMode == Enum.AuthorityMode.{want}, tostring(workspace.AuthorityMode))
                local ok = pcall(function() workspace.AuthorityMode = Enum.AuthorityMode.{want} end)
                assert(not ok, "a game script wrote AuthorityMode")"#
            );
            assert_eq!(game.run_luau_as(side, &code, GAME), None, "{side:?} {want}");
        }
    }
}

/// Review Focus 1: a Server place whose file says Immediate signals and no
/// streaming (an older build tool) still plays Deferred and streamed;
/// scripts read the file's StreamingEnabled and the edit document keeps it.
#[test]
fn play_uses_the_required_settings_whatever_the_file_says() {
    let mut game = server_place();
    let ws = game.doc.workspace().unwrap();
    let inst = game.doc.dom.get_by_ref_mut(ws).unwrap();
    inst.properties.insert(ustr("SignalBehavior"), Variant::Enum(Enum::from_u32(1)));
    inst.properties.insert(ustr("StreamingEnabled"), Variant::Bool(false));
    game.start_play_joined();
    tick(&mut game, 10);
    let play = game.play.as_ref().unwrap();
    assert!(play.authority.server && play.authority.deferred_signals && play.authority.streaming);
    assert!(play.map.streaming());
    let deferred = r#"
        local ev = Instance.new("BindableEvent")
        local ran = false
        ev.Event:Connect(function() ran = true end)
        ev:Fire()
        assert(not ran, "the handler ran inside Fire (Immediate)")
        assert(workspace.StreamingEnabled == false, "StreamingEnabled reads the file's value")
    "#;
    for side in [Side::Server, Side::Client] {
        assert_eq!(game.run_luau_as(side, deferred, GAME), None, "{side:?}");
    }
    let saved = game.play.as_ref().unwrap().saved_doc.as_ref().unwrap();
    let ws = saved.workspace().unwrap();
    assert_eq!(
        saved.dom.get_by_ref(ws).unwrap().properties.get(&ustr("SignalBehavior")),
        Some(&Variant::Enum(Enum::from_u32(1)))
    );
}

// ------------------------------------------------------------ fixed simulation

/// A Play session ticking `dt` on the calling thread (`fixed_dt`: no
/// physics job, so each tick finishes inside `play_tick`).
fn fixed_play(server: bool, dt: f32) -> Game {
    let mut game = if server { server_place() } else { Game::new(None) };
    game.fixed_dt = Some(dt);
    game.start_play_joined();
    game
}

fn tick_dt(game: &mut Game, n: usize, dt: f32) {
    let ctx = egui::Context::default();
    for _ in 0..n {
        game.play_tick(&ctx, dt, &mut (), true, false);
    }
}

/// A Luau expression's value on one side, as text.
fn read(game: &mut Game, side: Side, expr: &str) -> String {
    let e = game.run_luau_as(side, &format!("error('V[' .. tostring({expr}) .. ']', 0)"), GAME).unwrap_or_default();
    let start = e.find("V[").map(|i| i + 2).unwrap_or(0);
    let end = e.rfind(']').unwrap_or(e.len());
    e[start..end].to_string()
}

fn count_hz60(game: &mut Game, side: Side) {
    let code = r#"
        _G.n = 0
        _G.offgrid = 0
        game:GetService("RunService"):BindToSimulation(function()
            _G.n += 1
            local t = time()
            if math.abs(t - math.round(t * 60) / 60) > 1e-6 then _G.offgrid += 1 end
        end, Enum.StepFrequency.Hz60)
    "#;
    assert_eq!(game.run_luau_as(side, code, GAME), None);
}

fn num(game: &mut Game, side: Side, expr: &str) -> f64 {
    let v = read(game, side, expr);
    v.parse().unwrap_or_else(|_| panic!("{side:?} {expr} = {v}"))
}

/// Review Focus 2: a 144 Hz display and a 20 fps one both run 60
/// simulation frames per simulated second, and time() stays on the 1/60
/// grid (Studio 0.749).
#[test]
fn sixty_frames_per_simulated_second_at_any_frame_rate() {
    let mut game = fixed_play(true, 1.0 / 144.0);
    tick_dt(&mut game, 10, 1.0 / 144.0);
    for side in [Side::Server, Side::Client] {
        count_hz60(&mut game, side);
    }
    tick_dt(&mut game, 144, 1.0 / 144.0);
    for side in [Side::Server, Side::Client] {
        let n = num(&mut game, side, "_G.n");
        assert!((59.0..=61.0).contains(&n), "{side:?} 144 Hz: {n}");
    }
    game.fixed_dt = Some(1.0 / 20.0);
    tick_dt(&mut game, 20, 1.0 / 20.0);
    for side in [Side::Server, Side::Client] {
        let n = num(&mut game, side, "_G.n");
        assert!((119.0..=121.0).contains(&n), "{side:?} 20 Hz: {n}");
        assert_eq!(num(&mut game, side, "_G.offgrid"), 0.0, "{side:?}");
        let t = num(&mut game, side, "time()");
        assert!((t - (t * 60.0).round() / 60.0).abs() < 1e-6, "{side:?} time() {t}");
    }
}

/// Studio 0.749's frame shape: a rendered frame with no simulation
/// frame fires only Heartbeat; one with k fires PreAnimation and
/// PreSimulation (k/60), k × (animation, simulation callbacks),
/// PostSimulation (k/60), Heartbeat.
#[test]
fn events_follow_studios_frame_shape() {
    let log = r#"
        _G.ev = {}
        local rs = game:GetService("RunService")
        local function note(name) return function(dt) table.insert(_G.ev, string.format("%s:%.4f", name, dt)) end end
        rs.PreAnimation:Connect(note("PreAnimation"))
        rs.PreSimulation:Connect(note("PreSimulation"))
        rs.PostSimulation:Connect(note("PostSimulation"))
        rs.Heartbeat:Connect(function() table.insert(_G.ev, "|") end)
        rs:BindToAnimation(function() table.insert(_G.ev, "anim") end, Enum.StepFrequency.Hz60)
        rs:BindToSimulation(function() table.insert(_G.ev, "sim") end, Enum.StepFrequency.Hz60)
    "#;
    let frames = |game: &mut Game| -> Vec<String> {
        let all = read(game, Side::Server, "table.concat(_G.ev, ' ')");
        // (Whole frames: from one Heartbeat to the next.)
        let mut v: Vec<String> = all.split('|').skip(1).map(|f| f.trim().to_string()).collect();
        v.pop();
        v
    };
    let mut game = fixed_play(true, 1.0 / 144.0);
    tick_dt(&mut game, 10, 1.0 / 144.0);
    assert_eq!(game.run_luau_as(Side::Server, log, GAME), None);
    tick_dt(&mut game, 30, 1.0 / 144.0);
    let seen = frames(&mut game);
    let one = "PreAnimation:0.0167 PreSimulation:0.0167 anim sim PostSimulation:0.0167";
    assert!(seen.iter().any(|f| f.is_empty()), "{seen:?}");
    assert!(seen.iter().any(|f| f == one), "{seen:?}");
    assert!(seen.iter().all(|f| f.is_empty() || f == one), "{seen:?}");
    let mut game = fixed_play(true, 1.0 / 30.0);
    tick_dt(&mut game, 10, 1.0 / 30.0);
    assert_eq!(game.run_luau_as(Side::Server, log, GAME), None);
    tick_dt(&mut game, 5, 1.0 / 30.0);
    let two = "PreAnimation:0.0333 PreSimulation:0.0333 anim sim anim sim PostSimulation:0.0333";
    let seen = frames(&mut game);
    assert!(!seen.is_empty() && seen.iter().all(|f| f == two), "{seen:?}");
}

/// Studio 0.749: a long frame runs at most four simulation frames and
/// the time past them is dropped, not owed.
#[test]
fn a_hitch_runs_four_frames_and_drops_the_rest() {
    let mut game = fixed_play(true, 1.0 / 60.0);
    tick_dt(&mut game, 10, 1.0 / 60.0);
    count_hz60(&mut game, Side::Server);
    tick_dt(&mut game, 1, 0.5);
    assert_eq!(num(&mut game, Side::Server, "_G.n"), 4.0);
    tick_dt(&mut game, 1, 1.0 / 60.0);
    assert_eq!(num(&mut game, Side::Server, "_G.n"), 5.0);
}

/// The Humanoid controller runs per simulation frame: holding W, a
/// character walks at its WalkSpeed under fixed simulation (Roblox's own
/// PlayerModule reads the key, as in Play).
#[test]
fn the_character_walks_under_fixed_simulation() {
    if rustudio_core::default_scripts::studio_dir().is_none() {
        return;
    }
    let mut game = fixed_play(true, 1.0 / 60.0);
    let ctx = egui::Context::default();
    let focused_tick = |game: &mut Game, n: usize| {
        for _ in 0..n {
            ctx.begin_pass(egui::RawInput { focused: true, ..Default::default() });
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            let mut out = ctx.end_pass();
            out.textures_delta.clear();
        }
    };
    focused_tick(&mut game, 90);
    let key = egui::Key::W;
    game.phys.ingest(&egui::RawInput {
        events: vec![egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers: Default::default() }],
        ..Default::default()
    });
    focused_tick(&mut game, 20);
    let root = "game.Players.LocalPlayer.Character.HumanoidRootPart.Position";
    let at = |game: &mut Game| {
        let v = read(game, Side::Client, &format!("{root}.X .. ',' .. {root}.Z"));
        let (x, z) = v.split_once(',').unwrap();
        (x.parse::<f64>().unwrap(), z.parse::<f64>().unwrap())
    };
    let p0 = at(&mut game);
    focused_tick(&mut game, 60);
    let p1 = at(&mut game);
    let speed = ((p1.0 - p0.0).powi(2) + (p1.1 - p0.1).powi(2)).sqrt();
    let walk_speed = num(&mut game, Side::Client, "game.Players.LocalPlayer.Character:FindFirstChildOfClass('Humanoid').WalkSpeed");
    assert!((speed - walk_speed).abs() <= walk_speed * 0.1, "{speed} studs/s at WalkSpeed {walk_speed}");
}

/// A classic place (no fixed simulation) steps as before: time() follows
/// the rendered frames and a Hz60 BindToSimulation callback runs once per
/// rendered frame (Studio 0.749).
#[test]
fn classic_places_step_as_before() {
    let mut game = fixed_play(false, 1.0 / 50.0);
    tick_dt(&mut game, 10, 1.0 / 50.0);
    assert!(game.play.as_ref().unwrap().fixed.is_none());
    count_hz60(&mut game, Side::Server);
    assert_eq!(game.run_luau_as(Side::Server, "_G.t0 = time()", GAME), None);
    tick_dt(&mut game, 3, 1.0 / 50.0);
    let dt = num(&mut game, Side::Server, "time() - _G.t0");
    assert!((dt - 0.06).abs() < 1e-6, "time() moved {dt}");
    assert_eq!(num(&mut game, Side::Server, "_G.n"), 3.0);
}
