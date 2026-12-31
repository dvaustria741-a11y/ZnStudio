use std::collections::HashMap;

use glam::{EulerRot, Mat3, Quat, Vec3};
use rbx_dom_weak::types::Ref;
use rustudio_core::math::Xform;

use crate::anim_editor::model::{AnimationData, EasingDirection, EasingStyle, TrackType};
use crate::anim_editor::ops as ace_ops;
use crate::anim_editor::state::{EditorState, RigJointInfo};
use crate::bee_animate::extras::{
    evaluate_camera_fx, AnimatedProp, CameraFxState, CameraKey, ImpactEvent, ImpactStyle,
    ShakeEvent,
};
use crate::bee_animate::ops::{
    apply_breakdown, apply_easing_preset, apply_pose_blended, bake_physics_to_keyframes,
    evaluate_joint_cframe, generate_luau_modulescript, mirror_part_name, mirror_pose_lr,
    retime_reverse, retime_scale, retime_shift, step_frame, ticks_per_frame, write_joint_cframe,
    EasingPreset, PhysicsBakeConfig, PoseLibrary,
};

fn test_ace_state() -> EditorState {
    let mut state = EditorState::default();
    state.active = true;
    state.frame_rate = 30;
    state.playback.editing_length = 4800;
    state.animation_data = Some(AnimationData::new("TestClip"));
    for part in ["Head", "LeftUpperArm", "RightUpperArm"] {
        state.rig_cache.joints_by_part.insert(
            part.to_string(),
            RigJointInfo {
                name: part.to_string(),
                joint_ref: Ref::none(),
                kind: crate::anim_editor::state::RigJointKind::Motor6D,
                part0_name: Some("UpperTorso".to_string()),
                part1_name: part.to_string(),
                part0_ref: None,
                part1_ref: None,
                c0: Xform {
                    pos: Vec3::ZERO,
                    rot: Mat3::IDENTITY,
                },
                c1: Xform {
                    pos: Vec3::ZERO,
                    rot: Mat3::IDENTITY,
                },
            },
        );
        ace_ops::add_track(&mut state, "Root", part, TrackType::CFrame);
    }
    state
}

#[test]
fn step_frame_and_easing_presets_operate_directly_on_ace_state() {
    let mut state = test_ace_state();
    step_frame(&mut state, 1);
    assert_eq!(state.playback.playhead, ticks_per_frame(30));
    step_frame(&mut state, -1);
    assert_eq!(state.playback.playhead, 0);

    let xf = Xform {
        pos: Vec3::new(1.0, 2.0, 3.0),
        rot: Mat3::from_quat(Quat::from_euler(EulerRot::XYZ, 0.5, 0.0, 0.0)),
    };
    write_joint_cframe(&mut state, "Head", 0, xf);
    assert!(apply_easing_preset(&mut state, EasingPreset::Bounce) > 0);
    let kf = &state.animation_data.as_ref().unwrap().instances["Root"].tracks["Head"].data[&0];
    assert_eq!(kf.easing_style, Some(EasingStyle::Bounce));
    assert_eq!(kf.easing_direction, Some(EasingDirection::Out));
}

#[test]
fn mirror_breakdown_retime_physics_poses_and_luau_export() {
    let mut state = test_ace_state();
    assert_eq!(mirror_part_name("LeftUpperArm"), "RightUpperArm");

    // Write LeftUpperArm at tick 0 and mirror -> RightUpperArm gets mirrored rotation/pos
    let left_xf = Xform {
        pos: Vec3::new(1.0, 0.0, 0.0),
        rot: Mat3::from_quat(Quat::from_euler(EulerRot::XYZ, 0.4, 0.3, -0.2)),
    };
    write_joint_cframe(&mut state, "LeftUpperArm", 0, left_xf);
    state.playback.playhead = 0;
    assert!(mirror_pose_lr(&mut state) > 0);
    let right_xf = evaluate_joint_cframe(&state, "RightUpperArm", 0);
    assert!((right_xf.pos.x + 1.0).abs() < 1e-3);

    // Breakdown between frame 0 (0) and frame 10 (10 on Y)
    let t10 = 10 * ticks_per_frame(30);
    write_joint_cframe(
        &mut state,
        "Head",
        0,
        Xform {
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        },
    );
    write_joint_cframe(
        &mut state,
        "Head",
        t10,
        Xform {
            pos: Vec3::new(0.0, 10.0, 0.0),
            rot: Mat3::IDENTITY,
        },
    );
    state.playback.playhead = 5 * ticks_per_frame(30);
    assert!(apply_breakdown(&mut state, 0.25) > 0);
    let mid = evaluate_joint_cframe(&state, "Head", state.playback.playhead);
    assert!((mid.pos.y - 2.5).abs() < 1e-2);

    // Retiming: scale 2x, shift +1f
    assert!(retime_scale(&mut state, 2.0) > 0);
    assert!(retime_shift(&mut state, 1) > 0);
    assert!(retime_reverse(&mut state) > 0);

    // Physics bake writes keys directly onto AnimationData
    let baked = bake_physics_to_keyframes(&mut state, &PhysicsBakeConfig::default());
    assert!(baked > 0);

    // Pose library captures, applies, and resets cleanly
    let mut lib = PoseLibrary::load_with_builtins();
    assert_eq!(lib.capture(&state, "SavedTest".into()), 3);
    assert!(apply_pose_blended(&mut state, &lib.poses[0], 1.0) > 0);
    assert_eq!(
        crate::bee_animate::ops::reset_pose_at_playhead(&mut state, false),
        3
    );

    // Luau ModuleScript export
    let src = generate_luau_modulescript(&state).unwrap();
    assert!(src.contains("local Clip = {"));
    assert!(src.contains("function Clip.Sample"));
}

#[test]
fn prop_parenting_and_camera_fx_work() {
    let init = Xform {
        pos: Vec3::new(2.0, 3.0, 0.0),
        rot: Mat3::IDENTITY,
    };
    let mut prop = AnimatedProp {
        name: "Sword".into(),
        part_ref: Ref::none(),
        initial_cframe: init,
        switches: Vec::new(),
    };
    let hand0 = Xform {
        pos: Vec3::new(1.0, 1.0, 0.0),
        rot: Mat3::IDENTITY,
    };
    let w0 = HashMap::from([("RightHand".to_string(), hand0)]);
    prop.switch_parent(&w0, 0, Some("RightHand".into()));

    let hand1 = Xform {
        pos: Vec3::new(6.0, 1.0, 0.0),
        rot: Mat3::IDENTITY,
    };
    let w1 = HashMap::from([("RightHand".to_string(), hand1)]);
    let p1 = prop.evaluate_world(&w1, 800).pos;
    assert!((p1 - Vec3::new(7.0, 3.0, 0.0)).length() < 1e-3);

    prop.switch_parent(&w1, 800, None);
    let w2 = HashMap::from([(
        "RightHand".to_string(),
        Xform {
            pos: Vec3::new(-50.0, 0.0, 0.0),
            rot: Mat3::IDENTITY,
        },
    )]);
    let p2 = prop.evaluate_world(&w2, 1600).pos;
    assert!((p2 - Vec3::new(7.0, 3.0, 0.0)).length() < 1e-3);

    let mut fx = CameraFxState {
        enabled: true,
        pip_preview: true,
        ..Default::default()
    };
    fx.keys.insert(
        0,
        CameraKey {
            pos: Vec3::new(0.0, 5.0, 10.0),
            yaw: 0.0,
            pitch: 0.0,
            fov_deg: 70.0,
        },
    );
    fx.shakes.push(ShakeEvent {
        tick: 0,
        duration_frames: 5,
        intensity: 1.5,
        frequency: 20.0,
        seed: 1,
        decay: crate::bee_animate::extras::ShakeDecay::FadeOut,
        roll: 0.35,
    });
    fx.impacts.push(ImpactEvent {
        tick: 0,
        duration_frames: 2,
        style: ImpactStyle::WhiteFlash,
        intensity: 0.85,
        fade_out: true,
        tint: [255, 214, 92],
    });
    let ec = evaluate_camera_fx(&fx, 80, 30).expect("camera eval");
    assert!(ec.shake.length() > 0.0);
    assert_eq!(ec.impact.map(|(s, _, _)| s), Some(ImpactStyle::WhiteFlash));
}

#[test]
fn scene_overrides_interpolate_without_changing_place_data() {
    use super::project::{SceneTrack, Values};
    let mut d = rustudio_core::doc::Document::new_place();
    let r = d.find_child(d.dom.root_ref(), "Lighting").unwrap();
    let original = d.prop(r, "Brightness");
    let revision = d.place_revision;
    let tr = SceneTrack {
        target: r,
        property: "Brightness".into(),
        keys: [(0, Values::Scalar(1.)), (2400, Values::Scalar(3.))].into(),
    };
    tr.apply(&mut d, 1200);
    assert_eq!(
        d.visual_prop(r, "Brightness"),
        Some(rbx_dom_weak::types::Variant::Float32(2.))
    );
    assert_eq!(d.prop(r, "Brightness"), original);
    tr.clear(&mut d);
    assert_eq!(d.visual_prop(r, "Brightness"), original);
    assert_eq!(revision, d.place_revision);
}

#[test]
fn camera_easing_and_wrap_take_shortest_yaw_path() {
    let mut fx = CameraFxState::default();
    for (tick, angle) in [(0, 179.0f32), (2400, -179.)] {
        fx.keys.insert(
            tick,
            CameraKey {
                pos: Vec3::X * tick as f32,
                yaw: angle.to_radians(),
                pitch: 0.,
                fov_deg: 60.,
            },
        );
    }
    let mid = evaluate_camera_fx(&fx, 1200, 30).unwrap();
    assert!((mid.yaw.abs() - std::f32::consts::PI).abs() < 0.001);
    fx.easing.insert(0, [0., 0.]);
    assert!((evaluate_camera_fx(&fx, 1200, 30).unwrap().pos.x - 300.).abs() < 0.001);
}

#[test]
fn object_particle_and_post_effect_keys_round_trip_and_clear() {
    use super::{
        project::{SceneTrack, Values},
        BeeAnimatePlugin,
    };
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_core::doc::{self, Document};
    let mut doc = Document::new_place();
    let part = doc.insert(doc.workspace().unwrap(), InstanceBuilder::new("Part"));
    let emitter = doc.insert(part, InstanceBuilder::new("ParticleEmitter"));
    let light = doc.find_child(doc.dom.root_ref(), "Lighting").unwrap();
    let blur = doc.insert(light, InstanceBuilder::new("BlurEffect"));
    let mut bee = BeeAnimatePlugin::default();
    for (target, property) in [(emitter, "Rate"), (blur, "Size")] {
        bee.project.tracks.push(SceneTrack {
            target,
            property: property.into(),
            keys: [(0, Values::Scalar(4.)), (2400, Values::Scalar(16.))].into(),
        });
    }
    let key = |x| {
        Values::Transform(Xform {
            pos: Vec3::new(x, 1., 0.),
            rot: Mat3::IDENTITY,
        })
    };
    bee.project.tracks.push(SceneTrack {
        target: part,
        property: "CFrame".into(),
        keys: [(0, key(0.)), (2400, key(4.))].into(),
    });
    let data = bee.encode(&doc).unwrap();
    bee.decode(&mut doc, &data).unwrap();
    bee.inner.state.playback.playhead = 1200;
    bee.step_all(&mut doc, None);
    assert_eq!(doc.visual_part_cframes[&part].pos.x, 2.);
    assert_eq!(doc::f32_of(doc.visual_prop(emitter, "Rate")), Some(10.));
    assert_eq!(doc::f32_of(doc.visual_prop(blur, "Size")), Some(10.));
    bee.release(&mut doc);
    assert!(!doc.visual_part_cframes.contains_key(&part));
    assert_eq!(doc.visual_prop(emitter, "Rate"), doc.prop(emitter, "Rate"));
    assert_eq!(doc.visual_prop(blur, "Size"), doc.prop(blur, "Size"));
}

#[test]
fn retime_keeps_existing_keys_at_a_collision() {
    let mut keys = std::collections::BTreeMap::from([(0, "first"), (2400, "last")]);
    assert!(!super::project::move_key(&mut keys, 0, 2400));
    assert_eq!(keys[&0], "first");
    assert_eq!(keys[&2400], "last");
    assert!(super::project::move_key(&mut keys, 0, 1200));
    assert_eq!(keys[&1200], "first");
}

fn fragment_clip() -> EditorState {
    use crate::anim_editor::event_preview::Fragment;
    let mut state = test_ace_state();
    let data = state.animation_data.as_mut().unwrap();
    data.metadata.frame_rate = 30;
    data.add_event(480, "Step", "Left");
    data.add_event(960, "Step", "Right");
    data.add_event(1440, "Land", "Floor");
    let scripts = &mut state
        .event_preview
        .get_or_insert_with(Default::default)
        .settings
        .scripts;
    scripts.insert(
        "Step".into(),
        Fragment::loaded(
            r#"
assert(not testing and not reverse and not scrub)
assert(track:IsA("AnimationTrack") and name == "Step")
assert(frame == math.round(seconds * 30))
rig:SetAttribute("Hits", rig:GetAttribute("Hits") .. parameter .. frame)
"#
            .to_owned(),
        ),
    );
    scripts.insert(
        "Land".into(),
        Fragment::loaded("rig:SetAttribute('Landed', parameter)".into()),
    );
    state
}

#[test]
fn live_module_sync_preserves_helpers_relinks_and_respects_undo() {
    use super::live::sync;
    use rbx_dom_weak::{types::Variant, ustr, InstanceBuilder};
    let mut doc = rustudio_core::doc::Document::new_place();
    let parent = doc
        .find_child(doc.dom.root_ref(), "ReplicatedStorage")
        .unwrap();
    let unrelated = doc.insert(
        parent,
        InstanceBuilder::new("ModuleScript")
            .with_name("TestClip_Anim")
            .with_property("Source", "return 7".to_owned()),
    );
    let mut state = fragment_clip();
    sync(&mut doc, &mut state, false).unwrap();
    let r = state.event_preview.as_ref().unwrap().link.handle.unwrap();
    assert_ne!(r, unrelated);
    assert_eq!(doc.dom.get_by_ref(r).unwrap().name, "TestClip_Anim_2");
    let src = state.event_preview.as_ref().unwrap().link.source.clone();
    let edited = format!(
        "local function shared() return 42 end\n{}",
        src.replace("rig:SetAttribute('Landed', parameter)", "return shared()")
    );
    doc.set_props(
        "Edit",
        vec![(r, ustr("Source"), Variant::String(edited.clone()))],
        None,
    );
    sync(&mut doc, &mut state, false).unwrap();
    let p = state.event_preview.as_mut().unwrap();
    assert_eq!(p.settings.scripts["Land"].source, "return shared()");
    assert!(!p.settings.scripts["Land"].enabled);
    p.draft = Some(p.settings.clone());
    p.draft
        .as_mut()
        .unwrap()
        .scripts
        .get_mut("Step")
        .unwrap()
        .source = "return shared() + 1".into();
    p.commit(&state.animation_data.as_ref().unwrap().events);
    assert_eq!(sync(&mut doc, &mut state, true).unwrap(), Some(r));
    let lua = mlua::Lua::new();
    let source = &state.event_preview.as_ref().unwrap().link.source;
    let module = lua.load(source).eval::<mlua::Table>().unwrap();
    let f = module.get::<mlua::Table>("Fragments").unwrap();
    assert_eq!(
        f.get::<mlua::Function>("Land")
            .unwrap()
            .call::<i32>(())
            .unwrap(),
        42
    );
    assert_eq!(
        f.get::<mlua::Function>("Step")
            .unwrap()
            .call::<i32>(())
            .unwrap(),
        43
    );
    doc.undo();
    sync(&mut doc, &mut state, false).unwrap();
    assert_eq!(doc.prop(r, "Source"), Some(Variant::String(edited)));
    state.event_preview = None;
    assert_eq!(sync(&mut doc, &mut state, true).unwrap(), Some(r));
    assert_eq!(
        state.event_preview.as_ref().unwrap().settings.scripts["Land"].source,
        "return shared()"
    );
    assert_eq!(
        doc.prop(unrelated, "Source"),
        Some(Variant::String("return 7".into()))
    );
}

#[test]
fn clip_module_escapes_strings_and_skips_unused_fragments() {
    use crate::anim_editor::event_preview::Fragment;
    let mut s = fragment_clip();
    let data = s.animation_data.as_mut().unwrap();
    let special = "quote\"\\\n\t🦀";
    data.metadata.name = special.into();
    data.add_event(200, special, special);
    let scripts = &mut s.event_preview.as_mut().unwrap().settings.scripts;
    scripts.insert(
        special.into(),
        Fragment::loaded("return [=[multi\nline]=]".into()),
    );
    scripts.insert("Removed".into(), Fragment::loaded("invalid code!".into()));
    let src = generate_luau_modulescript(&s).unwrap();
    let lua = mlua::Lua::new();
    let module = lua.load(&src).eval::<mlua::Table>().unwrap();
    assert_eq!(module.get::<String>("Name").unwrap(), special);
    let fragments = module.get::<mlua::Table>("Fragments").unwrap();
    assert!(!fragments.contains_key("Removed").unwrap());
    assert_eq!(
        fragments
            .get::<mlua::Function>(special)
            .unwrap()
            .call::<String>(())
            .unwrap(),
        "multi\nline"
    );
}

#[test]
fn clip_module_binds_real_animation_track_without_duplicate_listeners() {
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_engine::runtime::{RunMode, World};
    let mut doc = rustudio_core::doc::Document::new_place();
    super::live::sync(&mut doc, &mut fragment_clip(), false).unwrap();
    let server = doc
        .find_child(doc.dom.root_ref(), "ServerScriptService")
        .unwrap();
    let source = r#"
local clip = require(game:GetService("ReplicatedStorage").TestClip_Anim)
local rig = Instance.new("Model", workspace)
rig:SetAttribute("Hits", "")
local animator = Instance.new("Animator", Instance.new("AnimationController",rig))
local root = Instance.new("Part",rig)
root.Name = "Root"
local limb = Instance.new("Part",rig)
limb.Name = "Limb"
local motor = Instance.new("Motor6D",root)
motor.Part0 = root
motor.Part1 = limb
local seq = Instance.new("KeyframeSequence")
seq.Loop = false
for i = 0,4 do
    local k = Instance.new("Keyframe",seq)
    k.Time = i/5
    local pose = Instance.new("Pose",k)
    pose.Name = "Root"
    Instance.new("Pose",pose).Name = "Limb"
    if i > 0 and i < 4 then
        local m = Instance.new("KeyframeMarker",k)
        m.Name = if i == 3 then "Land" else "Step"
        m.Value = ({"Left","Right","Floor"})[i]
    end
end
local a = Instance.new("Animation")
a.AnimationId = __rs_lua_methods.RegisterAnimationClip(nil,seq)
local track = animator:LoadAnimation(a)
local previous = clip.Bind(track,rig)
local disconnect = clip.Bind(track,rig)
previous()
track:Play(0)
task.wait(1)
assert(rig:GetAttribute("Hits") == "Left6Right12",rig:GetAttribute("Hits"))
assert(rig:GetAttribute("Landed") == "Floor")
disconnect()
disconnect()
track:Play(0)
task.wait(1)
assert(rig:GetAttribute("Hits") == "Left6Right12")
print("bee-clip-bind-pass")
"#;
    let run = doc.insert(
        server,
        InstanceBuilder::new("Script").with_property("Source", source.to_owned()),
    );
    rustudio_engine::globals_parity::show_internals(true);
    let rt = crate::studio_hooks::new_runtime().unwrap();
    rt.enter(World::new(doc, RunMode::Run));
    rt.bind_globals().unwrap();
    rt.run_script(run);
    let rs = {
        let world = rt.world_mut().unwrap();
        world
            .d()
            .find_child(world.d().dom.root_ref(), "RunService")
            .unwrap()
    };
    for _ in 0..180 {
        rt.fire(rs, "PreAnimation", vec![mlua::Value::Number(1.0 / 60.0)]);
        rt.step(1. / 60.);
    }
    let output = rt.leave().output;
    rustudio_engine::globals_parity::show_internals(false);
    assert!(
        output.iter().any(|(_, s)| s.contains("bee-clip-bind-pass")),
        "{output:?}"
    );
}

#[test]
fn live_module_survives_place_round_trip() {
    use crate::anim_editor::serialization;
    use rustudio_core::doc::Document;
    let mut doc = Document::new_place();
    let mut state = fragment_clip();
    let ws = doc.workspace().unwrap();
    serialization::to_keyframe_sequence(&mut doc, ws, state.animation_data.as_ref().unwrap(), None);
    super::live::sync(&mut doc, &mut state, false).unwrap();
    for xml in [false, true] {
        let bytes = doc.encode_all(xml).unwrap();
        let mut loaded = Document::from_place_bytes(&bytes, "test.rbxl".into()).unwrap();
        let seq = loaded
            .find_named(loaded.workspace().unwrap(), "TestClip")
            .unwrap();
        let clip = serialization::from_keyframe_sequence(&loaded, seq, 30).unwrap();
        assert_eq!(
            clip.metadata.guid,
            state.animation_data.as_ref().unwrap().metadata.guid,
            "xml={xml} {:?}",
            loaded.prop(seq, "Attributes")
        );
        let mut next = EditorState::default();
        next.animation_data = Some(clip);
        let r = loaded
            .find_named(loaded.dom.root_ref(), "TestClip_Anim")
            .unwrap();
        assert_eq!(
            super::live::sync(&mut loaded, &mut next, true).unwrap(),
            Some(r)
        );
        assert!(next.event_preview.unwrap().settings.scripts["Step"]
            .source
            .contains("Hits"));
    }
}

#[test]
fn live_module_preview_uses_shared_locals_and_refreshes_source() {
    use crate::anim_editor::event_preview::Invocation;
    use rbx_dom_weak::InstanceBuilder;
    let context = egui::Context::default();
    let mut app = crate::app::RustudioApp::new_in(
        &context,
        None,
        None,
        None,
        crate::app::Harness::test_empty(),
        false,
    );
    let ed = &mut app.ed;
    let ws = ed.game.doc.workspace().unwrap();
    let rig = ed
        .game
        .doc
        .insert(ws, InstanceBuilder::new("Model").with_name("Dancer"));
    let mut state = fragment_clip();
    super::live::sync(&mut ed.game.doc, &mut state, false).unwrap();
    let p = state.event_preview.unwrap();
    let (r, src) = p
        .link
        .preview(
            "Step",
            Some("count += 1; print('hit', count, script.Name, rig.Name)"),
        )
        .unwrap();
    let mut hit = Invocation {
        rig,
        module: Some(r),
        source: format!("local count = 0\n{src}"),
        name: "Step".into(),
        parameter: "Left".into(),
        tick: 1200,
        fps: 30,
        reverse: false,
        scrub: false,
        testing: false,
    };
    ed.run_animation_fragment(hit.clone());
    ed.run_animation_fragment(hit.clone());
    hit.source = format!("local count = 9\n{src}");
    ed.run_animation_fragment(hit);
    let log: Vec<_> = ed
        .game
        .log
        .iter()
        .map(|l| l.text.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    for n in [1, 2, 10] {
        assert!(
            log.iter()
                .any(|line| line.contains(&format!("hit {n} TestClip_Anim Dancer"))),
            "{log:?}"
        );
    }
}

#[test]
fn selected_inactive_keyframe_ghosts_respect_multi_tick_play_state_and_cap() {
    use crate::anim_editor::model::{KeyframeValue, TrackType};
    use crate::anim_editor::selection::{
        select_keyframe, select_keyframes_at_tick, selected_inactive_ghost_ticks,
    };
    use crate::anim_editor::state::{PlayState, RigJointInfo, RigJointKind};
    use crate::bee_animate::extras::{
        append_onion_and_path_lines, MotionPathConfig, OnionSkinConfig,
        MAX_SELECTED_KEYFRAME_GHOSTS,
    };
    use rbx_dom_weak::{InstanceBuilder, WeakDom};
    use rustudio_core::doc::Document;
    use rustudio_core::math::Xform;

    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let ws = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
    let model = dom.insert(ws, InstanceBuilder::new("Model").with_name("Rig"));
    let root_cf = Xform::from_orientation_deg(glam::Vec3::new(0.0, 3.0, 0.0), glam::Vec3::ZERO);
    let hrp = dom.insert(
        model,
        InstanceBuilder::new("Part")
            .with_name("HumanoidRootPart")
            .with_property("CFrame", root_cf.to_cframe()),
    );
    let torso = dom.insert(
        model,
        InstanceBuilder::new("Part")
            .with_name("UpperTorso")
            .with_property("CFrame", root_cf.to_cframe()),
    );
    let head = dom.insert(
        model,
        InstanceBuilder::new("Part")
            .with_name("Head")
            .with_property("CFrame", root_cf.to_cframe()),
    );
    let j1 = dom.insert(torso, InstanceBuilder::new("Motor6D").with_name("Waist"));
    let j2 = dom.insert(head, InstanceBuilder::new("Motor6D").with_name("Neck"));
    let doc = Document::from_play_dom(dom, "ghost_test".to_string());

    let mut state = test_ace_state();
    state.rig_cache.root_ref = Some(model);
    state.rig_cache.root_part_ref = Some(hrp);
    state.rig_cache.root_part_name = Some("HumanoidRootPart".to_string());
    state.rig_cache.root_cframe = Some(root_cf);
    state.rig_cache.rig_scale = 1.0;
    state.rig_cache.hierarchy_order = vec!["UpperTorso".into(), "Head".into()];
    state.rig_cache.part_refs.insert("HumanoidRootPart".into(), hrp);
    state.rig_cache.part_refs.insert("UpperTorso".into(), torso);
    state.rig_cache.part_refs.insert("Head".into(), head);
    state.rig_cache.joints_by_part.insert(
        "UpperTorso".into(),
        RigJointInfo {
            name: "Waist".into(),
            kind: RigJointKind::Motor6D,
            joint_ref: j1,
            part0_name: Some("HumanoidRootPart".into()),
            part1_name: "UpperTorso".into(),
            part0_ref: Some(hrp),
            part1_ref: Some(torso),
            c0: Xform::from_orientation_deg(glam::Vec3::new(0.0, 1.0, 0.0), glam::Vec3::ZERO),
            c1: Xform::from_orientation_deg(glam::Vec3::ZERO, glam::Vec3::ZERO),
        },
    );
    state.rig_cache.joints_by_part.insert(
        "Head".into(),
        RigJointInfo {
            name: "Neck".into(),
            kind: RigJointKind::Motor6D,
            joint_ref: j2,
            part0_name: Some("UpperTorso".into()),
            part1_name: "Head".into(),
            part0_ref: Some(torso),
            part1_ref: Some(head),
            c0: Xform::from_orientation_deg(glam::Vec3::new(0.0, 1.0, 0.0), glam::Vec3::ZERO),
            c1: Xform::from_orientation_deg(glam::Vec3::ZERO, glam::Vec3::ZERO),
        },
    );

    let id_xf = Xform::from_orientation_deg(glam::Vec3::ZERO, glam::Vec3::ZERO);
    for t in [0, 1200, 2400] {
        ace_ops::value_changed(
            &mut state,
            "Root",
            &["UpperTorso".into()],
            TrackType::CFrame,
            t,
            KeyframeValue::CFrame(id_xf),
            false,
        );
        ace_ops::value_changed(
            &mut state,
            "Root",
            &["Head".into()],
            TrackType::CFrame,
            t,
            KeyframeValue::CFrame(id_xf),
            false,
        );
    }

    // Selecting a single tick across multiple tracks does NOT spawn ghosts.
    state.playback.playhead = 0;
    select_keyframes_at_tick(&mut state, 1200, false);
    assert!(selected_inactive_ghost_ticks(&state, MAX_SELECTED_KEYFRAME_GHOSTS).is_empty());

    // Selecting multiple ticks spawns ghosts for all inactive ones (excluding playhead).
    select_keyframes_at_tick(&mut state, 0, true);
    select_keyframes_at_tick(&mut state, 2400, true);
    state.playback.playhead = 1200;
    assert_eq!(
        selected_inactive_ghost_ticks(&state, MAX_SELECTED_KEYFRAME_GHOSTS),
        vec![0, 2400]
    );

    // When playhead is not on any selected tick, all selected ticks are inactive ghosts.
    state.playback.playhead = 600;
    assert_eq!(
        selected_inactive_ghost_ticks(&state, MAX_SELECTED_KEYFRAME_GHOSTS),
        vec![0, 1200, 2400]
    );

    // Skeleton line ghosts draw even when Onion Skin is disabled (when Solid is false).
    let mut onion = OnionSkinConfig::default();
    onion.enabled = false;
    onion.solid = false;
    let mut lines = Vec::new();
    append_onion_and_path_lines(&state, &onion, &MotionPathConfig::default(), &doc, &mut lines);
    assert!(
        !lines.is_empty(),
        "expected skeleton ghost lines for inactive selected keyframes even with onion skin off"
    );

    // Hide selected-keyframe ghosts during active playback.
    state.playback.play_state = PlayState::Play;
    assert!(selected_inactive_ghost_ticks(&state, MAX_SELECTED_KEYFRAME_GHOSTS).is_empty());
    state.playback.play_state = PlayState::Pause;

    // Large selection (25 ticks) subsamples cleanly to MAX_SELECTED_KEYFRAME_GHOSTS keeping endpoints.
    for i in 0..25 {
        ace_ops::value_changed(
            &mut state,
            "Root",
            &["UpperTorso".into()],
            TrackType::CFrame,
            i * 80,
            KeyframeValue::CFrame(id_xf),
            false,
        );
    }
    state.selected_keyframes.clear();
    state.playback.playhead = 0;
    for i in 0..25 {
        select_keyframe(&mut state, "Root", &["UpperTorso".into()], i * 80, true);
    }
    let capped = selected_inactive_ghost_ticks(&state, MAX_SELECTED_KEYFRAME_GHOSTS);
    assert_eq!(capped.len(), MAX_SELECTED_KEYFRAME_GHOSTS);
    assert_eq!(*capped.first().unwrap(), 80);
    assert_eq!(*capped.last().unwrap(), 24 * 80);
}

#[test]
fn exported_keyframe_sequence_matches_editor_preview_in_animator() {
    use crate::anim_editor::{rig, selection::select_keyframe, serialization};
    use rbx_dom_weak::{
        types::{Enum, Variant},
        InstanceBuilder,
    };
    use rustudio_core::doc::Document;
    use rustudio_engine::runtime::{RunMode, World};

    let build_rig_doc = || {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let model = doc.insert(ws, InstanceBuilder::new("Model").with_name("ParityRig"));
        let hum = doc.insert(
            model,
            InstanceBuilder::new("Humanoid")
                .with_name("Humanoid")
                .with_property("RigType", Variant::Enum(Enum::from_u32(1)))
                .with_property("HipHeight", Variant::Float32(3.25)),
        );
        let _anim = doc.insert(hum, InstanceBuilder::new("Animator").with_name("Animator"));
        let hrp = doc.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("HumanoidRootPart")
                .with_property("Anchored", Variant::Bool(true))
                .with_property("CFrame", Variant::CFrame(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe())),
        );
        let lower = doc.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("LowerTorso")
                .with_property("CFrame", Variant::CFrame(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe())),
        );
        let upper = doc.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("UpperTorso")
                .with_property("CFrame", Variant::CFrame(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe())),
        );
        let arm = doc.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("RightUpperArm")
                .with_property("CFrame", Variant::CFrame(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe())),
        );
        let head = doc.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("Head")
                .with_property("CFrame", Variant::CFrame(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe())),
        );
        let _fc = doc.insert(head, InstanceBuilder::new("FaceControls").with_name("FaceControls"));
        let j_root = doc.insert(
            lower,
            InstanceBuilder::new("Motor6D")
                .with_name("Root")
                .with_property("Part0", Variant::Ref(hrp))
                .with_property("Part1", Variant::Ref(lower)),
        );
        let j_waist = doc.insert(
            upper,
            InstanceBuilder::new("Motor6D")
                .with_name("Waist")
                .with_property("Part0", Variant::Ref(lower))
                .with_property("Part1", Variant::Ref(upper)),
        );
        let j_shoulder = doc.insert(
            arm,
            InstanceBuilder::new("Motor6D")
                .with_name("RightShoulder")
                .with_property("Part0", Variant::Ref(upper))
                .with_property("Part1", Variant::Ref(arm)),
        );
        let j_neck = doc.insert(
            head,
            InstanceBuilder::new("Motor6D")
                .with_name("Neck")
                .with_property("Part0", Variant::Ref(upper))
                .with_property("Part1", Variant::Ref(head)),
        );
        doc.set_prop_live(model, rbx_dom_weak::ustr("PrimaryPart"), Variant::Ref(hrp));
        (doc, model, [j_root, j_waist, j_shoulder, j_neck])
    };

    let (mut editor_doc, rig_model, _) = build_rig_doc();
    let rig_cache = rig::build_rig_cache(&editor_doc, rig_model);
    assert_eq!(rig_cache.humanoid_hip_height, Some(3.25));

    let mut state = EditorState::default();
    state.active = true;
    state.frame_rate = 30;
    state.rig_cache = rig_cache.clone();
    ace_ops::create_new_animation(&mut state, "ClipPlusParity".into());

    // 1. Multi-axis 120° X -> 120° Y on RightUpperArm (tests SLERP vs rotvec lerp).
    let arm0 = Xform {
        pos: Vec3::ZERO,
        rot: Mat3::from_rotation_x(120.0_f32.to_radians()),
    };
    let arm1 = Xform {
        pos: Vec3::ZERO,
        rot: Mat3::from_rotation_y(120.0_f32.to_radians()),
    };
    write_joint_cframe(&mut state, "RightUpperArm", 0, arm0);
    write_joint_cframe(&mut state, "RightUpperArm", 2400, arm1);

    // 2. EaseOut on UpperTorso (0° -> 90° Y): must ease OUT (alpha=0.875 at t=0.5), not IN!
    write_joint_cframe(&mut state, "UpperTorso", 0, Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
    write_joint_cframe(
        &mut state,
        "UpperTorso",
        2400,
        Xform {
            pos: Vec3::ZERO,
            rot: Mat3::from_rotation_y(90.0_f32.to_radians()),
        },
    );
    select_keyframe(&mut state, "Root", &["UpperTorso".into()], 0, false);
    assert!(apply_easing_preset(&mut state, EasingPreset::EaseOut) > 0);
    let mid_torso = evaluate_joint_cframe(&state, "UpperTorso", 1200);
    let mid_torso_y = Quat::from_mat3(&mid_torso.rot).to_euler(EulerRot::YXZ).0.to_degrees();
    assert!(
        (mid_torso_y - 90.0 * 0.875).abs() < 0.5,
        "EaseOut must reach ~78.75° at t=0.5, got {mid_torso_y}°"
    );

    // 3. Elastic on LowerTorso (tests overshoot outside [0, 1]).
    write_joint_cframe(&mut state, "LowerTorso", 0, Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
    write_joint_cframe(
        &mut state,
        "LowerTorso",
        2400,
        Xform {
            pos: Vec3::new(0.0, 0.5, 0.0),
            rot: Mat3::from_rotation_z(30.0_f32.to_radians()),
        },
    );
    select_keyframe(&mut state, "Root", &["LowerTorso".into()], 0, false);
    assert!(apply_easing_preset(&mut state, EasingPreset::Elastic) > 0);

    // 4. Delayed first keyframe on Head (only at t=0.5 and t=1.0, NO key at t=0).
    write_joint_cframe(
        &mut state,
        "Head",
        1200,
        Xform {
            pos: Vec3::ZERO,
            rot: Mat3::from_rotation_y(45.0_f32.to_radians()),
        },
    );
    write_joint_cframe(
        &mut state,
        "Head",
        2400,
        Xform {
            pos: Vec3::ZERO,
            rot: Mat3::from_rotation_y(-45.0_f32.to_radians()),
        },
    );
    // Delete the auto-inserted t=0 key on Head to simulate shifting / deleting key 0.
    state
        .animation_data
        .as_mut()
        .unwrap()
        .get_track_mut("Root", &["Head".into()])
        .unwrap()
        .delete_keyframe(0);
    // Verify editor preview leaves Head at identity before its first keyframe (t=0.25).
    let pre_head = evaluate_joint_cframe(&state, "Head", 600);
    assert!(
        pre_head.rot.x_axis.distance(Vec3::X) < 1e-5
            && pre_head.rot.y_axis.distance(Vec3::Y) < 1e-5,
        "Pre-first-key pose track must evaluate to identity before first keyframe"
    );

    // 5. FACS NumberPose (verifies Float64 serialization works cleanly).
    ace_ops::value_changed(
        &mut state,
        "Root",
        &["JawDrop".into()],
        TrackType::Facs,
        1200,
        crate::anim_editor::model::KeyframeValue::Facs(0.6),
        false,
    );

    let data = state.animation_data.clone().unwrap();
    let rbxm = serialization::encode_clip_to_rbxm_bytes(&data, Some(&rig_cache))
        .expect("encode_clip_to_rbxm_bytes must succeed");

    // Verify AuthoredHipHeight persisted in the exported .rbxm.
    let decoded_dom = Document::decode(&rbxm).expect("decode exported .rbxm");
    let decoded_doc = Document::from_play_dom(decoded_dom, "check".into());
    let clip_ref = decoded_doc.dom.root().children()[0];
    assert_eq!(
        decoded_doc.prop(clip_ref, "AuthoredHipHeight"),
        Some(Variant::Float32(3.25))
    );
    let roundtrip = serialization::from_keyframe_sequence(&decoded_doc, clip_ref, 30).unwrap();
    assert_eq!(roundtrip.metadata.authored_hip_height, Some(3.25));

    // Play the exported .rbxm in a real Animator and compare Motor6D.Transform at t=0.25, 0.5, 0.75.
    let (mut play_doc, _, _) = build_rig_doc();
    let ss = play_doc
        .find_child(play_doc.dom.root_ref(), "ServerStorage")
        .unwrap();
    let src_dom = Document::decode(&rbxm).unwrap();
    let src_root = src_dom.root().children()[0];
    let exported_clip = src_dom.clone_into_external(src_root, &mut play_doc.dom);
    play_doc.dom.transfer_within(exported_clip, ss);
    play_doc.dom.get_by_ref_mut(exported_clip).unwrap().name = "ExportedClip".into();

    let sample_ticks: [(i32, f32); 3] = [(600, 0.25), (1200, 0.5), (1800, 0.75)];
    let joint_names = ["LowerTorso", "UpperTorso", "RightUpperArm", "Head"];
    let mut expected: Vec<Vec<Xform>> = Vec::new();
    for &(tick, _) in &sample_ticks {
        rig::step_rig_animation(&mut editor_doc, &rig_cache, &data, tick);
        let mut row = Vec::new();
        for &jname in &joint_names {
            let mref = rig_cache.motor6d_map[jname];
            let xf = match editor_doc.prop(mref, "Transform") {
                Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
            };
            row.push(xf);
        }
        expected.push(row);
    }

    let script_src = r#"
local rig = workspace.ParityRig
local animator = rig.Humanoid.Animator
local clip = game:GetService("ServerStorage").ExportedClip
local anim = Instance.new("Animation")
anim.AnimationId = game:GetService("AnimationClipProvider"):RegisterAnimationClip(clip)
local track = animator:LoadAnimation(anim)
local motors = {
    rig.LowerTorso.Root,
    rig.UpperTorso.Waist,
    rig.RightUpperArm.RightShoulder,
    rig.Head.Neck,
}
track:Play(0, 1, 0)
local out = {}
for _, t in ipairs({0.25, 0.5, 0.75}) do
    track.TimePosition = t
    animator:StepAnimations(0)
    local row = {}
    for _, m in ipairs(motors) do
        local c = {m.Transform:GetComponents()}
        table.insert(row, table.concat(c, ","))
    end
    table.insert(out, table.concat(row, ";"))
end
return table.concat(out, "|")
"#;
    let rt = crate::studio_hooks::new_runtime().unwrap();
    rt.enter(World::new(play_doc, RunMode::Edit));
    rt.bind_globals().unwrap();
    let chunk = rt
        .lua
        .load(script_src)
        .set_name("=kfs_export_parity")
        .into_function()
        .unwrap();
    let th = rt.lua.create_thread(chunk).unwrap();
    rustudio_engine::runtime::security::set(&th, rustudio_engine::runtime::security::PLUGIN_IDENT);
    let sampled_str: String = th.resume(()).expect("kfs_export_parity script failed");
    let _ = rt.leave();

    let rows: Vec<&str> = sampled_str.split('|').collect();
    assert_eq!(rows.len(), sample_ticks.len());
    for (ti, row) in rows.iter().enumerate() {
        let cols: Vec<&str> = row.split(';').collect();
        assert_eq!(cols.len(), joint_names.len());
        for (ji, col) in cols.iter().enumerate() {
            let v: Vec<f32> = col.split(',').map(|s| s.parse::<f32>().unwrap()).collect();
            assert_eq!(v.len(), 12);
            let actual = Xform {
                pos: Vec3::new(v[0], v[1], v[2]),
                rot: Mat3::from_cols(
                    Vec3::new(v[3], v[6], v[9]),
                    Vec3::new(v[4], v[7], v[10]),
                    Vec3::new(v[5], v[8], v[11]),
                ),
            };
            let exp = expected[ti][ji];
            assert!(
                (actual.pos - exp.pos).length() < 1e-3,
                "pos mismatch at t={} on {}: editor={:?} animator={:?}",
                sample_ticks[ti].1,
                joint_names[ji],
                exp.pos,
                actual.pos
            );
            let q_exp = Quat::from_mat3(&exp.rot).normalize();
            let q_act = Quat::from_mat3(&actual.rot).normalize();
            let dot = q_exp.dot(q_act).abs().clamp(0.0, 1.0);
            let angle_deg = (2.0 * dot.acos()).to_degrees();
            assert!(
                angle_deg < 0.25,
                "rot mismatch at t={} on {}: diff={angle_deg:.3}° (editor={q_exp:?}, animator={q_act:?})",
                sample_ticks[ti].1,
                joint_names[ji]
            );
        }
    }
}

#[test]
fn clip_plus_curve_presets_and_retime_preserve_exported_curve_animation() {
    use crate::anim_editor::{rig, serialization};
    use rbx_dom_weak::{
        types::{Enum, Variant},
        InstanceBuilder,
    };
    use rustudio_core::doc::Document;
    use rustudio_engine::runtime::{RunMode, World};

    let build_rig_doc = || {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let model = doc.insert(ws, InstanceBuilder::new("Model").with_name("CurveRig"));
        let hum = doc.insert(
            model,
            InstanceBuilder::new("Humanoid")
                .with_name("Humanoid")
                .with_property("RigType", Variant::Enum(Enum::from_u32(1))),
        );
        let _anim = doc.insert(hum, InstanceBuilder::new("Animator").with_name("Animator"));
        let hrp = doc.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("HumanoidRootPart")
                .with_property("Anchored", Variant::Bool(true))
                .with_property("CFrame", Variant::CFrame(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe())),
        );
        let head = doc.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("Head")
                .with_property("CFrame", Variant::CFrame(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe())),
        );
        let neck = doc.insert(
            head,
            InstanceBuilder::new("Motor6D")
                .with_name("Neck")
                .with_property("Part0", Variant::Ref(hrp))
                .with_property("Part1", Variant::Ref(head)),
        );
        doc.set_prop_live(model, rbx_dom_weak::ustr("PrimaryPart"), Variant::Ref(hrp));
        (doc, model, neck)
    };

    let (mut editor_doc, rig_model, neck_ref) = build_rig_doc();
    let rig_cache = rig::build_rig_cache(&editor_doc, rig_model);

    let mut state = EditorState::default();
    state.active = true;
    state.frame_rate = 30;
    state.rig_cache = rig_cache.clone();
    ace_ops::create_new_animation(&mut state, "CurvePresetClip".into());

    write_joint_cframe(&mut state, "Head", 0, Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
    write_joint_cframe(
        &mut state,
        "Head",
        1200,
        Xform {
            pos: Vec3::new(0.0, 2.0, 0.0),
            rot: Mat3::from_rotation_y(60.0_f32.to_radians()),
        },
    );
    ace_ops::promote_to_curves(&mut state);
    assert!(state.is_channel_animation());

    // Apply EaseOut in Curve mode -> must synthesize cubic ease-out slopes (y ~ 1.75 at t=0.25s).
    state.playback.playhead = 0;
    assert!(apply_easing_preset(&mut state, EasingPreset::EaseOut) > 0);
    let before_scale_mid = evaluate_joint_cframe(&state, "Head", 600);
    assert!(
        (before_scale_mid.pos.y - 2.0 * 0.875).abs() < 0.05,
        "Curve EaseOut must synthesize cubic out (expected ~1.75, got {})",
        before_scale_mid.pos.y
    );

    // Retime scale 2x -> slopes scale by 1/2 so t=1200 matches old t=600!
    assert!(retime_scale(&mut state, 2.0) > 0);
    let after_scale_mid = evaluate_joint_cframe(&state, "Head", 1200);
    assert!(
        (after_scale_mid.pos.y - before_scale_mid.pos.y).abs() < 0.02,
        "retime_scale must preserve Hermite shape: before={} after={}",
        before_scale_mid.pos.y,
        after_scale_mid.pos.y
    );

    // Retime reverse -> t=600 on reversed clip must match t=1800 on pre-reversed clip!
    let pre_rev_quarter = evaluate_joint_cframe(&state, "Head", 1800);
    assert!(retime_reverse(&mut state) > 0);
    let post_rev_quarter = evaluate_joint_cframe(&state, "Head", 600);
    assert!(
        (post_rev_quarter.pos.y - pre_rev_quarter.pos.y).abs() < 0.02,
        "retime_reverse must preserve reversed Hermite shape: expected={} got={}",
        pre_rev_quarter.pos.y,
        post_rev_quarter.pos.y
    );

    // Export CurveAnimation to .rbxm and verify Animator matches editor preview!
    let data = state.animation_data.clone().unwrap();
    let rbxm = serialization::encode_clip_to_rbxm_bytes(&data, Some(&rig_cache))
        .expect("encode CurveAnimation .rbxm");

    let (mut play_doc, _, _) = build_rig_doc();
    let ss = play_doc
        .find_child(play_doc.dom.root_ref(), "ServerStorage")
        .unwrap();
    let src_dom = Document::decode(&rbxm).unwrap();
    let src_root = src_dom.root().children()[0];
    let exported_clip = src_dom.clone_into_external(src_root, &mut play_doc.dom);
    play_doc.dom.transfer_within(exported_clip, ss);
    play_doc.dom.get_by_ref_mut(exported_clip).unwrap().name = "ExportedCurve".into();

    // Sample at 1/30s-aligned frames so Animator's 30 Hz CurveAnimation cache matches directly.
    let sample_ticks: [(i32, f32); 3] = [(480, 0.2), (1200, 0.5), (1920, 0.8)];
    let mut expected = Vec::new();
    for &(tick, _) in &sample_ticks {
        rig::step_rig_animation(&mut editor_doc, &rig_cache, &data, tick);
        let xf = match editor_doc.prop(neck_ref, "Transform") {
            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
            _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
        };
        expected.push(xf);
    }

    let script_src = r#"
local rig = workspace.CurveRig
local animator = rig.Humanoid.Animator
local clip = game:GetService("ServerStorage").ExportedCurve
local anim = Instance.new("Animation")
anim.AnimationId = game:GetService("AnimationClipProvider"):RegisterAnimationClip(clip)
local track = animator:LoadAnimation(anim)
local neck = rig.Head.Neck
track:Play(0, 1, 0)
local out = {}
for _, t in ipairs({0.2, 0.5, 0.8}) do
    track.TimePosition = t
    animator:StepAnimations(0)
    local c = {neck.Transform:GetComponents()}
    table.insert(out, table.concat(c, ","))
end
return table.concat(out, "|")
"#;
    let rt = crate::studio_hooks::new_runtime().unwrap();
    rt.enter(World::new(play_doc, RunMode::Edit));
    rt.bind_globals().unwrap();
    let chunk = rt
        .lua
        .load(script_src)
        .set_name("=curve_export_parity")
        .into_function()
        .unwrap();
    let th = rt.lua.create_thread(chunk).unwrap();
    rustudio_engine::runtime::security::set(&th, rustudio_engine::runtime::security::PLUGIN_IDENT);
    let sampled_str: String = th.resume(()).expect("curve_export_parity script failed");
    let _ = rt.leave();

    let rows: Vec<&str> = sampled_str.split('|').collect();
    assert_eq!(rows.len(), sample_ticks.len());
    for (ti, row) in rows.iter().enumerate() {
        let v: Vec<f32> = row.split(',').map(|s| s.parse::<f32>().unwrap()).collect();
        let actual = Xform {
            pos: Vec3::new(v[0], v[1], v[2]),
            rot: Mat3::from_cols(
                Vec3::new(v[3], v[6], v[9]),
                Vec3::new(v[4], v[7], v[10]),
                Vec3::new(v[5], v[8], v[11]),
            ),
        };
        let exp = expected[ti];
        assert!(
            (actual.pos - exp.pos).length() < 1e-3,
            "Curve pos mismatch at t={}: editor={:?} animator={:?}",
            sample_ticks[ti].1,
            exp.pos,
            actual.pos
        );
        let q_exp = Quat::from_mat3(&exp.rot).normalize();
        let q_act = Quat::from_mat3(&actual.rot).normalize();
        let dot = q_exp.dot(q_act).abs().clamp(0.0, 1.0);
        let angle_deg = (2.0 * dot.acos()).to_degrees();
        assert!(
            angle_deg < 0.25,
            "Curve rot mismatch at t={}: diff={angle_deg:.3}°",
            sample_ticks[ti].1
        );
    }

    // Also verify Bounce & Elastic presets synthesize interior keys in Curve mode!
    state.playback.playhead = 0;
    assert!(apply_easing_preset(&mut state, EasingPreset::Bounce) > 0);
    let pos_y = state
        .animation_data
        .as_ref()
        .unwrap()
        .get_track("Root", &["Head".into(), "Position".into(), "Y".into()])
        .unwrap();
    assert!(
        pos_y.keyframes.len() > 2,
        "Curve Bounce preset must synthesize bounce interior keyframes"
    );
}

#[test]
fn rig_model_all_modes_validate_and_undo_in_one_step() {
    use crate::anim_editor::rig;
    use crate::anim_editor::state::ValidationSeverity;
    use crate::bee_animate::rig_setup::{
        rig_model_for_animation, selection_rig_candidate, JointPivotMode, ModelRigMode,
        ModelRigOptions, RootChoice, SelectionRigCandidate,
    };
    use rbx_dom_weak::types::{Variant, Vector3};
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_core::doc::Document;
    use rustudio_core::math::{cf_inv, cf_mul};

    let mut doc = Document::new_place();
    let ws = doc.workspace().unwrap();

    // 1. Plain unrigged model with duplicate "Part" names and all parts Anchored = true
    let chest = doc.insert(ws, InstanceBuilder::new("Model").with_name("TreasureChest"));
    let p_base_cf = Xform { pos: Vec3::new(0.0, 2.0, 0.0), rot: Mat3::IDENTITY };
    let p_lid_cf = Xform {
        pos: Vec3::new(0.0, 4.0, -1.0),
        rot: Mat3::from_rotation_x(0.25),
    };
    let p_base = doc.insert(
        chest,
        InstanceBuilder::new("Part")
            .with_name("Part")
            .with_property("CFrame", Variant::CFrame(p_base_cf.to_cframe()))
            .with_property("Size", Variant::Vector3(Vector3::new(4.0, 2.0, 2.0)))
            .with_property("Anchored", Variant::Bool(true)),
    );
    let p_lid = doc.insert(
        chest,
        InstanceBuilder::new("Part")
            .with_name("Part")
            .with_property("CFrame", Variant::CFrame(p_lid_cf.to_cframe()))
            .with_property("Size", Variant::Vector3(Vector3::new(4.0, 1.0, 2.0)))
            .with_property("Anchored", Variant::Bool(true)),
    );

    doc.selection = vec![chest];
    assert!(matches!(
        selection_rig_candidate(&doc),
        Some(SelectionRigCandidate::UnriggedModel { model_ref, part_count: 2, .. }) if model_ref == chest
    ));

    let undo_before = doc.undo_len();
    let res = rig_model_for_animation(
        &mut doc,
        chest,
        &ModelRigOptions {
            mode: ModelRigMode::AllParts,
            root: RootChoice::CreateRootPart,
            pivot: JointPivotMode::ChildCenter,
            unanchor_moving_parts: true,
            fix_duplicate_names: true,
        },
    )
    .expect("rig_model_for_animation should succeed");

    assert_eq!(res.model_ref, chest);
    assert_eq!(res.motor_count, 2);
    assert_eq!(
        doc.undo_len(),
        undo_before + 1,
        "rigging a model must squash into a single undo step"
    );
    assert!(rig::is_valid_rig_candidate(&doc, chest));
    let issues = rig::validate_rig(&doc, chest);
    assert!(
        issues.is_empty(),
        "rigged model should have zero validation issues, got: {issues:?}"
    );
    assert!(
        selection_rig_candidate(&doc).is_none(),
        "valid rig must no longer show as unrigged candidate"
    );

    // Check exact world-pose preservation via Motor6D (Part0 * C0 * C1^-1 == Part1)
    let cache = rig::build_rig_cache(&doc, chest);
    let root_cf = cache.root_cframe.unwrap();
    for (part_ref, expected_cf) in [(p_base, p_base_cf), (p_lid, p_lid_cf)] {
        let name = doc.dom.get_by_ref(part_ref).unwrap().name.clone();
        let j = cache.joints_by_part.get(&name).expect("part must have joint");
        let solved = cf_mul(&cf_mul(&root_cf, &j.c0), &cf_inv(&j.c1));
        assert!(
            (solved.pos - expected_cf.pos).length() < 1e-4,
            "pos drift on {name}: {:?} vs {:?}",
            solved.pos,
            expected_cf.pos
        );
    }

    // Single Ctrl+Z reverts the entire rig setup cleanly!
    assert!(doc.undo().is_some());
    assert!(!rig::is_valid_rig_candidate(&doc, chest));
    assert_eq!(doc.dom.get_by_ref(p_base).unwrap().name, "Part");
    assert_eq!(doc.dom.get_by_ref(p_lid).unwrap().name, "Part");

    // 2. SubModelsAsLimbs mode
    let mech = doc.insert(ws, InstanceBuilder::new("Model").with_name("Mech"));
    let arm_sub = doc.insert(mech, InstanceBuilder::new("Model").with_name("LeftArm"));
    let _a1 = doc.insert(
        arm_sub,
        InstanceBuilder::new("Part")
            .with_name("Part")
            .with_property("Anchored", Variant::Bool(true)),
    );
    let _a2 = doc.insert(
        arm_sub,
        InstanceBuilder::new("Part")
            .with_name("Part")
            .with_property("Anchored", Variant::Bool(true)),
    );
    let leg_sub = doc.insert(mech, InstanceBuilder::new("Model").with_name("LeftLeg"));
    let _l1 = doc.insert(
        leg_sub,
        InstanceBuilder::new("Part")
            .with_name("Part")
            .with_property("Anchored", Variant::Bool(true)),
    );
    let sub_res = rig_model_for_animation(
        &mut doc,
        mech,
        &ModelRigOptions {
            mode: ModelRigMode::SubModelsAsLimbs,
            root: RootChoice::CreateRootPart,
            pivot: JointPivotMode::Midpoint,
            unanchor_moving_parts: true,
            fix_duplicate_names: true,
        },
    )
    .expect("SubModelsAsLimbs rig should succeed");
    assert_eq!(sub_res.motor_count, 2, "one Motor6D per sub-model");
    assert!(
        rig::validate_rig(&doc, mech)
            .iter()
            .all(|i| i.severity != ValidationSeverity::Error)
    );

    // 3. WholeModel mode
    let prop = doc.insert(ws, InstanceBuilder::new("Model").with_name("Crate"));
    doc.insert(prop, InstanceBuilder::new("Part").with_name("BoxA"));
    doc.insert(prop, InstanceBuilder::new("Part").with_name("BoxB"));
    let whole_res = rig_model_for_animation(
        &mut doc,
        prop,
        &ModelRigOptions {
            mode: ModelRigMode::WholeModel,
            ..Default::default()
        },
    )
    .expect("WholeModel rig should succeed");
    assert_eq!(whole_res.motor_count, 1);
    assert!(rig::validate_rig(&doc, prop).is_empty());

    // 4. Standalone Accessory gets wrapped into a Model rig cleanly
    let solo_acc = doc.insert(ws, InstanceBuilder::new("Accessory").with_name("MagicHat"));
    doc.insert(solo_acc, InstanceBuilder::new("Part").with_name("Handle"));
    let acc_res = rig_model_for_animation(&mut doc, solo_acc, &ModelRigOptions::default())
        .expect("standalone accessory rig should succeed");
    assert_eq!(doc.class_of(acc_res.model_ref).as_deref(), Some("Model"));
    assert!(rig::validate_rig(&doc, acc_res.model_ref).is_empty());
}

#[test]
fn animate_accessory_preserves_pose_handles_duplicates_and_reverts() {
    use crate::anim_editor::rig;
    use crate::bee_animate::rig_setup::{
        accessory_runtime_luau, animate_accessory, revert_accessory_to_weld, scan_rig_accessories,
        AccessoryAnimStatus, JointPivotMode,
    };
    use rbx_dom_weak::types::Variant;
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_core::doc::Document;
    use rustudio_core::math::{cf_inv, cf_mul};

    let mut doc = Document::new_place();
    let ws = doc.workspace().unwrap();
    let rig_model = doc.insert(ws, InstanceBuilder::new("Model").with_name("Dummy"));
    doc.insert(rig_model, InstanceBuilder::new("Humanoid").with_name("Humanoid"));
    let hrp_cf = Xform { pos: Vec3::new(0.0, 3.0, 0.0), rot: Mat3::IDENTITY };
    let head_cf = Xform { pos: Vec3::new(0.0, 5.0, 0.0), rot: Mat3::IDENTITY };
    let hrp = doc.insert(
        rig_model,
        InstanceBuilder::new("Part")
            .with_name("HumanoidRootPart")
            .with_property("CFrame", Variant::CFrame(hrp_cf.to_cframe()))
            .with_property("Anchored", Variant::Bool(true)),
    );
    let head = doc.insert(
        rig_model,
        InstanceBuilder::new("Part")
            .with_name("Head")
            .with_property("CFrame", Variant::CFrame(head_cf.to_cframe())),
    );
    doc.insert(
        head,
        InstanceBuilder::new("Motor6D")
            .with_name("Neck")
            .with_property("Part0", Variant::Ref(hrp))
            .with_property("Part1", Variant::Ref(head))
            .with_property("C0", Variant::CFrame(Xform { pos: Vec3::new(0.0, 2.0, 0.0), rot: Mat3::IDENTITY }.to_cframe()))
            .with_property("C1", Variant::CFrame(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe())),
    );

    // Helper: create an Accessory welded to Head using Roblox's Part0=Handle, Part1=Head AccessoryWeld!
    let add_welded_acc = |doc: &mut Document, name: &str, weld_c0: Xform, weld_c1: Xform| -> (Ref, Ref, Xform) {
        let acc = doc.insert(rig_model, InstanceBuilder::new("Accessory").with_name(name));
        // Since Head = Handle * weld_c0 * weld_c1^-1  ==>  Handle = Head * weld_c1 * weld_c0^-1
        let handle_cf = cf_mul(&cf_mul(&head_cf, &weld_c1), &cf_inv(&weld_c0));
        let handle = doc.insert(
            acc,
            InstanceBuilder::new("Part")
                .with_name("Handle")
                .with_property("CFrame", Variant::CFrame(handle_cf.to_cframe())),
        );
        doc.insert(
            handle,
            InstanceBuilder::new("Weld")
                .with_name("AccessoryWeld")
                .with_property("Part0", Variant::Ref(handle))
                .with_property("Part1", Variant::Ref(head))
                .with_property("C0", Variant::CFrame(weld_c0.to_cframe()))
                .with_property("C1", Variant::CFrame(weld_c1.to_cframe())),
        );
        (acc, handle, handle_cf)
    };

    let (hat, hat_handle, hat_cf) = add_welded_acc(
        &mut doc,
        "Fedora",
        Xform { pos: Vec3::new(0.0, -0.4, 0.1), rot: Mat3::from_rotation_y(0.3) },
        Xform { pos: Vec3::new(0.0, 0.6, 0.0), rot: Mat3::IDENTITY },
    );
    let (crown, crown_handle, crown_cf) = add_welded_acc(
        &mut doc,
        "Crown",
        Xform { pos: Vec3::new(0.0, -0.2, 0.0), rot: Mat3::IDENTITY },
        Xform { pos: Vec3::new(0.0, 1.1, 0.0), rot: Mat3::IDENTITY },
    );

    let scanned = scan_rig_accessories(&doc, rig_model);
    assert_eq!(scanned.len(), 2);
    assert!(matches!(scanned[0].status, AccessoryAnimStatus::Welded { .. }));
    assert!(matches!(scanned[1].status, AccessoryAnimStatus::Welded { .. }));

    // Animate first accessory -> keeps "Handle" name and preserves exact world pose!
    let r1 = animate_accessory(&mut doc, rig_model, hat, None, JointPivotMode::AttachmentPoint)
        .expect("animate Fedora");
    assert_eq!(r1.part1_name, "Handle");
    assert!(r1.renamed_from.is_none());

    // Animate second accessory -> detects duplicate "Handle" and auto-renames cleanly!
    let r2 = animate_accessory(&mut doc, rig_model, crown, None, JointPivotMode::AttachmentPoint)
        .expect("animate Crown");
    assert_ne!(r2.part1_name, "Handle");
    assert!(r2.part1_name.contains("Crown"));
    assert_eq!(r2.renamed_from.as_deref(), Some("Handle"));

    // Both accessories must pass full rig validation and match their exact rest poses!
    assert!(rig::validate_rig(&doc, rig_model).is_empty());
    let cache = rig::build_rig_cache(&doc, rig_model);
    for (part_name, expected) in [(&r1.part1_name, hat_cf), (&r2.part1_name, crown_cf)] {
        let j = cache.joints_by_part.get(part_name).expect("accessory joint");
        let solved = cf_mul(&cf_mul(&head_cf, &j.c0), &cf_inv(&j.c1));
        assert!(
            (solved.pos - expected.pos).length() < 1e-4,
            "accessory {part_name} drifted: {:?} vs {:?}",
            solved.pos,
            expected.pos
        );
    }

    // Runtime Luau helper includes both accessories
    let scanned_after = scan_rig_accessories(&doc, rig_model);
    let luau = accessory_runtime_luau(&scanned_after);
    assert!(luau.contains("[\"Fedora\"] = \"Handle\""));
    assert!(luau.contains("[\"Crown\"] = "));

    // Revert Fedora back to AccessoryWeld -> removes Motor6D and restores Weld!
    revert_accessory_to_weld(&mut doc, rig_model, hat).expect("revert Fedora");
    let scanned_rev = scan_rig_accessories(&doc, rig_model);
    let fed = scanned_rev.iter().find(|a| a.acc_ref == hat).unwrap();
    assert!(matches!(fed.status, AccessoryAnimStatus::Welded { .. }));
    assert!(doc.dom.get_by_ref(hat_handle).is_some());
    assert!(doc.dom.get_by_ref(crown_handle).is_some());
}

#[test]
fn attach_external_model_custom_joint_cycles_and_real_animator_playback() {
    use crate::anim_editor::{rig, serialization};
    use crate::bee_animate::rig_setup::{
        attach_to_rig, create_custom_motor6d, reparent_motor6d, rig_model_for_animation,
        set_motor_pivot, JointPivotMode, ModelRigMode, ModelRigOptions, RootChoice,
    };
    use rbx_dom_weak::types::Variant;
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_core::doc::Document;
    use rustudio_engine::runtime::{RunMode, World};

    let mut doc = Document::new_place();
    let ws = doc.workspace().unwrap();

    // Build a plain unrigged Door model and rig it in 1 call
    let door = doc.insert(ws, InstanceBuilder::new("Model").with_name("Door"));
    let panel = doc.insert(
        door,
        InstanceBuilder::new("Part")
            .with_name("Panel")
            .with_property(
                "CFrame",
                Variant::CFrame(Xform { pos: Vec3::new(2.0, 4.0, 0.0), rot: Mat3::IDENTITY }.to_cframe()),
            )
            .with_property("Anchored", Variant::Bool(true)),
    );
    let res = rig_model_for_animation(
        &mut doc,
        door,
        &ModelRigOptions {
            mode: ModelRigMode::AllParts,
            root: RootChoice::CreateRootPart,
            pivot: JointPivotMode::ChildCenter,
            unanchor_moving_parts: true,
            fix_duplicate_names: true,
        },
    )
    .expect("rig Door");

    // Attach an external multi-part HandleModel onto the Door's Panel!
    let knob_model = doc.insert(ws, InstanceBuilder::new("Model").with_name("Knob"));
    let knob_base = doc.insert(
        knob_model,
        InstanceBuilder::new("Part")
            .with_name("KnobBase")
            .with_property(
                "CFrame",
                Variant::CFrame(Xform { pos: Vec3::new(3.0, 4.0, 0.5), rot: Mat3::IDENTITY }.to_cframe()),
            )
            .with_property("Anchored", Variant::Bool(true)),
    );
    let _knob_cap = doc.insert(
        knob_model,
        InstanceBuilder::new("Part")
            .with_name("KnobCap")
            .with_property(
                "CFrame",
                Variant::CFrame(Xform { pos: Vec3::new(3.0, 4.0, 0.8), rot: Mat3::IDENTITY }.to_cframe()),
            )
            .with_property("Anchored", Variant::Bool(true)),
    );
    let att = attach_to_rig(
        &mut doc,
        door,
        knob_model,
        panel,
        false,
        JointPivotMode::ChildCenter,
    )
    .expect("attach Knob to Panel");
    assert_eq!(att.part1_name, "KnobBase");
    assert!(rig::validate_rig(&doc, door).is_empty());

    // Cycle protection: cannot connect KnobBase -> RootPart or Panel -> Panel!
    assert!(create_custom_motor6d(&mut doc, door, knob_base, res.root_part_ref, JointPivotMode::ChildCenter).is_err());
    assert!(create_custom_motor6d(&mut doc, door, panel, panel, JointPivotMode::ChildCenter).is_err());

    // Pivot change + reparent preserve exact world pose
    set_motor_pivot(&mut doc, att.motor_ref, JointPivotMode::Midpoint).expect("midpoint pivot");
    reparent_motor6d(&mut doc, door, att.motor_ref, res.root_part_ref, JointPivotMode::ChildCenter)
        .expect("reparent to root");
    assert!(rig::validate_rig(&doc, door).is_empty());

    // Key an animation on the auto-rigged model, export to .rbxm, and run it in a real Luau Animator!
    let rig_cache = rig::build_rig_cache(&doc, door);
    let mut state = EditorState::default();
    state.rig_cache = rig_cache.clone();
    state.animation_data = Some(AnimationData::new_rig_animation("OpenDoor"));
    let target_rot = Xform {
        pos: Vec3::new(0.0, 0.5, 0.0),
        rot: Mat3::from_rotation_y(std::f32::consts::FRAC_PI_2),
    };
    write_joint_cframe(&mut state, "Panel", 0, Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
    write_joint_cframe(&mut state, "Panel", 2400, target_rot);
    let data = state.animation_data.clone().unwrap();
    let rbxm = serialization::encode_clip_to_rbxm_bytes(&data, Some(&rig_cache))
        .expect("encode auto-rigged model clip");

    let ss = doc.find_child(doc.dom.root_ref(), "ServerStorage").unwrap();
    let src_dom = Document::decode(&rbxm).unwrap();
    let src_root = src_dom.root().children()[0];
    let clip_ref = src_dom.clone_into_external(src_root, &mut doc.dom);
    doc.dom.transfer_within(clip_ref, ss);
    doc.dom.get_by_ref_mut(clip_ref).unwrap().name = "OpenDoorClip".into();

    let script_src = r#"
local door = workspace.Door
local animator = door.AnimationController.Animator
local clip = game:GetService("ServerStorage").OpenDoorClip
local anim = Instance.new("Animation")
anim.AnimationId = game:GetService("AnimationClipProvider"):RegisterAnimationClip(clip)
local track = animator:LoadAnimation(anim)
local motor = door.RootPart.PanelMotor
track:Play(0, 1, 0)
track.TimePosition = 1.0
animator:StepAnimations(0)
local p = motor.Transform.Position
return string.format("%.4f,%.4f,%.4f", p.X, p.Y, p.Z)
"#;
    let rt = crate::studio_hooks::new_runtime().unwrap();
    rt.enter(World::new(doc, RunMode::Edit));
    rt.bind_globals().unwrap();
    let chunk = rt
        .lua
        .load(script_src)
        .set_name("=auto_rig_model_animator_playback")
        .into_function()
        .unwrap();
    let th = rt.lua.create_thread(chunk).unwrap();
    rustudio_engine::runtime::security::set(&th, rustudio_engine::runtime::security::PLUGIN_IDENT);
    let pos_str: String = th.resume(()).expect("auto_rig_model_animator_playback failed");
    let _ = rt.leave();
    let coords: Vec<f32> = pos_str.split(',').map(|s| s.parse::<f32>().unwrap()).collect();
    assert!(
        (coords[1] - 0.5).abs() < 1e-2,
        "Animator must drive auto-rigged Model's Motor6D.Transform.Y to 0.5, got {pos_str}"
    );
}

#[test]
fn camera_path_uses_eased_time_and_survives_project_edits() {
    use super::BeeAnimatePlugin;
    use rustudio_core::doc::Document;
    use rustudio_render::camera::Camera;

    let mut doc = Document::new_place();
    let mut bee = BeeAnimatePlugin::default();
    let fx = &mut bee.extras.camera_fx;
    fx.enabled = true;
    fx.lock_viewport = true;
    for tick in [0, 2400, 4800] {
        fx.keys.insert(
            tick,
            CameraKey {
                pos: Vec3::X * (tick as f32 / 200.),
                yaw: 0.,
                pitch: 0.,
                fov_deg: 60. + tick as f32 / 120.,
            },
        );
    }
    assert_eq!(fx.segment(2400), Some((2400, 4800)));
    assert_eq!(fx.segment(4800), Some((2400, 4800)));
    let legacy = bee.encode(&doc).unwrap();
    assert!(!String::from_utf8_lossy(&legacy).contains("path_offsets"));
    bee.decode(&mut doc, &legacy).unwrap();
    let fx = &mut bee.extras.camera_fx;
    assert_eq!(evaluate_camera_fx(fx, 1200, 30).unwrap().pos, Vec3::X * 6.);
    let offsets = [[0., 8., 0.], [0., 0., -8.]];
    fx.path_offsets.insert(0, offsets);
    for (tick, expected) in [
        (0, Vec3::ZERO),
        (1200, Vec3::new(6., 3., -3.)),
        (2400, Vec3::X * 12.),
        (3600, Vec3::X * 18.),
    ] {
        assert_eq!(evaluate_camera_fx(fx, tick, 30).unwrap().pos, expected);
    }
    fx.easing.insert(0, [0., 0.]);
    assert!(!fx.retime(0, 2400));
    assert!(fx.retime(0, 800));
    assert_eq!(fx.path_offsets.get(&800), Some(&offsets));
    assert!(!fx.path_offsets.contains_key(&0));
    assert!(bee
        .module_source(&doc)
        .unwrap()
        .contains("\"path_offsets\":{\"800\""));
    let mut loaded = BeeAnimatePlugin::default();
    let data = bee.encode(&doc).unwrap();
    loaded.decode(&mut doc, &data).unwrap();
    loaded.inner.state.playback.playhead = 1600;
    let mut cam = Camera::default();
    loaded.step_all(&mut doc, Some(&mut cam));
    // Halfway in time, ease-in puts the camera one eighth along the cubic.
    assert_eq!(cam.pos, Vec3::new(1.5, 2.296875, -0.328125));
    assert_eq!(cam.fov_deg, 62.5);
    let fx = &mut loaded.extras.camera_fx;
    fx.remove_key(800);
    assert!(fx.path_offsets.is_empty());
    assert!(fx.easing.is_empty());
    fx.path_offsets.insert(2400, offsets);
    fx.remove_key(4800);
    assert!(fx.path_offsets.is_empty());
    assert!(fx.segment(2400).is_none());
}

#[test]
fn camera_graph_midpoint_follows_drag_until_release() {
    use super::{camera_path::PathEditor, ui::BeeExtrasAction};
    use egui::{Event, PointerButton, Pos2, RawInput, Vec2};
    use rustudio_render::camera::Camera;

    let ctx = egui::Context::default();
    let mut fx = CameraFxState::default();
    let mut editor = PathEditor::default();
    let mut cam = Camera::default();
    for (tick, x) in [(0, 0.), (2400, 10.)] {
        cam.pos = Vec3::X * x;
        fx.keys.insert(tick, CameraKey::capture(&cam));
    }
    let mut frame = |events| {
        let mut output = ctx.run_ui(
            RawInput {
                events,
                ..Default::default()
            },
            |ui| {
                ui.set_width(290.);
                editor.graph(
                    ui,
                    &mut fx,
                    (0, 2400),
                    2400,
                    &mut BeeExtrasAction::default(),
                );
            },
        );
        output.textures_delta.clear();
        output
    };
    let initial = frame(vec![]);
    let center = initial
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Circle(c) if c.fill == egui::Color32::from_rgb(76, 192, 255) => {
                Some(c.center)
            }
            _ => None,
        })
        .unwrap();
    let button = |pos: Pos2, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    let end = center - Vec2::Y * 25.;
    frame(vec![Event::PointerMoved(center), button(center, true)]);
    frame(vec![Event::PointerMoved(end)]);
    frame(vec![button(end, false), Event::PointerMoved(Pos2::ZERO)]);
    let pos = evaluate_camera_fx(&fx, 1200, 30).unwrap().pos;
    assert!((pos - Vec3::new(5., 0., 1.)).length() < 0.001, "{pos:?}");
}

#[test]
fn camera_monitor_stays_inside_the_visible_mobile_view() {
    use egui::{pos2, vec2, Rect};
    for (screen, view) in [
        (vec2(375., 812.), Rect::from_min_max(pos2(8., 44.), pos2(367., 410.))),
        (vec2(812., 375.), Rect::from_min_max(pos2(390., 8.), pos2(768., 354.))),
    ] {
        let monitor = super::extras::monitor_rect(Rect::from_min_size(egui::Pos2::ZERO, screen), true, Some(view)).unwrap();
        assert!(view.contains_rect(monitor));
        assert!(!monitor.contains(view.center()));
        assert!((monitor.aspect_ratio() - 16. / 9.).abs() < 0.001);
    }
}

#[test]
fn mobile_rotation_handles_fit_in_the_exposed_scene() {
    use crate::anim_editor::{state::ToolMode, viewport_dragger::build_gizmo_handles};
    use egui::{pos2, vec2, Pos2, Rect};
    use rustudio_render::camera::Camera;
    let _mode = rustudio_core::rustudio_settings::override_ui_mode_for_thread(Some(true), Some(true));
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(320., 640.));
    let view = Rect::from_min_max(Pos2::ZERO, pos2(320., 260.));
    let mut cam = Camera::default();
    cam.ndc_offset.y = 1. - view.height() / screen.height();
    let pivot = Xform {
        pos: cam.pos + cam.forward() * 12.,
        rot: Mat3::IDENTITY,
    };
    let handles = build_gizmo_handles(screen, &cam, &pivot, ToolMode::Rotate);
    assert_eq!(handles.len(), 3);
    for (_, points) in handles {
        assert!(points.into_iter().all(|p| view.shrink(8.).contains(p)));
    }
}

#[test]
fn camera_retime_past_last_key_and_decode_clean_trailing_curve_data() {
    use super::BeeAnimatePlugin;
    use rustudio_core::doc::Document;

    let mut fx = CameraFxState::default();
    for tick in [0, 1200, 2400] {
        fx.keys.insert(
            tick,
            CameraKey {
                pos: Vec3::X * (tick as f32 / 100.),
                yaw: 0.,
                pitch: 0.,
                fov_deg: 70.,
            },
        );
    }
    let offsets = [[0., 2., 0.], [0., 2., 0.]];
    fx.path_offsets.insert(0, offsets);
    fx.easing.insert(0, [0.2, 0.8]);
    fx.path_offsets.insert(1200, [[1., 0., 0.], [1., 0., 0.]]);
    fx.easing.insert(1200, [0.1, 0.9]);

    // Retiming key 0 past the last key (2400 -> 3600) must drop its path_offsets and easing.
    assert!(fx.retime(0, 3600));
    assert!(!fx.path_offsets.contains_key(&0));
    assert!(!fx.easing.contains_key(&0));
    assert!(!fx.path_offsets.contains_key(&3600));
    assert!(!fx.easing.contains_key(&3600));
    assert!(fx.path_offsets.contains_key(&1200));
    assert!(fx.easing.contains_key(&1200));

    // Removing the last keys must also drop easing and path_offsets on the new last key.
    fx.remove_key(3600);
    fx.remove_key(2400);
    assert!(fx.path_offsets.is_empty());
    assert!(fx.easing.is_empty());

    // Project decode rejects path_offsets on the last key and non-finite or orphaned easing.
    let mut doc = Document::new_place();
    let mut bee = BeeAnimatePlugin::default();
    bee.extras.camera_fx.keys.insert(
        0,
        CameraKey {
            pos: Vec3::ZERO,
            yaw: 0.,
            pitch: 0.,
            fov_deg: 70.,
        },
    );
    bee.extras.camera_fx.keys.insert(
        2400,
        CameraKey {
            pos: Vec3::X * 10.,
            yaw: 0.,
            pitch: 0.,
            fov_deg: 70.,
        },
    );
    bee.extras.camera_fx.path_offsets.insert(2400, offsets);
    let bad_last_offset = bee.encode(&doc).unwrap();
    assert!(BeeAnimatePlugin::default()
        .decode(&mut doc, &bad_last_offset)
        .is_err());

    bee.extras.camera_fx.path_offsets.clear();
    bee.extras.camera_fx.easing.insert(1200, [0., 1.]);
    let orphan_easing = bee.encode(&doc).unwrap();
    assert!(BeeAnimatePlugin::default()
        .decode(&mut doc, &orphan_easing)
        .is_err());
}

#[test]
fn camera_move_handle_clears_bend_near_zero_and_rejects_non_finite() {
    use super::camera_path::move_handle;

    let mut fx = CameraFxState::default();
    for (tick, pos) in [(0, Vec3::ZERO), (2400, Vec3::X * 10.)] {
        fx.keys.insert(
            tick,
            CameraKey {
                pos,
                yaw: 0.,
                pitch: 0.,
                fov_deg: 70.,
            },
        );
    }

    // Bending by 0.1 and then resetting by -0.1 removes the path_offsets entry cleanly.
    move_handle(&mut fx, 0, 2, [[0.; 3]; 2], Vec3::new(0.1, 0., 0.));
    assert!(fx.path_offsets.contains_key(&0));
    let curved = fx.path_offsets[&0];
    move_handle(&mut fx, 0, 2, curved, Vec3::new(-0.1, 0., 0.));
    assert!(!fx.path_offsets.contains_key(&0));

    // Non-finite deltas must be ignored without mutating existing offsets.
    move_handle(&mut fx, 0, 0, [[0.; 3]; 2], Vec3::Y * 2.);
    let before = fx.path_offsets[&0];
    move_handle(&mut fx, 0, 0, before, Vec3::new(f32::NAN, 0., 0.));
    assert_eq!(fx.path_offsets[&0], before);
    move_handle(&mut fx, 0, 2, before, Vec3::splat(f32::INFINITY));
    assert_eq!(fx.path_offsets[&0], before);
}

#[test]
fn mobile_monitor_rect_rejects_tiny_viewports_without_overflowing() {
    use egui::{vec2, Pos2, Rect};

    let _mode =
        rustudio_core::rustudio_settings::override_ui_mode_for_thread(Some(true), Some(true));
    for tiny in [
        vec2(90., 120.),
        vec2(100., 150.),
        vec2(120., 90.),
        vec2(160., 100.),
    ] {
        let rect = Rect::from_min_size(Pos2::ZERO, tiny);
        assert!(
            super::extras::monitor_rect(rect, true, None).is_none(),
            "tiny rect {tiny:?} should not produce an overflowing monitor"
        );
    }
    for valid in [vec2(375., 812.), vec2(812., 375.), vec2(260., 220.)] {
        let rect = Rect::from_min_size(Pos2::ZERO, valid);
        if let Some(monitor) = super::extras::monitor_rect(rect, false, None) {
            assert!(
                rect.contains_rect(monitor),
                "monitor {monitor:?} overflowed {rect:?}"
            );
        }
    }
}

#[test]
fn mobile_tool_pane_renders_tabs_and_scoped_poses() {
    use super::{
        ops::{apply_pose_blended_scoped, capture_pose_snapshot, reset_pose_at_playhead},
        BeeAnimatePlugin,
    };
    use crate::plugin_host::native::NativeHostCtx;
    use egui::RawInput;
    use rustudio_core::doc::Document;
    use rustudio_render::camera::Camera;

    let _mode =
        rustudio_core::rustudio_settings::override_ui_mode_for_thread(Some(true), Some(true));
    let ctx = egui::Context::default();
    rustudio_engine::ti::install(&ctx);
    let mut doc = Document::new_place();
    let mut cam = Camera::default();
    let mut requests = Vec::new();

    let mut bee = BeeAnimatePlugin::default();
    bee.inner.state = test_ace_state();
    bee.inner.state.playback.editing_length = 2400;
    write_joint_cframe(
        &mut bee.inner.state,
        "Head",
        0,
        Xform {
            pos: Vec3::new(0.0, 2.0, 0.0),
            rot: Mat3::IDENTITY,
        },
    );
    write_joint_cframe(
        &mut bee.inner.state,
        "LeftUpperArm",
        0,
        Xform {
            pos: Vec3::new(1.0, 0.0, 0.0),
            rot: Mat3::IDENTITY,
        },
    );

    // Selected-only capture + reset only affects selected tracks.
    bee.inner.state.selected_tracks = vec![vec!["Head".to_string()]];
    let snap = capture_pose_snapshot(&bee.inner.state, "HeadOnly".into(), true);
    assert_eq!(snap.joints.len(), 1);
    assert!(snap.joints.contains_key("Head"));
    assert_eq!(reset_pose_at_playhead(&mut bee.inner.state, true), 1);
    assert!((evaluate_joint_cframe(&bee.inner.state, "Head", 0).pos.y).abs() < 1e-3);
    assert!((evaluate_joint_cframe(&bee.inner.state, "LeftUpperArm", 0).pos.x - 1.0).abs() < 1e-3);
    assert_eq!(
        apply_pose_blended_scoped(&mut bee.inner.state, &snap, 1.0, true),
        1
    );
    assert!((evaluate_joint_cframe(&bee.inner.state, "Head", 0).pos.y - 2.0).abs() < 1e-3);

    // Every contextual bottom action strip renders cleanly on mobile.
    for strip in [
        super::ui::MobileStrip::Root,
        super::ui::MobileStrip::Pose,
        super::ui::MobileStrip::Camera,
        super::ui::MobileStrip::Motion,
        super::ui::MobileStrip::Rig,
    ] {
        bee.extras.mobile_strip = strip;
        let mut host = NativeHostCtx {
            doc: &mut doc,
            cam: &mut cam,
            is_playing: false,
            play_side: None,
            interactive: false,
            requests: &mut requests,
        };
        let mut act = super::ui::BeeExtrasAction::default();
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            ui.set_width(360.0);
            bee.mobile_action_bar(ui, &mut host, &mut act);
        });
        out.textures_delta.clear();
    }
}
