//! Server Authority: instances made inside simulation callbacks become the
//! server's copy (stitch.rs, replicate.rs `stitch_arrive`), and the
//! server's attribute limits (runtime.rs `check_server_attribute_limits`).

use crate::game::Game;
use rbx_dom_weak::types::Variant;
use rbx_dom_weak::InstanceBuilder;
use rustudio_engine::runtime::security::GAME;
use rustudio_engine::runtime::Side;

/// The made code lives in a ModuleScript (the harness's own chunks have no
/// `script`, so `Instance.new` there has no source to stitch by).
const MODULE: &str = r#"
local M = {}
local RS = game:GetService("RunService")
function M.run(what, side)
    local done = false
    RS:BindToSimulation(function()
        if done then return end
        done = true
        local mine = what == "both" or what == "clone" or what == "fromExisting" or what == "unparented"
            or (what == "client" and side == "C") or (what == "server" and side == "S")
        if not mine then return end
        local made
        if what == "clone" then
            made = game.ReplicatedStorage.Template:Clone()
            made.Name = "Made_clone"
            made.Parent = workspace
        elseif what == "fromExisting" then
            made = Instance.fromExisting(game.ReplicatedStorage.Template.A)
            made.Name = "Made_fromExisting"
            made.Parent = workspace
        else
            made = Instance.new("Part")
            made.Name = "Made_" .. what
            made.Anchored = true
            made:SetAttribute("side", side)
            if what ~= "unparented" then
                made.Parent = workspace
            end
        end
        _G.made = made
    end, Enum.StepFrequency.Hz60)
end
return M
"#;

fn place(server_authority: bool) -> Game {
    let mut game = Game::new(None);
    if server_authority {
        rustudio_core::authority::set_server(&mut game.doc);
    } else {
        // (Deferred signals, as Studio's new places: classic BindToSimulation
        // runs on both sides then.)
        let ws = game.doc.workspace().unwrap();
        game.doc.dom.get_by_ref_mut(ws).unwrap().properties.insert(
            rbx_dom_weak::ustr("SignalBehavior2"),
            Variant::Enum(rbx_dom_weak::types::Enum::from_u32(2)),
        );
    }
    let root = game.doc.dom.root_ref();
    let rs = game.doc.find_child(root, "ReplicatedStorage").unwrap();
    game.doc.dom.insert(rs, InstanceBuilder::new("ModuleScript").with_name("Stitch").with_property("Source", Variant::String(MODULE.into())));
    let template = game.doc.dom.insert(rs, InstanceBuilder::new("Model").with_name("Template"));
    for name in ["A", "B"] {
        game.doc.dom.insert(template, InstanceBuilder::new("Part").with_name(name).with_property("Anchored", Variant::Bool(true)));
    }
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

fn read(game: &mut Game, side: Side, expr: &str) -> String {
    let e = game.run_luau_as(side, &format!("error('V[' .. tostring({expr}) .. ']', 0)"), GAME).unwrap_or_default();
    let start = e.find("V[").map(|i| i + 2).unwrap_or(0);
    let end = e.rfind(']').unwrap_or(e.len());
    e[start..end].to_string()
}

/// Both sides run `what` from the module in the same simulation frame.
fn make(game: &mut Game, what: &str) {
    run(game, Side::Server, &format!("require(game.ReplicatedStorage.Stitch).run('{what}', 'S')"));
    run(game, Side::Client, &format!("require(game.ReplicatedStorage.Stitch).run('{what}', 'C')"));
    tick(game, 3);
}

fn count(game: &mut Game, side: Side, name: &str) -> String {
    read(game, side, &format!("(function() local n = 0 for _, c in workspace:GetChildren() do if c.Name == '{name}' then n += 1 end end return n end)()"))
}

/// Studio 0.749: one instance on the client, and it is the
/// client's own object, carrying the server's values.
#[test]
fn a_part_made_on_both_sides_exists_once() {
    let mut game = place(true);
    make(&mut game, "both");
    assert_eq!(count(&mut game, Side::Client, "Made_both"), "1");
    assert_eq!(read(&mut game, Side::Client, "workspace.Made_both == _G.made"), "true");
    // (The server's attribute value wins.)
    assert_eq!(read(&mut game, Side::Client, "workspace.Made_both:GetAttribute('side')"), "S");
    // Later server changes reach it as replication.
    run(&mut game, Side::Server, "workspace.Made_both.Transparency = 0.5");
    tick(&mut game, 2);
    assert_eq!(read(&mut game, Side::Client, "_G.made.Transparency"), "0.5");
}

/// Studio 0.749: a client-only one goes once the server's state for its frame has
/// arrived (here the same rendered frame: no network delay).
#[test]
fn a_client_only_part_goes_away() {
    let mut game = place(true);
    make(&mut game, "client");
    assert_eq!(count(&mut game, Side::Client, "Made_client"), "0");
}

#[test]
fn a_server_only_part_arrives_normally() {
    let mut game = place(true);
    make(&mut game, "server");
    assert_eq!(count(&mut game, Side::Client, "Made_server"), "1");
}

/// Studio 0.749: Clone stitches, every instance of the tree.
#[test]
fn a_cloned_tree_stitches_every_part() {
    let mut game = place(true);
    make(&mut game, "clone");
    assert_eq!(count(&mut game, Side::Client, "Made_clone"), "1");
    assert_eq!(read(&mut game, Side::Client, "workspace.Made_clone == _G.made"), "true");
    assert_eq!(read(&mut game, Side::Client, "#workspace.Made_clone:GetChildren()"), "2");
}

#[test]
fn from_existing_stitches() {
    let mut game = place(true);
    make(&mut game, "fromExisting");
    assert_eq!(count(&mut game, Side::Client, "Made_fromExisting"), "1");
    assert_eq!(read(&mut game, Side::Client, "workspace.Made_fromExisting == _G.made"), "true");
}

/// Studio 0.749: never parented, no error; it stays parentless.
#[test]
fn an_unparented_new_instance_is_left_alone() {
    let mut game = place(true);
    make(&mut game, "unparented");
    for side in [Side::Server, Side::Client] {
        assert_eq!(read(&mut game, side, "typeof(_G.made) .. ' ' .. tostring(_G.made.Parent)"), "Instance nil");
    }
}

/// A classic place doesn't stitch: both copies stay (as before).
#[test]
fn classic_places_dont_stitch() {
    let mut game = place(false);
    make(&mut game, "both");
    tick(&mut game, 10);
    let dbg = format!("client {} server {} made {}", count(&mut game, Side::Client, "Made_both"), count(&mut game, Side::Server, "Made_both"), read(&mut game, Side::Client, "tostring(_G.made) .. tostring(_G.made and _G.made.Parent)"));
    assert_eq!(count(&mut game, Side::Client, "Made_both"), "2", "{dbg}");
}

/// Review Focus 5: Stop, then Play: nothing of the last session is left.
#[test]
fn second_play_starts_clean() {
    let mut game = place(true);
    make(&mut game, "client");
    run(&mut game, Side::Client, "game:GetService('RunService'):SetPredictionMode(game.Players.LocalPlayer.Character.HumanoidRootPart, Enum.PredictionMode.Off)");
    tick(&mut game, 30);
    let before = game.play.as_ref().unwrap().fixed.as_ref().unwrap().frame();
    game.stop_play(&mut ());
    game.start_play_joined();
    let s = game.play.as_ref().unwrap();
    // (start_play_joined runs the few frames before the player joins.)
    let frame = s.fixed.as_ref().unwrap().frame();
    assert!(frame < 10 && frame < before, "{frame} after {before}");
    assert!(!s.map.stitches_pending());
    for side in [s.server.as_ref(), s.client.as_ref()].into_iter().flatten() {
        let w = side.world.as_ref().unwrap();
        // (The new session's own PlayerModule and Animate set prediction On
        // as the player joins: nothing refers to the old session.)
        assert!(w.predicted.off.is_empty());
        let d = s.other_doc.as_ref().unwrap();
        assert!(w.predicted.on.iter().chain(&w.predicted.client_made).all(|r| d.exists(*r) || game.doc.exists(*r)));
        assert!(w.camera_states.is_empty() && w.stitch.made.is_empty());
        assert!(w.sim.frame <= frame);
    }
}

// ------------------------------------------------------------------ attribute limits

fn attrs(game: &mut Game, side: Side, code: &str) -> String {
    let full = format!(
        r#"(function()
            local p = Instance.new("Part") p.Anchored = true p.Parent = workspace
            local ok, e = pcall(function() {code} end)
            return (if ok then "ok" else e) .. " stored " .. #(function() local n = {{}} for k in p:GetAttributes() do table.insert(n, k) end return n end)()
        end)()"#
    );
    read(game, side, &full)
}

/// Studio 0.749: 64 attributes fit, the 65th errors and isn't
/// stored.
#[test]
fn sixty_five_attributes_error() {
    let mut game = place(true);
    let got = attrs(&mut game, Side::Server, "for i = 1, 65 do p:SetAttribute(string.format('b%02d', i), true) end");
    assert_eq!(got, "Attribute count exceeds 64 attributes stored 64");
}

/// The payload fitted to Studio 0.749's limits: Σ (name + 6 + value bytes) ≤ 1024.
#[test]
fn payload_limit_counts_bytes() {
    let mut game = place(true);
    let msg = "Attribute total payload exceeds 1024 bytes";
    let got = attrs(&mut game, Side::Server, "for i = 1, 61 do p:SetAttribute(string.format('n%02d', i), i) end");
    assert_eq!(got, format!("{msg} stored 60"));
    let got = attrs(&mut game, Side::Server, "for i = 1, 45 do p:SetAttribute(string.format('s%02d', i), string.rep('x', 10)) end");
    assert_eq!(got, format!("{msg} stored 44"));
    let got = attrs(&mut game, Side::Server, "for i = 1, 18 do p:SetAttribute(string.format('c%02d', i), CFrame.new(i, 0, 0)) end");
    assert_eq!(got, format!("{msg} stored 17"));
}

#[test]
fn long_names_and_strings_error() {
    let mut game = place(true);
    let name = "m".repeat(51);
    let got = attrs(&mut game, Side::Server, &format!("p:SetAttribute(string.rep('n', 50), 1) p:SetAttribute('{name}', 1)"));
    assert_eq!(got, format!("Attribute name exceeds 50 character limit (\"{name}\") stored 1"));
    let got = attrs(&mut game, Side::Server, "p:SetAttribute('s50', string.rep('x', 50)) p:SetAttribute('s51', string.rep('y', 51))");
    assert_eq!(got, "Attribute string value exceeds 50 character limit (\"s51\") stored 1");
}

/// Studio 0.749: the client enforces none of them.
#[test]
fn the_client_has_no_limits() {
    let mut game = place(true);
    let got = attrs(&mut game, Side::Client, "for i = 1, 70 do p:SetAttribute(string.format('k%02d', i), i) end");
    assert_eq!(got, "ok stored 70");
}

/// Without NextGenerationReplication nothing changes.
#[test]
fn classic_places_have_no_limits() {
    let mut game = place(false);
    let got = attrs(&mut game, Side::Server, "for i = 1, 70 do p:SetAttribute(string.format('k%02d', i), i) end");
    assert_eq!(got, "ok stored 70");
}
