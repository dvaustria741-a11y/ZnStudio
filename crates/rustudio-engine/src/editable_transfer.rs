//! Prepared WrapTextureTransfer projection data, shared by both projected
//! image methods. Studio 0.750 evidence in checks/parity/wrap-transfer.md.
use super::*;
use project::{Triangle, mesh_tris};
use rustudio_core::{
    math::{Xform, v3},
    mesh_bvh::MeshBvh,
};

const INVALID: &str =
    "Expected a Decal on a MeshPart with mesh content and a valid WrapTarget in a DataModel.";
pub(super) const FETCH: &str = "Failed to fetch projection mesh or cage data.";
const TRANSFER: &str = "UV transfer failed.";
const EMPTY: &str = "WTT coverage did not produce projection data.";

#[derive(PartialEq)]
struct Inputs {
    decal: Ref,
    part: Ref,
    target: Ref,
    mesh: Content,
    cage: Content,
    reference: Content,
    origin: Xform,
    scale: Vec3,
    lo: Vec2,
    hi: Vec2,
}

pub(super) fn content(d: &Document, r: Ref, key: &str, legacy: &str) -> Content {
    match d.prop(r, key) {
        Some(Variant::Content(c))
            if c.as_object().is_some() || c.as_uri().is_some_and(|s| !s.is_empty()) =>
        {
            c
        }
        Some(Variant::String(s)) if !s.is_empty() => Content::from_uri(s),
        _ if !legacy.is_empty() => match d.prop(r, legacy) {
            Some(Variant::ContentId(id)) if !id.as_str().is_empty() => {
                Content::from_uri(id.as_str())
            }
            _ => Content::none(),
        },
        _ => Content::none(),
    }
}

impl Inputs {
    fn read(d: &Document, r: Ref) -> Option<Self> {
        let decal = d.dom.get_by_ref(r)?.parent();
        let part = d.dom.get_by_ref(decal)?.parent();
        if !rustudio_core::doc::is_a(&d.class_of(decal)?, "Decal")
            || !rustudio_core::doc::is_a(&d.class_of(part)?, "MeshPart")
            || !d.is_ancestor(d.dom.root_ref(), part)
        {
            return None;
        }
        let target = d.find_child(part, "WrapTarget")?;
        let mesh = content(d, part, "MeshContent", "MeshId");
        let cage = content(d, target, "CageMeshContent", "CageMeshId");
        if mesh == Content::none() || cage == Content::none() {
            return None;
        }
        let reference = content(d, r, "ReferenceCageMeshContent", "");
        let origin = match d.prop(target, "CageOrigin") {
            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
            _ => Xform {
                pos: Vec3::ZERO,
                rot: glam::Mat3::IDENTITY,
            },
        };
        let bound = |key| match d.prop(r, key) {
            Some(Variant::Vector2(v)) => Vec2::new(v.x, v.y),
            _ => Vec2::splat(f32::INFINITY),
        };
        let size = |key| match d.prop(part, key) {
            Some(Variant::Vector3(v)) => v3(v),
            _ => Vec3::ONE,
        };
        let denom = size("MeshSize");
        let scale = size("Size") / Vec3::select(denom.cmpeq(Vec3::ZERO), Vec3::ONE, denom);
        Some(Self {
            decal,
            part,
            target,
            mesh,
            cage,
            reference,
            origin,
            scale,
            lo: bound("UVMinBound"),
            hi: bound("UVMaxBound"),
        })
    }
}

pub(super) struct Projection {
    key: Inputs,
    triangles: Arc<Vec<Triangle>>,
    pub(super) bytes: u64,
}

impl Projection {
    pub(super) fn valid(&self, d: &Document, r: Ref) -> bool {
        Inputs::read(d, r).as_ref() == Some(&self.key)
    }
}

pub(super) fn cached(w: &mut World, r: Ref) -> Option<Arc<Vec<Triangle>>> {
    let p = w.editable_budget.projections.get(&r)?;
    if p.valid(w.d(), r) {
        return Some(p.triangles.clone());
    }
    w.editable_budget.discard_projection(r);
    None
}

pub(crate) fn prepare(lua: &Lua, this: Value) -> mlua::Result<Option<&'static str>> {
    let Some(r) = opt_inst(&this) else {
        return Ok(Some(INVALID));
    };
    let (key, place) = {
        let mut w = world(lua)?;
        if cached(&mut w, r).is_some() {
            return Ok(None);
        }
        let d = w.d();
        let Some(key) = Inputs::read(d, r) else {
            return Ok(Some(INVALID));
        };
        let place = match d.prop(d.dom.root_ref(), "PlaceId") {
            Some(Variant::Int64(i)) => i,
            _ => 0,
        };
        (key, place)
    };
    let flags = rustudio_core::client_flags::current();
    let flag = |name| {
        flags
            .as_ref()
            .and_then(|f| f.flag(name, place))
            .unwrap_or_else(|| rustudio_core::engine_flags::engine_variable(name) == Some("true"))
    };
    let tris = match build(
        &key,
        flag("WrapTextureTransferOptionalReferenceCage"),
        flag("ProjectionMeshKeepPartiallyCoveredFaces"),
    ) {
        Ok(tris) => tris,
        Err(err) => return Ok(Some(err)),
    };
    let Ok(bytes) = Budget::admit_wrap(lua, tris.len()) else {
        return Ok(Some("EditableMesh memory budget exceeded."));
    };
    world(lua)?.editable_budget.cache_projection(
        r,
        Projection {
            key,
            bytes,
            triangles: Arc::new(tris),
        },
    );
    Ok(None)
}

// Store only distinct UVs. The hash cell side equals the match radius,
// so every potential match lies in a neighboring cell or the same cell.
#[derive(Default)]
struct Uvs(HashMap<(i32, i32), Vec<Vec2>>);

impl Uvs {
    fn key(uv: Vec2) -> (i32, i32) {
        let p = (uv / mech::WRAP_UV_MATCH_SQUARED.sqrt()).floor();
        (p.x as i32, p.y as i32)
    }

    fn contains(&self, uv: Vec2) -> bool {
        let (x, y) = Self::key(uv);
        (-1..=1).any(|i| {
            (-1..=1).any(|j| {
                self.0
                    .get(&(x.saturating_add(i), y.saturating_add(j)))
                    .is_some_and(|vs| {
                        vs.iter()
                            .any(|v| v.distance_squared(uv) < mech::WRAP_UV_MATCH_SQUARED)
                    })
            })
        })
    }

    fn from_mesh(mesh: &Mesh) -> Self {
        let mut uvs = Self::default();
        for (_, f) in mesh.faces.iter() {
            for uv in f.uv.iter().filter_map(|id| mesh.uvs.get(*id)) {
                if uv.is_finite() && !uvs.contains(*uv) {
                    uvs.0.entry(Self::key(*uv)).or_default().push(*uv);
                }
            }
        }
        uvs
    }
}

fn build(key: &Inputs, optional: bool, partial: bool) -> Result<Vec<Triangle>, &'static str> {
    let reference = (!optional || key.reference != Content::none()).then_some(&key.reference);
    let mut project = projector(&key.cage, reference, key.origin, key.lo, key.hi)?;
    let mut tris = wrap::read_mesh(&key.mesh, |m| Ok(mesh_tris(m))).map_err(|_| FETCH)?;
    tris.retain_mut(|(p, uv)| {
        let mut count = 0;
        for i in 0..3 {
            let Some((mapped, covered)) = project(p[i]) else {
                return false;
            };
            p[i] *= key.scale;
            uv[i] = mapped;
            count += usize::from(covered);
        }
        if partial { count > 0 } else { count == 3 }
    });
    if tris.is_empty() {
        return Err(EMPTY);
    }
    tris.shrink_to_fit();
    Ok(tris)
}

/// Render UVs, normalized cage UVs and per-corner alpha weights.
pub(super) type UvTriangle = ([Vec2; 3], [Vec2; 3], [f32; 3]);

pub(super) fn map_uvs(
    mesh: &Content,
    cage: &Content,
    reference: &Content,
    origin: Xform,
    lo: Vec2,
    hi: Vec2,
) -> Result<Vec<UvTriangle>, &'static str> {
    let reference = (*reference != Content::none()).then_some(reference);
    let mut project = projector(cage, reference, origin, lo, hi)?;
    let tris = wrap::read_mesh(mesh, |m| Ok(mesh_tris(m))).map_err(|_| FETCH)?;
    Ok(tris
        .into_iter()
        .filter_map(|(p, uv)| {
            let mut mapped = [Vec2::ZERO; 3];
            let mut weights = [0.; 3];
            for i in 0..3 {
                let (point, covered) = project(p[i])?;
                mapped[i] = point;
                weights[i] = if covered { 1. } else { 0. };
            }
            Some((uv, mapped, weights))
        })
        .collect())
}

/// Build the search tree once per operation and share each distinct render
/// vertex lookup, even when UV seams duplicate it across several faces.
fn projector(
    cage: &Content,
    reference: Option<&Content>,
    origin: Xform,
    min: Vec2,
    max: Vec2,
) -> Result<impl FnMut(Vec3) -> Option<(Vec2, bool)> + use<>, &'static str> {
    let mut cage = wrap::read_mesh(cage, |m| Ok(mesh_tris(m))).map_err(|_| FETCH)?;
    if let Some(reference) = reference {
        let uvs = wrap::read_mesh(reference, |m| Ok(Uvs::from_mesh(m))).map_err(|_| FETCH)?;
        cage.retain(|(_, uv)| uv.iter().all(|&u| uvs.contains(u)));
    }
    cage.retain(|(p, uv)| p.iter().all(|x| x.is_finite()) && uv.iter().all(|x| x.is_finite()));
    if cage.is_empty() {
        return Err(TRANSFER);
    }
    let mut lo = Vec2::splat(f32::INFINITY);
    let mut hi = -lo;
    for &uv in cage.iter().flat_map(|(_, uv)| uv) {
        lo = lo.min(uv);
        hi = hi.max(uv);
    }
    lo = Vec2::select(min.is_finite_mask(), min, lo);
    hi = Vec2::select(max.is_finite_mask(), max, hi);
    if (hi - lo).abs().min_element() <= f32::EPSILON {
        return Err(TRANSFER);
    }
    // The V interval is mirrored within its UV tiles.
    let edge = |v: f32, min: bool| {
        if (v - v.round()).abs() < mech::WRAP_UV_TILE_EPSILON {
            v.round()
        } else if min {
            v.floor()
        } else {
            v.ceil()
        }
    };
    let sum = edge(lo.y, true) + edge(hi.y, false);
    (lo.y, hi.y) = (sum - hi.y, sum - lo.y);
    let tree = MeshBvh::build(Arc::new(cage.iter().map(|(p, _)| *p).collect()));
    let mut mapped = HashMap::new();
    Ok(move |v: Vec3| {
        *mapped
            .entry(v.to_array().map(f32::to_bits))
            .or_insert_with(|| {
                let q = origin.to_local_point(v);
                let (k, b) =
                    tree.nearest_triangle(q, |[a, b, c]| Mesh::closest_on_tri(q, a, b, c))?;
                let [a, c, d] = cage[k].1;
                let uv = a * b.x + c * b.y + d * b.z;
                Some((
                    (uv - lo) / (hi - lo),
                    uv.cmpge(lo).all() && uv.cmple(hi).all(),
                ))
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_transfer_nearest_matches_triangle_scan() {
        let mut faces: Vec<_> = (0..32)
            .map(|i| {
                let p = Vec3::new(((i * 13) % 32) as f32, 0.0, 0.0);
                [p, p + Vec3::X, p + Vec3::Y]
            })
            .collect();
        faces.push(faces[0]);
        let tree = MeshBvh::build(Arc::new(faces));
        for i in 0..130 {
            let p = Vec3::new(i as f32 / 4.0, 0.125, 0.25);
            let closest = |[a, b, c]: [Vec3; 3]| Mesh::closest_on_tri(p, a, b, c);
            let scan = tree
                .tris
                .iter()
                .enumerate()
                .map(|(k, &tri)| {
                    let (q, b) = closest(tri);
                    (p.distance_squared(q), k, b)
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .unwrap();
            assert_eq!(tree.nearest_triangle(p, closest), Some((scan.1, scan.2)));
        }
    }

    #[test]
    fn wrap_transfer_uv_match_strict_radius_across_cell_boundaries() {
        let mut uvs = Uvs::default();
        let p = Vec2::new(3.5, 0.5);
        let delta = Vec2::X * mech::WRAP_UV_MATCH_SQUARED.sqrt();
        uvs.0.insert(Uvs::key(p), vec![p]);
        assert!(uvs.contains(p - delta * 0.5));
        assert!(!uvs.contains(p + delta));
    }
}
