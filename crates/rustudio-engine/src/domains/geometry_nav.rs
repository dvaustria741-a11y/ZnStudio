//! PathfindingService / Path / PathWaypoint: a navmesh-style path solver
//! over the place's collidable parts and terrain.
//!
//! Workers share immutable navigation tiles, built on demand with
//! one-stud columns at every route length. Each collidable part
//! (CanCollide, not under a Humanoid's model; a PathfindingModifier with
//! PassThrough lets agents through its part) and solid terrain gives solid
//! spans per column. A span top with AgentHeight of headroom is a walkable
//! surface; surfaces within a step (1 stud, Studio walks over a 1-stud
//! wall and jumps a 1.5-stud one) of a neighbour connect; the walkable
//! area is eroded by AgentRadius. With AgentCanJump, obstacles up to ~6.6
//! studs high (Studio: 6 jumps, 7 is NoPath) are crossed by jump links.
//! PathfindingLinks add their Attachment0 → Attachment1 links. A* runs with
//! Costs (by material name, modifier label, link label; math.huge closes
//! it), the cell path is string-pulled, and waypoints are laid every
//! WaypointSpacing along each straight run, with the corners, the jump
//! (Action Jump, Label "Jump") and the ends (Studio's shapes; measured in
//! checks/parity/geometry.md).
//!
//! Studio behaviour kept: Path.Name "Instance", Status NoPath until
//! computed, "PathfindingService: path request is too long." beyond 3000
//! studs, CheckOcclusionAsync(start) checks the waypoints after `start` and
//! errors "Start point value is invalid" out of range, Blocked / Unblocked
//! fire as the world changes under a computed path.

use std::collections::{BinaryHeap, HashMap};

use glam::{Vec2, Vec3};
use mlua::{Lua, MultiValue, UserData, UserDataFields, UserDataMethods, Value};
use rbx_dom_weak::types::{Ref, Variant};

use rustudio_core::doc::{self, Document};
use crate::ltypes::*;
use rustudio_core::math::Xform;
use crate::runtime::*;

#[path = "geometry_nav_tiles.rs"]
mod tiles;

#[cfg(test)]
#[path = "geometry_nav_door_tests.rs"]
mod door_tests;

const STEP: f32 = 1.05;
const JUMP: f32 = 6.6;
const MAX_REQUEST: f32 = 3000.0;
const SNAP_BELOW: f32 = 40.0;
/// Studio drops off ledges up to here (100 studs found a path, 110 not).
const MAX_DROP: f32 = 105.0;

// ------------------------------------------------------------ PathWaypoint

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LPathWaypoint {
    pub pos: Vec3,
    pub action: u32,
    pub label: String,
}

fn action_item(v: u32) -> LEnumItem {
    LEnumItem::from_value("PathWaypointAction", v).unwrap_or(LEnumItem {
        enum_type: "PathWaypointAction".into(),
        name: "Walk".into(),
        value: 0,
    })
}

impl UserData for LPathWaypoint {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "PathWaypoint");
        f.add_field_method_get("Position", |_, w| Ok(LVector3(w.pos)));
        f.add_field_method_get("Action", |lua, w| enum_value(lua, action_item(w.action)));
        f.add_field_method_get("Label", |_, w| Ok(w.label.clone()));
    }
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        // `%.9g` of each float, as Roblox prints "{0.333333343, 2, 3}, Jump, label"
        // (REE tools/parity/expected/tostring.txt `pathwaypoint`).
        m.add_meta_method("__tostring", |_, w, ()| {
            let g9 = crate::ltypes::g9;
            Ok(format!(
                "{{{}, {}, {}}}, {}, {}",
                g9(w.pos.x),
                g9(w.pos.y),
                g9(w.pos.z),
                action_item(w.action).name,
                w.label
            ))
        });
        m.add_meta_function("__eq", |_, (a, b): (Value, Value)| {
            Ok(match (ud_of::<LPathWaypoint>(&a), ud_of::<LPathWaypoint>(&b)) {
                (Some(a), Some(b)) => a == b,
                _ => false,
            })
        });
        m.add_meta_method("__newindex", |_, _, (k, _v): (String, Value)| -> mlua::Result<()> {
            Err(rt_err(format!("{k} member of PathWaypoint is read-only and cannot be assigned to")))
        });
    }
}

fn ud_of<T: Clone + 'static>(v: &Value) -> Option<T> {
    if let Some(x) = crate::ltypes::vec_any::<T>(v) {
        return Some(x);
    }
    match v {
        Value::UserData(u) => u.borrow::<T>().ok().map(|x| x.clone()),
        _ => None,
    }
}

// ------------------------------------------------------------ agent / path

#[derive(Clone, Debug)]
pub struct Agent {
    pub radius: f32,
    pub height: f32,
    pub can_jump: bool,
    pub can_climb: bool,
    pub spacing: f32,
    pub costs: HashMap<String, f32>,
    pub partial: bool,
}

impl Default for Agent {
    fn default() -> Self {
        Agent { radius: 2.0, height: 5.0, can_jump: true, can_climb: false, spacing: 4.0, costs: HashMap::new(), partial: false }
    }
}

#[derive(Clone, Debug)]
struct PathData {
    agent: Agent,
    status: u32,
    waypoints: Vec<LPathWaypoint>,
    blocked: Option<usize>,
    checked_rev: u64,
    next_check: f64,
}

/// The computed paths of one Lua state (each runtime has its own).
#[derive(Default)]
struct Paths(HashMap<Ref, PathData>);

fn paths<R>(lua: &Lua, f: impl FnOnce(&mut HashMap<Ref, PathData>) -> R) -> R {
    if lua.app_data_ref::<Paths>().is_none() {
        lua.set_app_data(Paths::default());
    }
    let mut g = lua.app_data_mut::<Paths>().expect("paths");
    f(&mut g.0)
}

const S_SUCCESS: u32 = 0;
const S_CLOSEST_NO_PATH: u32 = 1;
const S_NO_PATH: u32 = 5;

// ------------------------------------------------------------ heightfield

#[derive(Clone, Copy, Debug)]
struct Span {
    gradient: Vec2,
    lo: f32,
    hi: f32,
    /// Index into `Field::labels` of the surface on top.
    label: u16,
}

#[derive(Clone, Copy, Debug)]
struct Node {
    /// World-space change in floor height per stud along X and Z.
    gradient: Vec2,
    h: f32,
    label: u16,
    /// Distance (studs) to the nearest edge or wall.
    clear: f32,
}

impl Node {
    /// Compare the two floor planes at their shared boundary. A continuous
    /// incline can rise more than STEP across a diagonal.
    fn can_step(&self, other: &Node, delta_xz: Vec2) -> bool {
        let rise = other.h - self.h;
        (rise - 0.5 * (self.gradient + other.gradient).dot(delta_xz)).abs() <= STEP
    }
}

#[cfg(test)]
#[path = "geometry_nav_slope_tests.rs"]
mod slope_tests;

pub struct Field {
    origin: Vec2,
    cs: f32,
    nx: usize,
    nz: usize,
    /// Per cell: walkable surfaces, lowest first.
    cells: Vec<Vec<Node>>,
    /// Per cell: merged solid spans (headroom / occlusion checks).
    solids: Vec<Vec<(f32, f32)>>,
    labels: Vec<String>,
}

#[derive(Clone)]
struct Obstacle {
    xf: Xform,
    half: Vec3,
    shape: u8, // 0 box, 1 ball, 2 cylinder, 3 wedge, 4 corner wedge
    label: u16,
    /// A MeshPart's / union's own triangles (unit box, centred on `xf`):
    /// Studio's navmesh follows that geometry whatever the CollisionFidelity
    /// (a doorway cut in a wall is walked through with Box or Hull).
    mesh: Option<std::sync::Arc<Vec<[Vec3; 3]>>>,
}

/// The id of a MeshPart's / union's mesh.
fn mesh_id(doc: &Document, r: Ref, class: &str) -> Option<String> {
    if class == "MeshPart" {
        rustudio_render::scene::content_string(doc.prop(r, "MeshId")).or_else(|| rustudio_render::scene::content_string(doc.prop(r, "MeshContent")))
    } else if doc::is_a(class, "PartOperation") {
        rustudio_core::mesh::union_mesh(doc, r).map(|m| m.id)
    } else {
        None
    }
}

/// Vertical intersections of a world-space triangle with cell centres.
fn triangle_columns(w: [Vec3; 3], lo: Vec2, cs: f32, nx: usize, nz: usize, mut hit: impl FnMut(usize, f32, bool, Vec2)) {
    let n = (w[1] - w[0]).cross(w[2] - w[0]);
    if n.y.abs() < 1e-9 {
        return;
    }
    let gradient = surface_gradient(n);
    let mn = w[0].min(w[1]).min(w[2]);
    let mx = w[0].max(w[1]).max(w[2]);
    let x0 = (((mn.x - lo.x) / cs - 0.5).ceil() as i64).max(0);
    let x1 = (((mx.x - lo.x) / cs - 0.5).floor() as i64).min(nx as i64 - 1);
    let z0 = (((mn.z - lo.y) / cs - 0.5).ceil() as i64).max(0);
    let z1 = (((mx.z - lo.y) / cs - 0.5).floor() as i64).min(nz as i64 - 1);
    for iz in z0..=z1 {
        for ix in x0..=x1 {
            // Half-open edge rule gives exactly one hit on shared edges.
            let p = lo + Vec2::new((ix as f32 + 0.5) * cs, (iz as f32 + 0.5) * cs);
            let inside = |a: Vec3, b: Vec3| {
                let (a, b) = if n.y < 0.0 { (a, b) } else { (b, a) };
                let cross = (b.x - a.x) * (p.y - a.z) - (b.z - a.z) * (p.x - a.x);
                cross > 0.0 || (cross == 0.0 && (b.z > a.z || (b.z == a.z && b.x < a.x)))
            };
            if inside(w[0], w[1]) && inside(w[1], w[2]) && inside(w[2], w[0]) {
                let y = w[0].y + gradient.dot(p - Vec2::new(w[0].x, w[0].z));
                hit(iz as usize * nx + ix as usize, y, n.y < 0.0, gradient);
            }
        }
    }
}

/// Solid spans of a mesh obstacle per column: each triangle crossing a
/// column's vertical line is an entry (facing down) or an exit (facing up).
fn mesh_spans(o: &Obstacle, tris: &[[Vec3; 3]], lo: Vec2, cs: f32, nx: usize, nz: usize, out: &mut [Vec<Span>]) {
    let size = o.half * 2.0;
    let mut crossings: HashMap<usize, Vec<(f32, bool, Vec2)>> = HashMap::new();
    for t in tris {
        let w = t.map(|p| o.xf.apply(p * size));
        triangle_columns(w, lo, cs, nx, nz, |i, y, enter, gradient| {
            crossings.entry(i).or_default().push((y, enter, gradient));
        });
    }
    for (i, mut c) in crossings {
        c.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut depth = 0i32;
        let mut start = 0.0;
        let balanced = c.iter().filter(|x| x.1).count() * 2 == c.len();
        if balanced {
            for (y, enter, gradient) in c {
                if enter {
                    if depth == 0 {
                        start = y;
                    }
                    depth += 1;
                } else if depth > 0 {
                    depth -= 1;
                    if depth == 0 {
                        out[i].push(Span { gradient, lo: start, hi: y, label: o.label });
                    }
                }
            }
        } else {
            // Pair an open mesh bottom-up. Studio walks the unpaired
            // surface in either winding, including above another floor.
            for pair in c.chunks(2) {
                let &(hi, _, gradient) = pair.last().unwrap();
                out[i].push(Span { gradient, lo: pair[0].0, hi, label: o.label });
            }
        }
    }
}

fn label_id(labels: &mut Vec<String>, s: &str) -> u16 {
    if let Some(i) = labels.iter().position(|l| l == s) {
        return i as u16;
    }
    labels.push(s.to_string());
    (labels.len() - 1) as u16
}

fn material_name(doc: &Document, r: Ref) -> String {
    let v = rustudio_render::scene::enum_u32(doc.prop(r, "Material")).unwrap_or(256);
    LEnumItem::from_value("Material", v).map(|e| e.name).unwrap_or_else(|| "Plastic".into())
}

fn bool_prop(doc: &Document, r: Ref, k: &str, default: bool) -> bool {
    match doc.prop(r, k) {
        Some(Variant::Bool(b)) => b,
        _ => default,
    }
}

#[derive(Clone, Copy)]
struct Modifier {
    label: Option<u16>,
    pass: bool,
}

fn child_modifier(doc: &Document, owner: Ref, labels: &mut Vec<String>) -> Option<Modifier> {
    let m = doc.dom.get_by_ref(owner)?.children().iter().copied()
        .find(|&c| doc.class_of(c).is_some_and(|k| k == "PathfindingModifier"))?;
    let label = match doc.prop(m, "Label") {
        Some(Variant::String(s)) if !s.is_empty() => Some(label_id(labels, &s)),
        _ => None,
    };
    Some(Modifier { label, pass: bool_prop(doc, m, "PassThrough", false) })
}

#[derive(Clone, Copy, Default)]
struct NavAncestry {
    modifier: Option<Modifier>,
    humanoid: bool,
}

/// Resolve each shared ancestor once per gather. A model can own thousands of
/// siblings, so looking for modifiers and Humanoids per part is quadratic.
/// Nearest model wins (inferred), with folders transparent to inheritance.
fn nav_ancestry(
    doc: &Document, part: Ref, workspace: Ref, labels: &mut Vec<String>,
    cache: &mut HashMap<Ref, NavAncestry>, pending: &mut Vec<Ref>,
) -> NavAncestry {
    let mut at = doc.dom.get_by_ref(part).unwrap().parent();
    let mut inherited = NavAncestry::default();
    while at != workspace && at.is_some() {
        if let Some(&cached) = cache.get(&at) {
            inherited = cached;
            break;
        }
        let Some(instance) = doc.dom.get_by_ref(at) else { break };
        pending.push(at);
        at = instance.parent();
    }
    while let Some(owner) = pending.pop() {
        let instance = doc.dom.get_by_ref(owner).unwrap();
        if !inherited.humanoid {
            inherited.humanoid = instance.children().iter().any(|&c| doc.class_of(c).is_some_and(|k| k == "Humanoid"));
            if !inherited.humanoid && doc::is_a(&instance.class, "Model") {
                inherited.modifier = child_modifier(doc, owner, labels).or(inherited.modifier);
            }
        }
        cache.insert(owner, inherited);
    }
    inherited
}

fn shape_of(doc: &Document, r: Ref, class: &str) -> u8 {
    match class {
        "WedgePart" => 3,
        "CornerWedgePart" => 4,
        c if doc::is_a(c, "Part") => match rustudio_render::scene::enum_u32(doc.prop(r, "Shape")) {
            Some(0) => 1,
            Some(2) => 2,
            Some(3) => 3,
            Some(4) => 4,
            _ => 0,
        },
        _ => 0,
    }
}

/// dh/d(x,z) of a face in world space. A vertical tangent is never walkable.
fn surface_gradient(normal: Vec3) -> Vec2 {
    if normal.y == 0.0 {
        return Vec2::INFINITY;
    }
    Vec2::new(-normal.x, -normal.z) / normal.y
}

/// Intersect a world vertical with the solid. Keep the normal of the plane
/// that limits the upper end, including side faces of rotated parts.
fn column_interval(o: &Obstacle, x: f32, z: f32) -> Option<(f32, f32, Vec2)> {
    let inv = o.xf.rot.transpose();
    let base = inv * (Vec3::new(x, 0.0, z) - o.xf.pos);
    let dir = inv * Vec3::Y;
    let h = o.half;
    let mut lo = f32::NEG_INFINITY;
    let mut hi = f32::INFINITY;
    let mut normal = Vec3::ZERO;
    let mut slab = |b: f32, d: f32, e: f32, axis: Vec3| -> bool {
        if d.abs() < 1e-7 {
            // Half-open bounds assign a cell centre on a shared face to
            // one box. A thin upright divider still occupies one column.
            if o.shape == 0 && o.xf.rot == glam::Mat3::IDENTITY {
                let width = e.max(0.5);
                return b >= -width && b < width;
            }
            return b.abs() <= e;
        }
        let (a, c) = ((-e - b) / d, (e - b) / d);
        let (a, c) = if a < c { (a, c) } else { (c, a) };
        lo = lo.max(a);
        if c < hi {
            hi = c;
            normal = axis;
        }
        lo <= hi
    };
    if o.shape == 1 {
        let r = h.min_element();
        let dx = x - o.xf.pos.x;
        let dz = z - o.xf.pos.z;
        let s = (r * r - dx * dx - dz * dz).sqrt();
        return (s >= 0.0).then(|| (o.xf.pos.y - s, o.xf.pos.y + s, surface_gradient(Vec3::new(dx, s, dz))));
    }
    if !slab(base.x, dir.x, h.x, Vec3::X) {
        return None;
    }
    if o.shape == 2 {
        // Cylinder along local X. Either a cap or the curved side is on top.
        let r = h.y.min(h.z);
        let a = dir.y * dir.y + dir.z * dir.z;
        let b = base.y * dir.y + base.z * dir.z;
        let c = base.y * base.y + base.z * base.z - r * r;
        if a < 1e-9 {
            if c > 0.0 {
                return None;
            }
        } else {
            let disc = b * b - a * c;
            if disc < 0.0 {
                return None;
            }
            let s = disc.sqrt();
            lo = lo.max((-b - s) / a);
            let top = (-b + s) / a;
            if top < hi {
                hi = top;
                normal = Vec3::new(0.0, base.y + top * dir.y, base.z + top * dir.z);
            }
        }
    } else {
        if !(slab(base.y, dir.y, h.y, Vec3::Y) && slab(base.z, dir.z, h.z, Vec3::Z)) {
            return None;
        }
        let mut clip = |n: Vec3| -> bool {
            let b = n.dot(base);
            let d = n.dot(dir);
            if d.abs() < 1e-9 {
                return b <= 0.0;
            }
            let t = -b / d;
            if d < 0.0 {
                lo = lo.max(t);
            } else if t <= hi {
                hi = t;
                normal = n;
            }
            lo <= hi
        };
        // Wedge rises towards +Z. CornerWedge's apex is at +X, -Z
        // (the same two half-spaces as the physics query shapes).
        match o.shape {
            3 if !clip(Vec3::new(0.0, h.z, -h.y)) => return None,
            4 if !clip(Vec3::new(0.0, h.z, h.y)) || !clip(Vec3::new(-h.y, h.x, 0.0)) => return None,
            _ => {}
        }
    }
    (lo <= hi).then(|| (lo, hi, surface_gradient(o.xf.rot * normal)))
}

/// What a field reads besides the document's own tree, kept current by the
/// world-query cache (runtime_ext.rs `nav_world`): the Workspace parts near
/// the field's box, and Workspace.Terrain's voxels. Without them (`None`)
/// the field walks every instance under Workspace and decodes the terrain,
/// which in a 56k-instance place took ~35 ms per path request and per
/// Blocked re-check (a game: a stutter every half second while a bot walks).
#[derive(Default)]
pub struct NavWorld {
    /// The parts whose bounds meet the box (with a margin), in a stable
    /// order; None: scan Workspace.
    pub parts: Option<Vec<Ref>>,
    /// The terrain voxels with their voxel bounds (inclusive), Some(None):
    /// no terrain; None: decode them.
    pub voxels: Option<Option<(std::sync::Arc<rustudio_core::terrain::Voxels>, ([i32; 3], [i32; 3]))>>,
}

/// What a field reads from the place, owned (Send): the obstacles in its
/// box, the modifier volumes and labels they named, the terrain.
struct FieldInput {
    obs: Vec<Obstacle>,
    modifiers: Vec<(Xform, Vec3, u16)>,
    labels: Vec<String>,
    voxels: Option<(std::sync::Arc<rustudio_core::terrain::Voxels>, ([i32; 3], [i32; 3]))>,
}

impl FieldInput {
    fn gather(doc: &Document, world: &NavWorld, lo: Vec2, hi: Vec2) -> FieldInput {
        let mut labels = Vec::new();
        let (obs, modifiers) = obstacles(doc, &mut labels, lo, hi, world.parts.as_deref());
        let voxels = match &world.voxels {
            Some(v) => v.clone(),
            None => rustudio_core::terrain::Voxels::from_dom(&doc.dom)
                .and_then(Result::ok)
                .filter(|v| v.count() > 0)
                .and_then(|v| v.bounds().map(|b| (std::sync::Arc::new(v), b))),
        };
        FieldInput { obs, modifiers, labels, voxels }
    }
}

/// Margin around a field's box for the grid's candidates: the grid boxes
/// an off-centre union where its geometry is, the field where its CFrame is.
pub const NAV_NEAR_PAD: f32 = 16.0;

#[cfg(test)]
#[path = "geometry_nav_modifier_tests.rs"]
mod modifier_tests;

fn obstacles(doc: &Document, labels: &mut Vec<String>, lo: Vec2, hi: Vec2, near: Option<&[Ref]>) -> (Vec<Obstacle>, Vec<(Xform, Vec3, u16)>) {
    let mut out = Vec::new();
    let mut mods = Vec::new();
    let Some(ws) = doc.workspace() else { return (out, mods) };
    let all;
    let parts = match near {
        Some(list) => list,
        None => {
            all = doc.subtree(ws);
            &all
        }
    };
    let mut ancestors = HashMap::new();
    let mut pending = Vec::new();
    for &r in parts {
        let Some(class) = doc.class_of(r) else { continue };
        if !doc::is_a(&class, "BasePart") || class == "Terrain" {
            continue;
        }
        let Some(xf) = rustudio_render::scene::xform_of(doc, r) else { continue };
        let size = rustudio_render::scene::vec3_of(doc.prop(r, "Size")).unwrap_or(Vec3::new(4.0, 1.0, 2.0));
        let half = size.abs() * 0.5;
        let ext = xf.rot.x_axis.abs() * half.x + xf.rot.y_axis.abs() * half.y + xf.rot.z_axis.abs() * half.z;
        if xf.pos.x + ext.x < lo.x || xf.pos.x - ext.x > hi.x || xf.pos.z + ext.z < lo.y || xf.pos.z - ext.z > hi.y {
            continue;
        }
        let inherited = nav_ancestry(doc, r, ws, labels, &mut ancestors, &mut pending);
        if inherited.humanoid {
            continue;
        }
        // A direct modifier overrides both properties, including an explicit
        // false PassThrough. Label each descendant, never the model's bounds.
        let modifier = child_modifier(doc, r, labels).or(inherited.modifier);
        let pass = modifier.is_some_and(|m| m.pass);
        let label = modifier.and_then(|m| m.label);
        if !bool_prop(doc, r, "CanCollide", true) || pass {
            // Volumes paint the underlying walkable surface without supplying
            // a floor. An unlabelled door leaves that surface's material alone.
            if let Some(id) = label {
                mods.push((xf, half, id));
            }
            continue;
        }
        // Solid geometry already labels its own span tops. Painting an extra
        // bounding box would also mark unrelated surfaces in mesh openings.
        let label = label.unwrap_or_else(|| label_id(labels, &material_name(doc, r)));
        let mut xf = xf;
        let mesh = mesh_id(doc, r, &class).and_then(|id| {
            let tris = rustudio_core::assets::mesh_triangles(&id)?;
            // An off-centre union's geometry (GeometryService).
            xf.pos += xf.rot * (rustudio_core::mesh_bvh::union_offset(&id) * size.abs());
            Some(tris)
        });
        out.push(Obstacle { xf, half, shape: shape_of(doc, r, &class), label, mesh });
    }
    (out, mods)
}

impl Field {
    fn index(&self, ix: i64, iz: i64) -> Option<usize> {
        (ix >= 0 && iz >= 0 && (ix as usize) < self.nx && (iz as usize) < self.nz).then(|| iz as usize * self.nx + ix as usize)
    }

    fn cell_of(&self, p: Vec3) -> (i64, i64) {
        (((p.x - self.origin.x) / self.cs).floor() as i64, ((p.z - self.origin.y) / self.cs).floor() as i64)
    }

    fn center(&self, ix: i64, iz: i64) -> Vec2 {
        self.origin + Vec2::new((ix as f32 + 0.5) * self.cs, (iz as f32 + 0.5) * self.cs)
    }

    /// The field from gathered inputs (no document: a worker can run it).
    fn rasterise(g: &FieldInput, lo: Vec2, hi: Vec2, cs: f32, ylo: f32, yhi: f32, agent: &Agent) -> Field {
        let nx = (((hi.x - lo.x) / cs).ceil() as usize).max(1);
        let nz = (((hi.y - lo.y) / cs).ceil() as usize).max(1);
        let mut labels = g.labels.clone();
        let mut spans: Vec<Vec<Span>> = vec![Vec::new(); nx * nz];
        // Terrain: solid voxels (and water, walkable, labelled Water).
        // (Only the columns and heights inside the terrain's voxel bounds:
        // outside them every voxel is empty.)
        if let Some((v, (blo, bhi))) = g.voxels.as_ref().map(|(v, b)| (&**v, *b)) {
            if v.count() > 0 {
                use rustudio_core::terrain::{VOXEL, WATER};
                let sampler = v.sampler();
                let vy0 = ((ylo / VOXEL).floor() as i32).max(blo[1]);
                let vy1 = ((yhi / VOXEL).ceil() as i32).min(bhi[1]);
                for iz in 0..nz {
                    for ix in 0..nx {
                        let c = lo + Vec2::new((ix as f32 + 0.5) * cs, (iz as f32 + 0.5) * cs);
                        let vx = (c.x / VOXEL).floor() as i32;
                        let vz = (c.y / VOXEL).floor() as i32;
                        if vx < blo[0] || vx > bhi[0] || vz < blo[2] || vz > bhi[2] || vy0 > vy1 {
                            continue;
                        }
                        let mut run: Option<(f32, f32, u8)> = None;
                        let col = &mut spans[iz * nx + ix];
                        let mut add_run = |(lo, hi, material)| {
                            let label = label_id(&mut labels, rustudio_core::terrain::material_name(material));
                            let gradient = if material == WATER { Vec2::ZERO } else { Vec2::INFINITY };
                            col.push(Span { lo, hi, gradient, label });
                        };
                        for vy in vy0..=vy1 {
                            let (m, occ) = sampler.get(vx, vy, vz);
                            let y = vy as f32 * VOXEL;
                            if m != 0 {
                                let top = y + VOXEL * occ.clamp(0.25, 1.0);
                                run = Some(match run {
                                    Some((a, _, _)) => (a, top, m),
                                    None => (y, top, m),
                                });
                            } else if let Some(span) = run.take() {
                                add_run(span);
                            }
                        }
                        if let Some(span) = run {
                            add_run(span);
                        }
                    }
                }
                // Keep the voxel runs for occupancy and material, and use
                // the collision surface for heights and gradients. A voxel
                // staircase alone turns a gentle hillside into 4-stud walls.
                // Unmatched runs remain solid but cannot support the agent.
                if vy0 <= vy1 {
                    v.any_solid_surface_tri_in_box(
                        [lo.x, vy0 as f32 * VOXEL, lo.y],
                        [hi.x, (vy1 as f32 + 1.0) * VOXEL, hi.y],
                        |tri| {
                            triangle_columns(tri.map(Vec3::from_array), lo, cs, nx, nz, |i, y, enter, gradient| {
                                if enter {
                                    return;
                                }
                                if let Some(run) = spans[i].iter_mut().find(|s| !s.gradient.is_finite() && (s.hi - y).abs() <= VOXEL && s.lo <= y) {
                                    run.hi = y;
                                    run.gradient = gradient;
                                }
                            });
                            false
                        },
                    );
                }
            }
        }
        for o in &g.obs {
            let ext = o.xf.rot.x_axis.abs() * o.half.x + o.xf.rot.y_axis.abs() * o.half.y + o.xf.rot.z_axis.abs() * o.half.z;
            if o.xf.pos.y + ext.y < ylo || o.xf.pos.y - ext.y > yhi {
                continue;
            }
            if let Some(tris) = &o.mesh {
                mesh_spans(o, tris, lo, cs, nx, nz, &mut spans);
                continue;
            }
            let x0 = (((o.xf.pos.x - ext.x - lo.x) / cs).floor() as i64).max(0);
            let x1 = (((o.xf.pos.x + ext.x - lo.x) / cs).floor() as i64).min(nx as i64 - 1);
            let z0 = (((o.xf.pos.z - ext.z - lo.y) / cs).floor() as i64).max(0);
            let z1 = (((o.xf.pos.z + ext.z - lo.y) / cs).floor() as i64).min(nz as i64 - 1);
            for iz in z0..=z1 {
                for ix in x0..=x1 {
                    let c = lo + Vec2::new((ix as f32 + 0.5) * cs, (iz as f32 + 0.5) * cs);
                    if let Some((a, b, gradient)) = column_interval(o, c.x, c.y) {
                        spans[iz as usize * nx + ix as usize].push(Span { gradient, lo: a, hi: b, label: o.label });
                    }
                }
            }
        }
        // Merge solids; surfaces are span tops with headroom.
        let mut cells = vec![Vec::new(); nx * nz];
        let mut solids = vec![Vec::new(); nx * nz];
        let max_grade = rustudio_core::mech::NAV_MAX_SLOPE_DEG.to_radians().tan();
        for i in 0..nx * nz {
            let merged = &mut spans[i];
            merged.sort_by(|a, b| a.lo.total_cmp(&b.lo));
            // Compact in place. dedup_by passes the later span first.
            merged.dedup_by(|s, m| {
                if s.lo > m.hi + 0.05 {
                    return false;
                }
                if s.hi >= m.hi {
                    m.hi = s.hi;
                    m.gradient = s.gradient;
                    m.label = s.label;
                }
                true
            });
            for (k, s) in merged.iter().enumerate() {
                let ceiling = merged.get(k + 1).map(|n| n.lo).unwrap_or(f32::INFINITY);
                if ceiling - s.hi >= agent.height * 0.999 && s.gradient.length_squared() <= max_grade * max_grade {
                    cells[i].push(Node { gradient: s.gradient, h: s.hi, label: s.label, clear: f32::INFINITY });
                }
            }
            solids[i] = merged.iter().map(|s| (s.lo, s.hi)).collect();
        }
        let mut f = Field { origin: lo, cs, nx, nz, cells, solids, labels };
        f.relabel_modifiers(&g.modifiers);
        f.erode(agent.radius);
        f
    }

    /// Surfaces inside a modifier volume take its label.
    fn relabel_modifiers(&mut self, modifiers: &[(Xform, Vec3, u16)]) {
        // Visit only columns overlapping each oriented volume. Preserve the
        // gather order for overlapping volumes, as in the original cell scan.
        for &(xf, half, label) in modifiers {
            let half = half + Vec3::splat(0.6);
            let ext = xf.rot.x_axis.abs() * half.x + xf.rot.y_axis.abs() * half.y + xf.rot.z_axis.abs() * half.z;
            let (x0, z0) = self.cell_of(xf.pos - ext);
            let (x1, z1) = self.cell_of(xf.pos + ext);
            let inverse = xf.rot.transpose();
            for iz in z0.max(0)..=z1.min(self.nz as i64 - 1) {
                for ix in x0.max(0)..=x1.min(self.nx as i64 - 1) {
                    let c = self.center(ix, iz);
                    for n in &mut self.cells[iz as usize * self.nx + ix as usize] {
                        let p = Vec3::new(c.x, n.h + 0.5, c.y);
                        if (inverse * (p - xf.pos)).abs().cmple(half).all() {
                            n.label = label;
                        }
                    }
                }
            }
        }
    }

    /// Only the band inside the radius can change connectivity. Outside it
    /// clear stays infinite, including at the inner edge of a tile's halo.
    fn erode(&mut self, radius: f32) {
        let edge = self.cs * 0.5;
        if radius <= edge { return; }
        let mut heap = BinaryHeap::new();
        for iz in 0..self.nz as i64 {
            for ix in 0..self.nx as i64 {
                let i = iz as usize * self.nx + ix as usize;
                for k in 0..self.cells[i].len() {
                    let from = self.cells[i][k];
                    let border = DIRS[..4].iter().any(|&(dx, dz)| {
                        let Some(j) = self.index(ix + dx, iz + dz) else { return true };
                        adjacent(&self.cells[j], &from, delta(dx, dz) * self.cs).is_none()
                    });
                    if border {
                        self.cells[i][k].clear = edge;
                        if edge + self.cs < radius {
                            heap.push(HeapItem { f: -edge, node: (i, k) });
                        }
                    }
                }
            }
        }
        while let Some(HeapItem { f, node: (i, k) }) = heap.pop() {
            let from = self.cells[i][k];
            if -f > from.clear { continue; }
            let (ix, iz) = ((i % self.nx) as i64, (i / self.nx) as i64);
            for (dx, dz) in DIRS {
                let step = delta(dx, dz) * self.cs;
                let nd = step.length() - f;
                if nd >= radius { continue; }
                let Some(j) = self.index(ix + dx, iz + dz) else { continue };
                let Some(l) = adjacent(&self.cells[j], &from, step) else { continue };
                if nd < self.cells[j][l].clear {
                    self.cells[j][l].clear = nd;
                    if nd + self.cs < radius {
                        heap.push(HeapItem { f: -nd, node: (j, l) });
                    }
                }
            }
        }
    }
}

const DIRS: [(i64, i64); 8] = [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (-1, 1), (1, -1), (-1, -1)];

fn delta(dx: i64, dz: i64) -> Vec2 {
    Vec2::new(dx as f32, dz as f32)
}

fn adjacent(nodes: &[Node], from: &Node, step: Vec2) -> Option<usize> {
    nodes.iter().enumerate()
        .filter(|(_, n)| from.can_step(n, step))
        .min_by(|(_, a), (_, b)| (a.h - from.h).abs().total_cmp(&(b.h - from.h).abs()))
        .map(|(k, _)| k)
}

/// A query holds only the tiles it visits. Slot indices are local to this
/// search, while the underlying tiles use stable world coordinates. Label
/// indices belong to a tile, so resolve them there, never in another tile.
struct Mesh<'a> {
    source: tiles::Tiles<'a>,
    slots: Vec<std::cell::OnceCell<std::sync::Arc<tiles::Tile>>>,
    bytes: std::cell::Cell<usize>,
    origin: Vec2,
    nx: usize,
    nz: usize,
}

impl<'a> Mesh<'a> {
    fn new(input: &'a FieldInput, lo: Vec2, hi: Vec2, ylo: f32, yhi: f32, agent: &'a Agent) -> Self {
        let side = tiles::SIDE as f32;
        let origin = (lo / side).floor() * side;
        let extent = (hi / side).ceil() * side - origin;
        let (nx, nz) = (extent.x as usize, extent.y as usize);
        let count = (nx / tiles::SIDE as usize) * (nz / tiles::SIDE as usize);
        Self {
            source: tiles::Tiles::new(input, ylo, yhi, agent),
            slots: (0..count).map(|_| std::cell::OnceCell::new()).collect(),
            bytes: std::cell::Cell::new(0),
            origin, nx, nz,
        }
    }

    fn index(&self, ix: i64, iz: i64) -> Option<usize> {
        ((ix as usize) < self.nx && (iz as usize) < self.nz).then(|| iz as usize * self.nx + ix as usize)
    }

    fn cell_of(&self, p: Vec3) -> (i64, i64) {
        ((p.x - self.origin.x).floor() as i64, (p.z - self.origin.y).floor() as i64)
    }

    fn center(&self, ix: i64, iz: i64) -> Vec2 {
        self.origin + delta(ix, iz) + Vec2::splat(0.5)
    }

    #[inline]
    fn tile(&self, i: usize) -> (&tiles::Tile, usize) {
        let side = tiles::SIDE as usize;
        let (x, z) = (i % self.nx, i / self.nx);
        let slot = &self.slots[z / side * (self.nx / side) + x / side];
        let tile = slot.get_or_init(|| {
            let tile = self.source.get(self.origin.x as i64 / tiles::SIDE + (x / side) as i64,
                                       self.origin.y as i64 / tiles::SIDE + (z / side) as i64);
            self.bytes.set(self.bytes.get() + tile.bytes());
            tile
        });
        (tile, z % side * side + x % side)
    }

    #[inline]
    fn cells(&self, i: usize) -> &[Node] {
        let (tile, local) = self.tile(i);
        tile.cells(local)
    }

    fn solids(&self, i: usize) -> &[(f32, f32)] {
        let (tile, local) = self.tile(i);
        tile.solids(local)
    }

    fn label(&self, i: usize, n: &Node) -> &str {
        self.tile(i).0.label(n.label)
    }

    fn neighbor(&self, x: i64, z: i64, dx: i64, dz: i64, from: &Node) -> Option<(usize, usize)> {
        let i = self.index(x + dx, z + dz)?;
        adjacent(self.cells(i), from, delta(dx, dz)).map(|k| (i, k))
    }

    /// A jump can clear a low wall, but cannot squeeze an agent through a
    /// door where its cylinder intersects either jamb at the jump apex.
    fn jump_blocked(&self, x: i64, z: i64, h: f32, agent: &Agent) -> bool {
        let r = agent.radius.ceil() as i64;
        for dz in -r..=r {
            for dx in -r..=r {
                if (dx != 0 || dz != 0) && (delta(dx, dz).abs() - Vec2::splat(0.5)).max(Vec2::ZERO).length_squared() >= agent.radius * agent.radius {
                    continue;
                }
                let Some(i) = self.index(x + dx, z + dz) else { continue };
                if self.solids(i).iter().any(|&(lo, hi)| hi > h + JUMP && lo < h + JUMP + agent.height) {
                    return true;
                }
            }
        }
        false
    }

    fn obstructed(&self, p: Vec3, agent: &Agent) -> bool {
        let r = (agent.radius * 0.5).max(0.5);
        let (cx, cz) = self.cell_of(p);
        let xz = Vec2::new(p.x, p.z);
        let gradient = self.index(cx, cz)
            .and_then(|i| self.cells(i).iter().filter(|n| (n.h - p.y).abs() <= STEP)
                .min_by(|a, b| (a.h - p.y).abs().total_cmp(&(b.h - p.y).abs())))
            .map_or(Vec2::ZERO, |n| n.gradient);
        let n = r.ceil() as i64;
        for dz in -n..=n {
            for dx in -n..=n {
                let Some(i) = self.index(cx + dx, cz + dz) else { continue };
                let offset = self.center(cx + dx, cz + dz) - xz;
                if offset.length() > r + 0.5 { continue; }
                let floor = p.y + gradient.dot(offset);
                if self.solids(i).iter().any(|&(lo, hi)| hi > floor + STEP && lo < p.y + agent.height * 0.9) {
                    return true;
                }
            }
        }
        false
    }
}

#[derive(PartialEq)]
struct HeapItem {
    f: f32,
    node: (usize, usize),
}
impl Eq for HeapItem {}
impl PartialOrd for HeapItem {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for HeapItem {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        self.f.total_cmp(&o.f).then(self.node.cmp(&o.node))
    }
}

// ------------------------------------------------------------ solver

#[derive(Clone, Copy, Debug, PartialEq)]
enum Edge {
    Walk,
    Jump,
    /// A PathfindingLink (index into the link list).
    Link(usize),
    /// A TrussPart climb (index into the climb points).
    Climb(usize),
}

struct Link {
    a: Vec3,
    b: Vec3,
    label: String,
}

fn links(doc: &Document) -> Vec<(Link, bool)> {
    let mut out = Vec::new();
    let Some(ws) = doc.workspace() else { return out };
    // (The interned class straight off each instance: a walk of a 56k
    // instance Workspace per path request.)
    let class = rbx_dom_weak::ustr("PathfindingLink");
    let found: Vec<Ref> = doc.dom.descendants_of(ws).filter(|i| i.class == class).map(|i| i.referent()).collect();
    for r in found {
        let att = |k: &str| match doc.prop(r, k) {
            Some(Variant::Ref(a)) if !a.is_none() => rustudio_core::attachment::world(doc, a, true).map(|x| x.pos),
            _ => None,
        };
        let (Some(a), Some(b)) = (att("Attachment0"), att("Attachment1")) else { continue };
        let label = match doc.prop(r, "Label") {
            Some(Variant::String(s)) => s,
            _ => String::new(),
        };
        out.push((Link { a, b, label }, bool_prop(doc, r, "IsBidirectional", true)));
    }
    out
}

/// TrussParts near the request: (CFrame, half size).
fn trusses(doc: &Document, lo: Vec2, hi: Vec2) -> Vec<(Xform, Vec3)> {
    let mut out = Vec::new();
    let Some(ws) = doc.workspace() else { return out };
    let class = rbx_dom_weak::ustr("TrussPart");
    let found: Vec<Ref> = doc.dom.descendants_of(ws).filter(|i| i.class == class).map(|i| i.referent()).collect();
    for r in found {
        let (Some(xf), Some(size)) = (rustudio_render::scene::xform_of(doc, r), rustudio_render::scene::vec3_of(doc.prop(r, "Size"))) else { continue };
        if xf.pos.x < lo.x || xf.pos.x > hi.x || xf.pos.z < lo.y || xf.pos.z > hi.y {
            continue;
        }
        out.push((xf, size.abs() * 0.5));
    }
    out
}

pub struct Solved {
    pub status: u32,
    pub waypoints: Vec<LPathWaypoint>,
}

fn usable(f: &Mesh, agent: &Agent, i: usize, k: usize) -> bool {
    let n = &f.cells(i)[k];
    if n.clear + 1e-3 < agent.radius {
        return false;
    }
    agent.costs.is_empty() || !agent.costs.get(f.label(i, n)).is_some_and(|c| !c.is_finite())
}

fn node_cost(f: &Mesh, agent: &Agent, i: usize, n: &Node) -> f32 {
    if agent.costs.is_empty() { return 1.0; }
    agent.costs.get(f.label(i, n)).copied().unwrap_or(1.0).max(0.0)
}

/// The surface below (or just above) p that the request snaps to: the
/// usable node nearest p within a few cells (any standable one in the
/// start's own column first, as Studio keeps the start's x, z).
fn snap(f: &Mesh, agent: &Agent, p: Vec3) -> Option<(usize, usize)> {
    if !p.is_finite() || p.abs().max_element() >= (1 << 23) as f32 { return None; }
    let (cx, cz) = f.cell_of(p);
    let reach = (agent.radius + 4.0).ceil() as i64;
    let mut best: Option<((usize, usize), f32)> = None;
    for dz in -reach..=reach {
        for dx in -reach..=reach {
            let Some(i) = f.index(cx + dx, cz + dz) else { continue };
            for (k, n) in f.cells(i).iter().enumerate() {
                if n.h > p.y + agent.height || n.h < p.y - SNAP_BELOW || !usable(f, agent, i, k) {
                    continue;
                }
                let c = f.center(cx + dx, cz + dz);
                let d = Vec2::new(c.x - p.x, c.y - p.z).length() + (n.h - p.y).max(0.0) * 0.5 + (p.y - n.h).max(0.0) * 0.05;
                if best.is_none_or(|b| d < b.1) {
                    best = Some(((i, k), d));
                }
            }
        }
    }
    best.map(|b| b.0)
}

/// Standing height at p's column nearest `h` (any surface, not eroded).
fn ground(f: &Mesh, p: Vec2, h: f32) -> Option<f32> {
    let (cx, cz) = f.cell_of(Vec3::new(p.x, 0.0, p.y));
    let i = f.index(cx, cz)?;
    let offset = p - f.center(cx, cz);
    f.cells(i).iter().map(|n| n.h + n.gradient.dot(offset)).min_by(|a, b| (a - h).abs().total_cmp(&(b - h).abs()))
}

// Round outwards so small changes in endpoint height reuse the same tiles.
fn height_range(lo: f32, hi: f32) -> (f32, f32) {
    let band = 2.0 * tiles::SIDE as f32;
    ((lo / band).floor() * band, (hi / band).ceil() * band)
}

fn valid_request(start: Vec3, finish: Vec3, agent: &Agent) -> bool {
    start.is_finite() && finish.is_finite() && start.distance(finish) <= MAX_REQUEST
        && start.abs().max(finish.abs()).max_element() < (1 << 23) as f32
        && agent.radius <= tiles::MAX_RADIUS && agent.height.is_finite()
}

fn request_field(start: Vec3, finish: Vec3) -> (Vec2, Vec2, f32, f32) {
    let d = Vec2::new(finish.x - start.x, finish.z - start.z).length();
    let margin = 48.0 + d * 0.25;
    let lo = Vec2::new(start.x.min(finish.x), start.z.min(finish.z)) - Vec2::splat(margin);
    let hi = Vec2::new(start.x.max(finish.x), start.z.max(finish.z)) + Vec2::splat(margin);
    let (ylo, yhi) = height_range(start.y.min(finish.y) - SNAP_BELOW - 64.0, start.y.max(finish.y) + 96.0);
    (lo, hi, ylo, yhi)
}

/// Include the halo of every touched tile in both the spatial query and
/// the document snapshot. Otherwise a wall in the halo can disappear.
fn near_box(lo: Vec2, hi: Vec2, ylo: f32, yhi: f32, agent: &Agent) -> (Vec3, Vec3) {
    let (lo, hi) = tiles::bounds(lo, hi, agent);
    (Vec3::new(lo.x, ylo, lo.y) - Vec3::splat(NAV_NEAR_PAD), Vec3::new(hi.x, yhi, hi.y) + Vec3::splat(NAV_NEAR_PAD))
}

pub fn solve(doc: &Document, agent: &Agent, start: Vec3, finish: Vec3) -> Solved {
    solve_in(doc, &NavWorld::default(), agent, start, finish)
}

pub fn solve_in(doc: &Document, world: &NavWorld, agent: &Agent, start: Vec3, finish: Vec3) -> Solved {
    NavInput::gather(doc, world, agent, start, finish).solve()
}

/// A path request with everything it reads from the place, taken on the
/// main thread; `solve` needs no document, so the search runs on a worker
/// while the calling script yields (Studio's ComputeAsync).
pub struct NavInput {
    agent: Agent,
    start: Vec3,
    finish: Vec3,
    field: FieldInput,
    links: Vec<(Link, bool)>,
    trusses: Vec<(Xform, Vec3)>,
}

impl NavInput {
    pub fn gather(doc: &Document, world: &NavWorld, agent: &Agent, start: Vec3, finish: Vec3) -> NavInput {
        if !valid_request(start, finish, agent) {
            return NavInput {
                agent: agent.clone(), start, finish, links: Vec::new(), trusses: Vec::new(),
                field: FieldInput { obs: Vec::new(), modifiers: Vec::new(), labels: Vec::new(), voxels: None },
            };
        }
        let (lo, hi, ..) = request_field(start, finish);
        let (lo, hi) = tiles::bounds(lo, hi, agent);
        let climb = agent.can_climb && agent.costs.get("Climb").copied().unwrap_or(1.0).is_finite();
        NavInput {
            agent: agent.clone(),
            start,
            finish,
            field: FieldInput::gather(doc, world, lo, hi),
            links: links(doc),
            trusses: if climb { trusses(doc, lo, hi) } else { Vec::new() },
        }
    }

    pub fn solve(self) -> Solved {
        solve_gathered(&self)
    }
}

fn solve_gathered(input: &NavInput) -> Solved {
    let (agent, start, finish) = (&input.agent, input.start, input.finish);
    let fail = Solved { status: S_NO_PATH, waypoints: Vec::new() };
    if !valid_request(start, finish, agent) { return fail; }
    let (lo, hi, ylo, yhi) = request_field(start, finish);
    let f = Mesh::new(&input.field, lo, hi, ylo, yhi, agent);
    let Some(s) = snap(&f, agent, start) else { return fail };
    let Some(g) = snap(&f, agent, finish) else { return fail };

    // Links snapped onto the field.
    let all_links = &input.links;
    let mut link_edges: HashMap<(usize, usize), Vec<((usize, usize), usize)>> = HashMap::new();
    for (li, (l, bi)) in all_links.iter().enumerate() {
        if let (Some(a), Some(b)) = (snap(&f, agent, l.a), snap(&f, agent, l.b)) {
            link_edges.entry(a).or_default().push((b, li));
            if *bi {
                link_edges.entry(b).or_default().push((a, li));
            }
        }
    }

    // TrussPart climbs (AgentCanClimb): usable ground at the truss's foot
    // to usable ground at its top, both ways. Studio's waypoint for it is
    // Action Custom, Label "Climb", at the truss top on the approach side.
    let climb_cost = agent.costs.get("Climb").copied().unwrap_or(1.0);
    let mut climb_edges: HashMap<(usize, usize), Vec<((usize, usize), usize)>> = HashMap::new();
    let mut climb_points: Vec<Vec3> = Vec::new();
    if agent.can_climb && climb_cost.is_finite() {
        for &(xf, half) in &input.trusses {
            let ext = xf.rot.x_axis.abs() * half.x + xf.rot.y_axis.abs() * half.y + xf.rot.z_axis.abs() * half.z;
            let (bottom, top) = (xf.pos.y - ext.y, xf.pos.y + ext.y);
            let foot = Vec2::new(ext.x, ext.z).max_element();
            let near = |h_lo: f32, h_hi: f32, reach: f32| -> Vec<(usize, usize)> {
                let mut out = Vec::new();
                let (cx, cz) = f.cell_of(xf.pos);
                let n = reach.ceil() as i64 + 1;
                for dz in -n..=n {
                    for dx in -n..=n {
                        let Some(i) = f.index(cx + dx, cz + dz) else { continue };
                        let c = f.center(cx + dx, cz + dz);
                        let d = Vec2::new((c.x - xf.pos.x).abs() - ext.x, (c.y - xf.pos.z).abs() - ext.z).max(Vec2::ZERO).length();
                        if d > reach {
                            continue;
                        }
                        for (k, nd) in f.cells(i).iter().enumerate() {
                            if nd.h >= h_lo && nd.h <= h_hi && usable(&f, agent, i, k) {
                                out.push((i, k));
                            }
                        }
                    }
                }
                out
            };
            let reach = agent.radius + 1.5;
            let feet = near(bottom - STEP, bottom + STEP * 2.0, reach);
            let tops = near(top - STEP * 1.5, top + STEP, reach + foot);
            if feet.is_empty() || tops.is_empty() {
                continue;
            }
            for a in &feet {
                let ap = f.center((a.0 % f.nx) as i64, (a.0 / f.nx) as i64);
                let toward = (ap - Vec2::new(xf.pos.x, xf.pos.z)).normalize_or_zero() * 0.5;
                let up = Vec3::new(xf.pos.x + toward.x, top, xf.pos.z + toward.y);
                let down = Vec3::new(xf.pos.x + toward.x, bottom, xf.pos.z + toward.y);
                for b in &tops {
                    climb_points.push(up);
                    climb_edges.entry(*a).or_default().push((*b, climb_points.len() - 1));
                    climb_points.push(down);
                    climb_edges.entry(*b).or_default().push((*a, climb_points.len() - 1));
                }
            }
        }
    }

    // A* over (cell, surface).
    let pos = |(i, k): (usize, usize)| -> Vec3 {
        let c = f.center((i % f.nx) as i64, (i / f.nx) as i64);
        Vec3::new(c.x, f.cells(i)[k].h, c.y)
    };
    let goal = pos(g);
    let mut best: rustc_hash::FxHashMap<(usize, usize), (f32, (usize, usize), Edge)> = Default::default();
    let mut heap = BinaryHeap::new();
    best.insert(s, (0.0, s, Edge::Walk));
    // Octile distance matches the 8-way walking graph. Discounted
    // surfaces and links can make a cheaper route away from the goal.
    let min_cost = agent.costs.values().copied().fold(1.0f32, f32::min).max(0.0);
    let estimate = |to| {
        let d = (pos(to) - goal).abs();
        let horizontal = if link_edges.is_empty() && climb_edges.is_empty() {
            d.x.max(d.z) + d.x.min(d.z) * (std::f32::consts::SQRT_2 - 1.0)
        } else {
            Vec2::new(d.x, d.z).length()
        };
        horizontal * min_cost
    };
    // A clear, unweighted walk is already the result of string pulling.
    // Check the requested endpoints, since their sub-cell offsets can
    // put the line on the opposite side of a corner from the cell centres.
    let a = Vec3::new(start.x, pos(s).y, start.z);
    let b = Vec3::new(finish.x, goal.y, finish.z);
    // A coordinate exactly on a cell boundary can snap to either side.
    // Only use the shortcut if the actual point also has a usable floor.
    let on_floor = |p: Vec3| {
        let (x, z) = f.cell_of(p);
        f.index(x, z).is_some_and(|i| f.cells(i).iter().enumerate().any(|(k, n)| n.h == p.y && usable(&f, agent, i, k)))
    };
    let mut found = agent.costs.is_empty() && link_edges.is_empty() && climb_edges.is_empty()
        && on_floor(a) && on_floor(b)
        && line_clear(&f, agent, a, b, 0.0);
    if found {
        best.insert(g, (a.distance(b), s, Edge::Walk));
    } else {
        heap.push(HeapItem { f: -estimate(s), node: s });
    }
    let mut closest = (s, pos(s).distance(goal));
    let mut expanded = 0usize;
    while let Some(HeapItem { node, f: score }) = heap.pop() {
        let gcost = best[&node].0;
        if -score > gcost + estimate(node) { continue; }
        if node == g {
            found = true;
            break;
        }
        expanded += 1;
        if expanded > 2_000_000 || f.bytes.get() > 128 << 20 {
            break;
        }
        let here = pos(node);
        let hd = here.distance(goal);
        if hd < closest.1 {
            closest = (node, hd);
        }
        let (i, k) = node;
        let (ix, iz) = ((i % f.nx) as i64, (i / f.nx) as i64);
        let from = &f.cells(i)[k];
        let h = from.h;
        let mut relax = |to: (usize, usize), cost: f32, e: Edge, heap: &mut BinaryHeap<HeapItem>| {
            let ng = gcost + cost;
            if best.get(&to).is_none_or(|b| ng < b.0) {
                best.insert(to, (ng, node, e));
                heap.push(HeapItem { f: -(ng + estimate(to)), node: to });
            }
        };
        for (dx, dz) in DIRS {
            let Some(to) = f.neighbor(ix, iz, dx, dz, from) else { continue };
            if !usable(&f, agent, to.0, to.1) {
                continue;
            }
            if dx != 0 && dz != 0 {
                // No corner cutting.
                let a = f.neighbor(ix, iz, dx, 0, from).is_some_and(|n| usable(&f, agent, n.0, n.1));
                let b = f.neighbor(ix, iz, 0, dz, from).is_some_and(|n| usable(&f, agent, n.0, n.1));
                if !(a && b) {
                    continue;
                }
            }
            let w = (dx as f32).hypot(dz as f32) + (f.cells(to.0)[to.1].h - h).abs();
            let c = node_cost(&f, agent, to.0, &f.cells(to.0)[to.1]);
            relax(to, w * c, Edge::Walk, &mut heap);
        }
        let jump_cost = agent.costs.get("Jump").copied().unwrap_or(1.0);
        if agent.can_jump && jump_cost.is_finite() {
            // Jump links over low obstacles to the next usable surface, and
            // drops off ledges (Studio: up to ~100 studs; both "Jump").
            let kmax = (agent.radius * 2.0 + 6.0).ceil() as i64;
            for (dx, dz) in DIRS {
                let mut crossed = false;
                for k2 in 1..=kmax {
                    let (jx, jz) = (ix + dx * k2, iz + dz * k2);
                    let Some(j) = f.index(jx, jz) else { break };
                    let level = f.neighbor(jx - dx, jz - dz, dx, dz, from);
                    if let Some((_, l)) = level {
                        let n = &f.cells(j)[l];
                        // A forbidden floor is not a gap. Neither it nor a
                        // narrow corridor can be bypassed by a jump edge.
                        if !node_cost(&f, agent, j, n).is_finite() { break; }
                        if n.clear + 1e-3 >= agent.radius && !crossed { break; }
                    } else {
                        crossed = true;
                    }
                    // The best landing in this column: level (after an
                    // obstacle), up to the jump height, else the highest
                    // surface below within the drop.
                    let land = f.cells(j)
                        .iter()
                        .enumerate()
                        .filter(|(l, n)| n.h <= h + JUMP && n.h >= h - MAX_DROP && usable(&f, agent, j, *l))
                        .filter(|(_, n)| crossed || n.h < h - STEP || n.h > h + STEP)
                        .max_by(|a, b| {
                            // Prefer the surface nearest the agent's height.
                            (b.1.h - h).abs().total_cmp(&(a.1.h - h).abs())
                        })
                        .map(|(l, _)| (j, l));
                    if let Some(to) = land {
                        let th = f.cells(to.0)[to.1].h;
                        let w = (dx as f32).hypot(dz as f32) * k2 as f32 + (h - th).max(0.0) * 0.25;
                        let c = node_cost(&f, agent, to.0, &f.cells(to.0)[to.1]);
                        relax(to, w * c + 2.0 * jump_cost.max(0.0), Edge::Jump, &mut heap);
                        break;
                    }
                    // The column in between: anything above the jump height
                    // or no headroom over it stops the jump.
                    if f.jump_blocked(jx, jz, h, agent) { break; }
                }
            }
        }
        if let Some(cs) = climb_edges.get(&node) {
            for (to, ci) in cs.clone() {
                let rise = (f.cells(to.0)[to.1].h - h).abs();
                relax(to, rise * climb_cost.max(0.0) + 1.0, Edge::Climb(ci), &mut heap);
            }
        }
        if let Some(ls) = link_edges.get(&node) {
            for (to, li) in ls.clone() {
                let l = &all_links[li].0;
                let w = l.a.distance(l.b);
                let c = agent.costs.get(&l.label).copied().unwrap_or(1.0);
                if c.is_finite() {
                    relax(to, w * c.max(0.0), Edge::Link(li), &mut heap);
                }
            }
        }
    }
    let (end, status) = if found {
        (g, S_SUCCESS)
    } else if agent.partial && closest.0 != s {
        (closest.0, S_CLOSEST_NO_PATH)
    } else {
        return fail;
    };

    // Back to a node list with the edge used to reach each.
    let mut chain: Vec<((usize, usize), Edge)> = Vec::new();
    let mut at = end;
    loop {
        let (_, prev, e) = best[&at];
        chain.push((at, e));
        if at == s {
            break;
        }
        at = prev;
    }
    chain.reverse();

    // Exact ends: the start's / finish's own x, z on their surface.
    let start_pos = {
        let h = f.cells(s.0)[s.1].h;
        let gh = ground(&f, Vec2::new(start.x, start.z), h).filter(|y| (y - h).abs() <= STEP).unwrap_or(h);
        Vec3::new(start.x, gh, start.z)
    };
    let end_pos = if status == S_SUCCESS {
        let h = f.cells(end.0)[end.1].h;
        let gh = ground(&f, Vec2::new(finish.x, finish.z), h).filter(|y| (y - h).abs() <= STEP).unwrap_or(h);
        Vec3::new(finish.x, gh, finish.z)
    } else {
        pos(end)
    };

    // Runs of walk edges, split at jumps / links.
    let mut runs: Vec<(Vec<Vec3>, Edge)> = Vec::new();
    let mut cur: Vec<Vec3> = vec![start_pos];
    for (idx, (n, e)) in chain.iter().enumerate().skip(1) {
        let p = if idx == chain.len() - 1 { end_pos } else { pos(*n) };
        match e {
            Edge::Walk => cur.push(p),
            other => {
                runs.push((std::mem::take(&mut cur), *other));
                // A climb's waypoint is on the truss; walking on starts there.
                if let Edge::Climb(ci) = other {
                    cur.push(climb_points[*ci]);
                }
                cur.push(p);
            }
        }
    }
    if chain.len() == 1 {
        cur.push(end_pos);
    }
    runs.push((cur, Edge::Walk));

    let label_at = |p: Vec3| -> String {
        let (cx, cz) = f.cell_of(p);
        f.index(cx, cz)
            .and_then(|i| f.cells(i).iter().min_by(|a, b| (a.h - p.y).abs().total_cmp(&(b.h - p.y).abs()))
                .map(|n| f.label(i, n).to_string()))
            .unwrap_or_default()
    };
    let mut wps: Vec<LPathWaypoint> = Vec::new();
    let spacing = if agent.spacing.is_finite() && agent.spacing > 0.0 { agent.spacing } else { f32::INFINITY };
    let n_runs = runs.len();
    for (ri, (pts, edge_after)) in runs.iter().enumerate() {
        let after_climb = ri > 0 && matches!(runs[ri - 1].1, Edge::Climb(_));
        let corners = string_pull(&f, agent, pts, if after_climb { agent.radius + 2.0 } else { 0.0 });
        for (ci, c) in corners.iter().enumerate() {
            // The first point of a run after a jump / link is that jump's
            // landing, already emitted.
            if ci == 0 && ri > 0 {
                continue;
            }
            wps.push(LPathWaypoint { pos: *c, action: 0, label: label_at(*c) });
            if let Some(next) = corners.get(ci + 1) {
                let seg = *next - *c;
                let len = Vec2::new(seg.x, seg.z).length();
                let mut t = spacing;
                while t < len - 1e-3 {
                    let q = *c + seg * (t / len);
                    let y = ground(&f, Vec2::new(q.x, q.z), q.y).filter(|y| (y - q.y).abs() <= STEP * 2.0).unwrap_or(q.y);
                    let q = Vec3::new(q.x, y, q.z);
                    wps.push(LPathWaypoint { pos: q, action: 0, label: label_at(q) });
                    t += spacing;
                }
            }
        }
        if ri + 1 < n_runs {
            let landing = runs[ri + 1].0[0];
            match edge_after {
                Edge::Jump => wps.push(LPathWaypoint { pos: landing, action: 1, label: "Jump".into() }),
                Edge::Link(li) => wps.push(LPathWaypoint { pos: landing, action: 2, label: all_links[*li].0.label.clone() }),
                Edge::Climb(_) => wps.push(LPathWaypoint { pos: landing, action: 2, label: "Climb".into() }),
                Edge::Walk => {}
            }
        }
    }
    Solved { status, waypoints: wps }
}

/// Walk every grid boundary along the segment, including both flanks at
/// a corner. Half-cell samples can miss a thin sliver of an expensive or
/// blocked cell. Keep cost transitions selected by the search.
fn line_clear(f: &Mesh, agent: &Agent, a: Vec3, b: Vec3, relax: f32) -> bool {
    let (mut x, mut z) = f.cell_of(a);
    let (ex, ez) = f.cell_of(b);
    let Some(i) = f.index(x, z) else { return false };
    let Some(mut from) = f.cells(i).iter().min_by(|p, q| (p.h - a.y).abs().total_cmp(&(q.h - a.y).abs())) else { return false };
    let cost = node_cost(f, agent, i, from);
    let dir = Vec2::new(b.x - a.x, b.z - a.z);
    let (sx, sz) = ((ex - x).signum(), (ez - z).signum());
    let distance = dir.length();
    let origin = Vec2::new(a.x, a.z) - f.origin;
    let allowed = |(j, k): (usize, usize)| {
        usable(f, agent, j, k) && (agent.costs.is_empty() || node_cost(f, agent, j, &f.cells(j)[k]) == cost)
    };
    while (x, z) != (ex, ez) {
        let tx = if x == ex { f32::INFINITY } else { ((x + i64::from(sx > 0)) as f32 - origin.x) / dir.x };
        let tz = if z == ez { f32::INFINITY } else { ((z + i64::from(sz > 0)) as f32 - origin.y) / dir.y };
        let dx = if tx <= tz { sx } else { 0 };
        let dz = if tz <= tx { sz } else { 0 };
        let Some(next) = f.neighbor(x, z, dx, dz, from) else { return false };
        if relax <= 0.0 || tx.min(tz) * distance > relax {
            if !allowed(next) { return false; }
            if dx != 0 && dz != 0 && !(f.neighbor(x, z, dx, 0, from).is_some_and(allowed)
                && f.neighbor(x, z, 0, dz, from).is_some_and(allowed)) { return false; }
        }
        from = &f.cells(next.0)[next.1];
        // Retain corners at crests and valleys. Otherwise the interpolated
        // waypoints can hang above a floor or cut through a hill.
        let t = tx.min(tz);
        let offset = origin + dir * t - delta(x + dx, z + dz) - Vec2::splat(0.5);
        if (from.h + from.gradient.dot(offset) - (a.y + (b.y - a.y) * t)).abs() > STEP { return false; }
        x += dx;
        z += dz;
    }
    (from.h - b.y).abs() <= STEP
}

fn string_pull(f: &Mesh, agent: &Agent, pts: &[Vec3], relax_first: f32) -> Vec<Vec3> {
    if pts.len() <= 2 {
        return pts.to_vec();
    }
    let mut out = vec![pts[0]];
    let mut anchor = 0;
    while anchor < pts.len() - 1 {
        let mut far = anchor + 1;
        let clear = |j| line_clear(f, agent, pts[anchor], pts[j], if anchor == 0 { relax_first } else { 0.0 });
        let end = pts.len() - 1;
        if end > far && clear(end) {
            far = end;
        } else if end - anchor <= tiles::SIDE as usize {
            // On a short bend check every candidate, including ones that
            // come back into view beyond an intervening corner.
            if let Some(j) = (anchor + 2..end).rev().find(|&j| clear(j)) { far = j; }
        } else {
            // Avoid repeatedly tracing thousands of overlapping segments
            // on long routes. Only accept a shortcut we actually walked.
            let mut blocked = end;
            while blocked > far + 1 {
                let mid = (far + blocked) / 2;
                if clear(mid) { far = mid; } else { blocked = mid; }
            }
        }
        out.push(pts[far]);
        anchor = far;
    }
    out
}

/// CheckOcclusionAsync: the first waypoint after `start` (1-based) that is
/// now obstructed, or -1.
fn occlusion_field(data: &PathData) -> (Vec2, Vec2, f32, f32) {
    let w = &data.waypoints;
    let mut lo = Vec2::splat(f32::MAX);
    let mut hi = Vec2::splat(f32::MIN);
    let (mut ylo, mut yhi) = (f32::MAX, f32::MIN);
    for p in w {
        lo = lo.min(Vec2::new(p.pos.x, p.pos.z));
        hi = hi.max(Vec2::new(p.pos.x, p.pos.z));
        ylo = ylo.min(p.pos.y);
        yhi = yhi.max(p.pos.y);
    }
    let pad = data.agent.radius + 2.0;
    let lo = lo - Vec2::splat(pad);
    let hi = hi + Vec2::splat(pad);
    let (ylo, yhi) = height_range(ylo - SNAP_BELOW - 64.0, yhi + 96.0);
    (lo, hi, ylo, yhi)
}

/// The world near a computed path's re-check field (runtime_ext.rs).
fn occlusion_world(lua: &Lua, data: &PathData) -> mlua::Result<NavWorld> {
    if data.waypoints.is_empty() {
        return Ok(NavWorld::default());
    }
    let (lo, hi, ylo, yhi) = occlusion_field(data);
    let (a, b) = near_box(lo, hi, ylo, yhi, &data.agent);
    crate::runtime::ext::nav_world(lua, a, b)
}

fn occlusion(doc: &Document, world: &NavWorld, data: &PathData, start: usize) -> i64 {
    let w = &data.waypoints;
    if w.is_empty() {
        return -1;
    }
    let (lo, hi, ylo, yhi) = occlusion_field(data);
    let (a, b) = tiles::bounds(lo, hi, &data.agent);
    let input = FieldInput::gather(doc, world, a, b);
    let f = Mesh::new(&input, lo, hi, ylo, yhi, &data.agent);
    for (i, p) in w.iter().enumerate().skip(start) {
        if f.obstructed(p.pos, &data.agent) {
            return i as i64 + 1;
        }
    }
    -1
}

// ------------------------------------------------------------ Lua surface

pub const METHODS: &[(&str, &str)] = &[
    ("CreatePath", "PathfindingService"),
    ("GetWaypoints", "Path"),
    ("GetPointCoordinates", "Path"),
];

pub const LUA_METHODS: &[(&str, &str)] = &[
    ("FindPathAsync", "PathfindingService"),
    ("ComputeRawPathAsync", "PathfindingService"),
    ("ComputeSmoothPathAsync", "PathfindingService"),
    ("ComputeAsync", "Path"),
    ("CheckOcclusionAsync", "Path"),
];

pub const EVENTS: &[(&str, &str)] = &[("Blocked", "Path"), ("Unblocked", "Path")];

fn arg(args: &MultiValue, i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Nil)
}

fn leading_number(text: &[u8]) -> Option<f64> {
    // Adapted from roblox-engine-emulator (lua/convert.rs leading_number).
    let start = text.iter().position(|b| !matches!(b, b' ' | b'\t'..=b'\r'))?;
    let text = &text[start..];
    let sign = usize::from(matches!(text.first(), Some(b'+' | b'-')));
    let body = &text[sign..];
    let starts = |w: &[u8]| body.len() >= w.len() && body[..w.len()].eq_ignore_ascii_case(w);
    let val = if starts(b"inf") {
        f64::INFINITY
    } else if starts(b"nan") {
        f64::NAN
    } else if starts(b"0x") && body.get(2).is_some_and(u8::is_ascii_hexdigit) {
        body[2..]
            .iter()
            .map_while(|b| (*b as char).to_digit(16))
            .fold(0.0, |sum, d| sum * 16.0 + f64::from(d))
    } else {
        let digits = |from: usize| body[from..].iter().take_while(|b| b.is_ascii_digit()).count();
        let whole = digits(0);
        let point = usize::from(body.get(whole) == Some(&b'.'));
        let frac = if point == 1 { digits(whole + 1) } else { 0 };
        if whole + frac == 0 {
            return None;
        }
        let mut end = whole + point + frac;
        if matches!(body.get(end), Some(b'e' | b'E')) {
            let exp = end + 1 + usize::from(matches!(body.get(end + 1), Some(b'+' | b'-')));
            let cnt = if exp <= body.len() { digits(exp) } else { 0 };
            if cnt > 0 {
                end = exp + cnt;
            }
        }
        std::str::from_utf8(&body[..end]).ok()?.parse::<f64>().ok()?
    };
    Some(if sign == 1 && text[0] == b'-' { -val } else { val })
}

fn cast_float(v: &Value) -> mlua::Result<Option<f32>> {
    match v {
        Value::Nil => Ok(None),
        Value::Number(n) => Ok(Some(*n as f32)),
        Value::Integer(n) => Ok(Some(*n as f32)),
        Value::Boolean(b) => Ok(Some(if *b { 1.0 } else { 0.0 })),
        Value::String(s) => match leading_number(&s.as_bytes()) {
            Some(n) => Ok(Some(n as f32)),
            None => Err(rt_err("Unable to cast string to float")),
        },
        other => Err(rt_err(format!(
            "Unable to cast {} to float",
            crate::runtime::ext::cast_type_name(other)
        ))),
    }
}

fn cast_bool(v: &Value) -> mlua::Result<Option<bool>> {
    match v {
        Value::Nil => Ok(None),
        Value::Boolean(b) => Ok(Some(*b)),
        Value::Number(n) => Ok(Some(*n != 0.0)),
        Value::Integer(n) => Ok(Some(*n != 0)),
        Value::String(s) if s.as_bytes().eq_ignore_ascii_case(b"true") => Ok(Some(true)),
        Value::String(s) if s.as_bytes().eq_ignore_ascii_case(b"false") => Ok(Some(false)),
        other => Err(rt_err(format!(
            "Unable to cast {} to bool",
            crate::runtime::ext::cast_type_name(other)
        ))),
    }
}

fn cast_int(v: &Value) -> mlua::Result<i32> {
    match v {
        Value::Nil => Err(rt_err("Argument 1 missing or nil")),
        Value::Number(n) => Ok(*n as i32),
        Value::Integer(n) => Ok(*n as i32),
        Value::Boolean(b) => Ok(i32::from(*b)),
        Value::String(s) => {
            let ok = s.to_str().ok().and_then(|t| {
                if t.contains('+') {
                    return None;
                }
                t.trim_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']).parse::<i32>().ok()
            });
            ok.ok_or_else(|| rt_err("Unable to cast string to int"))
        }
        other => Err(rt_err(format!(
            "Unable to cast {} to int",
            crate::runtime::ext::cast_type_name(other)
        ))),
    }
}

fn cast_dict<'a>(v: &'a Value) -> mlua::Result<&'a mlua::Table> {
    match v {
        Value::Table(t) if t.raw_len() == 0 => Ok(t),
        other => Err(rt_err(format!(
            "Unable to cast {} to Dictionary",
            crate::runtime::ext::cast_type_name(other)
        ))),
    }
}

fn agent_of(lua: &Lua, v: &Value) -> mlua::Result<Agent> {
    // Adapted from roblox-engine-emulator (services/pathfinding.rs check_parameters).
    let mut a = Agent::default();
    if matches!(v, Value::Nil) {
        return Ok(a);
    }
    let t = cast_dict(v)?;
    let _ = crate::runtime::table_copy::capture_value(lua, v, 2)?;
    let entry = |name: &str| -> mlua::Result<Option<Value>> {
        let val: Value = t.raw_get(name)?;
        Ok((!matches!(val, Value::Nil)).then_some(val))
    };
    // CreatePath ignores unknown slope options. MaxSlopeAngle
    // belongs to Humanoid. Unknown dictionary keys stay unexamined.
    if let Some(val) = entry("AgentCanJump")? {
        if let Some(x) = cast_bool(&val)? { a.can_jump = x; }
    }
    if let Some(val) = entry("AgentCanClimb")? {
        if let Some(x) = cast_bool(&val)? { a.can_climb = x; }
    }
    if let Some(val) = entry("PathSettings")? {
        let ps = cast_dict(&val)?;
        let partial: Value = ps.raw_get("SupportPartialPath")?;
        if !matches!(partial, Value::Nil) {
            if let Some(x) = cast_bool(&partial)? { a.partial = x; }
        }
    }
    if let Some(val) = entry("AgentRadius")? {
        if let Some(x) = cast_float(&val)? { a.radius = x.max(0.0); }
    }
    if let Some(val) = entry("AgentHeight")? {
        if let Some(x) = cast_float(&val)? { a.height = x.max(0.0); }
    }
    if let Some(val) = entry("Costs")? {
        let c = cast_dict(&val)?;
        let mut wrong: Option<String> = None;
        for pair in c.pairs::<Value, Value>() {
            let (k, pv) = pair?;
            let key_str = match &k {
                Value::String(s) => String::from_utf8_lossy(&s.as_bytes()).into_owned(),
                Value::Number(n) => format!("{}", n.trunc() as i64),
                Value::Integer(n) => n.to_string(),
                Value::Vector(v) => format!(
                    "<Vector3> ({}, {}, {})",
                    crate::runtime::ext::cast_number_text(v.x() as f64),
                    crate::runtime::ext::cast_number_text(v.y() as f64),
                    crate::runtime::ext::cast_number_text(v.z() as f64),
                ),
                Value::UserData(_) => {
                    if let Some(e) = ud_of::<LEnumItem>(&k) {
                        format!("<token> (Enum.{}.{})", e.enum_type, e.name)
                    } else if let Some(r) = opt_inst(&k) {
                        let name = world(lua)
                            .ok()
                            .and_then(|w| w.d().dom.get_by_ref(r).map(|i| i.name.clone()))
                            .unwrap_or_default();
                        format!("<Instance> ({name})")
                    } else {
                        String::new()
                    }
                }
                _ => String::new(),
            };
            match &pv {
                Value::Number(n) => { a.costs.insert(key_str, *n as f32); }
                Value::Integer(n) => { a.costs.insert(key_str, *n as f32); }
                Value::Boolean(b) => { a.costs.insert(key_str, if *b { 1.0 } else { 0.0 }); }
                _ => {
                    if wrong.as_ref().is_none_or(|held| key_str < *held) {
                        wrong = Some(key_str);
                    }
                }
            }
        }
        if let Some(bad) = wrong {
            return Err(rt_err(format!("The cost for {bad} should be a number.")));
        }
    }
    if let Some(val) = entry("WaypointSpacing")? {
        if let Some(x) = cast_float(&val)? { a.spacing = x; }
    }
    Ok(a)
}

fn new_path(lua: &Lua, agent: Agent) -> mlua::Result<Ref> {
    let r = crate::runtime::ext::create_any(lua, "Path")?;
    if let Some(i) = world(lua)?.dm().dom.get_by_ref_mut(r) {
        i.name = "Instance".to_string();
    }
    paths(lua, |p| {
        p.insert(r, PathData { agent, status: S_NO_PATH, waypoints: Vec::new(), blocked: None, checked_rev: 0, next_check: 0.0 })
    });
    Ok(r)
}

fn v3(v: &Value) -> Option<Vec3> {
    ud_of::<LVector3>(v).map(|v| v.0)
}

fn cast_vec3_arg(v: &Value, idx: usize) -> mlua::Result<Vec3> {
    if matches!(v, Value::Nil) {
        return Err(rt_err(format!("Argument {idx} missing or nil")));
    }
    if let Some(vec) = v3(v) {
        return Ok(vec);
    }
    if let Value::String(s) = v {
        let bytes = s.as_bytes();
        let mut parts = bytes.split(|b| matches!(b, b',' | b';')).map(|p| leading_number(p).unwrap_or(0.0) as f32);
        if let (Some(x), Some(y), Some(z)) = (parts.next(), parts.next(), parts.next()) {
            return Ok(Vec3::new(x, y, z));
        }
    }
    Err(rt_err(format!(
        "Unable to cast {} to Vector3",
        crate::runtime::ext::cast_type_name(v)
    )))
}

/// Starts a path request (`finish_job` lands it): the request's id.
fn compute(lua: &Lua, r: Ref, start: Vec3, finish: Vec3) -> mlua::Result<u64> {
    let agent = paths(lua, |p| p.get(&r).map(|d| d.agent.clone())).unwrap_or_default();
    if start.distance(finish) > MAX_REQUEST {
        paths(lua, |p| {
            if let Some(d) = p.get_mut(&r) {
                d.status = S_NO_PATH;
                d.waypoints.clear();
            }
        });
        return Err(rt_err("PathfindingService: path request is too long."));
    }
    let near = if !valid_request(start, finish, &agent) { NavWorld::default() } else {
        let (lo, hi, ylo, yhi) = request_field(start, finish);
        let (a, b) = near_box(lo, hi, ylo, yhi, &agent);
        crate::runtime::ext::nav_world(lua, a, b)?
    };
    // The place is read here, on the main thread; the field and the
    // search run on a worker while the calling script yields.
    let (input, rev) = {
        let w = world(lua)?;
        let d = w.d();
        (NavInput::gather(d, &near, &agent, start, finish), d.revision)
    };
    let (tx, rx) = std::sync::mpsc::channel();
    path_pool(Box::new(move || {
        #[cfg(test)]
        SOLVED_OFF_MAIN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = tx.send(input.solve());
    }));
    let id = jobs(lua, |j| {
        j.next += 1;
        let id = j.next;
        j.live.insert(id, Job { path: r, rev, rx });
        j.latest.insert(r, id);
        id
    });
    Ok(id)
}

type PathTask = Box<dyn FnOnce() + Send>;

/// The path search workers: `PATH_WORKERS` threads taking requests in the
/// order they were made (a bot's ring of probes doesn't start nine threads
/// against the physics workers). A request is run here if none can start.
fn path_pool(task: PathTask) {
    const PATH_WORKERS: usize = 2;
    static POOL: std::sync::OnceLock<Option<std::sync::Mutex<std::sync::mpsc::Sender<PathTask>>>> = std::sync::OnceLock::new();
    let pool = POOL.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<PathTask>();
        let rx = std::sync::Arc::new(std::sync::Mutex::new(rx));
        let mut started = 0;
        for i in 0..PATH_WORKERS {
            let rx = rx.clone();
            let ok = std::thread::Builder::new()
                .name(format!("rustudio-path-{i}"))
                .spawn(move || loop {
                    let next = rx.lock().ok().and_then(|r| r.recv().ok());
                    match next {
                        Some(t) => {
                            let _p = rustudio_core::profiler::scope("path_compute", rustudio_core::profiler::Cat::Pathfinding);
                            t()
                        }
                        None => break,
                    }
                })
                .is_ok();
            started += ok as usize;
        }
        (started > 0).then(|| std::sync::Mutex::new(tx))
    });
    let mut task = task;
    if let Some(Ok(tx)) = pool.as_ref().map(|p| p.lock()) {
        match tx.send(task) {
            Ok(()) => return,
            Err(e) => task = e.0,
        }
    }
    task();
}

/// Requests solved on a worker thread (tests).
#[cfg(test)]
pub(crate) static SOLVED_OFF_MAIN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A path request on a worker (`compute`).
struct Job {
    path: Ref,
    /// The document revision the inputs were read at.
    rev: u64,
    rx: std::sync::mpsc::Receiver<Solved>,
}

#[derive(Default)]
struct Jobs {
    next: u64,
    live: HashMap<u64, Job>,
    /// Each path's newest request: an older one finishing later is dropped.
    latest: HashMap<Ref, u64>,
    /// The scripts waiting on a request, in the order they asked.
    parked: Vec<(u64, mlua::Thread)>,
    /// Frames counted by `due_parked`, for its cadence.
    frame: u64,
}

/// How many frames apart the waiting requests resume (REE
/// pathfinding_compute "in a row": one call after another takes 4 to 8
/// frames; "at any frame": a call made at any frame 1 to 3 at least, 5 to
/// 9 at most).
const RESUME_EVERY: u64 = 6;

/// The threads whose requests resume this frame, in the order they asked:
/// every `RESUME_EVERY` frames, after Heartbeat and before the frame's
/// legacy wait() resumptions (REE pathfinding_compute "frame 8 ... before
/// wait true ... time true"; "together": a frame's calls resume together).
pub fn due_parked(lua: &Lua) -> Vec<mlua::Thread> {
    let ids = jobs(lua, |j| {
        j.frame += 1;
        if j.parked.is_empty() || j.frame % RESUME_EVERY != 0 {
            return Vec::new();
        }
        std::mem::take(&mut j.parked)
    });
    let mut due = Vec::with_capacity(ids.len());
    for (id, th) in ids {
        if finish_job(lua, id) {
            due.push(th);
        } else {
            jobs(lua, |j| j.parked.push((id, th)));
        }
    }
    due
}

/// Drops parked pathfinding waiter threads whose owning script has been stopped.
pub fn retain_parked(lua: &Lua, mut keep: impl FnMut(&mlua::Thread) -> bool) {
    let parked = match lua.app_data_mut::<Jobs>() {
        Some(mut j) if !j.parked.is_empty() => std::mem::take(&mut j.parked),
        _ => return,
    };
    let kept: Vec<_> = parked.into_iter().filter(|(_, th)| keep(th)).collect();
    if let Some(mut j) = lua.app_data_mut::<Jobs>() {
        let mut newly_parked = std::mem::take(&mut j.parked);
        j.parked = kept;
        j.parked.append(&mut newly_parked);
    }
}

fn jobs<R>(lua: &Lua, f: impl FnOnce(&mut Jobs) -> R) -> R {
    if lua.app_data_ref::<Jobs>().is_none() {
        lua.set_app_data(Jobs::default());
    }
    let mut g = lua.app_data_mut::<Jobs>().expect("path jobs");
    f(&mut g)
}

/// Whether request `id` is done, its result now on its path (a worker's
/// result is taken as it is there; under --fixed-dt it is waited for, so a
/// replay resumes the script on the same frame however busy the machine).
fn finish_job(lua: &Lua, id: u64) -> bool {
    let Some(job) = jobs(lua, |j| j.live.remove(&id)) else { return true };
    // (The engine's own tests step back to back: they wait too.)
    let got = if cfg!(test) {
        job.rx.recv().map_err(|_| std::sync::mpsc::TryRecvError::Disconnected)
    } else {
        rustudio_core::sim_clock::job_recv(&job.rx)
    };
    let solved = match got {
        Ok(s) => s,
        Err(std::sync::mpsc::TryRecvError::Empty) => {
            jobs(lua, |j| j.live.insert(id, job));
            return false;
        }
        Err(std::sync::mpsc::TryRecvError::Disconnected) => Solved { status: S_NO_PATH, waypoints: Vec::new() },
    };
    let newest = jobs(lua, |j| {
        let newest = j.latest.get(&job.path) == Some(&id);
        if newest {
            j.latest.remove(&job.path);
        }
        newest
    });
    if newest {
        paths(lua, |p| {
            if let Some(d) = p.get_mut(&job.path) {
                d.status = solved.status;
                d.waypoints = solved.waypoints;
                d.blocked = None;
                d.checked_rev = job.rev;
            }
        });
    }
    true
}

fn one(v: Value) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_iter([v]))
}

pub fn call(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    if !METHODS.iter().any(|(m, _)| *m == name) {
        return None;
    }
    let class = world(lua).ok()?.d().class_of(this)?;
    Some((|| match (class.as_str(), name) {
        ("PathfindingService", "CreatePath") => {
            let a = agent_of(lua, &arg(args, 1))?;
            one(inst_value(lua, new_path(lua, a)?)?)
        }
        ("Path", "GetWaypoints") => {
            let w = paths(lua, |p| p.get(&this).map(|d| d.waypoints.clone())).unwrap_or_default();
            let t = lua.create_table()?;
            for (i, x) in w.into_iter().enumerate() {
                t.raw_set(i + 1, x)?;
            }
            one(Value::Table(t))
        }
        ("Path", "GetPointCoordinates") => {
            let w = paths(lua, |p| p.get(&this).map(|d| d.waypoints.clone())).unwrap_or_default();
            let t = lua.create_table()?;
            for (i, x) in w.into_iter().enumerate() {
                t.raw_set(i + 1, LVector3(x.pos))?;
            }
            one(Value::Table(t))
        }
        _ => Ok(MultiValue::new()),
    })())
}

pub fn prop_get(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    if class == "Path" && key == "Status" {
        let s = paths(lua, |p| p.get(&r).map(|d| d.status)).unwrap_or(S_NO_PATH);
        let item = LEnumItem::from_value("PathStatus", s).ok_or_else(|| rt_err("PathStatus"))?;
        return Ok(Some(enum_value(lua, item)?));
    }
    Ok(None)
}

/// `__geo_nav(name, self, ...)`: the yielding methods' work (the Luau side
/// yields a frame after it, as Studio's resume on a later step).
fn nav_call(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    match name {
        "FindPathAsync" | "ComputeRawPathAsync" | "ComputeSmoothPathAsync" => {
            if name != "FindPathAsync" {
                let _ = cast_float(&arg(args, 2))?.ok_or_else(|| rt_err("Argument 3 missing or nil"))?;
            }
            let e = cast_vec3_arg(&arg(args, 1), 2)?;
            let s = cast_vec3_arg(&arg(args, 0), 1)?;
            if s.distance(e) > MAX_REQUEST {
                return Err(rt_err("PathfindingService: path request is too long."));
            }
            let r = new_path(lua, Agent::default())?;
            let id = compute(lua, r, s, e)?;
            Ok(MultiValue::from_iter([Value::Number(id as f64), inst_value(lua, r)?]))
        }
        "ComputeAsync" => {
            let e = cast_vec3_arg(&arg(args, 1), 2)?;
            let s = cast_vec3_arg(&arg(args, 0), 1)?;
            if s.distance(e) > MAX_REQUEST {
                return Err(rt_err("PathfindingService: path request is too long."));
            }
            let id = compute(lua, this, s, e)?;
            Ok(MultiValue::from_iter([Value::Number(id as f64)]))
        }
        "CheckOcclusionAsync" => {
            let start = cast_int(&arg(args, 0))?;
            let data = paths(lua, |p| p.get(&this).cloned());
            let Some(data) = data.filter(|d| !d.waypoints.is_empty()) else {
                return Ok(MultiValue::from_iter([Value::Boolean(false), Value::Number(-1.0)]));
            };
            if start < 1 || start as usize > data.waypoints.len() {
                return Err(rt_err("Start point value is invalid"));
            }
            let near = occlusion_world(lua, &data)?;
            let w = world(lua)?;
            let v = occlusion(w.d(), &near, &data, start as usize);
            Ok(MultiValue::from_iter([Value::Boolean(false), Value::Number(v as f64)]))
        }
        _ => Ok(MultiValue::new()),
    }
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    let g = lua.globals();
    let pw = lua.create_table()?;
    pw.set(
        "new",
        lua.create_function(|lua, (p, a, l): (Value, Value, Value)| {
            // Studio: nil is the origin, anything else must be a Vector3.
            let pos = match (&p, v3(&p)) {
                (_, Some(v)) => v,
                (Value::Nil, None) => Vec3::ZERO,
                (other, None) => {
                    return Err(crate::cmeta::located(format!(
                        "invalid argument #1 to 'new' (Vector3 expected, got {})",
                        crate::cmeta::type_name(other)
                    )))
                }
            };
            let action = ud_of::<LEnumItem>(&a).filter(|e| e.enum_type == "PathWaypointAction").map(|e| e.value).unwrap_or(0);
            let label = match l {
                Value::String(s) => s.to_str()?.to_string(),
                _ => String::new(),
            };
            lua.create_userdata(LPathWaypoint { pos, action, label })
        })?,
    )?;
    g.set("PathWaypoint", pw)?;
    g.set(
        "__geo_nav_park",
        lua.create_function(|lua, (id, th): (f64, mlua::Thread)| {
            jobs(lua, |j| j.parked.push((id as u64, th)));
            Ok(())
        })?,
    )?;
    g.set(
        "__geo_nav",
        lua.create_function(|lua, (name, this, rest): (String, Value, MultiValue)| {
            let r = match &this {
                Value::UserData(_) => opt_inst(&this),
                _ => None,
            }
            .ok_or_else(|| rt_err(format!("Expected ':' not '.' calling member function {name}")))?;
            // (true, results…) or (false, Studio's message) for the Luau side.
            Ok(match nav_call(lua, &name, r, &rest) {
                Ok(v) => std::iter::once(Value::Boolean(true)).chain(v).collect::<MultiValue>(),
                Err(e) => MultiValue::from_iter([Value::Boolean(false), Value::String(lua.create_string(super::plain_error(&e))?)]),
            })
        })?,
    )?;
    lua.load(
        r#"
local M = __rs_lua_methods
local nav = __geo_nav
local park = __geo_nav_park
-- (true, request id or false, results…): only the calling script waits
-- for a request's search on its worker.
for _, name in {"FindPathAsync", "ComputeRawPathAsync", "ComputeSmoothPathAsync", "ComputeAsync", "CheckOcclusionAsync"} do
    M[name] = function(self, ...)
        local r = table.pack(nav(name, self, ...))
        if not r[1] then error(r[2], 0) end
        local job = r[2]
        if not job then
            return table.unpack(r, 3, r.n)
        end
        if not coroutine.isyieldable() then
            error("thread is not yieldable", 0)
        end
        park(job, coroutine.running())
        repeat until coroutine.yield() == true
        return table.unpack(r, 3, r.n)
    end
end
"#,
    )
    .set_name("geometry_nav")
    .exec()?;
    Ok(())
}

/// Blocked / Unblocked: computed paths are re-checked (every half second,
/// when the world changed) and fire on a change of their first obstructed
/// waypoint.
pub fn step(lua: &Lua, _dt: f64) -> mlua::Result<()> {
    // Requests whose script is gone (or not yet back) land here too.
    let live: Vec<u64> = jobs(lua, |j| j.live.keys().copied().collect());
    for id in live {
        finish_job(lua, id);
    }
    let (rev, clock) = {
        let w = world(lua)?;
        (w.d().revision, w.time)
    };
    let due: Vec<(Ref, PathData)> = paths(lua, |p| {
        p.iter()
            .filter(|(_, d)| d.status == S_SUCCESS && !d.waypoints.is_empty() && d.checked_rev != rev && d.next_check <= clock)
            .map(|(r, d)| (*r, d.clone()))
            .take(8)
            .collect()
    });
    for (r, d) in due {
        let exists = world(lua)?.d().exists(r);
        if !exists {
            paths(lua, |p| p.remove(&r));
            continue;
        }
        let near = occlusion_world(lua, &d)?;
        let occ = {
            let w = world(lua)?;
            occlusion(w.d(), &near, &d, 0)
        };
        let now_blocked = (occ > 0).then_some(occ as usize);
        paths(lua, |p| {
            if let Some(x) = p.get_mut(&r) {
                x.checked_rev = rev;
                x.next_check = clock + 0.5;
                x.blocked = now_blocked.or(x.blocked.filter(|_| false));
            }
        });
        match (d.blocked, now_blocked) {
            (None, Some(i)) => world(lua)?.fire(r, "Blocked", vec![Value::Number(i as f64)]),
            (Some(i), None) => world(lua)?.fire(r, "Unblocked", vec![Value::Number(i as f64)]),
            (Some(a), Some(b)) if a != b => {
                world(lua)?.fire(r, "Unblocked", vec![Value::Number(a as f64)]);
                world(lua)?.fire(r, "Blocked", vec![Value::Number(b as f64)]);
            }
            _ => {}
        }
    }
    Ok(())
}
