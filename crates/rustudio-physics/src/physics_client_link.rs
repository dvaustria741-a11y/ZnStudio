//! RUSTUDIO_SOLVER=studio: the player's character and the client's own loose parts
//! (round HANG, Studio observations).
//!
//! A LocalScript that clones a part, destroys the original and unanchors the clone
//! makes a part only the client has (client-side object scripts: a rope
//! platforms, the spawn lanterns). Studio's client simulates it in the same world
//! as its character: the character stands on it, pushes it and is pushed back, and
//! the original it destroyed is gone from that world.
//!
//! rustudio steps the character in the server's world and those parts in the
//! client's (`client::ClientSim`). Before, the two never met: the character stood on
//! the server's original (still there, anchored), the clone hung beside it untouched
//! (a board on a rope shorter than its gap rose 1.01 stud and the character's feet
//! were inside it; a lantern walked into did not move).
//!
//! Here, once a frame:
//! * every client body near the character gets a stand-in in the server's world: a
//!   dynamic body with its shapes and its mass, at its pose and velocity, without
//!   gravity, touching nothing but the player's character (`Link::filter`);
//! * the world steps: the character stands on the stand-in (floor rays, the floor
//!   reaction), walks into it and is held up by it, as by the part itself;
//! * what the frame did to the stand-in's velocity (the character's floor reaction
//!   and contacts; it has no other force) goes to the client body before the
//!   client's world steps (`ClientSim::kick`), which adds its ropes and gravity;
//! * the character's own parts stay out of the client's world (they would push the
//!   body a second time);
//! * a replicated part the client took out of its Workspace (destroyed, unparented)
//!   no longer holds up or stops the player's character (`hidden`): floor rays and
//!   contacts skip it. The server's own bodies still meet it.
//!
//! * the client's own anchored parts near the character (an island a LocalScript
//!   cloned into Workspace: a game's island loader puts an island there on the
//!   client only) get a fixed copy here that only the player's character meets
//!   (`link_client_statics`): its floor, walls and touches. Studio's client owns
//!   its character and simulates it in the client's world, where those parts are;
//!   the server never has them, so its bodies and NPCs pass through the copies and
//!   their queries skip them (`hides_from`).
//!
//! The rapier path keeps its old behaviour (none of this runs there).
use super::*;
use rapier3d::geometry::BoundingVolume;

/// Studs around the character within which a client body gets a stand-in, plus this
/// many seconds of the two speeds.
const NEAR_MARGIN: f32 = 4.0;

fn debug() -> bool {
    static D: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *D.get_or_init(|| std::env::var_os("RUSTUDIO_LINK_DEBUG").is_some())
}

/// RUSTUDIO_NO_CLIENT_LINK=1 or the rustudio option: off (A/B and perf
/// checks; the studio path as before).
pub fn off() -> bool {
    !rustudio_core::rustudio_settings::client_link()
}
const NEAR_LEAD_S: f32 = 0.25;
/// Studs around the character within which a client part's static copy is kept,
/// plus this many seconds of its speed; rescanned every `STATIC_EVERY` frames and
/// kept `STATIC_KEEP` frames after leaving (a fall or a run outpaces neither).
pub const STATIC_MARGIN: f32 = 24.0;
pub const STATIC_LEAD_S: f32 = 0.5;
const STATIC_EVERY: u64 = 6;
const STATIC_KEEP: u64 = 30;

/// The fixed copy of one of the client's own anchored parts.
struct StaticCopy {
    /// Its collider in the client's world (a rebuild there makes a new one).
    client: rp::ColliderHandle,
    mirror: rp::ColliderHandle,
    seen: u64,
}

struct Proxy {
    body: rp::RigidBodyHandle,
    colliders: Vec<rp::ColliderHandle>,
    parts: Vec<Ref>,
    /// The velocities it was given at the frame's start.
    v0: Vec3,
    w0: Vec3,
    /// What the client's world did to the body in its last step (gravity, ropes,
    /// movers) as a force and torque, put on the stand-in every tick so the character
    /// meets a body held as the real one is; and the velocity change they made this
    /// frame (kept out of the kick).
    force: Vec3,
    torque: Vec3,
    pred_v: Vec3,
    pred_w: Vec3,
}

/// Serializable collider shape for syncing client-local stand-in colliders
/// across `LocalTransport` / QUIC to the host's Studio solver (`ClientLinkSync`).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum LinkShape {
    Cuboid([f32; 3]),
    Ball(f32),
    Cylinder(f32, f32),
    Convex(Vec<[f32; 3]>),
    TriMesh(Vec<[f32; 3]>, Vec<[u32; 3]>),
    Compound(Vec<(Xform, LinkShape)>),
}

impl LinkShape {
    fn from_shape(shape: &dyn rp::Shape) -> Option<Self> {
        use rapier3d::geometry::TypedShape;
        match shape.as_typed_shape() {
            TypedShape::Cuboid(c) => Some(Self::Cuboid([c.half_extents.x, c.half_extents.y, c.half_extents.z])),
            TypedShape::Ball(b) => Some(Self::Ball(b.radius)),
            TypedShape::Cylinder(c) => Some(Self::Cylinder(c.half_height, c.radius)),
            TypedShape::ConvexPolyhedron(cp) => {
                let pts = cp.points();
                if pts.is_empty() || pts.len() > 2048 {
                    let aabb = shape.compute_local_aabb();
                    let h = aabb.half_extents();
                    return Some(Self::Cuboid([h.x.max(1e-4), h.y.max(1e-4), h.z.max(1e-4)]));
                }
                Some(Self::Convex(pts.iter().map(|p| [p.x, p.y, p.z]).collect()))
            }
            TypedShape::TriMesh(tm) => {
                let vs = tm.vertices();
                let is = tm.indices();
                if vs.is_empty() || is.is_empty() || vs.len() > 4096 || is.len() > 4096 {
                    let aabb = shape.compute_local_aabb();
                    let h = aabb.half_extents();
                    return Some(Self::Cuboid([h.x.max(1e-4), h.y.max(1e-4), h.z.max(1e-4)]));
                }
                Some(Self::TriMesh(
                    vs.iter().map(|v| [v.x, v.y, v.z]).collect(),
                    is.to_vec(),
                ))
            }
            TypedShape::Triangle(t) => Some(Self::Convex(vec![
                [t.a.x, t.a.y, t.a.z],
                [t.b.x, t.b.y, t.b.z],
                [t.c.x, t.c.y, t.c.z],
            ])),
            TypedShape::Compound(comp) => {
                let mut out = Vec::with_capacity(comp.shapes().len().min(64));
                for (iso, sub) in comp.shapes().iter().take(64) {
                    if let Some(s) = Self::from_shape(sub.as_ref()) {
                        out.push((xform(iso), s));
                    }
                }
                (!out.is_empty()).then_some(Self::Compound(out))
            }
            _ => {
                let aabb = shape.compute_local_aabb();
                let h = aabb.half_extents();
                if h.x.is_finite() && h.y.is_finite() && h.z.is_finite() {
                    Some(Self::Cuboid([h.x.max(1e-4), h.y.max(1e-4), h.z.max(1e-4)]))
                } else {
                    None
                }
            }
        }
    }

    fn to_shared(&self) -> Option<rp::SharedShape> {
        match self {
            Self::Cuboid([x, y, z])
                if x.is_finite() && y.is_finite() && z.is_finite() && *x > 0.0 && *y > 0.0 && *z > 0.0 =>
            {
                Some(rp::SharedShape::cuboid(*x, *y, *z))
            }
            Self::Ball(r) if r.is_finite() && *r > 0.0 => Some(rp::SharedShape::ball(*r)),
            Self::Cylinder(hh, r) if hh.is_finite() && r.is_finite() && *hh > 0.0 && *r > 0.0 => {
                Some(rp::SharedShape::cylinder(*hh, *r))
            }
            Self::Convex(pts) if pts.len() >= 3 && pts.len() <= 2048 => {
                let mut v = Vec::with_capacity(pts.len());
                for &[x, y, z] in pts {
                    if !(x.is_finite() && y.is_finite() && z.is_finite()) {
                        return None;
                    }
                    v.push(rp::Vector::new(x, y, z));
                }
                rp::SharedShape::convex_hull(&v)
            }
            Self::TriMesh(vs, is) if !vs.is_empty() && !is.is_empty() && vs.len() <= 4096 && is.len() <= 4096 => {
                let mut verts = Vec::with_capacity(vs.len());
                for &[x, y, z] in vs {
                    if !(x.is_finite() && y.is_finite() && z.is_finite()) {
                        return None;
                    }
                    verts.push(rp::Vector::new(x, y, z));
                }
                let n = verts.len() as u32;
                if is.iter().any(|tri| tri[0] >= n || tri[1] >= n || tri[2] >= n) {
                    return None;
                }
                rp::SharedShape::trimesh(verts, is.clone()).ok()
            }
            Self::Compound(subs) if !subs.is_empty() && subs.len() <= 64 => {
                let mut out = Vec::with_capacity(subs.len());
                for (xf, sub) in subs {
                    if !(xf.pos.is_finite() && xf.rot.is_finite()) {
                        return None;
                    }
                    out.push((pose(&xf.orthonormalized()), sub.to_shared()?));
                }
                Some(rp::SharedShape::compound(out))
            }
            _ => None,
        }
    }
}

fn rule_to_u8(r: rp::CoefficientCombineRule) -> u8 {
    match r {
        rp::CoefficientCombineRule::Average => 0,
        rp::CoefficientCombineRule::Min => 1,
        rp::CoefficientCombineRule::Multiply => 2,
        rp::CoefficientCombineRule::Max => 3,
        rp::CoefficientCombineRule::ClampedSum => 4,
        rp::CoefficientCombineRule::GeometricMean => 5,
    }
}

fn u8_to_rule(v: u8) -> rp::CoefficientCombineRule {
    match v {
        1 => rp::CoefficientCombineRule::Min,
        2 => rp::CoefficientCombineRule::Multiply,
        3 => rp::CoefficientCombineRule::Max,
        4 => rp::CoefficientCombineRule::ClampedSum,
        5 => rp::CoefficientCombineRule::GeometricMean,
        _ => rp::CoefficientCombineRule::Average,
    }
}

fn default_plastic_material() -> u32 {
    256
}

/// One client-local collider (anchored static or member of a dynamic body).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RemoteLinkCollider {
    pub part: Ref,
    pub pose: Xform,
    pub shape: LinkShape,
    pub friction: f32,
    pub restitution: f32,
    pub friction_rule: u8,
    pub restitution_rule: u8,
    pub collision_groups: (u32, u32),
    pub user_data: [u64; 2],
    pub sensor: bool,
    /// `Enum.Material` value on the client (for owning-client `Humanoid.FloorMaterial`).
    #[serde(default = "default_plastic_material")]
    pub material: u32,
}

/// One client-local dynamic body near the character.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RemoteLinkProxy {
    pub id: u64,
    pub pose: Xform,
    pub linvel: [f32; 3],
    pub angvel: [f32; 3],
    pub inv_mass: f32,
    pub local_com: [f32; 3],
    pub inv_inertia: [f32; 3],
    pub inertia_frame: [f32; 4],
    pub colliders: Vec<RemoteLinkCollider>,
}

/// Complete diff-gated snapshot of a guest's client-local colliders and
/// hidden/non-collidable/locally-moved replicated parts for the host's Studio solver.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ClientLinkSync {
    pub hidden: Vec<Ref>,
    pub statics: Vec<RemoteLinkCollider>,
    pub proxies: Vec<RemoteLinkProxy>,
    /// Replicated parts whose `Material` was overridden locally on the guest
    /// (`(wire_ref, Enum.Material value)`), for owning-client `FloorMaterial`.
    #[serde(default)]
    pub materials: Vec<(Ref, u32)>,
    /// Replicated anchored parts near the character whose `CFrame` or `Size`
    /// was overridden locally on the guest (`(wire_ref, xform, size)`),
    /// mirroring `Physics::follow_client_input` (`client_over`) for parallel
    /// and networked Play.
    #[serde(default)]
    pub moved: Vec<(Ref, Xform, [f32; 3])>,
}

struct RemoteStaticCopy {
    mirror: rp::ColliderHandle,
    spec: RemoteLinkCollider,
}

struct RemoteProxy {
    body: rp::RigidBodyHandle,
    colliders: Vec<rp::ColliderHandle>,
    parts: Vec<Ref>,
    shape_sig: Vec<(Ref, LinkShape, bool)>,
}

#[derive(Default)]
pub struct Link {
    /// Client body (its handle in the client's world) → its stand-in here.
    proxies: HashMap<rp::RigidBodyHandle, Proxy>,
    /// Client part → stand-in body (`Physics::body_of`).
    part_body: HashMap<Ref, rp::RigidBodyHandle>,
    pub(super) proxy_colliders: HashSet<rp::ColliderHandle>,
    /// Client part → (friction, friction weight) of its shape (the floor's friction).
    friction: HashMap<Ref, (f32, f32)>,
    /// Server parts the client took out of its Workspace → the client instance taken out
    /// (the part's own copy, or an ancestor's).
    hidden: HashMap<Ref, Ref>,
    /// Server parts hidden or made `CanCollide = false` by a remote/local guest (`ClientLinkSync`).
    remote_hidden: rustc_hash::FxHashSet<Ref>,
    /// Remote/local guest's client-local anchored parts near its character.
    remote_statics: HashMap<Ref, RemoteStaticCopy>,
    /// Remote/local guest's client-local dynamic stand-ins near its character.
    remote_proxies: HashMap<u64, RemoteProxy>,
    /// Client-only remote collider `Ref` → its `Enum.Material` value.
    remote_collider_materials: HashMap<Ref, u32>,
    /// Replicated server `Ref` → guest-local `Enum.Material` override.
    remote_part_materials: HashMap<Ref, u32>,
    /// Replicated server `Ref`s whose `Physics::client_over` entry is owned by
    /// `apply_remote_client_link` (restored when removed or cleared).
    remote_moved: rustc_hash::FxHashSet<Ref>,
    /// Replicated server `Ref`s currently overridden in `Physics::client_over`
    /// (`follow_client_input` or `apply_remote_client_link`): non-player server
    /// bodies must neither collide nor intersect with their client-only pose.
    pub(super) followed: rustc_hash::FxHashSet<Ref>,
    // Only the local character skips server colliders absent on its client.
    unstreamed: rustc_hash::FxHashSet<Ref>,
    streaming_revision: Option<u64>,
    /// Server parts that collide on the server but that the client made
    /// CanCollide=false (a LocalScript opening a door for its own player):
    /// the client simulates its character against its own copy, so the
    /// player's character passes through them; everything else still meets them.
    pub(super) nocollide: HashSet<Ref>,
    /// The player's character body (the only thing a stand-in touches).
    pub(super) player: Option<rp::RigidBodyHandle>,
    /// Its HumanoidRootPart (a query by the character has it in `own`).
    player_root: Option<Ref>,
    /// Client part → the fixed copy of it here (`link_client_statics`).
    statics: HashMap<Ref, StaticCopy>,
    frames: u64,
    /// The character's box centre at the last scan for copies.
    statics_at: Option<Vec3>,
}

impl Link {
    /// The stand-in bodies.
    pub(super) fn proxy_bodies(&self) -> impl Iterator<Item = rp::RigidBodyHandle> + '_ {
        self.proxies
            .values()
            .map(|p| p.body)
            .chain(self.remote_proxies.values().map(|p| p.body))
    }

    /// A new world (`Physics::reconcile`): the stand-ins and fixed copies were
    /// the old world's bodies and colliders, whose handles the new one hands
    /// out again (dropping a stale stand-in would remove a new body). What the
    /// client did to replicated parts (`hidden`, `nocollide`, `remote_hidden`) stays.
    pub(super) fn new_world(&mut self) {
        self.proxies.clear();
        self.remote_proxies.clear();
        self.remote_statics.clear();
        self.remote_collider_materials.clear();
        self.remote_moved.clear();
        self.followed.clear();
        self.part_body.clear();
        self.proxy_colliders.clear();
        self.friction.clear();
        self.player = None;
        self.player_root = None;
        self.statics.clear();
        self.statics_at = None;
    }

    pub fn is_empty(&self) -> bool {
        self.proxies.is_empty()
            && self.statics.is_empty()
            && self.remote_statics.is_empty()
            && self.remote_proxies.is_empty()
            && self.followed.is_empty()
            && self.all_server_parts_visible()
    }

    fn all_server_parts_visible(&self) -> bool {
        self.hidden.is_empty()
            && self.nocollide.is_empty()
            && self.unstreamed.is_empty()
            && self.remote_hidden.is_empty()
    }

    fn hides_part(&self, r: &Ref) -> bool {
        self.hidden.contains_key(r)
            || self.nocollide.contains(r)
            || self.unstreamed.contains(r)
            || self.remote_hidden.contains(r)
    }

    pub(super) fn body_of(&self, r: Ref) -> Option<rp::RigidBodyHandle> {
        if self.part_body.is_empty() {
            return None;
        }
        self.part_body.get(&r).copied()
    }

    pub(super) fn static_mirror(&self, r: &Ref) -> Option<rp::ColliderHandle> {
        self.statics
            .get(r)
            .map(|sc| sc.mirror)
            .or_else(|| self.remote_statics.get(r).map(|sc| sc.mirror))
    }

    pub(super) fn friction_of(&self, r: Ref) -> Option<(f32, f32)> {
        self.friction.get(&r).copied()
    }

    pub(super) fn remote_material_of(&self, r: Ref) -> Option<u32> {
        self.remote_part_materials
            .get(&r)
            .copied()
            .or_else(|| self.remote_collider_materials.get(&r).copied())
    }

    pub(super) fn is_proxy_part(&self, r: Ref) -> bool {
        self.statics.contains_key(&r)
            || self.part_body.contains_key(&r)
            || self.remote_statics.contains_key(&r)
    }

    /// Whether a query by a character (its parts `own`) should skip this collider:
    /// the player's character skips what its client took out of Workspace, every
    /// other one (NPCs, the server's) skips what only the client has.
    pub(super) fn hides_from<S: std::hash::BuildHasher>(&self, h: rp::ColliderHandle, by_collider: &rustc_hash::FxHashMap<rp::ColliderHandle, Ref>, own: &std::collections::HashSet<Ref, S>) -> bool {
        if self.is_empty() {
            return false;
        }
        let player = self.player_root.is_some_and(|r| own.contains(&r));
        if player {
            by_collider.get(&h).is_some_and(|r| self.hides_part(r))
        } else {
            self.proxy_colliders.contains(&h)
        }
    }

    /// The pair rule (`OwnerHooks`): Some(answer) for the pairs this decides.
    pub(super) fn filter(&self, c: &rp::PairFilterContext, by_collider: &rustc_hash::FxHashMap<rp::ColliderHandle, Ref>) -> Option<Option<rp::SolverFlags>> {
        if self.is_empty() {
            return None;
        }
        let me = |b: Option<rp::RigidBodyHandle>| b.is_some() && b == self.player;
        let (p1, p2) = (self.proxy_colliders.contains(&c.collider1), self.proxy_colliders.contains(&c.collider2));
        if p1 || p2 {
            let ok = !(p1 && p2) && if p1 { me(c.rigid_body2) } else { me(c.rigid_body1) };
            return Some(ok.then_some(rp::SolverFlags::COMPUTE_RIGID_IMPULSES));
        }
        if !self.followed.is_empty() {
            let f1 = by_collider.get(&c.collider1).is_some_and(|r| self.followed.contains(r));
            let f2 = by_collider.get(&c.collider2).is_some_and(|r| self.followed.contains(r));
            if f1 || f2 {
                let ok = !(f1 && f2) && if f1 { me(c.rigid_body2) } else { me(c.rigid_body1) };
                return Some(ok.then_some(rp::SolverFlags::COMPUTE_RIGID_IMPULSES));
            }
        }
        if !self.all_server_parts_visible() && (me(c.rigid_body1) || me(c.rigid_body2)) {
            let other = if me(c.rigid_body1) { c.collider2 } else { c.collider1 };
            if by_collider.get(&other).is_some_and(|r| self.hides_part(r)) {
                return Some(None);
            }
        }
        None
    }

    /// Intersection pair rule (`OwnerHooks::filter_intersection_pair`):
    /// client-only proxy colliders only intersect the owning player's character
    /// (never non-player server parts or each other), and hidden server parts
    /// never intersect the owning player's character.
    pub(super) fn filter_intersection(
        &self,
        c: &rp::PairFilterContext,
        by_collider: &rustc_hash::FxHashMap<rp::ColliderHandle, Ref>,
    ) -> bool {
        if self.is_empty() {
            return true;
        }
        let me = |b: Option<rp::RigidBodyHandle>| b.is_some() && b == self.player;
        let (p1, p2) = (
            self.proxy_colliders.contains(&c.collider1),
            self.proxy_colliders.contains(&c.collider2),
        );
        if p1 || p2 {
            return !(p1 && p2) && if p1 { me(c.rigid_body2) } else { me(c.rigid_body1) };
        }
        if !self.followed.is_empty() {
            let f1 = by_collider.get(&c.collider1).is_some_and(|r| self.followed.contains(r));
            let f2 = by_collider.get(&c.collider2).is_some_and(|r| self.followed.contains(r));
            if f1 || f2 {
                return !(f1 && f2) && if f1 { me(c.rigid_body2) } else { me(c.rigid_body1) };
            }
        }
        if !self.all_server_parts_visible() && (me(c.rigid_body1) || me(c.rigid_body2)) {
            let other = if me(c.rigid_body1) { c.collider2 } else { c.collider1 };
            if by_collider.get(&other).is_some_and(|r| self.hides_part(r)) {
                return false;
            }
        }
        true
    }
}

impl Physics {
    pub fn streaming_visibility_revision(&self) -> Option<u64> {
        self.link.streaming_revision
    }

    /// Guest-synced `Enum.Material` for a client-only linked part or a
    /// replicated part whose `Material` was overridden locally on the guest.
    pub fn link_material_of(&self, part: Ref) -> Option<u32> {
        self.link.remote_material_of(part)
    }

    /// Whether `part` is a client-only linked static/dynamic stand-in collider
    /// (absent from the server's DataModel).
    pub fn is_client_proxy_part(&self, part: Ref) -> bool {
        self.link.is_proxy_part(part)
    }

    /// Whether the owning client currently hides or disables `CanCollide` on
    /// any replicated server part (so server floor rays may hit a different
    /// floor than the client's).
    pub fn has_client_hidden_parts(&self) -> bool {
        !self.link.all_server_parts_visible()
    }

    pub fn set_streaming_visibility(
        &mut self,
        revision: Option<u64>,
        missing: impl Iterator<Item = Ref>,
    ) {
        if self.link.streaming_revision == revision {
            return;
        }
        self.link.streaming_revision = revision;
        self.link.unstreamed.clear();
        if revision.is_some() {
            self.link.unstreamed.extend(missing);
        }
    }

    pub fn apply_streaming_visibility_deltas(
        &mut self,
        revision: u64,
        deltas: impl IntoIterator<Item = (Ref, bool)>,
    ) {
        self.link.streaming_revision = Some(revision);
        for (r, unstreamed) in deltas {
            if unstreamed {
                self.link.unstreamed.insert(r);
            } else {
                self.link.unstreamed.remove(&r);
            }
        }
    }

    /// A replicated part whose CanCollide the client changed: off on the client while
    /// the server's collides → the player's character passes through it (`nocollide`);
    /// the same on both sides again (the client turned it back on, or the server's
    /// value replicated over it) → it meets it again. (Studio path only.)
    pub(super) fn link_note_collide(&mut self, server: &Document, client: &Document, c: Ref, s: Ref) {
        let off = |d: &Document, r: Ref| matches!(d.prop(r, "CanCollide"), Some(Variant::Bool(false)));
        if self.parts.contains_key(&s) && off(client, c) && !off(server, s) {
            self.link.nocollide.insert(s);
        } else {
            self.link.nocollide.remove(&s);
        }
    }

    /// The replicated parts under `trees` (client refs whose parent changed, or every
    /// replicated part) that the client has out of its Workspace now: hidden from the
    /// player's character; back in, shown again. (Studio path only.)
    pub(super) fn link_note_trees(&mut self, server: &Document, client: &Document, c2s: &rustudio_core::RefMap, trees: &[Ref], all: bool) {
        let ws = client.workspace();
        let inside = |c: Ref| ws.is_some_and(|w| client.dom.get_by_ref(c).is_some() && client.is_ancestor(w, c));
        if all {
            // (The client's start-up flood: every replicated part once.)
            let mut hidden = HashMap::default();
            for (c, s) in c2s {
                if self.parts.contains_key(s) && !inside(*c) {
                    hidden.insert(*s, *c);
                }
            }
            self.link.hidden = hidden;
            return;
        }
        // Back in (or the server dropped it): shown again. (Few parts.)
        if !self.link.hidden.is_empty() {
            let parts = &self.parts;
            self.link.hidden.retain(|s, c| parts.contains_key(s) && !inside(*c));
        }
        // Taken out: everything under it. (Most tree marks are arrivals, which are in.)
        for c in trees {
            let Some(&s) = c2s.get(c) else { continue };
            if inside(*c) {
                continue;
            }
            for d in server.subtree(s) {
                if self.parts.contains_key(&d) {
                    self.link.hidden.insert(d, *c);
                }
            }
        }
    }

    /// Once a frame before the character's step (studio path): the stand-ins of the
    /// client's own bodies near the player's character, where and how fast those are.
    pub fn link_client_bodies(&mut self, cs: &mut client::ClientSim, c2s: &rustudio_core::RefMap, player_model: Option<Ref>) {
        if self.studio.is_none() || off() {
            return;
        }
        let player = player_model.and_then(|m| self.hums.by_model.get(&m)).map(|h| h.body);
        self.link.player = player;
        self.link.player_root = player_model.and_then(|m| self.hums.by_model.get(&m)).map(|h| h.root);
        let mut want: Vec<rp::RigidBodyHandle> = Vec::new();
        let region = player.and_then(|b| self.world.bodies.get(b)).and_then(|b| {
            let mut bb: Option<rp::Aabb> = None;
            for ch in b.colliders() {
                let Some(c) = self.world.colliders.get(*ch) else { continue };
                let x = c.compute_aabb();
                bb = Some(match bb {
                    Some(mut m) => {
                        m.merge(&x);
                        m
                    }
                    None => x,
                });
            }
            bb.map(|bb| (bb, gv(b.linvel()).length()))
        });
        if let (Some((pbb, pspeed)), Some(cp)) = (region, cs.physics()) {
            let mut asms: Vec<&Assembly> = cp.asms.values().collect();
            asms.sort_unstable_by_key(|a| a.body.into_raw_parts());
            for a in asms {
                let Some(b) = cp.world.bodies.get(a.body) else { continue };
                if !b.is_dynamic() || a.parts.iter().any(|r| cp.external.contains(r) || c2s.contains_key(r) || self.hums.of_part.contains_key(r)) {
                    continue;
                }
                let mut bb: Option<rp::Aabb> = None;
                for r in &a.parts {
                    let Some(c) = cp.parts.get(r).and_then(|pb| cp.world.colliders.get(pb.collider)) else { continue };
                    if c.is_sensor() {
                        continue;
                    }
                    let x = c.compute_aabb();
                    bb = Some(match bb {
                        Some(mut m) => {
                            m.merge(&x);
                            m
                        }
                        None => x,
                    });
                }
                let Some(bb) = bb else { continue };
                let lead = (pspeed + gv(b.linvel()).length()) * NEAR_LEAD_S;
                if !lead.is_finite() {
                    continue;
                }
                if pbb.loosened(NEAR_MARGIN + lead).intersects(&bb) {
                    want.push(a.body);
                }
            }
        }
        if debug() && self.steps % 240 == 0 {
            eprintln!("LINKSTATE step={} player={:?} proxies={} hidden={} want={} client_asms={}", self.steps, player, self.link.proxies.len(), self.link.hidden.len(), want.len(), cs.physics().map_or(0, |p| p.asms.len()));
        }
        // Stand-ins no longer wanted.
        let gone: Vec<rp::RigidBodyHandle> = self.link.proxies.keys().filter(|k| !want.contains(k)).copied().collect();
        for k in gone {
            self.drop_proxy(k);
        }
        if cs.physics().is_some() {
            self.link_client_statics(cs, c2s, region);
        } else if !self.link.statics.is_empty() {
            self.drop_statics(|_| true);
        }
        if let Some(cp) = cs.physics() {
            for cb in want {
                let Some(b) = cp.world.bodies.get(cb) else { continue };
                let (pose, v, w) = (*b.position(), gv(b.linvel()), gv(b.angvel()));
                if !self.link.proxies.contains_key(&cb) {
                    self.make_proxy(cp, cb);
                }
                let Some(p) = self.link.proxies.get_mut(&cb) else { continue };
                p.v0 = v;
                p.w0 = w;
                p.pred_v = Vec3::ZERO;
                p.pred_w = Vec3::ZERO;
                let body = p.body;
                let cols = p.colliders.clone();
                // (Solved on every tick, as the character it touches.)
                if let Some(sv) = self.studio.as_mut() {
                    sv.set_level_request(body, 3, 1);
                }
                if let Some(pb) = self.world.bodies.get_mut(body) {
                    pb.set_position(pose, true);
                    pb.set_linvel(rv(v), true);
                    pb.set_angvel(rv(w), true);
                }
                // (Queries before the next tick see the shapes where the body is.)
                for ch in cols {
                    if let Some(c) = self.world.colliders.get_mut(ch) {
                        let local = c.position_wrt_parent().copied().unwrap_or(rp::Pose::IDENTITY);
                        c.set_position(pose * local);
                    }
                }
            }
        }
        // The player's colliders go through the pair rule while there is something
        // for it to decide (rapier asks only for flagged colliders). This must run
        // even when `cs.physics()` is None (e.g. client hid or set CanCollide=false
        // on a replicated part, or StreamingEnabled streamed out a floor).
        if !self.link.is_empty() {
            if let Some(b) = player.and_then(|b| self.world.bodies.get(b)) {
                let list: Vec<rp::ColliderHandle> = b.colliders().to_vec();
                for ch in list {
                    if let Some(c) = self.world.colliders.get_mut(ch) {
                        if !c.active_hooks().contains(rp::ActiveHooks::FILTER_CONTACT_PAIRS) {
                            c.set_active_hooks(c.active_hooks() | rp::ActiveHooks::FILTER_CONTACT_PAIRS);
                        }
                    }
                }
            }
        }
    }

    /// The client's own anchored parts near the player's character, as fixed
    /// copies only it meets (see the module notes). `region`: the character's box
    /// and speed (None: no character, every copy goes).
    fn link_client_statics(&mut self, cs: &mut client::ClientSim, c2s: &rustudio_core::RefMap, region: Option<(rp::Aabb, f32)>) {
        self.link.frames += 1;
        let frame = self.link.frames;
        let Some((pbb, pspeed)) = region else {
            if !self.link.statics.is_empty() {
                self.drop_statics(|_| true);
            }
            return;
        };
        if !pspeed.is_finite() {
            return;
        }
        // (Rescanned at once after a jump of half the margin: a teleport into an island
        // the client cloned, a test place's graveyard island, otherwise dropped the character through
        // its ground for the frames until the next scan; with the realm's scripts
        // loading, 6 frames were ~0.3 s, a 40-stud fall.)
        let centre = gv(pbb.center().into());
        let jumped = self.link.statics_at.is_none_or(|c| (c - centre).length() > STATIC_MARGIN * 0.5);
        let do_scan = frame % STATIC_EVERY == 1 || self.link.statics.is_empty() || jumped;
        if do_scan {
            cs.ensure_broadphase();
        }
        let Some(cp) = cs.physics() else {
            return;
        };
        // The client's own part, anchored, in its Workspace (cp builds only those).
        let own_static = |r: &Ref, pb: &PartBody, hum_parts: &HashMap<Ref, Ref>| pb.asm.is_none() && !cp.external.contains(r) && !c2s.contains_key(r) && !hum_parts.contains_key(r);
        if do_scan {
            let _s = rustudio_core::bench::scope("pl_static_scan");
            self.link.statics_at = Some(centre);
            let area = pbb.loosened(STATIC_MARGIN + pspeed * STATIC_LEAD_S);
            // (The client world's broad phase: a walk over every part was ~5 ms a
            // scan with a test place's graveyard island, 20k parts, on the client.)
            let mut found: Vec<(Ref, rp::ColliderHandle)> = Vec::new();
            for (ch, _) in cp.world.query_pipeline().intersect_aabb_conservative(area) {
                let Some(r) = cp.by_collider.get(&ch) else { continue };
                let Some(pb) = cp.parts.get(r) else { continue };
                if pb.collider == ch && own_static(r, pb, &self.hums.of_part) {
                    found.push((*r, ch));
                }
            }
            found.sort_unstable_by_key(|(r, _)| rbx_dom_weak::ref_order(*r));
            for (r, ch) in found {
                match self.link.statics.get_mut(&r) {
                    Some(sc) if sc.client == ch => sc.seen = frame,
                    _ => self.make_static(cp, r, ch, frame),
                }
            }
            self.drop_statics(|sc| frame - sc.seen > STATIC_KEEP);
        }
        // Copies whose part went (or changed in the client's world): gone or rebuilt;
        // the rest where the part is now (a tweened anchored part).
        let _t = rustudio_core::bench::scope("pl_static_track");
        rustudio_core::bench::add("pl_statics", 0.0, self.link.statics.len() as u64);
        let mut stale: Vec<Ref> = Vec::new();
        for (r, sc) in &self.link.statics {
            match cp.parts.get(r) {
                Some(pb) if pb.collider == sc.client && own_static(r, pb, &self.hums.of_part) => {
                    let (Some(c), Some(m)) = (cp.world.colliders.get(pb.collider), self.world.colliders.get(sc.mirror)) else {
                        stale.push(*r);
                        continue;
                    };
                    if c.position() != m.position() {
                        let at = *c.position();
                        if let Some(m) = self.world.colliders.get_mut(sc.mirror) {
                            m.set_position(at);
                        }
                    }
                }
                _ => stale.push(*r),
            }
        }
        if !stale.is_empty() {
            let set: HashSet<Ref> = stale.iter().copied().collect();
            self.drop_statics_of(&set);
            for r in stale {
                if let Some(pb) = cp.parts.get(&r).filter(|pb| own_static(&r, pb, &self.hums.of_part)) {
                    self.make_static(cp, r, pb.collider, frame);
                }
            }
        }
    }

    fn make_static(&mut self, cp: &Physics, r: Ref, ch: rp::ColliderHandle, frame: u64) {
        if let Some(old) = self.link.statics.remove(&r) {
            self.remove_static_copy(&old);
        }
        let Some(c) = cp.world.colliders.get(ch) else { return };
        let sensor = c.is_sensor();
        let mut copy = rp::ColliderBuilder::new(c.shared_shape().clone())
            .position(*c.position())
            .friction(c.friction())
            .restitution(c.restitution())
            .friction_combine_rule(c.friction_combine_rule())
            .restitution_combine_rule(c.restitution_combine_rule())
            .collision_groups(c.collision_groups())
            .user_data(c.user_data)
            .sensor(sensor);
        // (A CanCollide=false part only reports touches to its owning player's
        // character; FILTER_INTERSECTION_PAIR prevents non-player server parts
        // with Touched listeners from intersecting client-only sensor proxies.)
        let hooks = if sensor {
            rp::ActiveHooks::FILTER_INTERSECTION_PAIR
        } else {
            rp::ActiveHooks::FILTER_CONTACT_PAIRS | rp::ActiveHooks::FILTER_INTERSECTION_PAIR
        };
        copy = copy.active_hooks(hooks);
        let gc = self.world.insert_collider(copy, None);
        if let Some(sv) = self.studio.as_mut() {
            sv.note_collider(gc, r, c.shape());
        }
        self.register_collider(gc, r);
        self.link.proxy_colliders.insert(gc);
        self.link.friction.insert(r, (c.friction(), hum_body::weights_of(c).0));
        self.link.statics.insert(r, StaticCopy { client: ch, mirror: gc, seen: frame });
    }

    fn remove_static_copy(&mut self, sc: &StaticCopy) {
        self.by_collider.remove(&sc.mirror);
        self.link.proxy_colliders.remove(&sc.mirror);
        self.world.remove_collider(sc.mirror);
    }

    fn drop_statics(&mut self, f: impl Fn(&StaticCopy) -> bool) {
        let gone: HashSet<Ref> = self.link.statics.iter().filter(|(_, sc)| f(sc)).map(|(r, _)| *r).collect();
        self.drop_statics_of(&gone);
    }

    fn drop_statics_of(&mut self, gone: &HashSet<Ref>) {
        for r in gone {
            if let Some(sc) = self.link.statics.remove(r) {
                self.remove_static_copy(&sc);
                self.link.friction.remove(r);
            }
        }
    }

    fn make_proxy(&mut self, cp: &Physics, cb: rp::RigidBodyHandle) {
        let Some(b) = cp.world.bodies.get(cb) else { return };
        let Some(a) = cp.asms.values().find(|a| a.body == cb) else { return };
        let mprops = b.mass_properties().local_mprops;
        let rb = rp::RigidBodyBuilder::dynamic()
            .pose(*b.position())
            .gravity_scale(0.0)
            .can_sleep(false)
            .additional_mass_properties(mprops);
        let body = self.world.insert_body(rb.build());
        let mut colliders = Vec::new();
        let mut parts = Vec::new();
        for r in &a.parts {
            let Some(c) = cp.parts.get(r).and_then(|pb| cp.world.colliders.get(pb.collider)) else { continue };
            parts.push(*r);
            if c.is_sensor() {
                continue;
            }
            let copy = rp::ColliderBuilder::new(c.shared_shape().clone())
                .position(c.position_wrt_parent().copied().unwrap_or(rp::Pose::IDENTITY))
                .friction(c.friction())
                .restitution(c.restitution())
                .friction_combine_rule(c.friction_combine_rule())
                .restitution_combine_rule(c.restitution_combine_rule())
                .collision_groups(c.collision_groups())
                .user_data(c.user_data)
                .density(0.0)
                .active_hooks(rp::ActiveHooks::FILTER_CONTACT_PAIRS | rp::ActiveHooks::FILTER_INTERSECTION_PAIR);
            let gc = self.world.insert_collider(copy, Some(body));
            if let Some(sv) = self.studio.as_mut() {
                sv.note_collider(gc, *r, c.shape());
            }
            self.register_collider(gc, *r);
            self.link.proxy_colliders.insert(gc);
            colliders.push(gc);
        }
        // The client world's records of the body (its mass record, its box).
        if let (Some(sv), Some(csv)) = (self.studio.as_mut(), cp.studio.as_ref()) {
            let (m, bx, len) = csv.body_notes(cb);
            sv.note_mass(body, m);
            if let Some((lo, hi)) = bx {
                sv.note_box(body, lo, hi);
            }
            if let Some(l) = len {
                sv.note_char_len(body, l);
            }
        }
        for r in &parts {
            self.link.part_body.insert(*r, body);
            if let Some(c) = cp.parts.get(r).and_then(|pb| cp.world.colliders.get(pb.collider)) {
                self.link.friction.insert(*r, (c.friction(), hum_body::weights_of(c).0));
            }
        }
        self.dyn_version += 1;
        self.link.proxies.insert(cb, Proxy { body, colliders, parts, v0: Vec3::ZERO, w0: Vec3::ZERO, force: Vec3::ZERO, torque: Vec3::ZERO, pred_v: Vec3::ZERO, pred_w: Vec3::ZERO });
    }

    fn drop_proxy(&mut self, cb: rp::RigidBodyHandle) {
        let Some(p) = self.link.proxies.remove(&cb) else { return };
        for c in &p.colliders {
            self.by_collider.remove(c);
            self.link.proxy_colliders.remove(c);
        }
        for r in &p.parts {
            self.link.part_body.remove(r);
            self.link.friction.remove(r);
            self.link.remote_collider_materials.remove(r);
        }
        if let Some(sv) = self.studio.as_mut() {
            sv.note_mass(p.body, None);
        }
        self.world.remove_body(p.body);
        self.dyn_version += 1;
    }

    /// After the frame's world steps: what they did to each stand-in's velocities
    /// (client body, Δv, Δω), for `ClientSim::kick`.
    pub fn link_kicks(&self) -> Vec<(rp::RigidBodyHandle, Vec3, Vec3)> {
        let mut out = Vec::new();
        for (cb, p) in &self.link.proxies {
            let Some(b) = self.world.bodies.get(p.body) else { continue };
            let dv = gv(b.linvel()) - p.v0 - p.pred_v;
            let dw = gv(b.angvel()) - p.w0 - p.pred_w;
            if debug() {
                let lvl = self.studio.as_ref().map(|sv| sv.next_solve(p.body));
                eprintln!("LINKKICK step={} lvl={lvl:?} v0={:?} dv={dv:?} dw={dw:?} pos={:?}", self.steps, p.v0, b.translation());
            }
            if dv.length_squared() > 1e-12 || dw.length_squared() > 1e-12 {
                out.push((*cb, dv, dw));
            }
        }
        out.sort_unstable_by_key(|(b, _, _)| b.into_raw_parts());
        out
    }

    /// Before each world tick (after the movers cleared last tick's forces): the
    /// client world's own push on each stand-in.
    pub(super) fn link_forces(&mut self, h: f32) {
        if self.link.proxies.is_empty() {
            return;
        }
        let studio = self.studio.as_deref();
        for p in self.link.proxies.values_mut() {
            if p.force == Vec3::ZERO && p.torque == Vec3::ZERO {
                continue;
            }
            let Some(b) = self.world.bodies.get_mut(p.body) else { continue };
            b.add_force(rv(p.force), true);
            b.add_torque(rv(p.torque), true);
            let (m, inv, _) = solver_mass(studio, p.body, b);
            if m > 0.0 {
                p.pred_v += p.force / m * h;
            }
            p.pred_w += inv * p.torque * h;
            self.pushed.insert(p.body);
        }
    }

    /// After the client's world stepped `dt`: what its step did to each linked body
    /// (`ClientSim::link_motion`), as the force and torque for the next frame.
    pub fn link_note_motion(&mut self, motion: &[(rp::RigidBodyHandle, Vec3, Vec3)], dt: f32) {
        if dt <= 0.0 {
            return;
        }
        let studio = self.studio.as_deref();
        for (cb, dv, dw) in motion {
            let Some(p) = self.link.proxies.get_mut(cb) else { continue };
            let Some(b) = self.world.bodies.get(p.body) else { continue };
            let (m, _, _) = solver_mass(studio, p.body, b);
            p.force = *dv * m / dt;
            // Only the linear part goes over: the solver turns a torque into spin through
            // its geometric-stiffness inertia and angular damping (step.rs
            // `free_velocity`), which no prediction here matches, and the miss came back
            // as next frame's kick: a thin light part (small nails, 0.85×0.05×0.05,
            // 0.02 mass) spun up without bound beside the character (10¹⁸ rad/s, flung
            // 10⁵ studs). The stand-in takes the body's spin anew every frame; between, it
            // keeps it. (Linear motion has neither term: its prediction is exact.)
            let _ = dw;
            p.torque = Vec3::ZERO;
        }
    }

    /// Whether this world has stand-ins of client bodies.
    pub fn link_active(&self) -> bool {
        !self.link.proxies.is_empty()
    }

    /// The client bodies with stand-ins.
    pub fn link_bodies(&self) -> Vec<rp::RigidBodyHandle> {
        let mut v: Vec<_> = self.link.proxies.keys().copied().collect();
        v.sort_unstable_by_key(|b| b.into_raw_parts());
        v
    }

    /// Applies a guest's serialized `ClientLinkSync` (hidden/non-collidable/
    /// locally-moved replicated parts + client-local anchored and dynamic
    /// stand-ins) on the Studio solver path.
    pub fn apply_remote_client_link(
        &mut self,
        server: &Document,
        c2s: &rustudio_core::RefMap,
        sync: &ClientLinkSync,
    ) {
        if self.studio.is_none() || off() {
            return;
        }
        self.link.remote_hidden.clear();
        for wr in &sync.hidden {
            if let Some(&sr) = c2s.get(wr) {
                if self.parts.contains_key(&sr) {
                    self.link.remote_hidden.insert(sr);
                }
            }
        }
        self.link.remote_part_materials.clear();
        for &(wr, mat) in &sync.materials {
            if let Some(&sr) = c2s.get(&wr) {
                self.link.remote_part_materials.insert(sr, mat);
            }
        }
        // Reconcile guest-overridden replicated anchored parts (`client_over`).
        let cframe_key = ustr("CFrame");
        let size_key = ustr("Size");
        let near = |a: Vec3, b: Vec3| (a - b).abs().max_element() < 1e-3;
        let mut keep_moved: HashSet<Ref> = HashSet::default();
        let mut resized: HashSet<Ref> = HashSet::default();
        for &(wr, cx, csize_arr) in sync.moved.iter().take(512) {
            let csize = Vec3::from_array(csize_arr);
            if !(cx.pos.is_finite()
                && cx.rot.is_finite()
                && csize.is_finite()
                && csize.min_element() > 0.0)
            {
                continue;
            }
            let Some(&sr) = c2s.get(&wr) else { continue };
            let Some(part) = self.parts.get(&sr) else { continue };
            if part.asm.is_some() {
                continue;
            }
            let cx = cx.orthonormalized();
            let csize = csize.max(Vec3::splat(0.05));
            keep_moved.insert(sr);
            let prev = self.client_over.get(&sr).copied();
            let had_size = prev.map(|(_, s)| s).or_else(|| {
                server
                    .dom
                    .get_by_ref(sr)
                    .and_then(|i| pose_size_in(server, sr, i, cframe_key, size_key))
                    .map(|(_, s)| s)
            });
            let unchanged = prev.is_some_and(|(px, ps)| {
                near(px.pos, cx.pos) && px.rot.abs_diff_eq(cx.rot, 1e-4) && near(ps, csize)
            });
            if !unchanged || !self.link.remote_moved.contains(&sr) {
                self.client_over.insert(sr, (cx, csize));
                self.link.remote_moved.insert(sr);
                if had_size.is_none_or(|had| near(had, csize)) {
                    self.set_followed(sr, true);
                    self.teleport(sr, &cx);
                } else {
                    resized.insert(sr);
                }
            }
        }
        let gone_moved: Vec<Ref> = self
            .link
            .remote_moved
            .iter()
            .filter(|r| !keep_moved.contains(r))
            .copied()
            .collect();
        for sr in gone_moved {
            self.link.remote_moved.remove(&sr);
            if let Some((_, had)) = self.client_over.remove(&sr) {
                if self.parts.get(&sr).is_some_and(|p| p.asm.is_none()) {
                    if let Some((sx, ssize)) = server
                        .dom
                        .get_by_ref(sr)
                        .and_then(|i| pose_size_in(server, sr, i, cframe_key, size_key))
                    {
                        if near(had, ssize) {
                            self.set_followed(sr, false);
                            self.teleport(sr, &sx);
                        } else {
                            resized.insert(sr);
                        }
                    }
                }
            }
        }
        if !resized.is_empty() {
            if let Some(ws) = Self::workspace_of(server) {
                self.build(server, ws, resized, &HashSet::default());
            }
        }
        // Reconcile remote static colliders.
        let mut keep_statics: HashSet<Ref> = HashSet::default();
        for spec in sync.statics.iter().take(512) {
            if !(spec.pose.pos.is_finite() && spec.pose.rot.is_finite())
                || !(spec.friction.is_finite() && spec.restitution.is_finite())
            {
                continue;
            }
            keep_statics.insert(spec.part);
            let same_shape = self.link.remote_statics.get(&spec.part).is_some_and(|cur| {
                cur.spec.shape == spec.shape
                    && cur.spec.sensor == spec.sensor
                    && cur.spec.collision_groups == spec.collision_groups
                    && cur.spec.friction == spec.friction
                    && cur.spec.restitution == spec.restitution
                    && cur.spec.friction_rule == spec.friction_rule
                    && cur.spec.restitution_rule == spec.restitution_rule
                    && cur.spec.user_data == spec.user_data
            });
            if same_shape {
                if let Some(cur) = self.link.remote_statics.get_mut(&spec.part) {
                    if cur.spec.pose != spec.pose {
                        if let Some(m) = self.world.colliders.get_mut(cur.mirror) {
                            m.set_position(pose(&spec.pose.orthonormalized()));
                        }
                        cur.spec.pose = spec.pose;
                    }
                    cur.spec.material = spec.material;
                }
                self.link.remote_collider_materials.insert(spec.part, spec.material);
                continue;
            }
            if let Some(old) = self.link.remote_statics.remove(&spec.part) {
                self.by_collider.remove(&old.mirror);
                self.link.proxy_colliders.remove(&old.mirror);
                self.world.remove_collider(old.mirror);
                self.link.friction.remove(&spec.part);
                self.link.remote_collider_materials.remove(&spec.part);
            }
            let Some(shared) = spec.shape.to_shared() else { continue };
            let ud = ((spec.user_data[1] as u128) << 64) | (spec.user_data[0] as u128);
            let groups = rp::InteractionGroups::new(
                rp::Group::from_bits_truncate(spec.collision_groups.0),
                rp::Group::from_bits_truncate(spec.collision_groups.1),
                rp::InteractionTestMode::And,
            );
            let mut cb = rp::ColliderBuilder::new(shared.clone())
                .position(pose(&spec.pose.orthonormalized()))
                .friction(spec.friction)
                .restitution(spec.restitution)
                .friction_combine_rule(u8_to_rule(spec.friction_rule))
                .restitution_combine_rule(u8_to_rule(spec.restitution_rule))
                .collision_groups(groups)
                .user_data(ud)
                .sensor(spec.sensor);
            let hooks = if spec.sensor {
                rp::ActiveHooks::FILTER_INTERSECTION_PAIR
            } else {
                rp::ActiveHooks::FILTER_CONTACT_PAIRS | rp::ActiveHooks::FILTER_INTERSECTION_PAIR
            };
            cb = cb.active_hooks(hooks);
            let gc = self.world.insert_collider(cb, None);
            if let Some(sv) = self.studio.as_mut() {
                sv.note_collider(gc, spec.part, shared.as_ref());
            }
            self.register_collider(gc, spec.part);
            self.link.proxy_colliders.insert(gc);
            if let Some(c) = self.world.colliders.get(gc) {
                self.link.friction.insert(spec.part, (c.friction(), hum_body::weights_of(c).0));
            }
            self.link.remote_collider_materials.insert(spec.part, spec.material);
            self.link.remote_statics.insert(
                spec.part,
                RemoteStaticCopy { mirror: gc, spec: spec.clone() },
            );
        }
        let gone_statics: Vec<Ref> = self
            .link
            .remote_statics
            .keys()
            .filter(|r| !keep_statics.contains(r))
            .copied()
            .collect();
        for r in gone_statics {
            if let Some(old) = self.link.remote_statics.remove(&r) {
                self.by_collider.remove(&old.mirror);
                self.link.proxy_colliders.remove(&old.mirror);
                self.world.remove_collider(old.mirror);
                self.link.friction.remove(&r);
                self.link.remote_collider_materials.remove(&r);
            }
        }
        // Reconcile remote dynamic stand-in bodies.
        let mut keep_proxies: HashSet<u64> = HashSet::default();
        for spec in sync.proxies.iter().take(64) {
            if !(spec.pose.pos.is_finite() && spec.pose.rot.is_finite()) {
                continue;
            }
            let v = Vec3::from_array(spec.linvel);
            let w = Vec3::from_array(spec.angvel);
            if !(v.is_finite() && w.is_finite() && spec.inv_mass.is_finite()) {
                continue;
            }
            keep_proxies.insert(spec.id);
            let sig: Vec<(Ref, LinkShape, bool)> = spec
                .colliders
                .iter()
                .map(|c| (c.part, c.shape.clone(), c.sensor))
                .collect();
            let needs_build = self
                .link
                .remote_proxies
                .get(&spec.id)
                .is_none_or(|p| p.shape_sig != sig);
            if needs_build {
                self.drop_remote_proxy(spec.id);
                self.make_remote_proxy(spec, sig);
            }
            let Some(p) = self.link.remote_proxies.get(&spec.id) else { continue };
            let body = p.body;
            let cols = p.colliders.clone();
            let p_pose = pose(&spec.pose.orthonormalized());
            if let Some(sv) = self.studio.as_mut() {
                sv.set_level_request(body, 3, 1);
            }
            if let Some(pb) = self.world.bodies.get_mut(body) {
                pb.set_position(p_pose, true);
                pb.set_linvel(rv(v), true);
                pb.set_angvel(rv(w), true);
            }
            for ch in cols {
                if let Some(c) = self.world.colliders.get_mut(ch) {
                    let local = c.position_wrt_parent().copied().unwrap_or(rp::Pose::IDENTITY);
                    c.set_position(p_pose * local);
                }
            }
            for cspec in &spec.colliders {
                if !cspec.sensor {
                    self.link.remote_collider_materials.insert(cspec.part, cspec.material);
                }
            }
        }
        let gone_proxies: Vec<u64> = self
            .link
            .remote_proxies
            .keys()
            .filter(|id| !keep_proxies.contains(id))
            .copied()
            .collect();
        for id in gone_proxies {
            self.drop_remote_proxy(id);
        }
    }

    fn make_remote_proxy(&mut self, spec: &RemoteLinkProxy, sig: Vec<(Ref, LinkShape, bool)>) {
        let mut mp = rp::MassProperties::default();
        mp.local_com = rp::Vector::new(spec.local_com[0], spec.local_com[1], spec.local_com[2]);
        mp.inv_mass = spec.inv_mass.max(0.0);
        mp.inv_principal_inertia = rp::Vector::new(
            spec.inv_inertia[0].max(0.0),
            spec.inv_inertia[1].max(0.0),
            spec.inv_inertia[2].max(0.0),
        );
        let q = glam::Quat::from_array(spec.inertia_frame);
        if q.is_finite() && q.length_squared() > 1e-8 {
            let q = q.normalize();
            mp.principal_inertia_local_frame = rp::Rotation::from_xyzw(q.x, q.y, q.z, q.w);
        }
        let rb = rp::RigidBodyBuilder::dynamic()
            .pose(pose(&spec.pose.orthonormalized()))
            .gravity_scale(0.0)
            .can_sleep(false)
            .additional_mass_properties(mp);
        let body = self.world.insert_body(rb.build());
        let mut colliders = Vec::new();
        let mut parts = Vec::new();
        for cspec in &spec.colliders {
            if !(cspec.pose.pos.is_finite() && cspec.pose.rot.is_finite()) {
                continue;
            }
            parts.push(cspec.part);
            if cspec.sensor {
                continue;
            }
            let Some(shared) = cspec.shape.to_shared() else { continue };
            let ud = ((cspec.user_data[1] as u128) << 64) | (cspec.user_data[0] as u128);
            let groups = rp::InteractionGroups::new(
                rp::Group::from_bits_truncate(cspec.collision_groups.0),
                rp::Group::from_bits_truncate(cspec.collision_groups.1),
                rp::InteractionTestMode::And,
            );
            let copy = rp::ColliderBuilder::new(shared.clone())
                .position(pose(&cspec.pose.orthonormalized()))
                .friction(cspec.friction)
                .restitution(cspec.restitution)
                .friction_combine_rule(u8_to_rule(cspec.friction_rule))
                .restitution_combine_rule(u8_to_rule(cspec.restitution_rule))
                .collision_groups(groups)
                .user_data(ud)
                .density(0.0)
                .active_hooks(rp::ActiveHooks::FILTER_CONTACT_PAIRS | rp::ActiveHooks::FILTER_INTERSECTION_PAIR);
            let gc = self.world.insert_collider(copy, Some(body));
            if let Some(sv) = self.studio.as_mut() {
                sv.note_collider(gc, cspec.part, shared.as_ref());
            }
            self.register_collider(gc, cspec.part);
            self.link.proxy_colliders.insert(gc);
            colliders.push(gc);
            if let Some(c) = self.world.colliders.get(gc) {
                self.link.friction.insert(cspec.part, (c.friction(), hum_body::weights_of(c).0));
            }
            self.link.remote_collider_materials.insert(cspec.part, cspec.material);
        }
        for r in &parts {
            self.link.part_body.insert(*r, body);
        }
        self.dyn_version += 1;
        self.link.remote_proxies.insert(
            spec.id,
            RemoteProxy { body, colliders, parts, shape_sig: sig },
        );
    }

    fn drop_remote_proxy(&mut self, id: u64) {
        let Some(p) = self.link.remote_proxies.remove(&id) else { return };
        for c in &p.colliders {
            self.by_collider.remove(c);
            self.link.proxy_colliders.remove(c);
        }
        for r in &p.parts {
            self.link.part_body.remove(r);
            self.link.friction.remove(r);
            self.link.remote_collider_materials.remove(r);
        }
        if let Some(sv) = self.studio.as_mut() {
            sv.note_mass(p.body, None);
        }
        self.world.remove_body(p.body);
        self.dyn_version += 1;
    }

    /// Removes all guest-synced client link colliders/hidden flags/overrides
    /// (e.g. when character ownership switches to the server or a peer disconnects).
    pub fn clear_remote_client_link(&mut self, server: &Document) {
        self.link.remote_hidden.clear();
        self.link.remote_part_materials.clear();
        if !self.link.remote_moved.is_empty() {
            let cframe_key = ustr("CFrame");
            let size_key = ustr("Size");
            let near = |a: Vec3, b: Vec3| (a - b).abs().max_element() < 1e-3;
            let moved: Vec<Ref> = self.link.remote_moved.drain().collect();
            let mut resized: HashSet<Ref> = HashSet::default();
            for sr in moved {
                if let Some((_, had)) = self.client_over.remove(&sr) {
                    if self.parts.get(&sr).is_some_and(|p| p.asm.is_none()) {
                        if let Some((sx, ssize)) = server
                            .dom
                            .get_by_ref(sr)
                            .and_then(|i| pose_size_in(server, sr, i, cframe_key, size_key))
                        {
                            if near(had, ssize) {
                                self.set_followed(sr, false);
                                self.teleport(sr, &sx);
                            } else {
                                resized.insert(sr);
                            }
                        }
                    }
                }
            }
            if !resized.is_empty() {
                if let Some(ws) = Self::workspace_of(server) {
                    self.build(server, ws, resized, &HashSet::default());
                }
            }
        }
        let statics: Vec<Ref> = self.link.remote_statics.keys().copied().collect();
        for r in statics {
            if let Some(old) = self.link.remote_statics.remove(&r) {
                self.by_collider.remove(&old.mirror);
                self.link.proxy_colliders.remove(&old.mirror);
                self.world.remove_collider(old.mirror);
                self.link.friction.remove(&r);
                self.link.remote_collider_materials.remove(&r);
            }
        }
        let proxies: Vec<u64> = self.link.remote_proxies.keys().copied().collect();
        for id in proxies {
            self.drop_remote_proxy(id);
        }
    }
}

/// The mass, world inverse inertia and world inertia a stand-in is integrated with: the
/// solver's record (note_mass, the client body's Studio mass, solver/body.rs `gather`:
/// Iw⁻¹ = R·I⁻¹·Rᵀ) where it has one, else rapier's. The force and torque that carry the
/// client world's motion over, and the motion they are predicted to cause, must use the
/// one the solver integrates with: with rapier's, a thin light part (small nails,
/// 0.85×0.05×0.05, 0.02 mass) got back a kick of (I_studio⁻¹·I_rapier − 1)·Δω every frame
/// and spun up without bound beside the character (10¹⁸ rad/s, flung 10⁵ studs).
fn solver_mass(studio: Option<&crate::solver::StudioSolver>, h: rp::RigidBodyHandle, b: &rp::RigidBody) -> (f32, Mat3, Mat3) {
    if let Some(sm) = studio.and_then(|sv| sv.body_notes(h).0) {
        let i = sm.inertia();
        if sm.mass > 0.0 && i.determinant().is_finite() && i.determinant().abs() > 1e-20 {
            let r = Mat3::from_quat(glam::Quat::from_xyzw(b.rotation().x, b.rotation().y, b.rotation().z, b.rotation().w));
            return (sm.mass, r * i.inverse() * r.transpose(), r * i * r.transpose());
        }
    }
    let inv = hum_body::world_inv_inertia(b);
    let i = if inv.determinant().abs() > 1e-12 { inv.inverse() } else { Mat3::ZERO };
    (b.mass(), inv, i)
}

impl client::ClientSim {
    /// The character's push on the client's own bodies (`Physics::link_kicks`);
    /// `linked`: every body with a stand-in (their velocities after the kick are
    /// the start of `link_motion`).
    pub fn kick(&mut self, kicks: &[(rp::RigidBodyHandle, Vec3, Vec3)], linked: &[rp::RigidBodyHandle]) {
        self.link_start.clear();
        let Some(p) = self.physics.as_mut() else { return };
        for (cb, dv, dw) in kicks {
            if let Some(b) = p.world.bodies.get_mut(*cb) {
                if b.is_dynamic() {
                    let v = gv(b.linvel()) + *dv;
                    let w = gv(b.angvel()) + *dw;
                    b.set_linvel(rv(v), true);
                    b.set_angvel(rv(w), true);
                }
            }
        }
        for cb in linked {
            if let Some(b) = p.world.bodies.get(*cb) {
                self.link_start.insert(*cb, (gv(b.linvel()), gv(b.angvel())));
            }
        }
    }

    /// After its step: what the step did to each linked body's velocities.
    pub fn link_motion(&self) -> Vec<(rp::RigidBodyHandle, Vec3, Vec3)> {
        let Some(p) = self.physics.as_ref() else { return Vec::new() };
        let mut out: Vec<_> = self
            .link_start
            .iter()
            .filter_map(|(cb, (v, w))| p.world.bodies.get(*cb).map(|b| (*cb, gv(b.linvel()) - *v, gv(b.angvel()) - *w)))
            .collect();
        out.sort_unstable_by_key(|(b, _, _)| b.into_raw_parts());
        out
    }

    /// Extracts client-local anchored and dynamic colliders near the player's
    /// character (for `ToHost::ClientLinkSync` on the Studio solver path).
    pub fn extract_remote_link(
        &mut self,
        cd: &Document,
        c2s: &rustudio_core::RefMap,
        char_center: Option<Vec3>,
        char_speed: f32,
    ) -> (Vec<RemoteLinkCollider>, Vec<RemoteLinkProxy>) {
        let Some(center) = char_center else {
            return (Vec::new(), Vec::new());
        };
        if !(center.is_finite() && char_speed.is_finite()) {
            return (Vec::new(), Vec::new());
        }
        self.ensure_broadphase();
        let Some(cp) = self.physics.as_ref() else {
            return (Vec::new(), Vec::new());
        };
        let pack_collider = |r: Ref, c: &rp::Collider, local: bool| -> Option<RemoteLinkCollider> {
            let shape = LinkShape::from_shape(c.shape())?;
            let p = if local {
                xform(c.position_wrt_parent().unwrap_or(&rp::Pose::IDENTITY))
            } else {
                xform(c.position())
            };
            let g = c.collision_groups();
            let ud = c.user_data;
            let material = enum_u32(cd.prop(r, "Material")).unwrap_or(256);
            Some(RemoteLinkCollider {
                part: r,
                pose: p,
                shape,
                friction: c.friction(),
                restitution: c.restitution(),
                friction_rule: rule_to_u8(c.friction_combine_rule()),
                restitution_rule: rule_to_u8(c.restitution_combine_rule()),
                collision_groups: (g.memberships.bits(), g.filter.bits()),
                user_data: [ud as u64, (ud >> 64) as u64],
                sensor: c.is_sensor(),
                material,
            })
        };
        let char_aabb = rp::Aabb::new(
            rp::Vector::new(center.x - 1.5, center.y - 3.5, center.z - 1.5),
            rp::Vector::new(center.x + 1.5, center.y + 3.5, center.z + 1.5),
        );
        // Anchored client-local parts within STATIC_MARGIN + lead.
        let static_area = char_aabb.loosened(STATIC_MARGIN + char_speed.abs() * STATIC_LEAD_S);
        let mut statics: Vec<RemoteLinkCollider> = Vec::new();
        for (ch, _) in cp.world.query_pipeline().intersect_aabb_conservative(static_area) {
            let Some(&r) = cp.by_collider.get(&ch) else { continue };
            let Some(pb) = cp.parts.get(&r) else { continue };
            if pb.collider != ch || pb.asm.is_some() || cp.external.contains(&r) || c2s.contains_key(&r) {
                continue;
            }
            let Some(c) = cp.world.colliders.get(ch) else { continue };
            if let Some(spec) = pack_collider(r, c, false) {
                statics.push(spec);
            }
        }
        statics.sort_unstable_by_key(|s| rbx_dom_weak::ref_order(s.part));
        statics.truncate(512);

        // Dynamic client-local bodies within NEAR_MARGIN + lead.
        let mut proxies: Vec<RemoteLinkProxy> = Vec::new();
        let mut asms: Vec<&Assembly> = cp.asms.values().collect();
        asms.sort_unstable_by_key(|a| a.body.into_raw_parts());
        for a in asms {
            let Some(b) = cp.world.bodies.get(a.body) else { continue };
            if !b.is_dynamic() || a.parts.iter().any(|r| cp.external.contains(r) || c2s.contains_key(r)) {
                continue;
            }
            let mut bb: Option<rp::Aabb> = None;
            for r in &a.parts {
                let Some(c) = cp.parts.get(r).and_then(|pb| cp.world.colliders.get(pb.collider)) else { continue };
                if c.is_sensor() {
                    continue;
                }
                let x = c.compute_aabb();
                bb = Some(match bb {
                    Some(mut m) => {
                        m.merge(&x);
                        m
                    }
                    None => x,
                });
            }
            let Some(bb) = bb else { continue };
            let lead = (char_speed.abs() + gv(b.linvel()).length()) * NEAR_LEAD_S;
            if !lead.is_finite() || !char_aabb.loosened(NEAR_MARGIN + lead).intersects(&bb) {
                continue;
            }
            let mp = b.mass_properties().local_mprops;
            let (idx, gen) = a.body.into_raw_parts();
            let id = ((gen as u64) << 32) | (idx as u64);
            let mut colliders = Vec::new();
            for &r in &a.parts {
                let Some(c) = cp.parts.get(&r).and_then(|pb| cp.world.colliders.get(pb.collider)) else { continue };
                if let Some(spec) = pack_collider(r, c, true) {
                    colliders.push(spec);
                }
            }
            if colliders.is_empty() {
                continue;
            }
            let q = mp.principal_inertia_local_frame;
            proxies.push(RemoteLinkProxy {
                id,
                pose: xform(b.position()),
                linvel: gv(b.linvel()).to_array(),
                angvel: gv(b.angvel()).to_array(),
                inv_mass: mp.inv_mass,
                local_com: [mp.local_com.x, mp.local_com.y, mp.local_com.z],
                inv_inertia: [
                    mp.inv_principal_inertia.x,
                    mp.inv_principal_inertia.y,
                    mp.inv_principal_inertia.z,
                ],
                inertia_frame: [q.x, q.y, q.z, q.w],
                colliders,
            });
            if proxies.len() >= 64 {
                break;
            }
        }
        (statics, proxies)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::{CFrame, Vector3};
    use rbx_dom_weak::InstanceBuilder;

    fn make_part(doc: &mut Document, ws: Ref, name: &str, pos: Vec3, size: Vec3, anchored: bool, can_collide: bool) -> Ref {
        doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name(name)
                .with_property("Anchored", anchored)
                .with_property("CanCollide", can_collide)
                .with_property("Size", Vector3::new(size.x, size.y, size.z))
                .with_property("CFrame", CFrame::new(Vector3::new(pos.x, pos.y, pos.z), CFrame::identity().orientation)),
        )
    }

    #[test]
    fn client_link_sensor_proxy_does_not_touch_non_player_server_part() {
        // Server doc: dynamic ball falling through (0, 10, 0) with Touched interest.
        let mut sdoc = Document::new_place();
        let sws = sdoc.workspace().unwrap();
        let ball = make_part(&mut sdoc, sws, "KillBall", Vec3::new(0.0, 10.0, 0.0), Vec3::splat(4.0), false, true);
        let mut sp = Physics::new(&mut sdoc);
        let mut interest = rustc_hash::FxHashSet::default();
        interest.insert(ball);
        sp.set_touch_interest(interest);
        sp.sync(&mut sdoc);

        // Client doc: client-only CanCollide=false sensor right at (0, 8, 0).
        let mut cdoc = Document::new_place();
        let cws = cdoc.workspace().unwrap();
        let sensor = make_part(&mut cdoc, cws, "ClientOnlySensor", Vec3::new(0.0, 8.0, 0.0), Vec3::splat(8.0), true, false);
        let mut cp = Physics::new(&mut cdoc);
        cp.sync(&mut cdoc);
        let ch = cp.parts.get(&sensor).expect("client sensor collider").collider;

        // 1. In-process `make_static` path.
        sp.make_static(&cp, sensor, ch, 1);
        for _ in 0..10 {
            let res = sp.step(&mut sdoc, 1.0 / 60.0);
            assert!(
                !res.touches.iter().any(|&(a, b, _)| a == sensor || b == sensor),
                "make_static client-only sensor leaked into server touches: {:?}",
                res.touches
            );
        }

        // 2. Parallel Play `apply_remote_client_link` path.
        sp.drop_statics(|_| true);
        let sync = ClientLinkSync {
            hidden: Vec::new(),
            statics: vec![RemoteLinkCollider {
                part: sensor,
                pose: Xform { pos: Vec3::new(0.0, 6.0, 0.0), rot: Mat3::IDENTITY },
                shape: LinkShape::Cuboid([6.0, 6.0, 6.0]),
                friction: 0.3,
                restitution: 0.0,
                friction_rule: 0,
                restitution_rule: 0,
                collision_groups: (u32::MAX, u32::MAX),
                user_data: [0, 0],
                sensor: true,
                material: 256,
            }],
            proxies: Vec::new(),
            materials: Vec::new(),
            moved: Vec::new(),
        };
        let empty_c2s = rustudio_core::RefMap::default();
        sp.apply_remote_client_link(&sdoc, &empty_c2s, &sync);
        for _ in 0..10 {
            let res = sp.step(&mut sdoc, 1.0 / 60.0);
            assert!(
                !res.touches.iter().any(|&(a, b, _)| a == sensor || b == sensor),
                "apply_remote_client_link client-only sensor leaked into server touches: {:?}",
                res.touches
            );
        }
    }

    #[test]
    fn remote_client_link_moved_updates_replicated_part_and_restores_on_clear() {
        let mut sdoc = Document::new_place();
        let sws = sdoc.workspace().unwrap();
        let lava = make_part(
            &mut sdoc,
            sws,
            "LavaPart",
            Vec3::new(0.0, -71.5, 0.0),
            Vec3::new(50.0, 242.0, 50.0),
            true,
            false,
        );
        let ball = make_part(
            &mut sdoc,
            sws,
            "ProbeBall",
            Vec3::new(0.0, 175.0, 0.0),
            Vec3::splat(4.0),
            false,
            true,
        );
        let mut sp = Physics::new(&mut sdoc);
        let mut interest = rustc_hash::FxHashSet::default();
        interest.insert(lava);
        interest.insert(ball);
        sp.set_touch_interest(interest);
        sp.sync(&mut sdoc);

        let mut c2s = rustudio_core::RefMap::default();
        c2s.insert(lava, lava);

        // Move LavaPart up via ClientLinkSync::moved (simulating client PreRender).
        let moved_xf = Xform { pos: Vec3::new(0.0, 171.5, 0.0), rot: Mat3::IDENTITY };
        let sync = ClientLinkSync {
            moved: vec![(lava, moved_xf, [50.0, 242.0, 50.0])],
            ..Default::default()
        };
        sp.apply_remote_client_link(&sdoc, &c2s, &sync);
        assert!(sp.client_over.contains_key(&lava));
        let col_h = sp.parts.get(&lava).unwrap().collider;
        let col_pos = sp.world.colliders.get(col_h).unwrap().translation();
        assert!((col_pos.y - 171.5).abs() < 1e-3, "expected moved collider at Y=171.5, got {col_pos:?}");

        // Non-player dynamic ball falling through Y=175 must NOT touch the client-moved part.
        for _ in 0..8 {
            let res = sp.step(&mut sdoc, 1.0 / 60.0);
            assert!(
                !res.touches.iter().any(|&(a, b, _)| (a == lava && b == ball) || (a == ball && b == lava)),
                "non-player server ball touched client-moved LavaPart: {:?}",
                res.touches
            );
        }

        // Resizing via ClientLinkSync::moved rebuilds the collider to the new half-extents.
        let resized_sync = ClientLinkSync {
            moved: vec![(lava, moved_xf, [20.0, 100.0, 20.0])],
            ..Default::default()
        };
        sp.apply_remote_client_link(&sdoc, &c2s, &resized_sync);
        let col_h2 = sp.parts.get(&lava).unwrap().collider;
        let aabb2 = sp.world.colliders.get(col_h2).unwrap().compute_aabb();
        let extents2 = aabb2.maxs - aabb2.mins;
        assert!((extents2.y - 100.0).abs() < 0.2, "expected resized Y extent 100, got {extents2:?}");

        // Clearing remote link restores server pose & original size (242) and collisions.
        sp.clear_remote_client_link(&sdoc);
        assert!(!sp.client_over.contains_key(&lava));
        let col_h3 = sp.parts.get(&lava).unwrap().collider;
        let col3 = sp.world.colliders.get(col_h3).unwrap();
        assert!((col3.translation().y - (-71.5)).abs() < 1e-3, "expected restored Y=-71.5, got {:?}", col3.translation());
        let extents3 = col3.compute_aabb().maxs - col3.compute_aabb().mins;
        assert!((extents3.y - 242.0).abs() < 0.2, "expected restored Y extent 242, got {extents3:?}");
        assert_eq!(col3.active_collision_types(), rp::ActiveCollisionTypes::default());
    }
}
