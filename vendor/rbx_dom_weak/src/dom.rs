use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};

use ahash::{AHashMap, AHashSet};
use rbx_types::{Ref, UniqueId, Variant};
use ustr::{ustr, Ustr};

use crate::instance::{Instance, InstanceBuilder};
use crate::instances::Instances;

#[inline]
fn unique_id_key() -> Ustr {
    static KEY: OnceLock<Ustr> = OnceLock::new();
    *KEY.get_or_init(|| ustr("UniqueId"))
}

#[derive(Debug, Clone)]
struct WeakDomInner {
    instances: Instances,
    root_ref: Ref,
    /// (Its own `Arc`: most writes change none of them.)
    unique_ids: Arc<AHashSet<UniqueId>>,
    /// Monotonic counter bumped only when instances are removed from this DOM
    /// (`destroy`, `transfer`, or delta removal), never on `transfer_within`.
    remove_revision: u64,
}

/// Represents a DOM containing one or more Roblox instances.
///
/// Instances are described by [`Instance`] objects and have a referent, a class
/// name, a name, properties, and an ordered list of children.
///
/// When constructing instances, you'll want to create [`InstanceBuilder`]
/// objects and insert them into the tree.
///
/// Copies of a DOM share their instances until one writes to them, so cloning
/// one (e.g. handing an edit snapshot to the Play worker on the UI thread)
/// costs what it had changed itself, and a write copies the one instance it
/// changes (`instances.rs`).
#[derive(Debug, Clone)]
pub struct WeakDom {
    inner: WeakDomInner,
    // Only the snapshot source subscribes. A departure can change a sibling's
    // slot even if that sibling has no journal mark of its own.
    departures: Option<Vec<(Ref, usize)>>,
}

impl WeakDom {
    #[inline]
    fn inner_mut(&mut self) -> &mut WeakDomInner {
        &mut self.inner
    }

    /// O(1) identity check for copy-on-write DOM clones: neither has been
    /// written to since.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.inner.instances.ptr_eq(&other.inner.instances)
    }

    /// rustudio: while this DOM shares its instances with copies of it, reads
    /// also look at what it changed. Run on any thread, the result makes it a
    /// table of its own, which it goes on with from the first write or call of
    /// this after. None when it has one, or one is being made.
    pub fn own_table(&mut self) -> Option<impl FnOnce() + Send + 'static> {
        self.inner.instances.own_table()
    }

    /// Clones this DOM while omitting all descendants of top-level services
    /// whose class is in `skip_children_of_classes` (keeping the service node
    /// itself with an empty child list), and detached instances with them.
    /// Avoids handing on tens of thousands of non-rendered nodes (e.g.
    /// `CorePackages`).
    pub fn clone_skipping_children_of(&self, skip_children_of_classes: &[&str]) -> WeakDom {
        let is_skipped = |r: &Ref| {
            let service = self.get_by_ref(*r);
            service.is_some_and(|i| !i.children.is_empty() && skip_children_of_classes.contains(&i.class.as_str()))
        };
        let Some(root) = self.get_by_ref(self.root_ref()) else { return self.clone() };
        let skipped: Vec<Ref> = root.children.iter().copied().filter(is_skipped).collect();
        if skipped.is_empty() {
            return self.clone();
        }
        self.clone_without_children_of(&skipped)
    }

    /// Clones only instances reachable from `root_ref()`, omitting detached
    /// orphans (`parent == Ref::none()`) and their subtrees while keeping
    /// copy-on-write shared property maps intact.
    pub fn clone_reachable(&self) -> WeakDom {
        self.clone_without_children_of(&[])
    }

    fn clone_without_children_of(&self, emptied: &[Ref]) -> WeakDom {
        // A few instances are copied; of many, the rest is taken out of a
        // copy that shares them.
        const FEW: usize = 20_000;
        let mut kept = vec![self.root_ref()];
        let mut at = 0;
        while at < kept.len() && kept.len() <= FEW {
            if let Some(i) = self.get_by_ref(kept[at]).filter(|_| !emptied.contains(&kept[at])) {
                kept.extend_from_slice(&i.children);
            }
            at += 1;
        }
        let uid_key = unique_id_key();
        let id_of = |i: &Instance| match i.properties.get(&uid_key) {
            Some(Variant::UniqueId(id)) => Some(*id),
            _ => None,
        };
        if kept.len() <= FEW {
            let copies = kept.iter().filter_map(|r| Some((*r, self.get_by_ref(*r)?.clone())));
            let mut instances: Instances = copies.collect();
            for service in emptied {
                instances.get_mut(service).expect("its parent is kept").children.clear();
            }
            return WeakDom {
                departures: None,
                inner: WeakDomInner {
                    unique_ids: Arc::new(instances.values().filter_map(id_of).collect()),
                    instances,
                    root_ref: self.root_ref(),
                    remove_revision: self.remove_revision(),
                },
            };
        }
        let mut copy = WeakDom { departures: None, inner: self.inner.clone() };
        let instances = &mut copy.inner.instances;
        let is_orphan = |i: &&Instance| i.parent.is_none() && i.referent != self.root_ref();
        let mut gone: Vec<Ref> = self.inner.instances.values().filter(is_orphan).map(|i| i.referent).collect();
        for service in emptied {
            gone.append(&mut instances.get_mut(service).expect("a child of the root").children);
        }
        while let Some(r) = gone.pop() {
            let Some(i) = instances.remove(&r) else { continue };
            if let Some(id) = id_of(&i) {
                Arc::make_mut(&mut copy.inner.unique_ids).remove(&id);
            }
            gone.extend(i.children);
        }
        copy
    }

    /// Subscribe to changes in sibling positions. A missing batch calls for
    /// a keyframe. Bulk detaches use a full parent record instead of slots.
    pub fn take_departures(&mut self) -> Option<Vec<(Ref, usize)>> {
        self.departures.replace(Vec::new())
    }

    fn note_departure(&mut self, parent: Ref, index: usize) {
        if let Some(changes) = &mut self.departures {
            if changes.len() >= 65_536 {
                self.departures = None;
            } else {
                changes.push((parent, index));
            }
        }
    }

    /// Applies final child slots, not a replay of mutations (whose order is
    /// lost when a journal coalesces repeated moves of the same child).
    pub fn apply_child_slots(&mut self, slots: &[(Ref, usize, usize, Ref)]) {
        if slots.is_empty() {
            return;
        }
        let instances = &mut self.inner_mut().instances;
        for &(parent, len, at, child) in slots {
            let Some(p) = instances.get_mut(&parent) else { continue };
            p.children.resize(len, Ref::none());
            if at < len {
                p.children[at] = child;
                if let Some(c) = instances.get_mut(&child) {
                    c.child_index = at as u32;
                }
            }
        }
    }

    /// Supplied parents carry their full order; other changed parents receive
    /// final slots separately. Deleted roots exclude surviving descendants.
    pub fn apply_snapshot_tree(&mut self, records: AHashMap<Ref, Instance>, deleted: &[Ref]) -> Vec<Ref> {
        let uid_key = unique_id_key();
        let mut removed = AHashSet::new();
        let mut removed_refs = Vec::new();
        let mut pending = deleted.to_vec();
        while let Some(r) = pending.pop() {
            if records.contains_key(&r) || !removed.insert(r) {
                continue;
            }
            if let Some(i) = self.inner.instances.get(&r) {
                removed_refs.push(r);
                pending.extend_from_slice(&i.children);
            }
        }

        let inner = self.inner_mut();
        if !removed.is_empty() {
            inner.remove_revision = inner.remove_revision.wrapping_add(1);
        }
        for &r in removed.iter().chain(records.keys()) {
            if inner.instances.contains_key(&r) {
                let instance = inner.instances.remove(&r).unwrap();
                if let Some(Variant::UniqueId(unique_id)) = instance.properties.get(&uid_key) {
                    Arc::make_mut(&mut inner.unique_ids).remove(unique_id);
                }
            }
        }
        for (r, i) in records {
            if let Some(Variant::UniqueId(id)) = i.properties.get(&uid_key) {
                Arc::make_mut(&mut inner.unique_ids).insert(*id);
            }
            inner.instances.insert(r, i);
        }
        removed_refs
    }

    /// Construct a new `WeakDom` described by the given [`InstanceBuilder`].
    pub fn new(builder: InstanceBuilder) -> WeakDom {
        let mut dom = WeakDom {
            departures: None,
            inner: WeakDomInner {
                instances: Instances::default(),
                root_ref: builder.referent,
                unique_ids: Default::default(),
                remove_revision: 0,
            },
        };

        dom.insert(Ref::none(), builder);
        dom
    }

    /// Makes instances of one class share the property values most of them
    /// have in common (see `PropMap`): a real place's instances then hold a
    /// handful of values each instead of ~45. Nothing a caller reads
    /// changes. Only instances not sharing yet take part, so calling it
    /// again (after a load, for a copy made for Play) is cheap. Returns how
    /// many instances started sharing.
    pub fn share_properties(&mut self) -> usize {
        if !self.inner.instances.has_own_props() {
            return 0;
        }
        let mut shared = 0;
        self.inner_mut().instances.with_own_props(|own| {
            let mut by_class: ustr::UstrMap<Vec<&mut crate::props::PropMap>> = Default::default();
            for (class, props) in own {
                by_class.entry(class).or_default().push(props);
            }
            for (_, mut maps) in by_class {
                if maps.len() >= 8 {
                    crate::props::share(&mut maps);
                    shared += maps.iter().filter(|m| m.is_shared()).count();
                }
            }
        });
        shared
    }

    /// Constructs a new `WeakDom` that contains the provides `instances` with
    /// `root_ref` at the root. The `root_ref` must be included in `instances`.
    ///
    /// It is possible to make orphaned Instances using this constructor! You
    /// must ensure that all Instances are descendants of the `root_ref` to
    /// avoid this.
    ///
    /// # Panics
    ///
    /// If `root_ref` is not inside `instances`, it will cause a panic.
    ///
    /// If an Instance has a `UniqueId` property that is either duplicated in
    /// `instances` or not a `Variant::UniqueId`, this function will panic.
    #[must_use]
    pub fn from_raw(root_ref: Ref, instances: AHashMap<Ref, Instance>) -> WeakDom {
        assert!(
            instances.contains_key(&root_ref),
            "the provided `instances` map does not contain the `root_ref`"
        );
        let uid_key = unique_id_key();
        let mut unique_ids = AHashSet::with_capacity(instances.len());
        for inst in instances.values() {
            // This `if` cannot be collapsed into the match with an if guard.
            match inst.properties.get(&uid_key) {
                Some(Variant::UniqueId(id)) => {
                    if !unique_ids.insert(*id) {
                        panic!(
                            "UniqueId {} is duplicated in the provided `instances` map",
                            id
                        );
                    }
                }
                None => {}
                Some(val) => panic!(
                    "expected property UniqueId to be a UniqueId but it was instead a {:?}",
                    val.ty()
                ),
            }
        }

        let instances: Instances = instances.into_iter().collect();

        WeakDom {
            departures: None,
            inner: WeakDomInner {
                instances,
                root_ref,
                unique_ids: Arc::new(unique_ids),
                remove_revision: 0,
            },
        }
    }

    /// Monotonic counter bumped whenever an instance is removed from this DOM
    /// (`destroy`, `transfer`, or delta removal), never on `transfer_within`.
    #[inline]
    pub fn remove_revision(&self) -> u64 {
        self.inner.remove_revision
    }

    /// Reserve at least enough space for `additional` number of instances in
    /// the WeakDom.
    pub fn reserve(&mut self, additional: usize) {
        self.inner_mut().instances.reserve(additional);
    }

    /// Returns the total number of instances currently stored in the `WeakDom`
    /// (including the root instance).
    pub fn len(&self) -> usize {
        self.inner.instances.len()
    }

    /// Every instance stored, detached ones too, in no order.
    pub fn instances(&self) -> impl Iterator<Item = &Instance> {
        self.inner.instances.values()
    }

    /// Returns `true` if the `WeakDom` contains no instances.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Consumes the WeakDom, returning its underlying root ref and backing
    /// storage. This method is useful when tree-preserving operations are too
    /// slow.
    pub fn into_raw(self) -> (Ref, AHashMap<Ref, Instance>) {
        (self.inner.root_ref, self.inner.instances.into_map())
    }

    /// Returns the referent of the root instance of the `WeakDom`.
    pub fn root_ref(&self) -> Ref {
        self.inner.root_ref
    }

    /// Returns a reference to the root instance of the `WeakDom`.
    pub fn root(&self) -> &Instance {
        self.inner.instances.get(&self.inner.root_ref).unwrap()
    }

    /// Returns a _mutable_ reference to the root instance of the `WeakDom`.
    pub fn root_mut(&mut self) -> &mut Instance {
        let inner = self.inner_mut();
        let root_ref = inner.root_ref;
        inner.instances.get_mut(&root_ref).unwrap()
    }

    /// Returns a reference to an instance by referent, or `None` if it is not
    /// found.
    #[inline]
    pub fn get_by_ref(&self, referent: Ref) -> Option<&Instance> {
        self.inner.instances.get(&referent)
    }

    /// Returns a _mutable_ reference to an instance by referent, or `None` if
    /// it is not found.
    #[inline]
    pub fn get_by_ref_mut(&mut self, referent: Ref) -> Option<&mut Instance> {
        self.inner_mut().instances.get_mut(&referent)
    }

    /// Returns the [`UniqueId`] for the Instance with the provided referent, if it
    /// exists.
    pub fn get_unique_id(&self, referent: Ref) -> Option<UniqueId> {
        let inst = self.inner.instances.get(&referent)?;
        match inst.properties.get(&unique_id_key()) {
            Some(Variant::UniqueId(id)) => Some(*id),
            _ => None,
        }
    }

    /// Returns an iterator that goes through every descendant Instance of the
    /// root referent.
    ///
    /// The descendants are guaranteed to be top-down such that children come
    /// after their parents.
    #[inline]
    pub fn descendants(&self) -> WeakDomDescendants<'_> {
        self.descendants_of(self.inner.root_ref)
    }

    /// Returns an iterator that goes through the descendants of a particular
    /// [`Ref`]. The passed `Ref` *must* be a part of this `WeakDom`.
    ///
    /// ## Panics
    ///
    /// Panics if `referent` is not a member of this DOM.
    #[inline]
    pub fn descendants_of(&self, referent: Ref) -> WeakDomDescendants<'_> {
        if !self.inner.instances.contains_key(&referent) {
            panic!("the referent provided to `descendants_of` must be a part of the DOM")
        }
        WeakDomDescendants {
            dom: self,
            queue: [referent].into(),
        }
    }

    /// Returns an iterator that goes through the ancestors of a particular
    /// [`Ref`]. The passed `Ref` *must* be a part of this `WeakDom`.
    ///
    /// ## Panics
    ///
    /// Panics if `referent` is not a member of this DOM.
    #[inline]
    pub fn ancestors_of(&self, referent: Ref) -> impl Iterator<Item = &Instance> {
        let initial_instance = self.get_by_ref(referent);
        if initial_instance.is_none() {
            panic!("the referent provided to `ancestors_of` must be a part of the DOM");
        }
        std::iter::successors(initial_instance, move |&instance| {
            self.get_by_ref(instance.parent())
        })
    }

    /// Equivalent to Instance:GetFullName() from Roblox,
    /// but with a custom separator.
    ///
    /// ## Panics
    /// Panics if `subject_ref` is not a member of this DOM.
    pub fn full_path_of(&self, subject_ref: Ref, separator: &str) -> String {
        let root_ref = self.root_ref();
        let mut components: Vec<_> = self
            .ancestors_of(subject_ref)
            // Drop "DataModel" from the full name
            .filter(|instance| instance.referent() != root_ref)
            .map(|instance| instance.name.as_str())
            .collect();

        components.reverse();
        components.join(separator)
    }

    /// Insert a new instance into the DOM with the given parent. The parent is allowed to
    /// be the none Ref.
    ///
    /// ## Panics
    /// Panics if `parent_ref` is some and does not refer to an instance in the DOM.
    pub fn insert(&mut self, parent_ref: Ref, root_builder: InstanceBuilder) -> Ref {
        fn insert(
            dom: &mut WeakDom,
            builder: InstanceBuilder,
            parent: Ref,
            queue: Option<&mut VecDeque<(Ref, InstanceBuilder)>>,
        ) {
            let child_index = if parent.is_some() {
                let p = dom
                    .inner_mut()
                    .instances
                    .get_mut(&parent)
                    .unwrap_or_else(|| panic!("cannot insert into parent that does not exist"));
                let idx = p.children.len() as u32;
                p.children.push(builder.referent);
                idx
            } else {
                0
            };

            dom.inner_insert(
                builder.referent,
                Instance {
                    referent: builder.referent,
                    children: Vec::with_capacity(builder.children.len()),
                    parent,
                    child_index,
                    name: builder.name,
                    class: builder.class,
                    properties: match builder.shared {
                        None => builder.properties.into_iter().collect(),
                        Some(mut map) => {
                            map.extend(builder.properties);
                            map
                        }
                    },
                },
            );

            if let Some(queue) = queue {
                for child in builder.children {
                    queue.push_back((builder.referent, child));
                }
            }
        }

        let root_referent = root_builder.referent;

        // Fast path: if the builder does not have any children, then we don't have to
        // construct a queue to keep track of descendants for insertion, avoiding a heap
        // allocation.
        if root_builder.children.is_empty() {
            insert(self, root_builder, parent_ref, None);
        } else {
            // Rather than performing this movement recursively, we instead use a
            // queue that we load the children of each `InstanceBuilder` into.
            // Then we can just iter through that.
            let mut queue = VecDeque::with_capacity(1);
            queue.push_back((parent_ref, root_builder));

            while let Some((parent, builder)) = queue.pop_front() {
                insert(self, builder, parent, Some(&mut queue));
            }
        }

        root_referent
    }

    /// rustudio: fast leaf insertion for `Instance.new(class)` with pre-interned `class`
    /// and empty properties/children — avoids `InstanceBuilder`, `UstrMap`→`PropMap`
    /// conversion, `UniqueId` checks, and per-call ChaCha12 RNG (`Ref::new()`).
    #[inline]
    pub fn insert_leaf(&mut self, parent_ref: Ref, class: crate::Ustr, name: String) -> Ref {
        let referent = crate::next_ref();
        let inner = self.inner_mut();
        let child_index = if parent_ref.is_some() {
            let p = inner
                .instances
                .get_mut(&parent_ref)
                .unwrap_or_else(|| panic!("cannot insert into parent that does not exist"));
            let idx = p.children.len() as u32;
            p.children.push(referent);
            idx
        } else {
            0
        };
        inner.instances.insert(
            referent,
            Instance {
                referent,
                children: Vec::new(),
                parent: parent_ref,
                child_index,
                name,
                class,
                properties: crate::PropMap::default(),
            },
        );
        referent
    }

    /// rustudio: fast leaf clone for a 0-child instance with no non-null `Ref`
    /// properties. Clones `PropMap` directly (preserving COW template sharing)
    /// and skips `CloneContext`, `InstanceBuilder`, `VecDeque`, and `Ref`
    /// rewriting. Returns `None` if `referent` is missing, has children, or
    /// holds a non-null `Ref` property.
    #[inline]
    pub fn clone_leaf_within(&mut self, referent: Ref) -> Option<Ref> {
        let (class, name, properties) = {
            let inst = self.inner.instances.get(&referent)?;
            if !inst.children.is_empty() || inst.properties.has_non_none_ref() {
                return None;
            }
            (inst.class, inst.name.clone(), inst.properties.clone())
        };
        let new_ref = crate::new_ref();
        self.inner_insert(
            new_ref,
            Instance {
                referent: new_ref,
                children: Vec::new(),
                parent: Ref::none(),
                child_index: 0,
                name,
                class,
                properties,
            },
        );
        Some(new_ref)
    }

    /// Destroy the instance with the given referent.
    ///
    /// ## Panics
    /// Panics if `referent` does not refer to an instance in the DOM.
    ///
    /// Will also panic if `referent` refers to the root instance in this
    /// `WeakDom`.
    pub fn destroy(&mut self, referent: Ref) {
        if referent == self.inner.root_ref {
            panic!("cannot destroy the root instance of a WeakDom");
        }

        let (parent_ref, hint) = {
            let i = self
                .inner
                .instances
                .get(&referent)
                .unwrap_or_else(|| panic!("cannot destroy an instance that does not exist"));
            (i.parent, i.child_index)
        };

        if parent_ref.is_some() {
            let at = remove_child_indexed(&mut self.inner_mut().instances, parent_ref, referent, hint);
            self.note_departure(parent_ref, at);
        }
        let inner = self.inner_mut();
        inner.remove_revision = inner.remove_revision.wrapping_add(1);

        let uid_key = unique_id_key();
        let mut to_remove = VecDeque::new();
        to_remove.push_back(referent);

        while let Some(referent) = to_remove.pop_front() {
            let instance = inner
                .instances
                .remove(&referent)
                .unwrap_or_else(|| panic!("cannot remove an instance that does not exist"));
            if let Some(Variant::UniqueId(unique_id)) = instance.properties.get(&uid_key) {
                Arc::make_mut(&mut inner.unique_ids).remove(unique_id);
            }
            to_remove.extend(instance.children);
        }
    }

    /// rustudio: detaches every child of `referent` at once (each child's
    /// parent becomes none) and returns them in their order. O(children),
    /// where removing them one by one with `transfer_within` scans the
    /// parent's child list for each (quadratic for a 20k-part model).
    pub fn detach_children(&mut self, referent: Ref) -> Vec<Ref> {
        self.detach_children_prefix(referent, usize::MAX)
    }

    /// rustudio: detaches up to `count` leading children, preserving the
    /// order of the remaining children.
    pub fn detach_children_prefix(&mut self, referent: Ref, count: usize) -> Vec<Ref> {
        self.note_departure(referent, usize::MAX);
        let inner = self.inner_mut();
        let children = match inner.instances.get_mut(&referent) {
            Some(instance) if count >= instance.children.len() => std::mem::take(&mut instance.children),
            Some(instance) => instance.children.drain(..count).collect(),
            None => return Vec::new(),
        };
        for child in &children {
            if let Some(instance) = inner.instances.get_mut(child) {
                instance.parent = Ref::none();
            }
        }
        children
    }

    /// Detaches matching direct children in one pass, preserving sibling order.
    pub fn detach_matching_children(&mut self, parent: Ref, mut matches: impl FnMut(Ref) -> bool) {
        self.note_departure(parent, usize::MAX);
        let inner = self.inner_mut();
        let Some(instance) = inner.instances.get_mut(&parent) else {
            return;
        };
        let mut detached = Vec::new();
        instance.children.retain(|&child| {
            let remove = matches(child);
            if remove {
                detached.push(child);
            }
            !remove
        });
        for child in detached {
            inner.instances.get_mut(&child).unwrap().parent = Ref::none();
        }
    }

    /// rustudio: detaches the whole subtree under `referent` (not
    /// `referent` itself): every descendant ends with no parent and no
    /// children. Returns them in pre-order (each parent before its
    /// children, siblings in order) with each one's former parent.
    pub fn detach_descendants(&mut self, referent: Ref) -> Vec<(Ref, Ref)> {
        let mut out = Vec::new();
        let mut stack: Vec<(Ref, Ref)> = self
            .detach_children(referent)
            .into_iter()
            .rev()
            .map(|c| (c, referent))
            .collect();
        while let Some((r, parent)) = stack.pop() {
            out.push((r, parent));
            let kids = self.detach_children(r);
            stack.extend(kids.into_iter().rev().map(|c| (c, r)));
        }
        out
    }

    /// Move the instance with the given referent to a new `WeakDom`, parenting
    /// it to the given ref. To move to within the same DOM, use
    /// [`WeakDom::transfer_within`].
    ///
    /// This function would be called `move`, but that's a Rust keyword!
    ///
    /// ## Panics
    /// Panics if `referent` does not refer to an instance in `self` or if
    /// `dest_parent_ref` does not refer to an instance in `other_dom`.
    ///
    /// Will also panic if `referent` refers to the root instance in this
    /// `WeakDom`.
    pub fn transfer(&mut self, referent: Ref, dest: &mut WeakDom, dest_parent_ref: Ref) {
        if referent == self.inner.root_ref {
            panic!("cannot transfer the root instance of WeakDom");
        }

        let mut instance = self.inner_remove(referent);

        // Remove the instance being moved from its parent's list of children.
        // If we care about panic tolerance in the future, doing this first is
        // important to ensure this link is the one severed first.
        let parent_ref = instance.parent;
        let old_hint = instance.child_index;
        if parent_ref.is_some() {
            let at = remove_child_indexed(&mut self.inner_mut().instances, parent_ref, referent, old_hint);
            self.note_departure(parent_ref, at);
        }

        // We'll start tracking all of the instances that we're moving in a
        // queue. We're about to move the moving instance, so we need to do this
        // now.
        let mut to_move = VecDeque::new();
        to_move.extend(instance.children.iter().copied());

        // Instance was released.
        // Bye-bye, instance!
        instance.parent = dest_parent_ref;
        instance.child_index = 0;
        dest.inner_insert(referent, instance);

        // Transfer all of the descendants of the moving instance breadth-first.
        while let Some(referent) = to_move.pop_front() {
            let instance = self.inner_remove(referent);

            to_move.extend(instance.children.iter().copied());
            dest.inner_insert(referent, instance);
        }

        // Finally, notify the new parent instance that their adoption is
        // complete. Enjoy!
        let new_idx = {
            let dest_parent = dest.inner_mut().instances.get_mut(&dest_parent_ref).unwrap_or_else(|| {
                panic!("cannot move an instance into an instance that does not exist")
            });
            let idx = dest_parent.children.len() as u32;
            dest_parent.children.push(referent);
            idx
        };
        if let Some(inst) = dest.inner_mut().instances.get_mut(&referent) {
            inst.child_index = new_idx;
        }
    }

    /// Move the instance with the given referent to a new parent within the
    /// same `WeakDom`. To move to another DOM, use [`WeakDom::transfer`].
    /// The new parent `dest_parent_ref` is allowed to be the none Ref.
    ///
    /// This function would be called `move_within`, but `move` is a Rust
    /// keyword and consistency with `transfer` is valuable.
    ///
    /// ## Panics
    /// Panics if `referent` or `dest_parent_ref` do not refer to instances in
    /// `self`.
    ///
    /// Will also panic if `referent` refers to the root instance in this
    /// `WeakDom`.
    pub fn transfer_within(&mut self, referent: Ref, dest_parent_ref: Ref) {
        if referent == self.inner.root_ref {
            panic!("cannot transfer the root instance of WeakDom");
        }

        let inner = self.inner_mut();
        let (parent_ref, old_hint) = {
            let instance = inner
                .instances
                .get_mut(&referent)
                .unwrap_or_else(|| panic!("cannot move an instance that does not exist"));
            let p = instance.parent;
            let h = instance.child_index;
            instance.parent = dest_parent_ref;
            (p, h)
        };

        // Remove the instance's referent from its parent's list of children.
        if parent_ref.is_some() {
            let at = remove_child_indexed(&mut inner.instances, parent_ref, referent, old_hint);
            self.note_departure(parent_ref, at);
        }

        let inner = self.inner_mut();
        // Add the instance's referent to its new parent's list of children.
        let new_idx = if dest_parent_ref.is_some() {
            let dest_parent = inner
                .instances
                .get_mut(&dest_parent_ref)
                .unwrap_or_else(|| panic!("cannot move into an instance that does not exist"));
            let idx = dest_parent.children.len() as u32;
            dest_parent.children.push(referent);
            idx
        } else {
            0
        };
        if let Some(instance) = inner.instances.get_mut(&referent) {
            instance.child_index = new_idx;
        }
    }

    /// Clone the instance with the given `referent` and all its descendants
    /// (i.e. the entire subtree) into the same WeakDom.
    ///
    /// After the operation, the root of the cloned subtree has no parent.
    ///
    /// Any Ref properties that point to instances contained in the subtree are
    /// rewritten to point to the cloned instances.
    pub fn clone_within(&mut self, referent: Ref) -> Ref {
        let mut ctx = CloneContext::default();
        let root_builder = ctx.clone_ref_as_builder(self, referent);
        let root_ref = self.insert(Ref::none(), root_builder);

        while let Some((cloned_parent, uncloned_child)) = ctx.queue.pop_front() {
            let builder = ctx.clone_ref_as_builder(self, uncloned_child);
            self.insert(cloned_parent, builder);
        }

        ctx.rewrite_refs(self);
        root_ref
    }

    /// Clone the instance with the given `referent` and all its descendants (i.e. the
    /// entire subtree) into the given WeakDom.
    ///
    /// After the operation, the root of the cloned subtree has no parent.
    ///
    /// Any Ref properties that point to instances contained in the subtree are
    /// rewritten to point to the cloned instances. Any other Ref properties
    /// would be invalid  in `dest` and are thus rewritten to be `Ref::none()`
    ///
    /// This means that if you call this method on multiple different instances, Ref
    /// properties will not necessarily be preserved in the destination dom. If you're
    /// cloning multiple instances, prefer `clone_multiple_into_external` instead!
    pub fn clone_into_external(&self, referent: Ref, dest: &mut WeakDom) -> Ref {
        let mut ctx = CloneContext::default();
        let root_builder = ctx.clone_ref_as_builder(self, referent);
        let root_ref = dest.insert(Ref::none(), root_builder);

        while let Some((cloned_parent, uncloned_child)) = ctx.queue.pop_front() {
            let builder = ctx.clone_ref_as_builder(self, uncloned_child);
            dest.insert(cloned_parent, builder);
        }

        ctx.rewrite_refs(dest);
        root_ref
    }

    /// rustudio: puts a copy of `src`'s tree under `referent` below `parent_ref`,
    /// each instance keeping the referent (and so every Ref property) it has in
    /// `src`. For trees many DOMs hold a copy of: no referents to make or remap.
    ///
    /// # Panics
    /// If `parent_ref` is not here, or an instance of the tree already is.
    pub fn copy_tree_from(&mut self, src: &WeakDom, referent: Ref, parent_ref: Ref) {
        let uid_key = unique_id_key();
        let mut stack = vec![(referent, parent_ref)];
        while let Some((r, parent)) = stack.pop() {
            let Some(instance) = src.get_by_ref(r) else { continue };
            assert!(!self.inner.instances.contains_key(&r), "the tree is already in this WeakDom");
            let mut copy = instance.clone();
            copy.parent = parent;
            stack.extend(copy.children.iter().map(|&c| (c, r)));
            if copy.properties.contains_key(&uid_key) {
                self.inner_insert(r, copy);
            } else {
                self.inner_mut().instances.insert(r, copy);
            }
        }
        let parent = self
            .inner_mut()
            .instances
            .get_mut(&parent_ref)
            .expect("the parent of the copied tree must be in this WeakDom");
        let at = parent.children.len() as u32;
        parent.children.push(referent);
        if let Some(top) = self.inner_mut().instances.get_mut(&referent) {
            top.child_index = at;
        }
    }

    /// Similar to `clone_into_external`, but clones multiple subtrees all at once. This
    /// method will preserve Ref properties that point across the cloned subtrees.
    pub fn clone_multiple_into_external(&self, referents: &[Ref], dest: &mut WeakDom) -> Vec<Ref> {
        self.clone_multiple_into_external_mapped(referents, dest).0
    }

    /// Like [`WeakDom::clone_multiple_into_external`], also returning the
    /// `old_ref -> new_ref` mapping for every cloned instance.
    pub fn clone_multiple_into_external_mapped(
        &self,
        referents: &[Ref],
        dest: &mut WeakDom,
    ) -> (Vec<Ref>, AHashMap<Ref, Ref>) {
        let mut ctx = CloneContext::default();
        let mut root_refs = Vec::with_capacity(referents.len());

        for referent in referents {
            let builder = ctx.clone_ref_as_builder(self, *referent);
            root_refs.push(dest.insert(Ref::none(), builder));
        }

        while let Some((cloned_parent, uncloned_child)) = ctx.queue.pop_front() {
            let builder = ctx.clone_ref_as_builder(self, uncloned_child);
            dest.insert(cloned_parent, builder);
        }

        let map = ctx.rewrite_refs_returning_map(dest);
        (root_refs, map)
    }

    fn inner_insert(&mut self, referent: Ref, instance: Instance) {
        let uid_key = unique_id_key();
        let inner = self.inner_mut();
        let has_id = instance.properties.contains_key(&uid_key);
        inner.instances.insert(referent, instance);
        if !has_id {
            return;
        }

        // We need to ensure that the value of the Instance.UniqueId property does
        // not collide with another instance. If it does, we must regenerate
        // it. If we *don't* do this, it's possible to use WeakDom::insert to
        // insert UniqueId properties that collide with other instances in the
        // dom, violating the invariant that every UniqueId is unique.

        // Unwrap is safe because we just inserted this referent into the instance map
        let instance = inner.instances.get_mut(&referent).unwrap();
        if let Some(Variant::UniqueId(unique_id)) = instance.properties.get(&uid_key) {
            if inner.unique_ids.contains(unique_id) {
                // We found a collision! We need to replace the UniqueId property with
                // a new value.

                #[cfg(not(target_arch = "wasm32"))]
                let new_unique_id = UniqueId::now().unwrap();
                #[cfg(target_arch = "wasm32")]
                let new_unique_id = {
                    use std::sync::atomic::{AtomicU32, Ordering};
                    static COUNTER: AtomicU32 = AtomicU32::new(1);
                    loop {
                        let idx = COUNTER.fetch_add(1, Ordering::Relaxed);
                        let cand = UniqueId::new(idx, 1, 0x5253_5455_4449_4f00i64 ^ (idx as i64));
                        if !inner.unique_ids.contains(&cand) {
                            break cand;
                        }
                    }
                };

                Arc::make_mut(&mut inner.unique_ids).insert(new_unique_id);
                instance
                    .properties
                    .insert(uid_key, Variant::UniqueId(new_unique_id));
            } else {
                Arc::make_mut(&mut inner.unique_ids).insert(*unique_id);
            };
        }
    }

    fn inner_remove(&mut self, referent: Ref) -> Instance {
        let uid_key = unique_id_key();
        let inner = self.inner_mut();
        inner.remove_revision = inner.remove_revision.wrapping_add(1);
        let instance = inner
            .instances
            .remove(&referent)
            .unwrap_or_else(|| panic!("cannot remove an instance that does not exist"));

        if let Some(Variant::UniqueId(unique_id)) = instance.properties.get(&uid_key) {
            Arc::make_mut(&mut inner.unique_ids).remove(unique_id);
        }

        instance
    }
}

/// A struct for iterating through the descendants of an Instance in a
/// [`WeakDom`].
///
/// See: [`WeakDom::descendants`] and [`WeakDom::descendants_of`].
#[derive(Debug)]
pub struct WeakDomDescendants<'a> {
    dom: &'a WeakDom,
    queue: VecDeque<Ref>,
}

impl<'a> Iterator for WeakDomDescendants<'a> {
    type Item = &'a Instance;

    fn next(&mut self) -> Option<Self::Item> {
        let instance = self
            .queue
            .pop_front()
            .and_then(|r| self.dom.get_by_ref(r))?;
        self.queue.extend(instance.children());
        Some(instance)
    }
}

impl Default for WeakDom {
    fn default() -> WeakDom {
        WeakDom {
            departures: None,
            inner: WeakDomInner {
                instances: Instances::default(),
                root_ref: Ref::none(),
                unique_ids: Default::default(),
                remove_revision: 0,
            },
        }
    }
}

#[derive(Debug, Default)]
struct CloneContext {
    queue: VecDeque<(Ref, Ref)>,
    ref_rewrites: AHashMap<Ref, Ref>,
    /// Subset of cloned `new_ref`s whose properties contain at least one
    /// non-null `Variant::Ref`, so `rewrite_refs` skips the ~95% of instances
    /// that hold no `Ref` properties.
    ref_holders: Vec<Ref>,
}

impl CloneContext {
    /// On any instances cloned during the operation, rewrite any Ref properties that
    /// point to instances that were also cloned.
    fn rewrite_refs(self, dest: &mut WeakDom) {
        let _ = self.rewrite_refs_returning_map(dest);
    }

    fn rewrite_refs_returning_map(self, dest: &mut WeakDom) -> AHashMap<Ref, Ref> {
        if self.ref_holders.is_empty() {
            return self.ref_rewrites;
        }
        let mut existing_dest_refs = AHashSet::new();

        for &new_ref in &self.ref_holders {
            let instance = dest
                .get_by_ref(new_ref)
                .expect("Cannot rewrite refs on an instance that does not exist");

            for prop_value in instance.properties.values() {
                if let Variant::Ref(value) = prop_value {
                    if value.is_some() && dest.inner.instances.contains_key(value) {
                        existing_dest_refs.insert(*value);
                    }
                }
            }
        }

        let inner = dest.inner_mut();
        for &new_ref in &self.ref_holders {
            let instance = inner
                .instances
                .get_mut(&new_ref)
                .expect("Cannot rewrite refs on an instance that does not exist");

            // (collected, then set one by one: walking the values mutably
            // would end the map's sharing of its class's common values)
            let mut changes = Vec::new();
            for (name, prop_value) in instance.properties.iter() {
                if let Variant::Ref(original_ref) = prop_value {
                    if let Some(new_ref) = self.ref_rewrites.get(original_ref) {
                        // If the ref points to an instance contained within the
                        // cloned subtree, rewrite it as the corresponding new ref
                        changes.push((*name, *new_ref));
                    } else if !existing_dest_refs.contains(original_ref) && original_ref.is_some() {
                        // If the ref points to an instance that does not exist
                        // in the destination WeakDom, rewrite it as none
                        changes.push((*name, Ref::none()));
                    }
                }
            }
            for (name, value) in changes {
                instance.properties.insert(name, Variant::Ref(value));
            }
        }
        self.ref_rewrites
    }

    /// Clone the instance with the given `referent` and `source` WeakDom into a new
    /// InstanceBuilder, and record the mapping of the original referent to the new
    /// referent.
    ///
    /// This method only clones the instance's class name, name, and properties; it
    /// does not clone any children.
    fn clone_ref_as_builder(&mut self, source: &WeakDom, original_ref: Ref) -> InstanceBuilder {
        let instance = source
            .get_by_ref(original_ref)
            .expect("Cannot clone an instance that does not exist");

        let has_ref = instance.properties.has_non_none_ref();
        let builder = InstanceBuilder::new(instance.class)
            .with_name(instance.name.to_string())
            .with_prop_map(instance.properties.clone());

        let new_ref = builder.referent;
        if has_ref {
            self.ref_holders.push(new_ref);
        }

        for uncloned_child in instance.children.iter() {
            self.queue.push_back((new_ref, *uncloned_child))
        }

        self.ref_rewrites.insert(original_ref, new_ref);
        builder
    }
}

#[cfg(test)]
mod test {
    use super::*;

    use crate::DomViewer;
    use rbx_types::{UniqueId, Variant};

    #[test]
    fn transfer() {
        let target = InstanceBuilder::new("Folder")
            .with_name("Target")
            .with_child(InstanceBuilder::new("Part").with_name("Some Child"));
        let target_ref = target.referent;

        let mut source = WeakDom::new(InstanceBuilder::new("Folder").with_child(target));
        let mut dest = WeakDom::new(InstanceBuilder::new("DataModel"));

        let mut viewer = DomViewer::new();

        // This snapshot should contain Target and Some Child
        insta::assert_yaml_snapshot!(viewer.view_children(&source));

        let dest_root = dest.root_ref();
        source.transfer(target_ref, &mut dest, dest_root);

        // This snapshot should be empty
        insta::assert_yaml_snapshot!(viewer.view_children(&source));

        // This snapshot should be exactly the same as the first snapshot,
        // containing Target and Child.
        insta::assert_yaml_snapshot!(viewer.view_children(&dest));
    }

    #[test]
    fn transfer_within() {
        let subject = InstanceBuilder::new("Folder")
            .with_name("Root")
            .with_child(InstanceBuilder::new("SpawnLocation"));
        let subject_ref = subject.referent;

        let source_parent = InstanceBuilder::new("Folder")
            .with_name("Source")
            .with_child(subject);

        let dest_parent = InstanceBuilder::new("Folder").with_name("Dest");
        let dest_parent_ref = dest_parent.referent;

        let mut dom = WeakDom::new(
            InstanceBuilder::new("Folder")
                .with_child(source_parent)
                .with_child(dest_parent),
        );

        let mut viewer = DomViewer::new();

        // This snapshot should have Root and SpawnLocation contained in Source.
        insta::assert_yaml_snapshot!(viewer.view_children(&dom));

        dom.transfer_within(subject_ref, dest_parent_ref);

        // This snapshot should have Root and SpawnLocation contained in Dest.
        insta::assert_yaml_snapshot!(viewer.view_children(&dom));
    }

    #[test]
    fn clone_within() {
        let mut child1 = InstanceBuilder::new("Part").with_name("Child1");
        let child1_ref = child1.referent;

        let mut dom = {
            let root = InstanceBuilder::new("Folder").with_name("Root");
            let mut child2 = InstanceBuilder::new("Part").with_name("Child2");

            child1 = child1.with_property("RefProp", root.referent);
            child2 = child2.with_property("RefProp", child1.referent);

            WeakDom::new(root.with_child(child1.with_child(child2)))
        };

        let cloned_child1_ref = dom.clone_within(child1_ref);

        assert!(
            dom.get_by_ref(cloned_child1_ref).unwrap().parent.is_none(),
            "parent of cloned subtree root should be none directly after a clone"
        );

        let root = dom.root_ref();
        dom.transfer_within(cloned_child1_ref, root);

        // This snapshot should have a clone of the Child1 subtree under the
        // root Folder, with Child2's ref property pointing to the cloned
        // Child1, and Child1's ref property pointing to the root Folder.
        let mut viewer = DomViewer::new();
        insta::assert_yaml_snapshot!(viewer.view(&dom));
    }

    #[test]
    fn clone_into_external() {
        let dom = {
            let mut child1 = InstanceBuilder::new("Part").with_name("Child1");
            let mut child2 = InstanceBuilder::new("Part").with_name("Child2");
            let mut child3 = InstanceBuilder::new("Part").with_name("Child3");

            child1 = child1.with_property("RefProp", child2.referent);
            child2 = child2.with_property("RefProp", child1.referent);
            child3 = child3.with_property("RefProp", Ref::new());

            WeakDom::new(
                InstanceBuilder::new("Folder")
                    .with_name("Root")
                    .with_children([child1, child2, child3]),
            )
        };

        let mut other_dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let cloned_root = dom.clone_into_external(dom.root_ref(), &mut other_dom);

        assert!(
            other_dom.get_by_ref(cloned_root).unwrap().parent.is_none(),
            "parent of cloned subtree root should be none directly after a clone"
        );

        let other_root = other_dom.root_ref();
        other_dom.transfer_within(cloned_root, other_root);

        let mut viewer = DomViewer::new();

        // This snapshot is here just to show that the ref props are rewritten after being
        // cloned into the other dom. It should contain a Folder at the root with the three
        // Parts as children
        insta::assert_yaml_snapshot!(viewer.view(&dom));

        // This snapshot should have a clone of the root Folder under the other
        // dom's DataModel, with Child1's and Child2's ref properties rewritten to point
        // to the newly cloned instances, and Child3's ref property rewritten to none.
        insta::assert_yaml_snapshot!(viewer.view(&other_dom));
    }

    #[test]
    fn clone_multiple_into_external() {
        let dom = {
            let mut child1 = InstanceBuilder::new("Part").with_name("Child1");
            let mut child2 = InstanceBuilder::new("Part").with_name("Child2");

            child1 = child1.with_property("RefProp", child2.referent);
            child2 = child2.with_property("RefProp", child1.referent);

            WeakDom::new(
                InstanceBuilder::new("Folder")
                    .with_name("Root")
                    .with_children([child1, child2]),
            )
        };

        let mut other_dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let cloned = dom.clone_multiple_into_external(dom.root().children(), &mut other_dom);

        assert!(
            other_dom.get_by_ref(cloned[0]).unwrap().parent.is_none(),
            "parent of cloned subtree root should be none directly after a clone"
        );

        assert!(
            other_dom.get_by_ref(cloned[1]).unwrap().parent.is_none(),
            "parent of cloned subtree root should be none directly after a clone"
        );

        let other_root = other_dom.root_ref();
        other_dom.transfer_within(cloned[0], other_root);
        other_dom.transfer_within(cloned[1], other_root);

        let mut viewer = DomViewer::new();

        // This snapshot should contain Child1 and Child2, with Child1's and Child2's ref
        // properties rewritten to point to the newly cloned instances
        insta::assert_yaml_snapshot!(viewer.view(&other_dom));
    }

    #[test]
    fn large_depth_tree() {
        // We've had issues with stack overflows when creating WeakDoms with
        // particularly deep trees, so this test is simply to ensure that does
        // not happen. `i16::MAX` is arbitrary but very large for recursion.
        const N: usize = i16::MAX as usize;

        let mut refs = Vec::with_capacity(N + 1);
        let mut base = InstanceBuilder::new("Folder");
        refs.push(base.referent());
        for _ in 0..N {
            base = InstanceBuilder::new("Folder").with_child(base);
            refs.push(base.referent());
        }
        let _ = WeakDom::new(base);
    }

    #[test]
    fn unique_id_collision_weakdom_new() {
        let unique_id: UniqueId = UniqueId::now().unwrap();
        let builder =
            InstanceBuilder::new("Folder").with_property("UniqueId", Variant::UniqueId(unique_id));

        // Should avoid a collision even if dom was created from a builder containing a
        // UniqueId prop at the root
        let mut dom = WeakDom::new(builder);

        // Try to make a collision!
        let child_ref = dom.insert(
            dom.root_ref(),
            InstanceBuilder::new("Folder").with_property("UniqueId", Variant::UniqueId(unique_id)),
        );

        let child = dom.get_by_ref(child_ref).unwrap();
        if let Some(Variant::UniqueId(actual_unique_id)) = child.properties.get(&ustr("UniqueId")) {
            assert_ne!(
                unique_id,
                *actual_unique_id,
                "child should have a different UniqueId than the root ({unique_id}), but it was the same."
            )
        } else {
            panic!("UniqueId property must exist and contain a Variant::UniqueId")
        };
    }

    #[test]
    fn unique_id_collision() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let unique_id: UniqueId = UniqueId::now().unwrap();
        let parent_ref = dom.insert(
            dom.root_ref(),
            InstanceBuilder::new("Folder").with_property("UniqueId", Variant::UniqueId(unique_id)),
        );

        // Try to make a collision!
        let child_ref = dom.insert(
            parent_ref,
            InstanceBuilder::new("Folder").with_property("UniqueId", Variant::UniqueId(unique_id)),
        );

        let child = dom.get_by_ref(child_ref).unwrap();
        if let Some(Variant::UniqueId(actual_unique_id)) = child.properties.get(&ustr("UniqueId")) {
            assert_ne!(
                unique_id,
                *actual_unique_id,
                "child should have a different UniqueId than the parent ({unique_id}), but it was the same."
            )
        } else {
            panic!("UniqueId property must exist and contain a Variant::UniqueId")
        }
    }

    #[test]
    fn unique_id_no_collision() {
        let unique_id = UniqueId::now().unwrap();
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));

        let child_ref = dom.insert(
            dom.root_ref(),
            InstanceBuilder::new("Folder").with_property("UniqueId", Variant::UniqueId(unique_id)),
        );

        let child = dom.get_by_ref(child_ref).unwrap();
        if let Some(Variant::UniqueId(actual_unique_id)) = child.properties.get(&ustr("UniqueId")) {
            assert_eq!(
                unique_id,
                *actual_unique_id,
                "if there is no collision, UniqueId should remain the same after passing it to WeakDom::insert."
            )
        } else {
            panic!("UniqueId property must exist and contain a Variant::UniqueId")
        };
    }

    #[test]
    fn unique_id_collision_transfer() {
        let unique_id = UniqueId::now().unwrap();
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let mut other_dom = WeakDom::new(InstanceBuilder::new("DataModel"));

        let folder_ref = dom.insert(
            dom.root_ref(),
            InstanceBuilder::new("Folder").with_property("UniqueId", Variant::UniqueId(unique_id)),
        );

        other_dom.insert(
            other_dom.root_ref(),
            InstanceBuilder::new("Folder").with_property("UniqueId", Variant::UniqueId(unique_id)),
        );

        let other_root_ref = other_dom.root_ref();
        dom.transfer(folder_ref, &mut other_dom, other_root_ref);

        let folder = other_dom.get_by_ref(folder_ref).unwrap();
        if let Some(Variant::UniqueId(actual_unique_id)) = folder.properties.get(&ustr("UniqueId"))
        {
            assert_ne!(
                unique_id, *actual_unique_id,
                "WeakDom::transfer caused a UniqueId collision."
            )
        } else {
            panic!("UniqueId property must exist and contain a Variant::UniqueId")
        };
    }

    #[test]
    fn descendants() {
        let mut dom = WeakDom::new(InstanceBuilder::new("ROOT"));

        let child_1 = dom.insert(dom.root_ref(), InstanceBuilder::new("Folder"));
        let sibling_1 = dom.insert(child_1, InstanceBuilder::new("Folder"));
        let child_2 = dom.insert(dom.root_ref(), InstanceBuilder::new("Folder"));
        let sibling_2 = dom.insert(child_1, InstanceBuilder::new("Folder"));

        let mut descendants = dom.descendants();
        assert_eq!(descendants.next().unwrap().referent(), dom.root_ref());
        assert_eq!(descendants.next().unwrap().referent(), child_1);
        assert_eq!(descendants.next().unwrap().referent(), child_2);
        assert_eq!(descendants.next().unwrap().referent(), sibling_1);
        assert_eq!(descendants.next().unwrap().referent(), sibling_2);
        assert!(descendants.next().is_none());

        let mut descendants_2 = dom.descendants_of(child_1);
        assert_eq!(descendants_2.next().unwrap().referent(), child_1);
        assert_eq!(descendants_2.next().unwrap().referent(), sibling_1);
        assert_eq!(descendants_2.next().unwrap().referent(), sibling_2);
        assert!(descendants_2.next().is_none());
    }

    #[test]
    fn full_name() {
        let root = InstanceBuilder::new("DataModel");
        let root_ref = root.referent();
        let mut dom = WeakDom::new(root);
        let child_1 = dom.insert(root_ref, InstanceBuilder::new("Workspace"));
        let child_2 = dom.insert(child_1, InstanceBuilder::new("Part"));
        let child_3 = dom.insert(child_2, InstanceBuilder::new("Texture"));

        assert_eq!(dom.full_path_of(child_3, "."), "Workspace.Part.Texture");
    }

    #[test]
    fn from_raw() {
        let mut dom = WeakDom::new(InstanceBuilder::new("ROOT"));

        let parent = dom.insert(dom.root_ref(), InstanceBuilder::new("Folder"));
        let child_1 = dom.insert(
            parent,
            InstanceBuilder::new("ObjectValue").with_property("Value", parent),
        );
        let child_2 = dom.insert(
            parent,
            InstanceBuilder::new("ObjectValue").with_property("Value", child_1),
        );

        let (old_root, tree) = dom.into_raw();
        let dom = WeakDom::from_raw(parent, tree);

        assert!(
            dom.get_by_ref(old_root).is_some(),
            "old root was not preserved in `tree` map"
        );
        assert_eq!(
            dom.root_ref(),
            parent,
            "new root was not respected by from_raw"
        );
        assert_eq!(
            dom.root().children()[0],
            child_1,
            "new root's children do not match their refs from old dom"
        );
        assert_eq!(
            dom.root().children()[1],
            child_2,
            "new root's children do not match their refs from old dom"
        );

        let Variant::Ref(child_1_value) = dom
            .get_by_ref(child_1)
            .unwrap()
            .properties
            .get(&ustr("Value"))
            .unwrap()
        else {
            panic!("child_1.Value was not a Ref. How did this happen?")
        };
        let Variant::Ref(child_2_value) = dom
            .get_by_ref(child_2)
            .unwrap()
            .properties
            .get(&ustr("Value"))
            .unwrap()
        else {
            panic!("child_1.Value was not a Ref. How did this happen?")
        };

        assert_eq!(
            *child_1_value, parent,
            "value of ref property was not preserved in new dom"
        );
        assert_eq!(
            *child_2_value, child_1,
            "value of ref property was not preserved in new dom"
        );
    }

    #[test]
    #[should_panic = "UniqueId 123456789abcdef09abcdef012345678 is duplicated in the provided `instances` map"]
    fn from_raw_duplicate_unique_id() {
        let mut dom = WeakDom::new(InstanceBuilder::new("ROOT"));

        let inst_ref_1 = dom.insert(dom.root_ref(), InstanceBuilder::new("Folder"));
        let inst_ref_2 = dom.insert(dom.root_ref(), InstanceBuilder::new("Folder"));
        let (root, mut tree) = dom.into_raw();

        // Deterministic for the panic above
        let id = UniqueId::new(0x1234_5678, 0x9abc_def0, 0x1234_5678_9abc_def0);
        tree.get_mut(&inst_ref_1)
            .unwrap()
            .properties
            .insert(ustr("UniqueId"), id.into());
        tree.get_mut(&inst_ref_2)
            .unwrap()
            .properties
            .insert(ustr("UniqueId"), id.into());

        let _ = WeakDom::from_raw(root, tree);
    }

    #[test]
    fn from_raw_normal_unique_id() {
        let mut dom = WeakDom::new(InstanceBuilder::new("ROOT"));

        let inst_ref_1 = dom.insert(dom.root_ref(), InstanceBuilder::new("Folder"));
        let inst_ref_2 = dom.insert(dom.root_ref(), InstanceBuilder::new("Folder"));
        let (root, mut tree) = dom.into_raw();

        tree.get_mut(&inst_ref_1)
            .unwrap()
            .properties
            .insert(ustr("UniqueId"), UniqueId::now().unwrap().into());
        tree.get_mut(&inst_ref_2)
            .unwrap()
            .properties
            .insert(ustr("UniqueId"), UniqueId::now().unwrap().into());

        let _ = WeakDom::from_raw(root, tree);
    }

    #[test]
    fn clone_reachable_omits_detached_orphans() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let live_uid = UniqueId::now().unwrap();
        let orphan_uid = UniqueId::now().unwrap();
        let ws = dom.insert(
            root,
            InstanceBuilder::new("Workspace").with_property("UniqueId", live_uid),
        );
        let child = dom.insert(ws, InstanceBuilder::new("Part").with_name("Live"));
        let orphan = dom.insert(
            ws,
            InstanceBuilder::new("Model")
                .with_name("Detached")
                .with_property("UniqueId", orphan_uid),
        );
        let orphan_child = dom.insert(orphan, InstanceBuilder::new("Part").with_name("DetachedLeaf"));
        dom.transfer_within(orphan, Ref::none());

        assert_eq!(dom.len(), 5);
        dom.share_properties();
        let cloned = dom.clone_reachable();

        assert_eq!(cloned.len(), 3);
        assert!(cloned.get_by_ref(root).is_some());
        assert!(cloned.get_by_ref(ws).is_some());
        assert!(cloned.get_by_ref(child).is_some());
        assert!(cloned.get_by_ref(orphan).is_none());
        assert!(cloned.get_by_ref(orphan_child).is_none());
        assert_eq!(cloned.get_unique_id(ws), Some(live_uid));
        assert!(cloned.get_unique_id(orphan).is_none());
        // Original DOM keeps its detached subtree intact.
        assert_eq!(dom.len(), 5);
        assert!(dom.get_by_ref(orphan).is_some());
    }
}

/// Refreshes `child_index` hints for a small parent (`<= 20` children) after a
/// shift-removing operation.
fn refresh_child_indices(instances: &mut Instances, parent_ref: Ref) {
    let mut buf = [Ref::none(); 20];
    let n = {
        let Some(p) = instances.get(&parent_ref) else { return };
        if p.children.len() > 20 {
            return;
        }
        let n = p.children.len();
        buf[..n].copy_from_slice(&p.children);
        n
    };
    for (idx, &r) in buf[..n].iter().enumerate() {
        if let Some(inst) = instances.get_mut(&r) {
            inst.child_index = idx as u32;
        }
    }
}

/// rustudio: removes `referent` from `parent_ref`'s child list matching Roblox's
/// container behavior: when the parent has more than 20 children, swap-remove
/// puts the last child into the removed slot; at 20 or fewer children,
/// shift-remove preserves order. Uses `hint` (`Instance::child_index`) for O(1)
/// lookup on large containers, verifying before removal and falling back to a
/// reverse linear scan if stale.
fn remove_child_indexed(instances: &mut Instances, parent_ref: Ref, referent: Ref, hint: u32) -> usize {
    let (swapped, changed) = {
        let Some(parent) = instances.get_mut(&parent_ref) else { return usize::MAX };
        let i = if parent.children.get(hint as usize) == Some(&referent) {
            hint as usize
        } else if let Some(pos) = parent.children.iter().rposition(|&child| child == referent) {
            pos
        } else {
            return usize::MAX;
        };
        if parent.children.len() > 20 {
            parent.children.swap_remove(i);
            (parent.children.get(i).copied().map(|r| (r, i as u32)), i)
        } else {
            parent.children.remove(i);
            (None, usize::MAX)
        }
    };
    if let Some((r, new_idx)) = swapped {
        if let Some(inst) = instances.get_mut(&r) {
            inst.child_index = new_idx;
        }
    } else if changed == usize::MAX {
        refresh_child_indices(instances, parent_ref);
    }
    changed
}
