use super::*;
use crate::anim_editor::{rig, state::IkMode};
use rbx_dom_weak::{types::Vector3, InstanceBuilder};

/// Same geometry as checks/parity/clip-ik.luau. The extra root has no
/// constraint, so the torso is free unless explicitly pinned.
fn arms() -> (Document, RigCache) {
    let mut doc = Document::empty();
    let dom = &mut doc.dom;
    let ws = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
    let model = dom.insert(ws, InstanceBuilder::new("Model"));
    let mut part = |name: &str, x, y, w, h| {
        dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name(name)
                .with_property(
                    "CFrame",
                    Xform {
                        pos: Vec3::new(x, y, 0.),
                        ..ident()
                    }
                    .to_cframe(),
                )
                .with_property("Size", Vector3::new(w, h, 1.)),
        )
    };
    let root = part("HumanoidRootPart", 0., 10., 1., 1.);
    let torso = part("UpperTorso", 0., 10., 2., 2.);
    let mut links = Vec::new();
    for (side, x) in [("Left", -1.5), ("Right", 1.5)] {
        let upper = part(&format!("{side}UpperArm"), x, 10.5, 1., 1.);
        let lower = part(&format!("{side}LowerArm"), x, 9.5, 1., 1.);
        let hand = part(&format!("{side}Hand"), x, 8.75, 1., 0.5);
        links.extend([
            (torso, upper, x, 1., 0.5, false),
            (upper, lower, 0., -0.5, 0.5, true),
            (lower, hand, 0., -0.5, 0.25, false),
        ]);
    }
    dom.insert(
        torso,
        InstanceBuilder::new("Motor6D")
            .with_property("Part0", root)
            .with_property("Part1", torso),
    );
    for (a, b, x, y, d, hinge) in links {
        let c0 = Xform {
            pos: Vec3::new(x, y, 0.),
            ..ident()
        }
        .to_cframe();
        let c1 = Xform {
            pos: Vec3::new(0., d, 0.),
            ..ident()
        }
        .to_cframe();
        let at0 = dom.insert(
            a,
            InstanceBuilder::new("Attachment").with_property("CFrame", c0),
        );
        let at1 = dom.insert(
            b,
            InstanceBuilder::new("Attachment").with_property("CFrame", c1),
        );
        dom.insert(
            b,
            InstanceBuilder::new("Motor6D")
                .with_property("Part0", a)
                .with_property("Part1", b)
                .with_property("C0", c0)
                .with_property("C1", c1),
        );
        dom.insert(
            b,
            InstanceBuilder::new(if hinge {
                "HingeConstraint"
            } else {
                "BallSocketConstraint"
            })
            .with_property("Attachment0", at0)
            .with_property("Attachment1", at1)
            .with_property("LimitsEnabled", true)
            .with_property("Enabled", false)
            .with_property("LowerAngle", 0f32)
            .with_property("UpperAngle", if hinge { 135f32 } else { 170f32 }),
        );
    }
    let cache = rig::build_rig_cache(&doc, model);
    (doc, cache)
}

#[test]
fn physical_ik_studio_arms() {
    for (pin, rotate) in [
        ("UpperTorso", false),
        ("LeftHand", false),
        ("LeftHand", true),
    ] {
        let (mut doc, rig) = arms();
        assert_eq!(can_use_ik(&rig), (true, false));
        let mut ik = IkState {
            enabled: true,
            mode: IkMode::FullBody,
            ..Default::default()
        };
        ik.pinned_parts
            .extend([pin.to_owned(), "RightHand".to_owned()]);
        let start = rig.starting_pose["RightHand"];
        let goal = if rotate {
            Xform {
                rot: Mat3::from_rotation_x(std::f32::consts::FRAC_PI_4),
                ..start
            }
        } else {
            Xform {
                pos: start.pos + Vec3::new(0., 0.5, -1.),
                ..start
            }
        };
        for i in 1..=20 {
            let result = solve_ik_drag(&doc, &rig, &ik, "RightHand", goal, rotate).unwrap();
            rig::preview_ik(&mut doc, &rig, &result.joint_transforms);
            let frame =
                |name: &str| rustudio_core::doc::xform_of(&doc, rig.part_refs[name]).unwrap();
            let hand = frame("RightHand");
            assert!(frame(pin).pos.distance(rig.starting_pose[pin].pos) < 1e-4);
            assert!(frame(pin).rot.abs_diff_eq(Mat3::IDENTITY, 1e-4));
            assert!(hand.pos.distance(result.actual_effector_world.pos) < 1e-4);
            // Windows Studio 0.750.0.7502041, checks/parity/clip-ik.luau.
            // Hand translation, hand X rotation (degrees), torso translation.
            let (offset, angle, torso) = match (pin, rotate, i) {
                ("UpperTorso", false, 1) => ([0., 0.00089, -0.06135], 1.23, [0.; 3]),
                ("UpperTorso", false, 5) => ([0., 0.01846, -0.27433], 4.13, [0.; 3]),
                ("UpperTorso", false, 20) => ([0., 0.15288, -0.74795], 5.52, [0.; 3]),
                ("LeftHand", false, 1) => (
                    [-0.00032, 0.01505, -0.06406],
                    1.19,
                    [0.00312, 0.0072, -0.00613],
                ),
                ("LeftHand", false, 5) => (
                    [-0.00126, 0.07742, -0.28149],
                    3.96,
                    [0.01393, 0.03221, -0.02645],
                ),
                ("LeftHand", false, 20) => (
                    [-0.00216, 0.27738, -0.73409],
                    5.23,
                    [0.03813, 0.08883, -0.06575],
                ),
                ("LeftHand", true, 1) => (
                    [0.00012, 0.00853, -0.00594],
                    33.86,
                    [-0.008, -0.0182, 0.01268],
                ),
                ("LeftHand", true, 5 | 20) => ([0.; 3], 45., [-0.01714, -0.03869, 0.0178]),
                _ => continue,
            };
            let observed = hand.pos - start.pos;
            let translation = frame("UpperTorso").pos - rig.starting_pose["UpperTorso"].pos;
            let pitch = hand.rot.y_axis.z.asin().to_degrees();
            assert!(
                observed.abs_diff_eq(Vec3::from_array(offset), 0.00002),
                "{pin} {rotate} {i}: {observed:?}"
            );
            assert!((pitch - angle).abs() < 0.01, "{pin} {rotate} {i}: {pitch}");
            assert!(
                translation.abs_diff_eq(Vec3::from_array(torso), 0.0002),
                "{pin} {rotate} {i}: {translation:?}"
            );
        }
    }
}

fn r15() -> (Document, RigCache) {
    use rustudio_engine::rig::{build_default, BodyColors, RigType, Scales};
    let mut doc = Document::empty();
    let ws = doc
        .dom
        .insert(doc.dom.root_ref(), InstanceBuilder::new("Workspace"));
    let model = doc.dom.insert(
        ws,
        build_default(
            "Clip Rig",
            RigType::R15,
            &BodyColors::default(),
            &Scales::default(),
            InstanceBuilder::new("Humanoid"),
        ),
    );
    let rig = rig::build_rig_cache(&doc, model);
    assert_eq!(can_use_ik(&rig), (true, true));
    (doc, rig)
}

#[test]
fn physical_ik_body_part_replaces_manual_pins_and_plants_both_feet() {
    let (mut doc, rig) = r15();
    let mut ik = IkState {
        enabled: true,
        mode: IkMode::BodyPart,
        ..Default::default()
    };
    ik.pinned_parts.insert("LeftHand".into());
    let arm = get_active_chain_set(&rig, &ik, Some("RightHand"));
    assert!(arm.contains("UpperTorso") && arm.contains("LowerTorso"));
    assert!(!arm.contains("LeftHand"));
    let hips = rig.starting_pose["LowerTorso"];
    let goal = Xform {
        pos: hips.pos - 0.5 * Vec3::Y,
        ..hips
    };
    let count = doc.dom.len();
    for _ in 0..5 {
        let result = solve_ik_drag(&doc, &rig, &ik, "LowerTorso", goal, false).unwrap();
        assert_eq!(result.joint_transforms.len(), 7);
        rig::preview_ik(&mut doc, &rig, &result.joint_transforms);
    }
    for name in ["LeftFoot", "RightFoot"] {
        let planted = rustudio_core::doc::xform_of(&doc, rig.part_refs[name]).unwrap();
        assert!(planted.pos.distance(rig.starting_pose[name].pos) < 1e-4);
        assert!(planted.rot.abs_diff_eq(Mat3::IDENTITY, 1e-4));
    }
    assert!(
        rustudio_core::doc::xform_of(&doc, rig.part_refs["LowerTorso"])
            .unwrap()
            .pos
            .y
            < hips.pos.y
    );
    assert_eq!(doc.dom.len(), count);
    assert!(ik.pinned_parts.contains("LeftHand"));
}

#[test]
fn physical_ik_viewport_previews_then_keys_once_and_undo_restores_clip() {
    use crate::anim_editor::{history, ops, state::ToolMode, viewport_dragger};
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Vec2};
    use rustudio_render::{camera::Camera, scene::Scene};
    let (mut doc, rig) = r15();
    let mut scene = Scene::default();
    scene.sync(&mut doc);
    let mut state = EditorState::default();
    state.rig_cache = rig;
    state.active = true;
    ops::create_new_animation(&mut state, "IK".into());
    state.ik.enabled = true;
    state.ik.pinned_parts.insert("LeftHand".into());
    state.viewport_dragger.tool = ToolMode::Move;
    state.selected_tracks = vec![vec!["RightHand".into()]];
    let before = state.animation_data.clone();
    let history_len = state.history.past.len();
    let rig = &state.rig_cache;
    let pivot =
        viewport_dragger::compute_joint_pivot(&doc, &scene, rig, "RightHand", true).unwrap();
    let mut cam = Camera::default();
    cam.pos = pivot.pos + Vec3::Z * 10.;
    cam.yaw = 0.;
    cam.pitch = 0.;
    let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(800., 600.));
    let ctx = egui::Context::default();
    let handles = viewport_dragger::build_gizmo_handles(rect, &cam, &pivot, ToolMode::Move);
    let arrow = &handles[0].1;
    let start = arrow[0].lerp(arrow[1], 0.5);
    let end = start + Vec2::X / cam.world_per_px(rect, pivot.pos);
    let hand = rig.part_refs["RightHand"];
    let original = rig.starting_pose["RightHand"];
    for (pos, button) in [
        (start, Some(true)),
        (end, None),
        (end, None),
        (end, Some(false)),
    ] {
        let mut raw = RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        };
        raw.events.push(Event::PointerMoved(pos));
        if let Some(pressed) = button {
            raw.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
        let mut output = ctx.run_ui(raw, |ui| {
            let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
            viewport_dragger::handle_viewport_interaction(
                ui.ctx(),
                ui.painter(),
                rect,
                &resp,
                &cam,
                &scene,
                &mut doc,
                &mut state,
                None,
                None,
            );
        });
        output.textures_delta.clear();
        if button != Some(false) {
            assert_eq!(state.animation_data, before);
            assert_eq!(state.history.past.len(), history_len);
        }
        if button.is_none() {
            assert!(rustudio_core::doc::xform_of(&doc, hand).unwrap().pos.x > original.pos.x);
        }
    }
    assert_eq!(state.history.past.len(), history_len + 1);
    let data = state.animation_data.as_ref().unwrap();
    for name in [
        "LeftHand",
        "LeftUpperArm",
        "RightHand",
        "UpperTorso",
        "LowerTorso",
    ] {
        assert!(
            data.get_track("Root", &[name.to_owned()])
                .unwrap()
                .count_keyframes()
                > 0
        );
    }
    let preview = rustudio_core::doc::xform_of(&doc, hand).unwrap();
    rig::step_rig_animation(&mut doc, &state.rig_cache, data, state.playback.playhead);
    assert!(
        preview
            .pos
            .distance(rustudio_core::doc::xform_of(&doc, hand).unwrap().pos)
            < 1e-4
    );
    assert!(history::undo(&mut state));
    assert_eq!(state.animation_data, before);
}

#[test]
fn physical_ik_upgraded_r15_uses_existing_constraints() {
    let (mut doc, rig) = r15();
    let model = rig.root_ref.unwrap();
    assert_eq!(rustudio_engine::rig::upgrade_rig(&mut doc.dom, model), 15);
    let rig = rig::build_rig_cache(&doc, model);
    assert_eq!(can_use_ik(&rig), (true, false));
    let mut ik = IkState {
        enabled: true,
        ..Default::default()
    };
    ik.pinned_parts.insert("LeftHand".into());
    let start = rig.starting_pose["RightHand"];
    let target = Xform {
        pos: start.pos + Vec3::new(0., 0.5, -1.),
        ..start
    };
    let result = solve_ik_drag(&doc, &rig, &ik, "RightHand", target, false).unwrap();
    assert_eq!(result.joint_transforms.len(), 8);
    rig::preview_ik(&mut doc, &rig, &result.joint_transforms);
    let frame = |name: &str| rustudio_core::doc::xform_of(&doc, rig.part_refs[name]).unwrap();
    assert!(
        frame("LeftHand")
            .pos
            .distance(rig.starting_pose["LeftHand"].pos)
            < 1e-4
    );
    assert!(frame("RightHand").pos.z < start.pos.z);
    assert!(
        frame("LowerTorso")
            .pos
            .distance(rig.starting_pose["LowerTorso"].pos)
            > 1e-4
    );
}

#[test]
fn physical_ik_rejects_incomplete_attachment_pairs() {
    let (mut doc, rig) = r15();
    let missing = doc
        .find_named(rig.part_refs["RightHand"], "RightWristRigAttachment")
        .unwrap();
    doc.dom.destroy(missing);
    let rig = rig::build_rig_cache(&doc, rig.root_ref.unwrap());
    assert_eq!(can_use_ik(&rig), (false, false));
}

#[test]
fn physical_ik_first_update_matches_studio_free_cube() {
    use rustudio_physics::ik::IkDragger;
    let mut doc = Document::empty();
    let ws = doc
        .dom
        .insert(doc.dom.root_ref(), InstanceBuilder::new("Workspace"));
    let cube = doc.dom.insert(
        ws,
        InstanceBuilder::new("Part")
            .with_property("Size", Vector3::new(1., 1., 1.))
            .with_property("CFrame", ident().to_cframe())
            .with_property("CanCollide", false),
    );
    let target = Xform {
        pos: Vec3::X,
        rot: Mat3::from_rotation_x(std::f32::consts::FRAC_PI_4),
    };
    // First IKMoveTo call per preset, with no articulated constraints.
    for (stiffness, x, angle) in [(0.01, 0.14854224, 0.47978), (0.7, 1., 33.58465)] {
        let mut dragger = IkDragger::with_terrain(&doc, &[cube], Vec3::ZERO, None);
        let moved = dragger.move_clip_to(target, stiffness, stiffness);
        assert_eq!(moved.len(), 1);
        let pose = moved[0].1;
        let pitch = pose.rot.y_axis.z.asin().to_degrees();
        assert!((pose.pos.x - x).abs() < 1e-6, "x = {}", pose.pos.x);
        assert!((pitch - angle).abs() < 0.0001, "pitch = {pitch}");
    }
}

fn classic_rig() -> (Document, RigCache, IkState) {
    use rustudio_engine::rig::{build_default, BodyColors, RigType, Scales};
    let mut doc = Document::empty();
    let ws = doc
        .dom
        .insert(doc.dom.root_ref(), InstanceBuilder::new("Workspace"));
    let model = doc.dom.insert(
        ws,
        build_default(
            "Rig",
            RigType::R6,
            &BodyColors::default(),
            &Scales::default(),
            InstanceBuilder::new("Humanoid"),
        ),
    );
    let rig = rig::build_rig_cache(&doc, model);
    assert_eq!(can_use_ik(&rig), (true, true));
    let ik = IkState {
        enabled: true,
        mode: IkMode::BodyPart,
        ..Default::default()
    };
    (doc, rig, ik)
}

#[test]
fn r6_hidden_knees_match_blender_and_plant_feet() {
    let (mut doc, mut rig, ik) = classic_rig();
    // Also exercise the offset pivots and rotated C0/C1 of classic Roblox hips.
    for (name, sign) in [("Right Leg", 1.), ("Left Leg", -1.)] {
        let j = rig.joints_by_part.get_mut(name).unwrap();
        let rot = Mat3::from_rotation_y(sign * std::f32::consts::FRAC_PI_2);
        j.c0 = Xform {
            pos: Vec3::new(sign, -1., 0.),
            rot,
        };
        j.c1 = Xform {
            pos: Vec3::new(0.5 * sign, 1., 0.),
            rot,
        };
    }
    let original_count = doc.dom.len();
    let start = rig.starting_pose["Torso"];
    let crouch = Xform {
        pos: start.pos - Vec3::Y * 0.5,
        ..start
    };
    for _ in 0..3 {
        let result = solve_ik_drag(&doc, &rig, &ik, "Torso", crouch, false).unwrap();
        assert_eq!(result.joint_transforms.len(), 3);
        rig::preview_ik(&mut doc, &rig, &result.joint_transforms);
        for name in r6::LEGS {
            let tip = r6::offset(&doc, &rig, &ik, name).unwrap();
            let leg = rustudio_core::doc::xform_of(&doc, rig.part_refs[name]).unwrap();
            let planted = rig.starting_pose[name].apply(tip);
            assert!(leg.apply(tip).distance(planted) < 1e-5);
            // Blender 5.3.1 RightLowerLeg world rotation change (checks/parity/r6-ik.md).
            let pitch = leg.rot.y_axis.z.atan2(leg.rot.y_axis.y);
            assert!((pitch + 0.5139).abs() < 0.001, "{pitch}");
        }
    }
    let result = solve_ik_drag(&doc, &rig, &ik, "Torso", start, false).unwrap();
    for (_, xf) in result.joint_transforms {
        assert!(xf.pos.length() < 1e-5 && xf.rot.abs_diff_eq(Mat3::IDENTITY, 1e-5));
    }
    assert_eq!(doc.dom.len(), original_count);
}

#[test]
fn r6_pins_and_hand_targets_are_independent() {
    let (mut doc, rig, mut ik) = classic_rig();
    ik.mode = IkMode::FullBody;
    ik.pinned_parts.insert("Left Leg".into());
    ik.pinned_parts.insert("Right Arm".into());
    let start = rig.starting_pose["Torso"];
    let target = Xform {
        pos: start.pos - 0.4 * Vec3::Y,
        ..start
    };
    let arm = rig.starting_pose["Right Arm"];
    assert!(r6::offset(&doc, &rig, &ik, "Right Arm").is_none());
    ik.r6_hand_targets = true;
    let tip = r6::offset(&doc, &rig, &ik, "Right Arm").unwrap();
    let result = solve_ik_drag(&doc, &rig, &ik, "Torso", target, false).unwrap();
    rig::preview_ik(&mut doc, &rig, &result.joint_transforms);
    let frame = |name: &str| rustudio_core::doc::xform_of(&doc, rig.part_refs[name]).unwrap();
    let hand = frame("Right Arm");
    assert!(hand.apply(tip).distance(arm.apply(tip)) < 1e-5);
    assert!(hand.rot.y_axis.z > 0.1);
    for name in ["Right Leg", "Left Arm"] {
        assert!(
            frame(name)
                .pos
                .distance(rig.starting_pose[name].pos - 0.4 * Vec3::Y)
                < 1e-5
        );
    }
}

#[test]
fn r6_control_rotation_and_unreachable_targets() {
    let (doc, mut rig, ik) = classic_rig();
    let leg = rig.starting_pose["Left Leg"];
    let foot = r6::offset(&doc, &rig, &ik, "Left Leg").unwrap();
    let pivot = leg.apply(foot);
    let goal = leg.apply_about(pivot, pivot, Mat3::from_rotation_y(0.6));
    let turned = solve_ik_drag(&doc, &rig, &ik, "Left Leg", goal, true)
        .unwrap()
        .actual_effector_world;
    assert!(turned.rot.abs_diff_eq(goal.rot, 1e-5));
    assert!(turned.apply(foot).distance(pivot) < 1e-5);
    let far = Xform {
        pos: leg.pos + Vec3::X * 100.,
        ..leg
    };
    let reached = solve_ik_drag(&doc, &rig, &ik, "Left Leg", far, false)
        .unwrap()
        .actual_effector_world;
    assert!(reached.pos.is_finite() && reached.rot.is_finite());
    assert!(reached.apply(foot).distance(Vec3::new(-0.5, -1.002006, 0.)) < 1.906);
    rig.joints_by_part.remove("Left Arm");
    assert_eq!(can_use_ik(&rig), (false, false));
}

#[test]
fn r6_toolbar_and_direct_target_drag_bake_an_undoable_pose() {
    use crate::anim_editor::{history, ops, theme::AceTheme, ui_tracklist, viewport_dragger};
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Vec2};
    use rustudio_render::{camera::Camera, scene::Scene};
    let (mut doc, rig, ik) = classic_rig();
    let mut state = EditorState::default();
    state.rig_cache = rig;
    state.active = true;
    ops::create_new_animation(&mut state, "R6".into());
    let ctx = egui::Context::default();
    let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(960., 600.));
    let raw = |pos, pressed: Option<bool>| {
        let mut input = RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        };
        input.events.push(Event::PointerMoved(pos));
        if let Some(pressed) = pressed {
            input.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
        input
    };
    let mut opened = false;
    for pressed in [None, Some(true), Some(false)] {
        let mut output = ctx.run_ui(raw(Pos2::new(152., 14.), pressed), |ui| {
            let action = ui_tracklist::show_mode_toolbar(
                ui,
                960.,
                28.,
                egui::Color32::BLACK,
                &mut state,
                &AceTheme::dark(),
            );
            opened |= matches!(action, ui_tracklist::TrackListAction::ToggleIk);
        });
        output.textures_delta.clear();
    }
    assert!(opened);
    state.ik = ik;
    let before = state.animation_data.clone();
    let n = state.history.past.len();
    let mut cam = Camera::default();
    let mut scene = Scene::default();
    scene.sync(&mut doc);
    let name = "Right Leg";
    let leg = state.rig_cache.starting_pose[name];
    let tip = r6::offset(&doc, &state.rig_cache, &state.ik, name).unwrap();
    let foot = leg.apply(tip);
    cam.pos = foot + Vec3::Z * 10.;
    cam.yaw = 0.;
    cam.pitch = 0.;
    let start = cam.project(rect, foot).unwrap();
    let end = start - Vec2::Y * 0.5 / cam.world_per_px(rect, foot);
    for (pos, pressed) in [
        (start, None),
        (start, Some(true)),
        (end, None),
        (end, Some(false)),
    ] {
        let mut output = ctx.run_ui(raw(pos, pressed), |ui| {
            let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
            viewport_dragger::handle_viewport_interaction(
                ui.ctx(),
                ui.painter(),
                rect,
                &resp,
                &cam,
                &scene,
                &mut doc,
                &mut state,
                None,
                None,
            );
        });
        output.textures_delta.clear();
        if pressed != Some(false) {
            assert_eq!(state.animation_data, before);
        }
    }
    assert_eq!(state.history.past.len(), n + 1);
    assert_eq!(state.selected_tracks[0][0], name);
    let data = state.animation_data.as_ref().unwrap();
    rig::step_rig_animation(&mut doc, &state.rig_cache, data, 0);
    let moved = rustudio_core::doc::xform_of(&doc, state.rig_cache.part_refs[name]).unwrap();
    assert!(moved.apply(tip).distance(foot + Vec3::Y * 0.5) < 1e-4);
    assert!(history::undo(&mut state));
    assert_eq!(state.animation_data, before);
}

#[test]
fn r6_turned_foot_guides_next_bend_and_head_stays_level() {
    let (mut doc, rig, ik) = classic_rig();
    let name = "Right Leg";
    let leg = rig.starting_pose[name];
    let tip = r6::offset(&doc, &rig, &ik, name).unwrap();
    let foot = leg.apply(tip);
    let turn = Mat3::from_rotation_y(std::f32::consts::FRAC_PI_4);
    let turned = leg.apply_about(foot, foot, turn);
    let result = solve_ik_drag(&doc, &rig, &ik, name, turned, true).unwrap();
    let motor = rig.joints_by_part[name].joint_ref;
    doc.dom.get_by_ref_mut(motor).unwrap().properties.insert(
        "Transform".into(),
        result.joint_transforms[0].1.to_cframe().into(),
    );
    let goal = Xform {
        pos: turned.pos + 0.5 * Vec3::Y,
        ..turned
    };
    let moved = solve_ik_drag(&doc, &rig, &ik, name, goal, false)
        .unwrap()
        .actual_effector_world;
    assert!(moved
        .rot
        .abs_diff_eq(turn * Mat3::from_rotation_x(-0.5139), 0.001));
    assert!(moved.apply(tip).distance(foot + 0.5 * Vec3::Y) < 1e-5);
    let torso = rig.starting_pose["Torso"];
    let pivot = torso.apply(r6::offset(&doc, &rig, &ik, "Torso").unwrap());
    let target = torso.apply_about(pivot, pivot, Mat3::from_rotation_x(0.4));
    let result = solve_ik_drag(&doc, &rig, &ik, "Torso", target, true).unwrap();
    rig::preview_ik(&mut doc, &rig, &result.joint_transforms);
    let head = rustudio_core::doc::xform_of(&doc, rig.part_refs["Head"]).unwrap();
    assert!(head.rot.abs_diff_eq(Mat3::IDENTITY, 1e-5));
    let neck = &rig.joints_by_part["Head"];
    assert!(head.apply(neck.c1.pos).distance(target.apply(neck.c0.pos)) < 1e-5);
}
