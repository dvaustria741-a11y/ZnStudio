//! A host's streaming replica has no local Luau scripts to keep a departing
//! instance alive. Its guest does. Keep the host ID while the guest can still
//! name that instance. Only the guest's normal instance collector decides
//! whether the disconnected subtree is reachable from local scripts.
use super::*;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone, Copy)]
pub enum Departure {
    Detach(Ref),
    Destroy(Ref),
}

/// A later departure of the same ID must survive an in-flight collection
/// report for the earlier visit.
#[derive(Default)]
pub(super) struct Host {
    pub(super) generation: u64,
    pub(super) held: FxHashMap<Ref, u64>,
    pub(super) pending: Vec<Ref>,
    pub(super) notices: Vec<Departure>,
}

#[derive(Default)]
pub(super) struct Guest {
    parked: FxHashMap<Ref, Ref>,
    reverse: FxHashMap<Ref, (Ref, u64)>,
    collected: Vec<(Ref, u64)>,
}

impl Guest {
    pub(super) fn contains(&self, id: Ref) -> bool {
        self.parked.contains_key(&id)
    }

    pub(super) fn resume(&mut self, wire: Ref) -> Option<Ref> {
        let client = self.parked.remove(&wire)?;
        self.reverse.remove(&client);
        Some(client)
    }

    pub(super) fn wire(&self, client: Ref) -> Option<Ref> {
        self.reverse.get(&client).map(|pair| pair.0)
    }

    pub(super) fn forget(&mut self, freed: &[Ref]) {
        for id in freed {
            if let Some(pair) = self.reverse.remove(id) {
                self.parked.remove(&pair.0);
                self.collected.push(pair);
            }
        }
    }
}

impl RepMap {
    pub fn retain_for_guest(&mut self) {
        if self.streaming() {
            self.host_stream = Some(Box::default());
        }
    }

    pub fn client_pinned(&self, id: Ref) -> bool {
        self.c2s.contains_key(&id)
            || self
                .host_stream
                .as_ref()
                .is_some_and(|host| host.held.contains_key(&id))
    }

    // A replica may be admitted and evicted in one host tick, before
    // the guest ever sees it. Such IDs cannot get a collection report.
    pub fn retain_published(&mut self, published: impl Fn(Ref) -> bool) {
        if let Some(host) = &mut self.host_stream {
            for id in host.pending.drain(..) {
                if !published(id) {
                    host.held.remove(&id);
                }
            }
        }
    }

    pub fn parked_generation(&self, id: Ref) -> Option<u64> {
        self.host_stream.as_ref()?.held.get(&id).copied()
    }

    pub fn take_departures(&mut self) -> Vec<Departure> {
        self.host_stream
            .as_mut()
            .map(|host| std::mem::take(&mut host.notices))
            .unwrap_or_default()
    }

    pub fn release_parked(&mut self, ids: &[(Ref, u64)]) {
        let Some(host) = self.host_stream.as_mut() else {
            return;
        };
        for &(id, generation) in ids {
            if host.held.get(&id) == Some(&generation) {
                host.held.remove(&id);
            }
        }
    }

    pub fn guest_collected(&mut self) -> Vec<(Ref, u64)> {
        self.guest_stream
            .as_mut()
            .map(|g| std::mem::take(&mut g.collected))
            .unwrap_or_default()
    }

    // Use the last published tree. A script can reparent a child locally,
    // so the guest's own descendants need not match the host's membership.
    pub fn guest_park(&mut self, client: &Runtime, roots: &[Ref], wires: &[(Ref, u64)]) {
        let clients = roots
            .iter()
            .filter_map(|r| self.s2c.get(r).copied())
            .collect::<Vec<_>>();
        if clients.len() < 8 || !client.stream_out_workspace_parts(&clients) {
            for id in clients {
                client.apply_parent(id, Ref::none());
            }
        }
        for &(wire, generation) in wires {
            if let Some(&id) = self.s2c.get(&wire) {
                self.unlink_client(id);
                let guest = self.guest_stream.get_or_insert_with(Default::default);
                guest.parked.insert(wire, id);
                guest.reverse.insert(id, (wire, generation));
            } else {
                self.guest_stream
                    .get_or_insert_with(Default::default)
                    .collected
                    .push((wire, generation));
            }
        }
        // Detaching the published roots can leave a child visible if a
        // local script moved it elsewhere. Detach only the highest such
        // members, preserving each held subtree and its wire IDs.
        if wires.len() > roots.len() {
            let mut escaped = Vec::new();
            if let (Some(guest), Some(w)) = (&self.guest_stream, client.world_mut()) {
                let d = w.d();
                for (wire, _) in wires {
                    let Some(&id) = guest.parked.get(wire) else {
                        continue;
                    };
                    let Some(i) = d.dom.get_by_ref(id) else {
                        continue;
                    };
                    let parent = i.parent();
                    if parent.is_some()
                        && !guest.reverse.contains_key(&parent)
                        && d.is_ancestor(d.dom.root_ref(), id)
                    {
                        escaped.push(id);
                    }
                }
            }
            for id in escaped {
                client.apply_parent(id, Ref::none());
            }
        }
    }

    pub fn guest_departure(&mut self, client: &Runtime, mirror: &Document, event: Departure) {
        let Some(guest) = self.guest_stream.as_mut() else {
            return;
        };
        match event {
            Departure::Detach(wire) => {
                if let Some(&id) = guest.parked.get(&wire) {
                    client.apply_parent(id, Ref::none());
                }
            }
            Departure::Destroy(wire) => {
                let Some(&id) = guest.parked.get(&wire) else {
                    return;
                };
                let mut subtree = client
                    .world_mut()
                    .map(|w| w.d().subtree(id))
                    .unwrap_or_default();
                // A guest script may have put a still-published part under
                // this model, even after stream-out. Restore it before the
                // recursive destroy. A restored ancestor takes its own
                // descendants with it.
                let mut restored = false;
                for &child in &subtree {
                    let Some(&wire) = self.c2s.get(&child) else {
                        continue;
                    };
                    let Some(i) = mirror.dom.get_by_ref(wire) else {
                        continue;
                    };
                    let Some(&parent) = self.s2c.get(&i.parent()) else {
                        continue;
                    };
                    if client
                        .world_mut()
                        .is_some_and(|w| w.d().is_ancestor(id, child))
                    {
                        client.apply_parent_replicated(child, parent);
                        restored = true;
                    }
                }
                if restored {
                    subtree = client
                        .world_mut()
                        .map(|w| w.d().subtree(id))
                        .unwrap_or_default();
                }
                client.apply_destroy(id);
                for c in subtree {
                    if let Some((r, _)) = guest.reverse.remove(&c) {
                        guest.parked.remove(&r);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{RunMode, Side, World};

    #[test]
    fn streaming_pins_expire_only_for_published_ids_of_the_same_visit() {
        let mut host = RepMap::default();
        let wire = Ref::new();
        let transient = Ref::new();
        let state = host.host_stream.get_or_insert_with(Default::default);
        state.held.extend([(wire, 2), (transient, 2)]);
        state.pending.extend([wire, transient]);
        host.retain_published(|r| r == wire);
        assert!(!host.client_pinned(transient));
        host.release_parked(&[(wire, 1)]);
        assert!(host.client_pinned(wire));
        host.release_parked(&[(wire, 2)]);
        assert!(!host.client_pinned(wire));
    }

    #[test]
    fn streaming_guest_parks_locally_moved_members_and_reuses_the_held_copy() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let model = doc
            .dom
            .insert(ws, InstanceBuilder::new("Model").with_name("Zone"));
        let part = doc.dom.insert(model, InstanceBuilder::new("Part"));
        let child = doc.dom.insert(part, InstanceBuilder::new("Attachment"));
        let mut mirror = Document::new_place();
        let top = mirror.workspace().unwrap();
        let a = mirror
            .dom
            .insert(top, InstanceBuilder::new("Model").with_name("Zone"));
        let b = mirror.dom.insert(a, InstanceBuilder::new("Part"));
        let c = mirror.dom.insert(b, InstanceBuilder::new("Attachment"));
        let mut world = World::new(doc, RunMode::Play);
        world.side = Side::Client;
        let client = Runtime::new().unwrap();
        client.enter(world);
        client.bind_globals().unwrap();
        let mut map = RepMap::default();
        for (wire, local) in [(top, ws), (a, model), (b, part), (c, child)] {
            map.link(wire, local);
        }
        client
            .lua
            .load(
                r#"
            held = workspace.Zone.Part
            detail = held.Attachment
            held.Parent = workspace
        "#,
            )
            .exec()
            .unwrap();
        map.guest_park(&client, &[a], &[(a, 1), (b, 1), (c, 1)]);
        client
            .lua
            .load("assert(held.Parent == nil and detail.Parent == held)")
            .exec()
            .unwrap();
        apply(&mirror, &client, &mut map, vec![RepOp::Parent(a)]);
        client
            .lua
            .load("assert(workspace.Zone.Part == held and held.Attachment == detail)")
            .exec()
            .unwrap();
        let guest = map.guest_stream.as_ref().unwrap();
        assert!(guest.parked.is_empty() && guest.reverse.is_empty());
    }

    #[test]
    fn streaming_guest_preserves_active_children_when_a_parked_parent_is_destroyed() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let old = doc
            .dom
            .insert(ws, InstanceBuilder::new("Model").with_name("Old"));
        let escaped = doc
            .dom
            .insert(ws, InstanceBuilder::new("Part").with_name("Escaped"));
        let active = doc
            .dom
            .insert(ws, InstanceBuilder::new("Part").with_name("Active"));
        let mut mirror = Document::new_place();
        let top = mirror.workspace().unwrap();
        let live = mirror
            .dom
            .insert(top, InstanceBuilder::new("Part").with_name("Active"));
        let mut world = World::new(doc, RunMode::Play);
        world.side = Side::Client;
        let client = Runtime::new().unwrap();
        client.enter(world);
        client.bind_globals().unwrap();
        let (a, b) = (Ref::new(), Ref::new());
        let mut map = RepMap::default();
        for (wire, local) in [(top, ws), (a, old), (b, escaped), (live, active)] {
            map.link(wire, local);
        }
        client
            .lua
            .load("old, part = workspace.Old, workspace.Active")
            .exec()
            .unwrap();
        map.guest_park(&client, &[a], &[(a, 2), (b, 2)]);
        client.lua.load("part.Parent = old").exec().unwrap();
        map.guest_departure(&client, &mirror, Departure::Destroy(b));
        map.guest_departure(&client, &mirror, Departure::Destroy(a));
        client
            .lua
            .load("assert(workspace.Active == part and part.Parent == workspace)")
            .exec()
            .unwrap();
        assert_eq!(map.s2c.get(&live), Some(&active));
        assert_eq!(map.c2s.get(&active), Some(&live));
        let guest = map.guest_stream.as_ref().unwrap();
        assert!(guest.parked.is_empty() && guest.reverse.is_empty() && guest.collected.is_empty());
    }

    #[test]
    fn streaming_guest_collection_releases_unreferenced_subtrees_only_once() {
        let mut doc = Document::new_place();
        let root = doc.dom.insert(
            doc.workspace().unwrap(),
            InstanceBuilder::new("Model").with_name("Keep"),
        );
        let child = doc.dom.insert(root, InstanceBuilder::new("Part"));
        let mut world = World::new(doc, RunMode::Play);
        world.side = Side::Client;
        let client = Runtime::new().unwrap();
        client.enter(world);
        client.bind_globals().unwrap();
        let (a, b) = (Ref::new(), Ref::new());
        let mut map = RepMap::default();
        map.link(a, root);
        map.link(b, child);
        client
            .lua
            .load("held = workspace.Keep.Part")
            .exec()
            .unwrap();
        map.guest_park(&client, &[a], &[(a, 3), (b, 3)]);
        let mut sweep = || {
            client.dispatch();
            client.gc_collect();
            let freed = client.collect(&|id| map.client_pinned(id), 60_000);
            map.forget_collected_client(&freed);
            map.guest_collected()
        };
        assert!(sweep().is_empty());
        client
            .lua
            .load("assert(held.Parent.Parent == nil); held = nil")
            .exec()
            .unwrap();
        let mut released = sweep();
        released.extend(sweep());
        assert_eq!(released.len(), 2);
        assert!(released.contains(&(a, 3)) && released.contains(&(b, 3)));
        assert!(sweep().is_empty());
        let guest = map.guest_stream.unwrap();
        assert!(guest.parked.is_empty() && guest.reverse.is_empty());
    }
}
