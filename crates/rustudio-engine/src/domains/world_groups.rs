//! Collision group registries and API for `PhysicsService` and `WorldRoot`
//! (`Workspace` + per-`WorldModel` registries).
//!
//! Adapted from `roblox-engine-emulator` (`src/services/physics.rs`) to match
//! Roblox's exact argument evaluation order, type casting, signed 32-bit
//! collision masks, slot reuse, client/server guards, and per-`WorldModel`
//! registries, while keeping `world(lua).groups` synchronized for physics and
//! spatial queries.

use std::collections::HashMap;

use mlua::{Lua, MultiValue, Value};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::ustr;
use rustudio_core::collision_groups::{DEFAULT, MAX_GROUPS, MAX_NAME_LEN};
use rustudio_core::doc;

use crate::runtime::*;
use crate::runtime::ext::{cast_bytes_param, cast_type_name};

use super::util::{none, one};

#[derive(Clone)]
struct Registry {
    names: [Option<Vec<u8>>; MAX_GROUPS],
    masks: [u32; MAX_GROUPS],
}

impl Registry {
    fn new() -> Self {
        let mut names: [Option<Vec<u8>>; MAX_GROUPS] = std::array::from_fn(|_| None);
        names[0] = Some(DEFAULT.as_bytes().to_vec());
        Self { names, masks: [u32::MAX; MAX_GROUPS] }
    }

    fn id(&self, name: &[u8]) -> Option<usize> {
        self.names.iter().position(|n| n.as_deref() == Some(name))
    }

    fn full(&self) -> bool {
        self.names.iter().all(Option::is_some)
    }

    fn add(&mut self, name: &[u8]) -> usize {
        let id = self.names.iter().position(Option::is_none).expect("free collision group slot");
        self.names[id] = Some(name.to_vec());
        self.masks[id] = u32::MAX;
        id
    }

    fn remove(&mut self, id: usize) {
        self.names[id] = None;
        for m in &mut self.masks {
            *m |= 1u32 << id;
        }
    }

    fn set_collidable(&mut self, a: usize, b: usize, on: bool) {
        if on {
            self.masks[a] |= 1u32 << b;
            self.masks[b] |= 1u32 << a;
        } else {
            self.masks[a] &= !(1u32 << b);
            self.masks[b] &= !(1u32 << a);
        }
    }

    fn list(&self, lua: &Lua, with_id: bool) -> mlua::Result<mlua::Table> {
        let list = lua.create_table()?;
        for (id, name) in self.names.iter().enumerate() {
            let Some(name) = name else { continue };
            let entry = lua.create_table_with_capacity(0, 3)?;
            if with_id {
                entry.raw_set("id", id as f64)?;
            }
            entry.raw_set("mask", self.masks[id] as i32 as f64)?;
            entry.raw_set("name", lua.create_string(name)?)?;
            list.raw_push(entry)?;
        }
        Ok(list)
    }

    /// Encode this registry in Roblox's `CollisionGroupData` binary format (version 1).
    fn encode_data(&self) -> Vec<u8> {
        let count = self.names.iter().filter(|n| n.is_some()).count();
        let mut buf = Vec::with_capacity(2 + count * 16);
        buf.push(1u8);
        buf.push(count as u8);
        for (id, name) in self.names.iter().enumerate() {
            let Some(name) = name else { continue };
            buf.push(id as u8);
            buf.push(4u8);
            buf.extend_from_slice(&self.masks[id].to_le_bytes());
            let len = name.len().min(255);
            buf.push(len as u8);
            buf.extend_from_slice(&name[..len]);
        }
        buf
    }

    /// Build a registry from a `CollisionGroups` instance.
    fn from_cg(cg: &rustudio_core::collision_groups::CollisionGroups) -> Self {
        let mut reg = Self::new();
        let names = cg.names().to_vec();
        for (id, n) in names.iter().enumerate() {
            if id >= MAX_GROUPS || n.is_empty() {
                continue;
            }
            reg.names[id] = Some(n.as_bytes().to_vec());
            let (_, mask) = cg.bits(n);
            let mut full_mask = u32::MAX;
            for (other_id, other) in names.iter().enumerate() {
                if other_id < MAX_GROUPS && !other.is_empty() && (mask & (1u32 << other_id)) == 0 {
                    full_mask &= !(1u32 << other_id);
                }
            }
            reg.masks[id] = full_mask;
        }
        reg
    }

    /// Decode a registry from `CollisionGroupData` binary bytes.
    fn decode_data(bytes: &[u8]) -> Option<Self> {
        let mut cg = rustudio_core::collision_groups::CollisionGroups::default();
        cg.load_data(bytes);
        Some(Self::from_cg(&cg))
    }

    /// Synchronize shared `rustudio_core::collision_groups::CollisionGroups`
    /// from this registry so physics and spatial queries observe the latest
    /// registered groups and masks.
    fn sync_to_core(&self, lua: &Lua) -> mlua::Result<()> {
        let shared = world(lua)?.groups.clone();
        let mut cg = shared.lock().map_err(|_| rt_err("collision groups poisoned"))?;
        let buf = self.encode_data();
        cg.load_data(&buf);
        Ok(())
    }

    /// Seed from `world(lua).groups` on first access so place-loaded
    /// `Workspace.CollisionGroupData` is preserved.
    fn from_core(lua: &Lua) -> mlua::Result<Self> {
        let shared = world(lua)?.groups.clone();
        let cg = shared.lock().map_err(|_| rt_err("collision groups poisoned"))?;
        Ok(Self::from_cg(&cg))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    Shared,
    Model(Ref),
}

pub struct GroupState {
    last_root: Option<Ref>,
    shared: Option<Registry>,
    /// The session table's `version` `shared` was read at (a client's
    /// follows the server's registrations, renames and removals).
    shared_version: u64,
    models: HashMap<Ref, Registry>,
    default_reg: Registry,
    warned_deprecated: u8,
    warned_models: std::collections::HashSet<Ref>,
}

impl Default for GroupState {
    fn default() -> Self {
        Self {
            last_root: None,
            shared: None,
            shared_version: 0,
            models: HashMap::new(),
            default_reg: Registry::new(),
            warned_deprecated: 0,
            warned_models: std::collections::HashSet::new(),
        }
    }
}

const WARN_CREATE: u8 = 1;
const WARN_GET_NAME: u8 = 2;
const WARN_SET_PART: u8 = 4;

/// Adapted from `roblox-engine-emulator` (`src/services/physics.rs`):
/// warning emitted once per WorldModel on its first collision-group call
/// while `UseWorkspaceCollisionGroups` is true.
const OWN_GROUPS_UNUSED: &str = "UseWorkspaceCollisionGroups is true, so this WorldModel's own collision groups are not the ones used for its simulation. If you meant to access or change the simulated groups, set UseWorkspaceCollisionGroups to false or edit them on the Workspace.";

fn warn_once(lua: &Lua, bit: u8, method: &str, replacement: &str) -> mlua::Result<()> {
    let mut st = lua.app_data_mut::<GroupState>().ok_or_else(|| rt_err("world group state missing"))?;
    if st.warned_deprecated & bit != 0 {
        return Ok(());
    }
    st.warned_deprecated |= bit;
    drop(st);
    let msg = if replacement.is_empty() {
        format!("{method} is deprecated. More info: https://devforum.roblox.com/t/updates-to-collision-groups/1990215")
    } else {
        format!("{method} is deprecated, please use {replacement} instead. More info: https://devforum.roblox.com/t/updates-to-collision-groups/1990215")
    };
    world(lua)?.output.push((rustudio_core::log::Level::Warn, msg));
    Ok(())
}

fn warn_unused_world_groups(lua: &Lua, owner: Owner) -> mlua::Result<()> {
    let Owner::Model(id) = owner else {
        return Ok(());
    };
    let full = {
        let w = world(lua)?;
        let d = w.d();
        if !matches!(d.prop(id, "UseWorkspaceCollisionGroups"), Some(Variant::Bool(true))) {
            return Ok(());
        }
        let root = d.dom.root_ref();
        let mut names = Vec::new();
        let mut cur = id;
        while cur.is_some() && cur != root {
            let Some(inst) = d.dom.get_by_ref(cur) else { break };
            names.push(inst.name.clone());
            cur = inst.parent();
        }
        names.reverse();
        names.join(".")
    };
    {
        let mut st = lua.app_data_mut::<GroupState>().ok_or_else(|| rt_err("world group state missing"))?;
        if !st.warned_models.insert(id) {
            return Ok(());
        }
    }
    world(lua)?.output.push((
        rustudio_core::log::Level::Warn,
        format!("{full}: {OWN_GROUPS_UNUSED}"),
    ));
    Ok(())
}

/// The world of what is under `node` (a part's parent): the nearest
/// WorldRoot at or above it, the Workspace, or a WorldModel while it is in
/// the DataModel. None elsewhere (REE services/physics.rs `world_at`).
fn world_at(d: &rustudio_core::doc::Document, node: Ref) -> Option<Owner> {
    let ws = d.workspace();
    let mut at = node;
    while at.is_some() {
        if Some(at) == ws {
            return Some(Owner::Shared);
        }
        let i = d.dom.get_by_ref(at)?;
        if i.class == "WorldModel" {
            return d.is_ancestor(d.dom.root_ref(), at).then_some(Owner::Model(at));
        }
        if doc::is_a(&i.class, "WorldRoot") {
            return None;
        }
        at = i.parent();
    }
    None
}

/// The registry a world's parts take their ids from: a WorldModel with
/// UseWorkspaceCollisionGroups true uses the DataModel's.
fn used(d: &rustudio_core::doc::Document, world: Owner) -> Owner {
    match world {
        Owner::Model(m) if matches!(d.prop(m, "UseWorkspaceCollisionGroups"), Some(Variant::Bool(true))) => Owner::Shared,
        world => world,
    }
}

/// The id `part`'s group name has in `registry`'s groups, -1 for one not
/// registered there.
fn id_in(lua: &Lua, registry: Owner, part: Ref) -> mlua::Result<i32> {
    let group = match world(lua)?.d().prop(part, "CollisionGroup") {
        Some(Variant::String(s)) => s.into_bytes(),
        Some(Variant::BinaryString(b)) => AsRef::<[u8]>::as_ref(&b).to_vec(),
        _ => DEFAULT.as_bytes().to_vec(),
    };
    read_reg(lua, registry, |r| r.id(&group).map_or(-1, |id| id as i32))
}

/// `part` takes the id its name has in `registry`: as a write does (Changed
/// fires when it differs), or `quiet`ly.
fn resolve(lua: &Lua, registry: Owner, part: Ref, quiet: bool) -> mlua::Result<()> {
    let id = id_in(lua, registry, part)?;
    let mut w = world(lua)?;
    if matches!(w.d().prop(part, "CollisionGroupId"), Some(Variant::Int32(n)) if n == id) {
        return Ok(());
    }
    if quiet {
        // (no mark: the marks are what fire Changed)
        if let Some(inst) = w.dm().dom.get_by_ref_mut(part) {
            inst.properties.insert(ustr("CollisionGroupId"), Variant::Int32(id));
        }
        if w.side == Side::Server && w.has_peer {
            w.record(RepOp::Prop(part, "CollisionGroupId".into()));
        }
        return Ok(());
    }
    drop(w);
    store_prop(lua, part, "CollisionGroupId", Variant::Int32(id))
}

/// A `BasePart`'s `CollisionGroupId`: the id it holds. Roblox works it out
/// as the part comes into a world, as its name changes there and as its
/// world's registry changes; a write sets it as written; out of every world
/// it keeps what it had (REE services/physics.rs, collision_group_args
/// "placed-set-id-1 ok ArgB 1", "left ok 2"). A part that holds none yet
/// (loaded without one) reads what its name gives it where it is.
pub fn part_collision_group_id(lua: &Lua, part: Ref) -> mlua::Result<i32> {
    let (stored, registry) = {
        let w = world(lua)?;
        let d = w.d();
        let stored = match d.prop(part, "CollisionGroupId") {
            Some(Variant::Int32(n)) => Some(n),
            _ => None,
        };
        let parent = d.dom.get_by_ref(part).map_or_else(Ref::none, |i| i.parent());
        (stored, world_at(d, parent).map(|wd| used(d, wd)))
    };
    match (stored, registry) {
        (Some(n), _) => Ok(n),
        (None, Some(registry)) => id_in(lua, registry, part),
        (None, None) => Ok(0),
    }
}

/// `part`'s name changed: in a world, it takes that name's id there.
pub fn name_written(lua: &Lua, part: Ref) -> mlua::Result<()> {
    let registry = {
        let w = world(lua)?;
        let d = w.d();
        let parent = d.dom.get_by_ref(part).map_or_else(Ref::none, |i| i.parent());
        world_at(d, parent).map(|wd| used(d, wd))
    };
    match registry {
        Some(registry) => resolve(lua, registry, part, false),
        None => Ok(()),
    }
}

/// The parts whose nearest world is the WorldModel `model`'s: its
/// descendants but those in a WorldModel below it, in GetDescendants' order.
fn parts_of(d: &rustudio_core::doc::Document, model: Ref) -> Vec<Ref> {
    let mut parts = Vec::new();
    let mut stack: Vec<Ref> = d.dom.get_by_ref(model).map(|i| i.children().iter().rev().copied().collect()).unwrap_or_default();
    while let Some(node) = stack.pop() {
        let Some(i) = d.dom.get_by_ref(node) else { continue };
        if doc::is_a(&i.class, "BasePart") {
            parts.push(node);
        } else if i.class == "WorldModel" {
            continue;
        }
        stack.extend(i.children().iter().rev().copied());
    }
    parts
}

/// `r`, with the subtree `moved` under it, went from `old` to `new_parent`:
/// each part that came into a world (with its model, or with its WorldModel
/// entering the DataModel) takes its id from that world's own groups, firing
/// Changed, then, under a WorldModel using the Workspace's groups, from those
/// quietly; one moved within its world keeps its id (REE services/physics.rs
/// hierarchy hook, world_model_group_corners "p-world-in-true").
/// Fast check: a part with default `CollisionGroup` (absent or `"Default"`)
/// whose stored `CollisionGroupId` is already `0` needs no `resolve` call
/// because `"Default"` is always group id `0` in every registry.
#[inline]
fn is_already_default_group(d: &rustudio_core::doc::Document, part: Ref) -> bool {
    let Some(inst) = d.dom.get_by_ref(part) else { return false };
    let cg_key = rustudio_core::ukey!("CollisionGroup");
    let cgid_key = rustudio_core::ukey!("CollisionGroupId");
    let is_default_name = match inst.properties.get(&cg_key) {
        None => true,
        Some(Variant::String(s)) => s == DEFAULT,
        Some(Variant::BinaryString(b)) => AsRef::<[u8]>::as_ref(b) == DEFAULT.as_bytes(),
        _ => false,
    };
    if !is_default_name {
        return false;
    }
    matches!(inst.properties.get(&cgid_key), Some(Variant::Int32(0)))
}

pub fn parts_moved(lua: &Lua, r: Ref, old: Ref, new_parent: Ref, moved: &[Ref]) -> mlua::Result<()> {
    let todo: Vec<(Ref, Owner, bool)> = {
        let w = world(lua)?;
        let d = w.d();
        let has_part = std::iter::once(r).chain(moved.iter().copied()).any(|p| d.class_of(p).is_some_and(|c| doc::is_a(&c, "BasePart")));
        if !has_part {
            return Ok(());
        }
        let root = d.dom.root_ref();
        let inside = |n: Ref| n.is_some() && (n == root || d.is_ancestor(root, n));
        let after = world_at(d, new_parent);
        let before = world_at(d, old);
        if after.is_some() && before == after {
            return Ok(());
        }
        let inside_after = after.is_some() || inside(new_parent);
        if !inside_after {
            return Ok(());
        }
        let inside_before = before.is_some() || inside(old);
        if after.is_none() && before.is_none() && inside_before {
            return Ok(());
        }
        // Fast path for a single BasePart (e.g. MeshPart + SurfaceAppearance)
        // moving into a world when it already has default group id 0.
        if moved.len() <= 4
            && d.dom.get_by_ref(r).is_some_and(|i| doc::is_a(&i.class, "BasePart"))
            && moved.iter().all(|&x| {
                x == r
                    || d.dom
                        .get_by_ref(x)
                        .is_some_and(|i| i.class != "WorldModel" && !doc::is_a(&i.class, "BasePart"))
            })
        {
            if let Some(is) = after.filter(|&is| before != Some(is)) {
                if is_already_default_group(d, r) {
                    return Ok(());
                }
                let shared_too = used(d, is) == Owner::Shared && is != Owner::Shared;
                drop(w);
                resolve(lua, is, r, false)?;
                if shared_too {
                    resolve(lua, Owner::Shared, r, true)?;
                }
            }
            return Ok(());
        }
        let mut todo = Vec::new();
        let mut stack: Vec<(Ref, Option<Ref>)> = vec![(r, None)];
        while let Some((node, inner)) = stack.pop() {
            let Some(i) = d.dom.get_by_ref(node) else { continue };
            if doc::is_a(&i.class, "BasePart") {
                let (was, is) = match inner {
                    Some(m) => (inside_before.then_some(Owner::Model(m)), Some(Owner::Model(m))),
                    None => (before, after),
                };
                if let Some(is) = is.filter(|&is| was != Some(is)) {
                    if !is_already_default_group(d, node) {
                        todo.push((node, is, used(d, is) == Owner::Shared && is != Owner::Shared));
                    }
                }
            }
            let inner = if i.class == "WorldModel" { Some(node) } else { inner };
            stack.extend(i.children().iter().rev().map(|&c| (c, inner)));
        }
        todo
    };
    for (part, world_of, shared_too) in todo {
        resolve(lua, world_of, part, false)?;
        if shared_too {
            resolve(lua, Owner::Shared, part, true)?;
        }
    }
    Ok(())
}

/// A WorldModel's UseWorkspaceCollisionGroups changed: while it is in the
/// DataModel its parts take their ids from the other registry, with no
/// Changed, over an id a script wrote (REE world_model_group_corners
/// "p-toggle-true", "p-false-toggle-over-script-id").
pub fn use_workspace_changed(lua: &Lua, model: Ref) -> mlua::Result<()> {
    let (registry, parts) = {
        let w = world(lua)?;
        let d = w.d();
        if d.class_of(model).is_none_or(|c| c != "WorldModel") || !d.is_ancestor(d.dom.root_ref(), model) {
            return Ok(());
        }
        (used(d, Owner::Model(model)), parts_of(d, model))
    };
    for p in parts {
        resolve(lua, registry, p, true)?;
    }
    Ok(())
}

/// A group name a part holds: its first 100 bytes, a cut inside a UTF-8
/// sequence too (REE collision_group_args "part-long-name ok 100",
/// "part-unicode-cut ok 100"), kept byte for byte as a BinaryString when
/// they are no UTF-8, as a string property keeps such text.
pub fn name_value(bytes: &[u8]) -> Variant {
    let b = &bytes[..bytes.len().min(MAX_NAME_LEN)];
    match std::str::from_utf8(b) {
        Ok(t) => Variant::String(t.to_owned()),
        Err(_) => Variant::BinaryString(b.to_vec().into()),
    }
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    lua.set_app_data(GroupState::default());
    Ok(())
}

pub fn on_enter(lua: &Lua) {
    let cur_root = lua
        .app_data_ref::<World>()
        .map(|w| w.d().dom.root_ref());
    if let Some(mut st) = lua.app_data_mut::<GroupState>() {
        if st.last_root != cur_root {
            st.last_root = cur_root;
            st.shared = None;
            st.models.clear();
            st.warned_deprecated = 0;
            st.warned_models.clear();
        }
    }
}

/// The registry of `owner` changed (registered, unregistered, renamed): the
/// parts of the world that uses it take their ids again, firing Changed. The
/// DataModel's reaches the Workspace's own parts (not a WorldModel's, one
/// using the Workspace's groups included); a WorldModel's its parts while it
/// is in the DataModel and uses its own groups (REE services/physics.rs
/// `resolve_world`; server/collision_group_args "placed-id-after-register ok
/// ArgLate 3": a written id too).
fn renumber_parts(lua: &Lua, owner: Owner) -> mlua::Result<()> {
    let parts: Vec<Ref> = {
        let w = world(lua)?;
        let d = w.d();
        match owner {
            Owner::Shared => {
                let Some(ws) = d.workspace() else { return Ok(()) };
                let mut parts = Vec::new();
                let mut stack: Vec<Ref> = d.dom.get_by_ref(ws).map(|i| i.children().iter().rev().copied().collect()).unwrap_or_default();
                while let Some(node) = stack.pop() {
                    let Some(i) = d.dom.get_by_ref(node) else { continue };
                    if doc::is_a(&i.class, "BasePart") {
                        parts.push(node);
                    } else if doc::is_a(&i.class, "WorldRoot") {
                        continue;
                    }
                    stack.extend(i.children().iter().rev().copied());
                }
                parts
            }
            Owner::Model(m) => {
                if used(d, owner) != owner || !d.is_ancestor(d.dom.root_ref(), m) {
                    return Ok(());
                }
                parts_of(d, m)
            }
        }
    };
    for p in parts {
        resolve(lua, owner, p, false)?;
    }
    Ok(())
}

fn ensure_shared(lua: &Lua) -> mlua::Result<()> {
    // (a client reads what its server registered since: REE
    // tools/parity/expected/loopback/collision_groups.txt "client: late 3")
    let (client, version) = {
        let w = world(lua)?;
        (w.side == Side::Client, w.groups.lock().map_or(0, |g| g.version))
    };
    let need = lua
        .app_data_ref::<GroupState>()
        .is_some_and(|s| s.shared.is_none() || (client && s.shared_version != version));
    if need {
        let reg = Registry::from_core(lua)?;
        if let Some(mut st) = lua.app_data_mut::<GroupState>() {
            st.shared = Some(reg);
            st.shared_version = version;
        }
    }
    Ok(())
}

fn read_reg<R>(lua: &Lua, owner: Owner, f: impl FnOnce(&Registry) -> R) -> mlua::Result<R> {
    match owner {
        Owner::Shared => {
            ensure_shared(lua)?;
            let st = lua.app_data_ref::<GroupState>().ok_or_else(|| rt_err("world group state missing"))?;
            Ok(f(st.shared.as_ref().unwrap_or(&st.default_reg)))
        }
        Owner::Model(id) => {
            // If replicated CollisionGroupData exists on the WorldModel (e.g. client side), decode it.
            let dom_bytes: Option<Vec<u8>> = world(lua).ok().and_then(|w| {
                match w.d().prop(id, "CollisionGroupData") {
                    Some(Variant::BinaryString(b)) if !AsRef::<[u8]>::as_ref(&b).is_empty() => {
                        Some(AsRef::<[u8]>::as_ref(&b).to_vec())
                    }
                    _ => None,
                }
            });
            if let Some(bytes) = dom_bytes {
                if let Some(decoded) = Registry::decode_data(&bytes) {
                    return Ok(f(&decoded));
                }
            }
            let st = lua.app_data_ref::<GroupState>().ok_or_else(|| rt_err("world group state missing"))?;
            Ok(f(st.models.get(&id).unwrap_or(&st.default_reg)))
        }
    }
}

fn write_reg<R>(lua: &Lua, owner: Owner, f: impl FnOnce(&mut Registry) -> mlua::Result<R>) -> mlua::Result<R> {
    if owner == Owner::Shared {
        ensure_shared(lua)?;
    }
    let seed_model = match owner {
        Owner::Model(id) => {
            let missing = lua.app_data_ref::<GroupState>().is_some_and(|s| !s.models.contains_key(&id));
            if missing {
                world(lua).ok().and_then(|w| match w.d().prop(id, "CollisionGroupData") {
                    Some(Variant::BinaryString(b)) if !AsRef::<[u8]>::as_ref(&b).is_empty() => {
                        Registry::decode_data(AsRef::<[u8]>::as_ref(&b))
                    }
                    _ => None,
                })
            } else {
                None
            }
        }
        Owner::Shared => None,
    };
    let (res, sync_shared, model_bytes) = {
        let mut st = lua.app_data_mut::<GroupState>().ok_or_else(|| rt_err("world group state missing"))?;
        match owner {
            Owner::Shared => {
                let reg = st.shared.get_or_insert_with(Registry::new);
                (f(reg)?, true, None)
            }
            Owner::Model(id) => {
                let reg = st.models.entry(id).or_insert_with(|| seed_model.unwrap_or_else(Registry::new));
                let out = f(reg)?;
                (out, false, Some((id, reg.encode_data())))
            }
        }
    };
    if sync_shared {
        let reg_clone = lua.app_data_ref::<GroupState>().and_then(|s| s.shared.clone());
        if let Some(r) = reg_clone {
            r.sync_to_core(lua)?;
        }
    }
    if let Some((id, bytes)) = model_bytes {
        let mut w = world(lua)?;
        if let Some(inst) = w.dm().dom.get_by_ref_mut(id) {
            inst.properties.insert(ustr("CollisionGroupData"), Variant::BinaryString(bytes.into()));
        }
        w.dm().mark_prop(id, ustr("CollisionGroupData"));
        w.record(RepOp::Prop(id, "CollisionGroupData".into()));
    }
    Ok(res)
}

fn owner_of(class: &str, this: Ref) -> Owner {
    if doc::is_a(class, "WorldModel") {
        Owner::Model(this)
    } else {
        Owner::Shared
    }
}

fn check_server_only(lua: &Lua, owner: Owner) -> mlua::Result<()> {
    let w = world(lua)?;
    if w.side == Side::Client && w.mode != RunMode::Edit {
        match owner {
            Owner::Shared => return Err(rt_err("This API can only be used on the server!")),
            Owner::Model(id) => {
                let d = w.d();
                if d.is_ancestor(d.dom.root_ref(), id) {
                    return Err(rt_err("This API can only be used on the server!"));
                }
            }
        }
    }
    Ok(())
}
fn arg(args: &MultiValue, i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Nil)
}

fn name_arg(lua: &Lua, args: &MultiValue, index: usize) -> mlua::Result<Vec<u8>> {
    let v = arg(args, index);
    if matches!(v, Value::Nil) {
        return Err(rt_err(format!("Argument {index} missing or nil")));
    }
    cast_bytes_param(lua, &v, index, true)
}

fn bool_arg(args: &MultiValue, index: usize) -> mlua::Result<bool> {
    let v = arg(args, index);
    match &v {
        Value::Nil => Err(rt_err(format!("Argument {index} missing or nil"))),
        Value::Boolean(b) => Ok(*b),
        Value::Number(n) => Ok(*n != 0.0),
        Value::Integer(n) => Ok(*n != 0),
        Value::String(s) if s.as_bytes().eq_ignore_ascii_case(b"true") => Ok(true),
        Value::String(s) if s.as_bytes().eq_ignore_ascii_case(b"false") => Ok(false),
        other => Err(rt_err(format!("Unable to cast {} to bool", cast_type_name(other)))),
    }
}

fn id_arg(lua: &Lua, args: &MultiValue, index: usize) -> mlua::Result<Option<usize>> {
    let v = arg(args, index);
    let number = match &v {
        Value::Nil => return Err(rt_err(format!("Argument {index} missing or nil"))),
        Value::Number(n) => *n,
        Value::Integer(n) => *n as f64,
        Value::Boolean(b) => *b as u8 as f64,
        Value::String(_) => match lua.coerce_number(v.clone()).ok().flatten() {
            Some(n) => n,
            None => return Err(rt_err("Unable to cast string to int")),
        },
        other => return Err(rt_err(format!("Unable to cast {} to int", cast_type_name(other)))),
    };
    let rounded = number.round();
    Ok((0.0..MAX_GROUPS as f64).contains(&rounded).then_some(rounded as usize))
}

fn instance_arg(args: &MultiValue, index: usize) -> mlua::Result<Option<Ref>> {
    let v = arg(args, index);
    if matches!(v, Value::Nil) {
        return Ok(None);
    }
    match opt_inst(&v) {
        Some(r) => Ok(Some(r)),
        None => Err(rt_err("Unable to cast value to Object")),
    }
}

fn check_name(name: &[u8]) -> mlua::Result<()> {
    if name.is_empty() {
        Err(rt_err("Collision group requires a valid name."))
    } else if name == DEFAULT.as_bytes() {
        Err(rt_err("Can not use/change the Default collision group."))
    } else if name.len() > MAX_NAME_LEN {
        Err(rt_err(format!("Collision group name length cannot exceed {MAX_NAME_LEN} chars")))
    } else {
        Ok(())
    }
}

pub fn call(lua: &Lua, name: &str, this: Ref, class: &str, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    let is_ps = class == "PhysicsService";
    let is_wr = doc::is_a(class, "WorldRoot");
    if !is_ps && !is_wr {
        return None;
    }
    Some(match name {
        "GetMaxCollisionGroups" => (|| {
            warn_unused_world_groups(lua, owner_of(class, this))?;
            one(Value::Number(MAX_GROUPS as f64))
        })(),
        "GetRegisteredCollisionGroups" => (|| {
            let owner = owner_of(class, this);
            warn_unused_world_groups(lua, owner)?;
            let t = read_reg(lua, owner, |r| r.list(lua, false))??;
            one(Value::Table(t))
        })(),
        "GetCollisionGroups" if is_ps => {
            read_reg(lua, Owner::Shared, |r| r.list(lua, true))
                .and_then(|res| res)
                .and_then(|t| one(Value::Table(t)))
        }
        "IsCollisionGroupRegistered" => (|| {
            let group = name_arg(lua, args, 1)?;
            let owner = owner_of(class, this);
            warn_unused_world_groups(lua, owner)?;
            let has = read_reg(lua, owner, |r| r.id(&group).is_some())?;
            one(Value::Boolean(has))
        })(),
        "CollisionGroupsAreCollidable" => (|| {
            let second = name_arg(lua, args, 2)?;
            let first = name_arg(lua, args, 1)?;
            let owner = owner_of(class, this);
            warn_unused_world_groups(lua, owner)?;
            let on = read_reg(lua, owner, |r| match (r.id(&first), r.id(&second)) {
                (Some(a), Some(b)) => r.masks[a] & (1u32 << b) != 0,
                _ => true,
            })?;
            one(Value::Boolean(on))
        })(),
        "GetCollisionGroupId" if is_ps => (|| {
            let group = name_arg(lua, args, 1)?;
            let id = read_reg(lua, Owner::Shared, |r| r.id(&group))?;
            match id {
                Some(i) => one(Value::Number(i as f64)),
                None => Err(rt_err("Collision group not found.")),
            }
        })(),
        "GetCollisionGroupName" if is_ps => (|| {
            warn_once(lua, WARN_GET_NAME, "GetCollisionGroupName", "")?;
            let Some(id) = id_arg(lua, args, 1)? else {
                return Err(rt_err("The Collision group Id must be between 0 and 32"));
            };
            let bytes = read_reg(lua, Owner::Shared, |r| r.names[id].clone().unwrap_or_default())?;
            one(Value::String(lua.create_string(&bytes)?))
        })(),
        "RegisterCollisionGroup" => (|| {
            let group = name_arg(lua, args, 1)?;
            let owner = owner_of(class, this);
            warn_unused_world_groups(lua, owner)?;
            check_server_only(lua, owner)?;
            check_name(&group)?;
            let added = write_reg(lua, owner, |r| {
                if r.full() {
                    return Err(rt_err("Cannot register more than 32 collision groups in this world."));
                }
                if r.id(&group).is_none() {
                    r.add(&group);
                    Ok(true)
                } else {
                    Ok(false)
                }
            })?;
            if added {
                renumber_parts(lua, owner)?;
            }
            none()
        })(),
        "CreateCollisionGroup" if is_ps => (|| {
            warn_once(lua, WARN_CREATE, "CreateCollisionGroup", "RegisterCollisionGroup")?;
            let group = name_arg(lua, args, 1)?;
            check_name(&group)?;
            check_server_only(lua, Owner::Shared)?;
            let id = write_reg(lua, Owner::Shared, |r| {
                if r.full() {
                    return Err(rt_err("Cannot register more than 32 collision groups."));
                }
                if r.id(&group).is_some() {
                    return Err(rt_err("Could not register collision group, the name already exists."));
                }
                Ok(r.add(&group))
            })?;
            one(Value::Number(id as f64))
        })(),
        "UnregisterCollisionGroup" => (|| {
            let group = name_arg(lua, args, 1)?;
            let owner = owner_of(class, this);
            warn_unused_world_groups(lua, owner)?;
            check_server_only(lua, owner)?;
            check_name(&group)?;
            let removed = write_reg(lua, owner, |r| {
                if let Some(id) = r.id(&group) {
                    r.remove(id);
                    Ok(true)
                } else {
                    Ok(false)
                }
            })?;
            if removed {
                renumber_parts(lua, owner)?;
            }
            none()
        })(),
        "RemoveCollisionGroup" if is_ps => (|| {
            let group = name_arg(lua, args, 1)?;
            check_name(&group)?;
            check_server_only(lua, Owner::Shared)?;
            write_reg(lua, Owner::Shared, |r| {
                if let Some(id) = r.id(&group) {
                    r.remove(id);
                }
                Ok(())
            })?;
            none()
        })(),
        "RenameCollisionGroup" => (|| {
            let to = name_arg(lua, args, 2)?;
            let from = name_arg(lua, args, 1)?;
            let owner = owner_of(class, this);
            warn_unused_world_groups(lua, owner)?;
            check_server_only(lua, owner)?;
            check_name(&from)?;
            check_name(&to)?;
            let renamed = write_reg(lua, owner, |r| {
                if let (Some(id), None) = (r.id(&from), r.id(&to)) {
                    r.names[id] = Some(to.clone());
                    Ok(true)
                } else {
                    Ok(false)
                }
            })?;
            if renamed {
                renumber_parts(lua, owner)?;
            }
            none()
        })(),
        "CollisionGroupSetCollidable" => (|| {
            let on = bool_arg(args, 3)?;
            let second = name_arg(lua, args, 2)?;
            let first = name_arg(lua, args, 1)?;
            let owner = owner_of(class, this);
            warn_unused_world_groups(lua, owner)?;
            check_server_only(lua, owner)?;
            write_reg(lua, owner, |r| {
                let (Some(a), Some(b)) = (r.id(&first), r.id(&second)) else {
                    return Err(rt_err("Both collision groups must be registered."));
                };
                r.set_collidable(a, b, on);
                Ok(())
            })?;
            none()
        })(),
        "CollisionGroupContainsPart" if is_ps => (|| {
            let part = instance_arg(args, 2)?;
            let group = name_arg(lua, args, 1)?;
            let w = world(lua)?;
            let d = w.d();
            let Some(part) = part.filter(|&p| d.class_of(p).is_some_and(|c| doc::is_a(&c, "BasePart"))) else {
                return Err(rt_err("Parameter 2 must be BasePart in CollisionGroupContainsPart."));
            };
            let held = match d.prop(part, "CollisionGroup") {
                Some(Variant::String(s)) => s.as_bytes() == group.as_slice(),
                _ => DEFAULT.as_bytes() == group.as_slice(),
            };
            one(Value::Boolean(held))
        })(),
        "SetPartCollisionGroup" if is_ps => (|| {
            warn_once(lua, WARN_SET_PART, "SetPartCollisionGroup", "BasePart.CollisionGroup")?;
            let group = name_arg(lua, args, 2)?;
            let part = instance_arg(args, 1)?;
            let is_part = {
                let w = world(lua)?;
                part.is_some_and(|p| w.d().class_of(p).is_some_and(|c| doc::is_a(&c, "BasePart")))
            };
            let Some(part) = part.filter(|_| is_part) else {
                return Err(rt_err("Parameter 1 must be BasePart in SetPartCollisionGroup."));
            };
            if !group.is_empty() {
                {
                    let mut w = world(lua)?;
                    if let Some(inst) = w.dm().dom.get_by_ref_mut(part) {
                        inst.properties.insert(ustr("CollisionGroup"), name_value(&group));
                    }
                    w.dm().mark_prop(part, ustr("CollisionGroup"));
                    w.record(RepOp::Prop(part, "CollisionGroup".into()));
                }
                // (and its id, worked out: REE collision_group_args
                // "placed-set-part ok ArgA 1")
                name_written(lua, part)?;
            }
            none()
        })(),
        _ => return None,
    })
}
