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
        }
    }

    pub fn budget(&self) -> StreamBudget {
        self.budget
    }

    pub fn set_budget(&mut self, budget: StreamBudget) {
        self.budget = budget;
        self.needs_rank = true;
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
        for &k in keys {
            self.empty.remove(&k);
            if has_surface(k) {
                if self.candidate_set.insert(k) {
                    self.candidates.push(k);
                }
                if urgent {
                    self.dirty.insert(k);
                } else if self.resident.contains_key(&k) {
                    // (one not drawn is meshed as any new candidate is)
                    self.stale.insert(k);
                }
            } else {
                self.candidate_set.remove(&k);
                self.dirty.remove(&k);
                self.stale.remove(&k);
                if let Some(bytes) = self.resident.remove(&k) {
                    self.resident_bytes = self.resident_bytes.saturating_sub(bytes);
                    removed.push(k);
                }
            }
        }
        if !keys.is_empty() {
            self.needs_rank = true;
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

    pub fn has_pending(&self) -> bool {
        self.needs_rank || !self.dirty.is_empty() || !self.desired_queue.is_empty()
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
            return plan;
        }

        let moved = self
            .ranked_cam
            .is_none_or(|c| c.distance_squared(cam) >= RERANK_MOVE_STUDS * RERANK_MOVE_STUDS);
        if self.needs_rank || moved || !self.dirty.is_empty() {
            self.rerank(cam);
        }

        // 1. Evict any resident chunk no longer in candidates or outside cutoff + hysteresis.
        let evict_r_sq = if self.cutoff_dist_sq.is_finite() {
            let r = self.cutoff_dist_sq.sqrt() + HYSTERESIS_STUDS;
            r * r
        } else {
            f32::INFINITY
        };
        let to_drop: Vec<[i32; 3]> = self
            .resident
            .keys()
            .copied()
            .filter(|k| !self.candidate_set.contains(k) || chunk_dist_sq(cam, *k) > evict_r_sq)
            .collect();
        for k in to_drop {
            self.evict_key(k, &mut plan.evict);
        }

        // 2. Enforce hard resident caps (e.g. if budget was tightened).
        while (self.resident.len() > self.budget.max_chunks
            || self.resident_bytes > self.budget.max_bytes)
            && self.resident.len() > 1
        {
            let Some((far, _)) = self.farthest_resident(cam, None) else {
                break;
            };
            self.evict_key(far, &mut plan.evict);
        }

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
                    let Some((far, d_far_sq)) = self.farthest_resident(cam, None) else {
                        blocked = true;
                        break;
                    };
                    let d_far = d_far_sq.sqrt();
                    let min_gain = if is_dirty { 0.0 } else { HYSTERESIS_STUDS * 0.5 };
                    if d_far > d_k + min_gain {
                        self.evict_key(far, &mut plan.evict);
                    } else {
                        blocked = true;
                        break;
                    }
                }
                if blocked {
                    // Remaining chunks in `desired_queue` are at least as far as `k`
                    // (except dirty resident ones which were already popped first).
                    self.desired_queue.retain(|q| (self.dirty.contains(q) || self.stale.contains(q)) && self.resident.contains_key(q));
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

        // Enforce strict post-upload chunk and byte caps, preferring to keep `key`
        // unless `key` itself is the farthest chunk.
        while (self.resident.len() > self.budget.max_chunks
            || self.resident_bytes > self.budget.max_bytes)
            && self.resident.len() > 1
        {
            let Some((far, _)) = self.farthest_resident(cam, None) else {
                break;
            };
            self.evict_key(far, &mut evicted);
        }
        evicted
    }
}

/// Combined solid + water streaming state owned by `Renderer`.
pub struct TerrainStreamState {
    pub solid: ChunkStreamer,
    pub water: ChunkStreamer,
}

impl Default for TerrainStreamState {
    fn default() -> Self {
        Self {
            solid: ChunkStreamer::new(StreamBudget::solid()),
            water: ChunkStreamer::new(StreamBudget::water()),
        }
    }
}

impl TerrainStreamState {
    pub fn clear(&mut self) {
        self.solid.clear();
        self.water.clear();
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
}
