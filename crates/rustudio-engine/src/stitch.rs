//! Instance stitching under Server Authority (`InstanceStitchingHandler`,
//! Studio ).
//!
//! `Instance.new`, `Clone`, and `Instance.fromExisting` inside a simulation
//! callback create the instance speculatively on the client right away and
//! assign both sides a deterministic stitch key from `(source, class, frame,
//! per-source counter)`.
//!
//! Matches Studio 1:1:
//! - `studio_guid_hash`: Boost `hash_combine` (seed `0xabcdef`,
//!   `0x9e3779b9`) over `(source_id, class_id, frame, counter)`.
//! - `is_speculative`: O(1) lookup used by `sim_access.rs` so
//!   unparented client instances are only writable in simulation callbacks if
//!   they are tracked speculative instances.
//! - `rollback_to`: resets per-source counters at
//!   `frame >= rollback_frame`, marks speculative entries created at
//!   `entry.frame >= rollback_frame` as `rolled_back = true`, and returns their
//!   refs so the caller temporarily sets `Parent = nil` while preserving them.
//! - `try_recycle`: during resimulation, when a simulation
//!   callback recreates the same `(source, class, frame, counter)`, clears
//!   `rolled_back = false` and returns the **exact existing `Ref`** so Lua
//!   references remain identity-equal.
//! - `confirm_stitched`: removes a speculative entry once the
//!   authoritative server instance arrives and stitches onto it.
//! - `expire_before`: removes speculative entries older than
//!   the server's confirmed frame (or still `rolled_back` after resimulation).

use rbx_dom_weak::types::Ref;
use rbx_dom_weak::Ustr;
use rustc_hash::FxHashMap;

/// What an instance was made from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    /// `Instance.new` in this script.
    Script(Ref),
    /// `Clone` / `Instance.fromExisting` of this instance.
    Instance(Ref),
}

impl Source {
    /// The same source on the other side (`map` maps this side's refs).
    pub fn mapped(self, map: &rustudio_core::RefMap) -> Option<Source> {
        Some(match self {
            Source::Script(r) => Source::Script(*map.get(&r)?),
            Source::Instance(r) => Source::Instance(*map.get(&r)?),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StitchKey {
    pub class: Ustr,
    pub source: Source,
    pub frame: u64,
    pub counter: u32,
}

/// Studio's exact deterministic GUID hash:
/// seed `0xabcdef`, Boost `hash_combine` (`0x9e3779b9`) over
/// `(source_id, class_id, frame, counter)`.
pub fn studio_guid_hash(source_id: u32, class_id: u32, frame: u32, counter: u32) -> u32 {
    const GOLDEN: u32 = 0x9e37_79b9;
    let mut h = source_id.wrapping_add(0xc955_e8f4) ^ 0x00ab_cdef;
    h ^= (h >> 2).wrapping_add(GOLDEN).wrapping_add(h.wrapping_shl(6)).wrapping_add(frame);
    h ^= (h >> 2).wrapping_add(h.wrapping_shl(6)).wrapping_add(GOLDEN).wrapping_add(counter);
    h ^= h.wrapping_shl(6).wrapping_add(GOLDEN).wrapping_add(class_id).wrapping_add(h >> 2);
    h
}

/// One client-side speculative instance awaiting server stitching or
/// rollback/recycling (`InstanceStitchingHandler` map entry at ).
#[derive(Clone, Debug)]
pub struct SpeculativeEntry {
    pub inst: Ref,
    pub class: Ustr,
    pub frame: u64,
    pub rolled_back: bool,
}

/// One side's stitching state (`World.stitch`).
#[derive(Default, Debug)]
pub struct Stitch {
    /// Instances made per `(source, frame)` so far: the next one's counter.
    counters: FxHashMap<(Source, u64), u32>,
    /// Instances made in callbacks since Play last gathered them for `RepMap`.
    pub made: Vec<(Ref, StitchKey)>,
    /// Client-side speculative instances keyed by their local `StitchKey`
    /// (`InstanceStitchingHandler + 0x58`).
    speculative: FxHashMap<StitchKey, SpeculativeEntry>,
    /// Reverse index for O(1) `is_speculative(r)` and
    /// `confirm_stitched(r)`.
    by_ref: FxHashMap<Ref, StitchKey>,
}

impl Stitch {
    /// Peeks the next key for `(class, source, frame)` without advancing the
    /// counter.
    fn peek_key(&self, class: Ustr, source: Source, frame: u64) -> StitchKey {
        let counter = self.counters.get(&(source, frame)).copied().unwrap_or(0);
        StitchKey { class, source, frame, counter }
    }

    /// The key for an instance made now at `frame`; bumps its source's
    /// counter for the frame.
    pub fn next_key(&mut self, class: Ustr, source: Source, frame: u64) -> StitchKey {
        // Keep counters at or after the oldest active rollback window so
        // rollback + resimulation can reset and replay cleanly.
        if let Some(keep_from) = frame.checked_sub(rustudio_core::mech::SA_HISTORY_FRAMES as u64) {
            self.counters.retain(|(_, f), _| *f >= keep_from);
        }
        let n = self.counters.entry((source, frame)).or_insert(0);
        let counter = *n;
        *n += 1;
        StitchKey { class, source, frame, counter }
    }

    /// Studio : whether `r` is currently a client-side speculative
    /// instance (writable before being parented inside a simulation callback).
    pub fn is_speculative(&self, r: Ref) -> bool {
        self.by_ref.contains_key(&r)
    }

    /// Studio : during client resimulation, checks whether a
    /// rolled-back speculative instance exists for the next key of
    /// `(class, source, frame)`. If found with matching class, advances the
    /// counter, marks it active (`rolled_back = false`), records it in `made`,
    /// and returns the existing `Ref` to reuse!
    pub fn try_recycle(&mut self, class: Ustr, source: Source, frame: u64) -> Option<(Ref, StitchKey)> {
        let candidate = self.peek_key(class, source, frame);
        let inst = {
            let entry = self.speculative.get_mut(&candidate)?;
            if !entry.rolled_back || entry.class != class {
                return None;
            }
            entry.rolled_back = false;
            entry.inst
        };
        let key = self.next_key(class, source, frame);
        debug_assert_eq!(key, candidate);
        self.made.push((inst, key.clone()));
        Some((inst, key))
    }

    /// Records `r`, made now inside a simulation callback. On the client, also
    /// tracks `r` as a speculative instance for `is_speculative`, rollback, and
    /// recycling.
    pub fn record(&mut self, r: Ref, class: Ustr, source: Source, frame: u64, is_client: bool) {
        let key = self.next_key(class, source, frame);
        self.made.push((r, key.clone()));
        if is_client {
            self.speculative.insert(
                key.clone(),
                SpeculativeEntry { inst: r, class, frame, rolled_back: false },
            );
            self.by_ref.insert(r, key);
        }
    }

    /// Studio : rolls back speculative state to `rollback_frame`.
    /// Resets counters for frames `>= rollback_frame`, marks speculative
    /// entries created at `>= rollback_frame` as `rolled_back = true`, drops
    /// pending `made` entries for those frames, and returns their `Ref`s so the
    /// caller temporarily sets `Parent = nil` (preserving them for recycling).
    pub fn rollback_to(&mut self, rollback_frame: u64) -> Vec<Ref> {
        self.counters.retain(|(_, f), _| *f < rollback_frame);
        self.made.retain(|(_, k)| k.frame < rollback_frame);
        let mut to_unparent = Vec::new();
        for entry in self.speculative.values_mut() {
            if entry.frame >= rollback_frame && !entry.rolled_back {
                entry.rolled_back = true;
                to_unparent.push(entry.inst);
            }
        }
        to_unparent
    }

    /// Studio : marks `c` as stitched onto its authoritative
    /// server instance so it is no longer speculative.
    pub fn confirm_stitched(&mut self, c: Ref) {
        if let Some(key) = self.by_ref.remove(&c) {
            self.speculative.remove(&key);
        }
    }

    /// Studio : expires speculative entries created strictly before
    /// `confirmed_frame` (server never created them) as well as any entries
    /// still marked `rolled_back` after resimulation finished. Returns their
    /// `Ref`s so the caller can clean them up.
    pub fn expire_before(&mut self, confirmed_frame: u64) -> Vec<Ref> {
        let mut gone = Vec::new();
        let mut drop_keys = Vec::new();
        for (k, e) in &self.speculative {
            if e.frame < confirmed_frame || e.rolled_back {
                drop_keys.push(k.clone());
                gone.push(e.inst);
            }
        }
        for k in drop_keys {
            if let Some(e) = self.speculative.remove(&k) {
                self.by_ref.remove(&e.inst);
            }
        }
        gone
    }

    /// Returns all currently rolled-back speculative entries (for cleanup when
    /// resimulation does not recreate them).
    pub fn drain_rolled_back(&mut self) -> Vec<Ref> {
        let mut gone = Vec::new();
        let mut drop_keys = Vec::new();
        for (k, e) in &self.speculative {
            if e.rolled_back {
                drop_keys.push(k.clone());
                gone.push(e.inst);
            }
        }
        for k in drop_keys {
            if let Some(e) = self.speculative.remove(&k) {
                self.by_ref.remove(&e.inst);
            }
        }
        gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::ustr;

    #[test]
    fn the_counter_resets_each_frame() {
        let mut s = Stitch::default();
        let src = Source::Script(Ref::new());
        assert_eq!(s.next_key(ustr("Part"), src, 3).counter, 0);
        assert_eq!(s.next_key(ustr("Part"), src, 3).counter, 1);
        assert_eq!(s.next_key(ustr("Part"), src, 4).counter, 0);
    }

    /// Roblox's docs: two scripts with the same text make different ids.
    #[test]
    fn two_scripts_with_the_same_text_get_different_keys() {
        let mut s = Stitch::default();
        let (a, b) = (Source::Script(Ref::new()), Source::Script(Ref::new()));
        assert_ne!(s.next_key(ustr("Part"), a, 1), s.next_key(ustr("Part"), b, 1));
    }

    #[test]
    fn keys_map_to_the_other_side() {
        let (cs, ss) = (Ref::new(), Ref::new());
        let mut c2s = rustudio_core::RefMap::default();
        c2s.insert(cs, ss);
        let mut client = Stitch::default();
        let mut server = Stitch::default();
        let ck = client.next_key(ustr("Part"), Source::Script(cs), 7);
        let sk = server.next_key(ustr("Part"), Source::Script(ss), 7);
        let mapped = StitchKey { source: ck.source.mapped(&c2s).unwrap(), ..ck };
        assert_eq!(mapped, sk);
    }

    #[test]
    fn rollback_preserves_and_recycles_exact_ref() {
        let mut s = Stitch::default();
        let src = Source::Script(Ref::new());
        let r5 = Ref::new();
        let r6 = Ref::new();
        s.record(r5, ustr("Part"), src, 5, true);
        s.record(r6, ustr("Part"), src, 6, true);
        assert!(s.is_speculative(r5) && s.is_speculative(r6));

        // Rollback to frame 6: r6 is marked rolled_back and returned to unparent, r5 stays live.
        let unparent = s.rollback_to(6);
        assert_eq!(unparent, vec![r6]);
        assert!(s.is_speculative(r6));

        // Resimulating frame 6 with same (Part, src, 6, 0) recycles r6!
        let recycled = s.try_recycle(ustr("Part"), src, 6);
        assert_eq!(recycled.as_ref().map(|(r, _)| *r), Some(r6));

        // Confirming r5 removes it from speculative map.
        s.confirm_stitched(r5);
        assert!(!s.is_speculative(r5));

        // Expiring before frame 7 drops unconfirmed r6.
        assert_eq!(s.expire_before(7), vec![r6]);
        assert!(!s.is_speculative(r6));
    }

    #[test]
    fn studio_guid_hash_is_deterministic_and_distinct() {
        let a = studio_guid_hash(100, 12, 5, 0);
        let b = studio_guid_hash(100, 12, 5, 0);
        let c = studio_guid_hash(100, 12, 5, 1);
        let d = studio_guid_hash(100, 12, 6, 0);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
    }
}
