//! Shared attachment frames. Ancestor Bone.Transform affects descendants.
//! A Bone's own Transform appears only in its transformed frame.
use glam::{Mat3, Vec3};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::ustr;
use crate::{doc::{self, Document}, math::Xform};

fn identity() -> Xform { Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY } }
fn frame(d: &Document, r: Ref, key: &str) -> Xform {
    match d.prop(r, key) { Some(Variant::CFrame(c)) => Xform::from_cframe(&c), _ => identity() }
}
pub fn compose(a: Xform, b: Xform) -> Xform {
    Xform { pos: a.apply(b.pos), rot: a.rot * b.rot }
}

/// True when `class` is a `Model` PVInstance (including subclasses like `Actor`
/// and `Tool`) that supplies a pivot frame for child Attachments, excluding
/// `WorldRoot` containers (`Workspace`, `WorldModel`) whose children sit in
/// world space.
pub fn is_model_host(class: &str) -> bool {
    doc::is_a(class, "Model") && !doc::is_a(class, "WorldRoot")
}

/// A BasePart's pivot (`CFrame * PivotOffset`).
pub fn part_pivot(d: &Document, r: Ref) -> Option<Xform> {
    static KEYS: std::sync::LazyLock<[rbx_dom_weak::Ustr; 2]> =
        std::sync::LazyLock::new(|| [ustr("CFrame"), ustr("PivotOffset")]);
    let [k_cframe, k_offset] = *KEYS;
    let inst = d.dom.get_by_ref(r)?;
    let cf = match inst.properties.get(&k_cframe) {
        Some(Variant::CFrame(cf)) => *cf,
        Some(_) => return None,
        None => match d.prop_key(r, k_cframe) {
            Some(Variant::CFrame(cf)) => cf,
            _ => return None,
        },
    };
    let base = Xform::from_cframe(&cf);
    Some(match inst.properties.get(&k_offset) {
        Some(Variant::CFrame(o)) => compose(base, Xform::from_cframe(o)),
        Some(_) => base,
        None => match d.prop_key(r, k_offset) {
            Some(Variant::CFrame(o)) => compose(base, Xform::from_cframe(&o)),
            _ => base,
        },
    })
}

/// A Model's pivot (`Model:GetPivot()`): `PrimaryPart.CFrame * PivotOffset`,
/// else `WorldPivotData`, else the bounding-box center of its descendant
/// non-Terrain BaseParts in the largest-ground-area part's basis (or identity
/// if empty).
pub fn model_pivot(d: &Document, r: Ref) -> Xform {
    static KEYS: std::sync::LazyLock<[rbx_dom_weak::Ustr; 5]> = std::sync::LazyLock::new(|| {
        [
            ustr("PrimaryPart"),
            ustr("WorldPivotData"),
            ustr("WorldPivot"),
            ustr("CFrame"),
            ustr("Size"),
        ]
    });
    let [k_primary, k_pivot, k_world_pivot, k_cframe, k_size] = *KEYS;
    let Some(root_inst) = d.dom.get_by_ref(r) else {
        return identity();
    };
    if let Some(Variant::Ref(pp)) = root_inst.properties.get(&k_primary) {
        if pp.is_some() {
            if let Some(pivot) = part_pivot(d, *pp) {
                return pivot;
            }
        }
    }
    match root_inst.properties.get(&k_pivot) {
        Some(Variant::OptionalCFrame(Some(cf))) | Some(Variant::CFrame(cf)) => {
            return Xform::from_cframe(cf);
        }
        _ => {}
    }
    if let Some(Variant::CFrame(cf)) = root_inst.properties.get(&k_world_pivot) {
        return Xform::from_cframe(cf);
    }
    let mut parts: Vec<(Xform, Vec3)> = Vec::new();
    let mut stack: Vec<Ref> = root_inst.children().iter().rev().copied().collect();
    let mut best_basis: Option<Xform> = None;
    let mut best_ground: f64 = -1.0;
    while let Some(cur) = stack.pop() {
        let Some(i) = d.dom.get_by_ref(cur) else { continue };
        if (i.class == "Part" || doc::is_a(&i.class, "BasePart")) && i.class != "Terrain" {
            let cf = match i.properties.get(&k_cframe) {
                Some(Variant::CFrame(cf)) => Some(*cf),
                Some(_) => None,
                None => match d.prop_key(i.referent(), k_cframe) {
                    Some(Variant::CFrame(cf)) => Some(cf),
                    _ => None,
                },
            };
            if let Some(cf) = cf {
                let xf = Xform::from_cframe(&cf);
                let size = match i.properties.get(&k_size) {
                    Some(Variant::Vector3(s)) => Vec3::new(s.x, s.y, s.z),
                    Some(_) => Vec3::ZERO,
                    None => match d.prop_key(i.referent(), k_size) {
                        Some(Variant::Vector3(s)) => Vec3::new(s.x, s.y, s.z),
                        _ => Vec3::ZERO,
                    },
                };
                let m = xf.rot;
                let gx = (m.x_axis.x.abs() as f64) * (size.x as f64)
                    + (m.y_axis.x.abs() as f64) * (size.y as f64)
                    + (m.z_axis.x.abs() as f64) * (size.z as f64);
                let gz = (m.x_axis.z.abs() as f64) * (size.x as f64)
                    + (m.y_axis.z.abs() as f64) * (size.y as f64)
                    + (m.z_axis.z.abs() as f64) * (size.z as f64);
                let ground = gx * gz;
                if ground > best_ground {
                    best_ground = ground;
                    best_basis = Some(xf);
                }
                parts.push((xf, size * 0.5));
            }
        }
        for &c in i.children().iter().rev() {
            stack.push(c);
        }
    }
    if let Some(basis) = best_basis {
        let inv_rot = basis.rot.transpose();
        let inv_pos = -(inv_rot * basis.pos);
        let (mut mn, mut mx) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
        for (xf, half) in parts {
            let rel_rot = inv_rot * xf.rot;
            let rel_pos = inv_rot * xf.pos + inv_pos;
            for corner in 0..8 {
                let sx = if corner & 1 == 0 { -half.x } else { half.x };
                let sy = if corner & 2 == 0 { -half.y } else { half.y };
                let sz = if corner & 4 == 0 { -half.z } else { half.z };
                let pt = rel_pos + rel_rot * Vec3::new(sx, sy, sz);
                mn = mn.min(pt);
                mx = mx.max(pt);
            }
        }
        let center_local = (mn + mx) * 0.5;
        Xform {
            pos: basis.pos + basis.rot * center_local,
            rot: basis.rot,
        }
    } else {
        identity()
    }
}

pub fn local(d: &Document, r: Ref, transformed: bool) -> Xform {
    let cf = frame(d, r, "CFrame");
    if transformed && d.class_of(r).is_some_and(|c| c == "Bone") {
        compose(cf, frame(d, r, "Transform"))
    } else { cf }
}
pub fn parent(d: &Document, r: Ref, transformed: bool) -> Option<Xform> {
    let mut chain = Vec::new();
    let mut cur = d.dom.get_by_ref(r)?.parent();
    // (a parent cycle can't be built through Parent; the bound stands in
    // for the visited set, which was an allocation per read)
    let mut steps = 0u32;
    while let Some(i) = d.dom.get_by_ref(cur) {
        steps += 1;
        if steps > 4096 { return None; }
        if doc::is_a(&i.class, "Attachment") {
            chain.push(cur);
            cur = i.parent();
        } else if doc::is_a(&i.class, "BasePart") {
            let mut result = if i.class != "Terrain" && doc::is_a(&i.class, "BasePart") {
                frame(d, cur, "CFrame")
            } else { identity() };
            for a in chain.into_iter().rev() { result = compose(result, local(d, a, transformed)); }
            return Some(result);
        } else if is_model_host(&i.class) {
            let mut result = model_pivot(d, cur);
            for a in chain.into_iter().rev() { result = compose(result, local(d, a, transformed)); }
            return Some(result);
        } else if i.class == "Camera" {
            let mut result = frame(d, cur, "CFrame");
            for a in chain.into_iter().rev() { result = compose(result, local(d, a, transformed)); }
            return Some(result);
        } else {
            cur = i.parent();
        }
    }
    let mut result = identity();
    for a in chain.into_iter().rev() { result = compose(result, local(d, a, transformed)); }
    Some(result)
}
pub fn world(d: &Document, r: Ref, transformed: bool) -> Option<Xform> {
    Some(compose(parent(d, r, true)?, local(d, r, transformed)))
}

/// Resolves an Attachment or Bone (including nested Attachments/Bones) to its
/// owning BasePart and frame in that part's local space, without round-tripping
/// through the part's world CFrame.
pub fn in_part(d: &Document, r: Ref, transformed: bool) -> Option<(Ref, Xform)> {
    let mut chain = Vec::new();
    let mut cur = d.dom.get_by_ref(r)?.parent();
    let mut steps = 0u32;
    while let Some(i) = d.dom.get_by_ref(cur) {
        steps += 1;
        if steps > 4096 { return None; }
        if doc::is_a(&i.class, "Attachment") {
            chain.push(cur);
            cur = i.parent();
        } else if doc::is_a(&i.class, "BasePart") {
            if chain.is_empty() {
                return Some((cur, local(d, r, transformed)));
            }
            let mut result = identity();
            for a in chain.into_iter().rev() {
                result = compose(result, local(d, a, true));
            }
            result = compose(result, local(d, r, transformed));
            return Some((cur, result));
        } else {
            cur = i.parent();
        }
    }
    None
}

#[cfg(test)]
#[path = "selftest/attachment.rs"]
mod tests;
