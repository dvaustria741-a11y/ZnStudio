//! Match a received authoritative state to the guest input the host
//! actually consumed. The host and guest display clocks are independent.
use super::*;
use rustudio_engine::prediction::{self, PartPhysicsState};
use rustudio_physics::humanoid::Humanoid;
use serde::{Deserialize, Serialize};

/// A transport budget, independent of the in-process prediction limit.
const MAX_TARGETS: usize = 4096;

#[derive(Serialize, Deserialize)]
pub(super) struct Ack {
    frame: u64,
    motion: Vec<(Ref, Xform, Vec3, Vec3)>,
    controllers: Vec<(Ref, Humanoid, bool)>,
}

#[derive(Default)]
pub(super) struct Targets(HashSet<Ref>);

impl Targets {
    /// Only send membership changes. Prediction is never permission to
    /// write the server world. Validate visibility on every publication.
    pub fn update(&mut self, s: &PlaySession, link: &Link) -> Result<(), String> {
        let Some(w) = s.client.as_ref().and_then(|c| c.world.as_ref()) else {
            return Ok(());
        };
        let Some(snap) = w.predicted.snapshot_at(s.sa_client_frame) else {
            return Ok(());
        };
        let mut targets = HashSet::new();
        for (r, snap) in &snap.instances {
            if snap.physics.is_none() && snap.class != "Humanoid" {
                continue;
            }
            if let Some(&wire) = s.map.c2s.get(r) {
                targets.insert(wire);
            }
        }
        if targets != self.0 {
            if targets.len() > MAX_TARGETS {
                return Err("Network prediction target budget exceeded".into());
            }
            link.send(encode(&ToHost::Predict(targets.iter().copied().collect()))?, false)?;
            self.0 = targets;
        }
        Ok(())
    }

    pub fn subscribe(&mut self, targets: Vec<Ref>, s: &PlaySession) -> Result<(), String> {
        if !s.authority.server || targets.len() > MAX_TARGETS {
            return Err("Invalid prediction subscription".into());
        }
        self.0.clear();
        self.0.extend(targets.into_iter().filter(|r| s.map.c2s.contains_key(r)));
        Ok(())
    }

    pub fn capture(&self, game: &mut Game) -> Option<Ack> {
        let s = game.play.as_mut().filter(|s| s.authority.server)?;
        let frame = s
            .client
            .as_mut()?
            .world
            .as_mut()?
            .play_peer
            .as_mut()?
            .consumed_input
            .take()?;
        let mut motion = Vec::new();
        let mut controllers = Vec::new();
        for &wire in &self.0 {
            let Some(&server) = s.map.c2s.get(&wire) else { continue };
            let Some(i) = game.doc.dom.get_by_ref(server) else {
                continue;
            };
            if i.class == "Humanoid" {
                if let Some(ctl) = s.physics.hums.by_model.get(&i.parent()).and_then(|b| b.ctl.as_ref()) {
                    controllers.push((wire, ctl.hum.clone(), ctl.step.floor.is_some()));
                }
            } else if let Some(cf) = prediction::part_cframe(&game.doc, i) {
                let (v, spin) = s.physics.part_motion(server).unwrap_or_default();
                motion.push((wire, Xform::from_cframe(&cf), v, spin));
            }
        }
        Some(Ack {
            frame,
            motion,
            controllers,
        })
    }
}

impl Ack {
    pub fn reconcile(self, game: &mut Game) {
        let Some(s) = game.play.as_ref().filter(|s| s.authority.server) else {
            return;
        };
        let Some(w) = s.client.as_ref().and_then(|c| c.world.as_ref()) else {
            return;
        };
        let Some(snap) = w.predicted.snapshot_at(self.frame) else {
            return;
        };
        // The mirror already holds this packet's property and attribute
        // deltas. Motion and the controller integrator are solver-only state.
        let mut auth = game.capture_server_auth_frame(self.frame, snap);
        auth.controllers.clear();
        for (wire, hum, had_floor) in self.controllers {
            if let Some(&r) = s.map.s2c.get(&wire) {
                auth.controllers
                    .insert(r, sa_physics::ControllerState { hum, had_floor });
            }
        }
        let mut received = HashSet::new();
        for (wire, pose, lin, ang) in self.motion {
            let Some(&r) = s.map.s2c.get(&wire) else { continue };
            let Some(inst) = auth.instances.get_mut(&r) else {
                continue;
            };
            let cf = pose.to_cframe();
            inst.props.insert(ustr("CFrame"), Variant::CFrame(cf));
            inst.physics = Some(PartPhysicsState::from_cframe_vel(&cf, lin, ang));
            received.insert(r);
        }
        // A newly predicted assembly can precede its subscription by a
        // packet. Never correct against synthetic zero velocities.
        auth.instances
            .retain(|r, i| i.physics.is_none() || received.contains(r));
        let mut reports = Vec::new();
        for (r, state) in &auth.instances {
            let Some(pred) = snap.instances.get(r) else { continue };
            if let Some(diff) =
                prediction::diff_instance(*r, pred, &state.props, state.attrs.as_ref(), state.physics.as_ref())
            {
                reports.push(diff);
            }
        }
        let matched = reports.is_empty();
        game.apply_sa_rollback_and_resim(fixed_sim_loop::SaReconcilePlan {
            server_frame: self.frame,
            client_frame: s.sa_client_frame,
            reports,
            preserve_client_head: matched,
            rewind: (!matched).then_some(auth),
        });
    }
}
