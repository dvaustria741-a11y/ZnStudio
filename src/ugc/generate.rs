//! Generate from the public Roblox creator template. All fitting is local.
//! Only the template is downloaded. Nothing from the document is transmitted.
use super::*;
use rustudio_core::{asset_import, assets, fbx, mech, mesh};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
};

type Templates = HashMap<String, fbx::Geometry>;
const TEMPLATE_URL:&str="https://prod.docsiteassets.roblox.com/assets/modeling/meshes/reference-files/Body_Cage_Templates.zip";
const SHA: &str = "220e3ef25af770b97f46f4b4efbe11d88607e3a2883fa8e11b3db9f065c2a749";
fn templates() -> Result<&'static Templates, String> {
    static CACHE: OnceLock<Templates> = OnceLock::new();
    if let Some(t) = CACHE.get() {
        return Ok(t);
    }
    let path = assets::cache_dir()
        .join("ugc")
        .join(format!("{SHA}.zip"));
    let verified = |b: &Vec<u8>| format!("{:x}", Sha256::digest(b)) == SHA;
    let bytes = if let Some(b) = std::fs::read(&path).ok().filter(verified) {
        b
    } else {
        let b = ureq::get(TEMPLATE_URL)
            .config()
            .timeout_global(Some(std::time::Duration::from_secs(45)))
            .build()
            .call()
            .map_err(|e| format!("Could not download the Roblox cage template. {e}"))?
            .body_mut()
            .with_config()
            .limit(16 * 1024 * 1024)
            .read_to_vec()
            .map_err(|e| e.to_string())?;
        if !verified(&b) {
            return Err("Roblox changed the cage template. Check for a Rustudio update.".into());
        }
        let _ = crate::autosave::atomic_write_file(&path, &b);
        b
    };
    let file = "Body_Cage_Templates/Body_Cage_Template.fbx";
    let fbx = rustudio_core::studio_vfs::read_zip_entry(&bytes, file)?;
    let t = fbx::import(&fbx)?
        .into_iter()
        .filter_map(|n| Some((n.name, n.mesh?)))
        .collect::<Templates>();
    Ok(CACHE.get_or_init(|| t))
}

fn geometry(id: &str, dir: Option<&Path>) -> Result<(mesh::MeshData, Vec<u8>), String> {
    let bytes = assets::place_content_ok(id)
        .then(|| assets::cached_bytes(id, dir))
        .flatten()
        .ok_or("Mesh data unavailable. Load or import the mesh first.")?;
    let m = mesh::parse(&bytes)?;
    if m.positions.is_empty()
        || !m.positions.iter().all(|v| v.is_finite())
        || (m.max - m.min).min_element() <= f32::EPSILON
    {
        return Err("Use a three-dimensional mesh with finite vertices.".into());
    }
    Ok((m, bytes))
}

fn bounds(points: impl Iterator<Item = Vec3>) -> (Vec3, Vec3) {
    let (lo, hi) = points.fold(
        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
        |(lo, hi), v| (lo.min(v), hi.max(v)),
    );
    ((lo + hi) * 0.5, hi - lo)
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), String> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        Err("Generation cancelled.".into())
    } else {
        Ok(())
    }
}

struct BvhNode {
    min: Vec3,
    max: Vec3,
    left_or_first: usize,
    right_or_count: usize,
    is_leaf: bool,
}

// Farthest two-sided intersection from the center, accelerated by an AABB BVH
// so nested render shells and backfaces do not pull a cage through the exterior.
struct RayMesh {
    origin: Vec3,
    tris: Vec<[Vec3; 3]>,
    nodes: Vec<BvhNode>,
}

impl RayMesh {
    fn new(m: &mesh::MeshData) -> Self {
        let origin = (m.max + m.min) * 0.5;
        let mut tris: Vec<[Vec3; 3]> = m
            .positions
            .chunks_exact(3)
            .map(|t| [t[0], t[1], t[2]])
            .collect();
        let mut nodes = Vec::new();
        let tri_count = tris.len();
        if tri_count > 0 {
            Self::build(&mut tris, 0, tri_count, &mut nodes);
        }
        Self {
            origin,
            tris,
            nodes,
        }
    }

    fn build(tris: &mut [[Vec3; 3]], start: usize, end: usize, nodes: &mut Vec<BvhNode>) -> usize {
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        let mut cmin = Vec3::splat(f32::INFINITY);
        let mut cmax = Vec3::splat(f32::NEG_INFINITY);
        for t in &tris[start..end] {
            let tmin = t[0].min(t[1]).min(t[2]);
            let tmax = t[0].max(t[1]).max(t[2]);
            min = min.min(tmin);
            max = max.max(tmax);
            let c = (tmin + tmax) * 0.5;
            cmin = cmin.min(c);
            cmax = cmax.max(c);
        }
        let pad = Vec3::splat((max - min).max_element().max(1.0) * 1e-4);
        min -= pad;
        max += pad;
        let count = end - start;
        let idx = nodes.len();
        if count <= 8 {
            nodes.push(BvhNode {
                min,
                max,
                left_or_first: start,
                right_or_count: count,
                is_leaf: true,
            });
            return idx;
        }
        let ext = cmax - cmin;
        let axis = if ext.x >= ext.y && ext.x >= ext.z {
            0
        } else if ext.y >= ext.z {
            1
        } else {
            2
        };
        let mid = start + count / 2;
        tris[start..end].select_nth_unstable_by(mid - start, |a, b| {
            let ca = a[0][axis] + a[1][axis] + a[2][axis];
            let cb = b[0][axis] + b[1][axis] + b[2][axis];
            ca.total_cmp(&cb)
        });
        nodes.push(BvhNode {
            min,
            max,
            left_or_first: 0,
            right_or_count: 0,
            is_leaf: false,
        });
        let left = Self::build(tris, start, mid, nodes);
        let right = Self::build(tris, mid, end, nodes);
        nodes[idx].left_or_first = left;
        nodes[idx].right_or_count = right;
        idx
    }

    fn aabb_tmax(origin: Vec3, dir: Vec3, min: Vec3, max: Vec3) -> Option<f32> {
        let mut tmin = 0.0f32;
        let mut tmax = f32::INFINITY;
        for a in 0..3 {
            let d = dir[a];
            let lo = min[a] - origin[a];
            let hi = max[a] - origin[a];
            if d == 0.0 {
                if lo > 0.0 || hi < 0.0 {
                    return None;
                }
            } else {
                let t0 = lo / d;
                let t1 = hi / d;
                let (near, far) = if t0 <= t1 { (t0, t1) } else { (t1, t0) };
                tmin = tmin.max(near);
                tmax = tmax.min(far);
                if tmax < tmin {
                    return None;
                }
            }
        }
        Some(tmax)
    }

    fn radius(&self, dir: Vec3, stack: &mut Vec<(usize, f32)>) -> Option<f32> {
        if self.nodes.is_empty() || dir.length_squared() == 0.0 {
            return None;
        }
        let origin = self.origin;
        let root_tmax = Self::aabb_tmax(origin, dir, self.nodes[0].min, self.nodes[0].max)?;
        let mut best = 0.0f32;
        stack.clear();
        stack.push((0, root_tmax));
        while let Some((idx, node_tmax)) = stack.pop() {
            if node_tmax + 1e-4 < best {
                continue;
            }
            let node = &self.nodes[idx];
            if node.is_leaf {
                for t in &self.tris[node.left_or_first..node.left_or_first + node.right_or_count] {
                    let (e1, e2) = (t[1] - t[0], t[2] - t[0]);
                    let h = dir.cross(e2);
                    let det = e1.dot(h);
                    if det.abs() <= f32::EPSILON {
                        continue;
                    }
                    let s = origin - t[0];
                    let u = s.dot(h) / det;
                    if !(0.0..=1.0).contains(&u) {
                        continue;
                    }
                    let q = s.cross(e1);
                    let v = dir.dot(q) / det;
                    if v >= 0. && v + u <= 1. {
                        best = best.max(e2.dot(q) / det);
                    }
                }
            } else {
                let l = node.left_or_first;
                let r = node.right_or_count;
                let tl = Self::aabb_tmax(origin, dir, self.nodes[l].min, self.nodes[l].max)
                    .filter(|&t| t + 1e-4 >= best);
                let tr = Self::aabb_tmax(origin, dir, self.nodes[r].min, self.nodes[r].max)
                    .filter(|&t| t + 1e-4 >= best);
                match (tl, tr) {
                    (Some(a), Some(b)) => {
                        if a < b {
                            stack.push((l, a));
                            stack.push((r, b));
                        } else {
                            stack.push((r, b));
                            stack.push((l, a));
                        }
                    }
                    (Some(a), None) => stack.push((l, a)),
                    (None, Some(b)) => stack.push((r, b)),
                    (None, None) => {}
                }
            }
        }
        (best > 0.).then_some(best)
    }
}

fn region(kind: &str, name: &str) -> bool {
    match kind {
        "LeftShoe" => name == "LeftFoot",
        "RightShoe" => name == "RightFoot",
        "Pants" | "DressSkirt" => name.contains("Leg") || name == "LowerTorso",
        "Shorts" => name.contains("UpperLeg") || name == "LowerTorso",
        "Shirt" | "Jacket" | "Sweater" | "TShirt" => name.contains("Torso") || name.contains("Arm"),
        "Back" | "Front" | "Shoulder" | "Neck" | "Waist" => name.contains("Torso"),
        _ => name == "Head",
    }
}

fn fit(
    m: &mesh::MeshData,
    kind: &str,
    clothing: bool,
    pad: f32,
    cancel: Option<&AtomicBool>,
) -> Result<(Option<String>, String), String> {
    check_cancel(cancel)?;
    let templates = templates()?;
    check_cancel(cancel)?;
    let key = if clothing {
        "std_cage_deformable".to_owned()
    } else {
        format!("{kind}_OuterCage")
    };
    let t = templates
        .get(&key)
        .ok_or_else(|| format!("No cage template for {kind}."))?;
    let (center, extent) = if clothing {
        bounds(
            templates
                .iter()
                .filter(|(n, _)| {
                    n.strip_suffix("_OuterCage")
                        .is_some_and(|n| region(kind, n))
                })
                .flat_map(|(_, g)| g.positions.iter().copied()),
        )
    } else {
        bounds(t.positions.iter().copied())
    };
    if !extent.is_finite() || extent.min_element() <= 0. {
        return Err("Invalid cage template bounds.".into());
    }
    let size = m.max - m.min;
    let ray_mesh = RayMesh::new(m);
    let mut stack = Vec::with_capacity(64);
    let mut outer = t.clone();
    let mut inner = clothing.then(|| t.clone());
    let mut cache = HashMap::new();
    for (i, &v) in t.positions.iter().enumerate() {
        if i & 63 == 0 {
            check_cancel(cancel)?;
        }
        let (a, b) = *cache
            .entry(v.to_array().map(f32::to_bits))
            .or_insert_with(|| {
                let p = (v - center) / extent * size;
                let dir = p.normalize_or_zero();
                let inside = (((v - center) / extent).abs().max_element() <= 0.5) || !clothing;
                if !inside {
                    return (p, p);
                }
                let distance = ray_mesh.radius(dir, &mut stack).unwrap_or(p.length());
                let clearance = pad.min(distance * 0.5);
                let a = dir * (distance - clearance);
                let b = dir * (distance + clearance);
                (a, b)
            });
        if let Some(inner) = inner.as_mut() {
            inner.positions[i] = a;
        }
        outer.positions[i] = b;
    }
    check_cancel(cancel)?;
    // Use the template's connectivity for both meshes, even if separate
    // template vertices project onto the same point on the render mesh.
    let mut vertices = HashMap::new();
    let mut source = Vec::new();
    let mut indices = Vec::with_capacity(t.positions.len());
    for (i, (p, uv)) in t.positions.iter().zip(&t.uvs).enumerate() {
        let key = (
            p.to_array().map(f32::to_bits),
            uv.to_array().map(f32::to_bits),
        );
        let index = *vertices.entry(key).or_insert_with(|| {
            source.push(i);
            (source.len() - 1) as u32
        });
        indices.push(index);
    }
    let store = |name: &str, g: &fbx::Geometry| {
        let mut indexed = fbx::Geometry {
            positions: source.iter().map(|&i| g.positions[i]).collect(),
            normals: vec![Vec3::ZERO; source.len()],
            uvs: source.iter().map(|&i| g.uvs[i]).collect(),
            skin: None,
        };
        for (tri, ids) in g.positions.chunks_exact(3).zip(indices.chunks_exact(3)) {
            let normal = (tri[1] - tri[0]).cross(tri[2] - tri[0]);
            for &i in ids {
                indexed.normals[i as usize] += normal;
            }
        }
        for n in &mut indexed.normals {
            *n = n.normalize_or_zero();
        }
        asset_import::register_uri(name, fbx::mesh_v2_indexed(&indexed, &indices))
    };
    check_cancel(cancel)?;
    Ok((
        inner.as_ref().map(|g| store("inner.mesh", g)),
        store("outer.mesh", &outer),
    ))
}

#[cfg(test)]
pub(super) fn clothing(
    id: &str,
    dir: Option<&Path>,
    kind: &str,
    pad: f32,
) -> Result<(String, String), String> {
    clothing_cancellable(id, dir, kind, pad, None)
}

pub(super) fn clothing_cancellable(
    id: &str,
    dir: Option<&Path>,
    kind: &str,
    pad: f32,
    cancel: Option<&AtomicBool>,
) -> Result<(String, String), String> {
    check_cancel(cancel)?;
    let (m, _) = geometry(id, dir)?;
    let (inner, outer) = fit(&m, kind, true, pad, cancel)?;
    Ok((inner.ok_or("No inner cage.")?, outer))
}

#[derive(Clone, Copy)]
pub(super) struct Options {
    pub cages: bool,
    pub face: bool,
    pub pad: f32,
    pub anchors: [f32; 5],
}
impl Default for Options {
    fn default() -> Self {
        Self {
            cages: true,
            face: true,
            pad: mech::UGC_CAGE_CLEARANCE,
            anchors: mech::UGC_FACE_LANDMARKS,
        }
    }
}

#[cfg(test)]
pub(super) fn setup(dom: WeakDom, dir: Option<&Path>, opts: Options) -> Result<WeakDom, String> {
    setup_cancellable(dom, dir, opts, None)
}

pub(super) fn setup_cancellable(
    mut dom: WeakDom,
    dir: Option<&Path>,
    opts: Options,
    cancel: Option<&AtomicBool>,
) -> Result<WeakDom, String> {
    let parts: Vec<_> = dom
        .descendants()
        .filter(|i| i.class == "MeshPart")
        .map(|i| i.referent())
        .collect();
    for part in parts {
        check_cancel(cancel)?;
        let i = dom.get_by_ref(part).unwrap();
        let name = i.name.clone();
        let cage = opts.cages && !children(&dom, part).any(|i| i.class == "WrapTarget");
        let face = opts.face && name == "Head";
        if !cage && !face {
            continue;
        }
        let id = ["MeshContent", "MeshId"]
            .iter()
            .find_map(|k| {
                doc::content_string(i.properties.get(&ustr(k)).cloned()).filter(|v| !v.is_empty())
            })
            .unwrap_or_default();
        let (m, bytes) = geometry(&id, dir).map_err(|e| format!("{name} — {e}"))?;
        if cage {
            let (_, id) = fit(&m, &name, false, opts.pad, cancel)?;
            dom.insert(
                part,
                InstanceBuilder::new("WrapTarget").with_property("CageMeshId", ContentId::from(id)),
            );
        }
        if face {
            check_cancel(cancel)?;
            if mesh::parse_mesh_facs(&bytes).is_none() {
                super::face::bind(&mut dom, part, m, opts.anchors)?;
            }
            if !children(&dom, part).any(|i| i.class == "FaceControls") {
                dom.insert(part, InstanceBuilder::new("FaceControls"));
            }
        }
    }
    check_cancel(cancel)?;
    Ok(dom)
}

pub enum Generated {
    Body(WeakDom),
    Clothing(Ref, Fit, String, String),
}
pub struct Job {
    pub revision: u64,
    pub result: std::sync::mpsc::Receiver<Result<Generated, String>>,
    cancel: Arc<AtomicBool>,
}
impl Job {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn start(
        revision: u64,
        ctx: &egui::Context,
        work: impl FnOnce(Arc<AtomicBool>) -> Result<Generated, String> + Send + 'static,
    ) -> Self {
        let (tx, result) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work(flag));
            ctx.request_repaint();
        });
        Self {
            revision,
            result,
            cancel,
        }
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brute_radius(m: &mesh::MeshData, dir: Vec3) -> Option<f32> {
        let origin = (m.max + m.min) * 0.5;
        let mut best = 0f32;
        for t in m.positions.chunks_exact(3) {
            let (e1, e2) = (t[1] - t[0], t[2] - t[0]);
            let h = dir.cross(e2);
            let det = e1.dot(h);
            if det.abs() <= f32::EPSILON {
                continue;
            }
            let s = origin - t[0];
            let u = s.dot(h) / det;
            if !(0.0..=1.0).contains(&u) {
                continue;
            }
            let q = s.cross(e1);
            let v = dir.dot(q) / det;
            if v >= 0. && v + u <= 1. {
                best = best.max(e2.dot(q) / det);
            }
        }
        (best > 0.).then_some(best)
    }

    #[test]
    fn bvh_radius_matches_brute_force_on_dense_sphere_mesh() {
        let mut positions = Vec::new();
        let rings = 12;
        let segs = 24;
        let pt = |r: usize, s: usize| {
            let phi = std::f32::consts::PI * r as f32 / rings as f32;
            let theta = std::f32::consts::TAU * s as f32 / segs as f32;
            let rad = 1.0 + 0.15 * (theta * 3.0).sin() * phi.sin();
            Vec3::new(
                rad * phi.sin() * theta.cos(),
                rad * phi.cos(),
                rad * phi.sin() * theta.sin(),
            )
        };
        for r in 0..rings {
            for s in 0..segs {
                let (a, b, c, d) = (pt(r, s), pt(r + 1, s), pt(r + 1, s + 1), pt(r, s + 1));
                positions.extend_from_slice(&[a, b, c, a, c, d]);
            }
        }
        let (min, max) = positions.iter().fold(
            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(lo, hi), &v| (lo.min(v), hi.max(v)),
        );
        let mesh = mesh::MeshData {
            positions,
            normals: vec![],
            uvs: vec![],
            colors: vec![],
            colors_tint: false,
            projection_tags: vec![],
            min,
            max,
            skin: None,
        };
        let ray_mesh = RayMesh::new(&mesh);
        let mut stack = Vec::new();
        let dirs = [
            Vec3::X,
            Vec3::NEG_X,
            Vec3::Y,
            Vec3::NEG_Y,
            Vec3::Z,
            Vec3::NEG_Z,
            Vec3::new(1., 1., 1.).normalize(),
            Vec3::new(-0.3, 0.7, -0.5).normalize(),
            Vec3::new(0.0, 0.25, -0.97).normalize(),
            Vec3::ZERO,
        ];
        for dir in dirs {
            let expected = brute_radius(&mesh, dir);
            let actual = ray_mesh.radius(dir, &mut stack);
            assert_eq!(expected.is_some(), actual.is_some(), "dir={dir:?}");
            if let (Some(e), Some(a)) = (expected, actual) {
                assert!((e - a).abs() < 1e-6, "dir={dir:?} expected={e} actual={a}");
            }
        }
    }
}
