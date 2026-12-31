//! Workspace interest for the local Play client. The server always keeps its
//! complete DataModel. Only the active client pairs take part in replication.

use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use glam::Vec3;
use rbx_dom_weak::types::{Ref, Variant};
use rustc_hash::{FxHashMap, FxHashSet};
use rustudio_core::{
    doc::{self, Document},
    terrain::Voxels,
    terrain_store,
};

use crate::runtime::RepOp;
use rustudio_physics::physics::{Physics, streaming_part_extent};

const CELL: f32 = 64.0;
#[cfg(not(target_arch = "wasm32"))]
const INTERVAL: f64 = 0.1;
#[cfg(target_arch = "wasm32")]
const INTERVAL: f64 = 0.25;
const REQUEST_HOLD: f64 = 5.0;
const STREAM_OUT_GRACE: f64 = 5.0;
const FOCUS_REMOVAL_GRACE: f64 = 0.1;
const JOIN_TARGET_DELAY: f64 = 0.12;
/// Maximum incremental deltas retained on `StreamingIndex` before older entries
/// roll off and lagging peers fall back to an epoch resync.
const MAX_DELTA_LOG: usize = 4096;

type CellKey = [i32; 3];

/// Handle to the server-shared Workspace streaming spatial/hierarchy index.
pub type SharedStreamingIndex = Arc<Mutex<StreamingIndex>>;

/// Reuse Play's one-second pressure poll on both ends of a network session.
/// The cadence and the platform warning are estimates of Studio's GC policy.
pub fn sample_stream_pressure(time: f64, next_check: &mut f64) -> Option<bool> {
    if time < *next_check {
        return None;
    }
    *next_check = time + 1.0;
    Some(rustudio_core::platform::low_memory())
}

#[derive(Clone)]
pub struct StreamRequest {
    pub player: Ref,
    pub position: Vec3,
    pub complete: Arc<AtomicBool>,
}

/// The region stays selected while a call is pending. The usual finite
/// interest hold is independent of the caller's optional timeout.
#[derive(Default)]
struct RequestHold {
    waiting: usize,
    until: f64,
}

struct ActiveRequest {
    center: CellKey,
    until: f64,
    through: Option<u64>,
    complete: Arc<AtomicBool>,
}

enum IndexDelta {
    Inserted {
        parent_idx: usize,
        indices: Vec<usize>,
        has_part: bool,
        has_model: bool,
        relocated: bool,
    },
    Removed {
        /// `(node_idx, server_ref, is_part, is_model_or_persistent)`
        entries: Vec<(usize, Ref, bool, bool)>,
        keep_previous: bool,
    },
    Reparented,
    PartMoved {
        cell_changed: bool,
    },
    ModeChanged,
    FocusMemberInvalidated(Ref),
    Persistence {
        player: Ref,
    },
}

/// Server-shared Workspace streaming spatial and hierarchy index.
///
/// Maintained incrementally once per server tick and shared across all
/// per-peer [`Streaming`] views so joining peers do not re-scan Workspace,
/// rebuild spatial hash cells, or re-decode Terrain voxels.
pub struct StreamingIndex {
    workspace: Ref,
    epoch: u64,
    prev_epoch_ids: Vec<Ref>,
    delta_seq: u64,
    base_delta_seq: u64,
    deltas: VecDeque<IndexDelta>,
    last_batch_id: Option<u64>,
    nodes: Vec<Node>,
    indices: FxHashMap<Ref, usize>,
    spatial: Vec<bool>,
    base_visible_no_focus: Vec<bool>,
    base_cache_valid: bool,
    dead_nodes: usize,
    topology_dirty: bool,
    parts: FxHashMap<Ref, Bounds>,
    cells: FxHashMap<CellKey, FxHashSet<Ref>>,
    large: FxHashSet<Ref>,
    assembly_joint_count: usize,
    mechanical_joint_count: usize,
    assemblies: Vec<Vec<Ref>>,
    assemblies_dirty: bool,
    assemblies_rev: u64,
    persistence: FxHashMap<Ref, FxHashSet<Ref>>,
    terrain: Option<Arc<Voxels>>,
    terrain_dirty: bool,
    terrain_rev: u64,
    integrity: u32,
    min_rings: i32,
    model_streaming_behavior: u32,
    settings_rev: u64,
}

pub struct Streaming {
    index: SharedStreamingIndex,
    seen_epoch: u64,
    seen_delta_seq: u64,
    seen_assemblies_rev: u64,
    seen_terrain_rev: u64,
    seen_settings_rev: u64,
    pub player: Ref,
    pub spawn_focus: Option<Vec3>,
    pub await_character: bool,
    pub departures: Vec<Ref>,
    pub collider_revision: u64,
    unstreamed_dirty: FxHashSet<Ref>,
    unstreamed_reset: bool,
    visible: Vec<bool>,
    whole: Vec<bool>,
    pub parked: FxHashMap<Ref, Ref>,
    pub parked_client: FxHashMap<Ref, Ref>,
    workspace: Ref,
    priority: Vec<f32>,
    selected: FxHashMap<Ref, f32>,
    selection_scratch: FxHashMap<Ref, f32>,
    outside_until: FxHashMap<Ref, f64>,
    joined: bool,
    target_at: Option<f64>,
    target_started: bool,
    selection_dirty: bool,
    incremental_changed: bool,
    moved_previous: Vec<Ref>,
    pending_arrivals: FxHashSet<usize>,
    select_distance: Vec<f32>,
    select_persistent: Vec<bool>,
    select_included: Vec<bool>,
    select_whole: Vec<bool>,
    focus_dirty: bool,
    focus: Option<Vec3>,
    // Additional centers belong only to this map's player. Keep the part
    // identity even when several centers occupy the same cell.
    extra_foci: FxHashMap<Ref, Option<CellKey>>,
    removed_foci: Vec<CellKey>,
    evaluated_cell: Option<CellKey>,
    min_evaluated_cell: Option<CellKey>,
    last_full_select: f64,
    #[cfg(test)]
    full_select_count: usize,
    character: Ref,
    next_step: f64,
    memory_check_at: f64,
    low_memory: bool,
    guest_low_memory: bool,
    guest_pressure_pending: bool,
    requests: Vec<ActiveRequest>,
    request_holds: FxHashMap<CellKey, RequestHold>,
    terrain_loaded: FxHashSet<CellKey>,
    terrain_outside_until: FxHashMap<CellKey, f64>,
    /// The client's terrain: the server's chunks in `terrain_loaded`, kept
    /// as a shared grid (`rustudio_core::terrain_store`) so a chunk streaming
    /// in or out writes that chunk and the client's readers (physics, drawn
    /// meshes, raycasts) copy only it, instead of the loaded set being
    /// encoded and decoded whole each time.
    terrain_shared: Option<Arc<terrain_store::Shared>>,
    /// The SmoothGrid the client's Terrain takes next: the stand-in naming
    /// `terrain_shared` at its new revision.
    pub terrain_stand_in: Option<Vec<u8>>,
    pub paused: bool,
    integrity: u32,
    min_rings: i32,
    pause_area: Option<(CellKey, CellKey)>,
    focus_geometry: Option<FocusGeometry>,
    initial_through: Option<u64>,
    ready: bool,
}

/// For characters, anchored parts and frames when physics is unavailable.
/// The box is in the root's frame, so rigid movement needs no group walk.
struct FocusGeometry {
    focus: Ref,
    members: FxHashSet<Ref>,
    root: Ref,
    local_center: Vec3,
    radius: f32,
}

impl FocusGeometry {
    fn build(d: &Document, focus: Ref, joints: bool) -> Option<Self> {
        let (root, parts) = if joints {
            crate::runtime::domains::world::part::with_graph(d, |g| (g.root(d, focus), g.assembly(focus)))
        } else {
            (focus, Vec::new())
        };
        let (local_center, radius) = Self::local_cube(d, root, &parts)?;
        let members = if parts.len() > 1 { parts.into_iter().collect() } else { FxHashSet::default() };
        Some(Self { focus, root, members, local_center, radius })
    }

    fn local_cube(d: &Document, root: Ref, parts: &[Ref]) -> Option<(Vec3, f32)> {
        if parts.len() <= 1 {
            return Some((Vec3::ZERO, streaming_part_extent(d, root)?.length() * 0.5));
        }
        let frame = doc::xform_of(d, root)?;
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for &part in parts {
            let local = frame.to_local(&doc::xform_of(d, part)?);
            let half = local.rot.abs() * (streaming_part_extent(d, part)? * 0.5);
            lo = lo.min(local.pos - half);
            hi = hi.max(local.pos + half);
        }
        Some(((lo + hi) * 0.5, (hi - lo).length() * 0.5))
    }
}

struct Node {
    id: Ref,
    parent: Option<usize>,
    first_child: Option<usize>,
    next_sibling: Option<usize>,
    prev_sibling: Option<usize>,
    part: bool,
    unanchored: bool,
    assembly_joint: bool,
    mechanical_joint: bool,
    // None for classes outside the Model streaming rules.
    mode: Option<u32>,
}

#[derive(Clone, Copy)]
struct Bounds {
    center: Vec3,
    half: Vec3,
}

impl Bounds {
    fn region_distance(self, focus: CellKey) -> f32 {
        let (lo, hi) = self.cells();
        cell_distance(focus, std::array::from_fn(|axis| focus[axis].clamp(lo[axis], hi[axis])))
    }

    fn cells(self) -> (CellKey, CellKey) {
        // A part touching a shared region face is eligible from either side.
        let lo = ((self.center - self.half) / CELL).ceil().as_ivec3();
        (lo.to_array().map(|v| v.saturating_sub(1)), cell(self.center + self.half))
    }
}

fn cell(p: Vec3) -> CellKey {
    (p / CELL).floor().as_ivec3().to_array()
}

fn cell_distance(a: CellKey, b: CellKey) -> f32 {
    a[0].abs_diff(b[0]).max(a[1].abs_diff(b[1])).max(a[2].abs_diff(b[2])) as f32 * CELL
}

fn insert_nearer(out: &mut FxHashMap<Ref, f32>, r: Ref, squared: f32) {
    let distance = out.entry(r).or_insert(squared);
    *distance = distance.min(squared);
}

fn cells(lo: CellKey, hi: CellKey) -> impl Iterator<Item = CellKey> {
    (lo[0]..=hi[0]).flat_map(move |x| {
        (lo[1]..=hi[1]).flat_map(move |y| (lo[2]..=hi[2]).map(move |z| [x, y, z]))
    })
}

fn cell_count(lo: CellKey, hi: CellKey) -> i64 {
    (0..3).fold(1i64, |count, i| {
        count.saturating_mul(i64::from(hi[i]) - i64::from(lo[i]) + 1)
    })
}

/// Whether Play streams Workspace regions to the client. `RUSTUDIO_NO_STREAMING=1`
/// sends the whole Workspace as before streaming existed (an escape hatch if a
/// place behaves worse with streaming on).
pub fn enabled(d: &Document) -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *OFF.get_or_init(|| std::env::var_os("RUSTUDIO_NO_STREAMING").is_some_and(|v| v == "1")) {
        return false;
    }
    // (StreamingEnabled, or AuthorityMode Server, which streams whatever
    // the file says: rustudio_core::authority.)
    rustudio_core::authority::effective(d).streaming
}

/// Workspace.StreamingIntegrityMode, or the older StreamingPauseMode when
/// that one is higher (both: Default 0, Disabled 1, MinimumRadiusPause 2,
/// PauseOutsideLoadedArea 3).
fn integrity_mode(d: &Document, workspace: Ref) -> u32 {
    enum_property(d, workspace, "StreamingIntegrityMode").max(enum_property(d, workspace, "StreamingPauseMode"))
}

/// Whether a joining player starts with Player.GameplayPaused set: a
/// streaming server sets it in integrity modes MinimumRadiusPause and
/// PauseOutsideLoadedArea, and the client clears it once it is ready (its
/// first stream in; rustudio's ready point is an estimate)
/// [verified: matches Roblox; the client's change replicates to the
/// server].
pub fn pauses_at_join(d: &Document) -> bool {
    enabled(d) && d.workspace().is_some_and(|w| matches!(integrity_mode(d, w), 2 | 3))
}

fn enum_property(d: &Document, r: Ref, name: &str) -> u32 {
    match d.prop(r, name) {
        Some(Variant::Enum(v)) => v.to_u32(),
        _ => 0,
    }
}

fn radius(d: &Document, r: Ref, name: &str, fallback: f32) -> f32 {
    use rustudio_core::mech::{STREAM_RADIUS_MAX, STREAM_RADIUS_MIN};
    // Workspace validates the integer before GCJob rounds to whole rings.
    // The target is also raised to the current minimum when selecting cells.
    match d.prop(r, name) {
        Some(Variant::Int32(v)) => v.clamp(STREAM_RADIUS_MIN, STREAM_RADIUS_MAX) as f32,
        _ => fallback,
    }
}

fn ref_property(d: &Document, r: Ref, name: &str) -> Ref {
    match d.prop(r, name) {
        Some(Variant::Ref(r)) => r,
        _ => Ref::none(),
    }
}

fn assembly_joint(class: &str) -> bool {
    matches!(class, "WeldConstraint" | "RigidConstraint") || doc::is_a(class, "JointInstance")
}

fn bounds(d: &Document, r: Ref) -> Option<Bounds> {
    static CFRAME: std::sync::LazyLock<rbx_dom_weak::Ustr> = std::sync::LazyLock::new(|| rbx_dom_weak::ustr("CFrame"));
    static SIZE_LOWER: std::sync::LazyLock<rbx_dom_weak::Ustr> = std::sync::LazyLock::new(|| rbx_dom_weak::ustr("size"));
    static SIZE_UPPER: std::sync::LazyLock<rbx_dom_weak::Ustr> = std::sync::LazyLock::new(|| rbx_dom_weak::ustr("Size"));
    let inst = d.dom.get_by_ref(r)?;
    let cf = match inst.properties.get(&*CFRAME) {
        Some(Variant::CFrame(cf)) => *cf,
        _ => match d.prop_key(r, *CFRAME)? {
            Variant::CFrame(cf) => cf,
            _ => return None,
        },
    };
    let center = Vec3::new(cf.position.x, cf.position.y, cf.position.z);
    let size = match inst.properties.get(&*SIZE_LOWER).or_else(|| inst.properties.get(&*SIZE_UPPER)) {
        Some(Variant::Vector3(v)) => Some(*v),
        _ => match d.prop_key(r, *SIZE_UPPER) {
            Some(Variant::Vector3(v)) => Some(v),
            _ => None,
        },
    };
    let half = match size {
        Some(v) => {
            let axes = cf.orientation;
            (Vec3::new(axes.x.x, axes.y.x, axes.z.x).abs() * v.x
                + Vec3::new(axes.x.y, axes.y.y, axes.z.y).abs() * v.y
                + Vec3::new(axes.x.z, axes.y.z, axes.z.z).abs() * v.z)
                * 0.5
        }
        _ => Vec3::ZERO,
    };
    (center.is_finite() && half.is_finite()).then_some(Bounds { center, half })
}

impl StreamingIndex {
    pub fn new(d: &Document) -> Self {
        let mut idx = Self::empty(d);
        idx.index(d);
        idx
    }

    /// `shared` with `d`'s joint graph at hand.
    pub fn shared_with_joints(
        d: &Document,
        graph: &crate::runtime::domains::world::part::Graph,
    ) -> SharedStreamingIndex {
        let mut idx = Self::empty(d);
        idx.index_nodes(d);
        idx.assemblies_of(graph);
        idx.recompute_base_cache();
        Arc::new(Mutex::new(idx))
    }

    fn empty(d: &Document) -> Self {
        let workspace = d.workspace().unwrap();
        Self {
            workspace,
            epoch: 0,
            prev_epoch_ids: Vec::new(),
            delta_seq: 0,
            base_delta_seq: 0,
            deltas: VecDeque::new(),
            last_batch_id: None,
            nodes: Vec::new(),
            indices: FxHashMap::default(),
            spatial: Vec::new(),
            base_visible_no_focus: Vec::new(),
            base_cache_valid: false,
            dead_nodes: 0,
            topology_dirty: false,
            parts: FxHashMap::default(),
            cells: FxHashMap::default(),
            large: FxHashSet::default(),
            assembly_joint_count: 0,
            mechanical_joint_count: 0,
            assemblies: Vec::new(),
            assemblies_dirty: false,
            assemblies_rev: 0,
            persistence: FxHashMap::default(),
            terrain: None,
            terrain_dirty: true,
            terrain_rev: 0,
            integrity: integrity_mode(d, workspace),
            min_rings: (radius(d, workspace, "StreamingMinRadius", 64.0) / CELL) as i32,
            model_streaming_behavior: enum_property(d, workspace, "ModelStreamingBehavior"),
            settings_rev: 0,
        }
    }

    pub fn shared(d: &Document) -> SharedStreamingIndex {
        Arc::new(Mutex::new(Self::new(d)))
    }

    #[inline]
    fn has_assembly_joints(&self) -> bool {
        self.assembly_joint_count > 0
    }

    #[inline]
    fn has_mechanical_joints(&self) -> bool {
        self.mechanical_joint_count > 0
    }

    #[inline]
    fn classify_class(class: &str) -> (bool, bool, bool, bool) {
        (
            class != "Terrain" && doc::is_a(class, "BasePart"),
            doc::is_a(class, "Model"),
            assembly_joint(class),
            matches!(class, "Rotate" | "RotateP" | "RotateV")
                || (class != "RigidConstraint" && doc::is_a(class, "Constraint")),
        )
    }

    #[inline]
    fn link_child(&mut self, parent: usize, child: usize) {
        let old_first = self.nodes[parent].first_child;
        self.nodes[child].parent = Some(parent);
        self.nodes[child].prev_sibling = None;
        self.nodes[child].next_sibling = old_first;
        if let Some(first) = old_first {
            self.nodes[first].prev_sibling = Some(child);
        }
        self.nodes[parent].first_child = Some(child);
    }

    #[inline]
    fn unlink_child(&mut self, idx: usize) {
        let Some(parent) = self.nodes[idx].parent.take() else { return };
        let prev = self.nodes[idx].prev_sibling.take();
        let next = self.nodes[idx].next_sibling.take();
        if let Some(p) = prev {
            self.nodes[p].next_sibling = next;
        } else if self.nodes[parent].first_child == Some(idx) {
            self.nodes[parent].first_child = next;
        }
        if let Some(n) = next {
            self.nodes[n].prev_sibling = prev;
        }
    }

    fn push_delta(&mut self, delta: IndexDelta) {
        self.delta_seq += 1;
        self.deltas.push_back(delta);
        if self.deltas.len() > MAX_DELTA_LOG {
            self.deltas.pop_front();
            self.base_delta_seq += 1;
        }
    }

    fn recompute_base_cache(&mut self) {
        let n = self.nodes.len();
        self.spatial.clear();
        self.spatial.resize(n, false);
        for (idx, node) in self.nodes.iter().enumerate().rev() {
            if node.id.is_none() {
                continue;
            }
            self.spatial[idx] |= node.part;
            if let Some(p) = node.parent {
                self.spatial[p] |= self.spatial[idx];
            }
        }
        let improved = self.model_streaming_behavior == 2;
        self.base_visible_no_focus.clear();
        self.base_visible_no_focus.resize(n, false);
        for (idx, node) in self.nodes.iter().enumerate() {
            if node.id.is_none() {
                continue;
            }
            let parent = node
                .parent
                .map_or(true, |p| self.base_visible_no_focus[p]);
            let atomic = matches!(node.mode, Some(1..=3));
            let gated =
                node.part || (self.spatial[idx] && (atomic || (improved && node.mode.is_some())));
            self.base_visible_no_focus[idx] = parent && !gated;
        }
        self.base_cache_valid = true;
    }

    fn ensure_base_cache(&mut self, d: &Document) {
        if self.topology_dirty {
            self.index(d);
        } else if !self.base_cache_valid {
            self.recompute_base_cache();
        }
    }

    fn index(&mut self, d: &Document) {
        self.index_nodes(d);
        self.index_assemblies(d);
        self.recompute_base_cache();
    }

    fn index_nodes(&mut self, d: &Document) {
        let _scope = rustudio_core::bench::scope("rep_stream_index");
        if !self.nodes.is_empty() {
            self.prev_epoch_ids = self.nodes.iter().map(|n| n.id).collect();
        }
        self.epoch += 1;
        self.deltas.clear();
        self.base_delta_seq = self.delta_seq;
        self.nodes.clear();
        self.indices.clear();
        self.dead_nodes = 0;
        self.parts.clear();
        self.cells.clear();
        self.large.clear();
        self.assembly_joint_count = 0;
        self.mechanical_joint_count = 0;
        let mut classes = FxHashMap::default();
        self.topology_dirty = false;
        let mut stack = vec![(self.workspace, None)];
        while let Some((id, parent)) = stack.pop() {
            let Some(i) = d.dom.get_by_ref(id) else {
                continue;
            };
            let (part, model, joint, mechanical) = *classes
                .entry(i.class)
                .or_insert_with(|| Self::classify_class(i.class.as_str()));
            if joint {
                self.assembly_joint_count += 1;
            }
            if mechanical {
                self.mechanical_joint_count += 1;
            }
            let unanchored = part && !matches!(d.prop(id, "Anchored"), Some(Variant::Bool(true)));
            let index = self.nodes.len();
            self.indices.insert(id, index);
            let mode = (id != self.workspace && model).then(|| enum_property(d, id, "ModelStreamingMode"));
            self.nodes.push(Node {
                id,
                parent: None,
                first_child: None,
                next_sibling: None,
                prev_sibling: None,
                part,
                unanchored,
                assembly_joint: joint,
                mechanical_joint: mechanical,
                mode,
            });
            if let Some(p) = parent {
                self.link_child(p, index);
            }
            stack.extend(i.children().iter().rev().map(|&child| (child, Some(index))));
            if part {
                self.insert_part_bounds(d, id);
            }
        }
    }

    fn index_assemblies(&mut self, d: &Document) {
        use crate::runtime::domains::world::part::{with_graph, Graph};
        if self.has_assembly_joints() {
            with_graph(d, |graph| self.assemblies_of(graph));
        } else {
            self.assemblies_of(&Graph::default());
        }
    }

    fn assemblies_of(&mut self, graph: &crate::runtime::domains::world::part::Graph) {
        self.assemblies_dirty = false;
        self.assemblies_rev += 1;
        self.assemblies.clear();
        if self.has_assembly_joints() {
            self.assemblies.extend(graph.ungrounded_assemblies().map(<[Ref]>::to_vec));
        }
    }

    fn ensure_ready(&mut self, d: &Document) {
        if self.topology_dirty {
            self.index(d);
        } else if self.assemblies_dirty {
            self.index_assemblies(d);
        }
        if !self.base_cache_valid {
            self.recompute_base_cache();
        }
        if self.terrain_dirty {
            self.terrain_dirty = false;
            self.terrain = Voxels::from_dom(&d.dom).and_then(Result::ok).map(Arc::new);
            self.terrain_rev += 1;
        }
    }

    fn remove_tree(&mut self, r: Ref) {
        self.remove_tree_inner(r, false);
    }

    fn remove_tree_inner(&mut self, r: Ref, keep_previous: bool) {
        let Some(&start) = self.indices.get(&r) else { return };
        self.unlink_child(start);
        let mut stack = vec![start];
        let mut assemblies_affected = false;
        let mut entries = Vec::new();
        while let Some(index) = stack.pop() {
            let mut child = self.nodes[index].first_child.take();
            while let Some(c) = child {
                let next = self.nodes[c].next_sibling.take();
                self.nodes[c].prev_sibling = None;
                self.nodes[c].parent = None;
                stack.push(c);
                child = next;
            }
            let node = &mut self.nodes[index];
            let id = std::mem::replace(&mut node.id, Ref::none());
            if id.is_none() {
                continue;
            }
            if node.assembly_joint {
                self.assembly_joint_count = self.assembly_joint_count.saturating_sub(1);
                assemblies_affected = true;
            }
            if node.mechanical_joint {
                self.mechanical_joint_count = self.mechanical_joint_count.saturating_sub(1);
            }
            if node.part && node.unanchored {
                assemblies_affected = true;
            }
            let is_part = node.part;
            let is_model_or_persistent = node.mode.is_some() || self.persistence.contains_key(&id);
            entries.push((index, id, is_part, is_model_or_persistent));
            self.indices.remove(&id);
            if let Some(bounds) = self.parts.remove(&id) {
                self.remove_part_cells(id, bounds.cells());
            }
            self.dead_nodes += 1;
        }
        self.base_cache_valid = false;
        if self.dead_nodes > self.nodes.len() / 4 && self.dead_nodes > 4096 {
            self.topology_dirty = true;
        }
        if assemblies_affected {
            self.assemblies_dirty = true;
        }
        if !entries.is_empty() {
            self.push_delta(IndexDelta::Removed {
                entries,
                keep_previous,
            });
        }
    }

    fn ancestors_have_model(&self, mut idx: usize) -> bool {
        while let Some(p) = self.nodes[idx].parent {
            if self.nodes[idx].mode.is_some() {
                return true;
            }
            idx = p;
        }
        self.nodes[idx].mode.is_some()
    }

    fn insert_subtree(&mut self, d: &Document, root: Ref, parent_idx: usize, force_select: bool) {
        let mut relocated = force_select;
        let mut has_part = false;
        let mut has_model = false;
        let mut assemblies_affected = false;
        let mut inserted: Vec<usize> = Vec::new();
        let mut stack = vec![(root, parent_idx)];
        while let Some((id, p_idx)) = stack.pop() {
            if self.indices.contains_key(&id) {
                self.remove_tree_inner(id, true);
                relocated = true;
            }
            let Some(i) = d.dom.get_by_ref(id) else {
                continue;
            };
            let (part, model, joint, mechanical) = Self::classify_class(i.class.as_str());
            if joint {
                self.assembly_joint_count += 1;
                assemblies_affected = true;
            }
            if mechanical {
                self.mechanical_joint_count += 1;
            }
            let unanchored = part && !matches!(d.prop(id, "Anchored"), Some(Variant::Bool(true)));
            if unanchored {
                assemblies_affected = true;
            }
            let mode = (id != self.workspace && model).then(|| enum_property(d, id, "ModelStreamingMode"));
            if part {
                has_part = true;
            }
            if mode.is_some() || self.persistence.contains_key(&id) {
                has_model = true;
            }
            let index = self.nodes.len();
            self.indices.insert(id, index);
            self.nodes.push(Node {
                id,
                parent: None,
                first_child: None,
                next_sibling: None,
                prev_sibling: None,
                part,
                unanchored,
                assembly_joint: joint,
                mechanical_joint: mechanical,
                mode,
            });
            self.link_child(p_idx, index);
            inserted.push(index);
            stack.extend(i.children().iter().rev().map(|&child| (child, index)));
            if part {
                self.insert_part_bounds(d, id);
            }
        }
        self.base_cache_valid = false;
        if assemblies_affected && self.has_assembly_joints() {
            self.assemblies_dirty = true;
        }
        if !inserted.is_empty() {
            self.push_delta(IndexDelta::Inserted {
                parent_idx,
                indices: inserted,
                has_part,
                has_model,
                relocated,
            });
        }
    }

    fn ensure_indexed(&mut self, d: &Document, target: Ref) -> Option<usize> {
        if let Some(&idx) = self.indices.get(&target) {
            return Some(idx);
        }
        let mut cur = target;
        let mut top = target;
        let parent_idx = loop {
            let p = d.dom.get_by_ref(cur)?.parent();
            if let Some(&idx) = self.indices.get(&p) {
                break idx;
            }
            if p.is_none() {
                return None;
            }
            top = p;
            cur = p;
        };
        self.insert_subtree(d, top, parent_idx, false);
        self.indices.get(&target).copied()
    }

    fn insert_part_bounds(&mut self, d: &Document, r: Ref) {
        let Some(next) = bounds(d, r) else { return };
        let range = next.cells();
        self.parts.insert(r, next);
        let (lo, hi) = range;
        if cell_count(lo, hi) > 64 {
            self.large.insert(r);
        } else {
            for key in cells(lo, hi) {
                self.cells.entry(key).or_default().insert(r);
            }
        }
    }

    fn remove_part_cells(&mut self, r: Ref, (lo, hi): (CellKey, CellKey)) {
        if self.large.remove(&r) {
            return;
        }
        for key in cells(lo, hi) {
            if let Some(bucket) = self.cells.get_mut(&key) {
                bucket.remove(&r);
                if bucket.is_empty() {
                    self.cells.remove(&key);
                }
            }
        }
    }

    fn update_part(&mut self, d: &Document, r: Ref) -> bool {
        let Some(next) = bounds(d, r) else { return false };
        let range = next.cells();
        if let Some(old) = self.parts.insert(r, next) {
            let (lo, hi) = old.cells();
            if (lo, hi) == range {
                return false;
            }
            self.remove_part_cells(r, (lo, hi));
        }
        let (lo, hi) = range;
        if cell_count(lo, hi) > 64 {
            self.large.insert(r);
        } else {
            for key in cells(lo, hi) {
                self.cells.entry(key).or_default().insert(r);
            }
        }
        true
    }

    fn in_workspace(&self, d: &Document, mut r: Ref) -> bool {
        while let Some(i) = d.dom.get_by_ref(r) {
            if r == self.workspace {
                return true;
            }
            r = i.parent();
        }
        false
    }

    #[inline]
    fn is_persistent_for(&self, model: Ref, player: Ref) -> bool {
        self.persistence
            .get(&model)
            .is_some_and(|players| players.contains(&player))
    }

    /// Applies one server tick's `RepOp` batch to the shared Workspace spatial
    /// index. Passing a monotonic `batch_id` ensures calling from multiple
    /// peers in the same tick executes at most once.
    pub fn apply_ops(&mut self, d: &Document, batch_id: Option<u64>, ops: &[RepOp]) {
        if let Some(id) = batch_id {
            if self.last_batch_id == Some(id) {
                return;
            }
            self.last_batch_id = Some(id);
        }
        for op in ops {
            match op {
                RepOp::Parent(r) | RepOp::ParentTo(r, ..) => {
                    if self.topology_dirty {
                        continue;
                    }
                    if !self.in_workspace(d, *r) {
                        self.remove_tree(*r);
                    } else if let Some(&index) = self.indices.get(r) {
                        if let Some(parent) = self.nodes[index].parent {
                            let new_parent = d.dom.get_by_ref(*r).map_or(Ref::none(), |i| i.parent());
                            if self.nodes[parent].id != new_parent {
                                if let Some(new_p_idx) = self.ensure_indexed(d, new_parent) {
                                    if index > new_p_idx {
                                        self.unlink_child(index);
                                        self.link_child(new_p_idx, index);
                                        self.base_cache_valid = false;
                                        self.push_delta(IndexDelta::Reparented);
                                    } else {
                                        self.remove_tree_inner(*r, true);
                                        self.insert_subtree(d, *r, new_p_idx, true);
                                    }
                                } else {
                                    self.topology_dirty = true;
                                }
                            }
                        }
                    } else if self.ensure_indexed(d, *r).is_none() {
                        self.topology_dirty = true;
                    }
                }
                RepOp::Destroy(r) => {
                    if !self.topology_dirty {
                        self.remove_tree(*r);
                    }
                    self.persistence.remove(r);
                }
                RepOp::Prop(r, name)
                    if *r == self.workspace
                        && matches!(
                            name.as_str(),
                            "ModelStreamingBehavior"
                                | "StreamingMinRadius"
                                | "StreamingTargetRadius"
                                | "StreamingIntegrityMode"
                                | "StreamingPauseMode"
                                | "StreamOutBehavior"
                        ) =>
                {
                    self.integrity = integrity_mode(d, self.workspace);
                    self.min_rings = (radius(d, self.workspace, "StreamingMinRadius", 64.0) / CELL) as i32;
                    let msb = enum_property(d, self.workspace, "ModelStreamingBehavior");
                    if self.model_streaming_behavior != msb {
                        self.model_streaming_behavior = msb;
                        self.base_cache_valid = false;
                    }
                    self.settings_rev += 1;
                }
                RepOp::Prop(r, name) if name == "ModelStreamingMode" => {
                    if let Some(&index) = self.indices.get(r) {
                        let node = &mut self.nodes[index];
                        if node.mode.is_some() {
                            node.mode = Some(enum_property(d, *r, "ModelStreamingMode"));
                            self.base_cache_valid = false;
                            self.push_delta(IndexDelta::ModeChanged);
                        }
                    }
                }
                RepOp::Prop(r, name) if name == "Anchored" => {
                    if let Some(&index) = self.indices.get(r) {
                        if self.nodes[index].part {
                            self.nodes[index].unanchored =
                                !matches!(d.prop(*r, "Anchored"), Some(Variant::Bool(true)));
                            if self.has_assembly_joints() {
                                self.assemblies_dirty = true;
                            }
                        }
                    }
                }
                RepOp::Prop(r, name)
                    if self.has_assembly_joints()
                        && matches!(name.as_str(), "Part0" | "Part1" | "Enabled" | "Attachment0" | "Attachment1") =>
                {
                    self.assemblies_dirty |= self.indices.get(r).is_some_and(|_| {
                        d.dom.get_by_ref(*r).is_some_and(|i| assembly_joint(i.class.as_str()))
                    });
                }
                RepOp::Prop(_, name) if name == "SmoothGrid" => self.terrain_dirty = true,
                RepOp::Prop(r, name)
                    if (name == "CFrame" || name == "Size" || name == "size")
                        && self.parts.contains_key(r) =>
                {
                    if name != "CFrame" {
                        self.push_delta(IndexDelta::FocusMemberInvalidated(*r));
                    }
                    if self.update_part(d, *r) {
                        self.push_delta(IndexDelta::PartMoved { cell_changed: true });
                    }
                }
                RepOp::Prop(r, name) if name == "Shape" || name == "shape" => {
                    self.push_delta(IndexDelta::FocusMemberInvalidated(*r));
                }
                RepOp::Moved(r) if self.parts.contains_key(r) => {
                    if self.update_part(d, *r) {
                        self.push_delta(IndexDelta::PartMoved { cell_changed: true });
                    }
                }
                RepOp::Persistence(model, player, add) => {
                    let set = self.persistence.entry(*model).or_default();
                    if *add {
                        set.insert(*player);
                    } else {
                        set.remove(player);
                    }
                    self.push_delta(IndexDelta::Persistence { player: *player });
                }
                _ => {}
            }
        }
    }

    fn nearby(&self, center: CellKey, radius: f32, out: &mut FxHashMap<Ref, f32>) {
        // The grid probe loads a cube of 64-stud regions around the region
        // containing the focus. The outer face is one region beyond a part
        // measured at the same distance in the opposite direction.
        let rings = (radius / CELL).floor() as i32;
        let lo = center.map(|v| v.saturating_sub(rings));
        let hi = center.map(|v| v.saturating_add(rings));
        let mut visit = |key: CellKey, bucket: &FxHashSet<Ref>| {
            let dist = cell_distance(center, key);
            let squared = dist * dist;
            for &r in bucket {
                insert_nearer(out, r, squared);
            }
        };
        if cell_count(lo, hi) > self.cells.len() as i64 {
            for (&key, bucket) in &self.cells {
                if (0..3).all(|axis| key[axis] >= lo[axis] && key[axis] <= hi[axis]) {
                    visit(key, bucket);
                }
            }
        } else {
            for key in cells(lo, hi) {
                if let Some(bucket) = self.cells.get(&key) {
                    visit(key, bucket);
                }
            }
        }
        for &r in &self.large {
            let dist = self.parts[&r].region_distance(center);
            if dist <= rings as f32 * CELL {
                insert_nearer(out, r, dist * dist);
            }
        }
    }
}

impl Streaming {
    pub fn new(d: &Document) -> Self {
        Self::with_index(StreamingIndex::shared(d), d)
    }

    pub fn with_index(index: SharedStreamingIndex, d: &Document) -> Self {
        let (
            workspace,
            seen_epoch,
            seen_delta_seq,
            seen_assemblies_rev,
            seen_settings_rev,
            integrity,
            min_rings,
            visible,
            n,
        ) = {
            let mut idx = index.lock().unwrap();
            idx.ensure_base_cache(d);
            (
                idx.workspace,
                idx.epoch,
                idx.delta_seq,
                idx.assemblies_rev,
                idx.settings_rev,
                idx.integrity,
                idx.min_rings,
                idx.base_visible_no_focus.clone(),
                idx.nodes.len(),
            )
        };
        Self {
            index,
            seen_epoch,
            seen_delta_seq,
            seen_assemblies_rev,
            seen_terrain_rev: 0,
            seen_settings_rev,
            workspace,
            player: Ref::none(),
            spawn_focus: None,
            await_character: false,
            departures: Vec::new(),
            collider_revision: 1,
            unstreamed_dirty: FxHashSet::default(),
            unstreamed_reset: true,
            visible,
            whole: vec![false; n],
            parked: FxHashMap::default(),
            parked_client: FxHashMap::default(),
            priority: vec![f32::INFINITY; n],
            selected: FxHashMap::default(),
            selection_scratch: FxHashMap::default(),
            outside_until: FxHashMap::default(),
            joined: false,
            target_at: None,
            target_started: false,
            selection_dirty: false,
            incremental_changed: false,
            moved_previous: Vec::new(),
            pending_arrivals: FxHashSet::default(),
            select_distance: Vec::new(),
            select_persistent: Vec::new(),
            select_included: Vec::new(),
            select_whole: Vec::new(),
            focus_dirty: true,
            focus: None,
            extra_foci: FxHashMap::default(),
            removed_foci: Vec::new(),
            evaluated_cell: None,
            min_evaluated_cell: None,
            last_full_select: f64::NEG_INFINITY,
            #[cfg(test)]
            full_select_count: 0,
            character: Ref::none(),
            next_step: 0.0,
            memory_check_at: 0.0,
            low_memory: false,
            guest_low_memory: false,
            guest_pressure_pending: false,
            requests: Vec::new(),
            request_holds: FxHashMap::default(),
            terrain_loaded: FxHashSet::default(),
            terrain_outside_until: FxHashMap::default(),
            terrain_shared: None,
            terrain_stand_in: None,
            paused: false,
            integrity,
            min_rings,
            pause_area: None,
            focus_geometry: None,
            initial_through: None,
            ready: false,
        }
    }

    pub fn shared_index(&self) -> SharedStreamingIndex {
        Arc::clone(&self.index)
    }

    fn part_interest_dist(&self, d: &Document, b: Bounds) -> Option<f32> {
        let min = radius(d, self.workspace, "StreamingMinRadius", 64.0);
        let target = if self.target_started && !self.low_memory {
            radius(d, self.workspace, "StreamingTargetRadius", 1024.0).max(min)
        } else {
            min
        };
        let target_rings = (target / CELL).floor() * CELL;
        let min_rings = (min / CELL).floor() * CELL;
        let mut best = f32::INFINITY;
        let mut check = |center: CellKey, max_dist: f32| {
            let dist = b.region_distance(center);
            if dist <= max_dist {
                best = best.min(dist * dist);
            }
        };
        if let Some(center) = self.evaluated_cell {
            check(center, target_rings);
        }
        for &center in self.extra_foci.values().flatten() {
            check(center, target_rings);
        }
        for &center in self.request_holds.keys() {
            check(center, min_rings);
        }
        best.is_finite().then_some(best)
    }

    #[cfg(test)]
    pub fn part_refs(&self) -> Vec<Ref> {
        self.index.lock().unwrap().parts.keys().copied().collect()
    }

    pub fn unstreamed_parts(&self, mapped: &rustudio_core::RefMap) -> Vec<Ref> {
        self.index
            .lock()
            .unwrap()
            .parts
            .keys()
            .copied()
            .filter(|r| !mapped.contains_key(r))
            .collect()
    }

    #[inline]
    pub fn part_mapping_changed_with_index(&mut self, idx: &StreamingIndex, r: Ref) {
        if idx.parts.contains_key(&r) {
            self.collider_revision += 1;
            if !self.unstreamed_reset {
                self.unstreamed_dirty.insert(r);
            }
        }
    }

    pub fn part_mapping_changed(&mut self, r: Ref) {
        let index = Arc::clone(&self.index);
        let idx = index.lock().unwrap();
        self.part_mapping_changed_with_index(&idx, r);
    }

    pub fn clear_unstreamed_deltas(&mut self) {
        self.unstreamed_reset = false;
        self.unstreamed_dirty.clear();
    }

    pub fn take_unstreamed_updates(
        &mut self,
        mapped: &rustudio_core::RefMap,
    ) -> (u64, bool, Vec<(Ref, bool)>) {
        if self.unstreamed_reset {
            self.unstreamed_reset = false;
            self.unstreamed_dirty.clear();
            return (self.collider_revision, true, Vec::new());
        }
        let idx = self.index.lock().unwrap();
        let deltas = self
            .unstreamed_dirty
            .drain()
            .map(|r| (r, idx.parts.contains_key(&r) && !mapped.contains_key(&r)))
            .collect();
        (self.collider_revision, false, deltas)
    }

    /// When a container arrives on the client, any visible direct children
    /// become eligible for arrival without scanning all Workspace nodes.
    pub fn on_mapped_with_index(&mut self, idx: &StreamingIndex, r: Ref) {
        let Some(&node_idx) = idx.indices.get(&r) else { return };
        let mut child = idx.nodes[node_idx].first_child;
        while let Some(c) = child {
            if self.visible.get(c).copied().unwrap_or(false) && idx.nodes[c].id.is_some() {
                self.pending_arrivals.insert(c);
            }
            child = idx.nodes[c].next_sibling;
        }
    }

    pub fn on_mapped(&mut self, r: Ref) {
        let index = Arc::clone(&self.index);
        let idx = index.lock().unwrap();
        self.on_mapped_with_index(&idx, r);
    }

    #[inline]
    pub fn allowed_with_index(&self, idx: &StreamingIndex, r: Ref) -> bool {
        idx.indices
            .get(&r)
            .is_none_or(|&index| self.visible.get(index).copied().unwrap_or(false))
    }

    pub fn allowed(&self, r: Ref) -> bool {
        let idx = self.index.lock().unwrap();
        self.allowed_with_index(&idx, r)
    }

    fn occupied_bounds_with_index(
        &mut self,
        idx: &StreamingIndex,
        d: &Document,
        part: Ref,
        physics: Option<&Physics>,
    ) -> Option<Bounds> {
        let (root, local, radius) = if let Some(geometry) = physics.and_then(|p| p.ownership_geometry(part)) {
            self.focus_geometry = None;
            geometry
        } else {
            if self.focus_geometry.as_ref().is_none_or(|g| g.focus != part) {
                self.focus_geometry = FocusGeometry::build(d, part, idx.has_assembly_joints());
            }
            let g = self.focus_geometry.as_ref()?;
            (g.root, g.local_center, g.radius)
        };
        let center = doc::xform_of(d, root)?.apply(local);
        (center.is_finite() && radius.is_finite()).then_some(Bounds { center, half: Vec3::splat(radius) })
    }

    #[cfg(test)]
    fn occupied_bounds(&mut self, d: &Document, part: Ref, physics: Option<&Physics>) -> Option<Bounds> {
        let index = Arc::clone(&self.index);
        let idx = index.lock().unwrap();
        self.occupied_bounds_with_index(&idx, d, part, physics)
    }

    // Unions the cubes of connected assemblies on the same side of ground
    // using the receiving graph so server-only links and attachments still in
    // transit cannot expand a client's pause.
    fn mechanism_bounds_with_index(
        &self,
        idx: &StreamingIndex,
        server: &Document,
        client: &Document,
        c2s: &rustudio_core::RefMap,
        focus: Ref,
        occupied: Bounds,
    ) -> Bounds {
        if !idx.has_mechanical_joints() {
            return occupied;
        }
        let mut lo = occupied.center - occupied.half;
        let mut hi = occupied.center + occupied.half;
        let mut expanded = false;
        crate::runtime::domains::world::part::with_graph(client, |g| {
            g.other_assemblies(client, focus, |root, members| {
                let Some((local, radius)) = FocusGeometry::local_cube(client, root, members) else { return };
                let frame = c2s.get(&root).and_then(|&r| doc::xform_of(server, r))
                    .or_else(|| doc::xform_of(client, root));
                let Some(frame) = frame else { return };
                let center = frame.apply(local);
                if center.is_finite() && radius.is_finite() {
                    lo = lo.min(center - radius);
                    hi = hi.max(center + radius);
                    expanded = true;
                }
            });
        });
        if expanded {
            Bounds { center: (lo + hi) * 0.5, half: (hi - lo) * 0.5 }
        } else {
            occupied
        }
    }

    #[cfg(test)]
    fn mechanism_bounds(
        &self, server: &Document, client: &Document, c2s: &rustudio_core::RefMap, focus: Ref, occupied: Bounds,
    ) -> Bounds {
        let idx = self.index.lock().unwrap();
        self.mechanism_bounds_with_index(&idx, server, client, c2s, focus, occupied)
    }

    /// Compares the occupied cells of the assembly against the minimum-radius
    /// cube centered on the focus part, even off-center.
    fn required_area(&self, focus: Bounds, occupied: Option<Bounds>) -> Option<(CellKey, CellKey)> {
        if !matches!(self.integrity, 2 | 3) {
            return None;
        }
        let center = cell(focus.center);
        let min = center.map(|c| c.saturating_sub(self.min_rings));
        if self.integrity == 3 {
            let max = center.map(|c| c.saturating_add(self.min_rings));
            let bounds = occupied.unwrap_or(focus);
            let limit = Vec3::splat(rustudio_core::mech::STREAM_FOCUS_LIMIT);
            let lo = cell((bounds.center - bounds.half).clamp(-limit, limit));
            let end = ((bounds.center + bounds.half).clamp(-limit, limit) / CELL).ceil().as_ivec3().to_array();
            let hi = std::array::from_fn(|i| end[i].saturating_sub(1).max(lo[i]));
            if (0..3).all(|i| min[i] <= lo[i] && hi[i] <= max[i]) {
                return Some((lo, hi));
            }
        }
        let end = (focus.center / CELL).ceil().as_ivec3().to_array();
        Some((min, end.map(|c| c.saturating_add(self.min_rings - 1))))
    }

    fn pause_area_missing(
        &self,
        idx: &StreamingIndex,
        d: &Document,
        mapped: &rustudio_core::RefMap,
        lo: CellKey,
        hi: CellKey,
    ) -> bool {
        let inside = |key: CellKey| (0..3).all(|i| lo[i] <= key[i] && key[i] <= hi[i]);
        let missing = |r: &Ref| {
            !mapped.contains_key(r) && crate::replicate::replicated_for(d, *r, Some(self.player))
        };
        let missing_parts = if cell_count(lo, hi) > idx.cells.len() as i64 {
            idx.cells.iter().any(|(&key, parts)| inside(key) && parts.iter().any(missing))
        } else {
            cells(lo, hi).any(|key| idx.cells.get(&key).is_some_and(|parts| parts.iter().any(missing)))
        };
        missing_parts
            || idx.large.iter().any(|r| {
                let (a, b) = idx.parts[r].cells();
                (0..3).all(|i| a[i] <= hi[i] && lo[i] <= b[i]) && missing(r)
            })
            || idx.terrain.as_ref().is_some_and(|terrain| {
                let a = lo.map(|c| c.div_euclid(2));
                let b = hi.map(|c| c.div_euclid(2));
                let pending = |key| self.terrain_stand_in.is_some() || !self.terrain_loaded.contains(&key);
                if cell_count(a, b) > terrain.chunk_count() as i64 {
                    terrain.chunk_keys().any(|k| (0..3).all(|i| a[i] <= k[i] && k[i] <= b[i]) && pending(k))
                } else {
                    cells(a, b).any(|k| terrain.contains_chunk(k) && pending(k))
                }
            })
    }

    pub fn pause_area(&self) -> Option<(CellKey, CellKey)> {
        self.pause_area
    }

    /// Collects unmapped server refs (and their unmapped Workspace ancestor
    /// chain) currently required to clear `GameplayPaused` in `pause_area`.
    pub fn collect_pause_missing(&self, d: &Document, mapped: &rustudio_core::RefMap) -> FxHashSet<Ref> {
        let mut out = FxHashSet::default();
        let Some((lo, hi)) = self.pause_area else {
            return out;
        };
        let idx = self.index.lock().unwrap();
        let inside = |key: CellKey| (0..3).all(|i| lo[i] <= key[i] && key[i] <= hi[i]);
        let mut push_with_ancestors = |r: Ref| {
            if mapped.contains_key(&r) || !crate::replicate::replicated_for(d, r, Some(self.player)) {
                return;
            }
            let mut cur = r;
            while cur.is_some() && !mapped.contains_key(&cur) && out.insert(cur) {
                cur = d.dom.get_by_ref(cur).map_or(Ref::none(), |i| i.parent());
                if cur == self.workspace {
                    break;
                }
            }
        };
        if cell_count(lo, hi) > idx.cells.len() as i64 {
            for (&key, parts) in &idx.cells {
                if inside(key) {
                    for &r in parts {
                        push_with_ancestors(r);
                    }
                }
            }
        } else {
            for key in cells(lo, hi) {
                if let Some(parts) = idx.cells.get(&key) {
                    for &r in parts {
                        push_with_ancestors(r);
                    }
                }
            }
        }
        for &r in &idx.large {
            let (a, b) = idx.parts[&r].cells();
            if (0..3).all(|i| a[i] <= hi[i] && lo[i] <= b[i]) {
                push_with_ancestors(r);
            }
        }
        out
    }

    /// Re-evaluates `paused` against the already-computed `pause_area` after
    /// streaming arrivals have landed in `mapped`, so `GameplayPaused` clears
    /// on the same tick that required `StreamingMinRadius` parts arrive.
    pub fn refresh_pause_after_delivery(&mut self, d: &Document, mapped: &rustudio_core::RefMap) {
        if !self.paused || !self.initial_stream_delivered() {
            return;
        }
        let Some((lo, hi)) = self.pause_area else {
            self.paused = false;
            return;
        };
        let idx = self.index.lock().unwrap();
        self.paused = self.pause_area_missing(&idx, d, mapped, lo, hi);
    }

    /// Selection only queues arrivals. Until the corresponding client
    /// mappings exist, a delayed or partially drained region isn't ready.
    /// Check when entering a region and while waiting, not on idle frames.
    fn update_pause_with_index(
        &mut self,
        idx: &StreamingIndex,
        d: &Document,
        mapped: &rustudio_core::RefMap,
        focus: Option<Bounds>,
        occupied: Option<Bounds>,
    ) {
        if !self.initial_stream_delivered() {
            self.paused = matches!(self.integrity, 2 | 3);
            return;
        }
        let area = focus.and_then(|b| self.required_area(b, occupied));
        if area == self.pause_area && !self.paused {
            return;
        }
        self.pause_area = area;
        let Some((lo, hi)) = area else {
            self.paused = false;
            return;
        };
        self.paused = self.pause_area_missing(idx, d, mapped, lo, hi);
    }

    #[cfg(test)]
    fn update_pause(
        &mut self, d: &Document, mapped: &rustudio_core::RefMap, focus: Option<Bounds>, occupied: Option<Bounds>,
    ) {
        let index = Arc::clone(&self.index);
        let idx = index.lock().unwrap();
        self.update_pause_with_index(&idx, d, mapped, focus, occupied);
    }

    fn invalidate_focus_member(&mut self, part: Ref) {
        if self.focus_geometry.as_ref().is_some_and(|g| g.focus == part || g.members.contains(&part)) {
            self.focus_geometry = None;
        }
    }

    #[cfg(test)]
    pub fn changed(&mut self, d: &Document, ops: &[RepOp]) {
        self.changed_batched(d, None, ops);
    }

    pub fn changed_batched(&mut self, d: &Document, batch_id: Option<u64>, ops: &[RepOp]) {
        {
            let mut idx = self.index.lock().unwrap();
            idx.apply_ops(d, batch_id, ops);
            if self.seen_settings_rev != idx.settings_rev {
                self.integrity = idx.integrity;
                self.min_rings = idx.min_rings;
                self.seen_settings_rev = idx.settings_rev;
                self.selection_dirty = true;
            }
        }
        for op in ops {
            match op {
                RepOp::ReplicationFocus(player, part, add) if *player == self.player => {
                    if *add {
                        self.extra_foci.insert(*part, None);
                    } else if let Some(Some(center)) = self.extra_foci.remove(part) {
                        self.removed_foci.push(center);
                    }
                    self.focus_dirty = true;
                    self.next_step = 0.0;
                }
                RepOp::Prop(r, name) if matches!(name.as_str(), "Size" | "size" | "Shape" | "shape") => {
                    self.invalidate_focus_member(*r);
                }
                _ => {}
            }
        }
    }

    /// Synchronizes this peer's per-node buffers with the shared `StreamingIndex`
    /// since `seen_epoch` / `seen_delta_seq`. Returns `(rebuilt, assemblies_changed,
    /// terrain_changed, previous)`.
    fn sync_from_index(
        &mut self,
        idx: &StreamingIndex,
        d: &Document,
        mapped: &rustudio_core::RefMap,
    ) -> (bool, bool, bool, Vec<Ref>) {
        let mut previous = std::mem::take(&mut self.moved_previous);
        let assemblies_changed = self.seen_assemblies_rev != idx.assemblies_rev;
        if assemblies_changed {
            self.seen_assemblies_rev = idx.assemblies_rev;
            self.focus_geometry = None;
        }
        if self.seen_settings_rev != idx.settings_rev {
            self.integrity = idx.integrity;
            self.min_rings = idx.min_rings;
            self.seen_settings_rev = idx.settings_rev;
            self.selection_dirty = true;
        }
        let terrain_changed = self.seen_terrain_rev != idx.terrain_rev;
        self.seen_terrain_rev = idx.terrain_rev;

        // Full epoch resync if the shared index rebuilt/compacted or this peer
        // fell behind the bounded delta ring.
        if self.seen_epoch != idx.epoch || self.seen_delta_seq < idx.base_delta_seq {
            if self.seen_epoch == idx.epoch {
                previous.extend(
                    idx.nodes
                        .iter()
                        .zip(self.visible.iter().copied())
                        .filter_map(|(node, vis)| (vis && node.id.is_some()).then_some(node.id)),
                );
            } else if self.seen_epoch + 1 == idx.epoch && !idx.prev_epoch_ids.is_empty() {
                previous.extend(
                    idx.prev_epoch_ids
                        .iter()
                        .zip(self.visible.iter().copied())
                        .filter_map(|(&id, vis)| (vis && id.is_some()).then_some(id)),
                );
            } else {
                previous.extend(
                    mapped
                        .keys()
                        .copied()
                        .filter(|r| idx.indices.contains_key(r)),
                );
            }
            let n = idx.nodes.len();
            self.visible.clear();
            self.visible.resize(n, false);
            self.whole.clear();
            self.whole.resize(n, false);
            self.priority.clear();
            self.priority.resize(n, f32::INFINITY);
            self.pending_arrivals.clear();
            self.collider_revision += 1;
            self.unstreamed_reset = true;
            self.unstreamed_dirty.clear();
            self.focus_dirty = true;
            self.seen_epoch = idx.epoch;
            self.seen_delta_seq = idx.delta_seq;
            return (true, assemblies_changed, terrain_changed, previous);
        }

        // Incremental catch-up over the deltas appended since `seen_delta_seq`.
        let skip = (self.seen_delta_seq - idx.base_delta_seq) as usize;
        for delta in idx.deltas.iter().skip(skip) {
            match delta {
                IndexDelta::Inserted {
                    parent_idx,
                    indices,
                    has_part,
                    has_model,
                    relocated,
                } => {
                    if let Some(&max_i) = indices.iter().max() {
                        let need = max_i + 1;
                        if self.visible.len() < need {
                            self.visible.resize(need, false);
                            self.whole.resize(need, false);
                            self.priority.resize(need, f32::INFINITY);
                        }
                    }
                    if *has_part {
                        self.collider_revision += 1;
                        if !self.unstreamed_reset {
                            for &i in indices {
                                let node = &idx.nodes[i];
                                if node.part && node.id.is_some() {
                                    self.unstreamed_dirty.insert(node.id);
                                }
                            }
                        }
                    }
                    let has_special = *has_model
                        || indices.iter().any(|&i| {
                            let id = idx.nodes[i].id;
                            id.is_some() && (id == self.character || idx.is_persistent_for(id, self.player))
                        });
                    let parent_whole = self.whole.get(*parent_idx).copied().unwrap_or(false);
                    let parent_visible = self.visible.get(*parent_idx).copied().unwrap_or(false);
                    let can_fast = !*relocated && !self.selection_dirty && !assemblies_changed;
                    if can_fast && !*has_part && !has_special {
                        for &i in indices {
                            if idx.nodes[i].id.is_none() {
                                continue;
                            }
                            let p = idx.nodes[i].parent.unwrap_or(*parent_idx);
                            self.visible[i] = parent_visible;
                            self.whole[i] = parent_whole;
                            self.priority[i] = if parent_visible { self.priority[p] } else { f32::INFINITY };
                            if parent_visible {
                                self.pending_arrivals.insert(i);
                                self.incremental_changed = true;
                            }
                        }
                    } else if can_fast && parent_whole && !has_special {
                        for &i in indices {
                            let id = idx.nodes[i].id;
                            if id.is_none() {
                                continue;
                            }
                            let dist = idx
                                .parts
                                .get(&id)
                                .and_then(|&b| self.part_interest_dist(d, b));
                            if let Some(sq) = dist {
                                self.selected.insert(id, sq);
                                self.priority[i] = sq;
                            } else {
                                let p = idx.nodes[i].parent.unwrap_or(*parent_idx);
                                self.priority[i] = self.priority[p];
                            }
                            self.visible[i] = true;
                            self.whole[i] = true;
                            self.pending_arrivals.insert(i);
                            self.incremental_changed = true;
                        }
                    } else if can_fast
                        && !has_special
                        && parent_visible
                        && self.joined
                        && !idx.ancestors_have_model(*parent_idx)
                    {
                        for &i in indices {
                            let node = &idx.nodes[i];
                            if node.id.is_none() {
                                continue;
                            }
                            if node.part {
                                let id = node.id;
                                if let Some(sq) = idx
                                    .parts
                                    .get(&id)
                                    .and_then(|&b| self.part_interest_dist(d, b))
                                {
                                    self.selected.insert(id, sq);
                                    self.visible[i] = true;
                                    self.priority[i] = sq;
                                    self.pending_arrivals.insert(i);
                                    self.incremental_changed = true;
                                }
                            } else {
                                let p = node.parent.unwrap_or(*parent_idx);
                                let pv = self.visible[p];
                                self.visible[i] = pv;
                                self.whole[i] = self.whole[p];
                                if pv {
                                    self.priority[i] = self.priority[p];
                                    self.pending_arrivals.insert(i);
                                    self.incremental_changed = true;
                                }
                            }
                        }
                    } else {
                        self.selection_dirty = true;
                        if *has_part {
                            self.focus_dirty = true;
                        }
                    }
                }
                IndexDelta::Removed {
                    entries,
                    keep_previous,
                } => {
                    let mut selection_affected = *keep_previous;
                    let mut removed_part = false;
                    for &(index, id, is_part, is_model_or_persistent) in entries {
                        let was_visible = self.visible.get(index).copied().unwrap_or(false);
                        if *keep_previous && was_visible {
                            previous.push(id);
                        }
                        if let Some(v) = self.visible.get_mut(index) {
                            *v = false;
                        }
                        if let Some(w) = self.whole.get_mut(index) {
                            *w = false;
                        }
                        if let Some(p) = self.priority.get_mut(index) {
                            *p = f32::INFINITY;
                        }
                        self.pending_arrivals.remove(&index);
                        if is_part {
                            selection_affected = true;
                            removed_part = true;
                            self.selected.remove(&id);
                            self.outside_until.remove(&id);
                            if !self.unstreamed_reset {
                                self.unstreamed_dirty.insert(id);
                            }
                        } else if is_model_or_persistent || id == self.character {
                            selection_affected = true;
                        }
                    }
                    if selection_affected {
                        self.selection_dirty = true;
                    }
                    if removed_part {
                        self.collider_revision += 1;
                    }
                }
                IndexDelta::Reparented | IndexDelta::ModeChanged => {
                    self.selection_dirty = true;
                }
                IndexDelta::PartMoved { cell_changed } => {
                    if *cell_changed {
                        self.focus_dirty = true;
                    }
                }
                IndexDelta::FocusMemberInvalidated(r) => {
                    self.invalidate_focus_member(*r);
                }
                IndexDelta::Persistence { player } => {
                    if *player == self.player {
                        self.selection_dirty = true;
                    }
                }
            }
        }
        self.seen_delta_seq = idx.delta_seq;
        let n = idx.nodes.len();
        if self.visible.len() < n {
            self.visible.resize(n, false);
            self.whole.resize(n, false);
            self.priority.resize(n, f32::INFINITY);
        }
        (false, assemblies_changed, terrain_changed, previous)
    }

    fn select(&mut self, idx: &StreamingIndex, previous: Vec<Ref>) {
        let n = idx.nodes.len();
        let improved = idx.model_streaming_behavior == 2;
        let spatial = &idx.spatial;
        let mut distance = std::mem::take(&mut self.select_distance);
        distance.clear();
        distance.resize(n, f32::INFINITY);
        let mut persistent = std::mem::take(&mut self.select_persistent);
        persistent.clear();
        persistent.resize(n, false);
        for (&r, &dist) in &self.selected {
            if let Some(&index) = idx.indices.get(&r) {
                distance[index] = dist;
            }
        }
        for (i, node) in idx.nodes.iter().enumerate().rev() {
            if node.id.is_none() {
                continue;
            }
            persistent[i] |= node.id == self.character
                || (self.joined && node.mode == Some(2))
                || (node.mode == Some(3) && idx.is_persistent_for(node.id, self.player));
            if let Some(p) = node.parent {
                persistent[p] |= persistent[i];
                distance[p] = distance[p].min(distance[i]);
            }
        }
        self.departures.clear();
        let mut included = std::mem::take(&mut self.select_included);
        included.clear();
        included.resize(n, false);
        let mut whole = std::mem::take(&mut self.select_whole);
        whole.clear();
        whole.resize(n, false);
        for (i, node) in idx.nodes.iter().enumerate() {
            if node.id.is_none() {
                continue;
            }
            let (parent, all) = node
                .parent
                .map_or((true, false), |p| (included[p], whole[p]));
            let atomic = matches!(node.mode, Some(1..=3));
            let own = node.id == self.character
                || (self.joined && node.mode == Some(2))
                || (node.mode == Some(3) && persistent[i]);
            let hit = distance[i].is_finite();
            let gated =
                node.part || (spatial[i] && (atomic || (improved && node.mode.is_some())));
            included[i] = parent && (all || !gated || hit || persistent[i]);
            whole[i] = included[i] && (all || own || (atomic && (hit || persistent[i])));
            // Non-part children of a streamed Part (SpecialMesh, SurfaceAppearance,
            // Decal, Texture, etc.) and atomic-model descendants inherit their
            // parent's distance priority so they are never sorted behind distant
            // parts at `f32::INFINITY`.
            if included[i] && !distance[i].is_finite() && (!node.part || all) {
                if let Some(p) = node.parent {
                    distance[i] = distance[p];
                }
            }
            let was_visible = self.visible.get(i).copied().unwrap_or(false);
            if !included[i] && was_visible {
                self.departures.push(node.id);
            } else if included[i] && !was_visible {
                self.pending_arrivals.insert(i);
            }
        }
        self.select_persistent = persistent;
        self.select_distance = std::mem::replace(&mut self.priority, distance);
        self.select_included = std::mem::replace(&mut self.visible, included);
        self.select_whole = std::mem::replace(&mut self.whole, whole);
        self.departures.extend(previous.into_iter().filter(|r| {
            idx.indices.get(r).is_some_and(|&index| !self.visible[index])
        }));
    }

    /// Incremental selection fast path for steady-state movement when no parts
    /// exited `self.selected` and tree/mode/persistence topology did not change.
    /// Avoids the two full-tree O(N) passes of `select()` by updating only the
    /// newly entered parts, their ancestor chains, and any newly activated
    /// model/container subtrees.
    fn select_entering_only(&mut self, idx: &StreamingIndex) {
        let improved = idx.model_streaming_behavior == 2;
        let spatial = &idx.spatial;
        self.departures.clear();
        let mut chain: Vec<usize> = Vec::new();
        let mut propagate: Vec<usize> = Vec::new();

        // Keep priority up-to-date for still-pending arrivals whose distance moved.
        for &i in &self.pending_arrivals {
            if let Some(node) = idx.nodes.get(i) {
                if node.part {
                    if let Some(&dist) = self.selected.get(&node.id) {
                        self.priority[i] = dist;
                    }
                }
            }
        }

        for (&r, &dist) in &self.selected {
            if self.selection_scratch.contains_key(&r) {
                continue;
            }
            let Some(&leaf) = idx.indices.get(&r) else { continue };
            chain.clear();
            let mut cur = Some(leaf);
            while let Some(u) = cur {
                if dist < self.priority[u] {
                    self.priority[u] = dist;
                }
                chain.push(u);
                cur = idx.nodes[u].parent;
            }
            for &u in chain.iter().rev() {
                let node = &idx.nodes[u];
                if node.id.is_none() {
                    continue;
                }
                let (parent, all) = node
                    .parent
                    .map_or((true, false), |p| (self.visible[p], self.whole[p]));
                let atomic = matches!(node.mode, Some(1..=3));
                let pers = self.select_persistent[u];
                let own = node.id == self.character
                    || (self.joined && node.mode == Some(2))
                    || (node.mode == Some(3) && pers);
                let hit = self.priority[u].is_finite();
                let gated =
                    node.part || (spatial[u] && (atomic || (improved && node.mode.is_some())));
                let new_inc = parent && (all || !gated || hit || pers);
                let new_whole = new_inc && (all || own || (atomic && (hit || pers)));
                if new_inc && (!node.part || all) {
                    if let Some(p) = node.parent {
                        let pp = self.priority[p];
                        if pp < self.priority[u] {
                            self.priority[u] = pp;
                        }
                    }
                }
                let was_inc = self.visible[u];
                let was_whole = self.whole[u];
                if new_inc && !was_inc {
                    self.visible[u] = true;
                    self.pending_arrivals.insert(u);
                }
                if new_whole && !was_whole {
                    self.whole[u] = true;
                }
                if (new_inc && !was_inc) || (new_whole && !was_whole) {
                    let mut ch = node.first_child;
                    while let Some(k) = ch {
                        propagate.push(k);
                        ch = idx.nodes[k].next_sibling;
                    }
                }
            }
            while let Some(u) = propagate.pop() {
                let node = &idx.nodes[u];
                if node.id.is_none() {
                    continue;
                }
                let (parent, all) = node
                    .parent
                    .map_or((true, false), |p| (self.visible[p], self.whole[p]));
                let atomic = matches!(node.mode, Some(1..=3));
                let pers = self.select_persistent[u];
                let own = node.id == self.character
                    || (self.joined && node.mode == Some(2))
                    || (node.mode == Some(3) && pers);
                let hit = self.priority[u].is_finite();
                let gated =
                    node.part || (spatial[u] && (atomic || (improved && node.mode.is_some())));
                let new_inc = parent && (all || !gated || hit || pers);
                let new_whole = new_inc && (all || own || (atomic && (hit || pers)));
                if new_inc && (!node.part || all) {
                    if let Some(p) = node.parent {
                        let pp = self.priority[p];
                        if pp < self.priority[u] {
                            self.priority[u] = pp;
                        }
                    }
                }
                let was_inc = self.visible[u];
                let was_whole = self.whole[u];
                if (new_inc && !was_inc) || (new_whole && !was_whole) {
                    if new_inc && !was_inc {
                        self.visible[u] = true;
                        self.pending_arrivals.insert(u);
                    }
                    if new_whole && !was_whole {
                        self.whole[u] = true;
                    }
                    let mut ch = node.first_child;
                    while let Some(k) = ch {
                        propagate.push(k);
                        ch = idx.nodes[k].next_sibling;
                    }
                }
            }
        }
    }

    pub fn set_guest_pressure(&mut self, low: bool) {
        self.guest_low_memory = low;
        // A warning and its recovery can arrive in the same receive batch.
        self.guest_pressure_pending |= low;
    }

    fn update_pressure(&mut self, host_sample: Option<bool>) -> bool {
        // Act on warnings immediately. Only the periodic host check can
        // clear pressure, so a guest cannot cancel a host warning or force
        // a full interest rebuild every frame by alternating hints.
        let warning = std::mem::take(&mut self.guest_pressure_pending);
        let low = warning || self.guest_low_memory || host_sample.unwrap_or(self.low_memory);
        std::mem::replace(&mut self.low_memory, low) != low
    }

    /// Selection is cell-based, but completion belongs to the individual
    /// caller. Refreshing an existing hold changes neither part nor terrain
    /// interest, even if the previous caller has already resumed.
    fn update_requests(&mut self, time: f64, requests: Vec<StreamRequest>) -> bool {
        // Pressure abandons temporary foci including requests still in
        // flight. The primary and explicit replication foci are independent.
        if self.low_memory {
            let changed = !self.request_holds.is_empty();
            self.request_holds.clear();
            for request in self.requests.drain(..) {
                request.complete.store(true, Ordering::Relaxed);
            }
            for request in requests {
                request.complete.store(true, Ordering::Relaxed);
            }
            return changed;
        }
        let mut changed = false;
        for request in requests {
            if request.player != self.player || !request.position.is_finite() {
                request.complete.store(true, Ordering::Relaxed);
                continue;
            }
            if request.complete.load(Ordering::Relaxed) {
                continue;
            }
            let center = cell(request.position);
            let hold = self.request_holds.entry(center).or_insert_with(|| {
                changed = true;
                RequestHold::default()
            });
            hold.waiting += 1;
            self.requests.push(ActiveRequest {
                center,
                until: time + REQUEST_HOLD,
                through: None,
                complete: request.complete,
            });
        }
        self.requests.retain(|request| {
            if request.complete.load(Ordering::Relaxed) {
                // Caller timed out. Do not extend the hold for this call.
                self.request_holds.get_mut(&request.center).unwrap().waiting -= 1;
                return false;
            }
            true
        });
        let count = self.request_holds.len();
        if count != 0 {
            self.request_holds.retain(|_, hold| hold.waiting > 0 || hold.until > time);
        }
        changed || count != self.request_holds.len()
    }

    pub fn step(
        &mut self, d: &Document, time: f64, requests: Vec<StreamRequest>, mapped: &rustudio_core::RefMap,
        physics: Option<&Physics>, client: Option<(&Document, &rustudio_core::RefMap)>,
    ) -> bool {
        let index = Arc::clone(&self.index);
        let mut idx = index.lock().unwrap();
        idx.ensure_ready(d);
        let (rebuilt, assemblies_changed, terrain_changed, previous) = self.sync_from_index(&idx, d, mapped);
        let selection_changed = std::mem::take(&mut self.selection_dirty);
        let incremental = std::mem::take(&mut self.incremental_changed);

        let character = ref_property(d, self.player, "Character");
        let focus = ref_property(d, self.player, "ReplicationFocus");
        let primary = ref_property(d, character, "PrimaryPart");
        let root = d
            .find_named(character, "HumanoidRootPart")
            .unwrap_or(primary);
        let part_bounds = |r| bounds(d, r).map(|b| (r, b));
        let character_bounds = || part_bounds(primary).or_else(|| part_bounds(root));
        let focus_bounds = part_bounds(focus).or_else(character_bounds);
        let position = focus_bounds.map(|(_, b)| b.center)
            .or_else(|| (time > 0.0).then_some(self.spawn_focus).flatten());
        let mut extra_moved = false;
        for (part, prev) in &mut self.extra_foci {
            let current = idx.parts.get(part).copied()
                .or_else(|| idx.indices.contains_key(part).then(|| bounds(d, *part)).flatten())
                .map(|b| cell(b.center));
            extra_moved |= *prev != current;
            *prev = current;
        }
        let region = position.map(cell);
        let moved = self.evaluated_cell != region;
        let jumped = self
            .focus
            .zip(position)
            .is_none_or(|(a, b)| a.distance_squared(b) > CELL * CELL);
        self.focus = position;
        let changed_character = self.character != character;
        self.character = character;
        let joining = !self.joined && self.player.is_some() && time > 0.0;
        self.joined |= joining;
        if (position.is_some() || !self.extra_foci.is_empty()) && self.target_at.is_none() {
            self.target_at = Some(time + JOIN_TARGET_DELAY);
        }
        let target_started = self.target_at.is_some_and(|at| time >= at);
        let new_phase = target_started != self.target_started;
        self.target_started = target_started;
        let client_focus = if focus.is_some() && !mapped.contains_key(&focus) {
            character_bounds()
        } else {
            focus_bounds
        };
        let occupied = if self.integrity == 3 && self.initial_stream_delivered() {
            client_focus.and_then(|(part, _)| {
                let occupied = self.occupied_bounds_with_index(&idx, d, part, physics)?;
                Some(match (client, mapped.get(&part)) {
                    (Some((client, c2s)), Some(&local)) => {
                        self.mechanism_bounds_with_index(&idx, d, client, c2s, local, occupied)
                    }
                    _ => occupied,
                })
            })
        } else {
            None
        };
        self.update_pause_with_index(&idx, d, mapped, client_focus.map(|(_, b)| b), occupied);
        let host_sample = sample_stream_pressure(time, &mut self.memory_check_at);
        let memory_changed = self.update_pressure(host_sample);
        let request_changed = self.update_requests(time, requests);
        let invalidated = rebuilt
            || assemblies_changed
            || selection_changed
            || memory_changed
            || extra_moved
            || changed_character
            || joining
            || new_phase
            || terrain_changed
            || request_changed;
        let full_due = time >= self.next_step;
        let full_jump = moved && jumped && time >= self.last_full_select + INTERVAL;
        if !invalidated && !full_jump {
            if !full_due {
                // High-speed movement (>64 studs/frame): throttle full O(Workspace)
                // target-radius sweeps to `INTERVAL` while still queueing any
                // unmapped `StreamingMinRadius` parts immediately on cell crossing.
                let min_added = if moved && self.min_evaluated_cell != region {
                    self.select_min_radius_fast(&idx, d, region, mapped)
                } else {
                    false
                };
                return incremental || min_added;
            }
            if !moved && !self.focus_dirty {
                if self.outside_until.is_empty() && self.terrain_outside_until.is_empty() {
                    return incremental;
                }
                if self
                    .outside_until
                    .values()
                    .chain(self.terrain_outside_until.values())
                    .all(|&until| time < until)
                {
                    self.next_step = time + INTERVAL;
                    return incremental;
                }
            }
        }
        let _scope = rustudio_core::bench::scope("rep_stream_interest");
        self.next_step = time + INTERVAL;
        self.last_full_select = time;
        self.evaluated_cell = region;
        self.min_evaluated_cell = region;
        self.focus_dirty = false;
        let min = radius(d, self.workspace, "StreamingMinRadius", 64.0);
        let target = if target_started && !self.low_memory {
            radius(d, self.workspace, "StreamingTargetRadius", 1024.0).max(min)
        } else {
            min
        };
        let retain = !self.low_memory && enum_property(d, self.workspace, "StreamOutBehavior") != 2;
        let mut next = std::mem::take(&mut self.selection_scratch);
        next.clear();
        if let Some(center) = region {
            idx.nearby(center, target, &mut next);
        }
        for &center in self.extra_foci.values().flatten() {
            idx.nearby(center, target, &mut next);
        }
        for &center in self.request_holds.keys() {
            idx.nearby(center, min, &mut next);
        }
        for members in &idx.assemblies {
            let nearest = members
                .iter()
                .filter_map(|r| next.get(r).copied())
                .min_by(f32::total_cmp);
            if let Some(distance) = nearest {
                for &r in members {
                    if idx.parts.contains_key(&r) {
                        next.insert(r, distance);
                    }
                }
            }
        }
        let removed_foci = std::mem::take(&mut self.removed_foci);
        let entering = next.keys().any(|r| !self.selected.contains_key(r));
        self.outside_until
            .retain(|r, _| idx.parts.contains_key(r) && !next.contains_key(r));
        for (&r, &dist) in &self.selected {
            if !idx.parts.contains_key(&r) || next.contains_key(&r) {
                continue;
            }
            let from_removed_focus = !removed_foci.is_empty()
                && idx.parts.get(&r).is_some_and(|b| {
                    removed_foci
                        .iter()
                        .any(|&center| b.region_distance(center) <= target)
                });
            let grace = if from_removed_focus {
                FOCUS_REMOVAL_GRACE
            } else {
                STREAM_OUT_GRACE
            };
            let until = *self.outside_until.entry(r).or_insert(time + grace);
            if retain || (!self.low_memory && time < until) {
                next.insert(r, dist);
            } else {
                self.outside_until.remove(&r);
            }
        }
        let structural_dirty = rebuilt || selection_changed || changed_character || joining;
        let any_exited = self.selected.keys().any(|r| !next.contains_key(r));
        let dirty = structural_dirty || entering || any_exited || next.len() != self.selected.len();
        self.selection_scratch = std::mem::replace(&mut self.selected, next);
        if dirty {
            let can_incremental = !structural_dirty
                && !any_exited
                && previous.is_empty()
                && self.visible.len() == idx.nodes.len()
                && self.whole.len() == idx.nodes.len()
                && self.priority.len() == idx.nodes.len()
                && self.select_persistent.len() == idx.nodes.len();
            if can_incremental {
                self.select_entering_only(&idx);
            } else {
                #[cfg(test)]
                {
                    self.full_select_count += 1;
                }
                self.select(&idx, previous);
            }
        }
        let terrain = idx.terrain.clone();
        drop(idx);
        self.update_terrain(terrain.as_deref(), terrain_changed, target, min, retain, time, &removed_foci);
        dirty || incremental
    }

    fn update_terrain(
        &mut self,
        terrain: Option<&Voxels>,
        dirty: bool,
        target: f32,
        min: f32,
        retain: bool,
        time: f64,
        removed_foci: &[CellKey],
    ) {
        let Some(terrain) = terrain else {
            if dirty {
                let shared = self.terrain_shared.get_or_insert_with(terrain_store::Shared::new);
                shared.mirror(&Voxels::empty(), self.terrain_loaded.drain(), |_| false);
                self.terrain_stand_in = Some(shared.stand_in());
            }
            return;
        };
        let old = &self.terrain_loaded;
        let mut next: FxHashSet<_> = terrain
            .chunk_keys()
            .filter(|&key| {
                let bounds = Bounds {
                    center: Vec3::from_array(key.map(|x| x as f32 * 128.0 + 64.0)),
                    half: Vec3::splat(63.875),
                };
                self.focus
                    .is_some_and(|p| bounds.region_distance(cell(p)) <= target)
                    || self.extra_foci.values().flatten().any(|&key| bounds.region_distance(key) <= target)
                    || self
                        .request_holds
                        .keys()
                        .any(|&center| bounds.region_distance(center) <= min)
            })
            .collect();
        self.terrain_outside_until
            .retain(|key, _| !next.contains(key) && terrain.contains_chunk(*key));
        for &key in old {
            if next.contains(&key) || !terrain.contains_chunk(key) {
                continue;
            }
            let from_removed_focus = !removed_foci.is_empty() && {
                let bounds = Bounds {
                    center: Vec3::from_array(key.map(|x| x as f32 * 128.0 + 64.0)),
                    half: Vec3::splat(63.875),
                };
                removed_foci
                    .iter()
                    .any(|&center| bounds.region_distance(center) <= target)
            };
            let grace = if from_removed_focus {
                FOCUS_REMOVAL_GRACE
            } else {
                STREAM_OUT_GRACE
            };
            let until = *self.terrain_outside_until.entry(key).or_insert(time + grace);
            if retain || (!self.low_memory && time < until) {
                next.insert(key);
            } else {
                self.terrain_outside_until.remove(&key);
            }
        }
        if dirty || *old != next {
            let _scope = rustudio_core::bench::scope("rep_stream_terrain");
            let keys: Vec<CellKey> = if dirty {
                old.union(&next).copied().collect()
            } else {
                old.symmetric_difference(&next).copied().collect()
            };
            let fresh = self.terrain_shared.is_none();
            let shared = self.terrain_shared.get_or_insert_with(terrain_store::Shared::new);
            if shared.mirror(terrain, keys, |key| next.contains(&key)) || fresh {
                self.terrain_stand_in = Some(shared.stand_in());
            }
            self.terrain_loaded = next;
        }
    }

    /// The client's terrain as it stands (a copy of the shared grid).
    #[cfg(test)]
    fn client_terrain(&self) -> Option<Voxels> {
        self.terrain_shared.as_ref().map(|s| s.snapshot().0)
    }

    pub fn initial_stream_delivered(&self) -> bool {
        self.joined && self.target_started
    }

    /// Record each batch's last sequence once its arrivals have been enqueued.
    /// Attach continuations keep their parent's sequence. Later writes and
    /// requests cannot postpone an earlier batch. Returns true exactly once
    /// for Workspace.PersistentLoaded.
    pub fn finish_delivery(&mut self, last: u64, first_waiting: Option<u64>, mapped: &rustudio_core::RefMap) -> bool {
        let delivered = |through: &mut Option<u64>| {
            let end = *through.get_or_insert(last);
            first_waiting.is_none_or(|seq| seq > end)
        };
        self.requests.retain_mut(|request| {
            if delivered(&mut request.through) {
                let hold = self.request_holds.get_mut(&request.center).unwrap();
                hold.waiting -= 1;
                if !request.complete.swap(true, Ordering::Relaxed) {
                    hold.until = hold.until.max(request.until);
                }
                return false;
            }
            true
        });
        if !self.ready
            && self.initial_stream_delivered()
            && (!self.await_character
                || (self.character.is_some() && mapped.contains_key(&self.character)))
            && delivered(&mut self.initial_through)
            && mapped.contains_key(&self.player)
        {
            self.ready = true;
            return true;
        }
        false
    }

    pub fn atomic(&self, r: Ref) -> bool {
        if r == self.character {
            return true;
        }
        let idx = self.index.lock().unwrap();
        idx.indices.get(&r).is_some_and(|&index| {
            let node = &idx.nodes[index];
            node.part || matches!(node.mode, Some(1..=3))
        })
    }

    /// Fast O(min-radius cells) arrival pass used when crossing streaming cells
    /// faster than `INTERVAL` so `StreamingMinRadius` parts reach the client
    /// immediately without running a full O(Workspace) `select()` every tick.
    fn select_min_radius_fast(
        &mut self,
        idx: &StreamingIndex,
        d: &Document,
        region: Option<CellKey>,
        mapped: &rustudio_core::RefMap,
    ) -> bool {
        self.min_evaluated_cell = region;
        let Some(center) = region else {
            return false;
        };
        let min = radius(d, self.workspace, "StreamingMinRadius", 64.0);
        let mut nearby = FxHashMap::default();
        idx.nearby(center, min, &mut nearby);
        if nearby.is_empty() {
            return false;
        }
        let mut added = false;
        let n = idx.nodes.len();
        if self.visible.len() < n {
            self.visible.resize(n, false);
            self.whole.resize(n, false);
            self.priority.resize(n, f32::INFINITY);
        }
        let improved = idx.model_streaming_behavior == 2;
        let mut chain = Vec::new();
        let mut desc_stack = Vec::new();
        for (r, dist) in nearby {
            self.selected
                .entry(r)
                .and_modify(|cur| *cur = cur.min(dist))
                .or_insert(dist);
            self.outside_until.remove(&r);
            let Some(&node_idx) = idx.indices.get(&r) else { continue };
            let mut atomic_root = None;
            if mapped.contains_key(&r) {
                self.visible[node_idx] = true;
                self.priority[node_idx] = self.priority[node_idx].min(dist);
            } else {
                chain.clear();
                let mut cur = Some(node_idx);
                while let Some(i) = cur {
                    if self.visible[i] && idx.nodes[i].mode.is_none() {
                        break;
                    }
                    chain.push(i);
                    if matches!(idx.nodes[i].mode, Some(1..=3)) {
                        atomic_root = Some(i);
                    }
                    if self.visible[i] {
                        break;
                    }
                    cur = idx.nodes[i].parent;
                }
                for &i in chain.iter().rev() {
                    let was = self.visible[i];
                    self.visible[i] = true;
                    self.priority[i] = self.priority[i].min(dist);
                    if !was {
                        self.pending_arrivals.insert(i);
                        added = true;
                    }
                }
                if idx.model_streaming_behavior == 2 {
                    self.selection_dirty = true;
                }
            }
            if let Some(root) = atomic_root {
                self.whole[root] = true;
                let mut stack = vec![root];
                while let Some(i) = stack.pop() {
                    let was = self.visible[i];
                    self.visible[i] = true;
                    self.whole[i] = true;
                    self.priority[i] = self.priority[i].min(dist);
                    if !was {
                        self.pending_arrivals.insert(i);
                        added = true;
                    }
                    let mut child = idx.nodes[i].first_child;
                    while let Some(c) = child {
                        stack.push(c);
                        child = idx.nodes[c].next_sibling;
                    }
                }
            } else {
                // Propagate visibility and priority down into non-gated
                // descendants of the Part (SpecialMesh, SurfaceAppearance,
                // Decal, Texture, etc.) so `copy_subtree` replicates them
                // atomically with the Part instead of shipping a naked Part
                // box whose mesh/appearance arrives later.
                desc_stack.clear();
                let mut child = idx.nodes[node_idx].first_child;
                while let Some(c) = child {
                    desc_stack.push(c);
                    child = idx.nodes[c].next_sibling;
                }
                while let Some(c) = desc_stack.pop() {
                    let node = &idx.nodes[c];
                    if node.id.is_none() {
                        continue;
                    }
                    let atomic = matches!(node.mode, Some(1..=3));
                    let gated =
                        node.part || (idx.spatial[c] && (atomic || (improved && node.mode.is_some())));
                    if gated {
                        continue;
                    }
                    let was = self.visible[c];
                    self.visible[c] = true;
                    self.priority[c] = self.priority[c].min(dist);
                    if !was {
                        self.pending_arrivals.insert(c);
                        added = true;
                    }
                    let mut grand = node.first_child;
                    while let Some(g) = grand {
                        desc_stack.push(g);
                        grand = idx.nodes[g].next_sibling;
                    }
                }
            }
        }
        added
    }

    /// Splits newly eligible Workspace arrivals into `(urgent, normal)`:
    /// - `urgent`: parts/containers within `StreamingMinRadius` (or active
    ///   `RequestStreamAroundAsync` calls, character, or persistent models)
    ///   that must arrive ahead of distant `StreamingTargetRadius` parts.
    /// - `normal`: background `StreamingTargetRadius` arrivals.
    pub fn take_arrivals_unseen(
        &mut self,
        d: &Document,
        mapped: &rustudio_core::RefMap,
        queued: &FxHashSet<Ref>,
    ) -> (Vec<Ref>, Vec<Ref>) {
        if self.pending_arrivals.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let min = radius(d, self.workspace, "StreamingMinRadius", 64.0);
        let min_rings_dist = (min / CELL).floor() * CELL;
        let min_sq = min_rings_dist * min_rings_dist + 1.0;
        let has_active_requests = !self.requests.is_empty();
        let idx = self.index.lock().unwrap();
        let mut urgent = Vec::new();
        let mut normal = Vec::new();
        let pending = std::mem::take(&mut self.pending_arrivals);
        for index in pending {
            let Some(node) = idx.nodes.get(index) else { continue };
            if node.id.is_none()
                || !self.visible.get(index).copied().unwrap_or(false)
                || mapped.contains_key(&node.id)
                || queued.contains(&node.id)
            {
                continue;
            }
            let Some(parent) = node.parent else { continue };
            if mapped.contains_key(&idx.nodes[parent].id) {
                let prio = self.priority[index];
                let is_urgent = prio <= min_sq
                    || has_active_requests
                    || node.id == self.character
                    || matches!(node.mode, Some(2 | 3));
                if is_urgent {
                    urgent.push((prio, node.id));
                } else {
                    normal.push((prio, node.id));
                }
            }
        }
        urgent.sort_unstable_by(|(a, _), (b, _)| a.total_cmp(b));
        normal.sort_unstable_by(|(a, _), (b, _)| a.total_cmp(b));
        (
            urgent.into_iter().map(|(_, r)| r).collect(),
            normal.into_iter().map(|(_, r)| r).collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::{CFrame, Enum, Vector3};
    use rbx_dom_weak::{InstanceBuilder, ustr};

    #[test]
    fn bounds_touching_a_region_face_are_eligible_on_either_side() {
        let region = cell(Vec3::ZERO);
        for x in [-129.0, 193.0] {
            let bounds = Bounds { center: Vec3::new(x, 0.0, 0.0), half: Vec3::ONE };
            assert_eq!(bounds.region_distance(region), 128.0);
            let separated = Bounds { center: bounds.center + Vec3::X * x.signum() * 0.01, ..bounds };
            assert_eq!(separated.region_distance(region), 192.0);
        }
    }

    #[test]
    fn pressure_abandons_temporary_requests_only_for_the_affected_view() {
        let d = Document::new_place();
        let mut a = Streaming::new(&d);
        let mut b = Streaming::new(&d);
        a.player = Ref::new();
        b.player = Ref::new();
        let request = |player| StreamRequest {
            player,
            position: Vec3::X * 1024.,
            complete: Arc::new(AtomicBool::new(false)),
        };
        let pending = request(a.player);
        let concurrent = request(a.player);
        let other = request(b.player);
        assert!(a.update_requests(0., vec![pending.clone()]));
        assert!(b.update_requests(0., vec![other.clone()]));
        a.set_guest_pressure(true);
        a.set_guest_pressure(false);
        assert!(a.update_pressure(Some(false)));
        assert!(a.update_requests(1., vec![concurrent.clone()]));
        assert!(pending.complete.load(Ordering::Relaxed));
        assert!(concurrent.complete.load(Ordering::Relaxed));
        assert!(a.requests.is_empty() && a.request_holds.is_empty());
        assert!(!b.update_requests(1., vec![]));
        assert!(!other.complete.load(Ordering::Relaxed));
        assert_eq!(b.request_holds.len(), 1);
        let during = request(a.player);
        assert!(!a.update_pressure(None));
        assert!(!a.update_requests(2., vec![during.clone()]));
        assert!(during.complete.load(Ordering::Relaxed));
        assert!(a.update_pressure(Some(false)));
        let recovered = request(a.player);
        assert!(a.update_requests(3., vec![recovered.clone()]));
        assert!(!recovered.complete.load(Ordering::Relaxed));
        a.finish_delivery(1, None, &rustudio_core::RefMap::default());
        assert!(recovered.complete.load(Ordering::Relaxed));
        assert!(a.update_pressure(Some(true)));
        assert!(a.update_requests(4., vec![]));
        assert!(a.request_holds.is_empty());
    }

    #[test]
    fn streaming_requests_share_interest_but_keep_separate_delivery_and_hold_deadlines() {
        let d = Document::new_place();
        let mut state = Streaming::new(&d);
        state.player = Ref::new();
        let player = state.player;
        let request = |x| StreamRequest {
            player,
            position: Vec3::X * x,
            complete: Arc::new(AtomicBool::new(false)),
        };
        let a = request(0.);
        let b = request(63.);
        let c = request(64.);
        let mapped = rustudio_core::RefMap::default();
        let done = |r: &StreamRequest| r.complete.load(Ordering::Relaxed);
        assert!(state.update_requests(0., vec![a.clone()]));
        state.finish_delivery(1, Some(1), &mapped);
        assert!(!state.update_requests(1., vec![b.clone()]));
        assert_eq!(state.request_holds.len(), 1);
        state.finish_delivery(2, Some(2), &mapped);
        assert!(done(&a) && !done(&b));
        assert_eq!(state.requests.len(), 1);
        assert!(state.update_requests(2., vec![c.clone()]));
        assert_eq!(state.request_holds.len(), 2);
        assert!(!state.update_requests(REQUEST_HOLD, Vec::new()));
        assert!(!done(&b) && !done(&c));
        // A call without an explicit timeout can outlive the hold.
        assert!(!state.update_requests(REQUEST_HOLD + 1., Vec::new()));
        assert!(!done(&b) && !done(&c));
        b.complete.store(true, Ordering::Relaxed);
        assert!(state.update_requests(REQUEST_HOLD + 1., Vec::new()));
        assert!(!done(&c));
        assert_eq!(state.request_holds.len(), 1);
        state.finish_delivery(3, None, &mapped);
        assert!(done(&c) && state.requests.is_empty());
        assert!(state.update_requests(REQUEST_HOLD + 2., Vec::new()));
        assert!(state.request_holds.is_empty());
    }

    #[test]
    fn integrity_checks_the_occupied_cells_and_loaded_terrain() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let part = doc.dom.insert(ws, InstanceBuilder::new("Part").with_property("CFrame", CFrame::new(
            Vector3::new(96.0, 32.0, 32.0), CFrame::identity().orientation,
        )));
        let mut state = Streaming::new(&doc);
        state.joined = true;
        state.target_started = true;
        state.integrity = 3;
        state.min_rings = 1;
        let mut mapped: rustudio_core::RefMap = state.part_refs().into_iter()
            .filter(|&r| r != part).map(|r| (r, Ref::new())).collect();
        let focus = |x| Some(Bounds { center: Vec3::new(x, 32.0, 32.0), half: Vec3::ONE });
        // At x=63 the focus ends on the face. Then its leading edge
        // crosses into the unreplicated cell while its center stays put.
        state.update_pause(&doc, &mapped, focus(63.0), None);
        assert!(!state.paused);
        state.update_pause(&doc, &mapped, focus(63.1), None);
        assert!(state.paused);
        state.update_pause(&doc, &mapped, focus(32.0), None);
        assert!(!state.paused);
        state.integrity = 2;
        state.update_pause(&doc, &mapped, focus(32.0), None);
        assert!(state.paused);
        mapped.insert(part, Ref::new());
        state.update_pause(&doc, &mapped, focus(32.0), None);
        assert!(!state.paused);

        let mut terrain = Voxels::empty();
        terrain.fill_box([-4, 0, 0], [-1, 1, 1], rustudio_core::terrain::material_index("Rock").unwrap());
        state.integrity = 3;
        state.index.lock().unwrap().terrain = Some(Arc::new(terrain));
        state.update_pause(&doc, &mapped, focus(-10.0), None);
        assert!(state.paused);
        state.terrain_loaded.insert([-1, 0, 0]);
        state.update_pause(&doc, &mapped, focus(-10.0), None);
        assert!(!state.paused);
    }

    #[test]
    fn streaming_pause_only_spans_delivered_free_mechanisms() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let part = |x, anchored| InstanceBuilder::new("Part")
            .with_property("Anchored", anchored)
            .with_property("Size", Vector3::new(2.0, 2.0, 2.0))
            .with_property("CFrame", CFrame::new(Vector3::new(x, 32.0, 32.0), CFrame::identity().orientation));
        let focus = d.dom.insert(ws, part(24.0, false));
        let child = d.dom.insert(ws, part(72.0, false));
        let support = d.dom.insert(ws, part(-24.0, true));
        let missing = d.dom.insert(ws, part(96.0, true));
        let mut link = |a, b| {
            let a0 = d.dom.insert(a, InstanceBuilder::new("Attachment"));
            let a1 = d.dom.insert(b, InstanceBuilder::new("Attachment"));
            d.dom.insert(a, InstanceBuilder::new("RopeConstraint")
                .with_property("Attachment0", a0).with_property("Attachment1", a1))
        };
        let rope = link(focus, child);
        link(child, support);
        let mut stream = Streaming::new(&d);
        stream.integrity = 3;
        stream.min_rings = 1;
        stream.joined = true;
        stream.target_started = true;
        let mapped: rustudio_core::RefMap = stream.part_refs().into_iter().filter(|&r| r != missing).map(|r| (r, r)).collect();
        let initial = stream.occupied_bounds(&d, focus, None).unwrap();
        let extent = stream.mechanism_bounds(&d, &d, &mapped, focus, initial);
        stream.update_pause(&d, &mapped, bounds(&d, focus), Some(extent));
        assert!(stream.paused, "the free child reaches the missing region");
        let reverse = stream.occupied_bounds(&d, child, None).unwrap();
        let reverse = stream.mechanism_bounds(&d, &d, &mapped, child, reverse);
        assert_eq!(extent.cells(), reverse.cells());
        assert_eq!(extent.cells(), ([0, 0, 0], [1, 0, 0]), "exclude fixed support");
        // Real replica ids differ. After a teleport the delivered link is
        // valid, but the old child position must not expand a small mechanism.
        let mut server = Document::new_place();
        let ws = server.workspace().unwrap();
        let server_focus = server.dom.insert(ws, part(2080.0, false));
        let server_child = server.dom.insert(ws, part(2088.0, false));
        let c2s = [(focus, server_focus), (child, server_child)].into_iter().collect();
        let moved = stream.occupied_bounds(&server, server_focus, None).unwrap();
        let extent = stream.mechanism_bounds(&server, &d, &c2s, focus, moved);
        assert_eq!(extent.cells(), ([32, 0, 0], [32, 0, 0]));
        server.set_prop_live(server_child, ustr("CFrame"), Variant::CFrame(CFrame::new(
            Vector3::new(2128.0, 32.0, 32.0), CFrame::identity().orientation,
        )));
        let extent = stream.mechanism_bounds(&server, &d, &c2s, focus, moved);
        assert_eq!(extent.cells(), ([32, 0, 0], [33, 0, 0]));

        d.set_prop_live(rope, ustr("Enabled"), Variant::Bool(false));
        let extent = stream.mechanism_bounds(&d, &d, &mapped, focus, initial);
        stream.update_pause(&d, &mapped, bounds(&d, focus), Some(extent));
        assert!(!stream.paused, "disabling the link releases the pause");
        d.set_prop_live(rope, ustr("Enabled"), Variant::Bool(true));
        assert_eq!(stream.mechanism_bounds(&d, &d, &mapped, focus, initial).cells().1[0], 1);
        d.set_prop_live(child, ustr("Anchored"), Variant::Bool(true));
        assert_eq!(stream.mechanism_bounds(&d, &d, &mapped, focus, initial).cells().1[0], 0);
    }

    #[test]
    fn streaming_pause_uses_rigid_assembly_cube_for_non_root_focus() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let frame = |x, y| CFrame::new(Vector3::new(x, y, 32.0), CFrame::identity().orientation);
        let part = |x, y| InstanceBuilder::new("Part")
            .with_property("Size", Vector3::new(2.0, 2.0, 2.0))
            .with_property("CFrame", frame(x, y));
        let root = d.dom.insert(ws, part(60.0, 28.0).with_property("RootPriority", 100i32));
        let focus = d.dom.insert(ws, part(60.0, 36.0));
        d.dom.insert(root, InstanceBuilder::new("Weld")
            .with_property("Part0", root).with_property("Part1", focus)
            .with_property("C0", CFrame::new(Vector3::new(0.0, 8.0, 0.0), CFrame::identity().orientation)));
        let missing = d.dom.insert(ws, part(96.0, 32.0).with_property("Anchored", true));
        let mut p = Physics::new(&mut d);
        p.sync(&mut d);
        assert_eq!(p.ownership_geometry(focus).unwrap().0, root);
        let mut stream = Streaming::new(&d);
        stream.integrity = 3;
        stream.min_rings = 1;
        stream.joined = true;
        stream.target_started = true;
        let mut mapped: rustudio_core::RefMap = stream.part_refs().into_iter()
            .filter(|&r| r != missing).map(|r| (r, Ref::new())).collect();
        let focus_bounds = bounds(&d, focus);
        // Neither part touches the next X cell. The half diagonal of the
        // 2 x 10 x 2 union reaches it from the assembly center.
        for physics in [Some(&p), None] {
            let occupied = stream.occupied_bounds(&d, focus, physics).unwrap();
            assert!((occupied.center - Vec3::new(60.0, 32.0, 32.0)).length() < 0.001);
            assert!((occupied.half - Vec3::splat(27.0_f32.sqrt())).length() < 0.001);
            stream.update_pause(&d, &mapped, focus_bounds, Some(occupied));
            assert!(stream.paused);
        }
        mapped.insert(missing, Ref::new());
        let occupied = stream.occupied_bounds(&d, focus, None);
        stream.update_pause(&d, &mapped, focus_bounds, occupied);
        assert!(!stream.paused);

        // A rigid move reuses local geometry. A member resize rebuilds it.
        d.set_prop_live(root, ustr("CFrame"), Variant::CFrame(frame(32.0, 28.0)));
        d.set_prop_live(focus, ustr("CFrame"), Variant::CFrame(frame(32.0, 36.0)));
        stream.changed(&d, &[RepOp::Moved(root), RepOp::Moved(focus)]);
        assert!(stream.focus_geometry.is_some());
        let occupied = stream.occupied_bounds(&d, focus, None).unwrap();
        assert!((occupied.center.x - 32.0).abs() < 0.001);
        d.set_prop_live(root, ustr("Size"), Variant::Vector3(Vector3::new(16.0, 2.0, 2.0)));
        stream.changed(&d, &[RepOp::Prop(root, "Size".into())]);
        assert!(stream.focus_geometry.is_none());
        assert!(stream.occupied_bounds(&d, focus, None).unwrap().half.x > 8.0);
    }

    #[test]
    fn streaming_pause_uses_part_for_radius_and_shape_for_singleton() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let part = d.dom.insert(ws, InstanceBuilder::new("Part")
            .with_property("Shape", Enum::from_u32(0))
            .with_property("Size", Vector3::new(2.0, 20.0, 10.0))
            .with_property("CFrame", CFrame::new(Vector3::new(32.0, 32.0, 32.0), CFrame::identity().orientation)));
        let mut stream = Streaming::new(&d);
        stream.integrity = 3;
        stream.min_rings = 1;
        let focus = bounds(&d, part).unwrap();
        let sphere = stream.occupied_bounds(&d, part, None).unwrap();
        assert_eq!(sphere.half, Vec3::splat(3.0_f32.sqrt()));
        // The union of an off-center assembly can exceed the minimum
        // cube of the focus part even when it fits around its own center.
        let oversized = Bounds { center: Vec3::new(96.0, 32.0, 32.0), half: Vec3::splat(65.0) };
        assert_eq!(stream.required_area(focus, Some(oversized)), Some(([-1; 3], [1; 3])));
        let edge = Bounds { center: Vec3::splat(1_000_000.0), half: Vec3::splat(32.0) };
        assert_eq!(stream.required_area(edge, Some(edge)), Some(([15624; 3], [15624; 3])));
    }

    #[test]
    fn removing_a_subtree_keeps_surviving_indices() {
        for destroy in [false, true] {
            let mut doc = Document::new_place();
            let workspace = doc.workspace().unwrap();
            let folder = doc.dom.insert(workspace, InstanceBuilder::new("Folder"));
            let part = doc.dom.insert(
                folder,
                InstanceBuilder::new("Part")
                    .with_property("CFrame", Variant::CFrame(CFrame::identity())),
            );
            // Keep the removal below the index compaction threshold.
            for _ in 0..4 {
                doc.dom.insert(workspace, InstanceBuilder::new("Folder"));
            }
            let sibling = doc.dom.insert(workspace, InstanceBuilder::new("Folder"));
            let mut state = Streaming::new(&doc);
            let sibling_index = state.index.lock().unwrap().indices[&sibling];

            if destroy {
                doc.dom.destroy(folder);
                state.changed(&doc, &[RepOp::Destroy(folder), RepOp::Parent(folder)]);
            } else {
                doc.dom.transfer_within(folder, Ref::none());
                state.changed(&doc, &[RepOp::Parent(folder)]);
            }
            state.step(&doc, 1.0, Vec::new(), &Default::default(), None, None);

            {
                let idx = state.index.lock().unwrap();
                assert_eq!(idx.indices[&sibling], sibling_index);
                assert!(!idx.indices.contains_key(&folder));
                assert!(!idx.indices.contains_key(&part));
                assert!(!idx.parts.contains_key(&part));
                assert!(idx.cells.values().all(|bucket| !bucket.contains(&part)));
            }

            if !destroy {
                doc.dom.transfer_within(folder, workspace);
                state.changed(&doc, &[RepOp::Parent(folder)]);
                state.step(&doc, 1.25, Vec::new(), &Default::default(), None, None);
                assert!(state.index.lock().unwrap().parts.contains_key(&part));
            }
        }
    }

    #[test]
    fn guest_pressure_cannot_clear_host_pressure_or_force_repeated_rebuilds() {
        let mut state = Streaming::new(&Document::new_place());
        assert!(state.update_pressure(Some(true)));
        state.set_guest_pressure(false);
        assert!(!state.update_pressure(None));
        assert!(state.low_memory);
        assert!(!state.update_pressure(Some(true)));

        // A short warning still gets one interest update if its recovery
        // was already in flight when the host checked its own memory.
        assert!(state.update_pressure(Some(false)));
        state.set_guest_pressure(true);
        state.set_guest_pressure(false);
        assert!(state.update_pressure(Some(false)));
        assert!(state.low_memory);
        for _ in 0..15 {
            state.set_guest_pressure(true);
            assert!(!state.update_pressure(None));
            state.set_guest_pressure(false);
            assert!(!state.update_pressure(None));
        }
        assert!(state.update_pressure(Some(false)));
        assert!(!state.low_memory);

        state.set_guest_pressure(true);
        assert!(state.update_pressure(None));
        assert!(!state.update_pressure(Some(false)));
        assert!(state.low_memory);
    }

    #[test]
    fn default_stream_out_uses_minimum_radius_under_memory_pressure() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let part_at = |x| {
            InstanceBuilder::new("Part").with_property(
                "CFrame",
                Variant::CFrame(CFrame::new(
                    Vector3::new(x, 0.0, 0.0),
                    CFrame::identity().orientation,
                )),
            )
        };
        let near = doc.dom.insert(ws, part_at(32.0));
        let target = doc.dom.insert(ws, part_at(320.0));
        let ws_props = &mut doc.dom.get_by_ref_mut(ws).unwrap().properties;
        ws_props.insert(ustr("StreamingMinRadius"), Variant::Int32(64));
        ws_props.insert(ustr("StreamingTargetRadius"), Variant::Int32(512));
        ws_props.insert(ustr("StreamOutBehavior"), Variant::Enum(Enum::from_u32(0)));

        let mut state = Streaming::new(&doc);
        state.spawn_focus = Some(Vec3::ZERO);
        state.memory_check_at = f64::INFINITY;
        state.step(&doc, 1.0, Vec::new(), &Default::default(), None, None);
        state.step(&doc, 1.25, Vec::new(), &Default::default(), None, None);
        assert!(state.allowed(near) && state.allowed(target));

        state.set_guest_pressure(true);
        state.set_guest_pressure(false);
        assert!(state.step(&doc, 1.26, Vec::new(), &Default::default(), None, None));
        assert!(state.allowed(near));
        assert!(!state.allowed(target));

        assert!(state.update_pressure(Some(false)));
        state.focus_dirty = true;
        state.step(&doc, 2.0, Vec::new(), &Default::default(), None, None);
        assert!(state.allowed(target));
    }

    #[test]
    fn streamed_terrain_by_chunk_is_a_full_rebuild() {
        use rustudio_core::terrain::{self, dirty_solid_chunks, dirty_water_chunks};
        use rustudio_core::terrain_store::{resolve, Update};
        let rock = terrain::material_index("Rock").unwrap();
        let water = terrain::material_index("Water").unwrap();
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let t = match doc.find_child(ws, "Terrain") {
            Some(t) => t,
            None => doc.dom.insert(ws, InstanceBuilder::new("Terrain").with_name("Terrain")),
        };
        let set_grid = |doc: &mut Document, v: &Voxels| {
            let blob = rbx_dom_weak::types::BinaryString::from(v.encode());
            doc.dom.get_by_ref_mut(t).unwrap().properties.insert(ustr("SmoothGrid"), Variant::BinaryString(blob));
        };
        // a road of rock 32 chunks long, with pools of water along it
        let mut server = Voxels::empty();
        server.fill_box([-512, 0, -16], [512, 2, 16], rock);
        for x in (-500..500).step_by(96) {
            server.fill_box([x, 2, -4], [x + 8, 3, 4], water);
        }
        set_grid(&mut doc, &server);
        let ws_props = &mut doc.dom.get_by_ref_mut(ws).unwrap().properties;
        ws_props.insert(ustr("StreamingMinRadius"), Variant::Int32(64));
        ws_props.insert(ustr("StreamingTargetRadius"), Variant::Int32(256));
        // Opportunistic: chunks left behind stream out after the grace
        ws_props.insert(ustr("StreamOutBehavior"), Variant::Enum(Enum::from_u32(2)));

        let mut state = Streaming::new(&doc);
        state.memory_check_at = f64::INFINITY;
        // a reader following the client's grid by chunk, as physics does
        let mut reader: Option<(Voxels, u64)> = None;
        let mut prev_full = Voxels::empty();
        let mut writes = 0;
        for i in 0..40 {
            let time = 1.0 + i as f64;
            state.spawn_focus = Some(Vec3::new(1800.0 - 100.0 * i as f32, 8.0, 0.0));
            if i == 20 {
                // the server's grid changes under loaded chunks and far away
                let at = (1800.0 - 100.0 * i as f32) as i32 / 4;
                server.fill_box([at - 6, 0, -6], [at + 6, 2, 6], 0);
                server.fill_box([at - 2, 1, -2], [at + 2, 2, 2], water);
                server.fill_box([400, 0, 400], [404, 2, 404], rock);
                set_grid(&mut doc, &server);
                state.changed(&doc, &[RepOp::Prop(t, "SmoothGrid".into())]);
            }
            state.step(&doc, time, Vec::new(), &Default::default(), None, None);
            let full = Voxels::decode(&server.encode_where(|k| state.terrain_loaded.contains(&k))).unwrap();
            let client = state.client_terrain().unwrap();
            assert_eq!(client.encode(), full.encode(), "step {i}: the client's grid is the loaded chunks");
            assert_eq!(client.count(), full.count());
            if let Some(stand_in) = state.terrain_stand_in.take() {
                writes += 1;
                let shared = resolve(&stand_in).unwrap().unwrap();
                match &mut reader {
                    None => reader = Some(shared.snapshot()),
                    Some((copy, synced)) => match shared.update(copy, synced) {
                        Update::Chunks(changes) => {
                            assert_eq!(changes.solid, dirty_solid_chunks(&prev_full, &full), "step {i}");
                            assert_eq!(changes.water, dirty_water_chunks(&prev_full, &full), "step {i}");
                        }
                        other => panic!("step {i}: {other:?}"),
                    },
                }
                assert_eq!(reader.as_ref().unwrap().0.encode(), full.encode());
                prev_full = full;
            }
        }
        assert!(writes > 10, "the road streamed in and out chunk by chunk ({writes} writes)");
        assert!(prev_full.chunk_count() < server.chunk_count(), "chunks left behind streamed out");
    }

    #[test]
    fn streaming_radii_clamp_before_selection_and_minimum_pause() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let part = |x| InstanceBuilder::new("Part").with_property("CFrame", CFrame::new(
            Vector3::new(x, 32.0, 32.0), CFrame::identity().orientation,
        ));
        let first = doc.dom.insert(ws, part(96.0));
        let second = doc.dom.insert(ws, part(160.0));
        let props = &mut doc.dom.get_by_ref_mut(ws).unwrap().properties;
        props.insert(ustr("StreamingIntegrityMode"), Variant::Enum(Enum::from_u32(2)));
        props.insert(ustr("StreamingMinRadius"), Variant::Int32(32));
        props.insert(ustr("StreamingTargetRadius"), Variant::Int32(32));
        let mut state = Streaming::new(&doc);
        state.spawn_focus = Some(Vec3::splat(32.0));
        state.memory_check_at = f64::INFINITY;
        state.joined = true;
        let mut mapped: rustudio_core::RefMap = state.part_refs().into_iter()
            .filter(|&r| r != first && r != second).map(|r| (r, Ref::new())).collect();
        state.step(&doc, 1.0, Vec::new(), &mapped, None, None);
        state.step(&doc, 1.25, Vec::new(), &mapped, None, None);
        assert!(state.allowed(first) && !state.allowed(second));
        let focus = Some(Bounds { center: Vec3::splat(32.0), half: Vec3::ONE });
        state.update_pause(&doc, &mapped, focus, None);
        assert!(state.paused);
        mapped.insert(first, Ref::new());
        state.update_pause(&doc, &mapped, focus, None);
        assert!(!state.paused);

        // Increasing the minimum beyond an already smaller target must
        // expand both the eligible set and the required coverage.
        doc.dom.get_by_ref_mut(ws).unwrap().properties.insert(ustr("StreamingMinRadius"), Variant::Int32(128));
        state.changed(&doc, &[RepOp::Prop(ws, "StreamingMinRadius".into())]);
        state.step(&doc, 1.5, Vec::new(), &mapped, None, None);
        assert!(state.allowed(second));
        state.update_pause(&doc, &mapped, focus, None);
        assert!(state.paused);
    }

    #[test]
    fn streaming_radius_pause_accepts_exactly_the_minimum_on_either_face() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        // Three delivered regions span [-64, 128]. The next parts in both
        // directions are still in flight. Keep the focus stationary at each
        // boundary before moving a fraction of a stud into the next region.
        let mut missing = Vec::new();
        for x in [-96.0, 160.0] {
            missing.push(doc.dom.insert(ws, InstanceBuilder::new("Part").with_property("CFrame", CFrame::new(
                Vector3::new(x, 32.0, 32.0), CFrame::identity().orientation,
            ))));
        }
        let mut state = Streaming::new(&doc);
        state.joined = true;
        state.target_started = true;
        state.min_rings = 1;
        let mapped = state.part_refs().into_iter().filter(|r| !missing.contains(r)).map(|r| (r, Ref::new())).collect();
        for mode in [2, 3] {
            state.integrity = mode;
            for (x, paused) in [(0.0, false), (-0.125, true), (64.0, false), (64.125, true), (64.0, false)] {
                let focus = Bounds { center: Vec3::new(x, 32.0, 32.0), half: Vec3::ONE };
                // A tall assembly makes mode 3 fall back to the radius test.
                let tall = Bounds { half: Vec3::new(1.0, 145.0, 1.0), ..focus };
                state.update_pause(&doc, &mapped, Some(focus), Some(tall));
                assert_eq!(state.paused, paused, "mode {mode}, X = {x}");
            }
        }
        // A normal-sized mode 3 assembly can occupy the next region
        // exactly at the minimum radius. Check its whole extent as before.
        let focus = Bounds { center: Vec3::new(64.0, 32.0, 32.0), half: Vec3::ONE };
        let occupied = Bounds { center: Vec3::new(97.0, 32.0, 32.0), half: Vec3::splat(34.0) };
        state.update_pause(&doc, &mapped, Some(focus), Some(occupied));
        assert!(state.paused);
    }

    #[test]
    fn streaming_radius_bounds_preserve_in_range_values() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        for name in ["StreamingMinRadius", "StreamingTargetRadius"] {
            for (value, expected) in [(i32::MIN, 64), (64, 64), (96, 96), (i32::MAX, 2_097_088)] {
                doc.dom.get_by_ref_mut(ws).unwrap().properties.insert(ustr(name), Variant::Int32(value));
                assert_eq!(radius(&doc, ws, name, 0.0), expected as f32);
            }
        }
    }

    #[test]
    fn shared_index_serves_independent_peers_and_persistent_per_player() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let ws_props = &mut doc.dom.get_by_ref_mut(ws).unwrap().properties;
        ws_props.insert(ustr("StreamingMinRadius"), Variant::Int32(64));
        ws_props.insert(ustr("StreamingTargetRadius"), Variant::Int32(128));
        let part_at = |x| {
            InstanceBuilder::new("Part").with_property(
                "CFrame",
                Variant::CFrame(CFrame::new(
                    Vector3::new(x, 0.0, 0.0),
                    CFrame::identity().orientation,
                )),
            )
        };
        let near_a = doc.dom.insert(ws, part_at(0.0));
        let near_b = doc.dom.insert(ws, part_at(1024.0));
        let model = doc.dom.insert(
            ws,
            InstanceBuilder::new("Model")
                .with_name("SecretModel")
                .with_property("ModelStreamingMode", Variant::Enum(Enum::from_u32(3))),
        );
        let secret_part = doc.dom.insert(model, part_at(4096.0));

        let shared = StreamingIndex::shared(&doc);
        let mut peer_a = Streaming::with_index(Arc::clone(&shared), &doc);
        let mut peer_b = Streaming::with_index(Arc::clone(&shared), &doc);
        peer_a.player = Ref::new();
        peer_b.player = Ref::new();
        peer_a.spawn_focus = Some(Vec3::ZERO);
        peer_b.spawn_focus = Some(Vec3::new(1024.0, 0.0, 0.0));
        peer_a.memory_check_at = f64::INFINITY;
        peer_b.memory_check_at = f64::INFINITY;

        // Initial steps select distinct regions from the same shared index.
        peer_a.step(&doc, 1.0, Vec::new(), &Default::default(), None, None);
        peer_b.step(&doc, 1.0, Vec::new(), &Default::default(), None, None);
        assert!(peer_a.allowed(near_a) && !peer_a.allowed(near_b) && !peer_a.allowed(secret_part));
        assert!(!peer_b.allowed(near_a) && peer_b.allowed(near_b) && !peer_b.allowed(secret_part));

        // PersistentPerPlayer for peer_a dirties only peer_a and leaves peer_b unaffected.
        let ops = vec![RepOp::Persistence(model, peer_a.player, true)];
        peer_a.changed_batched(&doc, Some(1), &ops);
        peer_b.changed_batched(&doc, Some(1), &ops);
        assert!(peer_a.step(&doc, 1.05, Vec::new(), &Default::default(), None, None));
        assert!(!peer_b.step(&doc, 1.05, Vec::new(), &Default::default(), None, None));
        assert!(peer_a.allowed(secret_part));
        assert!(!peer_b.allowed(secret_part));

        // Single-pass server insertion with batch_id updates both peers without double-applying.
        let added_near_b = doc.dom.insert(ws, part_at(1024.0));
        let ops = vec![RepOp::Parent(added_near_b)];
        shared.lock().unwrap().apply_ops(&doc, Some(2), &ops);
        peer_a.changed_batched(&doc, Some(2), &ops);
        peer_b.changed_batched(&doc, Some(2), &ops);
        peer_a.step(&doc, 1.3, Vec::new(), &Default::default(), None, None);
        peer_b.step(&doc, 1.3, Vec::new(), &Default::default(), None, None);
        assert!(!peer_a.allowed(added_near_b));
        assert!(peer_b.allowed(added_near_b));
    }

    #[test]
    fn shared_index_delta_ring_overflow_resyncs_lagging_peer_cleanly() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let ws_props = &mut doc.dom.get_by_ref_mut(ws).unwrap().properties;
        ws_props.insert(ustr("StreamingMinRadius"), Variant::Int32(64));
        ws_props.insert(ustr("StreamingTargetRadius"), Variant::Int32(128));
        let part_at = |x| {
            InstanceBuilder::new("Part").with_property(
                "CFrame",
                Variant::CFrame(CFrame::new(
                    Vector3::new(x, 0.0, 0.0),
                    CFrame::identity().orientation,
                )),
            )
        };
        let initial = doc.dom.insert(ws, part_at(0.0));
        let shared = StreamingIndex::shared(&doc);
        let mut peer = Streaming::with_index(Arc::clone(&shared), &doc);
        peer.player = Ref::new();
        peer.spawn_focus = Some(Vec3::ZERO);
        peer.memory_check_at = f64::INFINITY;
        peer.step(&doc, 1.0, Vec::new(), &Default::default(), None, None);
        assert!(peer.allowed(initial));

        // Push > MAX_DELTA_LOG incremental mutations while `peer` does not step.
        let mut last_near = Ref::none();
        let mut last_far = Ref::none();
        for i in 0..(MAX_DELTA_LOG + 64) {
            let x = if i % 2 == 0 { 0.0 } else { 2048.0 };
            let r = doc.dom.insert(ws, part_at(x));
            if i % 2 == 0 {
                last_near = r;
            } else {
                last_far = r;
            }
            shared.lock().unwrap().apply_ops(&doc, None, &[RepOp::Parent(r)]);
        }
        assert!(shared.lock().unwrap().base_delta_seq > peer.seen_delta_seq);

        // Next step detects ring overflow, falls back to epoch resync, and computes exact visibility.
        assert!(peer.step(&doc, 1.5, Vec::new(), &Default::default(), None, None));
        assert!(peer.allowed(initial));
        assert!(peer.allowed(last_near));
        assert!(!peer.allowed(last_far));
    }

    #[test]
    fn rapid_high_speed_cell_crossings_throttle_full_select_while_delivering_min_radius() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let ws_props = &mut doc.dom.get_by_ref_mut(ws).unwrap().properties;
        ws_props.insert(ustr("StreamingMinRadius"), Variant::Int32(64));
        ws_props.insert(ustr("StreamingTargetRadius"), Variant::Int32(1024));
        let part_at = |x| {
            InstanceBuilder::new("Part").with_property(
                "CFrame",
                Variant::CFrame(CFrame::new(
                    Vector3::new(x, 0.0, 0.0),
                    CFrame::identity().orientation,
                )),
            )
        };
        let mut parts = Vec::new();
        for step in 0..10 {
            let x = step as f32 * 128.0;
            parts.push(doc.dom.insert(ws, part_at(x)));
        }
        let shared = StreamingIndex::shared(&doc);
        let mut peer = Streaming::with_index(Arc::clone(&shared), &doc);
        peer.player = Ref::new();
        peer.memory_check_at = f64::INFINITY;
        let mapped: rustudio_core::RefMap = [(ws, ws)].into_iter().collect();

        // Initial join + target phase at t=1.0 and t=1.2.
        peer.spawn_focus = Some(Vec3::ZERO);
        peer.step(&doc, 1.0, Vec::new(), &mapped, None, None);
        peer.step(&doc, 1.2, Vec::new(), &mapped, None, None);
        let base_full = peer.full_select_count;

        // Cross >1 cell every 8 ms for 5 frames (total 40 ms < INTERVAL = 100 ms):
        // full select() should run at most once on the first jump, while each new
        // cell's min-radius part still becomes allowed and queued as urgent.
        let mut queued = FxHashSet::default();
        for i in 1..=5 {
            let x = (i as f32) * 256.0;
            peer.spawn_focus = Some(Vec3::new(x, 0.0, 0.0));
            peer.step(&doc, 1.35 + (i as f64) * 0.008, Vec::new(), &mapped, None, None);
            let (urgent, normal) = peer.take_arrivals_unseen(&doc, &mapped, &queued);
            queued.extend(urgent.iter().copied());
            queued.extend(normal.iter().copied());
            let idx = (i * 2).min(parts.len() - 1);
            assert!(
                peer.allowed(parts[idx]),
                "min-radius part at step {i} (x={x}) must be visible immediately"
            );
        }
        assert!(
            peer.full_select_count <= base_full + 1,
            "rapid 8ms crossings should throttle full select() to <=1 per INTERVAL, got {} -> {}",
            base_full,
            peer.full_select_count
        );
    }

    #[test]
    fn incremental_select_entering_only_matches_full_select_across_modes() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let ws_props = &mut doc.dom.get_by_ref_mut(ws).unwrap().properties;
        ws_props.insert(ustr("StreamingMinRadius"), Variant::Int32(64));
        ws_props.insert(ustr("StreamingTargetRadius"), Variant::Int32(256));
        ws_props.insert(ustr("ModelStreamingBehavior"), Variant::Enum(Enum::from_u32(2)));
        let part_at = |x: f32| {
            InstanceBuilder::new("Part").with_property(
                "CFrame",
                Variant::CFrame(CFrame::new(
                    Vector3::new(x, 0.0, 0.0),
                    CFrame::identity().orientation,
                )),
            )
        };
        // Default loose part, Atomic model with distant sibling part, and Improved non-atomic model.
        let near_part = doc.dom.insert(ws, part_at(0.0));
        let atomic_model = doc.dom.insert(
            ws,
            InstanceBuilder::new("Model").with_property("ModelStreamingMode", Variant::Enum(Enum::from_u32(1))),
        );
        let atomic_near = doc.dom.insert(atomic_model, part_at(512.0));
        let atomic_far = doc.dom.insert(atomic_model, part_at(2048.0));
        let atomic_folder = doc.dom.insert(atomic_model, InstanceBuilder::new("Folder"));
        let atomic_val = doc.dom.insert(atomic_folder, InstanceBuilder::new("StringValue"));

        let improved_model = doc.dom.insert(
            ws,
            InstanceBuilder::new("Model").with_property("ModelStreamingMode", Variant::Enum(Enum::from_u32(0))),
        );
        let improved_part = doc.dom.insert(improved_model, part_at(512.0));
        let improved_script_val = doc.dom.insert(improved_model, InstanceBuilder::new("IntValue"));

        let shared = StreamingIndex::shared(&doc);
        let mut peer = Streaming::with_index(Arc::clone(&shared), &doc);
        peer.player = Ref::new();
        peer.memory_check_at = f64::INFINITY;
        let mapped: rustudio_core::RefMap = [(ws, ws)].into_iter().collect();

        // Initial join + target phase at origin (only near_part visible).
        peer.spawn_focus = Some(Vec3::ZERO);
        peer.step(&doc, 1.0, Vec::new(), &mapped, None, None);
        peer.step(&doc, 1.2, Vec::new(), &mapped, None, None);
        assert!(peer.allowed(near_part));
        assert!(!peer.allowed(atomic_model));
        assert!(!peer.allowed(atomic_far));
        assert!(!peer.allowed(improved_model));
        let base_full = peer.full_select_count;

        // Move to x=512 after INTERVAL: default StreamOutBehavior retains old parts so
        // `select_entering_only` runs incrementally without incrementing `full_select_count`.
        peer.spawn_focus = Some(Vec3::new(512.0, 0.0, 0.0));
        peer.step(&doc, 1.5, Vec::new(), &mapped, None, None);
        assert_eq!(
            peer.full_select_count, base_full,
            "entering-only movement sweep should take incremental path"
        );

        // Snapshot incremental state and compare against a fresh full `select()`.
        let inc_visible = peer.visible.clone();
        let inc_whole = peer.whole.clone();
        assert!(peer.allowed(atomic_model));
        assert!(peer.allowed(atomic_near));
        assert!(peer.allowed(atomic_far), "atomic model must include distant sibling part");
        assert!(peer.allowed(atomic_val), "atomic model must include nested non-part children");
        assert!(peer.allowed(improved_model));
        assert!(peer.allowed(improved_part));
        assert!(peer.allowed(improved_script_val), "improved model must include non-part children");

        {
            let idx = shared.lock().unwrap();
            peer.select(&idx, Vec::new());
        }
        assert_eq!(inc_visible, peer.visible, "incremental visible bitmap must match full select()");
        assert_eq!(inc_whole, peer.whole, "incremental whole bitmap must match full select()");
    }

    #[test]
    fn fast_min_radius_and_select_include_part_visual_children_with_parent_priority() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let ws_props = &mut doc.dom.get_by_ref_mut(ws).unwrap().properties;
        ws_props.insert(ustr("StreamingEnabled"), Variant::Bool(true));
        ws_props.insert(ustr("StreamingMinRadius"), Variant::Int32(64));
        ws_props.insert(ustr("StreamingTargetRadius"), Variant::Int32(256));

        let part_at = |x: f32| {
            InstanceBuilder::new("Part").with_property(
                "CFrame",
                Variant::CFrame(CFrame::new(
                    Vector3::new(x, 0.0, 0.0),
                    CFrame::identity().orientation,
                )),
            )
        };
        let near_part = doc.dom.insert(ws, part_at(0.0));
        let near_mesh = doc.dom.insert(near_part, InstanceBuilder::new("SpecialMesh"));

        // Distant cell entered faster than INTERVAL via `select_min_radius_fast`.
        let jump_part = doc.dom.insert(ws, part_at(512.0));
        let jump_mesh = doc.dom.insert(jump_part, InstanceBuilder::new("SpecialMesh"));
        let jump_sa = doc.dom.insert(jump_part, InstanceBuilder::new("SurfaceAppearance"));

        let shared = StreamingIndex::shared(&doc);
        let mut peer = Streaming::with_index(Arc::clone(&shared), &doc);
        peer.player = Ref::new();
        peer.memory_check_at = f64::INFINITY;
        let mapped: rustudio_core::RefMap = [(ws, ws)].into_iter().collect();

        // Initial join at origin: full `select()` must give `near_mesh` the parent
        // Part's finite priority so if `near_part` is already mapped it arrives urgently.
        peer.spawn_focus = Some(Vec3::ZERO);
        peer.step(&doc, 1.0, Vec::new(), &mapped, None, None);
        assert!(peer.allowed(near_part));
        assert!(peer.allowed(near_mesh));
        let mapped_with_near: rustudio_core::RefMap =
            [(ws, ws), (near_part, near_part)].into_iter().collect();
        let (urgent, normal) = peer.take_arrivals_unseen(&doc, &mapped_with_near, &FxHashSet::default());
        assert!(
            urgent.contains(&near_mesh) && !normal.contains(&near_mesh),
            "SpecialMesh child of nearby Part must be urgent, not sorted at infinity"
        );

        // Cross into x=512 before `INTERVAL` expires so `select_min_radius_fast` runs.
        peer.spawn_focus = Some(Vec3::new(512.0, 0.0, 0.0));
        assert!(peer.step(&doc, 1.02, Vec::new(), &mapped, None, None));
        assert!(peer.allowed(jump_part));
        assert!(
            peer.allowed(jump_mesh) && peer.allowed(jump_sa),
            "select_min_radius_fast must mark SpecialMesh and SurfaceAppearance children visible"
        );

        // Even if `jump_part` were already mapped, its visual children must be urgent.
        let mapped_with_jump: rustudio_core::RefMap =
            [(ws, ws), (jump_part, jump_part)].into_iter().collect();
        let (urgent2, normal2) = peer.take_arrivals_unseen(&doc, &mapped_with_jump, &FxHashSet::default());
        assert!(
            urgent2.contains(&jump_mesh) && urgent2.contains(&jump_sa),
            "SpecialMesh/SurfaceAppearance children from fast min-radius pass must be urgent"
        );
        assert!(!normal2.contains(&jump_mesh) && !normal2.contains(&jump_sa));
    }
}
