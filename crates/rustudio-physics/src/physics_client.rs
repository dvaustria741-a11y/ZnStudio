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
/// Wider neighbourhood margin around a locally simulated character body so
/// floor rays, ladder probes, and fast walks always have nearby colliders ready.
const NEAR_MARGIN_CHAR: f32 = 16.0;
const NEAR_LEAD_S: f32 = 0.5;
/// Upper bound on velocity-based query expansion (studs) so extreme flings
/// cannot explode broadphase query volumes.
const BROAD_MAX_LEAD_MARGIN: f32 = 256.0;
/// Spatial hash cell size (studs) for `ClientBroadphase`.
const BROAD_CELL_SIZE: f32 = 32.0;
/// Maximum cells spanned along any single axis before a large part (baseplate,
/// towering volume) is stored in the `oversized` list instead of the grid.
const BROAD_MAX_CELLS_AXIS: i32 = 8;

#[derive(Clone, Copy)]
struct BroadEntry {
    lo: Vec3,
    hi: Vec3,
    cells: Option<([i32; 3], [i32; 3])>,
}

/// Lightweight incremental AABB spatial index over the client DataModel (`cd`),
/// storing only interactive (`CanCollide || CanTouch`) `BasePart`s without
/// constructing Rapier shapes for distant parts. Automatically tracks streamed
/// arrivals/departures and client-moved replicated parts.
#[derive(Default)]
struct ClientBroadphase {
    doc_id: u64,
    cursor: u64,
    initialized: bool,
    entries: HashMap<Ref, BroadEntry>,
    grid: HashMap<[i32; 3], Vec<Ref>>,
    oversized: Vec<Ref>,
}

impl ClientBroadphase {
    #[inline]
    fn cell_of(v: Vec3) -> [i32; 3] {
        [
            (v.x / BROAD_CELL_SIZE).floor() as i32,
            (v.y / BROAD_CELL_SIZE).floor() as i32,
            (v.z / BROAD_CELL_SIZE).floor() as i32,
        ]
    }

    #[inline]
    fn cell_span_ok(c0: [i32; 3], c1: [i32; 3]) -> bool {
        let dx = i64::from(c1[0]) - i64::from(c0[0]);
        let dy = i64::from(c1[1]) - i64::from(c0[1]);
        let dz = i64::from(c1[2]) - i64::from(c0[2]);
        let max = i64::from(BROAD_MAX_CELLS_AXIS);
        (0..max).contains(&dx) && (0..max).contains(&dy) && (0..max).contains(&dz)
    }

    #[inline]
    fn clamped_lead_margin(speed: f32) -> f32 {
        if speed.is_finite() && speed > 0.0 {
            (speed * NEAR_LEAD_S).min(BROAD_MAX_LEAD_MARGIN)
        } else {
            0.0
        }
    }

    fn part_aabb(cd: &Document, r: Ref) -> Option<(Vec3, Vec3)> {
        let inst = cd.dom.get_by_ref(r)?;
        if !doc::is_a(&inst.class, "BasePart") || inst.class == "Terrain" {
            return None;
        }
        let can_collide = !matches!(
            inst.properties.get(&rustudio_core::ukey!("CanCollide")),
            Some(Variant::Bool(false))
        );
        let can_touch = !matches!(
            inst.properties.get(&rustudio_core::ukey!("CanTouch")),
            Some(Variant::Bool(false))
        );
        if !can_collide && !can_touch {
            return None;
        }
        let (xf, size) = pose_size_in(
            cd,
            r,
            inst,
            rustudio_core::ukey!("CFrame"),
            rustudio_core::ukey!("Size"),
        )?;
        let half = size * 0.5;
        let ext = xf.rot.x_axis.abs() * half.x
            + xf.rot.y_axis.abs() * half.y
            + xf.rot.z_axis.abs() * half.z;
        let lo = xf.pos - ext;
        let hi = xf.pos + ext;
        if !(lo.is_finite() && hi.is_finite()) {
            return None;
        }
        Some((lo, hi))
    }

    fn remove_from_storage(&mut self, r: Ref, entry: BroadEntry) {
        if let Some((c0, c1)) = entry.cells {
            for cz in c0[2]..=c1[2] {
                for cy in c0[1]..=c1[1] {
                    for cx in c0[0]..=c1[0] {
                        let key = [cx, cy, cz];
                        if let Some(bucket) = self.grid.get_mut(&key) {
                            if let Some(pos) = bucket.iter().position(|x| *x == r) {
                                bucket.swap_remove(pos);
                            }
                            if bucket.is_empty() {
                                self.grid.remove(&key);
                            }
                        }
                    }
                }
            }
        } else if let Some(pos) = self.oversized.iter().position(|x| *x == r) {
            self.oversized.swap_remove(pos);
        }
    }

    fn insert_into_storage(&mut self, r: Ref, lo: Vec3, hi: Vec3) -> BroadEntry {
        let c0 = Self::cell_of(lo);
        let c1 = Self::cell_of(hi);
        if Self::cell_span_ok(c0, c1) {
            for cz in c0[2]..=c1[2] {
                for cy in c0[1]..=c1[1] {
                    for cx in c0[0]..=c1[0] {
                        self.grid.entry([cx, cy, cz]).or_default().push(r);
                    }
                }
            }
            BroadEntry { lo, hi, cells: Some((c0, c1)) }
        } else {
            self.oversized.push(r);
            BroadEntry { lo, hi, cells: None }
        }
    }

    fn remove(&mut self, r: Ref) {
        if let Some(old) = self.entries.remove(&r) {
            self.remove_from_storage(r, old);
        }
    }

    fn upsert(&mut self, cd: &Document, ws: Ref, r: Ref) {
        let valid = cd.exists(r) && cd.is_ancestor(ws, r);
        let next = valid.then(|| Self::part_aabb(cd, r)).flatten();
        match (self.entries.get(&r).copied(), next) {
            (None, None) => {}
            (Some(_), None) => self.remove(r),
            (Some(old), Some((lo, hi))) => {
                if (old.lo - lo).abs().max_element() < 1e-4
                    && (old.hi - hi).abs().max_element() < 1e-4
                {
                    return;
                }
                let c0 = Self::cell_of(lo);
                let c1 = Self::cell_of(hi);
                let next_cells = Self::cell_span_ok(c0, c1).then_some((c0, c1));
                if old.cells == next_cells {
                    if let Some(e) = self.entries.get_mut(&r) {
                        e.lo = lo;
                        e.hi = hi;
                    }
                } else {
                    self.remove_from_storage(r, old);
                    let entry = self.insert_into_storage(r, lo, hi);
                    self.entries.insert(r, entry);
                }
            }
            (None, Some((lo, hi))) => {
                let entry = self.insert_into_storage(r, lo, hi);
                self.entries.insert(r, entry);
            }
        }
    }

    fn rebuild(&mut self, cd: &Document) {
        self.entries.clear();
        self.grid.clear();
        self.oversized.clear();
        self.doc_id = cd.id;
        self.cursor = cd.journal_end();
        self.initialized = true;
        let Some(ws) = cd.workspace() else { return };
        for inst in cd.dom.descendants_of(ws) {
            let r = inst.referent();
            if let Some((lo, hi)) = Self::part_aabb(cd, r) {
                let entry = self.insert_into_storage(r, lo, hi);
                self.entries.insert(r, entry);
            }
        }
    }

    fn sync(&mut self, cd: &Document) {
        if !self.initialized || self.doc_id != cd.id {
            self.rebuild(cd);
            return;
        }
        let Some(ws) = cd.workspace() else {
            self.entries.clear();
            self.grid.clear();
            self.oversized.clear();
            self.cursor = cd.journal_end();
            return;
        };
        let marks: Option<Vec<doc::Mark>> = cd.marks_since(self.cursor).map(|m| m.to_vec());
        self.cursor = cd.journal_end();
        let Some(marks) = marks else {
            self.rebuild(cd);
            return;
        };
        if marks.is_empty() {
            return;
        }
        let mut seen: HashSet<Ref> = HashSet::default();
        for mark in marks {
            match mark {
                doc::Mark::Tree(t) => {
                    if cd.exists(t) && cd.is_ancestor(ws, t) {
                        for inst in cd.dom.descendants_of(t) {
                            let r = inst.referent();
                            if seen.insert(r) {
                                self.upsert(cd, ws, r);
                            }
                        }
                    } else if cd.exists(t) {
                        for inst in cd.dom.descendants_of(t) {
                            let r = inst.referent();
                            if seen.insert(r) {
                                self.remove(r);
                            }
                        }
                    } else if seen.insert(t) {
                        self.remove(t);
                    }
                }
                doc::Mark::Prop(r, key)
                    if matches!(
                        key.as_str(),
                        "CFrame" | "Position" | "Orientation" | "Rotation" | "Size" | "CanCollide" | "CanTouch"
                    ) =>
                {
                    if seen.insert(r) {
                        self.upsert(cd, ws, r);
                    }
                }
                _ => {}
            }
        }
        // Compact if mass deletions left many orphaned entries.
        if self.entries.len() > 1024 && self.entries.len() > cd.dom.len().saturating_mul(2) {
            self.rebuild(cd);
        }
    }

    fn query_aabb(&mut self, cd: &Document, ws: Ref, lo: Vec3, hi: Vec3, out: &mut HashSet<Ref>) {
        if !(lo.is_finite() && hi.is_finite()) {
            return;
        }
        let c0 = Self::cell_of(lo);
        let c1 = Self::cell_of(hi);
        let dx = (i64::from(c1[0]) - i64::from(c0[0]) + 1).max(0) as u64;
        let dy = (i64::from(c1[1]) - i64::from(c0[1]) + 1).max(0) as u64;
        let dz = (i64::from(c1[2]) - i64::from(c0[2]) + 1).max(0) as u64;
        let spanned = dx.saturating_mul(dy).saturating_mul(dz);
        let mut stale: Vec<Ref> = Vec::new();
        if spanned > self.grid.len() as u64 {
            // Spanned query volume exceeds occupied grid buckets: scan entries
            // directly in O(entries) to stay bounded on extreme queries/flings.
            for (&r, &e) in &self.entries {
                if e.lo.cmple(hi).all() && e.hi.cmpge(lo).all() {
                    if cd.exists(r) && cd.is_ancestor(ws, r) {
                        out.insert(r);
                    } else {
                        stale.push(r);
                    }
                }
            }
        } else {
            for &r in &self.oversized {
                let Some(&e) = self.entries.get(&r) else { continue };
                if e.lo.cmple(hi).all() && e.hi.cmpge(lo).all() {
                    if cd.exists(r) && cd.is_ancestor(ws, r) {
                        out.insert(r);
                    } else {
                        stale.push(r);
                    }
                }
            }
            for cz in c0[2]..=c1[2] {
                for cy in c0[1]..=c1[1] {
                    for cx in c0[0]..=c1[0] {
                        let Some(bucket) = self.grid.get(&[cx, cy, cz]) else { continue };
                        for &r in bucket {
                            let Some(&e) = self.entries.get(&r) else { continue };
                            if e.lo.cmple(hi).all() && e.hi.cmpge(lo).all() {
                                if cd.exists(r) && cd.is_ancestor(ws, r) {
                                    out.insert(r);
                                } else {
                                    stale.push(r);
                                }
                            }
                        }
                    }
                }
            }
        }
        for r in stale {
            self.remove(r);
        }
    }
}

/// Collision and mass proof for a delegated `MeshPart` (either stored `BLOCK`
/// box fidelity or stored `CSGPHS` convex pieces). Both peers verify this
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
        use crate::physics_mesh::{of_part, scale, Geometry, BOX_BLOB, FIDELITY_BOX};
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
        if s.data().is_empty() {
            return None;
        }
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
            // A part without PhysicalConfigData is a box too. Only an actual
            // stored record certifies the collider.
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
        // Stored CSGPHS convex pieces: physics.rs only constructs the stored
        // convex collider when MeshId is non-empty and fidelity != Box.
        if !has_mesh_id(d, r) {
            return None;
        }
        let Geometry::Pieces(pieces) = of_part(d, r)? else {
            return None;
        };
        if pieces.fidelity == FIDELITY_BOX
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
    /// A client-owned part was found (`needs_world`); the world is built on
    /// the next step.
    local_detected: bool,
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
    /// Lightweight incremental AABB spatial index over `cd` for discovering nearby
    /// replicated parts (including streamed arrivals and client-moved parts) without
    /// constructing a full mirror Rapier world.
    broadphase: ClientBroadphase,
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

    pub fn is_local_unanchored_part(&self, r: Ref) -> bool {
        self.local_unanchored.contains(&r)
    }

    pub fn has_local_detected(&self) -> bool {
        self.local_detected || !self.delegated.is_empty() || !self.local_unanchored.is_empty()
    }

    /// All non-external dynamic assembly parts currently owned/simulated by `ClientSim`.
    pub fn owned_dynamic_parts(&self) -> HashSet<Ref> {
        let Some(p) = self.physics.as_ref() else {
            return HashSet::default();
        };
        p.asms
            .values()
            .flat_map(|a| a.parts.iter().copied())
            .filter(|r| !p.external.contains(r))
            .collect()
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

    pub fn physics_mut(&mut self) -> Option<&mut Physics> {
        self.physics.as_mut()
    }

    pub fn broadphase_initialized(&self) -> bool {
        self.broadphase.initialized
    }

    /// Lazily creates the unified client `Physics` world for a locally simulated
    /// character (and any local parts / delegated mechanisms) with
    /// `prediction_surfaces` enabled and `ClientBroadphase` initialized on `cd`.
    pub fn ensure_world_for_character(
        &mut self,
        cd: &mut Document,
        c2s: &rustudio_core::RefMap,
        groups: rustudio_core::collision_groups::Shared,
        seed_from: Option<&Physics>,
    ) -> &mut Physics {
        self.broadphase.sync(cd);
        let local_unanchored = &mut self.local_unanchored;
        let p = self.physics.get_or_insert_with(|| {
            let mut skip: HashSet<Ref> = HashSet::default();
            if let Some(ws) = cd.workspace() {
                for i in cd.dom.descendants_of(ws) {
                    let r = i.referent();
                    if doc::is_a(&i.class, "BasePart") && c2s.contains_key(&r) && !local_unanchored.contains(&r) {
                        skip.insert(r);
                    }
                }
            }
            let mut p = Physics::new_skipping_with_terrain(cd, skip, seed_from);
            p.groups = groups;
            p.enable_prediction_surfaces();
            p.fresh = Some(Vec::new());
            p.anchored_marks = Some(Vec::new());
            p.follower_eps = (FOLLOWER_EPS_POS, FOLLOWER_EPS_ROT);
            p
        });
        p.enable_prediction_surfaces();
        p
    }

    /// Updates `ClientBroadphase` on `cd`, pulls replicated parts intersecting
    /// `regions` (excluding `exclude`, e.g. the local character's own parts) into
    /// `ClientSim`'s world as `external` colliders, evicts distant ones, and syncs
    /// local terrain chunks.
    pub fn pull_near_around(
        &mut self,
        cd: &mut Document,
        c2s: &rustudio_core::RefMap,
        regions: &[(Vec3, Vec3)],
        exclude: &HashSet<Ref>,
    ) {
        self.broadphase.sync(cd);
        let Some(p) = self.physics.as_mut() else { return };
        let Some(ws) = cd.workspace() else { return };
        let mut now: HashSet<Ref> = HashSet::default();
        for &(lo, hi) in regions {
            self.broadphase.query_aabb(cd, ws, lo, hi, &mut now);
        }
        let frame = self.frame;
        let mut requeue: Vec<Ref> = Vec::new();
        for r in &now {
            if !c2s.contains_key(r)
                || self.local_unanchored.contains(r)
                || self.delegated.contains(r)
                || exclude.contains(r)
                || p.in_humanoid(*r)
            {
                continue;
            }
            if self.near.insert(*r, frame).is_none() {
                p.skip.remove(r);
                p.external.insert(*r);
                requeue.push(*r);
            }
        }
        self.near.retain(|r, seen| {
            if self.local_unanchored.contains(r) || self.delegated.contains(r) || exclude.contains(r) || p.in_humanoid(*r) {
                return false;
            }
            if frame.saturating_sub(*seen) <= NEAR_KEEP {
                return true;
            }
            p.skip.insert(*r);
            p.external.remove(r);
            requeue.push(*r);
            false
        });
        if !requeue.is_empty() {
            p.queued.extend(requeue);
            p.sync(cd);
            if let Some(f) = p.fresh.as_mut() {
                f.retain(|r| !(c2s.contains_key(r) && !self.local_unanchored.contains(r) && self.near.contains_key(r)));
            }
            if !p.parts.is_empty() {
                p.world.detect_collisions(&(), &());
                p.broadphase_dirty = false;
            }
        }
        p.sync_terrain_colliders();
    }

    /// Unified client simulation step for a Guest hosting a client-owned character
    /// (and/or local parts and delegated assemblies): syncs `cd`, discovers nearby
    /// replicated colliders via `ClientBroadphase` (catching streamed cells and
    /// client-moved replicated parts), overlays replicated surface velocities onto
    /// moving unanchored `external` platforms, and steps at 240 Hz substeps.
    #[allow(clippy::too_many_arguments)]
    pub fn step_with_surfaces(
        &mut self,
        sd: Option<&Document>,
        cd: &mut Document,
        c2s: &rustudio_core::RefMap,
        vel: &[(Ref, Vec3)],
        replicated_vels: &HashMap<Ref, Vec3>,
        dt: f32,
    ) -> StepResult {
        if std::env::var_os("RUSTUDIO_NO_CLIENT_PHYSICS").is_some() {
            return StepResult::default();
        }
        self.frame += 1;
        let Some(p) = self.physics.as_mut() else {
            return StepResult::default();
        };
        p.enable_prediction_surfaces();
        for (r, on) in std::mem::take(&mut self.hold_changes) {
            if on {
                p.skip.insert(r);
            } else {
                p.skip.remove(&r);
            }
            p.queued.insert(r);
        }
        let sc = rustudio_core::bench::scope("pc_sync");
        let before_sync = p.loose_revision();
        p.sync(cd);
        drop(sc);
        for r in &self.keep_awake {
            p.wake_part(*r);
        }
        let mut requeue: Vec<Ref> = Vec::new();
        let mut new_body = false;
        if let Some(sd) = sd {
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
                if self.delegated.contains(&r) || p.in_humanoid(r) || !cd.exists(r) || !sd.exists(s) {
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
                    }
                }
            }
            if !local_requeue.is_empty() {
                p.queued.extend(local_requeue);
                p.sync(cd);
            }
        }
        let fresh = p.fresh.replace(Vec::new()).unwrap_or_default();
        for r in fresh {
            if p.in_humanoid(r) || self.delegated.contains(&r) {
                continue;
            }
            let Some(pb) = p.parts.get(&r) else { continue };
            let local_dyn = self.local_unanchored.contains(&r);
            if pb.asm.is_some() && (!c2s.contains_key(&r) || local_dyn) {
                new_body = true;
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
        if !requeue.is_empty() {
            p.queued.extend(requeue);
            p.sync(cd);
            if let Some(f) = p.fresh.as_mut() {
                f.retain(|r| !(c2s.contains_key(r) && !self.local_unanchored.contains(r) && self.near.contains_key(r)));
            }
        }
        let relocated = !self.delegated.is_empty() && p.loose_revision() != before_sync;
        let has_hums = !p.hums.by_model.is_empty();
        // Refresh neighbourhood every frame when a character is active (fast O(cell) grid lookup)
        // or periodically for loose client bodies so client-moved replicated parts (`LavaPart`)
        // enter the world on the exact frame they overlap the character.
        let mut regions: Vec<(Vec3, Vec3)> = Vec::new();
        if has_hums || self.frame % NEAR_EVERY == 1 || new_body || relocated {
            for hb in p.hums.by_model.values() {
                if let Some(b) = p.world.bodies.get(hb.body) {
                    let pos = gv(b.translation());
                    if pos.is_finite() {
                        let speed = gv(b.linvel()).length();
                        let margin = NEAR_MARGIN_CHAR + ClientBroadphase::clamped_lead_margin(speed);
                        let half = Vec3::new(2.0 + margin, 4.0 + margin, 2.0 + margin);
                        regions.push((pos - half, pos + half));
                    }
                }
            }
            for a in p.asms.values() {
                let Some(b) = p.world.bodies.get(a.body) else { continue };
                let mut bb: Option<rp::Aabb> = None;
                for r in &a.parts {
                    if let Some(c) = p.parts.get(r).and_then(|pb| p.world.colliders.get(pb.collider)) {
                        let x = c.compute_aabb();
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
                    let lo = gv(bb.mins);
                    let hi = gv(bb.maxs);
                    if lo.is_finite() && hi.is_finite() {
                        let speed = gv(b.linvel()).length();
                        let pad = Vec3::splat(NEAR_MARGIN + ClientBroadphase::clamped_lead_margin(speed));
                        regions.push((lo - pad, hi + pad));
                    }
                }
            }
        }
        let empty_excl: HashSet<Ref> = HashSet::default();
        if !regions.is_empty() {
            let _ex = rustudio_core::bench::scope("pc_near");
            self.pull_near_around(cd, c2s, &regions, &empty_excl);
        }
        let Some(p) = self.physics.as_mut() else {
            return StepResult::default();
        };
        p.refresh_guest_surfaces(cd.id, replicated_vels);
        for (r, (v, w)) in self.seeds.drain() {
            p.set_velocity(r, v);
            p.set_spin(r, w, false);
        }
        for (r, v) in vel {
            if !p.external.contains(r)
                && (!c2s.contains_key(r) || self.local_unanchored.contains(r) || self.delegated.contains(r))
            {
                p.set_velocity(*r, *v);
            }
        }
        if p.asms.is_empty() && p.hums.by_model.is_empty() {
            return StepResult::default();
        }
        let _sc = rustudio_core::bench::scope("pc_step");
        p.step(cd, dt)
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
                if !p.external.contains(r)
                    && (!c2s.contains_key(r) || self.local_unanchored.contains(r) || self.delegated.contains(r))
                {
                    out.insert(*r, m);
                }
            }
        }
        for h in p.hums.by_model.values() {
            let Some(b) = p.world.bodies.get(h.body) else { continue };
            let m = (gv(b.linvel()), gv(b.angvel()), gv(b.center_of_mass()));
            for hp in &h.parts {
                out.insert(hp.part, m);
            }
        }
        out
    }

    /// Whether this client needs a simulation world of its own (and so a
    /// world of neighbouring replicated colliders to query): it already has
    /// one, simulates a delegated body, or owns at least one non-replicated
    /// BasePart in Workspace (or a locally unanchored replicated part).
    /// Scans the client's Workspace once, then follows its journal so 100k+
    /// Workspace instances are never walked periodically; once true it
    /// stays true.
    pub fn needs_world(
        &mut self,
        sd: &Document,
        cd: &mut Document,
        c2s: &rustudio_core::RefMap,
        vel: &[(Ref, Vec3)],
    ) -> bool {
        if self.physics.is_some() || !self.delegated.is_empty() || self.local_detected {
            return true;
        }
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
        self.local_detected |= has_local_part;
        has_local_part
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
        if !self.needs_world(sd, cd, c2s, vel) {
            return StepResult::default();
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
            if !p.external.contains(r)
                && (!c2s.contains_key(r) || self.local_unanchored.contains(r) || self.delegated.contains(r))
            {
                p.set_velocity(*r, *v);
            }
        }
        // Nothing of its own to move: skip the solver (the usual case). Broad-phase
        // refresh is deferred to `ensure_broadphase` right before `query_pipeline()`
        // is actually called (`extract_remote_link` / `link_client_bodies`), so
        // moving anchored/VFX parts at 200+ Hz never pay full `detect_collisions`
        // when no client-link spatial query runs.
        if p.asms.is_empty() {
            return StepResult::default();
        }
        let _sc = rustudio_core::bench::scope("pc_step");
        p.step(cd, dt)
    }

    /// Flushes the client world's broad-phase on demand before spatial queries
    /// (`extract_remote_link`, `link_client_bodies`) when colliders changed since
    /// the last step or query flush.
    pub(crate) fn ensure_broadphase(&mut self) {
        if let Some(p) = self.physics.as_mut() {
            if p.broadphase_dirty && !p.parts.is_empty() {
                let _b = rustudio_core::bench::scope("pc_broad");
                p.world.detect_collisions(&(), &());
                p.broadphase_dirty = false;
            }
        }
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

    #[test]
    fn static_client_sim_updates_broadphase_only_when_colliders_change() {
        use rbx_dom_weak::types::{CFrame, Vector3};
        let mut server_doc = Document::new_place();
        let mut client_doc = Document::new_place();
        let ws = client_doc.workspace().unwrap();
        let local_part = client_doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("LocalFloor")
                .with_property("Anchored", Variant::Bool(true))
                .with_property("Size", Variant::Vector3(Vector3::new(10.0, 2.0, 10.0)))
                .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(0.0, 5.0, 0.0), CFrame::identity().orientation))),
        );
        client_doc.mark_tree(local_part);
        let server = Physics::new(&mut server_doc);
        let s2c = rustudio_core::RefMap::default();
        let c2s = rustudio_core::RefMap::default();
        let mut sim = ClientSim::default();

        // First step builds the local static part; broadphase refresh is deferred until queried.
        sim.step(&server, &server_doc, &mut client_doc, &s2c, &c2s, &[], 1.0 / 60.0);
        let p = sim.physics().expect("client physics built");
        assert!(p.asms.is_empty());
        assert!(p.broadphase_dirty, "idle step must defer broadphase refresh until queried");
        // Querying with no character must not flush broadphase.
        let (empty, _) = sim.extract_remote_link(&client_doc, &c2s, None, 0.0);
        assert!(empty.is_empty());
        assert!(sim.physics().unwrap().broadphase_dirty);
        // Querying with a character flushes broadphase on demand and finds the local floor.
        let (statics, _) = sim.extract_remote_link(&client_doc, &c2s, Some(Vec3::new(0.0, 6.0, 0.0)), 0.0);
        assert!(!sim.physics().unwrap().broadphase_dirty, "query must flush broadphase_dirty");
        assert!(statics.iter().any(|s| s.part == local_part), "local floor must be queryable");

        // Second idle step must keep broadphase clean (no redundant detect_collisions).
        sim.step(&server, &server_doc, &mut client_doc, &s2c, &c2s, &[], 1.0 / 60.0);
        assert!(!sim.physics().unwrap().broadphase_dirty);

        // Moving the local static part must dirty broadphase and update its query AABB on next query.
        client_doc.set_prop_live(
            local_part,
            ustr("CFrame"),
            Variant::CFrame(CFrame::new(Vector3::new(200.0, 5.0, 0.0), CFrame::identity().orientation)),
        );
        sim.step(&server, &server_doc, &mut client_doc, &s2c, &c2s, &[], 1.0 / 60.0);
        assert!(sim.physics().unwrap().broadphase_dirty);
        let (near_old, _) = sim.extract_remote_link(&client_doc, &c2s, Some(Vec3::new(0.0, 6.0, 0.0)), 0.0);
        assert!(!sim.physics().unwrap().broadphase_dirty);
        let (near_new, _) = sim.extract_remote_link(&client_doc, &c2s, Some(Vec3::new(200.0, 6.0, 0.0)), 0.0);
        assert!(!near_old.iter().any(|s| s.part == local_part), "moved part must leave old broadphase region");
        assert!(near_new.iter().any(|s| s.part == local_part), "moved part must appear at new broadphase region");
    }

    /// Helper: builds a minimal standing R15-like Humanoid character in `doc` at `root_pos`.
    fn insert_test_character(doc: &mut Document, root_pos: Vec3) -> (Ref, Ref, Vec<(Ref, Xform)>) {
        use rbx_dom_weak::types::Vector3;
        let ws = doc.workspace().unwrap();
        let model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("PlayerChar"));
        let _hum = doc.dom.insert(
            model,
            InstanceBuilder::new("Humanoid")
                .with_property("HipHeight", Variant::Float32(2.0))
                .with_property("WalkSpeed", Variant::Float32(16.0))
                .with_property("JumpPower", Variant::Float32(50.0)),
        );
        let root_xf = Xform { pos: root_pos, rot: Mat3::IDENTITY };
        let root = doc.dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("HumanoidRootPart")
                .with_property("Anchored", Variant::Bool(false))
                .with_property("CanCollide", Variant::Bool(true))
                .with_property("Size", Variant::Vector3(Vector3::new(2.0, 2.0, 1.0)))
                .with_property("CFrame", Variant::CFrame(root_xf.to_cframe())),
        );
        let head_xf = Xform { pos: root_pos + Vec3::new(0.0, 1.5, 0.0), rot: Mat3::IDENTITY };
        let head = doc.dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("Head")
                .with_property("Anchored", Variant::Bool(false))
                .with_property("CanCollide", Variant::Bool(true))
                .with_property("Size", Variant::Vector3(Vector3::new(2.0, 1.0, 1.0)))
                .with_property("CFrame", Variant::CFrame(head_xf.to_cframe())),
        );
        doc.mark_tree(model);
        (model, root, vec![(root, root_xf), (head, head_xf)])
    }

    #[test]
    fn client_broadphase_pulls_client_moved_replicated_part_into_near_set() {
        use rbx_dom_weak::types::{CFrame, Vector3};
        let mut cd = Document::new_place();
        let ws = cd.workspace().unwrap();
        let lava = cd.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("LavaPart")
                .with_property("Anchored", Variant::Bool(true))
                .with_property("CanCollide", Variant::Bool(false))
                .with_property("CanTouch", Variant::Bool(true))
                .with_property("Size", Variant::Vector3(Vector3::new(50.0, 240.0, 50.0)))
                .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(200.0, -150.0, 0.0), CFrame::identity().orientation))),
        );
        let floor = cd.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Floor")
                .with_property("Anchored", Variant::Bool(true))
                .with_property("CanCollide", Variant::Bool(true))
                .with_property("Size", Variant::Vector3(Vector3::new(50.0, 2.0, 50.0)))
                .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(200.0, 48.0, 0.0), CFrame::identity().orientation))),
        );
        let (model, root, parts) = insert_test_character(&mut cd, Vec3::new(200.0, 52.0, 0.0));
        let mut c2s = rustudio_core::RefMap::default();
        c2s.insert(lava, Ref::new());
        c2s.insert(floor, Ref::new());
        c2s.insert(root, Ref::new());
        c2s.insert(parts[1].0, Ref::new());

        let mut sim = ClientSim::default();
        {
            let p = sim.ensure_world_for_character(&mut cd, &c2s, rustudio_core::collision_groups::shared(), None);
            p.skip.insert(root);
            p.skip.insert(parts[1].0);
            p.add_humanoid(&cd, model, root, &parts);
        }
        let empty_vels = HashMap::default();
        sim.step_with_surfaces(None, &mut cd, &c2s, &[], &empty_vels, 1.0 / 60.0);
        assert!(sim.near.contains_key(&floor), "nearby replicated floor must enter near set");
        assert!(!sim.near.contains_key(&lava), "distant lava must stay out of near set initially");

        // LocalScript moves replicated LavaPart upward to submerge the character.
        cd.set_prop_live(
            lava,
            ustr("CFrame"),
            Variant::CFrame(CFrame::new(Vector3::new(200.0, 100.0, 0.0), CFrame::identity().orientation)),
        );
        sim.step_with_surfaces(None, &mut cd, &c2s, &[], &empty_vels, 1.0 / 60.0);
        assert!(sim.near.contains_key(&lava), "client-moved replicated LavaPart must enter near set immediately");
        let touches = sim.physics_mut().unwrap().humanoid_touching(model);
        assert!(
            touches.iter().any(|&(_, b)| b == lava),
            "character must detect touch against client-moved replicated LavaPart: {touches:?}"
        );
    }

    #[test]
    fn client_sim_treadmill_and_moving_unanchored_platform_transfer_surface_velocity() {
        use rbx_dom_weak::types::{CFrame, Vector3};
        // 1. Anchored treadmill with AssemblyLinearVelocity = (12, 0, 0).
        // Placed at y = 10 (top y = 11) so it is well above `Document::new_place()`'s
        // default `SpawnLocation` (top y = 1) and cannot tie coplanar floor raycasts.
        let mut cd = Document::new_place();
        let ws = cd.workspace().unwrap();
        let treadmill = cd.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Treadmill")
                .with_property("Anchored", Variant::Bool(true))
                .with_property("CanCollide", Variant::Bool(true))
                .with_property("Size", Variant::Vector3(Vector3::new(60.0, 2.0, 60.0)))
                .with_property("AssemblyLinearVelocity", Variant::Vector3(Vector3::new(12.0, 0.0, 0.0)))
                .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(0.0, 10.0, 0.0), CFrame::identity().orientation))),
        );
        let (model, root, parts) = insert_test_character(&mut cd, Vec3::new(0.0, 14.0, 0.0));
        let mut c2s = rustudio_core::RefMap::default();
        c2s.insert(treadmill, Ref::new());
        c2s.insert(root, Ref::new());
        c2s.insert(parts[1].0, Ref::new());

        let mut sim = ClientSim::default();
        let shape = HumShape { hip: 2.0, root_size: Vec3::new(2.0, 2.0, 1.0), box_lo: Vec3::new(-1.0, -1.0, -0.5), box_hi: Vec3::new(1.0, 2.0, 0.5), root_lift: 0.0, mass: 10.0, parts: 2, r6: false };
        let own: HashSet<Ref> = parts.iter().map(|&(r, _)| r).collect();
        {
            let p = sim.ensure_world_for_character(&mut cd, &c2s, rustudio_core::collision_groups::shared(), None);
            p.skip.insert(root);
            p.skip.insert(parts[1].0);
            p.add_humanoid(&cd, model, root, &parts);
        }
        sim.pull_near_around(&mut cd, &c2s, &[(Vec3::new(-20.0, 0.0, -20.0), Vec3::new(20.0, 30.0, 20.0))], &own);
        let mut hum = crate::humanoid::Humanoid::default();
        let empty_vels = HashMap::default();
        for _ in 0..30 {
            let p = sim.physics_mut().unwrap();
            let (xf, rv, rw) = p.humanoid_root(model).unwrap();
            let rot = glam::Quat::from_mat3(&xf.rot);
            let floor = p.humanoid_floor(&cd, model, xf.pos, rot, &shape, true, &own);
            let inp = crate::humanoid::FrameIn {
                dt: 1.0 / 60.0,
                move_dir: Vec3::ZERO,
                move_mag: 0.0,
                walk_speed: 16.0,
                auto_rotate: true,
                camera_relative: None,
                jump: false,
                jump_velocity: 50.0,
                sit: false,
                has_seat: false,
                platform_stand: false,
                dead: false,
                anchored: false,
                floor: floor.map(|f| f.0),
                full_hip: 3.0,
                cos_max_slope: 89.0_f32.to_radians().cos(),
                ladder: false,
                in_water: false,
                submerged: false,
                scale: 1.0,
                root_rot: xf.rot,
                root_pos: xf.pos,
                root_v: rv,
                root_w: rw,
                torso_up: Some(xf.rot.y_axis),
                no_neck: false,
            };
            hum.frame(&inp);
            let step = crate::humanoid::StepIn {
                floor: floor.map(|f| f.0),
                full_hip: 3.0,
                cos_max_slope: 89.0_f32.to_radians().cos(),
                ladder: false,
                jump_velocity: 50.0,
                accel_scale: 1.0,
                ceiling: false,
            };
            p.set_humanoid_ctl(model, Some(hum_body::HumCtl { hum: hum.clone(), step, floor_part: floor.and_then(|f| f.1), hrp: root, last: Default::default(), level: 1 }));
            sim.step_with_surfaces(None, &mut cd, &c2s, &[], &empty_vels, 1.0 / 60.0);
            if let Some(ctl) = sim.physics_mut().unwrap().humanoid_ctl(model) {
                hum = ctl.hum.clone();
            }
        }
        let vx_treadmill = sim.physics().unwrap().humanoid_com_velocity(model).unwrap().x;
        assert!(vx_treadmill > 8.0, "character on anchored treadmill must inherit conveyor velocity, got vx={vx_treadmill:.2}");

        // 2. Unanchored moving replicated platform with surface velocity via `replicated_vels`.
        let mut cd2 = Document::new_place();
        let ws2 = cd2.workspace().unwrap();
        let plat = cd2.dom.insert(
            ws2,
            InstanceBuilder::new("Part")
                .with_name("MovingPlatform")
                .with_property("Anchored", Variant::Bool(false))
                .with_property("CanCollide", Variant::Bool(true))
                .with_property("Size", Variant::Vector3(Vector3::new(60.0, 2.0, 60.0)))
                .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(0.0, 10.0, 0.0), CFrame::identity().orientation))),
        );
        let (model2, root2, parts2) = insert_test_character(&mut cd2, Vec3::new(0.0, 14.0, 0.0));
        let mut c2s2 = rustudio_core::RefMap::default();
        c2s2.insert(plat, Ref::new());
        c2s2.insert(root2, Ref::new());
        c2s2.insert(parts2[1].0, Ref::new());

        let mut sim2 = ClientSim::default();
        let own2: HashSet<Ref> = parts2.iter().map(|&(r, _)| r).collect();
        {
            let p = sim2.ensure_world_for_character(&mut cd2, &c2s2, rustudio_core::collision_groups::shared(), None);
            p.skip.insert(root2);
            p.skip.insert(parts2[1].0);
            p.add_humanoid(&cd2, model2, root2, &parts2);
        }
        sim2.pull_near_around(&mut cd2, &c2s2, &[(Vec3::new(-20.0, 0.0, -20.0), Vec3::new(20.0, 30.0, 20.0))], &own2);
        let mut rep_vels = HashMap::default();
        rep_vels.insert(plat, Vec3::new(10.0, 0.0, 0.0));
        let mut hum2 = crate::humanoid::Humanoid::default();
        for step_i in 0..30 {
            let px = step_i as f32 * (10.0 / 60.0);
            cd2.set_prop_live(plat, ustr("CFrame"), Variant::CFrame(CFrame::new(Vector3::new(px, 10.0, 0.0), CFrame::identity().orientation)));
            let p = sim2.physics_mut().unwrap();
            let (xf, rv, rw) = p.humanoid_root(model2).unwrap();
            let rot = glam::Quat::from_mat3(&xf.rot);
            let floor = p.humanoid_floor(&cd2, model2, xf.pos, rot, &shape, true, &own2);
            let inp = crate::humanoid::FrameIn {
                dt: 1.0 / 60.0,
                move_dir: Vec3::ZERO,
                move_mag: 0.0,
                walk_speed: 16.0,
                auto_rotate: true,
                camera_relative: None,
                jump: false,
                jump_velocity: 50.0,
                sit: false,
                has_seat: false,
                platform_stand: false,
                dead: false,
                anchored: false,
                floor: floor.map(|f| f.0),
                full_hip: 3.0,
                cos_max_slope: 89.0_f32.to_radians().cos(),
                ladder: false,
                in_water: false,
                submerged: false,
                scale: 1.0,
                root_rot: xf.rot,
                root_pos: xf.pos,
                root_v: rv,
                root_w: rw,
                torso_up: Some(xf.rot.y_axis),
                no_neck: false,
            };
            hum2.frame(&inp);
            let step = crate::humanoid::StepIn {
                floor: floor.map(|f| f.0),
                full_hip: 3.0,
                cos_max_slope: 89.0_f32.to_radians().cos(),
                ladder: false,
                jump_velocity: 50.0,
                accel_scale: 1.0,
                ceiling: false,
            };
            p.set_humanoid_ctl(model2, Some(hum_body::HumCtl { hum: hum2.clone(), step, floor_part: floor.and_then(|f| f.1), hrp: root2, last: Default::default(), level: 1 }));
            sim2.step_with_surfaces(None, &mut cd2, &c2s2, &[], &rep_vels, 1.0 / 60.0);
            if let Some(ctl) = sim2.physics_mut().unwrap().humanoid_ctl(model2) {
                hum2 = ctl.hum.clone();
            }
        }
        let vx_plat = sim2.physics().unwrap().humanoid_com_velocity(model2).unwrap().x;
        assert!(vx_plat > 7.0, "character on moving unanchored external platform must inherit surface velocity, got vx={vx_plat:.2}");
    }

    #[test]
    fn client_owned_jump_height_and_walk_speed_invariant_across_60_120_144_240hz() {
        use rbx_dom_weak::types::{CFrame, Vector3};
        let run_at_hz = |hz: f32| -> (f32, f32) {
            let dt = 1.0 / hz;
            let mut cd = Document::new_place();
            let ws = cd.workspace().unwrap();
            let floor = cd.dom.insert(
                ws,
                InstanceBuilder::new("Part")
                    .with_name("Floor")
                    .with_property("Anchored", Variant::Bool(true))
                    .with_property("CanCollide", Variant::Bool(true))
                    .with_property("Size", Variant::Vector3(Vector3::new(200.0, 2.0, 200.0)))
                    .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(0.0, 10.0, 0.0), CFrame::identity().orientation))),
            );
            let (model, root, parts) = insert_test_character(&mut cd, Vec3::new(0.0, 14.0, 0.0));
            let mut c2s = rustudio_core::RefMap::default();
            c2s.insert(floor, Ref::new());
            c2s.insert(root, Ref::new());
            c2s.insert(parts[1].0, Ref::new());
            let mut sim = ClientSim::default();
            let shape = HumShape { hip: 2.0, root_size: Vec3::new(2.0, 2.0, 1.0), box_lo: Vec3::new(-1.0, -1.0, -0.5), box_hi: Vec3::new(1.0, 2.0, 0.5), root_lift: 0.0, mass: 10.0, parts: 2, r6: false };
            let own: HashSet<Ref> = parts.iter().map(|&(r, _)| r).collect();
            {
                let p = sim.ensure_world_for_character(&mut cd, &c2s, rustudio_core::collision_groups::shared(), None);
                p.skip.insert(root);
                p.skip.insert(parts[1].0);
                p.add_humanoid(&cd, model, root, &parts);
            }
            sim.pull_near_around(&mut cd, &c2s, &[(Vec3::new(-20.0, 0.0, -20.0), Vec3::new(20.0, 30.0, 20.0))], &own);
            let mut hum = crate::humanoid::Humanoid::default();
            let empty_vels = HashMap::default();
            let mut step_one = |move_dir: Vec3, jump: bool| -> Vec3 {
                let p = sim.physics_mut().unwrap();
                let (xf, rv, rw) = p.humanoid_root(model).unwrap();
                let rot = glam::Quat::from_mat3(&xf.rot);
                let floor = p.humanoid_floor(&cd, model, xf.pos, rot, &shape, true, &own);
                let inp = crate::humanoid::FrameIn {
                    dt,
                    move_dir,
                    move_mag: move_dir.length(),
                    walk_speed: 16.0,
                    auto_rotate: true,
                    camera_relative: None,
                    jump,
                    jump_velocity: 50.0,
                    sit: false,
                    has_seat: false,
                    platform_stand: false,
                    dead: false,
                    anchored: false,
                    floor: floor.map(|f| f.0),
                    full_hip: 3.0,
                    cos_max_slope: 89.0_f32.to_radians().cos(),
                    ladder: false,
                    in_water: false,
                    submerged: false,
                    scale: 1.0,
                    root_rot: xf.rot,
                    root_pos: xf.pos,
                    root_v: rv,
                    root_w: rw,
                    torso_up: Some(xf.rot.y_axis),
                    no_neck: false,
                };
                hum.frame(&inp);
                let step = crate::humanoid::StepIn {
                    floor: floor.map(|f| f.0),
                    full_hip: 3.0,
                    cos_max_slope: 89.0_f32.to_radians().cos(),
                    ladder: false,
                    jump_velocity: 50.0,
                    accel_scale: 1.0,
                    ceiling: false,
                };
                p.set_humanoid_ctl(model, Some(hum_body::HumCtl { hum: hum.clone(), step, floor_part: floor.and_then(|f| f.1), hrp: root, last: Default::default(), level: 1 }));
                sim.step_with_surfaces(None, &mut cd, &c2s, &[], &empty_vels, dt);
                if let Some(ctl) = sim.physics_mut().unwrap().humanoid_ctl(model) {
                    hum = ctl.hum.clone();
                }
                sim.physics().unwrap().humanoid_root(model).unwrap().0.pos
            };
            let settle_n = (0.3 * hz).round() as usize;
            let mut base_pos = Vec3::ZERO;
            for _ in 0..settle_n {
                base_pos = step_one(Vec3::ZERO, false);
            }
            let jump_n = (0.7 * hz).round() as usize;
            let mut max_y = base_pos.y;
            for i in 0..jump_n {
                let p = step_one(Vec3::ZERO, i == 0);
                max_y = max_y.max(p.y);
            }
            let jump_height = max_y - base_pos.y;
            let walk_start_x = step_one(Vec3::ZERO, false).x;
            let walk_n = (0.5 * hz).round() as usize;
            let mut walk_end_x = walk_start_x;
            for _ in 0..walk_n {
                walk_end_x = step_one(Vec3::X, false).x;
            }
            (jump_height, walk_end_x - walk_start_x)
        };
        let (j60, w60) = run_at_hz(60.0);
        assert!(j60 > 6.5 && j60 < 10.5, "unexpected 60 Hz jump height: {j60:.3}");
        assert!(w60 > 6.0 && w60 < 9.0, "unexpected 60 Hz walk distance: {w60:.3}");
        for hz in [120.0_f32, 144.0, 240.0] {
            let (jh, wd) = run_at_hz(hz);
            assert!(
                (jh - j60).abs() < 0.05,
                "{hz} Hz jump height {jh:.4} diverged from 60 Hz {j60:.4}"
            );
            assert!(
                (wd - w60).abs() < 0.05,
                "{hz} Hz walk distance {wd:.4} diverged from 60 Hz {w60:.4}"
            );
        }
    }

    #[test]
    fn remote_owned_humanoid_is_kinematic_and_detects_swept_touches() {
        use rbx_dom_weak::types::{CFrame, Vector3};
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let kill_wall = doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("KillWall")
                .with_property("Anchored", Variant::Bool(true))
                .with_property("CanCollide", Variant::Bool(false))
                .with_property("CanTouch", Variant::Bool(true))
                .with_property("Size", Variant::Vector3(Vector3::new(1.0, 10.0, 10.0)))
                .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(10.0, 5.0, 0.0), CFrame::identity().orientation))),
        );
        let (model, root, parts) = insert_test_character(&mut doc, Vec3::new(0.0, 5.0, 0.0));
        let mut p = Physics::new(&mut doc);
        p.skip.insert(root);
        p.skip.insert(parts[1].0);
        p.refresh(vec![root, parts[1].0]);
        p.add_humanoid(&doc, model, root, &parts);
        p.set_humanoid_remote_owned(model, true);
        assert!(p.is_humanoid_remote_owned(model));

        let pose0 = Xform { pos: Vec3::new(0.0, 5.0, 0.0), rot: Mat3::IDENTITY };
        p.apply_remote_humanoid_pose(model, &pose0, Vec3::new(20.0, 0.0, 0.0), Vec3::new(0.0, 1.5, 0.0));
        for _ in 0..10 {
            p.step(&mut doc, 1.0 / 60.0);
        }
        let (xf_after, v_after, w_after) = p.humanoid_root_shown(model).unwrap();
        assert!((xf_after.pos - pose0.pos).length() < 1e-4, "remote-owned body must stay kinematic: {xf_after:?}");
        assert!((v_after - Vec3::new(20.0, 0.0, 0.0)).length() < 1e-4, "replicated linvel must be preserved: {v_after:?}");
        assert!((w_after - Vec3::new(0.0, 1.5, 0.0)).length() < 1e-4, "replicated angvel must be preserved: {w_after:?}");

        let pose1 = Xform { pos: Vec3::new(20.0, 5.0, 0.0), rot: Mat3::IDENTITY };
        p.apply_remote_humanoid_pose(model, &pose1, Vec3::new(120.0, 0.0, 0.0), Vec3::ZERO);
        let touches_end = p.humanoid_touching(model);
        assert!(!touches_end.iter().any(|&(_, b)| b == kill_wall), "endpoint alone skips thin wall");
        let touches_swept = p.humanoid_touching_at_positions(model, &[Vec3::new(10.0, 5.0, 0.0)]);
        assert!(
            touches_swept.iter().any(|&(_, b)| b == kill_wall),
            "swept sub_positions must detect thin KillWall: {touches_swept:?}"
        );
        assert!((p.humanoid_root_shown(model).unwrap().0.pos - pose1.pos).length() < 1e-4);
    }

    #[test]
    fn client_broadphase_handles_extreme_velocities_and_coordinates_without_overflow() {
        use rbx_dom_weak::types::{CFrame, Vector3};

        // Extreme fling velocity clamps lead margin instead of expanding thousands of cells.
        assert_eq!(ClientBroadphase::clamped_lead_margin(10_000.0), BROAD_MAX_LEAD_MARGIN);
        assert_eq!(ClientBroadphase::clamped_lead_margin(f32::INFINITY), 0.0);
        assert_eq!(ClientBroadphase::clamped_lead_margin(f32::NAN), 0.0);

        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let near_part = doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Near")
                .with_property("Size", Variant::Vector3(Vector3::new(4.0, 4.0, 4.0)))
                .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(0.0, 2.0, 0.0), CFrame::identity().orientation))),
        );
        // Huge coordinates that saturate i32 cells when divided by BROAD_CELL_SIZE.
        let huge_part = doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("HugeSpan")
                .with_property("Size", Variant::Vector3(Vector3::new(1e12, 1e12, 1e12)))
                .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(0.0, 0.0, 0.0), CFrame::identity().orientation))),
        );
        let far_part = doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("FarOut")
                .with_property("Size", Variant::Vector3(Vector3::new(4.0, 4.0, 4.0)))
                .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(1e15, 0.0, 0.0), CFrame::identity().orientation))),
        );

        let mut bp = ClientBroadphase::default();
        bp.sync(&doc);
        assert!(bp.oversized.contains(&huge_part), "extreme-span part must route to oversized without i32 overflow");
        assert!(bp.entries.contains_key(&near_part));
        assert!(bp.entries.contains_key(&far_part));

        // Enormous query spanning extreme negative-to-positive coordinates must
        // not overflow i32 or iterate billions of grid cells, and must fall back
        // to scanning entries directly.
        let mut hits = HashSet::default();
        bp.query_aabb(&doc, ws, Vec3::splat(-1e20), Vec3::splat(1e20), &mut hits);
        assert!(hits.contains(&near_part));
        assert!(hits.contains(&huge_part));
        assert!(hits.contains(&far_part));

        // Non-finite query bounds must return cleanly without panicking.
        let mut nan_hits = HashSet::default();
        bp.query_aabb(&doc, ws, Vec3::NAN, Vec3::splat(10.0), &mut nan_hits);
        assert!(nan_hits.is_empty());
    }
}
