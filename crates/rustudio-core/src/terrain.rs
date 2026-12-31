//! Smooth terrain: decodes `Terrain.SmoothGrid` into sparse voxels and builds
//! smooth per-material surface meshes (render) plus a merged solid mesh
//! (collision).
//!
//! Format notes, from public community documentation only (rbx-dom's
//! `docs/smooth-grid.md` in pull request 444, zeux.io's 2017 "Voxel terrain:
//! storage" article, and the independent write-ups that checked it):
//!
//! * byte 0: version (only 1 is known), byte 1: log2 of the chunk edge (5 =>
//!   32^3 chunks; 0..=8 accepted).
//! * then chunks until the end of the blob, no count. Each chunk starts with
//!   its offset from the previous chunk (from 0,0,0 for the first), in chunk
//!   units: three big-endian `i32`s (X, Y, Z) whose bytes are interleaved
//!   (X0 Y0 Z0 X1 Y1 Z1 ...; byte 0 = most significant).
//! * voxels in the chunk follow as runs, X fastest, then Z, then Y. A run is a
//!   flag byte (bits 0-5 material index, bit 6 = occupancy byte follows,
//!   bit 7 = count byte follows), then the occupancy byte, then the count byte.
//!   A count byte `c > 0` means `c + 1` voxels; `c == 0` means one voxel
//!   followed by a shoreline water-occupancy byte. No occupancy byte means
//!   full. Occupancy byte `b` decodes to `(b + 1) / 256`; Air is always empty.
//! * voxel `v` covers studs `4v .. 4v + 4` (centre at `4v + 2`); chunk `c`
//!   starts at voxel `32c` (stud `128c`).
#![allow(dead_code)]

#[path = "grass_pack.rs"]
pub(crate) mod grass_pack;

use std::collections::HashMap;

/// Studs per voxel edge.
pub const VOXEL: f32 = 4.0;
/// SmoothGrid material index of Water.
pub const WATER: u8 = 1;

const CHUNK_SHIFT: u32 = 5;
const CS: usize = 1 << CHUNK_SHIFT;
const CV: usize = CS * CS * CS;
const ISO: f32 = 0.5;
/// Largest accepted |voxel coordinate| (keeps all arithmetic inside i32).
const COORD_LIMIT: i64 = 1 << 29;

/// How many SmoothGrid material slots rustudio knows: the 23 in Studio's
/// PlatformContent/pc/terrain/materials.json, then the 8 materials Roblox
/// added to Enum.Material after Pavement (api-dump.json values 2304 to 2311).
pub const MATERIAL_SLOTS: usize = 31;

/// SmoothGrid material slots, in index order (a subset of Enum.Material).
/// Slots 23 to 30 are an estimate: saved places do use index 23, but
/// Studio's terrain tables stop at Pavement, so their order here follows
/// the Enum's values.
const MATERIALS: [&str; MATERIAL_SLOTS] = [
    "Air",
    "Water",
    "Grass",
    "Slate",
    "Concrete",
    "Brick",
    "Sand",
    "WoodPlanks",
    "Rock",
    "Glacier",
    "Snow",
    "Sandstone",
    "Mud",
    "Basalt",
    "Ground",
    "CrackedLava",
    "Asphalt",
    "Cobblestone",
    "Ice",
    "LeafyGrass",
    "Salt",
    "Limestone",
    "Pavement",
    "Cardboard",
    "Carpet",
    "CeramicTiles",
    "ClayRoofTiles",
    "RoofShingles",
    "Leather",
    "Plaster",
    "Rubber",
];

/// Enum.Material name for a SmoothGrid material index ("Unknown" past the table).
pub fn material_name(m: u8) -> &'static str {
    MATERIALS.get(m as usize).copied().unwrap_or("Unknown")
}

/// SmoothGrid index for an Enum.Material name.
pub fn material_index(name: &str) -> Option<u8> {
    MATERIALS.iter().position(|n| *n == name).map(|i| i as u8)
}

/// Studio's default terrain colours: the `base_color` of each material in
/// its PlatformContent/pc/terrain/materials.json (read once, read only).
/// They are what Studio's Terrain:GetMaterialColor returns in a new place
/// (checked in an offline Studio for Grass, Rock, Sand, Snow, Mud, Slate and Brick).
fn studio_base_colors() -> Option<&'static std::collections::HashMap<String, [u8; 3]>> {
    use std::sync::OnceLock;
    static COLORS: OnceLock<Option<std::collections::HashMap<String, [u8; 3]>>> = OnceLock::new();
    COLORS
        .get_or_init(|| {
            let path = crate::default_scripts::studio_dir()?
                .join("PlatformContent/pc/terrain/materials.json");
            let json: serde_json::Value =
                serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
            let mut out = std::collections::HashMap::new();
            for m in json.get("materials")?.as_array()? {
                let (Some(name), Some(c)) = (
                    m.get("name").and_then(|n| n.as_str()),
                    m.get("base_color").and_then(|c| c.as_array()),
                ) else {
                    continue;
                };
                let ch = |i: usize| c.get(i).and_then(|v| v.as_u64()).unwrap_or(0).min(255) as u8;
                out.insert(name.to_string(), [ch(0), ch(1), ch(2)]);
            }
            Some(out)
        })
        .as_ref()
}

/// Flat colour per material: Studio's default (`studio_base_colors`) when
/// its install is found, else our own estimate picked by eye. A place's
/// `Terrain.MaterialColors` blob (23 RGB triples in this same slot order,
/// first two reserved) overrides them.
pub fn material_color(m: u8) -> [u8; 3] {
    if let Some(c) = studio_base_colors().and_then(|t| t.get(material_name(m))) {
        return *c;
    }
    match m {
        0 => [0, 0, 0],
        1 => [44, 112, 158],   // Water
        2 => [98, 138, 60],    // Grass
        3 => [64, 68, 72],     // Slate
        4 => [128, 126, 121],  // Concrete
        5 => [138, 74, 54],    // Brick
        6 => [198, 182, 132],  // Sand
        7 => [146, 108, 70],   // WoodPlanks
        8 => [104, 100, 94],   // Rock
        9 => [152, 198, 216],  // Glacier
        10 => [232, 237, 242], // Snow
        11 => [176, 122, 84],  // Sandstone
        12 => [82, 64, 48],    // Mud
        13 => [46, 43, 45],    // Basalt
        14 => [102, 84, 60],   // Ground
        15 => [196, 92, 44],   // CrackedLava
        16 => [72, 72, 74],    // Asphalt
        17 => [116, 110, 102], // Cobblestone
        18 => [168, 204, 232], // Ice
        19 => [112, 148, 64],  // LeafyGrass
        20 => [208, 204, 198], // Salt
        21 => [204, 194, 166], // Limestone
        22 => [148, 148, 143], // Pavement
        // Estimates picked by eye (no Studio terrain table holds these).
        23 => [170, 135, 95],  // Cardboard
        24 => [110, 90, 80],   // Carpet
        25 => [200, 200, 195], // CeramicTiles
        26 => [160, 85, 60],   // ClayRoofTiles
        27 => [80, 78, 76],    // RoofShingles
        28 => [105, 70, 50],   // Leather
        29 => [215, 210, 200], // Plaster
        30 => [40, 40, 42],    // Rubber
        _ => [200, 0, 200],
    }
}

pub fn is_water(m: u8) -> bool {
    m == WATER
}

/// Occupancy byte -> fraction (byte 255 = full, byte 0 = 1/256, not empty).
#[inline]
pub fn occupancy_from_byte(b: u8) -> f32 {
    (b as f32 + 1.0) / 256.0
}

/// The occupancy byte Studio stores for a share (0..1): round(share × 255),
/// read back as (byte + 1) / 256; a share that rounds to 0 leaves the voxel
/// Air (None). Measured with ReadVoxels after FillBlock / FillBall in the
/// offline Studio (round 21, tools/fidelity/terrain_probe.luau): 0.25 reads
/// 0.254, 0.5 reads 0.504, 0.9727 stays 0.9727, and the ball's faintest rim
/// isn't written.
pub fn occupancy_to_byte(share: f32) -> Option<u8> {
    let b = (share.clamp(0.0, 1.0) * crate::mech::TERRAIN_OCCUPANCY_SCALE).round() as i32;
    (b > 0).then_some(b.min(255) as u8)
}

/// Centre of voxel `v` in world studs.
pub fn voxel_center(v: [i32; 3]) -> [f32; 3] {
    v.map(|c| (c as f32 + 0.5) * VOXEL)
}

/// The box enclosing two inclusive voxel boxes.
pub fn bounds_union(a: ([i32; 3], [i32; 3]), b: ([i32; 3], [i32; 3])) -> ([i32; 3], [i32; 3]) {
    (std::array::from_fn(|i| a.0[i].min(b.0[i])), std::array::from_fn(|i| a.1[i].max(b.1[i])))
}

/// The world box (studs) of inclusive voxel bounds, as `Voxels::world_bounds`
/// gives it.
pub fn voxel_bounds_to_world((lo, hi): ([i32; 3], [i32; 3])) -> ([f32; 3], [f32; 3]) {
    (lo.map(|c| c as f32 * VOXEL), hi.map(|c| (c + 1) as f32 * VOXEL))
}

#[inline]
fn lidx(x: usize, y: usize, z: usize) -> usize {
    x + CS * (z + CS * y)
}

#[inline]
fn chunk_key(v: [i32; 3]) -> [i32; 3] {
    v.map(|c| c >> CHUNK_SHIFT)
}

#[inline]
fn local_index(v: [i32; 3]) -> usize {
    let m = (CS - 1) as i32;
    lidx(
        (v[0] & m) as usize,
        (v[1] & m) as usize,
        (v[2] & m) as usize,
    )
}

/// Voxels in one Y layer of a chunk (X fastest, then Z).
const LAYER: usize = CS * CS;

/// One Y layer of a chunk. Most layers of a real place are all one thing
/// (air above the ground, water under the sea level, ground under it), and
/// those are kept as one value: a ~25 000-stud map's 53 550 chunks were
/// 1.75 GB of material bytes, 1.75 GB of occupancy and 1.6 GB of shoreline
/// water stored voxel by voxel, though 95 % of its layers were uniform.
#[derive(Clone)]
enum Layer {
    /// Every voxel the same: material, raw occupancy byte, shoreline water.
    Same(u8, u8, u16),
    Mixed(Box<Mixed>),
}

#[derive(Clone)]
struct Mixed {
    mat: [u8; LAYER],
    occ: [u8; LAYER],
    water: Option<Box<[u16; LAYER]>>,
}

/// A uniform layer's bytes as a slice (one shared table per value).
fn same_bytes(v: u8) -> &'static [u8] {
    static T: std::sync::OnceLock<Box<[u8]>> = std::sync::OnceLock::new();
    let t = T.get_or_init(|| (0..=255u8).flat_map(|b| std::iter::repeat_n(b, LAYER)).collect());
    &t[v as usize * LAYER..(v as usize + 1) * LAYER]
}

/// A uniform layer's shoreline water as a slice (none for 0).
fn same_water(v: u16) -> Option<&'static [u16]> {
    static T: std::sync::OnceLock<Box<[u16]>> = std::sync::OnceLock::new();
    if v == 0 {
        return None;
    }
    let t = T.get_or_init(|| (0..=256u16).flat_map(|w| std::iter::repeat_n(w, LAYER)).collect());
    Some(&t[v as usize * LAYER..(v as usize + 1) * LAYER])
}

/// Shoreline water slices, a missing one being all zero.
fn same_water_slices(a: Option<&[u16]>, b: Option<&[u16]>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a == b,
        (Some(w), None) | (None, Some(w)) => w.iter().all(|&x| x == 0),
    }
}

#[derive(Clone)]
struct Chunk {
    /// The 32 Y layers, bottom first.
    layers: Box<[Layer]>,
    /// Bitmask of SmoothGrid material indices (0..32) present in `mat`.
    /// Maintained on write and exact after `recompute_meta` (`finish` / `edit`).
    mat_mask: u32,
    /// Whether any voxel holds shoreline water (exact after `recompute_meta`).
    water_bytes: bool,
}

impl Chunk {
    fn new() -> Self {
        Chunk {
            layers: (0..CS).map(|_| Layer::Same(0, 0, 0)).collect(),
            mat_mask: 0,
            water_bytes: false,
        }
    }

    /// Layer `y`'s material bytes, raw occupancy bytes (meaningless where the
    /// material is 0) and shoreline water (byte + 1, 0 = none; None: none at all).
    #[inline]
    fn layer(&self, y: usize) -> (&[u8], &[u8], Option<&[u16]>) {
        match &self.layers[y] {
            Layer::Same(m, o, w) => (same_bytes(*m), same_bytes(*o), same_water(*w)),
            Layer::Mixed(l) => (&l.mat[..], &l.occ[..], l.water.as_deref().map(|w| &w[..])),
        }
    }

    /// `layer` from voxel index `i` to the end of its layer (a row and the
    /// rest of the layer after it).
    #[inline]
    fn from(&self, i: usize) -> (&[u8], &[u8], Option<&[u16]>) {
        let (m, o, w) = self.layer(i / LAYER);
        let s = i % LAYER;
        (&m[s..], &o[s..], w.map(|w| &w[s..]))
    }

    /// Voxel `i`'s material, raw occupancy byte and shoreline water.
    #[inline]
    fn at(&self, i: usize) -> (u8, u8, u16) {
        match &self.layers[i / LAYER] {
            Layer::Same(m, o, w) => (*m, *o, *w),
            Layer::Mixed(l) => {
                let j = i % LAYER;
                (l.mat[j], l.occ[j], l.water.as_ref().map_or(0, |w| w[j]))
            }
        }
    }

    #[inline]
    fn mat(&self, i: usize) -> u8 {
        self.at(i).0
    }

    fn write(&mut self, mut i: usize, mut n: usize, mat: u8, occ: u8, water: u16) {
        if mat != 0 && (mat as u32) < 32 {
            self.mat_mask |= 1u32 << mat;
        }
        self.water_bytes |= water != 0;
        while n > 0 {
            let (y, s) = (i / LAYER, i % LAYER);
            let len = n.min(LAYER - s);
            let layer = &mut self.layers[y];
            match layer {
                Layer::Same(m, o, w) if (*m, *o, *w) == (mat, occ, water) => {}
                _ if len == LAYER => *layer = Layer::Same(mat, occ, water),
                Layer::Same(m, o, w) => {
                    let mut l = Box::new(Mixed {
                        mat: [*m; LAYER],
                        occ: [*o; LAYER],
                        water: (*w != 0 || water != 0).then(|| Box::new([*w; LAYER])),
                    });
                    l.mat[s..s + len].fill(mat);
                    l.occ[s..s + len].fill(occ);
                    if let Some(lw) = &mut l.water {
                        lw[s..s + len].fill(water);
                    }
                    *layer = Layer::Mixed(l);
                }
                Layer::Mixed(l) => {
                    l.mat[s..s + len].fill(mat);
                    l.occ[s..s + len].fill(occ);
                    if water != 0 || l.water.is_some() {
                        l.water.get_or_insert_with(|| Box::new([0; LAYER]))[s..s + len].fill(water);
                    }
                }
            }
            i += len;
            n -= len;
        }
    }

    fn write_tracked(&mut self, mut i: usize, mut n: usize, mat: u8, occ: u8, water: u16) -> bool {
        let mut changed = false;
        while n > 0 {
            let (y, s) = (i / LAYER, i % LAYER);
            let len = n.min(LAYER - s);
            let layer = &mut self.layers[y];
            match layer {
                Layer::Same(m, o, w) if (*m, *o, *w) == (mat, occ, water) => {}
                Layer::Same(..) if len == LAYER => {
                    *layer = Layer::Same(mat, occ, water);
                    changed = true;
                }
                Layer::Mixed(l) if len == LAYER => {
                    let same = l.mat.iter().all(|&m| m == mat)
                        && l.occ.iter().all(|&o| o == occ)
                        && l.water
                            .as_ref()
                            .map_or(water == 0, |lw| lw.iter().all(|&w| w == water));
                    *layer = Layer::Same(mat, occ, water);
                    changed |= !same;
                }
                Layer::Same(m, o, w) => {
                    let mut l = Box::new(Mixed {
                        mat: [*m; LAYER],
                        occ: [*o; LAYER],
                        water: (*w != 0 || water != 0).then(|| Box::new([*w; LAYER])),
                    });
                    l.mat[s..s + len].fill(mat);
                    l.occ[s..s + len].fill(occ);
                    if let Some(lw) = &mut l.water {
                        lw[s..s + len].fill(water);
                    }
                    *layer = Layer::Mixed(l);
                    changed = true;
                }
                Layer::Mixed(l) => {
                    let water_changed = match &mut l.water {
                        None if water == 0 => false,
                        None => {
                            let mut lw = Box::new([0; LAYER]);
                            lw[s..s + len].fill(water);
                            l.water = Some(lw);
                            true
                        }
                        Some(lw) => {
                            let diff = lw[s..s + len].iter().any(|&w| w != water);
                            if diff {
                                lw[s..s + len].fill(water);
                            }
                            diff
                        }
                    };
                    let mat_diff = l.mat[s..s + len].iter().any(|&m| m != mat);
                    let occ_diff = l.occ[s..s + len].iter().any(|&o| o != occ);
                    if mat_diff {
                        l.mat[s..s + len].fill(mat);
                    }
                    if occ_diff {
                        l.occ[s..s + len].fill(occ);
                    }
                    changed |= mat_diff || occ_diff || water_changed;
                }
            }
            i += len;
            n -= len;
        }
        if changed {
            if mat != 0 && (mat as u32) < 32 {
                self.mat_mask |= 1u32 << mat;
            }
            self.water_bytes |= water != 0;
        }
        changed
    }

    /// Recomputes `mat_mask` and `water_bytes`, folds layers that became
    /// uniform back into one value, and returns the number of non-Air voxels.
    fn recompute_meta(&mut self) -> usize {
        let mut mask = 0u32;
        let mut count = 0usize;
        let mut water = false;
        for layer in self.layers.iter_mut() {
            if let Layer::Mixed(l) = layer {
                if l.water.as_ref().is_some_and(|w| w.iter().all(|&x| x == 0)) {
                    l.water = None;
                }
                let (m, o) = (l.mat[0], l.occ[0]);
                let w = l.water.as_ref().map_or(0, |w| w[0]);
                if l.mat.iter().all(|&x| x == m)
                    && l.occ.iter().all(|&x| x == o)
                    && l.water.as_ref().is_none_or(|lw| lw.iter().all(|&x| x == w))
                {
                    *layer = Layer::Same(m, o, w);
                }
            }
            match layer {
                Layer::Same(m, _, w) => {
                    if *m != 0 {
                        count += LAYER;
                        if (*m as u32) < 32 {
                            mask |= 1u32 << *m;
                        }
                    }
                    water |= *w != 0;
                }
                Layer::Mixed(l) => {
                    for &m in l.mat.iter() {
                        if m != 0 {
                            count += 1;
                            if (m as u32) < 32 {
                                mask |= 1u32 << m;
                            }
                        }
                    }
                    water |= l.water.is_some();
                }
            }
        }
        self.mat_mask = mask;
        self.water_bytes = water;
        count
    }

    /// Whether two chunks hold the same materials and occupancies (water
    /// too with `with_water`).
    fn same_as(&self, other: &Chunk, with_water: bool) -> bool {
        (0..CS).all(|y| match (&self.layers[y], &other.layers[y]) {
            (Layer::Same(m, o, w), Layer::Same(m2, o2, w2)) => m == m2 && o == o2 && (!with_water || w == w2),
            _ => {
                let (a, b) = (self.layer(y), other.layer(y));
                a.0 == b.0 && a.1 == b.1 && (!with_water || same_water_slices(a.2, b.2))
            }
        })
    }

    #[inline]
    fn has_water(&self) -> bool {
        (self.mat_mask & (1u32 << WATER)) != 0 || self.water_bytes
    }

    #[inline]
    fn has_solid(&self) -> bool {
        (self.mat_mask & !((1u32 << 0) | (1u32 << WATER))) != 0
    }

    /// Non-Air voxels (as `recompute_meta` counts them).
    fn voxel_count(&self) -> usize {
        self.layers
            .iter()
            .map(|layer| match layer {
                Layer::Same(m, ..) => usize::from(*m != 0) * LAYER,
                Layer::Mixed(l) => l.mat.iter().filter(|&&m| m != 0).count(),
            })
            .sum()
    }
}

/// Sparse voxel grid, stored as 32^3 chunks keyed by chunk coordinate.
/// `Voxels::get` with the last chunk remembered (see `Voxels::sampler`).
pub struct Sampler<'a> {
    v: &'a Voxels,
    last: std::cell::Cell<Option<([i32; 3], Option<&'a Chunk>)>>,
}

impl Sampler<'_> {
    pub fn get(&self, x: i32, y: i32, z: i32) -> (u8, f32) {
        let v = [x, y, z];
        let k = chunk_key(v);
        let c = match self.last.get() {
            Some((lk, c)) if lk == k => c,
            _ => {
                let c = self.v.chunks.get(&k);
                self.last.set(Some((k, c)));
                c
            }
        };
        match c {
            None => (0, 0.0),
            Some(c) => {
                let i = local_index(v);
                match c.at(i) {
                    (0, ..) => (0, 0.0),
                    (m, o, _) => (m, occupancy_from_byte(o)),
                }
            }
        }
    }
}

#[derive(Clone)]
pub struct Voxels {
    // (FxHash: a ray asks `chunk_near` 27 lookups for every chunk it crosses.)
    chunks: rustc_hash::FxHashMap<[i32; 3], Chunk>,
    count: usize,
}

impl std::fmt::Debug for Voxels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Voxels")
            .field("chunks", &self.chunks.len())
            .field("count", &self.count)
            .finish()
    }
}

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn byte(&mut self) -> Result<u8, String> {
        let v = *self
            .b
            .get(self.pos)
            .ok_or_else(|| format!("SmoothGrid: truncated at byte {}", self.pos))?;
        self.pos += 1;
        Ok(v)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let s = self
            .b
            .get(self.pos..self.pos + n)
            .ok_or_else(|| format!("SmoothGrid: truncated at byte {}", self.pos))?;
        self.pos += n;
        Ok(s)
    }
}

impl Voxels {
    pub fn empty() -> Self {
        Voxels {
            chunks: Default::default(),
            count: 0,
        }
    }

    /// Decodes a SmoothGrid blob. An empty blob is an empty grid; a shared
    /// grid's stand-in (`terrain_store`) is a copy of that grid as it is now.
    pub fn decode(bytes: &[u8]) -> Result<Voxels, String> {
        if let Some(shared) = crate::terrain_store::resolve(bytes) {
            return shared.map(|s| s.snapshot().0);
        }
        let mut out = Voxels::empty();
        if bytes.is_empty() {
            return Ok(out);
        }
        if bytes.len() < 2 {
            return Err("SmoothGrid: truncated header".into());
        }
        let version = bytes[0];
        if version != 1 {
            return Err(format!(
                "SmoothGrid: unsupported version {version} (only version 1 is known)"
            ));
        }
        let exp = bytes[1] as u32;
        if exp > 8 {
            return Err(format!(
                "SmoothGrid: chunk size exponent {exp} out of range"
            ));
        }
        let edge = 1usize << exp;
        let cells = edge * edge * edge;
        let mut r = Reader { b: bytes, pos: 2 };
        let mut cur = [0i32; 3];
        let mut needs_finish = false;
        let mut buf_mat = [0u8; LAYER];
        let mut buf_occ = [0u8; LAYER];
        let mut buf_water = [0u16; LAYER];

        while r.pos < bytes.len() {
            let off = r.take(12)?;
            let mut d = [0u32; 3];
            for k in 0..4 {
                for a in 0..3 {
                    d[a] = (d[a] << 8) | off[k * 3 + a] as u32;
                }
            }
            for a in 0..3 {
                cur[a] = cur[a].wrapping_add(d[a] as i32);
            }
            let origin = cur.map(|c| c as i64 * edge as i64);
            if origin.iter().any(|o| o.abs() + edge as i64 > COORD_LIMIT) {
                return Err(format!(
                    "SmoothGrid: chunk {cur:?} is outside the supported range"
                ));
            }
            let origin = origin.map(|o| o as i32);

            if exp == CHUNK_SHIFT && !out.chunks.contains_key(&cur) {
                let mut layers: Vec<Layer> = Vec::with_capacity(CS);
                let mut chunk_count = 0usize;
                let mut chunk_mask = 0u32;
                let mut chunk_water_bytes = false;
                let mut layer_uniform: Option<(u8, u8, u16)> = None;
                let mut layer_mixed = false;
                let mut layer_has_water = false;

                let mut i = 0usize;
                while i < CV {
                    let at = r.pos;
                    let flag = r.byte()?;
                    let mat = flag & 0x3f;
                    if mat as usize >= MATERIALS.len() {
                        return Err(format!(
                            "SmoothGrid: unknown material index {mat} at byte {at}"
                        ));
                    }
                    let occ = if flag & 0x40 != 0 { r.byte()? } else { 255 };
                    let mut n = 1usize;
                    let mut water = 0u16;
                    if flag & 0x80 != 0 {
                        let c = r.byte()?;
                        if c == 0 {
                            water = r.byte()? as u16 + 1;
                        } else {
                            n = c as usize + 1;
                        }
                    }
                    if i + n > CV {
                        return Err(format!(
                            "SmoothGrid: run at byte {at} runs past the end of its chunk"
                        ));
                    }
                    let (sm, so, sw) = if mat == 0 {
                        (0u8, 0u8, 0u16)
                    } else {
                        // Shoreline water only exists beside a partial solid.
                        let w = if mat == WATER || occ == 255 { 0 } else { water };
                        (mat, occ, w)
                    };
                    let mut rem = n;
                    while rem > 0 {
                        let s = i & (LAYER - 1);
                        let len = rem.min(LAYER - s);
                        if !layer_mixed {
                            if s == 0 {
                                layer_uniform = Some((sm, so, sw));
                            } else if layer_uniform != Some((sm, so, sw)) {
                                let (um, uo, uw) = layer_uniform.unwrap();
                                buf_mat[..s].fill(um);
                                buf_occ[..s].fill(uo);
                                if uw != 0 || sw != 0 {
                                    buf_water[..s].fill(uw);
                                    buf_water[s..s + len].fill(sw);
                                    layer_has_water = true;
                                }
                                buf_mat[s..s + len].fill(sm);
                                buf_occ[s..s + len].fill(so);
                                layer_mixed = true;
                            }
                        } else {
                            buf_mat[s..s + len].fill(sm);
                            buf_occ[s..s + len].fill(so);
                            if sw != 0 {
                                if !layer_has_water {
                                    buf_water[..s].fill(0);
                                    layer_has_water = true;
                                }
                                buf_water[s..s + len].fill(sw);
                            } else if layer_has_water {
                                buf_water[s..s + len].fill(0);
                            }
                        }
                        i += len;
                        rem -= len;
                        if (i & (LAYER - 1)) == 0 {
                            if !layer_mixed {
                                let (um, uo, uw) = layer_uniform.unwrap();
                                layers.push(Layer::Same(um, uo, uw));
                                if um != 0 {
                                    chunk_count += LAYER;
                                    if (um as u32) < 32 {
                                        chunk_mask |= 1u32 << um;
                                    }
                                }
                                chunk_water_bytes |= uw != 0;
                            } else {
                                for &m in &buf_mat {
                                    if m != 0 {
                                        chunk_count += 1;
                                        if (m as u32) < 32 {
                                            chunk_mask |= 1u32 << m;
                                        }
                                    }
                                }
                                let water_box = if layer_has_water {
                                    chunk_water_bytes = true;
                                    Some(Box::new(buf_water))
                                } else {
                                    None
                                };
                                layers.push(Layer::Mixed(Box::new(Mixed {
                                    mat: buf_mat,
                                    occ: buf_occ,
                                    water: water_box,
                                })));
                            }
                            layer_uniform = None;
                            layer_mixed = false;
                            layer_has_water = false;
                        }
                    }
                }
                if chunk_count > 0 {
                    out.count += chunk_count;
                    out.chunks.insert(
                        cur,
                        Chunk {
                            layers: layers.into_boxed_slice(),
                            mat_mask: chunk_mask,
                            water_bytes: chunk_water_bytes,
                        },
                    );
                }
            } else {
                needs_finish = true;
                let mut i = 0usize;
                while i < cells {
                    let at = r.pos;
                    let flag = r.byte()?;
                    let mat = flag & 0x3f;
                    if mat as usize >= MATERIALS.len() {
                        return Err(format!(
                            "SmoothGrid: unknown material index {mat} at byte {at}"
                        ));
                    }
                    let occ = if flag & 0x40 != 0 { r.byte()? } else { 255 };
                    let mut n = 1usize;
                    let mut water = 0u16;
                    if flag & 0x80 != 0 {
                        let c = r.byte()?;
                        if c == 0 {
                            water = r.byte()? as u16 + 1;
                        } else {
                            n = c as usize + 1;
                        }
                    }
                    if i + n > cells {
                        return Err(format!(
                            "SmoothGrid: run at byte {at} runs past the end of its chunk"
                        ));
                    }
                    if mat != 0 {
                        // Shoreline water only exists beside a partial solid.
                        if mat == WATER || occ == 255 {
                            water = 0;
                        }
                        if exp == CHUNK_SHIFT {
                            out.chunk_mut(cur).write(i, n, mat, occ, water);
                        } else {
                            for j in i..i + n {
                                let l = [j % edge, j / (edge * edge), (j / edge) % edge];
                                let v = [
                                    origin[0] + l[0] as i32,
                                    origin[1] + l[1] as i32,
                                    origin[2] + l[2] as i32,
                                ];
                                out.chunk_mut(chunk_key(v))
                                    .write(local_index(v), 1, mat, occ, water);
                            }
                        }
                    }
                    i += n;
                }
            }
        }
        if needs_finish {
            out.finish();
        }
        Ok(out)
    }

    fn chunk_mut(&mut self, key: [i32; 3]) -> &mut Chunk {
        self.chunks.entry(key).or_insert_with(Chunk::new)
    }

    fn finish(&mut self) {
        let mut total = 0usize;
        self.chunks.retain(|_, c| {
            let n = c.recompute_meta();
            total += n;
            n > 0
        });
        self.count = total;
    }

    /// Writes one voxel: SmoothGrid material index and occupancy (0..1);
    /// material 0 (Air) clears it.
    pub fn set(&mut self, v: [i32; 3], mat: u8, occupancy: f32) {
        self.set_many([(v, mat, occupancy)]);
    }

    /// Writes many voxels (Terrain:WriteVoxels): (voxel, material, occupancy),
    /// as `set`, updating metadata and count only on touched chunks.
    pub fn set_many(&mut self, voxels: impl IntoIterator<Item = ([i32; 3], u8, f32)>) {
        self.edit(voxels);
    }

    /// Writes voxels as `set_many`, keeping the count as it goes (no full
    /// recount): the Terrain Editor's brush, every frame on big places.
    pub fn edit(&mut self, voxels: impl IntoIterator<Item = ([i32; 3], u8, f32)>) {
        let mut touched: rustc_hash::FxHashSet<[i32; 3]> = Default::default();
        for (v, mat, occupancy) in voxels {
            let (mat, occ) = match occupancy_to_byte(occupancy) {
                Some(b) if mat != 0 => (mat, b),
                _ => (0, 0),
            };
            let key = chunk_key(v);
            let li = local_index(v);
            if mat == 0 {
                if let Some(ch) = self.chunks.get_mut(&key) {
                    let old = ch.mat(li);
                    if old != 0 {
                        ch.write(li, 1, 0, 0, 0);
                        self.count -= 1;
                        touched.insert(key);
                    }
                }
            } else {
                let ch = self.chunks.entry(key).or_insert_with(Chunk::new);
                let old = ch.mat(li);
                ch.write(li, 1, mat, occ, 0);
                if old == 0 {
                    self.count += 1;
                }
                touched.insert(key);
            }
        }
        for k in touched {
            let empty = self
                .chunks
                .get_mut(&k)
                .is_some_and(|c| c.recompute_meta() == 0);
            if empty {
                self.chunks.remove(&k);
            }
        }
    }

    /// Number of non-Air voxels (Water included).
    pub fn count(&self) -> usize {
        self.count
    }

    /// Number of stored (non-empty) 32^3 chunks.
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Material and solid occupancy (0..1) of a voxel; Air is `(0, 0.0)`.
    pub fn get(&self, x: i32, y: i32, z: i32) -> (u8, f32) {
        let v = [x, y, z];
        match self.chunks.get(&chunk_key(v)) {
            None => (0, 0.0),
            Some(c) => {
                let i = local_index(v);
                match c.at(i) {
                    (0, ..) => (0, 0.0),
                    (m, o, _) => (m, occupancy_from_byte(o)),
                }
            }
        }
    }

    /// Whether a world point is in water (a Water voxel, or shoreline water
    /// in a solid one).
    pub fn water_at(&self, p: [f32; 3]) -> bool {
        let v = p.map(|x| (x / VOXEL).floor() as i32);
        let Some(c) = self.chunks.get(&chunk_key(v)) else {
            return false;
        };
        let i = local_index(v);
        let (m, _, w) = c.at(i);
        m == WATER || w != 0
    }

    /// Whether two grids hold the same solid (non-water) voxels, which is all
    /// collision is made of: a water fill (Place B's start) leaves it as it was.
    pub fn same_solid(&self, other: &Voxels) -> bool {
        for (k, c) in &self.chunks {
            if solid_differs(Some(c), other.chunks.get(k)) {
                return false;
            }
        }
        for (k, c) in &other.chunks {
            if !self.chunks.contains_key(k) && solid_differs(None, Some(c)) {
                return false;
            }
        }
        true
    }

    /// World-space (studs) box enclosing every voxel whose solid material or
    /// occupancy differs between `self` and `other` (what `same_solid` compares);
    /// None when they are the same.
    pub fn solid_diff_world_bounds(&self, other: &Voxels) -> Option<([f32; 3], [f32; 3])> {
        let solid = |c: Option<&Chunk>, i: usize| match c.map(|c| c.at(i)) {
            Some((m, o, _)) if m != 0 && m != WATER => (m, o),
            _ => (0, 0),
        };
        let mut lo = [i32::MAX; 3];
        let mut hi = [i32::MIN; 3];
        let keys: std::collections::HashSet<&[i32; 3]> = self.chunks.keys().chain(other.chunks.keys()).collect();
        for k in keys {
            let (a, b) = (self.chunks.get(k), other.chunks.get(k));
            if !solid_differs(a, b) {
                continue;
            }
            let base = k.map(|c| c << CHUNK_SHIFT);
            for y in 0..CS {
                for z in 0..CS {
                    for x in 0..CS {
                        let i = lidx(x, y, z);
                        if solid(a, i) != solid(b, i) {
                            let v = [base[0] + x as i32, base[1] + y as i32, base[2] + z as i32];
                            for j in 0..3 {
                                lo[j] = lo[j].min(v[j]);
                                hi[j] = hi[j].max(v[j]);
                            }
                        }
                    }
                }
            }
        }
        (lo[0] <= hi[0]).then(|| (lo.map(|c| c as f32 * VOXEL), hi.map(|c| (c + 1) as f32 * VOXEL)))
    }

    /// A reader for many nearby `get`s (ray marches): it keeps the last
    /// chunk it looked up, so neighbouring voxels cost no hash lookup.
    pub fn sampler(&self) -> Sampler<'_> {
        Sampler {
            v: self,
            last: std::cell::Cell::new(None),
        }
    }

    /// Whether `p` is under the water as it is drawn: the surface-nets level
    /// of the column (a top water voxel of occupancy o reaches o voxels above
    /// its centre) less WATER_RAY_DROP, where Studio draws it. The camera's
    /// underwater fog uses this; a whole-voxel test turned it on up to two
    /// studs above the visible water (Pirate Island, voxels 62 % full).
    pub fn under_drawn_water(&self, p: [f32; 3]) -> bool {
        let y = p[1] + WATER_RAY_DROP;
        let v = [p[0], y, p[2]].map(|x| (x / VOXEL).floor() as i32);
        let level = |vy: i32| (vy as f32 + 0.5) * VOXEL + self.water(v[0], vy, v[2]) * VOXEL;
        if self.water(v[0], v[1], v[2]) > 0.0 {
            self.water(v[0], v[1] + 1, v[2]) > 0.0 || y < level(v[1])
        } else {
            self.water(v[0], v[1] - 1, v[2]) > 0.0 && y < level(v[1] - 1)
        }
    }

    /// Water occupancy (0..1): the occupancy of a Water voxel, or the shoreline
    /// water stored beside a partial solid.
    pub fn water(&self, x: i32, y: i32, z: i32) -> f32 {
        let v = [x, y, z];
        let Some(c) = self.chunks.get(&chunk_key(v)) else {
            return 0.0;
        };
        match c.at(local_index(v)) {
            (WATER, o, _) => occupancy_from_byte(o),
            (_, _, w) if w != 0 => w as f32 / 256.0,
            _ => 0.0,
        }
    }

    /// Whether the 32³ storage chunk holding voxel `v` exists (it may still
    /// be all Air).
    /// A stored chunk's material and raw occupancy bytes in its Y layer `y`
    /// (0..32; 32² each, X fastest, then Z), by chunk key (voxel coordinates >> 5).
    pub fn chunk_layer_bytes(&self, key: [i32; 3], y: usize) -> Option<(&[u8], &[u8])> {
        self.chunks.get(&key).map(|c| {
            let (m, o, _) = c.layer(y);
            (m, o)
        })
    }

    /// Whether the 32³ chunk at `key` has identical raw voxels (material,
    /// occupancy, and shoreline water) in both grids.
    pub fn chunk_same_raw(&self, other: &Voxels, key: [i32; 3]) -> bool {
        match (self.chunks.get(&key), other.chunks.get(&key)) {
            (None, None) => true,
            (Some(a), Some(b)) => a.same_as(b, true),
            _ => false,
        }
    }

    /// Copies the 32³ storage chunk at `key` from `src` into `self` (removing
    /// it if `src` has no chunk there) and updates `count`.
    pub fn copy_chunk_from(&mut self, src: &Voxels, key: [i32; 3]) {
        if let Some(old) = self.chunks.remove(&key) {
            self.count = self.count.saturating_sub(old.voxel_count());
        }
        if let Some(c) = src.chunks.get(&key) {
            self.count += c.voxel_count();
            self.chunks.insert(key, c.clone());
        }
    }

    pub fn chunk_has_voxels(&self, v: [i32; 3]) -> bool {
        self.contains_chunk(chunk_key(v))
    }

    /// Test a storage chunk key, as returned by `chunk_keys`.
    pub fn contains_chunk(&self, key: [i32; 3]) -> bool {
        self.chunks.contains_key(&key)
    }

    /// Whether chunk `key` or any chunk beside it (the ones its surface is
    /// made from) is stored: if not, the chunk has no surface at all.
    pub fn chunk_near(&self, key: [i32; 3]) -> bool {
        (-1..=1).any(|dx| {
            (-1..=1).any(|dy| (-1..=1).any(|dz| self.chunks.contains_key(&[key[0] + dx, key[1] + dy, key[2] + dz])))
        })
    }

    /// The lowest and highest voxel row any stored chunk covers (cheap: from
    /// the chunk keys, so it can be a little wider than the voxels).
    pub fn y_range(&self) -> Option<(i32, i32)> {
        let lo = self.chunks.keys().map(|k| k[1]).min()?;
        let hi = self.chunks.keys().map(|k| k[1]).max()?;
        Some((lo << CHUNK_SHIFT, (hi << CHUNK_SHIFT) + CS as i32 - 1))
    }

    /// Inclusive min/max voxel coordinates of non-Air voxels.
    pub fn bounds(&self) -> Option<([i32; 3], [i32; 3])> {
        self.chunks.keys().filter_map(|&k| self.chunk_bounds(k)).reduce(bounds_union)
    }

    /// Inclusive min/max voxel coordinates of chunk `key`'s non-Air voxels
    /// (a reader keeping the grid's bounds by chunk rescans only the chunks
    /// that changed).
    pub fn chunk_bounds(&self, key: [i32; 3]) -> Option<([i32; 3], [i32; 3])> {
        let c = self.chunks.get(&key)?;
        let base = key.map(|c| c << CHUNK_SHIFT);
        let mut lo = [i32::MAX; 3];
        let mut hi = [i32::MIN; 3];
        for y in 0..CS {
            for z in 0..CS {
                let row = &c.from(lidx(0, y, z)).0[..CS];
                let Some(x0) = row.iter().position(|&m| m != 0) else {
                    continue;
                };
                let x1 = row.iter().rposition(|&m| m != 0).unwrap_or(x0);
                let a = [base[0] + x0 as i32, base[1] + y as i32, base[2] + z as i32];
                let b = [base[0] + x1 as i32, a[1], a[2]];
                for i in 0..3 {
                    lo[i] = lo[i].min(a[i]);
                    hi[i] = hi[i].max(b[i]);
                }
            }
        }
        (lo[0] <= hi[0]).then_some((lo, hi))
    }

    /// World-space (studs) box enclosing every non-Air voxel.
    pub fn world_bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        self.bounds().map(voxel_bounds_to_world)
    }

    /// Coarse world-space (studs) box enclosing every stored 32³ chunk.
    /// Runs in O(chunk_count) without scanning voxels; always a superset of
    /// `world_bounds()`.
    pub fn chunk_world_bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        let mut iter = self.chunks.keys();
        let first = *iter.next()?;
        let (mut lo, mut hi) = (first, first);
        for k in iter {
            for a in 0..3 {
                lo[a] = lo[a].min(k[a]);
                hi[a] = hi[a].max(k[a]);
            }
        }
        let chunk_studs = CS as f32 * VOXEL;
        Some((
            lo.map(|c| c as f32 * chunk_studs),
            hi.map(|c| (c + 1) as f32 * chunk_studs),
        ))
    }

    /// Coarse world-space (studs) box enclosing every stored 32³ chunk that
    /// holds any water (Water voxel or shoreline water). Runs in O(chunk_count).
    pub fn water_world_bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        let mut iter = self.chunks.iter().filter(|(_, c)| c.has_water()).map(|(&k, _)| k);
        let first = iter.next()?;
        let (mut lo, mut hi) = (first, first);
        for k in iter {
            for a in 0..3 {
                lo[a] = lo[a].min(k[a]);
                hi[a] = hi[a].max(k[a]);
            }
        }
        let chunk_studs = CS as f32 * VOXEL;
        Some((
            lo.map(|c| c as f32 * chunk_studs),
            hi.map(|c| (c + 1) as f32 * chunk_studs),
        ))
    }

    /// Whether chunk `key` itself contains any solid (non-water) voxel.
    #[inline]
    pub fn chunk_has_solid(&self, key: [i32; 3]) -> bool {
        self.chunks.get(&key).is_some_and(Chunk::has_solid)
    }

    /// Whether chunk `key` can emit any solid (non-water) surface quads.
    /// A chunk owns edges `(p, q)` with `p` inside `key` and `q` in `key` or
    /// one step along `+X`, `+Y`, or `+Z`.
    pub fn has_solid_near(&self, key: [i32; 3]) -> bool {
        let keys = [
            key,
            [key[0] + 1, key[1], key[2]],
            [key[0], key[1] + 1, key[2]],
            [key[0], key[1], key[2] + 1],
        ];
        keys.iter()
            .any(|k| self.chunks.get(k).is_some_and(Chunk::has_solid))
    }

    /// Evaluates the solid surface-nets vertex `(world_pos, outward_normal)` and
    /// dominant solid material for global dual cell `gc` (whose 8 voxel corners
    /// are `gc + (dx, dy, dz)` for `dx, dy, dz in 0..=1`), matching `Grid::cell_vertex`.
    fn eval_solid_cell(sampler: &Sampler<'_>, gc: [i32; 3]) -> ([f32; 3], [f32; 3], u8) {
        let mut d = [0.0f32; 8];
        let mut kinds = [0u8; 8];
        let mut sums: [(u8, f32); 8] = [(0, 0.0); 8];
        let mut nmat = 0usize;
        for i in 0..8 {
            let (m, occ) = sampler.get(
                gc[0] + (i & 1) as i32,
                gc[1] + ((i >> 1) & 1) as i32,
                gc[2] + ((i >> 2) & 1) as i32,
            );
            if m != 0 && m != WATER {
                let s = 0.5 + 0.5 * occ;
                d[i] = s;
                kinds[i] = 1;
                match sums[..nmat].iter_mut().find(|e| e.0 == m) {
                    Some(e) => e.1 += s,
                    None => {
                        sums[nmat] = (m, s);
                        nmat += 1;
                    }
                }
            }
        }
        let mut best_mat = (0u8, -1.0f32);
        for &(m, o) in &sums[..nmat] {
            if o > best_mat.1 + 1e-6 || ((o - best_mat.1).abs() <= 1e-6 && m < best_mat.0) {
                best_mat = (m, o);
            }
        }
        let mut sum = [0.0f32; 3];
        let mut n = 0u32;
        for &(a, b) in &CUBE_EDGES {
            if kinds[a] != kinds[b] {
                let t = if kinds[a] > kinds[b] {
                    ((d[a] - 0.5) * 2.0).clamp(0.0, 1.0)
                } else {
                    1.0 - ((d[b] - 0.5) * 2.0).clamp(0.0, 1.0)
                };
                for (k, s) in sum.iter_mut().enumerate() {
                    let ca = ((a >> k) & 1) as f32;
                    let cb = ((b >> k) & 1) as f32;
                    *s += ca + (cb - ca) * t;
                }
                n += 1;
            }
        }
        let mut fp = if n > 0 { sum.map(|s| s / n as f32) } else { [0.5; 3] };
        let nrm = gradient_normal(&d, fp)
            .or_else(|| gradient_normal(&d, [0.5; 3]))
            .unwrap_or([0.0, 1.0, 0.0]);
        let shape = shape_of(best_mat.0);
        if shape.cubify {
            fp = [0.5; 3];
        } else if shape.quantize > 0.0 {
            fp = fp.map(|f| ((f - 0.5) / shape.quantize).round() * shape.quantize + 0.5);
        } else if shape.shift > 0.0 {
            let h = studio_cell_hash(gc);
            for (k, f) in fp.iter_mut().enumerate() {
                let b = ((h >> (8 * k)) & 0xff) as f32;
                *f += (2.0 * b / 255.0 - 1.0) * shape.shift;
            }
        }
        fp = fp.map(|f| f.clamp(0.0, 1.0));
        let pos = [0, 1, 2].map(|k| ((gc[k] as f64 + fp[k] as f64 + 0.5) * VOXEL as f64) as f32);
        (pos, nrm, best_mat.0)
    }

    /// Whether `world` (studs) lies inside the solid (non-water) terrain volume.
    /// Fast-paths all-solid and all-air dual cells in O(1), and tests the local
    /// surface-nets tangent plane for mixed boundary cells.
    pub fn is_point_inside_solid(&self, world: [f32; 3]) -> bool {
        if self.chunks.is_empty() || !world.iter().all(|v| v.is_finite()) {
            return false;
        }
        let gc = [0, 1, 2].map(|k| (world[k] / VOXEL - 0.5).floor() as i32);
        let sampler = self.sampler();
        let mut solid_count = 0u8;
        for i in 0..8 {
            let (m, _) = sampler.get(
                gc[0] + (i & 1) as i32,
                gc[1] + ((i >> 1) & 1) as i32,
                gc[2] + ((i >> 2) & 1) as i32,
            );
            if m != 0 && m != WATER {
                solid_count += 1;
            }
        }
        if solid_count == 0 {
            return false;
        }
        if solid_count == 8 {
            return true;
        }
        let (pos, nrm, _) = Self::eval_solid_cell(&sampler, gc);
        let d = (world[0] - pos[0]) * nrm[0]
            + (world[1] - pos[1]) * nrm[1]
            + (world[2] - pos[2]) * nrm[2];
        d <= 0.0
    }

    /// Evaluates only `(world_pos, dominant_solid_material)` for global dual cell
    /// `gc`, skipping the gradient normal computation (used by triangle queries).
    fn eval_solid_cell_pos_mat(
        sampler: &Sampler<'_>,
        gc: [i32; 3],
        shapes: &[Shape; 32],
    ) -> ([f32; 3], u8) {
        let mut d = [0.0f32; 8];
        let mut kinds = [0u8; 8];
        let mut sums: [(u8, f32); 8] = [(0, 0.0); 8];
        let mut nmat = 0usize;
        for i in 0..8 {
            let (m, occ) = sampler.get(
                gc[0] + (i & 1) as i32,
                gc[1] + ((i >> 1) & 1) as i32,
                gc[2] + ((i >> 2) & 1) as i32,
            );
            if m != 0 && m != WATER {
                let s = 0.5 + 0.5 * occ;
                d[i] = s;
                kinds[i] = 1;
                match sums[..nmat].iter_mut().find(|e| e.0 == m) {
                    Some(e) => e.1 += s,
                    None => {
                        sums[nmat] = (m, s);
                        nmat += 1;
                    }
                }
            }
        }
        let mut best_mat = (0u8, -1.0f32);
        for &(m, o) in &sums[..nmat] {
            if o > best_mat.1 + 1e-6 || ((o - best_mat.1).abs() <= 1e-6 && m < best_mat.0) {
                best_mat = (m, o);
            }
        }
        let mut sum = [0.0f32; 3];
        let mut n = 0u32;
        for &(a, b) in &CUBE_EDGES {
            if kinds[a] != kinds[b] {
                let t = if kinds[a] > kinds[b] {
                    ((d[a] - 0.5) * 2.0).clamp(0.0, 1.0)
                } else {
                    1.0 - ((d[b] - 0.5) * 2.0).clamp(0.0, 1.0)
                };
                for (k, s) in sum.iter_mut().enumerate() {
                    let ca = ((a >> k) & 1) as f32;
                    let cb = ((b >> k) & 1) as f32;
                    *s += ca + (cb - ca) * t;
                }
                n += 1;
            }
        }
        let mut fp = if n > 0 { sum.map(|s| s / n as f32) } else { [0.5; 3] };
        let shape = if (best_mat.0 as usize) < 32 {
            shapes[best_mat.0 as usize]
        } else {
            Shape::default()
        };
        if shape.cubify {
            fp = [0.5; 3];
        } else if shape.quantize > 0.0 {
            fp = fp.map(|f| ((f - 0.5) / shape.quantize).round() * shape.quantize + 0.5);
        } else if shape.shift > 0.0 {
            let h = studio_cell_hash(gc);
            for (k, f) in fp.iter_mut().enumerate() {
                let b = ((h >> (8 * k)) & 0xff) as f32;
                *f += (2.0 * b / 255.0 - 1.0) * shape.shift;
            }
        }
        fp = fp.map(|f| f.clamp(0.0, 1.0));
        let pos = [0, 1, 2].map(|k| ((gc[k] as f64 + fp[k] as f64 + 0.5) * VOXEL as f64) as f32);
        (pos, best_mat.0)
    }

    /// Early-exit solid surface triangle query over world AABB `[lo, hi]`.
    /// Calls `test_tri` on each solid surface-nets triangle whose edge lies near
    /// `[lo, hi]` and returns `true` on the first hit with zero heap allocations
    /// per cell. Skips empty chunks and uniform `Layer::Same` Y-layers, and
    /// caches dual cell vertices across adjacent Y-planes.
    pub fn any_solid_surface_tri_in_box(
        &self,
        lo: [f32; 3],
        hi: [f32; 3],
        mut test_tri: impl FnMut([[f32; 3]; 3]) -> bool,
    ) -> bool {
        if self.chunks.is_empty()
            || !lo.iter().all(|v| v.is_finite())
            || !hi.iter().all(|v| v.is_finite())
            || lo[0] > hi[0]
            || lo[1] > hi[1]
            || lo[2] > hi[2]
        {
            return false;
        }
        let p_min = [0, 1, 2].map(|k| (lo[k] / VOXEL - 1.5).floor() as i32);
        let p_max = [0, 1, 2].map(|k| (hi[k] / VOXEL + 0.5).floor() as i32);
        let ck_lo = p_min.map(|v| v >> CHUNK_SHIFT);
        let ck_hi = p_max.map(|v| v >> CHUNK_SHIFT);

        let span = [0, 1, 2].map(|k| (ck_hi[k] as i64 - ck_lo[k] as i64 + 1).max(0));
        let box_chunks = span[0].saturating_mul(span[1]).saturating_mul(span[2]);
        let sampler = self.sampler();
        let shapes = shapes_for_current_mode();

        #[inline]
        fn layer_uniform_solid(ch: Option<&Chunk>, ly: usize) -> Option<bool> {
            match ch {
                None => Some(false),
                Some(c) => match c.layers[ly] {
                    Layer::Same(m, _, _) => Some(m != 0 && m != WATER),
                    Layer::Mixed(_) => None,
                },
            }
        }

        let mut run_with_cache = |cache: &mut QueryPlaneCache| -> bool {
            let mut visit_chunk = |ck: [i32; 3]| -> bool {
                if !self.has_solid_near(ck) {
                    return false;
                }
                let base = ck.map(|v| v << CHUNK_SHIFT);
                if p_min[0] > base[0] + CS as i32 - 1
                    || p_max[0] < base[0]
                    || p_min[1] > base[1] + CS as i32 - 1
                    || p_max[1] < base[1]
                    || p_min[2] > base[2] + CS as i32 - 1
                    || p_max[2] < base[2]
                {
                    return false;
                }
                let x0 = (p_min[0] - base[0]).clamp(0, CS as i32 - 1) as usize;
                let x1 = (p_max[0] - base[0]).clamp(0, CS as i32 - 1) as usize;
                let y0 = (p_min[1] - base[1]).clamp(0, CS as i32 - 1) as usize;
                let y1 = (p_max[1] - base[1]).clamp(0, CS as i32 - 1) as usize;
                let z0 = (p_min[2] - base[2]).clamp(0, CS as i32 - 1) as usize;
                let z1 = (p_max[2] - base[2]).clamp(0, CS as i32 - 1) as usize;

                let ch = self.chunks.get(&ck);
                let ch_px = (x1 + 1 == CS).then(|| self.chunks.get(&[ck[0] + 1, ck[1], ck[2]])).flatten();
                let ch_py = (y1 + 1 == CS).then(|| self.chunks.get(&[ck[0], ck[1] + 1, ck[2]])).flatten();
                let ch_pz = (z1 + 1 == CS).then(|| self.chunks.get(&[ck[0], ck[1], ck[2] + 1])).flatten();

                let wx = x1 - x0 + 2;
                let ox = base[0] + x0 as i32 - 1;
                let oz = base[2] + z0 as i32 - 1;
                let mut prev_y: Option<i32> = None;
                let mut prev_plane = 0usize;
                let mut curr_plane = 1usize;
                let mut prev_gen: u32;
                let mut curr_gen = 0u32;

                for ly in y0..=y1 {
                    // Fast-skip uniform Layer::Same Y-layers when neither Y+1 nor X/Z borders
                    // differ in solidness.
                    if let Some(s0) = layer_uniform_solid(ch, ly) {
                        let y_same = if ly + 1 < CS {
                            layer_uniform_solid(ch, ly + 1) == Some(s0)
                        } else {
                            layer_uniform_solid(ch_py, 0) == Some(s0)
                        };
                        if y_same
                            && (x1 + 1 < CS || layer_uniform_solid(ch_px, ly) == Some(s0))
                            && (z1 + 1 < CS || layer_uniform_solid(ch_pz, ly) == Some(s0))
                        {
                            continue;
                        }
                    }

                    let gy = base[1] + ly as i32;
                    if prev_y == Some(gy - 1) {
                        std::mem::swap(&mut prev_plane, &mut curr_plane);
                        prev_gen = curr_gen;
                        curr_gen = cache.next_gen();
                    } else {
                        prev_gen = cache.next_gen();
                        curr_gen = cache.next_gen();
                    }
                    prev_y = Some(gy);

                    let mut eval_cached = |gc: [i32; 3]| -> ([f32; 3], u8) {
                        let (plane, g) = if gc[1] == gy {
                            (curr_plane, curr_gen)
                        } else {
                            debug_assert_eq!(gc[1], gy - 1);
                            (prev_plane, prev_gen)
                        };
                        let ix = (gc[0] - ox) as usize;
                        let iz = (gc[2] - oz) as usize;
                        let slot = ix + iz * wx;
                        if cache.tags[plane][slot] == g {
                            return cache.vals[plane][slot];
                        }
                        let val = Self::eval_solid_cell_pos_mat(&sampler, gc, shapes);
                        cache.tags[plane][slot] = g;
                        cache.vals[plane][slot] = val;
                        val
                    };

                    for lz in z0..=z1 {
                        let gz = base[2] + lz as i32;
                        for lx in x0..=x1 {
                            let gx = base[0] + lx as i32;
                            let (ma, _) = sampler.get(gx, gy, gz);
                            let a_in = ma != 0 && ma != WATER;
                            for axis in 0..3 {
                                let mut q = [gx, gy, gz];
                                q[axis] += 1;
                                let (mb, _) = sampler.get(q[0], q[1], q[2]);
                                let b_in = mb != 0 && mb != WATER;
                                if a_in == b_in {
                                    continue;
                                }
                                let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                                let c00 = [gx, gy, gz];
                                let mut c10 = c00;
                                c10[u] -= 1;
                                let mut c01 = c00;
                                c01[v] -= 1;
                                let mut c11 = c10;
                                c11[v] -= 1;
                                let (p00, m00) = eval_cached(c00);
                                let (p10, m10) = eval_cached(c10);
                                let (p11, m11) = eval_cached(c11);
                                let (p01, m01) = eval_cached(c01);
                                let (q4, m4) = if a_in {
                                    ([p00, p10, p11, p01], [m00, m10, m11, m01])
                                } else {
                                    ([p00, p01, p11, p10], [m00, m01, m11, m10])
                                };
                                let flip = m4[1] == m4[3] && (m4[1] == m4[2] || m4[1] == m4[0]);
                                let (t0, t1) = if !flip {
                                    ([q4[0], q4[1], q4[2]], [q4[0], q4[2], q4[3]])
                                } else {
                                    ([q4[0], q4[1], q4[3]], [q4[1], q4[2], q4[3]])
                                };
                                if test_tri(t0) || test_tri(t1) {
                                    return true;
                                }
                            }
                        }
                    }
                }
                false
            };

            if box_chunks <= (self.chunks.len() as i64 * 4).max(64) {
                for cz in ck_lo[2]..=ck_hi[2] {
                    for cy in ck_lo[1]..=ck_hi[1] {
                        for cx in ck_lo[0]..=ck_hi[0] {
                            if visit_chunk([cx, cy, cz]) {
                                return true;
                            }
                        }
                    }
                }
            } else {
                let mut visited: rustc_hash::FxHashSet<[i32; 3]> = Default::default();
                for (&k, c) in &self.chunks {
                    if !c.has_solid() {
                        continue;
                    }
                    for cand in [
                        k,
                        [k[0] - 1, k[1], k[2]],
                        [k[0], k[1] - 1, k[2]],
                        [k[0], k[1], k[2] - 1],
                    ] {
                        if cand[0] >= ck_lo[0]
                            && cand[0] <= ck_hi[0]
                            && cand[1] >= ck_lo[1]
                            && cand[1] <= ck_hi[1]
                            && cand[2] >= ck_lo[2]
                            && cand[2] <= ck_hi[2]
                            && visited.insert(cand)
                            && visit_chunk(cand)
                        {
                            return true;
                        }
                    }
                }
            }
            false
        };

        QUERY_PLANE_CACHE.with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                run_with_cache(&mut cache)
            } else {
                let mut fallback = QueryPlaneCache::new();
                run_with_cache(&mut fallback)
            }
        })
    }

    /// All chunk keys that could emit solid (non-water) surface geometry.
    pub fn solid_surface_chunks(&self) -> Vec<[i32; 3]> {
        if self.chunks.is_empty() {
            return Vec::new();
        }
        let mut set: rustc_hash::FxHashSet<[i32; 3]> =
            rustc_hash::FxHashSet::with_capacity_and_hasher(self.chunks.len() * 2, Default::default());
        for (&k, c) in &self.chunks {
            if !c.has_solid() {
                continue;
            }
            set.insert(k);
            set.insert([k[0] - 1, k[1], k[2]]);
            set.insert([k[0], k[1] - 1, k[2]]);
            set.insert([k[0], k[1], k[2] - 1]);
        }
        set.into_iter().collect()
    }

    /// All chunk keys that could emit water surface geometry (exact superset
    /// of chunks with non-empty `chunk_water_mesh`, skipping dry regions in O(wet)).
    pub fn water_surface_chunks(&self) -> Vec<[i32; 3]> {
        if self.chunks.is_empty() {
            return Vec::new();
        }
        let mut set: rustc_hash::FxHashSet<[i32; 3]> = Default::default();
        for (&k, c) in &self.chunks {
            if !c.has_water() {
                continue;
            }
            for dz in -1..=1 {
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        let cand = [k[0] + dx, k[1] + dy, k[2] + dz];
                        if self.chunks.contains_key(&cand)
                            || self.chunks.contains_key(&[cand[0] + 1, cand[1], cand[2]])
                            || self.chunks.contains_key(&[cand[0], cand[1] + 1, cand[2]])
                            || self.chunks.contains_key(&[cand[0], cand[1], cand[2] + 1])
                        {
                            set.insert(cand);
                        }
                    }
                }
            }
        }
        set.into_iter().collect()
    }

    /// Finds Workspace.Terrain and decodes its SmoothGrid. `None` when there is
    /// no Terrain or it has no SmoothGrid property.
    pub fn from_dom(dom: &rbx_dom_weak::WeakDom) -> Option<Result<Voxels, String>> {
        Some(Self::smooth_grid_bytes(dom)?.map_err(|kind| {
            format!("SmoothGrid has unexpected type {kind:?}")
        }).and_then(Self::decode))
    }

    /// Borrows the serialized grid so consumers can detect identical terrain
    /// across a general document invalidation without decoding it again.
    pub fn smooth_grid_bytes(dom: &rbx_dom_weak::WeakDom) -> Option<Result<&[u8], rbx_types::VariantType>> {
        let ws = dom
            .root()
            .children()
            .iter()
            .filter_map(|r| dom.get_by_ref(*r))
            .find(|i| i.class.as_str() == "Workspace")?;
        let terrain = ws
            .children()
            .iter()
            .filter_map(|r| dom.get_by_ref(*r))
            .find(|i| i.class.as_str() == "Terrain")?;
        match terrain.properties.get(&rbx_dom_weak::ustr("SmoothGrid"))? {
            rbx_types::Variant::BinaryString(b) => Some(Ok(b.as_ref())),
            rbx_types::Variant::SharedString(s) => Some(Ok(s.data())),
            other => Some(Err(other.ty())),
        }
    }
}

// ---------------------------------------------------------------- editing

impl Voxels {
    /// The SmoothGrid blob `decode` reads: version 1, 32³ chunks, each a
    /// 12-byte offset from the previous chunk (four bytes per axis,
    /// interleaved, most significant first) then runs of
    /// `flag (material | 0x40 occupancy byte | 0x80 count byte) [occ] [n - 1]`,
    /// a count byte of 0 carrying one voxel's shoreline water instead.
    pub fn encode(&self) -> Vec<u8> {
        self.encode_where(|_| true)
    }

    pub fn chunk_keys(&self) -> impl Iterator<Item = [i32; 3]> + '_ {
        self.chunks.keys().copied()
    }

    pub fn encode_where(&self, include: impl Fn([i32; 3]) -> bool) -> Vec<u8> {
        let mut keys: Vec<[i32; 3]> = self.chunk_keys().filter(|&key| include(key)).collect();
        keys.sort();
        self.encode_chunks(&keys)
    }

    /// SmoothGrid for a sorted list of unique chunk keys. A missing chunk
    /// has no runs. Delta readers get its removal from the key list.
    pub(crate) fn encode_chunks(&self, keys: &[[i32; 3]]) -> Vec<u8> {
        #[inline]
        fn layer_norm_at(layer: &Layer, s: usize) -> (u8, u8, u16) {
            let (m, o, w) = match layer {
                Layer::Same(m, o, w) => (*m, *o, *w),
                Layer::Mixed(l) => (l.mat[s], l.occ[s], l.water.as_ref().map_or(0, |lw| lw[s])),
            };
            if m == 0 {
                (0, 255, 0)
            } else {
                let wb = if m == WATER || o == 255 { 0 } else { w };
                (m, o, wb)
            }
        }

        #[inline]
        fn count_matching_in_layer(
            layer: &Layer,
            s: usize,
            max_len: usize,
            mat: u8,
            occ: u8,
        ) -> usize {
            match layer {
                Layer::Same(m, o, w) => {
                    let (nm, no, nw) = if *m == 0 {
                        (0, 255, 0)
                    } else {
                        (*m, *o, if *m == WATER || *o == 255 { 0 } else { *w })
                    };
                    if nm == mat && no == occ && nw == 0 {
                        max_len
                    } else {
                        0
                    }
                }
                Layer::Mixed(l) => {
                    let end = s + max_len;
                    let rm = &l.mat[s..end];
                    if mat == 0 {
                        let mut k = 0;
                        while k < max_len && rm[k] == 0 {
                            k += 1;
                        }
                        k
                    } else if mat == WATER || occ == 255 || l.water.is_none() {
                        let ro = &l.occ[s..end];
                        let mut k = 0;
                        while k < max_len && rm[k] == mat && ro[k] == occ {
                            k += 1;
                        }
                        k
                    } else {
                        let ro = &l.occ[s..end];
                        let rw = &l.water.as_ref().unwrap()[s..end];
                        let mut k = 0;
                        while k < max_len && rm[k] == mat && ro[k] == occ && rw[k] == 0 {
                            k += 1;
                        }
                        k
                    }
                }
            }
        }

        let mut out = Vec::with_capacity(2 + keys.len().saturating_mul(320));
        out.push(1u8);
        out.push(CHUNK_SHIFT as u8);
        let mut prev = [0i32; 3];
        for &key in keys {
            let Some(c) = self.chunks.get(&key) else { continue };
            let d = [0, 1, 2].map(|a| key[a].wrapping_sub(prev[a]) as u32);
            prev = key;
            for k in 0..4 {
                for v in d {
                    out.push((v >> (24 - 8 * k)) as u8);
                }
            }
            let mut i = 0usize;
            while i < CV {
                let y = i / LAYER;
                let s = i % LAYER;
                if s == 0 {
                    if let Layer::Same(m, o, w) = c.layers[y] {
                        let (mat, occ) = (m, if m == 0 { 255 } else { o });
                        let wb = if mat != 0 && mat != WATER && occ != 255 { w } else { 0 };
                        let flag = mat | if occ != 255 { 0x40 } else { 0 } | 0x80;
                        if wb == 0 {
                            if occ != 255 {
                                let run = [flag, occ, 255u8];
                                for _ in 0..4 {
                                    out.extend_from_slice(&run);
                                }
                            } else {
                                let run = [flag, 255u8];
                                for _ in 0..4 {
                                    out.extend_from_slice(&run);
                                }
                            }
                        } else {
                            let cell = [flag, occ, 0u8, (wb - 1) as u8];
                            for _ in 0..LAYER {
                                out.extend_from_slice(&cell);
                            }
                        }
                        i += LAYER;
                        continue;
                    }
                }
                let (mat, occ, wb) = layer_norm_at(&c.layers[y], s);
                let mut flag = mat;
                if occ != 255 {
                    flag |= 0x40;
                }
                if wb != 0 {
                    out.push(flag | 0x80);
                    if occ != 255 {
                        out.push(occ);
                    }
                    out.extend_from_slice(&[0, (wb - 1) as u8]);
                    i += 1;
                    continue;
                }
                let max_total = 256.min(CV - i);
                let lim1 = max_total.min(LAYER - s);
                let mut n = 1 + count_matching_in_layer(&c.layers[y], s + 1, lim1 - 1, mat, occ);
                if n == lim1 && n < max_total {
                    n += count_matching_in_layer(&c.layers[y + 1], 0, max_total - n, mat, occ);
                }
                out.push(if n > 1 { flag | 0x80 } else { flag });
                if occ != 255 {
                    out.push(occ);
                }
                if n > 1 {
                    out.push((n - 1) as u8);
                }
                i += n;
            }
        }
        out
    }

    /// Empty Roblox `Terrain.PhysicsGrid` blob (version 2, 8³ chunks, zero entries).
    pub const EMPTY_PHYSICS_GRID: [u8; 14] = [2, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

    /// Encodes `Terrain.PhysicsGrid` (version 2, chunk size `1 << 3 = 8` voxels)
    /// matching Roblox Studio's serializer.
    ///
    /// Roblox server physics (RCCService, which simulates server-owned Humanoid
    /// NPCs) reads `Terrain.PhysicsGrid` to populate terrain collision chunks.
    /// If `PhysicsGrid` is missing or left at the empty 14-byte default while
    /// `SmoothGrid` has voxels, clients still stand on streamed `SmoothGrid`
    /// terrain while server-owned NPCs fall straight through it.
    ///
    /// Wire layout:
    /// * `[0x02, 0x03]` — version 2, chunk shift 3 (8³ voxels = 32³ studs).
    /// * Three lists of 8³ chunk coordinates, each prefixed by a big-endian
    ///   `u32` count and encoded as 12-byte interleaved big-endian deltas from
    ///   `[0, 0, 0]` in ascending lexicographic `[x, y, z]` order:
    ///   - list 0: mixed / surface chunks (10³ padded box `[8c-1 ..= 8c+8]` has
    ///     more than one kind among air, water, and solid),
    ///   - list 1: interior water chunks (entire 10³ box is Water),
    ///   - list 2: interior solid chunks (entire 10³ box is solid, non-Water).
    pub fn encode_physics_grid(&self) -> Vec<u8> {
        const BIT_AIR: u8 = 1;
        const BIT_WATER: u8 = 2;
        const BIT_SOLID: u8 = 4;

        if self.chunks.is_empty() {
            return Self::EMPTY_PHYSICS_GRID.to_vec();
        }

        #[inline]
        fn voxel_bit(mat: u8) -> u8 {
            if mat == 0 {
                BIT_AIR
            } else if mat == WATER {
                BIT_WATER
            } else {
                BIT_SOLID
            }
        }

        #[inline]
        fn axis_slots(l: usize) -> (usize, Option<usize>) {
            let s = (l >> 3) + 1; // 1..=4
            let extra = match l & 7 {
                0 => Some(s - 1),
                7 => Some(s + 1),
                _ => None,
            };
            (s, extra)
        }

        let mut masks: rustc_hash::FxHashMap<[i32; 3], u8> =
            rustc_hash::FxHashMap::with_capacity_and_hasher(
                self.chunks.len().saturating_mul(64),
                Default::default(),
            );

        for (&ck, chunk) in &self.chunks {
            let mut local = [0u8; 6 * 6 * 6];
            for ly in 0..CS {
                let (sy, sy2) = axis_slots(ly);
                match &chunk.layers[ly] {
                    Layer::Same(m, _, _) => {
                        let bit = voxel_bit(*m);
                        let mut apply_y = |dy: usize| {
                            for dx in 0..6 {
                                let base = (dx * 6 + dy) * 6;
                                for dz in 0..6 {
                                    local[base + dz] |= bit;
                                }
                            }
                        };
                        apply_y(sy);
                        if let Some(dy2) = sy2 {
                            apply_y(dy2);
                        }
                    }
                    Layer::Mixed(l) => {
                        // Accumulate this 32×32 layer into a 6×6 (dx, dz) mask,
                        // then OR into the 1 or 2 touched `dy` slices.
                        let mut plane = [0u8; 6 * 6];
                        for lz in 0..CS {
                            let (sz, sz2) = axis_slots(lz);
                            let row = lz * CS;
                            for lx in 0..CS {
                                let bit = voxel_bit(l.mat[row + lx]);
                                let (sx, sx2) = axis_slots(lx);
                                plane[sx * 6 + sz] |= bit;
                                if let Some(dz2) = sz2 {
                                    plane[sx * 6 + dz2] |= bit;
                                }
                                if let Some(dx2) = sx2 {
                                    plane[dx2 * 6 + sz] |= bit;
                                    if let Some(dz2) = sz2 {
                                        plane[dx2 * 6 + dz2] |= bit;
                                    }
                                }
                            }
                        }
                        let mut apply_y = |dy: usize| {
                            for dx in 0..6 {
                                let p_base = dx * 6;
                                let l_base = (dx * 6 + dy) * 6;
                                for dz in 0..6 {
                                    local[l_base + dz] |= plane[p_base + dz];
                                }
                            }
                        };
                        apply_y(sy);
                        if let Some(dy2) = sy2 {
                            apply_y(dy2);
                        }
                    }
                }
            }

            let bx = ck[0] * 4 - 1;
            let by = ck[1] * 4 - 1;
            let bz = ck[2] * 4 - 1;
            for dx in 0..6 {
                for dy in 0..6 {
                    let base = (dx * 6 + dy) * 6;
                    for dz in 0..6 {
                        let m = local[base + dz];
                        if m != 0 {
                            *masks.entry([bx + dx as i32, by + dy as i32, bz + dz as i32]).or_insert(0) |= m;
                        }
                    }
                }
            }
        }

        let mut lists: [Vec<[i32; 3]>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        for (p, mut mask) in masks {
            if mask == BIT_AIR {
                continue;
            }
            // If any corner of the 10³ padded box `[8p - 1 ..= 8p + 8]` falls
            // in an absent 32³ chunk, those voxels are Air.
            if (mask & BIT_AIR) == 0 {
                let x0 = (p[0] * 8 - 1) >> CHUNK_SHIFT;
                let x1 = (p[0] * 8 + 8) >> CHUNK_SHIFT;
                let y0 = (p[1] * 8 - 1) >> CHUNK_SHIFT;
                let y1 = (p[1] * 8 + 8) >> CHUNK_SHIFT;
                let z0 = (p[2] * 8 - 1) >> CHUNK_SHIFT;
                let z1 = (p[2] * 8 + 8) >> CHUNK_SHIFT;
                'missing: for cx in x0..=x1 {
                    for cy in y0..=y1 {
                        for cz in z0..=z1 {
                            if !self.chunks.contains_key(&[cx, cy, cz]) {
                                mask |= BIT_AIR;
                                break 'missing;
                            }
                        }
                    }
                }
            }
            if mask == BIT_SOLID {
                lists[2].push(p);
            } else if mask == BIT_WATER {
                lists[1].push(p);
            } else {
                lists[0].push(p);
            }
        }

        let total: usize = lists.iter().map(Vec::len).sum();
        let mut out = Vec::with_capacity(14 + total * 12);
        out.push(2u8);
        out.push(3u8);
        for list in &mut lists {
            list.sort_unstable();
            out.extend_from_slice(&(list.len() as u32).to_be_bytes());
            let mut prev = [0i32; 3];
            for &c in list.iter() {
                let d = [0, 1, 2].map(|a| c[a].wrapping_sub(prev[a]) as u32);
                prev = c;
                for k in 0..4 {
                    for v in d {
                        out.push((v >> (24 - 8 * k)) as u8);
                    }
                }
            }
        }
        out
    }

    /// Terrain:Fill*: every voxel near `lo..hi` (world studs) takes the
    /// share of it inside the shape, from `inside` (signed distance in studs
    /// from the voxel's centre to the shape's surface, negative inside) as
    /// 0.5 − d / VOXEL. A material takes the voxel where it reaches it
    /// (occupancy the larger of the two); Air carves it (1 − share at most).
    pub fn fill(&mut self, lo: [f32; 3], hi: [f32; 3], mat: u8, inside: impl Fn([f32; 3]) -> f32) {
        let a = [0, 1, 2].map(|k| ((lo[k] / VOXEL).floor() as i32) - 1);
        let b = [0, 1, 2].map(|k| ((hi[k] / VOXEL).ceil() as i32) + 1);
        if a[0] > b[0] || a[1] > b[1] || a[2] > b[2] {
            return;
        }
        let c0 = a.map(|v| v >> CHUNK_SHIFT);
        let c1 = b.map(|v| v >> CHUNK_SHIFT);
        let cs = CS as i32;
        for cy in c0[1]..=c1[1] {
            let by = cy * cs;
            let ly0 = (a[1] - by).max(0) as usize;
            let ly1 = (b[1] - by).min(cs - 1) as usize;
            for cz in c0[2]..=c1[2] {
                let bz = cz * cs;
                let lz0 = (a[2] - bz).max(0) as usize;
                let lz1 = (b[2] - bz).min(cs - 1) as usize;
                for cx in c0[0]..=c1[0] {
                    let key = [cx, cy, cz];
                    let bx = cx * cs;
                    let lx0 = (a[0] - bx).max(0) as usize;
                    let lx1 = (b[0] - bx).min(cs - 1) as usize;
                    if let Some(ch) = self.chunks.get_mut(&key) {
                        let mut touched = false;
                        for ly in ly0..=ly1 {
                            let y = by + ly as i32;
                            for lz in lz0..=lz1 {
                                let z = bz + lz as i32;
                                for lx in lx0..=lx1 {
                                    let x = bx + lx as i32;
                                    let share = (0.5 - inside(voxel_center([x, y, z])) / VOXEL).clamp(0.0, 1.0);
                                    let Some(new_byte) = occupancy_to_byte(share) else {
                                        continue;
                                    };
                                    let li = lidx(lx, ly, lz);
                                    let (old, old_byte, old_water) = match ch.at(li) {
                                        (0, ..) => (0, 0, 0),
                                        raw => raw,
                                    };
                                    if mat == 0 {
                                        if old == 0 {
                                            continue;
                                        }
                                        let occ = occupancy_from_byte(old_byte);
                                        let left = 1.0 - share;
                                        if left >= occ {
                                            continue;
                                        }
                                        match occupancy_to_byte(left) {
                                            Some(nb) => ch.write(li, 1, old, nb, 0),
                                            None => {
                                                ch.write(li, 1, 0, 0, 0);
                                                self.count -= 1;
                                            }
                                        }
                                        touched = true;
                                    } else if old == 0 {
                                        ch.write(li, 1, mat, new_byte, 0);
                                        self.count += 1;
                                        touched = true;
                                    } else if new_byte > old_byte {
                                        ch.write(li, 1, mat, new_byte, 0);
                                        touched = true;
                                    } else if old != mat {
                                        let w = if mat == WATER || old_byte == 255 { 0 } else { old_water };
                                        ch.write(li, 1, mat, old_byte, w);
                                        touched = true;
                                    }
                                }
                            }
                        }
                        if touched && ch.recompute_meta() == 0 {
                            self.chunks.remove(&key);
                        }
                    } else if mat != 0 {
                        let mut new_ch: Option<Chunk> = None;
                        for ly in ly0..=ly1 {
                            let y = by + ly as i32;
                            for lz in lz0..=lz1 {
                                let z = bz + lz as i32;
                                for lx in lx0..=lx1 {
                                    let x = bx + lx as i32;
                                    let share = (0.5 - inside(voxel_center([x, y, z])) / VOXEL).clamp(0.0, 1.0);
                                    let Some(new_byte) = occupancy_to_byte(share) else {
                                        continue;
                                    };
                                    let ch = new_ch.get_or_insert_with(Chunk::new);
                                    ch.write(lidx(lx, ly, lz), 1, mat, new_byte, 0);
                                    self.count += 1;
                                }
                            }
                        }
                        if let Some(mut ch) = new_ch {
                            if ch.recompute_meta() > 0 {
                                self.chunks.insert(key, ch);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Explosion crater carve (Material::Air, preserving Water): smooth sphere
    /// SDF carve to Air that skips `WATER` voxels. Returns `true` if any voxel changed.
    pub fn carve_ball_preserve_water(&mut self, center: [f32; 3], radius: f32) -> bool {
        if radius <= 0.0 {
            return false;
        }
        let lo = [center[0] - radius, center[1] - radius, center[2] - radius];
        let hi = [center[0] + radius, center[1] + radius, center[2] + radius];
        let a = [0, 1, 2].map(|k| ((lo[k] / VOXEL).floor() as i32) - 1);
        let b = [0, 1, 2].map(|k| ((hi[k] / VOXEL).ceil() as i32) + 1);
        let c0 = a.map(|v| v >> CHUNK_SHIFT);
        let c1 = b.map(|v| v >> CHUNK_SHIFT);
        let cs = CS as i32;
        let mut changed = false;
        for cy in c0[1]..=c1[1] {
            let by = cy * cs;
            let ly0 = (a[1] - by).max(0) as usize;
            let ly1 = (b[1] - by).min(cs - 1) as usize;
            for cz in c0[2]..=c1[2] {
                let bz = cz * cs;
                let lz0 = (a[2] - bz).max(0) as usize;
                let lz1 = (b[2] - bz).min(cs - 1) as usize;
                for cx in c0[0]..=c1[0] {
                    let key = [cx, cy, cz];
                    let Some(ch) = self.chunks.get_mut(&key) else {
                        continue;
                    };
                    if !ch.has_solid() {
                        continue;
                    }
                    let bx = cx * cs;
                    let lx0 = (a[0] - bx).max(0) as usize;
                    let lx1 = (b[0] - bx).min(cs - 1) as usize;
                    let mut chunk_changed = false;
                    for ly in ly0..=ly1 {
                        let y = by + ly as i32;
                        for lz in lz0..=lz1 {
                            let z = bz + lz as i32;
                            for lx in lx0..=lx1 {
                                let x = bx + lx as i32;
                                let c = voxel_center([x, y, z]);
                                let d = ((c[0] - center[0]).powi(2)
                                    + (c[1] - center[1]).powi(2)
                                    + (c[2] - center[2]).powi(2))
                                .sqrt()
                                    - radius;
                                let share = (0.5 - d / VOXEL).clamp(0.0, 1.0);
                                if occupancy_to_byte(share).is_none() {
                                    continue;
                                }
                                let li = lidx(lx, ly, lz);
                                let (old, old_byte, _) = ch.at(li);
                                if old == 0 || old == WATER {
                                    continue;
                                }
                                let occ = occupancy_from_byte(old_byte);
                                let left = 1.0 - share;
                                if left >= occ {
                                    continue;
                                }
                                match occupancy_to_byte(left) {
                                    Some(nb) => ch.write(li, 1, old, nb, 0),
                                    None => {
                                        ch.write(li, 1, 0, 0, 0);
                                        self.count -= 1;
                                    }
                                }
                                chunk_changed = true;
                            }
                        }
                    }
                    if chunk_changed {
                        changed = true;
                        if ch.recompute_meta() == 0 {
                            self.chunks.remove(&key);
                        }
                    }
                }
            }
        }
        changed
    }

    /// Terrain:FillRegion: fills every cell in the half-open voxel box `a..b`
    /// with full occupancy (or clears to Air when `mat == 0`).
    pub fn fill_box(&mut self, a: [i32; 3], b: [i32; 3], mat: u8) {
        if a[0] >= b[0] || a[1] >= b[1] || a[2] >= b[2] {
            return;
        }
        let cell = if mat == 0 { (0, 0, 0) } else { (mat, 255, 0) };
        self.write_raw_boxes([(a, b, cell)]);
    }

    /// Terrain:ReplaceMaterial: `from` becomes `to` inside the half-open voxel
    /// box `a..b`, preserving each replaced cell's exact raw occupancy byte.
    pub fn replace(&mut self, a: [i32; 3], b: [i32; 3], from: u8, to: u8) {
        if from == to || a[0] >= b[0] || a[1] >= b[1] || a[2] >= b[2] {
            return;
        }
        let c0 = a.map(|v| v >> CHUNK_SHIFT);
        let c1 = b.map(|v| (v - 1) >> CHUNK_SHIFT);
        let cs = CS as i32;
        for cy in c0[1]..=c1[1] {
            let by = cy * cs;
            let ly0 = (a[1] - by).max(0) as usize;
            let ly1 = (b[1] - by).min(cs) as usize;
            for cz in c0[2]..=c1[2] {
                let bz = cz * cs;
                let lz0 = (a[2] - bz).max(0) as usize;
                let lz1 = (b[2] - bz).min(cs) as usize;
                for cx in c0[0]..=c1[0] {
                    let key = [cx, cy, cz];
                    let bx = cx * cs;
                    let lx0 = (a[0] - bx).max(0) as usize;
                    let lx1 = (b[0] - bx).min(cs) as usize;
                    let full_xz = lx0 == 0 && lx1 == CS && lz0 == 0 && lz1 == CS;
                    if from != 0 {
                        let Some(ch) = self.chunks.get_mut(&key) else {
                            continue;
                        };
                        if (from as u32) < 32 && (ch.mat_mask & (1u32 << from)) == 0 {
                            continue;
                        }
                        let mut touched = false;
                        for ly in ly0..ly1 {
                            match &ch.layers[ly] {
                                Layer::Same(m, _, _) if *m != from => continue,
                                Layer::Same(_, occ_b, water) if full_xz => {
                                    let (occ_b, water) = (*occ_b, *water);
                                    if to == 0 {
                                        ch.layers[ly] = Layer::Same(0, 0, 0);
                                        self.count -= LAYER;
                                    } else {
                                        let w = if to == WATER || occ_b == 255 { 0 } else { water };
                                        ch.layers[ly] = Layer::Same(to, occ_b, w);
                                    }
                                    touched = true;
                                    continue;
                                }
                                _ => {}
                            }
                            for lz in lz0..lz1 {
                                for lx in lx0..lx1 {
                                    let li = lidx(lx, ly, lz);
                                    let (m, occ_b, water) = ch.at(li);
                                    if m == from {
                                        if to == 0 {
                                            ch.write(li, 1, 0, 0, 0);
                                            self.count -= 1;
                                        } else {
                                            let w = if to == WATER || occ_b == 255 { 0 } else { water };
                                            ch.write(li, 1, to, occ_b, w);
                                        }
                                        touched = true;
                                    }
                                }
                            }
                        }
                        if touched && ch.recompute_meta() == 0 {
                            self.chunks.remove(&key);
                        }
                    } else {
                        // from == 0, to != 0: replace Air with full `to`.
                        let ch = self.chunks.entry(key).or_insert_with(Chunk::new);
                        let mut touched = false;
                        for ly in ly0..ly1 {
                            match &ch.layers[ly] {
                                Layer::Same(m, _, _) if *m != 0 => continue,
                                Layer::Same(0, _, _) if full_xz => {
                                    ch.layers[ly] = Layer::Same(to, 255, 0);
                                    self.count += LAYER;
                                    touched = true;
                                    continue;
                                }
                                _ => {}
                            }
                            for lz in lz0..lz1 {
                                for lx in lx0..lx1 {
                                    let li = lidx(lx, ly, lz);
                                    if ch.mat(li) == 0 {
                                        ch.write(li, 1, to, 255, 0);
                                        self.count += 1;
                                        touched = true;
                                    }
                                }
                            }
                        }
                        if touched {
                            ch.recompute_meta();
                        } else if ch.mat_mask == 0 && !ch.water_bytes {
                            self.chunks.remove(&key);
                        }
                    }
                }
            }
        }
    }

    /// Terrain:Clear.
    pub fn clear(&mut self) {
        self.chunks.clear();
        self.count = 0;
    }

    /// Terrain:WorldToCell: converts a world position in studs to its 4-stud
    /// voxel cell coordinate using floor division.
    #[inline]
    pub fn world_to_cell(p: [f32; 3]) -> [i32; 3] {
        p.map(|x| (x / VOXEL).floor() as i32)
    }

    /// Terrain:CellCenterToWorld: world-space center of cell `c` in studs.
    #[inline]
    pub fn cell_center_to_world(c: [i32; 3]) -> [f32; 3] {
        voxel_center(c)
    }

    /// Terrain:CellCornerToWorld: world-space minimum corner of cell `c` in studs.
    #[inline]
    pub fn cell_corner_to_world(c: [i32; 3]) -> [f32; 3] {
        c.map(|x| x as f32 * VOXEL)
    }

    /// Terrain:WorldToCellPreferSolid: converts a world position to cell
    /// coordinates, preferring an occupied neighbor when the point lies on or
    /// very close to a cell boundary.
    pub fn world_to_cell_prefer_solid(&self, p: [f32; 3]) -> [i32; 3] {
        self.world_to_cell_prefer(p, true)
    }

    /// Terrain:WorldToCellPreferEmpty: converts a world position to cell
    /// coordinates, preferring an empty (Air) neighbor when the point lies on
    /// or very close to a cell boundary.
    pub fn world_to_cell_prefer_empty(&self, p: [f32; 3]) -> [i32; 3] {
        self.world_to_cell_prefer(p, false)
    }

    fn world_to_cell_prefer(&self, p: [f32; 3], prefer_solid: bool) -> [i32; 3] {
        // Tolerance in voxel units (~0.04 studs) to handle exact boundaries and
        // floating-point surface hit coordinates without jumping from interior points.
        const BOUNDARY_EPS: f32 = 1e-2;
        let c0 = Self::world_to_cell(p);
        let matches = |c: [i32; 3]| (self.get(c[0], c[1], c[2]).0 != 0) == prefer_solid;
        if matches(c0) {
            return c0;
        }
        let mut offsets = [[0i32; 2]; 3];
        let mut counts = [1usize; 3];
        for k in 0..3 {
            let u = p[k] / VOXEL;
            let frac = u - u.floor();
            if frac <= BOUNDARY_EPS {
                offsets[k][1] = -1;
                counts[k] = 2;
            } else if frac >= 1.0 - BOUNDARY_EPS {
                offsets[k][1] = 1;
                counts[k] = 2;
            }
        }
        if counts == [1, 1, 1] {
            return c0;
        }
        let mut best: Option<([i32; 3], f32, u8)> = None;
        for &dx in &offsets[0][..counts[0]] {
            for &dy in &offsets[1][..counts[1]] {
                for &dz in &offsets[2][..counts[2]] {
                    if dx == 0 && dy == 0 && dz == 0 {
                        continue;
                    }
                    let cand = [c0[0] + dx, c0[1] + dy, c0[2] + dz];
                    if !matches(cand) {
                        continue;
                    }
                    let center = voxel_center(cand);
                    let d2 = (center[0] - p[0]).powi(2)
                        + (center[1] - p[1]).powi(2)
                        + (center[2] - p[2]).powi(2);
                    let steps = u8::from(dx != 0) + u8::from(dy != 0) + u8::from(dz != 0);
                    let better = match best {
                        None => true,
                        Some((_, bd2, bsteps)) => {
                            d2 + 1e-5 < bd2 || ((d2 - bd2).abs() <= 1e-5 && steps < bsteps)
                        }
                    };
                    if better {
                        best = Some((cand, d2, steps));
                    }
                }
            }
        }
        best.map_or(c0, |(c, _, _)| c)
    }

    fn write_one(&mut self, v: [i32; 3], mat: u8, occupancy: f32) {
        let (mat, occ) = match occupancy_to_byte(occupancy) {
            Some(b) if mat != 0 => (mat, b),
            _ => (0, 0),
        };
        self.chunk_mut(chunk_key(v)).write(local_index(v), 1, mat, occ, 0);
    }
}

// ------------------------------------------------- raw cells (round 25)

impl Voxels {
    /// A voxel's stored bytes: material, occupancy byte (255 = full) and
    /// shoreline water (byte + 1, 0 = none); Air is (0, 0, 0). Region copies
    /// (terrain_region.rs) move these as they are, so copy and paste don't
    /// round occupancies through `occupancy_to_byte`.
    pub fn get_raw(&self, v: [i32; 3]) -> (u8, u8, u16) {
        match self.chunks.get(&chunk_key(v)) {
            None => (0, 0, 0),
            Some(c) => {
                let i = local_index(v);
                match c.at(i) {
                    (0, ..) => (0, 0, 0),
                    raw => raw,
                }
            }
        }
    }

    /// Writes stored bytes as `get_raw` reads them (material 0 is Air),
    /// updating metadata and count only on touched chunks.
    pub fn set_raw_many(&mut self, cells: impl IntoIterator<Item = ([i32; 3], (u8, u8, u16))>) {
        let _ = self.write_raw_cells(cells);
    }

    /// Writes stored bytes as `set_raw_many` does, counting as it goes and
    /// recounting only the chunks it changed (a big grid's full recount was
    /// most of a small write's cost). The chunks whose voxels changed, sorted.
    pub fn write_raw_cells(&mut self, cells: impl IntoIterator<Item = ([i32; 3], (u8, u8, u16))>) -> Vec<[i32; 3]> {
        let mut touched: rustc_hash::FxHashSet<[i32; 3]> = Default::default();
        for (v, (mat, occ, water)) in cells {
            let new = if mat == 0 { (0, 0, 0) } else { (mat, occ, water) };
            let key = chunk_key(v);
            let li = local_index(v);
            if new.0 == 0 {
                if let Some(ch) = self.chunks.get_mut(&key) {
                    let old = match ch.at(li) {
                        (0, ..) => (0, 0, 0),
                        raw => raw,
                    };
                    if old != new {
                        ch.write(li, 1, 0, 0, 0);
                        self.count -= 1;
                        touched.insert(key);
                    }
                }
            } else {
                let ch = self.chunks.entry(key).or_insert_with(Chunk::new);
                let old = match ch.at(li) {
                    (0, ..) => (0, 0, 0),
                    raw => raw,
                };
                if old != new {
                    ch.write(li, 1, new.0, new.1, new.2);
                    if old.0 == 0 {
                        self.count += 1;
                    }
                    touched.insert(key);
                }
            }
        }
        let mut keys: Vec<[i32; 3]> = touched.into_iter().collect();
        keys.sort_unstable();
        for k in &keys {
            if self.chunks.get_mut(k).is_some_and(|c| c.recompute_meta() == 0) {
                self.chunks.remove(k);
            }
        }
        keys
    }

    /// Writes half-open axis-aligned boxes `(lo, hi, (mat, occ, water))`
    /// (`lo[a]..hi[a]`) by chunk slice/layer rather than voxel by voxel,
    /// maintaining `self.count` and returning the sorted keys of chunks whose
    /// stored voxels changed.
    pub fn write_raw_boxes(
        &mut self,
        boxes: impl IntoIterator<Item = ([i32; 3], [i32; 3], (u8, u8, u16))>,
    ) -> Vec<[i32; 3]> {
        let mut touched: rustc_hash::FxHashMap<[i32; 3], (usize, bool)> = Default::default();
        let cs = CS as i32;
        for (lo, hi, (mat, occ, water)) in boxes {
            if lo[0] >= hi[0] || lo[1] >= hi[1] || lo[2] >= hi[2] {
                continue;
            }
            let (mat, occ, water) = if mat == 0 { (0, 0, 0) } else { (mat, occ, water) };
            let c0 = lo.map(|v| v >> CHUNK_SHIFT);
            let c1 = hi.map(|v| (v - 1) >> CHUNK_SHIFT);
            for cx in c0[0]..=c1[0] {
                let bx = cx * cs;
                let lx0 = (lo[0] - bx).max(0) as usize;
                let lx1 = (hi[0] - bx).min(cs) as usize;
                for cy in c0[1]..=c1[1] {
                    let by = cy * cs;
                    let ly0 = (lo[1] - by).max(0) as usize;
                    let ly1 = (hi[1] - by).min(cs) as usize;
                    for cz in c0[2]..=c1[2] {
                        let bz = cz * cs;
                        let lz0 = (lo[2] - bz).max(0) as usize;
                        let lz1 = (hi[2] - bz).min(cs) as usize;
                        let key = [cx, cy, cz];
                        if mat == 0 && !self.chunks.contains_key(&key) {
                            continue;
                        }
                        let chunk = self.chunks.entry(key).or_insert_with(Chunk::new);
                        let state = touched.entry(key).or_insert_with(|| (chunk.voxel_count(), false));
                        if lx0 == 0 && lx1 == CS && lz0 == 0 && lz1 == CS {
                            state.1 |= chunk.write_tracked(
                                ly0 * LAYER,
                                (ly1 - ly0) * LAYER,
                                mat,
                                occ,
                                water,
                            );
                        } else if lx0 == 0 && lx1 == CS {
                            for y in ly0..ly1 {
                                state.1 |= chunk.write_tracked(
                                    lidx(0, y, lz0),
                                    (lz1 - lz0) * CS,
                                    mat,
                                    occ,
                                    water,
                                );
                            }
                        } else {
                            for y in ly0..ly1 {
                                for z in lz0..lz1 {
                                    state.1 |= chunk.write_tracked(
                                        lidx(lx0, y, z),
                                        lx1 - lx0,
                                        mat,
                                        occ,
                                        water,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut keys = Vec::new();
        for (key, (old_count, did_change)) in touched {
            if !did_change {
                continue;
            }
            if let Some(chunk) = self.chunks.get_mut(&key) {
                let new_count = chunk.recompute_meta();
                self.count = self.count + new_count - old_count;
                if new_count == 0 {
                    self.chunks.remove(&key);
                }
            }
            keys.push(key);
        }
        keys.sort_unstable();
        keys
    }
}

// ---------------------------------------------------------------- meshing

pub struct MaterialMesh {
    pub material: u8,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    /// Per vertex: its cell's random byte (Studio's detiling offset; the
    /// water shader blends three offset samples by it, as SmoothWater does).
    pub rand: Vec<u8>,
    pub indices: Vec<u32>,
}

/// Padded sample grid per chunk: local voxels -1..=33.
const P: usize = CS + 3;
const PP: usize = P * P;
/// Cells per axis: cell min-corners at local -1..=31.
const NC: usize = CS + 1;
const STRIDE: [usize; 3] = [1, P, PP];
const NO_VERT: u32 = u32::MAX;
const NO_MAT: u8 = u8::MAX;

const CUBE_EDGES: [(usize, usize); 12] = [
    (0, 1),
    (2, 3),
    (4, 5),
    (6, 7),
    (0, 2),
    (1, 3),
    (4, 6),
    (5, 7),
    (0, 4),
    (1, 5),
    (2, 6),
    (3, 7),
];

#[inline]
fn pidx(x: usize, y: usize, z: usize) -> usize {
    x + P * y + PP * z
}

#[inline]
fn cidx(c: [usize; 3]) -> usize {
    c[0] + NC * (c[1] + NC * c[2])
}

/// Sample fields for one chunk plus a one/two voxel apron.
struct Grid {
    solid: Vec<f32>,
    water: Vec<f32>,
    water_kind: Vec<u8>,
    mat: Vec<u8>,
    occ: [f32; 256],
    /// Per padded Y-slice count of solid voxels (`solid >= ISO`), used to compute
    /// `any_s`/`all_s` inline and skip empty or all-solid-interior Y-slices.
    y_solid_count: [u16; P],
    /// Per padded Y-slice flags for water edge skipping.
    y_water_has_kind0: [bool; P],
    y_water_has_kind1: [bool; P],
    /// Reused scratch grids for native water preprocessing (lazily allocated
    /// only when a caller actually needs water near a wet chunk).
    water_raw: Vec<(u8, f32, bool)>,
    water_cont: Vec<(u8, f32, bool)>,
}

#[derive(Default)]
struct Builder {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    rand: Vec<u8>,
    indices: Vec<u32>,
}

struct LocalVert {
    pos: [f32; 3],
    nrm: [f32; 3],
    cell_mat: u8,
    mat: u8,
    idx: u32,
}

struct State {
    /// Per field (0 solid, 1 water): cell -> local vertex id.
    cell: [Vec<u32>; 2],
    local: Vec<LocalVert>,
    /// (local vertex, material) for vertices shared by several materials.
    overflow: HashMap<(u32, u8), u32>,
    /// Vertices of chunk-border cells, welded across chunks.
    seam: HashMap<(u8, u8, [i32; 3]), u32>,
    builders: Vec<Builder>,
}

fn copy_range(d: i32) -> (usize, usize, usize) {
    // (source start, padded destination start, length)
    match d {
        -1 => (CS - 1, 0, 1),
        0 => (0, 1, CS),
        _ => (0, CS + 1, 2),
    }
}

fn copy_range_q(d: i32) -> (usize, usize, usize) {
    // (source start, Q-padded destination start, length) for c - 3 in -3..=35.
    match d {
        -1 => (CS - 3, 0, 3),
        0 => (0, 3, CS),
        _ => (0, CS + 3, 4),
    }
}

impl Grid {
    fn new() -> Self {
        let mut occ = [0.0; 256];
        for (b, o) in occ.iter_mut().enumerate() {
            *o = occupancy_from_byte(b as u8);
        }
        Grid {
            solid: vec![0.0; P * P * P],
            water: vec![0.0; P * P * P],
            water_kind: vec![0; P * P * P],
            mat: vec![0; P * P * P],
            occ,
            y_solid_count: [0; P],
            y_water_has_kind0: [true; P],
            y_water_has_kind1: [false; P],
            water_raw: Vec::new(),
            water_cont: Vec::new(),
        }
    }

    /// Populates `solid`, `mat`, and `y_solid_count` for chunk `key` using
    /// Y-outer traversal per neighbor chunk. Returns `(any_solid, all_solid)`.
    fn fill_solid_only(&mut self, v: &Voxels, key: [i32; 3]) -> (bool, bool) {
        self.solid.fill(0.0);
        self.mat.fill(0);
        self.y_solid_count = [0; P];
        for dz in -1..=1 {
            let rz = copy_range(dz);
            for dy in -1..=1 {
                let ry = copy_range(dy);
                for dx in -1..=1 {
                    let Some(ch) = v.chunks.get(&[key[0] + dx, key[1] + dy, key[2] + dz]) else {
                        continue;
                    };
                    let rx = copy_range(dx);
                    for y in 0..ry.2 {
                        let dst_y = ry.1 + y;
                        match &ch.layers[ry.0 + y] {
                            Layer::Same(0, _, _) => continue,
                            Layer::Same(m, o, _) => {
                                let m = *m;
                                if m == WATER {
                                    for z in 0..rz.2 {
                                        let d = pidx(rx.1, dst_y, rz.1 + z);
                                        self.mat[d..d + rx.2].fill(WATER);
                                    }
                                } else {
                                    let s = 0.5 + 0.5 * self.occ[*o as usize];
                                    for z in 0..rz.2 {
                                        let d = pidx(rx.1, dst_y, rz.1 + z);
                                        self.mat[d..d + rx.2].fill(m);
                                        self.solid[d..d + rx.2].fill(s);
                                    }
                                    self.y_solid_count[dst_y] += (rx.2 * rz.2) as u16;
                                }
                            }
                            Layer::Mixed(l) => {
                                let mut layer_solid = 0u16;
                                for z in 0..rz.2 {
                                    let src = (rz.0 + z) * CS + rx.0;
                                    let d = pidx(rx.1, dst_y, rz.1 + z);
                                    let rm = &l.mat[src..src + rx.2];
                                    let ro = &l.occ[src..src + rx.2];
                                    let dm = &mut self.mat[d..d + rx.2];
                                    let ds = &mut self.solid[d..d + rx.2];
                                    for x in 0..rx.2 {
                                        let m = rm[x];
                                        if m != 0 {
                                            dm[x] = m;
                                            if m != WATER {
                                                ds[x] = 0.5 + 0.5 * self.occ[ro[x] as usize];
                                                layer_solid += 1;
                                            }
                                        }
                                    }
                                }
                                self.y_solid_count[dst_y] += layer_solid;
                            }
                        }
                    }
                }
            }
        }
        let total_solid: usize = self.y_solid_count.iter().map(|&c| c as usize).sum();
        (total_solid > 0, total_solid == P * P * P)
    }

    /// Runs the native 3-class water CA (Q = 39 apron) directly from the 27
    /// neighbor chunks into `self.water` and `self.water_kind`. Assumes the
    /// caller already verified `v.has_water_near(key)`. Returns `any_water`.
    fn fill_water_pass(&mut self, v: &Voxels, key: [i32; 3]) -> bool {
        const Q: usize = P + 4;
        const QQ: usize = Q * Q;
        const Q3: usize = Q * Q * Q;
        #[inline]
        fn qi(x: usize, y: usize, z: usize) -> usize {
            x + Q * (y + Q * z)
        }
        if self.water_raw.len() != Q3 {
            self.water_raw.resize(Q3, (0u8, 0.0f32, false));
            self.water_cont.resize(Q3, (0u8, 0.0f32, false));
        } else {
            self.water_raw.fill((0u8, 0.0f32, false));
        }
        let mut y_has_liquid = [false; Q];
        let mut y_has_bank_cand = [false; Q];
        let mut y_has_nonzero = [false; Q];

        for dz in -1..=1 {
            let rz = copy_range_q(dz);
            for dy in -1..=1 {
                let ry = copy_range_q(dy);
                for dx in -1..=1 {
                    let Some(ch) = v.chunks.get(&[key[0] + dx, key[1] + dy, key[2] + dz]) else {
                        continue;
                    };
                    let rx = copy_range_q(dx);
                    for y in 0..ry.2 {
                        let dst_y = ry.1 + y;
                        match &ch.layers[ry.0 + y] {
                            Layer::Same(0, _, 0) => continue,
                            Layer::Same(0, _, w) => {
                                let cell = (1u8, *w as f32 / 256.0, false);
                                for z in 0..rz.2 {
                                    let d = qi(rx.1, dst_y, rz.1 + z);
                                    self.water_raw[d..d + rx.2].fill(cell);
                                }
                                y_has_liquid[dst_y] = true;
                                y_has_nonzero[dst_y] = true;
                            }
                            Layer::Same(WATER, o, _) => {
                                let occ = self.occ[*o as usize];
                                let cell = (1u8, occ, false);
                                for z in 0..rz.2 {
                                    let d = qi(rx.1, dst_y, rz.1 + z);
                                    self.water_raw[d..d + rx.2].fill(cell);
                                }
                                y_has_liquid[dst_y] = true;
                                y_has_nonzero[dst_y] = true;
                            }
                            Layer::Same(_, o, w) => {
                                let occ = self.occ[*o as usize];
                                let cell = if *w != 0 {
                                    let bank = occ > 1.0 / 256.0;
                                    y_has_liquid[dst_y] = true;
                                    if bank {
                                        y_has_bank_cand[dst_y] = true;
                                    }
                                    (1u8, *w as f32 / 256.0, bank)
                                } else {
                                    y_has_bank_cand[dst_y] = true;
                                    (2u8, occ, true)
                                };
                                for z in 0..rz.2 {
                                    let d = qi(rx.1, dst_y, rz.1 + z);
                                    self.water_raw[d..d + rx.2].fill(cell);
                                }
                                y_has_nonzero[dst_y] = true;
                            }
                            Layer::Mixed(l) => {
                                let mut has_liq = false;
                                let mut has_bank = false;
                                let mut has_nz = false;
                                let w_opt = l.water.as_deref();
                                for z in 0..rz.2 {
                                    let src = (rz.0 + z) * CS + rx.0;
                                    let d = qi(rx.1, dst_y, rz.1 + z);
                                    let rm = &l.mat[src..src + rx.2];
                                    let ro = &l.occ[src..src + rx.2];
                                    let rw = w_opt.map(|w| &w[src..src + rx.2]);
                                    let dst = &mut self.water_raw[d..d + rx.2];
                                    for x in 0..rx.2 {
                                        let m = rm[x];
                                        if m == 0 {
                                            if let Some(w) = rw {
                                                let wb = w[x];
                                                if wb != 0 {
                                                    dst[x] = (1, wb as f32 / 256.0, false);
                                                    has_liq = true;
                                                    has_nz = true;
                                                }
                                            }
                                            continue;
                                        }
                                        let o = self.occ[ro[x] as usize];
                                        if m == WATER {
                                            if o > 0.0 {
                                                dst[x] = (1, o, false);
                                                has_liq = true;
                                                has_nz = true;
                                            }
                                        } else {
                                            let liquid = match rw {
                                                Some(w) if w[x] != 0 => w[x] as f32 / 256.0,
                                                _ => 0.0,
                                            };
                                            if liquid > 0.0 {
                                                let bank = o > 1.0 / 256.0;
                                                dst[x] = (1, liquid, bank);
                                                has_liq = true;
                                                has_bank |= bank;
                                                has_nz = true;
                                            } else {
                                                dst[x] = (2, o, true);
                                                has_bank = true;
                                                has_nz = true;
                                            }
                                        }
                                    }
                                }
                                y_has_liquid[dst_y] |= has_liq;
                                y_has_bank_cand[dst_y] |= has_bank;
                                y_has_nonzero[dst_y] |= has_nz;
                            }
                        }
                    }
                }
            }
        }

        let raw = &self.water_raw;
        let continued = &mut self.water_cont;
        continued.copy_from_slice(raw);

        // Pass 1: horizontal liquid continuation + vertical downward continuation into banks.
        // Skip Y-layers that have no bank candidates or no liquid in y or y+1.
        for y in 1..Q - 1 {
            if !y_has_bank_cand[y] || (!y_has_liquid[y] && !y_has_liquid[y + 1]) {
                continue;
            }
            let liq_above = y_has_liquid[y + 1];
            let liq_same = y_has_liquid[y];
            for z in 1..Q - 1 {
                let row = y * Q + z * QQ;
                for x in 1..Q - 1 {
                    let i = row + x;
                    let cell = raw[i];
                    if cell.0 == 0 || (cell.0 == 1 && !cell.2) {
                        continue;
                    }
                    if liq_above && raw[i + Q].0 == 1 {
                        continued[i] = (1, 1.0, cell.2);
                    } else if liq_same {
                        let mut o = 0.0f32;
                        let n0 = raw[i - QQ - 1];
                        if n0.0 == 1 { o = o.max(n0.1); }
                        let n1 = raw[i - QQ];
                        if n1.0 == 1 { o = o.max(n1.1); }
                        let n2 = raw[i - QQ + 1];
                        if n2.0 == 1 { o = o.max(n2.1); }
                        let n3 = raw[i - 1];
                        if n3.0 == 1 { o = o.max(n3.1); }
                        let n4 = raw[i + 1];
                        if n4.0 == 1 { o = o.max(n4.1); }
                        let n5 = raw[i + QQ - 1];
                        if n5.0 == 1 { o = o.max(n5.1); }
                        let n6 = raw[i + QQ];
                        if n6.0 == 1 { o = o.max(n6.1); }
                        let n7 = raw[i + QQ + 1];
                        if n7.0 == 1 { o = o.max(n7.1); }
                        if o > 0.0 {
                            continued[i] = (1, o, cell.2);
                        }
                    }
                }
            }
        }

        // Pass 2: open exposed remaining solid samples to air, write padded water & water_kind.
        let mut any_w = false;
        for y in 0..P {
            let yy = y + 2;
            if !y_has_nonzero[yy] {
                for z in 0..P {
                    let base = pidx(0, y, z);
                    self.water_kind[base..base + P].fill(0);
                    self.water[base..base + P].fill(0.0);
                }
                self.y_water_has_kind0[y] = true;
                self.y_water_has_kind1[y] = false;
                continue;
            }
            let mut has_k0 = false;
            let mut has_k1 = false;
            for z in 0..P {
                let zz = z + 2;
                let c_row = yy * Q + zz * QQ + 2;
                let p_row = pidx(0, y, z);
                for x in 0..P {
                    let ci = c_row + x;
                    let (mut kind, mut o, _) = continued[ci];
                    if kind == 2
                        && (o < 1.0
                            || continued[ci - 1].0 == 0
                            || continued[ci + 1].0 == 0
                            || continued[ci - Q].0 != 2
                            || continued[ci + Q].0 == 0
                            || continued[ci - QQ].0 == 0
                            || continued[ci + QQ].0 == 0)
                    {
                        kind = 0;
                        o = 0.0;
                    }
                    let i = p_row + x;
                    self.water_kind[i] = kind;
                    if kind != 0 {
                        self.water[i] = 0.5 + 0.5 * o;
                        any_w = true;
                        has_k1 |= kind == 1;
                    } else {
                        self.water[i] = 0.0;
                        has_k0 = true;
                    }
                }
            }
            self.y_water_has_kind0[y] = has_k0;
            self.y_water_has_kind1[y] = has_k1;
        }
        any_w
    }

    /// Water-only fill for water meshing: populates ONLY `water` and `water_kind`
    /// directly from the 27 neighbor chunks without touching `solid` or `mat`.
    /// Returns `any_water`.
    fn fill_water(&mut self, v: &Voxels, key: [i32; 3]) -> bool {
        if !v.has_water_near(key) {
            return false;
        }
        self.fill_water_pass(v, key)
    }

    /// Fills the padded grid for chunk `key`; returns (any solid, all solid, any water).
    /// When `need_water` is false, skips water sampling and continuation completely.
    fn fill(&mut self, v: &Voxels, key: [i32; 3], need_water: bool) -> (bool, bool, bool) {
        let (any_s, all_s) = self.fill_solid_only(v, key);
        let any_w = if need_water {
            if v.has_water_near(key) {
                self.fill_water_pass(v, key)
            } else {
                self.water.fill(0.0);
                self.water_kind.fill(0);
                self.y_water_has_kind0 = [true; P];
                self.y_water_has_kind1 = [false; P];
                false
            }
        } else {
            false
        };
        (any_s, all_s, any_w)
    }

    /// Solid surface-nets vertex for cell `c` in a single 8-corner pass,
    /// computing `(world_pos, outward_normal, cell_mat, cell_rand)` using
    /// precomputed `shapes`. Skips `gradient_normal` when `!need_normal` and
    /// skips `studio_cell_hash` when `!need_rand && shape.shift == 0.0`.
    #[inline]
    fn solid_cell_vertex(
        &self,
        c: [usize; 3],
        key: [i32; 3],
        shapes: &[Shape; 32],
        need_normal: bool,
        need_rand: bool,
    ) -> ([f32; 3], [f32; 3], u8, u8) {
        let base = pidx(c[0], c[1], c[2]);
        let mut d = [0f32; 8];
        let mut kinds = [0u8; 8];
        let mut sums: [(u8, f32); 8] = [(0, 0.0); 8];
        let mut nmat = 0usize;
        for i in 0..8 {
            let sample = base + (i & 1) + ((i >> 1) & 1) * P + ((i >> 2) & 1) * PP;
            let s = self.solid[sample];
            d[i] = s;
            kinds[i] = (s >= ISO) as u8;
            let m = self.mat[sample];
            if m != 0 && m != WATER {
                match sums[..nmat].iter_mut().find(|e| e.0 == m) {
                    Some(e) => e.1 += s,
                    None => {
                        sums[nmat] = (m, s);
                        nmat += 1;
                    }
                }
            }
        }
        let mut best = (0u8, -1.0f32);
        for &(m, o) in &sums[..nmat] {
            if o > best.1 + 1e-6 || ((o - best.1).abs() <= 1e-6 && m < best.0) {
                best = (m, o);
            }
        }
        let cell_mat = best.0;

        let mut sum = [0f32; 3];
        let mut n = 0u32;
        for &(a, b) in &CUBE_EDGES {
            if kinds[a] != kinds[b] {
                let t = if kinds[a] > kinds[b] {
                    ((d[a] - 0.5) * 2.0).clamp(0.0, 1.0)
                } else {
                    1.0 - ((d[b] - 0.5) * 2.0).clamp(0.0, 1.0)
                };
                for (k, s) in sum.iter_mut().enumerate() {
                    let ca = ((a >> k) & 1) as f32;
                    let cb = ((b >> k) & 1) as f32;
                    *s += ca + (cb - ca) * t;
                }
                n += 1;
            }
        }
        let mut fp = if n > 0 {
            sum.map(|s| s / n as f32)
        } else {
            [0.5; 3]
        };
        let nrm = if need_normal {
            gradient_normal(&d, fp)
                .or_else(|| gradient_normal(&d, [0.5; 3]))
                .unwrap_or([0.0, 1.0, 0.0])
        } else {
            [0.0, 1.0, 0.0]
        };

        let gc = [0, 1, 2].map(|k| (key[k] << CHUNK_SHIFT) + c[k] as i32 - 1);
        let shape = if (cell_mat as usize) < 32 {
            shapes[cell_mat as usize]
        } else {
            Shape::default()
        };
        let mut rand_byte = 0u8;
        if shape.cubify {
            fp = [0.5; 3];
            if need_rand {
                rand_byte = cell_rand(gc);
            }
        } else if shape.quantize > 0.0 {
            fp = fp.map(|f| ((f - 0.5) / shape.quantize).round() * shape.quantize + 0.5);
            if need_rand {
                rand_byte = cell_rand(gc);
            }
        } else if shape.shift > 0.0 {
            let h = studio_cell_hash(gc);
            rand_byte = h as u8;
            for (k, f) in fp.iter_mut().enumerate() {
                let b = ((h >> (8 * k)) & 0xff) as f32;
                *f += (2.0 * b / 255.0 - 1.0) * shape.shift;
            }
        } else if need_rand {
            rand_byte = cell_rand(gc);
        }
        fp = fp.map(|f| f.clamp(0.0, 1.0));
        let mut pos = [0f32; 3];
        for k in 0..3 {
            let voxel = ((key[k] as i64) << CHUNK_SHIFT) + c[k] as i64 - 1;
            pos[k] = ((voxel as f64 + fp[k] as f64 + 0.5) * VOXEL as f64) as f32;
        }
        (pos, nrm, cell_mat, rand_byte)
    }

    /// Surface-nets vertex for cell `c` (min corner at padded sample `c`):
    /// average of the iso crossings on its edges, normal from the density
    /// gradient. Returns world-space position and normal.
    fn cell_vertex(&self, field: usize, c: [usize; 3], key: [i32; 3]) -> ([f32; 3], [f32; 3]) {
        if field == 0 {
            let (pos, nrm, _, _) =
                self.solid_cell_vertex(c, key, shapes_for_current_mode(), true, false);
            return (pos, nrm);
        }
        let base = pidx(c[0], c[1], c[2]);
        let mut d = [0f32; 8];
        let mut kinds = [0u8; 8];
        for i in 0..8 {
            let sample = base + (i & 1) + ((i >> 1) & 1) * P + ((i >> 2) & 1) * PP;
            d[i] = self.water[sample];
            kinds[i] = self.water_kind[sample];
        }
        let mut sum = [0f32; 3];
        let mut n = 0u32;
        for &(a, b) in &CUBE_EDGES {
            if matches!((kinds[a], kinds[b]), (0, 1) | (1, 0)) {
                let t = if kinds[a] > kinds[b] {
                    ((d[a] - 0.5) * 2.0).clamp(0.0, 1.0)
                } else {
                    1.0 - ((d[b] - 0.5) * 2.0).clamp(0.0, 1.0)
                };
                for (k, s) in sum.iter_mut().enumerate() {
                    let ca = ((a >> k) & 1) as f32;
                    let cb = ((b >> k) & 1) as f32;
                    *s += ca + (cb - ca) * t;
                }
                n += 1;
            }
        }
        let fp = if n > 0 {
            sum.map(|s| s / n as f32)
        } else {
            [0.5; 3]
        };
        let nrm = gradient_normal(&d, fp)
            .or_else(|| gradient_normal(&d, [0.5; 3]))
            .unwrap_or([0.0, 1.0, 0.0]);
        let mut pos = [0f32; 3];
        for k in 0..3 {
            let voxel = ((key[k] as i64) << CHUNK_SHIFT) + c[k] as i64 - 1;
            pos[k] = ((voxel as f64 + fp[k] as f64 + 0.5) * VOXEL as f64) as f32;
        }
        (pos, nrm)
    }
}

/// How a material bends the surface (Studio's terrain table: shift,
/// quantize in voxels; cubify; hard / hardsoft = faceted shading).
#[derive(Clone, Copy, Debug, Default)]
pub struct Shape {
    pub shift: f32,
    pub quantize: f32,
    pub cubify: bool,
    pub faceted: bool,
    /// Studio's "hardsoft": faceted, but a corner picks its projection axis
    /// from its vertex normal while that is within 0.75 of the face's.
    pub hardsoft: bool,
}

static SHAPE_2022: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Which table the mesher's material shapes come from
/// (MaterialService.Use2022Materials of the place being meshed).
pub fn set_use2022(on: bool) {
    SHAPE_2022.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// The table set_use2022 last picked.
pub fn use2022() -> bool {
    SHAPE_2022.load(std::sync::atomic::Ordering::Relaxed)
}

#[inline]
fn shapes_for_current_mode() -> &'static [Shape; 32] {
    static PRE2022: std::sync::OnceLock<[Shape; 32]> = std::sync::OnceLock::new();
    static V2022: std::sync::OnceLock<[Shape; 32]> = std::sync::OnceLock::new();
    if SHAPE_2022.load(std::sync::atomic::Ordering::Relaxed) {
        V2022.get_or_init(|| {
            std::array::from_fn(|m| {
                crate::terrain_mat::material(m as u8, true)
                    .map(|t| t.shape)
                    .unwrap_or_default()
            })
        })
    } else {
        PRE2022.get_or_init(|| {
            std::array::from_fn(|m| {
                crate::terrain_mat::material(m as u8, false)
                    .map(|t| t.shape)
                    .unwrap_or_default()
            })
        })
    }
}

#[inline]
fn build_cube_mask(cube: &dyn Fn(u8) -> bool) -> u32 {
    let mut mask = 0u32;
    for m in 0..32u8 {
        if cube(m) {
            mask |= 1u32 << m;
        }
    }
    mask
}

#[inline]
fn shape_of(m: u8) -> Shape {
    let shapes = shapes_for_current_mode();
    if (m as usize) < 32 {
        shapes[m as usize]
    } else {
        Shape::default()
    }
}

/// Outward normal (minus the trilinear density gradient) at `f` in the cell.
fn gradient_normal(d: &[f32; 8], f: [f32; 3]) -> Option<[f32; 3]> {
    let [fx, fy, fz] = f;
    let (gx_, gy_, gz_) = (1.0 - fx, 1.0 - fy, 1.0 - fz);
    let gx = gy_ * gz_ * (d[1] - d[0])
        + fy * gz_ * (d[3] - d[2])
        + gy_ * fz * (d[5] - d[4])
        + fy * fz * (d[7] - d[6]);
    let gy = gx_ * gz_ * (d[2] - d[0])
        + fx * gz_ * (d[3] - d[1])
        + gx_ * fz * (d[6] - d[4])
        + fx * fz * (d[7] - d[5]);
    let gz = gx_ * gy_ * (d[4] - d[0])
        + fx * gy_ * (d[5] - d[1])
        + gx_ * fy * (d[6] - d[2])
        + fx * fy * (d[7] - d[3]);
    let len = (gx * gx + gy * gy + gz * gz).sqrt();
    (len > 1e-6).then(|| [-gx / len, -gy / len, -gz / len])
}

impl State {
    fn new() -> Self {
        State {
            cell: [vec![NO_VERT; NC * NC * NC], vec![NO_VERT; NC * NC * NC]],
            local: Vec::new(),
            overflow: HashMap::new(),
            seam: HashMap::new(),
            builders: (0..64).map(|_| Builder::default()).collect(),
        }
    }

    fn reset_chunk(&mut self) {
        self.cell[0].fill(NO_VERT);
        self.cell[1].fill(NO_VERT);
        self.local.clear();
        self.overflow.clear();
    }

    /// Index of cell `c`'s vertex in material `mat`'s mesh, creating it on demand.
    /// Returns `(mesh_vertex_index, cell_material)`.
    fn index(
        &mut self,
        g: &Grid,
        key: [i32; 3],
        field: usize,
        c: [usize; 3],
        mat: u8,
        shapes: &[Shape; 32],
    ) -> (u32, u8) {
        let ci = cidx(c);
        let mut lv = self.cell[field][ci];
        if lv == NO_VERT {
            let (pos, nrm, cell_mat) = if field == 0 {
                let (p, n, cm, _) = g.solid_cell_vertex(c, key, shapes, true, false);
                (p, n, cm)
            } else {
                let (p, n) = g.cell_vertex(1, c, key);
                (p, n, WATER)
            };
            lv = self.local.len() as u32;
            self.local.push(LocalVert {
                pos,
                nrm,
                cell_mat,
                mat: NO_MAT,
                idx: 0,
            });
            self.cell[field][ci] = lv;
        }
        let l = &self.local[lv as usize];
        let cell_mat = l.cell_mat;
        if l.mat == mat {
            return (l.idx, cell_mat);
        }
        let (pos, nrm, first_free) = (l.pos, l.nrm, l.mat == NO_MAT);
        let rand = cell_rand([0, 1, 2].map(|k| (key[k] << CHUNK_SHIFT) + c[k] as i32 - 1));
        let builders = &mut self.builders;
        let mut push = || {
            let b = &mut builders[mat as usize];
            b.positions.push(pos);
            b.normals.push(nrm);
            b.rand.push(rand);
            (b.positions.len() - 1) as u32
        };
        let idx = if c.iter().any(|&k| k == 0 || k == NC - 1) {
            let gc = [0, 1, 2].map(|k| (key[k] << CHUNK_SHIFT) + c[k] as i32 - 1);
            *self.seam.entry((field as u8, mat, gc)).or_insert_with(push)
        } else if first_free {
            push()
        } else {
            *self.overflow.entry((lv, mat)).or_insert_with(push)
        };
        if first_free {
            let l = &mut self.local[lv as usize];
            l.mat = mat;
            l.idx = idx;
        }
        (idx, cell_mat)
    }

    /// Emits the quads for every sign-changing edge whose low sample lies in
    /// this chunk (padded 1..=32 on each axis).
    fn edges(&mut self, g: &Grid, key: [i32; 3], field: usize) {
        let f = if field == 0 { &g.solid } else { &g.water };
        let shapes = shapes_for_current_mode();
        let y_skip: [bool; CS + 1] = std::array::from_fn(|y| {
            if y == 0 {
                true
            } else if field == 0 {
                let c0 = g.y_solid_count[y];
                let c1 = g.y_solid_count[y + 1];
                (c0 == 0 && c1 == 0) || (c0 == PP as u16 && c1 == PP as u16)
            } else {
                (!g.y_water_has_kind1[y] && !g.y_water_has_kind1[y + 1])
                    || (!g.y_water_has_kind0[y] && !g.y_water_has_kind0[y + 1])
            }
        });
        for z in 1..=CS {
            for y in 1..=CS {
                if y_skip[y] {
                    continue;
                }
                for x in 1..=CS {
                    let p = pidx(x, y, z);
                    let a_in = f[p] >= ISO;
                    for axis in 0..3 {
                        let q = p + STRIDE[axis];
                        if field == 1 && !matches!((g.water_kind[p], g.water_kind[q]), (0, 1) | (1, 0)) {
                            continue;
                        }
                        if (f[q] >= ISO) == a_in {
                            continue;
                        }
                        let inside = if a_in { p } else { q };
                        let mat = if field == 1 {
                            // Bank overlap is already encoded in the water field.
                            WATER
                        } else {
                            g.mat[inside]
                        };
                        let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                        let c00 = [x, y, z];
                        let mut c10 = c00;
                        c10[u] -= 1;
                        let mut c01 = c00;
                        c01[v] -= 1;
                        let mut c11 = c10;
                        c11[v] -= 1;
                        let (i00, m00) = self.index(g, key, field, c00, mat, shapes);
                        let (i10, m10) = self.index(g, key, field, c10, mat, shapes);
                        let (i11, m11) = self.index(g, key, field, c11, mat, shapes);
                        let (i01, m01) = self.index(g, key, field, c01, mat, shapes);
                        let ids = [i00, i10, i11, i01];
                        let cm = [m00, m10, m11, m01];
                        // c00 -> c10 -> c11 -> c01 winds counter-clockwise about +axis.
                        let q4 = if a_in {
                            ids
                        } else {
                            [ids[0], ids[3], ids[2], ids[1]]
                        };
                        // Studio's diagonal (as chunk_triangles): q1–q3 when
                        // q1 and q3 share a cell material q0 or q2 also has.
                        let flip = field == 1 || {
                            let m = if a_in { cm } else { [cm[0], cm[3], cm[2], cm[1]] };
                            m[1] == m[3] && (m[1] == m[2] || m[1] == m[0])
                        };
                        let b = &mut self.builders[mat as usize];
                        if !flip {
                            b.indices
                                .extend_from_slice(&[q4[0], q4[1], q4[2], q4[0], q4[2], q4[3]]);
                        } else {
                            b.indices
                                .extend_from_slice(&[q4[0], q4[1], q4[3], q4[1], q4[2], q4[3]]);
                        }
                    }
                }
            }
        }
    }
}


/// Smooth surface (surface nets over occupancy, iso 0.5, samples at voxel
/// centres) in world studs, one mesh per material. Water is its own mesh
/// (material 1), overlapping the bank for depth clipping. Vertices are
/// welded per material, including across chunk borders. Triangles wind
/// counter-clockwise seen from outside.
pub fn build_meshes(v: &Voxels) -> Vec<MaterialMesh> {
    build_fields(v, [true, true])
}

/// The solid surface used by terrain colliders. Water never collides.
pub fn build_solid_meshes(v: &Voxels) -> Vec<MaterialMesh> {
    build_fields(v, [true, false])
}

/// The water surface alone (the renderer draws solid terrain by chunk).
pub fn build_water_meshes(v: &Voxels) -> Vec<MaterialMesh> {
    let mut meshes = build_fields(v, [false, true]);
    // Native water vertex producer Studio adds -0.5 voxel after placement.
    // Solid terrain remains at its own net surface elevation.
    for mesh in &mut meshes {
        for p in &mut mesh.positions { p[1] -= WATER_RAY_DROP; }
    }
    meshes
}

fn build_fields(v: &Voxels, fields: [bool; 2]) -> Vec<MaterialMesh> {
    build_fields_impl(v, fields, true)
}

/// `skip_dry`: for the water alone, a key with no water in it or the chunks
/// beside it (has_water_near: what `fill` reads water from) is skipped
/// before filling its grid; it would make no water surface. a large test place's open
/// spent 0.85 s filling the grids of its dry chunks.
fn build_fields_impl(v: &Voxels, fields: [bool; 2], skip_dry: bool) -> Vec<MaterialMesh> {
    if v.chunks.is_empty() {
        return Vec::new();
    }
    // A chunk owns edges whose low end is inside it, so chunks just below a
    // stored chunk on each axis can own surface too.
    let mut keys: Vec<[i32; 3]> = Vec::with_capacity(v.chunks.len() * 4);
    for k in v.chunks.keys() {
        keys.push(*k);
        for a in 0..3 {
            let mut n = *k;
            n[a] -= 1;
            keys.push(n);
        }
    }
    keys.sort_unstable();
    keys.dedup();

    let mut g = Grid::new();
    let mut st = State::new();
    for key in keys {
        if !fields[0] {
            if skip_dry && !v.has_water_near(key) {
                continue;
            }
            if !g.fill_water(v, key) {
                continue;
            }
            st.reset_chunk();
            st.edges(&g, key, 1);
            continue;
        }
        let (any_s, all_s, any_w) = g.fill(v, key, fields[1]);
        if !any_w && (!any_s || all_s) {
            continue;
        }
        st.reset_chunk();
        if any_s && !all_s {
            st.edges(&g, key, 0);
        }
        if fields[1] && any_w {
            st.edges(&g, key, 1);
        }
    }
    st.builders
        .into_iter()
        .enumerate()
        .filter(|(_, b)| !b.indices.is_empty())
        .map(|(m, b)| MaterialMesh {
            material: m as u8,
            positions: b.positions,
            normals: b.normals,
            rand: b.rand,
            indices: b.indices,
        })
        .collect()
}

/// Studio's water surface as rays and shapecasts meet it: the water mesh
/// moved down by half a voxel (a 16-tall water FillBlock with its top at 0
/// is hit at y = 0 from above and at y = -20 from below, where the solid
/// mesh of the same block lies at +2 / -18; water_probe.luau 2026-11-11).
pub const WATER_RAY_DROP: f32 = VOXEL * 0.5;

/// One chunk's water surface for rays (world studs, counter-clockwise seen
/// from outside, `WATER_RAY_DROP` applied): the edges this chunk owns, as
/// `build_water_meshes` makes them.
pub fn chunk_water_triangles(v: &Voxels, key: [i32; 3]) -> Vec<[[f32; 3]; 3]> {
    let Some(mesh) = chunk_water_mesh(v, key) else {
        return Vec::new();
    };
    mesh.indices
        .chunks_exact(3)
        .map(|t| [t[0], t[1], t[2]].map(|i| mesh.positions[i as usize]))
        .collect()
}

struct SingleFieldScratch {
    grid: Grid,
    cell_gen: Vec<u32>,
    cell_id: Vec<u32>,
    cell_mat: Vec<u8>,
    gen: u32,
}

impl SingleFieldScratch {
    fn new() -> Self {
        Self {
            grid: Grid::new(),
            cell_gen: vec![0; NC * NC * NC],
            cell_id: vec![0; NC * NC * NC],
            cell_mat: vec![0; NC * NC * NC],
            gen: 0,
        }
    }

    fn reset(&mut self) {
        self.gen = self.gen.wrapping_add(1);
        if self.gen == 0 {
            self.cell_gen.fill(0);
            self.gen = 1;
        }
    }
}

struct QueryPlaneCache {
    tags: [Vec<u32>; 2],
    vals: [Vec<([f32; 3], u8)>; 2],
    gen: u32,
}

impl QueryPlaneCache {
    fn new() -> Self {
        Self {
            tags: [vec![0; NC * NC], vec![0; NC * NC]],
            vals: [vec![([0.0; 3], 0); NC * NC], vec![([0.0; 3], 0); NC * NC]],
            gen: 0,
        }
    }

    #[inline]
    fn next_gen(&mut self) -> u32 {
        self.gen = self.gen.wrapping_add(1);
        if self.gen == 0 {
            self.tags[0].fill(0);
            self.tags[1].fill(0);
            self.gen = 1;
        }
        self.gen
    }
}

thread_local! {
    static WATER_SCRATCH: std::cell::RefCell<SingleFieldScratch> =
        std::cell::RefCell::new(SingleFieldScratch::new());
    static SOLID_COL_SCRATCH: std::cell::RefCell<SingleFieldScratch> =
        std::cell::RefCell::new(SingleFieldScratch::new());
    static QUERY_PLANE_CACHE: std::cell::RefCell<QueryPlaneCache> =
        std::cell::RefCell::new(QueryPlaneCache::new());
}

/// One chunk's water surface mesh (`WATER_RAY_DROP` already applied, exact same
/// geometry, normals, and cell random bytes as `build_water_meshes`), or `None`
/// when the chunk owns no water surface.
pub fn chunk_water_mesh(v: &Voxels, key: [i32; 3]) -> Option<MaterialMesh> {
    if !v.has_water_near(key) {
        return None;
    }
    WATER_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        chunk_water_mesh_with(&mut sc, v, key)
    })
}

/// `chunk_water_mesh` for each of `keys`, in that order, meshed on up to eight
/// threads (single-threaded on wasm32).
pub fn chunk_water_meshes_many(v: &Voxels, keys: &[[i32; 3]]) -> Vec<Option<MaterialMesh>> {
    per_chunk(keys, |key| chunk_water_mesh(v, key))
}

fn chunk_water_mesh_with(sc: &mut SingleFieldScratch, v: &Voxels, key: [i32; 3]) -> Option<MaterialMesh> {
    if !sc.grid.fill_water(v, key) {
        return None;
    }
    sc.reset();
    let gen = sc.gen;
    let g = &sc.grid;
    let cell_gen = &mut sc.cell_gen;
    let cell_id = &mut sc.cell_id;
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut rand = Vec::new();
    let mut indices = Vec::new();

    let mut vert = |c: [usize; 3]| -> u32 {
        let ci = cidx(c);
        if cell_gen[ci] == gen {
            return cell_id[ci];
        }
        let (mut pos, nrm) = g.cell_vertex(1, c, key);
        // Native water vertex producer applies -0.5 voxel (WATER_RAY_DROP) once,
        // matching `build_water_meshes` and `chunk_water_triangles`.
        pos[1] -= WATER_RAY_DROP;
        let gc = [0, 1, 2].map(|k| (key[k] << CHUNK_SHIFT) + c[k] as i32 - 1);
        let id = positions.len() as u32;
        positions.push(pos);
        normals.push(nrm);
        rand.push(cell_rand(gc));
        cell_gen[ci] = gen;
        cell_id[ci] = id;
        id
    };

    let y_skip: [bool; CS + 1] = std::array::from_fn(|y| {
        if y == 0 {
            true
        } else {
            (!g.y_water_has_kind1[y] && !g.y_water_has_kind1[y + 1])
                || (!g.y_water_has_kind0[y] && !g.y_water_has_kind0[y + 1])
        }
    });

    for z in 1..=CS {
        for y in 1..=CS {
            if y_skip[y] {
                continue;
            }
            for x in 1..=CS {
                let p = pidx(x, y, z);
                let a_in = g.water[p] >= ISO;
                for axis in 0..3 {
                    let q = p + STRIDE[axis];
                    if !matches!((g.water_kind[p], g.water_kind[q]), (0, 1) | (1, 0)) {
                        continue;
                    }
                    if (g.water[q] >= ISO) == a_in {
                        continue;
                    }
                    let (u, w) = ((axis + 1) % 3, (axis + 2) % 3);
                    let c00 = [x, y, z];
                    let mut c10 = c00;
                    c10[u] -= 1;
                    let mut c01 = c00;
                    c01[w] -= 1;
                    let mut c11 = c10;
                    c11[w] -= 1;
                    let ids = [vert(c00), vert(c10), vert(c11), vert(c01)];
                    let q4 = if a_in {
                        ids
                    } else {
                        [ids[0], ids[3], ids[2], ids[1]]
                    };
                    // Water always uses the flipped diagonal (matches State::edges field == 1).
                    indices.extend_from_slice(&[q4[0], q4[1], q4[3], q4[1], q4[2], q4[3]]);
                }
            }
        }
    }

    if indices.is_empty() {
        return None;
    }
    Some(MaterialMesh {
        material: WATER,
        positions,
        normals,
        rand,
        indices,
    })
}

/// Solid (non-water) collision mesh for one 32³ chunk `key`: `(positions, indices)`
/// in world studs, using the exact same surface-nets vertices and diagonal rule as
/// `build_solid_meshes` / `chunk_triangles`.
pub fn chunk_solid_collision_mesh(v: &Voxels, key: [i32; 3]) -> (Vec<[f32; 3]>, Vec<u32>) {
    if !v.has_solid_near(key) {
        return (Vec::new(), Vec::new());
    }
    SOLID_COL_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        chunk_solid_collision_mesh_with(&mut sc, v, key)
    })
}

/// `chunk_solid_collision_mesh` for each of `keys`, in that order, on up to eight
/// threads (single-threaded on wasm32).
pub fn chunk_solid_collision_meshes_many(
    v: &Voxels,
    keys: &[[i32; 3]],
) -> Vec<(Vec<[f32; 3]>, Vec<u32>)> {
    per_chunk(keys, |key| chunk_solid_collision_mesh(v, key))
}

/// Like [`chunk_solid_collision_mesh`], also returning one dominant material byte per
/// emitted triangle (with degenerate triangles pre-filtered so the triangle index order
/// matches a `TriMesh` built with `FIX_INTERNAL_EDGES` only).
pub fn chunk_solid_collision_mesh_with_mats(
    v: &Voxels,
    key: [i32; 3],
) -> (Vec<[f32; 3]>, Vec<u32>, Vec<u8>) {
    if !v.has_solid_near(key) {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    SOLID_COL_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        chunk_solid_collision_mesh_with_mats_scratch(&mut sc, v, key)
    })
}

/// Parallel version of [`chunk_solid_collision_mesh_with_mats`].
pub fn chunk_solid_collision_meshes_with_mats_many(
    v: &Voxels,
    keys: &[[i32; 3]],
) -> Vec<(Vec<[f32; 3]>, Vec<u32>, Vec<u8>)> {
    per_chunk(keys, |key| chunk_solid_collision_mesh_with_mats(v, key))
}

#[inline]
fn dominant_tri_mat(m0: u8, m1: u8, m2: u8) -> u8 {
    if m1 == m2 { m1 } else { m0 }
}

fn chunk_solid_collision_mesh_with_mats_scratch(
    sc: &mut SingleFieldScratch,
    v: &Voxels,
    key: [i32; 3],
) -> (Vec<[f32; 3]>, Vec<u32>, Vec<u8>) {
    let (any_s, all_s, _) = sc.grid.fill(v, key, false);
    if !any_s || all_s {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    sc.reset();
    let gen = sc.gen;
    let g = &sc.grid;
    let shapes = shapes_for_current_mode();
    let cell_gen = &mut sc.cell_gen;
    let cell_id = &mut sc.cell_id;
    let cell_mat = &mut sc.cell_mat;
    let mut positions = Vec::new();
    let mut indices = Vec::new();
    let mut tri_mats = Vec::new();

    let mut vert = |positions: &mut Vec<[f32; 3]>, c: [usize; 3]| -> (u32, u8) {
        let ci = cidx(c);
        if cell_gen[ci] == gen {
            return (cell_id[ci], cell_mat[ci]);
        }
        let (pos, _, mat, _) = g.solid_cell_vertex(c, key, shapes, false, false);
        let id = positions.len() as u32;
        positions.push(pos);
        cell_gen[ci] = gen;
        cell_id[ci] = id;
        cell_mat[ci] = mat;
        (id, mat)
    };

    let mut emit_tri = |positions: &[[f32; 3]], i0: u32, i1: u32, i2: u32, m0: u8, m1: u8, m2: u8| {
        if i0 == i1 || i1 == i2 || i2 == i0 {
            return;
        }
        let a = glam::Vec3::from_array(positions[i0 as usize]);
        let b = glam::Vec3::from_array(positions[i1 as usize]);
        let c = glam::Vec3::from_array(positions[i2 as usize]);
        if (b - a).cross(c - a).length_squared() <= 1e-12 {
            return;
        }
        indices.extend_from_slice(&[i0, i1, i2]);
        tri_mats.push(dominant_tri_mat(m0, m1, m2));
    };

    let y_skip: [bool; CS + 1] = std::array::from_fn(|y| {
        if y == 0 {
            true
        } else {
            let c0 = g.y_solid_count[y];
            let c1 = g.y_solid_count[y + 1];
            (c0 == 0 && c1 == 0) || (c0 == PP as u16 && c1 == PP as u16)
        }
    });

    for z in 1..=CS {
        for y in 1..=CS {
            if y_skip[y] {
                continue;
            }
            for x in 1..=CS {
                let p = pidx(x, y, z);
                let a_in = g.solid[p] >= ISO;
                for axis in 0..3 {
                    let q = p + STRIDE[axis];
                    if (g.solid[q] >= ISO) == a_in {
                        continue;
                    }
                    let (u, w) = ((axis + 1) % 3, (axis + 2) % 3);
                    let c00 = [x, y, z];
                    let mut c10 = c00;
                    c10[u] -= 1;
                    let mut c01 = c00;
                    c01[w] -= 1;
                    let mut c11 = c10;
                    c11[w] -= 1;
                    let (i00, m00) = vert(&mut positions, c00);
                    let (i10, m10) = vert(&mut positions, c10);
                    let (i11, m11) = vert(&mut positions, c11);
                    let (i01, m01) = vert(&mut positions, c01);
                    let ids = [i00, i10, i11, i01];
                    let cm = [m00, m10, m11, m01];
                    let q4 = if a_in {
                        ids
                    } else {
                        [ids[0], ids[3], ids[2], ids[1]]
                    };
                    let m = if a_in {
                        cm
                    } else {
                        [cm[0], cm[3], cm[2], cm[1]]
                    };
                    let flip = m[1] == m[3] && (m[1] == m[2] || m[1] == m[0]);
                    if !flip {
                        emit_tri(&positions, q4[0], q4[1], q4[2], m[0], m[1], m[2]);
                        emit_tri(&positions, q4[0], q4[2], q4[3], m[0], m[2], m[3]);
                    } else {
                        emit_tri(&positions, q4[0], q4[1], q4[3], m[0], m[1], m[3]);
                        emit_tri(&positions, q4[1], q4[2], q4[3], m[1], m[2], m[3]);
                    }
                }
            }
        }
    }
    (positions, indices, tri_mats)
}

/// Fast solid surface-nets triangles `(positions, corner_materials)` for chunk
/// `key`, skipping vertex normals, projection axes, detiling rand, and weights.
/// Matches `chunk_triangles`'s exact triangle positions and corner materials.
pub fn chunk_query_triangles(
    v: &Voxels,
    key: [i32; 3],
    _cube: &dyn Fn(u8) -> bool,
) -> Vec<([[f32; 3]; 3], [u8; 3])> {
    if !v.has_solid_near(key) {
        return Vec::new();
    }
    SOLID_COL_SCRATCH.with(|cell| {
        let mut sc_guard = cell.borrow_mut();
        let sc = &mut *sc_guard;
        let (any_s, all_s, _) = sc.grid.fill(v, key, false);
        if !any_s || all_s {
            return Vec::new();
        }
        sc.reset();
        let gen = sc.gen;
        let g = &sc.grid;
        let shapes = shapes_for_current_mode();
        let cell_gen = &mut sc.cell_gen;
        let cell_id = &mut sc.cell_id;
        let cell_mat = &mut sc.cell_mat;
        let mut positions: Vec<[f32; 3]> = Vec::new();
        let mut out: Vec<([[f32; 3]; 3], [u8; 3])> = Vec::new();

        let mut vert = |positions: &mut Vec<[f32; 3]>, c: [usize; 3]| -> (usize, u8) {
            let ci = cidx(c);
            if cell_gen[ci] == gen {
                return (cell_id[ci] as usize, cell_mat[ci]);
            }
            let (pos, _, mat, _) = g.solid_cell_vertex(c, key, shapes, false, false);
            let id = positions.len();
            positions.push(pos);
            cell_gen[ci] = gen;
            cell_id[ci] = id as u32;
            cell_mat[ci] = mat;
            (id, mat)
        };

        let y_skip: [bool; CS + 1] = std::array::from_fn(|y| {
            if y == 0 {
                true
            } else {
                let c0 = g.y_solid_count[y];
                let c1 = g.y_solid_count[y + 1];
                (c0 == 0 && c1 == 0) || (c0 == PP as u16 && c1 == PP as u16)
            }
        });

        let mut push_tri = |positions: &[[f32; 3]], idx: [usize; 3], raw_m: [u8; 3]| {
            let fallback = raw_m.into_iter().find(|&m| m != 0).unwrap_or(2);
            let mats = raw_m.map(|m| if m == 0 { fallback } else { m });
            out.push((
                [positions[idx[0]], positions[idx[1]], positions[idx[2]]],
                mats,
            ));
        };

        for z in 1..=CS {
            for y in 1..=CS {
                if y_skip[y] {
                    continue;
                }
                for x in 1..=CS {
                    let p = pidx(x, y, z);
                    let a_in = g.solid[p] >= ISO;
                    for axis in 0..3 {
                        let q = p + STRIDE[axis];
                        if (g.solid[q] >= ISO) == a_in {
                            continue;
                        }
                        let (u, w) = ((axis + 1) % 3, (axis + 2) % 3);
                        let c00 = [x, y, z];
                        let mut c10 = c00;
                        c10[u] -= 1;
                        let mut c01 = c00;
                        c01[w] -= 1;
                        let mut c11 = c10;
                        c11[w] -= 1;
                        let (i00, m00) = vert(&mut positions, c00);
                        let (i10, m10) = vert(&mut positions, c10);
                        let (i11, m11) = vert(&mut positions, c11);
                        let (i01, m01) = vert(&mut positions, c01);
                        let ids = [i00, i10, i11, i01];
                        let cm = [m00, m10, m11, m01];
                        let q4 = if a_in {
                            ids
                        } else {
                            [ids[0], ids[3], ids[2], ids[1]]
                        };
                        let m = if a_in {
                            cm
                        } else {
                            [cm[0], cm[3], cm[2], cm[1]]
                        };
                        if m[1] == m[3] && (m[1] == m[2] || m[1] == m[0]) {
                            push_tri(&positions, [q4[0], q4[1], q4[3]], [m[0], m[1], m[3]]);
                            push_tri(&positions, [q4[3], q4[1], q4[2]], [m[3], m[1], m[2]]);
                        } else {
                            push_tri(&positions, [q4[0], q4[1], q4[2]], [m[0], m[1], m[2]]);
                            push_tri(&positions, [q4[0], q4[2], q4[3]], [m[0], m[2], m[3]]);
                        }
                    }
                }
            }
        }
        out
    })
}

fn chunk_solid_collision_mesh_with(
    sc: &mut SingleFieldScratch,
    v: &Voxels,
    key: [i32; 3],
) -> (Vec<[f32; 3]>, Vec<u32>) {
    let (p, i, _) = chunk_solid_collision_mesh_with_mats_scratch(sc, v, key);
    (p, i)
}

// ------------------------------------------------- render chunks (round 21)

/// A terrain vertex as Studio's terrain shader takes it (SmoothCluster VS):
/// every triangle carries its three corners' materials, projection axes and
/// random detiling, and each vertex says which corner it is (the GPU turns
/// that into barycentric weights). Vertices aren't shared.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct TerrainVertex {
    pub pos: [f32; 3],
    /// Normal × 127; w = which corner (0, 1, 2).
    pub normal: [i8; 4],
    /// The three corners' palette entries (material × 3 + face).
    pub palette: [u8; 4],
    /// The three corners' projection axes (0..17).
    pub axis: [u8; 4],
    /// The three corners' random bytes (detiling rotation / offset).
    pub rand: [u8; 4],
    /// Native decoded POSITION.xz before chunk translation.
    pub wind_local: [f32; 4],
}

/// Palette entry of a material's face (Top 0, Side 1, Bottom 2).
pub fn palette(material: u8, face: u8) -> u8 {
    material * 3 + face
}

/// Studio's 18 projection axes (its CB2 axisU / axisV tables, 0.7 for the
/// diagonals, exactly as stored): 0 +X, 1 −X, 2 +Z, 3 −Z, 4–7 the XZ
/// diagonals, 8 up, 9–12 tilted up (+X, −X, +Z, −Z), 13 down, 14–17 tilted
/// down. Texture coordinate = (P·U, P·V) × tiling (Studio 0.744:
/// tables at , filled).
pub const AXIS_U: [[f32; 3]; 18] = [
    [0.0, 0.0, -1.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [-1.0, 0.0, 0.0],
    [0.7, 0.0, -0.7], [-0.7, 0.0, -0.7], [0.7, 0.0, 0.7], [-0.7, 0.0, 0.7],
    [-1.0, 0.0, 0.0], [-0.7, 0.7, 0.0], [-0.7, -0.7, 0.0], [-1.0, 0.0, 0.0], [-1.0, 0.0, 0.0],
    [-1.0, 0.0, 0.0], [-0.7, -0.7, 0.0], [-0.7, 0.7, 0.0], [-1.0, 0.0, 0.0], [-1.0, 0.0, 0.0],
];
pub const AXIS_V: [[f32; 3]; 18] = [
    [0.0, -1.0, 0.0], [0.0, -1.0, 0.0], [0.0, -1.0, 0.0], [0.0, -1.0, 0.0],
    [0.0, -1.0, 0.0], [0.0, -1.0, 0.0], [0.0, -1.0, 0.0], [0.0, -1.0, 0.0],
    [0.0, 0.0, -1.0], [0.0, 0.0, -1.0], [0.0, 0.0, -1.0], [0.0, 0.7, -0.7], [0.0, -0.7, -0.7],
    [0.0, 0.0, 1.0], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0], [0.0, 0.7, 0.7], [0.0, -0.7, 0.7],
];

/// Studio's projection axis for a corner normal : bands on the
/// normal's Y (up above 0.9, tilted up above 0.4, side down to −0.6, tilted
/// down to −0.8, else down); on the side ±X / ±Z unless the other component
/// is at least half, then a diagonal. Cube-mapped materials (Brick,
/// WoodPlanks) take the dominant axis only.
pub fn studio_axis(n: [f32; 3], cube: bool) -> u8 {
    let (ax, az, y) = (n[0].abs(), n[2].abs(), n[1]);
    let neg = |v: f32| (v < 0.0) as u8;
    if cube {
        if ax < y && az < y {
            8
        } else if y >= -ax || y >= -az {
            if ax <= az { 2 + neg(n[2]) } else { neg(n[0]) }
        } else {
            13
        }
    } else if y > 0.9 {
        8
    } else if y > 0.4 {
        if ax <= az { 11 + neg(n[2]) } else { 9 + neg(n[0]) }
    } else if y >= -0.8 {
        if y < -0.6 {
            if ax <= az { 16 + neg(n[2]) } else { 14 + neg(n[0]) }
        } else if ax <= 2.0 * az {
            if az <= 2.0 * ax { 4 + 2 * neg(n[0]) + neg(n[2]) } else { 2 + neg(n[2]) }
        } else {
            neg(n[0])
        }
    } else {
        13
    }
}

/// Which face texture a corner on `axis` shows: side for 0–7, top for
/// 8–12, bottom for 13–17 (no separate threshold in Studio).
pub fn face_of_axis(axis: u8) -> u8 {
    match axis {
        0..=7 => 1,
        8..=12 => 0,
        _ => 2,
    }
}

/// Studio's per-cell random : boost hash_combine of the cell's
/// global voxel index (its lower-corner sample), then Thomas Wang's 32-bit
/// hash. A corner's byte is the low byte of its own cell's hash.
pub fn studio_cell_hash(gc: [i32; 3]) -> u32 {
    let (x, y) = (gc[0] as i64 as u64, gc[1] as i64 as u64);
    let s1 = 0x9e37_79b9u64.wrapping_add(x);
    let s2 = s1 ^ y.wrapping_add(0x9e37_79b9).wrapping_add(s1 << 6).wrapping_add(s1 >> 2);
    let mut h = (gc[2] as u32)
        .wrapping_add(0x9e37_79b9)
        .wrapping_add((s2 as u32) << 6)
        .wrapping_add((s2 >> 2) as u32)
        ^ (s2 as u32);
    h = h.wrapping_add(!(h << 15));
    h ^= h >> 10;
    h = h.wrapping_mul(9);
    h ^= h >> 6;
    h = h.wrapping_add(!(h << 11));
    h ^ (h >> 16)
}

fn cell_rand(gc: [i32; 3]) -> u8 {
    studio_cell_hash(gc) as u8
}

impl Grid {
    /// The material a cell's vertex shows: the one with the most occupancy
    /// among the cell's eight voxels, the lower SmoothGrid slot on a tie
    /// (round 21, against an offline Studio: its 4-material checker keeps
    /// Grass and Sand and shows Rock and Snow as small patches, and a lone
    /// Snow voxel on a Basalt slab stays a bump on Basalt).
    /// Decoration writer Studio: compact occupied solid slots, then
    /// reduce adjacent pairs. A global per-material sum changes ownership.
    fn decoration_material(&self, c: [usize; 3]) -> u8 {
        let base = pidx(c[0], c[1], c[2]);
        let offsets = [0, 1, 1 + P, P, PP, PP + 1, PP + 1 + P, PP + P];
        let raw = offsets.map(|o| {
            let p = base + o;
            (self.mat[p], ((self.solid[p] * 2.0 - 1.0) * 256.0 - 1.0).round().clamp(0.0, 255.0) as u8)
        });
        decoration_owner(raw)
    }

    fn cell_material(&self, c: [usize; 3]) -> u8 {

        let base = pidx(c[0], c[1], c[2]);
        let mut sums: [(u8, f32); 8] = [(0, 0.0); 8];
        let mut n = 0;
        for i in 0..8 {
            let p = base + (i & 1) + ((i >> 1) & 1) * P + ((i >> 2) & 1) * PP;
            let m = self.mat[p];
            if m == 0 || m == WATER {
                continue;
            }
            let o = self.solid[p];
            match sums[..n].iter_mut().find(|s| s.0 == m) {
                Some(s) => s.1 += o,
                None => {
                    sums[n] = (m, o);
                    n += 1;
                }
            }
        }
        let mut best = (0u8, -1.0f32);
        for &(m, o) in &sums[..n] {
            if o > best.1 + 1e-6 || ((o - best.1).abs() <= 1e-6 && m < best.0) {
                best = (m, o);
            }
        }
        best.0
    }
}

/// Native packed occupancy stores weight minus one for material > 1.
fn decoration_owner(raw: [(u8, u8); 8]) -> u8 {
    let mut slots = [(0u32, 0u8); 8];
    let mut n = 0;
    for (material, occupancy) in raw {
        if material > 1 {
            slots[n] = (occupancy as u32 + 1, material);
            n += 1;
        }
    }
    let mut width = 8;
    while width > 1 {
        for i in 0..width / 2 {
            let (a, b) = (slots[2 * i], slots[2 * i + 1]);
            slots[i] = if a.1 == b.1 { (a.0 + b.0, a.1) }
                else if a.0 > b.0 || (a.0 == b.0 && a.1 < b.1) { a }
                else { b };
        }
        width /= 2;
    }
    slots[0].1
}

/// The solid surface owned by chunk `key` as terrain-shader triangles (the
/// same cell vertices and quads as `build_meshes`, so the drawn shape is the
/// collision shape). `cube(material)` says which materials map as a cube.
pub fn chunk_triangles(v: &Voxels, key: [i32; 3], cube: &dyn Fn(u8) -> bool) -> Vec<TerrainVertex> {
    chunk_triangles_impl(v, key, cube, false)
}

/// `chunk_triangles` for each of `keys`, in that order, meshed on up to
/// eight threads (a place's first remesh is thousands of chunks: a large test place's
/// took 8 s on one low-end laptop core). Each chunk's mesh depends only on the
/// voxels, so the meshes are the same as one at a time.
pub fn chunk_triangles_many(v: &Voxels, keys: &[[i32; 3]], cube: &(dyn Fn(u8) -> bool + Sync)) -> Vec<Vec<TerrainVertex>> {
    per_chunk(keys, |key| chunk_triangles(v, key, cube))
}

/// `grass_geometry_density` for each of `keys`, in that order, on up to
/// eight threads like `chunk_triangles_many` (one chunk's blades take about
/// 18 ms on one core).
pub fn grass_geometry_many(v: &Voxels, keys: &[[i32; 3]], length: f32, density: f32) -> Vec<GrassGeometry> {
    per_chunk(keys, |key| grass_geometry_density(v, key, length, density))
}

/// `make` for each of `keys`, in that order, on up to eight threads.
fn per_chunk<T: Send>(keys: &[[i32; 3]], make: impl Fn([i32; 3]) -> T + Sync) -> Vec<T> {
    per_item(keys, |k| make(*k))
}

#[cfg(not(target_arch = "wasm32"))]
mod pool {
    use std::cell::{Cell, UnsafeCell};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};

    thread_local! {
        static IN_WORKER: Cell<bool> = const { Cell::new(false) };
    }

    struct InWorkerGuard(bool);
    impl InWorkerGuard {
        fn enter() -> Self {
            let prev = IN_WORKER.with(|f| f.replace(true));
            Self(prev)
        }
    }
    impl Drop for InWorkerGuard {
        fn drop(&mut self) {
            IN_WORKER.with(|f| f.set(self.0));
        }
    }

    #[derive(Clone, Copy)]
    struct ErasedFn(*const (dyn Fn() + Sync));
    // SAFETY: Points to a `Sync` closure alive on the caller's stack until
    // `remaining` reaches 0 and `JoinGuard::drop` completes.
    unsafe impl Send for ErasedFn {}

    struct SharedState {
        job_id: u64,
        job: Option<ErasedFn>,
        worker_slots: usize,
        remaining: usize,
    }

    struct WorkerPool {
        dispatch_lock: Mutex<()>,
        state: Arc<(Mutex<SharedState>, Condvar, Condvar)>,
        num_workers: usize,
    }

    impl WorkerPool {
        fn global() -> &'static Self {
            static POOL: OnceLock<WorkerPool> = OnceLock::new();
            POOL.get_or_init(|| {
                let total = std::thread::available_parallelism()
                    .map_or(1, |n| n.get())
                    .clamp(1, 8);
                let target = total.saturating_sub(1);
                let state = Arc::new((
                    Mutex::new(SharedState {
                        job_id: 0,
                        job: None,
                        worker_slots: 0,
                        remaining: 0,
                    }),
                    Condvar::new(),
                    Condvar::new(),
                ));
                let mut spawned = 0usize;
                for idx in 0..target {
                    let st = Arc::clone(&state);
                    if std::thread::Builder::new()
                        .name(format!("terrain-worker-{idx}"))
                        .spawn(move || worker_loop(st))
                        .is_ok()
                    {
                        spawned += 1;
                    }
                }
                WorkerPool {
                    dispatch_lock: Mutex::new(()),
                    state,
                    num_workers: spawned,
                }
            })
        }
    }

    fn worker_loop(state: Arc<(Mutex<SharedState>, Condvar, Condvar)>) {
        IN_WORKER.with(|f| f.set(true));
        let (lock, cv_work, cv_done) = &*state;
        let mut last_id = 0u64;
        loop {
            let job = {
                let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                while st.job_id == last_id {
                    st = cv_work.wait(st).unwrap_or_else(|e| e.into_inner());
                }
                last_id = st.job_id;
                if st.worker_slots > 0 {
                    st.worker_slots -= 1;
                    st.job
                } else {
                    None
                }
            };
            if let Some(ErasedFn(ptr)) = job {
                // SAFETY: Caller waits for `remaining == 0` in `JoinGuard::drop`
                // before returning or unwinding past the closure on its stack.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
                    (*ptr)();
                }));
                let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                st.remaining -= 1;
                if st.remaining == 0 {
                    st.job = None;
                    cv_done.notify_one();
                }
            }
        }
    }

    struct SyncSlots<'a, T>(&'a [UnsafeCell<Option<T>>]);
    // SAFETY: Each index `i` is written by at most one thread (dispatched via
    // unique `AtomicUsize::fetch_add(1)` indices) and read only after all
    // participating threads finish.
    unsafe impl<T: Send> Sync for SyncSlots<'_, T> {}
    impl<T> SyncSlots<'_, T> {
        #[inline]
        unsafe fn write(&self, i: usize, val: T) {
            *self.0[i].get() = Some(val);
        }
    }

    struct JoinGuard<'a> {
        state: &'a (Mutex<SharedState>, Condvar, Condvar),
    }
    impl Drop for JoinGuard<'_> {
        fn drop(&mut self) {
            let (lock, _, cv_done) = self.state;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            while st.remaining > 0 {
                st = cv_done.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            st.job = None;
        }
    }

    pub(super) fn per_item<I: Sync, T: Send>(items: &[I], make: impl Fn(&I) -> T + Sync) -> Vec<T> {
        if items.len() <= 1 || IN_WORKER.with(Cell::get) {
            return items.iter().map(make).collect();
        }
        let pool = WorkerPool::global();
        if pool.num_workers == 0 {
            return items.iter().map(make).collect();
        }
        let dispatch_guard = pool.dispatch_lock.lock().unwrap_or_else(|e| e.into_inner());
        let worker_guard = InWorkerGuard::enter();

        let mut slots: Vec<UnsafeCell<Option<T>>> = Vec::with_capacity(items.len());
        slots.resize_with(items.len(), || UnsafeCell::new(None));
        let sync_slots = SyncSlots(&slots);
        let next = AtomicUsize::new(0);
        let panic_slot: Mutex<Option<Box<dyn std::any::Any + Send + 'static>>> = Mutex::new(None);

        let work = || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(item) = items.get(i) else { break };
                let val = make(item);
                // SAFETY: `i` is handed out to at most one thread and `< items.len()`.
                unsafe {
                    sync_slots.write(i, val);
                }
            }));
            if let Err(payload) = res {
                next.store(items.len(), Ordering::Relaxed);
                let mut guard = panic_slot.lock().unwrap_or_else(|e| e.into_inner());
                if guard.is_none() {
                    *guard = Some(payload);
                }
            }
        };

        {
            let dyn_work: &(dyn Fn() + Sync) = &work;
            // SAFETY: Lifetime erased strictly until `_join` drops and waits for
            // `remaining == 0`.
            let ptr: *const (dyn Fn() + Sync) = unsafe { std::mem::transmute(dyn_work) };
            let worker_count = (items.len() - 1).min(pool.num_workers);
            let (lock, cv_work, _) = &*pool.state;
            {
                let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                st.job_id = st.job_id.wrapping_add(1);
                if st.job_id == 0 {
                    st.job_id = 1;
                }
                st.job = Some(ErasedFn(ptr));
                st.worker_slots = worker_count;
                st.remaining = worker_count;
                if worker_count == pool.num_workers {
                    cv_work.notify_all();
                } else {
                    for _ in 0..worker_count {
                        cv_work.notify_one();
                    }
                }
            }
            let _join = JoinGuard { state: &pool.state };
            work();
        }

        drop(worker_guard);
        drop(dispatch_guard);

        if let Some(payload) = panic_slot.into_inner().unwrap_or_else(|e| e.into_inner()) {
            std::panic::resume_unwind(payload);
        }
        slots
            .into_iter()
            .map(|cell| cell.into_inner().expect("every item is made"))
            .collect()
    }
}

struct ChunkCorner {
    pos: [f32; 3],
    nrm: [f32; 3],
    mat: u8,
    rand: u8,
    gc: [i32; 3],
    c: [usize; 3],
}

struct ChunkScratch {
    grid: Grid,
    cell_gen: Vec<u32>,
    cell_id: Vec<u16>,
    gen: u32,
    cells: Vec<ChunkCorner>,
    sums: Vec<glam::Vec3>,
    quads: Vec<[u16; 4]>,
    tris: Vec<[u16; 3]>,
}

impl ChunkScratch {
    fn new() -> Self {
        Self {
            grid: Grid::new(),
            cell_gen: vec![0; NC * NC * NC],
            cell_id: vec![0; NC * NC * NC],
            gen: 0,
            cells: Vec::with_capacity(512),
            sums: Vec::with_capacity(512),
            quads: Vec::with_capacity(512),
            tris: Vec::with_capacity(1024),
        }
    }

    fn reset(&mut self) {
        self.gen = self.gen.wrapping_add(1);
        if self.gen == 0 {
            self.cell_gen.fill(0);
            self.gen = 1;
        }
        self.cells.clear();
        self.sums.clear();
        self.quads.clear();
        self.tris.clear();
    }
}

thread_local! {
    static CHUNK_SCRATCH: std::cell::RefCell<ChunkScratch> = std::cell::RefCell::new(ChunkScratch::new());
}

fn chunk_triangles_impl(v: &Voxels, key: [i32; 3], cube: &dyn Fn(u8) -> bool, grass_domains: bool) -> Vec<TerrainVertex> {
    CHUNK_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        chunk_triangles_with(&mut sc, v, key, cube, grass_domains)
    })
}

fn chunk_triangles_with(
    sc: &mut ChunkScratch,
    v: &Voxels,
    key: [i32; 3],
    cube: &dyn Fn(u8) -> bool,
    grass_domains: bool,
) -> Vec<TerrainVertex> {
    if !v.has_solid_near(key) {
        return Vec::new();
    }
    let (any_s, all_s, _) = sc.grid.fill(v, key, false);
    if !any_s || all_s {
        return Vec::new();
    }
    sc.reset();
    let gen = sc.gen;
    let g = &sc.grid;
    let shapes = shapes_for_current_mode();
    let cube_mask = build_cube_mask(cube);
    let cell_gen = &mut sc.cell_gen;
    let cell_id = &mut sc.cell_id;
    let cells = &mut sc.cells;
    let quads = &mut sc.quads;
    let y_skip: [bool; CS + 1] = std::array::from_fn(|y| {
        if y == 0 {
            true
        } else {
            let c0 = g.y_solid_count[y];
            let c1 = g.y_solid_count[y + 1];
            (c0 == 0 && c1 == 0) || (c0 == PP as u16 && c1 == PP as u16)
        }
    });
    {
        let mut corner = |c: [usize; 3]| -> u16 {
            let ci = cidx(c);
            if cell_gen[ci] == gen {
                return cell_id[ci];
            }
            let id = cells.len() as u16;
            cell_gen[ci] = gen;
            cell_id[ci] = id;
            let (pos, nrm, cell_mat, rand) = g.solid_cell_vertex(c, key, shapes, true, true);
            let gc = [0, 1, 2].map(|k| (key[k] << CHUNK_SHIFT) + c[k] as i32 - 1);
            cells.push(ChunkCorner {
                pos,
                nrm,
                mat: if grass_domains { g.decoration_material(c) } else { cell_mat },
                rand,
                gc,
                c,
            });
            id
        };
        if grass_domains {
            for y in 1..=CS {
                if y_skip[y] {
                    continue;
                }
                for z in 1..=CS {
                    for x in 1..=CS {
                        let p = pidx(x, y, z);
                        let a_in = g.solid[p] >= ISO;
                        for axis in 0..3 {
                            let q = p + STRIDE[axis];
                            if (g.solid[q] >= ISO) == a_in {
                                continue;
                            }
                            let (u, w) = ((axis + 1) % 3, (axis + 2) % 3);
                            let c00 = [x, y, z];
                            let mut c10 = c00;
                            c10[u] -= 1;
                            let mut c01 = c00;
                            c01[w] -= 1;
                            let mut c11 = c10;
                            c11[w] -= 1;
                            let ids = [corner(c00), corner(c10), corner(c11), corner(c01)];
                            quads.push(if a_in { ids } else { [ids[0], ids[3], ids[2], ids[1]] });
                        }
                    }
                }
            }
        } else {
            for z in 1..=CS {
                for y in 1..=CS {
                    if y_skip[y] {
                        continue;
                    }
                    for x in 1..=CS {
                        let p = pidx(x, y, z);
                        let a_in = g.solid[p] >= ISO;
                        for axis in 0..3 {
                            let q = p + STRIDE[axis];
                            if (g.solid[q] >= ISO) == a_in {
                                continue;
                            }
                            let (u, w) = ((axis + 1) % 3, (axis + 2) % 3);
                            let c00 = [x, y, z];
                            let mut c10 = c00;
                            c10[u] -= 1;
                            let mut c01 = c00;
                            c01[w] -= 1;
                            let mut c11 = c10;
                            c11[w] -= 1;
                            let ids = [corner(c00), corner(c10), corner(c11), corner(c01)];
                            quads.push(if a_in { ids } else { [ids[0], ids[3], ids[2], ids[1]] });
                        }
                    }
                }
            }
        }
    }
    // Studio's quad emitter picks the diagonal by material,
    // never by length: q1–q3 when q1 and q3 share a material that q0 or q2
    // also has (so every flat one-material quad), else q0–q2. Studio's Y
    // quads list q1 / q3 the other way round; the rule is symmetric in them.
    let tris = &mut sc.tris;
    tris.reserve(quads.len() * 2);
    for q4 in quads.iter() {
        let m = |i: usize| cells[q4[i] as usize].mat;
        if m(1) == m(3) && (m(1) == m(2) || m(1) == m(0)) {
            tris.push([q4[0], q4[1], q4[3]]);
            tris.push([q4[3], q4[1], q4[2]]);
        } else if grass_domains {
            // Decoration preserves the native alternate diagonal's cyclic
            // starts. Rotating either triangle changes its material sampler
            // and placement seed, even with identical triangle geometry.
            tris.push([q4[3], q4[0], q4[2]]);
            tris.push([q4[2], q4[0], q4[1]]);
        } else {
            tris.push([q4[0], q4[1], q4[2]]);
            tris.push([q4[0], q4[2], q4[3]]);
        }
    }
    // The second q1–q3 triangle starts at q3: native index table
    // Studio row3 = [0,1,3,3,1,2], confirmed by both voxel fixtures.
    // Vertex normals: the area-weighted sum of the touching
    // triangles' normals, from the final (deformed) positions. Cells on the
    // chunk's rim also touch the neighbour's triangles; they keep the
    // field's gradient normal, which both chunks agree on.
    let sums = &mut sc.sums;
    sums.resize(cells.len(), glam::Vec3::ZERO);
    for t in tris.iter() {
        let p0 = glam::Vec3::from(cells[t[0] as usize].pos);
        let p1 = glam::Vec3::from(cells[t[1] as usize].pos);
        let p2 = glam::Vec3::from(cells[t[2] as usize].pos);
        let n = (p1 - p0).cross(p2 - p0);
        sums[t[0] as usize] += n;
        sums[t[1] as usize] += n;
        sums[t[2] as usize] += n;
    }
    for (k, &n) in cells.iter_mut().zip(sums.iter()) {
        let inner = k.c.iter().all(|&v| v >= 1 && v < CS);
        if inner && n.length_squared() > 1e-12 {
            k.nrm = n.normalize().to_array();
        }
    }
    let mut out = Vec::with_capacity(quads.len() * 6);
    let shape_fast = |m: u8| -> Shape {
        if (m as usize) < 32 {
            shapes[m as usize]
        } else {
            Shape::default()
        }
    };
    let is_cube_fast = |m: u8| -> bool {
        if (m as usize) < 32 {
            (cube_mask & (1u32 << m)) != 0
        } else {
            cube(m)
        }
    };
    let mut tri = |t: [u16; 3], quad_hi: [f32; 3]| {
        let c = t.map(|i| &cells[i as usize]);
        // Native decoration batches use the owning voxel region, including
        // apron vertices that cross its boundary. A displaced first vertex
        // cannot select that region (paired slope fixture crosses Y=0).
        let domain_origin: [f32; 3] = std::array::from_fn(|axis| {
            let owner = c.iter().map(|k| k.gc[axis]).max().unwrap();
            ((owner >> 4) * 64 + 32) as f32
        });
        // Cells with no solid sample of their own take a neighbour's material.
        let fallback = c.iter().map(|k| k.mat).find(|&m| m != 0).unwrap_or(2);
        let mats = c.map(|k| if k.mat == 0 { fallback } else { k.mat });
        // Hard materials (Studio's "hard" / "hardsoft": Rock, Basalt, Brick…)
        // shade each triangle flat; the rest smooth.
        let (a, b, d) = (glam::Vec3::from(c[0].pos), glam::Vec3::from(c[1].pos), glam::Vec3::from(c[2].pos));
        let face = (b - a).cross(d - a).normalize_or_zero();
        let sh = mats.map(shape_fast);
        // The normal a corner picks its axis (and so its face texture) from
        // : soft the vertex normal, hard the face's, hardsoft the
        // vertex normal while within 0.75 of the face's.
        let axis_normal = |i: usize| {
            let vn = glam::Vec3::from(c[i].nrm);
            if face == glam::Vec3::ZERO || !sh[i].faceted || (sh[i].hardsoft && face.dot(vn) > 0.75) {
                c[i].nrm
            } else {
                face.to_array()
            }
        };
        let ax = [0, 1, 2].map(|i| studio_axis(axis_normal(i), is_cube_fast(mats[i])));
        let pal = [0, 1, 2].map(|i| palette(mats[i], face_of_axis(ax[i])));
        let rnd = [c[0].rand, c[1].rand, c[2].rand];
        for (i, k) in c.iter().enumerate() {
            let q = |f: f32| (f.clamp(-1.0, 1.0) * 127.0).round() as i8;
            let n = if sh[i].faceted && face != glam::Vec3::ZERO {
                face.to_array()
            } else {
                k.nrm
            };
            out.push(TerrainVertex {
                pos: k.pos,
                normal: [q(n[0]), q(n[1]), q(n[2]), i as i8],
                palette: [pal[0], pal[1], pal[2], 0],
                axis: [ax[0], ax[1], ax[2], 0],
                rand: [rnd[0], rnd[1], rnd[2], 0],
                wind_local: if grass_domains { [domain_origin[0], domain_origin[1], domain_origin[2], 0.0] } else { [0.0; 4] },
            });
        }
        if grass_domains {
            // Native 16-voxel decoration regions retain the last owning
            // voxel's triangles in the adjacent region's apron as well.
            // The slope readback contains 32 such domains with distinct seeds.
            // Touching is not crossing: native X/Z fixtures exclude quads
            // whose maximum lies exactly on the neighboring region boundary.
            let owner: [i32; 3] = std::array::from_fn(|axis| c.iter().map(|k| k.gc[axis]).max().unwrap());
            let original: [TerrainVertex; 3] = out[out.len()-3..].try_into().unwrap();
            for mask in 1..8 {
                if (0..3).any(|axis| mask & (1 << axis) != 0 && (owner[axis].rem_euclid(16) != 15 || quad_hi[axis] <= domain_origin[axis] + 32.0)) { continue; }
                for mut vertex in original {
                    for axis in 0..3 { if mask & (1 << axis) != 0 { vertex.wind_local[axis] += 64.0; } }
                    out.push(vertex);
                }
            }
        }
    };
    for pair in tris.chunks_exact(2) {
        let quad_hi = std::array::from_fn(|axis| pair.iter().flatten().map(|&i| cells[i as usize].pos[axis]).fold(f32::NEG_INFINITY, f32::max));
        for t in pair { tri(*t, quad_hi); }
    }
    out
}

/// Terrain.Decoration grass for chunk `key` (round 21, after Studio's Grass
/// VS): blades standing on the chunk's Grass top faces, `length` = the
/// Terrain's GrassLength. Each blade is two triangles (both sides) of
/// terrain vertices flagged in `palette[3]` (1 = base, 2 = tip); a tip's
/// `rand[3]` holds the native displacement × 32 (root .1, tip axis+.1),
/// so the shared color/depth vertex shader sinks both with distance.
pub fn grass_blades(v: &Voxels, key: [i32; 3], length: f32) -> Vec<TerrainVertex> {
    grass_blades_density(v, key, length, 1.0)
}

/// Real blades retain their native allocated slot even when filler copies are omitted.
#[derive(Default)]
pub struct GrassGeometry {
    pub vertices: Vec<TerrainVertex>,
    pub batches: [GrassBatch; 2],
    pub cells: Vec<GrassCell>,
}
#[derive(Default)]
pub struct GrassBatch {
    pub allocated: usize,
    /// (native generated ordinal, first source vertex); each blade has six vertices.
    pub blades: Vec<(usize, usize)>,
}

pub struct GrassCell {
    pub lo: glam::Vec3,
    pub hi: glam::Vec3,
    pub near: bool,
    pub batch: GrassBatch,
}

pub fn grass_blades_density(v: &Voxels, key: [i32; 3], length: f32, density: f32) -> Vec<TerrainVertex> {
    grass_geometry_density(v, key, length, density).vertices
}

pub fn grass_geometry_density(v: &Voxels, key: [i32; 3], length: f32, density: f32) -> GrassGeometry {
    // Optional retained RenderDoc diagnostic: captured post-VS positions,
    // with zero encoded displacement, bypass generation only when requested.
    static CAPTURED_GRASS: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    if let Some(path) = CAPTURED_GRASS.get_or_init(|| std::env::var("RUSTUDIO_CAPTURED_GRASS").ok()) {
        if key != [0, 0, 0] { return GrassGeometry::default(); }
        return GrassGeometry { vertices: std::fs::read(path).expect("captured grass diagnostic")
            .chunks_exact(28)
            .map(|bytes| {
                // Retained captures use the original 28-byte terrain layout.
                let mut vertex: TerrainVertex = bytemuck::Zeroable::zeroed();
                bytemuck::bytes_of_mut(&mut vertex)[..28].copy_from_slice(bytes);
                vertex
            }).collect(), ..Default::default() };
    }

    static COVERAGE_EXPORT: std::sync::OnceLock<Option<std::ffi::OsString>> = std::sync::OnceLock::new();
    let export = COVERAGE_EXPORT.get_or_init(|| std::env::var_os("RUSTUDIO_COVERAGE_EXPORT")).as_ref();
    if export.is_none() && !v.has_mat_near(key, 2) {
        return GrassGeometry::default();
    }
    let mut provenance = std::collections::HashMap::new();
    let mut export_domains = Vec::new();
    let tris = chunk_triangles_impl(v, key, &|_| false, true);
    let grass_top = palette(2, 0);
    let mut out = Vec::new();
    let mut batches: [GrassBatch; 2] = Default::default();
    let mut domains = 0;
    let mut domain_cells = Vec::new();
    let mut blade_domains: [Vec<usize>; 2] = Default::default();
    let mut fillers: [Vec<(usize, usize, usize)>; 2] = Default::default();

    let scale = (crate::mech::GRASS_LENGTH_SCALE_BASE + length * crate::mech::GRASS_LENGTH_SCALE_SLOPE).max(0.0);
    for (ti, t) in tris.chunks_exact(3).enumerate() {
        if t[0].palette[..3].iter().all(|&p| p / 3 != grass_top / 3) {
            continue;
        }
        let (a, b, c) = (glam::Vec3::from(t[0].pos), glam::Vec3::from(t[1].pos), glam::Vec3::from(t[2].pos));
        let n = (b - a).cross(c - a);
        let area = n.length() * 0.5;
        // Decoration producer Studio compares normalized up dot against
        // f32(0.7) ; terrain texture top threshold is separate.
        if area < 1e-4 || n.y / (2.0 * area) < 0.7 {
            continue;
        }
        let first_origin = glam::Vec3::new(t[0].wind_local[0], t[0].wind_local[1], t[0].wind_local[2]);
        let local_first = (a - first_origin).to_array();
        // Retain the existing shade stream independently of material sampling.
        let mut seed = (ti as u32).wrapping_mul(0x9e37_79b9) ^ (key[0] as u32).wrapping_mul(0x85eb_ca6b)
                ^ (key[1] as u32).wrapping_mul(0xc2b2_ae35) ^ (key[2] as u32).wrapping_mul(0x27d4_eb2f);
        if seed == 0 { seed = 0x6d2b_79f5; }
        let mut rnd = || { seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; (seed & 0x00ff_ffff) as f32 / 16_777_216.0 };
        let _ = (rnd(), rnd());
        let indicators = std::array::from_fn(|i| {
            if t[0].palette[i] / 3 == grass_top / 3 { 1.0 } else { 0.0 }
        });
        let weight = crate::grass_stream::material_weight(
            [a.to_array(), b.to_array(), c.to_array()], indicators);
        // Native retains three zero-size records at zero weight. Omit those
        // degenerate triangles instead of normalizing a zero blade plane.
        domain_cells.push(first_origin.to_array().map(|x| (x / 64.0).floor() as i32));
        let domain = domains;
        if export.is_some() { export_domains.push(serde_json::json!({"domain":domain,"triangle":ti,"vertices":[a.to_array(),b.to_array(),c.to_array()],"region":domain_cells[domain],"weight":weight,"area":area})); }
        domains += 1;
        // Terrain queues both batches; the near batch
        // has its own 16-point domain and .85 geometry scale.
        for (samples, size, near) in [
            (crate::mech::GRASS_SAMPLE_POINTS.as_slice(), 1.0, false),
            (crate::mech::GRASS_NEAR_SAMPLE_POINTS.as_slice(), 0.85, true),
        ] {
            let mut stream = crate::grass_stream::Stream::new(local_first);
            let allocated = crate::grass_stream::sample_count(length, density, near);
            let slots = stream.shuffled_slots_small(allocated);
            let batch = &mut batches[usize::from(near)];
            batch.allocated += allocated;
            if weight == 0.0 { continue; }
            let count = ((allocated as f32 * weight).floor() as usize).max(3).min(allocated);
            let blade_scale = (scale * size) * weight;
            for (sample_index, sample) in samples.iter().take(count).enumerate() {
                batch.blades.push((slots[sample_index], out.len()));
                blade_domains[usize::from(near)].push(domain);
                let (u, w) = crate::grass_stream::fold(weight * sample[0] * 0.5 + 0.5, weight * sample[1] * 0.5 + 0.5);
                let p = a + (b - a) * u + (c - a) * w;
                if export.is_some() { provenance.insert(out.len(), (domain, p.to_array())); }
                let origin = first_origin;
                let p = p - origin;
                let (height, width, template) = stream.blade();
                let h = blade_scale * height;
                let (base_axis, tip_axis) = grass_template(template);
                let half_width = blade_scale * width;
                // Native emitter Studio uses the first two vectors of
                // the 60-byte orientation template (1024 entries, seed deadbeef).
                let side = base_axis * half_width;
                let tip = p + tip_axis * h;
                let shade = (rnd() * 255.0) as u8;
                // Captured native POSITION.w: roots=51/512, tips=axis length+.1.
                // Both batches use the same emitter; vertical
                // height leaves regular tips above sloping terrain at full fade.
                let encoded = grass_pack::emit(p.to_array(), base_axis.to_array(), tip_axis.to_array(), half_width, h);
                // Emit one 3-vertex triangle per blade; the dedicated grass
                // pipeline uses `cull_mode: None` and flips normals on back
                // faces (matching native Studio's single-sided 3-vert blades).
                let face = (side * 2.0).cross(tip - p).normalize();
                let vert = |index: usize, corner: i8, flag: u8| {
                    let pos = glam::Vec3::from_array(encoded[index][..3].try_into().unwrap()) + origin;
                    TerrainVertex {
                    pos: pos.to_array(),
                    wind_local: [pos.x - (key[0] * 128) as f32, pos.z - (key[2] * 128) as f32, scale, encoded[index][3]],
                    normal: [(face.x * 127.0).round() as i8, (face.y * 127.0).round() as i8, (face.z * 127.0).round() as i8, corner],
                    palette: [grass_top, grass_top, grass_top, flag],
                    axis: [8, 8, 8, u8::from(near)],
                    rand: [shade, shade, shade, 0],
                }};
                out.extend_from_slice(&[vert(0, 0, 1), vert(1, 1, 1), vert(2, 2, 2)]);
            }
            if count > 0 {
                for &slot in &slots[count..] {
                    fillers[usize::from(near)].push((domain, slot, out.len() - 3));
                }
            }
        }
    }
    for (batch, ids) in batches.iter_mut().zip(blade_domains) {
        for ((slot, _), domain) in batch.blades.iter_mut().zip(ids) {
            *slot = *slot * domains + domain;
        }
        batch.blades.sort_unstable_by_key(|blade| blade.0);
    }
    let mut cells = Vec::new();
    if domains > 0 {
        let mut region_map: std::collections::BTreeMap<[i32; 3], usize> = std::collections::BTreeMap::new();
        for &rk in &domain_cells {
            region_map.entry(rk).or_insert(0);
        }
        let mut region_keys: Vec<[i32; 3]> = Vec::with_capacity(region_map.len());
        for (idx, (&rk, slot)) in region_map.iter_mut().enumerate() {
            *slot = idx;
            region_keys.push(rk);
        }
        let num_regions = region_keys.len();
        let mut region_counts = vec![0usize; num_regions];
        let mut domain_region = Vec::with_capacity(domains);
        let mut domain_local = Vec::with_capacity(domains);
        for &rk in &domain_cells {
            let r = region_map[&rk];
            let local = region_counts[r];
            region_counts[r] = local + 1;
            domain_region.push(r);
            domain_local.push(local);
        }
        let mut region_ranks: Vec<Vec<usize>> = Vec::with_capacity(num_regions);
        for (r, &rk) in region_keys.iter().enumerate() {
            let count = region_counts[r];
            // Producer reference shuffles each region's packed domains
            // after traversal, seeded by the integer region hash.
            let seed = (rk[0] as u32).wrapping_mul(0x466f45d)
                ^ (rk[1] as u32).wrapping_mul(0x127409f)
                ^ (rk[2] as u32).wrapping_mul(0x4f9ffb7);
            let order = crate::grass_stream::Stream::from_seed(seed as u64).shuffled_slots_small(count);
            let mut rank = vec![0usize; count];
            for (ordinal, &original) in order.iter().enumerate() {
                rank[original] = ordinal;
            }
            region_ranks.push(rank);
        }
        cells.reserve(num_regions * 2);
        for (r, &rk) in region_keys.iter().enumerate() {
            let count = region_counts[r];
            // Native draw caller receives the owning 64-stud cell expanded by
            // four studs, independently of occupied domains and residency.
            let origin = glam::Vec3::from_array(rk.map(|v| v as f32 * 64.0));
            let lo = origin - glam::Vec3::splat(4.0);
            let hi = origin + glam::Vec3::splat(68.0);
            for (near, batch) in batches.iter().enumerate() {
                let allocated = batch.allocated / domains * count;
                let cap = allocated.min(batch.blades.len() + fillers[near].len());
                cells.push(GrassCell {
                    lo,
                    hi,
                    near: near != 0,
                    batch: GrassBatch {
                        allocated,
                        blades: Vec::with_capacity(cap),
                    },
                });
            }
        }
        for (near, batch) in batches.iter().enumerate() {
            for &(ordinal, first) in &batch.blades {
                let d = ordinal % domains;
                let r = domain_region[d];
                let count = region_counts[r];
                let rank_d = region_ranks[r][domain_local[d]];
                cells[r * 2 + near]
                    .batch
                    .blades
                    .push((ordinal / domains * count + rank_d, first));
            }
            // Native copies the last generated blade into unused shuffled
            // slots. Preserve these in the resident upload: the original can
            // lie beyond the selected prefix while its filler lies inside.
            for &(d, slot, first) in &fillers[near] {
                let r = domain_region[d];
                let count = region_counts[r];
                let rank_d = region_ranks[r][domain_local[d]];
                cells[r * 2 + near]
                    .batch
                    .blades
                    .push((slot * count + rank_d, first));
            }
        }
        for cell in &mut cells {
            cell.batch.blades.sort_unstable_by_key(|blade| blade.0);
        }
    }
    if let Some(dir) = export {
        use std::io::Write;
        let path = std::path::Path::new(dir).join(format!("chunk_{}_{}_{}.jsonl",key[0],key[1],key[2]));
        let mut f = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
        for d in export_domains { writeln!(f,"{}",serde_json::json!({"kind":"domain","storage":key,"data":d})).unwrap(); }
        for cell in &cells {
            let camera=glam::Vec3::new(-12.0,155.0,210.0);
            let distance=camera.distance(camera.clamp(cell.lo,cell.hi));
            let factor=(2.0/(1.0+distance.min(crate::mech::GRASS_RADIUS)/crate::mech::GRASS_RADIUS)-1.0).clamp(0.0,1.0);
            let group=if cell.near {3} else {1};
            let limit=((cell.batch.allocated/group) as f32*factor).trunc() as usize*group;
            for &(ordinal,first) in &cell.batch.blades {
                let (domain,root)=provenance[&first];
                // Identify real slots by their pre-region shuffled slot, independent of domain permutation.
                let slot=ordinal/(cell.batch.allocated / crate::grass_stream::sample_count(length,density,cell.near)).max(1);
                let filler=!batches[usize::from(cell.near)].blades.iter().any(|&(o,f)| f==first && o/domains==slot);
                writeln!(f,"{}",serde_json::json!({"kind":"blade","storage":key,"domain":domain,"root":root,"region":domain_cells[domain],"near":cell.near,"ordinal":ordinal,"allocated":cell.batch.allocated,"limit":limit,"selected":ordinal<limit,"filler":filler})).unwrap();
            }
        }
    }
    GrassGeometry { vertices: out, batches, cells }
}

/// Whether chunk `key` has Grass on its top faces (decoration candidates).
pub fn chunk_has_grass_top(verts: &[TerrainVertex]) -> bool {
    let g = palette(2, 0);
    verts.chunks_exact(3).any(|t| t[0].palette[..3].iter().any(|&p| p / 3 == g / 3))
}

/// The chunks a render must re-mesh after `old` became `new`: those whose
/// voxels changed and their neighbours (a chunk's surface reads one voxel
/// past its border), or every one when there was no old grid.
/// The render chunks to re-mesh after an edit inside the voxel box
/// `lo..=hi`: the chunks it touches (one voxel out) and their neighbours.
fn chunk_has_any_solid(c: &Chunk) -> bool {
    if !c.has_solid() {
        return false;
    }
    c.layers.iter().any(|l| match l {
        Layer::Same(m, _, _) => *m != 0 && *m != WATER,
        Layer::Mixed(m) => m.mat.iter().any(|&v| v != 0 && v != WATER),
    })
}

/// Whether two chunks (a missing one being all Air) differ in their solid
/// (non-water) voxels: material and occupancy, layer by layer.
fn solid_differs(a: Option<&Chunk>, b: Option<&Chunk>) -> bool {
    match (a, b) {
        (None, None) => false,
        (Some(c), None) | (None, Some(c)) => chunk_has_any_solid(c),
        (Some(a), Some(b)) => {
            if !a.has_solid() && !b.has_solid() {
                return false;
            }
            (0..CS).any(|y| match (&a.layers[y], &b.layers[y]) {
                (Layer::Same(ma, oa, _), Layer::Same(mb, ob, _)) => {
                    let sa = if *ma != 0 && *ma != WATER { (*ma, *oa) } else { (0, 0) };
                    let sb = if *mb != 0 && *mb != WATER { (*mb, *ob) } else { (0, 0) };
                    sa != sb
                }
                _ => {
                    let ((am, ao, _), (bm, bo, _)) = (a.layer(y), b.layer(y));
                    if am == bm && ao == bo {
                        return false;
                    }
                    let solid = |m: u8, o: u8| if m != 0 && m != WATER { (m, o) } else { (0, 0) };
                    (0..LAYER).any(|i| solid(am[i], ao[i]) != solid(bm[i], bo[i]))
                }
            })
        }
    }
}

pub fn dirty_box(lo: [i32; 3], hi: [i32; 3]) -> Vec<[i32; 3]> {
    let a = chunk_key(lo.map(|c| c - 1));
    let b = chunk_key(hi.map(|c| c + 1));
    let mut v = Vec::new();
    for z in a[2] - 1..=b[2] + 1 {
        for y in a[1] - 1..=b[1] + 1 {
            for x in a[0] - 1..=b[0] + 1 {
                v.push([x, y, z]);
            }
        }
    }
    v
}

/// Terrain at coarser levels of detail, drawn where the full-detail voxels
/// aren't there (a streaming game's distant terrain) and never collided
/// with: Roblox builds terrain collision from level 0 only, and a level's
/// read never falls back to a coarser one [verified: matches Roblox; a
/// level's missing cells are filled from the finer level, downsampled].
///
/// Each level is a grid of cells 2^level voxels a side, stored as voxels
/// (cell `c` covers voxels `c << level ..`), and meshed as one: its
/// triangles scaled by 2^level.
#[derive(Default)]
pub struct LodTerrain {
    pub levels: std::collections::BTreeMap<u8, Voxels>,
    /// Each level's chunks (of cells) to mesh again.
    pub dirty: std::collections::BTreeSet<(u8, [i32; 3])>,
}

impl LodTerrain {
    /// Writes cells of `level` as `Voxels::set_raw_many` does, marking the
    /// chunks of the cells that change and those beside them (whose
    /// surfaces read them) to be meshed again.
    pub fn write(&mut self, level: u8, cells: Vec<([i32; 3], (u8, u8, u16))>) {
        let grid = self.levels.entry(level).or_insert_with(Voxels::empty);
        let keys = grid.write_raw_cells(cells);
        for k in keys {
            for d in 0..27 {
                self.dirty.insert((level, [k[0] + d % 3 - 1, k[1] + d / 3 % 3 - 1, k[2] + d / 9 - 1]));
            }
        }
    }

    /// The dirty chunks' surfaces in world studs, each with its level; the
    /// dirty set empties.
    pub fn take_meshes(&mut self, cube: &(dyn Fn(u8) -> bool + Sync)) -> Vec<LodMesh> {
        let mut out = Vec::new();
        let dirty = std::mem::take(&mut self.dirty);
        for (&level, grid) in &self.levels {
            let keys: Vec<[i32; 3]> = dirty.iter().filter(|(l, _)| *l == level).map(|(_, k)| *k).collect();
            let scale = (1u32 << level) as f32;
            let solids = chunk_triangles_many(grid, &keys, cube);
            let waters = chunk_water_meshes_many(grid, &keys);
            for ((key, mut solid), mut water) in keys.iter().zip(solids).zip(waters) {
                for v in &mut solid {
                    v.pos = v.pos.map(|p| p * scale);
                }
                for p in water.iter_mut().flat_map(|m| m.positions.iter_mut()) {
                    // (the surface sits WATER_RAY_DROP below its cells at any scale)
                    *p = [p[0] * scale, (p[1] + WATER_RAY_DROP) * scale - WATER_RAY_DROP, p[2] * scale];
                }
                out.push(LodMesh { level, key: *key, solid, water });
            }
        }
        out
    }
}

/// One chunk of a coarse terrain level, meshed (`LodTerrain::take_meshes`):
/// empty and None where it has no surface.
pub struct LodMesh {
    pub level: u8,
    pub key: [i32; 3],
    pub solid: Vec<TerrainVertex>,
    pub water: Option<MaterialMesh>,
}

/// Runs `make` for each item in `items`, preserving order, across up to eight
/// persistent worker threads (single-threaded when `items.len() <= 1`, on
/// wasm32, or when called re-entrantly from a worker thread).
#[cfg(not(target_arch = "wasm32"))]
fn per_item<I: Sync, T: Send>(items: &[I], make: impl Fn(&I) -> T + Sync) -> Vec<T> {
    pool::per_item(items, make)
}

#[cfg(target_arch = "wasm32")]
fn per_item<I: Sync, T: Send>(items: &[I], make: impl Fn(&I) -> T + Sync) -> Vec<T> {
    items.iter().map(make).collect()
}

/// Returns `Some((mat, occ))` if chunk `ch` has a uniform layer `ly` with no
/// shoreline water (an absent chunk is uniform Air `(0, 0)`).
#[inline]
fn uniform_layer_val(ch: Option<&Chunk>, ly: usize) -> Option<(u8, u8)> {
    match ch {
        None => Some((0, 0)),
        Some(c) => match c.layers[ly] {
            Layer::Same(m, o, 0) => Some((m, o)),
            _ => None,
        },
    }
}

/// Emits one horizontal water quad spanning `[x0..x1] x [z0..z1]` (world studs)
/// at exact `y_world`, matching `chunk_water_mesh_with`'s winding and corner
/// `cell_rand` convention.
#[allow(clippy::too_many_arguments)]
fn push_flat_water_quad(
    x0: f32,
    x1: f32,
    z0: f32,
    z1: f32,
    y_world: f32,
    vx0: i32,
    vx1: i32,
    vy: i32,
    vz0: i32,
    vz1: i32,
    up: bool,
    positions: &mut Vec<[f32; 3]>,
    normals: &mut Vec<[f32; 3]>,
    rand: &mut Vec<u8>,
    indices: &mut Vec<u32>,
) {
    let nrm = [0.0, if up { 1.0 } else { -1.0 }, 0.0];
    let base = positions.len() as u32;
    // Matches `axis == 1` (`u = Z`, `w = X`): c00=(x1,z1), c10=(x1,z0), c11=(x0,z0), c01=(x0,z1).
    let pts = [
        ([x1, y_world, z1], [vx1, vy, vz1]),
        ([x1, y_world, z0], [vx1, vy, vz0]),
        ([x0, y_world, z0], [vx0, vy, vz0]),
        ([x0, y_world, z1], [vx0, vy, vz1]),
    ];
    for (p, gc) in pts {
        positions.push(p);
        normals.push(nrm);
        rand.push(cell_rand(gc));
    }
    let q4 = if up {
        [base, base + 1, base + 2, base + 3]
    } else {
        [base, base + 3, base + 2, base + 1]
    };
    indices.extend_from_slice(&[q4[0], q4[1], q4[3], q4[1], q4[2], q4[3]]);
}

/// Ultra-fast path for a uniform flat water chunk: when `key` and its 3×3
/// horizontal neighborhood (plus the vertical 3-voxel water apron) consist
/// solely of matching `Layer::Same(Air | Water, occ, 0)` layers, each flat
/// water-to-air interface collapses to a single quad at the exact LOD-0 height.
fn try_append_uniform_water_chunk(
    v: &Voxels,
    key: [i32; 3],
    positions: &mut Vec<[f32; 3]>,
    normals: &mut Vec<[f32; 3]>,
    rand: &mut Vec<u8>,
    indices: &mut Vec<u32>,
) -> bool {
    let center = v.chunks.get(&key);
    let mut mid_layers = [(0u8, 0u8); CS];
    for (ly, slot) in mid_layers.iter_mut().enumerate() {
        let Some((m, o)) = uniform_layer_val(center, ly) else {
            return false;
        };
        if m != 0 && m != WATER {
            return false;
        }
        *slot = (m, o);
    }

    let mut nbrs = [None; 27];
    for dz in -1..=1 {
        for dy in -1..=1 {
            for dx in -1..=1 {
                let i = (dx + 1) as usize + 3 * ((dy + 1) as usize + 3 * (dz + 1) as usize);
                nbrs[i] = v.chunks.get(&[key[0] + dx, key[1] + dy, key[2] + dz]);
            }
        }
    }
    let nbr = |dx: i32, dy: i32, dz: i32| -> Option<&Chunk> {
        nbrs[(dx + 1) as usize + 3 * ((dy + 1) as usize + 3 * (dz + 1) as usize)]
    };

    // Check 3x3 horizontal neighbors at dy == 0 match `mid_layers`.
    for dz in -1..=1 {
        for dx in -1..=1 {
            if dx == 0 && dz == 0 {
                continue;
            }
            let ch = nbr(dx, 0, dz);
            for (ly, &expected) in mid_layers.iter().enumerate() {
                if uniform_layer_val(ch, ly) != Some(expected) {
                    return false;
                }
            }
        }
    }

    // Check dy == -1 apron (layers CS-3..CS) is uniform Air/Water across all 3x3 neighbors.
    for ly in (CS - 3)..CS {
        let Some((m, o)) = uniform_layer_val(nbr(0, -1, 0), ly) else {
            return false;
        };
        if m != 0 && m != WATER {
            return false;
        }
        for dz in -1..=1 {
            for dx in -1..=1 {
                if uniform_layer_val(nbr(dx, -1, dz), ly) != Some((m, o)) {
                    return false;
                }
            }
        }
    }

    // Check dy == +1 apron (layers 0..4) is uniform Air/Water across all 3x3 neighbors.
    let mut top0 = (0u8, 0u8);
    for ly in 0..4 {
        let Some((m, o)) = uniform_layer_val(nbr(0, 1, 0), ly) else {
            return false;
        };
        if m != 0 && m != WATER {
            return false;
        }
        if ly == 0 {
            top0 = (m, o);
        }
        for dz in -1..=1 {
            for dx in -1..=1 {
                if uniform_layer_val(nbr(dx, 1, dz), ly) != Some((m, o)) {
                    return false;
                }
            }
        }
    }

    let vx_base = key[0] << CHUNK_SHIFT;
    let vy_base = key[1] << CHUNK_SHIFT;
    let vz_base = key[2] << CHUNK_SHIFT;
    let x0 = vx_base as f32 * VOXEL;
    let x1 = (vx_base + CS as i32) as f32 * VOXEL;
    let z0 = vz_base as f32 * VOXEL;
    let z1 = (vz_base + CS as i32) as f32 * VOXEL;

    for y in 0..CS {
        let (m_a, o_a) = mid_layers[y];
        let (m_b, o_b) = if y + 1 < CS { mid_layers[y + 1] } else { top0 };
        let a_in = m_a == WATER;
        let b_in = m_b == WATER;
        if a_in == b_in {
            continue;
        }
        let vy = vy_base + y as i32;
        let frac = if a_in {
            occupancy_from_byte(o_a)
        } else {
            1.0 - occupancy_from_byte(o_b)
        };
        let y_world = ((vy as f64 + frac as f64 + 0.5) * VOXEL as f64) as f32 - WATER_RAY_DROP;
        push_flat_water_quad(
            x0,
            x1,
            z0,
            z1,
            y_world,
            vx_base - 1,
            vx_base + CS as i32 - 1,
            vy,
            vz_base - 1,
            vz_base + CS as i32 - 1,
            a_in,
            positions,
            normals,
            rand,
            indices,
        );
    }
    true
}

/// Greedy-merged water mesher for a distant mixed/shoreline chunk: keeps curved
/// shoreline & vertical quads exact while collapsing flat horizontal water
/// regions into maximal 2D rectangles at the exact LOD-0 height.
fn append_greedy_water_chunk(
    sc: &mut SingleFieldScratch,
    v: &Voxels,
    key: [i32; 3],
    positions: &mut Vec<[f32; 3]>,
    normals: &mut Vec<[f32; 3]>,
    rand: &mut Vec<u8>,
    indices: &mut Vec<u32>,
) {
    if !sc.grid.fill_water(v, key) {
        return;
    }
    sc.reset();
    let gen = sc.gen;
    let g = &sc.grid;
    let cell_gen = &mut sc.cell_gen;
    let cell_id = &mut sc.cell_id;

    // Cache evaluated cell vertices locally so interior vertices of merged flat
    // quads are never pushed into the final output buffers.
    struct LocalCells {
        pos: Vec<[f32; 3]>,
        nrm: Vec<[f32; 3]>,
        gc: Vec<[i32; 3]>,
        out: Vec<u32>,
    }
    let mut local = LocalCells {
        pos: Vec::new(),
        nrm: Vec::new(),
        gc: Vec::new(),
        out: Vec::new(),
    };

    let eval_cell = |c: [usize; 3],
                     local: &mut LocalCells,
                     cell_gen: &mut [u32],
                     cell_id: &mut [u32]|
     -> usize {
        let ci = cidx(c);
        if cell_gen[ci] == gen {
            return cell_id[ci] as usize;
        }
        let (mut pos, nrm) = g.cell_vertex(1, c, key);
        pos[1] -= WATER_RAY_DROP;
        let gc = [0, 1, 2].map(|k| (key[k] << CHUNK_SHIFT) + c[k] as i32 - 1);
        let id = local.pos.len();
        local.pos.push(pos);
        local.nrm.push(nrm);
        local.gc.push(gc);
        local.out.push(u32::MAX);
        cell_gen[ci] = gen;
        cell_id[ci] = id as u32;
        id
    };

    let vx_base = key[0] << CHUNK_SHIFT;
    let vy_base = key[1] << CHUNK_SHIFT;
    let vz_base = key[2] << CHUNK_SHIFT;

    // Flat horizontal quads keyed by (y in 0..CS, up: bool) -> 32x32 grid of quantized y_bits.
    let mut flat_slices: Vec<(usize, bool, [Option<u32>; CS * CS])> = Vec::new();
    let mut slice_idx = [[usize::MAX; CS]; 2];

    let y_skip: [bool; CS + 1] = std::array::from_fn(|y| {
        if y == 0 {
            true
        } else {
            (!g.y_water_has_kind1[y] && !g.y_water_has_kind1[y + 1])
                || (!g.y_water_has_kind0[y] && !g.y_water_has_kind0[y + 1])
        }
    });

    for z in 1..=CS {
        for y in 1..=CS {
            if y_skip[y] {
                continue;
            }
            for x in 1..=CS {
                let p = pidx(x, y, z);
                let a_in = g.water[p] >= ISO;
                for axis in 0..3 {
                    let q = p + STRIDE[axis];
                    if !matches!((g.water_kind[p], g.water_kind[q]), (0, 1) | (1, 0)) {
                        continue;
                    }
                    if (g.water[q] >= ISO) == a_in {
                        continue;
                    }
                    let (u, w) = ((axis + 1) % 3, (axis + 2) % 3);
                    let c00 = [x, y, z];
                    let mut c10 = c00;
                    c10[u] -= 1;
                    let mut c01 = c00;
                    c01[w] -= 1;
                    let mut c11 = c10;
                    c11[w] -= 1;
                    let lids = [
                        eval_cell(c00, &mut local, cell_gen, cell_id),
                        eval_cell(c10, &mut local, cell_gen, cell_id),
                        eval_cell(c11, &mut local, cell_gen, cell_id),
                        eval_cell(c01, &mut local, cell_gen, cell_id),
                    ];

                    if axis == 1 {
                        let expected_ny = if a_in { 1.0f32 } else { -1.0f32 };
                        let y0 = local.pos[lids[0]][1];
                        let ex_hi = (vx_base + x as i32) as f32 * VOXEL;
                        let ex_lo = (vx_base + x as i32 - 1) as f32 * VOXEL;
                        let ez_hi = (vz_base + z as i32) as f32 * VOXEL;
                        let ez_lo = (vz_base + z as i32 - 1) as f32 * VOXEL;
                        let is_flat = lids.iter().all(|&id| {
                            let n = local.nrm[id];
                            let pos = local.pos[id];
                            (n[1] - expected_ny).abs() < 1e-4
                                && n[0].abs() < 1e-4
                                && n[2].abs() < 1e-4
                                && (pos[1] - y0).abs() < 1e-4
                        }) && (local.pos[lids[0]][0] - ex_hi).abs() < 1e-4
                            && (local.pos[lids[0]][2] - ez_hi).abs() < 1e-4
                            && (local.pos[lids[1]][0] - ex_hi).abs() < 1e-4
                            && (local.pos[lids[1]][2] - ez_lo).abs() < 1e-4
                            && (local.pos[lids[2]][0] - ex_lo).abs() < 1e-4
                            && (local.pos[lids[2]][2] - ez_lo).abs() < 1e-4
                            && (local.pos[lids[3]][0] - ex_lo).abs() < 1e-4
                            && (local.pos[lids[3]][2] - ez_hi).abs() < 1e-4;
                        if is_flat {
                            let dir = usize::from(a_in);
                            let si = if slice_idx[dir][y - 1] == usize::MAX {
                                let ni = flat_slices.len();
                                flat_slices.push((y - 1, a_in, [None; CS * CS]));
                                slice_idx[dir][y - 1] = ni;
                                ni
                            } else {
                                slice_idx[dir][y - 1]
                            };
                            // Quantize Y to 1/1024 stud so identical flat planes share exact keys.
                            let y_q = (y0 * 1024.0).round() as i32 as u32;
                            flat_slices[si].2[(z - 1) * CS + (x - 1)] = Some(y_q);
                            continue;
                        }
                    }

                    let mut ids = [0u32; 4];
                    for (slot, lid) in ids.iter_mut().zip(lids) {
                        let out_id = if local.out[lid] != u32::MAX {
                            local.out[lid]
                        } else {
                            let ni = positions.len() as u32;
                            positions.push(local.pos[lid]);
                            normals.push(local.nrm[lid]);
                            rand.push(cell_rand(local.gc[lid]));
                            local.out[lid] = ni;
                            ni
                        };
                        *slot = out_id;
                    }
                    let q4 = if a_in {
                        ids
                    } else {
                        [ids[0], ids[3], ids[2], ids[1]]
                    };
                    indices.extend_from_slice(&[q4[0], q4[1], q4[3], q4[1], q4[2], q4[3]]);
                }
            }
        }
    }

    // 2D greedy rectangle merge on each flat horizontal water slice.
    for (ly, up, mut grid) in flat_slices {
        let vy = vy_base + ly as i32;
        for z0 in 0..CS {
            for x0 in 0..CS {
                let Some(y_q) = grid[z0 * CS + x0] else {
                    continue;
                };
                let mut x1 = x0 + 1;
                while x1 < CS && grid[z0 * CS + x1] == Some(y_q) {
                    x1 += 1;
                }
                let mut z1 = z0 + 1;
                'grow_z: while z1 < CS {
                    for x in x0..x1 {
                        if grid[z1 * CS + x] != Some(y_q) {
                            break 'grow_z;
                        }
                    }
                    z1 += 1;
                }
                for z in z0..z1 {
                    for x in x0..x1 {
                        grid[z * CS + x] = None;
                    }
                }
                let y_world = (y_q as i32) as f32 / 1024.0;
                push_flat_water_quad(
                    (vx_base + x0 as i32) as f32 * VOXEL,
                    (vx_base + x1 as i32) as f32 * VOXEL,
                    (vz_base + z0 as i32) as f32 * VOXEL,
                    (vz_base + z1 as i32) as f32 * VOXEL,
                    y_world,
                    vx_base + x0 as i32 - 1,
                    vx_base + x1 as i32 - 1,
                    vy,
                    vz_base + z0 as i32 - 1,
                    vz_base + z1 as i32 - 1,
                    up,
                    positions,
                    normals,
                    rand,
                    indices,
                );
            }
        }
    }
}

/// Meshes one distant water macro-tile (all uncovered chunk keys `keys`) into a
/// single batched `MaterialMesh` using the uniform-layer fast path and 2D greedy
/// flat-water merging. Preserves exact water surface height and shoreline shape
/// while cutting flat ocean memory & triangles by ~1000×.
pub fn distant_water_tile_mesh(v: &Voxels, keys: &[[i32; 3]]) -> Option<MaterialMesh> {
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut rand = Vec::new();
    let mut indices = Vec::new();
    for &key in keys {
        if !v.has_water_near(key) {
            continue;
        }
        if try_append_uniform_water_chunk(
            v,
            key,
            &mut positions,
            &mut normals,
            &mut rand,
            &mut indices,
        ) {
            continue;
        }
        WATER_SCRATCH.with(|cell| {
            let mut sc = cell.borrow_mut();
            append_greedy_water_chunk(
                &mut sc,
                v,
                key,
                &mut positions,
                &mut normals,
                &mut rand,
                &mut indices,
            );
        });
    }
    if indices.is_empty() {
        return None;
    }
    Some(MaterialMesh {
        material: WATER,
        positions,
        normals,
        rand,
        indices,
    })
}

/// `distant_water_tile_mesh` for each tile's chunk list, in order, across up to
/// eight worker threads.
pub fn distant_water_tiles_many(v: &Voxels, tiles: &[Vec<[i32; 3]>]) -> Vec<Option<MaterialMesh>> {
    per_item(tiles, |keys| distant_water_tile_mesh(v, keys))
}

/// Emits one flat horizontal solid terrain quad (6 `TerrainVertex`es) at exact
/// `y_world`, matching `chunk_triangles_with`'s winding and palette encoding.
#[allow(clippy::too_many_arguments)]
fn push_flat_solid_quad(
    x0: f32,
    x1: f32,
    z0: f32,
    z1: f32,
    y_world: f32,
    vx0: i32,
    vx1: i32,
    vy: i32,
    vz0: i32,
    vz1: i32,
    mat: u8,
    up: bool,
    cube: &dyn Fn(u8) -> bool,
    out: &mut Vec<TerrainVertex>,
) {
    let nrm = [0.0, if up { 1.0 } else { -1.0 }, 0.0];
    let qn = [0i8, if up { 127 } else { -127 }, 0i8];
    let ax = studio_axis(nrm, cube(mat));
    let pal = palette(mat, face_of_axis(ax));
    let pts = [
        ([x1, y_world, z1], cell_rand([vx1, vy, vz1])),
        ([x1, y_world, z0], cell_rand([vx1, vy, vz0])),
        ([x0, y_world, z0], cell_rand([vx0, vy, vz0])),
        ([x0, y_world, z1], cell_rand([vx0, vy, vz1])),
    ];
    let q4 = if up { [0usize, 1, 2, 3] } else { [0, 3, 2, 1] };
    let tris = [[q4[0], q4[1], q4[3]], [q4[3], q4[1], q4[2]]];
    for tri in tris {
        let r = [pts[tri[0]].1, pts[tri[1]].1, pts[tri[2]].1, 0];
        for (i, &vi) in tri.iter().enumerate() {
            out.push(TerrainVertex {
                pos: pts[vi].0,
                normal: [qn[0], qn[1], qn[2], i as i8],
                palette: [pal, pal, pal, 0],
                axis: [ax, ax, ax, 0],
                rand: r,
                wind_local: [0.0; 4],
            });
        }
    }
}

/// Fast path for a uniform flat solid chunk (e.g. flat seabed or baseplate).
fn try_append_uniform_solid_chunk(
    v: &Voxels,
    key: [i32; 3],
    cube: &dyn Fn(u8) -> bool,
    out: &mut Vec<TerrainVertex>,
) -> bool {
    let center = v.chunks.get(&key);
    let mut mid_layers = [(0u8, 0u8); CS];
    for (ly, slot) in mid_layers.iter_mut().enumerate() {
        let Some(val) = uniform_layer_val(center, ly) else {
            return false;
        };
        *slot = val;
    }

    let mut nbrs = [None; 27];
    for dz in -1..=1 {
        for dy in -1..=1 {
            for dx in -1..=1 {
                let i = (dx + 1) as usize + 3 * ((dy + 1) as usize + 3 * (dz + 1) as usize);
                nbrs[i] = v.chunks.get(&[key[0] + dx, key[1] + dy, key[2] + dz]);
            }
        }
    }
    let nbr = |dx: i32, dy: i32, dz: i32| -> Option<&Chunk> {
        nbrs[(dx + 1) as usize + 3 * ((dy + 1) as usize + 3 * (dz + 1) as usize)]
    };

    for dz in -1..=1 {
        for dx in -1..=1 {
            if dx == 0 && dz == 0 {
                continue;
            }
            let ch = nbr(dx, 0, dz);
            for (ly, &expected) in mid_layers.iter().enumerate() {
                if uniform_layer_val(ch, ly) != Some(expected) {
                    return false;
                }
            }
        }
    }

    let Some(bot_last) = uniform_layer_val(nbr(0, -1, 0), CS - 1) else {
        return false;
    };
    for dz in -1..=1 {
        for dx in -1..=1 {
            if uniform_layer_val(nbr(dx, -1, dz), CS - 1) != Some(bot_last) {
                return false;
            }
        }
    }

    let mut top_layers = [(0u8, 0u8); 2];
    for (ly, slot) in top_layers.iter_mut().enumerate() {
        let Some(val) = uniform_layer_val(nbr(0, 1, 0), ly) else {
            return false;
        };
        *slot = val;
        for dz in -1..=1 {
            for dx in -1..=1 {
                if uniform_layer_val(nbr(dx, 1, dz), ly) != Some(val) {
                    return false;
                }
            }
        }
    }

    let vx_base = key[0] << CHUNK_SHIFT;
    let vy_base = key[1] << CHUNK_SHIFT;
    let vz_base = key[2] << CHUNK_SHIFT;
    let x0 = vx_base as f32 * VOXEL;
    let x1 = (vx_base + CS as i32) as f32 * VOXEL;
    let z0 = vz_base as f32 * VOXEL;
    let z1 = (vz_base + CS as i32) as f32 * VOXEL;

    for y in 0..CS {
        let (m_a, o_a) = mid_layers[y];
        let (m_b, o_b) = if y + 1 < CS { mid_layers[y + 1] } else { top_layers[0] };
        let a_in = m_a > WATER;
        let b_in = m_b > WATER;
        if a_in == b_in {
            continue;
        }
        let vy = vy_base + y as i32;
        let (mat, frac) = if a_in {
            (m_a, occupancy_from_byte(o_a))
        } else {
            (m_b, 1.0 - occupancy_from_byte(o_b))
        };
        let y_world = ((vy as f64 + frac as f64 + 0.5) * VOXEL as f64) as f32;
        push_flat_solid_quad(
            x0,
            x1,
            z0,
            z1,
            y_world,
            vx_base - 1,
            vx_base + CS as i32 - 1,
            vy,
            vz_base - 1,
            vz_base + CS as i32 - 1,
            mat,
            a_in,
            cube,
            out,
        );
    }
    true
}

/// Downsamples a `step x step x step` voxel block inside chunk `ch` into a
/// single surface-preserving coarse solid density and dominant material.
fn downsample_solid_block(
    ch: &Chunk,
    ox: usize,
    oy: usize,
    oz: usize,
    step: usize,
) -> (f32, u8) {
    // Fast path: all `step` Y-layers in this block are the same uniform `Layer::Same`.
    if let Layer::Same(m0, o0, _) = ch.layers[oy] {
        let mut all_same = true;
        for dy in 1..step {
            match ch.layers[oy + dy] {
                Layer::Same(m, o, _) if m == m0 && o == o0 => {}
                _ => {
                    all_same = false;
                    break;
                }
            }
        }
        if all_same {
            if m0 <= WATER {
                return (0.0, 0);
            }
            return (0.5 + 0.5 * occupancy_from_byte(o0), m0);
        }
    }

    let mut sum_occ = 0.0f32;
    let mut small: [(u8, f32); 4] = [(0, 0.0); 4];
    let mut n_small = 0usize;
    let mut overflow: Option<[f32; MATERIAL_SLOTS]> = None;
    let inv_vol = 1.0 / (step * step * step) as f32;
    let slice_area = (step * step) as f32;

    let mut add_weight = |m: u8, w: f32| {
        if (m as usize) >= MATERIAL_SLOTS {
            return;
        }
        if let Some(arr) = overflow.as_mut() {
            arr[m as usize] += w;
            return;
        }
        for e in &mut small[..n_small] {
            if e.0 == m {
                e.1 += w;
                return;
            }
        }
        if n_small < small.len() {
            small[n_small] = (m, w);
            n_small += 1;
        } else {
            let mut arr = [0.0f32; MATERIAL_SLOTS];
            for &(sm, sw) in &small {
                arr[sm as usize] += sw;
            }
            arr[m as usize] += w;
            overflow = Some(arr);
        }
    };

    for dy in 0..step {
        match &ch.layers[oy + dy] {
            Layer::Same(m, o, _) => {
                if *m > WATER {
                    let w = occupancy_from_byte(*o) * slice_area;
                    sum_occ += w;
                    add_weight(*m, w);
                }
            }
            Layer::Mixed(l) => {
                for dz in 0..step {
                    let row = (oz + dz) * CS + ox;
                    for dx in 0..step {
                        let m = l.mat[row + dx];
                        if m > WATER {
                            let w = occupancy_from_byte(l.occ[row + dx]);
                            sum_occ += w;
                            add_weight(m, w);
                        }
                    }
                }
            }
        }
    }

    if sum_occ <= 0.0 {
        return (0.0, 0);
    }
    let mut best_m = 2u8;
    let mut best_w = 0.0f32;
    if let Some(mat_weights) = overflow {
        for (m, &w) in mat_weights.iter().enumerate().skip(2) {
            if w > best_w {
                best_w = w;
                best_m = m as u8;
            }
        }
    } else {
        for &(m, w) in &small[..n_small] {
            if w > best_w || (w == best_w && m < best_m) {
                best_w = w;
                best_m = m;
            }
        }
    }
    let occ = (sum_occ * inv_vol).clamp(1.0 / 256.0, 1.0);
    (0.5 + 0.5 * occ, best_m)
}

/// Coarse surface-nets solid mesher for a distant mixed/hilly chunk at
/// `step = 1 << coarse_shift` (`4` => 8³ grid, `8` => 4³ grid).
fn append_coarse_solid_chunk(
    v: &Voxels,
    key: [i32; 3],
    cube: &dyn Fn(u8) -> bool,
    coarse_shift: u32,
    out: &mut Vec<TerrainVertex>,
) {
    const MAX_NP3: usize = 11 * 11 * 11;
    const MAX_NC3: usize = 9 * 9 * 9;

    let shift = coarse_shift.clamp(2, 3);
    let step = 1usize << shift;
    let n = CS >> shift;
    let np = n + 3;
    let npp = np * np;
    let idx = |x: usize, y: usize, z: usize| x + np * (y + np * z);

    let mut solid = [0.0f32; MAX_NP3];
    let mut mat = [0u8; MAX_NP3];
    let mut any_s = false;
    let mut all_s = true;

    let mut nbrs = [None; 27];
    for dz in -1..=1 {
        for dy in -1..=1 {
            for dx in -1..=1 {
                let i = (dx + 1) as usize + 3 * ((dy + 1) as usize + 3 * (dz + 1) as usize);
                nbrs[i] = v.chunks.get(&[key[0] + dx, key[1] + dy, key[2] + dz]);
            }
        }
    }
    let nbr = |dx: i32, dy: i32, dz: i32| -> Option<&Chunk> {
        nbrs[(dx + 1) as usize + 3 * ((dy + 1) as usize + 3 * (dz + 1) as usize)]
    };

    for bz in 0..np {
        let (dz, oz) = if bz == 0 {
            (-1, CS - step)
        } else if bz <= n {
            (0, (bz - 1) * step)
        } else {
            (1, (bz - 1 - n) * step)
        };
        for by in 0..np {
            let (dy, oy) = if by == 0 {
                (-1, CS - step)
            } else if by <= n {
                (0, (by - 1) * step)
            } else {
                (1, (by - 1 - n) * step)
            };
            for bx in 0..np {
                let (dx, ox) = if bx == 0 {
                    (-1, CS - step)
                } else if bx <= n {
                    (0, (bx - 1) * step)
                } else {
                    (1, (bx - 1 - n) * step)
                };
                let (s, m) = match nbr(dx, dy, dz) {
                    Some(ch) if ch.has_solid() => downsample_solid_block(ch, ox, oy, oz, step),
                    _ => (0.0, 0),
                };
                let p = idx(bx, by, bz);
                solid[p] = s;
                mat[p] = m;
                let inside = s >= ISO;
                any_s |= inside;
                all_s &= inside;
            }
        }
    }

    if !any_s || all_s {
        return;
    }

    let stride = [1usize, np, npp];
    let nc = n + 1;
    let cidx_l = |c: [usize; 3]| c[0] + nc * (c[1] + nc * c[2]);
    let mut cell_id = [u16::MAX; MAX_NC3];
    let step_i = step as i32;
    let scale_f = (step as f64) * (VOXEL as f64);
    let shapes = shapes_for_current_mode();
    let cube_mask = build_cube_mask(cube);

    CHUNK_SCRATCH.with(|cell| {
        let mut sc_guard = cell.borrow_mut();
        let sc = &mut *sc_guard;
        sc.cells.clear();
        sc.quads.clear();
        sc.tris.clear();
        sc.sums.clear();
        let cells = &mut sc.cells;
        let quads = &mut sc.quads;

        {
            let mut corner = |c: [usize; 3]| -> u16 {
                let ci = cidx_l(c);
                if cell_id[ci] != u16::MAX {
                    return cell_id[ci];
                }
                let base = idx(c[0], c[1], c[2]);
                let mut d = [0.0f32; 8];
                let mut best_m = 0u8;
                let mut best_d = 0.0f32;
                for (i, di) in d.iter_mut().enumerate() {
                    let sample = base + (i & 1) + ((i >> 1) & 1) * np + ((i >> 2) & 1) * npp;
                    *di = solid[sample];
                    let sm = mat[sample];
                    if sm > WATER && *di > best_d {
                        best_d = *di;
                        best_m = sm;
                    }
                }
                let mut sum = [0.0f32; 3];
                let mut cnt = 0u32;
                for &(a, b) in &CUBE_EDGES {
                    let (da, db) = (d[a], d[b]);
                    let a_in = da >= ISO;
                    if a_in != (db >= ISO) {
                        let t = if a_in {
                            ((da - 0.5) * 2.0).clamp(0.0, 1.0)
                        } else {
                            1.0 - ((db - 0.5) * 2.0).clamp(0.0, 1.0)
                        };
                        for (k, s) in sum.iter_mut().enumerate() {
                            let ca = ((a >> k) & 1) as f32;
                            let cb = ((b >> k) & 1) as f32;
                            *s += ca + (cb - ca) * t;
                        }
                        cnt += 1;
                    }
                }
                let fp = if cnt > 0 {
                    sum.map(|s| s / cnt as f32)
                } else {
                    [0.5; 3]
                };
                let nrm = gradient_normal(&d, fp)
                    .or_else(|| gradient_normal(&d, [0.5; 3]))
                    .unwrap_or([0.0, 1.0, 0.0]);
                let mut pos = [0.0f32; 3];
                let mut gc = [0i32; 3];
                for k in 0..3 {
                    let coarse_cell = (key[k] as i64) * (n as i64) + (c[k] as i64) - 1;
                    pos[k] = ((coarse_cell as f64 + fp[k] as f64 + 0.5) * scale_f) as f32;
                    gc[k] = (key[k] << CHUNK_SHIFT) + (c[k] as i32 - 1) * step_i;
                }
                let id = cells.len() as u16;
                cell_id[ci] = id;
                cells.push(ChunkCorner {
                    pos,
                    nrm,
                    mat: best_m,
                    rand: cell_rand(gc),
                    gc,
                    c,
                });
                id
            };

            for z in 1..=n {
                for y in 1..=n {
                    for x in 1..=n {
                        let p = idx(x, y, z);
                        let a_in = solid[p] >= ISO;
                        for axis in 0..3 {
                            let q = p + stride[axis];
                            if (solid[q] >= ISO) == a_in {
                                continue;
                            }
                            let (u, w) = ((axis + 1) % 3, (axis + 2) % 3);
                            let c00 = [x, y, z];
                            let mut c10 = c00;
                            c10[u] -= 1;
                            let mut c01 = c00;
                            c01[w] -= 1;
                            let mut c11 = c10;
                            c11[w] -= 1;
                            let ids = [corner(c00), corner(c10), corner(c11), corner(c01)];
                            quads.push(if a_in { ids } else { [ids[0], ids[3], ids[2], ids[1]] });
                        }
                    }
                }
            }
        }

        if quads.is_empty() {
            return;
        }

        let tris = &mut sc.tris;
        tris.reserve(quads.len() * 2);
        for q4 in quads.iter() {
            let m = |i: usize| cells[q4[i] as usize].mat;
            if m(1) == m(3) && (m(1) == m(2) || m(1) == m(0)) {
                tris.push([q4[0], q4[1], q4[3]]);
                tris.push([q4[3], q4[1], q4[2]]);
            } else {
                tris.push([q4[0], q4[1], q4[2]]);
                tris.push([q4[0], q4[2], q4[3]]);
            }
        }

        let sums = &mut sc.sums;
        sums.resize(cells.len(), glam::Vec3::ZERO);
        for t in tris.iter() {
            let p0 = glam::Vec3::from(cells[t[0] as usize].pos);
            let p1 = glam::Vec3::from(cells[t[1] as usize].pos);
            let p2 = glam::Vec3::from(cells[t[2] as usize].pos);
            let fnrm = (p1 - p0).cross(p2 - p0);
            sums[t[0] as usize] += fnrm;
            sums[t[1] as usize] += fnrm;
            sums[t[2] as usize] += fnrm;
        }
        for (k, &fnrm) in cells.iter_mut().zip(sums.iter()) {
            let inner = k.c.iter().all(|&v| v >= 1 && v < n);
            if inner && fnrm.length_squared() > 1e-12 {
                k.nrm = fnrm.normalize().to_array();
            }
        }

        let shape_fast = |m: u8| -> Shape {
            if (m as usize) < 32 {
                shapes[m as usize]
            } else {
                Shape::default()
            }
        };
        let is_cube_fast = |m: u8| -> bool {
            if (m as usize) < 32 {
                (cube_mask & (1u32 << m)) != 0
            } else {
                cube(m)
            }
        };

        out.reserve(tris.len() * 3);
        for t in tris.iter() {
            let c = t.map(|i| &cells[i as usize]);
            let fallback = c.iter().map(|k| k.mat).find(|&m| m != 0).unwrap_or(2);
            let mats = c.map(|k| if k.mat == 0 { fallback } else { k.mat });
            let (a, b, d) = (
                glam::Vec3::from(c[0].pos),
                glam::Vec3::from(c[1].pos),
                glam::Vec3::from(c[2].pos),
            );
            let face = (b - a).cross(d - a).normalize_or_zero();
            let sh = mats.map(shape_fast);
            let axis_normal = |i: usize| {
                let vn = glam::Vec3::from(c[i].nrm);
                if face == glam::Vec3::ZERO || !sh[i].faceted || (sh[i].hardsoft && face.dot(vn) > 0.75) {
                    c[i].nrm
                } else {
                    face.to_array()
                }
            };
            let ax = [0, 1, 2].map(|i| studio_axis(axis_normal(i), is_cube_fast(mats[i])));
            let pal = [0, 1, 2].map(|i| palette(mats[i], face_of_axis(ax[i])));
            let rnd = [c[0].rand, c[1].rand, c[2].rand];
            for (i, k) in c.iter().enumerate() {
                let q = |f: f32| (f.clamp(-1.0, 1.0) * 127.0).round() as i8;
                let nrm = if sh[i].faceted && face != glam::Vec3::ZERO {
                    face.to_array()
                } else {
                    k.nrm
                };
                out.push(TerrainVertex {
                    pos: k.pos,
                    normal: [q(nrm[0]), q(nrm[1]), q(nrm[2]), i as i8],
                    palette: [pal[0], pal[1], pal[2], 0],
                    axis: [ax[0], ax[1], ax[2], 0],
                    rand: [rnd[0], rnd[1], rnd[2], 0],
                    wind_local: [0.0; 4],
                });
            }
        }
    });
}

/// Meshes one distant solid macro-tile (all uncovered chunk keys `keys`) into a
/// single batched `Vec<TerrainVertex>`, using the uniform-layer fast path and
/// coarse surface-nets (`step = 1 << coarse_shift`) for mixed/hilly chunks.
pub fn distant_solid_tile_mesh(
    v: &Voxels,
    keys: &[[i32; 3]],
    cube: &dyn Fn(u8) -> bool,
    coarse_shift: u32,
) -> Vec<TerrainVertex> {
    let mut out = Vec::new();
    for &key in keys {
        if !v.has_solid_near(key) {
            continue;
        }
        if try_append_uniform_solid_chunk(v, key, cube, &mut out) {
            continue;
        }
        append_coarse_solid_chunk(v, key, cube, coarse_shift, &mut out);
    }
    out
}

/// `distant_solid_tile_mesh` for each tile's chunk list, in order, across up to
/// eight worker threads.
pub fn distant_solid_tiles_many(
    v: &Voxels,
    tiles: &[Vec<[i32; 3]>],
    cube: &(dyn Fn(u8) -> bool + Sync),
    coarse_shift: u32,
) -> Vec<Vec<TerrainVertex>> {
    per_item(tiles, |keys| distant_solid_tile_mesh(v, keys, cube, coarse_shift))
}

pub fn dirty_chunks(old: Option<&Voxels>, new: &Voxels) -> Vec<[i32; 3]> {
    let mut changed: Vec<[i32; 3]> = Vec::new();
    match old {
        None => changed.extend(new.chunks.keys().copied()),
        Some(o) => {
            for (k, c) in &new.chunks {
                match o.chunks.get(k) {
                    Some(oc) if oc.same_as(c, false) => {}
                    _ => changed.push(*k),
                }
            }
            changed.extend(o.chunks.keys().filter(|k| !new.chunks.contains_key(*k)).copied());
        }
    }
    let mut out: rustc_hash::FxHashSet<[i32; 3]> =
        rustc_hash::FxHashSet::with_capacity_and_hasher(changed.len() * 4, Default::default());
    for k in changed {
        for dz in -1..=1 {
            for dy in -1..=1 {
                for dx in -1..=1 {
                    out.insert([k[0] + dx, k[1] + dy, k[2] + dz]);
                }
            }
        }
    }
    let mut v: Vec<[i32; 3]> = out.into_iter().collect();
    v.sort_unstable();
    v
}

/// Chunks whose solid (non-water) collision/render surface may differ between
/// `old` and `new`. Skips water-only changes.
pub fn dirty_solid_chunks(old: &Voxels, new: &Voxels) -> Vec<[i32; 3]> {
    let mut changed: Vec<[i32; 3]> = Vec::new();
    for (&k, c) in &new.chunks {
        if solid_changed(old.chunks.get(&k), Some(c)) {
            changed.push(k);
        }
    }
    for (&k, c) in &old.chunks {
        if !new.chunks.contains_key(&k) && solid_changed(Some(c), None) {
            changed.push(k);
        }
    }
    around(changed, |_| true)
}

/// Chunks whose water surface may differ between `old` and `new` (including
/// shoreline water and adjacent solid bank changes).
pub fn dirty_water_chunks(old: &Voxels, new: &Voxels) -> Vec<[i32; 3]> {
    let mut changed: Vec<[i32; 3]> = Vec::new();
    for (&k, c) in &new.chunks {
        if chunk_water_changed(old.chunks.get(&k), Some(c)) {
            changed.push(k);
        }
    }
    for &k in old.chunks.keys() {
        if !new.chunks.contains_key(&k) {
            changed.push(k);
        }
    }
    around(changed, |cand| old.has_water_near(cand) || new.has_water_near(cand))
}

/// Whether a chunk going from `a` to `b` may change a solid surface.
fn solid_changed(a: Option<&Chunk>, b: Option<&Chunk>) -> bool {
    match (a, b) {
        (None, None) => false,
        (Some(c), None) | (None, Some(c)) => c.has_solid(),
        (Some(a), Some(b)) => (a.has_solid() || b.has_solid()) && solid_differs(Some(a), Some(b)),
    }
}

/// Whether a chunk going from `a` to `b` may change a water surface.
fn chunk_water_changed(a: Option<&Chunk>, b: Option<&Chunk>) -> bool {
    match (a, b) {
        (None, None) => false,
        (Some(_), None) | (None, Some(_)) => true,
        (Some(a), Some(b)) => !a.same_as(b, true),
    }
}

/// The chunks beside `changed` and themselves (a surface reads its
/// neighbours' voxels) that `keep` accepts, sorted.
fn around(changed: impl IntoIterator<Item = [i32; 3]>, keep: impl Fn([i32; 3]) -> bool) -> Vec<[i32; 3]> {
    let mut out: rustc_hash::FxHashSet<[i32; 3]> = Default::default();
    for k in changed {
        for dz in -1..=1 {
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let cand = [k[0] + dx, k[1] + dy, k[2] + dz];
                    if !out.contains(&cand) && keep(cand) {
                        out.insert(cand);
                    }
                }
            }
        }
    }
    let mut v: Vec<[i32; 3]> = out.into_iter().collect();
    v.sort_unstable();
    v
}

/// What copying chunks into a grid changed (`Voxels::copy_chunks`): the
/// chunks whose solid and water surfaces to build again, as
/// `dirty_solid_chunks` and `dirty_water_chunks` list them between the grid
/// before and after.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ChunkChanges {
    pub solid: Vec<[i32; 3]>,
    pub water: Vec<[i32; 3]>,
}

impl Voxels {
    /// Makes chunks `keys` what they are in `src` (gone where `src` has
    /// none), leaving the rest: a copy of a grid brought up to date by the
    /// chunks that changed, without comparing or copying the others.
    pub fn copy_chunks(&mut self, src: &Voxels, keys: &[[i32; 3]]) -> ChunkChanges {
        let (mut solid, mut water) = (Vec::new(), Vec::new());
        for &k in keys {
            let (a, b) = (self.chunks.get(&k), src.chunks.get(&k));
            if solid_changed(a, b) {
                solid.push(k);
            }
            if chunk_water_changed(a, b) {
                water.push(k);
            }
        }
        // (a water surface reads the banks beside it, before and after)
        let water_near = around(water, |_| true);
        let wet_before: rustc_hash::FxHashSet<[i32; 3]> =
            water_near.iter().copied().filter(|&c| self.has_water_near(c)).collect();
        for &k in keys {
            if let Some(old) = self.chunks.remove(&k) {
                self.count -= old.voxel_count();
            }
            if let Some(c) = src.chunks.get(&k) {
                self.count += c.voxel_count();
                self.chunks.insert(k, c.clone());
            }
        }
        let water = water_near.into_iter().filter(|&c| wet_before.contains(&c) || self.has_water_near(c)).collect();
        ChunkChanges { solid: around(solid, |_| true), water }
    }

    /// Makes chunks `keys` what they are in `src` where `keep` accepts them
    /// and gone where it doesn't (a grid holding some of another's chunks:
    /// streamed terrain), comparing and copying only those chunks. The
    /// chunks whose voxels changed, sorted.
    pub fn mirror_chunks(&mut self, src: &Voxels, keys: impl IntoIterator<Item = [i32; 3]>, keep: impl Fn([i32; 3]) -> bool) -> Vec<[i32; 3]> {
        let mut changed = Vec::new();
        for k in keys {
            let want = if keep(k) { src.chunks.get(&k) } else { None };
            let same = match (self.chunks.get(&k), want) {
                (None, None) => true,
                (Some(a), Some(b)) => a.same_as(b, true),
                _ => false,
            };
            if same {
                continue;
            }
            if let Some(old) = self.chunks.remove(&k) {
                self.count -= old.voxel_count();
            }
            if let Some(c) = want {
                self.count += c.voxel_count();
                self.chunks.insert(k, c.clone());
            }
            changed.push(k);
        }
        changed.sort_unstable();
        changed.dedup();
        changed
    }
}

impl Voxels {
    /// Whether chunk `key` or a chunk beside it holds any water (its surface
    /// depends on the solid voxels around it).
    pub fn has_water_near(&self, key: [i32; 3]) -> bool {
        for dz in -1..=1 {
            for dy in -1..=1 {
                for dx in -1..=1 {
                    if let Some(c) = self.chunks.get(&[key[0] + dx, key[1] + dy, key[2] + dz]) {
                        if c.has_water() {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    /// Whether chunk `key` or any chunk in its 3×3×3 neighborhood holds material `mat`.
    #[inline]
    fn has_mat_near(&self, key: [i32; 3], mat: u8) -> bool {
        let bit = 1u32 << mat;
        for dz in -1..=1 {
            for dy in -1..=1 {
                for dx in -1..=1 {
                    if let Some(c) = self.chunks.get(&[key[0] + dx, key[1] + dy, key[2] + dz]) {
                        if (c.mat_mask & bit) != 0 {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }
}

/// Which SmoothGrid materials the grid holds.
pub fn materials_present(v: &Voxels) -> [bool; MATERIAL_SLOTS] {
    let mut mask = 0u32;
    for c in v.chunks.values() {
        mask |= c.mat_mask;
    }
    std::array::from_fn(|i| (mask & (1u32 << i)) != 0)
}

fn chunk_has_any_water(c: &Chunk) -> bool {
    if !c.has_water() {
        return false;
    }
    c.layers.iter().any(|l| match l {
        Layer::Same(m, _, w) => *m == WATER || *w != 0,
        Layer::Mixed(l) => {
            l.mat.iter().any(|&m| m == WATER)
                || l.water.as_ref().is_some_and(|w| w.iter().any(|&x| x != 0))
        }
    })
}

fn water_layer_differs(a: &Chunk, b: &Chunk) -> bool {
    if !a.has_water() && !b.has_water() {
        return false;
    }
    (0..CS).any(|y| match (&a.layers[y], &b.layers[y]) {
        (Layer::Same(ma, oa, wa), Layer::Same(mb, ob, wb)) => {
            let va = if *ma == WATER { *oa as u16 + 1 } else { *wa };
            let vb = if *mb == WATER { *ob as u16 + 1 } else { *wb };
            va != vb
        }
        _ => {
            let ((am, ao, aw), (bm, bo, bw)) = (a.layer(y), b.layer(y));
            if am == bm && ao == bo && same_water_slices(aw, bw) {
                return false;
            }
            (0..LAYER).any(|i| {
                let va = if am[i] == WATER {
                    ao[i] as u16 + 1
                } else {
                    aw.map_or(0, |w| w[i])
                };
                let vb = if bm[i] == WATER {
                    bo[i] as u16 + 1
                } else {
                    bw.map_or(0, |w| w[i])
                };
                va != vb
            })
        }
    })
}

/// Whether the water in two grids differs (so its mesh must be rebuilt).
pub fn water_changed(old: Option<&Voxels>, new: &Voxels) -> bool {
    let Some(o) = old else { return true };
    // Native liquid extraction also depends on the solid bank samples.
    if !o.same_solid(new) {
        return true;
    }
    for (k, c) in &new.chunks {
        let differs = match o.chunks.get(k) {
            None => chunk_has_any_water(c),
            Some(oc) => water_layer_differs(oc, c),
        };
        if differs {
            return true;
        }
    }
    for (k, oc) in &o.chunks {
        if !new.chunks.contains_key(k) && chunk_has_any_water(oc) {
            return true;
        }
    }
    false
}

/// Collision geometry: every non-water mesh concatenated into one triangle soup
/// (vertices are not welded across materials).
pub fn collision_mesh(meshes: &[MaterialMesh]) -> (Vec<[f32; 3]>, Vec<u32>) {
    let mut pos = Vec::new();
    let mut idx = Vec::new();
    for m in meshes.iter().filter(|m| !is_water(m.material)) {
        let base = pos.len() as u32;
        pos.extend_from_slice(&m.positions);
        idx.extend(m.indices.iter().map(|i| i + base));
    }
    (pos, idx)
}

#[cfg(test)]
mod tests {
    // A big flat map's chunks are mostly whole layers of one thing: those
    // are kept as one value, and every voxel still reads back exactly.
    #[test]
    fn uniform_layers_are_stored_once_and_read_back_exactly() {
        let mut v = Voxels::empty();
        let mut cells = Vec::new();
        for x in 0..32 {
            for z in 0..32 {
                for y in 0..10 {
                    let m = if y < 6 { 2 } else { WATER };
                    cells.push(([x, y, z], (m, 255, 0)));
                }
            }
        }
        // One part-filled ground voxel with shoreline water in the sea layer.
        cells.push(([3, 6, 4], (2, 100, 57)));
        v.set_raw_many(cells);
        let mixed = |v: &Voxels| v.chunks[&[0, 0, 0]].layers.iter().filter(|l| matches!(l, Layer::Mixed(_))).count();
        assert_eq!(mixed(&v), 1, "only the layer with the odd voxel is stored voxel by voxel");
        assert_eq!(v.count(), 32 * 32 * 10);
        assert_eq!(v.get_raw([3, 6, 4]), (2, 100, 57));
        assert_eq!(v.get_raw([4, 6, 4]), (WATER, 255, 0));
        assert_eq!(v.get_raw([4, 5, 4]), (2, 255, 0));
        assert_eq!(v.get_raw([0, 12, 0]), (0, 0, 0));
        assert!(v.water(3, 6, 4) > 0.0 && v.water_at(voxel_center([3, 6, 4])));
        // The SmoothGrid round trip keeps every byte.
        let back = Voxels::decode(&v.encode()).unwrap();
        assert!(back.chunks[&[0, 0, 0]].same_as(&v.chunks[&[0, 0, 0]], true));
        assert_eq!(back.encode(), v.encode());
        assert_eq!(back.count(), v.count());
        // Made uniform again, the layer folds back into one value.
        v.set_raw_many([([3, 6, 4], (WATER, 255, 0))]);
        assert_eq!(mixed(&v), 0);
        assert!(!v.same_solid(&back), "the ground voxel became water");
        assert_eq!(dirty_solid_chunks(&back, &v).len(), 27);
    }

    #[test]
    fn write_raw_boxes_matches_cell_writes_and_skips_unchanged() {
        let mut by_box = Voxels::empty();
        let mut by_cell = Voxels::empty();
        let boxes = [
            ([-32, -2, -32], [32, 2, 32], (2, 255, 0)),
            ([-4, 0, -4], [4, 2, 4], (0, 0, 0)),
            ([10, 2, 10], [18, 4, 14], (WATER, 255, 0)),
            ([12, 2, 10], [16, 3, 12], (2, 100, 57)),
            ([200, 10, 200], [232, 42, 232], (0, 0, 0)),
        ];
        let mut cells = Vec::new();
        for &(lo, hi, raw) in &boxes {
            for x in lo[0]..hi[0] {
                for y in lo[1]..hi[1] {
                    for z in lo[2]..hi[2] {
                        cells.push(([x, y, z], raw));
                    }
                }
            }
        }
        let changed = by_box.write_raw_boxes(boxes);
        let expected_changed = by_cell.write_raw_cells(cells);
        assert_eq!(changed, expected_changed);
        assert_eq!(by_box.count(), by_cell.count());
        assert_eq!(by_box.chunk_count(), by_cell.chunk_count());
        assert_eq!(by_box.encode(), by_cell.encode());
        // Writing the exact same boxes again reports no chunk changes.
        assert!(by_box.write_raw_boxes([([12, 2, 10], [16, 3, 12], (2, 100, 57))]).is_empty());
        assert!(by_box.write_raw_boxes([([-32, -2, -32], [32, 2, -4], (2, 255, 0))]).is_empty());
    }

    // The water mesh skips dry chunks without changing a byte of it.
    #[test]
    fn water_mesh_skips_dry_chunks_exactly() {
        let mut v = Voxels::empty();
        for x in -60..60 {
            for z in -60..60 {
                let h = 4.0 + 3.0 * ((x as f32) * 0.13).sin() + 2.0 * ((z as f32) * 0.11).cos();
                for y in -4..(h as i32 + 1) {
                    v.set([x, y, z], 2, 1.0);
                }
                // A lake in one corner, a pond in another.
                if (x < -30 && z < -30) || (x > 40 && z > 40 && x < 50 && z < 50) {
                    for y in (h as i32 + 1)..8 {
                        v.set([x, y, z], WATER, 1.0);
                    }
                }
            }
        }
        let bytes = |ms: Vec<MaterialMesh>| -> Vec<u8> {
            let mut out = Vec::new();
            for m in ms {
                out.push(m.material);
                out.extend(bytemuck::cast_slice::<_, u8>(&m.positions));
                out.extend(bytemuck::cast_slice::<_, u8>(&m.normals));
                out.extend(&m.rand);
                out.extend(bytemuck::cast_slice::<_, u8>(&m.indices));
            }
            out
        };
        let fast = bytes(build_fields_impl(&v, [false, true], true));
        let full = bytes(build_fields_impl(&v, [false, true], false));
        assert!(fast.len() > 1000, "the lakes have a surface ({})", fast.len());
        assert_eq!(fast, full);
    }

    #[test]
    fn chunk_water_mesh_matches_build_water_meshes_and_ray_drop() {
        let mut v = Voxels::empty();
        // Crosses multiple 32^3 chunk borders with banks and partial top water.
        for x in -40..40 {
            for z in -40..40 {
                let h = 2.0 + 2.0 * ((x as f32) * 0.17).sin() + 1.5 * ((z as f32) * 0.13).cos();
                for y in -3..=(h as i32) {
                    v.set([x, y, z], 2, 1.0);
                }
                if x < 20 && z < 20 {
                    for y in (h as i32 + 1)..6 {
                        v.set([x, y, z], WATER, 1.0);
                    }
                    if (h as i32 + 1) <= 6 {
                        v.set([x, 6, z], WATER, 0.62);
                    }
                }
            }
        }
        let tri_set = |meshes: &[MaterialMesh]| {
            let mut tris: Vec<([u32; 9], [u32; 9], [u8; 3])> = Vec::new();
            for m in meshes {
                for t in m.indices.chunks_exact(3) {
                    let p = [t[0], t[1], t[2]].map(|i| m.positions[i as usize]);
                    let n = [t[0], t[1], t[2]].map(|i| m.normals[i as usize]);
                    let r = [t[0], t[1], t[2]].map(|i| m.rand[i as usize]);
                    let pb = [
                        p[0][0].to_bits(), p[0][1].to_bits(), p[0][2].to_bits(),
                        p[1][0].to_bits(), p[1][1].to_bits(), p[1][2].to_bits(),
                        p[2][0].to_bits(), p[2][1].to_bits(), p[2][2].to_bits(),
                    ];
                    let nb = [
                        n[0][0].to_bits(), n[0][1].to_bits(), n[0][2].to_bits(),
                        n[1][0].to_bits(), n[1][1].to_bits(), n[1][2].to_bits(),
                        n[2][0].to_bits(), n[2][1].to_bits(), n[2][2].to_bits(),
                    ];
                    tris.push((pb, nb, r));
                }
            }
            tris.sort_unstable();
            tris
        };
        let whole = build_water_meshes(&v);
        let keys = v.water_surface_chunks();
        assert!(keys.len() >= 4, "multi-chunk water: {}", keys.len());
        let chunked: Vec<MaterialMesh> = chunk_water_meshes_many(&v, &keys)
            .into_iter()
            .flatten()
            .collect();
        assert!(!chunked.is_empty());
        assert_eq!(tri_set(&whole), tri_set(&chunked));
        // WATER_RAY_DROP height parity: top of partial water row 6 matches under_drawn_water.
        let expected_top = (6.0 + v.water(-10, 6, -10)) * VOXEL;
        let top = chunked
            .iter()
            .flat_map(|m| m.positions.iter().map(|p| p[1]))
            .fold(f32::NEG_INFINITY, f32::max);
        assert!((top - expected_top).abs() < 1e-4, "top={top}, expected={expected_top}");
        assert!(v.under_drawn_water([-40.0, top - 0.1, -40.0]));
        assert!(!v.under_drawn_water([-40.0, top + 0.1, -40.0]));
    }

    #[test]
    fn chunk_solid_collision_mesh_matches_build_solid_meshes() {
        let mut v = Voxels::empty();
        for x in -36..36 {
            for z in -36..36 {
                let h = 3.0 + 2.5 * ((x as f32) * 0.15).cos() + 2.0 * ((z as f32) * 0.12).sin();
                for y in -2..=(h as i32) {
                    let mat = if (x + z) & 1 == 0 { 2 } else { 8 };
                    v.set([x, y, z], mat, if y == h as i32 { 0.7 } else { 1.0 });
                }
                if x > 10 {
                    v.set([x, h as i32 + 1, z], WATER, 1.0);
                }
            }
        }
        let canon = |pos: &[[f32; 3]], idx: &[u32]| {
            let mut tris: Vec<[u32; 9]> = idx
                .chunks_exact(3)
                .map(|t| {
                    let p = [t[0], t[1], t[2]].map(|i| pos[i as usize]);
                    [
                        p[0][0].to_bits(), p[0][1].to_bits(), p[0][2].to_bits(),
                        p[1][0].to_bits(), p[1][1].to_bits(), p[1][2].to_bits(),
                        p[2][0].to_bits(), p[2][1].to_bits(), p[2][2].to_bits(),
                    ]
                })
                .collect();
            tris.sort_unstable();
            tris
        };
        let (wp, wi) = collision_mesh(&build_solid_meshes(&v));
        let keys = v.solid_surface_chunks();
        assert!(keys.len() >= 4, "multi-chunk solid: {}", keys.len());
        let mut cp = Vec::new();
        let mut ci = Vec::new();
        for (p, i) in chunk_solid_collision_meshes_many(&v, &keys) {
            let base = cp.len() as u32;
            cp.extend_from_slice(&p);
            ci.extend(i.into_iter().map(|v| v + base));
        }
        assert!(!ci.is_empty());
        assert_eq!(canon(&wp, &wi), canon(&cp, &ci));
    }

    // Meshing many chunks on several threads gives each chunk the mesh it
    // gets on its own, in the order asked.
    #[test]
    fn chunk_triangles_many_matches_one_at_a_time() {
        let mut v = Voxels::empty();
        let mut seed = 3u64;
        let mut rnd = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) as f32) / (1u64 << 31) as f32
        };
        for x in -40..40 {
            for z in -40..40 {
                let h = 6.0 + 4.0 * ((x as f32) * 0.21).sin() + 3.0 * ((z as f32) * 0.17).cos() + rnd();
                for y in -4..(h as i32 + 1) {
                    let occ = if y as f32 > h - 1.0 { h - y as f32 } else { 1.0 };
                    let mat = [1u8, 2, 5, 8][((x + z) as i32).rem_euclid(4) as usize];
                    v.set([x, y, z], mat, occ.clamp(0.05, 1.0));
                }
            }
        }
        let keys = dirty_chunks(None, &v);
        assert!(keys.len() > 8, "several chunks ({})", keys.len());
        let cube = |m: u8| m == 5;
        let many = chunk_triangles_many(&v, &keys, &cube);
        assert_eq!(many.len(), keys.len());
        let mut nonempty = 0;
        for (key, mesh) in keys.iter().zip(&many) {
            let one = chunk_triangles(&v, *key, &cube);
            assert_eq!(bytemuck::cast_slice::<_, u8>(&one), bytemuck::cast_slice::<_, u8>(mesh), "chunk {key:?}");
            nonempty += usize::from(!one.is_empty());
        }
        assert!(nonempty > 4, "meshes were made ({nonempty})");
    }

    #[test]
    #[ignore = "requires checks/water-full-re native GPU evidence"]
    fn water_matches_native_gpu_positions() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../checks/water-full-re");
        let rows: Vec<(i32,i32,i32,String,f32,f32)> = serde_json::from_slice(
            &std::fs::read(root.join("slope-voxels.json")).unwrap()).unwrap();
        let mut v = Voxels::empty();
        for (x,y,z,name,solid,liquid) in rows {
            let mat = if solid > 0.0 { material_index(&name).unwrap() } else { WATER };
            let occ = ((if solid > 0.0 {solid} else {liquid})*255.0).round() as u8;
            let water = if solid > 0.0 && liquid > 0.0 { (liquid*255.0).round() as u16+1 } else {0};
            let p = [x,y,z];
            v.chunk_mut(chunk_key(p)).write(local_index(p),1,mat,occ,water);
        }
        let meshes = build_water_meshes(&v);
        let ours: Vec<_> = meshes.iter().flat_map(|m| m.positions.iter().copied()).collect();
        let triangles: Vec<[[f32;3];3]> = meshes.iter().flat_map(|m| m.indices.chunks_exact(3).map(|t| [m.positions[t[0] as usize],m.positions[t[1] as usize],m.positions[t[2] as usize]])).collect();
        std::fs::write(root.join("rustudio-water-triangles.json"),serde_json::to_vec(&triangles).unwrap()).unwrap();
        std::fs::write(root.join("rustudio-water-positions.json"),serde_json::to_vec(&ours).unwrap()).unwrap();
        let mut errors = Vec::new();
        for event in [499, 502, 505, 508, 511, 514, 517, 520] {
            let native: Vec<[f32;3]> = serde_json::from_slice(&std::fs::read(root.join(format!("positions-{event}.json"))).unwrap()).unwrap();
            for p in native {
                let d = ours.iter().map(|q| (0..3).map(|k| (p[k]-q[k]).powi(2)).sum::<f32>()).fold(f32::INFINITY,f32::min).sqrt();
                errors.push(d);
            }
        }
        errors.sort_by(f32::total_cmp);
        let report = format!("samples={} ours={} median={} p95={} maximum={}\n",errors.len(),ours.len(),errors[errors.len()/2],errors[errors.len()*95/100],errors.last().unwrap());
        std::fs::write(root.join("geometry-comparison.txt"),&report).unwrap();
        assert!(*errors.last().unwrap() < 0.12,"{report}");
    }

    #[test]
    fn water_land_interface_has_no_internal_curtains() {
        let mut v = Voxels::empty();
        for x in -4..=4 { for y in -4..=0 { for z in -4..=4 {
            v.set([x,y,z], if x <= 0 { WATER } else { 2 }, 1.0);
        }}}
        let meshes = build_water_meshes(&v);
        let water = &meshes[0];
        let mut shoreline = 0;
        for tri in water.indices.chunks_exact(3) {
            let p = [tri[0],tri[1],tri[2]].map(|i| water.positions[i as usize]);
            let center = [0,1,2].map(|k| (p[0][k]+p[1][k]+p[2][k])/3.0);
            if center[0] > 0.0 && center[0] < 5.0 && center[2].abs() < 8.0 && center[1] > -12.0 {
                assert!(p.iter().all(|p| (p[1]-4.0).abs()<1e-5), "internal wall: {p:?}");
                shoreline += 1;
            }
        }
        assert!(shoreline > 0, "top surface must reach the bank");
    }

    #[test]
    fn water_bank_changes_invalidate_water_mesh() {
        let mut before = Voxels::empty();
        before.set([0,0,0],WATER,1.0);
        let mut after = Voxels::empty();
        after.set([0,0,0],WATER,1.0);
        after.set([1,0,0],2,0.5);
        assert!(water_changed(Some(&before),&after));
    }

    #[test]
    fn mixed_liquid_occupancy_changes_invalidate_water_mesh() {
        let mut before = Voxels::empty();
        let mut after = Voxels::empty();
        before.chunk_mut([0,0,0]).write(0,1,2,127,64);
        after.chunk_mut([0,0,0]).write(0,1,2,127,192);
        assert!(before.same_solid(&after));
        assert!(water_changed(Some(&before),&after));
    }

    #[test]
    fn water_mixed_banks_agree_across_all_chunk_axes() {
        let mut v = Voxels::empty();
        for z in -3i32..=36 { for y in -3i32..=36 { for x in -3i32..=36 {
            if y > 33 { continue; }
            let bank = x + z > 31;
            let occ = if bank { 0.25 + (y.rem_euclid(4) as f32)*0.25 } else { 1.0 };
            v.set([x,y,z],if bank {2} else {WATER},occ);
            if bank && y == 32 {
                let p = [x,y,z];
                let c = v.chunk_mut(chunk_key(p));
                c.write(local_index(p),1,2,127,192);
            }
        }}}
        let mut a = Grid::new(); a.fill(&v,[0,0,0],true);
        for axis in 0..3 {
            let mut key = [0,0,0];key[axis] = 1;
            let mut b = Grid::new();b.fill(&v,key,true);
            for u in 1..=CS { for w in 1..=CS {
                let mut p = [0;3];p[axis]=32;p[(axis+1)%3]=u;p[(axis+2)%3]=w;
                let mut q=p;q[axis]=0;
                let (i,j)=(pidx(p[0],p[1],p[2]),pidx(q[0],q[1],q[2]));
                assert_eq!((a.water_kind[i],a.water[i]),(b.water_kind[j],b.water[j]),"axis {axis}, {p:?}");
            }}
        }
    }

    #[test]
    fn water_bank_extension_agrees_across_chunk_seam() {
        let mut v = Voxels::empty();
        for x in 28..=35 { for z in -2..=2 { for y in -2..=0 {
            v.set([x,y,z], if x <= 30 { WATER } else { 2 }, 1.0);
        }}}
        let mut a = Grid::new();
        let mut b = Grid::new();
        a.fill(&v, [0,0,0], true);
        b.fill(&v, [1,0,0], true);
        assert_eq!(a.water_kind[pidx(32,1,1)], 1);
        assert_eq!(a.water[pidx(32,1,1)], b.water[pidx(0,1,1)]);
        assert_eq!(a.cell_vertex(1,[32,1,1],[0,0,0]).0,
                   b.cell_vertex(1,[0,1,1],[1,0,0]).0);
    }

    #[test]
    fn water_surface_keeps_its_level_beside_a_higher_bank() {
        let mut v = Voxels::empty();
        for x in -3..=3 { for z in -3..=3 { for y in -3..=2 {
            if x > 0 { v.set([x,y,z], 2, 1.0); }
            else if y <= 0 { v.set([x,y,z], WATER, 1.0); }
        }}}
        let mut g = Grid::new();
        g.fill(&v, [0,0,0], true);
        let (p, _) = g.cell_vertex(1, [1,1,1], [0,0,0]);
        assert!((p[1]-6.0).abs() < 1e-6, "bank must not lift water: {p:?}");
        assert!(g.water[pidx(2,1,1)] >= ISO, "water must overlap the occupied bank");
    }

    #[test]
    fn water_shoreline_continues_across_solid_samples() {
        let mut voxels = Voxels::empty();
        // A level lake meets a level bank at x=1, including a chunk seam.
        for x in -2..=3 { for z in -2..=3 {
            voxels.set([x, 0, z], if x <= 0 { WATER } else { 2 }, 1.0);
        }}
        let mut grid = Grid::new();
        grid.fill(&voxels, [0, 0, 0], true);
        let (water, _) = grid.cell_vertex(1, [1, 1, 1], [0, 0, 0]);
        let (land, _) = grid.cell_vertex(0, [2, 1, 1], [0, 0, 0]);
        assert!((water[1] - land[1]).abs() < 1e-6,
            "shoreline must not retract down toward the solid bank: {water:?} {land:?}");
        assert!(water.iter().all(|v| v.is_finite()));
    }
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn grass_generation_is_distributed_repeatable_and_scaled() {
        let mut v = Voxels::empty();
        for x in -1..=3 {
            for z in -1..=3 {
                v.set([x, 0, z], 2, 1.0);
            }
        }
        let blades = grass_blades(&v, [0, 0, 0], 0.7);
        assert!(!blades.is_empty());
        assert_eq!(bytemuck::cast_slice::<_, u8>(&blades),
            bytemuck::cast_slice::<_, u8>(&grass_blades(&v, [0, 0, 0], 0.7)));
        let taller = grass_blades(&v, [0, 0, 0], 0.6999);
        assert_eq!(blades.len(), taller.len());
        // Native template allocation is per triangle, including small faces.
        let surface = chunk_triangles(&v, [0, 0, 0], &|_| false);
        let eligible_area: f32 = surface.chunks_exact(3).filter_map(|t| {
            let a = glam::Vec3::from(t[0].pos);
            let n = (glam::Vec3::from(t[1].pos) - a).cross(glam::Vec3::from(t[2].pos) - a);
            (n.y / n.length() >= 0.7).then_some(n.length() * 0.5)
        }).sum();
        let count = blades.len() / 3;
        assert!(eligible_area > 0.0);
        let eligible = surface.chunks_exact(3).filter(|t| {
            let a = glam::Vec3::from(t[0].pos);
            let n = (glam::Vec3::from(t[1].pos)-a).cross(glam::Vec3::from(t[2].pos)-a);
            n.y / n.length() >= 0.7
        }).count();
        // Four domains have Q14=16383: one fewer real blade in each batch.
        assert_eq!(eligible, 32);
        assert_eq!(count, eligible * (13 + 16) - 8);
        let near_count = blades.chunks_exact(3).filter(|b| b[0].axis[3] == 1).count();
        assert_eq!(near_count, eligible * 16 - 4);
        assert_eq!(count - near_count, eligible * 13 - 4);
        for b in blades.chunks_exact(3) {
            assert!(b.iter().all(|v| v.axis[3] == b[0].axis[3]));
        }
        let scale = 0.45 + 0.825 * 0.7;
        let mut roots = std::collections::HashSet::new();
        for (blade, tall) in blades.chunks_exact(3).zip(taller.chunks_exact(3)) {
            assert_eq!(blade[0].palette[3], 1);
            assert_eq!(blade[2].palette[3], 2);
            assert_eq!(blade[0].wind_local[3], 51.0 / 512.0);
            let root_mid = (glam::Vec3::from(blade[0].pos) + glam::Vec3::from(blade[1].pos)) * 0.5;
            let axis_length = glam::Vec3::from(blade[2].pos).distance(root_mid);
            assert!((blade[2].wind_local[3] - axis_length - 0.1).abs() <= 4.0 / 512.0 + 1e-5);
            let root = (glam::Vec3::from(blade[0].pos) + glam::Vec3::from(blade[1].pos)) * 0.5;
            roots.insert(root.to_array().map(f32::to_bits));
            let expected = (glam::Vec3::from(blade[1].pos) - glam::Vec3::from(blade[0].pos))
                .cross(glam::Vec3::from(blade[2].pos) - root).normalize();
            let normal = glam::Vec3::new(blade[0].normal[0] as f32, blade[0].normal[1] as f32, blade[0].normal[2] as f32) / 127.0;
            assert!(normal.dot(expected) > 0.99, "blade normal follows its face");
            let height = blade[2].pos[1] - root.y;
            assert!((0.85 * 1.65 * scale * 40.0_f32.to_radians().cos() - 1e-5..=3.8 * scale + 1e-5).contains(&height));
            let width = glam::Vec3::from(blade[1].pos).distance(glam::Vec3::from(blade[0].pos));
            assert!((0.85 * 0.2 * scale - 2.0 * 3.0_f32.sqrt() / 512.0..=0.6 * scale + 2.0 * 3.0_f32.sqrt() / 512.0).contains(&width));
            assert!((tall[2].pos[1] - root.y - ((0.45 + 0.825 * 0.6999) / (0.45 + 0.825 * 0.7)) * height).abs() < 8.0 / 512.0);
        }
        assert!(roots.len() > blades.len() / 6, "blades must not pile up at one root");
        if std::env::var_os("RUSTUDIO_GRASS_MEASURE").is_some() {
            for batch in 0..=1 {
                let mut ranges = [[f32::INFINITY, f32::NEG_INFINITY]; 3];
                for b in blades.chunks_exact(3).filter(|b| b[0].axis[3] == batch) {
                    let a = glam::Vec3::from(b[0].pos);
                    let c = glam::Vec3::from(b[1].pos);
                    let root = (a + c) * 0.5;
                    for (i, v) in [root.y, a.distance(c), b[2].pos[1] - root.y].into_iter().enumerate() {
                        ranges[i][0] = ranges[i][0].min(v);
                        ranges[i][1] = ranges[i][1].max(v);
                    }
                }
                println!("batch={batch} root_y/width/vertical_height={ranges:?}");
            }
        }

    }

    #[test]
    fn mixed_grass_faces_remain_decoration_candidates() {
        let mut v = Voxels::empty();
        for x in -2..=5 { for z in -2..=5 {
            v.set([x, 0, z], if x < 2 { 2 } else { 8 }, 1.0);
        }}
        let surface = chunk_triangles(&v, [0, 0, 0], &|_| false);
        let mixed: Vec<_> = surface.chunks_exact(3).filter(|t|
            t[0].palette[..3].iter().any(|&p| p / 3 == 2) &&
            t[0].palette[..3].iter().any(|&p| p / 3 != 2)).collect();
        assert!(!mixed.is_empty());
        for t in mixed { assert!(chunk_has_grass_top(t)); }
        let blades = grass_blades(&v, [0, 0, 0], 0.7);
        assert!(blades.iter().all(|v| v.pos.iter().all(|x| x.is_finite())));
        // Mixed weights shrink geometry, rather than rejecting the whole face.
        assert!(blades.chunks_exact(3).any(|b|
            glam::Vec3::from(b[0].pos).distance(glam::Vec3::from(b[1].pos)) < 0.2 * (0.45+0.825*0.7)));
    }

    #[test]
    fn decoration_ownership_matches_accepted_native_source_cells() {
        let rows: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/grass/decoration-regression.json")).unwrap();
        for row in rows.as_array().unwrap() {
            let raw = std::array::from_fn(|i| {
                let r = &row["raw"][i];
                (r[0].as_u64().unwrap() as u8, r[1].as_u64().unwrap() as u8)
            });
            assert_eq!(decoration_owner(raw), row["native"].as_u64().unwrap() as u8,
                "source cell {:?}", row["cell"]);
            let mut grid = Grid::new();
            for (offset, (material, occupancy)) in
                [0, 1, 1 + P, P, PP, PP + 1, PP + 1 + P, PP + P].into_iter().zip(raw) {
                let p = pidx(1, 1, 1) + offset;
                grid.mat[p] = material;
                grid.solid[p] = if material > 1 { 0.5 + 0.5 * occupancy_from_byte(occupancy) } else { 0.0 };
            }
            assert_eq!(grid.decoration_material([1, 1, 1]), row["native"].as_u64().unwrap() as u8);
        }
    }

    #[test]
    fn corner_material_sums_occupancy_and_breaks_ties_by_slot() {
        let mut g = Grid::new();
        let p = pidx(1, 1, 1);
        g.mat[p] = 10;
        g.solid[p] = 1.0;
        g.mat[p + 1] = 2;
        g.solid[p + 1] = 0.6;
        g.mat[p + P] = 2;
        g.solid[p + P] = 0.6;
        assert_eq!(g.cell_material([1, 1, 1]), 2);
        g.solid[p + P] = 0.4;
        assert_eq!(g.cell_material([1, 1, 1]), 2);
        g.solid[p + P] = 0.3;
        assert_eq!(g.cell_material([1, 1, 1]), 10);
        g.mat[p] = WATER;
        assert_eq!(g.cell_material([1, 1, 1]), 2);
    }

    #[test]
    fn fill_encode_round_trip() {
        let mut v = Voxels::empty();
        // A 64 × 8 × 64 slab of Grass whose top is at y = 2 (half a voxel up).
        v.fill([-32.0, -6.0, -32.0], [32.0, 2.0, 32.0], 2, |c| {
            let q = [c[0].abs() - 32.0, (c[1] + 2.0).abs() - 4.0, c[2].abs() - 32.0];
            let out = q.map(|x| x.max(0.0));
            (out[0] * out[0] + out[1] * out[1] + out[2] * out[2]).sqrt()
                + q[0].max(q[1]).max(q[2]).min(0.0)
        });
        // A ball of Sand, and a water voxel, and an Air carve.
        v.fill([36.0, -4.0, -4.0], [44.0, 4.0, 4.0], 6, |c| {
            ((c[0] - 40.0).powi(2) + c[1].powi(2) + c[2].powi(2)).sqrt() - 4.0
        });
        v.set([20, 5, 20], WATER, 0.5);
        v.fill([-4.0, -4.0, -4.0], [4.0, 4.0, 4.0], 0, |c| {
            (c[0].powi(2) + (c[1] + 2.0).powi(2) + c[2].powi(2)).sqrt() - 3.0
        });
        assert_eq!(v.get(5, -1, 5), (2, 1.0), "inside the slab: full Grass");
        let (m, top) = v.get(5, 0, 5);
        assert_eq!(m, 2);
        assert!((top - 0.5).abs() < 0.02, "the slab's top voxel is half full: {top}");
        assert_eq!(v.get(5, 1, 5).0, 0, "above the slab: Air");
        assert_eq!(v.get(10, 0, 0).0, 6, "the ball is Sand");
        assert!(v.get(0, -1, 0).1 < 1.0, "the Air ball carved the slab");
        let back = Voxels::decode(&v.encode()).expect("decode");
        assert_eq!(back.count(), v.count());
        for y in -3..3 {
            for z in -10..12 {
                for x in -10..12 {
                    assert_eq!(back.get(x, y, z), v.get(x, y, z), "voxel {x} {y} {z}");
                }
            }
        }
        assert_eq!(back.get(20, 5, 20).0, WATER);
        let mut c = back;
        c.clear();
        assert_eq!(c.count(), 0);
        assert_eq!(c.encode(), vec![1, CHUNK_SHIFT as u8]);
    }

    /// (material, occupancy byte, shoreline water byte)
    type Cell = (u8, u8, Option<u8>);

    /// Test-only encoder following the documented layout: chunks sorted by
    /// X, Y, Z; interleaved big-endian offsets; runs of up to 256.
    fn encode(cells: &HashMap<[i32; 3], Cell>) -> Vec<u8> {
        let mut chunks: BTreeMap<[i32; 3], Vec<Cell>> = BTreeMap::new();
        for (p, c) in cells {
            chunks
                .entry(chunk_key(*p))
                .or_insert_with(|| vec![(0, 255, None); CV])[local_index(*p)] = *c;
        }
        let norm = |c: Cell| -> Cell {
            match c {
                (0, _, _) => (0, 255, None),
                (m, o, _) if m == WATER || o == 255 => (m, o, None),
                c => c,
            }
        };
        let mut out = vec![1u8, 5];
        let mut prev = [0i32; 3];
        for (k, data) in chunks {
            let delta = [0, 1, 2].map(|a| k[a].wrapping_sub(prev[a]).to_be_bytes());
            for b in 0..4 {
                for d in &delta {
                    out.push(d[b]);
                }
            }
            prev = k;
            let mut i = 0;
            while i < CV {
                let (m, o, w) = norm(data[i]);
                let occ_flag = if o != 255 { 0x40 } else { 0 };
                if let Some(w) = w {
                    out.push(m | occ_flag | 0x80);
                    if o != 255 {
                        out.push(o);
                    }
                    out.extend_from_slice(&[0, w]);
                    i += 1;
                    continue;
                }
                let mut n = 1;
                while i + n < CV && n < 256 && norm(data[i + n]) == (m, o, w) {
                    n += 1;
                }
                out.push(m | occ_flag | if n > 1 { 0x80 } else { 0 });
                if o != 255 {
                    out.push(o);
                }
                if n > 1 {
                    out.push((n - 1) as u8);
                }
                i += n;
            }
        }
        out
    }

    fn base64(s: &str) -> Vec<u8> {
        let val = |c: u8| match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            _ => 63,
        };
        let mut out = Vec::new();
        let (mut acc, mut bits) = (0u32, 0);
        for c in s.bytes().filter(|&c| c != b'=') {
            acc = (acc << 6) | val(c) as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
            }
        }
        out
    }

    /// Published test vector from rbx-dom PR 444 (two chunks at (0,0,0) and
    /// (1,0,0), each with Water at local (0,0,0) and Pavement at (1,0,0)).
    const RBXDOM_VECTOR: &str = "AQUAAAAAAAAAAAAAAAABFoD/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP0AAAAAAAAAAAABAAABFoD/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP+A/4D/gP0=";

    /// A newer material slot (index 23, which saved places do use)
    /// decodes, names a real Enum.Material and saves back byte for byte.
    /// Before, one such voxel failed the whole grid and the place opened with
    /// no terrain at all.
    #[test]
    fn terrain_keeps_newer_material_slots() {
        let mut bytes = base64(RBXDOM_VECTOR);
        // Each chunk's Pavement voxel (flag 0x16 after the Water voxel 0x01) becomes index 23.
        let mut swapped = 0;
        for i in 0..bytes.len() - 2 {
            if bytes[i..i + 3] == [0x01, 0x16, 0x80] {
                bytes[i + 1] = 0x17;
                swapped += 1;
            }
        }
        assert_eq!(swapped, 2);
        let v = Voxels::decode(&bytes).unwrap();
        assert_eq!(v.count(), 4);
        assert_eq!(v.get(1, 0, 0), (23, 1.0));
        assert_eq!(material_name(23), "Cardboard");
        assert_eq!(material_index("Rubber"), Some(30));
        assert!(materials_present(&v)[23]);
        assert_eq!(Voxels::decode(&v.encode()).unwrap().encode(), v.encode());
        assert_eq!(v.encode(), bytes);
        assert!(crate::terrain_mat::material(23, true).is_some());
        assert!(crate::terrain_mat::material(MATERIAL_SLOTS as u8, true).is_none());
        let mut past = bytes.clone();
        let at = past.iter().position(|&b| b == 0x17).unwrap();
        past[at] = MATERIAL_SLOTS as u8;
        assert!(Voxels::decode(&past).is_err());
    }

    #[test]
    fn terrain_decodes_published_vector() {
        let bytes = base64(RBXDOM_VECTOR);
        let v = Voxels::decode(&bytes).unwrap();
        assert_eq!(v.count(), 4);
        assert_eq!(v.chunk_count(), 2);
        assert_eq!(v.get(0, 0, 0), (WATER, 1.0));
        assert_eq!(v.get(1, 0, 0), (22, 1.0));
        assert_eq!(v.get(32, 0, 0), (WATER, 1.0));
        assert_eq!(v.get(33, 0, 0), (22, 1.0));
        assert_eq!(v.get(2, 0, 0), (0, 0.0));
        assert_eq!(material_name(v.get(33, 0, 0).0), "Pavement");
        assert_eq!(v.bounds(), Some(([0, 0, 0], [33, 0, 0])));
        // Our test encoder must reproduce it byte for byte.
        let cells: HashMap<[i32; 3], Cell> = [
            ([0, 0, 0], (WATER, 255, None)),
            ([1, 0, 0], (22, 255, None)),
            ([32, 0, 0], (WATER, 255, None)),
            ([33, 0, 0], (22, 255, None)),
        ]
        .into_iter()
        .collect();
        assert_eq!(encode(&cells), bytes);
    }

    #[test]
    fn terrain_roundtrip() {
        let mut cells: HashMap<[i32; 3], Cell> = HashMap::new();
        cells.insert([0, 0, 0], (2, 255, None));
        cells.insert([-1, -1, -1], (8, 127, None));
        cells.insert([-33, 5, 40], (10, 0, None));
        cells.insert([5, -70, 3], (3, 100, Some(255)));
        cells.insert([6, -70, 3], (WATER, 200, None));
        for x in 100..400 {
            cells.insert([x, 7, -2], (14, 255, None)); // long run crossing chunks
        }
        let v = Voxels::decode(&encode(&cells)).unwrap();
        assert_eq!(v.count(), cells.len());
        for (p, (m, o, _)) in &cells {
            let (gm, go) = v.get(p[0], p[1], p[2]);
            assert_eq!(gm, *m, "material at {p:?}");
            assert!(
                (go - occupancy_from_byte(*o)).abs() < 1e-6,
                "occupancy at {p:?}"
            );
        }
        assert!((v.get(-1, -1, -1).1 - 0.5).abs() < 1e-6);
        assert!((v.get(-33, 5, 40).1 - 1.0 / 256.0).abs() < 1e-6);
        assert!((v.water(5, -70, 3) - 1.0).abs() < 1e-6);
        assert!((v.water(6, -70, 3) - occupancy_from_byte(200)).abs() < 1e-6);
        assert_eq!(v.water(0, 0, 0), 0.0);
        assert_eq!(v.get(1, 0, 0), (0, 0.0));
        assert_eq!(v.bounds(), Some(([-33, -70, -2], [399, 7, 40])));
        assert_eq!(v.world_bounds().unwrap().1, [1600.0, 32.0, 164.0]);
        assert_eq!(voxel_center([0, 0, -1]), [2.0, 2.0, -2.0]);
    }

    #[test]
    fn terrain_rejects_bad_input() {
        assert_eq!(Voxels::decode(&[]).unwrap().count(), 0);
        assert!(Voxels::decode(&[1]).is_err());
        assert!(Voxels::decode(&[2, 5]).unwrap_err().contains("version"));
        assert!(Voxels::decode(&[1, 9]).is_err());
        let mut b = vec![1, 5];
        b.extend_from_slice(&[0; 12]);
        assert!(Voxels::decode(&b).unwrap_err().contains("truncated"));
        let mut over = b.clone();
        for _ in 0..127 {
            over.extend_from_slice(&[0x80, 255]);
        }
        over.extend_from_slice(&[0, 0x80, 255]); // 32513 + 256 > 32768
        assert!(Voxels::decode(&over).unwrap_err().contains("past the end"));
        let mut unk = b.clone();
        unk.push(63);
        assert!(Voxels::decode(&unk)
            .unwrap_err()
            .contains("unknown material"));
        // Header + one empty chunk is a valid, empty grid.
        let mut air = b.clone();
        for _ in 0..128 {
            air.extend_from_slice(&[0x80, 255]);
        }
        let v = Voxels::decode(&air).unwrap();
        assert_eq!(
            (v.count(), v.bounds().is_none(), build_meshes(&v).len()),
            (0, true, 0)
        );
    }

    #[test]
    fn terrain_decodes_other_chunk_sizes() {
        // Exponent 1 (2^3 chunks): chunk (-1,0,3) => voxels x -2..-1, z 6..7.
        let mut b = vec![1, 1];
        let d = [
            (-1i32).to_be_bytes(),
            0i32.to_be_bytes(),
            3i32.to_be_bytes(),
        ];
        for k in 0..4 {
            for a in &d {
                b.push(a[k]);
            }
        }
        // index 1 = (x=1,z=0,y=0) Rock; index 6 = (x=0,z=1,y=1) Snow half.
        b.extend_from_slice(&[0, 8, 0x80, 3, 0x40 | 10, 127, 0]);
        let v = Voxels::decode(&b).unwrap();
        assert_eq!(v.count(), 2);
        assert_eq!(v.get(-1, 0, 6).0, 8);
        assert_eq!(v.get(-2, 1, 7).0, 10);
    }

    #[test]
    fn terrain_material_names() {
        assert_eq!(material_name(0), "Air");
        assert_eq!(material_name(1), "Water");
        assert_eq!(material_name(2), "Grass");
        assert_eq!(material_name(3), "Slate");
        assert_eq!(material_name(8), "Rock");
        assert_eq!(material_name(22), "Pavement");
        assert_eq!(material_name(23), "Cardboard");
        assert_eq!(material_name(30), "Rubber");
        assert_eq!(material_name(MATERIAL_SLOTS as u8), "Unknown");
        assert_eq!(material_index("LeafyGrass"), Some(19));
        assert!(is_water(1) && !is_water(2));
        for m in 0..MATERIAL_SLOTS as u8 {
            assert_eq!(material_index(material_name(m)), Some(m));
        }
    }

    fn block(min: [i32; 3], max: [i32; 3], c: Cell) -> HashMap<[i32; 3], Cell> {
        let mut cells = HashMap::new();
        for x in min[0]..=max[0] {
            for y in min[1]..=max[1] {
                for z in min[2]..=max[2] {
                    cells.insert([x, y, z], c);
                }
            }
        }
        cells
    }

    fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
        [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
    }
    fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    }
    fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
        a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
    }

    /// Closed, consistently wound, outward-facing surface around `center`.
    fn check_closed(m: &MaterialMesh, center: [f32; 3]) {
        assert_eq!(m.indices.len() % 3, 0);
        let mut directed: HashMap<(u32, u32), u32> = HashMap::new();
        for t in m.indices.chunks(3) {
            for k in 0..3 {
                *directed.entry((t[k], t[(k + 1) % 3])).or_default() += 1;
            }
            let p = [0, 1, 2].map(|k| m.positions[t[k] as usize]);
            let n = cross(sub(p[1], p[0]), sub(p[2], p[0]));
            let c = [0, 1, 2].map(|k| (p[0][k] + p[1][k] + p[2][k]) / 3.0);
            assert!(dot(n, sub(c, center)) > 0.0, "triangle faces inward");
        }
        for (&(a, b), &n) in &directed {
            assert_eq!(n, 1, "edge used twice in the same direction");
            assert_eq!(directed.get(&(b, a)), Some(&1), "open edge");
        }
        for (p, n) in m.positions.iter().zip(&m.normals) {
            assert!(dot(*n, sub(*p, center)) > 0.0, "normal points inward");
            assert!((dot(*n, *n) - 1.0).abs() < 1e-4);
        }
        // Euler characteristic of a sphere.
        let (v, e, f) = (
            m.positions.len() as i64,
            directed.len() as i64 / 2,
            m.indices.len() as i64 / 3,
        );
        assert_eq!(v - e + f, 2);
    }

    #[test]
    fn terrain_block_meshes_closed() {
        let v = Voxels::decode(&encode(&block([0, 0, 0], [2, 2, 2], (2, 255, None)))).unwrap();
        assert_eq!(v.count(), 27);
        let meshes = build_meshes(&v);
        assert_eq!(meshes.len(), 1);
        let m = &meshes[0];
        assert_eq!(m.material, 2);
        check_closed(m, [6.0, 6.0, 6.0]);
        // Flat faces half a voxel outside the full voxels (0..12 studs),
        // as Studio's slab tops: -2..14.
        for k in 0..3 {
            let lo = m.positions.iter().map(|p| p[k]).fold(f32::MAX, f32::min);
            let hi = m.positions.iter().map(|p| p[k]).fold(f32::MIN, f32::max);
            assert!(
                (lo + 2.0).abs() < 1e-4 && (hi - 14.0).abs() < 1e-4,
                "axis {k}: {lo}..{hi}"
            );
        }
        let (cp, ci) = collision_mesh(&meshes);
        assert_eq!((cp.len(), ci.len()), (m.positions.len(), m.indices.len()));
    }

    #[test]
    fn terrain_block_across_chunk_corner_is_welded() {
        // 4x4x4 block straddling the corner shared by 8 chunks. Grass: no
        // deform (Rock's Studio shift, ±0.3 voxel, can fold so small a block).
        let v = Voxels::decode(&encode(&block([-2, -2, -2], [1, 1, 1], (2, 255, None)))).unwrap();
        assert_eq!(v.chunk_count(), 8);
        let meshes = build_meshes(&v);
        assert_eq!(meshes.len(), 1);
        check_closed(&meshes[0], [0.0, 0.0, 0.0]);
    }

    #[test]
    fn studio_cell_hash_matches_the_exe() {
        // Vectors from Studio 0.744's mesher .
        for (gc, h) in [
            ([0, 0, 0], 0xbbd5_f441u32),
            ([1, 0, 0], 0x8bda_f8ed),
            ([0, 1, 0], 0xca9d_309c),
            ([0, 0, 1], 0x122c_1148),
            ([-1, -1, -1], 0x70fb_a62c),
            ([10, -3, 7], 0x93b6_6c34),
            ([-100, 25, 300], 0x8169_a389),
        ] {
            assert_eq!(studio_cell_hash(gc), h, "{gc:?}");
        }
        assert_eq!(cell_rand([0, 0, 0]), 65);
        assert_eq!(cell_rand([1, 0, 0]), 237);
    }

    #[test]
    fn studio_axis_bands_and_faces() {
        let h = 0.7071;
        for (n, cube, axis) in [
            ([0.0, 1.0, 0.0], false, 8),
            ([0.3, 0.95, 0.0], false, 8),
            ([0.8, 0.6, 0.0], false, 9),
            ([-0.8, 0.6, 0.0], false, 10),
            ([0.0, 0.6, 0.8], false, 11),
            ([0.0, 0.6, -0.8], false, 12),
            ([1.0, 0.0, 0.0], false, 0),
            ([-1.0, 0.0, 0.0], false, 1),
            ([0.0, 0.0, 1.0], false, 2),
            ([0.0, 0.0, -1.0], false, 3),
            ([h, 0.0, h], false, 4),
            ([h, 0.0, -h], false, 5),
            ([-h, 0.0, h], false, 6),
            ([-h, 0.0, -h], false, 7),
            ([0.9, 0.0, 0.3], false, 0),
            ([0.7, -0.7, 0.0], false, 14),
            ([0.0, -0.7, -0.7], false, 17),
            ([0.0, -1.0, 0.0], false, 13),
            ([0.6, 0.8, 0.0], true, 8),
            ([h, 0.0, h], true, 2),
            ([0.9, 0.3, 0.1], true, 0),
            ([0.1, -0.9, 0.1], true, 13),
        ] {
            assert_eq!(studio_axis(n, cube), axis, "{n:?} cube {cube}");
        }
        assert_eq!((0..18).map(face_of_axis).collect::<Vec<_>>(),
            [1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 2, 2, 2, 2, 2]);
        // The U / V tables are unit length but for 0.7 on the diagonals.
        for i in 0..18 {
            for t in [AXIS_U[i], AXIS_V[i]] {
                let l = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
                assert!((l - 1.0).abs() < 1e-6 || (l - 0.98995).abs() < 1e-4, "{i}: {l}");
            }
        }
    }

    #[test]
    fn flat_ground_splits_like_studio_and_carries_each_cells_byte() {
        // A one-material slab: every quad splits along q1–q3 (Studio's quad
        // emitter), every top corner is on axis 8 and shows its top texture,
        // and corner k's random byte is the hash of its own cell.
        let v = Voxels::decode(&encode(&block([0, 0, 0], [5, 1, 5], (2, 255, None)))).unwrap();
        let tris = chunk_triangles(&v, [0, 0, 0], &|_| false);
        let mut tops = 0;
        for t in tris.chunks_exact(3) {
            if t.iter().any(|v| v.normal[1] < 120) {
                continue;
            }
            tops += 1;
            for v in t {
                let corner = v.normal[3] as usize;
                assert_eq!(v.axis[corner], 8);
                assert_eq!(v.palette[corner], palette(2, 0));
                // The slab's top lies on its cell's upper face (crossing at
                // (255 + 1) / 256): the cell is the one below that boundary.
                let gc = [0, 1, 2].map(|k| (v.pos[k] / VOXEL - 0.5 - 1e-3).floor() as i32);
                assert_eq!(v.rand[corner], cell_rand(gc), "{:?}", v.pos);
            }
            // The two triangles of a q1–q3 split share the diagonal that runs
            // from (x−1, z) to (x, z−1) on Studio's +Y quad: the corners of a
            // triangle never lie on one row and one column both.
            let p = t.iter().map(|v| (v.pos[0], v.pos[2])).collect::<Vec<_>>();
            let same_x = p.iter().filter(|q| (q.0 - p[0].0).abs() < 1e-3).count();
            let same_z = p.iter().filter(|q| (q.1 - p[0].1).abs() < 1e-3).count();
            assert!(same_x <= 2 && same_z <= 2);
        }
        assert!(tops > 0);
    }

    #[test]
    fn deform_is_one_mode_per_material() {
        let s = |m: u8| crate::terrain_mat::material(m, false).unwrap().shape;
        let rock = s(8);
        assert!(rock.shift > 0.29 && rock.quantize == 0.0 && !rock.cubify && rock.hardsoft);
        let brick = s(5);
        assert!(brick.cubify && brick.shift == 0.0 && brick.quantize == 0.0 && !brick.hardsoft);
        let cobble = s(17);
        assert!(cobble.quantize > 0.14 && cobble.shift == 0.0 && cobble.hardsoft);
        assert!(!s(2).cubify && s(2).shift == 0.0 && s(2).quantize == 0.0);
    }

    #[test]
    fn terrain_two_materials_and_water() {
        let mut cells = block([0, 0, 0], [1, 1, 1], (2, 255, None));
        cells.extend(block([2, 0, 0], [3, 1, 1], (8, 255, None)));
        cells.extend(block([0, 0, 5], [1, 1, 6], (WATER, 255, None)));
        // Water touching solid: its closed surface extends beneath the bank.
        cells.extend(block([4, 0, 0], [4, 1, 1], (WATER, 255, None)));
        let v = Voxels::decode(&encode(&cells)).unwrap();
        let meshes = build_meshes(&v);
        let mats: Vec<u8> = meshes.iter().map(|m| m.material).collect();
        assert_eq!(mats, vec![WATER, 2, 8]);
        let water = &meshes[0];
        assert!(is_water(water.material));
        // Native bank preprocessing permits overlap beneath the rock.
        // The separate pool keeps its own bounds.
        assert!(water
            .positions
            .iter()
            .all(|p| p[0] >= 6.0 - 1e-4 || p[2] >= 18.0 - 1e-4));
        assert!(water.positions.iter().any(|p| p[0] < 14.0 && p[2] < 18.0),
            "touching water must cover the bank intersection");
        let (pos, idx) = collision_mesh(&meshes);
        assert!(!pos.is_empty() && idx.len() % 3 == 0);
    }

    /// Run with: cargo test --release -p rustudio-core --lib terrain_perf -- --ignored --nocapture
    #[test]
    #[ignore]
    fn terrain_perf() {
        let mut cells = HashMap::new();
        for x in -256..256 {
            for z in -256..256 {
                let h = 8 + ((x as f32 * 0.05).sin() * 6.0 + (z as f32 * 0.07).cos() * 6.0) as i32;
                for y in -4..h {
                    let top = y == h - 1;
                    cells.insert(
                        [x, y, z],
                        (if top { 2 } else { 8 }, if top { 160 } else { 255 }, None),
                    );
                }
            }
        }
        let bytes = encode(&cells);
        let t = crate::time::Instant::now();
        let v = Voxels::decode(&bytes).unwrap();
        let td = t.elapsed();
        let t = crate::time::Instant::now();
        let meshes = build_meshes(&v);
        let tm = t.elapsed();
        let tris: usize = meshes.iter().map(|m| m.indices.len() / 3).sum();
        println!(
            "{} voxels, {} bytes: decode {td:?}, mesh {tm:?}, {tris} triangles",
            v.count(),
            bytes.len()
        );
    }

    #[test]
    fn coarse_levels_mesh_scaled_and_mark_their_neighbours() {
        let rock = material_index("Rock").unwrap();
        let cells: Vec<_> = (0..27).map(|i| ([i % 3, i / 3 % 3, i / 9], (rock, 255, 0))).collect();
        let cube = |_: u8| false;
        let mut fine = LodTerrain::default();
        fine.write(0, cells.clone());
        let mut coarse = LodTerrain::default();
        coarse.write(3, cells);
        // The chunk of cell (0, 0, 0) and the 26 around it.
        assert_eq!(coarse.dirty.len(), 27);
        assert!(coarse.dirty.contains(&(3, [-1, -1, -1])) && coarse.dirty.contains(&(3, [1, 1, 1])));
        let mesh = |t: &mut LodTerrain| t.take_meshes(&cube).into_iter().find(|m| m.key == [0, 0, 0]).unwrap().solid;
        let (a, b) = (mesh(&mut fine), mesh(&mut coarse));
        assert!(!a.is_empty());
        assert!(coarse.dirty.is_empty());
        // The same surface, eight times the size: a cell of level 3 is 8 voxels.
        assert_eq!(a.len(), b.len());
        for (a, b) in a.iter().zip(&b) {
            assert_eq!(a.pos.map(|p| p * 8.0), b.pos);
        }
    }

    #[test]
    fn coarse_water_keeps_its_drop_below_the_surface() {
        let cells: Vec<_> = (0..9).map(|i| ([i % 3, 0, i / 3], (WATER, 255, 0))).collect();
        let water = |level: u8| {
            let mut t = LodTerrain::default();
            t.write(level, cells.clone());
            let m = t.take_meshes(&|_| false).into_iter().find(|m| m.key == [0, 0, 0]).unwrap();
            assert!(m.solid.is_empty());
            m.water.expect("a water surface").positions
        };
        let (a, b) = (water(0), water(3));
        assert_eq!(a.len(), b.len());
        for (a, b) in a.iter().zip(&b) {
            assert_eq!([a[0] * 8.0, (a[1] + WATER_RAY_DROP) * 8.0 - WATER_RAY_DROP, a[2] * 8.0], *b);
        }
    }

    #[test]
    fn distant_water_uniform_matches_lod0_height_and_winding() {
        let mut v = Voxels::empty();
        // 3x3 chunk ocean slab from y=2..12 in chunk y=0 (both top and bottom water-to-air interfaces).
        v.fill_box([-32, 2, -32], [64, 12, 64], WATER);
        let key = [0, 0, 0];
        let lod0 = chunk_water_mesh(&v, key).expect("lod0 ocean chunk");
        let distant = distant_water_tile_mesh(&v, &[key]).expect("distant ocean chunk");

        // Uniform ocean chunk has 2 interfaces (top + bottom): 2 quads = 4 triangles (12 indices)
        // vs 4,096 triangles (12,288 indices) in LOD 0.
        assert_eq!(distant.indices.len(), 12, "expected 2 quads (top+bottom)");
        assert!(lod0.indices.len() >= 12_000);

        let y_bounds = |m: &MaterialMesh| {
            let lo = m.positions.iter().map(|p| p[1]).fold(f32::INFINITY, f32::min);
            let hi = m.positions.iter().map(|p| p[1]).fold(f32::NEG_INFINITY, f32::max);
            (lo, hi)
        };
        let (lod_lo, lod_hi) = y_bounds(&lod0);
        let (dist_lo, dist_hi) = y_bounds(&distant);
        assert!((lod_lo - dist_lo).abs() < 1e-4, "bottom y mismatch: lod0={lod_lo} dist={dist_lo}");
        assert!((lod_hi - dist_hi).abs() < 1e-4, "top y mismatch: lod0={lod_hi} dist={dist_hi}");

        // Check geometric cross-product winding matches vertex normals (+Y top, -Y bottom).
        for tri in distant.indices.chunks_exact(3) {
            let p = [0, 1, 2].map(|i| glam::Vec3::from(distant.positions[tri[i] as usize]));
            let face_n = (p[1] - p[0]).cross(p[2] - p[0]).normalize();
            let v_n = glam::Vec3::from(distant.normals[tri[0] as usize]);
            assert!(face_n.dot(v_n) > 0.99, "winding mismatch: face={face_n:?} vert={v_n:?}");
        }
    }

    #[test]
    fn distant_water_greedy_mixed_shoreline_reduces_triangles_and_matches_height() {
        let sand = material_index("Sand").unwrap();
        let mut v = Voxels::empty();
        // Flat water slab across 3x3 chunks, with a small sand island in the center of [0,0,0].
        v.fill_box([-32, 0, -32], [64, 8, 64], WATER);
        v.fill_box([12, 0, 12], [20, 12, 20], sand);
        let key = [0, 0, 0];
        let lod0 = chunk_water_mesh(&v, key).expect("lod0 mixed shoreline chunk");
        let distant = distant_water_tile_mesh(&v, &[key]).expect("distant mixed shoreline chunk");

        // Greedy merging collapses the flat ocean surround while keeping the shoreline intact.
        assert!(
            distant.indices.len() * 4 < lod0.indices.len(),
            "expected >4x triangle reduction on mixed shoreline chunk: dist={} lod0={}",
            distant.indices.len(),
            lod0.indices.len()
        );
        let max_y = |m: &MaterialMesh| m.positions.iter().map(|p| p[1]).fold(f32::NEG_INFINITY, f32::max);
        assert!(
            (max_y(&lod0) - max_y(&distant)).abs() < 1e-3,
            "top water height mismatch: lod0={} dist={}",
            max_y(&lod0),
            max_y(&distant)
        );
    }

    #[test]
    fn distant_solid_uniform_and_coarse_preserve_thin_slabs_and_height() {
        let sand = material_index("Sand").unwrap();
        let grass = material_index("Grass").unwrap();
        let cube = |_: u8| false;

        // 1. Uniform flat sand seabed across 3x3 chunks: collapses to 2 quads (12 verts) at exact height.
        let mut flat = Voxels::empty();
        flat.fill_box([-32, 4, -32], [64, 6, 64], sand);
        let lod0_flat = chunk_triangles(&flat, [0, 0, 0], &cube);
        let dist_flat = distant_solid_tile_mesh(&flat, &[[0, 0, 0]], &cube, 2);
        assert_eq!(dist_flat.len(), 12, "expected 2 quads (top+bottom) for uniform flat solid chunk");
        let top_y = |verts: &[TerrainVertex]| verts.iter().map(|v| v.pos[1]).fold(f32::NEG_INFINITY, f32::max);
        assert!((top_y(&lod0_flat) - top_y(&dist_flat)).abs() < 1e-3);

        // 2. Mixed chunk with a thin 1-voxel floor + mound: coarse mesher preserves it with far fewer tris.
        let mut mixed = Voxels::empty();
        mixed.fill_box([0, 4, 0], [32, 5, 32], sand);
        mixed.fill_box([10, 5, 10], [22, 12, 22], grass);
        let lod0_mixed = chunk_triangles(&mixed, [0, 0, 0], &cube);
        let dist_mixed = distant_solid_tile_mesh(&mixed, &[[0, 0, 0]], &cube, 2);
        assert!(!dist_mixed.is_empty(), "thin 1-voxel slab must not vanish at coarse LOD");
        assert!(
            dist_mixed.len() * 4 < lod0_mixed.len(),
            "expected >4x vertex reduction: dist={} lod0={}",
            dist_mixed.len(),
            lod0_mixed.len()
        );
    }

    #[test]
    fn fill_box_replace_preserves_exact_occupancy_and_clear() {
        let grass = material_index("Grass").unwrap();
        let rock = material_index("Rock").unwrap();
        let sand = material_index("Sand").unwrap();

        // Fill a box with full Grass, verify exact cell count and Air clearing.
        let mut v = Voxels::empty();
        v.fill_box([-2, 0, -1], [2, 2, 1], grass);
        assert_eq!(v.count(), 4 * 2 * 2);
        assert_eq!(v.get_raw([-2, 0, -1]), (grass, 255, 0));
        assert_eq!(v.get_raw([1, 1, 0]), (grass, 255, 0));
        assert_eq!(v.get_raw([2, 0, 0]), (0, 0, 0));

        // Air fill_box clears only inside the target range and frees empty chunks.
        v.fill_box([-2, 0, -1], [0, 2, 1], 0);
        assert_eq!(v.count(), 2 * 2 * 2);
        assert_eq!(v.get_raw([-1, 0, 0]), (0, 0, 0));
        assert_eq!(v.get_raw([0, 0, 0]), (grass, 255, 0));

        // ReplaceMaterial must preserve every single raw occupancy byte (1..=255)
        // and shoreline water with zero rounding drift.
        v.clear();
        assert_eq!(v.count(), 0);
        assert_eq!(v.chunk_count(), 0);
        for b in 1u8..=255 {
            let w = if b < 255 && b % 2 == 0 { 128u16 } else { 0u16 };
            v.set_raw_many([([b as i32, 0, 0], (grass, b, w))]);
        }
        v.set_raw_many([([0, 1, 0], (sand, 200, 0))]);
        v.replace([0, 0, 0], [256, 2, 1], grass, rock);
        for b in 1u8..=255 {
            let expected_w = if b < 255 && b % 2 == 0 { 128u16 } else { 0u16 };
            assert_eq!(
                v.get_raw([b as i32, 0, 0]),
                (rock, b, expected_w),
                "occupancy byte {b} must not drift on replace"
            );
        }
        // Unmatched material stays untouched.
        assert_eq!(v.get_raw([0, 1, 0]), (sand, 200, 0));

        // Replacing with Air clears matching cells.
        v.replace([1, 0, 0], [11, 1, 1], rock, 0);
        for b in 1..=10 {
            assert_eq!(v.get_raw([b, 0, 0]), (0, 0, 0));
        }
        assert_eq!(v.get_raw([11, 0, 0]), (rock, 11, 0));

        // Replacing Air with a solid material fills empty cells at full occupancy.
        v.replace([1, 0, 0], [4, 1, 1], 0, sand);
        for b in 1..=3 {
            assert_eq!(v.get_raw([b, 0, 0]), (sand, 255, 0));
        }

        // Carving Air via `fill` over an untouched partial voxel must not drift its byte.
        v.clear();
        v.set_raw_many([([0, 0, 0], (rock, 64, 0))]);
        // Carve centered at x = 6 (dist to cell 0 center x = 2 is 4 -> share = 0.5 - (4 - 3)/4 = 0.25 -> left = 0.75 > 65/256).
        v.fill([3.0, 0.0, 0.0], [9.0, 4.0, 4.0], 0, |c| (c[0] - 6.0).abs() - 3.0);
        assert_eq!(v.get_raw([0, 0, 0]), (rock, 64, 0));
    }

    #[test]
    fn world_to_cell_and_prefer_boundary_tie_breaking() {
        let grass = material_index("Grass").unwrap();
        // Pure coordinate conversions, including negative coordinates.
        assert_eq!(Voxels::world_to_cell([0.0, 0.0, 0.0]), [0, 0, 0]);
        assert_eq!(Voxels::world_to_cell([3.99, 4.0, 7.99]), [0, 1, 1]);
        assert_eq!(Voxels::world_to_cell([-0.01, -4.0, -4.01]), [-1, -1, -2]);
        assert_eq!(Voxels::cell_corner_to_world([-1, -2, 3]), [-4.0, -8.0, 12.0]);
        assert_eq!(Voxels::cell_center_to_world([-1, -2, 3]), [-2.0, -6.0, 14.0]);

        let mut v = Voxels::empty();
        v.set([0, 0, 0], grass, 1.0);
        v.set([-2, 0, 0], grass, 1.0);

        // Upper Y face boundary of solid cell [0,0,0] at y = 4.0 (default cell [0,1,0] is Air).
        assert_eq!(v.world_to_cell_prefer_solid([2.0, 4.0, 2.0]), [0, 0, 0]);
        assert_eq!(v.world_to_cell_prefer_empty([2.0, 4.0, 2.0]), [0, 1, 0]);
        // Slight floating-point jitter just above/below the face.
        assert_eq!(v.world_to_cell_prefer_solid([2.0, 4.005, 2.0]), [0, 0, 0]);
        assert_eq!(v.world_to_cell_prefer_empty([2.0, 3.995, 2.0]), [0, 1, 0]);

        // Lower Y face boundary of solid cell [0,0,0] at y = 0.0 (default cell [0,0,0] is Solid).
        assert_eq!(v.world_to_cell_prefer_solid([2.0, 0.0, 2.0]), [0, 0, 0]);
        assert_eq!(v.world_to_cell_prefer_empty([2.0, 0.0, 2.0]), [0, -1, 0]);

        // Negative boundary x = -4.0 between solid [-2,0,0] and empty [-1,0,0].
        assert_eq!(v.world_to_cell_prefer_solid([-4.0, 2.0, 2.0]), [-2, 0, 0]);
        assert_eq!(v.world_to_cell_prefer_empty([-4.0, 2.0, 2.0]), [-1, 0, 0]);

        // 8-cell corner at (4.0, 4.0, 4.0): only [0,0,0] is solid.
        assert_eq!(v.world_to_cell_prefer_solid([4.0, 4.0, 4.0]), [0, 0, 0]);
        assert_eq!(v.world_to_cell_prefer_empty([4.0, 4.0, 4.0]), [1, 1, 1]);

        // Interior point well away from boundaries always returns its own cell.
        assert_eq!(v.world_to_cell_prefer_solid([2.0, 6.0, 2.0]), [0, 1, 0]);
        assert_eq!(v.world_to_cell_prefer_empty([2.0, 2.0, 2.0]), [0, 0, 0]);
    }

    #[test]
    fn any_solid_surface_tri_in_box_finds_ground_when_y_at_lz_is_air() {
        // Regression test for the lz-vs-ly Layer::Same indexing bug:
        // Solid ground slab at y = 0..=1 across the whole chunk, while y = 2..32 is Air.
        // Querying at z = 10..12 previously indexed `c.layers[lz]` (layers 10..12 = Air)
        // and silently skipped the entire ground slab at y = 0..=1.
        let grass = material_index("Grass").unwrap();
        let rock = material_index("Rock").unwrap();
        let mut v = Voxels::empty();
        v.fill_box([0, 0, 0], [32, 2, 32], grass);
        // Also add a rocky mound on top to test multi-Y-plane vertex cache reuse.
        v.fill_box([10, 2, 10], [16, 4, 16], rock);

        // Query strictly inside z in [10..12] voxels (40..48 studs), y near ground top (y=1 -> ~8 studs).
        let mut hit_tris = Vec::new();
        let found = v.any_solid_surface_tri_in_box([20.0, 4.0, 40.0], [28.0, 12.0, 48.0], |tri| {
            hit_tris.push(tri);
            false
        });
        assert!(!found);
        assert!(
            !hit_tris.is_empty(),
            "ground slab at y=0..=1 must NOT be skipped when layers[lz=10..12] are Air"
        );
        // Verify early-exit returns true on first matching triangle.
        assert!(v.any_solid_surface_tri_in_box([20.0, 4.0, 40.0], [28.0, 12.0, 48.0], |_| true));

        // Verify query triangles over the rock mound match `chunk_query_triangles` / `chunk_triangles`.
        let mut box_tris: Vec<[u32; 9]> = Vec::new();
        v.any_solid_surface_tri_in_box([32.0, 0.0, 32.0], [72.0, 24.0, 72.0], |tri| {
            box_tris.push([
                tri[0][0].to_bits(), tri[0][1].to_bits(), tri[0][2].to_bits(),
                tri[1][0].to_bits(), tri[1][1].to_bits(), tri[1][2].to_bits(),
                tri[2][0].to_bits(), tri[2][1].to_bits(), tri[2][2].to_bits(),
            ]);
            false
        });
        assert!(!box_tris.is_empty());

        let qtris = chunk_query_triangles(&v, [0, 0, 0], &|_| false);
        let rtris = chunk_triangles(&v, [0, 0, 0], &|_| false);
        assert_eq!(qtris.len(), rtris.len() / 3);
        for (qt, rt) in qtris.iter().zip(rtris.chunks_exact(3)) {
            assert_eq!(qt.0[0], rt[0].pos);
            assert_eq!(qt.0[1], rt[1].pos);
            assert_eq!(qt.0[2], rt[2].pos);
            assert_eq!(qt.1, [rt[0].palette[0] / 3, rt[0].palette[1] / 3, rt[0].palette[2] / 3]);
        }
        // Every box triangle (including bottom faces owned by chunk [0, -1, 0]) must
        // exist in `chunk_query_triangles` across the grid's solid surface chunks.
        let mut full_set: rustc_hash::FxHashSet<[[u32; 3]; 3]> = Default::default();
        for ck in v.solid_surface_chunks() {
            for &(p, _) in &chunk_query_triangles(&v, ck, &|_| false) {
                let mut key = p.map(|v| v.map(f32::to_bits));
                key.sort_unstable();
                full_set.insert(key);
            }
        }
        for bt in &box_tris {
            let mut key = [
                [bt[0], bt[1], bt[2]],
                [bt[3], bt[4], bt[5]],
                [bt[6], bt[7], bt[8]],
            ];
            key.sort_unstable();
            assert!(full_set.contains(&key), "cached box tri missing from chunk_query_triangles");
        }
    }

    #[test]
    fn decode_encode_roundtrip_bit_exact_uniform_mixed_and_shoreline() {
        let mut cells: HashMap<[i32; 3], Cell> = HashMap::new();
        // Chunk [0, 0, 0]:
        // - y = 0..4: uniform full Grass (Layer::Same)
        // - y = 4: mixed Grass + Rock + partial Sand + shoreline water, ending with Air run crossing into y = 5
        // - y = 5..8: uniform Air (run crosses y=4 -> y=5 boundary!)
        // - y = 8..10: uniform Water at partial occupancy 200 (Layer::Same)
        // - y = 10: mixed layer starting with Water(200) (run crosses y=9 -> y=10 boundary!)
        for y in 0..4 {
            for z in 0..32 {
                for x in 0..32 {
                    cells.insert([x, y, z], (2, 255, None));
                }
            }
        }
        for z in 0..20 {
            for x in 0..32 {
                let c = match (x + z) % 4 {
                    0 => (2, 255, None),
                    1 => (8, 128, None),
                    2 => (6, 90, Some(180)),
                    _ => (WATER, 200, None),
                };
                cells.insert([x, 4, z], c);
            }
        }
        for y in 8..10 {
            for z in 0..32 {
                for x in 0..32 {
                    cells.insert([x, y, z], (WATER, 200, None));
                }
            }
        }
        for x in 0..10 {
            cells.insert([x, 10, 0], (WATER, 200, None));
        }
        cells.insert([10, 10, 0], (14, 150, Some(42)));

        let reference = encode(&cells);
        let decoded = Voxels::decode(&reference).expect("decode reference");
        assert_eq!(decoded.count(), cells.len());
        // Uniform layers must remain `Layer::Same` directly out of `decode`.
        let ch = &decoded.chunks[&[0, 0, 0]];
        let mixed_count = ch.layers.iter().filter(|l| matches!(l, Layer::Mixed(_))).count();
        assert_eq!(mixed_count, 2, "only y=4 and y=10 should be Layer::Mixed");
        // Fast encoder must match the independent reference encoder byte-for-byte.
        let reencoded = decoded.encode();
        assert_eq!(reencoded, reference, "SmoothGrid wire bytes must be bit-for-bit identical");
        let decoded2 = Voxels::decode(&reencoded).expect("re-decode");
        assert_eq!(decoded2.encode(), reference);
        assert_eq!(decoded2.count(), decoded.count());
    }

    #[test]
    fn grass_template_table_small_slots_and_fast_skip_parity() {
        // 1. Precomputed grass_template table matches grass_template_compute bit-for-bit.
        for i in 0..1024 {
            let (b0, t0) = grass_template(i);
            let (b1, t1) = grass_template_compute(i);
            assert_eq!(b0.to_array().map(f32::to_bits), b1.map(f32::to_bits), "base {i}");
            assert_eq!(t0.to_array().map(f32::to_bits), t1.map(f32::to_bits), "tip {i}");
        }
        // 2. SmallSlots matches shuffled_slots exactly for counts 0..=80.
        for count in [0, 1, 3, 13, 16, 32, 64, 65, 80] {
            let mut s1 = crate::grass_stream::Stream::from_seed(12345 + count as u64);
            let mut s2 = crate::grass_stream::Stream::from_seed(12345 + count as u64);
            let v = s1.shuffled_slots(count);
            let sm = s2.shuffled_slots_small(count);
            assert_eq!(&*sm, &v[..], "count {count}");
            assert_eq!(s1.next(), s2.next(), "PRNG state after count {count}");
        }
        // 3. Fast-skip when no Grass in 3x3x3 neighborhood returns empty GrassGeometry.
        let mut rock_only = Voxels::empty();
        rock_only.fill_box([0, 0, 0], [32, 4, 32], material_index("Rock").unwrap());
        let g_rock = grass_geometry_density(&rock_only, [0, 0, 0], 0.7, 1.0);
        assert!(g_rock.vertices.is_empty());
        assert!(g_rock.cells.is_empty());
        assert_eq!(g_rock.batches[0].allocated, 0);
        assert_eq!(g_rock.batches[1].allocated, 0);

        // 4. Multi-region grass chunk (spanning 2x2 64-stud regions with mixed grass/rock fillers)
        // is deterministic and matches per-region sorted ordinals.
        let mut multi = Voxels::empty();
        for x in 0..32 {
            for z in 0..32 {
                let mat = if (x + z) % 3 == 0 { 8 } else { 2 };
                multi.set([x, 0, z], mat, 1.0);
            }
        }
        let g1 = grass_geometry_density(&multi, [0, 0, 0], 0.7, 1.0);
        let g2 = grass_geometry_density(&multi, [0, 0, 0], 0.7, 1.0);
        assert_eq!(bytemuck::cast_slice::<_, u8>(&g1.vertices), bytemuck::cast_slice::<_, u8>(&g2.vertices));
        assert_eq!(g1.cells.len(), g2.cells.len());
        assert!(g1.cells.len() >= 8, "chunk spanning 2x2 64-stud regions has >=4 regions x 2 batches");
        for (c1, c2) in g1.cells.iter().zip(&g2.cells) {
            assert_eq!(c1.lo, c2.lo);
            assert_eq!(c1.hi, c2.hi);
            assert_eq!(c1.near, c2.near);
            assert_eq!(c1.batch.allocated, c2.batch.allocated);
            assert_eq!(c1.batch.blades, c2.batch.blades);
            assert!(c1.batch.blades.windows(2).all(|w| w[0].0 < w[1].0));
        }
    }

    #[test]
    fn incremental_edits_match_full_finish_and_water_world_bounds() {
        let grass = material_index("Grass").unwrap();
        let rock = material_index("Rock").unwrap();
        let sand = material_index("Sand").unwrap();

        let assert_matches_finish = |v: &Voxels, label: &str| {
            let mut ref_v = v.clone();
            ref_v.finish();
            assert_eq!(v.count(), ref_v.count(), "{label}: count");
            assert_eq!(v.chunk_count(), ref_v.chunk_count(), "{label}: chunk_count");
            assert_eq!(v.encode(), ref_v.encode(), "{label}: encode");
            assert_eq!(v.water_world_bounds(), ref_v.water_world_bounds(), "{label}: water_world_bounds");
            for (k, c) in &v.chunks {
                let rc = &ref_v.chunks[k];
                assert_eq!(c.mat_mask, rc.mat_mask, "{label}: mat_mask at {k:?}");
                assert_eq!(c.water_bytes, rc.water_bytes, "{label}: water_bytes at {k:?}");
            }
        };

        let mut v = Voxels::empty();
        assert_eq!(v.water_world_bounds(), None);

        v.fill_box([-40, -4, -40], [40, 2, 40], grass);
        assert_matches_finish(&v, "fill_box grass");

        v.fill([0.0, 0.0, 0.0], [20.0, 20.0, 20.0], rock, |c| {
            ((c[0] - 10.0).powi(2) + (c[1] - 10.0).powi(2) + (c[2] - 10.0).powi(2)).sqrt() - 10.0
        });
        assert_matches_finish(&v, "fill rock ball");

        v.fill_box([64, 0, 64], [96, 4, 96], WATER);
        assert_matches_finish(&v, "fill_box water");
        assert_eq!(
            v.water_world_bounds(),
            Some(([256.0, 0.0, 256.0], [384.0, 128.0, 384.0]))
        );

        assert!(v.carve_ball_preserve_water([10.0, 10.0, 10.0], 8.0));
        assert_matches_finish(&v, "carve_ball_preserve_water");

        v.replace([-40, -4, -40], [40, 2, 40], grass, sand);
        assert_matches_finish(&v, "replace grass->sand");

        v.replace([64, 0, 64], [96, 4, 96], WATER, 0);
        assert_matches_finish(&v, "replace water->air");
        assert_eq!(v.water_world_bounds(), None);

        v.set_many([([100, 5, 100], rock, 0.75), ([101, 5, 100], 0, 0.0)]);
        assert_matches_finish(&v, "set_many");

        v.set_raw_many([([100, 5, 100], (0, 0, 0))]);
        assert_matches_finish(&v, "set_raw_many clear");
    }

    #[test]
    fn encode_physics_grid_classifies_mixed_water_and_solid_chunks() {
        fn decode_pg(b: &[u8]) -> [Vec<[i32; 3]>; 3] {
            assert_eq!(b[0], 2, "PhysicsGrid version 2");
            assert_eq!(b[1], 3, "PhysicsGrid chunk shift 3");
            let mut pos = 2usize;
            let mut lists: [Vec<[i32; 3]>; 3] = Default::default();
            for list in &mut lists {
                let count = u32::from_be_bytes(b[pos..pos + 4].try_into().unwrap()) as usize;
                pos += 4;
                let mut cur = [0i32; 3];
                for _ in 0..count {
                    let off = &b[pos..pos + 12];
                    pos += 12;
                    let mut d = [0u32; 3];
                    for k in 0..4 {
                        for a in 0..3 {
                            d[a] = (d[a] << 8) | off[k * 3 + a] as u32;
                        }
                    }
                    for a in 0..3 {
                        cur[a] = cur[a].wrapping_add(d[a] as i32);
                    }
                    list.push(cur);
                }
            }
            assert_eq!(pos, b.len(), "no trailing bytes");
            lists
        }

        // 1. Empty terrain encodes to the 14-byte empty header.
        assert_eq!(Voxels::empty().encode_physics_grid(), Voxels::EMPTY_PHYSICS_GRID);

        // 2. A single solid voxel at (0,0,0) touches chunk (0,0,0) and its
        //    (-1) neighbors via the 1-voxel halo: all 8 chunks [-1..=0]^3 are mixed.
        let mut single = Voxels::empty();
        single.set([0, 0, 0], 2, 1.0);
        let [mixed, water, solid] = decode_pg(&single.encode_physics_grid());
        assert_eq!(mixed.len(), 8);
        assert_eq!(mixed[0], [-1, -1, -1]);
        assert_eq!(mixed[7], [0, 0, 0]);
        assert!(water.is_empty());
        assert!(solid.is_empty());

        // 3. A 24x24x24 solid block covering voxels [-8..16)^3 (chunks [-1..=1]^3)
        //    makes center chunk (0,0,0) fully enclosed (10^3 box [-1..=8] all solid)
        //    -> list[2] has (0,0,0), while surrounding chunks are in list[0].
        let mut block = Voxels::empty();
        block.fill_box([-8, -8, -8], [16, 16, 16], 2);
        let [mixed, water, solid] = decode_pg(&block.encode_physics_grid());
        assert_eq!(solid, vec![[0, 0, 0]]);
        assert!(water.is_empty());
        assert!(!mixed.contains(&[0, 0, 0]));
        assert!(mixed.contains(&[-2, -2, -2]));
        assert!(mixed.contains(&[2, 2, 2]));

        // 4. A 24x24x24 water block puts its interior chunk (0,0,0) in list[1].
        let mut pool = Voxels::empty();
        pool.fill_box([-8, -8, -8], [16, 16, 16], WATER);
        let [mixed, water, solid] = decode_pg(&pool.encode_physics_grid());
        assert_eq!(water, vec![[0, 0, 0]]);
        assert!(solid.is_empty());
        assert!(!mixed.contains(&[0, 0, 0]));
    }

    #[test]
    fn fill_water_matches_full_fill_and_worker_pool_handles_nesting_and_panics() {
        // 1. Grid::fill_water matches Grid::fill(..., true) bit-for-bit on water & water_kind.
        let mut v = Voxels::empty();
        v.fill_box([-8, -4, -8], [40, 4, 40], 2);
        v.fill_box([-8, 0, -8], [16, 6, 16], WATER);
        v.set_raw_many([([16, 4, 4], (2, 127, 192))]);
        let mut g_full = Grid::new();
        let (_, _, any_full) = g_full.fill(&v, [0, 0, 0], true);
        let mut g_water = Grid::new();
        let any_water = g_water.fill_water(&v, [0, 0, 0]);
        assert_eq!(any_water, any_full);
        assert_eq!(g_water.water_kind, g_full.water_kind);
        assert_eq!(
            g_water.water.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
            g_full.water.iter().map(|x| x.to_bits()).collect::<Vec<_>>()
        );

        // 2. Persistent worker pool preserves order and supports nested/re-entrant calls without deadlock.
        let items: Vec<i32> = (0..32).collect();
        let nested = per_item(&items, |&x| {
            let inner = per_item(&[x, x + 1, x + 2], |&y| y * 3);
            inner.into_iter().sum::<i32>()
        });
        let expected: Vec<i32> = items.iter().map(|&x| (x + (x + 1) + (x + 2)) * 3).collect();
        assert_eq!(nested, expected);

        // 3. Panic inside a worker propagates cleanly and leaves pool usable afterward.
        let res = std::panic::catch_unwind(|| {
            per_item(&items, |&x| {
                if x == 17 {
                    panic!("synthetic worker panic");
                }
                x * 2
            })
        });
        assert!(res.is_err());
        let after = per_item(&items, |&x| x + 10);
        assert_eq!(after, (10..42).collect::<Vec<_>>());
    }
}

#[test]
#[ignore = "reads local evidence under checks/"]
fn grass_native_domain_fixtures(){
 use crate::terrain;
 let base=std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../checks/grass-full-re/domain-fixtures"));
 for name in ["flat","slope"] {
 let d=std::fs::read(base.join(format!("{name}-voxels.bin"))).unwrap();let mut v=terrain::Voxels::empty();
 for r in d.chunks_exact(20){let i=|o|i32::from_le_bytes(r[o..o+4].try_into().unwrap());let occ=f32::from_le_bytes(r[16..20].try_into().unwrap());v.set_raw_many([([i(0),i(4),i(8)],(if i(12)==1280 {2}else{0},(occ*256.0-1.0).max(0.0) as u8,0))]);}
 let mut tris=Vec::new();let mut grass=Vec::new();for y in -1..=0 {for x in -1..=0 {for z in -1..=0 {let key=[x,y,z];tris.extend(terrain::chunk_triangles(&v,key,&|_|false));grass.extend(terrain::grass_blades(&v,key,0.7));}}}
 std::fs::write(base.join(format!("{name}-rust-tris.bin")),bytemuck::cast_slice(&tris)).unwrap();std::fs::write(base.join(format!("{name}-rust-grass.bin")),bytemuck::cast_slice(&grass)).unwrap();println!("{name} {} tris {} grass vertices stride {}",tris.len()/3,grass.len(),std::mem::size_of::<terrain::TerrainVertex>());
 assert_eq!(grass.len()/6, if name=="flat" {3694} else {6226});
 let captures: &[(usize,[f32;3],bool)] = if name=="flat" { &[(6,[32.,32.,32.],false),(7,[32.,32.,32.],true)] } else { &[(8,[32.,32.,32.],false),(9,[32.,32.,32.],true),(10,[32.,-32.,32.],true),(11,[32.,-32.,32.],false)] };
 // Compare source to native as well: native allocation contains filler copies.
 for blade in grass.chunks_exact(6) {
  let near = blade[0].axis[3] != 0;
  assert!(captures.iter().filter(|c|c.2==near).any(|&(capture,origin,_)| {
   let native=std::fs::read(base.join(format!("output-{capture}-0.bin"))).unwrap();
   native.chunks_exact(36).any(|n|(0..3).all(|v|(0..3).all(|axis| {
    let p=i16::from_le_bytes(n[v*12+axis*2..v*12+axis*2+2].try_into().unwrap()) as f32/512.0+origin[axis];
    (blade[v].pos[axis]-p).abs()<=2.0/512.0
   })))
  }),"{name}: source blade without native counterpart");
 }
 for &(capture,origin,near) in captures {
  let native=std::fs::read(base.join(format!("output-{capture}-0.bin"))).unwrap();
  for (ordinal,blade) in native.chunks_exact(36).enumerate() {
   let positions: [[f32;3];3] = std::array::from_fn(|v|std::array::from_fn(|axis|i16::from_le_bytes(blade[v*12+axis*2..v*12+axis*2+2].try_into().unwrap()) as f32/512.0+origin[axis]));
   assert!(grass.chunks_exact(6).filter(|v| (v[0].axis[3]!=0)==near).any(|v| (0..3).all(|corner|(0..3).all(|axis|(v[corner].pos[axis]-positions[corner][axis]).abs()<=2.0/512.0))),"{name} capture {capture} blade {ordinal}");
  }
 }

 }
}

#[test]
#[ignore = "retained mixed-material native ownership investigation"]
fn grass_mixed_material_ownership_probe() {
 let base=std::env::var_os("MIXED_PROBE_DIR").map(std::path::PathBuf::from)
  .unwrap_or_else(|| std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../checks/grass-full-re/mixed-material")));
 for name in ["sand","flat","slope","transition"] {
  let d=std::fs::read(base.join(format!("{name}-voxels.bin"))).unwrap();
  let mut v=Voxels::empty();
  for r in d.chunks_exact(20) {
   let i=|o|i32::from_le_bytes(r[o..o+4].try_into().unwrap());
   let occ=f32::from_le_bytes(r[16..20].try_into().unwrap());
   let mat=match i(12) {1280=>2,1296=>6,1792|0=>0,m=>panic!("unmapped material {m}")};
   v.set_raw_many([([i(0),i(4),i(8)],(mat,(occ*256.0-1.0).max(0.0) as u8,0))]);
  }
  let mut rows=Vec::new();
  for ky in -1..=0 {for kx in -1..=0 {for kz in -1..=0 {
   let key=[kx,ky,kz];let mut g=Grid::new();g.fill(&v,key,false);
   for z in 0..P-1 {for y in 0..P-1 {for x in 0..P-1 {
    let c=[x,y,z];let (pos,_)=g.cell_vertex(0,c,key);
    let gc=[0,1,2].map(|a|(key[a]<<CHUNK_SHIFT)+c[a] as i32-1);
    rows.push(serde_json::json!({"pos":pos,"gc":gc,"mat":g.cell_material(c)}));
   }}}
  }}}
  std::fs::write(base.join(format!("{name}-source-cells.json")),serde_json::to_vec(&rows).unwrap()).unwrap();
 }
}

#[test]
#[ignore = "reads local evidence under checks/"]
fn grass_atomic_mixed_boundary_export() {
 let base=std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../checks/grass-full-re/mixed-atomic"));

 for name in ["slope","slope-plus","slope-minus"] {
  let d=std::fs::read(base.join(format!("{name}-packed.bin"))).unwrap();
  let mut vox=Voxels::empty();
  vox.set_raw_many(d.chunks_exact(16).map(|r| {
   let c=std::array::from_fn(|a|i32::from_le_bytes(r[a*4..a*4+4].try_into().unwrap()));
   (c,(r[12],r[13],0))
  }));
  let mut domains=Vec::new();
  for y in -1..=0 {for x in -1..=0 {for z in -1..=0 {
   for t in chunk_triangles_impl(&vox,[x,y,z],&|_|false,true).chunks_exact(3) {
    let a=glam::Vec3::from(t[0].pos);let b=glam::Vec3::from(t[1].pos);let c=glam::Vec3::from(t[2].pos);let n=(b-a).cross(c-a);
    if n.length()<0.0002 || n.y/n.length()<0.7 || t[0].palette[..3].iter().all(|p|p/3!=2) {continue;}
    let xyz=[t[0].pos,t[1].pos,t[2].pos];let indicators=std::array::from_fn(|i|if t[0].palette[i]/3==2 {1.0}else{0.0});
    let q14=(crate::grass_stream::material_weight(xyz,indicators)*16384.0) as i32;
    domains.push(serde_json::json!({"xyz":xyz,"q14":q14}));
   }
  }}}
  std::fs::write(base.join(format!("{name}-domains.json")),serde_json::to_vec(&domains).unwrap()).unwrap();
  let mut blades=Vec::new();
  for y in -1..=0 {for x in -1..=0 {for z in -1..=0 {blades.extend(grass_blades(&vox,[x,y,z],0.7));}}}
  std::fs::write(base.join(format!("{name}-rust-grass.bin")),bytemuck::cast_slice(&blades)).unwrap();
  let start=match name {"slope"=>0,"slope-plus"=>4,_=>8};
  let mut native_blades=Vec::new();
  for capture in start..start+4 {
   let origin=[32.0,if matches!(capture,0|1|6|7|10|11) {-32.0}else{32.0},32.0];
   let input=std::fs::read(base.join(format!("input-{capture}.bin"))).unwrap();
   for r in input.chunks_exact(28) {
    let f=|i:usize|i16::from_le_bytes(r[i*2..i*2+2].try_into().unwrap()) as f32/512.0;
    let xyz: [[f32;3];3]=std::array::from_fn(|v|std::array::from_fn(|a|origin[a]+f(a)+if v==0 {0.0}else{f(v*3+a)}));
    let q=u16::from_le_bytes(r[18..20].try_into().unwrap());
    assert!(domains.iter().any(|d| d["q14"].as_u64()==Some(q as u64) && (0..3).all(|v|(0..3).all(|a|(d["xyz"][v][a].as_f64().unwrap() as f32-xyz[v][a]).abs()<=2.0/512.0))),"{name} capture {capture}: native Q14/domain missing {xyz:?} {q}");
   }
   let meta:serde_json::Value=serde_json::from_slice(&std::fs::read(base.join(format!("output-{capture}.json"))).unwrap()).unwrap();
   let object=meta["object"].as_str().unwrap();let sample_count=u32::from_le_bytes(std::array::from_fn(|a|u8::from_str_radix(&object[(76+a)*2..(77+a)*2],16).unwrap()));
   let near=sample_count==16;
   let raw=std::fs::read(base.join(format!("output-{capture}-0.bin"))).unwrap();
   for r in raw.chunks_exact(36) {
    let xyz: [[f32;3];3]=std::array::from_fn(|v|std::array::from_fn(|a|origin[a]+i16::from_le_bytes(r[v*12+a*2..v*12+a*2+2].try_into().unwrap()) as f32/512.0));
    native_blades.push((xyz,near));
   }
  }
  let same=|r:&[TerrainVertex],n:&([[f32;3];3],bool)| (r[0].axis[3]!=0)==n.1 && (0..3).all(|v|(0..3).all(|a|(r[v].pos[a]-n.0[v][a]).abs()<=2.0/512.0));
  for n in &native_blades { assert!(blades.chunks_exact(3).any(|r|same(r,n)),"{name}: native blade missing"); }
  for r in blades.chunks_exact(3) { assert!(native_blades.iter().any(|n|same(r,n)),"{name}: Rust blade missing"); }
  assert_eq!(blades.len()/3,match name {"slope"=>3388,"slope-plus"=>3384,_=>2920});
  println!("atomic {name}: {} blades, stride {}",blades.len()/3,std::mem::size_of::<TerrainVertex>());
 }
}

#[test]
fn grass_nondefault_generation_counts() {
    let mut vox=Voxels::empty();
    for x in -1..=3 {for z in -1..=3 {vox.set([x,0,z],2,1.0);}}
    // 32 native domains, four with Q14=16383; minimum-three acceptance
    // suppresses the regular-batch deficit when allocation is three.
    for (length,density,expected) in [
        (0.1,1.0,32*(26+32)-8), (0.6999,1.0,32*(13+16)-8),
        (0.7,1.0,32*(13+16)-8), (0.7001,1.0,32*(12+15)-8),
        (1.0,1.0,32*(9+11)-8), (0.7,0.0,0),
        (0.7,0.25,32*(3+4)-4), (0.7,0.5,32*(6+8)-8),
    ] {
        assert_eq!(grass_blades_density(&vox,[0,0,0],length,density).len()/3,expected,
            "length {length} density {density}");
    }
}

#[cfg(test)]
mod grass_ordinal_tests {
    use super::*;
    #[test]
    fn allocated_ordinals_survive_filler_omission() {
        let mut vox = Voxels::empty();
        for x in -1..=3 { for z in -1..=3 { vox.set([x,0,z],2,1.0); } }
        for length in [0.1, 0.7, 1.0] {
            let geometry = grass_geometry_density(&vox, [0,0,0], length, 1.0);
            let mut covered = vec![false; geometry.vertices.len()/3];
            for (near, batch) in geometry.batches.iter().enumerate() {
                assert!(batch.allocated >= batch.blades.len());
                assert!(batch.blades.windows(2).all(|p| p[0].0 < p[1].0));
                for &(ordinal, first) in &batch.blades {
                    assert!(ordinal < batch.allocated);
                    assert_eq!(first % 3, 0);
                    assert_eq!(geometry.vertices[first].axis[3] as usize, near);
                    assert!(!covered[first/3]);
                    covered[first/3] = true;
                }
            }
            let mut cell_covered = vec![false; geometry.vertices.len()/3];
            for cell in &geometry.cells {
                assert!(cell.batch.blades.windows(2).all(|p|p[0].0 < p[1].0));
                for &(ordinal, first) in &cell.batch.blades {
                    assert!(ordinal < cell.batch.allocated);
                    cell_covered[first/3] = true;
                    assert_eq!(geometry.vertices[first].axis[3] != 0, cell.near);
                }
            }
            assert_eq!(covered, cell_covered);
            assert!(covered.into_iter().all(|v| v));
        }
    }
}

#[test]
#[ignore = "reads local evidence under checks/"]
fn native_producer_domain_order() {
    let base = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../checks/grass-full-re/domain-fixtures"));
    for (name, captures, mixed) in [("flat", vec![(8, [0,0,0])],false), ("slope", vec![(10,[0,0,0]), (12,[0,-1,0])],false),
        ("slope",vec![(0,[0,-1,0]),(2,[0,0,0])],true),
        ("slope-plus",vec![(4,[0,0,0]),(6,[0,-1,0])],true),
        ("slope-minus",vec![(8,[0,0,0]),(10,[0,-1,0])],true)] {
        let base = if mixed { std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../checks/grass-full-re/mixed-atomic")) } else { base };
        let mut voxels = Voxels::empty();
        if mixed {
            let data=std::fs::read(base.join(format!("{name}-packed.bin"))).unwrap();
            voxels.set_raw_many(data.chunks_exact(16).map(|r|(std::array::from_fn(|a|i32::from_le_bytes(r[a*4..a*4+4].try_into().unwrap())),(r[12],r[13],0))));
        } else { for r in std::fs::read(base.join(format!("{name}-voxels.bin"))).unwrap().chunks_exact(20) {
            let i = |o| i32::from_le_bytes(r[o..o+4].try_into().unwrap());
            let occ = f32::from_le_bytes(r[16..20].try_into().unwrap());
            voxels.set_raw_many([([i(0),i(4),i(8)],(if i(12)==1280 {2}else{0},(occ*256.0-1.0).max(0.0) as u8,0))]);
        }
        }
        for (capture, region) in captures {
            let mut domains = Vec::new();
            for y in -1..=0 { for z in -1..=0 { for x in -1..=0 {
                let tris = chunk_triangles_impl(&voxels,[x,y,z],&|_|false,true);
                for t in tris.chunks_exact(3) {
                    let n = (glam::Vec3::from(t[1].pos)-glam::Vec3::from(t[0].pos)).cross(glam::Vec3::from(t[2].pos)-glam::Vec3::from(t[0].pos));
                    if n.length()<0.0002 || n.y/n.length()<0.7 || t[0].palette[..3].iter().all(|p|p/3!=2) {continue;}
                    if std::array::from_fn::<_,3,_>(|a|(t[0].wind_local[a]/64.0).floor() as i32)!=region {continue;}
                    domains.push(t.iter().map(|v|v.pos).collect::<Vec<_>>());
                }
            }}}
            let seed=(region[0] as u32).wrapping_mul(0x466f45d) ^ (region[1] as u32).wrapping_mul(0x127409f) ^ (region[2] as u32).wrapping_mul(0x4f9ffb7);
            let order=crate::grass_stream::Stream::from_seed(seed as u64).shuffled_slots(domains.len());
            let native=std::fs::read(base.join(format!("input-{capture}.bin"))).unwrap();
            assert_eq!(domains.len(),native.len()/28);
            for (ordinal,r) in native.chunks_exact(28).enumerate() {
                let word=|i|i16::from_le_bytes(r[i*2..i*2+2].try_into().unwrap()) as f32/512.0;
                for v in 0..3 {for a in 0..3 {
                    let expected=word(a)+if v==0 {0.0}else{word(v*3+a)}+region[a] as f32*64.0+32.0;
                    assert!((domains[order[ordinal]][v][a]-expected).abs()<=2.0/512.0,"{name} mixed={mixed} region {region:?} ordinal {ordinal}: source {:?}, expected {expected}",domains[order[ordinal]]);
                }}
            }
        }
    }
}

#[test]
#[ignore = "explicit same-input X/Z boundary source inventory"]
fn square_boundary_source_inventory() {
 let base=std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../checks/grass-square-boundaries/runtime"));
 for name in ["flat","slope"] {
  let mut vox=Voxels::empty();
  for r in std::fs::read(base.join(format!("{name}-voxels.bin"))).unwrap().chunks_exact(20) {
   let i=|o|i32::from_le_bytes(r[o..o+4].try_into().unwrap());
   let occ=f32::from_le_bytes(r[16..20].try_into().unwrap());
   vox.set_raw_many([([i(0),i(4),i(8)],(if i(12)==1280 {2}else{0},(occ*256.0-1.0).max(0.0) as u8,0))]);
  }
  let mut rows=Vec::new();
  for key in dirty_chunks(None,&vox) {
   for t in chunk_triangles_impl(&vox,key,&|_|false,true).chunks_exact(3) {
    let n=(glam::Vec3::from(t[1].pos)-glam::Vec3::from(t[0].pos)).cross(glam::Vec3::from(t[2].pos)-glam::Vec3::from(t[0].pos));
    if n.length()<0.0002 || n.y/n.length()<0.7 || t[0].palette[..3].iter().all(|p|p/3!=2) {continue;}
    let region=std::array::from_fn::<_,3,_>(|a|(t[0].wind_local[a]/64.0).floor() as i32);
    rows.push(serde_json::json!({"region":region,"xyz":[t[0].pos,t[1].pos,t[2].pos],"palette":t[0].palette,"storage":key}));
   }
  }
  // Compare per-region multisets, retaining duplicate native assignments.
  let native: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(base.join(format!("{name}-native-source.json"))).unwrap()).unwrap();
  let inventory = |data: &[serde_json::Value]| {
   let mut result = std::collections::BTreeMap::new();
   for row in data {
    let region: [i32; 3] = std::array::from_fn(|a| row["region"][a].as_i64().unwrap() as i32);
    let mut triangle: [[i32; 3]; 3] = std::array::from_fn(|v| std::array::from_fn(|a| (row["xyz"][v][a].as_f64().unwrap()*512.0).round() as i32));
    triangle.sort();
    *result.entry((region, triangle)).or_insert(0usize) += 1;
   }
   result
  };
  assert_eq!(inventory(&rows), inventory(&native), "native region ownership: {name}");
  std::fs::write(base.join(format!("{name}-rust-source.json")),serde_json::to_vec(&rows).unwrap()).unwrap();
 }
}

#[test]
#[ignore = "explicit CPU production Village coverage export"]
fn village_coverage_export() {
 let path="/home/user/.cache/rustudio/templates/520390648/v63.rbxl";
 let dom=rbx_binary::from_reader(std::fs::File::open(path).unwrap()).unwrap();
 let v=Voxels::from_dom(&dom).unwrap().unwrap();
 let terrain=dom.root().children().iter().filter_map(|r|dom.get_by_ref(*r)).find(|i|i.class=="Workspace").unwrap().children().iter().filter_map(|r|dom.get_by_ref(*r)).find(|i|i.class=="Terrain").unwrap();
 let length=match terrain.properties.get(&rbx_dom_weak::ustr("GrassLength")) {Some(rbx_types::Variant::Float32(x))=>*x,_=>crate::mech::GRASS_LENGTH_DEFAULT};
 let mut keys=dirty_chunks(None,&v); keys.sort();
 for key in keys { let lo=glam::Vec3::from_array(key.map(|x|x as f32*128.0)); let cam=glam::Vec3::new(-12.0,155.0,210.0); if cam.distance(cam.clamp(lo,lo+glam::Vec3::splat(128.0)))<=crate::mech::GRASS_RADIUS {grass_geometry_density(&v,key,length,1.0);} }
}

fn grass_template_compute(i: usize) -> ([f32; 3], [f32; 3]) {
    let mut z = (i as u64).wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut next = || {
        z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut x = z;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((x ^ (x >> 31)) >> 40) as f32 / (1u64 << 24) as f32
    };
    let heading = next() * std::f32::consts::TAU;
    let base = glam::Vec3::new(heading.cos(), 0.0, heading.sin());
    let lean = (10.0 + 30.0 * next()).to_radians() * if next() < 0.5 { -1.0 } else { 1.0 };
    let across = glam::Vec3::new(-heading.sin(), 0.0, heading.cos());
    (
        base.to_array(),
        (glam::Vec3::Y * lean.cos() + across * lean.sin()).to_array(),
    )
}

/// Blade orientation `i` of 1024: a horizontal base axis at a random heading
/// and a unit tip axis leaning 10°–40° off vertical across it.
#[inline]
fn grass_template(i: usize) -> (glam::Vec3, glam::Vec3) {
    static TABLE: std::sync::OnceLock<Box<[([f32; 3], [f32; 3]); 1024]>> =
        std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| Box::new(std::array::from_fn(grass_template_compute)));
    let (b, t) = if i < 1024 {
        table[i]
    } else {
        grass_template_compute(i)
    };
    (glam::Vec3::from_array(b), glam::Vec3::from_array(t))
}
