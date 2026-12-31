//! The profiler's per-frame counters that live in the `Game` (instances,
//! assets, memory, the renderer's own tallies, audio). Engine-side counters
//! (physics, GUI, draws, network, Luau heaps) are set where they happen.

use std::sync::Mutex;
use rbx_dom_weak::types::Ref;
use rustudio_core::time::Instant;

use rustudio_core::profiler::{self, counter, counter_unit, Cat, Unit};

use crate::game::Game;

/// Maximum DOM nodes visited per display frame while refreshing profiler
/// instance/part counts (capped alongside a 100 us time slice so large
/// 170k+ instance places never hitch the main UI thread).
const WALK_BUDGET_PER_FRAME: usize = 256;
/// Minimum nodes guaranteed per slice before checking wall-clock budget.
const WALK_MIN_NODES_PER_SLICE: usize = 64;
/// Maximum wall-clock time spent per frame walking DOM nodes for profiler counters.
const WALK_MAX_MICROS_PER_FRAME: u128 = 100;

struct CountWalk {
    doc_id: u64,
    start_rev: u64,
    stack: Vec<Ref>,
    n: usize,
    parts: usize,
}

struct Slow {
    at: Option<Instant>,
    /// (document id, structure revision) the instance counts were taken at.
    rev: (u64, u64),
    counted: Option<Instant>,
    walk: Option<CountWalk>,
    instances: f64,
    parts: f64,
    rss: f64,
    /// Class → is a BasePart (the reflection lookup is the walk's cost).
    part_class: rustc_hash::FxHashMap<rbx_dom_weak::Ustr, bool>,
}

static SLOW: std::sync::LazyLock<Mutex<Slow>> = std::sync::LazyLock::new(|| {
    Mutex::new(Slow {
        at: None,
        rev: (0, 0),
        counted: None,
        walk: None,
        instances: 0.0,
        parts: 0.0,
        rss: 0.0,
        part_class: Default::default(),
    })
});

impl Slow {
    fn step_instance_counts(&mut self, doc: &rustudio_core::doc::Document, budget: usize) {
        let rev = (doc.id, doc.structure_revision);
        // Reset an in-flight walk if the active document changed.
        if self.walk.as_ref().is_some_and(|w| w.doc_id != doc.id) {
            self.walk = None;
        }
        if self.walk.is_none()
            && rev != self.rev
            && (self.rev.0 != doc.id || self.counted.is_none_or(|t| t.elapsed().as_secs() >= 5))
        {
            if self.rev.0 != doc.id {
                self.instances = doc.dom.len() as f64;
                self.parts = 0.0;
            }
            let mut stack = Vec::with_capacity(64);
            stack.push(doc.dom.root_ref());
            self.walk = Some(CountWalk {
                doc_id: doc.id,
                start_rev: doc.structure_revision,
                stack,
                n: 0,
                parts: 0,
            });
        }
        let Some(mut walk) = self.walk.take() else {
            return;
        };
        let _c = profiler::scope("profiler_count_instances", Cat::Other);
        let d = &doc.dom;
        // Finish small documents in a single slice; time-slice large places.
        let limit = if d.len() <= budget * 2 { usize::MAX } else { budget };
        let max_nodes = d.len().saturating_mul(2).max(16);
        let slice_start = (limit != usize::MAX).then(Instant::now);
        let mut last: Option<(rbx_dom_weak::Ustr, bool)> = None;
        let mut visited = 0usize;
        while visited < limit {
            if visited >= WALK_MIN_NODES_PER_SLICE
                && visited & 31 == 0
                && slice_start.is_some_and(|t| t.elapsed().as_micros() >= WALK_MAX_MICROS_PER_FRAME)
            {
                break;
            }
            let Some(r) = walk.stack.pop() else {
                break;
            };
            let Some(i) = d.get_by_ref(r) else {
                continue;
            };
            walk.n += 1;
            visited += 1;
            let part = match last {
                Some((c, p)) if c == i.class => p,
                _ => {
                    let p = *self
                        .part_class
                        .entry(i.class)
                        .or_insert_with(|| rustudio_core::doc::is_a(&i.class, "BasePart"));
                    last = Some((i.class, p));
                    p
                }
            };
            walk.parts += part as usize;
            walk.stack.extend_from_slice(i.children());
            if walk.n > max_nodes {
                // Guard against mid-walk reparenting causing repeated visits.
                walk.stack.clear();
                walk.n = d.len();
                break;
            }
        }
        if walk.stack.is_empty() {
            self.instances = walk.n as f64;
            self.parts = walk.parts as f64;
            self.rev = (walk.doc_id, walk.start_rev);
            self.counted = Some(Instant::now());
        } else {
            self.walk = Some(walk);
        }
    }
}

/// Once per display frame, on the thread that draws (no-op while the
/// profiler is off). Costly counts are refreshed at most 4 times a second.
pub fn sample(game: &Game) {
    if !profiler::active() {
        return;
    }
    let _p = profiler::scope("profiler_counters", Cat::Other);
    let mut s = SLOW.lock().unwrap_or_else(|e| e.into_inner());
    let due = s.at.is_none_or(|t| t.elapsed().as_millis() >= 250);
    if due {
        s.at = Some(Instant::now());
        s.rss = rustudio_core::platform::resident_bytes().unwrap_or(0) as f64;
    }
    if due || s.walk.is_some() {
        s.step_instance_counts(&game.doc, WALK_BUDGET_PER_FRAME);
    }
    counter("instances", Cat::Other, s.instances);
    counter("parts", Cat::Physics, s.parts);
    counter_unit("memory (resident)", Cat::Other, Unit::Bytes, s.rss);
    drop(s);

    counter("asset downloads pending", Cat::Assets, game.assets.pending_count() as f64);
    let (decoding, textures) = game.textures.counts();
    counter("textures decoding", Cat::Assets, decoding as f64);
    counter("textures loaded", Cat::Assets, textures as f64);
    counter("meshes loaded", Cat::Assets, game.meshes.count() as f64);
    if let Some(r) = game.renderer.as_ref() {
        let st = &r.stats;
        counter("render items", Cat::Render, st.items as f64);
        counter("render batches", Cat::Render, st.batches as f64);
        counter("render instances drawn", Cat::Render, st.drawn_instances as f64);
        counter("render batches culled", Cat::Render, st.culled_batches as f64);
    }
    if let Some(p) = game.play.as_ref() {
        counter("audio voices", Cat::Audio, p.game.audio_voices() as f64);
    }
    // what the capture is of (the window's header), and the GPU
    thread_local! { static SEEN: std::cell::RefCell<(String, bool)> = const { std::cell::RefCell::new((String::new(), false)) }; }
    SEEN.with(|seen| {
        let mut seen = seen.borrow_mut();
        let mode = match game.play.as_ref().map(|p| p.mode) {
            Some(m) => format!("{m:?}"),
            None => "Edit".to_string(),
        };
        let context = format!("{mode} · {}", game.doc.title);
        if seen.0 != context {
            profiler::set_context(&context);
            seen.0 = context;
        }
        if !seen.1 {
            if let Some(rs) = game.render_state.as_ref() {
                let info = rs.adapter.get_info();
                profiler::set_gpu_info(&format!("{} · {:?}", info.name, info.backend));
                seen.1 = true;
            }
        }
    });
}

/// A rate counter from a running total (bytes so far): adds what grew since
/// the last call. `last` keeps the total between calls.
pub fn rate_from_total(name: &'static str, cat: Cat, total: u64, last: &mut u64) {
    // (the first call only learns the total: what came before isn't this window's)
    let first = *last == 0;
    let d = total.saturating_sub(*last);
    *last = total;
    if first {
        return;
    }
    if d > 0 && profiler::active() {
        profiler::rate(name, cat, Unit::BytesPerSec, d as f64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::{ustr, InstanceBuilder, WeakDom};
    use rustudio_core::doc::{is_a, Document};

    fn full_counts(doc: &Document) -> (usize, usize) {
        let mut n = 0;
        let mut parts = 0;
        for i in doc.dom.descendants_of(doc.dom.root_ref()) {
            n += 1;
            if is_a(&i.class, "BasePart") {
                parts += 1;
            }
        }
        (n, parts)
    }

    #[test]
    fn sliced_walk_matches_descendants_and_ignores_name_only_edits() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let ws = dom.insert(root, InstanceBuilder::new("Workspace"));
        let folder = dom.insert(ws, InstanceBuilder::new("Folder"));
        let mut refs = Vec::new();
        for idx in 0..25 {
            let cls = if idx % 3 == 0 {
                "Part"
            } else if idx % 3 == 1 {
                "MeshPart"
            } else {
                "Script"
            };
            refs.push(dom.insert(folder, InstanceBuilder::new(cls)));
        }
        let mut doc = Document::from_play_dom(dom, "test".into());

        let mut s = Slow {
            at: None,
            rev: (0, 0),
            counted: None,
            walk: None,
            instances: 0.0,
            parts: 0.0,
            rss: 0.0,
            part_class: Default::default(),
        };

        // Small budget forces multi-slice DFS (doc has 28 nodes > 4 * 2).
        let mut slices = 0;
        loop {
            s.step_instance_counts(&doc, 4);
            slices += 1;
            if s.walk.is_none() {
                break;
            }
            assert!(slices < 32, "walk must terminate");
        }
        assert!(slices > 1, "expected multi-slice walk");
        let (n, p) = full_counts(&doc);
        assert_eq!(s.instances as usize, n);
        assert_eq!(s.parts as usize, p);

        // Name-only edits bump tree_revision but NOT structure_revision.
        let prev_struct = doc.structure_revision;
        doc.mark_prop(refs[0], ustr("Name"));
        assert_eq!(doc.structure_revision, prev_struct);
        s.counted = None;
        s.step_instance_counts(&doc, 4);
        assert!(s.walk.is_none(), "rename must not restart walk");

        // Structural removal bumps structure_revision and updates counts cleanly.
        doc.dom.destroy(refs[0]);
        doc.mark_tree(refs[0]);
        assert!(doc.structure_revision > prev_struct);
        s.counted = None;
        loop {
            s.step_instance_counts(&doc, 4);
            if s.walk.is_none() {
                break;
            }
        }
        let (n2, p2) = full_counts(&doc);
        assert_eq!(s.instances as usize, n2);
        assert_eq!(s.parts as usize, p2);
    }
}
