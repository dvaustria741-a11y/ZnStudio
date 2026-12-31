# rbx_dom_weak 4.2.0, patched for rustudio

Vendored from crates.io (`rbx_dom_weak` 4.2.0, part of
[rbx-dom](https://github.com/rojo-rbx/rbx-dom), MIT; `LICENSE.txt` is
upstream's licence). Used through `[patch.crates-io]` in the root
`Cargo.toml`.

Changes, in `src/dom.rs`, `src/instance.rs`, `src/lib.rs`, and `src/props.rs` (marked `rustudio:`):

- `WeakDom::detach_children(referent)`: detaches every child of an
  instance at once (each child's parent becomes none) and returns them in
  order, in O(children).
- `WeakDom::detach_descendants(referent)`: detaches a whole subtree,
  returning every descendant (pre-order) with its former parent.
- `WeakDom::len()` / `WeakDom::is_empty()`: expose instance count for
  pre-sizing replication/cloning maps.
- `remove_child`: the places that took one child out of its parent's child
  list (`retain` over the whole list) now search from the end and remove
  just that entry.
- `PropTemplate`, `InstanceBuilder::attach_shared_template`, and COW
  `PropMap` (`Arc<OwnProps>` + `Arc<Template>`): share class-level property
  defaults and copy-on-write per-instance overrides so binary deserialization,
  Play/replication DOM clones, and heavy-blob spill/restore avoid duplicating
  property storage for unmodified instances.
- Copy-on-write delta instance storage (`src/instances.rs`): clones share one
  `Arc` table and keep only mutated/inserted/removed entries in a small side
  map, so the first write to a Play copy copies only the touched instances
  rather than all instances in the place. `WeakDom::own_table` has another
  thread make a copy a table of its own, for one that is read for long.
- `WeakDom::copy_tree_from`: copies a subtree keeping its referents, so a
  cached CoreScripts patch installs without decoding again.
- `WeakDom::instances` and `WeakDom::find` / `find_classes` (`src/find.rs`):
  linear scan over stored instances with tree-order sorting for sparse
  startup queries on large places.

Why: `Instance:Destroy()` and `ClearAllChildren()` on large models
(tens of thousands of parts) removed children one at a time, scanning the
parent's child list for each, which is quadratic. COW `PropMap` and
`PropTemplate` pair with `vendor/rbx_binary` to eliminate multi-GB memory
spikes when loading and Play-cloning 1M+ instance places.
