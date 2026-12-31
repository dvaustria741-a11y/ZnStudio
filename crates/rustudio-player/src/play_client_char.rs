//! Classic client-owned local character simulation on a networked/parallel
//! `Guest` (`LocalClientWorker`).
//!
//! Simulates the local player's `Humanoid` assembly directly inside
//! `PlaySession::client_sim`'s unified `Physics` world on the client thread
//! (reusing `HumDyn::drive`, `Rig`, and `HumShape`), eliminating server
//! round-trip latency for WASD movement, jumping, client movers, local floors,
//! and high-refresh (120–240 Hz) physics.
//!
//! Host overrides (spawn/respawn, explicit server `CFrame`/`PivotTo`,
//! `Anchored`, `SeatWeld`, `SetNetworkOwner(nil)`, `Death`) are fenced by
//! monotonic `epoch` grants (`CharacterGrant`). Server velocity/impulse writes
//! (`AssemblyLinearVelocity`, `ApplyImpulse`) travel via non-position-snapping
//! `ServerCharImpulse`. Replicated-part touches (`LavaPart`, etc.) are
//! forwarded via wire-ref-only `ClientTouchEdge` while client-only parts stay
//! strictly local.

use super::*;
use rustc_hash::{FxHashMap, FxHashSet};
use rustudio_physics::humanoid::FrameIn;
use rustudio_render::scene::{f32_of, vec3_of, xform_of};

#[inline]
fn senses_floor(s: State) -> bool {
    matches!(s, State::Jumping | State::Freefall | State::Landed | State::Running | State::Climbing)
}

fn client_r6_legs(cd: &Document, model: Ref) -> f32 {
    rustudio_engine::rig::r6_leg_height(cd, model)
}

fn client_rig_type(cd: &Document, humanoid: Ref) -> RigType {
    match rustudio_render::scene::enum_u32(cd.prop(humanoid, "RigType")) {
        Some(0) => RigType::R6,
        _ => RigType::R15,
    }
}

/// Computes `seat * C0 * C1^-1` for a `SeatWeld` on `seat` in `cd`.
fn client_seat_root_xform(cd: &Document, seat: Ref) -> Option<Xform> {
    use rustudio_engine::ltypes::{cf_inv, cf_mul};
    let xf = xform_of(cd, seat)?;
    let weld = cd.find_named(seat, "SeatWeld")?;
    let cf = |k: &str| match cd.prop(weld, k) {
        Some(Variant::CFrame(c)) => Xform::from_cframe(&c),
        _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
    };
    Some(cf_mul(&cf_mul(&xf, &cf("C0")), &cf_inv(&cf("C1"))))
}

/// Rigid weld from a part of `model` to a loose part outside `model` whose
/// assembly root lies outside `model` (matching `play_humanoid.rs::weld_hold`).
fn client_weld_hold(cd: &Document, model: Ref, root: Ref) -> Option<(Ref, Xform)> {
    use rustudio_engine::ltypes::{cf_inv, cf_mul};
    let mine = |r: Ref| cd.is_ancestor(model, r);
    let identity = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
    let (part, other, frame) = rustudio_engine::runtime::domains::world::part::with_graph(cd, |g| {
        if g.grounded(cd, root) || mine(g.root(cd, root)) {
            return None;
        }
        let members = g.assembly(root);
        members.iter().copied().filter(|p| mine(*p)).find_map(|p| {
            g.joints_of(p).into_iter().find_map(|j| {
                let ji = cd.dom.get_by_ref(j)?;
                if !rustudio_core::body::is_rigid_joint_inst(cd, j)
                    || !rustudio_core::body::joint_enabled(cd, j)
                {
                    return None;
                }
                if ji.name == "SeatWeld"
                    && cd
                        .class_of(ji.parent())
                        .is_some_and(|c| c == "Seat" || c == "VehicleSeat")
                {
                    return None;
                }
                let (a, b) = rustudio_core::body::joint_parts(cd, j)?;
                let other = if a == p {
                    b
                } else if b == p {
                    a
                } else {
                    return None;
                };
                if mine(other) || !members.contains(&other) {
                    return None;
                }
                let frame = match (ji.class != "WeldConstraint")
                    .then(|| rustudio_core::body::joint_frames_for(cd, ji))
                    .flatten()
                {
                    Some((p0, _, c0, c1)) => {
                        let t = match ji.properties.get(&rbx_dom_weak::ustr("Transform")) {
                            Some(Variant::CFrame(c)) => Xform::from_cframe(c),
                            _ => identity,
                        };
                        let edge = cf_mul(&cf_mul(&c0, &t), &cf_inv(&c1));
                        if p0 == other { edge } else { cf_inv(&edge) }
                    }
                    None => {
                        let (po, pp) = (xform_of(cd, other)?, xform_of(cd, p)?);
                        cf_mul(&cf_inv(&po), &pp)
                    }
                };
                Some((p, other, frame))
            })
        })
    })?;
    let to_root = if part == root {
        identity
    } else {
        let (pp, rp) = (xform_of(cd, part)?, xform_of(cd, root)?);
        cf_mul(&cf_inv(&pp), &rp)
    };
    let at = xform_of(cd, other)?;
    Some((other, cf_mul(&cf_mul(&at, &frame), &to_root)))
}

/// Computes local tool part transforms relative to `pose` in `cd`.
fn client_tool_pose_in_doc(cd: &Document, model: Ref, pose: &[(Ref, Xform)]) -> Vec<(Ref, Xform)> {
    use rustudio_engine::ltypes::{cf_inv, cf_mul};
    let Some(inst) = cd.dom.get_by_ref(model) else {
        return Vec::new();
    };
    let pose_of = |r: Ref| pose.iter().find(|(p, _)| *p == r).map(|(_, xf)| *xf);
    let mut out = Vec::new();
    for &child in inst.children() {
        if cd.class_of(child).as_deref() != Some("Tool") {
            continue;
        }
        let Some(handle) = cd.find_named(child, "Handle") else {
            continue;
        };
        let grip = cd.dom.descendants_of(model).find(|i| {
            i.class == "Weld"
                && i.name == "RightGrip"
                && matches!(i.properties.get(&rustudio_core::ukey!("Part1")), Some(Variant::Ref(r)) if *r == handle)
        });
        let Some(grip) = grip else { continue };
        let Some(Variant::Ref(p0)) = grip.properties.get(&rustudio_core::ukey!("Part0")) else {
            continue;
        };
        let Some(hand_xf) = pose_of(*p0) else { continue };
        let c0 = match grip.properties.get(&rustudio_core::ukey!("C0")) {
            Some(Variant::CFrame(c)) => Xform::from_cframe(c),
            _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
        };
        let c1 = match grip.properties.get(&rustudio_core::ukey!("C1")) {
            Some(Variant::CFrame(c)) => Xform::from_cframe(c),
            _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
        };
        let handle_xf = cf_mul(&cf_mul(&hand_xf, &c0), &cf_inv(&c1));
        out.push((handle, handle_xf));
        if let Some(old_h) = xform_of(cd, handle) {
            let delta = cf_mul(&handle_xf, &cf_inv(&old_h));
            for d in cd.dom.descendants_of(child) {
                let pr = d.referent();
                if pr != handle && doc::is_a(&d.class, "BasePart") {
                    if let Some(px) = xform_of(cd, pr) {
                        out.push((pr, cf_mul(&delta, &px)));
                    }
                }
            }
        }
    }
    out
}

pub(super) struct ClientCharSim {
    mode: wire::CharOwnerMode,
    epoch: u64,
    wire_model: Ref,
    wire_root: Ref,
    model: Ref,
    humanoid: Ref,
    root: Ref,
    rig_type: RigType,
    rig: Option<Rig>,
    rig_key: u64,
    parts_seen: usize,
    carried: HashSet<Ref>,
    shape: rustudio_physics::physics::HumShape,
    dynamic: hum_glue::HumDyn,
    state: State,
    ladder: Option<Vec3>,
    ladder_wait: u8,
    last_speed: f32,
    floor_material: u32,
    last_root: Option<Xform>,
    active: bool,
    pending_snap: Option<(Xform, Vec3, Vec3, State)>,
    touch_pairs: FxHashSet<(Ref, Ref)>,
    sent_wire_touch_pairs: FxHashSet<(Ref, Ref)>,
    pending_impulses: Vec<wire::ServerCharImpulse>,
    pending_hum_events: Vec<HumPhaseEvents>,
    pending_client_touches: Vec<(Ref, Ref, bool)>,
    pending_wire_touches: Vec<wire::ClientTouchEdge>,
    pending_state_changes: Vec<(State, State)>,
    pending_sub_positions: Vec<[f32; 3]>,
    pending_running_speed: Option<f32>,
    pending_move_event: Option<(State, f32)>,
    pending_died: bool,
    last_sent_pose: Option<(Xform, Vec3, Vec3, State)>,
    last_sent_pos: Option<Vec3>,
    seat: Option<Ref>,
    unseat_grace: u8,
    /// Latched inputs captured at the end of Frame N (from ControlModule / scripts)
    /// so Frame N+1's `pre_step` consumes them reliably.
    queued_jump: bool,
    queued_forced_state: Option<String>,
    queued_move_target: Option<Vec3>,
}

impl Default for ClientCharSim {
    fn default() -> Self {
        Self {
            mode: wire::CharOwnerMode::ServerOwned,
            epoch: 0,
            wire_model: Ref::none(),
            wire_root: Ref::none(),
            model: Ref::none(),
            humanoid: Ref::none(),
            root: Ref::none(),
            rig_type: RigType::R15,
            rig: None,
            rig_key: 0,
            parts_seen: 0,
            carried: HashSet::default(),
            shape: rustudio_physics::physics::HumShape {
                hip: 2.0,
                root_size: Vec3::new(2.0, 2.0, 1.0),
                box_lo: Vec3::new(-1.0, -1.0, -0.5),
                box_hi: Vec3::new(1.0, 2.0, 0.5),
                root_lift: 0.0,
                mass: 10.0,
                parts: 2,
                r6: false,
            },
            dynamic: hum_glue::HumDyn::default(),
            state: State::Running,
            ladder: None,
            ladder_wait: 0,
            last_speed: -1.0,
            floor_material: mech::MATERIAL_AIR,
            last_root: None,
            active: false,
            pending_snap: None,
            touch_pairs: FxHashSet::default(),
            sent_wire_touch_pairs: FxHashSet::default(),
            pending_impulses: Vec::new(),
            pending_hum_events: Vec::new(),
            pending_client_touches: Vec::new(),
            pending_wire_touches: Vec::new(),
            pending_state_changes: Vec::new(),
            pending_sub_positions: Vec::new(),
            pending_running_speed: None,
            pending_move_event: None,
            pending_died: false,
            last_sent_pose: None,
            last_sent_pos: None,
            seat: None,
            unseat_grace: 0,
            queued_jump: false,
            queued_forced_state: None,
            queued_move_target: None,
        }
    }
}

/// The angular velocities scripts wrote to the character's own parts: each
/// loose limb takes its own, a whole character's go to its one body.
fn apply_own_spins(p: &mut rustudio_physics::physics::Physics, cd_id: u64, model: Ref, own: &HashSet<Ref>) {
    use rustudio_physics::physics::live;
    let sets = live::take_spin_sets_of(cd_id, |r| own.contains(&r));
    let adds = live::take_spins_of(cd_id, |r| own.contains(&r));
    if p.is_humanoid_articulated(model) {
        for (r, w) in sets {
            p.set_spin(r, w, false);
        }
        for (r, dw) in adds {
            p.set_spin(r, dw, true);
        }
        return;
    }
    if let Some((_, av)) = sets.last() {
        if av.is_finite() {
            p.set_humanoid_velocity(model, None, Some(*av));
        }
    }
    for (_, dw) in adds {
        if dw.is_finite() {
            let cur = p.humanoid_root(model).map_or(Vec3::ZERO, |(_, _, w)| w);
            p.set_humanoid_velocity(model, None, Some(cur + dw));
        }
    }
}

impl ClientCharSim {
    pub(super) fn is_client_owned(&self) -> bool {
        self.mode == wire::CharOwnerMode::ClientOwned && self.epoch > 0
    }

    pub(super) fn is_active(&self) -> bool {
        self.is_client_owned() && self.active && self.model.is_some()
    }

    pub(super) fn model(&self) -> Option<Ref> {
        self.is_active().then_some(self.model)
    }

    pub(super) fn latch_end_of_frame_inputs(
        &mut self,
        jump: bool,
        forced_state: Option<String>,
        move_target: Option<Vec3>,
    ) {
        self.queued_jump |= jump;
        if forced_state.is_some() {
            self.queued_forced_state = forced_state;
        }
        if move_target.is_some() {
            self.queued_move_target = move_target;
        }
    }

    /// Tears down the active local character body, releases carried parts from
    /// `p.skip`, and resets all pending/queued events and transient state.
    fn teardown_character(&mut self, client_sim: &mut rustudio_physics::physics::client::ClientSim) {
        if let Some(p) = client_sim.physics_mut() {
            if self.model.is_some() {
                p.remove_humanoid(self.model);
            }
            for r in self.carried.drain() {
                p.skip.remove(&r);
            }
        } else {
            self.carried.clear();
        }
        self.model = Ref::none();
        self.root = Ref::none();
        self.humanoid = Ref::none();
        self.rig = None;
        self.rig_key = 0;
        self.parts_seen = 0;
        self.dynamic = hum_glue::HumDyn::default();
        self.ladder = None;
        self.ladder_wait = 0;
        self.last_speed = -1.0;
        self.floor_material = mech::MATERIAL_AIR;
        self.last_root = None;
        self.active = false;
        self.pending_snap = None;
        self.touch_pairs.clear();
        self.sent_wire_touch_pairs.clear();
        self.pending_impulses.clear();
        self.pending_hum_events.clear();
        self.pending_client_touches.clear();
        self.pending_wire_touches.clear();
        self.pending_state_changes.clear();
        self.pending_sub_positions.clear();
        self.pending_running_speed = None;
        self.pending_move_event = None;
        self.pending_died = false;
        self.last_sent_pose = None;
        self.last_sent_pos = None;
        self.seat = None;
        self.unseat_grace = 0;
        self.queued_jump = false;
        self.queued_forced_state = None;
        self.queued_move_target = None;
    }

    /// Processes an authoritative Host `CharacterGrant` (spawn, respawn, server
    /// teleport, anchor, seat, or ownership handoff).
    pub(super) fn apply_grant(&mut self, game: &mut Game, grant: wire::CharacterGrant) {
        if grant.epoch < self.epoch {
            return;
        }
        if grant.epoch == self.epoch && grant.mode == self.mode && !grant.snap_pose {
            return;
        }
        self.epoch = grant.epoch;
        self.mode = grant.mode;
        self.wire_model = grant.character;
        self.wire_root = grant.root;

        let Some(s) = game.play.as_mut() else { return };
        if grant.mode == wire::CharOwnerMode::ServerOwned {
            self.teardown_character(&mut s.client_sim);
            return;
        }

        let client_model = s.map.s2c.get(&grant.character).copied().unwrap_or_else(Ref::none);
        let client_root = s.map.s2c.get(&grant.root).copied().unwrap_or_else(Ref::none);
        let switched_model = client_model != self.model;
        if switched_model {
            self.teardown_character(&mut s.client_sim);
            self.model = client_model;
            self.root = client_root;
            self.humanoid = s
                .other_doc
                .as_ref()
                .filter(|cd| client_model.is_some() && cd.exists(client_model))
                .and_then(|cd| cd.find_child(client_model, "Humanoid"))
                .unwrap_or_else(Ref::none);
        } else if client_root.is_some() {
            self.root = client_root;
        }

        let lv = Vec3::from_array(grant.linear_velocity);
        let av = Vec3::from_array(grant.angular_velocity);
        let lv = if lv.is_finite() { lv } else { Vec3::ZERO };
        let av = if av.is_finite() { av } else { Vec3::ZERO };
        if grant.snap_pose || !self.active || switched_model {
            self.state = grant.state;
            self.dynamic.hum.state = grant.state;
            self.pending_snap = Some((grant.pose, lv, av, grant.state));
            self.last_sent_pose = None;
            self.last_sent_pos = Some(grant.pose.pos);
            // Apply teleport pose immediately into `cd` + `ClientJoints` so
            // callbacks running right after `finish_deliver` observe it.
            if self.root.is_some() {
                if let Some(cd) = s.other_doc.as_mut() {
                    if cd.exists(self.root) {
                        let cf_key = rustudio_core::ukey!("CFrame");
                        if let Some(inst) = cd.dom.get_by_ref_mut(self.root) {
                            inst.properties.insert(cf_key, Variant::CFrame(grant.pose.to_cframe()));
                        }
                        cd.mark_prop(self.root, cf_key);
                        self.last_root = Some(grant.pose);
                        s.client_joints.set_own_root(Some(self.root));
                        s.client_joints.solve(cd, &s.map.c2s);
                    }
                }
            }
        }
    }

    pub(super) fn push_impulses(&mut self, impulses: Vec<wire::ServerCharImpulse>) {
        if !self.is_client_owned() {
            return;
        }
        for imp in impulses {
            if self.pending_impulses.len() < 32 {
                self.pending_impulses.push(imp);
            }
        }
    }

    /// Overlays live client-owned character velocity, angular velocity, and
    /// Humanoid state into `w.velocities` / `live` / `w.humanoid_states` so
    /// `PreSimulation`, `PostSimulation`, and `Heartbeat` read exact solver state.
    pub(super) fn publish_live_motion(&self, game: &mut Game) {
        if !self.is_active() {
            return;
        }
        let Some(s) = game.play.as_mut() else { return };
        let Some(p) = s.client_sim.physics() else { return };
        let Some((xf, v_root, w_ang)) = p.humanoid_root(self.model) else { return };
        let v_com = p.humanoid_com_velocity(self.model).unwrap_or(v_root);
        let Some(cd) = s.other_doc.as_ref() else { return };
        let cd_id = cd.id;
        let parts: Vec<Ref> = cd
            .dom
            .descendants_of(self.model)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .map(|i| i.referent())
            .collect();
        if let Some(w) = s.client.as_mut().and_then(|c| c.world.as_mut()) {
            for &pr in &parts {
                w.velocities.insert(pr, v_com);
            }
            if self.humanoid.is_some() {
                w.humanoid_states.insert(self.humanoid, self.state.enum_name());
            }
        }
        if w_ang != Vec3::ZERO {
            rustudio_physics::physics::live::overlay_spins(
                cd_id,
                parts.into_iter().map(|pr| (pr, (w_ang, xf.pos))),
            );
        }
    }

    /// Runs between `PreAnimation` (`lua_pre_physics(0)`) and Animator/`Stepped`/`PreSimulation`
    /// (`lua_pre_physics(1)`): refreshes `HumBody` in `ClientSim`, applies teleports/impulses,
    /// handles seats/anchoring/streaming-pause, and drives `HumDyn::drive`.
    pub(super) fn pre_step(
        &mut self,
        game: &mut Game,
        dt: f32,
        fallback_dir: Vec3,
        fallback_jump: bool,
        camera_yaw: Option<f32>,
    ) {
        if !self.is_client_owned() {
            return;
        }
        // Drain any PreAnimation client jump/ChangeState/MoveTo requests now.
        game.game_requests(Side::Client);
        let Some(s) = game.play.as_mut() else { return };
        // Resolve client refs if they arrived after the initial grant.
        if self.model.is_none() || !s.other_doc.as_ref().is_some_and(|cd| cd.exists(self.model)) {
            if let Some(&cm) = s.map.s2c.get(&self.wire_model) {
                self.model = cm;
            }
        }
        if self.root.is_none() || !s.other_doc.as_ref().is_some_and(|cd| cd.exists(self.root)) {
            if let Some(&cr) = s.map.s2c.get(&self.wire_root) {
                self.root = cr;
            }
        }
        if self.model.is_none() || self.root.is_none() {
            return;
        }
        let local_player = s.map.s2c.get(&s.player).copied();
        let gameplay_paused = local_player.is_some_and(|lp| {
            s.other_doc
                .as_ref()
                .is_some_and(|cd| matches!(cd.prop(lp, "GameplayPaused"), Some(Variant::Bool(true))))
        });
        if gameplay_paused {
            if let Some(p) = s.client_sim.physics_mut() {
                p.set_stream_pause(Some(true));
            }
            return;
        } else if let Some(p) = s.client_sim.physics_mut() {
            p.set_stream_pause(None);
        }

        let groups = s
            .client
            .as_ref()
            .and_then(|c| c.world.as_ref())
            .map(|w| w.groups.clone())
            .unwrap_or_else(rustudio_core::collision_groups::shared);

        let (model, root) = (self.model, self.root);
        let humanoid = {
            let Some(cd) = s.other_doc.as_ref() else { return };
            if !cd.exists(model) || !cd.exists(root) {
                self.active = false;
                return;
            }
            let in_ws = cd.workspace().is_some_and(|ws| cd.is_ancestor(ws, model));
            if !in_ws {
                if let Some(p) = s.client_sim.physics_mut() {
                    p.anchor_humanoid(model, self.last_root);
                }
                return;
            }
            // Wait until base rig parts exist before releasing gravity.
            let has_core_body = cd.find_named(model, "Head").is_some()
                || cd.find_named(model, "Torso").is_some()
                || cd.find_named(model, "UpperTorso").is_some();
            if !has_core_body {
                return;
            }
            let Some(h) = cd.find_child(model, "Humanoid") else {
                return;
            };
            h
        };
        self.humanoid = humanoid;

        let Some(cd) = s.other_doc.as_mut() else { return };
        // Ensure unified client world & ClientBroadphase exist.
        let seed_physics = (!s.physics.hums.by_model.is_empty() || s.physics.part_count() > 0)
            .then_some(&*s.physics);
        s.client_sim.ensure_world_for_character(cd, &s.map.c2s, groups, seed_physics);
        if !s.client_sim.broadphase_initialized() {
            return;
        }

        // Gather character parts (including client-only welded parts under model) & carried parts.
        let mut seen = 0usize;
        let mut parts: Vec<(Ref, Xform)> = cd
            .dom
            .descendants_of(model)
            .inspect(|_| seen += 1)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .filter_map(|i| xform_of(cd, i.referent()).map(|x| (i.referent(), x)))
            .collect();
        let held_tool: HashMap<Ref, Xform> = client_tool_pose_in_doc(cd, model, &parts).into_iter().collect();
        for (r, x) in &mut parts {
            if let Some(h) = held_tool.get(r) {
                *x = *h;
            }
        }
        let rig_key = rustudio_engine::rig::joints_key(cd, model);
        let mut rig_rebuilt = false;
        if self.rig_key != rig_key || self.rig.as_ref().is_none_or(|r| r.root.is_none()) {
            self.rig_key = rig_key;
            self.rig = Some(Rig::read(cd, model));
            self.rig_type = client_rig_type(cd, humanoid);
            self.shape = super::super::hum_shape(cd, model, 0.0);
            self.parts_seen = seen;
            rig_rebuilt = true;
        }

        let mut need_initial_near = false;
        let mut teleported_pos: Option<Vec3> = None;
        {
            let p = s.client_sim.physics_mut().expect("client world initialized");
            // Loose limbs are bodies of their own until the joints are back.
            let loose = p.is_humanoid_articulated(model);
            if loose {
                p.join_loose_humanoid(model, &parts);
            }
            let late: Vec<Ref> = parts
                .iter()
                .map(|(r, _)| *r)
                .filter(|r| !loose && !p.skip.contains(r))
                .collect();
            let any_late = !late.is_empty();
            if any_late {
                p.skip.extend(late.iter().copied());
                self.carried.extend(late.iter().copied());
                p.refresh(late);
            }
            if !loose && (rig_rebuilt || any_late || self.parts_seen != seen) {
                self.parts_seen = seen;
                if let Some(rig) = self.rig.as_mut() {
                    if !rig_rebuilt {
                        rig.refresh_attached(cd, model);
                    }
                }
                let now_posed: HashSet<Ref> = self
                    .rig
                    .as_ref()
                    .map(|r| r.posed_parts().collect())
                    .unwrap_or_default();
                let mut changed: Vec<Ref> = Vec::new();
                for r in &now_posed {
                    if !p.skip.contains(r) {
                        p.skip.insert(*r);
                        self.carried.insert(*r);
                        changed.push(*r);
                    }
                }
                let gone: Vec<Ref> = self
                    .carried
                    .iter()
                    .copied()
                    .filter(|r| !now_posed.contains(r) && !cd.is_ancestor(model, *r))
                    .collect();
                for r in gone {
                    self.carried.remove(&r);
                    p.skip.remove(&r);
                    if cd.exists(r) {
                        changed.push(r);
                    }
                }
                if !changed.is_empty() {
                    p.refresh(changed);
                }
            }
            if !self.carried.is_empty() {
                let have: HashSet<Ref> = parts.iter().map(|(r, _)| *r).collect();
                for &r in &self.carried {
                    if !have.contains(&r) {
                        if let Some(xf) = xform_of(cd, r) {
                            parts.push((r, xf));
                        }
                    }
                }
            }

            if loose {
                if let Some((snap_xf, snap_v, snap_w, snap_st)) = self.pending_snap.take() {
                    p.teleport_humanoid(model, &snap_xf);
                    p.set_humanoid_velocity(model, Some(snap_v), Some(snap_w));
                    self.last_root = Some(snap_xf);
                    self.state = snap_st;
                    self.dynamic.hum.state = snap_st;
                    teleported_pos = Some(snap_xf.pos);
                } else if let Some(cur_xf) = xform_of(cd, root) {
                    if self.script_moved_root(&cur_xf) {
                        teleported_pos = Some(cur_xf.pos);
                    }
                }
            } else if !p.has_humanoid(model) {
                p.add_humanoid(cd, model, root, &parts);
                if let Some((snap_xf, snap_v, snap_w, snap_st)) = self.pending_snap.take() {
                    p.teleport_humanoid(model, &snap_xf);
                    p.set_humanoid_velocity(model, Some(snap_v), Some(snap_w));
                    self.last_root = Some(snap_xf);
                    self.state = snap_st;
                    self.dynamic.hum.state = snap_st;
                    teleported_pos = Some(snap_xf.pos);
                } else {
                    let rx = xform_of(cd, root);
                    self.last_root = rx;
                    teleported_pos = rx.map(|x| x.pos);
                }
                self.active = true;
                need_initial_near = true;
            } else {
                p.refresh_humanoid(cd, model, root, &parts);
                if let Some((snap_xf, snap_v, snap_w, snap_st)) = self.pending_snap.take() {
                    p.teleport_humanoid(model, &snap_xf);
                    p.set_humanoid_velocity(model, Some(snap_v), Some(snap_w));
                    self.last_root = Some(snap_xf);
                    self.state = snap_st;
                    self.dynamic.hum.state = snap_st;
                    teleported_pos = Some(snap_xf.pos);
                } else if let Some(cur_xf) = xform_of(cd, root) {
                    if self.script_moved_root(&cur_xf) {
                        p.teleport_humanoid(model, &cur_xf);
                        self.last_root = Some(cur_xf);
                        teleported_pos = Some(cur_xf.pos);
                    }
                }
            }
        }

        // Pull nearby colliders synchronously on spawn or teleport BEFORE floor rays run!
        if need_initial_near || teleported_pos.is_some() {
            if let Some(pos) = teleported_pos {
                let half = Vec3::new(18.0, 20.0, 18.0);
                let own_set: FxHashSet<Ref> = parts.iter().map(|(r, _)| *r).collect();
                s.client_sim
                    .pull_near_around(cd, &s.map.c2s, &[(pos - half, pos + half)], &own_set);
            }
        }

        // Apply queued server impulses (knockback / launch pads) & client velocity/spin requests.
        let own: HashSet<Ref> = parts.iter().map(|(r, _)| *r).collect();
        let cd_id = cd.id;
        {
            let p = s.client_sim.physics_mut().expect("client world initialized");
            for imp in self.pending_impulses.drain(..) {
                match imp {
                    wire::ServerCharImpulse::SetLinearVelocity { character, vel }
                        if character == self.wire_model =>
                    {
                        let v = Vec3::from_array(vel);
                        if v.is_finite() {
                            p.set_humanoid_velocity(model, Some(v), None);
                        }
                    }
                    wire::ServerCharImpulse::AddLinearVelocity { character, delta }
                        if character == self.wire_model =>
                    {
                        let dv = Vec3::from_array(delta);
                        if dv.is_finite() {
                            let cur = p.humanoid_com_velocity(model).unwrap_or(Vec3::ZERO);
                            p.set_humanoid_velocity(model, Some(cur + dv), None);
                        }
                    }
                    wire::ServerCharImpulse::SetAngularVelocity { character, vel }
                        if character == self.wire_model =>
                    {
                        let wv = Vec3::from_array(vel);
                        if wv.is_finite() {
                            p.set_humanoid_velocity(model, None, Some(wv));
                        }
                    }
                    wire::ServerCharImpulse::AddAngularVelocity { character, delta }
                        if character == self.wire_model =>
                    {
                        let dw = Vec3::from_array(delta);
                        if dw.is_finite() {
                            let cur = p.humanoid_root(model).map_or(Vec3::ZERO, |(_, _, w)| w);
                            p.set_humanoid_velocity(model, None, Some(cur + dw));
                        }
                    }
                    _ => {}
                }
            }
            if let Some(w) = s.client.as_mut().and_then(|c| c.world.as_mut()) {
                let mut last_v = None;
                let loose = p.is_humanoid_articulated(model);
                w.velocity_requests.retain(|&(r, v)| {
                    if own.contains(&r) {
                        if v.is_finite() {
                            if loose {
                                p.set_velocity(r, v);
                            } else {
                                last_v = Some(v);
                            }
                        }
                        false
                    } else {
                        true
                    }
                });
                w.velocity_write_bases.retain(|r, _| !own.contains(r));
                if let Some(v) = last_v {
                    p.set_humanoid_velocity(model, Some(v), None);
                }
            }
            apply_own_spins(p, cd_id, model, &own);
            // Clear any recorded guest_writes for our own character parts so they are not re-sent as Bodies.
            if let Some(writes) = s
                .client
                .as_mut()
                .and_then(|c| c.world.as_mut())
                .and_then(|w| w.guest_writes.as_mut())
            {
                writes.poses.retain(|r, _| !own.contains(r));
                writes.linear.retain(|(r, _, _, _)| !own.contains(r));
                writes.angular.retain(|(r, _, _)| !own.contains(r));
            }
        }

        // Read Humanoid properties & inputs from `cd`.
        let number = |name: &str, default: f32| f32_of(cd.prop(humanoid, name)).filter(|v| v.is_finite()).unwrap_or(default);
        let enabled = |name: &str| !matches!(cd.prop(humanoid, name), Some(Variant::Bool(false)));
        let yes = |name: &str| matches!(cd.prop(humanoid, name), Some(Variant::Bool(true)));

        let speed = number("WalkSpeed", mech::WALK_SPEED);
        let use_power = yes("UseJumpPower");
        let gravity = cd
            .workspace()
            .and_then(|ws| f32_of(cd.prop(ws, "Gravity")))
            .filter(|g| g.is_finite())
            .unwrap_or(mech::GRAVITY);
        let jump_velocity = if use_power {
            number("JumpPower", mech::JUMP_POWER)
        } else {
            ((2.0 * gravity * number("JumpHeight", mech::JUMP_HEIGHT))
                .max(0.0)
                .sqrt()
                / mech::JUMP_TAKEOFF_FACTOR)
                .clamp(0.0, mech::JUMP_SPEED_MAX)
        };
        let max_slope = number("MaxSlopeAngle", mech::MAX_SLOPE_DEG);
        let auto_rotate = enabled("AutoRotate");
        let eval_sm = enabled("EvaluateStateMachine");
        let requires_neck = enabled("RequiresNeck");
        let sit = yes("Sit");
        let platform_stand = yes("PlatformStand");
        let health = number("Health", 100.0);
        let hip_height = number("HipHeight", 0.0);
        let legs = if self.rig_type == RigType::R6 { client_r6_legs(cd, model) } else { 0.0 };
        let scale = f32_of(cd.prop(model, "Scale")).unwrap_or(1.0);

        let has_player_module = local_player
            .and_then(|lp| cd.find_child(lp, "PlayerScripts"))
            .and_then(|ps| cd.find_named(ps, "PlayerModule"))
            .is_some();
        let mut dir = vec3_of(cd.prop(humanoid, "MoveDirection")).unwrap_or_default();
        if !dir.is_finite() {
            dir = Vec3::ZERO;
        }
        if dir == Vec3::ZERO && !has_player_module && fallback_dir != Vec3::ZERO {
            dir = fallback_dir;
        }
        dir = dir.clamp_length_max(1.0);
        let mut mag = dir.length().min(1.0);

        let jump_req = std::mem::take(&mut self.queued_jump)
            || std::mem::take(&mut s.game.jump)
            || yes("Jump")
            || (!has_player_module && fallback_jump);
        let forced_req = s.game.forced_state.take().or_else(|| self.queued_forced_state.take());
        let states_off = s.game.states_off.clone();
        if let Some(mt) = s.game.move_target.take() {
            self.queued_move_target = Some(mt);
        }

        // Seat & weld_hold handling.
        let seat_part = match cd.prop(humanoid, "SeatPart") {
            Some(Variant::Ref(sr)) if sr.is_some() && cd.exists(sr) => Some(sr),
            _ => None,
        };
        if self.unseat_grace > 0 {
            self.unseat_grace -= 1;
        }
        let had_seat = seat_part.is_some() && self.unseat_grace == 0;
        let seat_jump = jump_req && (self.state == State::Seated || had_seat) && !states_off.contains("Jumping") && jump_velocity > 0.0;
        let active_seat = if seat_jump || !sit {
            if had_seat {
                self.unseat_grace = 4;
            }
            self.seat = None;
            None
        } else if had_seat {
            self.seat = seat_part;
            seat_part
        } else {
            self.seat = None;
            None
        };
        let seat_root = active_seat.and_then(|sr| client_seat_root_xform(cd, sr));
        let hold = match (active_seat, seat_root) {
            (Some(sr), Some(xf)) => Some((sr, xf)),
            _ => client_weld_hold(cd, model, root),
        };

        let anchored = active_seat.is_none()
            && hold.is_none()
            && (matches!(cd.prop(root, "Anchored"), Some(Variant::Bool(true)))
                || rustudio_engine::runtime::domains::world::part::with_graph(cd, |g| g.grounded(cd, root)));

        // Sync gravity, collision group, per-part CanCollide, and anchor/seat state.
        let (root_xf, root_v, root_w) = {
            let p = s.client_sim.physics_mut().expect("client world initialized");
            p.sync_gravity(cd);
            p.char_group = match cd.prop(root, "CollisionGroup") {
                Some(Variant::String(g)) if !g.is_empty() => g,
                _ => rustudio_core::collision_groups::DEFAULT.to_string(),
            };
            let mut collide_map = std::collections::HashMap::new();
            let mut group_vec: Vec<(Ref, String)> = Vec::new();
            for &(pr, _) in &parts {
                collide_map.insert(pr, !matches!(cd.prop(pr, "CanCollide"), Some(Variant::Bool(false))));
                let g = match cd.prop(pr, "CollisionGroup") {
                    Some(Variant::String(g)) if !g.is_empty() => g,
                    _ => rustudio_core::collision_groups::DEFAULT.to_string(),
                };
                group_vec.push((pr, g));
            }
            p.sync_humanoid_collide(model, &collide_map);
            p.sync_humanoid_groups(model, group_vec.iter().map(|(r, g)| (*r, g.as_str())));
            let at = anchored.then(|| xform_of(cd, root).or(self.last_root)).flatten();
            p.anchor_humanoid(model, at);
            self.shape.hip = legs + hip_height;
            let Some((rxf, rv, rw)) = p.humanoid_root(model) else { return };
            (rxf, rv, rw)
        };

        // Handle MoveTo target when MoveDirection is zero.
        let mut move_to_finished = false;
        if dir != Vec3::ZERO {
            self.queued_move_target = None;
        } else if let Some(target) = self.queued_move_target {
            let mut to = target - root_xf.pos;
            to.y = 0.0;
            if to.length() < mech::MOVE_TO_REACHED {
                self.queued_move_target = None;
                move_to_finished = true;
                dir = Vec3::ZERO;
                mag = 0.0;
            } else {
                dir = to.normalize();
                mag = 1.0;
            }
        }

        // Drive Humanoid state machine / ControllerManager.
        let p = s.client_sim.physics_mut().expect("client world initialized");
        let full_hip = self.shape.root_size.y * 0.5 + legs + hip_height;
        let inp = FrameIn {
            dt,
            move_dir: dir,
            move_mag: mag,
            walk_speed: speed,
            auto_rotate,
            camera_relative: camera_yaw,
            jump: jump_req,
            jump_velocity,
            sit: sit && self.unseat_grace == 0,
            has_seat: active_seat.is_some() || seat_root.is_some(),
            platform_stand,
            dead: health <= 0.0,
            anchored,
            floor: None,
            full_hip,
            cos_max_slope: max_slope.to_radians().cos(),
            ladder: false,
            in_water: false,
            submerged: false,
            scale,
            root_rot: root_xf.rot,
            root_pos: root_xf.pos,
            root_v,
            root_w,
            torso_up: Some(root_xf.rot.y_axis),
            no_neck: false,
        };

        let change = if eval_sm {
            let ch = self.dynamic.drive(
                p,
                cd,
                model,
                root,
                self.shape,
                &own,
                &states_off,
                forced_req,
                requires_neck,
                &mut self.ladder,
                &mut self.ladder_wait,
                inp,
            );
            // Above 120 Hz (e.g. 144 / 240 Hz), a frame can contain a single
            // 240 Hz substep; forcing `level = 1` ensures the local character
            // solves every frame (preventing skipped frames and PreSimulation
            // LinearVelocity friction dilution).
            if dt < 2.0 / 240.0 {
                if let Some(ctl) = p.humanoid_ctl(model) {
                    ctl.level = 1;
                }
            }
            ch
        } else {
            p.set_humanoid_ctl(model, None);
            let air_parts: Vec<Ref> = [cd.find_named(model, "Head"), Some(root)]
                .into_iter()
                .flatten()
                .collect();
            p.humanoid_air_friction(model, &air_parts, false);
            let forced = forced_req.and_then(|n| State::from_name(&n));
            if health <= 0.0 && self.state != State::Dead {
                Some((self.state, State::Dead))
            } else if let Some(st) = forced.filter(|&st| st != self.state) {
                Some((self.state, st))
            } else {
                None
            }
        };

        if let Some((from, to)) = change {
            self.state = to;
            self.dynamic.hum.state = to;
            self.ladder_wait = 0;
            self.last_speed = -1.0;
            if self.pending_state_changes.len() < 16 {
                self.pending_state_changes.push((from, to));
            }
        }
        let state_after = self.state;

        // Speed events (Running / Climbing / Swimming).
        let mut running_speed = None;
        let mut move_event = None;
        {
            let sp = match state_after {
                State::Running => Some(Vec3::new(root_v.x, 0.0, root_v.z).length()),
                State::Swimming => Some(root_v.length()),
                State::Climbing => Some(root_v.y),
                _ => None,
            };
            if let Some(sp) = sp {
                let sp = if sp.abs() < 0.5 { 0.0 } else { sp };
                let last = self.last_speed;
                let sign = (last < 0.0 && sp > 0.0) || (last > 0.0 && sp < 0.0);
                if sp.abs() < last.abs() * 0.95 || last.abs() * 1.05 < sp.abs() || sign {
                    self.last_speed = sp;
                    if state_after == State::Running {
                        running_speed = Some(sp);
                        self.pending_running_speed = Some(sp);
                    } else {
                        move_event = Some((state_after.enum_name(), sp));
                        self.pending_move_event = Some((state_after, sp));
                    }
                }
            }
        }

        if change.is_some() || running_speed.is_some() || move_event.is_some() {
            self.pending_hum_events.push(HumPhaseEvents {
                client_idx: 0,
                state_changes: change.into_iter().collect(),
                seat_change: None,
                move_event,
                running_speed,
                floor_notifications: Vec::new(),
                humanoid_server: Some(humanoid),
                seat_server: None,
            });
        }

        p.seat_humanoid(model, hold);

        if matches!(change, Some((_, State::Dead))) || health <= 0.0 {
            self.pending_died = true;
            return;
        }

        // Ragdoll / Physics articulation.
        let disabled_rig_joint = (!eval_sm || matches!(state_after, State::Ragdoll | State::PlatformStanding))
            && hum_glue::has_disabled_rig_joint_in_doc(cd, model, root);
        let want_art = matches!(state_after, State::Ragdoll | State::Physics) || disabled_rig_joint;
        let is_art = p.is_humanoid_articulated(model);
        if want_art {
            let ragdoll_synth = state_after == State::Ragdoll && !disabled_rig_joint;
            let _ = p.set_humanoid_articulated(cd, model, root, true, ragdoll_synth);
        } else if is_art {
            if let Some((rxf, v_avg)) = p.set_humanoid_articulated(cd, model, root, false, false) {
                let re_parts: Vec<(Ref, Xform)> = cd
                    .dom
                    .descendants_of(model)
                    .filter(|i| doc::is_a(&i.class, "BasePart"))
                    .filter_map(|i| xform_of(cd, i.referent()).map(|x| (i.referent(), x)))
                    .collect();
                p.add_humanoid(cd, model, root, &re_parts);
                p.teleport_humanoid(model, &rxf);
                p.set_humanoid_velocity(model, Some(v_avg), None);
            }
        }

        if move_to_finished {
            let h_ref = humanoid;
            game.with_side(Side::Client, |rt, _, _| {
                rt.fire(h_ref, "MoveToFinished", vec![Value::Boolean(true)]);
                rt.dispatch();
            });
        }
    }

    /// Runs right after `Stepped` / `PreSimulation` (`lua_pre_physics(1)`) and
    /// before `PostSimulation` / `Heartbeat`: applies Stepped/PreSimulation writes,
    /// poses animated limb colliders, steps the unified `ClientSim` world, writes
    /// the solved character pose + `ClientJoints` into `cd`, updates `FloorMaterial`
    /// and live velocities/states, and collects local & replicated touch edges.
    ///
    /// Returns `true` when `ClientSim` was stepped (so `p6e_client_physics` skips
    /// double-stepping on this frame).
    pub(super) fn pre_sim_step(
        &mut self,
        game: &mut Game,
        dt: f32,
        replicated_vels: &FxHashMap<Ref, Vec3>,
    ) -> bool {
        if !self.is_active() {
            return false;
        }
        let mut client_fallen_signals: Vec<(Ref, Ref, Vec<Ref>)> = Vec::new();
        let mut floor_changed_doc = false;
        {
            let Some(s) = game.play.as_mut() else { return false };
            let local_player = s.map.s2c.get(&s.player).copied();
            let gameplay_paused = local_player.is_some_and(|lp| {
                s.other_doc
                    .as_ref()
                    .is_some_and(|cd| matches!(cd.prop(lp, "GameplayPaused"), Some(Variant::Bool(true))))
            });
            if gameplay_paused {
                return false;
            }
            let (model, root, humanoid) = (self.model, self.root, self.humanoid);
            let Some(cd) = s.other_doc.as_mut() else { return false };
            if !cd.exists(model) || !cd.exists(root) {
                self.active = false;
                return false;
            }
            let own: HashSet<Ref> = cd
                .dom
                .descendants_of(model)
                .filter(|i| doc::is_a(&i.class, "BasePart"))
                .map(|i| i.referent())
                .chain(self.carried.iter().copied())
                .collect();
            let cd_id = cd.id;

            // 1. Apply any Stepped / PreSimulation velocity, spin, or CFrame writes.
            let mut other_vel: Vec<(Ref, Vec3)> = Vec::new();
            let mut last_char_v: Option<Vec3> = None;
            let loose = s.client_sim.physics().is_some_and(|p| p.is_humanoid_articulated(model));
            let mut limb_vel: Vec<(Ref, Vec3)> = Vec::new();
            if let Some(w) = s.client.as_mut().and_then(|c| c.world.as_mut()) {
                for (r, v) in std::mem::take(&mut w.velocity_requests) {
                    if own.contains(&r) {
                        if v.is_finite() {
                            if loose {
                                limb_vel.push((r, v));
                            } else {
                                last_char_v = Some(v);
                            }
                        }
                    } else if s.client_sim.delegated(r)
                        || s.client_sim.is_local_unanchored_part(r)
                        || !s.map.c2s.contains_key(&r)
                    {
                        other_vel.push((r, v));
                    } else if let Some(writes) = &mut w.guest_writes {
                        let (base, additive) = w.velocity_write_bases.get(&r).copied().flatten().unwrap_or((Vec3::ZERO, false));
                        let base_opt = w.velocity_write_bases.get(&r).copied().flatten().map(|(b, _)| b);
                        writes.linear.push((r, v, base_opt, additive && base.is_finite()));
                    }
                }
                w.velocity_write_bases.clear();
            }
            {
                let Some(p) = s.client_sim.physics_mut() else { return false };
                if let Some(cur_xf) = xform_of(cd, root) {
                    if self.script_moved_root(&cur_xf) {
                        p.teleport_humanoid(model, &cur_xf);
                        self.last_root = Some(cur_xf);
                    }
                }
                if let Some(v) = last_char_v {
                    p.set_humanoid_velocity(model, Some(v), None);
                }
                for (r, v) in limb_vel {
                    p.set_velocity(r, v);
                }
                apply_own_spins(p, cd_id, model, &own);

                // 2. Pose limb colliders from Animator's Motor6D.Transform.
                if !p.is_humanoid_articulated(model) {
                    if let Some(rig) = self.rig.as_ref() {
                        let key = rustudio_core::ukey!("Transform");
                        let mut transforms: HashMap<Ref, Xform> = HashMap::new();
                        for j in &rig.joints {
                            if let Some(Variant::CFrame(cf)) = cd.dom.get_by_ref(j.motor).and_then(|i| i.properties.get(&key)) {
                                transforms.insert(j.motor, Xform::from_cframe(cf));
                            }
                        }
                        let ident = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
                        let mut local = rig.solve(ident, &transforms);
                        let mut rest = rig.solve(ident, &HashMap::new());
                        local.extend(client_tool_pose_in_doc(cd, model, &local));
                        rest.extend(client_tool_pose_in_doc(cd, model, &rest));
                        let local_map: HashMap<Ref, Xform> = local.into_iter().collect();
                        let rest_map: HashMap<Ref, Xform> = rest.into_iter().collect();
                        p.set_humanoid_pose(model, &local_map, &rest_map);
                        self.dynamic.transforms = transforms;
                    }
                }
            }

            // 3. Map non-zero replicated velocities to client refs for moving-platform surfaces.
            let mut client_rep_vels: FxHashMap<Ref, Vec3> = FxHashMap::default();
            for (&sr, &v) in replicated_vels {
                if v != Vec3::ZERO {
                    if let Some(&cr) = s.map.s2c.get(&sr) {
                        client_rep_vels.insert(cr, v);
                    }
                }
            }

            // 4. Step the unified ClientSim physics world (Character + Local parts + Delegated bodies).
            let step_out = s.client_sim.step_with_surfaces(
                Some(&game.doc),
                cd,
                &s.map.c2s,
                &other_vel,
                &client_rep_vels,
                dt,
            );
            let can_touch = |d: &Document, r: Ref| !matches!(d.prop(r, "CanTouch"), Some(Variant::Bool(false)));
            for (a, b, began) in step_out.touches {
                if can_touch(cd, a) && can_touch(cd, b) {
                    s.client_touches.push((a, b, began));
                }
            }
            let (c_sigs, _) = super::super::unparent_fallen_parts(cd, &step_out.fallen);
            client_fallen_signals.extend(c_sigs);

            // 5. Post-step: read solved pose, write rig + ClientJoints, FloorMaterial, touches, fallen height.
            let Some(p) = s.client_sim.physics_mut() else { return true };
            if let Some(ctl) = p.humanoid_ctl(model) {
                self.dynamic.hum = ctl.hum.clone();
            }
            let Some((root_xf, v_root, w_ang)) = p.humanoid_root_shown(model) else {
                return true;
            };
            let com_vel = p.humanoid_com_velocity(model).unwrap_or(v_root);
            let articulated = p.is_humanoid_articulated(model);
            // (the step wrote loose limbs to `cd` itself)
            self.last_root = if articulated { xform_of(cd, root) } else { Some(root_xf) };

            // Track intermediate sub_positions when moving fast (>1.5 st since last sent pos).
            if let Some(prev_sent) = self.last_sent_pos {
                if (root_xf.pos - prev_sent).length() > 1.5 && self.pending_sub_positions.len() < 3 {
                    self.pending_sub_positions.push(root_xf.pos.to_array());
                }
            }

            if !articulated {
                if let Some(rig) = self.rig.as_ref() {
                    let mut pose = rig.solve(root_xf, &self.dynamic.transforms);
                    pose.extend(client_tool_pose_in_doc(cd, model, &pose));
                    rig::write_pose(cd, &pose, None);
                }
            }

            // Check FallenPartsDestroyHeight.
            let anchored = matches!(cd.prop(root, "Anchored"), Some(Variant::Bool(true)));
            if root_xf.pos.y < p.fallen_height && !anchored {
                self.pending_died = true;
            }

            // Local FloorMaterial update (NotReplicated in Roblox).
            let floor_mat = match self.dynamic.floor_part.filter(|_| senses_floor(self.state) && self.dynamic.had_floor) {
                None => mech::MATERIAL_AIR,
                Some(fp) if cd.class_of(fp).as_deref() == Some("Terrain") => p
                    .terrain_material_under(
                        root_xf.pos - Vec3::Y * (self.shape.hip + self.shape.root_size.y * 0.5) + Vec3::Y * 0.1,
                    )
                    .and_then(|m| {
                        rustudio_engine::ltypes::LEnumItem::from_name(
                            "Material",
                            rustudio_core::terrain::material_name(m),
                        )
                    })
                    .map(|e| e.value)
                    .unwrap_or(256),
                Some(fp) => rustudio_render::scene::enum_u32(cd.prop(fp, "Material")).unwrap_or(256),
            };
            if floor_mat != self.floor_material {
                self.floor_material = floor_mat;
                let fm_key = ustr("FloorMaterial");
                if let Some(inst) = cd.dom.get_by_ref_mut(humanoid) {
                    inst.properties.insert(
                        fm_key,
                        Variant::Enum(rbx_dom_weak::types::Enum::from_u32(floor_mat)),
                    );
                }
                cd.mark_prop(humanoid, fm_key);
                floor_changed_doc = true;
            }

            // Collect touches: client-side Touched/TouchEnded + wire-ref-only ToHost::ClientTouch.
            let mut now_touches = p.humanoid_touching(model);
            now_touches.retain(|&(a, b)| can_touch(cd, a) && can_touch(cd, b));
            for &(a, b) in now_touches.difference(&self.touch_pairs) {
                self.pending_client_touches.push((a, b, true));
            }
            for &(a, b) in self.touch_pairs.difference(&now_touches) {
                self.pending_client_touches.push((a, b, false));
            }
            let mut now_wire_pairs: FxHashSet<(Ref, Ref)> = FxHashSet::default();
            for &(a, b) in &now_touches {
                if let (Some(&wa), Some(&wb)) = (s.map.c2s.get(&a), s.map.c2s.get(&b)) {
                    now_wire_pairs.insert((wa, wb));
                }
            }
            for &(wa, wb) in now_wire_pairs.difference(&self.sent_wire_touch_pairs) {
                self.pending_wire_touches.push(wire::ClientTouchEdge {
                    char_part: wa,
                    other_part: wb,
                    began: true,
                });
            }
            for &(wa, wb) in self.sent_wire_touch_pairs.difference(&now_wire_pairs) {
                self.pending_wire_touches.push(wire::ClientTouchEdge {
                    char_part: wa,
                    other_part: wb,
                    began: false,
                });
            }
            self.touch_pairs = now_touches;
            self.sent_wire_touch_pairs = now_wire_pairs;

            // Solve external welded assemblies (ClientJoints) atomically after character pose.
            s.client_joints.set_own_root(Some(root));
            s.client_joints.solve(cd, &s.map.c2s);

            // Overlay live velocities/spins/states immediately for PostSimulation & Heartbeat.
            let own_motion = s.client_sim.own_motion(&s.map.c2s);
            if let Some(w) = s.client.as_mut().and_then(|c| c.world.as_mut()) {
                for &pr in &own {
                    w.velocities.insert(pr, com_vel);
                }
                for (r, m) in &own_motion {
                    w.velocities.insert(*r, m.0);
                }
                w.humanoid_states.insert(humanoid, self.state.enum_name());
            }
            if w_ang != Vec3::ZERO {
                rustudio_physics::physics::live::overlay_spins(
                    cd_id,
                    own.iter().copied().map(|pr| (pr, (w_ang, root_xf.pos))),
                );
            }
            if !own_motion.is_empty() {
                rustudio_physics::physics::live::overlay_spins(
                    cd_id,
                    own_motion.into_iter().map(|(r, m)| (r, (m.1, m.2))),
                );
            }
            s.client_sim_stepped_pre = true;
        }
        game.pose_client_rejoined();
        if floor_changed_doc {
            let h_ref = self.humanoid;
            game.with_side(Side::Client, |rt, _, _| {
                rt.notify_prop(h_ref, "FloorMaterial");
                rt.dispatch();
            });
        }
        for (r, old, below) in client_fallen_signals {
            game.with_side(Side::Client, |rt, _, _| rt.notify_parent(r, old, Ref::none(), below));
        }
        true
    }

    /// Overlays the client-owned character's authoritative Humanoid state into
    /// `phase.state_names` (so `finish_one_client` never clobbers it with stale
    /// host state) and filters duplicate host touch echoes for the local character.
    pub(super) fn overlay_into_phase(
        &self,
        game: &Game,
        phase: &mut ServerPhase,
    ) -> Option<(Ref, Option<&'static str>)> {
        if !self.is_active() {
            return None;
        }
        let s = game.play.as_ref()?;
        let cd = s.other_doc.as_ref()?;
        // Remove host-echoed touches involving our own locally simulated character
        // since `flush_client_events` already delivered local touches directly.
        if !phase.part_touches.is_empty() {
            phase.part_touches.retain(|t| {
                let a_own = s.map.s2c.get(&t.a).is_some_and(|&cr| cd.is_ancestor(self.model, cr));
                let b_own = s.map.s2c.get(&t.b).is_some_and(|&cr| cd.is_ancestor(self.model, cr));
                !(a_own || b_own)
            });
        }
        let &wire_hum = s.map.c2s.get(&self.humanoid)?;
        let prev = phase.state_names.insert(wire_hum, self.state.enum_name());
        Some((wire_hum, prev))
    }

    /// Flushes queued local character touches and Humanoid events into the
    /// client VM before `PostSimulation` / `Heartbeat`.
    pub(super) fn flush_client_events(&mut self, game: &mut Game) {
        if !self.is_active() {
            return;
        }
        let touches = std::mem::take(&mut self.pending_client_touches);
        let events = std::mem::take(&mut self.pending_hum_events);
        if touches.is_empty() && events.is_empty() {
            return;
        }
        if let Some(s) = game.play.as_mut() {
            s.client_touches.extend(touches);
        }
        if !events.is_empty() {
            game.with_side(Side::Client, |rt, _, _| {
                ServerPhase::fire_humanoid_list(events.iter(), rt, None, false);
                rt.dispatch();
            });
        }
    }

    /// Whether the client's DataModel has the root away from where this
    /// simulation last left it: a script moved it.
    fn script_moved_root(&self, cur: &Xform) -> bool {
        self.last_root.is_some_and(|last| {
            (cur.pos - last.pos).length() > 1e-4 || !(cur.rot - last.rot).abs_diff_eq(Mat3::ZERO, 1e-4)
        })
    }

    /// Applies `CameraRelative` (shift-lock / first-person) yaw directly to the
    /// client-owned `HumBody` + `cd` + `ClientJoints` after `RenderStepped`.
    pub(super) fn apply_camera_yaw(&mut self, game: &mut Game, cam_yaw: f32) {
        if !self.is_active() || !cam_yaw.is_finite() {
            return;
        }
        if matches!(
            self.state,
            State::Dead | State::Seated | State::PlatformStanding | State::Ragdoll | State::Physics
        ) {
            return;
        }
        let turned = {
            let Some(s) = game.play.as_mut() else { return };
            if !s.camera_relative {
                return;
            }
            let Some(cd) = s.other_doc.as_mut() else { return };
            let auto_rotate = !matches!(cd.prop(self.humanoid, "AutoRotate"), Some(Variant::Bool(false)));
            let sit = matches!(cd.prop(self.humanoid, "Sit"), Some(Variant::Bool(true)));
            let eval_sm = !matches!(cd.prop(self.humanoid, "EvaluateStateMachine"), Some(Variant::Bool(false)));
            if !auto_rotate || sit || !eval_sm {
                return;
            }
            let Some(p) = s.client_sim.physics_mut() else { return };
            // A script moved the character since the solve (PostSimulation,
            // Heartbeat, a render step…): it turns where it was put.
            if let Some(cur_xf) = xform_of(cd, self.root).filter(|cur| self.script_moved_root(cur)) {
                p.teleport_humanoid(self.model, &cur_xf);
                self.last_root = Some(cur_xf);
            }
            let Some((root_xf, _, _)) = p.humanoid_root_shown(self.model) else { return };
            let facing = -root_xf.rot.z_axis;
            if facing.x.abs() + facing.z.abs() < 1e-4 {
                return;
            }
            let delta = rustudio_physics::humanoid::wrap(
                cam_yaw - rustudio_physics::humanoid::yaw_of_look(facing),
            );
            if delta.abs() < 1e-6 {
                return;
            }
            p.turn_humanoid(self.model, delta);
            let new_xf = Xform {
                pos: root_xf.pos,
                rot: Mat3::from_rotation_y(delta) * root_xf.rot,
            };
            self.last_root = Some(new_xf);
            if let Some(rig) = self.rig.as_ref() {
                let mut pose = rig.solve(new_xf, &self.dynamic.transforms);
                pose.extend(client_tool_pose_in_doc(cd, self.model, &pose));
                rig::write_pose(cd, &pose, None);
            }
            s.client_joints.set_own_root(Some(self.root));
            s.client_joints.solve(cd, &s.map.c2s);
            true
        };
        if turned {
            game.pose_client_rejoined();
        }
    }

    /// Sends authoritative `ToHost::CharacterPose` and `ToHost::ClientTouch`
    /// packets to the Host when state/pose/touches changed.
    pub(super) fn send_to_host(&mut self, game: &mut Game, link: &GuestLink) -> Result<(), String> {
        if !self.is_active() {
            return Ok(());
        }
        let Some(s) = game.play.as_ref() else { return Ok(()) };
        let Some(p) = s.client_sim.physics() else { return Ok(()) };
        let Some((root_xf, v_root, w_ang)) = p.humanoid_root_shown(self.model) else {
            return Ok(());
        };
        let com_vel = p.humanoid_com_velocity(self.model).unwrap_or(v_root);
        let articulated = p.is_humanoid_articulated(self.model);

        let moved = match self.last_sent_pose {
            None => true,
            Some((prev_xf, prev_v, prev_w, prev_st)) => {
                (root_xf.pos - prev_xf.pos).length() > 1e-4
                    || !(root_xf.rot - prev_xf.rot).abs_diff_eq(Mat3::ZERO, 1e-4)
                    || (com_vel - prev_v).length() > 1e-3
                    || (w_ang - prev_w).length() > 1e-3
                    || self.state != prev_st
                    || !self.pending_state_changes.is_empty()
                    || self.pending_running_speed.is_some()
                    || self.pending_move_event.is_some()
                    || self.pending_died
                    || articulated
            }
        };

        if moved {
            let limb_poses = if articulated {
                s.other_doc
                    .as_ref()
                    .map(|cd| {
                        cd.dom
                            .descendants_of(self.model)
                            .filter(|i| doc::is_a(&i.class, "BasePart") && i.referent() != self.root)
                            .filter_map(|i| {
                                let cr = i.referent();
                                let &wr = s.map.c2s.get(&cr)?;
                                let xf = xform_of(cd, cr)?;
                                Some((wr, xf))
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let died = std::mem::take(&mut self.pending_died);
            let pose_msg = wire::CharacterPose {
                character: self.wire_model,
                epoch: self.epoch,
                root_pose: root_xf,
                linear_velocity: com_vel.to_array(),
                angular_velocity: w_ang.to_array(),
                state: self.state,
                state_changes: std::mem::take(&mut self.pending_state_changes),
                running_speed: self.pending_running_speed.take(),
                move_event: self.pending_move_event.take(),
                limb_poses,
                died,
                sub_positions: std::mem::take(&mut self.pending_sub_positions),
            };
            link.send_with_host_wake(ToHost::CharacterPose(Box::new(pose_msg)), false, died)?;
            self.last_sent_pose = Some((root_xf, com_vel, w_ang, self.state));
            self.last_sent_pos = Some(root_xf.pos);
        }

        if !self.pending_wire_touches.is_empty() {
            let edges = std::mem::take(&mut self.pending_wire_touches);
            link.send_with_host_wake(ToHost::ClientTouch(edges), false, false)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirty_char_sim(sim: &mut ClientCharSim, carried_part: Ref, model: Ref, root: Ref) {
        sim.mode = wire::CharOwnerMode::ClientOwned;
        sim.epoch = 1;
        sim.model = model;
        sim.root = root;
        sim.active = true;
        sim.carried.insert(carried_part);
        sim.pending_died = true;
        sim.pending_running_speed = Some(16.0);
        sim.pending_move_event = Some((State::Climbing, 5.0));
        sim.pending_hum_events.push(HumPhaseEvents {
            client_idx: 0,
            state_changes: vec![(State::Running, State::Jumping)],
            seat_change: None,
            move_event: None,
            running_speed: None,
            floor_notifications: Vec::new(),
            humanoid_server: None,
            seat_server: None,
        });
        sim.pending_client_touches.push((root, carried_part, true));
        sim.pending_state_changes.push((State::Running, State::Jumping));
        sim.pending_sub_positions.push([1.0, 2.0, 3.0]);
        sim.queued_jump = true;
        sim.queued_forced_state = Some("Seated".into());
        sim.queued_move_target = Some(Vec3::new(10.0, 0.0, 10.0));
        sim.seat = Some(carried_part);
        sim.unseat_grace = 3;
    }

    fn assert_sim_clean(sim: &ClientCharSim) {
        assert!(!sim.pending_died);
        assert!(sim.pending_running_speed.is_none());
        assert!(sim.pending_move_event.is_none());
        assert!(sim.pending_hum_events.is_empty());
        assert!(sim.pending_client_touches.is_empty());
        assert!(sim.pending_wire_touches.is_empty());
        assert!(sim.pending_state_changes.is_empty());
        assert!(sim.pending_sub_positions.is_empty());
        assert!(sim.pending_impulses.is_empty());
        assert!(!sim.queued_jump);
        assert!(sim.queued_forced_state.is_none());
        assert!(sim.queued_move_target.is_none());
        assert!(sim.carried.is_empty());
        assert!(sim.seat.is_none());
        assert_eq!(sim.unseat_grace, 0);
    }

    #[test]
    fn apply_grant_tears_down_pending_state_and_carried_skip_on_server_owned_and_model_swap() {
        let mut game = Game::new(None);
        game.default_player_scripts = false;
        game.start_play_joined();

        let carried_a = Ref::new();
        let carried_b = Ref::new();
        let model_a = Ref::new();
        let root_a = Ref::new();
        let wire_model_b = Ref::new();
        let wire_root_b = Ref::new();
        let client_model_b = Ref::new();
        let client_root_b = Ref::new();

        {
            let s = game.play.as_mut().unwrap();
            if let Some(cd) = s.other_doc.as_mut() {
                s.client_sim.ensure_world_for_character(
                    cd,
                    &s.map.c2s,
                    rustudio_core::collision_groups::shared(),
                    None,
                );
            }
            s.map.s2c.insert(wire_model_b, client_model_b);
            s.map.s2c.insert(wire_root_b, client_root_b);
            let p = s.client_sim.physics_mut().expect("client physics");
            p.skip.insert(carried_a);
            p.skip.insert(carried_b);
        }

        // 1. ServerOwned handoff must clear pending_died, queued events, and p.skip for carried parts.
        let mut sim = ClientCharSim::default();
        dirty_char_sim(&mut sim, carried_a, model_a, root_a);
        sim.apply_grant(
            &mut game,
            wire::CharacterGrant {
                character: Ref::none(),
                root: Ref::none(),
                epoch: 2,
                mode: wire::CharOwnerMode::ServerOwned,
                pose: Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
                linear_velocity: [0.0; 3],
                angular_velocity: [0.0; 3],
                state: State::Running,
                snap_pose: true,
            },
        );
        assert_sim_clean(&sim);
        assert!(
            !game.play.as_ref().unwrap().client_sim.physics().unwrap().skip.contains(&carried_a),
            "ServerOwned handoff must remove carried parts from client physics skip set"
        );

        // 2. Character model swap (ClientOwned -> new ClientOwned model) must clear the same state.
        dirty_char_sim(&mut sim, carried_b, model_a, root_a);
        sim.apply_grant(
            &mut game,
            wire::CharacterGrant {
                character: wire_model_b,
                root: wire_root_b,
                epoch: 3,
                mode: wire::CharOwnerMode::ClientOwned,
                pose: Xform { pos: Vec3::new(0.0, 5.0, 0.0), rot: Mat3::IDENTITY },
                linear_velocity: [0.0; 3],
                angular_velocity: [0.0; 3],
                state: State::Running,
                snap_pose: true,
            },
        );
        assert_sim_clean(&sim);
        assert_eq!(sim.model, client_model_b);
        assert_eq!(sim.root, client_root_b);
        assert!(
            !game.play.as_ref().unwrap().client_sim.physics().unwrap().skip.contains(&carried_b),
            "model swap must remove previous carried parts from client physics skip set"
        );

        game.stop_play(&mut ());
    }
}
