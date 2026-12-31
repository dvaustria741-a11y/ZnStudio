//! Reads `CSGPHS` data: the collision hulls stored with MeshParts and unions.
//! rbx_mesh by krakow10 was the reference for the layouts (CREDITS.md). What
//! is accepted and how it is used matches Studio.
//!
//! Numbers are little-endian. `"CSGPHS"` and a u32 version, then:
//!
//! - 0: `"BLOCK"`, or nothing: the part's box.
//! - 1, 2: refused. There is nothing newer than 8.
//! - 3, 4, 5: hulls until the end.
//! - 6: mass data, then hulls until the end.
//! - 7: u8 geometry type, mass data, then hulls until the end, or one packed
//!   set of hulls for types 4 and 5.
//! - 8: u8 geometry type, an unused byte, a zstd frame. No mass data.
//!
//! Mass data: volume, centre of mass (3 floats) and the inertia about it (xx,
//! xy, xz, yy, yz, zz), at density 1 and InitialSize.
//!
//! A hull: u32 16 and an offset, u32 16 and a rotation (neither is applied),
//! u32 float count, u32 4, the corners; u32 index count, the triangles.
//!
//! A packed set: u32 1, its own version (u8); then five arrays, each a u32
//! count and a u32 item size: corners, indices, face planes and bounds as
//! single numbers, and per hull the ends of its corners, indices and planes;
//! u32 4, u32 how many hulls have faces.
//!
//! The unpacked frame of version 8:
//!
//! - u32 hull count, vertex count, triangle count, most vertices in one hull,
//!   most triangles in one hull, extra-block bytes, CLERS bit count, CLERS
//!   bytes, vertex bytes; f32×6 bounds; the extra block; the CLERS words; the
//!   vertices (f32×3, hull after hull).
//! - CLERS: Rossignac's Edgebreaker codes per hull, C `0`, S `100`, R `101`,
//!   L `110`, E `111`, written most significant bit first into u32 words (the
//!   last, partial word right-aligned); the first triangle has no symbol. A
//!   hull's symbols end when its E's close every S (depth from 1 to 0); its
//!   vertex count is its C count + 3 (the code only splits the vertex list
//!   into hulls here: each piece is convex, so its faces are its hull's).
//! - Extra block (pieces Edgebreaker can't take, e.g. flat double-sided
//!   quads): u32 n, n u32 index offsets, the indices; u32 n, n u32 float
//!   offsets, the floats. Hull k is between offsets k and k + 1 of each.

use std::io::Read;

use glam::Vec3;
use rustudio_core::mech::{CSGPHS_MAX_BYTES, CSGPHS_MAX_COORD, CSGPHS_MAX_VERTS};

use crate::physics_mesh::{MassProps, FIDELITY_DEFAULT, FIDELITY_HULL, FIDELITY_PRECISE, FIDELITY_TUNABLE};

pub(crate) struct RawHull {
    pub points: Vec<Vec3>,
    /// Its triangles where they are stored as indices (not in version 8's CLERS hulls).
    pub faces: Vec<[u32; 3]>,
}

pub(crate) struct CollisionData {
    pub version: u32,
    /// Enum.CollisionFidelity the hulls were made for.
    pub fidelity: u32,
    /// As stored (versions 6 and 7), valid or not.
    pub mass: Option<MassProps>,
    pub hulls: Vec<RawHull>,
}

/// The bytes not read yet. Sizes come from the file, so each is checked
/// against what is left before anything is allocated for it.
struct Rest<'a>(&'a [u8]);

impl<'a> Rest<'a> {
    fn take(&mut self, bytes: usize) -> Result<&'a [u8], String> {
        let (head, tail) = self.0.split_at_checked(bytes).ok_or("cut off")?;
        self.0 = tail;
        Ok(head)
    }

    /// `count` items of `size` bytes.
    fn items(&mut self, count: u32, size: usize) -> Result<&'a [u8], String> {
        self.take((count as usize).checked_mul(size).ok_or("cut off")?)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32_at(self.take(4)?, 0))
    }

    fn expect(&mut self, value: u32, what: &str) -> Result<(), String> {
        let got = self.u32()?;
        if got == value { Ok(()) } else { Err(format!("{what} is {got}, not {value}")) }
    }
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]])
}

fn vec3_at(b: &[u8], i: usize) -> Vec3 {
    Vec3::new(f32::from_bits(u32_at(b, i)), f32::from_bits(u32_at(b, i + 1)), f32::from_bits(u32_at(b, i + 2)))
}

fn points(floats: &[u8]) -> Result<Vec<Vec3>, String> {
    if floats.len() % 12 != 0 {
        return Err("a corner is not three numbers".into());
    }
    let points: Vec<Vec3> = floats.chunks_exact(12).map(|b| vec3_at(b, 0)).collect();
    // (Also false for NaN.)
    if points.iter().all(|p| p.abs().cmple(Vec3::splat(CSGPHS_MAX_COORD)).all()) {
        Ok(points)
    } else {
        Err("a corner is out of range".into())
    }
}

fn faces(indices: &[u8], points: usize) -> Result<Vec<[u32; 3]>, String> {
    if indices.len() % 12 != 0 {
        return Err("a triangle is not three corners".into());
    }
    let faces: Vec<[u32; 3]> = indices.chunks_exact(12).map(|b| [0, 1, 2].map(|i| u32_at(b, i))).collect();
    if faces.iter().flatten().all(|&i| (i as usize) < points) {
        Ok(faces)
    } else {
        Err("a triangle uses a corner that isn't there".into())
    }
}

/// None: the part's box.
pub(crate) fn read(blob: &[u8]) -> Result<Option<CollisionData>, String> {
    let mut r = Rest(blob.strip_prefix(b"CSGPHS").ok_or("not CSGPHS data")?);
    let version = r.u32()?;
    let data = match version {
        0 if r.0.is_empty() || r.0.starts_with(b"BLOCK") => return Ok(None),
        3..=7 => read_plain(r, version)?,
        8 => read_packed_frame(r)?,
        _ => return Err(format!("version {version} is not supported")),
    };
    let (verts, tris) = data.hulls.iter().fold((0, 0), |(v, t), h| (v + h.points.len(), t + h.faces.len()));
    if verts > CSGPHS_MAX_VERTS || tris > 2 * CSGPHS_MAX_VERTS {
        return Err(format!("too large: {verts} corners, {tris} triangles"));
    }
    Ok(Some(data))
}

/// The geometry type says how the hulls were made. Studio collides with them
/// whatever it is, and derives CollisionFidelity from it.
fn fidelity_of(geometry_type: u8) -> Result<u32, String> {
    Ok(match geometry_type {
        1 => FIDELITY_HULL,
        // 4 and 5: unions made by a running game. 6: a newer way to split a mesh.
        2 | 5 | 6 => FIDELITY_DEFAULT,
        3 | 4 => FIDELITY_PRECISE,
        7 => FIDELITY_TUNABLE,
        // Not recorded. Studio's CollisionFidelity reads Box here, but the
        // part still collides with its hulls, which Box would drop.
        0 => FIDELITY_DEFAULT,
        t => return Err(format!("geometry type {t} is not supported")),
    })
}

/// Versions 3 to 7.
fn read_plain(mut r: Rest, version: u32) -> Result<CollisionData, String> {
    let geometry_type = if version == 7 { Some(r.u8()?) } else { None };
    let fidelity = geometry_type.map(fidelity_of).transpose()?;
    let mass = if version >= 6 {
        let b = r.take(40)?;
        let i = [4, 5, 6, 7, 8, 9].map(|k| f32::from_bits(u32_at(b, k)));
        Some(MassProps {
            volume: f32::from_bits(u32_at(b, 0)),
            cofm: vec3_at(b, 1),
            inertia_diags: Vec3::new(i[0], i[3], i[5]),
            inertia_off_diags: Vec3::new(i[1], i[2], i[4]),
        })
    } else {
        None
    };
    let mut hulls = Vec::new();
    if matches!(geometry_type, Some(4 | 5)) {
        read_packed_set(&mut r, &mut hulls)?;
    } else {
        while !r.0.is_empty() {
            r.expect(16, "offset size")?;
            r.take(16)?;
            r.expect(16, "rotation size")?;
            r.take(16)?;
            let floats = r.u32()?;
            r.expect(4, "number size")?;
            let points = points(r.items(floats, 4)?)?;
            let indices = r.u32()?;
            let faces = faces(r.items(indices, 4)?, points.len())?;
            hulls.push(RawHull { points, faces });
        }
    }
    // Before version 7 the hull count told a Hull from a decomposition.
    let fidelity = fidelity.unwrap_or(if hulls.len() == 1 { FIDELITY_HULL } else { FIDELITY_DEFAULT });
    Ok(CollisionData { version, fidelity, mass, hulls })
}

fn read_packed_set(r: &mut Rest, hulls: &mut Vec<RawHull>) -> Result<(), String> {
    r.expect(1, "version size")?;
    r.take(1)?;
    let mut array = |size: u32| {
        let count = r.u32()?;
        r.expect(size, "item size")?;
        r.items(count, size as usize)
    };
    let (corners, indices, planes, bounds, ends) = (array(4)?, array(4)?, array(4)?, array(4)?, array(12)?);
    r.expect(4, "count size")?;
    let count = ends.len() / 12;
    if r.u32()? as usize > count || bounds.len() != count * 24 || count > CSGPHS_MAX_VERTS {
        return Err("the hull counts are wrong".into());
    }
    let lens = [corners, indices, planes].map(|a| a.len() / 4);
    let mut at = [0; 3];
    for hull in ends.chunks_exact(12) {
        let end = [0, 1, 2].map(|k| u32_at(hull, k) as usize);
        for (k, step) in [3, 3, 4].into_iter().enumerate() {
            if end[k] < at[k] || end[k] > lens[k] || (end[k] - at[k]) % step != 0 {
                return Err("a hull's range is wrong".into());
            }
        }
        let points = points(&corners[at[0] * 4..end[0] * 4])?;
        let faces = faces(&indices[at[1] * 4..end[1] * 4], points.len())?;
        hulls.push(RawHull { points, faces });
        at = end;
    }
    if at == lens && r.0.is_empty() { Ok(()) } else { Err("the hulls don't use all the data".into()) }
}

/// The zstd frame of version 8, up to Studio's size limit.
fn unpack(frame: &[u8]) -> Result<Vec<u8>, String> {
    // Studio needs the size in the frame. rustudio left it out up to 0.11.4,
    // so those files are still read.
    let size = zstd::zstd_safe::get_frame_content_size(frame).ok().flatten().unwrap_or(0);
    if size > CSGPHS_MAX_BYTES as u64 {
        return Err(format!("too large: {size} bytes"));
    }
    let cap = (size as usize)
        .min(frame.len().saturating_mul(16).max(4096))
        .min(1 << 20);
    let mut raw = Vec::with_capacity(cap);
    let mut decoder = zstd::stream::read::Decoder::with_buffer(frame).map_err(|e| e.to_string())?;
    decoder.window_log_max(CSGPHS_MAX_BYTES.ilog2()).map_err(|e| e.to_string())?;
    decoder.take(CSGPHS_MAX_BYTES as u64 + 1).read_to_end(&mut raw).map_err(|e| e.to_string())?;
    if raw.len() > CSGPHS_MAX_BYTES {
        return Err("too large".into());
    }
    Ok(raw)
}

/// Version 8.
fn read_packed_frame(mut r: Rest) -> Result<CollisionData, String> {
    let fidelity = fidelity_of(r.u8()?)?;
    r.take(1)?;
    let raw = unpack(r.0)?;
    let mut r = Rest(&raw);
    let header = r.take(36)?;
    let [count, verts, _, _, most_tris, extra, bits, clers, floats] = [0, 1, 2, 3, 4, 5, 6, 7, 8].map(|i| u32_at(header, i));
    r.take(24)?;
    let (extra, clers, floats) = (r.items(extra, 1)?, r.items(clers, 1)?, r.items(floats, 1)?);
    let verts = (verts as usize).min(floats.len() / 12);
    if !r.0.is_empty() || floats.len() % 12 != 0 || clers.len() % 4 != 0 || count as usize > verts {
        return Err("the sections don't add up".into());
    }
    if verts > CSGPHS_MAX_VERTS {
        return Err(format!("too large: {verts} corners"));
    }
    let mut hulls = Vec::new();
    if !extra.is_empty() {
        read_extra(Rest(extra), &mut hulls)?;
    }
    let mut at = 0;
    for n in hull_sizes(clers, bits as usize, count as usize, most_tris as usize)? {
        let end = at + n;
        if end > verts {
            return Err("the hulls need more corners than there are".into());
        }
        hulls.push(RawHull { points: points(&floats[at * 12..end * 12])?, faces: Vec::new() });
        at = end;
    }
    Ok(CollisionData { version: 8, fidelity, mass: None, hulls })
}

/// Per-hull vertex counts from the CLERS stream.
fn hull_sizes(words: &[u8], nbits: usize, hulls: usize, most_tris: usize) -> Result<Vec<usize>, String> {
    let nwords = nbits.div_ceil(32);
    if nwords > words.len() / 4 {
        return Err("CLERS stream is cut off".into());
    }
    let bit = |i: usize| {
        let w = i / 32;
        let k = if w + 1 < nwords || nbits % 32 == 0 { 32 } else { nbits % 32 };
        u32_at(words, w) >> (k - 1 - i % 32) & 1
    };
    let mut i = 0usize;
    let mut out = Vec::with_capacity(hulls);
    while out.len() < hulls {
        let mut depth = 1usize;
        let mut c = 0usize;
        let mut tris = 1usize;
        while depth > 0 {
            if i >= nbits {
                return Err("CLERS stream ends inside a hull".into());
            }
            tris += 1;
            if bit(i) == 0 {
                c += 1;
                i += 1;
                continue;
            }
            if i + 3 > nbits {
                return Err("CLERS stream ends inside a symbol".into());
            }
            match (bit(i + 1), bit(i + 2)) {
                (0, 0) => depth += 1, // S
                (1, 1) => depth -= 1, // E
                _ => {}               // R, L
            }
            i += 3;
        }
        if tris > most_tris {
            return Err("a hull has more triangles than the header says".into());
        }
        out.push(c + 3);
    }
    Ok(out)
}

/// The extra block's hulls.
fn read_extra(mut r: Rest, hulls: &mut Vec<RawHull>) -> Result<(), String> {
    let mut lists = || {
        let count = r.u32()?;
        let offsets = r.items(count, 4)?;
        let last = offsets.len().checked_sub(4).map_or(0, |at| u32_at(&offsets[at..], 0));
        Ok::<_, String>((offsets, r.items(last, 4)?))
    };
    let ((index_offsets, indices), (float_offsets, floats)) = (lists()?, lists()?);
    if index_offsets.len() != float_offsets.len() || !r.0.is_empty() || index_offsets.len() / 4 > CSGPHS_MAX_VERTS {
        return Err("the extra hulls don't add up".into());
    }
    // Each hull's part of a list: offsets start at 0 and never go back.
    let range = |offsets: &[u8], len: usize, k: usize| {
        let (from, to) = (u32_at(offsets, k) as usize, u32_at(offsets, k + 1) as usize);
        let ok = from <= to && to <= len / 4 && (to - from) % 3 == 0 && (k > 0 || from == 0);
        ok.then(|| from * 4..to * 4).ok_or("an extra hull's range is wrong")
    };
    for k in 0..(index_offsets.len() / 4).saturating_sub(1) {
        let points = points(&floats[range(float_offsets, floats.len(), k)?])?;
        let faces = faces(&indices[range(index_offsets, indices.len(), k)?], points.len())?;
        hulls.push(RawHull { points, faces });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::physics_mesh::{decode, Geometry, Pieces, FIDELITY_BOX};
    use std::sync::Arc;

    /// A 2×2×2 box around the origin, triangles outward.
    fn cube() -> RawHull {
        let points = (0..8).map(|i| Vec3::new((i & 1) as f32, (i >> 1 & 1) as f32, (i >> 2) as f32) * 2.0 - 1.0).collect();
        let faces = vec![
            [0, 2, 1], [1, 2, 3], [4, 5, 6], [5, 7, 6], [0, 1, 4], [1, 5, 4],
            [2, 6, 3], [3, 6, 7], [0, 4, 2], [2, 4, 6], [1, 3, 5], [3, 7, 5],
        ];
        RawHull { points, faces }
    }

    /// The same box 3 × 1 × 1 as big, beside the first.
    fn slab() -> RawHull {
        let mut hull = cube();
        for p in &mut hull.points {
            *p = Vec3::new(p.x * 3.0, p.y, p.z) + Vec3::new(4.0, 2.0, 0.0);
        }
        hull
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn floats(points: &[Vec3]) -> Vec<u8> {
        points.iter().flat_map(|p| p.to_array()).flat_map(f32::to_le_bytes).collect()
    }

    const MASS: [f32; 10] = [7.0, 0.5, 0.25, -0.5, 10.0, 0.1, 0.2, 11.0, 0.3, 12.0];

    fn head(version: u32, geometry_type: u8) -> Vec<u8> {
        let mut b = b"CSGPHS".to_vec();
        b.extend(version.to_le_bytes());
        if version >= 7 {
            b.push(geometry_type);
        }
        if matches!(version, 6 | 7) {
            b.extend(MASS.into_iter().flat_map(f32::to_le_bytes));
        }
        b
    }

    /// Versions 3 to 7 with their hulls one after the other.
    fn plain(version: u32, geometry_type: u8, hulls: &[RawHull]) -> Vec<u8> {
        let mut b = head(version, geometry_type);
        for h in hulls {
            // The offset and the rotation are not applied: any values do.
            b.extend(words(&[16, 1, 2, 3, 4, 16, 5, 6, 7, 8, h.points.len() as u32 * 3, 4]));
            b.extend(floats(&h.points));
            b.extend(words(&[h.faces.len() as u32 * 3]));
            b.extend(words(h.faces.as_flattened()));
        }
        b
    }

    /// Version 7 as unions made by a running game store it.
    fn packed(geometry_type: u8, hulls: &[RawHull]) -> Vec<u8> {
        let mut b = head(7, geometry_type);
        let total = |f: fn(&RawHull) -> usize| hulls.iter().map(f).sum::<usize>() as u32;
        b.extend(words(&[1]));
        b.push(1);
        b.extend(words(&[total(|h| h.points.len() * 3), 4]));
        hulls.iter().for_each(|h| b.extend(floats(&h.points)));
        b.extend(words(&[total(|h| h.faces.len() * 3), 4]));
        hulls.iter().for_each(|h| b.extend(words(h.faces.as_flattened())));
        b.extend(words(&[total(|_| 24), 4]));
        b.resize(b.len() + hulls.len() * 24 * 4, 0);
        b.extend(words(&[total(|_| 6), 4]));
        b.resize(b.len() + hulls.len() * 6 * 4, 0);
        b.extend(words(&[hulls.len() as u32, 12]));
        let mut end = [0; 3];
        for h in hulls {
            end = [end[0] + h.points.len() as u32 * 3, end[1] + h.faces.len() as u32 * 3, end[2] + 24];
            b.extend(words(&end));
        }
        b.extend(words(&[4, hulls.len() as u32]));
        b
    }

    /// Version 8 before packing: `hulls` as CLERS (each hull C × (corners − 3),
    /// then E), `extra` in the extra block.
    fn frame(hulls: &[RawHull], extra: &[RawHull]) -> Vec<u8> {
        let mut bits: Vec<u32> = Vec::new();
        for h in hulls {
            bits.extend(vec![0; h.points.len() - 3]);
            bits.extend([1, 1, 1]);
        }
        let clers: Vec<u32> = bits.chunks(32).map(|w| w.iter().fold(0, |a, b| a << 1 | b)).collect();
        let mut block = Vec::new();
        if !extra.is_empty() {
            for (count, data) in [
                (extra.iter().map(|h| h.faces.len() * 3).collect::<Vec<_>>(), extra.iter().flat_map(|h| words(h.faces.as_flattened())).collect::<Vec<_>>()),
                (extra.iter().map(|h| h.points.len() * 3).collect(), extra.iter().flat_map(|h| floats(&h.points)).collect()),
            ] {
                block.extend(words(&[count.len() as u32 + 1, 0]));
                let mut end = 0;
                for n in count {
                    end += n as u32;
                    block.extend(words(&[end]));
                }
                block.extend(data);
            }
        }
        let verts: usize = hulls.iter().map(|h| h.points.len()).sum();
        let most = hulls.iter().map(|h| h.points.len()).max().unwrap_or(0);
        let mut raw = words(&[
            hulls.len() as u32, verts as u32, 0, most as u32, most as u32 * 2,
            block.len() as u32, bits.len() as u32, clers.len() as u32 * 4, verts as u32 * 12,
        ]);
        raw.resize(60, 0);
        raw.extend(block);
        raw.extend(words(&clers));
        hulls.iter().for_each(|h| raw.extend(floats(&h.points)));
        raw
    }

    fn v8(geometry_type: u8, raw: &[u8]) -> Vec<u8> {
        let mut b = head(8, geometry_type);
        b.push(0);
        b.extend(zstd::bulk::compress(raw, 3).unwrap());
        b
    }

    fn pieces(blob: &[u8]) -> Arc<Pieces> {
        match decode(blob).unwrap() {
            Geometry::Pieces(p) => p,
            Geometry::Block => panic!("a box"),
        }
    }

    fn assert_cube_and_slab(blob: &[u8], fidelity: u32) -> Arc<Pieces> {
        let p = pieces(blob);
        assert_eq!((p.fidelity, p.hulls.len(), p.tris.len()), (fidelity, 2, 0));
        for (hull, want) in p.hulls.iter().zip([cube(), slab()]) {
            assert_eq!((&hull.points, hull.planes.len()), (&want.points, 6));
        }
        p
    }

    /// 8 + 24 at (0, 0, 0) and (4, 2, 0).
    fn assert_mass_of_the_hulls(mass: Option<MassProps>) {
        let m = mass.unwrap();
        assert!((m.volume - 32.0).abs() < 1e-4 && (m.cofm - Vec3::new(3.0, 1.5, 0.0)).length() < 1e-4, "{m:?}");
        // A box's own (y² + z²) / 12 …, and the distance to the shared centre.
        let want = Vec3::new(
            8.0 * 8.0 / 12.0 + 24.0 * 8.0 / 12.0 + 8.0 * 2.25 + 24.0 * 0.25,
            8.0 * 8.0 / 12.0 + 24.0 * 40.0 / 12.0 + 8.0 * 9.0 + 24.0,
            8.0 * 8.0 / 12.0 + 24.0 * 40.0 / 12.0 + 8.0 * 11.25 + 24.0 * 1.25,
        );
        assert!((m.inertia_diags - want).length() < 1e-2, "{m:?}, want {want:?}");
        assert!((m.inertia_off_diags - Vec3::new(-48.0, 0.0, 0.0)).length() < 1e-2, "{m:?}");
    }

    /// Two copies of the 23-bit stream of a real cube, one after the other.
    #[test]
    fn clers_splits_hulls() {
        let one = 0x0014_5bb7u64;
        let both = one << 23 | one;
        let words = words(&[(both >> 14) as u32, (both & 0x3fff) as u32]);
        assert_eq!(hull_sizes(&words, 46, 2, 12).unwrap(), vec![8, 8]);
        assert!(hull_sizes(&words, 46, 2, 11).is_err());
        assert!(hull_sizes(&words, 46, 3, 12).is_err());
    }

    /// The triangles of the first hull as Studio works them out of the CLERS
    /// symbols: a new triangle has edge 0 on the last one's open edge, and the
    /// symbol says which of its other two are done.
    fn clers_faces(raw: &[u8]) -> Vec<[usize; 3]> {
        const RIM: i32 = -1; // a later triangle closes on it
        const CLOSING: i32 = -2; // closes on the rim edge around its corner
        const AHEAD: i32 = -3; // the next triangle goes there
        let (nbits, at) = (u32_at(raw, 6) as usize, 60 + u32_at(raw, 5) as usize);
        let nwords = nbits.div_ceil(32);
        let mut bits = (0..nbits).map(|i| {
            let k = if i / 32 + 1 < nwords || nbits % 32 == 0 { 32 } else { nbits % 32 };
            u32_at(&raw[at..], i / 32) >> (k - 1 - i % 32) & 1
        });
        let next = |e: usize| e / 3 * 3 + (e + 1) % 3;
        let prev = |e: usize| e / 3 * 3 + (e + 2) % 3;
        let mut corner = vec![0, 1, 2];
        let mut twin = vec![RIM, AHEAD, RIM];
        let (mut verts, mut edge, mut splits) = (3, 1, Vec::new());
        loop {
            let e = corner.len();
            corner.extend([usize::MAX, corner[prev(edge)], corner[next(edge)]]);
            twin.extend([edge as i32, AHEAD, AHEAD]);
            twin[edge] = e as i32;
            let symbol = if bits.next() == Some(0) { 0 } else { 4 | bits.next().unwrap() << 1 | bits.next().unwrap() };
            edge = e + 1;
            match symbol {
                0 => {
                    corner[e] = verts;
                    verts += 1;
                    twin[e + 2] = RIM;
                    continue;
                }
                4 => {
                    splits.push(e + 2);
                    continue;
                }
                5 => {
                    twin[e + 1] = CLOSING;
                    edge = e + 2;
                    continue;
                }
                6 => {}
                _ => twin[e + 1] = CLOSING,
            }
            // 6 and 7 close edge 2, and each earlier edge that then meets the rim.
            twin[e + 2] = CLOSING;
            let mut open = e + 2;
            while twin[open] == CLOSING {
                let mut other = next(open);
                while twin[other] >= 0 {
                    other = next(twin[other] as usize);
                }
                if twin[other] != RIM {
                    break;
                }
                (twin[open], twin[other]) = (other as i32, open as i32);
                let (shared, start) = (corner[prev(other)], prev(open));
                corner[prev(start)] = shared;
                open = start;
                while open != other && twin[open] >= 0 {
                    open = prev(twin[open] as usize);
                    corner[prev(open)] = shared;
                }
            }
            if symbol == 7 {
                match splits.pop() {
                    Some(split) => edge = split,
                    None => return corner.as_chunks().0.to_vec(),
                }
            }
        }
    }

    /// Studio refuses a frame that doesn't say how much it unpacks to.
    #[test]
    fn written_frames_have_their_unpacked_size() {
        let blob = crate::physics_mesh::encode_hulls(FIDELITY_HULL, &[cube().points]).unwrap();
        let size = zstd::zstd_safe::get_frame_content_size(&blob[12..]).unwrap();
        assert_eq!(size, Some(unpack(&blob[12..]).unwrap().len() as u64));
    }

    /// Studio works the triangles out of the symbols when it edits a union.
    #[test]
    fn written_hulls_unpack_to_the_same_solid() {
        // A ball of 90 corners, turned so that no two of its layers line up.
        let ball: Vec<Vec3> = (0..90)
            .map(|i| {
                let (z, turn) = (1.0 - (i as f32 + 0.5) / 45.0, i as f32 * 2.399_963);
                let r = (1.0 - z * z).sqrt();
                Vec3::new(r * turn.cos(), r * turn.sin(), z) * 2.0
            })
            .collect();
        for hull in [cube().points, slab().points, ball] {
            let blob = crate::physics_mesh::encode_hulls(FIDELITY_HULL, &[hull.clone()]).unwrap();
            let points = &read(&blob).unwrap().unwrap().hulls[0].points;
            let faces = clers_faces(&unpack(&blob[12..]).unwrap());
            assert_eq!((points.len(), faces.len()), (hull.len(), 2 * hull.len() - 4));
            let edges: std::collections::HashSet<_> = faces.iter().flat_map(|f| [(f[0], f[1]), (f[1], f[2]), (f[2], f[0])]).collect();
            assert_eq!(edges.len(), faces.len() * 3);
            assert!(edges.iter().all(|&(a, b)| edges.contains(&(b, a))), "not closed");
            // Every triangle looks outward, so together they are the hull.
            let centre = points.iter().sum::<Vec3>() / points.len() as f32;
            for f in faces {
                let [a, b, c] = f.map(|i| points[i]);
                assert!((b - a).cross(c - a).dot(a - centre) > 0.0, "{f:?}");
            }
        }
    }

    /// A cube as rustudio 0.11.4 and older saved it: without the unpacked size
    /// and with the corners in another order.
    #[test]
    fn hulls_of_older_rustudio_versions_still_read() {
        const OLD: &str = "43534750485308000000010028b52ffd0058150200e001000000080000000c17\
            00000004000000600080bf3fafb60a3f3fbf1200c00404800008e00a0cc0022000\
            010081170370e1a8ecfee403c8dd190681208019e508";
        let blob: Vec<u8> = (0..OLD.len() / 2).map(|i| u8::from_str_radix(&OLD[i * 2..][..2], 16).unwrap()).collect();
        assert_eq!(zstd::zstd_safe::get_frame_content_size(&blob[12..]).unwrap(), None);
        let p = pieces(&blob);
        assert_eq!((p.fidelity, p.hulls.len(), p.tris.len()), (FIDELITY_HULL, 1, 0));
        let mut points = p.hulls[0].points.clone();
        points.sort_by_key(|p| (p.z > 0.0, p.y > 0.0, p.x > 0.0));
        assert_eq!((points, p.hulls[0].planes.len()), (cube().points, 6));
    }

    #[test]
    fn version_0_is_a_box() {
        for blob in [&b"CSGPHS\0\0\0\0BLOCK"[..], b"CSGPHS\0\0\0\0"] {
            assert!(matches!(decode(blob), Ok(Geometry::Block)));
        }
        assert!(decode(b"CSGPHS\0\0\0\0BLOB!").is_err());
    }

    #[test]
    fn versions_3_4_and_5_are_hulls_and_get_their_mass_from_them() {
        for version in [3, 4, 5] {
            let p = assert_cube_and_slab(&plain(version, 0, &[cube(), slab()]), FIDELITY_DEFAULT);
            assert_mass_of_the_hulls(p.mass);
            assert_eq!(pieces(&plain(version, 0, &[cube()])).fidelity, FIDELITY_HULL);
        }
    }

    #[test]
    fn version_6_has_mass_data_and_more_than_one_hull() {
        let blob = plain(6, 0, &[cube(), slab()]);
        let stored = MassProps {
            volume: 7.0,
            cofm: Vec3::new(0.5, 0.25, -0.5),
            inertia_diags: Vec3::new(10.0, 11.0, 12.0),
            inertia_off_diags: Vec3::new(0.1, 0.2, 0.3),
        };
        assert_eq!(assert_cube_and_slab(&blob, FIDELITY_DEFAULT).mass, Some(stored));
        // Without a volume the stored values are ignored.
        let mut blob = blob;
        blob[10..14].fill(0);
        assert_mass_of_the_hulls(pieces(&blob).mass);
    }

    #[test]
    fn version_7_reads_every_geometry_type() {
        let fidelity = [FIDELITY_DEFAULT, FIDELITY_HULL, FIDELITY_DEFAULT, FIDELITY_PRECISE, FIDELITY_PRECISE, FIDELITY_DEFAULT, FIDELITY_DEFAULT, FIDELITY_TUNABLE];
        for (t, want) in fidelity.into_iter().enumerate() {
            let hulls = [cube(), slab()];
            let blob = if matches!(t, 4 | 5) { packed(t as u8, &hulls) } else { plain(7, t as u8, &hulls) };
            assert_eq!(assert_cube_and_slab(&blob, want).mass.unwrap().volume, 7.0);
        }
        assert!(decode(&plain(7, 8, &[cube()])).is_err());
    }

    #[test]
    fn version_8_reads_every_geometry_type_and_solid_extra_hulls() {
        let raw = frame(&[slab()], &[cube()]);
        for t in 0..8 {
            // No mass data: the part's own values are used.
            assert_eq!(assert_cube_and_slab(&v8(t, &raw), fidelity_of(t).unwrap()).mass, None);
        }
        assert!(decode(&v8(8, &raw)).is_err());
        // A flat one stays triangles.
        let quad = RawHull { points: cube().points[..4].to_vec(), faces: vec![[0, 2, 1], [1, 2, 3], [0, 1, 2], [1, 3, 2]] };
        let p = pieces(&v8(3, &frame(&[slab()], &[quad])));
        assert_eq!((p.hulls.len(), p.tris.len()), (1, 4));
    }

    #[test]
    fn other_versions_and_data_without_hulls_are_refused() {
        for version in [1, 2, 9, u32::MAX] {
            assert!(decode(&plain(version, 1, &[cube()])).is_err(), "{version}");
        }
        for blob in [plain(5, 0, &[]), plain(7, 2, &[]), packed(5, &[]), v8(2, &frame(&[], &[]))] {
            assert!(decode(&blob).is_err());
        }
        assert!(decode(b"").is_err());
        assert!(decode(b"CSGK039c79a787bce5e0a0576d6a374a0d1f").is_err());
    }

    fn every_version() -> Vec<Vec<u8>> {
        let hulls = [cube(), slab()];
        let mut all: Vec<_> = (3..=7).map(|v| plain(v, 2, &hulls)).collect();
        all.push(packed(5, &hulls));
        all.push(v8(2, &frame(&hulls, &hulls)));
        all
    }

    /// Reading must come back, whatever the bytes: with an error or with hulls
    /// whose numbers are all usable.
    fn survives(blob: &[u8]) {
        if let Ok(Geometry::Pieces(p)) = decode(blob) {
            assert!(p.hulls.iter().all(|h| h.points.iter().all(|p| p.is_finite()) && !h.planes.is_empty()));
        }
    }

    #[test]
    fn cut_off_data_is_refused() {
        for blob in every_version() {
            // (Between two hulls versions 3 to 7 end just like a shorter file.)
            let whole = read(&blob).unwrap().unwrap().hulls.len();
            for n in 0..blob.len() {
                assert!(read(&blob[..n]).map_or(true, |d| d.is_none_or(|d| d.hulls.len() < whole)), "{n} of {}", blob.len());
            }
        }
        let raw = frame(&[cube()], &[slab()]);
        for n in 0..raw.len() {
            assert!(decode(&v8(2, &raw[..n])).is_err(), "{n}");
        }
    }

    #[test]
    fn oversized_counts_are_refused_without_the_memory_for_them() {
        for blob in every_version() {
            for at in 10..blob.len().saturating_sub(3) {
                for size in [u32::MAX, 0x4000_0000, 0x0100_0000] {
                    let mut bad = blob.clone();
                    bad[at..at + 4].copy_from_slice(&size.to_le_bytes());
                    survives(&bad);
                }
            }
        }
        let raw = frame(&[cube()], &[slab()]);
        for at in 0..raw.len() - 3 {
            let mut bad = raw.clone();
            bad[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
            survives(&v8(2, &bad));
        }
        // A few KB that would unpack past the limit, with and without saying so.
        let zeros = vec![0u8; CSGPHS_MAX_BYTES + 1];
        for frame in [zstd::bulk::compress(&zeros, 1).unwrap(), zstd::stream::encode_all(&zeros[..], 1).unwrap()] {
            let mut blob = head(8, 2);
            blob.push(0);
            blob.extend(frame);
            assert!(read(&blob).is_err_and(|e| e.contains("too large")));
        }
    }

    #[test]
    fn flipped_bits_never_panic() {
        // xorshift: the same flips in every run.
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let raw = frame(&[cube(), slab()], &[cube(), slab()]);
        for _ in 0..3000 {
            // Most flips in a packed frame only break the frame, so the
            // unpacked data gets its own.
            let mut bad = raw.clone();
            for _ in 0..1 + next(4) {
                bad[next(raw.len())] ^= 1 << next(8);
            }
            survives(&v8(2, &bad));
        }
        for blob in every_version() {
            for _ in 0..500 {
                let mut bad = blob.clone();
                bad[next(blob.len())] ^= 1 << next(8);
                survives(&bad);
            }
        }
    }

    /// A union of an older file: its data is in PhysicsData, itself or a key
    /// into the place's CSGDictionaryService.
    #[test]
    fn a_part_uses_its_physics_data_when_it_has_nothing_newer() {
        use crate::physics_mesh::{fidelity, of_part};
        use rbx_dom_weak::types::{BinaryString, SharedString, Variant, Vector3};
        use rbx_dom_weak::InstanceBuilder;
        const KEY: &str = "CSGK00000000000000000000000000000001";
        let mut doc = rustudio_core::doc::Document::new_place();
        let ws = doc.workspace().unwrap();
        let union = doc.dom.insert(ws, InstanceBuilder::new("UnionOperation"));
        let set = |doc: &mut rustudio_core::doc::Document, name: &str, value: Variant| {
            doc.set_prop_live(union, name.into(), value);
        };
        let hulls = |doc: &rustudio_core::doc::Document| match of_part(doc, union) {
            Some(Geometry::Pieces(p)) => p.hulls.len(),
            Some(Geometry::Block) => 0,
            None => panic!("no geometry"),
        };
        // Without any data: its class's box, or its render mesh (None) when
        // the file says there is none.
        assert_eq!(hulls(&doc), 0);
        set(&mut doc, "PhysicalConfigData", SharedString::new(Vec::new()).into());
        assert!(of_part(&doc, union).is_none());
        set(&mut doc, "PhysicsData", BinaryString::from(plain(5, 0, &[cube(), slab()])).into());
        assert_eq!((hulls(&doc), fidelity(&doc, union)), (2, Some(FIDELITY_DEFAULT)));

        // Its mass too comes from that data, unless the part has its own.
        for name in ["Size", "InitialSize"] {
            set(&mut doc, name, Vector3::new(10.0, 4.0, 2.0).into());
        }
        let mass = |doc: &rustudio_core::doc::Document| crate::physics::part_mass(doc, union).mass;
        assert!((mass(&doc) - 0.7 * 32.0).abs() < 1e-3, "{}", mass(&doc));
        set(&mut doc, "UnscaledVolume", 5.0f32.into());
        set(&mut doc, "UnscaledCofm", Vector3::new(0.0, 0.0, 0.0).into());
        set(&mut doc, "UnscaledVolInertiaDiags", Vector3::new(1.0, 1.0, 1.0).into());
        set(&mut doc, "UnscaledVolInertiaOffDiags", Vector3::new(0.0, 0.0, 0.0).into());
        assert!((mass(&doc) - 0.7 * 5.0).abs() < 1e-3, "{}", mass(&doc));

        // The key alone is a box, until the dictionary has it.
        set(&mut doc, "PhysicsData", BinaryString::from(KEY.as_bytes().to_vec()).into());
        assert_eq!(hulls(&doc), 0);
        let root = doc.dom.root_ref();
        let dictionary = doc
            .find_child(root, "CSGDictionaryService")
            .unwrap_or_else(|| doc.dom.insert(root, InstanceBuilder::new("CSGDictionaryService")));
        doc.dom.insert(
            dictionary,
            InstanceBuilder::new("BinaryStringValue")
                .with_name(KEY)
                .with_property("Value", BinaryString::from(plain(3, 0, &[slab()]))),
        );
        doc.mark_tree(dictionary);
        assert_eq!((hulls(&doc), fidelity(&doc, union)), (1, Some(FIDELITY_HULL)));

        // PhysicalConfigData comes first; one that can't be read is a box.
        set(&mut doc, "PhysicalConfigData", SharedString::new(plain(7, 3, &[cube(), slab()])).into());
        assert_eq!((hulls(&doc), fidelity(&doc, union)), (2, Some(FIDELITY_PRECISE)));
        set(&mut doc, "PhysicalConfigData", SharedString::new(plain(9, 3, &[cube()])).into());
        assert_eq!((hulls(&doc), fidelity(&doc, union)), (0, Some(FIDELITY_BOX)));
        // Output says so once, however often it is asked.
        let said = rustudio_core::studio_content::take_messages();
        let said = said.iter().filter(|(_, m)| m.starts_with("Invalid mesh collision data - reverting to box collisions: UnionOperation"));
        assert_eq!(said.count(), 1);
    }
}
