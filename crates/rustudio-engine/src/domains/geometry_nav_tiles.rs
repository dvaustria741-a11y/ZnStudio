//! Immutable, world-aligned navigation tiles. The cache is shared by solver
//! workers, including requests from different documents. A hit requires the
//! same raster inputs, in the same order (ties affect the topmost label).
//! The search owns its live tiles, so eviction never invalidates a path.

use super::*;
use rustc_hash::FxHashMap;
use rustudio_core::terrain::{VOXEL, Voxels};
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex, Weak};

pub(super) const SIDE: i64 = 32;
pub(super) const MAX_RADIUS: f32 = 64.0;
const BUDGET: usize = 64 << 20;
const MAX_ENTRIES: usize = 4096;
type Coord = (i64, i64);

// Include a neighbour for the boundary test and enough additional cells
// that the artificial edge of the raster cannot erode any interior cell.
fn halo(agent: &Agent) -> f32 {
    agent.radius.clamp(0.0, MAX_RADIUS).ceil() + 1.0
}

pub(super) fn bounds(lo: Vec2, hi: Vec2, agent: &Agent) -> (Vec2, Vec2) {
    let side = SIDE as f32;
    // Cover the extra extent used by Field::relabel_modifiers as well.
    let pad = Vec2::splat(halo(agent) + 2.0);
    ((lo / side).floor() * side - pad, (hi / side).ceil() * side + pad)
}

/// Axis-aligned boxes spanning the entire padded tile have an identical
/// cross section along that axis. Keep the erosion halo, but rasterise just
/// one interior row or column. Adjacent tiles can share the same strip.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
struct Repeat {
    x: bool,
    z: bool,
}

impl Repeat {
    fn detect(g: &FieldInput, lo: Vec2, hi: Vec2) -> Self {
        if g.voxels.is_some() || !g.modifiers.is_empty() {
            return Self::default();
        }
        let mut repeat = Self { x: true, z: true };
        for o in &g.obs {
            if o.mesh.is_some() || o.shape != 0 || o.xf.rot != glam::Mat3::IDENTITY {
                return Self::default();
            }
            let p = Vec2::new(o.xf.pos.x, o.xf.pos.z);
            let extent = (lo - p).abs().max((hi - p).abs());
            repeat.x &= extent.x <= o.half.x;
            repeat.z &= extent.y <= o.half.z;
        }
        repeat
    }

    #[inline]
    fn index(self, i: usize) -> usize {
        if self.x { i / SIDE as usize } else if self.z { i % SIDE as usize } else { i }
    }
}

/// Store just the interior columns. Two offsets per column replace two
/// Vec headers plus an allocation per nonempty list.
#[derive(Default)]
pub(super) struct Tile {
    /// Empty for a single column repeated across the tile (including void).
    offsets: Vec<(u32, u32)>,
    repeat: Repeat,
    nodes: Vec<Node>,
    spans: Vec<(f32, f32)>,
    labels: Vec<String>,
}

impl Tile {
    /// A stack of boxes covering the entire padded rectangle has identical
    /// spans throughout. Run the normal headroom and label logic once. The
    /// single column's artificial border lies outside the usable halo.
    fn uniform(mut f: Field) -> Self {
        let mut nodes = f.cells.pop().unwrap();
        for n in &mut nodes {
            n.clear = f32::INFINITY;
        }
        Self { nodes, spans: f.solids.pop().unwrap(), labels: f.labels, ..Self::default() }
    }

    fn pack(f: Field, pad: usize, repeat: Repeat) -> Self {
        let count = (f.nx - pad * 2) * (f.nz - pad * 2);
        let mut tile = Self {
            repeat,
            offsets: Vec::with_capacity(count + 1),
            nodes: Vec::with_capacity(count),
            spans: Vec::with_capacity(count),
            labels: f.labels,
        };
        tile.offsets.push((0, 0));
        for z in pad..f.nz - pad {
            for x in pad..f.nx - pad {
                let i = z * f.nx + x;
                tile.nodes.extend_from_slice(&f.cells[i]);
                tile.spans.extend_from_slice(&f.solids[i]);
                tile.offsets.push((tile.nodes.len() as u32, tile.spans.len() as u32));
            }
        }
        if tile.spans.is_empty() && tile.nodes.is_empty() {
            return Self::default();
        }
        tile.nodes.shrink_to_fit();
        tile.spans.shrink_to_fit();
        tile
    }

    #[inline]
    pub(super) fn cells(&self, i: usize) -> &[Node] {
        if self.offsets.is_empty() { return &self.nodes; }
        let i = self.repeat.index(i);
        &self.nodes[self.offsets[i].0 as usize..self.offsets[i + 1].0 as usize]
    }

    #[inline]
    pub(super) fn solids(&self, i: usize) -> &[(f32, f32)] {
        if self.offsets.is_empty() { return &self.spans; }
        let i = self.repeat.index(i);
        &self.spans[self.offsets[i].1 as usize..self.offsets[i + 1].1 as usize]
    }

    pub(super) fn label(&self, label: u16) -> &str {
        self.labels.get(label as usize).map(String::as_str).unwrap_or("")
    }

    pub(super) fn bytes(&self) -> usize {
        size_of::<Self>() + storage(&self.offsets) + storage(&self.nodes) + storage(&self.spans)
            + storage(&self.labels) + self.labels.iter().map(String::capacity).sum::<usize>()
    }
}

fn storage<T>(v: &Vec<T>) -> usize {
    v.capacity() * size_of::<T>()
}

// Weak references distinguish immutable snapshots without pinning mesh
// buffers or terrain chunks. They also prevent pointer reuse after unload,
// and Arc::make_mut must detach before editing a referenced snapshot.
struct Snapshot<T>(Weak<T>);
impl<T> PartialEq for Snapshot<T> {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

type MeshSnapshot = Snapshot<Vec<[Vec3; 3]>>;

#[derive(PartialEq)]
struct Contents {
    obstacles: Vec<(Xform, Vec3, u8, u16, Option<MeshSnapshot>)>,
    modifiers: Vec<(Xform, Vec3, u16)>,
    labels: Vec<String>,
    terrain: Option<(Snapshot<Voxels>, ([i32; 3], [i32; 3]))>,
}

impl Contents {
    fn from_input(g: &FieldInput) -> Self {
        let obstacles = g.obs.iter().map(|o| {
            let mesh = o.mesh.as_ref().map(|m| Snapshot(Arc::downgrade(m)));
            (o.xf, o.half, o.shape, o.label, mesh)
        }).collect();
        let terrain = g.voxels.as_ref().map(|(v, b)| (Snapshot(Arc::downgrade(v)), *b));
        Self { obstacles, modifiers: g.modifiers.clone(), labels: g.labels.clone(), terrain }
    }

    fn bytes(&self) -> usize {
        storage(&self.obstacles) + storage(&self.modifiers) + storage(&self.labels)
            + self.labels.iter().map(String::capacity).sum::<usize>()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    repeat: Repeat,
    coord: Coord,
    profile: [u32; 4],
}

struct Entry {
    contents: Contents,
    tile: Arc<Tile>,
    used: u64,
    bytes: usize,
}

#[derive(Default)]
struct Cache {
    entries: FxHashMap<Key, Entry>,
    lru: BTreeMap<u64, Key>,
    clock: u64,
    bytes: usize,
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);

impl Cache {
    fn get(&mut self, key: Key, contents: &Contents) -> Option<Arc<Tile>> {
        let entry = self.entries.get_mut(&key)?;
        if entry.contents != *contents {
            return None;
        }
        self.lru.remove(&entry.used);
        self.clock += 1;
        entry.used = self.clock;
        self.lru.insert(entry.used, key);
        Some(entry.tile.clone())
    }

    fn put(&mut self, key: Key, contents: Contents, tile: Arc<Tile>, budget: usize) -> Arc<Tile> {
        // Two workers may have missed simultaneously.
        if let Some(hit) = self.get(key, &contents) {
            return hit;
        }
        // Include the map entries, Arc and tree bookkeeping in the estimate.
        let bytes = tile.bytes() + contents.bytes() + size_of::<Entry>() + 2 * size_of::<Key>() + 128;
        if bytes <= budget {
            if let Some(old) = self.entries.remove(&key) {
                self.bytes -= old.bytes;
                self.lru.remove(&old.used);
            }
            while self.bytes + bytes > budget || self.entries.len() >= MAX_ENTRIES {
                let (_, victim) = self.lru.pop_first().unwrap();
                self.bytes -= self.entries.remove(&victim).unwrap().bytes;
            }
            self.clock += 1;
            self.bytes += bytes;
            self.lru.insert(self.clock, key);
            self.entries.insert(key, Entry { contents, tile: tile.clone(), used: self.clock, bytes });
        }
        tile
    }
}

/// Index obstacle and modifier IDs in gather order. Large floors go in a
/// separate list so a single baseplate never expands into thousands of bins.
#[derive(Default)]
struct Index {
    bins: FxHashMap<Coord, Vec<usize>>,
    large: Vec<(usize, Coord, Coord)>,
}

impl Index {
    fn add(&mut self, id: usize, xf: Xform, half: Vec3, pad: f32) {
        let ext = xf.rot.x_axis.abs() * half.x + xf.rot.y_axis.abs() * half.y + xf.rot.z_axis.abs() * half.z + Vec3::splat(pad);
        let coord = |p: Vec3| ((p.x / SIDE as f32).floor() as i64, (p.z / SIDE as f32).floor() as i64);
        let (a, b) = (coord(xf.pos - ext), coord(xf.pos + ext));
        if a.0.abs_diff(b.0) > 7 || a.1.abs_diff(b.1) > 7 {
            self.large.push((id, a, b));
        } else {
            for z in a.1..=b.1 {
                for x in a.0..=b.0 {
                    self.bins.entry((x, z)).or_default().push(id);
                }
            }
        }
    }

    fn candidates(&self, coord: Coord) -> Vec<usize> {
        let mut ids = self.bins.get(&coord).cloned().unwrap_or_default();
        if !self.large.is_empty() {
            for &(id, a, b) in &self.large {
                if (a.0..=b.0).contains(&coord.0) && (a.1..=b.1).contains(&coord.1) {
                    ids.push(id);
                }
            }
            ids.sort_unstable();
        }
        ids
    }
}

pub(super) struct Tiles<'a> {
    input: &'a FieldInput,
    agent: &'a Agent,
    ylo: f32,
    yhi: f32,
    index: Index,
}

impl<'a> Tiles<'a> {
    pub(super) fn new(input: &'a FieldInput, ylo: f32, yhi: f32, agent: &'a Agent) -> Self {
        let pad = halo(agent);
        let mut index = Index::default();
        for (id, o) in input.obs.iter().enumerate() {
            index.add(id, o.xf, o.half, pad);
        }
        for (id, &(xf, half, _)) in input.modifiers.iter().enumerate() {
            index.add(input.obs.len() + id, xf, half, pad + 2.0);
        }
        Self { input, agent, ylo, yhi, index }
    }

    fn local(&self, coord: Coord, lo: Vec2, hi: Vec2) -> FieldInput {
        let g = self.input;
        let mut labels = Vec::new();
        let mut obs = Vec::new();
        let mut modifiers = Vec::new();
        // Label IDs depend on the request's gather order. Re-intern just
        // these names so unrelated edits elsewhere don't invalidate a tile.
        for id in self.index.candidates(coord) {
            if let Some(o) = g.obs.get(id) {
                let mut o = o.clone();
                o.label = label_id(&mut labels, &g.labels[o.label as usize]);
                obs.push(o);
            } else {
                let (xf, half, label) = g.modifiers[id - g.obs.len()];
                modifiers.push((xf, half, label_id(&mut labels, &g.labels[label as usize])));
            }
        }
        let voxels = g.voxels.as_ref().filter(|(_, (a, b))| {
            hi.x >= a[0] as f32 * VOXEL && lo.x < (b[0] as f32 + 1.0) * VOXEL
                && hi.y >= a[2] as f32 * VOXEL && lo.y < (b[2] as f32 + 1.0) * VOXEL
        }).cloned();
        FieldInput { obs, modifiers, labels, voxels }
    }

    pub(super) fn get(&self, tx: i64, tz: i64) -> Arc<Tile> {
        let pad = halo(self.agent);
        let origin = Vec2::new(tx as f32, tz as f32) * SIDE as f32;
        let lo = origin - Vec2::splat(pad);
        let hi = origin + Vec2::splat(SIDE as f32 + pad);
        // At extreme coordinates a float may no longer represent the pad.
        // Never rasterise an oversized or truncated grid in that case.
        if hi - lo != Vec2::splat(SIDE as f32 + 2.0 * pad) {
            return Arc::default();
        }
        let input = self.local((tx, tz), lo, hi);
        if input.obs.is_empty() && input.voxels.is_none() {
            return Arc::default();
        }
        let repeat = Repeat::detect(&input, lo, hi);
        // Anchor repeated axes at their first box, so distinct platforms
        // can coexist in the cache. All contents still need an exact match.
        let anchor = input.obs.first().map(|o| o.xf.pos).unwrap_or_default();
        let key = Key {
            repeat,
            coord: (if repeat.x { anchor.x.to_bits() as i64 } else { tx },
                    if repeat.z { anchor.z.to_bits() as i64 } else { tz }),
            profile: [self.ylo, self.yhi, self.agent.height, self.agent.radius].map(f32::to_bits),
        };
        let contents = Contents::from_input(&input);
        let cache = || CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache().get(key, &contents) {
            return hit;
        }
        // Never hold the process-wide lock over rasterisation or erosion.
        let uniform = repeat.x && repeat.z;
        let strip = 1.0 + 2.0 * pad;
        let end = if uniform {
            lo + Vec2::ONE
        } else {
            Vec2::new(if repeat.x { lo.x + strip } else { hi.x }, if repeat.z { lo.y + strip } else { hi.y })
        };
        let field = Field::rasterise(&input, lo, end, 1.0, self.ylo, self.yhi, self.agent);
        let tile = Arc::new(if uniform { Tile::uniform(field) } else { Tile::pack(field, pad as usize, repeat) });
        cache().put(key, contents, tile, BUDGET)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(pos: Vec3, half: Vec3) -> Obstacle {
        Obstacle {
            xf: Xform { pos, rot: glam::Mat3::IDENTITY },
            half, shape: 0, label: 0, mesh: None,
        }
    }

    fn center(x: i64) -> Vec3 {
        Vec3::new(x as f32 + 0.5, 0.0, -22.5) * SIDE as f32
    }

    fn floor() -> FieldInput {
        FieldInput {
            obs: vec![block(-Vec3::Y, Vec3::new(4096.0, 1.0, 4096.0))],
            modifiers: vec![],
            labels: vec!["Grass".into()],
            voxels: None,
        }
    }

    fn load(g: &FieldInput, agent: &Agent, x: i64) -> Arc<Tile> {
        Tiles::new(g, -64.0 + x as f32, 64.0, agent).get(x, -23)
    }

    #[test]
    fn uniform_stack_preserves_headroom_and_solid_layers() {
        let mut g = floor();
        g.obs.push(block(Vec3::Y * 9.0, Vec3::new(4096.0, 1.0, 4096.0)));
        let agent = Agent::default();
        let tile = load(&g, &agent, -6);
        assert!(tile.offsets.is_empty());
        let last = (SIDE * SIDE - 1) as usize;
        assert_eq!(tile.solids(last), &[(-2.0, 0.0), (8.0, 10.0)]);
        assert_eq!(tile.cells(last).len(), 2);
        assert!(tile.cells(0).iter().all(|n| n.clear >= agent.radius));
        g.obs[1].half.x = -center(-6).x;
        let partial = load(&g, &agent, -6);
        assert_eq!(partial.cells(0).len(), 1);
        assert_eq!(partial.cells(last).len(), 2);
    }

    #[test]
    fn repeated_strips_share_columns_but_preserve_clearance() {
        let mut g = floor();
        g.obs[0].xf.pos.z = center(-7).z;
        g.obs[0].half.z = 8.0;
        let agent = Agent::default();
        let source = Tiles::new(&g, -71.0, 64.0, &agent);
        let a = source.get(-7, -23);
        let b = source.get(-8, -23);
        assert!(Arc::ptr_eq(&a, &b));
        let side = SIDE as usize;
        let edge = (side / 2 - 8) * side;
        assert!(a.cells(0).is_empty());
        for x in 0..side {
            assert!(a.cells(edge + x)[0].clear < agent.radius);
            assert!(a.cells(edge + x + 2 * side)[0].clear >= agent.radius);
        }
        let wider = Agent { radius: 4.0, ..agent };
        assert!(load(&g, &wider, -7).cells(edge + 2 * side)[0].clear < wider.radius);
    }

    #[test]
    fn clearance_accounts_for_a_wall_in_the_next_tile() {
        let mut g = floor();
        let agent = Agent::default();
        let edge = (SIDE * SIDE / 2 + SIDE - 1) as usize;
        let open = load(&g, &agent, -1);
        assert!(open.cells(edge)[0].clear >= agent.radius);
        g.obs.push(block(Vec3::new(0.5, 5.0, center(-1).z), Vec3::new(0.5, 5.0, 30.0)));
        let closed = load(&g, &agent, -1);
        assert!(closed.cells(edge)[0].clear < agent.radius);
        assert!(closed.cells(edge - 2)[0].clear >= agent.radius);
        assert_eq!(closed.solids(edge), &[(-2.0, 0.0)]);
        assert!(open.cells(edge)[0].clear >= agent.radius);
        g.obs.pop();
        assert!(load(&g, &agent, -1).cells(edge)[0].clear >= agent.radius);
    }

    #[test]
    fn reuse_tracks_local_names_and_modifier_transforms() {
        let mut g = floor();
        let mut agent = Agent::default();
        let original = load(&g, &agent, -2);
        g.labels.insert(0, "Mud".into());
        g.obs[0].label = 1;
        g.obs.push(block(Vec3::splat(1000.0), Vec3::ONE));
        agent.costs.insert("Mud".into(), 10.0);
        let same = std::thread::scope(|scope| {
            scope.spawn(|| load(&g, &agent, -2)).join().unwrap()
        });
        assert!(Arc::ptr_eq(&original, &same));
        let first = center(-2) - Vec3::new(1.0, 0.0, 1.0) * (SIDE as f32 * 0.5) + Vec3::splat(0.5);
        g.modifiers.push((block(first, Vec3::ONE).xf, Vec3::ONE, 0));
        let name = |tile: &Tile| tile.label(tile.cells(0)[0].label).to_owned();
        assert_eq!(name(&load(&g, &agent, -2)), "Mud");
        g.labels[0] = "Road".into();
        assert_eq!(name(&load(&g, &agent, -2)), "Road");
        g.modifiers[0].0.pos.x += 8.0;
        assert_eq!(name(&load(&g, &agent, -2)), "Grass");
    }

    #[test]
    fn mesh_and_agent_changes_cannot_reuse_stale_columns() {
        let mut g = floor();
        let mut agent = Agent::default();
        g.obs.push(block(center(-3) + Vec3::Y * 5.0, Vec3::new(64.0, 1.0, 64.0)));
        assert_eq!(load(&g, &agent, -3).cells(0)[0].h, 6.0);
        agent.height = 3.0;
        assert_eq!(load(&g, &agent, -3).cells(0)[0].h, 0.0);
        g.obs[1].mesh = Some(Arc::new(vec![]));
        let empty = load(&g, &agent, -3);
        assert_eq!(empty.solids(0), &[(-2.0, 0.0)]);
        let mesh = Arc::make_mut(g.obs[1].mesh.as_mut().unwrap());
        mesh.push([Vec3::ZERO; 3]);
        assert!(!Arc::ptr_eq(&empty, &load(&g, &agent, -3)));
    }

    #[test]
    fn terrain_edits_in_place_detach_from_the_cached_snapshot() {
        let mut g = floor();
        g.obs.clear();
        let agent = Agent::default();
        let mut voxels = Voxels::empty();
        let coord = [-4 * SIDE as i32 / VOXEL as i32, 0, -23 * SIDE as i32 / VOXEL as i32];
        voxels.set(coord, rustudio_core::terrain::WATER, 1.0);
        g.voxels = Some((Arc::new(voxels), (coord, coord)));
        let before = load(&g, &agent, -4);
        assert_eq!(before.cells(0)[0].h, VOXEL);
        Arc::make_mut(&mut g.voxels.as_mut().unwrap().0).set(coord, 0, 0.0);
        assert!(load(&g, &agent, -4).cells(0).is_empty());
    }

    #[test]
    fn eviction_respects_recent_hits_and_keeps_live_tiles_readable() {
        let g = floor();
        let tile = load(&g, &Agent::default(), -5);
        let mut cache = Cache::default();
        let key = |x| Key { repeat: Repeat::default(), coord: (x, 0), profile: [0; 4] };
        let contents = || Contents::from_input(&g);
        cache.put(key(0), contents(), tile.clone(), BUDGET);
        let budget = cache.bytes * 2;
        cache.put(key(1), contents(), tile.clone(), budget);
        assert!(cache.get(key(0), &contents()).is_some());
        cache.put(key(2), contents(), tile.clone(), budget);
        assert_eq!(cache.bytes, budget);
        assert!(cache.get(key(0), &contents()).is_some());
        assert!(cache.get(key(1), &contents()).is_none());
        assert_eq!(tile.cells(0)[0].h, 0.0);
    }
}
