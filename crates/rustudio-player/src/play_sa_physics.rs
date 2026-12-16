//! Fixed stepping for a delayed Server Authority client. Normal prediction and
//! forward replay run the same steps on the client DataModel. Only predicted
//! assemblies are dynamic. Other parts are colliders, and neither the server
//! nor ClientSim (local-only parts) is advanced by a correction.

use super::*;
use rustc_hash::{FxHashMap, FxHashSet};
use rustudio_engine::input_stream::InputFrame;
use rustudio_engine::prediction;
use rustudio_engine::runtime::domains::world::controls::Val;
use rustudio_physics::humanoid::{FrameIn, Humanoid};
use rustudio_physics::physics::{
    live, UnpredictedColliderDelta, UnpredictedColliderState,
};
use rustudio_render::scene::{vec3_of, xform_of};

const STEP: f32 = 1.0 / mech::SIM_HZ as f32;

struct CharacterSim {
    h: Ref,
    root: Ref,
    rig: Rig,
    parts: Vec<Ref>,
    own: HashSet<Ref>,
    verified: Option<u64>,
    posed_on: Option<rapier3d::prelude::RigidBodyHandle>,
    pose_local: FxHashMap<Ref, Xform>,
    dynamic: hum_glue::HumDyn,
    ladder: Option<Vec3>,
    ladder_wait: u8,
    disabled: HashSet<String>,
    last_root: Option<Xform>,
    shape: rustudio_physics::physics::HumShape,
}

#[derive(Clone)]
pub(super) struct ControllerState {
    pub hum: Humanoid,
    pub had_floor: bool,
}

struct ReplayColliderRestore {
    saved_current: FxHashMap<Ref, UnpredictedColliderState>,
    post_replicate: Vec<UnpredictedColliderDelta>,
}

pub(super) struct ClientPhysics {
    physics: Physics,
    characters: FxHashMap<Ref, CharacterSim>,
    roots: FxHashSet<Ref>,
    rig_cursor: u64,
    synced_revision: u64,
    /// Ring buffer of dirty unpredicted collider pose/velocity deltas per live
    /// simulation frame. Empty `Vec` entries when nothing moved (zero alloc).
    collider_history: std::collections::VecDeque<(u64, Vec<UnpredictedColliderDelta>)>,
    /// Active rollback replay state (saved post-replicate poses and deltas).
    replay_restore: Option<ReplayColliderRestore>,
}

impl ClientPhysics {
    /// Called between animation and BindToSimulation, including during replay.
    pub(super) fn begin(
        slot: &mut Option<Box<Self>>,
        w: &mut World,
        input: Option<&InputFrame>,
        live_server: Option<(&Physics, &RepMap)>,
    ) {
        let Some(ws) = w.d().workspace() else { return };
        let mut roots = FxHashSet::default();
        let mut characters = FxHashMap::default();
        let d = w.d();
        for r in prediction::predicted_instances(w) {
            if !d.is_ancestor(ws, r) {
                continue;
            }
            if d.class_of(r).as_deref() == Some("Humanoid") {
                let Some(model) = d.dom.get_by_ref(r).map(|i| i.parent()) else {
                    continue;
                };
                let Some(root) = d.find_named(model, "HumanoidRootPart") else {
                    continue;
                };
                if !w.predicted.off.contains(&root) {
                    characters.insert(model, (r, root));
                }
            } else if d.class_of(r).is_some_and(|c| doc::is_a(&c, "BasePart")) {
                roots.insert(r);
            }
        }
        if roots.is_empty() && characters.is_empty() {
            *slot = None;
            return;
        }
        let initial_motion = |r: Ref| {
            let (server, map) = live_server?;
            server.part_motion(*map.c2s.get(&r)?)
        };
        let this = slot.get_or_insert_with(|| {
            let groups = w.groups.clone();
            let mut physics = Physics::new_prediction(w.dm(), ws, groups, roots.clone());
            physics.set_fixed_step(true);
            Box::new(Self {
                physics,
                characters: Default::default(),
                roots: Default::default(),
                rig_cursor: w.d().journal_end(),
                synced_revision: 0,
                collider_history: std::collections::VecDeque::new(),
                replay_restore: None,
            })
        });
        let p = &mut this.physics;
        p.sync_gravity(w.d());
        if this.roots != roots {
            p.set_step_filter(w.d(), Some(roots.clone()));
        }
        this.characters.retain(|model, c| {
            let keep = characters.get(model) == Some(&(c.h, c.root));
            if !keep {
                p.remove_humanoid(*model);
            }
            keep
        });
        // A moving part or Motor6D.Transform doesn't change body geometry.
        // Attachment edits, resizing, reparenting and a dropped journal do.
        // Check the journal once for the whole batch of predicted characters.
        let doc = w.d();
        let changed = doc.marks_since(this.rig_cursor).is_none_or(|marks| {
            marks.iter().any(|m| match *m {
                doc::Mark::Tree(_) => true,
                doc::Mark::Prop(r, key) => match key.as_str() {
                    "CFrame" | "Position" | "Orientation" | "Rotation" => {
                        doc.class_of(r).is_some_and(|cl| doc::is_a(&cl, "Attachment"))
                    }
                    "Transform"
                    | "Velocity"
                    | "RotVelocity"
                    | "AssemblyLinearVelocity"
                    | "AssemblyAngularVelocity"
                    | "LocalTransparencyModifier"
                    | "Transparency" => false,
                    "Name" | "C0" | "C1" | "Part0" | "Part1" | "Attachment0" | "Attachment1" | "HipHeight"
                    | "RigType" | "Scale" => true,
                    "Enabled" => doc.class_of(r).is_some_and(|cl| {
                        matches!(cl.as_str(), "Motor6D" | "Weld" | "ManualWeld" | "AnimationConstraint")
                    }),
                    _ => p.skip.contains(&r),
                },
            })
        });
        this.rig_cursor = doc.journal_end();
        let mut skip = FxHashSet::default();
        for (&model, &(h, root)) in &characters {
            let c = this.characters.entry(model).or_insert_with(|| {
                let mut dynamic = hum_glue::HumDyn::default();
                if let Some(ctl) =
                    live_server.and_then(|(server, map)| server.hums.by_model.get(map.c2s.get(&model)?)?.ctl.as_ref())
                {
                    dynamic.hum = ctl.hum.clone();
                    dynamic.had_floor = ctl.step.floor.is_some();
                } else if let Some(state) = w.humanoid_states.get(&h).and_then(|name| State::from_name(name)) {
                    dynamic.hum.state = state;
                }
                CharacterSim {
                    h,
                    root,
                    dynamic,
                    rig: Rig::read(doc, model),
                    parts: Vec::new(),
                    own: HashSet::new(),
                    verified: None,
                    posed_on: None,
                    pose_local: FxHashMap::default(),
                    ladder: None,
                    ladder_wait: 0,
                    disabled: HashSet::new(),
                    last_root: None,
                    shape: hum_shape(doc, model, 0.0),
                }
            });
            if changed || c.parts.is_empty() {
                if !c.parts.is_empty() {
                    c.rig = Rig::read(doc, model);
                    c.shape = hum_shape(doc, model, 0.0);
                }
                c.verified = None;
                c.posed_on = None;
                c.parts.clear();
                c.parts.extend(
                    doc.dom
                        .descendants_of(model)
                        .filter(|i| doc::is_a(&i.class, "BasePart"))
                        .map(|i| i.referent()),
                );
                c.own.clear();
                c.own.extend(c.parts.iter().copied());
            }
            skip.extend(c.parts.iter().copied());
        }
        if p.skip != skip {
            let changed: Vec<_> = p.skip.symmetric_difference(&skip).copied().collect();
            p.skip = skip;
            p.refresh(changed);
        }
        p.sync(w.dm());
        // Keep the current collider sample for all ticks of a replay.
        if let Some((server, map)) = live_server {
            p.refresh_server_surfaces(server, &map.c2s);
        } else if !w.predicted.is_resimulating {
            p.refresh_guest_surfaces(w.d().id, &w.velocities);
        }
        for &r in roots.difference(&this.roots) {
            if p.skip.contains(&r) {
                continue;
            }
            if let Some((v, spin)) = initial_motion(r) {
                p.set_velocity(r, v);
                p.set_angular_velocity(r, spin);
            } else if let Some(&v) = w.velocities.get(&r) {
                p.set_velocity(r, v);
            }
        }
        this.synced_revision = w.d().revision;
        this.roots = roots;
        for (&model, c) in &mut this.characters {
            // Mesh resolution can change collision geometry between frames
            // without a mark. Keep checking until every shape is final.
            let sig = p.humanoid_sig_of(model);
            if sig.is_none() || c.verified != sig {
                let body: Vec<_> = c.parts.iter().filter_map(|&r| Some((r, xform_of(w.d(), r)?))).collect();
                if p.has_humanoid(model) {
                    p.refresh_humanoid(w.d(), model, c.root, &body);
                } else {
                    p.add_humanoid(w.d(), model, c.root, &body);
                    let (v, spin) = initial_motion(c.root)
                        .map(|(v, spin)| (Some(v), Some(spin)))
                        .unwrap_or((w.velocities.get(&c.root).copied(), None));
                    p.set_humanoid_velocity(model, v, spin);
                }
                c.verified = Physics::humanoid_parts_settled(w.d(), &c.parts)
                    .then(|| p.humanoid_sig_of(model))
                    .flatten();
            }
            c.pre(p, model, w, input);
        }
    }

    /// Studio 0.750 AuroraService::resimulate advances the
    /// world in batches of four ticks via stepPhysics.
    pub(super) fn finish(slot: &mut Option<Box<Self>>, rt: &Runtime, w: &mut World, frame: u64) {
        if let Some(this) = slot {
            let p = &mut this.physics;
            let written = this.synced_revision != w.d().revision;
            if written {
                p.sync(w.dm());
            }
            for (&model, c) in &mut this.characters {
                if written {
                    c.sync_root(p, w.d(), model);
                }
                c.pose(p, w.d(), model);
            }
            w.velocity_requests.retain(|&(r, v)| {
                if p.part_motion(r).is_none() {
                    return true;
                }
                p.set_velocity(r, v);
                false
            });
            // Record dirty unpredicted collider poses/velocities for this live
            // frame before stepping (empty Vec when nothing moved).
            if !w.predicted.is_resimulating {
                let deltas = p.take_unpredicted_changes();
                if let Some(last) = this.collider_history.back_mut().filter(|(f, _)| *f == frame) {
                    last.1.extend(deltas);
                } else {
                    this.collider_history.push_back((frame, deltas));
                    while this.collider_history.len() > mech::SA_HISTORY_FRAMES {
                        this.collider_history.pop_front();
                    }
                }
            }
            // Contacts and transitions affect the solver. Only live Play
            // dispatches Touched, death, seat, and frame events.
            p.step(w.dm(), STEP);
            for (&model, c) in &mut this.characters {
                if let Some(ctl) = p.humanoid_ctl(model) {
                    c.dynamic.hum = ctl.hum.clone();
                }
                c.last_root = p.humanoid_root_shown(model).map(|(xf, _, _)| xf);
            }
            this.write_poses(w.dm());
            this.physics.visit_motion(|r, v, _, _| {
                w.velocities.insert(r, v);
            });
        }
        let mut snap = prediction::capture_snapshot(w, frame);
        if let Some(this) = slot {
            for (&r, inst) in &mut snap.instances {
                if let (Some(state), Some((v, spin))) = (&mut inst.physics, this.physics.part_motion(r)) {
                    state.lin_vel = v;
                    state.ang_vel = spin;
                }
            }
        }
        rustudio_engine::runtime::domains::anim::anim_tracks::capture_clocks(&rt.lua, &mut snap);
        w.predicted.push_snapshot(snap);
    }

    pub(super) fn write_poses(&self, doc: &mut Document) {
        for c in self.characters.values() {
            if let Some(xf) = c.last_root {
                rig::write_pose(doc, &c.rig.solve(xf, &c.dynamic.transforms), None);
            }
        }
    }

    pub(super) fn overlay_motion(
        &self,
        velocities: &mut FxHashMap<Ref, Vec3>,
        states: &mut HashMap<Ref, &'static str>,
    ) -> Vec<(Ref, (Vec3, Vec3))> {
        for c in self.characters.values() {
            states.insert(c.h, c.dynamic.hum.state.enum_name());
        }
        let mut spins = Vec::new();
        self.physics.visit_motion(|r, v, spin, com| {
            velocities.insert(r, v);
            spins.push((r, (spin, com)));
        });
        spins
    }

    /// Reset velocities as well as transforms, even for parts whose only
    /// divergence was in a different instance's predicted properties.
    pub(super) fn rewind(&mut self, w: &mut World, auth: &fixed_sim_loop::ServerAuthFrame, will_replay: bool) {
        let p = &mut self.physics;
        p.sync(w.dm());
        let post_replicate = if will_replay {
            p.take_unpredicted_changes()
        } else {
            Vec::new()
        };
        p.reset_rollback_solver_state();
        for (&r, state) in &auth.instances {
            let Some(part) = &state.physics else { continue };
            let xf = Xform {
                pos: part.pos,
                rot: part.rot,
            };
            if let Some(&model) = p.hums.of_part.get(&r) {
                // SetPredictionMode(Head, On) includes the limb AND the
                // assembly root. A limb CFrame is never the body's origin.
                let Some(c) = self.characters.get_mut(&model).filter(|c| c.root == r) else {
                    continue;
                };
                p.teleport_humanoid(model, &xf);
                p.set_humanoid_velocity(model, Some(part.lin_vel), Some(part.ang_vel));
                c.last_root = Some(xf);
            } else {
                p.restore_part_state(r, &xf, part.lin_vel, part.ang_vel);
            }
            w.velocities.insert(r, part.lin_vel);
        }
        for c in self.characters.values_mut() {
            if let Some(ctl) = auth.controllers.get(&c.h) {
                c.dynamic.hum = ctl.hum.clone();
                c.dynamic.had_floor = ctl.had_floor;
                c.ladder_wait = 0;
            }
        }
        let spins = self.overlay_motion(&mut w.velocities, &mut w.humanoid_states);
        live::overlay_spins(w.d().id, spins);
        self.write_poses(w.dm());
        if will_replay {
            self.replay_restore = Some(ReplayColliderRestore {
                saved_current: FxHashMap::default(),
                post_replicate,
            });
        }
    }

    /// Rewind any unpredicted colliders that moved during `start_frame..` back
    /// to their state just before `start_frame`, saving their current
    /// post-replicate poses for restoration after replay completes.
    pub(super) fn begin_replay(&mut self, start_frame: u64) {
        let mut restore = self.replay_restore.take().unwrap_or(ReplayColliderRestore {
            saved_current: FxHashMap::default(),
            post_replicate: Vec::new(),
        });
        let mut rewind_target: FxHashMap<Ref, UnpredictedColliderState> = FxHashMap::default();
        for d in &restore.post_replicate {
            restore.saved_current.entry(d.part).or_insert(d.after);
            rewind_target.insert(d.part, d.before);
        }
        for (f, deltas) in self.collider_history.iter().rev() {
            if *f < start_frame {
                break;
            }
            for d in deltas.iter().rev() {
                if !restore.saved_current.contains_key(&d.part) {
                    if let Some(cur) = self.physics.unpredicted_collider_state(d.part) {
                        restore.saved_current.insert(d.part, cur);
                    }
                }
                rewind_target.insert(d.part, d.before);
            }
        }
        for (part, state) in rewind_target {
            self.physics.apply_unpredicted_collider_state(part, state);
        }
        self.replay_restore = Some(restore);
    }

    /// Advance unpredicted colliders to their recorded historical state for `frame`.
    pub(super) fn apply_replay_frame(&mut self, frame: u64) {
        let Some(pos) = self.collider_history.iter().position(|(f, _)| *f == frame) else {
            return;
        };
        let deltas = self.collider_history[pos].1.clone();
        for d in deltas {
            self.physics.apply_unpredicted_collider_state(d.part, d.after);
        }
    }

    /// Restore all temporarily rewound unpredicted colliders back to their
    /// current post-replicate state and re-seed pending live changes.
    pub(super) fn end_replay(&mut self) {
        let Some(restore) = self.replay_restore.take() else {
            return;
        };
        for (part, state) in restore.saved_current {
            self.physics.apply_unpredicted_collider_state(part, state);
        }
        self.physics.clear_unpredicted_changes();
        self.physics.seed_unpredicted_before(&restore.post_replicate);
    }

    pub(super) fn prune_history(&mut self, confirmed_frame: u64) {
        while self.collider_history.front().is_some_and(|(f, _)| *f < confirmed_frame) {
            self.collider_history.pop_front();
        }
    }
}

impl CharacterSim {
    fn sync_root(&mut self, p: &mut Physics, doc: &Document, model: Ref) {
        if let Some(xf) = xform_of(doc, self.root) {
            if self.last_root != Some(xf) {
                p.teleport_humanoid(model, &xf);
                self.last_root = Some(xf);
            }
            let anchored = matches!(doc.prop(self.root, "Anchored"), Some(Variant::Bool(true)));
            p.anchor_humanoid(model, anchored.then_some(xf));
        }
    }

    fn pre(&mut self, p: &mut Physics, model: Ref, w: &mut World, input: Option<&InputFrame>) {
        let h = self.h;
        let mut jump = false;
        let mut forced = None;
        w.requests.jumps.retain(|&r| {
            jump |= r == h;
            r != h
        });
        w.requests.change_state.retain(|(r, state)| {
            if *r == h {
                forced = Some(state.clone());
            }
            *r != h
        });
        w.requests.state_enabled.retain(|(r, state, on)| {
            if *r != h {
                return true;
            }
            if *on {
                self.disabled.remove(state);
            } else {
                self.disabled.insert(state.clone());
            }
            false
        });
        let doc = w.d();
        self.sync_root(p, doc, model);
        let Some((xf, root_v, root_w)) = p.humanoid_root(model) else {
            return;
        };
        let number = |name, default| f32_of(doc.prop(h, name)).unwrap_or(default);
        let enabled = |name| !matches!(doc.prop(h, name), Some(Variant::Bool(false)));
        let yes = |name| matches!(doc.prop(h, name), Some(Variant::Bool(true)));
        let mut dir = vec3_of(doc.prop(h, "MoveDirection")).unwrap_or_default();
        // PlayerModule can run solely on the server. Its character-owned
        // ControlState is also the input for this client's prediction.
        for (cs, fields) in input.into_iter().flat_map(|i| &i.control) {
            if !doc.is_ancestor(model, *cs) {
                continue;
            }
            for (name, value) in fields {
                match (name.as_str(), value) {
                    ("Move", Val::V3(v)) if dir == Vec3::ZERO => dir = *v,
                    ("Jump", Val::Bool(pressed)) => jump |= *pressed,
                    _ => {}
                }
            }
        }
        if !dir.is_finite() {
            dir = Vec3::ZERO;
        }
        dir = dir.clamp_length_max(1.);
        let jump_velocity = if yes("UseJumpPower") {
            number("JumpPower", mech::JUMP_POWER)
        } else {
            ((2.0 * p.gravity * number("JumpHeight", mech::JUMP_HEIGHT))
                .max(0.)
                .sqrt()
                / mech::JUMP_TAKEOFF_FACTOR)
                .clamp(0., mech::JUMP_SPEED_MAX)
        };
        let anchored = matches!(doc.prop(self.root, "Anchored"), Some(Variant::Bool(true)));
        let inp = FrameIn {
            dt: STEP,
            move_dir: dir,
            move_mag: dir.length(),
            walk_speed: number("WalkSpeed", mech::WALK_SPEED),
            auto_rotate: enabled("AutoRotate"),
            camera_relative: None,
            jump,
            jump_velocity,
            sit: yes("Sit"),
            has_seat: matches!(doc.prop(h, "SeatPart"), Some(Variant::Ref(s)) if s.is_some()),
            platform_stand: yes("PlatformStand"),
            dead: number("Health", 100.) <= 0.,
            anchored,
            floor: None,
            full_hip: rig::root_height(doc, model),
            cos_max_slope: number("MaxSlopeAngle", mech::MAX_SLOPE_DEG).to_radians().cos(),
            ladder: false,
            in_water: false,
            submerged: false,
            scale: f32_of(doc.prop(model, "Scale")).unwrap_or(1.),
            root_rot: xf.rot,
            root_pos: xf.pos,
            root_v,
            root_w,
            torso_up: Some(xf.rot.y_axis),
            no_neck: false,
        };
        if enabled("EvaluateStateMachine") {
            if let Some((_, state)) = self.dynamic.drive(
                p,
                doc,
                model,
                self.root,
                self.shape,
                &self.own,
                &self.disabled,
                forced,
                enabled("RequiresNeck"),
                &mut self.ladder,
                &mut self.ladder_wait,
                inp,
            ) {
                self.dynamic.hum.state = state;
                self.ladder_wait = 0;
            }
        } else {
            p.set_humanoid_ctl(model, None);
            if let Some(st) = forced
                .filter(|n| !self.disabled.contains(n))
                .and_then(|n| State::from_name(&n))
            {
                self.dynamic.hum.state = st;
            }
        }
        w.humanoid_states.insert(h, self.dynamic.hum.state.enum_name());
    }

    fn pose(&mut self, p: &mut Physics, doc: &Document, model: Ref) {
        let transforms = &mut self.dynamic.transforms;
        let body = p.humanoid_body_handle(model);
        let needs_rest = body.is_none() || body != self.posed_on;
        let key = rustudio_core::ukey!("Transform");
        let transform = |r| match doc.dom.get_by_ref(r)?.properties.get(&key)? {
            Variant::CFrame(cf) => Some(Xform::from_cframe(cf)),
            _ => None,
        };
        if !needs_rest
            && self
                .rig
                .joints
                .iter()
                .all(|j| transform(j.motor).as_ref() == transforms.get(&j.motor))
        {
            return;
        }
        transforms.clear();
        for joint in &self.rig.joints {
            if let Some(xf) = transform(joint.motor) {
                transforms.insert(joint.motor, xf);
            }
        }
        let origin = Xform {
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        };
        self.rig.solve_into_map(origin, transforms, &mut self.pose_local);
        let rest: Option<FxHashMap<_, _>> =
            needs_rest.then(|| self.rig.solve(origin, &FxHashMap::default()).into_iter().collect());
        p.set_humanoid_pose_with(model, &self.pose_local, rest.as_ref());
        self.posed_on = body;
    }
}
