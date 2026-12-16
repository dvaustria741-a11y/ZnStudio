//! The client's own simulation. Studio's client simulates the instances
//! only it has: parts a LocalScript made or cloned. Place E's client object scripts
//! clone the spawn lantern and its ropes and a rope platform, then
//! unanchor the clones, and PotOfStew clones the Ingredients folder whose
//! orbit ingredients the airstream script ropes to tweened anchors; nothing
//! moved any of them here, so they hung stiff.
//!
//! Except for explicit simulation grants from a Play host, replicated
//! loose bodies follow the server, even where the client unanchored
//! it: Studio's client never simulates a replicated part (checked in Studio
//! Play: a replicated part unanchored on the client
//! doesn't fall, a client ApplyImpulse on it is ignored, and a replicated
//! part roped to a tweened client anchor stays put).
//!
//! Studio's client keeps a full world of its own: replicated assemblies it
//! doesn't own take their poses from the network (PhysicsReceiver) and only
//! what it owns is integrated. A full copy here (every part of the client
//! DataModel as a collider) measured 1.3–1.5 ms a frame in Place B (50k parts)
//! even with nothing in rapier's step walking all colliders: following ~850
//! animated NPC limbs a frame (0.35 ms) and its ~60 rolling tumbleweeds in a
//! 51k-leaf tree. So the client world holds just the client-local parts plus
//! the replicated ones near a client body: each client body's AABB (grown by
//! its speed) is looked up in the server world's broad phase every few
//! frames (the server world has the same replicated geometry), and the parts
//! found come in as fixed colliders that follow their replicated CFrames
//! (`external`); the rest stay out (`skip`). 0.9 ms in Place B.
use super::*;
use rapier3d::geometry::BoundingVolume;

/// Frames between neighbourhood updates.
const NEAR_EVERY: u64 = 6;
/// A neighbour stays this many frames after leaving every neighbourhood
/// (a body swinging at its edge would otherwise rebuild it on and off).
const NEAR_KEEP: u64 = 30;
/// Studs around a client body that its neighbourhood covers, plus this many
/// seconds of its speed (a body crosses it in more than NEAR_EVERY frames).
const NEAR_MARGIN: f32 = 6.0;
const NEAR_LEAD_S: f32 = 0.5;

/// Collision and mass proof for a delegated `MeshPart` (either stored `BLOCK`
/// box fidelity or stored `CSGPHS` v8 convex pieces). Both peers verify this
/// against their live solver collider and mass before sharing motion.
#[derive(Clone, Debug, PartialEq)]
enum MeshShapeProof {
    Box,
    Convex {
        hash: Vec<u8>,
        fidelity: u32,
        lo: Vec3,
        hi: Vec3,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct MeshProof {
    size: Vec3,
    mass: crate::solver::mass::PartMass,
    massless: bool,
    shape: MeshShapeProof,
}

fn has_mesh_id(d: &Document, r: Ref) -> bool {
    match d.prop(r, "MeshId") {
        Some(Variant::ContentId(c)) => !c.as_str().is_empty(),
        Some(Variant::Content(c)) => c.as_uri().is_some_and(|u| !u.is_empty()),
        Some(Variant::String(s)) => !s.is_empty(),
        _ => false,
    }
}

impl MeshProof {
    pub fn read(d: &Document, r: Ref) -> Option<Self> {
        use crate::physics_mesh::{of_part_id, scale, Geometry, BOX_BLOB, FIDELITY_BOX};
        let i = d.dom.get_by_ref(r)?;
        // Mesh heads and accessory handles can take character-specific mass paths.
        if i.class != "MeshPart"
            || matches!(i.name.as_str(), "Head" | "Handle")
            || anchored_inst(i)
            || matches!(
                i.properties.get(&rustudio_core::ukey!("CanCollide")),
                Some(Variant::Bool(false))
            )
        {
            return None;
        }
        let Some(Variant::SharedString(s)) =
            i.properties.get(&rustudio_core::ukey!("PhysicalConfigData"))
        else {
            return None;
        };
        let size = part_size(d, r)?;
        let mass = studio_part_mass(d, r)?;
        let massless = matches!(
            i.properties.get(&rustudio_core::ukey!("Massless")),
            Some(Variant::Bool(true))
        );
        let explicit_fidelity = match i.properties.get(&rustudio_core::ukey!("CollisionFidelity")) {
            None => None,
            Some(Variant::Enum(v)) => Some(v.to_u32()),
            _ => return None,
        };
        if s.data() == BOX_BLOB {
            // The reflection default for an absent PhysicalConfigData is also
            // BLOCK. Only an actual stored record certifies the collider.
            if explicit_fidelity.is_some_and(|f| f != FIDELITY_BOX) {
                return None;
            }
            return Some(Self {
                size,
                mass,
                massless,
                shape: MeshShapeProof::Box,
            });
        }
        // Stored CSGPHS v8 convex pieces: physics.rs only constructs the stored
        // convex collider when MeshId is non-empty and fidelity != Box.
        if !has_mesh_id(d, r) {
            return None;
        }
        let (Geometry::Pieces(pieces), pid) = of_part_id(d, r)? else {
            return None;
        };
        if pid == 0
            || pieces.fidelity == FIDELITY_BOX
            || explicit_fidelity.is_some_and(|f| f != pieces.fidelity)
        {
            return None;
        }
        let initial = vec3_of(d.prop(r, "InitialSize"))
            .or_else(|| vec3_of(d.prop(r, "MeshSize")))
            .filter(|v| v.max_element() > 0.0)
            .unwrap_or(size);
        let (lo, hi) = pieces.solid_hull_bounds(scale(initial, size))?;
        Some(Self {
            size,
            mass,
            massless,
            shape: MeshShapeProof::Convex {
                hash: s.hash().as_bytes().to_vec(),
                fidelity: pieces.fidelity,
                lo,
                hi,
            },
        })
    }

    fn matches_body(&self, p: &Physics, r: Ref) -> bool {
        if p.mesh_pending.contains_key(&r) {
            return false;
        }
        let Some(sv) = p.studio.as_ref() else {
            return false;
        };
        let Some(pb) = p.parts.get(&r) else {
            return false;
        };
        let Some(asm) = pb.asm.and_then(|id| p.asms.get(&id)) else {
            return false;
        };
        let Some(c) = p.world.colliders.get(pb.collider) else {
            return false;
        };
        if c.is_sensor() {
            return false;
        }
        let shape_ok = match &self.shape {
            MeshShapeProof::Box => c
                .shape()
                .as_cuboid()
                .is_some_and(|b| gv(b.half_extents) == self.size * 0.5),
            MeshShapeProof::Convex { lo, hi, .. } => {
                let is_convex = c.shape().as_convex_polyhedron().is_some()
                    || c.shape().as_compound().is_some_and(|cmp| {
                        !cmp.shapes().is_empty()
                            && cmp
                                .shapes()
                                .iter()
                                .all(|(_, s)| s.as_convex_polyhedron().is_some())
                    });
                if !is_convex {
                    return false;
                }
                let aabb = c.shape().compute_local_aabb();
                gv(aabb.mins.into()).abs_diff_eq(*lo, 1e-3)
                    && gv(aabb.maxs.into()).abs_diff_eq(*hi, 1e-3)
            }
        };
        if !shape_ok {
            return false;
        }
        if asm.parts.len() == 1 {
            sv.bodies.studio_mass.get(&asm.body) == Some(&self.mass)
        } else {
            let mp = c.mass_properties();
            if self.massless && r != asm.root {
                mp.mass() == 0.0
            } else {
                (mp.mass() - self.mass.mass).abs() <= 1e-4 * self.mass.mass.max(1.0)
                    && gv(mp.local_com).abs_diff_eq(self.mass.com, 1e-4)
            }
        }
    }

    pub fn matches_guest(&self, p: &Physics, d: &Document, r: Ref) -> bool {
        // A LocalScript may resize a body or swap its mesh after this tick's solve.
        Self::read(d, r).as_ref() == Some(self) && self.matches_body(p, r)
    }
}

impl Physics {
    /// Network handoff uses the pose at the end of the solver tick. The
    /// displayed CFrame may still be interpolating an earlier adaptive
    /// step, even after integration was handed to another peer.
    pub fn remote_root_state(&self, part: Ref) -> Option<(Xform, Vec3, Vec3)> {
        let pb = self.parts.get(&part)?;
        let assembly = self.asms.get(&pb.asm?)?;
        let body = self.world.bodies.get(assembly.body)?;
        body.is_dynamic().then(|| {
            (xform(&(body.position() * pb.local)), gv(body.linvel()), gv(body.angvel()))
        })
    }

    /// Validate the whole loose assembly against this peer's streamed
    /// replica. A missing member, missing weld, unverified attachment,
    /// unsupported mesh or other child keeps it hosted.
    pub fn remote_members(&self, part: Ref, replica: &Document, s2c: &rustudio_core::RefMap) -> Option<&[Ref]> {
        self.remote_group(part, replica, s2c, &[]).map(|(members, _)| members)
    }

    /// The only allowed non-weld children are the exact wire Refs in `allowed`
    /// (verified attachments and constraints of a delegated articulated mechanism).
    pub fn remote_group(
        &self, part: Ref, replica: &Document, s2c: &rustudio_core::RefMap, allowed: &[Ref],
    ) -> Option<(&[Ref], Vec<(Ref, MeshProof)>)> {
        let parts = self.loose_members(part)?;
        let mut meshes = Vec::new();
        for &r in parts {
            let id = *s2c.get(&r)?;
            let i = replica.dom.get_by_ref(id)?;
            if i.class == "MeshPart" {
                // Other meshes can depend on asynchronous, peer-specific
                // hull availability. Never delegate a temporary box.
                let proof = MeshProof::read(replica, id)?;
                if !proof.matches_body(self, r) {
                    return None;
                }
                meshes.push((r, proof));
            } else {
                // Both peers build primitive colliders from size and shape.
                let primitive = match i.class.as_str() {
                    "Part" => matches!(enum_u32(i.properties.get(&rustudio_core::ukey!("Shape")).cloned()), None | Some(0..=4)),
                    "WedgePart" | "CornerWedgePart" => true,
                    _ => false,
                };
                if !primitive || anchored_inst(i) {
                    return None;
                }
            }
            if parts.len() == 1 {
                if !i.children().iter().all(|c| allowed.contains(c)) {
                    return None;
                }
                continue;
            }
            if i.children().iter().any(|c| {
                !allowed.contains(c)
                    && !replica.class_of(*c).is_some_and(|k| matches!(k.as_str(), "Weld" | "WeldConstraint"))
            }) {
                return None;
            }
            for j in self.adj.get(&r)? {
                let joint = *s2c.get(j)?;
                let &(a, b) = self.joints.get(j)?;
                if !matches!(replica.class_of(joint)?.as_str(), "Weld" | "WeldConstraint")
                    || !joint_enabled(replica, joint)
                    || joint_parts(replica, joint)? != (*s2c.get(&a)?, *s2c.get(&b)?)
                {
                    return None;
                }
            }
        }
        Some((parts, meshes))
    }

    /// Only called for a host-selected, validated grant root. Tie-breaking
    /// can choose a different internal root in the two solver worlds.
    pub fn apply_remote_pose(&mut self, grant_root: Ref, xf: &Xform) {
        self.teleport(grant_root, xf);
    }

    pub fn same_remote_group(&self, root: Ref, others: &[Ref]) -> bool {
        let Some(id) = self.parts.get(&root).and_then(|p| p.asm) else { return false };
        self.asms.get(&id).is_some_and(|a| a.parts.len() == others.len() + 1)
            && others.iter().all(|r| self.parts.get(r).and_then(|p| p.asm) == Some(id))
    }
}

/// The client DataModel's simulation (built on first use).
#[derive(Default)]
pub struct ClientSim {
    pub(super) physics: Option<Physics>,
    /// Replicated parts in the client world now (as fixed followers), with
    /// the frame each was last inside a client body's neighbourhood.
    near: HashMap<Ref, u64>,
    frame: u64,
    /// Bodies with a stand-in in the server's world: their velocities when this
    /// frame's step began (physics_client_link.rs).
    pub(super) link_start: HashMap<rp::RigidBodyHandle, (Vec3, Vec3)>,
    /// Parts out of this world while their client holds them (an equipped Tool only the
    /// client has: its parts follow the hand, play_game.rs `equip_client_tool`), and the
    /// changes to apply at the next step.
    held: HashSet<Ref>,
    hold_changes: Vec<(Ref, bool)>,
    /// The held Tool's loose parts (hung from it on ropes or joints): kept awake while
    /// it's held, since the hand moving their held end is no contact or write that
    /// would wake them (a hanging lantern stayed hanging where it fell asleep).
    keep_awake: Vec<Ref>,
    /// Whether the initial scan for client-owned unanchored BaseParts ran on
    /// `scan_doc` (tracked incrementally via filtered `Reader::ClientSim`).
    scan_doc: u64,
    scanned: bool,
    /// Replicated parts simulated here, either locally unanchored or
    /// explicitly delegated by the Play host.
    local_unanchored: HashSet<Ref>,
    /// Subset delegated by the host, with a one-time motion seed.
    delegated: HashSet<Ref>,
    seeds: HashMap<Ref, (Vec3, Vec3)>,
    /// Client-only parts currently welded into a humanoid body in `server.hums.of_part`
    /// (e.g. a custom gravity sphere collider): skipped in `ClientSim` so they are
    /// not also simulated as loose dynamic bodies or mirrored back as proxies.
    hum_owned: HashSet<Ref>,
}

/// Read in place (a missing Anchored is the class default, false): the
/// client world's first scan asks this of every replicated part.
fn anchored_inst(i: &rbx_dom_weak::Instance) -> bool {
    matches!(i.properties.get(&rustudio_core::ukey!("Anchored")), Some(Variant::Bool(true)))
}

fn is_anchored(doc: &Document, r: Ref) -> bool {
    doc.dom.get_by_ref(r).is_some_and(anchored_inst)
}

fn is_local_unanchored(
    sd: &Document,
    cd: &Document,
    c2s: &rustudio_core::RefMap,
    c: Ref,
) -> bool {
    c2s.get(&c).is_some_and(|&s| {
        cd.dom.get_by_ref(c).is_some_and(|i| !anchored_inst(i)) && sd.dom.get_by_ref(s).is_some_and(anchored_inst)
    })
}

impl ClientSim {
    pub fn delegated(&self, r: Ref) -> bool {
        self.delegated.contains(&r)
    }

    pub fn delegate(&mut self, r: Ref, motion: Option<(Vec3, Vec3)>) {
        if let Some(motion) = motion {
            self.seeds.insert(r, motion);
            self.delegated.insert(r);
            self.local_unanchored.insert(r);
            self.near.remove(&r);
            if let Some(p) = &mut self.physics {
                p.skip.remove(&r);
                p.external.remove(&r);
                p.queued.insert(r);
            }
        } else {
            self.delegated.remove(&r);
            self.seeds.remove(&r);
            self.local_unanchored.remove(&r);
            if let Some(p) = &mut self.physics {
                p.skip.insert(r);
                p.queued.insert(r);
            }
        }
    }

    pub fn physics(&self) -> Option<&Physics> {
        self.physics.as_ref()
    }

    pub(super) fn physics_mut(&mut self) -> Option<&mut Physics> {
        self.physics.as_mut()
    }

    /// Whether this world has bodies of its own to step.
    /// Takes `parts` out of this world (`on`) or puts them back.
    pub fn hold(&mut self, parts: &[Ref], on: bool) {
        for r in parts {
            if on == self.held.contains(r) {
                continue;
            }
            if on {
                self.held.insert(*r);
            } else {
                self.held.remove(r);
            }
            self.hold_changes.push((*r, on));
        }
    }

    pub fn set_keep_awake(&mut self, parts: Vec<Ref>) {
        self.keep_awake = parts;
    }

    pub fn has_bodies(&self) -> bool {
        self.physics.as_ref().is_some_and(|p| !p.asms.is_empty())
    }

    /// The motion of the parts this world simulates (the client's own:
    /// not replicated, not following a replicated assembly): part →
    /// (linear velocity, angular velocity, assembly centre of mass). Client
    /// scripts read these (AssemblyLinearVelocity / AssemblyAngularVelocity),
    /// the replicated parts' come from the server, as in Studio.
    pub fn own_motion(&self, c2s: &rustudio_core::RefMap) -> std::collections::HashMap<Ref, (Vec3, Vec3, Vec3)> {
        let mut out = std::collections::HashMap::new();
        let Some(p) = self.physics.as_ref() else { return out };
        for a in p.asms.values() {
            let Some(b) = p.world.bodies.get(a.body) else { continue };
            if !b.is_dynamic() {
                continue;
            }
            let m = (gv(b.linvel()), gv(b.angvel()), gv(b.center_of_mass()));
            for r in &a.parts {
                if !p.external.contains(r) && (!c2s.contains_key(r) || self.local_unanchored.contains(r)) {
                    out.insert(*r, m);
                }
            }
        }
        out
    }

    /// One client frame: syncs the client DataModel's changes, keeps the
    /// replicated parts near its own bodies in its world, and steps.
    /// `vel`: velocities client scripts set (they only reach the client's
    /// own parts, as in Studio).
    pub fn step(
        &mut self,
        server: &Physics,
        sd: &Document,
        cd: &mut Document,
        s2c: &rustudio_core::RefMap,
        c2s: &rustudio_core::RefMap,
        vel: &[(Ref, Vec3)],
        dt: f32,
    ) -> StepResult {
        // A/B switch for perf checks.
        if std::env::var_os("RUSTUDIO_NO_CLIENT_PHYSICS").is_some() {
            return StepResult::default();
        }
        self.frame += 1;
        // Skip constructing a second full Physics world (including terrain
        // trimesh colliders) until the client actually owns at least one
        // non-replicated BasePart in Workspace (or locally unanchored replicated
        // part) that needs client simulation or static client-link collision.
        // Use the document journal incrementally after the initial scan to avoid
        // periodically walking 100k+ Workspace instances.
        if self.physics.is_none() && self.delegated.is_empty() {
            let is_local_part = |cd: &Document, r: Ref| -> bool {
                if is_local_unanchored(sd, cd, c2s, r) {
                    return true;
                }
                !c2s.contains_key(&r)
                    && cd.class_of(r).is_some_and(|c| doc::is_a(&c, "BasePart") && c != "Terrain")
                    && (!matches!(cd.prop(r, "Anchored"), Some(Variant::Bool(true)))
                        || !matches!(cd.prop(r, "CanCollide"), Some(Variant::Bool(false))))
            };
            let has_local_part = if !self.scanned || self.scan_doc != cd.id {
                self.scanned = true;
                self.scan_doc = cd.id;
                cd.discard_marks_for(doc::Reader::ClientSim);
                cd.workspace().is_some_and(|ws| {
                    cd.dom.descendants_of(ws).any(|i| is_local_part(cd, i.referent()))
                })
            } else {
                let vel_hit = !vel.is_empty()
                    && cd.workspace().is_some_and(|ws| {
                        vel.iter().any(|(r, _)| cd.is_ancestor(ws, *r) && is_local_part(cd, *r))
                    });
                let marks = cd.marks_for(doc::Reader::ClientSim);
                let journal_hit = !vel_hit
                    && match marks {
                        doc::Marks::Some(marks) => {
                            !marks.is_empty()
                                && cd.workspace().is_some_and(|ws| {
                                    marks.iter().any(|m| match *m {
                                        doc::Mark::Tree(t) => {
                                            cd.is_ancestor(ws, t)
                                                && cd.dom.descendants_of(t).any(|i| is_local_part(cd, i.referent()))
                                        }
                                        doc::Mark::Prop(r, key)
                                            if key.as_str() == "Anchored" || key.as_str() == "CanCollide" =>
                                        {
                                            cd.is_ancestor(ws, r) && is_local_part(cd, r)
                                        }
                                        _ => false,
                                    })
                                })
                        }
                        doc::Marks::All => cd.workspace().is_some_and(|ws| {
                            cd.dom.descendants_of(ws).any(|i| is_local_part(cd, i.referent()))
                        }),
                    };
                vel_hit || journal_hit
            };
            if !has_local_part {
                return StepResult::default();
            }
        }
        let local_unanchored = &mut self.local_unanchored;
        let p = self.physics.get_or_insert_with(|| {
            // Everything replicated stays out until a client body comes near,
            // except parts locally unanchored on the client while anchored on server.
            let mut skip: HashSet<Ref> = HashSet::default();
            if let Some(ws) = cd.workspace() {
                for i in cd.dom.descendants_of(ws) {
                    let r = i.referent();
                    if doc::is_a(&i.class, "BasePart") && c2s.contains_key(&r) {
                        if local_unanchored.contains(&r) || is_local_unanchored(sd, cd, c2s, r) {
                            local_unanchored.insert(r);
                        } else {
                            skip.insert(r);
                        }
                    }
                }
            for &r in server.hums.of_part.keys() {
                if !c2s.contains_key(&r) {
                    skip.insert(r);
                }
            }
            }
            let mut p = Physics::new_skipping_with_terrain(cd, skip, Some(server));
            p.groups = server.groups.clone();
            p.fresh = Some(Vec::new());
            p.anchored_marks = Some(Vec::new());
            p.follower_eps = (FOLLOWER_EPS_POS, FOLLOWER_EPS_ROT);
            p
        });
        p.char_group = server.char_group.clone();
        for (r, on) in std::mem::take(&mut self.hold_changes) {
            if on {
                p.skip.insert(r);
            } else {
                p.skip.remove(&r);
            }
            p.queued.insert(r);
        }
        // Keep `p.skip` in step with client-only parts owned by a humanoid body.
        let mut now_hum: HashSet<Ref> = HashSet::default();
        for &r in server.hums.of_part.keys() {
            if !c2s.contains_key(&r) {
                now_hum.insert(r);
                if self.hum_owned.insert(r) {
                    p.skip.insert(r);
                    p.queued.insert(r);
                }
            }
        }
        if self.hum_owned.len() != now_hum.len() {
            let released: Vec<Ref> = self.hum_owned.iter().copied().filter(|r| !now_hum.contains(r)).collect();
            for r in released {
                self.hum_owned.remove(&r);
                if !self.held.contains(&r) {
                    p.skip.remove(&r);
                }
                p.queued.insert(r);
            }
        }
        let sc = rustudio_core::bench::scope("pc_sync");
        let before_sync = p.loose_revision();
        p.sync(cd);
        drop(sc);
        for r in &self.keep_awake {
            p.wake_part(*r);
        }
        let _ex = rustudio_core::bench::scope("pc_near");
        let mut requeue: Vec<Ref> = Vec::new();
        // A new body of the client's gets its neighbourhood before it moves
        // (arriving later, a neighbour can appear inside it and kick it).
        let mut new_body = false;

        // Reconcile replicated parts whose Client `Anchored` diverges from Server `Anchored`.
        let mut local_requeue: Vec<Ref> = Vec::new();
        let stale: Vec<Ref> = self
            .local_unanchored
            .iter()
            .copied()
            .filter(|&r| !self.delegated.contains(&r) && !is_local_unanchored(sd, cd, c2s, r))
            .collect();
        for r in stale {
            self.local_unanchored.remove(&r);
            if c2s.contains_key(&r) {
                if self.near.contains_key(&r) {
                    p.external.insert(r);
                } else {
                    p.skip.insert(r);
                    p.external.remove(&r);
                }
                local_requeue.push(r);
            }
        }
        let anchored_marks = p.anchored_marks.replace(Vec::new()).unwrap_or_default();
        for r in anchored_marks {
            let Some(&s) = c2s.get(&r) else { continue };
            if self.delegated.contains(&r) || !cd.exists(r) || !sd.exists(s) {
                continue;
            }
            let c_anch = is_anchored(cd, r);
            let s_anch = is_anchored(sd, s);
            if !c_anch && s_anch {
                if self.local_unanchored.insert(r) {
                    p.skip.remove(&r);
                    p.external.remove(&r);
                    self.near.remove(&r);
                    local_requeue.push(r);
                    new_body = true;
                    // Release client-local parts welded only to this now-dynamic assembly.
                    let mut group = vec![r];
                    let mut seen: HashSet<Ref> = [r].into_iter().collect();
                    let mut i = 0;
                    while i < group.len() {
                        let n: Vec<Ref> = p.neighbours(group[i]).collect();
                        for x in n {
                            if seen.insert(x) {
                                group.push(x);
                            }
                        }
                        i += 1;
                    }
                    if !group.iter().any(|x| c2s.contains_key(x) && !self.local_unanchored.contains(x)) {
                        for x in group {
                            if !c2s.contains_key(&x) && p.external.remove(&x) {
                                local_requeue.push(x);
                            }
                        }
                    }
                }
            } else if !c_anch && !s_anch {
                // Client re-unanchored a part that is also unanchored on server:
                // resume synced server-driven motion (and snap pose if server settled).
                if !server.skip.contains(&s) {
                    let cframe = ustr("CFrame");
                    if let Some(sv) = sd.dom.get_by_ref(s).and_then(|i| i.properties.get(&cframe)).cloned() {
                        if let Some(ci) = cd.dom.get_by_ref_mut(r) {
                            if ci.properties.get(&cframe) != Some(&sv) {
                                ci.properties.insert(cframe, sv);
                                cd.mark_prop(r, cframe);
                            }
                        }
                    }
                }
            }
        }
        if !local_requeue.is_empty() {
            p.queued.extend(local_requeue);
            p.sync(cd);
        }

        // Parts built since last frame: replicated ones not near go back out;
        // a client part welded to a replicated one is the server's assembly.
        let fresh = p.fresh.replace(Vec::new()).unwrap_or_default();
        for r in fresh {
            let Some(pb) = p.parts.get(&r) else { continue };
            let local_dyn = self.local_unanchored.contains(&r);
            if pb.asm.is_some() && (!c2s.contains_key(&r) || local_dyn) {
                new_body = true;
            }
            // All members of a network grant already entered together.
            // Avoid walking the same welded group once per member.
            if self.delegated.contains(&r) {
                continue;
            }
            if c2s.contains_key(&r) && !local_dyn {
                if !self.near.contains_key(&r) {
                    p.skip.insert(r);
                    requeue.push(r);
                } else if p.external.insert(r) {
                    requeue.push(r);
                }
            } else if pb.asm.is_some() && !p.external.contains(&r) {
                let mut group = vec![r];
                let mut seen: HashSet<Ref> = [r].into_iter().collect();
                let mut i = 0;
                while i < group.len() {
                    let n: Vec<Ref> = p.neighbours(group[i]).collect();
                    for x in n {
                        if seen.insert(x) {
                            group.push(x);
                        }
                    }
                    i += 1;
                }
                if group.iter().any(|x| c2s.contains_key(x) && !self.local_unanchored.contains(x)) {
                    for x in group {
                        if (!c2s.contains_key(&x) || self.local_unanchored.contains(&x)) && p.external.insert(x) {
                            requeue.push(x);
                        }
                    }
                }
            }
        }
        // A grant, teleport or velocity write can take an owned body out
        // of its previous neighbourhood before the next periodic scan.
        // Include the velocity that will seed the solver after the final
        // sync below. Explicit writes supersede grant velocities.
        let mut pending_speed = HashMap::default();
        if !self.delegated.is_empty() {
            for (r, v) in self.seeds.iter().map(|(r, (v, _))| (r, v))
                .chain(vel.iter().map(|(r, v)| (r, v)))
            {
                if self.delegated.contains(r) {
                    if let Some(body) = p.body_of(*r) {
                        pending_speed.insert(body, v.length());
                    }
                }
            }
        }
        let relocated = !self.delegated.is_empty() && p.loose_revision() != before_sync;
        // The neighbourhood of the client's own bodies.
        if self.frame % NEAR_EVERY == 1 || !requeue.is_empty() || new_body || relocated || !pending_speed.is_empty() {
            let mut regions: Vec<rp::Aabb> = Vec::new();
            for a in p.asms.values() {
                let Some(b) = p.world.bodies.get(a.body) else { continue };
                let mut bb: Option<rp::Aabb> = None;
                for r in &a.parts {
                    if let Some(c) = p.parts.get(r).and_then(|pb| p.world.colliders.get(pb.collider)) {
                        // Rapier updates the collider's world pose later.
                        // Use the newly teleported body pose now, including
                        // the local shape transform of a welded cylinder.
                        let x = if relocated {
                            let local = c.position_wrt_parent().copied().unwrap_or(rp::Pose::IDENTITY);
                            c.shape().compute_aabb(&(b.position() * local))
                        } else {
                            c.compute_aabb()
                        };
                        bb = Some(match bb {
                            Some(mut m) => {
                                m.merge(&x);
                                m
                            }
                            None => x,
                        });
                    }
                }
                if let Some(bb) = bb {
                    let speed = pending_speed.get(&a.body).copied().unwrap_or_else(|| gv(b.linvel()).length());
                    let lead = speed * NEAR_LEAD_S;
                    regions.push(bb.loosened(NEAR_MARGIN + lead));
                }
            }
            let mut now: HashSet<Ref> = HashSet::default();
            // RUSTUDIO_SOLVER=studio: the player's character meets the client's bodies
            // in the server's world, through their stand-ins (physics_client_link.rs);
            // here it would push them a second time. Under rapier its parts come in.
            let link = server.studio.is_some() && server.link.player.is_some() && !super::client_link::off();
            let player_part = |s: &Ref| {
                link && server.hums.of_part.get(s).and_then(|m| server.hums.by_model.get(m)).map(|h| h.body) == server.link.player
            };
            if !regions.is_empty() {
                let qp = server.world.query_pipeline();
                for reg in &regions {
                    for (h, _) in qp.intersect_aabb_conservative(*reg) {
                        let Some(s) = server.by_collider.get(&h) else { continue };
                        if player_part(s) {
                            continue;
                        }
                        if let Some(c) = s2c.get(s) {
                            now.insert(*c);
                        }
                    }
                }
                // The character isn't in the server's world (it moves it
                // itself): its parts by their client poses.
                for s in server.skip.iter().filter(|s| !player_part(s)) {
                    let Some(c) = s2c.get(s) else { continue };
                    let Some(xf) = xform_of(cd, *c) else { continue };
                    let pt = rv(xf.pos);
                    if regions.iter().any(|reg| reg.loosened(4.0).contains_local_point(pt)) {
                        now.insert(*c);
                    }
                }
            }
            let frame = self.frame;
            for r in &now {
                if self.local_unanchored.contains(r) {
                    continue;
                }
                if self.near.insert(*r, frame).is_none() {
                    p.skip.remove(r);
                    p.external.insert(*r);
                    requeue.push(*r);
                }
            }
            self.near.retain(|r, seen| {
                if self.local_unanchored.contains(r) {
                    return false;
                }
                if frame - *seen <= NEAR_KEEP {
                    return true;
                }
                p.skip.insert(*r);
                p.external.remove(r);
                requeue.push(*r);
                false
            });
        }
        if !requeue.is_empty() {
            p.queued.extend(requeue);
            p.sync(cd);
            // What that sync built is already sorted.
            if let Some(f) = p.fresh.as_mut() {
                f.retain(|r| !(c2s.contains_key(r) && !self.local_unanchored.contains(r) && self.near.contains_key(r)));
            }
        }
        drop(_ex);
        for (r, (v, w)) in self.seeds.drain() {
            p.set_velocity(r, v);
            p.set_spin(r, w, false);
        }
        for (r, v) in vel {
            if !p.external.contains(r) && (!c2s.contains_key(r) || self.local_unanchored.contains(r)) {
                p.set_velocity(*r, *v);
            }
        }
        // Nothing of its own to move: skip the solver (the usual case). Its broad
        // phase still takes the parts that came or moved: the player's character
        // finds the client's own anchored parts near it there (physics_client_link.rs).
        if p.asms.is_empty() {
            if !p.parts.is_empty() {
                let _b = rustudio_core::bench::scope("pc_broad");
                p.world.detect_collisions(&(), &());
            }
            return StepResult::default();
        }
        let _sc = rustudio_core::bench::scope("pc_step");
        p.step(cd, dt)
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;

    #[test]
    fn network_ownership_stored_mesh_box_checks_fidelity_live_shape_and_mass() {
        use rbx_dom_weak::types::{Enum, SharedString, Vector3};
        use crate::physics_mesh::{build_box_physical_config, FIDELITY_BOX, FIDELITY_HULL};
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let config = build_box_physical_config(Vec3::splat(2.));
        let mut i = InstanceBuilder::new("MeshPart")
            .with_property("Size", Vector3::new(3., 2., 1.))
            .with_property("InitialSize", Vector3::new(2., 2., 2.));
        for (name, value) in config.dom_properties() {
            i = i.with_property(name, value);
        }
        let r = doc.dom.insert(ws, i);
        let mut p = Physics::new(&mut doc);
        let mut map: rustudio_core::RefMap = [(r, r)].into_iter().collect();
        let eligible = |p: &Physics, d: &Document| p.remote_members(r, d, &map).is_some();
        if crate::solver::kind() == crate::solver::SolverKind::Rapier {
            assert!(!eligible(&p, &doc));
            return;
        }
        // File-backed box, then an explicit matching CollisionFidelity.
        let proof = MeshProof::read(&doc, r).unwrap();
        assert!(eligible(&p, &doc));
        assert!(proof.matches_guest(&p, &doc, r));
        let key = ustr("CollisionFidelity");
        let fidelity = |x| Variant::Enum(Enum::from_u32(x));
        doc.set_prop_live(r, key, fidelity(FIDELITY_BOX));
        assert!(eligible(&p, &doc));
        doc.set_prop_live(r, key, fidelity(FIDELITY_HULL));
        assert!(!eligible(&p, &doc));
        assert!(!proof.matches_guest(&p, &doc, r));
        doc.set_prop_live(r, key, fidelity(FIDELITY_BOX));
        let data = ustr("PhysicalConfigData");
        let stored = doc.dom.get_by_ref_mut(r).unwrap().properties.remove(&data).unwrap();
        assert!(!eligible(&p, &doc), "reflection default is not a stored box");
        doc.set_prop_live(r, data, Variant::SharedString(SharedString::new(b"CSGPHS\0\0\0\0BLOCKx".to_vec())));
        assert!(!eligible(&p, &doc));
        doc.set_prop_live(r, data, stored);
        assert!(eligible(&p, &doc));

        // Incompatible live tensor, even with an identical cuboid.
        let vol = ustr("UnscaledVolume");
        let original = doc.prop(r, "UnscaledVolume").unwrap();
        doc.set_prop_live(r, vol, Variant::Float32(4.));
        assert!(!eligible(&p, &doc));
        doc.set_prop_live(r, vol, original);
        assert!(eligible(&p, &doc));
        doc.set_prop_live(r, ustr("Size"), Variant::Vector3(Vector3::new(1., 2., 3.)));
        assert!(!eligible(&p, &doc));
        assert!(!proof.matches_guest(&p, &doc, r));
        p.sync(&mut doc);
        assert!(eligible(&p, &doc));
        assert!(!proof.matches_guest(&p, &doc, r));
        doc.set_prop_live(r, ustr("CanCollide"), Variant::Bool(false));
        assert!(!eligible(&p, &doc));
        doc.set_prop_live(r, ustr("CanCollide"), Variant::Bool(true));
        let other = doc.dom.insert(ws, InstanceBuilder::new("Part"));
        let weld = doc.dom.insert(ws, InstanceBuilder::new("WeldConstraint")
            .with_property("Part0", other).with_property("Part1", r));
        map.insert(weld, weld);
        map.insert(other, other);
        let welded = Physics::new(&mut doc);
        for root in [r, other] {
            let (members, meshes) = welded.remote_group(root, &doc, &map, &[]).unwrap();
            assert_eq!(members.len(), 2);
            assert_eq!(meshes.len(), 1);
            assert_eq!(meshes[0].0, r);
        }
    }

    #[test]
    fn network_ownership_convex_mesh_part_standalone_and_welded_checks_bounds_and_mass() {
        use rbx_dom_weak::types::{Enum, Vector3};
        use crate::physics_mesh::{build_physical_config, FIDELITY_BOX, FIDELITY_HULL};
        if crate::solver::kind() == crate::solver::SolverKind::Rapier {
            return;
        }
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let (a, b, c, d) = (
            Vec3::new(-1., -1., -1.),
            Vec3::new(1., -1., -1.),
            Vec3::new(-1., 1., -1.),
            Vec3::new(-1., -1., 1.),
        );
        let verts = [a, c, b, a, b, d, a, d, c, b, c, d];
        let config = build_physical_config(&verts, Vec3::splat(2.), FIDELITY_HULL);
        let mut i = InstanceBuilder::new("MeshPart")
            .with_property("MeshId", "rbxassetid://123456")
            .with_property("CollisionFidelity", Enum::from_u32(FIDELITY_HULL))
            .with_property("Size", Vector3::new(3., 2., 3.))
            .with_property("InitialSize", Vector3::new(2., 2., 2.));
        for (name, value) in config.dom_properties() {
            i = i.with_property(name, value);
        }
        let r = doc.dom.insert(ws, i);
        let mut p = Physics::new(&mut doc);
        let mut map: rustudio_core::RefMap = [(r, r)].into_iter().collect();
        let proof = MeshProof::read(&doc, r).expect("convex mesh proof");
        assert!(p.remote_members(r, &doc, &map).is_some());
        assert!(proof.matches_guest(&p, &doc, r));

        // Conflicting CollisionFidelity (Box enum vs Hull blob) must reject.
        doc.set_prop_live(r, ustr("CollisionFidelity"), Variant::Enum(Enum::from_u32(FIDELITY_BOX)));
        assert!(p.remote_members(r, &doc, &map).is_none());
        doc.set_prop_live(r, ustr("CollisionFidelity"), Variant::Enum(Enum::from_u32(FIDELITY_HULL)));
        assert!(p.remote_members(r, &doc, &map).is_some());

        // Unsynced size edit invalidates live bounds check until sync.
        doc.set_prop_live(r, ustr("Size"), Variant::Vector3(Vector3::new(4., 2., 3.)));
        assert!(p.remote_members(r, &doc, &map).is_none());
        assert!(!proof.matches_guest(&p, &doc, r));
        p.sync(&mut doc);
        assert!(p.remote_members(r, &doc, &map).is_some());

        // Empty MeshId falls back to cuboid in physics.rs, so must reject.
        doc.set_prop_live(r, ustr("MeshId"), Variant::String(String::new()));
        assert!(p.remote_members(r, &doc, &map).is_none());
        doc.set_prop_live(r, ustr("MeshId"), Variant::String("rbxassetid://123456".into()));
        p.sync(&mut doc);

        // Welded Part + convex MeshPart is eligible from either root.
        let other = doc.dom.insert(ws, InstanceBuilder::new("Part"));
        let weld = doc.dom.insert(ws, InstanceBuilder::new("WeldConstraint")
            .with_property("Part0", other).with_property("Part1", r));
        map.insert(other, other);
        map.insert(weld, weld);
        let welded = Physics::new(&mut doc);
        for root in [r, other] {
            let (members, meshes) = welded.remote_group(root, &doc, &map, &[]).unwrap();
            assert_eq!(members.len(), 2);
            assert_eq!(meshes.len(), 1);
            assert!(meshes[0].1.matches_guest(&welded, &doc, r));
        }
    }

    #[test]
    fn network_ownership_all_primitive_welds_accept_either_root_and_exclude_meshes() {
        use rbx_dom_weak::types::Enum;
        for (class, shape, eligible) in [
            ("Part", 0, true), ("Part", 1, true), ("Part", 2, true),
            ("Part", 3, true), ("Part", 4, true), ("WedgePart", 3, true),
            ("CornerWedgePart", 4, true), ("MeshPart", 1, false),
            ("UnionOperation", 1, false), ("Seat", 1, false),
        ] {
            let mut doc = Document::new_place();
            let ws = doc.workspace().unwrap();
            let mut member = InstanceBuilder::new(class);
            if class == "Part" {
                member = member.with_property("Shape", Enum::from_u32(shape));
            }
            let a = doc.dom.insert(ws, member);
            let mut map: rustudio_core::RefMap = [(a, a)].into_iter().collect();
            let single = Physics::new(&mut doc);
            assert_eq!(single.remote_members(a, &doc, &map).is_some(), eligible, "{class} {shape}");
            let b = doc.dom.insert(ws, InstanceBuilder::new("Part").with_property("RootPriority", 100i32));
            let j = doc.dom.insert(ws, InstanceBuilder::new("WeldConstraint")
                .with_property("Part0", b).with_property("Part1", a));
            map.insert(b, b);
            map.insert(j, j);
            let welded = Physics::new(&mut doc);
            assert_eq!(welded.loose_members(a).unwrap().len(), 2);
            for r in [a, b] {
                assert_eq!(welded.remote_members(r, &doc, &map).is_some(), eligible, "{class} {shape}");
            }
        }
    }

    #[test]
    fn network_ownership_preserves_weld_constraint_offset_when_client_takes_control() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let pose = |x| Xform { pos: Vec3::new(x, 20., 0.), rot: Mat3::IDENTITY };
        let root = doc.dom.insert(ws, InstanceBuilder::new("Part")
            .with_property("RootPriority", 100i32).with_property("CFrame", pose(2.).to_cframe()));
        let member = doc.dom.insert(ws, InstanceBuilder::new("Part").with_property("CFrame", pose(3.).to_cframe()));
        let weld = doc.dom.insert(root, InstanceBuilder::new("WeldConstraint")
            .with_property("Part0", root).with_property("Part1", member));
        let mut physics = Physics::new(&mut doc);
        let map: rustudio_core::RefMap = [(root, root), (member, member), (weld, weld)].into_iter().collect();
        physics.add_owned_movers(&doc, &map, &map, &[root]);
        physics.owned_joint_edits(&doc, &doc, &map, &map);
        physics.apply_remote_pose(root, &pose(10.));
        assert_eq!(physics.remote_root_state(member).unwrap().0, pose(11.));
        physics.apply_remote_pose(member, &pose(15.));
        assert_eq!(physics.remote_root_state(root).unwrap().0, pose(14.));
    }

    #[test]
    fn network_ownership_guest_velocity_write_survives_idle_boundary() {
        if crate::solver::kind() == crate::solver::SolverKind::Rapier {
            return;
        }
        let scene = || {
            let mut d = Document::new_place();
            let ws = d.workspace().unwrap();
            d.set_prop_live(ws, ustr("Gravity"), Variant::Float32(0.));
            let r = d.dom.insert(ws, InstanceBuilder::new("Part")
                .with_property("CFrame", Xform { pos: Vec3::Y * 20., rot: Mat3::IDENTITY }.to_cframe()));
            (d, r)
        };
        let (mut mirror, part) = scene();
        let (mut client, cp) = scene();
        let s2c = [(part, cp)].into_iter().collect();
        let c2s = [(cp, part)].into_iter().collect();
        let mut server = Physics::new(&mut mirror);
        server.sync_guest_colliders(&mut mirror);
        let mut guest = ClientSim::default();
        guest.delegate(cp, Some((Vec3::ZERO, Vec3::ZERO)));
        let mut step = |writes: &[(Ref, Vec3)]| {
            guest.step(&server, &mirror, &mut client, &s2c, &c2s, writes, 1. / 60.);
        };
        for _ in 0..30 {
            step(&[]);
        }
        step(&[(cp, Vec3::X * 2.)]);
        for _ in 0..12 {
            step(&[]);
        }
        let (pose, velocity, _) = guest.physics().unwrap().remote_root_state(cp).unwrap();
        assert!(pose.pos.x > 0.3, "stalled at {:?}, {velocity:?}", pose.pos);
        assert_eq!(velocity, Vec3::X * 2.);
    }

    #[test]
    fn network_ownership_requires_an_entire_streamed_rigid_group() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let root = doc.dom.insert(ws, InstanceBuilder::new("Part").with_property("RootPriority", 100i32));
        let member = doc.dom.insert(ws, InstanceBuilder::new("Part"));
        let weld = doc.dom.insert(root, InstanceBuilder::new("WeldConstraint")
            .with_property("Part0", root).with_property("Part1", member));
        let mut physics = Physics::new(&mut doc);
        let mut map: rustudio_core::RefMap = [(root, root), (member, member), (weld, weld)].into_iter().collect();
        assert_eq!(physics.remote_members(root, &doc, &map).unwrap().len(), 2);
        for id in [root, member, weld] {
            map.remove(&id);
            assert!(physics.remote_members(root, &doc, &map).is_none());
            map.insert(id, id);
        }
        // A linked attachment could be the endpoint of an articulated
        // mechanism. This implementation deliberately keeps it on the host.
        let attachment = doc.dom.insert(member, InstanceBuilder::new("Attachment"));
        assert!(physics.remote_members(root, &doc, &map).is_none());
        doc.dom.destroy(attachment);
        assert!(physics.remote_members(root, &doc, &map).is_some());
        doc.set_prop_live(member, ustr("Anchored"), Variant::Bool(true));
        assert!(physics.remote_members(root, &doc, &map).is_none());
        physics.sync(&mut doc);
        assert!(physics.loose_members(root).is_none());
    }

    #[test]
    fn network_ownership_refreshes_contacts_before_a_guest_teleport_or_launch() {
        use rbx_dom_weak::types::Vector3;
        let pose = |x, y| Xform { pos: Vec3::new(x, y, 0.), rot: Mat3::IDENTITY }.to_cframe();
        let scene = |x, y| {
            let mut d = Document::new_place();
            let ws = d.workspace().unwrap();
            d.set_prop_live(ws, ustr("Gravity"), Variant::Float32(0.));
            let floor = d.dom.insert(ws, InstanceBuilder::new("Part")
                .with_property("Anchored", true)
                .with_property("Size", Vector3::new(20., 1., 20.))
                .with_property("CFrame", pose(0., 18.)));
            let part = d.dom.insert(ws, InstanceBuilder::new("Part")
                .with_property("Size", Vector3::new(1., 1., 1.))
                .with_property("CFrame", pose(x, y)));
            (d, floor, part)
        };
        for (teleport, initial) in [(true, false), (false, false), (false, true)] {
            let (x, y) = if teleport { (30., 19.1) } else { (0., 27.) };
            let (mut mirror, floor, part) = scene(x, y);
            let (mut client, cf, cp) = scene(x, y);
            let s2c = [(floor, cf), (part, cp)].into_iter().collect();
            let c2s = [(cf, floor), (cp, part)].into_iter().collect();
            let mut server = Physics::new(&mut mirror);
            server.sync_guest_colliders(&mut mirror);
            let mut guest = ClientSim::default();
            let step = |guest: &mut ClientSim, cd: &mut Document, writes: &[(Ref, Vec3)]| {
                guest.step(&server, &mirror, cd, &s2c, &c2s, writes, 1./60.);
            };
            let v = Vec3::NEG_Y * if teleport { 80. } else { 120. };
            if !initial {
                guest.delegate(cp, Some((Vec3::ZERO, Vec3::ZERO)));
            }
            step(&mut guest, &mut client, &[]);
            assert!(!guest.near.contains_key(&cf));
            if teleport {
                client.set_prop_live(cp, ustr("CFrame"), Variant::CFrame(pose(0., y)));
            }
            if initial {
                guest.delegate(cp, Some((v, Vec3::ZERO)));
                step(&mut guest, &mut client, &[]);
            } else {
                step(&mut guest, &mut client, &[(cp, v)]);
            }
            assert!(guest.near.contains_key(&cf), "missing floor, teleport={teleport} initial={initial}");
            for _ in 0..8 {
                step(&mut guest, &mut client, &[]);
            }
            let (xf, velocity, _) = guest.physics().unwrap().remote_root_state(cp).unwrap();
            assert!(xf.pos.y > 18.85 && velocity.y > -1., "fell through floor at {:?}, {velocity:?}", xf.pos);
        }
    }

}
