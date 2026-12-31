//! Play's character as Studio's Humanoid (checks/humanoid-physics SPEC.md):
//! a dynamic assembly in the physics world (physics_humanoid.rs) pushed by
//! Studio's own controller (rustudio_physics::humanoid), in Studio's frame order
//! (§0.1, gameStep Studio):
//!
//!   PreAnimation → stepHumanoid (`hum_pre`) → the Animator → Stepped →
//!   PreSimulation → the pose (`hum_pose`) → 240 Hz world steps, each
//!   with the controller's force → the body's pose written (`hum_post`) →
//!   PostSimulation → Heartbeat.
//!
//! The client owns its character: its Humanoid's values and its movers
//! count, and the one simulation of it is this one (the server's copy only
//! receives the pose). (Round 26's kinematic capsule, which this replaced, is
//! in the history before the commit that made this the only path.)

use super::*;
use rustudio_physics::humanoid::{Floor, FrameIn, Humanoid, StepIn};
use rustudio_physics::physics::hum_body::HumCtl;

/// Studio 0.747 puts a Scriptable camera's Focus this many studs ahead of its
/// CFrame before each frame's RenderStepped (`scriptable_camera_focus`).
const SCRIPTABLE_FOCUS_AHEAD: f32 = 20.0;

/// Whether a non-root `Motor6D`, `Motor`, or `AnimationConstraint` in `model`
/// is explicitly disabled (`Enabled == false`), indicating a script-driven
/// ragdoll or joint-broken rig.
pub(super) fn has_disabled_rig_joint_in_doc(doc: &Document, model: Ref, root: Ref) -> bool {
    doc.dom.descendants_of(model).any(|inst| {
        if !matches!(inst.class.as_str(), "Motor6D" | "Motor" | "AnimationConstraint") {
            return false;
        }
        if !matches!(inst.properties.get(&rustudio_core::ukey!("Enabled")), Some(Variant::Bool(false))) {
            return false;
        }
        if inst.class == "AnimationConstraint" {
            let att_part = |key: rbx_dom_weak::Ustr| -> Option<Ref> {
                let Some(Variant::Ref(a)) = inst.properties.get(&key) else { return None };
                if a.is_none() {
                    return None;
                }
                let p = doc.dom.get_by_ref(*a)?.parent();
                (p.is_some() && doc.is_ancestor(model, p)).then_some(p)
            };
            let p0 = att_part(rustudio_core::ukey!("Attachment0"));
            let p1 = att_part(rustudio_core::ukey!("Attachment1"));
            return (p0.is_some() || p1.is_some()) && p0 != Some(root) && p1 != Some(root);
        }
        let p0 = match inst.properties.get(&rustudio_core::ukey!("Part0")) {
            Some(Variant::Ref(r)) => Some(*r),
            _ => None,
        };
        let p1 = match inst.properties.get(&rustudio_core::ukey!("Part1")) {
            Some(Variant::Ref(r)) => Some(*r),
            _ => None,
        };
        p0 != Some(root) && p1 != Some(root)
    })
}

/// Whether `Humanoid.EvaluateStateMachine` is off in `doc`. The Humanoid keeps
/// the state it had and nothing holds the body up, so a limb whose joint is
/// disabled hangs loose whatever that state is (Studio, an R6 character with
/// ball sockets: `GetState()` reads FallingDown while the body topples).
pub(super) fn state_machine_off(doc: &Document, humanoid: Ref) -> bool {
    matches!(doc.prop(humanoid, "EvaluateStateMachine"), Some(Variant::Bool(false)))
}

/// Splits a character's limbs into bodies of their own, or puts them back into
/// one, as its state and rig joints ask. Returns whether they are loose.
pub(super) fn sync_loose_limbs(
    doc: &mut Document,
    physics: &mut rustudio_physics::physics::Physics,
    model: Ref,
    root: Ref,
    state: State,
    evaluating: bool,
) -> bool {
    let disabled_rig_joint = (!evaluating || matches!(state, State::Ragdoll | State::PlatformStanding))
        && has_disabled_rig_joint_in_doc(doc, model, root);
    let loose = matches!(state, State::Ragdoll | State::Physics) || disabled_rig_joint;
    if loose {
        let ragdoll_synth = state == State::Ragdoll && !disabled_rig_joint;
        let _ = physics.set_humanoid_articulated(doc, model, root, true, ragdoll_synth);
    } else if physics.is_humanoid_articulated(model) {
        if let Some((rxf, v_avg)) = physics.set_humanoid_articulated(doc, model, root, false, false) {
            let parts: Vec<(Ref, Xform)> = doc
                .dom
                .descendants_of(model)
                .filter(|i| doc::is_a(&i.class, "BasePart"))
                .filter_map(|i| {
                    let r = i.referent();
                    rustudio_render::scene::xform_of(doc, r).map(|x| (r, x))
                })
                .collect();
            physics.add_humanoid(doc, model, root, &parts);
            physics.teleport_humanoid(model, &rxf);
            physics.set_velocity(root, v_avg);
        }
    }
    loose
}

/// Collects character models in `cd` whose limbs are articulated by physics
/// (`Ragdoll`, `Physics`, or a disabled non-root rig joint in
/// `PlatformStanding` or with the state machine off) so `ClientJoints` does not
/// overwrite their replicated limb CFrames.
pub(super) fn collect_articulated_rigs(
    cd: &Document,
    humanoid_states: &HashMap<Ref, &'static str>,
) -> HashSet<Ref> {
    let mut out = HashSet::new();
    for (&h, &st) in humanoid_states {
        let Some(model) = cd.dom.get_by_ref(h).map(|i| i.parent()).filter(|m| m.is_some()) else {
            continue;
        };
        if matches!(st, "Ragdoll" | "Physics") {
            out.insert(model);
        } else if st == "PlatformStanding" || (st != "Dead" && state_machine_off(cd, h)) {
            let root = cd.find_named(model, "HumanoidRootPart").or_else(|| match cd.prop(model, "PrimaryPart") {
                Some(Variant::Ref(r)) if r.is_some() && cd.exists(r) => Some(r),
                _ => None,
            });
            if let Some(root) = root {
                if has_disabled_rig_joint_in_doc(cd, model, root) {
                    out.insert(model);
                }
            }
        }
    }
    out
}

fn player_fell_below_destroy_height(root_y: f32, destroy_height: f32, root_held: bool) -> bool {
    root_y < destroy_height && !root_held
}

/// Studio 0.747 puts a Scriptable CurrentCamera's Focus 20 studs ahead of its
/// CFrame between a frame's Heartbeat and the next RenderStepped, whatever a
/// script set it to (probe T24X_focus: Focus set 10 ahead at Heartbeat reads 20
/// ahead at the next frame's first render step; CameraRelative turns the root
/// toward it, `hum_face_camera`). Other camera types keep theirs (the camera
/// scripts set it every frame). A client with no character keeps the Focus a
/// script wrote (REE camera_interpolate, no character: "focus as written
/// true" three frames on).
pub(super) fn scriptable_camera_focus(cd: &mut Document) {
    let Some(ws) = cd.workspace() else { return };
    let has_character = cd.find_child(cd.dom.root_ref(), "Players").is_some_and(|players| {
        cd.dom.get_by_ref(players).is_some_and(|p| {
            p.children().iter().any(|&pl| matches!(cd.prop(pl, "Character"), Some(Variant::Ref(c)) if cd.exists(c)))
        })
    });
    if !has_character {
        return;
    }
    let cam = match cd.prop(ws, "CurrentCamera") {
        Some(Variant::Ref(r)) if cd.exists(r) => r,
        _ => match cd.find_child(ws, "Camera") {
            Some(c) => c,
            None => return,
        },
    };
    if rustudio_render::scene::enum_u32(cd.prop(cam, "CameraType")) != Some(6) {
        return;
    }
    let Some(cf) = rustudio_render::scene::xform_of(cd, cam) else { return };
    let f = Xform { pos: cf.pos + cf.rot * Vec3::new(0.0, 0.0, -SCRIPTABLE_FOCUS_AHEAD), rot: cf.rot };
    if let Some(inst) = cd.dom.get_by_ref_mut(cam) {
        inst.properties.insert(ustr("Focus"), Variant::CFrame(f.to_cframe()));
    }
    cd.mark_prop(cam, ustr("Focus"));
}

/// The controller's state between frames (also kept in the physics world's
/// copy while the body exists; the world can be rebuilt under it).
pub(crate) struct HumDyn {
    pub hum: Humanoid,
    pub had_floor: bool,
    pub floor_part: Option<Ref>,
    /// Server-side floor sensor state when client-link visibility/proxies
    /// differ from the server's colliders (for `NotReplicated` FloorMaterial).
    pub server_had_floor: bool,
    pub server_floor_part: Option<Ref>,
    /// Joint transforms used for this frame's pose.
    pub(super) transforms: HashMap<Ref, Xform>,
    /// A seat this character began to touch and the frames left until the
    /// server's SeatWeld is back on the client (`SEAT_TOUCH_FRAMES`).
    pub seat_wait: Option<(Ref, u8)>,
    /// The seat this character left last (it alone is refused during the
    /// re-sit cooldown).
    pub seat_left: Option<Ref>,
    /// Seated by a SeatWeld made elsewhere (`update_seat`): a Disabled seat
    /// keeps it, as Roblox ejects only when Disabled is set.
    pub seat_by_weld: bool,
    /// The root's CFrame on the server and on the client as the world's step
    /// starts (`hum_roots_seen`): a side that differs at the publish (`hum_post`)
    /// had a script move it while the world stepped.
    roots_seen: Option<(Option<Xform>, Option<Xform>)>,
    /// Where a script put the root while the batch ran (`hum_script_moves`).
    script_root: Option<Xform>,
    /// Whether a Neck joint connecting Torso/UpperTorso and Head was present
    /// while `RequiresNeck` was true (for `Ev::NoNeck` death parity).
    pub had_neck: bool,
    /// Cached `(torso, head, joint)` for O(1) per-frame `RequiresNeck` check.
    pub neck_joint: Option<(Ref, Ref, Ref)>,
}

/// Frames from a character part entering a Seat to the Humanoid being
/// Seated: the client's pose goes to the server, the server's touch makes
/// the SeatWeld, the weld comes back. Studio 0.747 Play (local server), a
/// walking character: its leg's box enters a seat in the frame sampled at
/// 0.300 s and it is Seated at 0.350; an arm at 0.267 → 0.317 (3 frames);
/// T12: the hand passes the seat's face at 0.15, Seated at 0.2125–0.2333.
pub(crate) const SEAT_TOUCH_FRAMES: u8 = 3;

impl Default for HumDyn {
    /// A new character is in the air (it spawns above its SpawnLocation).
    fn default() -> Self {
        let hum = Humanoid { state: State::Freefall, bal_p: rustudio_physics::humanoid::BAL_P_FREEFALL, ..Default::default() };
        HumDyn {
            hum,
            had_floor: false,
            floor_part: None,
            server_had_floor: false,
            server_floor_part: None,
            transforms: HashMap::new(),
            seat_wait: None,
            seat_left: None,
            seat_by_weld: false,
            roots_seen: None,
            script_root: None,
            had_neck: false,
            neck_joint: None,
        }
    }
}

/// What a frame of the character produced for the events Lua sees.
pub(super) struct HumFrameOut {
    pub humanoid: Ref,
    pub touches: Option<rustc_hash::FxHashSet<(Ref, Ref)>>,
    pub state_change: Option<(State, State)>,
    /// The state changes of this rendered frame's earlier simulation
    /// frames, in order (fixed simulation: `absorb_earlier`).
    pub earlier_state_changes: Vec<(State, State)>,
    pub seat_change: Option<SeatChange>,
    pub move_event: Option<(&'static str, f32)>,
    pub running_speed: Option<f32>,
    pub floor_changed: Option<u32>,
    /// Documents whose local FloorMaterial changed during this frame.
    pub floor_notifications: Vec<u64>,
    /// A state change: the Humanoid sets its limbs' CanCollide false again.
    pub limbs_off: bool,
    /// This batch advances a local movement or jump request.
    pub active_input: bool,
    /// Highest guest `CharacterControl.control_seq` applied before this step's
    /// physics solve (acknowledged in `hum_post` once the solve finishes).
    pub control_seq: u64,
    /// Intermediate swept root positions from a ClientOwned character for
    /// anti-tunneling touch queries in `hum_post`.
    pub remote_sub_positions: Vec<Vec3>,
    /// Articulated per-limb world poses from a ClientOwned ragdoll character.
    pub remote_limb_poses: Vec<(Ref, Xform)>,
}

impl Default for HumFrameOut {
    fn default() -> Self {
        HumFrameOut {
            humanoid: Ref::none(),
            touches: None,
            state_change: None,
            earlier_state_changes: Vec::new(),
            seat_change: None,
            move_event: None,
            running_speed: None,
            floor_changed: None,
            floor_notifications: Vec::new(),
            limbs_off: false,
            active_input: false,
            control_seq: 0,
            remote_sub_positions: Vec::new(),
            remote_limb_poses: Vec::new(),
        }
    }
}

impl HumFrameOut {
    /// Fixed simulation: what an earlier simulation frame of the same
    /// rendered frame produced, kept for the frame's events (the latest
    /// value of each one-off, every state change in order).
    pub fn absorb_earlier(&mut self, earlier: HumFrameOut) {
        let mut states = earlier.earlier_state_changes;
        states.extend(earlier.state_change);
        states.append(&mut self.earlier_state_changes);
        self.earlier_state_changes = states;
        self.seat_change = self.seat_change.take().or(earlier.seat_change);
        self.move_event = self.move_event.or(earlier.move_event);
        self.running_speed = self.running_speed.or(earlier.running_speed);
        self.floor_changed = self.floor_changed.or(earlier.floor_changed);
        self.floor_notifications.extend(earlier.floor_notifications);
        if self.touches.is_none() {
            self.touches = earlier.touches;
        }
        self.limbs_off |= earlier.limbs_off;
        self.active_input |= earlier.active_input;
        self.control_seq = self.control_seq.max(earlier.control_seq);
    }
}

/// States whose transition row tests the floor (events 11 / 12 / 13): the
/// floor sensor runs only in them.
fn senses_floor(s: State) -> bool {
    matches!(s, State::Jumping | State::Freefall | State::Landed | State::Running | State::Climbing)
}

/// States whose row has a ladder event (9 / 10): the ladder sensor runs in
/// them.
fn senses_ladder(s: State) -> bool {
    matches!(s, State::Running | State::Freefall | State::Climbing)
}

impl HumDyn {
    /// The per-frame sensors, state machine and force controller shared by
    /// live Play and Aurora prediction. No replication or gameplay events.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn drive(
        &mut self,
        physics: &mut Physics,
        doc: &Document,
        model: Ref,
        root: Ref,
        shape: rustudio_physics::physics::HumShape,
        own: &HashSet<Ref>,
        states_off: &HashSet<String>,
        forced_req: Option<String>,
        requires_neck: bool,
        ladder_hit: &mut Option<Vec3>,
        ladder_wait: &mut u8,
        mut inp: FrameIn,
    ) -> Option<(State, State)> {
        let root_xf = Xform { pos: inp.root_pos, rot: inp.root_rot };
        let rot = glam::Quat::from_mat3(&root_xf.rot);
        let head_y = inp.scale;
        let found_neck = if requires_neck {
            rustudio_engine::runtime::domains::anim::find_neck_joint(doc, model, !shape.r6, self.neck_joint)
        } else {
            None
        };
        let has_neck = found_neck.is_some();
        let no_neck = requires_neck && self.had_neck && !has_neck;
        self.had_neck = has_neck;
        self.neck_joint = found_neck;
        // Sensors (Studio, per frame): the floor rays, the ladder.
        let state = self.hum.state;
        let sensors = rustudio_core::bench::scope("hum_sensors");
        let floor: Option<(Floor, Option<Ref>)> = if senses_floor(state) {
            physics.humanoid_floor(doc, model, root_xf.pos, rot, &shape, self.had_floor, own)
        } else {
            None
        };
        self.had_floor = floor.is_some();
        self.floor_part = floor.and_then(|f| f.1);
        if rustudio_physics::physics::hum_debug() {
            eprintln!("HUMFRAME root={:.4},{:.4},{:.4} floor={:?}", root_xf.pos.x, root_xf.pos.y, root_xf.pos.z, floor.map(|f| (f.0.y, f.0.normal, f.0.point)));
        }
        let facing = -root_xf.rot.z_axis;
        let facing = Vec3::new(facing.x, 0.0, facing.z).normalize_or(Vec3::NEG_Z);
        if !senses_ladder(state) {
            *ladder_wait = 0;
        } else if *ladder_wait > 0 {
            *ladder_wait -= 1;
        } else {
            *ladder_hit = physics.ladder_normal_scaled(
                doc,
                root_xf.pos,
                facing,
                shape.hip + shape.root_size.y * 0.5,
                (if shape.r6 { mech::CLIMB_REACH } else { mech::CLIMB_REACH_R15 }) * head_y,
                own,
            );
            *ladder_wait = ladder_interval(state);
            if rustudio_physics::physics::hum_debug() && ladder_hit.is_some() {
                eprintln!("HUMLADDER root={:.3},{:.3},{:.3} facing={:?} height={:.3} reach={:.3} -> {:?}", root_xf.pos.x, root_xf.pos.y, root_xf.pos.z, facing, shape.hip + shape.root_size.y * 0.5, (if shape.r6 { mech::CLIMB_REACH } else { mech::CLIMB_REACH_R15 }) * head_y, *ladder_hit);
            }
        }
        let ladder = senses_ladder(state) && ladder_hit.is_some() && !states_off.contains("Climbing");
        let (in_water, submerged) = if states_off.contains("Swimming") {
            (false, false)
        } else {
            physics.humanoid_water_state(root_xf.pos, root_xf.rot, shape.root_size)
        };
        drop(sensors);
        inp.floor = floor.map(|f| f.0);
        inp.ladder = ladder;
        inp.in_water = in_water;
        inp.submerged = submerged;
        inp.no_neck = no_neck;
        let controller = rustudio_core::bench::scope("hum_controller");
        // A forced state (ChangeState) replaces this frame's transition.
        // Dead too: Roblox queues any state for the state machine, whose
        // next step enters it, and entering Dead is where the owner resets
        // the character [verified: matches Roblox]. A game's reset button
        // calls ChangeState(Dead). One turned off with SetStateEnabled too:
        // that only keeps the Humanoid from entering it by itself (measured in
        // Studio Play 2026-12-25, every state).
        let forced = forced_req.and_then(|n| State::from_name(&n));
        let change = match forced {
            Some(State::Dead) => Some((self.hum.state, State::Dead)),
            Some(st) => {
                // ChangeState swaps the state when it is called; the frame's
                // step then runs on the new state (its update, Studio).
                let forced = self.hum.force_state(st, &inp);
                let o = self.hum.frame_enabled(&inp, |s| !states_off.contains(s.enum_name()));
                match (forced, o.changed) {
                    (Some((from, _)), Some((_, to))) => Some((from, to)),
                    (f, c) => f.or(c),
                }
            }
            None => self.hum.frame_enabled(&inp, |s| !states_off.contains(s.enum_name())).changed,
        };
        drop(controller);
        // The timestep arbiter answers for the state this
        // frame ends up in and for this frame's targets (H..0x3c0,
        // written by Studio before the state step). Measured in Studio:
        // the frame PlatformStand begins falls 10·g·h² in 4 ticks (a level-2
        // pair: 12·g·h²), a take-off frame's ticks are single ones, and a
        // 180° turn (target 8π > 17 rad/s) is at level 1 from its first tick
        // (probe T3_turn180_cap10: yaw −1.5283 after 16 ticks; level 2 for
        // that frame gives −1.5675).
        let level = match physics.humanoid_body(model) {
            Some(b) => self.hum.level(
                &b,
                physics.floor_static(self.floor_part),
                physics.humanoid_touching_moving(model),
                inp.camera_relative.is_some() && inp.auto_rotate,
            ),
            None => 1,
        };
        let ceiling = self.hum.state == State::Jumping && {
            let head = doc.find_named(model, "Head").and_then(|h| rustudio_render::scene::vec3_of(doc.prop(h, "Size"))).map(|v| v.y);
            physics.jump_ceiling(root_xf.pos, rot, shape.root_size, head, own)
        };
        let step = StepIn {
            floor: floor.map(|f| f.0),
            full_hip: inp.full_hip,
            cos_max_slope: inp.cos_max_slope,
            ladder,
            jump_velocity: inp.jump_velocity,
            accel_scale: 1.0,
            ceiling,
        };
        let state_after = self.hum.state;
        let ctl = HumCtl { hum: self.hum.clone(), step, floor_part: self.floor_part, hrp: root, last: Default::default(), level };
        physics.set_humanoid_ctl(model, Some(ctl));
        // Freefall's contact friction rule: Head and RootPart.
        let air_parts: Vec<Ref> = [doc.find_named(model, "Head"), Some(root)].into_iter().flatten().collect();
        physics.humanoid_air_friction(model, &air_parts, state_after == State::Freefall);
        change
    }
}

impl Game {
    /// The Lua side of the frame before the world steps (Studio's order):
    /// PreAnimation, then (after stepHumanoid, `hum_pre`) the Animator,
    /// Stepped and PreSimulation. `phase` 0 = PreAnimation (the client's
    /// RenderStepped / PreRender first), 1 = the Animator + Stepped +
    /// PreSimulation.
    pub(super) fn lua_pre_physics(&mut self, mode: RunMode, dt: f32, phase: u8) {
        let time = self.play.as_ref().map(|s| s.time).unwrap_or(0.0);
        // Fixed simulation: the Animators step per simulation frame, after
        // the BindToAnimation callbacks (play_fixed_sim.rs).
        let fixed = self.play.as_ref().is_some_and(|s| s.fixed.is_some());
        let root = self.doc.dom.root_ref();
        let srs = self.doc.find_child(root, "RunService");
        let d = Value::Number(dt as f64);
        self.with_side(Side::Server, |rt, _, _| {
            let Some(rs) = srs else { return };
            if phase == 0 {
                rt.advance_time(dt as f64);
                if let Some(mut w) = rt.world_mut() {
                    w.time_advanced_this_frame = true;
                }
                rt.fire_bare(rs, "PreAnimation", vec![d.clone()]);
            } else {
                if !fixed {
                    rt.queue_frame_hook(rs, "PreAnimation", dt as f64);
                    rt.dispatch();
                }
                // Stepped and PreSimulation are one invocation point: work
                // deferred in Stepped runs after PreSimulation's handlers
                // (Studio 0.747: REE frame_phases "simulation-step",
                // deferred_points "from-Stepped").
                rt.fire(rs, "Stepped", vec![Value::Number(time), d.clone()]);
                rt.fire(rs, "PreSimulation", vec![d.clone()]);
            }
            rt.dispatch();
        });
        if mode != RunMode::Play {
            return;
        }
        let client_count = self.play.as_ref().map_or(0, |s| s.client_count);
        for idx in 0..client_count {
            self.swap_client(idx);
            let (bg_stepped, is_proxy) = self
                .play
                .as_ref()
                .map_or((false, false), |s| (s.bg_stepped, s.network_proxy()));
            if !bg_stepped {
                continue;
            }
            // A host-side peer proxy has no LocalScripts or Animator tracks to
            // step, but `replicate::update_streaming_batched` reads its
            // `World::time` for streaming grace/pressure timers.
            if is_proxy {
                if phase == 0 {
                    let started = self
                        .play
                        .as_mut()
                        .is_some_and(|s| std::mem::replace(&mut s.clock_started, true));
                    self.with_side(Side::Client, |rt, _, _| {
                        if started {
                            rt.advance_time(dt as f64);
                        }
                    });
                }
                continue;
            }
            let crs = self.play.as_ref().and_then(|s| s.other_doc.as_ref()).and_then(|cd| {
                let r = cd.dom.root_ref();
                cd.find_child(r, "RunService")
            });
            // (a client's game clock starts with its second frame: its
            // time() runs a frame behind its server's, `clock_started`)
            let started = phase != 0
                || self.play.as_mut().is_some_and(|s| std::mem::replace(&mut s.clock_started, true));
            self.with_side(Side::Client, |rt, _, _| {
                let Some(rs) = crs else { return };
                if phase == 0 {
                    if started {
                        rt.advance_time(dt as f64);
                    }
                    if let Some(mut w) = rt.world_mut() {
                        w.time_advanced_this_frame = true;
                    }
                    rt.fire_bare(rs, "PreAnimation", vec![d.clone()]);
                } else {
                    if !fixed {
                        rt.queue_frame_hook(rs, "PreAnimation", dt as f64);
                        rt.dispatch();
                    }
                    rt.fire(rs, "Stepped", vec![Value::Number(time), d.clone()]);
                    rt.fire(rs, "PreSimulation", vec![d.clone()]);
                }
                rt.dispatch();
            });
        }
    }


    /// The owning client's writes to its character that the world steps take:
    /// AssemblyLinearVelocity / AssemblyAngularVelocity a client script set (Place A's own
    /// jump), and the client's movers on the character (Place A's LinearVelocity and
    /// AlignOrientation) plus what else the player owns. Read in `hum_pre` and again
    /// after Stepped / PreSimulation (play.rs): Studio solves a value a script wrote
    /// there in that frame's world steps (probe T26_presim_echo: PostSimulation reads
    /// the PreSimulation write back the same frame). Read only before PreSimulation,
    /// Place A' Movement (pmove from AssemblyLinearVelocity each PreSimulation into a
    /// planar LinearVelocity) got every value one frame late: each speed showed on two
    /// frames and friction stopped the player at half rate (T26_presim_pmove: below 20
    /// u/s 0.55 s after release where Studio takes 0.27).
    /// Returns the highest peer `CharacterControl.control_seq` active on this
    /// frame (0 for non-peer/server-authority clients).
    pub(super) fn hum_client_writes(&mut self, model: Ref) -> u64 {
        // (Server Authority: the server is authoritative; the client's
        // velocity writes and movers on its copy are not simulated.
        // Estimate.)
        if self.server_authority() {
            return 0;
        }
        let s = self.play.as_mut().expect("playing");
        if s.physics.is_humanoid_remote_owned(model) {
            return 0;
        }
        let applied_seq = s
            .client
            .as_ref()
            .and_then(|c| c.world.as_ref())
            .and_then(|w| w.play_peer.as_deref())
            .map_or(0, |p| p.latest_control_seq);
        let char_server_owned = s.character_server_owned(&self.doc);
        let model_c = s.map.s2c.get(&model).copied();
        let reqs: Vec<(Ref, Vec3)> = match s.client.as_mut().and_then(|c| c.world.as_mut()) {
            Some(w) => {
                let mine: Vec<(Ref, Vec3)> = w
                    .velocity_requests
                    .iter()
                    .filter(|(r, _)| s.map.c2s.get(r).is_some_and(|sr| s.physics.hums.of_part.get(sr) == Some(&model)))
                    .copied()
                    .collect();
                w.velocity_requests.retain(|(r, _)| !s.map.c2s.get(r).is_some_and(|sr| s.physics.hums.of_part.get(sr) == Some(&model)));
                mine
            }
            None => Vec::new(),
        };
        if !char_server_owned {
            if let Some((_, v)) = reqs.last() {
                s.physics.set_humanoid_velocity(model, Some(*v), None);
            }
        }
        // … and AssemblyAngularVelocity (T16: a Ragdoll given a spin).
        if let Some(cid) = s.other_doc.as_ref().map(|d| d.id) {
            let spins = rustudio_physics::physics::live::take_spin_sets_of(cid, |r| {
                s.map.c2s.get(&r).is_some_and(|sr| s.physics.hums.of_part.get(sr) == Some(&model))
            });
            if !char_server_owned {
                if let Some((_, w)) = spins.last() {
                    s.physics.set_humanoid_velocity(model, None, Some(*w));
                }
            }
        }
        // Peer-sent one-shot character velocity writes and client movers.
        let peer_movers = if !char_server_owned {
            let (host_state, host_sim_gen) = s
                .character
                .as_ref()
                .map_or((State::Freefall, 0), |c| (c.state, c.state_sim_gen));
            let (vel_writes, ang_vel, movers) = if let Some(peer) = s
                .client
                .as_mut()
                .and_then(|c| c.world.as_mut())
                .and_then(|w| w.play_peer.as_deref_mut())
            {
                let vw = std::mem::take(&mut peer.linear_velocity_writes);
                let av = peer.angular_velocity.take();
                let mv = if peer.movers.is_empty() {
                    None
                } else {
                    Some(peer.movers.clone())
                };
                (vw, av, mv)
            } else {
                (Vec::new(), None, None)
            };
            if !vel_writes.is_empty() {
                let mut v_live = s.physics.humanoid_com_velocity(model).unwrap_or(Vec3::ZERO);
                let mut changed = false;
                for vw in vel_writes {
                    if vw.additive {
                        if let Some(base) = vw.base {
                            let mut dv = vw.vel - base;
                            // Causal fence: ignore stale downward impulses computed on the
                            // ground after the host transitioned to `Jumping`/`Freefall`.
                            let suppress_down_y = matches!(host_state, State::Jumping | State::Freefall)
                                && dv.y < 0.0
                                && (vw.observed_state == Some(State::Running)
                                    || (vw.observed_sim_gen < host_sim_gen
                                        && matches!(vw.observed_state, Some(State::Running | State::Landed))));
                            if suppress_down_y {
                                dv.y = 0.0;
                            }
                            if dv.length_squared() > 1e-8 {
                                v_live += dv;
                                changed = true;
                            }
                        }
                    } else if let Some(base) =
                        vw.base.filter(|b| !(vw.vel == Vec3::ZERO && b.length_squared() > 1e-4))
                    {
                        let dv = vw.vel - base;
                        // Causal fence: suppress stale downward vertical assignments computed
                        // on the ground after the host transitioned to `Jumping`/`Freefall`.
                        let suppress_down_y = matches!(host_state, State::Jumping | State::Freefall)
                            && dv.y < 0.0
                            && (vw.observed_state == Some(State::Running)
                                || (vw.observed_sim_gen < host_sim_gen
                                    && matches!(vw.observed_state, Some(State::Running | State::Landed))));
                        // Preserve untouched axes from live host velocity; assign modified axes
                        // idempotently so repeated writes against stale guest snapshots never accumulate.
                        if dv.x.abs() > 1e-4 {
                            v_live.x = vw.vel.x;
                            changed = true;
                        }
                        if dv.y.abs() > 1e-4 && !suppress_down_y {
                            v_live.y = vw.vel.y;
                            changed = true;
                        }
                        if dv.z.abs() > 1e-4 {
                            v_live.z = vw.vel.z;
                            changed = true;
                        }
                    } else {
                        v_live = vw.vel;
                        changed = true;
                    }
                }
                if changed {
                    s.physics.set_humanoid_velocity(model, Some(v_live), None);
                }
            }
            if let Some(w) = ang_vel {
                s.physics.set_humanoid_velocity(model, None, Some(w));
            }
            movers
        } else {
            if let Some(peer) = s
                .client
                .as_mut()
                .and_then(|c| c.world.as_mut())
                .and_then(|w| w.play_peer.as_deref_mut())
            {
                peer.linear_velocity_writes.clear();
                peer.angular_velocity = None;
            }
            None
        };
        // Movers on assemblies owned by THIS player and on THIS player's character
        // (both client-created and client-edited replicated movers like
        // VectorForce on HumanoidRootPart). Client-owned: a server script's
        // SetNetworkOwner(player), the seat it sits in, and every part a
        // networked server gave this client (NetworkOwnerV3: a seated
        // driver's whole car, whose motors and servos it steps from its own
        // values). Callers clear movers once per frame
        // (`clear_client_movers`) when stepping multiple clients.
        if let (Some(cd), Some(mc)) = (s.other_doc.as_ref(), model_c) {
            let grouped = s.server.as_mut().and_then(|x| x.world.as_mut())
                .map(|w| w.network_owners.mover_roots(s.player, cd, &s.map)).unwrap_or_default();
            let mut owned = Vec::new();
            owned.extend(s.character.as_ref().and_then(|c| c.seat));
            owned.extend(s.physics.owned().iter().copied());
            s.physics.add_grouped_movers(cd, &s.map.s2c, &s.map.c2s, &grouped, &owned);
            s.physics.owned_joint_edits(&self.doc, cd, &s.map.s2c, &s.map.c2s);
            if !char_server_owned {
                if let Some(specs) = peer_movers {
                    s.physics.apply_remote_client_movers(&self.doc, &s.map.c2s, model, &specs);
                } else {
                    s.physics.set_client_movers(cd, &s.map.c2s, mc);
                }
            }
        }
        applied_seq
    }

    /// RotationType CameraRelative (shift lock, first person): the root
    /// faces the camera's way, at once. Measured in Studio 0.747
    /// ( studio-yaw2.log;
    /// probes T24X_*): once a frame, after RenderStepped and before PreAnimation,
    /// the root's yaw is set to the heading from Camera.CFrame's position to
    /// Camera.Focus as they are when RenderStepped has ended (a camera script that
    /// sets both, as the PlayerModule does, gets its look; a Scriptable camera's
    /// Focus is the engine's, 20 studs ahead of the CFrame the frame began with,
    /// `scriptable_camera_focus`: T24X_far / _at / _stand / _walk / _strafe lag
    /// 1.0 / 1.0 / 0.5 / 0.492 / 0.232 of the frame's camera turn, T24X_focus 0);
    /// its tilt and angular velocity are left alone; with AutoRotate off or Sit
    /// on it isn't turned; it is in Running, Freefall, PlatformStanding, Physics,
    /// with an anchored root and in first person alike. No servo is involved:
    /// the turn is a pose write. It comes before the frame is drawn, so the drawn
    /// character faces the drawn camera's way (done at the start of the next
    /// frame, every drawn frame showed the root one frame of camera turn behind,
    /// plus whatever the world steps turned it by, e.g. Freefall's air yaw toward
    /// a strafe: 0.13 rad a 60 Hz frame, probe T24_shiftlock_strafe_*).
    /// RUSTUDIO_SOLVER=studio: called right after the client's RenderStepped /
    /// PreRender (play.rs), with the Focus heading; the rapier path keeps the old
    /// call at the start of the next frame with the view camera's look.
    pub(super) fn hum_face_camera(&mut self) {
        // (Server Authority: Roblox's PlayerModule turns the rendered root
        // itself, `applyRenderedRotation`, and the server's root from the
        // ControlState's LookDirection.)
        if self.character_server_owned() {
            return;
        }
        let Some((humanoid, model, swim_active)) = self.play.as_ref().and_then(|s| {
            let c = s.character.as_ref()?;
            if s.physics.is_humanoid_remote_owned(c.model) {
                return None;
            }
            let cam_rel = s
                .client
                .as_ref()
                .and_then(|cl| cl.world.as_ref())
                .and_then(|w| w.play_peer.as_deref())
                .map_or(s.camera_relative, |p| p.camera_yaw.is_some());
            let swim_active = c.state == State::Swimming
                && c.dynamic.hum.v_swim.length_squared() >= rustudio_physics::humanoid::SWIM_ORIENT_MIN_SQ;
            (cam_rel && !c.dead && c.seat.is_none()).then_some((c.humanoid, c.model, swim_active))
        }) else {
            return;
        };
        if swim_active {
            return;
        }
        let (_, auto_rotate) = self.client_move_request(humanoid);
        let sit = matches!(self.doc.prop(humanoid, "Sit"), Some(Variant::Bool(true)))
            || matches!(self.owned_humanoid_prop(humanoid, "Sit"), Some(Variant::Bool(true)));
        if !auto_rotate || sit {
            return;
        }
        if matches!(self.owned_humanoid_prop(humanoid, "EvaluateStateMachine"), Some(Variant::Bool(false))) {
            return;
        }
        let peer_yaw = self.play.as_ref().and_then(|s| {
            let peer = s.client.as_ref()?.world.as_ref()?.play_peer.as_deref()?;
            Some(peer.camera_yaw)
        });
        let cam_yaw = if let Some(yaw) = peer_yaw {
            let Some(yaw) = yaw.filter(|y| y.is_finite()) else {
                return;
            };
            yaw
        } else {
            // (rapier path: the view camera's look, as before)
            let look = if rustudio_physics::solver::kind() != rustudio_physics::solver::SolverKind::Rapier {
                self.client_camera_heading().unwrap_or_else(|| self.cam.forward())
            } else {
                self.cam.forward()
            };
            if look.x.abs() + look.z.abs() < 1e-4 {
                return;
            }
            rustudio_physics::humanoid::yaw_of_look(look)
        };
        let Some(s) = self.play.as_mut() else { return };
        let Some((root_xf, _, _)) = s.physics.humanoid_root_shown(model) else { return };
        // Replication and the client render callbacks run after the body's
        // last step. Turn the newest script pose, using the same precedence
        // as the next physics step.
        let script_root = Self::hum_written_root(&self.doc, s);
        let root_xf = script_root.unwrap_or(root_xf);
        if s.character.as_ref().is_some_and(|c| c.state == State::Swimming) && root_xf.rot.y_axis.y < 0.7 {
            return;
        }
        let facing = -root_xf.rot.z_axis;
        if facing.x.abs() + facing.z.abs() < 1e-4 {
            return;
        }
        let delta = rustudio_physics::humanoid::wrap(cam_yaw - rustudio_physics::humanoid::yaw_of_look(facing));
        if delta.abs() < 1e-7 {
            return;
        }
        let xf = Xform { pos: root_xf.pos, rot: Mat3::from_rotation_y(delta) * root_xf.rot };
        if let Some(root) = script_root {
            s.physics.teleport_humanoid(model, &root);
        }
        s.physics.turn_humanoid(model, delta);
        let Some(ch) = s.character.as_mut() else { return };
        ch.last_root = Some(xf);
        ch.yaw = cam_yaw;
        let root = ch.rig.root;
        let mut pose = ch.rig.solve(xf, &ch.dynamic.transforms);
        pose.extend(self.tool_pose(&pose));
        let client_tool = self.client_tool_pose(&pose);
        let asm_root = rustudio_engine::runtime::domains::world::part::with_graph(&self.doc, |g| g.root(&self.doc, root));
        if let Some(s) = self.play.as_mut() {
            s.write_client_pose(&pose);
            s.write_pose_to_other_clients(&pose, asm_root);
            if let Some(cdoc) = s.other_doc.as_mut() {
                rig::write_pose(cdoc, &client_tool, None);
            }
        }
        rig::write_pose(&mut self.doc, &pose, None);
    }

    /// An R6 rig's leg length for its full hip (the taller of Left Leg and
    /// Right Leg), read where the character is simulated: the owning
    /// client's copy when it has one. Studio's network owner steps its
    /// character with its own DataModel, so legs a LocalScript builds there
    /// count (a server character that is a Torso and a root; the client
    /// adds the limbs): read on the server, there were none, the full hip
    /// came out 2 studs short and the character sank to its torso.
    fn owned_r6_legs(&self, model: Ref) -> f32 {
        let legs = rustudio_engine::rig::r6_leg_height;
        let client = self
            .play
            .as_ref()
            .filter(|s| !s.character_server_owned(&self.doc))
            .and_then(|s| s.other_doc.as_ref().zip(s.map.s2c.get(&model).copied()));
        match client {
            Some((cd, cm)) => legs(cd, cm),
            None => legs(&self.doc, model),
        }
    }

    /// The client's CurrentCamera: its CFrame and Focus.
    fn client_camera(&self) -> Option<(Xform, Option<Xform>)> {
        let cd = self.play.as_ref()?.other_doc.as_ref()?;
        let ws = cd.workspace()?;
        let cam = match cd.prop(ws, "CurrentCamera") {
            Some(Variant::Ref(r)) if cd.exists(r) => r,
            _ => cd.find_child(ws, "Camera")?,
        };
        let cf = rustudio_render::scene::xform_of(cd, cam)?;
        let focus = match cd.prop(cam, "Focus") {
            Some(Variant::CFrame(f)) => Some(Xform::from_cframe(&f)),
            _ => None,
        };
        Some((cf, focus))
    }

    /// The heading CameraRelative turns the root to (`hum_face_camera`): from the
    /// client camera's position to its Focus, else its look.
    pub(super) fn client_camera_heading(&self) -> Option<Vec3> {
        let (cf, focus) = self.client_camera()?;
        let d = focus.map(|f| f.pos - cf.pos).filter(|d| d.x.abs() + d.z.abs() > 1e-4);
        Some(d.unwrap_or(-cf.rot.z_axis))
    }

    /// The root scripts put on either side since the last published pose.
    /// Studio drops owner poses older than a server CFrame write until the
    /// client acknowledges it.
    fn hum_written_root(doc: &Document, s: &PlaySession) -> Option<Xform> {
        let ch = s.character.as_ref()?;
        let last = ch.last_root?;
        let root = ch.rig.root;
        let server = rustudio_render::scene::xform_of(doc, root);
        // Server Authority or SetNetworkOwner(nil): a client's write to its copy moves nothing.
        let peer_pose = || {
            if s.character_server_owned(doc) {
                return None;
            }
            s.client
                .as_ref()?
                .world
                .as_ref()?
                .play_peer
                .as_deref()?
                .root_pose
        };
        let client = || {
            if s.character_server_owned(doc) {
                return None;
            }
            rustudio_render::scene::xform_of(s.other_doc.as_ref()?, *s.map.s2c.get(&root)?)
        };
        let changed = |xf: &Xform| {
            (xf.pos - last.pos).length() > 1e-4 || !(xf.rot - last.rot).abs_diff_eq(Mat3::ZERO, 1e-4)
        };
        let next = server
            .filter(changed)
            .or_else(|| peer_pose().filter(changed))
            .or_else(|| client().filter(changed));
        if let Some(xf) = next {
            if rustudio_physics::physics::hum_debug() {
                eprintln!("HUMDBG teleport from {:?} to {:?} (client {:?} server {:?})",
                    last.pos, xf.pos, client().map(|c| c.pos), server.map(|c| c.pos));
            }
        }
        next
    }

    /// Whether the character's owner has it in its Workspace: its own copy
    /// (the client's, when there is one) is a descendant of its Workspace.
    /// Roblox simulates only Workspace's parts [documented: the Workspace
    /// class reference], so a character a LocalScript moves elsewhere
    /// neither moves nor falls, and its owner sends nothing of it. A game
    /// parks its dead player's character in ReplicatedStorage at the
    /// origin until the next round's respawn brings it back [verified:
    /// its CharacterController and a probe]; stepped
    /// there, it fell below FallenPartsDestroyHeight and died for good, and
    /// every later round was lost at its start.
    pub(super) fn owner_has_character(&self, model: Ref) -> bool {
        if let Some(in_ws) = self
            .play
            .as_ref()
            .filter(|s| !s.character_server_owned(&self.doc))
            .and_then(|s| s.client.as_ref()?.world.as_ref()?.play_peer.as_deref())
            .filter(|p| p.has_control)
            .map(|p| p.in_workspace)
        {
            return in_ws;
        }
        let client = self
            .play
            .as_ref()
            .filter(|s| !s.character_server_owned(&self.doc))
            .and_then(|s| s.other_doc.as_ref().zip(s.map.s2c.get(&model).copied()));
        let (doc, mut at) = client.unwrap_or((&self.doc, model));
        let Some(workspace) = doc.workspace() else { return true };
        while let Some(i) = doc.dom.get_by_ref(at) {
            if at == workspace {
                return true;
            }
            at = i.parent();
        }
        false
    }

    /// Whether the character's root is Anchored, or (`joints`) rigidly joined
    /// to an Anchored part, read where the character is simulated: the owning
    /// client's copy when it has one. Studio 0.747 (a playtest, execute_luau on
    /// both sides): with the server's HumanoidRootPart Anchored and the client
    /// setting its own copy's Anchored = false, a client PivotTo 20 studs up fell
    /// back to the floor on the client while the server's copy stayed anchored.
    /// A game with its own character replication anchors the root on the server
    /// and unanchors it on the client that way; read on the server as well, the
    /// body never moved again. A server anchor reaches the client's copy by
    /// replication, a frame later here: in the frame the server anchors the
    /// root, its own value holds the body (Studio 0.747: a server PivotTo of an
    /// Anchored root stays where it was put, `anchored_root_holds_the_character`).
    fn root_anchored(doc: &Document, s: &PlaySession, root: Ref, joints: bool) -> bool {
        let anchored = |d: &Document, r: Ref| {
            matches!(d.prop(r, "Anchored"), Some(Variant::Bool(true)))
                || (joints && rustudio_engine::runtime::domains::world::part::with_graph(d, |g| g.grounded(d, r)))
        };
        let server_anchor_fresh = s.character.as_ref().is_some_and(|ch| ch.server_anchor_fresh);
        if !s.character_server_owned(doc) {
            if let Some(peer_anc) = s
                .client
                .as_ref()
                .and_then(|c| c.world.as_ref())
                .and_then(|w| w.play_peer.as_deref())
                .and_then(|p| p.root_anchored)
            {
                return peer_anc
                    || (server_anchor_fresh && anchored(doc, root))
                    || (joints && Self::server_only_joined_anchor(doc, s, root));
            }
        }
        match s.map.s2c.get(&root).copied().zip(s.other_doc.as_ref()).filter(|(c, cd)| cd.exists(*c) && !s.character_server_owned(doc)) {
            Some((c, cd)) => {
                anchored(cd, c)
                    || (server_anchor_fresh && anchored(doc, root))
                    || (joints && Self::server_only_joined_anchor(doc, s, root))
            }
            None => anchored(doc, root),
        }
    }

    /// Whether `root` is grounded on the server (`doc`) through an anchored
    /// part `p != root` or an active non-`SeatWeld` rigid joint that is not
    /// replicated to the client (`!s.map.s2c.contains_key(...)`).
    fn server_only_joined_anchor(doc: &Document, s: &PlaySession, root: Ref) -> bool {
        let is_anchored = |r: Ref| matches!(doc.prop(r, "Anchored"), Some(Variant::Bool(true)));
        let is_rep = |r: Ref| s.map.s2c.contains_key(&r);
        let active_rigid_other = |j: Ref, from: Ref| -> Option<Ref> {
            let ji = doc.dom.get_by_ref(j)?;
            if !rustudio_core::body::is_rigid_joint_inst(doc, j)
                || !rustudio_core::body::joint_enabled(doc, j)
            {
                return None;
            }
            // Match `weld_hold`: a seat's SeatWeld belongs to `update_seat`.
            if ji.name == "SeatWeld"
                && doc
                    .class_of(ji.parent())
                    .is_some_and(|c| c == "Seat" || c == "VehicleSeat")
            {
                return None;
            }
            let (a, b) = rustudio_core::body::joint_parts(doc, j)?;
            let other = if a == from {
                b
            } else if b == from {
                a
            } else {
                return None;
            };
            (other != from).then_some(other)
        };
        rustudio_engine::runtime::domains::world::part::with_graph(doc, |g| {
            // Fast path: if `root` is neither anchored nor in a grounded server
            // assembly, no active rigid joint path can reach an anchored part.
            if !g.grounded(doc, root) {
                return false;
            }
            // Walk active non-SeatWeld rigid joints from `root` (expanding
            // `root` even when server-anchored so a client-local unanchor of
            // `root` still sees a server-only welded anchor; stopping at
            // anchored parts `p != root`).
            let mut seen: rustc_hash::FxHashSet<Ref> = Default::default();
            let mut queue: std::collections::VecDeque<Ref> = std::collections::VecDeque::new();
            let mut rep_anchors: Vec<Ref> = Vec::new();
            seen.insert(root);
            queue.push_back(root);
            while let Some(u) = queue.pop_front() {
                let u_rep = u == root || is_rep(u);
                for j in g.joints_of(u) {
                    let Some(v) = active_rigid_other(j, u) else { continue };
                    if v == root {
                        continue;
                    }
                    if is_anchored(v) {
                        if !is_rep(v) || !is_rep(j) || !u_rep {
                            return true;
                        }
                        rep_anchors.push(v);
                        continue;
                    }
                    if seen.insert(v) {
                        queue.push_back(v);
                    }
                }
            }
            if rep_anchors.is_empty() {
                return false;
            }
            // Check whether every replicated anchored part reached above is
            // also reachable using only replicated joints and parts; if not,
            // it is only grounded via a server-only joint or intermediate part.
            let mut rep_seen: rustc_hash::FxHashSet<Ref> = Default::default();
            let mut rep_queue: std::collections::VecDeque<Ref> = std::collections::VecDeque::new();
            rep_seen.insert(root);
            rep_queue.push_back(root);
            while let Some(u) = rep_queue.pop_front() {
                for j in g.joints_of(u) {
                    if !is_rep(j) {
                        continue;
                    }
                    let Some(v) = active_rigid_other(j, u) else { continue };
                    if v == root || !is_rep(v) {
                        continue;
                    }
                    if is_anchored(v) {
                        rep_seen.insert(v);
                        continue;
                    }
                    if rep_seen.insert(v) {
                        rep_queue.push_back(v);
                    }
                }
            }
            rep_anchors.iter().any(|a| !rep_seen.contains(a))
        })
    }

    /// Parts of the player's character that its client has joined into an
    /// assembly of its own, rooted at an Anchored part only the client has (a
    /// game's first-person view model under the Camera, re-pointing the held
    /// Tool's Motor6D from the character's Torso to its own Torso): the
    /// client's joints place them, outward from that root, and the body's pose
    /// no longer reaches their client copies (`write_client_pose`). The owning
    /// client steps its character with its own DataModel, so its joints decide
    /// its assemblies there (Studio 0.747 playtest, client side: a part under
    /// the Camera, Motor6D'd to a part welded to the character's
    /// HumanoidRootPart, joined the character's assembly, root
    /// HumanoidRootPart; an unanchored part under the Camera is simulated).
    /// Written after the body's pose, the view model's tool stood at the
    /// character's Torso. The server's copies keep the server's joints.
    pub(super) fn pose_client_rejoined(&mut self) {
        use rustudio_engine::ltypes::{cf_inv, cf_mul};
        let Some(s) = self.play.as_mut() else { return };
        let Some(ch) = s.character.as_mut() else { return };
        let (Some(cd), Some(root_c)) = (s.other_doc.as_mut(), s.map.s2c.get(&ch.rig.root).copied()) else {
            ch.client_rejoined.clear();
            return;
        };
        if self.doc.dom.get_by_ref(ch.model).is_none() || cd.dom.get_by_ref(root_c).is_none() {
            ch.client_rejoined.clear();
            return;
        }
        let parts: Vec<(Ref, Ref)> = self
            .doc
            .dom
            .descendants_of(ch.model)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .filter_map(|i| s.map.s2c.get(&i.referent()).map(|c| (i.referent(), *c)))
            .collect();
        let c2s = &s.map.c2s;
        let cdr: &Document = cd;
        let (rejoined, writes) = rustudio_engine::runtime::domains::world::part::with_graph(cdr, |g| {
            let mut rejoined = HashSet::new();
            let mut writes: Vec<(Ref, Xform)> = Vec::new();
            let mut seen: HashSet<Ref> = HashSet::new();
            let anchored = |r: Ref| matches!(cdr.prop(r, "Anchored"), Some(Variant::Bool(true)));
            let cf = |r: Ref| rustudio_render::scene::xform_of(cdr, r);
            let transform = rbx_dom_weak::ustr("Transform");
            for &(_, cp) in &parts {
                if seen.contains(&cp) {
                    continue;
                }
                let members: HashSet<Ref> = g.assembly(cp).into_iter().collect();
                seen.extend(members.iter().copied());
                if members.contains(&root_c) || !g.grounded(cdr, cp) {
                    continue;
                }
                let anchor = g.root(cdr, cp);
                if c2s.contains_key(&anchor) || !anchored(anchor) {
                    continue;
                }
                let Some(at) = cf(anchor) else { continue };
                rejoined.extend(parts.iter().filter(|(_, c)| members.contains(c)).map(|(sr, _)| *sr));
                // Part1 = Part0 · C0 · Transform · C1⁻¹ (client_joints.rs); a
                // WeldConstraint keeps the offset its parts have.
                let mut placed: HashMap<Ref, Xform> = HashMap::from([(anchor, at)]);
                let mut queue = std::collections::VecDeque::from([anchor]);
                while let Some(p) = queue.pop_front() {
                    let pa = placed[&p];
                    for j in g.joints_of(p) {
                        let Some(ji) = cdr.dom.get_by_ref(j) else { continue };
                        if !rustudio_core::body::is_rigid_joint(&ji.class) || !rustudio_core::body::joint_enabled(cdr, j) {
                            continue;
                        }
                        let Some((a, b)) = rustudio_core::body::joint_parts(cdr, j) else { continue };
                        let other = if a == p { b } else if b == p { a } else { continue };
                        if placed.contains_key(&other) || !members.contains(&other) || anchored(other) {
                            continue;
                        }
                        let framed = (ji.class != "WeldConstraint" && ji.class != "RigidConstraint")
                            .then(|| rustudio_core::body::joint_frames_for(cdr, ji))
                            .flatten();
                        let xf = match framed {
                            Some((p0, _, c0, c1)) => {
                                let t = match ji.properties.get(&transform) {
                                    Some(Variant::CFrame(c)) => Xform::from_cframe(c),
                                    _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
                                };
                                let c0t = cf_mul(&c0, &t);
                                if p0 == p {
                                    cf_mul(&cf_mul(&pa, &c0t), &cf_inv(&c1))
                                } else {
                                    cf_mul(&cf_mul(&pa, &c1), &cf_inv(&c0t))
                                }
                            }
                            None => {
                                let (Some(now_p), Some(now_o)) = (cf(p), cf(other)) else { continue };
                                cf_mul(&pa, &cf_mul(&cf_inv(&now_p), &now_o))
                            }
                        };
                        placed.insert(other, xf);
                        queue.push_back(other);
                    }
                }
                placed.remove(&anchor);
                writes.extend(placed);
            }
            (rejoined, writes)
        });
        let key = rbx_dom_weak::ustr("CFrame");
        for (r, xf) in writes {
            let same = rustudio_render::scene::xform_of(cd, r)
                .is_some_and(|o| (o.pos - xf.pos).length() < 1e-4 && o.rot.abs_diff_eq(xf.rot, 1e-5));
            if same {
                continue;
            }
            if let Some(inst) = cd.dom.get_by_ref_mut(r) {
                inst.properties.insert(key, Variant::CFrame(xf.to_cframe()));
            }
            cd.mark_prop(r, key);
        }
        ch.client_rejoined = rejoined;
    }

    /// stepHumanoid: the body, the sensors, the
    /// timers, the transition table and the state's update.
    pub(super) fn hum_pre(&mut self, dt: f32) -> HumFrameOut {
        let mut out = HumFrameOut::default();
        let Some((humanoid, model, root, rig_type)) = self
            .play
            .as_ref()
            .and_then(|s| s.character.as_ref())
            .map(|c| (c.humanoid, c.model, c.rig.root, c.rig_type))
        else {
            return out;
        };
        let is_network_peer = self.play.as_ref().is_some_and(PlaySession::network_proxy);
        // The character can leave the DOM (a replicated delete: a round's
        // reset, a death) before the Player's next Character arrives and
        // replaces it here: nothing of it is stepped meanwhile
        // (descendants_of on the removed model panicked the gameplay thread).
        if [model, root, humanoid].iter().any(|r| self.doc.dom.get_by_ref(*r).is_none()) {
            if is_network_peer {
                self.revoke_peer_char_ownership(model, root);
            }
            return out;
        }
        let want_client_owned = is_network_peer
            && self.play.as_ref().is_some_and(|s| {
                let seated = s
                    .character
                    .as_ref()
                    .is_some_and(|c| c.state == State::Seated || c.seat.is_some());
                !s.authority.server
                    && !s.character_server_owned(&self.doc)
                    && !s.character.as_ref().is_some_and(|c| c.dead)
                    && !s.map.gameplay_paused()
                    && s.map.s2c.contains_key(&model)
                    && s.map.s2c.contains_key(&root)
                    && (seated || !Self::server_only_joined_anchor(&self.doc, s, root))
            });
        if want_client_owned {
            return self.hum_pre_remote_owned(dt, humanoid, model, root);
        }
        if is_network_peer {
            self.revoke_peer_char_ownership(model, root);
        }
        // Its owner moved its own copy out of its Workspace: the body holds
        // where it was and nothing of it is stepped (`owner_has_character`).
        if !self.owner_has_character(model) {
            if let Some(s) = self.play.as_mut() {
                let at = s.character.as_ref().and_then(|c| c.last_root);
                s.physics.anchor_humanoid(model, at);
            }
            return out;
        }
        out.humanoid = humanoid;
        {
            let _scope = rustudio_core::bench::scope("hum_body_refresh");
            self.ensure_hum_body(model, root);
        }
        // A script moved the root (PivotTo, CFrame, either side): the body
        // goes there (Roblox moves the whole assembly).
        {
            let s = self.play.as_mut().expect("playing");
            let script_root = Self::hum_written_root(&self.doc, s);
            if let Some(peer) = s
                .client
                .as_mut()
                .and_then(|c| c.world.as_mut())
                .and_then(|w| w.play_peer.as_deref_mut())
            {
                peer.root_pose = None;
            }
            // An Anchored root or a root rigidly welded to an Anchored part (e.g.
            // Motor6D to a moving anchored craft) holds the body where its root
            // is; seated characters use seat_humanoid.
            let server_anchored = matches!(self.doc.prop(root, "Anchored"), Some(Variant::Bool(true)));
            if let Some(ch) = s.character.as_mut() {
                ch.server_anchor_fresh = server_anchored && !ch.server_anchored;
                ch.server_anchored = server_anchored;
            }
            let unseated = s.character.as_ref().is_some_and(|c| c.seat.is_none());
            let held = Self::root_anchored(&self.doc, s, root, unseated);
            let ch = s.character.as_mut().expect("character");
            if let Some(xf) = script_root {
                s.physics.teleport_humanoid(model, &xf);
                ch.last_root = Some(xf);
            }
            let at = if held {
                rustudio_render::scene::xform_of(&self.doc, root).or(ch.last_root)
            } else {
                None
            };
            if let Some(xf) = at {
                ch.last_root = Some(xf);
            }
            s.physics.anchor_humanoid(model, at);
        }
        // What the client's PreAnimation / RenderStepped wrote (again after PreSimulation:
        // `hum_client_writes`).
        out.control_seq = out.control_seq.max(self.hum_client_writes(model));
        // The client's Humanoid values (it owns the character).
        let speed = self.owned_humanoid_f32(humanoid, "WalkSpeed", mech::WALK_SPEED);
        let use_power = matches!(self.owned_humanoid_prop(humanoid, "UseJumpPower"), Some(Variant::Bool(true)));
        let server_gravity = self.play.as_ref().map(|s| s.physics.gravity).unwrap_or(mech::GRAVITY);
        let char_server_owned = self.character_server_owned();
        let peer_gravity = self
            .play
            .as_ref()
            .filter(|_| !char_server_owned)
            .and_then(|s| s.client.as_ref()?.world.as_ref()?.play_peer.as_deref()?.workspace_gravity)
            .filter(|g| g.is_finite());
        let client_gravity = peer_gravity.or_else(|| {
            self.play
                .as_ref()
                .filter(|_| !char_server_owned)
                .and_then(|s| s.other_doc.as_ref())
                .and_then(|cd| cd.workspace().and_then(|w| rustudio_render::scene::f32_of(cd.prop(w, "Gravity"))))
                .filter(|g| g.is_finite())
        });
        let gravity = client_gravity.unwrap_or(server_gravity);
        // GetJumpVelocity.
        let jump_velocity = if use_power {
            self.owned_humanoid_f32(humanoid, "JumpPower", mech::JUMP_POWER)
        } else {
            ((2.0 * gravity * self.owned_humanoid_f32(humanoid, "JumpHeight", mech::JUMP_HEIGHT)).max(0.0).sqrt()
                / mech::JUMP_TAKEOFF_FACTOR)
                .clamp(0.0, mech::JUMP_SPEED_MAX)
        };
        let max_slope = self.owned_humanoid_f32(humanoid, "MaxSlopeAngle", mech::MAX_SLOPE_DEG);
        let (move_dir, auto_rotate) = self.client_move_request(humanoid);
        let (target, mut jump_req, at) = self
            .play
            .as_mut()
            .map(|s| {
                (
                    s.game.move_target,
                    std::mem::take(&mut s.game.jump),
                    s.character.as_ref().and_then(|c| c.last_root).map(|x| x.pos).unwrap_or(Vec3::ZERO),
                )
            })
            .unwrap_or((None, false, Vec3::ZERO));
        // Under Server Authority, `Humanoid.Jump` is a boolean property driven
        // on the server (Studio 0.750: `Humanoid jump` at
        //; PlayerModule's `ControlModule:ProcessInputs` runs in
        // `BindToAnimation` before `stepHumanoid` and writes
        // `humanoid.Jump = jumpTrigger or false`). If `Humanoid.Jump` on the
        // authoritative server Document was overwritten to `false` before
        // `hum_pre`, clear the latched jump request.
        if self.play.as_ref().is_some_and(|s| s.authority.server)
            && matches!(self.doc.prop(humanoid, "Jump"), Some(Variant::Bool(false)))
        {
            jump_req = false;
        }
        // The client's Humanoid Jump goes to the server (JumpReplicate) with
        // each set: this step's request stands for it (`replicate_owner_props`).
        if let Some(ch) = self.play.as_mut().and_then(|s| s.character.as_mut()) {
            ch.jump_request = jump_req;
        }
        // MoveDirection (H), else Humanoid:MoveTo's (H).
        let mut dir = move_dir;
        let mut mag = move_dir.length().min(1.0);
        if dir != Vec3::ZERO {
            if let Some(s) = self.play.as_mut() {
                s.game.move_target = None;
            }
        } else if let Some(t) = target {
            let mut to = t - at;
            to.y = 0.0;
            if to.length() < mech::MOVE_TO_REACHED {
                if let Some(s) = self.play.as_mut() {
                    s.game.move_target = None;
                }
                self.with_side(Side::Server, |rt, _, _| rt.fire(humanoid, "MoveToFinished", vec![Value::Boolean(true)]));
                dir = Vec3::ZERO;
                mag = 0.0;
            } else {
                dir = to.normalize();
                mag = 1.0;
            }
        }
        // ChangeState from scripts.
        let (forced_req, states_off) = {
            let s = self.play.as_mut().expect("playing");
            (s.game.forced_state.take(), s.game.states_off.clone())
        };
        // Seats (SeatWeld made / removed by the server library, as before).
        let seated_state = self.play.as_ref().and_then(|s| s.character.as_ref()).is_some_and(|c| c.state == State::Seated);
        // The SeatPart as the frame starts (the server takes the SeatWeld
        // away 7–23 ms after a jump: measure/seat-jump.md; the jump predicate
        // still sees the seat).
        let had_seat = self.play.as_ref().and_then(|s| s.character.as_ref()).is_some_and(|c| c.seat.is_some());
        // A jump gets a seated character up only when it could jump: its
        // Jumping state enabled and a jump height above 0. Studio 0.749
        // keeps it seated otherwise (SetStateEnabled(Jumping, false), or
        // JumpHeight 0, then Space or Humanoid.Jump: measured), which is how
        // a game turns Space into a car's handbrake.
        let seat_jump = jump_req && seated_state && !states_off.contains("Jumping") && jump_velocity > 0.0;
        out.seat_change = self.update_seat(humanoid, seat_jump, dt);
        let seat_root = self.seat_root_xform();
        let hold = self.character_hold();
        if out.seat_change.as_ref().is_some_and(|sc| sc.active) {
            if let (Some(xf), Some(ch)) = (seat_root, self.play.as_mut().and_then(|s| s.character.as_mut())) {
                ch.last_root = Some(xf);
            }
        }
        let sit = matches!(self.doc.prop(humanoid, "Sit"), Some(Variant::Bool(true)))
            || matches!(self.owned_humanoid_prop(humanoid, "Sit"), Some(Variant::Bool(true)));
        let platform = matches!(self.doc.prop(humanoid, "PlatformStand"), Some(Variant::Bool(true)))
            || matches!(self.owned_humanoid_prop(humanoid, "PlatformStand"), Some(Variant::Bool(true)));
        // The owner's Health (a LocalScript setting Health = 0 kills its
        // character, as in Studio's T14 probe).
        let health = self.owned_humanoid_f32(humanoid, "Health", 100.0).min(self.humanoid_f32(humanoid, "Health", 100.0));
        let camera_relative = {
            let s = self.play.as_ref().expect("playing");
            // Server Authority or server-owned character: client CameraRelative
            // yaw does not drive the server's root directly.
            if let Some(peer) = s.client.as_ref().and_then(|c| c.world.as_ref()).and_then(|w| w.play_peer.as_deref()) {
                (!char_server_owned)
                    .then(|| peer.camera_yaw.filter(|y| y.is_finite()))
                    .flatten()
            } else {
                (s.camera_relative && !char_server_owned).then(|| {
                    let look = self.cam.forward();
                    rustudio_physics::humanoid::yaw_of_look(look)
                })
            }
        };
        // The character collides as its HumanoidRootPart's CollisionGroup.
        {
            let s = self.play.as_mut().expect("playing");
            let from = |d: &Document, r: Ref| match d.prop(r, "CollisionGroup") {
                Some(Variant::String(g)) if !g.is_empty() => Some(g),
                _ => None,
            };
            let peer_group = (!char_server_owned)
                .then(|| {
                    s.client
                        .as_ref()?
                        .world
                        .as_ref()?
                        .play_peer
                        .as_deref()?
                        .collision_group
                        .clone()
                })
                .flatten()
                .filter(|g| !g.is_empty() && g != rustudio_core::collision_groups::DEFAULT);
            let g = peer_group
                .or_else(|| {
                    s.map
                        .s2c
                        .get(&root)
                        .filter(|_| !char_server_owned)
                        .and_then(|c| s.other_doc.as_ref().and_then(|cd| from(cd, *c)))
                        .filter(|g| g != rustudio_core::collision_groups::DEFAULT)
                })
                .or_else(|| from(&self.doc, root))
                .unwrap_or_else(|| rustudio_core::collision_groups::DEFAULT.to_string());
            s.physics.char_group = g;
        }
        let mut own: HashSet<Ref> = self
            .doc
            .dom
            .descendants_of(model)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .map(|i| i.referent())
            .collect();
        if let Some(ch) = self.play.as_ref().and_then(|s| s.character.as_ref()) {
            own.extend(ch.carried.iter().copied());
        }
        if let Some(s) = self.play.as_ref().filter(|_| !char_server_owned) {
            if let (Some(cd), Some(&cm)) = (s.other_doc.as_ref(), s.map.s2c.get(&model)) {
                for i in cd.dom.descendants_of(cm) {
                    let cr = i.referent();
                    if doc::is_a(&i.class, "BasePart") && !s.map.c2s.contains_key(&cr) {
                        own.insert(cr);
                    }
                }
            }
        }
        // The ladder reach scales with the character Model's scale
        // (Studio: Humanoid = its parent, a Model:), not
        // with the head. Studio 0.747, default R15 (Head.Size.Y 1.182): a
        // part's face is climbed from a root centre up to 1.1994 studs away
        // (1.2 × scale 1), a TrussPart from 1.8001 (the broad query).
        let head_y = rustudio_render::scene::f32_of(self.doc.prop(model, "Scale")).unwrap_or(1.0);
        let anchored = self
            .play
            .as_ref()
            .is_some_and(|s| Self::root_anchored(&self.doc, s, root, !seated_state && !had_seat && seat_root.is_none()));
        let hip_height = self.owned_humanoid_f32(humanoid, "HipHeight", 0.0);
        let legs = if rig_type == RigType::R6 { self.owned_r6_legs(model) } else { 0.0 };
        let eval_sm = self.evaluate_state_machine(humanoid);
        let (root_xf, root_v, root_w, shape) = {
            let s = self.play.as_mut().expect("playing");
            s.physics.sync_gravity(&self.doc);
            let grav_override = client_gravity.filter(|&g| (g - s.physics.gravity).abs() > 1e-4);
            s.physics.set_humanoid_gravity(model, grav_override);
            let ch = s.character.as_mut().expect("character");
            ch.shape.hip = legs + hip_height;
            let Some((root_xf, root_v, root_w)) = s.physics.humanoid_root(model) else { return out };
            (root_xf, root_v, root_w, ch.shape)
        };
        let rot = glam::Quat::from_mat3(&root_xf.rot);
        // Update any ControllerPartSensors (Floor / Ladder) attached to the
        // character before BindToSimulation runs so LuaCharacterController /
        // AvatarAbilities sees fresh SensedPart, HitFrame, HitNormal, SensedMaterial.
        self.update_controller_sensors(model, root, root_xf, rot, &shape, head_y, &own);
        if !eval_sm {
            let forced = forced_req.and_then(|n| State::from_name(&n));
            let s = self.play.as_mut().expect("playing");
            let ch = s.character.as_mut().expect("character");
            let mut hd = std::mem::take(&mut ch.dynamic);
            let mut change: Option<(State, State)> = None;
            if health <= 0.0 && ch.state != State::Dead {
                change = Some((ch.state, State::Dead));
            } else if let Some(st) = forced {
                if st != ch.state {
                    change = Some((ch.state, st));
                }
            }
            if let Some((_, to)) = change {
                ch.state = to;
                s.state_sim_gen = s.state_sim_gen.wrapping_add(1);
                ch.state_sim_gen = s.state_sim_gen;
                hd.hum.state = to;
                ch.ladder_wait = 0;
                ch.last_speed = -1.0;
                out.limbs_off = true;
            }
            out.state_change = change;
            out.active_input = !anchored && health > 0.0 && (mag > 0.0 || jump_req);
            {
                let sp = match ch.state {
                    State::Running => Some(Vec3::new(root_v.x, 0.0, root_v.z).length()),
                    State::Swimming => Some(root_v.length()),
                    State::Climbing => Some(root_v.y),
                    _ => None,
                };
                if let Some(sp) = sp {
                    let sp = if sp.abs() < 0.5 { 0.0 } else { sp };
                    let last = ch.last_speed;
                    let sign = (last < 0.0 && sp > 0.0) || (last > 0.0 && sp < 0.0);
                    if sp.abs() < last.abs() * 0.95 || last.abs() * 1.05 < sp.abs() || sign {
                        ch.last_speed = sp;
                        if ch.state == State::Running {
                            out.running_speed = Some(sp);
                        } else {
                            out.move_event = Some((ch.state.enum_name(), sp));
                        }
                    }
                }
            }
            let state_after = ch.state;
            s.physics.seat_humanoid(model, ch.seat.zip(seat_root));
            let died = matches!(change, Some((_, State::Dead)));
            ch.dynamic = hd;
            if died {
                self.server_death(humanoid);
                self.kill_character();
                return out;
            }
            if let Some(s) = self.play.as_mut() {
                // Classic Humanoid forces are off; `physics::Physics::controllers`
                // steps any `ControllerManager` on this character at 240 Hz.
                s.physics.set_humanoid_ctl(model, None);
                let air_parts: Vec<Ref> = [self.doc.find_named(model, "Head"), Some(root)].into_iter().flatten().collect();
                s.physics.humanoid_air_friction(model, &air_parts, false);
            }
            self.sync_client_controller_manager(model);
            let loose = self
                .play
                .as_mut()
                .is_some_and(|s| sync_loose_limbs(&mut self.doc, &mut s.physics, model, root, state_after, false));
            if out.limbs_off && !loose {
                self.hum_state_collide(model, state_after);
            }
            self.hum_sync_collide(model);
            return out;
        }
        let requires_neck = !matches!(
            self.owned_humanoid_prop(humanoid, "RequiresNeck"),
            Some(Variant::Bool(false))
        );
        let s = self.play.as_mut().expect("playing");
        let doc = &self.doc;
        let ch = s.character.as_mut().expect("character");
        let mut hd = std::mem::take(&mut ch.dynamic);
        if let Some(c) = s.physics.humanoid_ctl(model) {
            hd.hum = c.hum.clone();
        }
        // The full hip: ½ root.Size.Y, R6's longer leg, HipHeight.
        let full_hip = shape.root_size.y * 0.5 + legs + hip_height;
        let inp = FrameIn {
            dt,
            move_dir: dir,
            move_mag: mag,
            walk_speed: speed,
            auto_rotate,
            camera_relative,
            jump: jump_req,
            jump_velocity,
            sit,
            has_seat: had_seat || seat_root.is_some(),
            platform_stand: platform,
            dead: health <= 0.0,
            anchored,
            floor: None,
            full_hip,
            cos_max_slope: max_slope.to_radians().cos(),
            ladder: false,
            in_water: false,
            submerged: false,
            scale: head_y,
            root_rot: root_xf.rot,
            root_pos: root_xf.pos,
            root_v,
            root_w,
            torso_up: Some(root_xf.rot.y_axis),
            no_neck: false,
        };
        out.active_input = !anchored && health > 0.0 && (mag > 0.0 || jump_req);
        let change = hd.drive(
            &mut s.physics, doc, model, root, shape, &own, &states_off, forced_req,
            requires_neck, &mut ch.ladder, &mut ch.ladder_wait, inp,
        );
        // Sample the server's own floor only when the owning client's link
        // hides replicated parts or the character is standing on a client-only
        // proxy part; otherwise both sides share the same floor ray hit.
        let need_server_floor = senses_floor(hd.hum.state)
            && (s.physics.has_client_hidden_parts()
                || hd.floor_part.is_some_and(|p| s.physics.is_client_proxy_part(p)));
        if need_server_floor {
            let sf = s.physics.find_floor_server(root_xf.pos, rot, &shape, hd.server_had_floor, &own);
            hd.server_had_floor = sf.is_some();
            hd.server_floor_part = sf.and_then(|f| f.part);
        } else {
            hd.server_had_floor = senses_floor(hd.hum.state) && hd.had_floor;
            hd.server_floor_part = hd.floor_part.filter(|_| hd.server_had_floor);
        }
        out.state_change = change;
        if change.is_some() {
            out.limbs_off = true;
        }
        if let Some((_, to)) = change {
            ch.state = to;
            s.state_sim_gen = s.state_sim_gen.wrapping_add(1);
            ch.state_sim_gen = s.state_sim_gen;
            ch.ladder_wait = 0;
            // A new state's first speed is always told (Studio fires
            // Running(0) in the frame Landed → Running: feel/traces/studio.log).
            ch.last_speed = -1.0;
        }
        // Humanoid.Running / Swimming / Climbing (Studio, called once a
        // frame from the Humanoid's step Studio after the state step,
        // with the velocity the frame started with): Running (state 8) tells
        // the horizontal speed, Swimming (4) the speed, Climbing (12) the
        // signed vertical velocity. A speed under 0.5 is
        // 0; the signal fires when it left the last told value's ±5 % band
        // (< 0.95 × or > 1.05 ×, ) or changed
        // sign, and that value (H, one for all three) is then the last.
        {
            let sp = match hd.hum.state {
                State::Running => Some(Vec3::new(root_v.x, 0.0, root_v.z).length()),
                State::Swimming => Some(root_v.length()),
                State::Climbing => Some(root_v.y),
                _ => None,
            };
            if let Some(sp) = sp {
                let sp = if sp.abs() < 0.5 { 0.0 } else { sp };
                let last = ch.last_speed;
                let sign = (last < 0.0 && sp > 0.0) || (last > 0.0 && sp < 0.0);
                if sp.abs() < last.abs() * 0.95 || last.abs() * 1.05 < sp.abs() || sign {
                    ch.last_speed = sp;
                    if hd.hum.state == State::Running {
                        out.running_speed = Some(sp);
                    } else {
                        out.move_event = Some((hd.hum.state.enum_name(), sp));
                    }
                }
            }
        }
        let state_after = hd.hum.state;
        // Sitting is a weld into the seat's assembly; so is a weld to a loose
        // part whose assembly the character joins (`weld_hold`).
        s.physics.seat_humanoid(model, hold);
        let died = matches!(change, Some((_, State::Dead)));
        ch.dynamic = hd;
        if died {
            // Dead (event 0): the server's Health follows and the assembly
            // splits (BreakJointsOnDeath).
            self.server_death(humanoid);
            self.kill_character();
            return out;
        }
        // Live Ragdoll / Physics limb articulation (and PlatformStanding when a
        // ragdoll script has disabled non-root rig joints): split the character
        // into articulated dynamic limb bodies and re-couple on exit.
        let loose = self
            .play
            .as_mut()
            .is_some_and(|s| sync_loose_limbs(&mut self.doc, &mut s.physics, model, root, state_after, true));
        if out.limbs_off && !loose {
            self.hum_state_collide(model, state_after);
        }
        self.hum_sync_collide(model);
        out
    }

    /// Revokes `ClientOwned` authority back to `ServerOwned` for a networked
    /// peer and queues the revocation `PeerCharGrant` even if `model` or `root`
    /// already left `self.doc` or `s.map.s2c`.
    fn revoke_peer_char_ownership(&mut self, model: Ref, root: Ref) {
        let Some(s) = self.play.as_mut() else { return };
        s.physics.set_humanoid_remote_owned(model, false);
        let doc_root = rustudio_render::scene::xform_of(&self.doc, root);
        let (last_root, vel, st) = s
            .character
            .as_ref()
            .map_or((None, Vec3::ZERO, State::Running), |c| (c.last_root, c.velocity, c.state));
        if let Some(peer) = s
            .client
            .as_mut()
            .and_then(|c| c.world.as_mut())
            .and_then(|w| w.play_peer.as_deref_mut())
        {
            let owner = &mut peer.char_owner;
            if owner.mode != rustudio_engine::runtime::PeerCharMode::ServerOwned
                || owner.character != Some(model)
            {
                owner.epoch = owner.epoch.wrapping_add(1).max(1);
                owner.mode = rustudio_engine::runtime::PeerCharMode::ServerOwned;
                owner.character = Some(model);
                owner.root = Some(root);
                owner.latest_pose = None;
                owner.pending_sub_positions.clear();
                owner.active_client_touch_pairs.clear();
                let pose = doc_root
                    .or(last_root)
                    .unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
                owner.pending_grant = Some(rustudio_engine::runtime::PeerCharGrant {
                    model,
                    root,
                    epoch: owner.epoch,
                    mode: rustudio_engine::runtime::PeerCharMode::ServerOwned,
                    pose,
                    lin_vel: vel,
                    ang_vel: Vec3::ZERO,
                    state: st,
                    snap_pose: true,
                });
            }
        }
    }

    /// Host-side `hum_pre` for a Classic ClientOwned networked character:
    /// switches the server `HumBody` to kinematic remote-owned mode, fences
    /// explicit server teleports/spawns/anchors/seats with monotonic epochs,
    /// and applies validated `ToHost::CharacterPose` samples from the owner.
    fn hum_pre_remote_owned(&mut self, dt: f32, humanoid: Ref, model: Ref, root: Ref) -> HumFrameOut {
        use rustudio_engine::runtime::{PeerCharGrant, PeerCharMode};
        let mut out = HumFrameOut::default();
        out.humanoid = humanoid;
        {
            let _scope = rustudio_core::bench::scope("hum_body_refresh");
            self.ensure_hum_body(model, root);
        }
        if let Some(s) = self.play.as_mut() {
            s.physics.set_humanoid_remote_owned(model, true);
        }
        let jump_req = self
            .play
            .as_mut()
            .map(|s| std::mem::take(&mut s.game.jump))
            .unwrap_or(false);
        if let Some(ch) = self.play.as_mut().and_then(|s| s.character.as_mut()) {
            ch.jump_request = jump_req;
        }
        let states_off = self
            .play
            .as_ref()
            .map(|s| s.game.states_off.clone())
            .unwrap_or_default();
        let seated_state = self
            .play
            .as_ref()
            .and_then(|s| s.character.as_ref())
            .is_some_and(|c| c.state == State::Seated || c.seat.is_some());
        let use_power = matches!(self.owned_humanoid_prop(humanoid, "UseJumpPower"), Some(Variant::Bool(true)));
        let gravity = self.play.as_ref().map(|s| s.physics.gravity).unwrap_or(mech::GRAVITY);
        let jump_velocity = if use_power {
            self.owned_humanoid_f32(humanoid, "JumpPower", mech::JUMP_POWER)
        } else {
            ((2.0 * gravity * self.owned_humanoid_f32(humanoid, "JumpHeight", mech::JUMP_HEIGHT))
                .max(0.0)
                .sqrt()
                / mech::JUMP_TAKEOFF_FACTOR)
                .clamp(0.0, mech::JUMP_SPEED_MAX)
        };
        let seat_jump = jump_req && seated_state && !states_off.contains("Jumping") && jump_velocity > 0.0;
        out.seat_change = self.update_seat(humanoid, seat_jump, dt);
        let seat_root = self.seat_root_xform();
        let doc_root = rustudio_render::scene::xform_of(&self.doc, root);
        let unseated = !seated_state && seat_root.is_none();
        let server_anchored = matches!(self.doc.prop(root, "Anchored"), Some(Variant::Bool(true)))
            || (unseated
                && rustudio_engine::runtime::domains::world::part::with_graph(&self.doc, |g| {
                    g.grounded(&self.doc, root)
                }));

        let mut died_now = false;
        let mut applied_pose: Option<rustudio_engine::runtime::PeerCharPose> = None;
        let mut sub_positions: Vec<Vec3> = Vec::new();
        {
            let s = self.play.as_mut().expect("playing");
            let ch = s.character.as_mut().expect("character");
            ch.server_anchor_fresh = server_anchored && !ch.server_anchored;
            ch.server_anchored = server_anchored;
            let anchor_fresh = ch.server_anchor_fresh;
            let cur_state = ch.state;
            let cur_vel = ch.velocity;
            let ch_last_root = ch.last_root;
            let seat_activated = out.seat_change.as_ref().is_some_and(|sc| sc.active);
            let owner = s
                .client
                .as_mut()
                .and_then(|c| c.world.as_mut())
                .and_then(|w| w.play_peer.as_deref_mut())
                .map(|p| &mut p.char_owner);
            if let Some(owner) = owner {
                let server_teleported = owner.last_applied_root.is_some_and(|last| {
                    doc_root.is_some_and(|cur| {
                        (cur.pos - last.pos).length() > 1e-4
                            || !(cur.rot - last.rot).abs_diff_eq(Mat3::ZERO, 1e-4)
                    })
                });
                let new_character = owner.character != Some(model);
                let mode_changed = owner.mode != PeerCharMode::ClientOwned;
                let need_grant = mode_changed || new_character || server_teleported || anchor_fresh || seat_activated;
                if need_grant {
                    owner.epoch = owner.epoch.wrapping_add(1).max(1);
                    owner.mode = PeerCharMode::ClientOwned;
                    owner.character = Some(model);
                    owner.root = Some(root);
                    if new_character {
                        owner.active_client_touch_pairs.clear();
                    }
                    let grant_pose = if seat_activated {
                        seat_root.or(doc_root).or(ch_last_root)
                    } else {
                        doc_root.or(ch_last_root)
                    }
                    .unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
                    let (lin_vel, ang_vel) = if new_character || anchor_fresh || seat_activated {
                        (Vec3::ZERO, Vec3::ZERO)
                    } else if server_teleported {
                        (cur_vel, Vec3::ZERO)
                    } else {
                        s.physics
                            .humanoid_root_now(model)
                            .map_or((cur_vel, Vec3::ZERO), |(_, v, w)| (v, w))
                    };
                    s.physics.apply_remote_humanoid_pose(model, &grant_pose, lin_vel, ang_vel);
                    owner.last_applied_root = Some(grant_pose);
                    ch.last_root = Some(grant_pose);
                    if owner.latest_pose.as_ref().is_some_and(|p| p.epoch < owner.epoch) {
                        owner.latest_pose = None;
                        owner.pending_sub_positions.clear();
                    }
                    owner.pending_grant = Some(PeerCharGrant {
                        model,
                        root,
                        epoch: owner.epoch,
                        mode: PeerCharMode::ClientOwned,
                        pose: grant_pose,
                        lin_vel,
                        ang_vel,
                        state: cur_state,
                        snap_pose: true,
                    });
                }
                if server_anchored {
                    // While the server holds the root anchored or welded to a
                    // grounded assembly, discard incoming client poses so the
                    // character cannot drift off its server anchor.
                    owner.latest_pose = None;
                    owner.pending_sub_positions.clear();
                } else if owner.latest_pose.as_ref().is_some_and(|p| p.epoch == owner.epoch && p.model == model) {
                    applied_pose = owner.latest_pose.take();
                    sub_positions = std::mem::take(&mut owner.pending_sub_positions);
                    if let Some(p) = &applied_pose {
                        owner.acked_epoch = p.epoch;
                    }
                }
            }
        }
        if let Some(pose) = applied_pose {
            let s = self.play.as_mut().expect("playing");
            s.physics
                .apply_remote_humanoid_pose(model, &pose.root_pose, pose.lin_vel, pose.ang_vel);
            let ch = s.character.as_mut().expect("character");
            ch.last_root = Some(pose.root_pose);
            ch.body.pos = pose.root_pose.pos - Vec3::Y * ch.root_lift;
            ch.yaw = rustudio_physics::humanoid::yaw_of_look(-pose.root_pose.rot.z_axis);
            ch.velocity = pose.lin_vel;
            if pose.state != ch.state || !pose.state_changes.is_empty() {
                if !pose.state_changes.is_empty() {
                    let mut all = pose.state_changes;
                    out.state_change = all.pop();
                    out.earlier_state_changes = all;
                } else {
                    out.state_change = Some((ch.state, pose.state));
                }
                ch.state = pose.state;
                s.state_sim_gen = s.state_sim_gen.wrapping_add(1);
                ch.state_sim_gen = s.state_sim_gen;
                ch.dynamic.hum.state = pose.state;
            }
            out.running_speed = pose.running_speed;
            out.move_event = pose.move_event.map(|(st, sp)| (st.enum_name(), sp));
            out.remote_sub_positions = sub_positions;
            out.remote_limb_poses = pose.limb_poses;
            died_now = pose.died;
        }
        let server_health = self.humanoid_f32(humanoid, "Health", 100.0);
        if died_now || server_health <= 0.0 {
            self.server_death(humanoid);
            if let Some(s) = self.play.as_mut() {
                s.physics.set_humanoid_remote_owned(model, false);
                if let Some(peer) = s
                    .client
                    .as_mut()
                    .and_then(|c| c.world.as_mut())
                    .and_then(|w| w.play_peer.as_deref_mut())
                {
                    let owner = &mut peer.char_owner;
                    owner.epoch = owner.epoch.wrapping_add(1).max(1);
                    owner.mode = PeerCharMode::ServerOwned;
                    owner.latest_pose = None;
                    owner.pending_sub_positions.clear();
                    owner.active_client_touch_pairs.clear();
                    let p = rustudio_render::scene::xform_of(&self.doc, root)
                        .unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
                    owner.pending_grant = Some(PeerCharGrant {
                        model,
                        root,
                        epoch: owner.epoch,
                        mode: PeerCharMode::ServerOwned,
                        pose: p,
                        lin_vel: Vec3::ZERO,
                        ang_vel: Vec3::ZERO,
                        state: State::Dead,
                        snap_pose: true,
                    });
                }
            }
            self.kill_character();
        }
        out
    }

    /// Kills the server's Humanoid of a player's character: it reads Dead and
    /// its Health is 0. HealthChanged fires here, and Died comes later with
    /// StateChanged (`HumPhaseEvents::fire`; the server's follow the owner's by
    /// about two frames, probe T14srv_parts, lane DEATH).
    fn server_death(&mut self, humanoid: Ref) {
        let set = self
            .with_side(Side::Server, |rt, _, _| {
                if let Some(mut w) = rt.world_mut() {
                    w.humanoid_states.insert(humanoid, State::Dead.enum_name());
                }
                rt.apply_prop(humanoid, "Health", Variant::Float32(0.0));
                rt.dispatch();
            })
            .is_some();
        if !set {
            if let Some(inst) = self.doc.dom.get_by_ref_mut(humanoid) {
                inst.properties.insert(ustr("Health"), Variant::Float32(0.0));
            }
            self.doc.mark_prop(humanoid, ustr("Health"));
        }
        self.record(RepOp::Prop(humanoid, "Health".into()));
    }

    /// Sets a dead character's Health back to 0 at every step on the server, as
    /// `step_humanoids` (domains/anim.rs) does for other Humanoids, so the
    /// Health script can't bring it back up. A character whose root fell out of
    /// the world is left alone (measured in Studio Play 2026-12-22: 3 s after a
    /// death Health is 0, after a fall 2.02).
    pub(super) fn hold_dead_health(&mut self) {
        let Some((humanoid, root)) = self
            .play
            .as_ref()
            .and_then(|s| s.character.as_ref())
            .filter(|c| c.dead)
            .map(|c| (c.humanoid, c.rig.root))
        else {
            return;
        };
        if self.doc.exists(humanoid) && self.doc.exists(root) && self.humanoid_f32(humanoid, "Health", 0.0) != 0.0 {
            self.server_death(humanoid);
        }
    }

    /// Whether `Humanoid.EvaluateStateMachine` is enabled (true by default).
    fn evaluate_state_machine(&self, humanoid: Ref) -> bool {
        !matches!(self.owned_humanoid_prop(humanoid, "EvaluateStateMachine"), Some(Variant::Bool(false)))
    }

    /// Updates `ControllerPartSensor` instances attached to the character's
    /// `ControllerManager` (or parented under `HumanoidRootPart`) when their
    /// `UpdateType` is `OnRead` (0). Writes results to both the server document
    /// and the client copy so `BindToSimulation` (`AvatarAbilities`) on both
    /// sides observes live `SensedPart`, `HitFrame`, `HitNormal`, `SensedMaterial`.
    fn update_controller_sensors(
        &mut self,
        model: Ref,
        root: Ref,
        root_xf: Xform,
        rot: glam::Quat,
        shape: &rustudio_physics::physics::HumShape,
        scale: f32,
        own: &HashSet<Ref>,
    ) {
        let mut sensors: Vec<Ref> = Vec::new();
        let cm = self.doc.dom.descendants_of(model).find(|i| i.class == "ControllerManager").map(|i| i.referent());
        let sensor_cls = ustr("ControllerPartSensor");
        if let Some(cm) = cm {
            for prop in ["GroundSensor", "ClimbSensor"] {
                if let Some(Variant::Ref(r)) = self.doc.prop(cm, prop) {
                    if self.doc.class_of(r) == Some(sensor_cls) && !sensors.contains(&r) {
                        sensors.push(r);
                    }
                }
            }
        }
        if let Some(root_inst) = self.doc.dom.get_by_ref(root) {
            for &child in root_inst.children() {
                if self.doc.class_of(child) == Some(sensor_cls) && !sensors.contains(&child) {
                    sensors.push(child);
                }
            }
        }
        if sensors.is_empty() {
            return;
        }
        let facing = -root_xf.rot.z_axis;
        let facing = Vec3::new(facing.x, 0.0, facing.z).normalize_or(Vec3::NEG_Z);
        let mut results: Vec<(Ref, Ref, rbx_dom_weak::types::CFrame, rbx_dom_weak::types::Vector3, u32)> =
            Vec::with_capacity(sensors.len());
        {
            let Some(s) = self.play.as_ref() else { return };
            for sensor in sensors {
                // Enum.SensorUpdateType.Manual = 1; OnRead = 0 (default).
                if rustudio_render::scene::enum_u32(self.doc.prop(sensor, "UpdateType")) == Some(1) {
                    continue;
                }
                let mode = rustudio_render::scene::enum_u32(self.doc.prop(sensor, "SensorMode")).unwrap_or(0);
                let search_dist = rustudio_render::scene::f32_of(self.doc.prop(sensor, "SearchDistance")).unwrap_or(0.0);
                match mode {
                    // Enum.SensorMode.Floor (0) | ClassicFloor (2)
                    0 | 2 => {
                        let had = matches!(self.doc.prop(sensor, "SensedPart"), Some(Variant::Ref(r)) if r.is_some());
                        let hit = if search_dist > 0.0 {
                            s.physics.find_floor_len(root_xf.pos, rot, shape.root_size, search_dist, had, own)
                        } else {
                            s.physics.find_floor(root_xf.pos, rot, shape, had, own)
                        };
                        if let Some(f) = hit {
                            let part = f.part.unwrap_or_else(Ref::none);
                            let pt = Vec3::new(f.point.x, f.y, f.point.z);
                            let cf = Xform { pos: pt, rot: Mat3::IDENTITY }.to_cframe();
                            let nrm = rbx_dom_weak::types::Vector3::new(f.normal.x, f.normal.y, f.normal.z);
                            let mat = f.part
                                .and_then(|p| rustudio_render::scene::enum_u32(self.doc.prop(p, "Material")))
                                .unwrap_or(256); // Enum.Material.Plastic
                            results.push((sensor, part, cf, nrm, mat));
                        } else {
                            results.push((
                                sensor,
                                Ref::none(),
                                Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe(),
                                rbx_dom_weak::types::Vector3::new(0.0, 0.0, 0.0),
                                1792, // Enum.Material.Air
                            ));
                        }
                    }
                    // Enum.SensorMode.Ladder (1) | ClassicLadder (3)
                    1 | 3 => {
                        let reach = if search_dist > 0.0 {
                            search_dist
                        } else {
                            (if shape.r6 { mech::CLIMB_REACH } else { mech::CLIMB_REACH_R15 }) * scale
                        };
                        let height = rustudio_render::scene::f32_of(self.doc.prop(sensor, "LadderSearchOffset"))
                            .filter(|v| *v > 0.0)
                            .unwrap_or(shape.hip + shape.root_size.y * 0.5);
                        if let Some((part, pt, nrm_v)) =
                            s.physics.ladder_hit_scaled(&self.doc, root_xf.pos, facing, height, reach, own)
                        {
                            let cf = Xform { pos: pt, rot: Mat3::IDENTITY }.to_cframe();
                            let nrm = rbx_dom_weak::types::Vector3::new(nrm_v.x, nrm_v.y, nrm_v.z);
                            let mat = rustudio_render::scene::enum_u32(self.doc.prop(part, "Material")).unwrap_or(256);
                            results.push((sensor, part, cf, nrm, mat));
                        } else {
                            results.push((
                                sensor,
                                Ref::none(),
                                Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe(),
                                rbx_dom_weak::types::Vector3::new(0.0, 0.0, 0.0),
                                1792,
                            ));
                        }
                    }
                    _ => {}
                }
            }
        }
        let write_sensor = |d: &mut Document,
                            sensor: Ref,
                            part: Ref,
                            cf: rbx_dom_weak::types::CFrame,
                            nrm: rbx_dom_weak::types::Vector3,
                            mat: u32| {
            let k_part = ustr("SensedPart");
            let k_cf = ustr("HitFrame");
            let k_nrm = ustr("HitNormal");
            let k_mat = ustr("SensedMaterial");
            let v_part = Variant::Ref(part);
            let v_cf = Variant::CFrame(cf);
            let v_nrm = Variant::Vector3(nrm);
            let v_mat = Variant::Enum(rbx_dom_weak::types::Enum::from_u32(mat));
            let Some(inst) = d.dom.get_by_ref_mut(sensor) else { return };
            let mut changed = [false; 4];
            if inst.properties.get(&k_part) != Some(&v_part) {
                inst.properties.insert(k_part, v_part);
                changed[0] = true;
            }
            if inst.properties.get(&k_cf) != Some(&v_cf) {
                inst.properties.insert(k_cf, v_cf);
                changed[1] = true;
            }
            if inst.properties.get(&k_nrm) != Some(&v_nrm) {
                inst.properties.insert(k_nrm, v_nrm);
                changed[2] = true;
            }
            if inst.properties.get(&k_mat) != Some(&v_mat) {
                inst.properties.insert(k_mat, v_mat);
                changed[3] = true;
            }
            if changed[0] { d.mark_prop(sensor, k_part); }
            if changed[1] { d.mark_prop(sensor, k_cf); }
            if changed[2] { d.mark_prop(sensor, k_nrm); }
            if changed[3] { d.mark_prop(sensor, k_mat); }
        };
        for (sensor, part, cf, nrm, mat) in results {
            write_sensor(&mut self.doc, sensor, part, cf, nrm, mat);
            if let Some(s) = self.play.as_mut() {
                if let (Some(cs), Some(cd)) = (s.map.s2c.get(&sensor).copied(), s.other_doc.as_mut()) {
                    let cpart = if part.is_some() {
                        s.map.s2c.get(&part).copied().unwrap_or_else(Ref::none)
                    } else {
                        Ref::none()
                    };
                    write_sensor(cd, cs, cpart, cf, nrm, mat);
                }
            }
        }
    }

    /// Mirrors client-authored `ControllerManager` and active controller properties
    /// onto the physics document when the owning client drives the character
    /// (`!server_auth`), so `Physics::controller_forces()` is the single 240 Hz
    /// source of truth with zero double-simulation.
    fn sync_client_controller_manager(&mut self, model: Ref) {
        if self.character_server_owned() {
            return;
        }
        let updates: Vec<(Ref, &'static str, Variant)> = {
            let Some(s) = self.play.as_ref() else { return };
            let Some(cd) = s.other_doc.as_ref() else { return };
            let Some(&cm_model) = s.map.s2c.get(&model) else { return };
            let Some(cm_c) = cd.dom.descendants_of(cm_model).find(|i| i.class == "ControllerManager").map(|i| i.referent()) else {
                return;
            };
            let Some(&cm_s) = s.map.c2s.get(&cm_c) else { return };
            let mut ops: Vec<(Ref, &'static str, Variant)> = Vec::new();
            for prop in ["BaseMoveSpeed", "BaseTurnSpeed", "MovingDirection", "FacingDirection", "UpDirection"] {
                if let Some(v) = cd.prop(cm_c, prop) {
                    ops.push((cm_s, prop, v));
                }
            }
            for ref_prop in ["ActiveController", "RootPart", "GroundSensor", "ClimbSensor"] {
                if let Some(Variant::Ref(cr)) = cd.prop(cm_c, ref_prop) {
                    if let Some(&sr) = s.map.c2s.get(&cr) {
                        ops.push((cm_s, ref_prop, Variant::Ref(sr)));
                    } else if cr.is_none() {
                        ops.push((cm_s, ref_prop, Variant::Ref(Ref::none())));
                    }
                }
            }
            if let Some(Variant::Ref(ac_c)) = cd.prop(cm_c, "ActiveController") {
                if let Some(&ac_s) = s.map.c2s.get(&ac_c) {
                    for prop in [
                        "GroundOffset", "AccelerationTime", "DecelerationTime", "BalanceMaxTorque",
                        "BalanceSpeed", "Friction", "FrictionWeight", "MoveSpeedFactor", "TurnSpeedFactor",
                        "StandForce", "StandSpeed", "RigidityEnabled", "BalanceRigidityEnabled",
                        "LinearImpulse", "VectorForce", "MaintainAngularMomentum", "MaintainLinearMomentum",
                        "MoveMaxForce", "TurnMaxTorque", "PitchMaxTorque", "PitchSpeedFactor",
                        "RollMaxTorque", "RollSpeedFactor",
                    ] {
                        if let Some(v) = cd.prop(ac_c, prop) {
                            ops.push((ac_s, prop, v));
                        }
                    }
                }
            }
            ops
        };
        for (r, prop, val) in updates {
            let key = ustr(prop);
            let same = self.doc.prop_key(r, key).as_ref() == Some(&val);
            if !same {
                if let Some(inst) = self.doc.dom.get_by_ref_mut(r) {
                    inst.properties.insert(key, val);
                }
                self.doc.mark_prop(r, key);
            }
        }
    }

    /// On a state change the Humanoid sets its limbs' CanCollide according to
    /// the new state (true in Swimming so all body parts participate in water
    /// buoyancy and drag; false in Running / Freefall / Jumping / GettingUp;
    /// Studio probe T17: a limb a script made collide stays so until the next
    /// state change; the HumanoidRootPart is never reset), on both copies.
    /// The torso collides again in every state but Jumping (measured in
    /// Studio, where Jumping turns it off for its one step; left as it is
    /// here). The Head keeps its own, like the HumanoidRootPart.
    fn hum_state_collide(&mut self, model: Ref, state: State) {
        let limbs: Vec<(Ref, bool)> = self
            .doc
            .dom
            .get_by_ref(model)
            .into_iter()
            .flat_map(|m| m.children())
            .filter_map(|&c| self.doc.dom.get_by_ref(c))
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .filter_map(|i| {
                let want = match rustudio_core::body::humanoid_can_collide(&i.name)? {
                    true if state == State::Jumping => return None,
                    true => true,
                    false => state == State::Swimming,
                };
                Some((i.referent(), want))
            })
            .collect();
        for (r, want) in limbs {
            let cur = !matches!(self.doc.prop(r, "CanCollide"), Some(Variant::Bool(false)));
            if cur != want {
                if let Some(inst) = self.doc.dom.get_by_ref_mut(r) {
                    inst.properties.insert(ustr("CanCollide"), Variant::Bool(want));
                }
                self.doc.mark_prop(r, ustr("CanCollide"));
            }
            if let Some(s) = self.play.as_mut() {
                if let (Some(c), Some(cd)) = (s.map.s2c.get(&r).copied(), s.other_doc.as_mut()) {
                    let cur = !matches!(cd.prop(c, "CanCollide"), Some(Variant::Bool(false)));
                    if cur != want {
                        if let Some(inst) = cd.dom.get_by_ref_mut(c) {
                            inst.properties.insert(ustr("CanCollide"), Variant::Bool(want));
                        }
                        cd.mark_prop(c, ustr("CanCollide"));
                    }
                }
            }
        }
    }

    /// The colliders follow each part's CanCollide and CollisionGroup (the
    /// owning client's copy).
    fn hum_sync_collide(&mut self, model: Ref) {
        let Some(s) = self.play.as_mut() else { return };
        let client = s.other_doc.as_ref().filter(|_| !s.character_server_owned(&self.doc));
        let mut collide: HashMap<Ref, bool> = HashMap::new();
        let mut groups: Vec<(Ref, &str)> = Vec::new();
        for i in self.doc.dom.descendants_of(model) {
            if !doc::is_a(&i.class, "BasePart") {
                continue;
            }
            let r = i.referent();
            let mine = client.zip(s.map.s2c.get(&r).copied());
            let v = mine.and_then(|(cd, c)| cd.prop(c, "CanCollide")).or_else(|| self.doc.prop(r, "CanCollide"));
            collide.insert(r, !matches!(v, Some(Variant::Bool(false))));
            let key = ustr("CollisionGroup");
            let g = mine.and_then(|(cd, c)| cd.dom.get_by_ref(c)).and_then(|c| c.properties.get(&key)).or_else(|| i.properties.get(&key));
            groups.push((r, match g {
                Some(Variant::String(g)) if !g.is_empty() => g.as_str(),
                _ => rustudio_core::collision_groups::DEFAULT,
            }));
        }
        if let Some(ch) = s.character.as_ref().filter(|c| c.model == model) {
            let key = ustr("CollisionGroup");
            for &r in &ch.carried {
                if collide.contains_key(&r) {
                    continue;
                }
                let Some(i) = self.doc.dom.get_by_ref(r) else { continue };
                if !doc::is_a(&i.class, "BasePart") {
                    continue;
                }
                let mine = client.zip(s.map.s2c.get(&r).copied());
                let v = mine.and_then(|(cd, c)| cd.prop(c, "CanCollide")).or_else(|| self.doc.prop(r, "CanCollide"));
                collide.insert(r, !matches!(v, Some(Variant::Bool(false))));
                let g = mine
                    .and_then(|(cd, c)| cd.dom.get_by_ref(c))
                    .and_then(|c| c.properties.get(&key))
                    .or_else(|| i.properties.get(&key));
                groups.push((r, match g {
                    Some(Variant::String(g)) if !g.is_empty() => g.as_str(),
                    _ => rustudio_core::collision_groups::DEFAULT,
                }));
            }
        }
        if let (Some(cd), Some(&cm)) = (client, s.map.s2c.get(&model)) {
            let key = ustr("CollisionGroup");
            for i in cd.dom.descendants_of(cm) {
                let cr = i.referent();
                if !doc::is_a(&i.class, "BasePart") || s.map.c2s.contains_key(&cr) {
                    continue;
                }
                collide.insert(cr, !matches!(cd.prop(cr, "CanCollide"), Some(Variant::Bool(false))));
                let g = i.properties.get(&key);
                groups.push((cr, match g {
                    Some(Variant::String(g)) if !g.is_empty() => g.as_str(),
                    _ => rustudio_core::collision_groups::DEFAULT,
                }));
            }
        }
        s.physics.sync_humanoid_collide(model, &collide);
        s.physics.sync_humanoid_groups(model, groups);
    }

    /// Where the SeatWeld holds the root: seat · C0 · C1⁻¹.
    pub(super) fn seat_root_xform_for(&self, (seat, weld): (Ref, Ref)) -> Option<Xform> {
        let xf = rustudio_render::scene::xform_of(&self.doc, seat)?;
        let cf = |k: &str| match self.doc.prop(weld, k) {
            Some(Variant::CFrame(c)) => Xform::from_cframe(&c),
            _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
        };
        use rustudio_engine::ltypes::{cf_inv, cf_mul};
        Some(cf_mul(&cf_mul(&xf, &cf("C0")), &cf_inv(&cf("C1"))))
    }

    /// Where the SeatWeld holds the player character's root.
    pub(super) fn seat_root_xform(&self) -> Option<Xform> {
        let ch = self.play.as_ref()?.character.as_ref()?;
        let seat = ch.seat?;
        let hold = self.seat_weld_holding(ch.rig.root).filter(|&(s, _)| s == seat)?;
        self.seat_root_xform_for(hold)
    }

    /// What holds the character in another assembly this frame: its seat
    /// (`seat_root_xform`), else a rigid joint to a loose part outside it
    /// (`weld_hold`). (the part, where it holds the root)
    pub(super) fn character_hold(&self) -> Option<(Ref, Xform)> {
        let seat = self.play.as_ref()?.character.as_ref()?.seat;
        match seat {
            Some(seat) => self.seat_root_xform().map(|xf| (seat, xf)),
            None => self.weld_hold(),
        }
    }

    /// A rigid joint from a part of the character to a loose part outside
    /// it (a game's Weld from the HumanoidRootPart to the car the character
    /// stands on, made by its LocalScript) makes the two one assembly, as in
    /// Roblox. When that assembly's root is outside the character (Studio's
    /// root rule, `Graph::root`: a car's RootPriority part, a part heavier
    /// than the root), the character is that part's passenger, as in a
    /// seat: it goes where the joint puts it and moves with the part, held
    /// there while something else simulates the part, joined to it when this
    /// world does (`Physics::seat_humanoid`). Read where the character is
    /// simulated, the owning client's copy when it has one (the game's weld
    /// is only there). Without this the character stayed a body of its own:
    /// in PlatformStand it fell through the car's roof, which its weld then
    /// dragged down after it, and popped out of the roof when the weld went.
    /// (the part as this world has it, where it holds the root)
    pub(super) fn weld_hold(&self) -> Option<(Ref, Xform)> {
        use rustudio_engine::ltypes::{cf_inv, cf_mul};
        let s = self.play.as_ref()?;
        let ch = s.character.as_ref().filter(|c| !c.dead && c.seat.is_none())?;
        let (model, root) = (ch.model, ch.rig.root);
        let client = s
            .other_doc
            .as_ref()
            .filter(|_| !s.character_server_owned(&self.doc))
            .and_then(|cd| Some((cd, *s.map.s2c.get(&model)?, *s.map.s2c.get(&root)?)))
            .filter(|(cd, m, r)| cd.exists(*m) && cd.exists(*r));
        let (d, model_d, root_d) = client.unwrap_or((&self.doc, model, root));
        let to_world = |r: Ref| if client.is_some() { s.map.c2s.get(&r).copied() } else { Some(r) };
        let mine = |r: Ref| d.is_ancestor(model_d, r);
        let identity = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
        let (part, other, frame) = rustudio_engine::runtime::domains::world::part::with_graph(d, |g| {
            if g.grounded(d, root_d) || mine(g.root(d, root_d)) {
                return None;
            }
            let members = g.assembly(root_d);
            members.iter().copied().filter(|p| mine(*p)).find_map(|p| {
                g.joints_of(p).into_iter().find_map(|j| {
                    let ji = d.dom.get_by_ref(j)?;
                    if !rustudio_core::body::is_rigid_joint_inst(d, j) || !rustudio_core::body::joint_enabled(d, j) {
                        return None;
                    }
                    // A seat's SeatWeld is the seat's (`update_seat`): getting
                    // up, the client lets go of it at once while its copy of the
                    // weld lingers until the server's removal arrives.
                    if ji.name == "SeatWeld" && d.class_of(ji.parent()).is_some_and(|c| c == "Seat" || c == "VehicleSeat") {
                        return None;
                    }
                    let (a, b) = rustudio_core::body::joint_parts(d, j)?;
                    let other = if a == p { b } else if b == p { a } else { return None };
                    if mine(other) || !members.contains(&other) {
                        return None;
                    }
                    // other⁻¹ · p: Part1 = Part0 · C0 · Transform · C1⁻¹; a
                    // WeldConstraint keeps the offset its parts have.
                    let frame = match (ji.class != "WeldConstraint").then(|| rustudio_core::body::joint_frames_for(d, ji)).flatten() {
                        Some((p0, _, c0, c1)) => {
                            let t = match ji.properties.get(&rbx_dom_weak::ustr("Transform")) {
                                Some(Variant::CFrame(c)) => Xform::from_cframe(c),
                                _ => identity,
                            };
                            let edge = cf_mul(&cf_mul(&c0, &t), &cf_inv(&c1));
                            if p0 == other { edge } else { cf_inv(&edge) }
                        }
                        None => {
                            let (po, pp) = (rustudio_render::scene::xform_of(d, other)?, rustudio_render::scene::xform_of(d, p)?);
                            cf_mul(&cf_inv(&po), &pp)
                        }
                    };
                    Some((p, other, frame))
                })
            })
        })?;
        // The root from the joined part, as the character is posed.
        let to_root = if part == root_d {
            identity
        } else {
            let (pp, rp) = (rustudio_render::scene::xform_of(d, part)?, rustudio_render::scene::xform_of(d, root_d)?);
            cf_mul(&cf_inv(&pp), &rp)
        };
        let other = to_world(other)?;
        let at = rustudio_render::scene::xform_of(&self.doc, other)?;
        Some((other, cf_mul(&cf_mul(&at, &frame), &to_root)))
    }

    /// Client-only `BasePart`s under the owning client's character model that
    /// are rigidly welded to the character (e.g. a custom gravity sphere collider
    /// welded to `HumanoidRootPart`), returned as `(client_ref, local_xform_from_root)`.
    fn client_extra_parts(
        doc: &Document,
        s: &PlaySession,
        model: Ref,
        root: Ref,
        base_local: &HashMap<Ref, Xform>,
    ) -> Vec<(Ref, Xform)> {
        use rustudio_engine::ltypes::{cf_inv, cf_mul};
        if s.character_server_owned(doc) {
            return Vec::new();
        }
        let Some(cd) = s.other_doc.as_ref() else { return Vec::new() };
        let (Some(&cm), Some(&croot)) = (s.map.s2c.get(&model), s.map.s2c.get(&root)) else {
            return Vec::new();
        };
        if !cd.exists(cm) || !cd.exists(croot) {
            return Vec::new();
        }
        let mut client_parts_order: Vec<Ref> = Vec::new();
        let mut client_parts: HashSet<Ref> = HashSet::new();
        let mut joints: Vec<(Ref, bool)> = Vec::new();
        for i in cd.dom.descendants_of(cm) {
            let r = i.referent();
            if doc::is_a(&i.class, "BasePart") {
                if !s.map.c2s.contains_key(&r) && client_parts.insert(r) {
                    client_parts_order.push(r);
                }
            } else if matches!(i.class.as_str(), "Weld" | "Snap" | "ManualWeld" | "Motor6D") {
                if !matches!(cd.prop(r, "Enabled"), Some(Variant::Bool(false))) {
                    joints.push((r, false));
                }
            } else if i.class.as_str() == "WeldConstraint" {
                if !matches!(cd.prop(r, "Enabled"), Some(Variant::Bool(false))) {
                    joints.push((r, true));
                }
            }
        }
        if client_parts.is_empty() || joints.is_empty() {
            return Vec::new();
        }
        let ident = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
        let mut placed: HashMap<Ref, Xform> = HashMap::with_capacity(base_local.len() + client_parts.len() + 1);
        placed.insert(croot, ident);
        for (&sr, &xf) in base_local {
            if let Some(&cr) = s.map.s2c.get(&sr) {
                placed.insert(cr, xf);
            }
        }
        let ref_of = |r: Ref, k: &str| match cd.prop(r, k) {
            Some(Variant::Ref(p)) if p.is_some() => Some(p),
            _ => None,
        };
        let cf_of = |r: Ref, k: &str| match cd.prop(r, k) {
            Some(Variant::CFrame(c)) => Xform::from_cframe(&c),
            _ => ident,
        };
        loop {
            let mut progress = false;
            for &(j, is_constraint) in &joints {
                let (Some(p0), Some(p1)) = (ref_of(j, "Part0"), ref_of(j, "Part1")) else { continue };
                let has0 = placed.contains_key(&p0);
                let has1 = placed.contains_key(&p1);
                if has0 == has1 {
                    continue;
                }
                let target = if has0 { p1 } else { p0 };
                if !client_parts.contains(&target) {
                    continue;
                }
                let rel = if is_constraint {
                    let (Some(x0), Some(x1)) = (
                        rustudio_render::scene::xform_of(cd, p0),
                        rustudio_render::scene::xform_of(cd, p1),
                    ) else {
                        continue;
                    };
                    cf_mul(&cf_inv(&x0), &x1)
                } else {
                    let c0 = cf_of(j, "C0");
                    let c1 = cf_of(j, "C1");
                    let tr = if cd.class_of(j).as_deref() == Some("Motor6D") { cf_of(j, "Transform") } else { ident };
                    cf_mul(&cf_mul(&c0, &tr), &cf_inv(&c1))
                };
                let xf = if has0 {
                    cf_mul(&placed[&p0], &rel)
                } else {
                    cf_mul(&placed[&p1], &cf_inv(&rel))
                };
                placed.insert(target, xf);
                progress = true;
            }
            if !progress {
                break;
            }
        }
        client_parts_order
            .into_iter()
            .filter_map(|cr| placed.get(&cr).map(|&xf| (cr, xf)))
            .collect()
    }

    /// Builds the character's body when it has none (spawn, a rebuilt world).
    fn ensure_hum_body(&mut self, model: Ref, root: Ref) {
        let mut seen = 0usize;
        let mut parts: Vec<(Ref, Xform)> = self
            .doc
            .dom
            .descendants_of(model)
            .inspect(|_| seen += 1)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .filter_map(|i| rustudio_render::scene::xform_of(&self.doc, i.referent()).map(|x| (i.referent(), x)))
            .collect();
        // A tool equipped since the last frame still has its parts where they were
        // (Backpack, ReplicatedStorage…): built there, its handle would sit far off
        // the body and drag the centre of mass (and the turn) with it.
        let held: HashMap<Ref, Xform> = self.tool_pose(&parts).into_iter().collect();
        for (r, x) in parts.iter_mut() {
            if let Some(h) = held.get(r) {
                *x = *h;
            }
        }
        let rig_key = rig::joints_key(&self.doc, model);
        let Some(s) = self.play.as_mut() else { return };
        // A joint that holds its parts now and didn't when the rig was read,
        // or one whose parts or frames changed (a script rescaling the body,
        // replacing a joint, or an AnimationConstraint's attachment arriving
        // after the character was taken): the rig is read again, or the limb
        // past it keeps whatever offset it had and never animates. (A dead
        // character's joints are broken and its parts fall loose:
        // `kill_character`.)
        let mut rig_rebuilt = false;
        if let Some(ch) = s.character.as_mut().filter(|c| !c.dead && c.rig_key != rig_key) {
            ch.rig_key = rig_key;
            ch.rig = Rig::read(&self.doc, model);
            ch.accessories_seen = seen;
            rig_rebuilt = true;
        }
        // Loose limbs live as individual bodies in general physics until the
        // character reassembles: never re-skip them or rebuild a HumBody.
        let loose = s.physics.is_humanoid_articulated(model);
        if loose {
            s.physics.join_loose_humanoid(model, &parts);
            return;
        }
        // Claim late descendants before the physics sync. Otherwise the
        // character body can collide with a duplicate in the loose world: an
        // avatar's CollisionPart (Massless, colliding, welded to the root)
        // that arrives in a later batch than the root. The body's copy of it
        // pressed on its own fixed copy every tick, pushing the standing
        // character back and forth along its facing by 10+ studs.
        let late: Vec<Ref> = parts.iter().map(|(r, _)| *r).filter(|r| !s.physics.skip.contains(r)).collect();
        let any_late = !late.is_empty();
        if any_late {
            s.physics.skip.extend(late.iter().copied());
            if let Some(ch) = s.character.as_mut() {
                ch.carried.extend(late.iter().copied());
            }
            s.physics.refresh(late);
        }
        // And the rig carries it from the body part its joint holds it to (an
        // accessory's AccessoryRigidConstraint, that CollisionPart's Weld), from
        // the frame it and its joint are in the model (a joint can arrive after
        // its part): the journal's redo (play_npc.rs `npc_journal`) missed
        // such a CollisionPart, which then stood where it arrived, a stud off
        // the moving root.
        if let Some(ch) = s.character.as_mut().filter(|c| rig_rebuilt || any_late || c.accessories_seen != seen) {
            ch.accessories_seen = seen;
            if !rig_rebuilt {
                ch.rig.refresh_attached(&self.doc, model);
            }
            if !ch.dead {
                let now: HashSet<Ref> = ch.rig.posed_parts().collect();
                let mut changed: Vec<Ref> = Vec::new();
                for r in &now {
                    if !s.physics.skip.contains(r) {
                        s.physics.skip.insert(*r);
                        ch.carried.insert(*r);
                        changed.push(*r);
                    }
                }
                let gone: Vec<Ref> = ch
                    .carried
                    .iter()
                    .copied()
                    .filter(|r| !now.contains(r) && !self.doc.is_ancestor(model, *r))
                    .collect();
                for r in gone {
                    ch.carried.remove(&r);
                    s.physics.skip.remove(&r);
                    if self.doc.exists(r) {
                        changed.push(r);
                    }
                }
                if !changed.is_empty() {
                    s.physics.refresh(changed);
                }
            }
        }
        // Include external carried parts (rigidly welded to the character in
        // Workspace) in the character's humanoid body so they move and collide
        // with the world as one assembly without self-colliding.
        if let Some(ch) = s.character.as_ref().filter(|c| !c.dead && !c.carried.is_empty()) {
            let have: HashSet<Ref> = parts.iter().map(|(r, _)| *r).collect();
            for &r in &ch.carried {
                if !have.contains(&r) {
                    if let Some(xf) = rustudio_render::scene::xform_of(&self.doc, r) {
                        parts.push((r, xf));
                    }
                }
            }
        }
        let base_local: HashMap<Ref, Xform> = {
            use rustudio_engine::ltypes::{cf_inv, cf_mul};
            let inv = parts.iter().find(|(r, _)| *r == root).map(|(_, x)| cf_inv(x));
            match inv {
                Some(inv) => parts.iter().map(|&(r, x)| (r, cf_mul(&inv, &x))).collect(),
                None => HashMap::new(),
            }
        };
        let char_server_owned = s.character_server_owned(&self.doc);
        let extra_parts = Self::client_extra_parts(&self.doc, s, model, root, &base_local);
        let client_doc_ref = s.other_doc.as_ref().filter(|_| !char_server_owned);
        let overlay = client_doc_ref.map(|cd| rustudio_physics::physics::hum_body::ClientHumOverlay {
            doc: cd,
            s2c: &s.map.s2c,
            extra_parts: &extra_parts,
        });
        if s.physics.has_humanoid(model) {
            s.physics.refresh_humanoid_with_client(&self.doc, model, root, &parts, overlay.as_ref());
            return;
        }
        s.physics.add_humanoid_with_client(&self.doc, model, root, &parts, overlay.as_ref());
        if let Some(ch) = s.character.as_mut() {
            ch.last_root = rustudio_render::scene::xform_of(&self.doc, root);
        }
    }

    /// After the frame's BindToSimulation callbacks (they run after
    /// stepHumanoid): a root they moved (CFrame, PivotTo) is where the world
    /// steps the body from, as a write made before stepHumanoid is. Without
    /// this the step and its pose put the root back where stepHumanoid left
    /// it, so a game that walks a pinned (Anchored) character along a path
    /// from its simulation saw it stand still.
    pub(super) fn hum_sim_root_writes(&mut self) {
        let Some(s) = self.play.as_mut() else { return };
        let Some(xf) = Self::hum_written_root(&self.doc, s) else { return };
        let Some((model, root, unseated)) = s.character.as_ref().map(|c| (c.model, c.rig.root, c.seat.is_none())) else {
            return;
        };
        let held = Self::root_anchored(&self.doc, s, root, unseated);
        s.physics.teleport_humanoid(model, &xf);
        s.physics.anchor_humanoid(model, held.then_some(xf));
        if let Some(ch) = s.character.as_mut() {
            ch.last_root = Some(xf);
        }
    }

    /// Just before the world steps (after Stepped / PreSimulation's writes reached
    /// it): each side's root as the step starts from. `hum_post` honours a script
    /// write made after this, while the batch is in flight.
    pub(super) fn hum_roots_seen(&mut self) {
        let Some(s) = self.play.as_mut() else { return };
        let Some(ch) = s.character.as_mut() else { return };
        let root = ch.rig.root;
        let client = s.map.s2c.get(&root).and_then(|c| s.other_doc.as_ref().and_then(|cd| rustudio_render::scene::xform_of(cd, *c)));
        let server = rustudio_render::scene::xform_of(&self.doc, root);
        ch.dynamic.roots_seen = Some((server, client));
    }

    /// A frame's batch ran on the solver's workers (scripts and the harness ran
    /// meanwhile) and is about to land: a side whose root differs from what the
    /// step started from (`hum_roots_seen`) had a script move it; `hum_post` puts
    /// the body there. (Before the batch's own poses are written: a character
    /// welded to a seat is moved by the world itself. A step on the calling thread
    /// leaves no such window and never gets here.)
    pub(super) fn hum_script_moves(&mut self) {
        let Some((count, prev)) = self.play.as_ref().map(|s| (s.client_count, s.active_client)) else { return };
        for idx in 0..count {
            self.swap_client(idx);
            let Some(moved) = self.hum_root_moved() else { continue };
            if let Some(ch) = self.play.as_mut().and_then(|s| s.character.as_mut()) {
                ch.dynamic.script_root = moved;
            }
        }
        self.swap_client(prev);
    }

    /// Where a script moved the active client's root since `hum_roots_seen`
    /// (None: it did not), once a snapshot (outer None: there is none).
    fn hum_root_moved(&mut self) -> Option<Option<Xform>> {
        let s = self.play.as_mut()?;
        let char_server_owned = s.character_server_owned(&self.doc);
        let ch = s.character.as_mut()?;
        let (server_was, client_was) = ch.dynamic.roots_seen.take()?;
        let root = ch.rig.root;
        let client = s
            .map
            .s2c
            .get(&root)
            .filter(|_| !char_server_owned)
            .and_then(|c| s.other_doc.as_ref().and_then(|cd| rustudio_render::scene::xform_of(cd, *c)));
        let server = rustudio_render::scene::xform_of(&self.doc, root);
        let moved = |now: Option<Xform>, was: Option<Xform>| match (now, was) {
            (Some(n), Some(w)) => ((n.pos - w.pos).length() > 1e-4 || !(n.rot - w.rot).abs_diff_eq(Mat3::ZERO, 1e-4)).then_some(n),
            _ => None,
        };
        // (The body may have just moved to a server write the client copy hasn't
        // had yet: each side against its own value; the server's write first.)
        Some(moved(server, server_was).or_else(|| moved(client, client_was)))
    }

    /// After Stepped / PreSimulation: a root they moved (CFrame, PivotTo,
    /// MoveTo) is where the world steps the active client's body from.
    /// stepHumanoid read the root before them, and the step's pose would put
    /// the character back.
    pub(super) fn hum_stepped_root_write(&mut self, model: Ref) {
        let Some(Some(xf)) = self.hum_root_moved() else { return };
        let Some(s) = self.play.as_mut() else { return };
        if s.physics.is_humanoid_remote_owned(model) {
            return;
        }
        let Some((root, unseated)) = s.character.as_ref().map(|c| (c.rig.root, c.seat.is_none())) else { return };
        let held = Self::root_anchored(&self.doc, s, root, unseated);
        s.physics.teleport_humanoid(model, &xf);
        s.physics.anchor_humanoid(model, held.then_some(xf));
        if let Some(ch) = s.character.as_mut() {
            ch.last_root = Some(xf);
        }
    }

    /// After the Animator and Stepped: the colliders follow the animated
    /// pose (no sweep, no velocity: SPEC §1.4).
    pub(super) fn hum_pose(&mut self) {
        if let Some(s) = self.play.as_ref() {
            if let Some(ch) = s.character.as_ref() {
                if s.physics.is_humanoid_articulated(ch.model) {
                    return;
                }
            }
        }
        let transforms = self.joint_transforms();
        let ident = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
        // The equipped tool's parts ride the hand (the RightGrip weld): their
        // colliders follow it relative to the root like the rig's, at rest too,
        // so the assembly's mass and centre of mass count the tool where it is
        // held, not where its parts were before it was equipped.
        let (local, rest) = {
            let Some(ch) = self.play.as_ref().and_then(|s| s.character.as_ref()) else { return };
            let mut local = ch.rig.solve(ident, &transforms);
            let mut rest = ch.rig.solve(ident, &HashMap::new());
            local.extend(self.tool_pose(&local));
            rest.extend(self.tool_pose(&rest));
            (local.into_iter().collect::<HashMap<Ref, Xform>>(), rest.into_iter().collect::<HashMap<Ref, Xform>>())
        };
        let (mut local, mut rest) = (local, rest);
        let Some(s) = self.play.as_mut() else { return };
        let Some((model, root)) = s.character.as_ref().map(|c| (c.model, c.rig.root)) else { return };
        let extra_local = Self::client_extra_parts(&self.doc, s, model, root, &local);
        if !extra_local.is_empty() {
            local.extend(extra_local);
            let extra_rest = Self::client_extra_parts(&self.doc, s, model, root, &rest);
            rest.extend(extra_rest);
        }
        let Some(ch) = s.character.as_mut() else { return };
        s.physics.set_humanoid_pose(ch.model, &local, &rest);
        ch.dynamic.transforms = transforms;
    }

    /// After the world steps: the body's pose written to both DataModels,
    /// FloorMaterial, the Running / Climbing / Swimming speed events.
    pub(super) fn hum_post(&mut self, out: &mut HumFrameOut) {
        let Some(model) = self.play.as_ref().and_then(|s| s.character.as_ref()).map(|c| c.model) else { return };
        if self.play.as_ref().is_some_and(|s| s.physics.is_humanoid_remote_owned(model)) {
            self.hum_post_remote_owned(model, out);
            return;
        }
        if !self.owner_has_character(model) {
            return;
        }
        let root_held = self
            .play
            .as_ref()
            .and_then(|s| {
                s.character.as_ref().map(|ch| {
                    Self::root_anchored(&self.doc, s, ch.rig.root, ch.seat.is_none())
                })
            })
            .unwrap_or(false);
        let Some(s) = self.play.as_mut() else { return };
        let Some(ch) = s.character.as_mut() else { return };
        let model = ch.model;
        if let Some(c) = s.physics.humanoid_ctl(model) {
            ch.dynamic.hum = c.hum.clone();
        }
        // (As drawn: between two level-2 solves, part-way along the last one.)
        let Some((mut root_xf, v, _w)) = s.physics.humanoid_root_shown(model) else { return };
        // A script moved the root while the world stepped (a server Script or
        // LocalScript resumed between stepHumanoid and the publish, the
        // harness's --luau): its CFrame wins and the body goes there instead of
        // the stepped pose being written over it. Studio keeps a server CFrame /
        // PivotTo of the player's character on both sides: the server tracks the        // CFrame revision it sent, the client acks it and owner poses older than        // the ack are dropped before they reach the body. The server's write is checked first for the same reason.
        ch.dynamic.roots_seen = None;
        if let Some(xf) = ch.dynamic.script_root.take() {
            s.physics.teleport_humanoid(model, &xf);
            root_xf = xf;
        }
        let articulated = s.physics.is_humanoid_articulated(model);
        let pose = if articulated { Vec::new() } else { ch.rig.solve(root_xf, &ch.dynamic.transforms) };
        ch.last_root = if articulated {
            rustudio_render::scene::xform_of(&self.doc, ch.rig.root).or(Some(root_xf))
        } else {
            Some(root_xf)
        };
        ch.body.pos = root_xf.pos - Vec3::Y * ch.root_lift;
        ch.yaw = rustudio_physics::humanoid::yaw_of_look(-root_xf.rot.z_axis);
        ch.velocity = s.physics.humanoid_com_velocity(model).unwrap_or(v);
        if out.control_seq > 0 {
            if let Some(peer) = s
                .client
                .as_mut()
                .and_then(|c| c.world.as_mut())
                .and_then(|w| w.play_peer.as_deref_mut())
            {
                peer.solved_control_seq = peer.solved_control_seq.max(out.control_seq);
            }
        }
        ch.body.grounded = ch.dynamic.had_floor;
        let state = ch.state;
        let terrain_floor = |physics: &rustudio_physics::physics::Physics, root_pos: Vec3, shape: &rustudio_physics::physics::HumShape| -> u32 {
            physics
                .terrain_material_under(root_pos - Vec3::Y * (shape.hip + shape.root_size.y * 0.5) + Vec3::Y * 0.1)
                .and_then(|m| rustudio_engine::ltypes::LEnumItem::from_name("Material", rustudio_core::terrain::material_name(m)))
                .map(|e| e.value)
                .unwrap_or(256)
        };
        let doc_mat = |doc: &Document, r: Ref| -> u32 {
            rustudio_render::scene::enum_u32(doc.prop(r, "Material")).unwrap_or(256)
        };
        // Humanoid.FloorMaterial is ReadOnly + NotReplicated in Roblox: each
        // side samples the floor material locally in its own DataModel / world,
        // and reports Air outside floor-sensing states (Seated, FallingDown…).
        let server_floor_part = ch.dynamic.server_floor_part.filter(|_| senses_floor(state) && ch.dynamic.server_had_floor);
        let server_floor_is_terrain = server_floor_part.is_some_and(|p| self.doc.class_of(p).is_some_and(|k| k == "Terrain"));
        let server_floor = match server_floor_part {
            None => mech::MATERIAL_AIR,
            Some(_) if server_floor_is_terrain => terrain_floor(&s.physics, root_xf.pos, &ch.shape),
            Some(p) => doc_mat(&self.doc, p),
        };
        let client_floor_part = ch.dynamic.floor_part.filter(|_| senses_floor(state) && ch.dynamic.had_floor);
        let client_floor = match client_floor_part {
            None => mech::MATERIAL_AIR,
            Some(p) if self.doc.class_of(p).is_some_and(|k| k == "Terrain") => {
                terrain_floor(&s.physics, root_xf.pos, &ch.shape)
            }
            Some(p) => s
                .physics
                .link_material_of(p)
                .or_else(|| {
                    s.other_doc.as_ref().and_then(|cd| {
                        let cr = s.map.s2c.get(&p).copied().unwrap_or(p);
                        cd.exists(cr).then(|| doc_mat(cd, cr))
                    })
                })
                .unwrap_or_else(|| doc_mat(&self.doc, p)),
        };
        if server_floor != ch.floor_material {
            ch.floor_material = server_floor;
            out.floor_changed = Some(server_floor);
        }
        let client_floor_changed = if client_floor != ch.client_floor_material {
            ch.client_floor_material = client_floor;
            Some(client_floor)
        } else {
            None
        };
        out.touches = Some(s.physics.humanoid_touching(model));
        let root = ch.rig.root;
        let server_owned = s.character_server_owned(&self.doc);
        let fell = player_fell_below_destroy_height(root_xf.pos.y, s.physics.fallen_height, root_held);
        if !articulated {
            let mut pose = pose;
            pose.extend(self.tool_pose(&pose));
            let client_tool = self.client_tool_pose(&pose);
            let asm_root = rustudio_engine::runtime::domains::world::part::with_graph(&self.doc, |g| g.root(&self.doc, root));
            if let Some(s) = self.play.as_mut() {
                // When the client owns this character, `write_client_pose` publishes its
                // own local physics simulation. When the server owns it, publishing to
                // the client is server->client physics replication and is gated on the
                // client having `asm_root` (matching Studio physics replication).
                if !server_owned || s.map.s2c.contains_key(&asm_root) {
                    s.write_client_pose(&pose);
                }
                s.write_pose_to_other_clients(&pose, asm_root);
                if let Some(cdoc) = s.other_doc.as_mut() {
                    rig::write_pose(cdoc, &client_tool, None);
                }
            }
            rig::write_pose(&mut self.doc, &pose, None);
        }
        let humanoid = out.humanoid;
        let fm_key = ustr("FloorMaterial");
        if let Some(m) = out.floor_changed {
            let v = Variant::Enum(rbx_dom_weak::types::Enum::from_u32(m));
            if let Some(inst) = self.doc.dom.get_by_ref_mut(humanoid) {
                inst.properties.insert(fm_key, v);
            }
            self.doc.mark_prop(humanoid, fm_key);
            out.floor_notifications.push(self.doc.id);
        }
        if let Some(s) = self.play.as_mut() {
            if let Some(m) = client_floor_changed {
                let v = Variant::Enum(rbx_dom_weak::types::Enum::from_u32(m));
                s.write_prop_to_client(humanoid, "FloorMaterial", v);
                if let Some(cd) = &s.other_doc {
                    out.floor_notifications.push(cd.id);
                }
            }
            for slot in s.client_slots.iter_mut().flatten() {
                let (Some(&c_hum), Some(cdoc)) = (slot.map.s2c.get(&humanoid), slot.doc.as_mut()) else {
                    continue;
                };
                let slot_floor = match server_floor_part {
                    None => mech::MATERIAL_AIR,
                    Some(_) if server_floor_is_terrain => server_floor,
                    Some(p) => slot
                        .map
                        .s2c
                        .get(&p)
                        .copied()
                        .filter(|&cr| cdoc.exists(cr))
                        .map(|cr| rustudio_render::scene::enum_u32(cdoc.prop(cr, "Material")).unwrap_or(256))
                        .unwrap_or(server_floor),
                };
                let cur = rustudio_render::scene::enum_u32(cdoc.prop(c_hum, "FloorMaterial"))
                    .unwrap_or(mech::MATERIAL_AIR);
                if slot_floor != cur {
                    let v = Variant::Enum(rbx_dom_weak::types::Enum::from_u32(slot_floor));
                    if let Some(inst) = cdoc.dom.get_by_ref_mut(c_hum) {
                        inst.properties.insert(fm_key, v);
                    }
                    cdoc.mark_prop(c_hum, fm_key);
                    out.floor_notifications.push(cdoc.id);
                }
            }
        }
        if fell {
            self.server_death(humanoid);
            self.kill_character();
        }
    }

    /// Host-side `hum_post` for a Classic ClientOwned networked character:
    /// handles any mid-tick server script teleport, writes the replicated pose
    /// to the server Document and other clients, runs swept `humanoid_touching`
    /// merged with validated client replicated touch pairs, and updates server
    /// `FloorMaterial`.
    fn hum_post_remote_owned(&mut self, model: Ref, out: &mut HumFrameOut) {
        use rustudio_engine::runtime::{PeerCharGrant, PeerCharMode};
        let Some(root) = self.play.as_ref().and_then(|s| s.character.as_ref()).map(|c| c.rig.root) else {
            return;
        };
        let doc_root = rustudio_render::scene::xform_of(&self.doc, root);
        let Some((mut root_xf, v, _w)) = self.play.as_ref().and_then(|s| s.physics.humanoid_root_shown(model)) else {
            return;
        };
        let mut mid_tick_teleport: Option<Xform> = None;
        if let Some(s) = self.play.as_mut() {
            if let Some(ch) = s.character.as_mut() {
                let server_was = ch.dynamic.roots_seen.take().and_then(|(sw, _)| sw);
                if let Some(xf) = ch.dynamic.script_root.take() {
                    mid_tick_teleport = Some(xf);
                } else if let (Some(was), Some(cur)) = (server_was, doc_root) {
                    if (cur.pos - was.pos).length() > 1e-4
                        || !(cur.rot - was.rot).abs_diff_eq(Mat3::ZERO, 1e-4)
                    {
                        mid_tick_teleport = Some(cur);
                    }
                }
            }
            if let Some(xf) = mid_tick_teleport {
                root_xf = xf;
                s.physics.apply_remote_humanoid_pose(model, &xf, v, Vec3::ZERO);
                if let Some(ch) = s.character.as_mut() {
                    ch.last_root = Some(xf);
                }
                let st = s.character.as_ref().map_or(State::Running, |c| c.state);
                if let Some(peer) = s
                    .client
                    .as_mut()
                    .and_then(|c| c.world.as_mut())
                    .and_then(|w| w.play_peer.as_deref_mut())
                {
                    let owner = &mut peer.char_owner;
                    owner.epoch = owner.epoch.wrapping_add(1).max(1);
                    owner.last_applied_root = Some(xf);
                    owner.latest_pose = None;
                    owner.pending_sub_positions.clear();
                    owner.pending_grant = Some(PeerCharGrant {
                        model,
                        root,
                        epoch: owner.epoch,
                        mode: PeerCharMode::ClientOwned,
                        pose: xf,
                        lin_vel: v,
                        ang_vel: Vec3::ZERO,
                        state: st,
                        snap_pose: true,
                    });
                }
            }
        }
        let remote_limbs = std::mem::take(&mut out.remote_limb_poses);
        let sub_positions = std::mem::take(&mut out.remote_sub_positions);
        let pose: Vec<(Ref, Xform)> = if !remote_limbs.is_empty() {
            let mut p = Vec::with_capacity(remote_limbs.len() + 1);
            p.push((root, root_xf));
            for (r, xf) in remote_limbs {
                if r != root && self.doc.exists(r) {
                    p.push((r, xf));
                }
            }
            p
        } else {
            let mut p = self
                .play
                .as_ref()
                .and_then(|s| s.character.as_ref())
                .map(|ch| ch.rig.solve(root_xf, &ch.dynamic.transforms))
                .unwrap_or_default();
            p.extend(self.tool_pose(&p));
            p
        };
        let asm_root = rustudio_engine::runtime::domains::world::part::with_graph(&self.doc, |g| g.root(&self.doc, root));
        if let Some(s) = self.play.as_mut() {
            s.write_client_pose(&pose);
            s.write_pose_to_other_clients(&pose, asm_root);
            if let Some(ch) = s.character.as_mut() {
                ch.last_root = Some(root_xf);
                ch.body.pos = root_xf.pos - Vec3::Y * ch.root_lift;
                ch.yaw = rustudio_physics::humanoid::yaw_of_look(-root_xf.rot.z_axis);
                ch.velocity = v;
            }
            if let Some(peer) = s
                .client
                .as_mut()
                .and_then(|c| c.world.as_mut())
                .and_then(|w| w.play_peer.as_deref_mut())
            {
                if peer.char_owner.mode == PeerCharMode::ClientOwned
                    && peer.char_owner.character == Some(model)
                {
                    peer.char_owner.last_applied_root = Some(root_xf);
                }
            }
        }
        rig::write_pose(&mut self.doc, &pose, None);

        // Server-side swept touch detection merged with validated client replicated touch pairs.
        let mut touches = self
            .play
            .as_mut()
            .map(|s| s.physics.humanoid_touching_at_positions(model, &sub_positions))
            .unwrap_or_default();
        let ws = self.doc.workspace();
        let client_pairs: Vec<(Ref, Ref)> = self
            .play
            .as_ref()
            .and_then(|s| s.client.as_ref()?.world.as_ref()?.play_peer.as_deref())
            .map(|p| p.char_owner.active_client_touch_pairs.iter().copied().collect())
            .unwrap_or_default();
        for (a, b) in client_pairs {
            if self.doc.exists(a)
                && self.doc.exists(b)
                && self.doc.is_ancestor(model, a)
                && ws.is_some_and(|w| self.doc.is_ancestor(w, b))
            {
                touches.insert((a, b));
            }
        }
        out.touches = Some(touches);

        // Server-side FloorMaterial sampling (FloorMaterial is NotReplicated in Roblox).
        let (state, shape_opt, own) = {
            let own: HashSet<Ref> = self
                .doc
                .dom
                .descendants_of(model)
                .filter(|i| doc::is_a(&i.class, "BasePart"))
                .map(|i| i.referent())
                .collect();
            let (st, sh) = self
                .play
                .as_ref()
                .and_then(|s| s.character.as_ref())
                .map_or((State::Running, None), |c| (c.state, Some(c.shape)));
            (st, sh, own)
        };
        let Some(shape) = shape_opt else { return };
        if let Some(s) = self.play.as_mut() {
            let rot = glam::Quat::from_mat3(&root_xf.rot);
            let server_floor_part = if senses_floor(state) {
                let prev = s.character.as_ref().is_some_and(|c| c.dynamic.server_had_floor);
                let sf = s.physics.find_floor_server(root_xf.pos, rot, &shape, prev, &own);
                if let Some(ch) = s.character.as_mut() {
                    ch.dynamic.server_had_floor = sf.is_some();
                    ch.dynamic.server_floor_part = sf.and_then(|f| f.part);
                    ch.body.grounded = sf.is_some();
                }
                sf.and_then(|f| f.part)
            } else {
                if let Some(ch) = s.character.as_mut() {
                    ch.dynamic.server_had_floor = false;
                    ch.dynamic.server_floor_part = None;
                }
                None
            };
            let server_floor = match server_floor_part {
                None => mech::MATERIAL_AIR,
                Some(p) if self.doc.class_of(p).is_some_and(|k| k == "Terrain") => s
                    .physics
                    .terrain_material_under(
                        root_xf.pos - Vec3::Y * (shape.hip + shape.root_size.y * 0.5) + Vec3::Y * 0.1,
                    )
                    .and_then(|m| {
                        rustudio_engine::ltypes::LEnumItem::from_name(
                            "Material",
                            rustudio_core::terrain::material_name(m),
                        )
                    })
                    .map(|e| e.value)
                    .unwrap_or(256),
                Some(p) => rustudio_render::scene::enum_u32(self.doc.prop(p, "Material")).unwrap_or(256),
            };
            if let Some(ch) = s.character.as_mut() {
                if server_floor != ch.floor_material {
                    ch.floor_material = server_floor;
                    out.floor_changed = Some(server_floor);
                }
            }
        }
        if let Some(m) = out.floor_changed {
            let humanoid = out.humanoid;
            let fm_key = ustr("FloorMaterial");
            if let Some(inst) = self.doc.dom.get_by_ref_mut(humanoid) {
                inst.properties.insert(fm_key, Variant::Enum(rbx_dom_weak::types::Enum::from_u32(m)));
            }
            self.doc.mark_prop(humanoid, fm_key);
            out.floor_notifications.push(self.doc.id);
        }
    }
}

impl PlaySession {
    /// The body's pose (server refs) onto the client's copies, but for the parts
    /// the client has joined into an assembly of its own (`pose_client_rejoined`).
    pub(super) fn write_client_pose(&mut self, pose: &[(Ref, Xform)]) {
        let Some(cd) = self.other_doc.as_mut() else { return };
        match self.character.as_ref().filter(|c| !c.client_rejoined.is_empty()) {
            Some(c) => {
                let kept: Vec<(Ref, Xform)> = pose.iter().filter(|(r, _)| !c.client_rejoined.contains(r)).copied().collect();
                rig::write_pose(cd, &kept, Some(&self.map.s2c));
            }
            None => rig::write_pose(cd, pose, Some(&self.map.s2c)),
        }
    }
}

#[cfg(test)]
mod fallen_height_tests {
    use super::player_fell_below_destroy_height;

    #[test]
    fn a_held_player_below_destroy_height_is_not_considered_fallen() {
        assert!(!player_fell_below_destroy_height(-550.0, -500.0, true));
    }

    #[test]
    fn an_unheld_player_below_destroy_height_is_still_considered_fallen() {
        assert!(player_fell_below_destroy_height(-550.0, -500.0, false));
    }
}

#[cfg(test)]
mod anchored_root_tests {
    use crate::game::Game;
    use rustudio_engine::runtime::{RunMode, Side};

    /// Studio 0.747: a server PivotTo of the player's character with its
    /// HumanoidRootPart Anchored stays where it was put (5 studs up, in
    /// Freefall) while anchored; unanchored it falls back to the floor. The
    /// controller used to drop it (and walk it) regardless of Anchored.
    #[test]
    fn anchored_root_holds_the_character() {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr, "no player")
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 120);
        let found = game.run_luau(Side::Server, r#"
            local plr = game:GetService("Players"):GetPlayers()[1]
            local ch = plr and plr.Character
            assert(ch and ch:FindFirstChild("HumanoidRootPart"), "no character")
            local root = ch.HumanoidRootPart
            _G.anch = { root = root, y0 = root.Position.Y }
            root.Anchored = true
            ch:PivotTo(root.CFrame + Vector3.new(30, 5, 0))
            _G.anch.y1 = root.Position.Y
        "#);
        assert_eq!(found, None);
        tick(&mut game, 90);
        assert_eq!(
            game.run_luau(Side::Server, "local a = _G.anch; assert(math.abs(a.root.Position.Y - a.y1) < 1e-3, 'moved to ' .. a.root.Position.Y)"),
            None
        );
        assert_eq!(game.run_luau(Side::Server, "_G.anch.root.Anchored = false"), None);
        tick(&mut game, 120);
        assert_eq!(
            game.run_luau(Side::Server, "local a = _G.anch; assert(a.root.Position.Y < a.y1 - 4, 'stayed at ' .. a.root.Position.Y)"),
            None
        );
    }

    /// Studio 0.747 (a playtest, execute_luau on both sides): with the server's
    /// HumanoidRootPart Anchored, the owning client setting its own copy's
    /// Anchored = false and moving it 20 studs up sees it fall back to the
    /// floor; the server's copy stays anchored. The body used to be held by
    /// the server's Anchored, so such a character never moved.
    #[test]
    fn a_root_the_client_unanchors_moves_though_the_server_anchored_it() {
        let mut game = Game::new(None);
        game.start_play_joined();
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 120);
        assert_eq!(
            game.run_luau(Side::Server, "game:GetService('Players'):GetPlayers()[1].Character.HumanoidRootPart.Anchored = true"),
            None
        );
        tick(&mut game, 10);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game:GetService("Players").LocalPlayer.Character
                local root = ch.HumanoidRootPart
                assert(root.Anchored, "the server's anchor did not reach the client")
                root.Anchored = false
                ch:PivotTo(ch:GetPivot() + Vector3.new(0, 20, 0))
                _G.unanch = { root = root }
            "#),
            None
        );
        // (Sampled while it falls: a body held at the server's copy, on the
        // floor, would also end up below where the PivotTo put it.)
        tick(&mut game, 5);
        assert_eq!(game.run_luau(Side::Client, "_G.unanch.y1 = _G.unanch.root.Position.Y"), None);
        tick(&mut game, 15);
        assert_eq!(
            game.run_luau(Side::Client, "local a = _G.unanch; assert(a.root.Position.Y < a.y1 - 3, 'held at ' .. a.root.Position.Y .. ' from ' .. a.y1)"),
            None
        );
    }

    /// A first-person view model: the client builds an anchored model under
    /// the Camera and re-points the Motor6D holding a part of its character
    /// (a held tool's handle, joined to the Torso on the server) to the view
    /// model's Torso. On the client the part is in the view model's assembly
    /// and follows it (Studio 0.747 playtest, client side: the client's joints
    /// decide a part's assembly; `pose_client_rejoined`). The body's pose used
    /// to be written over it, so it stood at the character's torso.
    #[test]
    fn a_part_the_client_joins_to_its_view_model_follows_it() {
        let mut game = Game::new(None);
        game.start_play_joined();
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 120);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local ch = game:GetService("Players"):GetPlayers()[1].Character
                local torso = ch:FindFirstChild("UpperTorso") or ch.Torso
                local h = Instance.new("Part")
                h.Name = "ToolHandle"
                h.Size = Vector3.new(0.5, 0.5, 0.5)
                h.CanCollide = false
                h.Massless = true
                h.CFrame = torso.CFrame * CFrame.new(0, 0, -2)
                local w = Instance.new("Motor6D")
                w.Name = "ToolWeld"
                w.Part0 = torso
                w.Part1 = h
                w.C0 = CFrame.new(0, 0, -2)
                w.Parent = h
                h.Parent = ch
            "#),
            None
        );
        tick(&mut game, 10);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game:GetService("Players").LocalPlayer.Character
                local vm = Instance.new("Model")
                vm.Name = "Viewmodel"
                local root = Instance.new("Part")
                root.Name = "HumanoidRootPart"
                root.Anchored = true
                root.CanCollide = false
                root.CFrame = CFrame.new(100, 50, 100)
                root.Parent = vm
                local torso = Instance.new("Part")
                torso.Name = "Torso"
                torso.CanCollide = false
                torso.CFrame = root.CFrame
                torso.Parent = vm
                local j = Instance.new("Motor6D")
                j.Name = "RootJoint"
                j.Part0 = root
                j.Part1 = torso
                j.Parent = root
                vm.PrimaryPart = root
                vm.Parent = workspace.CurrentCamera
                local h = ch:WaitForChild("ToolHandle")
                h.ToolWeld.Part0 = torso
                _G.vm = { model = vm, handle = h }
            "#),
            None
        );
        tick(&mut game, 5);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local d = (_G.vm.handle.Position - Vector3.new(100, 50, 98)).Magnitude
                assert(d < 1e-3, "handle at " .. tostring(_G.vm.handle.Position))
                _G.vm.model:PivotTo(CFrame.new(200, 60, 100))
            "#),
            None
        );
        tick(&mut game, 3);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local d = (_G.vm.handle.Position - Vector3.new(200, 60, 98)).Magnitude
                assert(d < 1e-3, "handle at " .. tostring(_G.vm.handle.Position))
            "#),
            None
        );
    }

    /// A character can leave the DOM (a replicated delete)
    /// before the Player's next Character replaces it: Play keeps stepping.
    /// The controller used to walk the removed model and panicked the
    /// gameplay thread (`descendants_of`).
    #[test]
    fn a_character_removed_from_the_dom_is_not_stepped() {
        let mut game = Game::new(None);
        game.start_play_joined();
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 60);
        let model = game.play.as_ref().and_then(|s| s.character.as_ref()).map(|c| c.model).expect("a character");
        // (a replicated delete: no Lua, no respawn)
        if game.doc.dom.get_by_ref(model).is_some() {
            game.doc.dom.destroy(model);
        } else {
            let other = game.play.as_mut().and_then(|s| s.other_doc.as_mut()).expect("the other side's DataModel");
            other.dom.destroy(model);
        }
        tick(&mut game, 5);
        assert!(game.is_playing());
    }

    /// A character welded by a Motor6D to a moving Anchored part stays locked
    /// to that part (no gravity drop) and begins falling once the weld is destroyed.
    #[test]
    fn welded_to_anchored_part_holds_the_character() {
        let mut game = Game::new(None);
        game.start_play_joined();
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 60);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                local root = plr.Character.HumanoidRootPart
                local craft = Instance.new("Part")
                craft.Name = "Craft"
                craft.Anchored = true
                craft.CanCollide = false
                craft.Size = Vector3.new(10, 4, 10)
                craft.CFrame = CFrame.new(100, 400, 100)
                craft.Parent = workspace
                root.CFrame = craft.CFrame
                local w = Instance.new("Motor6D")
                w.Name = "CraftWeld"
                w.Part0 = craft
                w.Part1 = root
                w.Parent = root
                _G.craft = { craft = craft, root = root, weld = w }
            "#),
            None
        );
        for step in 1..=60 {
            let x = 100.0 + step as f32 * 2.0;
            assert_eq!(
                game.run_luau(Side::Server, &format!("_G.craft.craft.CFrame = CFrame.new({x}, 400, 100)")),
                None
            );
            tick(&mut game, 1);
        }
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local d = (_G.craft.root.Position - _G.craft.craft.Position).Magnitude
                assert(d < 0.1, "drifted from anchored craft: " .. d .. " pos=" .. tostring(_G.craft.root.Position))
                _G.craft.weld:Destroy()
            "#),
            None
        );
        tick(&mut game, 60);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                assert(_G.craft.root.Position.Y < 380, "did not fall after weld destroyed: " .. _G.craft.root.Position.Y)
            "#),
            None
        );
    }

    /// A LocalScript welding its character's HumanoidRootPart to the loose
    /// deck it stands on, and the server setting PlatformStand (a game's sit
    /// emote on a car): the two are one assembly rooted at the heavier deck,
    /// so the character stays where the weld holds it and rides with the
    /// deck, and stands on it again when the weld goes. The character used to
    /// stay a body of its own: in PlatformStand it sank through the deck,
    /// dragging the deck down after it, and popped out when the weld went.
    #[test]
    fn a_weld_to_a_loose_deck_carries_the_character() {
        let mut game = Game::new(None);
        game.start_play_joined();
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 60);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local floor = Instance.new("Part")
                floor.Anchored = true
                floor.Size = Vector3.new(400, 2, 400)
                floor.CFrame = CFrame.new(0, 300, 0)
                floor.Parent = workspace
                local deck = Instance.new("Part")
                deck.Name = "Deck"
                deck.Size = Vector3.new(12, 2, 20)
                deck.CFrame = CFrame.new(0, 302, 0)
                deck.Parent = workspace
                local ch = game:GetService("Players"):GetPlayers()[1].Character
                ch:PivotTo(CFrame.new(0, 307, 0))
                _G.deck = { deck = deck, root = ch.HumanoidRootPart, hum = ch.Humanoid }
            "#),
            None
        );
        tick(&mut game, 90);
        let root = game.play.as_ref().and_then(|s| s.character.as_ref()).map(|c| c.rig.root).expect("a character");
        fn server(game: &Game) -> &rustudio_core::doc::Document {
            let s = game.play.as_ref().expect("playing");
            if s.showing == Side::Client { s.other_doc.as_ref().expect("the server DataModel") } else { &game.doc }
        }
        let deck = server(&game).find_named(server(&game).workspace().unwrap(), "Deck").expect("the deck");
        let at = |game: &Game, r: rbx_dom_weak::types::Ref| rustudio_render::scene::xform_of(server(game), r).expect("a part");
        let stand = at(&game, root).pos.y;
        assert!(stand > 305.0 && stand < 308.0, "standing on the deck at {stand}");
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local root = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart
                local deck = workspace:WaitForChild("Deck")
                local w = Instance.new("Weld")
                w.Name = "RideWeld"
                w.Part0 = root
                w.Part1 = deck
                w.C0 = root.CFrame:ToObjectSpace(deck.CFrame)
                w.Parent = root
            "#),
            None
        );
        assert_eq!(game.run_luau(Side::Server, "_G.deck.hum.PlatformStand = true"), None);
        tick(&mut game, 90);
        let held = at(&game, root).pos.y;
        assert!((held - stand).abs() < 0.3, "held at {held}, stood at {stand}");
        let d = at(&game, deck);
        assert!((d.pos.y - 302.0).abs() < 0.3, "the deck at {:?}", d.pos);
        let welded = (at(&game, root).pos - d.pos, d.pos.x);
        assert_eq!(game.run_luau(Side::Server, "_G.deck.deck.AssemblyLinearVelocity = Vector3.new(30, 0, 0)"), None);
        tick(&mut game, 20);
        let d = at(&game, deck);
        assert!(d.pos.x > welded.1 + 3.0, "the deck didn't move: {:?}", d.pos);
        assert!(d.rot.y_axis.y > 0.99, "the deck tipped: {:?}", d.rot.y_axis);
        let rode = at(&game, root).pos - d.pos;
        assert!((rode - welded.0).length() < 0.3, "rode at {rode:?}, welded at {:?}", welded.0);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                game:GetService("Players").LocalPlayer.Character.HumanoidRootPart.RideWeld:Destroy()
            "#),
            None
        );
        assert_eq!(game.run_luau(Side::Server, "_G.deck.hum.PlatformStand = false"), None);
        tick(&mut game, 60);
        let after = at(&game, root).pos.y;
        assert!((after - stand).abs() < 0.5, "after the weld at {after}, stood at {stand}");
    }

    /// A server script moving its character's parts into a collision group
    /// that doesn't collide with a slab over its head (as a car game puts
    /// its passengers in a group its car bodies don't collide with): the
    /// character's jump goes through the slab, Roblox filtering each part by
    /// its own group. The character's body kept the groups its parts had
    /// when it was built, and the slab stopped the jump.
    #[test]
    fn a_characters_new_collision_group_reaches_its_body() {
        let mut game = Game::new(None);
        game.start_play_joined();
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 60);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local ps = game:GetService("PhysicsService")
                ps:RegisterCollisionGroup("Riders")
                ps:RegisterCollisionGroup("Roofs")
                ps:CollisionGroupSetCollidable("Riders", "Roofs", false)
                local floor = Instance.new("Part")
                floor.Anchored = true
                floor.Size = Vector3.new(100, 2, 100)
                floor.CFrame = CFrame.new(0, 300, 0)
                floor.Parent = workspace
                local ch = game:GetService("Players"):GetPlayers()[1].Character
                ch:PivotTo(CFrame.new(0, 305, 0))
                _G.roof = { ch = ch }
            "#),
            None
        );
        tick(&mut game, 60);
        let root = game.play.as_ref().and_then(|s| s.character.as_ref()).map(|c| c.rig.root).expect("a character");
        let y = |game: &Game| {
            let s = game.play.as_ref().expect("playing");
            let d = if s.showing == Side::Client { s.other_doc.as_ref().expect("the server DataModel") } else { &game.doc };
            rustudio_render::scene::xform_of(d, root).expect("the root").pos.y
        };
        let stand = y(&game);
        assert_eq!(
            game.run_luau(Side::Server, &format!(r#"
                local roof = Instance.new("Part")
                roof.Anchored = true
                roof.CollisionGroup = "Roofs"
                roof.Size = Vector3.new(100, 1, 100)
                roof.CFrame = CFrame.new(0, {}, 0)
                roof.Parent = workspace
                for _, p in _G.roof.ch:GetDescendants() do
                    if p:IsA("BasePart") then p.CollisionGroup = "Riders" end
                end
            "#, stand + 3.5)),
            None
        );
        tick(&mut game, 10);
        assert_eq!(
            game.run_luau(Side::Client, "game.Players.LocalPlayer.Character:FindFirstChildOfClass('Humanoid').Jump = true"),
            None
        );
        let mut top = stand;
        for _ in 0..30 {
            tick(&mut game, 1);
            top = top.max(y(&game));
        }
        assert!(top > stand + 4.0, "the jump reached {top} from {stand}, under a roof at {}", stand + 3.5);
    }

    /// A LocalScript mutating a replicated VectorForce on its own character
    /// (e.g. skydiving FlightForce) drives the character's velocity, matching Studio.
    #[test]
    fn client_edits_to_replicated_character_vector_force_act() {
        let mut game = Game::new(None);
        game.start_play_joined();
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                local att = Instance.new("Attachment"); att.Name = "Center"; att.Parent = root
                local vf = Instance.new("VectorForce")
                vf.Name = "FlightForce"
                vf.Attachment0 = att
                vf.RelativeTo = Enum.ActuatorRelativeTo.World
                vf.Force = Vector3.new(0, 0, 0)
                vf.Enabled = true
                vf.Parent = root
                root.CFrame = CFrame.new(0, 500, 0)
                _G.root = root
            "#),
            None
        );
        tick(&mut game, 5);
        // Client sets upward VectorForce countering gravity with +50 studs/s^2 net upward accel.
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local root = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart
                local vf = root:WaitForChild("FlightForce")
                local mass = root.AssemblyMass
                vf.Force = Vector3.new(0, mass * workspace.Gravity + mass * 50, 0)
            "#),
            None
        );
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local vy = _G.root.AssemblyLinearVelocity.Y
                assert(vy > 5, "client VectorForce did not reverse freefall: vy=" .. vy)
            "#),
            None
        );
    }
}

#[cfg(test)]
mod presim_mover_tests {
    use crate::game::Game;
    use rustudio_engine::runtime::{RunMode, Side};

    /// Studio (probe T26_presim_echo, Studio 2026-11-19): a client's LinearVelocity on
    /// its character, set in RunService.PreSimulation, is solved in that frame's world
    /// steps: PostSimulation reads the write back (6 / 12 on alternate frames, 12.2 /
    /// 6.15 with the Humanoid's floor forces). rustudio read the client's movers before
    /// PreSimulation fired, so it solved the frame before's write (12 → 6.35, 6 →
    /// 11.65), which made Place A' pmove friction act at half rate.
    #[test]
    fn presimulation_mover_write_is_solved_that_frame() {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr, "no player")
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 120);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local RunService = game:GetService("RunService")
                local ch = game:GetService("Players").LocalPlayer.Character
                assert(ch and ch:FindFirstChild("HumanoidRootPart"), "no character")
                local root = ch.HumanoidRootPart
                ch:FindFirstChildOfClass("Humanoid").WalkSpeed = 0
                local att = Instance.new("Attachment")
                att.Parent = root
                local lv = Instance.new("LinearVelocity")
                lv.Attachment0 = att
                lv.RelativeTo = Enum.ActuatorRelativeTo.World
                lv.VelocityConstraintMode = Enum.VelocityConstraintMode.Plane
                lv.PrimaryTangentAxis = Vector3.xAxis
                lv.SecondaryTangentAxis = Vector3.zAxis
                lv.ForceLimitsEnabled = false
                lv.Parent = root
                local k, wrote = 0, 0
                _G.echo = {}
                RunService.PreSimulation:Connect(function()
                    k += 1
                    wrote = if k % 2 == 0 then 12 else 6
                    lv.PlaneVelocity = Vector2.new(0, -wrote)
                end)
                RunService.PostSimulation:Connect(function()
                    if k > 0 then
                        table.insert(_G.echo, { k, wrote, -root.AssemblyLinearVelocity.Z })
                    end
                end)
            "#),
            None
        );
        tick(&mut game, 40);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local rows = _G.echo
                assert(#rows >= 30, "only " .. #rows .. " frames")
                local near, bad = 0, {}
                for i = 2, #rows do
                    local w, prev, got = rows[i][2], rows[i - 1][2], rows[i][3]
                    if math.abs(got - w) < math.abs(got - prev) and math.abs(got - w) < 1 then
                        near += 1
                    elseif #bad < 4 then
                        table.insert(bad, string.format("frame %d wrote %g read %.3f", rows[i][1], w, got))
                    end
                end
                assert(near == #rows - 1, near .. " / " .. (#rows - 1) .. " frames read their own write; " .. table.concat(bad, ", "))
            "#),
            None
        );
    }
}

#[cfg(test)]
mod script_moves_player_character_tests {
    use crate::game::Game;
    use rustudio_engine::runtime::{RunMode, Side};

    fn playing() -> (Game, egui::Context) {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        (game, ctx)
    }

    fn tick(game: &mut Game, ctx: &egui::Context, n: usize) {
        for _ in 0..n {
            game.play_tick(ctx, 1.0 / 60.0, &mut (), true, false);
        }
    }

    /// A LocalScript that moves its own character out of Workspace (a game
    /// parks a dead player's character in ReplicatedStorage until the
    /// next round brings it back) takes it out of the simulation: it stays
    /// where the script put it, below nothing, without falling past
    /// FallenPartsDestroyHeight and dying. Back in Workspace it is stepped
    /// again from where the script put it. It used to be stepped where it
    /// was parked, fall, and die for good.
    #[test]
    fn a_character_its_client_parks_outside_workspace_is_not_stepped() {
        let (mut game, ctx) = playing();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 60);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game:GetService("Players").LocalPlayer.Character
                local parked = Instance.new("Folder")
                parked.Name = "_DEAD_CHARACTERS"
                parked.Parent = game:GetService("ReplicatedStorage")
                ch.Parent = parked
                ch:PivotTo(CFrame.new(0, -450, 0))
            "#),
            None
        );
        tick(&mut game, &ctx, 120);
        let dead = |game: &Game| game.play.as_ref().and_then(|s| s.character.as_ref()).map(|c| c.dead);
        assert_eq!(dead(&game), Some(false), "a parked character doesn't fall and die");
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game:GetService("ReplicatedStorage")._DEAD_CHARACTERS:FindFirstChildOfClass("Model")
                local y = ch.HumanoidRootPart.Position.Y
                assert(math.abs(y + 450) < 0.5, "parked root at y " .. y)
                assert(ch.Humanoid.Health > 0, "health " .. ch.Humanoid.Health)
                ch.Parent = workspace
                ch:PivotTo(CFrame.new(0, 50, 0))
            "#),
            None
        );
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local y = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart.Position.Y
                assert(y < 49 and y > -400, "back in Workspace, root at y " .. y)
            "#),
            None
        );
        assert_eq!(dead(&game), Some(false));
    }

    /// Studio 0.748 (a test place): a server `HumanoidRootPart.CFrame =`
    /// on the player's character stays where it was put on the server and the
    /// owning client. A write that landed
    /// while the world's batch was in flight was overwritten by the stepped pose
    /// (`hum_post`): the character snapped back to where it stood.
    #[test]
    fn server_cframe_of_the_player_character_sticks() {
        let (mut game, ctx) = playing();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr, "no player")
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 120);
        // Enough falling loose parts that the world steps on the solver's workers
        // (`Physics::step_pool`): the write below lands while that batch is in flight.
        assert_eq!(
            game.run_luau(Side::Server, r#"
                for i = 0, 99 do
                    local p = Instance.new("Part")
                    p.Size = Vector3.new(1, 1, 1)
                    p.Position = Vector3.new(-200 + (i % 10) * 8, 300, -200 + (i // 10) * 8)
                    p.Parent = workspace
                end
            "#),
            None
        );
        tick(&mut game, &ctx, 5);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                _G.tp = Vector3.new(40, root.Position.Y, 40)
                root.CFrame = CFrame.new(_G.tp)
            "#),
            None
        );
        // The server keeps it every frame; the client copy has it once the frame
        // in flight is published (an idle direct step skips a display while its
        // batch runs, so how many ticks that takes depends on the machine), and
        // keeps it from then on.
        // Ticks don't wait for the workers: on a slow, busy machine (CI's
        // macOS Intel runner) 120 back-to-back ticks can all run before the
        // batch is published, so wait in wall-clock time (up to ~10 s) and
        // then check 60 more frames.
        let mut client_since = None;
        let mut n = 0;
        while client_since.map_or(n < 2000, |s| n < s + 60) {
            n += 1;
            tick(&mut game, &ctx, 1);
            if client_since.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(
                game.run_luau(Side::Server, r#"
                    local p = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart.Position
                    local d = (p - _G.tp) * Vector3.new(1, 0, 1)
                    assert(d.Magnitude < 0.5, "server root at " .. tostring(p) .. ", put at " .. tostring(_G.tp))
                "#),
                None,
                "server after {n} frames"
            );
            let client = game.run_luau(Side::Client, r#"
                local p = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart.Position
                local d = (p - Vector3.new(40, 0, 40)) * Vector3.new(1, 0, 1)
                assert(d.Magnitude < 0.5, "client root at " .. tostring(p))
            "#);
            match (client, client_since) {
                (None, None) => client_since = Some(n),
                (Some(e), Some(since)) => panic!("client lost it after {n} frames (had it from {since}): {e}"),
                _ => {}
            }
        }
        assert!(client_since.is_some(), "the client never had the server's CFrame");
    }

    /// A server script that moves a joint of the player's R15 character
    /// (its shoulder frame, as a rescale or a script raising the arm does)
    /// re-poses the limb past it on both sides: Part1 sits at
    /// Part0 · frame0 · Transform · frame1⁻¹. The rig was read once, when
    /// the character was taken, and kept posing the arm from the old frame
    /// (1 stud off).
    #[test]
    fn a_joint_a_script_moves_poses_its_limb() {
        let mut game = Game::new(None);
        game.play_rig = Some(rustudio_engine::rig::RigType::R15);
        game.start_play_joined();
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 120);
        // Both sides display the owner's pose, but the idle animation can
        // be at different times in their Animators. Hold just the shoulder
        // at the same angle after animation so this tests the joint edit.
        for side in [Side::Client, Side::Server] {
            assert_eq!(
                game.run_luau(side, r#"
                    local players = game:GetService("Players")
                    local ch = (players.LocalPlayer or players:GetPlayers()[1]).Character
                    local j = ch:FindFirstChild("RightShoulder", true)
                    assert(j, "no RightShoulder")
                    local frame = j:IsA("Motor6D") and j.C0 or j.Attachment0.CFrame
                    j:SetAttribute("BeforeShift", frame.Position)
                    game:GetService("RunService").PreSimulation:Connect(function()
                        j.Transform = CFrame.Angles(0.25, 0, 0)
                    end)
                "#),
                None
            );
        }
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local ch = game:GetService("Players"):GetPlayers()[1].Character
                local j = ch:FindFirstChild("RightShoulder", true)
                assert(j, "no RightShoulder")
                if j:IsA("Motor6D") then
                    j.C0 = j.C0 + Vector3.new(0, 1, 0)
                else
                    j.Attachment0.CFrame = j.Attachment0.CFrame + Vector3.new(0, 1, 0)
                end
            "#),
            None
        );
        tick(&mut game, &ctx, 30);
        let check = r#"
            local ch = game:GetService("Players"):GetPlayers()[1].Character
            local j = ch:FindFirstChild("RightShoulder", true)
            local p0, p1, f0, f1
            if j:IsA("Motor6D") then
                p0, p1, f0, f1 = j.Part0, j.Part1, j.C0, j.C1
            else
                p0, p1, f0, f1 = j.Attachment0.Parent, j.Attachment1.Parent, j.Attachment0.CFrame, j.Attachment1.CFrame
            end
            local shift = f0.Position - j:GetAttribute("BeforeShift")
            assert((shift - Vector3.yAxis).Magnitude < 0.001, "shoulder did not move one stud up")
            local want = p0.CFrame * f0 * j.Transform * f1:Inverse()
            local off = (want.Position - p1.Position).Magnitude
            assert(off < 0.15, string.format("RightUpperArm %.3f studs off its moved shoulder", off))
        "#;
        assert_eq!(game.run_luau(Side::Server, check), None, "server");
        assert_eq!(game.run_luau(Side::Client, &check.replace(r#"game:GetService("Players"):GetPlayers()[1]"#, "game.Players.LocalPlayer")), None, "client");
    }

    /// A player-owned R6 character whose legs exist only on its client
    /// (e.g. the server's character is a Torso and a root, a
    /// LocalScript builds the limbs) stands on those legs, as in Studio,
    /// where the owning client simulates its character with its own
    /// DataModel. The full hip was read from the server's copy: no legs,
    /// 2 studs short, and the character stood on its torso. Walking, those
    /// legs are posed on the torso before PostSimulation (they read a frame
    /// behind it, 0.37 studs here).
    #[test]
    fn r6_legs_only_the_owning_client_has_hold_the_character_up() {
        let mut game = Game::new(None);
        game.play_rig = Some(rustudio_engine::rig::RigType::R6);
        game.start_play_joined();
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 120);
        let height = |game: &mut Game| {
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                local root = ch.HumanoidRootPart
                local params = RaycastParams.new()
                params.FilterDescendantsInstances = {ch}
                local hit = workspace:Raycast(root.Position, Vector3.new(0, -20, 0), params)
                error(string.format("height %.3f", root.Position.Y - hit.Position.Y))
            "#)
            .and_then(|e| e.split("height ").nth(1).and_then(|v| v.split_whitespace().next()).and_then(|v| v.parse::<f32>().ok()))
            .expect("height")
        };
        let before = height(&mut game);
        assert!((before - 3.0).abs() < 0.2, "R6 root {before} studs over the floor at the start");
        // The server drops the legs; the client puts its own back.
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local ch = game:GetService("Players"):GetPlayers()[1].Character
                ch["Left Leg"]:Destroy()
                ch["Right Leg"]:Destroy()
            "#),
            None
        );
        tick(&mut game, &ctx, 10);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                assert(not ch:FindFirstChild("Left Leg"), "the server's removal didn't replicate")
                for _, side in {{"Left", -1}, {"Right", 1}} do
                    local leg = Instance.new("Part")
                    leg.Name = side[1] .. " Leg"
                    leg.Size = Vector3.new(1, 2, 1)
                    leg.CanCollide = false
                    local hip = Instance.new("Motor6D")
                    hip.Name = side[1] .. " Hip"
                    hip.Part0 = ch.Torso
                    hip.Part1 = leg
                    hip.C0 = CFrame.new(side[2] * 0.5, -1, 0)
                    hip.C1 = CFrame.new(0, 1, 0)
                    leg.Parent = ch
                    hip.Parent = ch.Torso
                    if side[1] == "Left" then _G.leftHip = hip end
                end
            "#),
            None
        );
        tick(&mut game, &ctx, 180);
        let after = height(&mut game);
        assert!((after - 3.0).abs() < 0.2, "R6 root {after} studs over the floor on client-only legs (3 with legs)");
        // Walking, the client-only legs are where their hips put them when
        // PostSimulation (Heartbeat) reads them (they lagged the torso by a
        // frame of motion: 0.27 studs at 16 studs/s).
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local RS = game:GetService("RunService")
                local ch = game.Players.LocalPlayer.Character
                local hip = _G.leftHip
                _G.worst, _G.fast, _G.calls, _G.start = 0, 0, 0, ch.HumanoidRootPart.Position
                local function check()
                    _G.calls += 1
                    local want = hip.Part0.CFrame * hip.C0 * hip.Transform * hip.C1:Inverse()
                    _G.worst = math.max(_G.worst, (want.Position - hip.Part1.Position).Magnitude)
                    if ch.HumanoidRootPart.AssemblyLinearVelocity.Magnitude > 8 then _G.fast += 1 end
                end
                RS.PostSimulation:Connect(function()
                    local ok, e = pcall(check)
                    if not ok then _G.err = e end
                end)
                ch.Humanoid:MoveTo(ch.HumanoidRootPart.Position + Vector3.new(0, 0, -200))
            "#),
            None
        );
        tick(&mut game, &ctx, 90);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                assert(not _G.err, _G.err)
                assert(_G.fast > 30, "the character didn't walk: " .. _G.fast .. " of " .. _G.calls .. " moved " .. tostring(game.Players.LocalPlayer.Character.HumanoidRootPart.Position - _G.start))
                assert(_G.worst < 0.02, string.format("Left Leg %.3f studs off its hip while walking", _G.worst))
            "#),
            None
        );
    }

    /// Slow frames (1/15 s: the world catches up several ticks at once)
    /// while the character walks and its joints animate: in every frame
    /// the client publishes, each limb is where its joint puts it
    /// (Part0 · C0 · Transform · C1⁻¹).
    #[test]
    fn limbs_stay_on_their_joints_through_catch_up_frames() {
        let mut game = Game::new(None);
        game.start_play_joined();
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 120);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                _G.start = ch.HumanoidRootPart.Position
                _G.worst = 0
                -- (Motor6D rigs, and R15 rigs of AnimationConstraints)
                local joints = {}
                for _, d in ch:GetDescendants() do
                    if d:IsA("Motor6D") or d:IsA("AnimationConstraint") then table.insert(joints, d) end
                end
                _G.joints = joints
                -- An Animator's pose, every frame.
                game:GetService("RunService").PreAnimation:Connect(function()
                    local a = math.sin(os.clock() * 9) * 0.7
                    for _, j in joints do j.Transform = CFrame.Angles(a, 0, 0) end
                end)
                ch.Humanoid:MoveTo(ch.HumanoidRootPart.Position + Vector3.new(0, 0, -200))
            "#),
            None
        );
        for _ in 0..40 {
            game.play_tick(&ctx, 1.0 / 15.0, &mut (), true, false);
            assert_eq!(
                game.run_luau(Side::Client, r#"
                    for _, j in _G.joints do
                        local want, part1
                        if j:IsA("Motor6D") then
                            want, part1 = j.Part0.CFrame * j.C0 * j.Transform * j.C1:Inverse(), j.Part1
                        else
                            want, part1 = j.Attachment0.WorldCFrame * j.Transform * j.Attachment1.CFrame:Inverse(), j.Attachment1.Parent
                        end
                        _G.worst = math.max(_G.worst, (want.Position - part1.Position).Magnitude)
                    end
                "#),
                None
            );
        }
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local moved = (game.Players.LocalPlayer.Character.HumanoidRootPart.Position - _G.start).Magnitude
                assert(#_G.joints >= 6, "joints " .. #_G.joints)
                assert(moved > 8, "the character didn't walk: " .. moved)
                assert(_G.worst < 1e-3, string.format("a limb %.4f studs off its joint", _G.worst))
            "#),
            None
        );
    }

    #[test]
    fn local_character_falls_through_a_streamed_out_floor() {
        use rbx_dom_weak::types::{Enum, Variant};
        use rbx_dom_weak::ustr;

        let mut game = Game::new(None);
        let ws = game.doc.workspace().unwrap();
        let props = &mut game.doc.dom.get_by_ref_mut(ws).unwrap().properties;
        props.insert(ustr("StreamingEnabled"), Variant::Bool(true));
        props.insert(ustr("StreamingMinRadius"), Variant::Int32(64));
        props.insert(ustr("StreamingTargetRadius"), Variant::Int32(128));
        props.insert(ustr("StreamOutBehavior"), Variant::Enum(Enum::from_u32(2)));
        game.start_play_joined();
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 120);
        assert_eq!(game.run_luau(Side::Client, r#"
            assert(workspace.Baseplate)
            assert(game.Players.LocalPlayer.Character.HumanoidRootPart.Position.Y > 0)
        "#), None);
        assert_eq!(game.run_luau(Side::Server, r#"
            local focus = Instance.new("Part")
            focus.Anchored = true
            focus.Position = Vector3.new(4096, 5, 0)
            focus.Parent = workspace
            game.Players:GetPlayers()[1].ReplicationFocus = focus
        "#), None);
        tick(&mut game, &ctx, 350);
        assert_eq!(game.run_luau(Side::Client, r#"
            assert(not workspace:FindFirstChild("Baseplate"))
            assert(game.Players.LocalPlayer.Character.HumanoidRootPart.Position.Y < -10)
        "#), None);
        assert_eq!(game.run_luau(Side::Server, "assert(workspace.Baseplate.CanCollide)"), None);
    }

    /// Studio 0.748 (a test place's dungeon door: the server fires a RemoteEvent and
    /// the player's LocalScript sets the door's CanCollide false for 2 s): the
    /// player walks through the door, which the server still has solid. The owning
    /// client simulates its character against its own copy of the world.
    /// rustudio's character stopped against the server's door.
    #[test]
    fn client_cancollide_false_lets_the_player_through() {
        let (mut game, ctx) = playing();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 120);
        // A wall 12 studs ahead (+X), solid on the server.
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                local wall = Instance.new("Part")
                wall.Name = "Door"
                wall.Anchored = true
                wall.Size = Vector3.new(1, 20, 30)
                wall.CFrame = CFrame.new(root.Position + Vector3.new(12, 5, 0))
                wall.Parent = workspace
            "#),
            None
        );
        tick(&mut game, &ctx, 10);
        let walk = r#"
            local ch = game:GetService("Players").LocalPlayer.Character
            ch.Humanoid:MoveTo(workspace.Door.Position * Vector3.new(1, 0, 1) + Vector3.new(15, ch.HumanoidRootPart.Position.Y, 0))
        "#;
        let past = r#"
            local x = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart.Position.X
            return x > workspace.Door.Position.X + 1
        "#;
        // Solid on both sides: it stops at the wall.
        assert_eq!(game.run_luau(Side::Client, walk), None);
        tick(&mut game, &ctx, 90);
        assert_eq!(
            game.run_luau(Side::Client, &format!("assert(not (function() {past} end)(), 'walked through a solid wall')")),
            None
        );
        // The client opens it: through.
        assert_eq!(game.run_luau(Side::Client, &format!("workspace.Door.CanCollide = false {walk}")), None);
        tick(&mut game, &ctx, 90);
        assert_eq!(
            game.run_luau(Side::Client, &format!("assert((function() {past} end)(), 'stopped at the door the client opened')")),
            None
        );
        // The server still has it solid.
        assert_eq!(game.run_luau(Side::Server, "assert(workspace.Door.CanCollide)"), None);
    }

    /// Studio: a torso a script turned CanCollide off for stays off while the
    /// character stands, and collides again as its Humanoid changes state. The
    /// Head stays off.
    #[test]
    fn a_state_change_makes_the_torso_collide_again() {
        let (mut game, ctx) = playing();
        tick(&mut game, &ctx, 60);
        let check = |game: &mut Game, on: bool| {
            for side in [Side::Server, Side::Client] {
                assert_eq!(
                    game.run_luau(side, &format!(r#"
                        local ch = game:GetService("Players"):GetPlayers()[1].Character
                        local torso = ch:FindFirstChild("UpperTorso") or ch.Torso
                        assert(torso.CanCollide == {on}, "torso " .. tostring(torso.CanCollide))
                        assert(not ch.Head.CanCollide, "head collides")
                    "#)),
                    None,
                    "{side:?}, expected {on}"
                );
            }
        };
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local ch = game:GetService("Players"):GetPlayers()[1].Character
                for _, name in { "Torso", "UpperTorso", "LowerTorso", "Head" } do
                    local part = ch:FindFirstChild(name)
                    if part then part.CanCollide = false end
                end
            "#),
            None
        );
        tick(&mut game, &ctx, 30);
        check(&mut game, false);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local hum = game:GetService("Players").LocalPlayer.Character.Humanoid
                hum:ChangeState(Enum.HumanoidStateType.Jumping)
            "#),
            None
        );
        tick(&mut game, &ctx, 90);
        check(&mut game, true);
    }

    #[test]
    fn swimming_enter_3d_move_surface_jump_and_exit() {
        let (mut game, ctx) = playing();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr, "no player")
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 60);

        // Create a 128x32x128 water pool centered at (0, 26, -120) -> water spans y in [10, 42]
        // plus a raised shore platform right beside it at (0, 40, -192) so we can exit onto land.
        assert_eq!(
            game.run_luau(Side::Server, r#"
                workspace.Terrain:FillBlock(CFrame.new(0, 26, -120), Vector3.new(128, 32, 128), Enum.Material.Water)
                local shore = Instance.new("Part")
                shore.Name = "Shore"
                shore.Anchored = true
                shore.Size = Vector3.new(128, 4, 40)
                shore.CFrame = CFrame.new(0, 41, -204)
                shore.Parent = workspace
                local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                root.CFrame = CFrame.new(0, 28, -100)
            "#),
            None
        );
        tick(&mut game, &ctx, 30);

        // 1. Entering water transitions cleanly to Swimming and enables limb collisions.
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                local hum = ch:FindFirstChildOfClass("Humanoid")
                assert(hum:GetState() == Enum.HumanoidStateType.Swimming, "expected Swimming, got " .. tostring(hum:GetState()))
                local arm = ch:FindFirstChild("LeftUpperArm") or ch:FindFirstChild("Left Arm")
                assert(arm and arm.CanCollide, "limbs should be CanCollide=true while Swimming")
            "#),
            None
        );

        // 2. Camera-directed 3D swimming: look level forward (-Z) and swim with Shift-Lock (CameraRelative) enabled.
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ugs = UserSettings():GetService("UserGameSettings")
                ugs.RotationType = Enum.RotationType.CameraRelative
                local cam = workspace.CurrentCamera
                cam.CameraType = Enum.CameraType.Scriptable
                cam.CFrame = CFrame.lookAt(Vector3.new(0, 32, -80), Vector3.new(0, 32, -160))
                local ch = game.Players.LocalPlayer.Character
                _G.z0 = ch.HumanoidRootPart.Position.Z
            "#),
            None
        );
        for _ in 0..45 {
            assert_eq!(
                game.run_luau(Side::Client, "game.Players.LocalPlayer.Character:FindFirstChildOfClass('Humanoid'):Move(Vector3.new(0, 0, -1), true)"),
                None
            );
            tick(&mut game, &ctx, 1);
        }
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                local root = ch.HumanoidRootPart
                local hum = ch:FindFirstChildOfClass("Humanoid")
                assert(hum:GetState() == Enum.HumanoidStateType.Swimming, "lost Swimming: " .. tostring(hum:GetState()))
                local moved = _G.z0 - root.Position.Z
                assert(moved > 5.0, "did not swim forward along -Z: moved=" .. moved)
                local up = root.CFrame.UpVector
                assert(up.Z < -0.7, "swimming forward should pitch UpVector toward -Z even in CameraRelative: " .. tostring(up))
            "#),
            None
        );

        // 3. Dive down by pitching the camera 45° downward and holding forward.
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local cam = workspace.CurrentCamera
                cam.CFrame = CFrame.lookAt(Vector3.new(0, 40, -100), Vector3.new(0, 20, -120))
                local ch = game.Players.LocalPlayer.Character
                _G.y_before_dive = ch.HumanoidRootPart.Position.Y
            "#),
            None
        );
        for _ in 0..60 {
            assert_eq!(
                game.run_luau(Side::Client, "game.Players.LocalPlayer.Character:FindFirstChildOfClass('Humanoid'):Move(Vector3.new(0, 0, -1), true)"),
                None
            );
            tick(&mut game, &ctx, 1);
        }
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                local root = ch.HumanoidRootPart
                assert(root.Position.Y < _G.y_before_dive - 3.0,
                    string.format("diving did not descend: %.2f -> %.2f", _G.y_before_dive, root.Position.Y))
                assert(root.CFrame.UpVector.Y < -0.3, "diving should pitch head down: " .. tostring(root.CFrame.UpVector))
                -- Stop moving and hold Jump repeatedly to ascend back to the surface.
                ch:FindFirstChildOfClass("Humanoid"):Move(Vector3.zero, false)
                _G.y_deep = root.Position.Y
            "#),
            None
        );

        // 4. Hold Jump while deeply submerged: ascends smoothly in Swimming without falling/jittering.
        for _ in 0..40 {
            assert_eq!(
                game.run_luau(Side::Client, "game.Players.LocalPlayer.Character:FindFirstChildOfClass('Humanoid').Jump = true"),
                None
            );
            tick(&mut game, &ctx, 1);
        }
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local y = game.Players.LocalPlayer.Character.HumanoidRootPart.Position.Y
                assert(y > _G.y_deep + 4.0, string.format("Space underwater did not ascend: %.2f -> %.2f", _G.y_deep, y))
            "#),
            None
        );

        // 5. Settle calmly at the surface (treading water upright), then press Jump to leap cleanly out of water.
        tick(&mut game, &ctx, 180);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                local root = ch.HumanoidRootPart
                local hum = ch:FindFirstChildOfClass("Humanoid")
                assert(hum:GetState() == Enum.HumanoidStateType.Swimming, "expected Swimming at surface: " .. tostring(hum:GetState()))
                assert(root.Position.Y > 40.0 and root.Position.Y < 43.0, "expected surface equilibrium near 42: y=" .. root.Position.Y)
                assert(root.CFrame.UpVector.Y > 0.9, "treading water at surface should be upright: " .. tostring(root.CFrame.UpVector))
                _G.peak_y = root.Position.Y
                _G.left_swim = false
                hum.StateChanged:Connect(function(old, new)
                    if old == Enum.HumanoidStateType.Swimming and new == Enum.HumanoidStateType.Jumping then
                        _G.left_swim = true
                    end
                end)
                hum.Jump = true
            "#),
            None
        );
        for _ in 0..35 {
            tick(&mut game, &ctx, 1);
            assert_eq!(
                game.run_luau(Side::Client, r#"
                    local y = game.Players.LocalPlayer.Character.HumanoidRootPart.Position.Y
                    if y > _G.peak_y then _G.peak_y = y end
                "#),
                None
            );
        }
        assert_eq!(
            game.run_luau(Side::Client, r#"
                assert(_G.left_swim, "jumping at water surface must transition Swimming -> Jumping")
                assert(_G.peak_y > 45.0, "surface jump must launch well above water top (42): peak=" .. _G.peak_y)
            "#),
            None
        );

        // 6. Exiting water onto the shore platform transitions cleanly back to Running with limbs CanCollide=false.
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                root.CFrame = CFrame.new(0, 47, -204)
            "#),
            None
        );
        tick(&mut game, &ctx, 90);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                local hum = ch:FindFirstChildOfClass("Humanoid")
                assert(hum:GetState() == Enum.HumanoidStateType.Running, "expected Running on shore, got " .. tostring(hum:GetState()))
                assert(ch.HumanoidRootPart.CFrame.UpVector.Y > 0.95, "should be upright on shore")
                local arm = ch:FindFirstChild("LeftUpperArm") or ch:FindFirstChild("Left Arm")
                assert(arm and not arm.CanCollide, "limbs should return to CanCollide=false after leaving Swimming")
            "#),
            None
        );
    }

    /// A client-created `Massless` sphere welded below `HumanoidRootPart` (used by
    /// custom gravity controllers while `Humanoid.PlatformStand = true`) must
    /// participate in the local character's physics body so the character stands
    /// at its full hip+sphere height instead of sinking its torso into the floor.
    #[test]
    fn client_welded_sphere_supports_platform_stand_character() {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 40);

        assert_eq!(
            game.run_luau(Side::Server, r#"
                local floor = Instance.new("Part")
                floor.Anchored = true
                floor.Size = Vector3.new(30, 2, 30)
                floor.CFrame = CFrame.new(500, 100, 0)
                floor.Parent = workspace
            "#),
            None
        );
        tick(&mut game, &ctx, 2);

        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                local hrp = ch.HumanoidRootPart
                local hum = ch:FindFirstChildOfClass("Humanoid")
                hum.PlatformStand = true
                hum.AutoRotate = false

                local model = Instance.new("Model")
                model.Name = "GravityCollider"
                local sphere = Instance.new("Part")
                sphere.Name = "Sphere"
                sphere.Shape = Enum.PartType.Ball
                sphere.Size = Vector3.new(2, 2, 2)
                sphere.Massless = true
                sphere.CanCollide = true
                sphere.CustomPhysicalProperties = PhysicalProperties.new(0.7, 0, 0, 100, 100)
                sphere.CFrame = hrp.CFrame * CFrame.new(0, -2.05, 0)
                sphere.Parent = model

                local weld = Instance.new("Weld")
                weld.C0 = CFrame.new(0, -2.05, 0)
                weld.Part0 = hrp
                weld.Part1 = sphere
                weld.Parent = sphere
                model.Parent = ch

                local att = Instance.new("Attachment")
                att.Parent = hrp
                local ao = Instance.new("AlignOrientation")
                ao.Attachment0 = att
                ao.Mode = Enum.OrientationAlignmentMode.OneAttachment
                ao.MaxTorque = math.huge
                ao.MaxAngularVelocity = math.huge
                ao.Responsiveness = 200
                ao.CFrame = CFrame.identity
                ao.Parent = hrp

                hrp.CFrame = CFrame.new(500, 107, 0)
                hrp.AssemblyLinearVelocity = Vector3.zero
            "#),
            None
        );
        tick(&mut game, &ctx, 60);

        // Floor top is at Y = 101.0; sphere bottom is 3.05 studs below HRP (offset -2.05 - radius 1.0).
        // Without the client-created sphere collider, HRP sinks down to Y ~ 102.0..102.4.
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                local hrp = ch.HumanoidRootPart
                local hum = ch:FindFirstChildOfClass("Humanoid")
                local sph = ch.GravityCollider.Sphere
                assert(hrp.Position.Y > 103.7 and hrp.Position.Y < 104.4,
                    string.format("expected HRP supported by client welded sphere near Y=104.05, got y=%.3f vy=%.2f st=%s anchored=%s sph_y=%.3f",
                        hrp.Position.Y, hrp.AssemblyLinearVelocity.Y, hum:GetState().Name, tostring(hrp.Anchored), sph.Position.Y))
            "#),
            None
        );
    }

    /// A client LocalScript writing `workspace.Gravity` (e.g. client-side SpaceZone
    /// / low-gravity managers) must govern the local character's fall acceleration
    /// even while the server's `workspace.Gravity` stays at 196.2.
    #[test]
    fn client_workspace_gravity_governs_local_character() {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 30);

        assert_eq!(
            game.run_luau(Side::Client, r#"
                workspace.Gravity = 20
                local ch = game.Players.LocalPlayer.Character
                local hrp = ch.HumanoidRootPart
                hrp.CFrame = CFrame.new(0, 200, 0)
                hrp.AssemblyLinearVelocity = Vector3.zero
            "#),
            None
        );
        // After 0.5 s (30 frames at 60 Hz):
        // - Under client gravity 20: vy ~ -10 studs/s, drop ~ 2.5 studs (Y ~ 197.5).
        // - Under server gravity 196.2: vy ~ -98 studs/s, drop ~ 24.5 studs (Y ~ 175.5).
        tick(&mut game, &ctx, 30);

        assert_eq!(
            game.run_luau(Side::Client, r#"
                local hrp = game.Players.LocalPlayer.Character.HumanoidRootPart
                local vy = hrp.AssemblyLinearVelocity.Y
                assert(vy > -20 and vy < -4, string.format("expected low-gravity vy near -10, got %.2f", vy))
                assert(hrp.Position.Y > 192, string.format("expected low-gravity drop near 2.5 studs, got Y=%.2f", hrp.Position.Y))
            "#),
            None
        );
    }

    /// When a server script takes ownership of a player's character via
    /// `HumanoidRootPart:SetNetworkOwner(nil)`, client CFrame writes (e.g. a
    /// custom client interpolator such as Chrono), client `Anchored = true`,
    /// client velocity writes, and client `WalkSpeed` edits must not pull back,
    /// anchor, or speed up the server-simulated character.
    #[test]
    fn server_owned_player_ignores_client_cframe_anchored_and_walkspeed() {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 40);

        assert_eq!(
            game.run_luau(Side::Server, r#"
                local floor = Instance.new("Part")
                floor.Anchored = true
                floor.Size = Vector3.new(200, 1, 200)
                floor.CFrame = CFrame.new(0, 100, 0)
                floor.Parent = workspace

                local p = game.Players:GetPlayers()[1]
                local ch = p.Character
                local hrp = ch.HumanoidRootPart
                local hum = ch:FindFirstChildOfClass("Humanoid")
                ch:PivotTo(CFrame.new(0, 105, 50))
                hrp:SetNetworkOwner(nil)
                hum.WalkSpeed = 20
                _G.srv = { hrp = hrp, hum = hum, back = 0, last_z = nil }
            "#),
            None
        );
        tick(&mut game, &ctx, 40);

        // Client simulates an interpolator pulling CFrame backward every Heartbeat,
        // anchoring its local copy, zeroing velocity, and setting WalkSpeed = 40.
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game.Players.LocalPlayer.Character
                local hrp = ch.HumanoidRootPart
                local hum = ch:FindFirstChildOfClass("Humanoid")
                hum.WalkSpeed = 40
                hrp.Anchored = true
                _G.cl_conn = game:GetService("RunService").Heartbeat:Connect(function()
                    hrp.AssemblyLinearVelocity = Vector3.zero
                    hrp.CFrame = hrp.CFrame + Vector3.new(0, 0, 1.0)
                end)
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Server, r#"
                _G.srv.z0 = _G.srv.hrp.Position.Z
                _G.srv.last_z = _G.srv.z0
                _G.srv.conn = game:GetService("RunService").Heartbeat:Connect(function()
                    _G.srv.hum:Move(Vector3.new(0, 0, -1))
                    local z = _G.srv.hrp.Position.Z
                    if z > _G.srv.last_z + 0.01 then
                        _G.srv.back += 1
                    end
                    _G.srv.last_z = z
                end)
            "#),
            None
        );
        // Walk for 1.0 s (60 frames at 60 Hz): expected displacement ~20 studs (not 0, not 40, no backsteps).
        tick(&mut game, &ctx, 60);

        assert_eq!(
            game.run_luau(Side::Server, r#"
                local s = _G.srv
                local dist = s.z0 - s.hrp.Position.Z
                assert(s.back == 0, string.format("server-owned character stepped backward %d times", s.back))
                assert(dist > 17.5 and dist < 22.5,
                    string.format("expected ~20 studs at server WalkSpeed=20, got dist=%.2f vz=%.2f",
                        dist, s.hrp.AssemblyLinearVelocity.Z))
                s.conn:Disconnect()
                s.hum:Move(Vector3.zero)
            "#),
            None
        );

        // Now verify client-driven movement (`Humanoid:Move` in PreAnimation, as
        // a player's input script does) still moves the server-owned character at
        // the server's WalkSpeed (20), NOT the client's WalkSpeed (40), even while
        // the client keeps pulling CFrame backward and holding Anchored = true.
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local hum = game.Players.LocalPlayer.Character:FindFirstChildOfClass("Humanoid")
                _G.cl_move = game:GetService("RunService").PreAnimation:Connect(function()
                    hum:Move(Vector3.new(0, 0, -1))
                end)
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Server, r#"
                _G.srv.z1 = _G.srv.hrp.Position.Z
                _G.srv.last_z = _G.srv.z1
                _G.srv.back = 0
                _G.srv.conn2 = game:GetService("RunService").Heartbeat:Connect(function()
                    local z = _G.srv.hrp.Position.Z
                    if z > _G.srv.last_z + 0.01 then
                        _G.srv.back += 1
                    end
                    _G.srv.last_z = z
                end)
            "#),
            None
        );
        tick(&mut game, &ctx, 60);

        assert_eq!(
            game.run_luau(Side::Server, r#"
                local s = _G.srv
                local dist = s.z1 - s.hrp.Position.Z
                assert(s.back == 0, string.format("client-driven server-owned character stepped backward %d times", s.back))
                assert(dist > 17.5 and dist < 22.5,
                    string.format("expected ~20 studs at server WalkSpeed=20 (ignoring client WalkSpeed=40), got dist=%.2f vz=%.2f",
                        dist, s.hrp.AssemblyLinearVelocity.Z))
                s.conn2:Disconnect()
            "#),
            None
        );
    }

    /// Welding colliding parts parented outside the character model (`workspace`)
    /// onto `HumanoidRootPart` (both with a `Weld` on `HumanoidRootPart` and a
    /// `WeldConstraint` on the external part) must not leave duplicate bodies in
    /// general physics that shove or jitter the character.
    #[test]
    fn external_colliding_parts_welded_to_player_walk_cleanly() {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 40);

        assert_eq!(
            game.run_luau(Side::Server, r#"
                local floor = Instance.new("Part")
                floor.Anchored = true
                floor.Size = Vector3.new(200, 1, 200)
                floor.CFrame = CFrame.new(0, 100, 0)
                floor.Parent = workspace

                local p = game.Players:GetPlayers()[1]
                local ch = p.Character
                local hrp = ch.HumanoidRootPart
                local hum = ch:FindFirstChildOfClass("Humanoid")
                ch:PivotTo(CFrame.new(0, 105, 50))
                hrp:SetNetworkOwner(nil)
                hum.WalkSpeed = 16
                _G.ext = { hrp = hrp, hum = hum }
            "#),
            None
        );
        tick(&mut game, &ctx, 40);

        assert_eq!(
            game.run_luau(Side::Server, r#"
                local hrp = _G.ext.hrp

                -- Case 1: external colliding part with offset Weld parented on HRP.
                local hb1 = Instance.new("Part")
                hb1.Name = "ExtWeldOnRoot"
                hb1.Size = Vector3.new(2, 2, 2)
                hb1.Massless = true
                hb1.CanCollide = true
                hb1.CFrame = hrp.CFrame * CFrame.new(0, 0, -0.35)
                hb1.Parent = workspace
                local w1 = Instance.new("Weld")
                w1.Part0 = hrp
                w1.Part1 = hb1
                w1.C0 = CFrame.new(0, 0, -0.35)
                w1.Parent = hrp

                -- Case 2: external colliding part with WeldConstraint parented on the external part.
                local hb2 = Instance.new("Part")
                hb2.Name = "ExtConstraintOnPart"
                hb2.Size = Vector3.new(2, 2, 2)
                hb2.Massless = true
                hb2.CanCollide = true
                hb2.CFrame = hrp.CFrame * CFrame.new(0, 0.5, 0.35)
                hb2.Parent = workspace
                local w2 = Instance.new("WeldConstraint")
                w2.Part0 = hrp
                w2.Part1 = hb2
                w2.Parent = hb2

                _G.ext.hb1 = hb1
                _G.ext.hb2 = hb2
                _G.ext.w1 = w1
                _G.ext.w2 = w2
                _G.ext.z0 = hrp.Position.Z
                _G.ext.last_z = _G.ext.z0
                _G.ext.back = 0
                _G.ext.conn = game:GetService("RunService").Heartbeat:Connect(function()
                    _G.ext.hum:Move(Vector3.new(0, 0, -1))
                    local z = hrp.Position.Z
                    if z > _G.ext.last_z + 0.01 then
                        _G.ext.back += 1
                    end
                    _G.ext.last_z = z
                end)
            "#),
            None
        );
        tick(&mut game, &ctx, 60);

        assert_eq!(
            game.run_luau(Side::Server, r#"
                local e = _G.ext
                local dist = e.z0 - e.hrp.Position.Z
                assert(e.back == 0, string.format("character stepped backward %d times", e.back))
                assert(dist > 14.0 and dist < 18.0,
                    string.format("expected ~16 studs at WalkSpeed=16, got dist=%.2f vz=%.2f",
                        dist, e.hrp.AssemblyLinearVelocity.Z))
                assert((e.hb1.Position - e.hrp.Position).Magnitude < 1.0,
                    string.format("hb1 did not follow HRP: dist=%.2f", (e.hb1.Position - e.hrp.Position).Magnitude))
                assert((e.hb2.Position - e.hrp.Position).Magnitude < 1.0,
                    string.format("hb2 did not follow HRP: dist=%.2f", (e.hb2.Position - e.hrp.Position).Magnitude))
                e.conn:Disconnect()
            "#),
            None
        );
    }

    /// Studio physics replication:
    /// when a server-owned player character's `AssemblyRootPart` is hidden in a
    /// server-only `Camera` (Chrono `NATIVE_WITH_LOCK`), native server->client
    /// physics pose writes are suppressed on the client while the server still
    /// simulates the character normally.
    #[test]
    fn server_owned_player_camera_locker_suppresses_native_pose_replication() {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 40);

        assert_eq!(
            game.run_luau(Side::Server, r#"
                local floor = Instance.new("Part")
                floor.Anchored = true
                floor.Size = Vector3.new(200, 1, 200)
                floor.CFrame = CFrame.new(0, 100, 0)
                floor.Parent = workspace

                local p = game.Players:GetPlayers()[1]
                local ch = p.Character
                local hrp = ch.HumanoidRootPart
                local hum = ch:FindFirstChildOfClass("Humanoid")
                ch:PivotTo(CFrame.new(0, 105, 50))
                hrp:SetNetworkOwner(nil)
                hum.WalkSpeed = 16

                local cam = Instance.new("Camera")
                cam.Name = "__CHRONO_LOCKER"
                cam.Parent = hrp
                local locker = Instance.new("Part")
                locker.Name = "__CHRONO_LOCKER_PART"
                locker.Size = Vector3.zero
                locker.CanCollide = false
                locker.Massless = false
                locker.RootPriority = 126
                locker.CustomPhysicalProperties = PhysicalProperties.new(0.0001, 0, 0, 0, 0)
                locker.CFrame = hrp.CFrame
                locker.Parent = cam
                local w = Instance.new("Weld")
                w.Part0 = locker
                w.Part1 = hrp
                w.Parent = cam
                locker:SetNetworkOwner(nil)
                assert(hrp.AssemblyRootPart == locker, "expected locker to be AssemblyRootPart")
                _G.plk = { hrp = hrp, hum = hum, cam = cam }
            "#),
            None
        );
        tick(&mut game, &ctx, 20);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local hrp = game.Players.LocalPlayer.Character.HumanoidRootPart
                _G.plk_c = { hrp = hrp, z0 = hrp.Position.Z }
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Server, r#"
                _G.plk.z0 = _G.plk.hrp.Position.Z
                _G.plk.conn = game:GetService("RunService").Heartbeat:Connect(function()
                    _G.plk.hum:Move(Vector3.new(0, 0, -1))
                end)
            "#),
            None
        );
        tick(&mut game, &ctx, 45);

        assert_eq!(
            game.run_luau(Side::Server, r#"
                local d = _G.plk.z0 - _G.plk.hrp.Position.Z
                assert(d > 8.0, "server-owned locked player did not walk: " .. tostring(d))
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local c = _G.plk_c
                assert(math.abs(c.hrp.Position.Z - c.z0) < 1e-3,
                    string.format("expected locked player client Z suppressed at %.3f, got %.3f", c.z0, c.hrp.Position.Z))
            "#),
            None
        );

        // Removing the locker and keeping server ownership (as Chrono does on Unlock)
        // resumes native pose replication to the client.
        assert_eq!(game.run_luau(Side::Server, "_G.plk.cam:Destroy(); _G.plk.hrp:SetNetworkOwner(nil)"), None);
        tick(&mut game, &ctx, 20);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local p = _G.plk
                assert(p.z0 - p.hrp.Position.Z > 10.0,
                    string.format("server Z after unlock: z0=%.3f now=%.3f root=%s owner=%s",
                        p.z0, p.hrp.Position.Z, tostring(p.hrp.AssemblyRootPart), tostring(p.hrp:GetNetworkOwner())))
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local c = _G.plk_c
                assert(c.z0 - c.hrp.Position.Z > 10.0,
                    string.format("expected unlocked player client Z to resume replicating, delta=%.3f", c.z0 - c.hrp.Position.Z))
            "#),
            None
        );
    }

    #[test]
    fn server_only_anchored_camera_locker_keeps_client_character_alive() {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 40);

        assert_eq!(game.run_luau(Side::Server, r#"
            workspace.FallenPartsDestroyHeight = 50
            local p = game.Players:GetPlayers()[1]
            local ch = p.Character
            local hrp = ch.HumanoidRootPart
            ch:PivotTo(CFrame.new(0, 105, 0))
            hrp:SetNetworkOwner(nil)

            local cam = Instance.new("Camera")
            cam.Parent = hrp
            local anchor = Instance.new("Part")
            anchor.Anchored = true
            anchor.CanCollide = false
            anchor.Size = Vector3.zero
            anchor.CFrame = hrp.CFrame
            anchor.Parent = cam
            local weld = Instance.new("Weld")
            weld.Part0 = anchor
            weld.Part1 = hrp
            weld.Parent = cam
            _G.srv_lock = { cam = cam, hrp = hrp, hum = ch:FindFirstChildOfClass("Humanoid") }
        "#), None);

        tick(&mut game, &ctx, 90);
        assert_eq!(game.run_luau(Side::Server, r#"
            local l = _G.srv_lock
            assert(math.abs(l.hrp.Position.Y - 105) < 1e-2,
                string.format("server character drifted while joined to server-only anchored camera part: Y=%.4f", l.hrp.Position.Y))
            assert(l.hum.Health == 100, "server character died while joined to server-only anchored camera part")
        "#), None);
        assert_eq!(game.run_luau(Side::Client, r#"
            local ch = game.Players.LocalPlayer.Character
            local hrp = ch.HumanoidRootPart
            local hum = ch:FindFirstChildOfClass("Humanoid")
            assert(math.abs(hrp.Position.Y - 105) < 1e-2,
                string.format("client character drifted while joined to server-only anchored camera part: Y=%.4f", hrp.Position.Y))
            assert(hum.Health == 100, "character died while joined to server-only anchored camera part")
        "#), None);

        // Destroying the server-only locker lets the character fall again.
        assert_eq!(game.run_luau(Side::Server, "_G.srv_lock.cam:Destroy()"), None);
        tick(&mut game, &ctx, 30);
        assert_eq!(game.run_luau(Side::Server, r#"
            local y = _G.srv_lock.hrp.Position.Y
            assert(y < 90, string.format("server character did not fall after destroying camera locker: Y=%.2f", y))
        "#), None);
        assert_eq!(game.run_luau(Side::Client, r#"
            local y = game.Players.LocalPlayer.Character.HumanoidRootPart.Position.Y
            assert(y < 90, string.format("client character did not fall after destroying camera locker: Y=%.2f", y))
        "#), None);
    }

    #[test]
    fn client_owned_server_only_anchored_camera_locker_holds_and_releases() {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 40);

        assert_eq!(game.run_luau(Side::Server, r#"
            workspace.FallenPartsDestroyHeight = 50
            local p = game.Players:GetPlayers()[1]
            local ch = p.Character
            local hrp = ch.HumanoidRootPart
            ch:PivotTo(CFrame.new(0, 105, 0))

            local cam = Instance.new("Camera")
            cam.Parent = hrp
            local anchor = Instance.new("Part")
            anchor.Anchored = true
            anchor.CanCollide = false
            anchor.Size = Vector3.zero
            anchor.CFrame = hrp.CFrame
            anchor.Parent = cam
            local weld = Instance.new("Weld")
            weld.Part0 = anchor
            weld.Part1 = hrp
            weld.Parent = cam
            _G.cli_lock = { anchor = anchor, hrp = hrp, hum = ch:FindFirstChildOfClass("Humanoid") }
        "#), None);

        tick(&mut game, &ctx, 90);
        assert_eq!(game.run_luau(Side::Server, r#"
            local l = _G.cli_lock
            assert(math.abs(l.hrp.Position.Y - 105) < 1e-2,
                string.format("server client-owned character drifted: Y=%.4f", l.hrp.Position.Y))
            assert(l.hum.Health == 100, "server character died while anchored to server-only camera part")
        "#), None);
        assert_eq!(game.run_luau(Side::Client, r#"
            local ch = game.Players.LocalPlayer.Character
            local hrp = ch.HumanoidRootPart
            local hum = ch:FindFirstChildOfClass("Humanoid")
            assert(math.abs(hrp.Position.Y - 105) < 1e-2,
                string.format("client-owned character drifted: Y=%.4f", hrp.Position.Y))
            assert(hum.Health == 100, "client character died while anchored to server-only camera part")
        "#), None);

        // Unanchoring the server-only anchor part releases the character.
        assert_eq!(game.run_luau(Side::Server, "_G.cli_lock.anchor.Anchored = false"), None);
        tick(&mut game, &ctx, 30);
        assert_eq!(game.run_luau(Side::Server, r#"
            local y = _G.cli_lock.hrp.Position.Y
            assert(y < 90, string.format("server character did not fall after unanchoring camera part: Y=%.2f", y))
        "#), None);
        assert_eq!(game.run_luau(Side::Client, r#"
            local y = game.Players.LocalPlayer.Character.HumanoidRootPart.Position.Y
            assert(y < 90, string.format("client character did not fall after unanchoring camera part: Y=%.2f", y))
        "#), None);
    }

    #[test]
    fn client_local_unanchor_of_replicated_welded_part_still_moves() {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 40);

        assert_eq!(game.run_luau(Side::Server, r#"
            local p = game.Players:GetPlayers()[1]
            local ch = p.Character
            local hrp = ch.HumanoidRootPart
            ch:PivotTo(CFrame.new(0, 105, 0))

            local anchor = Instance.new("Part")
            anchor.Name = "ReplicatedAnchor"
            anchor.Anchored = true
            anchor.CanCollide = false
            anchor.Size = Vector3.new(1, 1, 1)
            anchor.CFrame = hrp.CFrame
            anchor.Parent = workspace
            local weld = Instance.new("Weld")
            weld.Part0 = anchor
            weld.Part1 = hrp
            weld.Parent = anchor
        "#), None);

        tick(&mut game, &ctx, 20);
        assert_eq!(game.run_luau(Side::Client, r#"
            local ch = game.Players.LocalPlayer.Character
            local hrp = ch.HumanoidRootPart
            local anchor = workspace:FindFirstChild("ReplicatedAnchor")
            assert(anchor and anchor.Anchored, "replicated anchor did not arrive anchored on client")
            assert(math.abs(hrp.Position.Y - 105) < 1e-2,
                string.format("character did not stay anchored before client override: Y=%.4f", hrp.Position.Y))
            anchor.Anchored = false
        "#), None);

        tick(&mut game, &ctx, 30);
        assert_eq!(game.run_luau(Side::Client, r#"
            local y = game.Players.LocalPlayer.Character.HumanoidRootPart.Position.Y
            assert(y < 90,
                string.format("character stayed held after client locally unanchored replicated welded part: Y=%.2f", y))
        "#), None);
    }

    #[test]
    fn server_anchored_root_with_server_only_welded_anchor_holds_after_client_unanchor() {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 40);

        assert_eq!(game.run_luau(Side::Server, r#"
            local p = game.Players:GetPlayers()[1]
            local ch = p.Character
            local hrp = ch.HumanoidRootPart
            ch:PivotTo(CFrame.new(0, 105, 0))
            hrp.Anchored = true

            local cam = Instance.new("Camera")
            cam.Parent = hrp
            local anchor = Instance.new("Part")
            anchor.Anchored = true
            anchor.CanCollide = false
            anchor.Size = Vector3.zero
            anchor.CFrame = hrp.CFrame
            anchor.Parent = cam
            local weld = Instance.new("Weld")
            weld.Part0 = anchor
            weld.Part1 = hrp
            weld.Parent = cam
            _G.both_lock = { cam = cam, hrp = hrp }
        "#), None);

        tick(&mut game, &ctx, 15);
        assert_eq!(game.run_luau(Side::Client, r#"
            local hrp = game.Players.LocalPlayer.Character.HumanoidRootPart
            assert(hrp.Anchored, "server root.Anchored did not replicate")
            hrp.Anchored = false
        "#), None);

        tick(&mut game, &ctx, 40);
        assert_eq!(game.run_luau(Side::Server, r#"
            local y = _G.both_lock.hrp.Position.Y
            assert(math.abs(y - 105) < 1e-2,
                string.format("server character drifted after client unanchored root despite server-only welded anchor: Y=%.4f", y))
        "#), None);

        // Once the server-only anchor is removed, the client's local unanchor lets it fall.
        assert_eq!(game.run_luau(Side::Server, "_G.both_lock.cam:Destroy()"), None);
        tick(&mut game, &ctx, 30);
        assert_eq!(game.run_luau(Side::Server, r#"
            local y = _G.both_lock.hrp.Position.Y
            assert(y < 90,
                string.format("server character did not fall after destroying server-only welded anchor: Y=%.2f", y))
        "#), None);
        assert_eq!(game.run_luau(Side::Client, r#"
            local y = game.Players.LocalPlayer.Character.HumanoidRootPart.Position.Y
            assert(y < 90,
                string.format("client character did not fall after destroying server-only welded anchor: Y=%.2f", y))
        "#), None);
    }
}

#[cfg(test)]
mod floor_material_tests {
    use super::super::studio_path;
    use crate::game::Game;
    use rustudio_engine::runtime::Side;

    fn tick(game: &mut Game, ctx: &egui::Context, n: usize) {
        for _ in 0..n {
            game.play_tick(ctx, 1.0 / 60.0, &mut (), true, false);
        }
    }

    fn start_grounded() -> (Game, egui::Context) {
        let mut game = Game::new(None);
        game.start_play_joined();
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr, "no player")
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 90);
        (game, ctx)
    }

    #[test]
    fn floor_material_client_local_material_override_does_not_leak_to_server() {
        let (mut game, ctx) = start_grounded();
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local hum = game.Players:GetPlayers()[1].Character:FindFirstChildOfClass("Humanoid")
                assert(hum.FloorMaterial == Enum.Material.Plastic, "server initial: " .. hum.FloorMaterial.Name)
                _G.sfm_changes = 0
                hum:GetPropertyChangedSignal("FloorMaterial"):Connect(function()
                    _G.sfm_changes += 1
                end)
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local hum = game.Players.LocalPlayer.Character:FindFirstChildOfClass("Humanoid")
                assert(hum.FloorMaterial == Enum.Material.Plastic, "client initial: " .. hum.FloorMaterial.Name)
                _G.cfm_changes = 0
                hum:GetPropertyChangedSignal("FloorMaterial"):Connect(function()
                    _G.cfm_changes += 1
                end)
                -- The default spawn pad sits above the baseplate.
                workspace.SpawnLocation.Material = Enum.Material.Ice
            "#),
            None
        );
        tick(&mut game, &ctx, 10);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local hum = game.Players.LocalPlayer.Character:FindFirstChildOfClass("Humanoid")
                assert(hum.FloorMaterial == Enum.Material.Ice, "client expected Ice, got " .. hum.FloorMaterial.Name)
                assert(_G.cfm_changes >= 1, "client FloorMaterial signal did not fire")
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local hum = game.Players:GetPlayers()[1].Character:FindFirstChildOfClass("Humanoid")
                assert(hum.FloorMaterial == Enum.Material.Plastic, "server leaked client material: " .. hum.FloorMaterial.Name)
                assert(_G.sfm_changes == 0, "server FloorMaterial signal fired spuriously: " .. tostring(_G.sfm_changes))
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Client, "workspace.SpawnLocation.Material = Enum.Material.Plastic"),
            None
        );
        tick(&mut game, &ctx, 10);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local hum = game.Players.LocalPlayer.Character:FindFirstChildOfClass("Humanoid")
                assert(hum.FloorMaterial == Enum.Material.Plastic, "client expected Plastic after restore, got " .. hum.FloorMaterial.Name)
            "#),
            None
        );
    }

    #[test]
    fn floor_material_client_only_floor_samples_independently_on_server() {
        if !studio_path() || rustudio_physics::physics::client_link::off() {
            return;
        }
        let (mut game, ctx) = start_grounded();

        // 1. Client-only Neon floor over open void: client sees Neon, server sees Air.
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local p = Instance.new("Part")
                p.Name = "ClientVoidPad"
                p.Anchored = true
                p.CanCollide = true
                p.Material = Enum.Material.Neon
                p.Size = Vector3.new(32, 2, 32)
                p.CFrame = CFrame.new(500, 40, 0)
                p.Parent = workspace
                local ch = game.Players.LocalPlayer.Character
                ch.HumanoidRootPart.CFrame = CFrame.new(500, 45, 0)
            "#),
            None
        );
        tick(&mut game, &ctx, 80);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local hum = game.Players.LocalPlayer.Character:FindFirstChildOfClass("Humanoid")
                assert(hum.FloorMaterial == Enum.Material.Neon, "client void pad expected Neon, got " .. hum.FloorMaterial.Name)
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local hum = game.Players:GetPlayers()[1].Character:FindFirstChildOfClass("Humanoid")
                assert(hum.FloorMaterial == Enum.Material.Air, "server over void expected Air, got " .. hum.FloorMaterial.Name)
            "#),
            None
        );

        // 2. Client-only Neon pad 0.4 studs above a Server Wood floor:
        // client stands on Neon; server's independent floor ray hits Wood.
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local sf = Instance.new("Part")
                sf.Name = "ServerWoodFloor"
                sf.Anchored = true
                sf.CanCollide = true
                sf.Material = Enum.Material.Wood
                sf.Size = Vector3.new(32, 2, 32)
                sf.CFrame = CFrame.new(600, 40, 0)
                sf.Parent = workspace
            "#),
            None
        );
        tick(&mut game, &ctx, 5);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local cf = Instance.new("Part")
                cf.Name = "ClientNeonOverlay"
                cf.Anchored = true
                cf.CanCollide = true
                cf.Material = Enum.Material.Neon
                cf.Size = Vector3.new(32, 0.4, 32)
                cf.CFrame = CFrame.new(600, 41.2, 0)
                cf.Parent = workspace
                local ch = game.Players.LocalPlayer.Character
                ch.HumanoidRootPart.CFrame = CFrame.new(600, 46, 0)
            "#),
            None
        );
        tick(&mut game, &ctx, 80);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local hum = game.Players.LocalPlayer.Character:FindFirstChildOfClass("Humanoid")
                assert(hum.FloorMaterial == Enum.Material.Neon, "client overlay expected Neon, got " .. hum.FloorMaterial.Name)
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local hum = game.Players:GetPlayers()[1].Character:FindFirstChildOfClass("Humanoid")
                assert(hum.FloorMaterial == Enum.Material.Wood, "server under overlay expected Wood, got " .. hum.FloorMaterial.Name)
            "#),
            None
        );
    }

    #[test]
    fn floor_material_client_nocollide_upper_floor_preserves_server_sampling() {
        if !studio_path() || rustudio_physics::physics::client_link::off() {
            return;
        }
        let (mut game, ctx) = start_grounded();
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local bottom = Instance.new("Part")
                bottom.Name = "StackBottomWood"
                bottom.Anchored = true
                bottom.CanCollide = true
                bottom.Material = Enum.Material.Wood
                bottom.Size = Vector3.new(32, 2, 32)
                bottom.CFrame = CFrame.new(700, 40, 0)
                bottom.Parent = workspace

                local top = Instance.new("Part")
                top.Name = "StackTopMetal"
                top.Anchored = true
                top.CanCollide = true
                top.Material = Enum.Material.Metal
                top.Size = Vector3.new(32, 0.4, 32)
                top.CFrame = CFrame.new(700, 41.4, 0)
                top.Parent = workspace
            "#),
            None
        );
        tick(&mut game, &ctx, 5);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                workspace.StackTopMetal.CanCollide = false
                local ch = game.Players.LocalPlayer.Character
                ch.HumanoidRootPart.CFrame = CFrame.new(700, 46, 0)
            "#),
            None
        );
        tick(&mut game, &ctx, 90);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local hum = game.Players.LocalPlayer.Character:FindFirstChildOfClass("Humanoid")
                assert(hum.FloorMaterial == Enum.Material.Wood, "client expected Wood, got " .. hum.FloorMaterial.Name)
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local hum = game.Players:GetPlayers()[1].Character:FindFirstChildOfClass("Humanoid")
                assert(hum.FloorMaterial == Enum.Material.Metal, "server expected Metal, got " .. hum.FloorMaterial.Name)
            "#),
            None
        );
    }

    #[test]
    fn floor_material_multi_client_isolates_local_overrides_and_signals() {
        let mut game = Game::new(None);
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_multi_joined(2);
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 40);
        // Place Player1 onto Baseplate so each peer's local Baseplate.Material is underfoot.
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local p1 = game:GetService("Players"):FindFirstChild("Player1")
                assert(p1 and p1.Character, "missing Player1 character")
                p1.Character.HumanoidRootPart.CFrame = CFrame.new(25, 4, 0)
            "#),
            None
        );
        tick(&mut game, &ctx, 40);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local hum = game.Players.Player1.Character:FindFirstChildOfClass("Humanoid")
                assert(hum.FloorMaterial == Enum.Material.Plastic, "server initial: " .. hum.FloorMaterial.Name)
                _G.sfm_changes = 0
                hum:GetPropertyChangedSignal("FloorMaterial"):Connect(function()
                    _G.sfm_changes += 1
                end)
            "#),
            None
        );
        assert_eq!(
            game.run_luau_client(0, r#"
                local hum = game.Players.Player1.Character:FindFirstChildOfClass("Humanoid")
                assert(hum.FloorMaterial == Enum.Material.Plastic, "c1 initial: " .. hum.FloorMaterial.Name)
                _G.c1_changes = 0
                hum:GetPropertyChangedSignal("FloorMaterial"):Connect(function()
                    _G.c1_changes += 1
                end)
                workspace.Baseplate.Material = Enum.Material.Ice
            "#),
            None
        );
        assert_eq!(
            game.run_luau_client(1, r#"
                local hum = game.Players.Player1.Character:FindFirstChildOfClass("Humanoid")
                assert(hum.FloorMaterial == Enum.Material.Plastic, "c2 initial: " .. hum.FloorMaterial.Name)
                _G.c2_changes = 0
                hum:GetPropertyChangedSignal("FloorMaterial"):Connect(function()
                    _G.c2_changes += 1
                end)
                workspace.Baseplate.Material = Enum.Material.Cobblestone
            "#),
            None
        );
        tick(&mut game, &ctx, 15);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local hum = game.Players.Player1.Character:FindFirstChildOfClass("Humanoid")
                assert(hum.FloorMaterial == Enum.Material.Plastic, "server leaked: " .. hum.FloorMaterial.Name)
                assert(_G.sfm_changes == 0, "server FloorMaterial fired spuriously: " .. tostring(_G.sfm_changes))
            "#),
            None
        );
        assert_eq!(
            game.run_luau_client(0, r#"
                local hum = game.Players.Player1.Character:FindFirstChildOfClass("Humanoid")
                assert(hum.FloorMaterial == Enum.Material.Ice, "c1 expected Ice, got " .. hum.FloorMaterial.Name)
                assert(_G.c1_changes >= 1, "c1 FloorMaterial signal did not fire")
            "#),
            None
        );
        assert_eq!(
            game.run_luau_client(1, r#"
                local hum = game.Players.Player1.Character:FindFirstChildOfClass("Humanoid")
                assert(hum.FloorMaterial == Enum.Material.Cobblestone, "c2 expected Cobblestone, got " .. hum.FloorMaterial.Name)
                assert(_G.c2_changes >= 1, "c2 FloorMaterial signal did not fire")
            "#),
            None
        );
    }

    #[test]
    fn hum_pre_remote_owned_ignores_client_pose_while_welded_grounded_or_server_anchored() {
        use super::*;
        use rustudio_engine::runtime::{PeerCharMode, PeerCharPose, RunMode};

        let mut game = Game::new(None);
        game.default_player_scripts = false;
        game.start_play_solo_hosted(RunMode::Play, &mut (), false, None);
        let slot = game.add_play_slot(&mut (), true).expect("add proxy slot");
        game.swap_client(slot);

        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 20);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local p = game.Players:GetPlayers()[1]
                assert(p, "no player")
                if not p.Character then p:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 5);
        game.swap_client(slot);

        let (humanoid, model, root) = {
            let s = game.play.as_ref().unwrap();
            let ch = s.character.as_ref().expect("character");
            (ch.humanoid, ch.model, ch.rig.root)
        };
        let anchor_xf = Xform { pos: Vec3::new(0.0, 50.0, 0.0), rot: Mat3::IDENTITY };
        assert_eq!(
            game.run_luau(
                Side::Server,
                r#"
                    local p = game.Players:GetPlayers()[1]
                    local hrp = p.Character.HumanoidRootPart
                    local anchor = Instance.new("Part")
                    anchor.Name = "ReplicatedAnchor"
                    anchor.Anchored = true
                    anchor.Size = Vector3.new(2, 2, 2)
                    anchor.CFrame = CFrame.new(0, 50, 0)
                    anchor.Parent = workspace
                    hrp.CFrame = anchor.CFrame
                    local weld = Instance.new("Weld")
                    weld.Name = "AnchorWeld"
                    weld.Part0 = anchor
                    weld.Part1 = hrp
                    weld.Parent = anchor
                "#,
            ),
            None
        );
        game.server_front();
        let ws = game.doc.workspace().unwrap();
        let anchor_part = game.doc.find_named(ws, "ReplicatedAnchor").expect("ReplicatedAnchor");
        let weld = game.doc.find_named(anchor_part, "AnchorWeld").expect("AnchorWeld");

        // Mark anchor + weld as replicated so `server_only_joined_anchor` is false
        // and the character stays in `hum_pre_remote_owned`.
        let epoch = {
            let s = game.play.as_mut().unwrap();
            s.map.s2c.entry(model).or_insert_with(Ref::new);
            s.map.s2c.entry(root).or_insert_with(Ref::new);
            s.map.s2c.insert(anchor_part, Ref::new());
            s.map.s2c.insert(weld, Ref::new());
            let peer = s.client.as_mut().unwrap().world.as_mut().unwrap().play_peer.as_deref_mut().unwrap();
            peer.char_owner.mode = PeerCharMode::ClientOwned;
            peer.char_owner.character = Some(model);
            peer.char_owner.root = Some(root);
            peer.char_owner.epoch = 5;
            peer.char_owner.last_applied_root = Some(anchor_xf);
            peer.char_owner.epoch
        };

        assert!(
            rustudio_engine::runtime::domains::world::part::with_graph(&game.doc, |g| g.grounded(&game.doc, root)),
            "welded root must be grounded in part graph"
        );
        // First hum_pre_remote_owned latches welded server_anchored and bumps epoch with a snap grant.
        let _ = game.hum_pre_remote_owned(1.0 / 60.0, humanoid, model, root);
        let cur_epoch = {
            let s = game.play.as_mut().unwrap();
            assert!(s.character.as_ref().unwrap().server_anchored, "welded grounding must set server_anchored");
            let peer = s.client.as_mut().unwrap().world.as_mut().unwrap().play_peer.as_deref_mut().unwrap();
            assert!(peer.char_owner.epoch >= epoch);
            let cur_epoch = peer.char_owner.epoch;
            // Inject an incoming client pose at the current epoch trying to move far away.
            peer.char_owner.latest_pose = Some(PeerCharPose {
                model,
                epoch: cur_epoch,
                root_pose: Xform { pos: Vec3::new(999.0, 5.0, 0.0), rot: Mat3::IDENTITY },
                lin_vel: Vec3::new(50.0, 0.0, 0.0),
                ang_vel: Vec3::ZERO,
                state: State::Running,
                state_changes: Vec::new(),
                running_speed: None,
                move_event: None,
                limb_poses: Vec::new(),
                died: false,
                sub_positions: Vec::new(),
            });
            cur_epoch
        };
        let _ = game.hum_pre_remote_owned(1.0 / 60.0, humanoid, model, root);
        {
            let s = game.play.as_ref().unwrap();
            let ch = s.character.as_ref().unwrap();
            assert!(
                ch.last_root.is_some_and(|xf| (xf.pos - anchor_xf.pos).length() < 1e-2),
                "incoming client pose must be ignored while welded server_anchored holds: {:?}",
                ch.last_root
            );
            let peer = s.client.as_ref().unwrap().world.as_ref().unwrap().play_peer.as_deref().unwrap();
            assert_eq!(peer.char_owner.epoch, cur_epoch);
            assert!(peer.char_owner.latest_pose.is_none(), "stale client pose must be discarded while anchored");
        }
        game.stop_play(&mut ());
    }

    /// In-process Play (mobile/WASM/fixed-step/ServerAuthority) must not freeze
    /// a living ragdoll on Frame 2 when `ensure_hum_body` runs: loose limbs
    /// stay out of `physics.skip` and keep falling under gravity.
    #[test]
    fn in_process_living_ragdoll_stays_loose_past_frame_two() {
        use rbx_dom_weak::types::{CFrame, Enum, Matrix3, Variant, Vector3};
        use rbx_dom_weak::InstanceBuilder;
        use rustudio_engine::runtime::{RunMode, Side};
        let mut game = Game::new(None);
        game.fixed_dt = Some(1.0 / 60.0);
        game.default_player_scripts = false;
        let ws = game.doc.workspace().unwrap();
        game.doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Floor")
                .with_property("Anchored", Variant::Bool(true))
                .with_property("Size", Variant::Vector3(Vector3::new(100.0, 2.0, 100.0)))
                .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(0.0, -1.0, 0.0), Matrix3::identity()))),
        );
        let sp = game.doc.find_child(game.doc.dom.root_ref(), "StarterPlayer").unwrap();
        game.doc.dom.get_by_ref_mut(sp).unwrap().properties.insert(
            rbx_dom_weak::ustr("GameSettingsAvatar"),
            Variant::Enum(Enum::from_u32(0)), // R6
        );
        game.start_play(RunMode::Play, &mut (), false, None);
        let ctx = egui::Context::default();
        for _ in 0..30 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), false, false);
        }
        let ragdoll = r#"
            local p = game:GetService("Players"):GetPlayers()[1]
            local c = p.Character
            local h = c:FindFirstChildOfClass("Humanoid")
            local root = c.HumanoidRootPart
            root.CFrame = CFrame.new(0, 20, 0)
            h.RequiresNeck = false
            h.EvaluateStateMachine = false
            for _, v in c:GetDescendants() do
                if v:IsA("Motor6D") and v.Name ~= "RootJoint" then
                    v.Enabled = false
                end
            end
        "#;
        assert_eq!(game.run_luau(Side::Server, ragdoll), None);
        for _ in 0..30 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), false, false);
        }
        let check = r#"
            local c = game:GetService("Players"):GetPlayers()[1].Character
            assert(c.Torso.Position.Y < 18.0, "living ragdoll froze in air: Y=" .. tostring(c.Torso.Position.Y))
            assert(c["Left Arm"].Position.Y < 18.0, "loose limb froze in air: Y=" .. tostring(c["Left Arm"].Position.Y))
        "#;
        assert_eq!(game.run_luau(Side::Server, check), None);
        game.stop_play(&mut ());
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod shift_lock_script_tests {
    use crate::game::Game;
    use rustudio_engine::runtime::Side;

    /// A script that turns the character each RenderStepped (a shift lock,
    /// here facing a camera that yaws 1.5 rad/s) by writing its root's
    /// CFrame where it is. It walks as fast as without, at a display
    /// rate whose frames end between two solves too (100 and 144 Hz: it
    /// walked 13.33 and 11.20 studs/s), and faces the camera.
    #[test]
    fn a_shift_lock_script_does_not_slow_the_walk() {
        for fps in [60.0f32, 100.0, 144.0] {
            let mut game = Game::new(None);
            game.fixed_dt = Some(1.0 / fps);
            game.start_play_joined();
            assert!(game.is_playing());
            let ctx = egui::Context::default();
            let tick = |game: &mut Game, seconds: f32| {
                for _ in 0..(fps * seconds) as usize {
                    game.play_tick(&ctx, 1.0 / fps, &mut (), true, false);
                }
            };
            let root = |game: &mut Game| {
                let read = r#"local ch = game.Players.LocalPlayer.Character
                    local at, look = ch.HumanoidRootPart.CFrame, ch:GetAttribute("Look")
                    error(`RES[{at.Z},{at.LookVector:Dot(look)}]`, 0)"#;
                let err = game.run_luau(Side::Client, read).unwrap_or_default();
                let res = err.split("RES[").nth(1).and_then(|s| s.split(']').next()).unwrap_or_else(|| panic!("{err}"));
                let (z, facing) = res.split_once(',').unwrap();
                (z.parse::<f32>().unwrap(), facing.parse::<f32>().unwrap())
            };
            tick(&mut game, 1.0);
            assert_eq!(game.run_luau(Side::Client, SCRIPT), None);
            tick(&mut game, 0.5);
            let (z0, _) = root(&mut game);
            tick(&mut game, 1.0);
            let (z1, facing) = root(&mut game);
            assert!((z0 - z1 - 16.0).abs() < 0.3, "{fps} fps: {} studs/s at WalkSpeed 16", z0 - z1);
            assert!(facing > 0.999, "{fps} fps: faces {facing} of the camera's way");
        }
    }

    const SCRIPT: &str = r#"
        local run = game:GetService("RunService")
        local ch = game.Players.LocalPlayer.Character
        local hum, hrp = ch:FindFirstChildOfClass("Humanoid"), ch.HumanoidRootPart
        run.PreAnimation:Connect(function() hum:Move(Vector3.new(0, 0, -1)) end)
        hum.AutoRotate = false
        local yaw = 0
        run.RenderStepped:Connect(function(dt)
            yaw += 1.5 * dt
            local look = Vector3.new(math.cos(yaw), 0, math.sin(yaw))
            ch:SetAttribute("Look", look)
            hrp.CFrame = CFrame.new(hrp.Position, hrp.Position + look)
        end)
    "#;
}
