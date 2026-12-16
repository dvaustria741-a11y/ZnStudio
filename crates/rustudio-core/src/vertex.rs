//! The part-mesh vertex: what the mesh loader, the asset cache and the
//! EditableMesh store hand to the renderer, so it lives below all of them.

use bytemuck::{Pod, Zeroable};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug, PartialEq)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub projection: [f32; 4],
    /// Per-vertex colour (sRGB 0..1); alpha 0 = use the part's Color.
    pub color: [f32; 4],
}

/// Corners in the renderer's layout from a mesh's arrays: positions and
/// normals per corner, the rest optional (zero when absent).
pub fn corners(
    positions: &[glam::Vec3],
    normals: &[glam::Vec3],
    uvs: &[glam::Vec2],
    colors: &[glam::Vec4],
    planes: &[glam::Vec4],
) -> Vec<Vertex> {
    positions
        .iter()
        .zip(normals)
        .enumerate()
        .map(|(i, (p, n))| Vertex {
            pos: p.to_array(),
            normal: n.to_array(),
            projection: planes.get(i).map(|p| p.to_array()).unwrap_or([0.0; 4]),
            uv: uvs.get(i).map(|u| u.to_array()).unwrap_or([0.0, 0.0]),
            color: colors.get(i).map(|c| c.to_array()).unwrap_or([0.0; 4]),
        })
        .collect()
}

/// Shares identical corners: the unique vertices and an index per corner,
/// None as soon as more than `max_unique` are needed.
pub fn indexed(verts: &[Vertex], max_unique: usize) -> Option<(Vec<Vertex>, Vec<u32>)> {
    use std::collections::hash_map::Entry;

    let mut seen = std::collections::HashMap::<&[u8], u32>::with_capacity(verts.len().min(max_unique));
    let mut unique: Vec<Vertex> = Vec::new();
    let mut index = Vec::with_capacity(verts.len());
    for v in verts {
        let at = match seen.entry(bytemuck::bytes_of(v)) {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => {
                if unique.len() == max_unique {
                    return None;
                }
                let at = unique.len() as u32;
                entry.insert(at);
                unique.push(*v);
                at
            }
        };
        index.push(at);
    }
    Some((unique, index))
}

/// The unit-space box `points` lie in (None when there are none).
pub fn bounds_of(points: impl Iterator<Item = [f32; 3]>) -> Option<(glam::Vec3, glam::Vec3)> {
    points.fold(None, |b: Option<(glam::Vec3, glam::Vec3)>, p| {
        let p = glam::Vec3::from(p);
        Some(b.map_or((p, p), |(lo, hi)| (lo.min(p), hi.max(p))))
    })
}

/// A triangle list made ready for its GPU upload where it was parsed (the
/// asset workers), so the render thread only copies it: the corners in the
/// renderer's layout, shared through an index when that saves at least a
/// quarter of them (the renderer's own rule for a mesh that fits a buffer),
/// their box, and the mesh's levels of detail with LOD0's own box.
#[derive(Debug, Clone, Default)]
pub struct Prepared {
    /// Every corner, in order; empty when `indexed` holds them.
    pub corners: Vec<Vertex>,
    /// (unique vertices, index per corner)
    pub indexed: Option<(Vec<Vertex>, Vec<u32>)>,
    /// The number of corners.
    pub count: usize,
    pub bounds: Option<(glam::Vec3, glam::Vec3)>,
    pub lods: crate::mesh::MeshLods,
    /// The box of LOD0's corners when `lods` has levels.
    pub lod0_bounds: Option<(glam::Vec3, glam::Vec3)>,
}

impl Prepared {
    /// Corners that fit in fewer than 48 stay a list; otherwise shared when
    /// sharing drops at least a quarter of them.
    pub fn new(corners: Vec<Vertex>, lods: crate::mesh::MeshLods) -> Self {
        let count = corners.len();
        let bounds = bounds_of(corners.iter().map(|v| v.pos));
        let lod0_bounds = match lods.face_offsets.as_slice() {
            [0, first_end, _, ..] => {
                let end = (*first_end as usize * 3).min(count);
                bounds_of(corners[..end].iter().map(|v| v.pos))
            }
            _ => None,
        };
        let indexed = (count >= 48).then(|| indexed(&corners, count - count.div_ceil(4))).flatten();
        let corners = if indexed.is_some() { Vec::new() } else { corners };
        Prepared { corners, indexed, count, bounds, lods, lod0_bounds }
    }

    /// The corners in order (rebuilt from the index when shared).
    pub fn corner_list(&self) -> std::borrow::Cow<'_, [Vertex]> {
        match &self.indexed {
            Some((unique, index)) => std::borrow::Cow::Owned(index.iter().map(|i| unique[*i as usize]).collect()),
            None => std::borrow::Cow::Borrowed(&self.corners),
        }
    }

    /// Bytes the upload copies.
    pub fn bytes(&self) -> usize {
        let v = std::mem::size_of::<Vertex>();
        match &self.indexed {
            Some((unique, index)) => unique.len() * v + index.len() * 4,
            None => self.corners.len() * v,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad_strip(n: usize) -> Vec<Vertex> {
        // n quads side by side, two triangles each: 6 corners, 4 unique.
        let mut v = Vec::new();
        for q in 0..n {
            let x = q as f32;
            let c = |dx: f32, y: f32| Vertex { pos: [x + dx, y, 0.0], normal: [0.0, 0.0, 1.0], uv: [0.0; 2], projection: [0.0; 4], color: [0.0; 4] };
            v.extend([c(0.0, 0.0), c(1.0, 0.0), c(1.0, 1.0), c(0.0, 0.0), c(1.0, 1.0), c(0.0, 1.0)]);
        }
        v
    }

    #[test]
    fn prepared_shares_corners_and_gives_them_back_in_order() {
        let corners = quad_strip(10);
        let p = Prepared::new(corners.clone(), Default::default());
        assert_eq!(p.count, 60);
        let (unique, index) = p.indexed.as_ref().expect("shared: 22 of 60 corners are unique");
        assert_eq!(unique.len(), 22);
        assert_eq!(index.len(), 60);
        assert!(p.corners.is_empty());
        assert_eq!(p.corner_list().as_ref(), corners.as_slice());
        assert_eq!(p.bounds, Some((glam::Vec3::ZERO, glam::Vec3::new(10.0, 1.0, 0.0))));
    }

    #[test]
    fn prepared_keeps_small_meshes_and_measures_lod0() {
        let corners = quad_strip(2);
        let lods = crate::mesh::MeshLods { face_offsets: vec![0, 2, 4], ..Default::default() };
        let p = Prepared::new(corners.clone(), lods);
        assert!(p.indexed.is_none());
        assert_eq!(p.corners, corners);
        assert_eq!(p.lod0_bounds, Some((glam::Vec3::ZERO, glam::Vec3::new(1.0, 1.0, 0.0))));
    }
}
