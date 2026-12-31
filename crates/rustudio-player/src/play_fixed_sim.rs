//! Play under fixed simulation (Workspace.UseFixedSimulation, and every
//! AuthorityMode Server place: rustudio_core::authority, fixed_sim.rs).
//!
//! Each rendered frame runs `k` whole 1/60 s simulation frames
//! (`FixedSim::advance`, at most 4). Studio 0.749's order (measured), on
//! Play's split frame (the world's last step runs as a job and its frame
//! ends at the next display boundary, play.rs `step_play`):
//!
//! - k ≥ 1: PreAnimation(k/60), Stepped, PreSimulation(k/60); then for
//!   each simulation frame f: the BindToAnimation callbacks (server, then
//!   client), the Animators (1/60), stepHumanoid (`hum_pre(1/60)`) and the
//!   other Humanoids, the BindToSimulation callbacks (server, then
//!   client), the pose, and exactly four 240 Hz world ticks (inline for all
//!   but the last frame, which runs as today's job); after the join
//!   PostSimulation(k/60) and Heartbeat(the rendered frame).
//! - k = 0: no PreAnimation, PreSimulation, world step or PostSimulation:
//!   Heartbeat, the scripts' step and replication only (and the client's
//!   RenderStepped / PreRender).
//!
//! Classic places never come here.

use super::*;
use rustc_hash::FxHashMap;
use rustudio_engine::prediction::{self, InstanceMisprediction, PartPhysicsState};
use rustudio_engine::runtime::BindKind;
use rustudio_engine::runtime::domains::anim::anim_tracks;
use sa_physics::{ClientPhysics, ControllerState};

/// The local latency harness must retain both the confirmed frame and the
/// client head, and be able to rebuild every intermediate frame after a
/// correction. Otherwise truncating stale predictions leaves a hole in the
/// history, or the oldest server frame is evicted before it can be read.
pub(super) fn supported_latency(frames: u32) -> u32 {
    frames.min(mech::SA_MAX_RESIM_FRAMES).min((mech::SA_HISTORY_FRAMES - 1) as u32)
}

/// Authoritative server state of one predicted instance at a given sim frame
/// (buffered in `PlaySession::sa_server_snapshots` when `sa_latency_frames > 0`).
#[derive(Clone)]
pub(super) struct ServerInstAuth {
    pub props: FxHashMap<rbx_dom_weak::Ustr, Variant>,
    pub attrs: Option<rbx_dom_weak::types::Attributes>,
    pub physics: Option<PartPhysicsState>,
}

/// Authoritative server state snapshot stamped with `frame`.
#[derive(Clone)]
pub(super) struct ServerAuthFrame {
    pub frame: u64,
    pub instances: FxHashMap<Ref, ServerInstAuth>,
    pub controllers: FxHashMap<Ref, ControllerState>,
}

/// Plan built before `replicate()` so mispredictions are evaluated against
/// client predicted state before server replication overwrites it.
pub(super) struct SaReconcilePlan {
    pub(super) server_frame: u64,
    pub(super) client_frame: u64,
    pub(super) reports: Vec<InstanceMisprediction>,
    /// When `sa_latency_frames > 0` and prediction matched `server_frame`,
    /// preserves the client's ahead-of-server predicted state across
    /// `replicate()` so non-mispredicted instances do not snap backwards.
    pub(super) preserve_client_head: bool,
    pub(super) rewind: Option<ServerAuthFrame>,
}

fn restore_props(doc: &mut Document, r: Ref, props: &FxHashMap<rbx_dom_weak::Ustr, Variant>) {
    for (&key, value) in props {
        if doc.dom.get_by_ref(r).is_some_and(|i| i.properties.get(&key) != Some(value)) {
            doc.set_prop_live(r, key, value.clone());
        }
    }
}

impl PlaySession {
    // A network slot on the host is a filtered replica. The guest owns
    // the prediction history and advances its own solver.
    pub(super) fn network_proxy(&self) -> bool {
        self.client.as_ref().and_then(|c| c.world.as_ref()).is_some_and(|w| w.play_peer.is_some())
    }

    // These phases do not run Lua. Lend the client world its document just
    // as with_side does, keeping the per-client physics/input buffers in place.
    fn predict_client_frame(&mut self, frame: u64, before_binds: bool) {
        let Some(client) = self.client.as_mut() else { return };
        let Some(w) = client.world.as_mut() else { return };
        let Some(doc) = self.other_doc.take() else { return };
        w.doc = Some(doc);
        if before_binds {
            let input = self.sa_client_inputs.back().filter(|(f, _)| *f == frame).map(|(_, i)| i);
            ClientPhysics::begin(&mut self.sa_physics, w, input, Some((&self.physics, &self.map)));
        } else {
            ClientPhysics::finish(&mut self.sa_physics, &client.runtime, w, frame);
        }
        self.other_doc = w.doc.take();
    }
}

impl Game {
    /// Sets simulated Server Authority network latency in 60 Hz simulation
    /// frames (0 = local Play Solo loopback; > 0 = client runs ahead of the
    /// server's confirmed frame with snapshot history, rollback & forward
    /// resimulation). Delays beyond the replay window use its maximum.
    pub fn set_sa_latency_frames(&mut self, frames: u32) {
        let Some(s) = self.play.as_mut() else { return };
        let frames = supported_latency(frames);
        if s.sa_latency_frames == frames { return; }
        s.sa_latency_frames = frames;
        s.sa_physics = None;
        s.sa_input_queue.clear();
        s.sa_server_snapshots.clear();
        for slot in s.client_slots.iter_mut().flatten() {
            slot.sa_physics = None;
            slot.sa_input_queue.clear();
            slot.sa_server_snapshots.clear();
        }
    }

    /// The simulation part of a rendered frame under fixed simulation, from
    /// where `step_play` would start the world's step. `k` frames are due;
    /// `first` is the number of the first of them.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn step_fixed_frames(
        &mut self,
        host: &mut dyn GameHost,
        keyboard: &PlayKeyboard,
        display_keys: &mut Option<PlayKeys>,
        mode: RunMode,
        dt: f32,
        realtime: bool,
        k: u32,
        first: u64,
    ) {
        if k == 0 {
            // Nothing simulated: Heartbeat, scripts and replication only.
            let input = PlayFrameInput {
                mode, dt, realtime, humanoids: Vec::new(), local_input_edge: self.play_input_pose_due,
                sim_frames: Some(0), earlier: StepResult::default(),
            };
            let keys = display_keys.get_or_insert_with(|| self.capture_play_keys(keyboard));
            self.finish_play_tick(host, input, StepResult::default(), keys);
            return;
        }
        let step = 1.0 / rustudio_core::mech::SIM_HZ as f32;
        let sim_dt = k as f32 * step;
        let client_count = self.play.as_ref().map_or(0, |s| s.client_count);
        {
            let _s = rustudio_core::bench::scope("p2a_lua_pre");
            if mode == RunMode::Play && !studio_path() {
                for idx in 0..client_count {
                    self.swap_client(idx);
                    self.hum_face_camera();
                }
            }
            // PreAnimation, then Stepped and PreSimulation, once per rendered
            // frame with the frames' time (measured in Studio 0.749); the Animators step per
            // simulation frame below.
            self.lua_pre_physics(mode, sim_dt, 0);
            self.lua_pre_physics(mode, sim_dt, 1);
        }
        let mut earlier = StepResult::default();
        let mut carried: HashMap<usize, hum_glue::HumFrameOut> = HashMap::default();
        let server_authority = self.play.as_ref().is_some_and(|s| s.authority.server) && mode == RunMode::Play;
        let delayed = server_authority && self.play.as_ref().is_some_and(|s| s.sa_latency_frames > 0);
        for i in 0..k {
            let frame = first + u64::from(i);
            let last = i + 1 == k;
            if server_authority {
                let _s = rustudio_core::bench::scope("p2_input_stream");
                for idx in 0..client_count {
                    self.swap_client(idx);
                    self.copy_inputs(frame);
                }
            }
            {
                let _s = rustudio_core::bench::scope("p2_sim_binds");
                self.sim_binds_both(mode, BindKind::Animation, frame);
                if server_authority {
                    for idx in 0..client_count {
                        self.swap_client(idx);
                        self.take_server_jumps();
                    }
                } else if mode == RunMode::Play && i == 0 {
                    for idx in 0..client_count {
                        self.swap_client(idx);
                        self.sync_client_animator_tracks(true);
                    }
                }
                self.step_animators(mode, step);
            }
            if delayed {
                for idx in 0..client_count {
                    self.swap_client(idx);
                    let s = self.play.as_mut().unwrap();
                    if !s.network_proxy() { s.predict_client_frame(frame, true); }
                }
            }
            self.sync_script_characters();
            let sc = rustudio_core::bench::scope("p2_character");
            let mut hum_outs: Vec<(usize, hum_glue::HumFrameOut)> = Vec::new();
            if mode == RunMode::Play {
                let _s = rustudio_core::bench::scope("p2_player_humanoid");
                if let Some(s) = self.play.as_mut() {
                    s.physics.clear_client_movers();
                }
                for idx in 0..client_count {
                    self.swap_client(idx);
                    if !server_authority {
                        self.replicate_owner_props(true);
                    }
                    if self.play_has_character()
                        && !self.play.as_ref().is_some_and(|s| s.map.gameplay_paused())
                    {
                        hum_outs.push((idx, self.hum_pre(step)));
                    }
                }
            }
            {
                let _s = rustudio_core::bench::scope("p2_npc_pre");
                self.npc_pre(step);
            }
            {
                let _s = rustudio_core::bench::scope("p2_sim_binds");
                self.sim_binds_both(mode, BindKind::Simulation, frame);
            }
            if server_authority {
                for idx in 0..client_count {
                    self.swap_client(idx);
                    self.capture_client_prediction(frame);
                }
            }
            if !hum_outs.is_empty() {
                let _s = rustudio_core::bench::scope("p2_client_writes");
                if let Some(s) = self.play.as_mut() {
                    s.physics.clear_client_movers();
                }
                for (idx, out) in &mut hum_outs {
                    self.swap_client(*idx);
                    if let Some(model) = self.play.as_ref().and_then(|s| s.character.as_ref()).map(|c| c.model) {
                        let seq = self.hum_client_writes(model);
                        out.control_seq = out.control_seq.max(seq);
                    }
                }
                for &(idx, _) in &hum_outs {
                    self.swap_client(idx);
                    self.hum_sim_root_writes();
                }
            }
            self.sim_frame_sync();
            if !hum_outs.is_empty() {
                for &(idx, _) in &hum_outs {
                    self.swap_client(idx);
                    self.hum_roots_seen();
                }
                let _pose = rustudio_core::bench::scope("p2_humanoid_pose");
                for &(idx, _) in &hum_outs {
                    self.swap_client(idx);
                    self.hum_pose();
                }
            }
            {
                let _pose = rustudio_core::bench::scope("p2_npc_pose");
                self.npc_pose();
                self.server_pose_rigs();
            }
            drop(sc);
            self.sync_touch_interest();
            if !last {
                // An earlier simulation frame: its world ticks now, on this
                // thread, and its poses published for the next frame's
                // callbacks to read.
                let _sc = rustudio_core::bench::scope("p3_physics_step");
                let result = {
                    let s = self.play.as_mut().expect("playing");
                    s.physics.set_realtime(realtime);
                    s.physics.step(&mut self.doc, step)
                };
                self.set_both_sim_frames(frame + 1);
                self.npc_post();
                self.server_pose_rigs();
                for (idx, mut o) in hum_outs {
                    self.swap_client(idx);
                    self.hum_post(&mut o);
                    if let Some(c) = carried.remove(&idx) {
                        o.absorb_earlier(c);
                    }
                    carried.insert(idx, o);
                }
                if delayed {
                    // A catch-up frame also has a distinct post-physics state.
                    // Confirm it before the next pair of script callbacks.
                    for idx in 0..client_count {
                        self.swap_client(idx);
                        if let Some(plan) = self.detect_sa_mispredictions() {
                            self.apply_sa_rollback_and_resim(plan);
                        }
                    }
                }
                earlier.moved.extend(result.moved);
                earlier.touches.extend(result.touches);
                earlier.fallen.extend(result.fallen);
                continue;
            }
            // Merge carried earlier-subframe transitions for each client.
            let mut merged: Vec<(usize, hum_glue::HumFrameOut)> = Vec::with_capacity(hum_outs.len() + carried.len());
            for (idx, mut o) in hum_outs {
                if let Some(c) = carried.remove(&idx) {
                    o.absorb_earlier(c);
                }
                merged.push((idx, o));
            }
            for (idx, c) in carried.drain() {
                merged.push((idx, c));
            }
            let sc = rustudio_core::bench::scope("p3_physics_step");
            let input = PlayFrameInput {
                mode, dt, realtime, humanoids: merged, local_input_edge: self.play_input_pose_due,
                sim_frames: Some(k), earlier: std::mem::take(&mut earlier),
            };
            let s = self.play.as_mut().expect("playing");
            let mut physics = s.physics.0.take().expect("physics is ready");
            physics.set_realtime(realtime);
            let queued = if realtime {
                let skip = physics.skip.clone();
                physics.start_frame(&mut self.doc, step).map(|job| (job, skip))
            } else {
                Err(physics)
            };
            match queued {
                Ok((job, skip)) => {
                    s.pending_frame = Some(PendingPlayFrame {
                        input, job: Some(job), ready: None, deferred_dt: 0.0, skip,
                    });
                    self.set_both_sim_frames(frame + 1);
                    self.shown_front();
                }
                Err(mut physics) => {
                    let result = physics.step(&mut self.doc, step);
                    s.physics.0 = Some(physics);
                    drop(sc);
                    self.set_both_sim_frames(frame + 1);
                    let keys = display_keys.get_or_insert_with(|| self.capture_play_keys(keyboard));
                    self.finish_play_tick(host, input, result, keys);
                }
            }
        }
    }

    /// Server Authority: the client's inputs, ControlStates and camera reach
    /// the server's copies before this simulation frame's callbacks
    /// (input_stream.rs), and the client learns which character it
    /// predicts (prediction.rs). When `sa_latency_frames > 0`, inputs are
    /// delayed into `sa_input_queue` and recorded in `sa_client_inputs` for
    /// forward resimulation replay.
    fn copy_inputs(&mut self, frame: u64) {
        // Network clients run the player scripts in the guest process. An
        // empty queue holds the last state, including the player's camera.
        #[cfg(not(target_arch = "wasm32"))]
        if network::input::consume(self, frame) { return; }
        // Replicate any server-declared ControlState fields (e.g. custom
        // AvatarAbilities fields like Interact/Carry) to the client's copy so
        // PlayerModule/InputSlots can write them without "unknown field".
        if let Some(schemas) = self.with_side(Side::Server, |rt, _, _| {
            rustudio_engine::runtime::domains::world::controls::export_schemas(&rt.lua)
        }) {
            if !schemas.is_empty() {
                self.with_side(Side::Client, |rt, _, map| {
                    rustudio_engine::runtime::domains::world::controls::import_schemas(&rt.lua, &schemas, &map.s2c);
                });
            }
        }
        let input = self.with_side(Side::Client, |rt, _, _| {
            rustudio_engine::input_stream::collect_client(&rt.lua, frame).map_err(|e| {
                if let Some(mut w) = rt.world_mut() {
                    w.output.push((Level::Warn, format!("Server Authority input: {}", rustudio_engine::runtime::describe_error(&e))));
                }
            })
        });
        let Some(Ok(input)) = input else { return };
        let Some(s) = self.play.as_mut() else { return };
        let player = s.player;
        let hrp = s.character.as_ref().and_then(|c| s.map.s2c.get(&c.rig.root).copied());
        if let Some(w) = s.client.as_mut().and_then(|c| c.world.as_mut()) {
            if w.predicted.character.map(|c| c.0) != hrp {
                let now = w.time;
                w.predicted.character = hrp.map(|h| (h, now));
            }
        }
        // Record client input for resimulation replay.
        if let Some(pos) = s.sa_client_inputs.iter().position(|(f, _)| *f == frame) {
            s.sa_client_inputs[pos].1 = input.clone();
        } else {
            s.sa_client_inputs.push_back((frame, input.clone()));
            while s.sa_client_inputs.len() > mech::SA_HISTORY_FRAMES {
                s.sa_client_inputs.pop_front();
            }
        }
        let latency = u64::from(s.sa_latency_frames);
        let to_apply: Vec<rustudio_engine::input_stream::InputFrame> = if latency == 0 {
            vec![input]
        } else {
            s.sa_input_queue.push_back((frame + latency, input));
            let mut due = Vec::new();
            while s.sa_input_queue.front().is_some_and(|(at, _)| *at <= frame) {
                if let Some((_, inp)) = s.sa_input_queue.pop_front() {
                    due.push(inp);
                }
            }
            due
        };
        if to_apply.is_empty() {
            return;
        }
        self.with_side(Side::Server, |rt, _, map| {
            for inp in &to_apply {
                if let Err(e) = rustudio_engine::input_stream::apply_server(&rt.lua, inp, &map.c2s, player) {
                    if let Some(mut w) = rt.world_mut() {
                        w.output.push((Level::Warn, format!("Server Authority input: {}", rustudio_engine::runtime::describe_error(&e))));
                    }
                }
            }
            rt.dispatch();
        });
    }

    /// Capture a delayed client's post-physics state. In local loopback
    /// the shared step runs later, so also save the pre-step server CFrames.
    fn capture_client_prediction(&mut self, frame: u64) {
        if self.play.as_ref().is_some_and(PlaySession::network_proxy) { return; }
        if let Some(s) = self.play.as_mut().filter(|s| s.sa_latency_frames > 0) {
            s.predict_client_frame(frame, false);
            s.sa_client_frame = frame;
            s.sa_stepped = true;
            return;
        }
        let mut pre_cframes = HashMap::default();
        let snap = self.with_side(Side::Client, |rt, _, map| {
            let mut w = rt.world_mut()?;
            let snap = prediction::capture_snapshot(&w, frame);
            let refs: Vec<Ref> = snap.instances.keys().filter_map(|c| map.c2s.get(c).copied()).collect();
            w.predicted.push_snapshot(snap);
            Some(refs)
        });
        if let Some(Some(server_refs)) = snap {
            for sr in server_refs {
                if let Some(xf) = rustudio_render::scene::xform_of(&self.doc, sr) {
                    pre_cframes.insert(sr, xf);
                }
            }
        }
        if let Some(s) = self.play.as_mut() {
            s.sa_pre_physics_cframes = pre_cframes;
            s.sa_client_frame = frame;
            s.sa_stepped = true;
        }
    }

    /// Evaluates mispredictions on all predicted client instances against the
    /// authoritative server state BEFORE `replicate()` overwrites client state
    ///.
    pub(super) fn detect_sa_mispredictions(&mut self) -> Option<SaReconcilePlan> {
        let (client_frame, latency, stepped) = {
            let s = self.play.as_mut()?;
            if s.network_proxy() { return None; }
            (s.sa_client_frame, u64::from(s.sa_latency_frames), std::mem::take(&mut s.sa_stepped))
        };
        if !stepped {
            let s = self.play.as_ref()?;
            return (latency > 0).then_some(SaReconcilePlan {
                server_frame: s.sa_confirmed_frame, client_frame, reports: Vec::new(),
                preserve_client_head: false, rewind: None,
            });
        }
        // When `latency > 0`, capture the server's authoritative state for
        // `client_frame` into the latency ring buffer so that `latency` frames
        // later the client compares its historical snapshot at `server_frame`
        // against the server's exact state at `server_frame` (not the future!).
        if latency > 0 {
            let head = self.play.as_ref()?.client.as_ref()?.world.as_ref()?.predicted.snapshot_at(client_frame)?;
            let auth_now = self.capture_server_auth_frame(client_frame, head);
            let s = self.play.as_mut()?;
            s.sa_server_snapshots.push_back(auth_now);
            while s.sa_server_snapshots.len() > mech::SA_HISTORY_FRAMES {
                s.sa_server_snapshots.pop_front();
            }
        }
        // No matching server frame during pipeline warmup. In particular
        // frame zero isn't confirmed until we have run `latency` more frames.
        let server_frame = client_frame.saturating_sub(latency);
        let buffered_server = if latency > 0 {
            let s = self.play.as_mut()?;
            if client_frame < latency || s.sa_server_snapshots.front().is_none_or(|f| f.frame != server_frame) {
                return Some(SaReconcilePlan {
                    server_frame: s.sa_confirmed_frame,
                    client_frame,
                    reports: Vec::new(),
                    preserve_client_head: true,
                    rewind: None,
                });
            }
            s.sa_server_snapshots.pop_front()
        } else {
            None
        };
        let s = self.play.as_ref()?;
        let snap = s.client.as_ref()?.world.as_ref()?.predicted.snapshot_at(server_frame)?;
        let attrs_key = ustr("Attributes");
        let lv_key = ustr("AssemblyLinearVelocity");
        let av_key = ustr("AssemblyAngularVelocity");
        let mut reports = Vec::new();
        for (&c_ref, pred_snap) in &snap.instances {
            if let Some(auth_frame) = &buffered_server {
                let Some(auth) = auth_frame.instances.get(&c_ref) else { continue };
                if let Some(rep) = prediction::diff_instance(
                    c_ref,
                    pred_snap,
                    &auth.props,
                    auth.attrs.as_ref(),
                    auth.physics.as_ref(),
                ) {
                    reports.push(rep);
                }
                continue;
            }
            let Some(&s_ref) = s.map.c2s.get(&c_ref) else { continue };
            let Some(s_inst) = self.doc.dom.get_by_ref(s_ref) else { continue };
            let auth_attrs = match s_inst.properties.get(&attrs_key) {
                Some(Variant::Attributes(a)) => Some(a),
                _ => None,
            };
            let auth_physics = prediction::part_cframe(&self.doc, s_inst).map(|cf| {
                let (lin, ang) = s.physics.part_motion(s_ref).unwrap_or_default();
                PartPhysicsState::from_cframe_vel(&cf, lin, ang)
            });
            // In single-process 0-latency Play Solo, `s.physics.step` advances
            // the shared physics world AFTER `capture_client_prediction`. Add
            // that pure physics-step delta (post_xf - pre_xf) to `pred_snap`'s
            // physics so normal server-simulated walking/falling never falsely
            // mispredicts, while any script CFrame/velocity divergence DOES.
            let mut adj_pred;
            let pred_ref = if let (Some(pp), Some(ap), Some(pre_xf)) = (
                pred_snap.physics.as_ref(),
                auth_physics.as_ref(),
                s.sa_pre_physics_cframes.get(&s_ref),
            ) {
                let dp = ap.pos - pre_xf.pos;
                let drot = ap.rot * pre_xf.rot.transpose();
                let mut p = pp.clone();
                p.pos += dp;
                p.rot = drot * p.rot;
                if !pred_snap.props.contains_key(&lv_key) {
                    p.lin_vel = ap.lin_vel;
                }
                if !pred_snap.props.contains_key(&av_key) {
                    p.ang_vel = ap.ang_vel;
                }
                adj_pred = pred_snap.clone();
                adj_pred.physics = Some(p);
                &adj_pred
            } else {
                pred_snap
            };
            if let Some(rep) = prediction::diff_instance_live(
                c_ref,
                pred_ref,
                &self.doc,
                s_inst,
                &s.map.s2c,
                auth_attrs,
                auth_physics.as_ref(),
            ) {
                reports.push(rep);
            }
        }
        let preserve_client_head = latency > 0 && reports.is_empty();
        let rewind = buffered_server.filter(|_| !reports.is_empty());
        Some(SaReconcilePlan { server_frame, client_frame, reports, preserve_client_head, rewind })
    }

    /// Captures the server's authoritative state for all predicted instances at `frame`.
    pub(super) fn capture_server_auth_frame(&self, frame: u64, snap: &prediction::FrameSnapshot) -> ServerAuthFrame {
        let mut instances = FxHashMap::with_capacity_and_hasher(snap.instances.len(), Default::default());
        let Some(s) = self.play.as_ref() else {
            return ServerAuthFrame { frame, instances, controllers: Default::default() };
        };
        let attrs_key = ustr("Attributes");
        let tags_key = ustr("Tags");
        let cf_key = ustr("CFrame");
        let mut controllers = FxHashMap::default();
        for (&c_ref, pred) in &snap.instances {
            let Some(&s_ref) = s.map.c2s.get(&c_ref) else { continue };
            let Some(s_inst) = self.doc.dom.get_by_ref(s_ref) else { continue };
            let mut props = FxHashMap::default();
            for (k, v) in &s_inst.properties {
                if *k == attrs_key || *k == tags_key || !prediction::is_predicted_prop(s_inst.class, *k) {
                    continue;
                }
                let mapped = match v {
                    Variant::Ref(r) if r.is_some() => {
                        Variant::Ref(s.map.s2c.get(r).copied().unwrap_or_else(Ref::none))
                    }
                    other => other.clone(),
                };
                props.insert(*k, mapped);
            }
            for (key, value) in prediction::implicit_properties(pred, &self.doc, s_inst) {
                let mapped = match value {
                    Variant::Ref(r) if r.is_some() => Variant::Ref(s.map.s2c.get(&r).copied().unwrap_or_else(Ref::none)),
                    other => other,
                };
                props.insert(key, mapped);
            }
            let attrs = match s_inst.properties.get(&attrs_key) {
                Some(Variant::Attributes(a)) => Some(a.clone()),
                _ => None,
            };
            let physics = prediction::part_cframe(&self.doc, s_inst).map(|cf| {
                if !s_inst.properties.contains_key(&cf_key) {
                    props.insert(cf_key, Variant::CFrame(cf));
                }
                let (lin, ang) = s.physics.part_motion(s_ref).unwrap_or_default();
                PartPhysicsState::from_cframe_vel(&cf, lin, ang)
            });
            if s_inst.class == "Humanoid" {
                if let Some(ctl) = s.physics.hums.by_model.get(&s_inst.parent()).and_then(|b| b.ctl.as_ref()) {
                    controllers.insert(c_ref, ControllerState {
                        hum: ctl.hum.clone(), had_floor: ctl.step.floor.is_some(),
                    });
                }
            }
            instances.insert(c_ref, ServerInstAuth { props, attrs, physics });
        }
        ServerAuthFrame { frame, instances, controllers }
    }

    /// Executes Studio's Aurora rollback & forward resimulation pipeline
    ///
    /// after `replicate()` has applied incoming server state.
    pub(super) fn apply_sa_rollback_and_resim(&mut self, plan: SaReconcilePlan) {
        let server_frame = plan.server_frame;
        let client_frame = plan.client_frame;
        let resim_frames = client_frame
            .saturating_sub(server_frame)
            .min(u64::from(mech::SA_MAX_RESIM_FRAMES));
        if !plan.reports.is_empty() {
            let rollback_time = (server_frame as f64) / mech::SIM_HZ;
            let resim_time = (resim_frames as f64) / mech::SIM_HZ;
            // 1. Apply authoritative values for every mispredicted instance
            //    (handles cases where server's property didn't change on server
            //    while client predicted a different value).
            let mut sim = self.play.as_mut().and_then(|s| s.sa_physics.take());
            self.with_side(Side::Client, |rt, _, _| {
                if let Some(auth) = &plan.rewind {
                    if let Some(mut w) = rt.world_mut() {
                        if resim_frames > 0 {
                            if let Some(snap) = w.predicted.snapshot_at(client_frame - resim_frames) {
                                anim_tracks::rewind_clocks(&rt.lua, snap);
                            }
                        }
                        for (&r, inst) in &auth.instances {
                            restore_props(w.dm(), r, &inst.props);
                        }
                        if let Some(sim) = &mut sim {
                            sim.rewind(&mut w, auth, resim_frames > 0);
                        }
                    }
                    for (&r, inst) in &auth.instances {
                        if let Some(attrs) = &inst.attrs {
                            for (key, value) in attrs.iter() {
                                rt.apply_attr(r, key, Some(value.clone()));
                            }
                        }
                    }
                    rt.dispatch();
                    return;
                }
                for rep in &plan.reports {
                    for (prop, diff) in &rep.properties {
                        if let Some(av) = &diff.authoritative {
                            rt.apply_prop(rep.inst, prop.as_str(), av.clone());
                        }
                    }
                    for (attr, diff) in &rep.attributes {
                        rt.apply_attr(rep.inst, attr, diff.authoritative.clone());
                    }
                }
                rt.dispatch();
            });
            // 2. Roll back speculative stitches created after `server_frame`
            //: reset counters, mark `rolled_back = true`,
            //    and temporarily set `Parent = nil` so they can be recycled
            // during resimulation.
            if resim_frames > 0 {
                let rollback_from = server_frame + 1;
                if let Some(s) = self.play.as_mut() {
                    s.map.rollback_client_stitches(rollback_from);
                }
                self.with_side(Side::Client, |rt, _, _| {
                    let to_unparent = rt
                        .world_mut()
                        .map(|mut w| {
                            w.predicted.truncate_from(rollback_from);
                            w.stitch.rollback_to(rollback_from)
                        })
                        .unwrap_or_default();
                    for c in to_unparent {
                        rt.apply_parent(c, Ref::none());
                    }
                    rt.dispatch();
                });
            }
            // 3. Fire `RunService.Misprediction` and `RunService.Rollback`
            //.
            self.with_side(Side::Client, |rt, _, _| {
                rt.fire_misprediction(rollback_time, &plan.reports, resim_time);
                rt.fire_rollback(rollback_time);
            });
            // 4. Forward resimulation: step client simulation
            //    frames `(server_frame + 1)..=client_frame` with
            //    `RunService:IsResimulating() == true` and input replay.
            if resim_frames > 0 {
                let start = client_frame.saturating_sub(resim_frames) + 1;
                let inputs = std::mem::take(&mut self.play.as_mut().unwrap().sa_client_inputs);
                let step = 1.0 / mech::SIM_HZ;
                self.with_side(Side::Client, |rt, _, _| {
                    struct ResimGuard<'a>(&'a Runtime);
                    impl Drop for ResimGuard<'_> {
                        fn drop(&mut self) {
                            anim_tracks::end_replay(&self.0.lua);
                            self.0.set_resimulating(false);
                        }
                    }
                    rt.set_resimulating(true);
                    let _resim_guard = ResimGuard(rt);
                    let crs = rt.world_mut().and_then(|w| {
                        let root = w.d().dom.root_ref();
                        w.d().find_child(root, "RunService")
                    });
                    if let Some(sim) = &mut sim {
                        sim.begin_replay(start);
                    }
                    let mut previous = inputs.iter().find(|(f, _)| *f + 1 == start).map(|(_, i)| i);
                    let mut frames = inputs.iter().skip_while(|(f, _)| *f < start).peekable();
                    for rf in start..=client_frame {
                        let inp = frames.next_if(|(f, _)| *f == rf).map(|(_, i)| i);
                        let _input = inp.and_then(|i| {
                            rustudio_engine::input_stream::apply_client_replay(&rt.lua, i, previous).ok()
                        });
                        previous = inp;
                        if let Some(sim) = &mut sim {
                            sim.apply_replay_frame(rf);
                        }
                        rt.sim_binds(BindKind::Animation, rf);
                        if let Some(rs) = crs {
                            rt.queue_frame_hook(rs, "PreAnimation", step);
                            rt.dispatch();
                        }
                        if let Some(mut w) = rt.world_mut() {
                            ClientPhysics::begin(&mut sim, &mut w, inp, None);
                        }
                        rt.sim_binds(BindKind::Simulation, rf);
                        if let Some(mut w) = rt.world_mut() {
                            ClientPhysics::finish(&mut sim, rt, &mut w, rf);
                        }
                    }
                    if let Some(sim) = &mut sim {
                        sim.end_replay();
                    }
                    drop(_resim_guard);
                    // Destroy any rolled-back speculative instances that
                    // resimulation did NOT recreate.
                    let abandoned = rt
                        .world_mut()
                        .map(|mut w| w.stitch.drain_rolled_back())
                        .unwrap_or_default();
                    for c in abandoned {
                        let exists = rt.world_mut().is_some_and(|w| w.d().exists(c));
                        if exists {
                            rt.apply_destroy(c);
                        }
                    }
                    if let Some(mut w) = rt.world_mut() {
                        w.sim.frame = client_frame + 1;
                    }
                    rt.dispatch();
                });
                self.play.as_mut().unwrap().sa_client_inputs = inputs;
                // Re-register any newly created/recycled client stitch keys.
                self.gather_stitch_keys();
            } else {
                // 0-latency local Play Solo: Studio's local Play loopback
                // always has clientStep > serverStep and runs forward
                // resimulation with `RunService:IsResimulating() == true`
                // after `Rollback`. Replay `client_frame`'s animation &
                // simulation binds against the reconciled authoritative state
                // so game scripts observe `IsResimulating() == true`
                // identically to Studio.
                self.with_side(Side::Client, |rt, _, _| {
                    struct ResimGuard<'a>(&'a Runtime);
                    impl Drop for ResimGuard<'_> {
                        fn drop(&mut self) {
                            self.0.set_resimulating(false);
                        }
                    }
                    rt.set_resimulating(true);
                    let _resim_guard = ResimGuard(rt);
                    rt.sim_binds(BindKind::Animation, client_frame);
                    rt.sim_binds(BindKind::Simulation, client_frame);
                    drop(_resim_guard);
                    if let Some(mut w) = rt.world_mut() {
                        w.sim.frame = client_frame + 1;
                    }
                    rt.dispatch();
                });
                self.gather_stitch_keys();
            }
            if let Some(s) = self.play.as_mut() {
                s.sa_physics = sim;
            }
        } else if plan.preserve_client_head {
            // Restore silently. Writing the same values through runtime setters
            // here would generate additional Changed / velocity requests.
            if let Some(s) = self.play.as_mut() {
                let head = s.client.as_ref().and_then(|c| c.world.as_ref())
                    .and_then(|w| w.predicted.snapshot_at(client_frame));
                if let (Some(head), Some(doc)) = (head, s.other_doc.as_mut()) {
                    for (&r, snap) in &head.instances {
                        restore_props(doc, r, &snap.props);
                        if !snap.attrs.is_empty() {
                            let key = ustr("Attributes");
                            if doc.dom.get_by_ref(r).is_some_and(|i|
                                !matches!(i.properties.get(&key), Some(Variant::Attributes(a)) if a == &snap.attrs))
                            {
                                doc.set_prop_live(r, key, Variant::Attributes(snap.attrs.clone()));
                            }
                        }
                    }
                }
            }
        }
        if let Some(s) = self.play.as_mut() {
            if let (Some(sim), Some(doc)) = (&s.sa_physics, &mut s.other_doc) {
                sim.write_poses(doc);
            }
        }
        // 5. Confirmed-frame speculative cleanup and history prune.
        if let Some(s) = self.play.as_mut() {
            s.sa_confirmed_frame = server_frame;
            if let Some(sim) = s.sa_physics.as_deref_mut() {
                sim.prune_history(server_frame);
            }
            while s.sa_client_inputs.front().is_some_and(|(f, _)| *f < server_frame) {
                s.sa_client_inputs.pop_front();
            }
            while s.sa_server_snapshots.front().is_some_and(|f| f.frame < server_frame) {
                s.sa_server_snapshots.pop_front();
            }
        }
        self.remove_unmatched_stitches_up_to(server_frame);
        self.with_side(Side::Client, |rt, _, _| {
            if let Some(mut w) = rt.world_mut() {
                w.predicted.prune_before(server_frame);
            }
        });
    }

    /// Server Authority: both sides' instances made in simulation callbacks
    /// since the last replication, keyed for stitching (stitch.rs).
    /// Used after resimulation for a single client.
    pub(super) fn gather_stitch_keys(&mut self) {
        let Some(s) = self.play.as_mut() else { return };
        let take = |side: Option<&mut SideState>| {
            side.and_then(|x| x.world.as_mut()).map(|w| std::mem::take(&mut w.stitch.made)).unwrap_or_default()
        };
        let server = take(s.server.as_mut());
        let client = take(s.client.as_mut());
        if !server.is_empty() || !client.is_empty() {
            s.map.add_stitch_keys(server, client);
        }
    }

    /// Server Authority (multi-client aware): drains server stitch keys ONCE
    /// and fans them out to every client's RepMap along with that client's own
    /// speculative stitch keys.
    pub(super) fn gather_stitch_keys_all(&mut self) {
        let Some(client_count) = self.play.as_ref().map(|s| s.client_count) else { return };
        if client_count <= 1 {
            self.gather_stitch_keys();
            return;
        }
        let server_keys = self
            .play
            .as_mut()
            .and_then(|s| s.server.as_mut())
            .and_then(|x| x.world.as_mut())
            .map(|w| std::mem::take(&mut w.stitch.made))
            .unwrap_or_default();
        for idx in 0..client_count {
            self.swap_client(idx);
            let Some(s) = self.play.as_mut() else { continue };
            let client_keys = s
                .client
                .as_mut()
                .and_then(|x| x.world.as_mut())
                .map(|w| std::mem::take(&mut w.stitch.made))
                .unwrap_or_default();
            if !server_keys.is_empty() || !client_keys.is_empty() {
                s.map.add_stitch_keys(server_keys.clone(), client_keys);
            }
        }
    }

    /// Server Authority: client-made instances the server never made go once
    /// the server's state for their frame has arrived (Studio 0.749).
    pub(super) fn remove_unmatched_stitches(&mut self) {
        self.remove_unmatched_stitches_up_to(u64::MAX);
    }

    /// Server Authority: expires unmatched client-made
    /// speculative instances at or before `confirmed_frame`.
    pub(super) fn remove_unmatched_stitches_up_to(&mut self, confirmed_frame: u64) {
        let mut gone = match self.play.as_mut() {
            Some(s) => s.map.unmatched_stitches_up_to(confirmed_frame),
            None => return,
        };
        let expired_from_stitch = self
            .with_side(Side::Client, |rt, _, _| {
                rt.world_mut().map(|mut w| w.stitch.expire_before(confirmed_frame))
            })
            .flatten()
            .unwrap_or_default();
        for c in expired_from_stitch {
            if !gone.contains(&c) {
                gone.push(c);
            }
        }
        if gone.is_empty() {
            return;
        }
        // (Only ones in the DataModel: one never parented stays as it is, as in Studio;
        // an Animate keeps its Animation objects unparented in a table.)
        self.with_side(Side::Client, |rt, _, _| {
            for c in gone {
                let placed = rt.world_mut().is_some_and(|w| {
                    let d = w.d();
                    d.is_ancestor(d.dom.root_ref(), c)
                });
                if placed {
                    rt.apply_destroy(c);
                }
                if let Some(mut w) = rt.world_mut() {
                    w.stitch.confirm_stitched(c);
                }
            }
            rt.dispatch();
        });
    }

    /// Server Authority: a jump the server's PlayerModule asked for in this
    /// frame's BindToAnimation callbacks (Humanoid.Jump from the
    /// ControlState) reaches this frame's controller step, not the next
    /// rendered frame's (the rest of the requests wait for `game_requests`).
    fn take_server_jumps(&mut self) {
        let Some(s) = self.play.as_mut() else { return };
        let Some(h) = s.character.as_ref().map(|c| c.humanoid) else { return };
        let Some(w) = s.server.as_mut().and_then(|x| x.world.as_mut()) else { return };
        let before = w.requests.jumps.len();
        w.requests.jumps.retain(|j| *j != h);
        if w.requests.jumps.len() != before {
            s.game.jump = true;
        }
    }

    /// One kind of simulation callbacks at `frame`: the server's, then each
    /// client's (Studio 0.749's order on each side).
    fn sim_binds_both(&mut self, mode: RunMode, kind: BindKind, frame: u64) {
        self.with_side(Side::Server, |rt, _, _| rt.sim_binds(kind, frame));
        if mode == RunMode::Play {
            let count = self.play.as_ref().map_or(0, |s| s.client_count);
            for idx in 0..count {
                self.swap_client(idx);
                self.with_side(Side::Client, |rt, _, _| rt.sim_binds(kind, frame));
            }
        }
    }

    /// The Animators of server and every client step one simulation frame, after
    /// the BindToAnimation callbacks (Roblox's docs: those run "before the
    /// Animators update").
    fn step_animators(&mut self, mode: RunMode, step: f32) {
        let root = self.doc.dom.root_ref();
        if let Some(srs) = self.doc.find_child(root, "RunService") {
            self.with_side(Side::Server, |rt, _, _| {
                rt.queue_frame_hook(srs, "PreAnimation", f64::from(step));
                rt.dispatch();
            });
        }
        if mode != RunMode::Play {
            return;
        }
        let count = self.play.as_ref().map_or(0, |s| s.client_count);
        for idx in 0..count {
            self.swap_client(idx);
            let crs = self.play.as_ref().and_then(|s| s.other_doc.as_ref()).and_then(|cd| {
                let r = cd.dom.root_ref();
                cd.find_child(r, "RunService")
            });
            if let Some(rs) = crs {
                self.with_side(Side::Client, |rt, _, _| {
                    rt.queue_frame_hook(rs, "PreAnimation", f64::from(step));
                    rt.dispatch();
                });
            }
        }
    }

    /// `time()` after the frames run so far, on server and every client.
    fn set_both_sim_frames(&mut self, frame: u64) {
        let count = self.play.as_ref().map_or(0, |s| s.client_count);
        if let Some(w) = self.play.as_mut().and_then(|s| s.server.as_mut()).and_then(|x| x.world.as_mut()) {
            w.sim.frame = frame;
        }
        for idx in 0..count {
            self.swap_client(idx);
            if let Some(w) = self.play.as_mut().and_then(|s| s.client.as_mut()).and_then(|x| x.world.as_mut()) {
                w.sim.frame = frame;
            }
        }
    }

    /// Writes from this frame's callbacks (and Stepped / PreSimulation) reach
    /// its world step: `step_play`'s sync after PreSimulation, per
    /// simulation frame.
    fn sim_frame_sync(&mut self) {
        let _s = rustudio_core::bench::scope("p2_stepped_sync");
        let client_count = self.play.as_ref().map_or(0, |s| s.client_count);
        if let Some(s) = self.play.as_mut() {
            let vel = s.server.as_mut().and_then(|server| server.world.as_mut()).map(|w| std::mem::take(&mut w.velocity_requests)).unwrap_or_default();
            s.physics.sync(&mut self.doc);
            s.follow_clients(&self.doc);
            for (r, v) in vel {
                s.physics.set_velocity(r, v);
            }
        }
        for idx in 0..client_count {
            self.swap_client(idx);
            let model = self.play.as_ref().and_then(|s| s.character.as_ref()).map(|c| c.model);
            if let Some((model, hold)) = model.zip(self.character_hold()) {
                if let Some(s) = self.play.as_mut() {
                    s.physics.seat_humanoid(model, Some(hold));
                }
            }
        }
        self.resync_npc_seats();
    }
}
