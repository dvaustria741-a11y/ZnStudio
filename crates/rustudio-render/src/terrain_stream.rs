//! Camera-nearest, memory-bounded chunk streaming for solid terrain and water.
//!
//! Large places can hold tens of thousands of 32^3 terrain chunks (e.g.
//! 24,600 x 26,600 studs / 53,550 chunks). Meshing and uploading every chunk
//! exhausts GPU and system memory. `ChunkStreamer` tracks all surface-candidate
//! chunk keys, ranks the nearest chunks to the camera, streams them in bounded
//! per-frame batches, and evicts distant chunks with hysteresis so GPU memory
//! stays strictly bounded while moving across huge worlds.

use glam::Vec3;
use rustc_hash::{FxHashMap, FxHashSet};

/// World-space edge length of one 32^3 terrain chunk in studs.
pub const CHUNK_STUDS: f32 = rustudio_core::terrain::VOXEL * 32.0;

/// Extra distance (studs) beyond the active window before a resident chunk is
/// evicted, preventing thrashing when moving back and forth near a seam.
const HYSTERESIS_STUDS: f32 = CHUNK_STUDS;

/// Camera travel threshold (studs) before re-ranking the candidate set.
const RERANK_MOVE_STUDS: f32 = CHUNK_STUDS * 0.5;

/// Squared distance from `cam` to the world-space AABB of chunk `k`.
#[inline]
pub fn chunk_dist_sq(cam: Vec3, k: [i32; 3]) -> f32 {
    let lo = Vec3::new(k[0] as f32, k[1] as f32, k[2] as f32) * CHUNK_STUDS;
    let hi = lo + Vec3::splat(CHUNK_STUDS);
    (cam - cam.clamp(lo, hi)).length_squared()
}

/// Memory and per-frame batch budget for one streamed terrain layer.
#[derive(Clone, Copy, Debug)]
pub struct StreamBudget {
    /// Maximum resident non-empty chunks on the GPU.
    pub max_chunks: usize,
    /// Maximum resident GPU vertex buffer bytes.
    pub max_bytes: usize,
    /// Chunks meshed on the first frame after a reset (interactive mode).
    pub first_frame_batch: usize,
    /// Chunks meshed per subsequent frame while streaming (interactive mode).
    pub per_frame_batch: usize,
    /// When total candidates <= this threshold, upload them all on frame 1 so
    /// small/normal places appear immediately without progressive pop-in.
    pub eager_small_limit: usize,
}

impl StreamBudget {
    /// Default budget for solid terrain chunks (`TerrainVertex` buffers).
    pub fn solid() -> Self {
        if cfg!(target_arch = "wasm32") {
            Self {
                max_chunks: 256,
                max_bytes: 48 * 1024 * 1024,
                first_frame_batch: 16,
                per_frame_batch: 4,
                eager_small_limit: 32,
            }
        } else if cfg!(any(target_os = "ios", target_os = "android")) {
            Self {
                max_chunks: 384,
                max_bytes: 80 * 1024 * 1024,
                first_frame_batch: 32,
                per_frame_batch: 16,
                eager_small_limit: 48,
            }
        } else {
            Self {
                max_chunks: 1024,
                max_bytes: 256 * 1024 * 1024,
                first_frame_batch: 64,
                per_frame_batch: 32,
                eager_small_limit: 128,
            }
        }
    }

    /// Default budget for chunked water surfaces (`Vertex` buffers).
    pub fn water() -> Self {
        if cfg!(target_arch = "wasm32") {
            Self {
                max_chunks: 128,
                max_bytes: 32 * 1024 * 1024,
                first_frame_batch: 8,
                per_frame_batch: 4,
                eager_small_limit: 16,
            }
        } else if cfg!(any(target_os = "ios", target_os = "android")) {
            Self {
                max_chunks: 192,
                max_bytes: 40 * 1024 * 1024,
                first_frame_batch: 16,
                per_frame_batch: 8,
                eager_small_limit: 24,
            }
        } else {
            Self {
                max_chunks: 512,
                max_bytes: 192 * 1024 * 1024,
                first_frame_batch: 32,
                per_frame_batch: 16,
                eager_small_limit: 64,
            }
        }
    }
}

/// Work planned for one frame of streaming.
#[derive(Default, Debug)]
pub struct StreamPlan {
    /// Resident chunks to drop from the GPU before uploading new ones.
    pub evict: Vec<[i32; 3]>,
    /// Candidate chunks to mesh and upload this frame (dirty-first, then nearest).
    pub build: Vec<[i32; 3]>,
    /// True when more desired chunks remain for subsequent frames.
    pub has_more: bool,
}

/// Camera-nearest residency & budget planner for one terrain layer (solid or water).
pub struct ChunkStreamer {
    budget: StreamBudget,
    candidates: Vec<[i32; 3]>,
    candidate_set: FxHashSet<[i32; 3]>,
    resident: FxHashMap<[i32; 3], usize>,
    resident_bytes: usize,
    /// Candidates already meshed since last dirtying that produced 0 vertices.
    empty: FxHashSet<[i32; 3]>,
    /// Candidates modified by an edit that must be re-meshed even if resident/empty.
    dirty: FxHashSet<[i32; 3]>,
    /// Resident chunks whose voxels changed with no one waiting on them
    /// (terrain streamed in or out, or arriving by chunk): meshed again at the
    /// streaming rate, nearest first, not all in the next frame as `dirty`.
    stale: FxHashSet<[i32; 3]>,
    ranked_cam: Option<Vec3>,
    /// Queued desired chunks ordered farthest-first so `.pop()` yields highest priority.
    desired_queue: Vec<[i32; 3]>,
    cutoff_dist_sq: f32,
    needs_rank: bool,
    /// True when resident chunks were dirtied since the last queue update and
    /// can be pushed to `desired_queue` without re-scoring all candidates.
    dirty_needs_rank: bool,
    /// True when every resident chunk is in `candidate_set` and within
    /// `max_resident_dist` of `last_evict_cam`.
    evict_clean: bool,
    last_evict_cam: Option<Vec3>,
    max_resident_dist: f32,
    /// Reusable scratch buffer for step-1 eviction scans (zero-alloc when nothing drops).
    evict_scratch: Vec<[i32; 3]>,
}

impl ChunkStreamer {
    pub fn new(budget: StreamBudget) -> Self {
        Self {
            budget,
            candidates: Vec::new(),
            candidate_set: Default::default(),
            resident: Default::default(),
            resident_bytes: 0,
            empty: Default::default(),
            dirty: Default::default(),
            stale: Default::default(),
            ranked_cam: None,
            desired_queue: Vec::new(),
            cutoff_dist_sq: f32::INFINITY,
            needs_rank: false,
            dirty_needs_rank: false,
            evict_clean: true,
            last_evict_cam: None,
            max_resident_dist: 0.0,
            evict_scratch: Vec::new(),
        }
    }

    pub fn budget(&self) -> StreamBudget {
        self.budget
    }

    pub fn set_budget(&mut self, budget: StreamBudget) {
        self.budget = budget;
        self.needs_rank = true;
        self.evict_clean = false;
    }

    pub fn clear(&mut self) {
        self.candidates.clear();
        self.candidate_set.clear();
        self.resident.clear();
        self.resident_bytes = 0;
        self.empty.clear();
        self.dirty.clear();
        self.stale.clear();
        self.ranked_cam = None;
        self.desired_queue.clear();
        self.cutoff_dist_sq = f32::INFINITY;
        self.needs_rank = false;
        self.dirty_needs_rank = false;
        self.evict_clean = true;
        self.last_evict_cam = None;
        self.max_resident_dist = 0.0;
        self.evict_scratch.clear();
    }

    /// Replaces the entire candidate set (new place or full terrain rebuild).
    /// Returns all previously resident keys so the caller can drop their GPU buffers.
    pub fn reset_all(&mut self, candidates: Vec<[i32; 3]>) -> Vec<[i32; 3]> {
        let old_resident: Vec<[i32; 3]> = self.resident.keys().copied().collect();
        self.clear();
        self.candidate_set.reserve(candidates.len());
        self.candidates.reserve(candidates.len());
        for k in candidates {
            if self.candidate_set.insert(k) {
                self.candidates.push(k);
            }
        }
        self.needs_rank = !self.candidates.is_empty();
        old_resident
    }

    /// Applies an incremental edit: marks `keys` dirty if `has_surface(k)` is
    /// true, or removes them from candidates & residency if false. Returns any
    /// resident keys removed so the caller can drop their GPU buffers immediately.
    pub fn apply_dirty(
        &mut self,
        keys: &[[i32; 3]],
        has_surface: impl Fn([i32; 3]) -> bool,
    ) -> Vec<[i32; 3]> {
        self.apply(keys, has_surface, true)
    }

    /// Applies chunks that changed with no one waiting on them (terrain
    /// streamed in or out, or arriving by chunk) as `apply_dirty` does, except
    /// that the ones still drawn are marked stale: meshed again at the
    /// streaming rate, nearest first, instead of all in the next frame (a row
    /// of chunks streaming in at the edge of the streaming radius remeshed
    /// some sixty chunks in one frame).
    pub fn apply_stale(
        &mut self,
        keys: &[[i32; 3]],
        has_surface: impl Fn([i32; 3]) -> bool,
    ) -> Vec<[i32; 3]> {
        self.apply(keys, has_surface, false)
    }

    fn apply(&mut self, keys: &[[i32; 3]], has_surface: impl Fn([i32; 3]) -> bool, urgent: bool) -> Vec<[i32; 3]> {
        let mut removed = Vec::new();
        let mut topology_changed = false;
        let mut dirtied_any = false;
        let mut dirtied_non_resident = false;
        let mut staled_any = false;
        for &k in keys {
            if self.empty.remove(&k) {
                topology_changed = true;
            }
            if has_surface(k) {
                if self.candidate_set.insert(k) {
                    self.candidates.push(k);
                    topology_changed = true;
                }
                if urgent {
                    self.dirty.insert(k);
                    dirtied_any = true;
                    if !self.resident.contains_key(&k) {
                        dirtied_non_resident = true;
                    }
                } else if self.resident.contains_key(&k) {
                    // (one not drawn is meshed as any new candidate is)
                    self.stale.insert(k);
                    staled_any = true;
                }
            } else {
                if self.candidate_set.remove(&k) {
                    topology_changed = true;
                    self.evict_clean = false;
                }
                self.dirty.remove(&k);
                self.stale.remove(&k);
                if let Some(bytes) = self.resident.remove(&k) {
                    self.resident_bytes = self.resident_bytes.saturating_sub(bytes);
                    removed.push(k);
                }
            }
        }
        if topology_changed
            || dirtied_non_resident
            || staled_any
            || (dirtied_any && self.ranked_cam.is_none())
        {
            self.needs_rank = true;
        } else if dirtied_any {
            self.dirty_needs_rank = true;
        }
        removed
    }

    pub fn candidate_count(&self) -> usize {
        self.candidate_set.len()
    }

    pub fn resident_count(&self) -> usize {
        self.resident.len()
    }

    pub fn resident_bytes(&self) -> usize {
        self.resident_bytes
    }

    pub fn is_resident(&self, key: &[i32; 3]) -> bool {
        self.resident.contains_key(key)
    }

    pub fn is_empty(&self, key: &[i32; 3]) -> bool {
        self.empty.contains(key)
    }

    pub fn has_pending(&self) -> bool {
        self.needs_rank
            || self.dirty_needs_rank
            || !self.dirty.is_empty()
            || !self.desired_queue.is_empty()
    }

    #[inline]
    fn evict_r_sq(&self) -> f32 {
        if self.cutoff_dist_sq.is_finite() {
            let r = self.cutoff_dist_sq.sqrt() + HYSTERESIS_STUDS;
            r * r
        } else {
            f32::INFINITY
        }
    }

    /// Returns true when it is mathematically impossible (by the triangle
    /// inequality on AABB distance) for any resident chunk to exceed `evict_r_sq`
    /// at `cam`, assuming `self.evict_clean` is true.
    #[inline]
    fn evict_bounds_still_valid(&self, cam: Vec3) -> bool {
        if self.resident.is_empty() || !self.cutoff_dist_sq.is_finite() {
            return true;
        }
        let Some(evict_cam) = self.last_evict_cam else {
            return false;
        };
        if evict_cam == cam {
            return true;
        }
        let evict_r = self.cutoff_dist_sq.sqrt() + HYSTERESIS_STUDS;
        let d_move = evict_cam.distance(cam);
        self.max_resident_dist + d_move + 1e-3 < evict_r
    }

    fn rerank(&mut self, cam: Vec3) {
        if self.candidates.len() > self.candidate_set.len() {
            let set = &self.candidate_set;
            self.candidates.retain(|k| set.contains(k));
        }
        if self.candidates.is_empty() || self.budget.max_chunks == 0 || self.budget.max_bytes == 0 {
            self.desired_queue.clear();
            self.cutoff_dist_sq = 0.0;
            self.ranked_cam = Some(cam);
            self.needs_rank = false;
            self.dirty_needs_rank = false;
            self.evict_clean = false;
            return;
        }

        // Skip candidates already known to be empty (unless dirtied) so 0-byte
        // solid interior chunks never consume chunk-budget slots.
        let mut scored: Vec<(f32, [i32; 3])> = self
            .candidates
            .iter()
            .copied()
            .filter(|k| !self.empty.contains(k) || self.dirty.contains(k) || self.stale.contains(k))
            .map(|k| (chunk_dist_sq(cam, k), k))
            .collect();

        let keep = self.budget.max_chunks;
        if scored.len() <= keep {
            self.cutoff_dist_sq = f32::INFINITY;
            scored.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        } else {
            scored.select_nth_unstable_by(keep - 1, |a, b| {
                a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1))
            });
            scored.truncate(keep);
            scored.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            self.cutoff_dist_sq = scored.last().map_or(0.0, |x| x.0);
        }

        // Prioritize dirty resident chunks first (instant edit feedback), then
        // nearest non-resident or dirty chunks. Stored reversed for O(1) `.pop()`.
        self.desired_queue.clear();
        let mut dirty_first = Vec::new();
        let mut normal = Vec::new();
        for &(_, k) in &scored {
            let is_dirty = self.dirty.contains(&k);
            let is_res = self.resident.contains_key(&k);
            if is_dirty && is_res {
                dirty_first.push(k);
            } else if is_dirty || !is_res || self.stale.contains(&k) {
                normal.push(k);
            }
        }
        self.desired_queue.reserve(dirty_first.len() + normal.len());
        self.desired_queue.extend(normal.into_iter().rev());
        self.desired_queue.extend(dirty_first.into_iter().rev());
        self.ranked_cam = Some(cam);
        self.needs_rank = false;
        self.dirty_needs_rank = false;
        self.evict_clean = false;
    }

    fn farthest_resident(&self, cam: Vec3, exclude: Option<[i32; 3]>) -> Option<([i32; 3], f32)> {
        let mut best: Option<([i32; 3], f32)> = None;
        for &k in self.resident.keys() {
            if Some(k) == exclude {
                continue;
            }
            let d = chunk_dist_sq(cam, k);
            if best.is_none_or(|(bk, bd)| d > bd || (d == bd && k > bk)) {
                best = Some((k, d));
            }
        }
        best
    }

    fn evict_key(&mut self, k: [i32; 3], out: &mut Vec<[i32; 3]>) {
        if let Some(bytes) = self.resident.remove(&k) {
            self.resident_bytes = self.resident_bytes.saturating_sub(bytes);
            self.stale.remove(&k);
            out.push(k);
        }
    }

    /// Evicts farthest resident chunks until within hard chunk and byte budgets
    /// (keeping at least 1 resident chunk). Uses a zero-alloc O(N) scan for a
    /// single eviction and O(N log N) sort for bulk evictions.
    fn evict_over_budget(&mut self, cam: Vec3, out: &mut Vec<[i32; 3]>) {
        if (self.resident.len() <= self.budget.max_chunks
            && self.resident_bytes <= self.budget.max_bytes)
            || self.resident.len() <= 1
        {
            return;
        }
        if let Some((far, _)) = self.farthest_resident(cam, None) {
            self.evict_key(far, out);
        }
        if (self.resident.len() <= self.budget.max_chunks
            && self.resident_bytes <= self.budget.max_bytes)
            || self.resident.len() <= 1
        {
            return;
        }
        let mut ranked: Vec<(f32, [i32; 3])> = self
            .resident
            .keys()
            .copied()
            .map(|k| (chunk_dist_sq(cam, k), k))
            .collect();
        ranked.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        for (_, far) in ranked {
            if (self.resident.len() <= self.budget.max_chunks
                && self.resident_bytes <= self.budget.max_bytes)
                || self.resident.len() <= 1
            {
                break;
            }
            self.evict_key(far, out);
        }
    }

    /// Computes evictions and the next batch of chunks to mesh for `cam`.
    /// When `sync_all` is true (deterministic/test mode), plans up to the full
    /// budget in one batch.
    pub fn plan_step(&mut self, cam: Vec3, sync_all: bool) -> StreamPlan {
        let mut plan = StreamPlan::default();
        if self.candidates.is_empty() {
            if !self.resident.is_empty() {
                let keys: Vec<[i32; 3]> = self.resident.keys().copied().collect();
                for k in keys {
                    self.evict_key(k, &mut plan.evict);
                }
            }
            self.desired_queue.clear();
            self.needs_rank = false;
            self.dirty_needs_rank = false;
            self.evict_clean = true;
            self.last_evict_cam = Some(cam);
            self.max_resident_dist = 0.0;
            return plan;
        }

        let moved = self
            .ranked_cam
            .is_none_or(|c| c.distance_squared(cam) >= RERANK_MOVE_STUDS * RERANK_MOVE_STUDS);

        // O(1) idle fast-path: nothing to rank, build, or evict.
        if !self.needs_rank
            && !self.dirty_needs_rank
            && !moved
            && self.dirty.is_empty()
            && self.desired_queue.is_empty()
            && self.evict_clean
            && self.resident.len() <= self.budget.max_chunks
            && self.resident_bytes <= self.budget.max_bytes
            && self.evict_bounds_still_valid(cam)
        {
            return plan;
        }

        if self.needs_rank || moved {
            self.rerank(cam);
        } else if self.dirty_needs_rank {
            if self.budget.max_chunks > 0 && self.budget.max_bytes > 0 {
                if !self.desired_queue.is_empty() {
                    let dirty = &self.dirty;
                    self.desired_queue.retain(|q| !dirty.contains(q));
                }
                let mut dirty_res: Vec<(f32, [i32; 3])> = self
                    .dirty
                    .iter()
                    .copied()
                    .filter(|k| self.resident.contains_key(k) && self.candidate_set.contains(k))
                    .map(|k| (chunk_dist_sq(cam, k), k))
                    .collect();
                // Push farthest-first so `.pop()` yields nearest dirty resident first,
                // matching `rerank`'s `dirty_first` ordering.
                dirty_res.sort_unstable_by(|a, b| {
                    b.0.total_cmp(&a.0).then_with(|| b.1.cmp(&a.1))
                });
                self.desired_queue.reserve(dirty_res.len());
                self.desired_queue
                    .extend(dirty_res.into_iter().map(|(_, k)| k));
            }
            self.dirty_needs_rank = false;
        }

        // 1. Evict any resident chunk no longer in candidates or outside cutoff + hysteresis.
        if !self.evict_clean || !self.evict_bounds_still_valid(cam) {
            let evict_r_sq = self.evict_r_sq();
            let mut max_dist_sq = 0.0f32;
            self.evict_scratch.clear();
            for &k in self.resident.keys() {
                if !self.candidate_set.contains(&k) {
                    self.evict_scratch.push(k);
                    continue;
                }
                let d_sq = chunk_dist_sq(cam, k);
                if d_sq > evict_r_sq {
                    self.evict_scratch.push(k);
                } else if d_sq > max_dist_sq {
                    max_dist_sq = d_sq;
                }
            }
            for i in 0..self.evict_scratch.len() {
                let k = self.evict_scratch[i];
                self.evict_key(k, &mut plan.evict);
            }
            self.evict_scratch.clear();
            self.last_evict_cam = Some(cam);
            self.max_resident_dist = max_dist_sq.sqrt();
            self.evict_clean = true;
        }

        // 2. Enforce hard resident caps (e.g. if budget was tightened).
        self.evict_over_budget(cam, &mut plan.evict);

        // 3. Pick this frame's batch.
        let active_candidates = self.candidate_set.len().saturating_sub(self.empty.len());
        let base_batch = if sync_all {
            self.budget.max_chunks.max(1)
        } else if self.resident.is_empty() && active_candidates <= self.budget.eager_small_limit {
            active_candidates.max(1)
        } else if self.resident.is_empty() {
            self.budget.first_frame_batch.max(1)
        } else {
            self.budget.per_frame_batch.max(1)
        };
        // Ensure brush edits (dirty chunks) refresh on the same frame.
        let batch_limit = if !self.dirty.is_empty() {
            base_batch.max(self.dirty.len().min(64))
        } else {
            base_batch
        };

        // Lazily populated ascending `(dist_sq, key)` stack so bulk capacity
        // evictions across a batch run in O(N log N + K) instead of O(K * N).
        let mut far_stack: Option<Vec<(f32, [i32; 3])>> = None;
        let mut step3_evictions = 0usize;

        while plan.build.len() < batch_limit {
            let Some(k) = self.desired_queue.pop() else {
                break;
            };
            let is_dirty = self.dirty.contains(&k);
            let is_res = self.resident.contains_key(&k);
            if !is_dirty && (is_res || self.empty.contains(&k)) && !self.stale.contains(&k) {
                continue;
            }
            if !self.candidate_set.contains(&k) {
                self.dirty.remove(&k);
                self.stale.remove(&k);
                continue;
            }

            // If we're adding a brand-new resident chunk and we're already at
            // chunk or byte capacity, only evict strictly farther chunks (with
            // hysteresis so we never thrash or evict a closer chunk for a
            // farther one).
            if !is_res {
                let d_k = chunk_dist_sq(cam, k).sqrt();
                let mut blocked = false;
                while self.resident.len() >= self.budget.max_chunks
                    || self.resident_bytes >= self.budget.max_bytes
                {
                    let far_entry = if let Some(stack) = far_stack.as_ref() {
                        stack.last().map(|&(d, fk)| (fk, d))
                    } else if step3_evictions > 0 && self.resident.len() > 1 {
                        let mut stack: Vec<(f32, [i32; 3])> = self
                            .resident
                            .keys()
                            .copied()
                            .map(|rk| (chunk_dist_sq(cam, rk), rk))
                            .collect();
                        stack.sort_unstable_by(|a, b| {
                            a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1))
                        });
                        let top = stack.last().map(|&(d, fk)| (fk, d));
                        far_stack = Some(stack);
                        top
                    } else {
                        self.farthest_resident(cam, None)
                    };
                    let Some((far, d_far_sq)) = far_entry else {
                        blocked = true;
                        break;
                    };
                    let d_far = d_far_sq.sqrt();
                    let min_gain = if is_dirty { 0.0 } else { HYSTERESIS_STUDS * 0.5 };
                    if d_far > d_k + min_gain {
                        if let Some(stack) = far_stack.as_mut() {
                            stack.pop();
                        }
                        self.evict_key(far, &mut plan.evict);
                        step3_evictions += 1;
                    } else {
                        blocked = true;
                        break;
                    }
                }
                if blocked {
                    // Remaining chunks in `desired_queue` are at least as far as `k`
                    // (except dirty resident ones which were already popped first).
                    self.desired_queue.retain(|q| {
                        (self.dirty.contains(q) || self.stale.contains(q))
                            && self.resident.contains_key(q)
                    });
                    break;
                }
            }

            self.dirty.remove(&k);
            self.stale.remove(&k);
            plan.build.push(k);
        }

        plan.has_more = !self.desired_queue.is_empty() || !self.dirty.is_empty();
        plan
    }

    /// Records the result of meshing and uploading `key` (`bytes == 0` means the
    /// chunk produced no triangles). Returns any far resident chunks evicted to
    /// bring total bytes/count back within budget.
    pub fn record_upload(&mut self, cam: Vec3, key: [i32; 3], bytes: usize) -> Vec<[i32; 3]> {
        let mut evicted = Vec::new();
        if bytes == 0 {
            if let Some(old) = self.resident.remove(&key) {
                self.resident_bytes = self.resident_bytes.saturating_sub(old);
            }
            let newly_empty = self.empty.insert(key);
            // An empty chunk freed a slot in the nearest-`max_chunks` window:
            // re-rank once so the next non-empty chunk beyond the old cutoff
            // can take its place (terminates because each candidate enters
            // `empty` at most once).
            if newly_empty
                && self.desired_queue.is_empty()
                && self.resident.len() < self.budget.max_chunks
                && self.resident_bytes < self.budget.max_bytes
                && self.resident.len() + self.empty.len() < self.candidate_set.len()
            {
                self.needs_rank = true;
            }
            return evicted;
        }

        self.empty.remove(&key);
        if let Some(old) = self.resident.insert(key, bytes) {
            self.resident_bytes = self.resident_bytes.saturating_sub(old) + bytes;
        } else {
            self.resident_bytes += bytes;
        }

        if self.evict_clean {
            if self.last_evict_cam == Some(cam) && self.candidate_set.contains(&key) {
                let d_sq = chunk_dist_sq(cam, key);
                if d_sq <= self.evict_r_sq() {
                    self.max_resident_dist = self.max_resident_dist.max(d_sq.sqrt());
                } else {
                    self.evict_clean = false;
                }
            } else {
                self.evict_clean = false;
            }
        }

        // Enforce strict post-upload chunk and byte caps, preferring to keep `key`
        // unless `key` itself is the farthest chunk.
        self.evict_over_budget(cam, &mut evicted);
        evicted
    }
}

/// Log2 of LOD-0 chunks per edge in one distant macro-tile (`2` => 4×4×4 chunks = 512 studs).
pub const DISTANT_TILE_SHIFT: i32 = 2;

/// World-space edge length of one distant macro-tile in studs.
pub const DISTANT_TILE_STUDS: f32 = CHUNK_STUDS * (1 << DISTANT_TILE_SHIFT) as f32;

/// Maps an LOD-0 chunk key to its enclosing distant macro-tile key.
#[inline]
pub fn distant_tile_key(chunk: [i32; 3]) -> [i32; 3] {
    [
        chunk[0] >> DISTANT_TILE_SHIFT,
        chunk[1] >> DISTANT_TILE_SHIFT,
        chunk[2] >> DISTANT_TILE_SHIFT,
    ]
}

/// Squared distance from `cam` to the world-space AABB of distant macro-tile `tile`.
#[inline]
pub fn distant_tile_dist_sq(cam: Vec3, tile: [i32; 3]) -> f32 {
    let lo = Vec3::new(tile[0] as f32, tile[1] as f32, tile[2] as f32) * DISTANT_TILE_STUDS;
    let hi = lo + Vec3::splat(DISTANT_TILE_STUDS);
    (cam - cam.clamp(lo, hi)).length_squared()
}

/// Memory and per-frame batch budget for one distant macro-tile terrain layer.
#[derive(Clone, Copy, Debug)]
pub struct DistantBudget {
    /// Maximum resident GPU vertex buffer bytes for distant macro-tiles.
    pub max_bytes: usize,
    /// Maximum background macro-tiles to mesh on the first frame after reset.
    pub first_frame_batch: usize,
    /// Maximum background macro-tiles to mesh per subsequent frame interactively.
    pub per_frame_batch: usize,
}

impl DistantBudget {
    pub fn solid() -> Self {
        if cfg!(target_arch = "wasm32") {
            Self {
                max_bytes: 24 * 1024 * 1024,
                first_frame_batch: 16,
                per_frame_batch: 8,
            }
        } else if cfg!(any(target_os = "ios", target_os = "android")) {
            Self {
                max_bytes: 32 * 1024 * 1024,
                first_frame_batch: 24,
                per_frame_batch: 12,
            }
        } else {
            Self {
                max_bytes: 128 * 1024 * 1024,
                first_frame_batch: 64,
                per_frame_batch: 32,
            }
        }
    }

    pub fn water() -> Self {
        if cfg!(target_arch = "wasm32") {
            Self {
                max_bytes: 16 * 1024 * 1024,
                first_frame_batch: 24,
                per_frame_batch: 12,
            }
        } else if cfg!(any(target_os = "ios", target_os = "android")) {
            Self {
                max_bytes: 24 * 1024 * 1024,
                first_frame_batch: 32,
                per_frame_batch: 16,
            }
        } else {
            Self {
                max_bytes: 96 * 1024 * 1024,
                first_frame_batch: 96,
                per_frame_batch: 48,
            }
        }
    }
}

/// Work planned for one frame of distant macro-tile updates.
#[derive(Default, Debug)]
pub struct DistantPlan {
    /// Resident macro-tiles whose GPU buffers should be dropped immediately.
    pub drop: Vec<[i32; 3]>,
    /// Macro-tiles `(tile_key, uncovered_chunk_keys)` to mesh and upload this frame.
    pub build: Vec<([i32; 3], Vec<[i32; 3]>)>,
    /// True when more background distant tiles remain for subsequent frames.
    pub has_more: bool,
}

/// Macro-tile fallback planner covering every candidate chunk not currently
/// resident in the corresponding LOD-0 `ChunkStreamer`. Guarantees disjoint,
/// hole-free coverage across huge worlds while staying strictly memory-bounded.
pub struct DistantStreamer {
    budget: DistantBudget,
    /// Macro-tile -> member candidate LOD-0 chunk keys.
    tiles: FxHashMap<[i32; 3], Vec<[i32; 3]>>,
    /// Resident macro-tiles on the GPU -> uploaded vertex buffer bytes.
    resident: FxHashMap<[i32; 3], usize>,
    resident_bytes: usize,
    /// Tiles whose LOD-0 boundary or edited voxels changed and must refresh
    /// on the current frame to avoid overlap or 1-frame holes.
    dirty_sync: FxHashSet<[i32; 3]>,
    /// Background / initial tiles queued to mesh progressively nearest-first.
    dirty_bg: FxHashSet<[i32; 3]>,
    /// Tiles previously dropped only due to `budget.max_bytes`, re-queued if
    /// the camera approaches them later.
    evicted_budget: FxHashSet<[i32; 3]>,
    last_recheck_cam: Option<Vec3>,
    /// Cached `(cam, lod0.resident_count())` when background tile streaming
    /// stopped at byte capacity so subsequent identical idle frames return O(1).
    bg_blocked: Option<(Vec3, usize)>,
}

impl DistantStreamer {
    pub fn new(budget: DistantBudget) -> Self {
        Self {
            budget,
            tiles: Default::default(),
            resident: Default::default(),
            resident_bytes: 0,
            dirty_sync: Default::default(),
            dirty_bg: Default::default(),
            evicted_budget: Default::default(),
            last_recheck_cam: None,
            bg_blocked: None,
        }
    }

    pub fn budget(&self) -> DistantBudget {
        self.budget
    }

    pub fn set_budget(&mut self, budget: DistantBudget) {
        self.budget = budget;
        self.last_recheck_cam = None;
        self.bg_blocked = None;
    }

    pub fn clear(&mut self) {
        self.tiles.clear();
        self.resident.clear();
        self.resident_bytes = 0;
        self.dirty_sync.clear();
        self.dirty_bg.clear();
        self.evicted_budget.clear();
        self.last_recheck_cam = None;
        self.bg_blocked = None;
    }

    pub fn resident_count(&self) -> usize {
        self.resident.len()
    }

    pub fn resident_bytes(&self) -> usize {
        self.resident_bytes
    }

    pub fn is_resident(&self, tile: &[i32; 3]) -> bool {
        self.resident.contains_key(tile)
    }

    pub fn has_pending(&self) -> bool {
        !self.dirty_sync.is_empty()
            || (!self.dirty_bg.is_empty() && self.resident_bytes < self.budget.max_bytes)
    }

    /// Coarse downsampling shift for distant solid terrain (`2` => 8³ cells/chunk,
    /// `3` => 4³ cells/chunk for huge > 8,192-chunk worlds).
    pub fn coarse_solid_shift(&self, lod0: &ChunkStreamer) -> u32 {
        if lod0.candidate_count() > 8_192 {
            3
        } else {
            2
        }
    }

    /// Replaces the entire candidate set; returns previously resident macro-tile
    /// keys so the caller can drop their GPU buffers.
    pub fn reset_all(&mut self, candidates: &[[i32; 3]]) -> Vec<[i32; 3]> {
        let old: Vec<[i32; 3]> = self.resident.keys().copied().collect();
        self.clear();
        for &k in candidates {
            let t = distant_tile_key(k);
            self.tiles.entry(t).or_default().push(k);
        }
        for (&t, members) in &mut self.tiles {
            members.sort_unstable();
            members.dedup();
            self.dirty_bg.insert(t);
        }
        old
    }

    /// Applies incremental chunk updates (brush edit or streamed live chunks).
    /// Returns any resident macro-tile keys that became completely empty.
    pub fn apply_chunks(
        &mut self,
        keys: &[[i32; 3]],
        has_surface: impl Fn([i32; 3]) -> bool,
        urgent: bool,
    ) -> Vec<[i32; 3]> {
        let mut removed = Vec::new();
        for &k in keys {
            let t = distant_tile_key(k);
            if has_surface(k) {
                let members = self.tiles.entry(t).or_default();
                if !members.contains(&k) {
                    members.push(k);
                }
                self.evicted_budget.remove(&t);
                if urgent {
                    self.dirty_bg.remove(&t);
                    self.dirty_sync.insert(t);
                } else if !self.dirty_sync.contains(&t) {
                    self.dirty_bg.insert(t);
                }
            } else if let Some(members) = self.tiles.get_mut(&t) {
                if let Some(pos) = members.iter().position(|&m| m == k) {
                    members.swap_remove(pos);
                }
                if members.is_empty() {
                    self.tiles.remove(&t);
                    self.dirty_sync.remove(&t);
                    self.dirty_bg.remove(&t);
                    self.evicted_budget.remove(&t);
                    if let Some(bytes) = self.resident.remove(&t) {
                        self.resident_bytes = self.resident_bytes.saturating_sub(bytes);
                        removed.push(t);
                    }
                } else if urgent {
                    self.dirty_bg.remove(&t);
                    self.dirty_sync.insert(t);
                } else if !self.dirty_sync.contains(&t) {
                    self.dirty_bg.insert(t);
                }
            }
        }
        if !keys.is_empty() {
            self.bg_blocked = None;
        }
        removed
    }

    /// Marks macro-tiles touched by LOD-0 chunk uploads or evictions for
    /// same-frame refresh so LOD-0 and distant tiles never overlap or leave holes.
    pub fn mark_boundary_changed(&mut self, chunk_keys: &[[i32; 3]]) {
        for &k in chunk_keys {
            let t = distant_tile_key(k);
            if self.tiles.contains_key(&t) {
                self.dirty_bg.remove(&t);
                self.evicted_budget.remove(&t);
                self.dirty_sync.insert(t);
                self.bg_blocked = None;
            }
        }
    }

    fn farthest_resident(&self, cam: Vec3, exclude: Option<[i32; 3]>) -> Option<([i32; 3], f32)> {
        let mut best: Option<([i32; 3], f32)> = None;
        for &t in self.resident.keys() {
            if Some(t) == exclude {
                continue;
            }
            let d = distant_tile_dist_sq(cam, t);
            if best.is_none_or(|(bt, bd)| d > bd || (d == bd && t > bt)) {
                best = Some((t, d));
            }
        }
        best
    }

    fn uncovered_chunks(&self, tile: [i32; 3], lod0: &ChunkStreamer) -> Vec<[i32; 3]> {
        let Some(members) = self.tiles.get(&tile) else {
            return Vec::new();
        };
        let mut out: Vec<[i32; 3]> = members
            .iter()
            .copied()
            .filter(|k| !lod0.is_resident(k) && !lod0.is_empty(k))
            .collect();
        out.sort_unstable();
        out
    }

    /// Plans drops and builds for distant macro-tiles on the current frame.
    /// Call immediately after the matching LOD-0 `ChunkStreamer` step.
    pub fn plan_step(&mut self, cam: Vec3, lod0: &ChunkStreamer, sync_all: bool) -> DistantPlan {
        let mut plan = DistantPlan::default();
        if self.tiles.is_empty() || self.budget.max_bytes == 0 {
            if !self.resident.is_empty() {
                plan.drop.extend(self.resident.keys().copied());
                self.resident.clear();
                self.resident_bytes = 0;
            }
            self.dirty_sync.clear();
            self.dirty_bg.clear();
            self.evicted_budget.clear();
            self.bg_blocked = None;
            return plan;
        }

        // If previously byte-evicted tiles are now closer to the camera than the
        // farthest resident distant tile, re-queue them so coverage follows movement.
        let moved = self
            .last_recheck_cam
            .is_none_or(|c| c.distance_squared(cam) >= (CHUNK_STUDS * 2.0).powi(2));

        // O(1) idle fast-path: nothing to revive, sync, or build.
        let bg_idle = self.dirty_bg.is_empty()
            || (self.resident_bytes >= self.budget.max_bytes
                && self.bg_blocked == Some((cam, lod0.resident_count())));
        if self.dirty_sync.is_empty() && bg_idle && (self.evicted_budget.is_empty() || !moved) {
            plan.has_more = self.has_pending();
            return plan;
        }

        if moved && !self.evicted_budget.is_empty() {
            self.last_recheck_cam = Some(cam);
            let far_d = self
                .farthest_resident(cam, None)
                .map_or(f32::INFINITY, |(_, d)| d.sqrt());
            let mut revive = Vec::new();
            for &t in &self.evicted_budget {
                if !self.tiles.contains_key(&t) {
                    continue;
                }
                let d = distant_tile_dist_sq(cam, t).sqrt();
                if self.resident_bytes < self.budget.max_bytes
                    || d + DISTANT_TILE_STUDS * 0.5 < far_d
                {
                    revive.push(t);
                }
            }
            if !revive.is_empty() {
                self.bg_blocked = None;
            }
            for t in revive {
                self.evicted_budget.remove(&t);
                if !self.dirty_sync.contains(&t) {
                    self.dirty_bg.insert(t);
                }
            }
        }

        // 1. Process all urgent boundary/edit tiles synchronously on this frame.
        if !self.dirty_sync.is_empty() {
            let mut sync_scored: Vec<(f32, [i32; 3])> = self
                .dirty_sync
                .drain()
                .map(|t| (distant_tile_dist_sq(cam, t), t))
                .collect();
            sync_scored.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            for (_, t) in sync_scored {
                let uncovered = self.uncovered_chunks(t, lod0);
                if uncovered.is_empty() {
                    if let Some(bytes) = self.resident.remove(&t) {
                        self.resident_bytes = self.resident_bytes.saturating_sub(bytes);
                        plan.drop.push(t);
                    }
                } else {
                    plan.build.push((t, uncovered));
                }
            }
        }

        // 2. Process background tiles nearest-first within the per-frame batch.
        if !self.dirty_bg.is_empty()
            && !(self.resident_bytes >= self.budget.max_bytes
                && self.bg_blocked == Some((cam, lod0.resident_count())))
        {
            self.bg_blocked = None;
            let mut bg_scored: Vec<(f32, [i32; 3])> = self
                .dirty_bg
                .iter()
                .copied()
                .map(|t| (distant_tile_dist_sq(cam, t), t))
                .collect();
            bg_scored.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

            let batch = if sync_all {
                bg_scored.len()
            } else if self.resident.is_empty() && plan.build.is_empty() {
                self.budget.first_frame_batch.max(1)
            } else {
                self.budget.per_frame_batch.max(1)
            };

            let mut built_bg = 0usize;
            let mut cached_far_d: Option<Option<f32>> = None;
            for (d_t_sq, t) in bg_scored {
                if built_bg >= batch {
                    break;
                }
                let uncovered = self.uncovered_chunks(t, lod0);
                if uncovered.is_empty() {
                    self.dirty_bg.remove(&t);
                    if let Some(bytes) = self.resident.remove(&t) {
                        self.resident_bytes = self.resident_bytes.saturating_sub(bytes);
                        plan.drop.push(t);
                        cached_far_d = None;
                    }
                    continue;
                }
                if self.resident_bytes >= self.budget.max_bytes {
                    let d_t = d_t_sq.sqrt();
                    let far_d = *cached_far_d.get_or_insert_with(|| {
                        self.farthest_resident(cam, None)
                            .map(|(_, d_far_sq)| d_far_sq.sqrt())
                    });
                    let can_replace = far_d.is_some_and(|fd| fd > d_t + DISTANT_TILE_STUDS * 0.5);
                    if !can_replace {
                        self.bg_blocked = Some((cam, lod0.resident_count()));
                        break;
                    }
                }
                self.dirty_bg.remove(&t);
                plan.build.push((t, uncovered));
                built_bg += 1;
            }
        }

        plan.has_more = self.has_pending();
        plan
    }

    /// Records uploaded GPU bytes for macro-tile `tile`, evicting farthest
    /// distant tiles if needed to keep `resident_bytes <= budget.max_bytes`.
    pub fn record_upload(&mut self, cam: Vec3, tile: [i32; 3], bytes: usize) -> Vec<[i32; 3]> {
        let mut evicted = Vec::new();
        self.bg_blocked = None;
        if bytes == 0 {
            if let Some(old) = self.resident.remove(&tile) {
                self.resident_bytes = self.resident_bytes.saturating_sub(old);
            }
            return evicted;
        }
        if let Some(old) = self.resident.insert(tile, bytes) {
            self.resident_bytes = self.resident_bytes.saturating_sub(old) + bytes;
        } else {
            self.resident_bytes += bytes;
        }
        if self.resident_bytes <= self.budget.max_bytes || self.resident.len() <= 1 {
            return evicted;
        }
        // Single-eviction zero-alloc fast-path.
        if let Some((far, _)) = self.farthest_resident(cam, Some(tile)) {
            if let Some(old) = self.resident.remove(&far) {
                self.resident_bytes = self.resident_bytes.saturating_sub(old);
                self.evicted_budget.insert(far);
                evicted.push(far);
            }
        }
        if self.resident_bytes <= self.budget.max_bytes || self.resident.len() <= 1 {
            return evicted;
        }
        // Bulk eviction in O(N log N) instead of O(K * N).
        let mut ranked: Vec<(f32, [i32; 3])> = self
            .resident
            .keys()
            .copied()
            .filter(|&t| t != tile)
            .map(|t| (distant_tile_dist_sq(cam, t), t))
            .collect();
        ranked.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        for (_, far) in ranked {
            if self.resident_bytes <= self.budget.max_bytes || self.resident.len() <= 1 {
                break;
            }
            if let Some(old) = self.resident.remove(&far) {
                self.resident_bytes = self.resident_bytes.saturating_sub(old);
                self.evicted_budget.insert(far);
                evicted.push(far);
            }
        }
        evicted
    }
}

/// Combined solid + water streaming state (LOD 0 + distant macro-tiles) owned by `Renderer`.
pub struct TerrainStreamState {
    pub solid: ChunkStreamer,
    pub water: ChunkStreamer,
    pub distant_solid: DistantStreamer,
    pub distant_water: DistantStreamer,
}

impl Default for TerrainStreamState {
    fn default() -> Self {
        Self {
            solid: ChunkStreamer::new(StreamBudget::solid()),
            water: ChunkStreamer::new(StreamBudget::water()),
            distant_solid: DistantStreamer::new(DistantBudget::solid()),
            distant_water: DistantStreamer::new(DistantBudget::water()),
        }
    }
}

impl TerrainStreamState {
    pub fn clear(&mut self) {
        self.solid.clear();
        self.water.clear();
        self.distant_solid.clear();
        self.distant_water.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid_candidates(nx: i32, nz: i32) -> Vec<[i32; 3]> {
        let mut out = Vec::with_capacity((nx * nz) as usize);
        for x in 0..nx {
            for z in 0..nz {
                out.push([x, 0, z]);
            }
        }
        out
    }

    #[test]
    fn nearest_chunk_budget_and_eviction_follow_camera() {
        // 40 x 40 = 1,600 chunks (~5,120 x 5,120 studs), strict budget of 16 chunks.
        let mut s = ChunkStreamer::new(StreamBudget {
            max_chunks: 16,
            max_bytes: 16 * 1024,
            first_frame_batch: 8,
            per_frame_batch: 8,
            eager_small_limit: 4,
        });
        s.reset_all(grid_candidates(40, 40));

        // Camera near origin: stream until settled.
        let cam_a = Vec3::new(64.0, 20.0, 64.0);
        let mut steps = 0;
        loop {
            let plan = s.plan_step(cam_a, false);
            for k in plan.build {
                let _ = s.record_upload(cam_a, k, 512);
            }
            steps += 1;
            if !plan.has_more || steps > 16 {
                break;
            }
        }
        assert_eq!(s.resident_count(), 16);
        assert!(s.resident_bytes() <= 16 * 1024);
        assert!(s.is_resident(&[0, 0, 0]));
        assert!(!s.is_resident(&[39, 0, 39]));

        // Move camera to the far corner (39, 0, 39): origin chunks must evict,
        // far-corner chunks must stream in, and budget must never be exceeded.
        let cam_b = Vec3::new(39.0 * CHUNK_STUDS + 64.0, 20.0, 39.0 * CHUNK_STUDS + 64.0);
        let mut evicted_total = 0usize;
        let mut steps = 0;
        loop {
            let plan = s.plan_step(cam_b, false);
            evicted_total += plan.evict.len();
            for k in plan.build {
                evicted_total += s.record_upload(cam_b, k, 512).len();
            }
            assert!(s.resident_count() <= 16);
            assert!(s.resident_bytes() <= 16 * 1024);
            steps += 1;
            if !plan.has_more || steps > 16 {
                break;
            }
        }
        assert!(evicted_total >= 16, "old origin chunks must be evicted ({evicted_total})");
        assert_eq!(s.resident_count(), 16);
        assert!(s.is_resident(&[39, 0, 39]));
        assert!(!s.is_resident(&[0, 0, 0]));
    }

    #[test]
    fn byte_budget_caps_memory_and_stops_without_thrashing() {
        // Chunk cap is 100, but byte cap only fits 5 chunks of 1,000 bytes.
        let mut s = ChunkStreamer::new(StreamBudget {
            max_chunks: 100,
            max_bytes: 5_000,
            first_frame_batch: 3,
            per_frame_batch: 3,
            eager_small_limit: 2,
        });
        s.reset_all(grid_candidates(10, 10));

        let cam = Vec3::new(64.0, 10.0, 64.0);
        let mut settled = false;
        for _ in 0..20 {
            let plan = s.plan_step(cam, false);
            for k in &plan.build {
                let _ = s.record_upload(cam, *k, 1_000);
            }
            assert!(s.resident_bytes() <= 5_000);
            if !plan.has_more {
                settled = true;
                break;
            }
        }
        assert!(settled, "streamer must settle once byte budget is filled with closest chunks");
        assert_eq!(s.resident_count(), 5);
        assert_eq!(s.resident_bytes(), 5_000);
        assert!(s.is_resident(&[0, 0, 0]));

        // A stationary subsequent frame does zero work and requests no repaint.
        let idle = s.plan_step(cam, false);
        assert!(idle.evict.is_empty());
        assert!(idle.build.is_empty());
        assert!(!idle.has_more);
    }

    #[test]
    fn empty_chunks_do_not_consume_chunk_budget() {
        let mut s = ChunkStreamer::new(StreamBudget {
            max_chunks: 4,
            max_bytes: 1024 * 1024,
            first_frame_batch: 4,
            per_frame_batch: 4,
            eager_small_limit: 2,
        });
        // 8 chunks along +X; first 3 are empty (0 bytes).
        s.reset_all((0..8).map(|x| [x, 0, 0]).collect());
        let cam = Vec3::new(10.0, 10.0, 10.0);
        for _ in 0..10 {
            let plan = s.plan_step(cam, false);
            for k in &plan.build {
                let bytes = if k[0] < 3 { 0 } else { 100 };
                let _ = s.record_upload(cam, *k, bytes);
            }
            if !plan.has_more && !s.has_pending() {
                break;
            }
        }
        // Chunks 3, 4, 5, 6 should all be resident (4 non-empty chunks).
        assert_eq!(s.resident_count(), 4);
        for x in 3..7 {
            assert!(s.is_resident(&[x, 0, 0]), "expected chunk [{x}, 0, 0] resident");
        }
        assert!(!s.is_resident(&[7, 0, 0]));
    }

    #[test]
    fn dirty_edit_refreshes_resident_and_removes_cleared_chunks() {
        let mut s = ChunkStreamer::new(StreamBudget {
            max_chunks: 16,
            max_bytes: 1024 * 1024,
            first_frame_batch: 16,
            per_frame_batch: 16,
            eager_small_limit: 16,
        });
        s.reset_all(vec![[0, 0, 0], [1, 0, 0]]);
        let cam = Vec3::new(64.0, 10.0, 64.0);
        let plan = s.plan_step(cam, true);
        for k in plan.build {
            let _ = s.record_upload(cam, k, 200);
        }
        assert_eq!(s.resident_count(), 2);

        // Edit [0,0,0] (still has surface) and clear [1,0,0] (no surface).
        let removed = s.apply_dirty(&[[0, 0, 0], [1, 0, 0]], |k| k == [0, 0, 0]);
        assert_eq!(removed, vec![[1, 0, 0]]);
        assert_eq!(s.resident_count(), 1);

        let plan = s.plan_step(cam, false);
        assert_eq!(plan.build, vec![[0, 0, 0]]);
        let _ = s.record_upload(cam, [0, 0, 0], 300);
        assert_eq!(s.resident_bytes(), 300);
    }

    #[test]
    fn stale_chunks_mesh_again_at_the_streaming_rate_nearest_first() {
        let budget = StreamBudget {
            max_chunks: 64,
            max_bytes: 1024 * 1024,
            first_frame_batch: 64,
            per_frame_batch: 2,
            eager_small_limit: 64,
        };
        let row: Vec<[i32; 3]> = (0..6).map(|x| [x, 0, 0]).collect();
        let cam = Vec3::new(64.0, 10.0, 64.0);
        let resident = |s: &mut ChunkStreamer| {
            s.reset_all(row.clone());
            for k in s.plan_step(cam, true).build {
                let _ = s.record_upload(cam, k, 100);
            }
            assert_eq!(s.resident_count(), 6);
        };
        // a brush stroke's chunks all mesh in the next frame
        let mut s = ChunkStreamer::new(budget);
        resident(&mut s);
        s.apply_dirty(&row, |_| true);
        assert_eq!(s.plan_step(cam, false).build.len(), 6);

        // streamed ones: nearest first, two a frame; one left without surface
        // goes at once, and a new one waits its turn
        let mut s = ChunkStreamer::new(budget);
        resident(&mut s);
        let mut keys = row.clone();
        keys.push([6, 0, 0]);
        let removed = s.apply_stale(&keys, |k| k != [5, 0, 0]);
        assert_eq!(removed, vec![[5, 0, 0]]);
        let mut built = Vec::new();
        for _ in 0..4 {
            let plan = s.plan_step(cam, false);
            assert!(plan.build.len() <= 2);
            for &k in &plan.build {
                let _ = s.record_upload(cam, k, 100);
            }
            built.extend(plan.build);
        }
        assert_eq!(built, vec![[0, 0, 0], [1, 0, 0], [2, 0, 0], [3, 0, 0], [4, 0, 0], [6, 0, 0]]);
        assert!(s.plan_step(cam, false).build.is_empty());
    }

    #[test]
    fn distant_streamer_does_no_work_when_lod0_covers_all_chunks() {
        let mut lod0 = ChunkStreamer::new(StreamBudget {
            max_chunks: 32,
            max_bytes: 1024 * 1024,
            first_frame_batch: 32,
            per_frame_batch: 32,
            eager_small_limit: 32,
        });
        let mut distant = DistantStreamer::new(DistantBudget::water());
        let cands = grid_candidates(4, 4);
        lod0.reset_all(cands.clone());
        distant.reset_all(&cands);

        let cam = Vec3::new(64.0, 20.0, 64.0);
        let plan0 = lod0.plan_step(cam, false);
        for k in plan0.build {
            let _ = lod0.record_upload(cam, k, 256);
        }
        assert_eq!(lod0.resident_count(), 16);

        let dplan = distant.plan_step(cam, &lod0, false);
        assert!(dplan.build.is_empty(), "fully covered small world must build 0 distant tiles");
        assert!(dplan.drop.is_empty());
        assert_eq!(distant.resident_count(), 0);
        assert!(!distant.has_pending());
    }

    #[test]
    fn distant_streamer_gives_exact_disjoint_coverage_across_camera_moves() {
        let mut lod0 = ChunkStreamer::new(StreamBudget {
            max_chunks: 16,
            max_bytes: 1024 * 1024,
            first_frame_batch: 8,
            per_frame_batch: 8,
            eager_small_limit: 4,
        });
        let mut distant = DistantStreamer::new(DistantBudget {
            max_bytes: 1024 * 1024,
            first_frame_batch: 16,
            per_frame_batch: 16,
        });
        let cands = grid_candidates(12, 12); // 144 chunks (3x3 macro-tiles)
        lod0.reset_all(cands.clone());
        distant.reset_all(&cands);

        // Track exactly which chunks are currently covered by distant tiles.
        let mut tile_chunks: FxHashMap<[i32; 3], Vec<[i32; 3]>> = Default::default();
        let step_frame = |cam: Vec3,
                          lod0: &mut ChunkStreamer,
                          distant: &mut DistantStreamer,
                          tile_chunks: &mut FxHashMap<[i32; 3], Vec<[i32; 3]>>| {
            let mut touched = Vec::new();
            let p0 = lod0.plan_step(cam, false);
            touched.extend(p0.evict.iter().copied());
            for k in p0.build {
                let was = lod0.is_resident(&k);
                let ev = lod0.record_upload(cam, k, 512);
                touched.extend(ev);
                if was != lod0.is_resident(&k) {
                    touched.push(k);
                }
            }
            distant.mark_boundary_changed(&touched);
            let dp = distant.plan_step(cam, lod0, false);
            for d in dp.drop {
                tile_chunks.remove(&d);
            }
            for (t, uncovered) in dp.build {
                tile_chunks.insert(t, uncovered);
                for ev in distant.record_upload(cam, t, 256) {
                    tile_chunks.remove(&ev);
                }
            }
            p0.has_more || lod0.has_pending() || dp.has_more || distant.has_pending()
        };

        let check_partition = |lod0: &ChunkStreamer, tile_chunks: &FxHashMap<[i32; 3], Vec<[i32; 3]>>| {
            let mut distant_set: FxHashSet<[i32; 3]> = Default::default();
            for chunks in tile_chunks.values() {
                for &k in chunks {
                    assert!(distant_set.insert(k), "chunk {k:?} duplicated across distant tiles");
                    assert!(!lod0.is_resident(&k), "chunk {k:?} rendered in BOTH lod0 and distant");
                }
            }
            for &k in &cands {
                assert!(
                    lod0.is_resident(&k) || distant_set.contains(&k),
                    "chunk {k:?} missing from both lod0 and distant"
                );
            }
        };

        // Settle at origin corner.
        let cam_a = Vec3::new(64.0, 20.0, 64.0);
        for _ in 0..10 {
            if !step_frame(cam_a, &mut lod0, &mut distant, &mut tile_chunks) {
                break;
            }
        }
        assert_eq!(lod0.resident_count(), 16);
        assert!(distant.resident_count() > 0);
        check_partition(&lod0, &tile_chunks);

        // Jump camera to far corner: check disjoint complete partition on EVERY frame!
        let cam_b = Vec3::new(11.0 * CHUNK_STUDS + 64.0, 20.0, 11.0 * CHUNK_STUDS + 64.0);
        for _ in 0..10 {
            let more = step_frame(cam_b, &mut lod0, &mut distant, &mut tile_chunks);
            check_partition(&lod0, &tile_chunks);
            if !more {
                break;
            }
        }
        assert!(lod0.is_resident(&[11, 0, 11]));
        assert!(!lod0.is_resident(&[0, 0, 0]));
        assert!(distant.is_resident(&distant_tile_key([0, 0, 0])));
    }

    #[test]
    fn dirty_resident_fast_path_drains_without_full_rerank_and_preserves_order() {
        // 20 x 20 = 400 candidates, budget 100 resident chunks, batch cap 64 for dirty.
        let mut s = ChunkStreamer::new(StreamBudget {
            max_chunks: 100,
            max_bytes: 1024 * 1024,
            first_frame_batch: 100,
            per_frame_batch: 8,
            eager_small_limit: 4,
        });
        s.reset_all(grid_candidates(20, 20));
        let cam = Vec3::new(64.0, 20.0, 64.0);
        let init = s.plan_step(cam, true);
        assert_eq!(init.build.len(), 100);
        for k in &init.build {
            let _ = s.record_upload(cam, *k, 128);
        }
        assert!(s.evict_clean);
        assert!(!s.needs_rank);

        // Dirty 80 already-resident chunks: must use `dirty_needs_rank` (not full `needs_rank`).
        let dirty_keys: Vec<[i32; 3]> = init.build[..80].to_vec();
        let removed = s.apply_dirty(&dirty_keys, |_| true);
        assert!(removed.is_empty());
        assert!(!s.needs_rank, "resident-only dirty edit must skip full candidate rerank");
        assert!(s.dirty_needs_rank);

        // Frame 1 drains the 64 nearest dirty chunks and clears `dirty_needs_rank`.
        let p1 = s.plan_step(cam, false);
        assert_eq!(p1.build.len(), 64);
        assert!(p1.has_more);
        assert!(!s.dirty_needs_rank);
        for w in p1.build.windows(2) {
            let d0 = chunk_dist_sq(cam, w[0]);
            let d1 = chunk_dist_sq(cam, w[1]);
            assert!(d0 < d1 || (d0 == d1 && w[0] < w[1]));
        }
        for k in &p1.build {
            let _ = s.record_upload(cam, *k, 128);
        }

        // Frame 2 drains the remaining 16 without re-ranking.
        let p2 = s.plan_step(cam, false);
        assert_eq!(p2.build.len(), 16);
        assert!(!p2.has_more);
        for k in &p2.build {
            let _ = s.record_upload(cam, *k, 128);
        }

        // Frame 3 hits the O(1) idle fast-path.
        let p3 = s.plan_step(cam, false);
        assert!(p3.evict.is_empty() && p3.build.is_empty() && !p3.has_more);
        assert!(s.evict_clean);
    }

    #[test]
    fn bulk_eviction_preserves_farthest_tie_break_order() {
        let mut s = ChunkStreamer::new(StreamBudget {
            max_chunks: 10,
            max_bytes: 10 * 1000,
            first_frame_batch: 10,
            per_frame_batch: 10,
            eager_small_limit: 10,
        });
        // Symmetric ring around origin at equal distance along X/Z plus farther chunks.
        let keys: Vec<[i32; 3]> = (0..10).map(|x| [x, 0, 0]).collect();
        s.reset_all(keys.clone());
        let cam = Vec3::new(0.0, 0.0, 0.0);
        let init = s.plan_step(cam, true);
        for k in init.build {
            let _ = s.record_upload(cam, k, 1000);
        }
        assert_eq!(s.resident_count(), 10);

        // Tighten budget from 10 -> 3 chunks (triggers O(N log N) bulk eviction of 7 chunks).
        s.set_budget(StreamBudget {
            max_chunks: 3,
            max_bytes: 3 * 1000,
            first_frame_batch: 3,
            per_frame_batch: 3,
            eager_small_limit: 3,
        });
        let p = s.plan_step(cam, false);
        assert_eq!(s.resident_count(), 3);
        assert_eq!(s.resident_bytes(), 3000);
        // Closest 3 chunks [0,0,0], [1,0,0], [2,0,0] must remain resident.
        for x in 0..3 {
            assert!(s.is_resident(&[x, 0, 0]));
        }
        assert_eq!(p.evict.len(), 7);
    }

    #[test]
    fn distant_streamer_idle_fast_path_at_byte_budget() {
        let mut lod0 = ChunkStreamer::new(StreamBudget {
            max_chunks: 4,
            max_bytes: 1024 * 1024,
            first_frame_batch: 4,
            per_frame_batch: 4,
            eager_small_limit: 4,
        });
        // Budget fits only 2 distant macro-tiles of 1,000 bytes each out of 9 tiles.
        let mut distant = DistantStreamer::new(DistantBudget {
            max_bytes: 2_000,
            first_frame_batch: 4,
            per_frame_batch: 4,
        });
        let cands = grid_candidates(12, 12); // 3x3 macro-tiles
        lod0.reset_all(cands.clone());
        distant.reset_all(&cands);

        let cam = Vec3::new(64.0, 20.0, 64.0);
        let p0 = lod0.plan_step(cam, true);
        for k in p0.build {
            let _ = lod0.record_upload(cam, k, 100);
        }

        // Fill distant byte budget.
        for _ in 0..8 {
            let dp = distant.plan_step(cam, &lod0, false);
            for (t, _) in dp.build {
                let _ = distant.record_upload(cam, t, 1_000);
            }
            if !dp.has_more {
                break;
            }
        }
        assert_eq!(distant.resident_count(), 2);
        assert_eq!(distant.resident_bytes(), 2_000);

        // Next idle frame populates `bg_blocked`, subsequent idle frame hits O(1) fast-path.
        let idle1 = distant.plan_step(cam, &lod0, false);
        assert!(idle1.build.is_empty() && idle1.drop.is_empty() && !idle1.has_more);
        assert!(distant.bg_blocked.is_some());

        let idle2 = distant.plan_step(cam, &lod0, false);
        assert!(idle2.build.is_empty() && idle2.drop.is_empty() && !idle2.has_more);

        // Increasing budget clears `bg_blocked` and resumes streaming remaining tiles.
        distant.set_budget(DistantBudget {
            max_bytes: 100_000,
            first_frame_batch: 4,
            per_frame_batch: 4,
        });
        assert!(distant.bg_blocked.is_none());
        let resumed = distant.plan_step(cam, &lod0, false);
        assert!(!resumed.build.is_empty());
    }
}
