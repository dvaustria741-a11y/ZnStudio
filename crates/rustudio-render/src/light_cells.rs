//! Local lights listed per world cell, so a surface walks only the lights
//! that can reach it instead of every light in the frame (shader.wgsl
//! `light_span`). Studio's Future lighting clusters its lights in a froxel
//! grid; rustudio uses three nested cascades:
//! - Cascade 0 (near): a fine 24-stud grid around the camera (`576×288×576`).
//! - Cascade 1 (mid): a 160-stud grid around the camera (`3840×1920×3840`)
//!   listing only lights whose reach extends past Cascade 0.
//! - Cascade 2 (far): a coarse grid fitted to the tight world AABB of any
//!   remaining light whose reach extends past Cascade 1.
//!
//! Any surface outside all three cascades is guaranteed out of every light's
//! reach and returns an empty span (0 lights walked). Only if total listings
//! exceed `LIGHT_CELL_MAX_ENTRIES` does the buffer write a disabled header
//! and fall back to walking every light.
//!
//! The buffer (`light_cells` in shader.wgsl, u32 words):
//! - Header (`HEADER = 28` words):
//!   - 0..3: Cascade 0 origin (f32 bits), 3: Cascade 0 cell size (f32 bits;
//!     0 = grid disabled, walk every light), 4..7: Cascade 0 dims, 7: `cull_base`.
//!   - 8..11: Cascade 1 origin (f32 bits), 11: Cascade 1 cell size (f32 bits;
//!     0 = no lights past Cascade 0), 12..15: Cascade 1 dims, 15: `starts1`.
//!   - 16..19: Cascade 2 origin (f32 bits), 19: `starts2` (0 = no lights past
//!     Cascade 1), 20..23: Cascade 2 inverse cell size per axis (f32 bits),
//!     23: `indices_start`, 24..27: Cascade 2 dims, 27: reserved (0).
//! - Cascade 0 start table (`n0 + 1` words at offset `HEADER`), followed by
//!   Cascade 1 start table (`n1 + 1` words at `starts1`, when active) and
//!   Cascade 2 start table (`n2 + 1` words at `starts2`, when active).
//! - Concatenated light indices starting at `indices_start`.
//! - Concatenated cull records starting at `cull_base` (`CULL_WORDS` f32s per
//!   listing, in the same order as the indices: centre, reach, cone axis and
//!   cosine; shader.wgsl `light_culled`).

use crate::render::LightRaw;
use rustudio_core::mech::{
    LIGHT_CELL_DIMS, LIGHT_CELL_FAR_DIMS, LIGHT_CELL_MAX_ENTRIES, LIGHT_CELL_MID_DIMS, LIGHT_CELL_MID_STUDS,
    LIGHT_CELL_STUDS,
};

pub const HEADER: usize = 28;
/// Words per listing's cull record.
pub const CULL_WORDS: usize = 8;

fn cell_count(dims: [usize; 3]) -> usize {
    dims[0] * dims[1] * dims[2]
}

/// The buffer's maximum size in words: header, all three cascades' start
/// tables, indices and their cull records.
pub fn capacity_words() -> usize {
    HEADER
        + (cell_count(LIGHT_CELL_DIMS) + 1)
        + (cell_count(LIGHT_CELL_MID_DIMS) + 1)
        + (cell_count(LIGHT_CELL_FAR_DIMS) + 1)
        + (1 + CULL_WORDS) * LIGHT_CELL_MAX_ENTRIES
}

/// A header that turns the grid off (every surface walks every light).
pub fn disabled() -> [u32; HEADER] {
    [0; HEADER]
}

/// How far a light reaches from its position: its Range, and a
/// SurfaceLight lights from anywhere on its face (shader.wgsl light_point).
fn reach(l: &LightRaw) -> f32 {
    let mut r = l.pos_range[3];
    if l.color[3] > 1.5 {
        r += (l.surface_u[3] * l.surface_u[3] + l.surface_v[3] * l.surface_v[3]).sqrt();
    }
    r
}

/// Safety margin added to reach when assigning lights to cells against float
/// rounding (listing slightly more is only conservative, never drops a light).
const REACH_PAD: f32 = 1.0;

fn sphere_meets_cell(p_rel: [f32; 3], r_pad: f32, cell_size: [f32; 3], c: [i64; 3]) -> bool {
    let d2: f32 = (0..3)
        .map(|a| {
            let lo = c[a] as f32 * cell_size[a];
            let hi = lo + cell_size[a];
            let d = (lo - p_rel[a]).max(p_rel[a] - hi).max(0.0);
            d * d
        })
        .sum();
    d2 <= r_pad * r_pad
}

fn cell_inside_box(origin: [f32; 3], cell_size: [f32; 3], c: [i64; 3], inner_min: [f32; 3], inner_max: [f32; 3]) -> bool {
    (0..3).all(|a| {
        let lo = origin[a] + c[a] as f32 * cell_size[a];
        let hi = lo + cell_size[a];
        lo >= inner_min[a] && hi <= inner_max[a]
    })
}

fn extends_outside(pos: [f32; 3], r_pad: f32, box_min: [f32; 3], box_max: [f32; 3]) -> bool {
    (0..3).any(|a| pos[a] - r_pad < box_min[a] || pos[a] + r_pad > box_max[a])
}

struct CascadeSpan {
    light: u32,
    lo: [i64; 3],
    hi: [i64; 3],
    p_rel: [f32; 3],
    r_pad: f32,
}

/// Lists `lights` into up to three nested cascades around `camera` (and a
/// tight world AABB for lights reaching past the mid cascade) into `out`
/// (cleared first). With more listings than the buffer holds, writes only a
/// disabled header.
pub fn build(lights: &[LightRaw], camera: [f32; 3], out: &mut Vec<u32>) {
    out.clear();

    // ---- Cascade 0 (near, camera-centered)
    let size0 = LIGHT_CELL_STUDS;
    let dims0 = LIGHT_CELL_DIMS.map(|d| d as i64);
    let n0 = cell_count(LIGHT_CELL_DIMS);
    let origin0: [f32; 3] = std::array::from_fn(|a| ((camera[a] / size0).floor() - (dims0[a] / 2) as f32) * size0);
    let max0: [f32; 3] = std::array::from_fn(|a| origin0[a] + dims0[a] as f32 * size0);

    let mut spans0 = Vec::new();
    let mut beyond0: Vec<(u32, [f32; 3], f32)> = Vec::new();
    for (i, l) in lights.iter().enumerate() {
        let r = reach(l);
        if !(r > 0.0) {
            continue;
        }
        let pos = [l.pos_range[0], l.pos_range[1], l.pos_range[2]];
        let r_pad = r + REACH_PAD;
        if extends_outside(pos, r_pad, origin0, max0) {
            beyond0.push((i as u32, pos, r_pad));
        }
        let p_rel: [f32; 3] = std::array::from_fn(|a| pos[a] - origin0[a]);
        let mut lo = [0i64; 3];
        let mut hi = [0i64; 3];
        let mut overlaps = true;
        for a in 0..3 {
            lo[a] = (((p_rel[a] - r_pad) / size0).floor() as i64).max(0);
            hi[a] = (((p_rel[a] + r_pad) / size0).floor() as i64).min(dims0[a] - 1);
            if lo[a] > hi[a] {
                overlaps = false;
                break;
            }
        }
        if overlaps {
            spans0.push(CascadeSpan { light: i as u32, lo, hi, p_rel, r_pad });
        }
    }

    let idx0 = |x: i64, y: i64, z: i64| (x + dims0[0] * (y + dims0[1] * z)) as usize;
    let mut counts0 = vec![0u32; n0];
    let mut total0 = 0usize;
    let csize0 = [size0; 3];
    for s in &spans0 {
        for z in s.lo[2]..=s.hi[2] {
            for y in s.lo[1]..=s.hi[1] {
                for x in s.lo[0]..=s.hi[0] {
                    if sphere_meets_cell(s.p_rel, s.r_pad, csize0, [x, y, z]) {
                        counts0[idx0(x, y, z)] += 1;
                        total0 += 1;
                    }
                }
            }
        }
    }

    // ---- Cascade 1 (mid, camera-centered, active whenever any light reaches past Cascade 0)
    let has_c1 = !beyond0.is_empty();
    let size1 = if has_c1 { LIGHT_CELL_MID_STUDS } else { 0.0 };
    let dims1 = LIGHT_CELL_MID_DIMS.map(|d| d as i64);
    let n1 = if has_c1 { cell_count(LIGHT_CELL_MID_DIMS) } else { 0 };
    let origin1: [f32; 3] = if has_c1 {
        std::array::from_fn(|a| ((camera[a] / size1).floor() - (dims1[a] / 2) as f32) * size1)
    } else {
        [0.0; 3]
    };
    let max1: [f32; 3] = std::array::from_fn(|a| origin1[a] + dims1[a] as f32 * size1);

    let mut spans1 = Vec::new();
    let mut beyond1: Vec<(u32, [f32; 3], f32)> = Vec::new();
    let mut counts1 = if has_c1 { vec![0u32; n1] } else { Vec::new() };
    let mut total1 = 0usize;
    if has_c1 {
        for &(light, pos, r_pad) in &beyond0 {
            if extends_outside(pos, r_pad, origin1, max1) {
                beyond1.push((light, pos, r_pad));
            }
            let p_rel: [f32; 3] = std::array::from_fn(|a| pos[a] - origin1[a]);
            let mut lo = [0i64; 3];
            let mut hi = [0i64; 3];
            let mut overlaps = true;
            for a in 0..3 {
                lo[a] = (((p_rel[a] - r_pad) / size1).floor() as i64).max(0);
                hi[a] = (((p_rel[a] + r_pad) / size1).floor() as i64).min(dims1[a] - 1);
                if lo[a] > hi[a] {
                    overlaps = false;
                    break;
                }
            }
            if overlaps {
                spans1.push(CascadeSpan { light, lo, hi, p_rel, r_pad });
            }
        }
        let idx1 = |x: i64, y: i64, z: i64| (x + dims1[0] * (y + dims1[1] * z)) as usize;
        let csize1 = [size1; 3];
        for s in &spans1 {
            for z in s.lo[2]..=s.hi[2] {
                for y in s.lo[1]..=s.hi[1] {
                    for x in s.lo[0]..=s.hi[0] {
                        if !cell_inside_box(origin1, csize1, [x, y, z], origin0, max0)
                            && sphere_meets_cell(s.p_rel, s.r_pad, csize1, [x, y, z])
                        {
                            counts1[idx1(x, y, z)] += 1;
                            total1 += 1;
                        }
                    }
                }
            }
        }
    }

    // ---- Cascade 2 (far, fitted to tight world AABB of lights extending past Cascade 1)
    let has_c2 = !beyond1.is_empty();
    let dims2 = LIGHT_CELL_FAR_DIMS.map(|d| d as i64);
    let n2 = if has_c2 { cell_count(LIGHT_CELL_FAR_DIMS) } else { 0 };
    let mut origin2 = [0.0f32; 3];
    let mut csize2 = [1.0f32; 3];
    let mut inv_size2 = [0.0f32; 3];
    let mut spans2 = Vec::new();
    let mut counts2 = if has_c2 { vec![0u32; n2] } else { Vec::new() };
    let mut total2 = 0usize;
    if has_c2 {
        let mut min2 = [f32::INFINITY; 3];
        let mut max2 = [f32::NEG_INFINITY; 3];
        for &(_, pos, r_pad) in &beyond1 {
            for a in 0..3 {
                min2[a] = min2[a].min(pos[a] - r_pad);
                max2[a] = max2[a].max(pos[a] + r_pad);
            }
        }
        origin2 = min2;
        for a in 0..3 {
            // Extra +1.0 keeps max2 strictly inside [0, dims2[a]) after float division.
            let extent = (max2[a] - min2[a]).max(1.0) + 1.0;
            csize2[a] = extent / dims2[a] as f32;
            inv_size2[a] = 1.0 / csize2[a];
        }
        let idx2 = |x: i64, y: i64, z: i64| (x + dims2[0] * (y + dims2[1] * z)) as usize;
        for &(light, pos, r_pad) in &beyond1 {
            let p_rel: [f32; 3] = std::array::from_fn(|a| pos[a] - origin2[a]);
            let mut lo = [0i64; 3];
            let mut hi = [0i64; 3];
            for a in 0..3 {
                lo[a] = (((p_rel[a] - r_pad) * inv_size2[a]).floor() as i64).clamp(0, dims2[a] - 1);
                hi[a] = (((p_rel[a] + r_pad) * inv_size2[a]).floor() as i64).clamp(0, dims2[a] - 1);
            }
            for z in lo[2]..=hi[2] {
                for y in lo[1]..=hi[1] {
                    for x in lo[0]..=hi[0] {
                        if !cell_inside_box(origin2, csize2, [x, y, z], origin1, max1)
                            && sphere_meets_cell(p_rel, r_pad, csize2, [x, y, z])
                        {
                            counts2[idx2(x, y, z)] += 1;
                            total2 += 1;
                        }
                    }
                }
            }
            spans2.push(CascadeSpan { light, lo, hi, p_rel, r_pad });
        }
    }

    let total = total0 + total1 + total2;
    if total > LIGHT_CELL_MAX_ENTRIES {
        out.extend_from_slice(&disabled());
        return;
    }

    let starts1 = if has_c1 { (HEADER + n0 + 1) as u32 } else { 0 };
    let starts2 = if has_c2 { starts1 + (n1 + 1) as u32 } else { 0 };
    let tables_len = (n0 + 1) + if has_c1 { n1 + 1 } else { 0 } + if has_c2 { n2 + 1 } else { 0 };
    let indices_start = (HEADER + tables_len) as u32;
    let cull_base = indices_start + total as u32;

    out.reserve(HEADER + tables_len + total * (1 + CULL_WORDS));

    // ---- Header (28 words)
    out.extend(origin0.iter().map(|v| v.to_bits())); // 0..3
    out.push(size0.to_bits()); // 3
    out.extend(dims0.iter().map(|&d| d as u32)); // 4..7
    out.push(cull_base); // 7
    out.extend(origin1.iter().map(|v| v.to_bits())); // 8..11
    out.push(size1.to_bits()); // 11
    out.extend(dims1.iter().map(|&d| d as u32)); // 12..15
    out.push(starts1); // 15
    out.extend(origin2.iter().map(|v| v.to_bits())); // 16..19
    out.push(starts2); // 19
    out.extend(inv_size2.iter().map(|v| v.to_bits())); // 20..23
    out.push(indices_start); // 23
    out.extend(dims2.iter().map(|&d| d as u32)); // 24..27
    out.push(0); // 27
    debug_assert_eq!(out.len(), HEADER);

    // ---- Cell start tables
    let mut at = indices_start;
    for &c in &counts0 {
        out.push(at);
        at += c;
    }
    out.push(at);
    if has_c1 {
        debug_assert_eq!(out.len(), starts1 as usize);
        for &c in &counts1 {
            out.push(at);
            at += c;
        }
        out.push(at);
    }
    if has_c2 {
        debug_assert_eq!(out.len(), starts2 as usize);
        for &c in &counts2 {
            out.push(at);
            at += c;
        }
        out.push(at);
    }
    debug_assert_eq!(out.len(), indices_start as usize);
    debug_assert_eq!(at, cull_base);

    // ---- Light index entries for all active cascades
    out.resize(cull_base as usize, 0);
    {
        let mut fill0: Vec<u32> = out[HEADER..HEADER + n0].to_vec();
        for s in &spans0 {
            for z in s.lo[2]..=s.hi[2] {
                for y in s.lo[1]..=s.hi[1] {
                    for x in s.lo[0]..=s.hi[0] {
                        if sphere_meets_cell(s.p_rel, s.r_pad, csize0, [x, y, z]) {
                            let c = idx0(x, y, z);
                            out[fill0[c] as usize] = s.light;
                            fill0[c] += 1;
                        }
                    }
                }
            }
        }
    }
    if has_c1 {
        let s1 = starts1 as usize;
        let idx1 = |x: i64, y: i64, z: i64| (x + dims1[0] * (y + dims1[1] * z)) as usize;
        let csize1 = [size1; 3];
        let mut fill1: Vec<u32> = out[s1..s1 + n1].to_vec();
        for s in &spans1 {
            for z in s.lo[2]..=s.hi[2] {
                for y in s.lo[1]..=s.hi[1] {
                    for x in s.lo[0]..=s.hi[0] {
                        if !cell_inside_box(origin1, csize1, [x, y, z], origin0, max0)
                            && sphere_meets_cell(s.p_rel, s.r_pad, csize1, [x, y, z])
                        {
                            let c = idx1(x, y, z);
                            out[fill1[c] as usize] = s.light;
                            fill1[c] += 1;
                        }
                    }
                }
            }
        }
    }
    if has_c2 {
        let s2 = starts2 as usize;
        let idx2 = |x: i64, y: i64, z: i64| (x + dims2[0] * (y + dims2[1] * z)) as usize;
        let mut fill2: Vec<u32> = out[s2..s2 + n2].to_vec();
        for s in &spans2 {
            for z in s.lo[2]..=s.hi[2] {
                for y in s.lo[1]..=s.hi[1] {
                    for x in s.lo[0]..=s.hi[0] {
                        if !cell_inside_box(origin2, csize2, [x, y, z], origin1, max1)
                            && sphere_meets_cell(s.p_rel, s.r_pad, csize2, [x, y, z])
                        {
                            let c = idx2(x, y, z);
                            out[fill2[c] as usize] = s.light;
                            fill2[c] += 1;
                        }
                    }
                }
            }
        }
    }

    // ---- Cull records (same order as index entries)
    debug_assert_eq!(out.len(), cull_base as usize);
    for k in 0..total {
        let l = &lights[out[indices_start as usize + k] as usize];
        let surface = l.color[3] > 1.5;
        let r = (reach(l) * 1.0001 + 1e-3) * if surface { -1.0 } else { 1.0 };
        let cone = if l.color[3] > 0.5 && !surface { l.dir[3] } else { -2.0 };
        out.extend([l.pos_range[0], l.pos_range[1], l.pos_range[2], r, l.dir[0], l.dir[1], l.dir[2], cone].map(f32::to_bits));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn light(pos: [f32; 3], range: f32) -> LightRaw {
        LightRaw { pos_range: [pos[0], pos[1], pos[2], range], color: [1.0, 1.0, 1.0, 0.0], ..Default::default() }
    }

    /// The lights a point's cell lists across all cascades, as `light_span`
    /// in shader.wgsl reads them. `None` means the grid is disabled.
    fn listed(buf: &[u32], p: [f32; 3]) -> Option<Vec<u32>> {
        let size0 = f32::from_bits(buf[3]);
        if size0 <= 0.0 {
            return None;
        }
        // Cascade 0
        let o0 = [f32::from_bits(buf[0]), f32::from_bits(buf[1]), f32::from_bits(buf[2])];
        let d0 = [buf[4] as i64, buf[5] as i64, buf[6] as i64];
        let c0: [i64; 3] = std::array::from_fn(|a| ((p[a] - o0[a]) / size0).floor() as i64);
        if (0..3).all(|a| c0[a] >= 0 && c0[a] < d0[a]) {
            let i = HEADER + (c0[0] + d0[0] * (c0[1] + d0[1] * c0[2])) as usize;
            return Some(buf[buf[i] as usize..buf[i + 1] as usize].to_vec());
        }
        // Cascade 1
        let size1 = f32::from_bits(buf[11]);
        if size1 > 0.0 {
            let o1 = [f32::from_bits(buf[8]), f32::from_bits(buf[9]), f32::from_bits(buf[10])];
            let d1 = [buf[12] as i64, buf[13] as i64, buf[14] as i64];
            let c1: [i64; 3] = std::array::from_fn(|a| ((p[a] - o1[a]) / size1).floor() as i64);
            if (0..3).all(|a| c1[a] >= 0 && c1[a] < d1[a]) {
                let i = buf[15] as usize + (c1[0] + d1[0] * (c1[1] + d1[1] * c1[2])) as usize;
                return Some(buf[buf[i] as usize..buf[i + 1] as usize].to_vec());
            }
        }
        // Cascade 2
        let starts2 = buf[19] as usize;
        if starts2 > 0 {
            let o2 = [f32::from_bits(buf[16]), f32::from_bits(buf[17]), f32::from_bits(buf[18])];
            let inv2 = [f32::from_bits(buf[20]), f32::from_bits(buf[21]), f32::from_bits(buf[22])];
            let d2 = [buf[24] as i64, buf[25] as i64, buf[26] as i64];
            let c2: [i64; 3] = std::array::from_fn(|a| ((p[a] - o2[a]) * inv2[a]).floor() as i64);
            if (0..3).all(|a| c2[a] >= 0 && c2[a] < d2[a]) {
                let i = starts2 + (c2[0] + d2[0] * (c2[1] + d2[1] * c2[2])) as usize;
                return Some(buf[buf[i] as usize..buf[i + 1] as usize].to_vec());
            }
        }
        Some(Vec::new())
    }

    #[test]
    fn a_cell_lists_only_the_lights_that_reach_it() {
        let lights = [light([0.0, 5.0, 0.0], 20.0), light([100.0, 5.0, 0.0], 10.0)];
        let mut buf = Vec::new();
        build(&lights, [0.0, 5.0, 0.0], &mut buf);
        assert!(buf.len() <= capacity_words());
        assert_eq!(listed(&buf, [1.0, 5.0, 1.0]), Some(vec![0]));
        assert_eq!(listed(&buf, [100.0, 5.0, 1.0]), Some(vec![1]));
        assert_eq!(listed(&buf, [50.0, 5.0, 1.0]), Some(vec![]));
        // Every point a light reaches is in a cell that lists it.
        for p in [[19.0, 5.0, 0.0], [0.0, -14.0, 0.0], [-13.0, 13.0, 13.0]] {
            assert!(listed(&buf, p).unwrap().contains(&0), "{p:?}");
        }
    }

    #[test]
    fn a_surface_light_reaches_past_its_range_by_its_face() {
        let mut l = light([0.0, 0.0, 0.0], 4.0);
        l.color[3] = 2.0;
        l.surface_u = [1.0, 0.0, 0.0, 30.0];
        let mut buf = Vec::new();
        build(&[l], [0.0, 0.0, 0.0], &mut buf);
        assert_eq!(listed(&buf, [33.0, 0.0, 0.0]), Some(vec![0]));
    }

    #[test]
    fn distant_empty_space_returns_empty_not_fallback() {
        let mut buf = Vec::new();
        build(&[light([0.0, 0.0, 0.0], 10.0)], [0.0, 0.0, 0.0], &mut buf);
        // No light extends past Cascade 0, so Cascade 1 and 2 are skipped and
        // distant geometry walks zero lights.
        assert_eq!(f32::from_bits(buf[11]), 0.0);
        assert_eq!(buf[19], 0);
        assert_eq!(listed(&buf, [10_000.0, 0.0, 0.0]), Some(vec![]));
    }

    #[test]
    fn mid_and_far_cascades_cover_distant_lights_without_polluting_empty_mountains() {
        // One near light, one mid-range light (~900 studs), one very distant light (~11,500 studs).
        let lights = [
            light([10.0, 0.0, 0.0], 20.0),
            light([900.0, 50.0, 0.0], 40.0),
            light([11_500.0, 100.0, -500.0], 60.0),
        ];
        let mut buf = Vec::new();
        build(&lights, [0.0, 0.0, 0.0], &mut buf);
        assert!(buf.len() <= capacity_words());
        // Near light in Cascade 0
        assert_eq!(listed(&buf, [12.0, 0.0, 0.0]), Some(vec![0]));
        // Mid light in Cascade 1
        assert!(listed(&buf, [935.0, 50.0, 0.0]).unwrap().contains(&1));
        // Far light in Cascade 2
        assert!(listed(&buf, [11_550.0, 100.0, -500.0]).unwrap().contains(&2));
        // Distant mountain at (-1500, 350, -300) is far from all lights: empty list!
        assert_eq!(listed(&buf, [-1500.0, 350.0, -300.0]), Some(vec![]));
        // Empty space beyond everything: empty list!
        assert_eq!(listed(&buf, [-50_000.0, 0.0, 0.0]), Some(vec![]));
    }

    #[test]
    fn boundary_straddling_lights_appear_on_both_sides() {
        // Cascade 0 half-extent is 12 * 24 = 288 studs; Cascade 1 half-extent is 12 * 160 = 1920 studs.
        let lights = [
            light([288.0, 0.0, 0.0], 30.0),  // straddles Cascade 0 / Cascade 1
            light([1920.0, 0.0, 0.0], 50.0), // straddles Cascade 1 / Cascade 2
        ];
        let mut buf = Vec::new();
        build(&lights, [0.0, 0.0, 0.0], &mut buf);
        // Both sides of Cascade 0 boundary see light 0
        assert!(listed(&buf, [270.0, 0.0, 0.0]).unwrap().contains(&0));
        assert!(listed(&buf, [305.0, 0.0, 0.0]).unwrap().contains(&0));
        // Both sides of Cascade 1 boundary see light 1
        assert!(listed(&buf, [1890.0, 0.0, 0.0]).unwrap().contains(&1));
        assert!(listed(&buf, [1955.0, 0.0, 0.0]).unwrap().contains(&1));
    }

    #[test]
    fn a_light_skips_the_cells_its_sphere_misses() {
        // A Range-40 light at a cell's centre: its bounding box spans two
        // cells each way; its sphere misses the cell two out on every axis
        // (62 studs off) and reaches the one two out along x (36 studs).
        let c = LIGHT_CELL_STUDS * 0.5;
        let two = LIGHT_CELL_STUDS * 2.0 + 1.0;
        let mut buf = Vec::new();
        build(&[light([c, c, c], 40.0)], [c, c, c], &mut buf);
        assert_eq!(listed(&buf, [c + two, c + two, c + two]), Some(vec![]));
        assert_eq!(listed(&buf, [c + two, c, c]), Some(vec![0]));
    }

    #[test]
    fn each_listing_has_its_lights_cull_record() {
        let mut spot = light([5.0, 10.0, 5.0], 30.0);
        spot.color[3] = 1.0;
        spot.dir = [0.0, -1.0, 0.0, 0.5];
        let mut surface = light([-5.0, 10.0, 5.0], 8.0);
        surface.color[3] = 2.0;
        surface.surface_u = [1.0, 0.0, 0.0, 3.0];
        surface.surface_v = [0.0, 0.0, 1.0, 4.0];
        let far = light([900.0, 50.0, 0.0], 25.0);
        let mut buf = Vec::new();
        build(&[light([0.0, 5.0, 0.0], 20.0), spot, surface, far], [0.0, 5.0, 0.0], &mut buf);
        assert!(buf.len() <= capacity_words());
        let first = buf[23] as usize;
        let base = buf[7] as usize;
        let total = base - first;
        assert_eq!(buf.len(), base + total * CULL_WORDS);
        for k in 0..total {
            let rec: Vec<f32> = buf[base + k * CULL_WORDS..base + (k + 1) * CULL_WORDS].iter().map(|w| f32::from_bits(*w)).collect();
            match buf[first + k] {
                0 => assert_eq!((rec[0], rec[1], rec[3] >= 20.0, rec[7]), (0.0, 5.0, true, -2.0)),
                1 => assert_eq!((rec[1], rec[3] >= 30.0, rec[5], rec[7]), (10.0, true, -1.0, 0.5)),
                // (a SurfaceLight's reach is its range and its face's half diagonal, negated)
                2 => assert!(rec[3] <= -13.0 && rec[7] == -2.0, "{rec:?}"),
                3 => assert_eq!((rec[0], rec[1], rec[3] >= 25.0, rec[7]), (900.0, 50.0, true, -2.0)),
                other => panic!("unexpected light index {other}"),
            }
        }
    }
}
