//! Host character state lives in the solver, separately from the document.
//! Carry changes to the guest's ordinary client phase before Heartbeat.
//! The same phase handles enum arguments, seat cameras and prediction overlays.
use super::*;
use rustudio_engine::runtime::{PlayHumanoidEvent, PlayNpcEvent};
use serde::{Deserialize, Serialize};

use rustc_hash::FxHashMap;
use rustudio_physics::physics::live;
use std::hash::BuildHasher;

type Spin = (Vec3, Vec3); // angular velocity, world center of mass

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Frame {
    states: Vec<(Ref, Option<State>)>,
    velocities: Vec<(Ref, Option<Vec3>)>,
    spins: Vec<(Ref, Option<Spin>)>,
    events: Vec<PlayHumanoidEvent>,
    npc_events: Vec<PlayNpcEvent>,
    contacts: Vec<PlayTouch>,
    #[serde(default)]
    state_sim_gen: u64,
    #[serde(default)]
    solved_control_seq: u64,
}

impl Frame {
    pub(super) fn states(&self) -> &[(Ref, Option<State>)] {
        &self.states
    }

    pub(super) fn velocities(&self) -> &[(Ref, Option<Vec3>)] {
        &self.velocities
    }
}

// Diff the already-filtered client mirror. Roots, limbs and loose parts
// share the same lookup in AssemblyLinearVelocity. Sleeping parts leave
// the map entirely, so a removal must also clear the last moving value.
fn changes<T: Copy + PartialEq, S: BuildHasher, U>(
    previous: &mut HashMap<Ref, T, S>,
    current: &HashMap<Ref, T, S>,
    encode: impl Fn(T) -> Option<U>,
) -> Vec<(Ref, Option<U>)> {
    let mut out = Vec::new();
    for (&id, &value) in current {
        if previous.insert(id, value) != Some(value) {
            out.push((id, encode(value)));
        }
    }
    // After the insertions previous is a superset, including when two
    // different parts streamed in and out on the same frame.
    if previous.len() != current.len() {
        previous.retain(|id, _| {
            let keep = current.contains_key(id);
            if !keep {
                out.push((*id, None));
            }
            keep
        });
    }
    out
}

#[derive(Default)]
pub(super) struct Host {
    spins: FxHashMap<Ref, Spin>,
    states: HashMap<Ref, &'static str>,
    velocities: FxHashMap<Ref, Vec3>,
    last_sim_gen: u64,
    last_solved_control_seq: u64,
}

impl Host {
    pub(super) fn capture(&mut self, s: &mut PlaySession) -> Option<Box<Frame>> {
        let w = s.client.as_mut()?.world.as_mut()?;
        let peer = w.play_peer.as_mut()?;
        let states = changes(&mut self.states, &w.humanoid_states, State::from_name);
        let velocities = changes(&mut self.velocities, &w.velocities, Some);
        let spins = live::with_stats(s.other_doc.as_ref()?.id, |st| {
            changes(&mut self.spins, &st.spin, Some)
        })
        .unwrap_or_default();
        let state_sim_gen = peer.state_sim_gen;
        let solved_control_seq = peer.solved_control_seq;
        let gen_changed = state_sim_gen != self.last_sim_gen;
        let seq_changed = solved_control_seq != self.last_solved_control_seq;
        if velocities.is_empty()
            && spins.is_empty()
            && states.is_empty()
            && !gen_changed
            && !seq_changed
            && peer.hum_events.is_empty()
            && peer.touches.is_empty()
            && peer.npc_events.is_empty()
        {
            return None;
        }
        self.last_sim_gen = state_sim_gen;
        self.last_solved_control_seq = solved_control_seq;
        Some(Box::new(Frame {
            states,
            velocities,
            spins,
            events: std::mem::take(&mut peer.hum_events),
            npc_events: std::mem::take(&mut peer.npc_events),
            contacts: std::mem::take(&mut peer.touches),
            state_sim_gen,
            solved_control_seq,
        }))
    }
}

#[derive(Default)]
pub(super) struct Guest {
    spins: Vec<(Ref, Option<Spin>)>,
    velocities: FxHashMap<Ref, Vec3>,
    states: HashMap<Ref, &'static str>,
    events: Vec<HumPhaseEvents>,
    npc_events: Vec<npc::NpcEvent>,
    contacts: Vec<PlayTouch>,
    pub(super) state_sim_gen: u64,
    pub(super) solved_control_seq: u64,
}

impl Guest {
    pub(super) fn states(&self) -> &HashMap<Ref, &'static str> {
        &self.states
    }

    pub(super) fn velocity_of(&self, sr: Ref) -> Vec3 {
        self.velocities.get(&sr).copied().unwrap_or(Vec3::ZERO)
    }

    pub(super) fn velocities(&self) -> &FxHashMap<Ref, Vec3> {
        &self.velocities
    }

    pub(super) fn receive(&mut self, frame: Frame, own: Option<Ref>) {
        self.state_sim_gen = self.state_sim_gen.max(frame.state_sim_gen);
        self.solved_control_seq = self.solved_control_seq.max(frame.solved_control_seq);
        for (id, value) in frame.velocities {
            if let Some(v) = value {
                self.velocities.insert(id, v);
            } else {
                self.velocities.remove(&id);
            }
        }
        for (id, value) in frame.states {
            if let Some(state) = value {
                self.states.insert(id, state.enum_name());
            } else {
                self.states.remove(&id);
            }
        }
        // Multiple host ticks can arrive in a display frame. Keep every
        // transition in order, even if the final state matches the first.
        self.spins.extend(frame.spins);
        self.contacts.extend(frame.contacts);
        self.npc_events
            .extend(frame.npc_events.into_iter().map(|event| match event {
                PlayNpcEvent::State(id, old, new, seat) => npc::NpcEvent::State(id, old, new, seat),
                PlayNpcEvent::Move(id, State::Running, speed) => npc::NpcEvent::Running(id, speed),
                PlayNpcEvent::Move(id, state, speed) => {
                    npc::NpcEvent::Move(id, state.enum_name(), speed)
                }
            }));
        for event in frame.events {
            let seat = event.seat.and_then(|(_, part)| part);
            self.events.push(HumPhaseEvents {
                client_idx: if Some(event.humanoid) == own {
                    0
                } else {
                    usize::MAX
                },
                state_changes: event.changes,
                seat_change: event.seat.map(|(active, seat)| SeatChange { active, seat }),
                move_event: event
                    .movement
                    .map(|(state, speed)| (state.enum_name(), speed)),
                running_speed: event.running,
                floor_notifications: Vec::new(),
                humanoid_server: Some(event.humanoid),
                seat_server: seat,
            });
        }
    }

    pub(super) fn publish_motion(&mut self, doc: u64) {
        live::apply_spin_changes(doc, std::mem::take(&mut self.spins));
    }

    /// Publishes the latest host-replicated velocities and humanoid states into
    /// the guest client `World` before `PreSimulation` / `Stepped` run so
    /// scripts reading `AssemblyLinearVelocity` or `Humanoid:GetState()` see
    /// the freshest host step instead of a 1-frame-stale snapshot.
    ///
    /// When `char_vel_overlay` carries a sub-host-tick projection for the local
    /// character root (from a client `LinearVelocity` mover or velocity write
    /// between 60 Hz host steps), it overrides the stale host velocity for that
    /// part until the next host simulation update arrives.
    pub(super) fn publish_pre_sim(&self, game: &mut Game, char_vel_overlay: Option<(Ref, Vec3)>) {
        let Some(s) = game.play.as_mut() else { return };
        let client_own = s.client_sim.own_motion(&s.map.c2s);
        let mut client_velocities = rustc_hash::FxHashMap::with_capacity_and_hasher(
            self.velocities.len() + client_own.len() + 1,
            Default::default(),
        );
        for (sr, v) in &self.velocities {
            if let Some(&cr) = s.map.s2c.get(sr) {
                client_velocities.insert(cr, *v);
            }
        }
        client_velocities.extend(client_own.iter().map(|(r, m)| (*r, m.0)));
        if let Some((sr, v)) = char_vel_overlay {
            if let Some(&cr) = s.map.s2c.get(&sr) {
                client_velocities.insert(cr, v);
            }
        }
        let mut client_states = HashMap::with_capacity(self.states.len());
        for (sr, st) in &self.states {
            if let Some(&cr) = s.map.s2c.get(sr) {
                client_states.insert(cr, *st);
            }
        }
        if let Some(w) = s.client.as_mut().and_then(|c| c.world.as_mut()) {
            w.velocities = client_velocities;
            w.velocity_reads.clear();
            w.humanoid_states = client_states;
        }
    }

    pub(super) fn prepare(&mut self, phase: &mut ServerPhase) {
        phase.state_names = std::mem::take(&mut self.states);
        phase.part_touches = std::mem::take(&mut self.contacts);
        phase.npc_events = std::mem::take(&mut self.npc_events);
        phase.hum_events = std::mem::take(&mut self.events);
        phase.velocities = std::mem::take(&mut self.velocities);
    }

    pub(super) fn recycle(&mut self, mut phase: ServerPhase) {
        self.states = phase.state_names;
        self.velocities = phase.velocities;
        phase.part_touches.clear();
        self.contacts = phase.part_touches;
        phase.npc_events.clear();
        self.npc_events = phase.npc_events;
        phase.hum_events.clear();
        self.events = phase.hum_events;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn velocity_deltas_clear_sleepers_and_replaced_replicas() {
        let mut sent = FxHashMap::default();
        let mut live = FxHashMap::default();
        let (a, b, c) = (Ref::new(), Ref::new(), Ref::new());
        live.insert(a, Vec3::Y);
        live.insert(b, Vec3::X);
        let mut guest = Guest::default();
        let mut apply = |live: &FxHashMap<Ref, Vec3>, n| {
            let velocities = changes(&mut sent, live, Some);
            assert_eq!(velocities.len(), n);
            guest.receive(
                Frame {
                    velocities,
                    ..Default::default()
                },
                None,
            );
            assert_eq!(&guest.velocities, live);
        };
        apply(&live, 2);
        apply(&live, 0);
        live.remove(&a);
        live.insert(c, Vec3::Z);
        apply(&live, 2);
        live.insert(b, -Vec3::X);
        apply(&live, 1);
        live.clear();
        apply(&live, 2);
        apply(&live, 0);
    }

    #[test]
    fn guest_combines_ticks_without_replaying_consumed_transitions() {
        let (own, other) = (Ref::new(), Ref::new());
        let mut guest = Guest::default();
        for (id, old, new) in [
            (other, State::Running, State::Jumping),
            (own, State::Running, State::Jumping),
            (other, State::Jumping, State::Freefall),
        ] {
            guest.receive(
                Frame {
                    states: vec![(id, Some(new))],
                    events: vec![PlayHumanoidEvent {
                        humanoid: id,
                        changes: vec![(old, new)],
                        seat: None,
                        movement: None,
                        running: None,
                    }],
                    ..Default::default()
                },
                Some(own),
            );
        }
        let mut phase = ServerPhase {
            mode: RunMode::Play,
            dt: 0.016,
            realtime: true,
            part_touches: vec![],
            client_only: Default::default(),
            velocities: Default::default(),
            state_names: Default::default(),
            npc_events: vec![],
            hum_events: vec![],
            server_out: Default::default(),
            sim_frames: None,
        };
        guest.prepare(&mut phase);
        assert_eq!(phase.hum_events.len(), 3);
        assert_eq!(phase.hum_events[0].client_idx, usize::MAX);
        assert_eq!(phase.hum_events[1].client_idx, 0);
        assert_eq!(
            phase.hum_events[2].state_changes,
            [(State::Jumping, State::Freefall)]
        );
        guest.recycle(phase);
        guest.receive(Frame::default(), Some(own));
        assert!(guest.events.is_empty());
        assert_eq!(guest.states[&other], "Freefall");
        assert_eq!(guest.states[&own], "Jumping");
        guest.receive(
            Frame {
                states: vec![(other, None)],
                ..Default::default()
            },
            Some(own),
        );
        assert!(!guest.states.contains_key(&other));
        assert_eq!(guest.states[&own], "Jumping");
    }
}
