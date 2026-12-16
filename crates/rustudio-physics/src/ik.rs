//! Studio Physical Dragger IK solver (`Workspace:IKMoveTo` / `IKDragger`).
//!
//! matched to Studio (`IKDragger`,
//! `IKDragger`, `IKDragger`, `stepIk`, `setIKConfig`):
//! - Rigid assemblies are built from enabled rigid joints (`Weld`, `WeldConstraint`,
//!   `Motor6D`, `RigidConstraint`, `Snap`, `Glue`, kinematic `AnimationConstraint`)
//!   plus temporary movement welds uniting the dragged selection.
//! - Mechanisms are connected components of unanchored assemblies linked by
//!   geometric/limit constraints (`HingeConstraint`, `BallSocketConstraint`,
//!   `PrismaticConstraint`, `CylindricalConstraint`, `SlidingBallConstraint`,
//!   `UniversalConstraint`, `PlaneConstraint`, `RodConstraint`, `RopeConstraint`,
//!   `SpringConstraint` limits, `TorsionSpringConstraint` limits, `Rotate*`).
//! - `move_to` attaches `PosIK` (`BallInSocket`, `floor_p = 1/t_stiff - 1`) and
//!   `RotIK` (`Orientation`, `floor_p = 1/r_stiff - 1`) between the dragged
//!   assembly's handle frame and the world target, runs `IK_STEP_ITERS` (16)
//!   outer position-lane solves through Studio's `DualBatch` with `setIKConfig`
//!   parameters, and with `collisions = true` dynamically expands the active
//!   mechanism set to include any unanchored mechanism contacted by an active
//!   part (`Enum.IKCollisionsMode.IncludeContactedMechanisms`).

use std::collections::HashMap;

use glam::{Mat3, Quat, Vec3};
use rapier3d::{parry, prelude as rp};
use rbx_dom_weak::types::{Ref, Variant};
use rustc_hash::{FxHashMap, FxHashSet};

use rustudio_core::attachment::in_part;
use rustudio_core::body::{attachment_part, is_rigid_joint_inst, joint_enabled, joint_frames, joint_parts};
use rustudio_core::collision_groups;
use rustudio_core::doc::{self, enum_u32, Document};
use rustudio_core::math::Xform;
use rustudio_core::mech::IK_STEP_ITERS;
use rustudio_core::terrain;

use crate::physics_mesh;
use crate::query_shapes;
use crate::solver::body::NONE;
use crate::solver::dual::{ctype, BodyRec, ConnSrc, DualBatch, LevelCfg, MassRec};
use crate::solver::joints::dual_rows::{self, Orient};
use crate::solver::joints::instance::{Class, CylAngular, Desc, End, Inst};
use crate::solver::joints::{Ctx, JointCfg, Kind, Pose, Rec, MAX_ROWS};
use crate::solver::mass;
use crate::solver::narrow;
use crate::solver::rows::contact_rows_dual;

/// Position-lane mass exponent (DUAL §0.5, matches `solver::dual::POSITION_MASS_EXPONENT`).
const POSITION_MASS_EXPONENT: f32 = 0.3;

const XF_ID: Xform = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };

#[inline]
fn xf_mul(a: &Xform, b: &Xform) -> Xform {
    Xform { pos: a.apply(b.pos), rot: a.rot * b.rot }
}

fn cframe_of(doc: &Document, r: Ref) -> Xform {
    match doc.prop(r, "CFrame") {
        Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
        _ => XF_ID,
    }
}

fn size_of(doc: &Document, r: Ref) -> Vec3 {
    match doc.prop(r, "Size") {
        Some(Variant::Vector3(v)) => Vec3::new(v.x, v.y, v.z),
        _ => Vec3::ONE,
    }
}

/// Contact proximity margin for IK collision detection (studs).
const IK_CONTACT_MARGIN: f32 = 0.02;
/// Maximum collision substep length relative to minimum dragged part dimension.
const IK_SUBSTEP_MIN: f32 = 0.25;
const IK_SUBSTEP_MAX: f32 = 1.0;
const IK_MAX_SUBSTEPS: usize = 48;

#[derive(Clone)]
struct PartGeom {
    r: Ref,
    asm: usize,
    /// Part CFrame relative to its assembly frame (`asm.pose.inv() * part_cf`).
    rel: Xform,
    size: Vec3,
    /// `query_shapes::{BOX, BALL, CYLINDER, WEDGE, CORNER_WEDGE}`.
    kind: u8,
    can_collide: bool,
    /// `(membership, filter)` bitmasks from `CollisionGroups::bits`.
    group_bits: (u32, u32),
    /// Optional `PhysicalConfigData` convex/triangle pieces in part-local space (scaled to `size`).
    mesh_pieces: Vec<rp::SharedShape>,
    /// Parry shape + local rotation offset (for Cylinder / MeshPart fallback).
    parry_shape: rp::SharedShape,
    parry_off: Mat3,
}

impl PartGeom {
    #[inline]
    fn world_xf(&self, asm_pose: &Xform) -> Xform {
        xf_mul(asm_pose, &self.rel)
    }

    #[inline]
    fn world_aabb(&self, xf: &Xform) -> (Vec3, Vec3) {
        let h = self.size * 0.5;
        let rx = xf.rot.x_axis.abs() * h.x + xf.rot.y_axis.abs() * h.y + xf.rot.z_axis.abs() * h.z;
        let pad = Vec3::splat(IK_CONTACT_MARGIN);
        (xf.pos - rx - pad, xf.pos + rx + pad)
    }

    fn narrow_shape(&self, xf: &Xform) -> Option<narrow::Shape> {
        if !self.mesh_pieces.is_empty() {
            return None;
        }
        let (class, mesh, radius) = match self.kind {
            query_shapes::BOX => (narrow::CLASS_BLOCK, narrow::MESH_BLOCK, 0.0),
            query_shapes::BALL => (narrow::CLASS_BALL, narrow::MESH_BLOCK, (self.size * 0.5).min_element().max(0.025)),
            query_shapes::WEDGE => (narrow::CLASS_POLY, narrow::MESH_WEDGE, 0.0),
            query_shapes::CORNER_WEDGE => (narrow::CLASS_POLY, narrow::MESH_CORNER, 0.0),
            _ => return None,
        };
        let q = Quat::from_mat3(&xf.rot).normalize();
        let h = Vec3::new(self.size.x.max(0.05) * 0.5, self.size.y.max(0.05) * 0.5, self.size.z.max(0.05) * 0.5);
        Some(narrow::Shape {
            class,
            mesh,
            size: self.size,
            h,
            radius,
            f: narrow::Frame::from_pose(q, xf.pos),
        })
    }
}

struct Assembly {
    anchored: bool,
    /// Current world pose (origin at assembly CoM, rotation initially identity).
    pose: Xform,
    inv_mass: f32,
    inv_inertia_local: Mat3,
    parts: Vec<usize>,
    mech: usize,
    moved: bool,
}

struct IkConstraint {
    asm_a: u32,
    asm_b: u32,
    inst: Inst,
}

#[derive(Clone, Copy)]
struct IkContact {
    asm_a: u32,
    asm_b: u32,
    p: Vec3,
    n: Vec3,
    sep: f32,
}

/// Persistent Studio IK dragger session for Physical Freeform, Move, and Rotate drags.
pub struct IkDragger {
    assemblies: Vec<Assembly>,
    parts: Vec<PartGeom>,
    constraints: Vec<IkConstraint>,
    no_collide: FxHashSet<(Ref, Ref)>,
    dragged_asm: usize,
    orig_handle: Xform,
    handle_rel: Xform,
    min_dragged_dim: f32,
    /// Mechanisms currently active in the IK solve (expands on contact).
    active_mechs: FxHashSet<usize>,
    /// Original CFrames of all parts belonging to assemblies that could move or have moved.
    orig_cframes: FxHashMap<Ref, Xform>,
    /// Reusable Studio DualBatch.
    batch: DualBatch,
    /// Optional terrain voxels and per-chunk triangle cache for solid terrain collisions.
    terrain: Option<terrain::Voxels>,
    terrain_tris: HashMap<[i32; 3], Vec<[Vec3; 3]>>,
}

struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        Self { parent: (0..n).collect() }
    }
    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }
    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            self.parent[rb] = ra;
        }
    }
}

fn rv(v: Vec3) -> rp::Vector {
    rp::Vector::new(v.x, v.y, v.z)
}

fn gv(v: rp::Vector) -> Vec3 {
    Vec3::new(v.x, v.y, v.z)
}

fn parry_pose(xf: &Xform, off: Mat3) -> rp::Pose {
    let q = Quat::from_mat3(&(xf.rot * off)).normalize();
    rp::Pose::from_parts(rv(xf.pos), rp::Rotation::from_xyzw(q.x, q.y, q.z, q.w))
}

fn build_parry_shape(kind: u8, size: Vec3) -> (rp::SharedShape, Mat3) {
    let h = (size * 0.5).max(Vec3::splat(1e-4));
    match kind {
        query_shapes::BALL => (rp::SharedShape::ball(h.min_element()), Mat3::IDENTITY),
        query_shapes::CYLINDER => (
            rp::SharedShape::cylinder(h.x, h.y.min(h.z)),
            Mat3::from_rotation_z(-std::f32::consts::FRAC_PI_2),
        ),
        query_shapes::WEDGE => {
            let pts: Vec<rp::Vector> = [
                [-1.0, -1.0, -1.0],
                [1.0, -1.0, -1.0],
                [1.0, -1.0, 1.0],
                [-1.0, -1.0, 1.0],
                [-1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
            ]
            .iter()
            .map(|p| rv(Vec3::from(*p) * h))
            .collect();
            (
                rp::SharedShape::convex_hull(&pts).unwrap_or_else(|| rp::SharedShape::cuboid(h.x, h.y, h.z)),
                Mat3::IDENTITY,
            )
        }
        query_shapes::CORNER_WEDGE => {
            let pts: Vec<rp::Vector> = [
                [-1.0, -1.0, -1.0],
                [1.0, -1.0, -1.0],
                [1.0, -1.0, 1.0],
                [-1.0, -1.0, 1.0],
                [1.0, 1.0, -1.0],
            ]
            .iter()
            .map(|p| rv(Vec3::from(*p) * h))
            .collect();
            (
                rp::SharedShape::convex_hull(&pts).unwrap_or_else(|| rp::SharedShape::cuboid(h.x, h.y, h.z)),
                Mat3::IDENTITY,
            )
        }
        _ => (rp::SharedShape::cuboid(h.x, h.y, h.z), Mat3::IDENTITY),
    }
}

fn part_mesh_pieces(doc: &Document, r: Ref, size: Vec3) -> Vec<rp::SharedShape> {
    let Some((physics_mesh::Geometry::Pieces(_), id)) = physics_mesh::of_part_id(doc, r) else {
        return Vec::new();
    };
    let init = match doc.prop(r, "InitialSize") {
        Some(Variant::Vector3(v)) if v.x > 1e-4 && v.y > 1e-4 && v.z > 1e-4 => Vec3::new(v.x, v.y, v.z),
        _ => size.max(Vec3::splat(1e-4)),
    };
    let scale = size / init;
    physics_mesh::shapes(id, scale, size)
        .map(|s| (*s).clone())
        .unwrap_or_default()
}

fn part_density(doc: &Document, r: Ref) -> f32 {
    if let Some(Variant::PhysicalProperties(rbx_dom_weak::types::PhysicalProperties::Custom(p))) = doc.prop(r, "CustomPhysicalProperties") {
        if p.density().is_finite() && p.density() > 0.0 {
            return p.density();
        }
    }
    // Material density fallback (Plastic = 0.7).
    0.7
}

fn mass_shape_of(kind: u8) -> u8 {
    match kind {
        query_shapes::BALL => mass::BALL,
        query_shapes::CYLINDER => mass::CYLINDER,
        query_shapes::WEDGE => mass::WEDGE,
        query_shapes::CORNER_WEDGE => mass::CORNER_WEDGE,
        _ => mass::BLOCK,
    }
}

fn num(doc: &Document, r: Ref, name: &str, default: f32) -> f32 {
    match doc.prop(r, name) {
        Some(Variant::Float32(v)) if !v.is_nan() => v,
        Some(Variant::Float64(v)) if !v.is_nan() => v as f32,
        Some(Variant::Int32(v)) => v as f32,
        Some(Variant::Int64(v)) => v as f32,
        _ => default,
    }
}

fn bool_prop(doc: &Document, r: Ref, name: &str, default: bool) -> bool {
    match doc.prop(r, name) {
        Some(Variant::Bool(b)) => b,
        _ => default,
    }
}

/// Dual solver configuration parameters for IK drags.
fn ik_level_cfg() -> LevelCfg {
    let mut cfg = LevelCfg::new(1, 1.0 / 240.0, 0.0);
    cfg.sweeps = 200;
    cfg.sweeps_pre = 100;
    cfg.slop_max = 0.01;
    cfg.slop_min = 0.01;
    cfg.slop_spin = 1e-4;
    cfg.c_v = f32::from_bits(0x3f7fbe77); // 0.999
    cfg.c_p = f32::from_bits(0x3f7fbe77); // 0.999
    cfg.ang_factor = 0.3;
    cfg.warm = false;
    cfg.store = false;
    cfg.comp_v = 1e-5;
    cfg.comp_p = 1e-5;
    cfg.sor = true;
    cfg.sor_p = false;
    cfg
}

/// Joint configuration overrides for IK drags.
fn ik_joint_cfg(max_lin: f32, orient_max_deg: f32) -> JointCfg {
    let mut jcfg = JointCfg::for_level(1);
    jcfg.slop = 0.01;
    jcfg.max_ang = orient_max_deg;
    jcfg.orient_max = orient_max_deg;
    jcfg.orient_frac = 0.85;
    jcfg.max_lin = max_lin;
    jcfg.lin_frac = 1.0;
    jcfg.midpoint_lever = false;
    jcfg.warm_start = false;
    jcfg.adapt_scale_v = false;
    jcfg.adapt_scale_p = false;
    jcfg.compliance_v = 1e-5;
    jcfg.compliance_p = 1e-5;
    jcfg
}

fn connector_is_ik_geometric(kind: &Kind) -> bool {
    matches!(
        kind,
        Kind::BallInSocket { .. }
            | Kind::Align2Axes(_)
            | Kind::Orient(_)
            | Kind::BallOnAxis(_)
            | Kind::Perp2Axes(_)
            | Kind::Plane { .. }
            | Kind::Rod(_)
            | Kind::Sphere(_)
            | Kind::Cone(_)
            | Kind::Twist(_)
            | Kind::PosCones(_)
            | Kind::AlignAxisToChord(_)
    )
}

impl IkDragger {
    /// Initialize a Studio IK drag session for `selected` BaseParts with handle at `custom_center`.
    pub fn new(doc: &Document, selected: &[Ref], custom_center: Vec3) -> Self {
        let terrain = terrain::Voxels::from_dom(&doc.dom).and_then(Result::ok);
        Self::with_terrain(doc, selected, custom_center, terrain)
    }

    /// Same as `new`, taking an optional pre-decoded `terrain::Voxels`.
    pub fn with_terrain(
        doc: &Document,
        selected: &[Ref],
        custom_center: Vec3,
        terrain: Option<terrain::Voxels>,
    ) -> Self {
        let groups = collision_groups::shared_from_place(doc)
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();

        let mut all_parts: Vec<Ref> = Vec::new();
        let mut part_index: FxHashMap<Ref, usize> = FxHashMap::default();
        let mut rigid_edges: Vec<(Ref, Ref)> = Vec::new();
        let mut no_collide: FxHashSet<(Ref, Ref)> = FxHashSet::default();
        let mut constraint_refs: Vec<Ref> = Vec::new();

        if let Some(ws) = doc.workspace() {
            let mut stack = vec![ws];
            while let Some(r) = stack.pop() {
                let Some(inst) = doc.dom.get_by_ref(r) else { continue };
                let class = inst.class.as_str();
                if doc::is_a(class, "BasePart") && class != "Terrain" {
                    let idx = all_parts.len();
                    all_parts.push(r);
                    part_index.insert(r, idx);
                } else if class == "NoCollisionConstraint" {
                    if joint_enabled(doc, r) {
                        if let Some((p0, p1)) = joint_parts(doc, r) {
                            no_collide.insert((p0, p1));
                            no_collide.insert((p1, p0));
                        }
                    }
                } else if is_rigid_joint_inst(doc, r) {
                    if joint_enabled(doc, r) {
                        if let Some((p0, p1)) = joint_parts(doc, r) {
                            rigid_edges.push((p0, p1));
                        }
                    }
                } else if matches!(
                    class,
                    "HingeConstraint"
                        | "BallSocketConstraint"
                        | "PrismaticConstraint"
                        | "CylindricalConstraint"
                        | "SlidingBallConstraint"
                        | "UniversalConstraint"
                        | "PlaneConstraint"
                        | "Plane"
                        | "RodConstraint"
                        | "RopeConstraint"
                        | "SpringConstraint"
                        | "TorsionSpringConstraint"
                        | "Rotate"
                        | "RotateV"
                        | "RotateP"
                ) {
                    if joint_enabled(doc, r) {
                        constraint_refs.push(r);
                    }
                }
                stack.extend_from_slice(inst.children());
            }
        }

        // Union-Find for rigid assemblies: rigid joints + selection movement welds.
        let mut uf = UnionFind::new(all_parts.len());
        for (p0, p1) in rigid_edges {
            if let (Some(&i0), Some(&i1)) = (part_index.get(&p0), part_index.get(&p1)) {
                uf.union(i0, i1);
            }
        }
        let mut first_sel_part: Option<usize> = None;
        let mut min_dragged_dim = f32::INFINITY;
        for &r in selected {
            if let Some(&idx) = part_index.get(&r) {
                let sz = size_of(doc, r);
                min_dragged_dim = min_dragged_dim.min(sz.min_element());
                if let Some(first) = first_sel_part {
                    uf.union(first, idx);
                } else {
                    first_sel_part = Some(idx);
                }
            }
        }
        if !min_dragged_dim.is_finite() || min_dragged_dim <= 0.0 {
            min_dragged_dim = 1.0;
        }

        // Group parts into assemblies.
        let mut root_to_asm: FxHashMap<usize, usize> = FxHashMap::default();
        let mut asm_part_lists: Vec<Vec<usize>> = Vec::new();
        for idx in 0..all_parts.len() {
            let root = uf.find(idx);
            let asm_id = *root_to_asm.entry(root).or_insert_with(|| {
                let id = asm_part_lists.len();
                asm_part_lists.push(Vec::new());
                id
            });
            asm_part_lists[asm_id].push(idx);
        }

        let mut assemblies: Vec<Assembly> = Vec::with_capacity(asm_part_lists.len());
        let mut parts: Vec<PartGeom> = Vec::with_capacity(all_parts.len());
        let mut orig_cframes: FxHashMap<Ref, Xform> = FxHashMap::default();

        // Build placeholder parts array first so indices match `all_parts`.
        let mut raw_parts: Vec<(Ref, Xform, Vec3, u8, bool, bool, bool, (u32, u32), f32)> = Vec::with_capacity(all_parts.len());
        for &r in &all_parts {
            let cf = cframe_of(doc, r);
            let size = size_of(doc, r).max(Vec3::splat(0.05));
            let class = doc.class_of(r).map(|c| c.to_string()).unwrap_or_default();
            let kind = query_shapes::kind_of(doc, r, &class);
            let anchored = bool_prop(doc, r, "Anchored", false);
            let can_collide = bool_prop(doc, r, "CanCollide", true);
            let massless = bool_prop(doc, r, "Massless", false);
            let gname = match doc.prop(r, "CollisionGroup") {
                Some(Variant::String(s)) => s,
                _ => collision_groups::DEFAULT.to_string(),
            };
            let group_bits = groups.bits(&gname);
            let density = part_density(doc, r);
            orig_cframes.insert(r, cf);
            raw_parts.push((r, cf, size, kind, anchored, can_collide, massless, group_bits, density));
        }

        // Compute mass, CoM, and inertia per assembly.
        let mut part_to_asm = vec![0usize; all_parts.len()];
        for (asm_id, plist) in asm_part_lists.iter().enumerate() {
            let mut anchored = false;
            let mut total_mass = 0.0f32;
            let mut com_acc = Vec3::ZERO;
            let mut pms = Vec::with_capacity(plist.len());
            for &pi in plist {
                part_to_asm[pi] = asm_id;
                let (_, cf, size, kind, p_anc, _, massless, _, density) = raw_parts[pi];
                if p_anc {
                    anchored = true;
                }
                let pm = mass::part(mass_shape_of(kind), size, density);
                if !massless && pm.mass > 0.0 {
                    let c_world = cf.pos + cf.rot * pm.com;
                    total_mass += pm.mass;
                    com_acc += c_world * pm.mass;
                }
                pms.push((pi, pm, massless));
            }
            let com_world = if total_mass > 1e-6 {
                com_acc / total_mass
            } else {
                // All massless: average part positions, give PartDragMover-scale fallback mass.
                let sum: Vec3 = plist.iter().map(|&pi| raw_parts[pi].1.pos).sum();
                sum / (plist.len().max(1) as f32)
            };
            let pose = Xform { pos: com_world, rot: Mat3::IDENTITY };
            let (inv_mass, inv_inertia_local) = if anchored {
                (0.0, Mat3::ZERO)
            } else if total_mass <= 1e-6 {
                (100.0, Mat3::from_diagonal(Vec3::splat(100.0)))
            } else {
                let mut inertia = Mat3::ZERO;
                for &(pi, pm, massless) in &pms {
                    if massless || pm.mass <= 0.0 {
                        continue;
                    }
                    let cf = raw_parts[pi].1;
                    let c_world = cf.pos + cf.rot * pm.com;
                    let r_vec = c_world - com_world;
                    let i_world = cf.rot * pm.inertia() * cf.rot.transpose();
                    let r2 = r_vec.length_squared();
                    let outer = Mat3::from_cols(r_vec * r_vec.x, r_vec * r_vec.y, r_vec * r_vec.z);
                    let shift = (Mat3::IDENTITY * r2 - outer) * pm.mass;
                    inertia += i_world + shift;
                }
                // Guard against near-singular inertia tensors.
                let eps = 1e-4;
                inertia.x_axis.x = inertia.x_axis.x.max(eps);
                inertia.y_axis.y = inertia.y_axis.y.max(eps);
                inertia.z_axis.z = inertia.z_axis.z.max(eps);
                let inv_i = inertia.inverse();
                let inv_i = if inv_i.is_finite() { inv_i } else { Mat3::from_diagonal(Vec3::splat(1.0 / total_mass)) };
                (1.0 / total_mass, inv_i)
            };
            assemblies.push(Assembly {
                anchored,
                pose,
                inv_mass,
                inv_inertia_local,
                parts: plist.clone(),
                mech: asm_id,
                moved: false,
            });
        }

        // Build PartGeom entries.
        for (pi, (r, cf, size, kind, _, can_collide, _, group_bits, _)) in raw_parts.into_iter().enumerate() {
            let asm_id = part_to_asm[pi];
            let asm_pose = assemblies[asm_id].pose;
            let rel = xf_mul(&asm_pose.inverse(), &cf);
            let mesh_pieces = if can_collide { part_mesh_pieces(doc, r, size) } else { Vec::new() };
            let (parry_shape, parry_off) = build_parry_shape(kind, size);
            parts.push(PartGeom {
                r,
                asm: asm_id,
                rel,
                size,
                kind,
                can_collide,
                group_bits,
                mesh_pieces,
                parry_shape,
                parry_off,
            });
        }

        // Build non-rigid geometric/limit constraints and Mechanism Union-Find.
        let mut mech_uf = UnionFind::new(assemblies.len());
        let mut constraints: Vec<IkConstraint> = Vec::new();
        let mut next_key = 1u64;
        for cr in constraint_refs {
            if let Some(ikc) = build_ik_constraint(doc, cr, &part_index, &part_to_asm, &assemblies, &mut next_key) {
                if ikc.asm_a != NONE && ikc.asm_b != NONE {
                    mech_uf.union(ikc.asm_a as usize, ikc.asm_b as usize);
                }
                constraints.push(ikc);
            }
        }
        for i in 0..assemblies.len() {
            assemblies[i].mech = mech_uf.find(i);
        }

        let dragged_asm = first_sel_part.map(|pi| part_to_asm[pi]).unwrap_or(0);
        let orig_handle = Xform { pos: custom_center, rot: Mat3::IDENTITY };
        let handle_rel = if let Some(asm) = assemblies.get(dragged_asm) {
            xf_mul(&asm.pose.inverse(), &orig_handle)
        } else {
            XF_ID
        };

        let mut active_mechs = FxHashSet::default();
        if let Some(asm) = assemblies.get(dragged_asm) {
            if !asm.anchored {
                active_mechs.insert(asm.mech);
            }
        }

        Self {
            assemblies,
            parts,
            constraints,
            no_collide,
            dragged_asm,
            orig_handle,
            handle_rel,
            min_dragged_dim,
            active_mechs,
            orig_cframes,
            batch: DualBatch::default(),
            terrain,
            terrain_tris: HashMap::new(),
        }
    }

    pub fn is_anchored(&self) -> bool {
        self.assemblies.get(self.dragged_asm).map_or(true, |a| a.anchored)
    }

    pub fn original_cframes(&self) -> &FxHashMap<Ref, Xform> {
        &self.orig_cframes
    }

    /// One AnimationClipEditor IKMoveTo update. No collision substeps. Use
    /// the level-one orientation limits, independent of the freeform dragger.
    pub fn move_clip_to(
        &mut self,
        target_delta: Xform,
        translate_stiffness: f32,
        rotate_stiffness: f32,
    ) -> Vec<(Ref, Xform)> {
        if self.is_anchored() {
            return Vec::new();
        }
        let mut cfg = ik_level_cfg();
        cfg.ang_factor = rustudio_core::mech::CLIP_IK_ANGULAR_FACTOR;
        let base = JointCfg::for_level(1);
        let mut joints = ik_joint_cfg(f32::INFINITY, base.max_ang);
        joints.orient_max = base.orient_max;
        joints.orient_frac = base.orient_frac;
        self.solve_iterations(
            xf_mul(&target_delta, &self.orig_handle), translate_stiffness,
            rotate_stiffness, false, IK_STEP_ITERS, cfg, joints,
        );
        self.collect_moved_parts()
    }

    /// Solve IK toward `target_delta` applied to `orig_handle`, returning
    /// `(achieved_delta, moved_parts)` where `moved_parts` lists every part whose
    /// assembly has moved from its initial pose.
    pub fn move_to(
        &mut self,
        target_delta: Xform,
        translate_stiffness: f32,
        rotate_stiffness: f32,
        collisions: bool,
    ) -> (Xform, Vec<(Ref, Xform)>) {
        if self.assemblies.is_empty() || self.is_anchored() {
            return (XF_ID, Vec::new());
        }

        let final_target = xf_mul(&target_delta, &self.orig_handle);
        let cur_handle = xf_mul(&self.assemblies[self.dragged_asm].pose, &self.handle_rel);
        let dist = (final_target.pos - cur_handle.pos).length();
        let q0 = Quat::from_mat3(&cur_handle.rot).normalize();
        let q1 = Quat::from_mat3(&final_target.rot).normalize();
        let ang_dist = q0.angle_between(q1);

        // Zero-delta fast path: avoid running compliance iterations when the
        // target hasn't moved, preventing spurious solver drift / `moved = true`.
        if dist < 1e-6 && ang_dist < 1e-6 {
            let achieved_delta = xf_mul(&cur_handle, &self.orig_handle.inverse());
            let moved = self.collect_moved_parts();
            return (achieved_delta, moved);
        }

        if collisions {
            // Substep fast drags so thin walls aren't tunneled in a single jump.
            let step_cap = (self.min_dragged_dim * 0.45).clamp(IK_SUBSTEP_MIN, IK_SUBSTEP_MAX);
            let lin_steps = (dist / step_cap).ceil() as usize;
            let ang_steps = (ang_dist / 0.25).ceil() as usize;
            let substeps = lin_steps.max(ang_steps).clamp(1, IK_MAX_SUBSTEPS);

            if substeps > 1 {
                let mut prev_pos = cur_handle.pos;
                let mut prev_rot = q0;
                let mut stuck_steps = 0usize;
                for s in 1..=substeps {
                    let t = s as f32 / substeps as f32;
                    let step_cf = Xform {
                        pos: cur_handle.pos.lerp(final_target.pos, t),
                        rot: Mat3::from_quat(q0.slerp(q1, t)),
                    };
                    self.solve_iterations(step_cf, translate_stiffness, rotate_stiffness, true, 2, ik_level_cfg(), ik_joint_cfg(step_cap * 1.5, 15.0));
                    let now_cf = xf_mul(&self.assemblies[self.dragged_asm].pose, &self.handle_rel);
                    let now_rot = Quat::from_mat3(&now_cf.rot).normalize();
                    if (now_cf.pos - prev_pos).length() < 1e-3
                        && now_rot.angle_between(prev_rot) < 1e-3
                        && s < substeps
                    {
                        stuck_steps += 1;
                        if stuck_steps >= 3 {
                            break;
                        }
                    } else {
                        stuck_steps = 0;
                    }
                    prev_pos = now_cf.pos;
                    prev_rot = now_rot;
                }
            }
            // Final settling iterations at full `final_target` (Studio's 16 outer iterations).
            self.solve_iterations(final_target, translate_stiffness, rotate_stiffness, true, IK_STEP_ITERS, ik_level_cfg(), ik_joint_cfg(step_cap * 1.5, 15.0));
        } else {
            // No collisions: Studio's exact 16 outer iterations with unbounded linear step.
            self.solve_iterations(final_target, translate_stiffness, rotate_stiffness, false, IK_STEP_ITERS, ik_level_cfg(), ik_joint_cfg(f32::INFINITY, 15.0));
        }

        let achieved_handle = xf_mul(&self.assemblies[self.dragged_asm].pose, &self.handle_rel);
        let achieved_delta = xf_mul(&achieved_handle, &self.orig_handle.inverse());
        let moved = self.collect_moved_parts();
        (achieved_delta, moved)
    }

    #[allow(clippy::too_many_arguments)]
    fn solve_iterations(
        &mut self,
        target_cf: Xform,
        translate_stiffness: f32,
        rotate_stiffness: f32,
        collisions: bool,
        iters: usize,
        cfg: LevelCfg,
        jcfg: JointCfg,
    ) {
        let pos_active = translate_stiffness.is_finite() && translate_stiffness > 0.0;
        let rot_active = rotate_stiffness.is_finite() && rotate_stiffness > 0.0;
        let c_pos = if pos_active { 1.0 / translate_stiffness.clamp(1e-4, 1.0) - 1.0 } else { 0.0 };
        let c_rot = if rot_active { 1.0 / rotate_stiffness.clamp(1e-4, 1.0) - 1.0 } else { 0.0 };

        let mut contacts: Vec<IkContact> = Vec::new();
        let mut active_asms: Vec<usize> = Vec::new();
        let mut asm_to_local: Vec<u32> = vec![NONE; self.assemblies.len()];

        for _ in 0..iters {
            contacts.clear();
            if collisions {
                // Detect contacts for active mechanisms and expand `active_mechs`
                // on contact (`Enum.IKCollisionsMode.IncludeContactedMechanisms`).
                self.detect_and_expand_contacts(&mut contacts);
            }

            // Collect all unanchored assemblies in active mechanisms.
            active_asms.clear();
            asm_to_local.fill(NONE);
            for (i, asm) in self.assemblies.iter().enumerate() {
                if !asm.anchored && self.active_mechs.contains(&asm.mech) {
                    asm_to_local[i] = active_asms.len() as u32;
                    active_asms.push(i);
                }
            }
            let dragged_local = asm_to_local[self.dragged_asm];
            if dragged_local == NONE {
                break;
            }

            self.batch.clear();
            // Add active dynamic assemblies as sim bodies with zero velocity.
            for &asm_id in &active_asms {
                let asm = &self.assemblies[asm_id];
                let rec = BodyRec {
                    vf: Vec3::ZERO,
                    wf: Vec3::ZERO,
                    r: asm.pose.rot,
                    x: asm.pose.pos,
                    v0: Vec3::ZERO,
                    w0: Vec3::ZERO,
                };
                let im = asm.inv_mass;
                let im_p = im.powf(POSITION_MASS_EXPONENT);
                let iw = asm.pose.rot * asm.inv_inertia_local * asm.pose.rot.transpose();
                let k_p = if im > 0.0 { (im_p / im) * cfg.ang_factor } else { 0.0 };
                let mass_rec = MassRec { im, im_p, iw, iw_p: iw * k_p };
                self.batch.add_body(rec, mass_rec, true);
            }

            let mut key = 1u64;
            let dragged_pose = self.assemblies[self.dragged_asm].pose;
            let pa_drag = Pose { r: dragged_pose.rot, p: dragged_pose.pos };
            let ra_drag = Rec { com: dragged_pose.pos, ..Default::default() };
            let rb_world = Rec::default();
            let pb_world = Pose::IDENTITY;

            // 1. PosIK (`BallInSocket`, 3 bilateral rows)
            if pos_active {
                let cx = Ctx { ra: &ra_drag, rb: &rb_world, pa: &pa_drag, pb: &pb_world, cfg: &jcfg, h: cfg.dt, gs: None, lam0: [0.0; MAX_ROWS] };
                let rows = self.batch.begin(&[(0.0, 0.0, 1.0, 1.0); 3], &cfg);
                dual_rows::ball_in_socket(rows, &cx, self.handle_rel.pos, target_cf.pos, false);
                self.batch.commit(ctype::JOINT, key, [dragged_local, NONE], 3, 0b111, [c_pos, c_pos], ConnSrc::Joint(0));
                key += 1;
            }

            // 2. RotIK (`Orientation`, 3 bilateral rows)
            if rot_active {
                let cx = Ctx { ra: &ra_drag, rb: &rb_world, pa: &pa_drag, pb: &pb_world, cfg: &jcfg, h: cfg.dt, gs: None, lam0: [0.0; MAX_ROWS] };
                let mut orient = Orient {
                    a1: self.handle_rel.rot.x_axis,
                    a2: self.handle_rel.rot.y_axis,
                    b1: target_cf.rot.x_axis,
                    b2: target_cf.rot.y_axis,
                    servo: false,
                    anim_spring: false,
                    max_torque: 0.0,
                    max_speed: 0.0,
                    k: 0.0,
                    d: 0.0,
                    u: Vec3::X,
                    t1: Vec3::Y,
                    t2: Vec3::Z,
                };
                let rows = self.batch.begin(&[(0.0, 0.0, 1.0, 1.0); 3], &cfg);
                dual_rows::orientation(rows, &cx, &mut orient);
                self.batch.commit(ctype::JOINT, key, [dragged_local, NONE], 3, 0b111, [c_rot, c_rot], ConnSrc::Joint(1));
                key += 1;
            }

            // 3. Geometric & limit constraints on active assemblies.
            for (ci, c) in self.constraints.iter_mut().enumerate() {
                let la = if c.asm_a == NONE { NONE } else { asm_to_local[c.asm_a as usize] };
                let lb = if c.asm_b == NONE { NONE } else { asm_to_local[c.asm_b as usize] };
                if la == NONE && lb == NONE {
                    continue;
                }
                let (ra, pa) = if c.asm_a == NONE {
                    (Rec::default(), Pose::IDENTITY)
                } else {
                    let p = self.assemblies[c.asm_a as usize].pose;
                    (Rec { com: p.pos, ..Default::default() }, Pose { r: p.rot, p: p.pos })
                };
                let (rb, pb) = if c.asm_b == NONE {
                    (Rec::default(), Pose::IDENTITY)
                } else {
                    let p = self.assemblies[c.asm_b as usize].pose;
                    (Rec { com: p.pos, ..Default::default() }, Pose { r: p.rot, p: p.pos })
                };
                let cx = Ctx { ra: &ra, rb: &rb, pa: &pa, pb: &pb, cfg: &jcfg, h: cfg.dt, gs: None, lam0: [0.0; MAX_ROWS] };
                for (k, conn) in c.inst.conns.iter_mut().enumerate() {
                    if c.inst.active & (1 << k) == 0 || !connector_is_ik_geometric(&conn.kind) {
                        continue;
                    }
                    let n_rows = conn.n_rows as usize;
                    let kept_zero = [(0.0, 0.0, 1.0, 1.0); MAX_ROWS];
                    let rows = self.batch.begin(&kept_zero[..n_rows], &cfg);
                    conn.build(rows, &cx);
                    self.batch.commit(
                        conn.dual_type(),
                        key,
                        [la, lb],
                        conn.n_rows,
                        conn.mask,
                        conn.floor,
                        ConnSrc::Joint((ci + 2) as u32),
                    );
                    key += 1;
                }
            }

            // 4. Contact rows.
            for (ci, ct) in contacts.iter().enumerate() {
                let la = if ct.asm_a == NONE { NONE } else { asm_to_local[ct.asm_a as usize] };
                let lb = if ct.asm_b == NONE { NONE } else { asm_to_local[ct.asm_b as usize] };
                if la == NONE && lb == NONE {
                    continue;
                }
                let ra = self.batch.body(la);
                let rb = self.batch.body(lb);
                let rows = self.batch.begin(&[(0.0, 0.0, 1.0, 1.0); 3], &cfg);
                // Zero tangential friction in IK position lane keeps sliding crisp and
                // matches Studio's clean wall-stop without artificial drag drift.
                contact_rows_dual(rows, ct.p, ct.n, ct.sep, 0.0, 0.0, &ra, &rb, &cfg);
                self.batch.commit(ctype::CONTACT, key, [la, lb], 3, 0, [0.0, 0.0], ConnSrc::Contact(ci as u32));
                key += 1;
            }

            self.batch.prepare(&cfg);
            self.batch.solve(&cfg);

            // Integrate position-lane deltas into active assemblies.
            let mut max_step = 0.0f32;
            for (local_i, &asm_id) in active_asms.iter().enumerate() {
                let u = self.batch.u[local_i];
                let dx = Vec3::new(u[1], u[5], u[9]);
                let dth = Vec3::new(u[3], u[7], u[11]);
                if !dx.is_finite() || !dth.is_finite() {
                    continue;
                }
                let step_mag = dx.length() + dth.length();
                if step_mag > max_step {
                    max_step = step_mag;
                }
                if step_mag > 0.0 {
                    let asm = &mut self.assemblies[asm_id];
                    asm.pose.pos += dx;
                    let q_cur = Quat::from_mat3(&asm.pose.rot).normalize();
                    let dq = Quat::from_scaled_axis(dth);
                    asm.pose.rot = Mat3::from_quat((dq * q_cur).normalize());
                    asm.moved = true;
                }
            }

            if max_step < 1e-5 {
                break;
            }
        }
    }

    fn detect_and_expand_contacts(&mut self, out: &mut Vec<IkContact>) {
        // Precompute world xforms & AABBs for all collidable parts.
        let n_parts = self.parts.len();
        let mut xfs: Vec<Xform> = Vec::with_capacity(n_parts);
        let mut aabbs: Vec<(Vec3, Vec3)> = Vec::with_capacity(n_parts);
        for p in &self.parts {
            let xf = p.world_xf(&self.assemblies[p.asm].pose);
            let ab = p.world_aabb(&xf);
            xfs.push(xf);
            aabbs.push(ab);
        }

        // Track newly contacted unanchored mechanisms (BFS expansion).
        let mut checked_pairs: FxHashSet<(usize, usize)> = FxHashSet::default();
        let mut frontier: Vec<usize> = self.active_mechs.iter().copied().collect();

        while let Some(mech_id) = frontier.pop() {
            // Parts belonging to unanchored assemblies in `mech_id`.
            for i in 0..n_parts {
                let pa = &self.parts[i];
                if !pa.can_collide {
                    continue;
                }
                let asm_a = &self.assemblies[pa.asm];
                if asm_a.anchored || asm_a.mech != mech_id {
                    continue;
                }
                let (lo_a, hi_a) = aabbs[i];

                for j in 0..n_parts {
                    if i == j {
                        continue;
                    }
                    let pb = &self.parts[j];
                    if !pb.can_collide || pa.asm == pb.asm {
                        continue;
                    }
                    let pair_key = if i < j { (i, j) } else { (j, i) };
                    if !checked_pairs.insert(pair_key) {
                        continue;
                    }
                    let (lo_b, hi_b) = aabbs[j];
                    if hi_a.x < lo_b.x || lo_a.x > hi_b.x || hi_a.y < lo_b.y || lo_a.y > hi_b.y || hi_a.z < lo_b.z || lo_a.z > hi_b.z {
                        continue;
                    }
                    if (pa.group_bits.0 & pb.group_bits.1) == 0 || (pb.group_bits.0 & pa.group_bits.1) == 0 {
                        continue;
                    }
                    if self.no_collide.contains(&(pa.r, pb.r)) {
                        continue;
                    }

                    let before = out.len();
                    let asm_a_id = if self.assemblies[pa.asm].anchored { NONE } else { pa.asm as u32 };
                    let asm_b_id = if self.assemblies[pb.asm].anchored { NONE } else { pb.asm as u32 };
                    generate_pair_contacts(pa, &xfs[i], asm_a_id, pb, &xfs[j], asm_b_id, out);

                    // `IncludeContactedMechanisms`: if we touched an inactive unanchored mechanism,
                    // activate it and queue it for contact expansion.
                    if out.len() > before {
                        let asm_b = &self.assemblies[pb.asm];
                        if !asm_b.anchored && self.active_mechs.insert(asm_b.mech) {
                            frontier.push(asm_b.mech);
                        }
                    }
                }

                // Terrain solid triangles contact check.
                if self.terrain.is_some() {
                    let asm_a_id = pa.asm as u32;
                    self.detect_terrain_contacts(i, &xfs[i], (lo_a, hi_a), asm_a_id, out);
                }
            }
        }
    }

    fn detect_terrain_contacts(
        &mut self,
        part_idx: usize,
        xf: &Xform,
        (lo, hi): (Vec3, Vec3),
        asm_a: u32,
        out: &mut Vec<IkContact>,
    ) {
        let Some(ref vox) = self.terrain else { return };
        let chunk = terrain::VOXEL * 32.0;
        let pad = terrain::VOXEL * 2.0;
        let c0 = ((lo - Vec3::splat(pad)) / chunk).floor().as_ivec3();
        let c1 = ((hi + Vec3::splat(pad)) / chunk).floor().as_ivec3();
        let pa = &self.parts[part_idx];
        let pose_a = parry_pose(xf, pa.parry_off);

        for cz in c0.z..=c1.z {
            for cy in c0.y..=c1.y {
                for cx in c0.x..=c1.x {
                    let key = [cx, cy, cz];
                    let tris = self.terrain_tris.entry(key).or_insert_with(|| {
                        let verts = terrain::chunk_triangles(vox, key, &|_| false);
                        verts
                            .chunks_exact(3)
                            .map(|c| [Vec3::from(c[0].pos), Vec3::from(c[1].pos), Vec3::from(c[2].pos)])
                            .collect()
                    });
                    for tri in tris.iter() {
                        let tlo = tri[0].min(tri[1]).min(tri[2]);
                        let thi = tri[0].max(tri[1]).max(tri[2]);
                        if hi.x < tlo.x || lo.x > thi.x || hi.y < tlo.y || lo.y > thi.y || hi.z < tlo.z || lo.z > thi.z {
                            continue;
                        }
                        let tn = (tri[1] - tri[0]).cross(tri[2] - tri[0]).normalize_or_zero();
                        if tn == Vec3::ZERO {
                            continue;
                        }
                        let tshape = parry::shape::Triangle::new(rv(tri[0]), rv(tri[1]), rv(tri[2]));
                        if let Ok(Some(c)) = parry::query::contact(&pose_a, &*pa.parry_shape, &rp::Pose::IDENTITY, &tshape, IK_CONTACT_MARGIN) {
                            let n = gv(c.normal1).normalize_or_zero();
                            if n != Vec3::ZERO && tn.dot(-n) > 0.0 && c.dist < IK_CONTACT_MARGIN {
                                out.push(IkContact { asm_a, asm_b: NONE, p: gv(c.point1), n, sep: c.dist });
                            }
                        }
                    }
                }
            }
        }
    }

    fn collect_moved_parts(&self) -> Vec<(Ref, Xform)> {
        let mut out = Vec::new();
        for asm in &self.assemblies {
            if !asm.moved || asm.anchored {
                continue;
            }
            for &pi in &asm.parts {
                let pg = &self.parts[pi];
                let cf = pg.world_xf(&asm.pose);
                out.push((pg.r, cf));
            }
        }
        out
    }
}

fn generate_pair_contacts(
    pa: &PartGeom,
    xfa: &Xform,
    asm_a: u32,
    pb: &PartGeom,
    xfb: &Xform,
    asm_b: u32,
    out: &mut Vec<IkContact>,
) {
    // Fast Studio FeaturePoly multi-point manifolds for Block/Ball/Wedge/CornerWedge.
    if let (Some(sa), Some(sb)) = (pa.narrow_shape(xfa), pb.narrow_shape(xfb)) {
        if narrow::handles(&sa, &sb) {
            let first_a = narrow::first_is_a(&sa, &sb, 1, 2);
            let (ga, gb) = if first_a { (&sa, &sb) } else { (&sb, &sa) };
            let mut st = narrow::PairState::default();
            let mut temps = narrow::Temps::default();
            narrow::collide(ga, gb, &mut st, -IK_CONTACT_MARGIN, &mut temps);
            for t in temps.t.iter().filter(|t| t.n != Vec3::ZERO && t.sep < IK_CONTACT_MARGIN) {
                let p = if t.row_at_p { t.p - t.n * (t.sep * 0.5) } else { t.p };
                let a_is_pa = t.a_first == first_a;
                let (ca, cb) = if a_is_pa { (asm_a, asm_b) } else { (asm_b, asm_a) };
                out.push(IkContact { asm_a: ca, asm_b: cb, p, n: t.n, sep: t.sep });
            }
            return;
        }
    }

    // Fallback: Parry contact for Cylinders and MeshPart `PhysicalConfigData` hulls.
    let shapes_a: &[rp::SharedShape] = if pa.mesh_pieces.is_empty() {
        std::slice::from_ref(&pa.parry_shape)
    } else {
        &pa.mesh_pieces
    };
    let off_a = if pa.mesh_pieces.is_empty() { pa.parry_off } else { Mat3::IDENTITY };
    let shapes_b: &[rp::SharedShape] = if pb.mesh_pieces.is_empty() {
        std::slice::from_ref(&pb.parry_shape)
    } else {
        &pb.mesh_pieces
    };
    let off_b = if pb.mesh_pieces.is_empty() { pb.parry_off } else { Mat3::IDENTITY };
    let pose_a = parry_pose(xfa, off_a);
    let pose_b = parry_pose(xfb, off_b);

    for sa in shapes_a {
        for sb in shapes_b {
            if let Ok(Some(c)) = parry::query::contact(&pose_a, &**sa, &pose_b, &**sb, IK_CONTACT_MARGIN) {
                let n = gv(c.normal1).normalize_or_zero();
                if n != Vec3::ZERO && c.dist < IK_CONTACT_MARGIN {
                    out.push(IkContact { asm_a, asm_b, p: gv(c.point1), n, sep: c.dist });
                }
            }
        }
    }
}

fn build_ik_constraint(
    doc: &Document,
    r: Ref,
    part_index: &FxHashMap<Ref, usize>,
    part_to_asm: &[usize],
    assemblies: &[Assembly],
    next_key: &mut u64,
) -> Option<IkConstraint> {
    let class = doc.class_of(r)?;
    let (p0, c0_in_part, p1, c1_in_part) = if matches!(class.as_str(), "Rotate" | "RotateV" | "RotateP") {
        let (p0, p1, c0, c1) = joint_frames(doc, r)?;
        (p0, c0, p1, c1)
    } else {
        let a0 = match doc.prop(r, "Attachment0") {
            Some(Variant::Ref(a)) if a.is_some() => a,
            _ => return None,
        };
        let a1 = match doc.prop(r, "Attachment1") {
            Some(Variant::Ref(a)) if a.is_some() => a,
            _ => return None,
        };
        let (p0, c0) = in_part(doc, a0, true).or_else(|| Some((attachment_part(doc, a0)?, XF_ID)))?;
        let (p1, c1) = in_part(doc, a1, true).or_else(|| Some((attachment_part(doc, a1)?, XF_ID)))?;
        (p0, c0, p1, c1)
    };

    let &pi0 = part_index.get(&p0)?;
    let &pi1 = part_index.get(&p1)?;
    let asm0 = part_to_asm[pi0];
    let asm1 = part_to_asm[pi1];
    if asm0 == asm1 {
        return None;
    }
    if assemblies[asm0].anchored && assemblies[asm1].anchored {
        return None;
    }

    let make_end = |part_r: Ref, c_in_part: Xform, asm_id: usize| -> (u32, End) {
        let part_cf = cframe_of(doc, part_r);
        let world_att = xf_mul(&part_cf, &c_in_part);
        let asm = &assemblies[asm_id];
        if asm.anchored {
            (NONE, End { body: None, pos: world_att.pos, rot: world_att.rot, mass: 0.0 })
        } else {
            let local_att = xf_mul(&asm.pose.inverse(), &world_att);
            let m = if asm.inv_mass > 0.0 { 1.0 / asm.inv_mass } else { 1.0 };
            (
                asm_id as u32,
                End {
                    body: Some(rp::RigidBodyHandle::from_raw_parts(asm_id as u32, 0)),
                    pos: local_att.pos,
                    rot: local_att.rot,
                    mass: m,
                },
            )
        }
    };

    let (asm_a, end_a) = make_end(p0, c0_in_part, asm0);
    let (asm_b, end_b) = make_end(p1, c1_in_part, asm1);

    let n = |name: &str, d: f32| num(doc, r, name, d);
    let on = |name: &str| bool_prop(doc, r, name, false);
    let sclass = match class.as_str() {
        "HingeConstraint" => Class::Hinge {
            actuator: 0, // IK solves geometric & limit constraints, not motor velocity
            ang_resp: 45.0,
            ang_speed: 0.0,
            ang_vel: 0.0,
            lower: n("LowerAngle", -45.0),
            upper: n("UpperAngle", 45.0),
            motor_max_acc: f32::INFINITY,
            motor_max_torque: 0.0,
            restitution: 0.0,
            servo_max_torque: 0.0,
            target: 0.0,
            limits: on("LimitsEnabled"),
        },
        "BallSocketConstraint" => Class::BallSocket {
            max_friction: 0.0,
            restitution: 0.0,
            twist_lower: n("TwistLowerAngle", -45.0),
            twist_upper: n("TwistUpperAngle", 45.0),
            upper: n("UpperAngle", 45.0),
            limits: on("LimitsEnabled"),
            twist_limits: on("TwistLimitsEnabled"),
        },
        "PrismaticConstraint" | "CylindricalConstraint" | "SlidingBallConstraint" => Class::Sliding {
            variant: match class.as_str() {
                "PrismaticConstraint" => 0,
                "CylindricalConstraint" => 1,
                _ => 2,
            },
            actuator: 0,
            lin_resp: 45.0,
            lower: n("LowerLimit", 0.0),
            upper: n("UpperLimit", 5.0),
            motor_max_acc: f32::INFINITY,
            motor_max_force: 0.0,
            restitution: 0.0,
            servo_max_force: 0.0,
            speed: 0.0,
            target: 0.0,
            velocity: 0.0,
            limits: on("LimitsEnabled"),
            ang: (class == "CylindricalConstraint").then(|| CylAngular {
                actuator: 0,
                resp: 45.0,
                restitution: 0.0,
                speed: 0.0,
                velocity: 0.0,
                lower: n("LowerAngle", -45.0),
                upper: n("UpperAngle", 45.0),
                motor_max_acc: f32::INFINITY,
                motor_max_torque: 0.0,
                servo_max_torque: 0.0,
                target: 0.0,
                inclination: n("InclinationAngle", 0.0),
                limits: on("AngularLimitsEnabled"),
            }),
        },
        "UniversalConstraint" => Class::Universal {
            max_angle: n("MaxAngle", 45.0),
            restitution: 0.0,
            limits: on("LimitsEnabled"),
        },
        "PlaneConstraint" | "Plane" => Class::Plane,
        "RodConstraint" => Class::Rod {
            length: n("Length", 5.0),
            limit0: n("LimitAngle0", 90.0),
            limit1: n("LimitAngle1", 90.0),
            limits: on("LimitsEnabled"),
        },
        "RopeConstraint" => Class::Rope {
            length: n("Length", 5.0),
            restitution: 0.0,
            winch: false,
            winch_force: 0.0,
            winch_resp: 45.0,
            winch_speed: 0.0,
            winch_target: 0.0,
        },
        "SpringConstraint" => {
            if !on("LimitsEnabled") {
                return None;
            }
            Class::Spring {
                damping: 0.0,
                free_length: n("FreeLength", 1.0),
                max_force: f32::INFINITY,
                max_length: n("MaxLength", 5.0),
                min_length: n("MinLength", 0.0),
                stiffness: 0.0,
                limits: true,
            }
        }
        "TorsionSpringConstraint" => {
            if !on("LimitsEnabled") {
                return None;
            }
            Class::Torsion {
                damping: 0.0,
                max_angle: n("MaxAngle", 45.0),
                max_torque: f32::INFINITY,
                restitution: 0.0,
                stiffness: 0.0,
                limits: true,
            }
        }
        "Rotate" | "RotateV" | "RotateP" => Class::Rotate { driven: false, target_ang_vel: 0.0, max_torque: 0.0 },
        _ => return None,
    };

    // Suppress unused warning on enum_u32 if not needed directly.
    let _ = enum_u32;

    let desc = Desc { class: sclass, a: end_a, b: end_b, in_world: true };
    let inst = Inst::new(&desc, next_key);
    Some(IkConstraint { asm_a, asm_b, inst })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
    use rbx_dom_weak::{InstanceBuilder, Ustr};
    use rustudio_core::mech::{
        IK_MOVE_ROTATE_STIFFNESS, IK_MOVE_TRANSLATE_STIFFNESS, IK_ROTATE_ROTATE_STIFFNESS,
        IK_ROTATE_TRANSLATE_STIFFNESS,
    };

    fn make_doc() -> (Document, Ref) {
        let mut doc = Document::new_place();
        let ws = doc.workspace().expect("workspace");
        // Remove Baseplate so tests control their exact scene.
        let children: Vec<Ref> = doc.dom.get_by_ref(ws).unwrap().children().to_vec();
        for c in children {
            if doc.class_of(c).is_some_and(|k| doc::is_a(&k, "BasePart") && k != "Terrain") {
                doc.dom.destroy(c);
            }
        }
        (doc, ws)
    }

    fn add_part(doc: &mut Document, parent: Ref, name: &str, pos: Vec3, size: Vec3, anchored: bool) -> Ref {
        let r = doc.dom.insert(parent, rustudio_core::doc::new_part(name, 1, pos, size, [163, 162, 165]));
        doc.set_prop_live(r, Ustr::from("Anchored"), Variant::Bool(anchored));
        r
    }

    fn add_attachment(doc: &mut Document, parent: Ref, name: &str, pos: Vec3) -> Ref {
        let cf = CFrame::new(Vector3::new(pos.x, pos.y, pos.z), Matrix3::identity());
        doc.dom.insert(
            parent,
            InstanceBuilder::new("Attachment").with_name(name).with_property("CFrame", Variant::CFrame(cf)),
        )
    }

    #[test]
    fn free_move_and_rotate_reach_target() {
        let (mut doc, ws) = make_doc();
        let p = add_part(&mut doc, ws, "P", Vec3::new(0.0, 2.0, 0.0), Vec3::new(2.0, 2.0, 2.0), false);
        let mut ik = IkDragger::new(&doc, &[p], Vec3::new(0.0, 2.0, 0.0));
        assert!(!ik.is_anchored());

        // Translate by (+5, +3, -2)
        let target = Xform { pos: Vec3::new(5.0, 3.0, -2.0), rot: Mat3::IDENTITY };
        let (achieved, moved) = ik.move_to(target, IK_MOVE_TRANSLATE_STIFFNESS, IK_MOVE_ROTATE_STIFFNESS, false);
        assert_eq!(moved.len(), 1);
        assert!((achieved.pos - target.pos).length() < 1e-2, "achieved {:?}", achieved.pos);

        // Rotate by 90 deg around Y
        let rot_target = Xform { pos: Vec3::new(5.0, 3.0, -2.0), rot: Mat3::from_rotation_y(std::f32::consts::FRAC_PI_2) };
        let (achieved_r, _) = ik.move_to(rot_target, IK_ROTATE_TRANSLATE_STIFFNESS, IK_ROTATE_ROTATE_STIFFNESS, false);
        let q_got = Quat::from_mat3(&achieved_r.rot).normalize();
        let q_want = Quat::from_mat3(&rot_target.rot).normalize();
        assert!(q_got.angle_between(q_want) < 0.02, "rot err {}", q_got.angle_between(q_want));
    }

    #[test]
    fn anchored_part_does_not_move() {
        let (mut doc, ws) = make_doc();
        let p = add_part(&mut doc, ws, "P", Vec3::new(0.0, 2.0, 0.0), Vec3::new(2.0, 2.0, 2.0), true);
        let mut ik = IkDragger::new(&doc, &[p], Vec3::new(0.0, 2.0, 0.0));
        assert!(ik.is_anchored());
        let (achieved, moved) = ik.move_to(
            Xform { pos: Vec3::new(10.0, 0.0, 0.0), rot: Mat3::IDENTITY },
            IK_MOVE_TRANSLATE_STIFFNESS,
            IK_MOVE_ROTATE_STIFFNESS,
            false,
        );
        assert!(moved.is_empty());
        assert!(achieved.pos.length() < 1e-5);
    }

    #[test]
    fn wall_collision_stops_part_and_collisions_off_passes_through() {
        let (mut doc, ws) = make_doc();
        let probe = add_part(&mut doc, ws, "Probe", Vec3::new(0.0, 2.0, 0.0), Vec3::new(2.0, 4.0, 6.0), false);
        let _wall = add_part(&mut doc, ws, "Wall", Vec3::new(5.0, 4.0, 0.0), Vec3::new(2.0, 8.0, 8.0), true);

        // Collisions ON: probe (half-x=1) stops at wall left face (x=4) -> center x=3.0.
        let mut ik = IkDragger::new(&doc, &[probe], Vec3::new(0.0, 2.0, 0.0));
        let (_, moved) = ik.move_to(
            Xform { pos: Vec3::new(8.0, 0.0, 0.0), rot: Mat3::IDENTITY },
            IK_MOVE_TRANSLATE_STIFFNESS,
            IK_MOVE_ROTATE_STIFFNESS,
            true,
        );
        let got = moved.iter().find(|(r, _)| *r == probe).unwrap().1.pos;
        assert!((got.x - 3.0).abs() < 0.05, "expected stop near x=3.0, got {got:?}");
        assert!((got.y - 2.0).abs() < 0.05, "got {got:?}");
        assert!(got.z.abs() < 0.05, "got {got:?}");

        // Collisions OFF: passes right through to x=8.0.
        let mut ik_free = IkDragger::new(&doc, &[probe], Vec3::new(0.0, 2.0, 0.0));
        let (_, moved_free) = ik_free.move_to(
            Xform { pos: Vec3::new(8.0, 0.0, 0.0), rot: Mat3::IDENTITY },
            IK_MOVE_TRANSLATE_STIFFNESS,
            IK_MOVE_ROTATE_STIFFNESS,
            false,
        );
        let got_free = moved_free.iter().find(|(r, _)| *r == probe).unwrap().1.pos;
        assert!((got_free.x - 8.0).abs() < 0.05, "expected x=8.0, got {got_free:?}");
    }

    #[test]
    fn pushing_unanchored_part_moves_contacted_mechanism() {
        let (mut doc, ws) = make_doc();
        let pusher = add_part(&mut doc, ws, "Pusher", Vec3::new(0.0, 2.0, 0.0), Vec3::new(2.0, 2.0, 2.0), false);
        let crate_part = add_part(&mut doc, ws, "Crate", Vec3::new(4.0, 2.0, 0.0), Vec3::new(2.0, 2.0, 2.0), false);

        let mut ik = IkDragger::new(&doc, &[pusher], Vec3::new(0.0, 2.0, 0.0));
        let (_, moved) = ik.move_to(
            Xform { pos: Vec3::new(6.0, 0.0, 0.0), rot: Mat3::IDENTITY },
            IK_MOVE_TRANSLATE_STIFFNESS,
            IK_MOVE_ROTATE_STIFFNESS,
            true,
        );
        let pusher_x = moved.iter().find(|(r, _)| *r == pusher).unwrap().1.pos.x;
        let crate_x = moved.iter().find(|(r, _)| *r == crate_part).expect("crate should be pushed").1.pos.x;
        assert!(crate_x > 5.5, "crate should be pushed forward, got crate_x={crate_x}, pusher_x={pusher_x}");
        assert!(crate_x - pusher_x >= 1.9, "parts should not interpenetrate: pusher={pusher_x}, crate={crate_x}");
    }

    #[test]
    fn hinge_constraint_keeps_pivot_fixed_while_rotating() {
        let (mut doc, ws) = make_doc();
        let post = add_part(&mut doc, ws, "Post", Vec3::new(0.0, 2.0, 0.0), Vec3::new(1.0, 4.0, 1.0), true);
        let door = add_part(&mut doc, ws, "Door", Vec3::new(2.5, 2.0, 0.0), Vec3::new(4.0, 4.0, 0.5), false);
        // Hinge axis along Y (Attachment X axis rotated to Y).
        let rot_to_y = Mat3::from_rotation_z(std::f32::consts::FRAC_PI_2);
        let cf0 = Xform { pos: Vec3::new(0.5, 0.0, 0.0), rot: rot_to_y }.to_cframe();
        let cf1 = Xform { pos: Vec3::new(-2.0, 0.0, 0.0), rot: rot_to_y }.to_cframe();
        let a0 = doc.dom.insert(post, InstanceBuilder::new("Attachment").with_property("CFrame", Variant::CFrame(cf0)));
        let a1 = doc.dom.insert(door, InstanceBuilder::new("Attachment").with_property("CFrame", Variant::CFrame(cf1)));
        doc.dom.insert(
            post,
            InstanceBuilder::new("HingeConstraint")
                .with_property("Attachment0", Variant::Ref(a0))
                .with_property("Attachment1", Variant::Ref(a1))
                .with_property("Enabled", Variant::Bool(true)),
        );

        let mut ik = IkDragger::new(&doc, &[door], Vec3::new(2.5, 2.0, 0.0));
        // Pull door toward +Z: it should swing around the hinge at (0.5, 2.0, 0.0)!
        let (_, moved) = ik.move_to(
            Xform { pos: Vec3::new(-2.0, 0.0, 2.0), rot: Mat3::IDENTITY },
            IK_MOVE_TRANSLATE_STIFFNESS,
            IK_MOVE_ROTATE_STIFFNESS,
            false,
        );
        let door_cf = moved.iter().find(|(r, _)| *r == door).unwrap().1;
        let hinge_pt = door_cf.pos + door_cf.rot * Vec3::new(-2.0, 0.0, 0.0);
        assert!((hinge_pt - Vec3::new(0.5, 2.0, 0.0)).length() < 0.05, "hinge detached: {hinge_pt:?}");
        assert!(door_cf.pos.z > 0.5, "door should have swung into +Z: {:?}", door_cf.pos);
    }

    #[test]
    fn prismatic_constraint_locks_part_to_rail() {
        let (mut doc, ws) = make_doc();
        let rail = add_part(&mut doc, ws, "Rail", Vec3::new(0.0, 2.0, 0.0), Vec3::new(10.0, 1.0, 1.0), true);
        let slider = add_part(&mut doc, ws, "Slider", Vec3::new(0.0, 2.0, 0.0), Vec3::new(2.0, 2.0, 2.0), false);
        let a0 = add_attachment(&mut doc, rail, "A0", Vec3::ZERO);
        let a1 = add_attachment(&mut doc, slider, "A1", Vec3::ZERO);
        doc.dom.insert(
            rail,
            InstanceBuilder::new("PrismaticConstraint")
                .with_property("Attachment0", Variant::Ref(a0))
                .with_property("Attachment1", Variant::Ref(a1))
                .with_property("Enabled", Variant::Bool(true)),
        );

        let mut ik = IkDragger::new(&doc, &[slider], Vec3::new(0.0, 2.0, 0.0));
        // Pull diagonally (+4, +3, +3): slider must slide along X only (Y=2, Z=0).
        let (_, moved) = ik.move_to(
            Xform { pos: Vec3::new(4.0, 3.0, 3.0), rot: Mat3::IDENTITY },
            IK_MOVE_TRANSLATE_STIFFNESS,
            IK_MOVE_ROTATE_STIFFNESS,
            false,
        );
        let got = moved.iter().find(|(r, _)| *r == slider).unwrap().1.pos;
        assert!((got.x - 4.0).abs() < 0.1, "slider should move along X: {got:?}");
        assert!((got.y - 2.0).abs() < 0.05, "slider left rail Y: {got:?}");
        assert!(got.z.abs() < 0.05, "slider left rail Z: {got:?}");
    }
}
