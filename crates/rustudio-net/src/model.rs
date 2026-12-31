//! The live CloudEdit DataModel a client builds from the replicator stream.
//!
//! [`LiveModel`] holds an `rbx_dom_weak::WeakDom` (the same tree type the app
//! edits) and applies [`RepOp`]s to it. It resolves parents that arrive
//! before their children by parking orphans until the parent exists. This is
//! the read-only target for Phase 1: feed it the stream and hand the `WeakDom`
//! to the app for the Explorer and the 3D view.

use crate::replicator::{NetAssetId, PropValue, RefMap, RepOp};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{ustr, InstanceBuilder, Ustr, WeakDom};
use rustc_hash::FxHashMap;
use std::collections::HashMap;

pub struct LiveModel {
    dom: WeakDom,
    refs: RefMap,
    /// Children whose parent referent hasn't arrived yet.
    pending: FxHashMap<u64, Vec<PendingInstance>>,
    /// Server referent of the DataModel root, once known.
    root_server_id: Option<u64>,
    pending_refs: FxHashMap<u64, Vec<(Ref, Ustr)>>,
    pending_ref_targets: FxHashMap<(Ref, Ustr), u64>,
    /// Union geometry from the 0xa5 channel, by net asset id.
    net_assets: FxHashMap<NetAssetId, rbx_types::NetAssetRef>,
    /// Holder properties whose net asset hasn't arrived yet.
    waiting_assets: FxHashMap<NetAssetId, Vec<(Ref, Ustr)>>,
    waiting_asset_targets: FxHashMap<(Ref, Ustr), NetAssetId>,
    /// Unions given their geometry since the last `take_resolved`.
    resolved: Vec<Ref>,
    /// (instance, property) whose reference named an instance that has
    /// arrived since the last `take_resolved_refs`.
    resolved_refs: Vec<(Ref, Ustr)>,
    /// SET_GLOBALS' top-level services by server referent (class names).
    services: HashMap<u64, String>,
    /// Referents the server sent for two different instances, with both
    /// instances: neither can be edited or deleted safely by referent.
    conflicts: Vec<(u64, Ref, Ref)>,
}

struct PendingInstance {
    id: u64,
    class: Ustr,
    props: Vec<PreparedProp>,
}

/// One replicated property converted for the DataModel ([`prepare`]): its
/// DataModel name and what to store.
#[derive(Debug, Clone)]
pub struct PreparedProp {
    pub name: Ustr,
    pub value: Prepared,
}

#[derive(Debug, Clone)]
pub enum Prepared {
    /// Stored as it is.
    Value(Variant),
    /// The instance's Name.
    Name(String),
    /// Another instance, by server referent (resolved as it is applied).
    Ref(Option<u64>),
    /// A union's geometry, by net asset id (filled once it has arrived).
    NetAsset(Option<NetAssetId>),
    /// A wire value with no DataModel type: nothing is stored.
    Unstored,
}

/// One attribute change, parsed from its ChangeAttributeItem body.
#[derive(Debug, Clone)]
pub enum AttributeChange {
    Set(Variant),
    Remove,
    /// A body that could not be read: the attribute is left as it was.
    Unreadable,
}

/// A [`RepOp`] converted for the DataModel: every value in its DataModel
/// type and under its DataModel name. What needs the DataModel (referents
/// to instances, the tree) is left for [`LiveModel::apply_prepared`], so
/// the conversion can run off the thread that owns the DataModel, as
/// Roblox deserializes replication off the DataModel lock
/// (`Network::DeserializePacketsJob`, on its own arbiter) and applies the
/// deserialized items in a DataModel job.
#[derive(Debug)]
pub enum PreparedOp {
    NewInstance { id: u64, class: Ustr, parent: Option<u64>, props: Vec<PreparedProp> },
    ChangeProperty { id: u64, prop: PreparedProp },
    ChangeAttribute { id: u64, name: String, change: AttributeChange },
    DeleteInstance { id: u64 },
    Reparent { id: u64, parent: u64 },
    NetAsset { key: NetAssetId, asset: rbx_types::NetAssetRef },
    Services(Vec<(u64, String)>),
    /// A remote event fired on an instance (`Class.Event` and its args).
    Event { id: u64, name: String, args: Vec<PropValue> },
    /// The server's streaming progress (`RepOp::StreamInfo`): for the client's
    /// streaming integrity, nothing in the DataModel.
    StreamInfo { region: [i32; 3], radius: i32 },
    /// Streaming regions completed (`RepOp::StreamRegions`).
    StreamRegions(Vec<[i32; 3]>),
    /// Nothing for the DataModel (the join's start, presence, terrain,
    /// undecoded items).
    Other,
}

/// `op` converted for the DataModel (see [`PreparedOp`]).
pub fn prepare(op: RepOp) -> PreparedOp {
    match op {
        RepOp::NewInstance { id, class, parent, props } => PreparedOp::NewInstance {
            id,
            class: ustr(&class),
            parent,
            props: props.into_iter().map(|(name, value)| prepare_prop(&name, value)).collect(),
        },
        RepOp::ChangeProperty { id, name, value } => PreparedOp::ChangeProperty { id, prop: prepare_prop(&name, value) },
        RepOp::ChangeAttribute { id, name, value } => {
            let change = parse_attribute(&name, &value);
            PreparedOp::ChangeAttribute { id, name, change }
        }
        RepOp::DeleteInstance { id } => PreparedOp::DeleteInstance { id },
        RepOp::Reparent { id, parent } => PreparedOp::Reparent { id, parent },
        RepOp::NetAsset { key, data } => PreparedOp::NetAsset { key, asset: rbx_types::NetAssetRef::new(data) },
        RepOp::Services(list) => PreparedOp::Services(list),
        RepOp::Event { id, name, args } => PreparedOp::Event { id, name, args },
        RepOp::StreamInfo { region, radius } => PreparedOp::StreamInfo { region, radius },
        RepOp::StreamRegions(regions) => PreparedOp::StreamRegions(regions),
        RepOp::JoinDataBegin | RepOp::Presence { .. } | RepOp::Ping(_) | RepOp::Unhandled { .. } | RepOp::Terrain { .. } => PreparedOp::Other,
    }
}

fn prepare_prop(wire: &str, value: PropValue) -> PreparedProp {
    let name = local_name(wire);
    let value = match value {
        PropValue::Ref(id) => Prepared::Ref(id),
        PropValue::String(text) if name == "Name" => Prepared::Name(text),
        PropValue::NetAssetHandle(handle) => Prepared::NetAsset(handle),
        // The group's index byte, then its name, empty for Default
        // [verified: Studio 0.748 `BasePart::
        // collision group replication`; a
        // server sent "\x06Corpse" (Corpse is group 6 in its
        // CollisionGroupData) and "\xffMap"]. Kept whole, a part's
        // CollisionGroup read "\x06Corpse": no group of that name, so it
        // collided as Default.
        PropValue::String(text) if wire == "CollisionGroupReplicate" => Prepared::Value(Variant::String(collision_group_name(text.as_bytes()))),
        PropValue::BinaryString(bytes) if wire == "CollisionGroupReplicate" => Prepared::Value(Variant::String(collision_group_name(&bytes))),
        value => to_variant(&value, name).map_or(Prepared::Unstored, Prepared::Value),
    };
    PreparedProp { name: ustr(name), value }
}

/// The group name in a CollisionGroupReplicate value (`<index byte><name>`);
/// no name is Default.
fn collision_group_name(wire: &[u8]) -> String {
    match wire.get(1..) {
        Some(name) if !name.is_empty() => String::from_utf8_lossy(name).into_owned(),
        _ => "Default".to_string(),
    }
}

/// A ChangeAttributeItem body (type byte + value), read by wrapping it as
/// a one-entry `Attributes` blob (u32 count, u32 name length, name, body).
/// Removed: an empty body, or the nil type alone (Studio's
/// SetAttribute(name, nil) sends `01`).
fn parse_attribute(name: &str, value: &[u8]) -> AttributeChange {
    if value.is_empty() || value == [0x01] {
        return AttributeChange::Remove;
    }
    let mut blob = Vec::with_capacity(value.len() + name.len() + 8);
    blob.extend_from_slice(&1u32.to_le_bytes());
    blob.extend_from_slice(&(name.len() as u32).to_le_bytes());
    blob.extend_from_slice(name.as_bytes());
    blob.extend_from_slice(value);
    match rbx_types::Attributes::from_reader(blob.as_slice()) {
        Ok(one) => match one.into_iter().next() {
            Some((_, v)) => AttributeChange::Set(v),
            None => AttributeChange::Unreadable,
        },
        Err(error) => {
            log::warn!("Team Create: attribute {name:?} not read: {error}");
            AttributeChange::Unreadable
        }
    }
}

/// The DataModel name of wire property `wire` (the replicator's renames:
/// `size` → `Size`, `Color3uint8` → `Color`, …; content properties keep
/// their own name, except a PackageLink's).
fn local_name(wire: &str) -> &str {
    match wire {
        "size" | "size_xml" => "Size",
        "heat_xml" => "Heat",
        "opacity_xml" => "Opacity",
        "riseVelocity_xml" => "RiseVelocity",
        "shape" => "Shape",
        "style" => "Style",
        "formFactorRaw" => "FormFactor",
        "Color3uint8" => "Color",
        "MaterialVariantSerialized" => "MaterialVariant",
        "CollisionGroupReplicate" => "CollisionGroup",
        "AttributesReplicate" => "Attributes",
        "RenderFidelityReplicate" => "RenderFidelity",
        "AvatarJointUpgrade_SerializedRollout" => "AvatarJointUpgrade",
        // TextSource.UserId is NotReplicated (api-dump.json); the
        // server's schema sends it as UserIdReplicated (int64).
        "UserIdReplicated" => "UserId",
        // A Model's scale (GetScale) is the hidden ScaleFactor on the wire,
        // as in files (rbx-dom: Model.Scale serializes as ScaleFactor)
        // [verified: a captured stream: a server sent a rifle's `ScaleFactor = 0.042` and
        // `StarterCharacter ScaleFactor = 2.0`]. Only Model replicates one.
        "ScaleFactor" => "Scale",
        // PackageLink.PackageContent and PackageId are NotReplicated
        // (api-dump.json), so the link has to arrive under a hidden name.
        // rbx-dom's database has these two. Which one servers use hasn't been
        // measured.
        "PackageIdSerialize" | "PackageContentSerialize" => "PackageContent",
        _ => wire,
    }
}

impl Default for LiveModel {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveModel {
    pub fn new() -> Self {
        // The root stands in for the server's DataModel.
        let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_name("game"));
        LiveModel {
            dom,
            refs: RefMap::new(),
            pending: FxHashMap::default(),
            root_server_id: None,
            pending_refs: FxHashMap::default(),
            pending_ref_targets: FxHashMap::default(),
            net_assets: FxHashMap::default(),
            waiting_assets: FxHashMap::default(),
            waiting_asset_targets: FxHashMap::default(),
            resolved: Vec::new(),
            resolved_refs: Vec::new(),
            services: HashMap::new(),
            conflicts: Vec::new(),
        }
    }

    pub fn dom(&self) -> &WeakDom {
        &self.dom
    }
    pub fn dom_mut(&mut self) -> &mut WeakDom {
        &mut self.dom
    }
    pub fn server_id(&self, reference: Ref) -> Option<u64> {
        self.refs.server_id(reference)
    }
    /// Bind a locally created DOM instance before its server echo arrives.
    pub fn bind_local(&mut self, id: u64, reference: Ref) {
        self.refs.insert(id, reference);
    }
    /// Whether `reference` was on the server but no longer has a referent
    /// rustudio can name it by: another instance took it (an id handed out
    /// twice, or two instances sent with one referent). Edits of it can't be
    /// sent, and must be reported rather than dropped.
    pub fn lost_referent(&self, reference: Ref) -> bool {
        self.refs.lost(reference)
    }
    /// Referents the server sent for two different instances since the last
    /// call: (referent, the first instance, the second).
    pub fn take_conflicts(&mut self) -> Vec<(u64, Ref, Ref)> {
        std::mem::take(&mut self.conflicts)
    }
    /// Forget a local instance's server referent (its server copy was
    /// deleted): putting it back into the place creates a new one.
    pub fn unbind(&mut self, reference: Ref) {
        self.refs.remove_ref(reference);
    }
    /// The server referent of a top-level service of `class` that the server
    /// listed but no live instance holds yet: a service the editor created
    /// locally (a plugin's GetService) binds to it instead of being local.
    pub fn unbound_service(&self, class: &str) -> Option<u64> {
        self.services.iter().find_map(|(&id, c)| (c == class && self.refs.get(id).is_none()).then_some(id))
    }
    /// Unions that got their geometry since the last call (for change marks).
    pub fn take_resolved(&mut self) -> Vec<Ref> {
        std::mem::take(&mut self.resolved)
    }
    /// References that named instances not here yet and now hold them,
    /// since the last call: the instance and property each was set on.
    /// The property changed after its own op was applied, so a reader that
    /// follows changes (Team Create's marks into the editor's document)
    /// learns it only from here.
    pub fn take_resolved_refs(&mut self) -> Vec<(Ref, Ustr)> {
        std::mem::take(&mut self.resolved_refs)
    }

    pub fn reference(&self, id: u64) -> Option<Ref> {
        self.refs.get(id)
    }
    pub fn instance_count(&self) -> usize {
        self.refs.len()
    }
    /// Instances that arrived before their parent and are still waiting for
    /// it (not in the DOM, not counted by `instance_count`). Some left at
    /// the end of a join mean the place came over incomplete.
    pub fn parked_count(&self) -> usize {
        self.pending.values().map(Vec::len).sum()
    }
    /// A few of the parked instances, for a notice: `Class "Name" (parent
    /// 0x…)`.
    pub fn parked_sample(&self, n: usize) -> Vec<String> {
        let mut out = Vec::new();
        for (parent, children) in &self.pending {
            for c in children {
                if out.len() >= n {
                    return out;
                }
                let name = c
                    .props
                    .iter()
                    .find_map(|p| match &p.value {
                        Prepared::Name(s) => Some(s.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| c.class.to_string());
                out.push(format!("{} \"{name}\" (parent {parent:#x})", c.class));
            }
        }
        out
    }

    /// Sets (or removes) one attribute.
    fn change_attribute(&mut self, r: Ref, name: &str, change: AttributeChange) {
        if matches!(change, AttributeChange::Unreadable) {
            return;
        }
        let Some(inst) = self.dom.get_by_ref_mut(r) else { return };
        let key = ustr("Attributes");
        if !matches!(inst.properties.get(&key), Some(Variant::Attributes(_))) {
            inst.properties.insert(key, Variant::Attributes(rbx_types::Attributes::new()));
        }
        let Some(Variant::Attributes(attributes)) = inst.properties.get_mut(&key) else { return };
        match change {
            AttributeChange::Set(value) => {
                attributes.insert(name.to_owned(), value);
            }
            AttributeChange::Remove => {
                attributes.remove(name);
            }
            AttributeChange::Unreadable => {}
        }
    }

    /// Apply one op. Unknown/undecoded ops are ignored safely.
    pub fn apply(&mut self, op: RepOp) {
        self.apply_prepared(prepare(op));
    }

    /// Apply one op converted by [`prepare`]: the tree and the referents.
    pub fn apply_prepared(&mut self, op: PreparedOp) {
        match op {
            PreparedOp::NewInstance { id, class, parent, props } => self.new_instance(id, class, parent, props),
            PreparedOp::ChangeProperty { id, prop } => {
                if let Some(r) = self.refs.get(id) {
                    self.apply_prop(r, prop);
                }
            }
            PreparedOp::ChangeAttribute { id, name, change } => {
                if let Some(r) = self.refs.get(id) {
                    self.change_attribute(r, &name, change);
                }
            }
            PreparedOp::DeleteInstance { id } => {
                if let Some(r) = self.refs.get(id) {
                    if r != self.dom.root_ref() && self.dom.get_by_ref(r).is_some() {
                        self.dom.destroy(r);
                    }
                }
            }
            PreparedOp::Reparent { id, parent } => {
                if let (Some(r), Some(p)) = (
                    self.refs.get(id),
                    if parent == 0 {
                        Some(self.dom.root_ref())
                    } else {
                        self.refs.get(parent)
                    },
                ) {
                    if r != self.dom.root_ref() && r != p {
                        self.dom.transfer_within(r, p);
                    }
                }
            }
            PreparedOp::NetAsset { key, asset } => {
                for target in self.waiting_assets.remove(&key).unwrap_or_default() {
                    if self.waiting_asset_targets.get(&target) != Some(&key) { continue; }
                    self.waiting_asset_targets.remove(&target);
                    let (r, name) = target;
                    if let Some(inst) = self.dom.get_by_ref_mut(r) {
                        inst.properties.insert(name, Variant::NetAssetRef(asset.clone()));
                        self.resolved.push(r);
                    }
                }
                self.net_assets.insert(key, asset);
            }
            PreparedOp::Services(list) => {
                for (id, class) in &list {
                    self.services.insert(*id, class.clone());
                }
                // Every listed service exists, as in Studio's DataModel: the
                // server never sends an empty one (ReplicatedFirst), and
                // children that arrived before the table attach to theirs.
                // One the server does send later fills this instance.
                for (id, _) in list {
                    self.service_instance(id);
                }
            }
            PreparedOp::Event { .. } | PreparedOp::StreamInfo { .. } | PreparedOp::StreamRegions(_) | PreparedOp::Other => {}
        }
    }

    fn new_instance(
        &mut self,
        id: u64,
        class: Ustr,
        parent: Option<u64>,
        props: Vec<PreparedProp>,
    ) {
        if let Some(reference) = self
            .refs
            .get(id)
            .filter(|r| self.dom.get_by_ref(*r).is_some())
        {
            // The same referent for an instance of another class: the server
            // holds two instances under one referent (a peer handed out an id
            // a saved instance already had). Which one an edit by that
            // referent reaches is unknown, so neither keeps it.
            if self.dom.get_by_ref(reference).is_some_and(|i| i.class != class) {
                let parent_ref = parent.and_then(|p| self.refs.get(p)).filter(|p| self.dom.get_by_ref(*p).is_some()).unwrap_or(self.dom.root_ref());
                let second = self.insert_child(parent_ref, id, class, props);
                self.refs.mark_lost(second);
                self.refs.mark_lost(reference);
                self.conflicts.push((id, reference, second));
                return;
            }
            // A listed service made early for its children still names the
            // DataModel's referent when it arrives (see below).
            if let Some(pid) = parent.filter(|&p| class == "Workspace" && self.root_server_id.is_none() && self.refs.get(p).is_none()) {
                self.root_server_id = Some(pid);
                self.refs.insert(pid, self.dom.root_ref());
                self.drain_pending(pid);
            }
            self.apply_props(reference, props);
            if let Some(parent) = parent
                .and_then(|p| self.refs.get(p))
                .filter(|p| self.dom.get_by_ref(*p).is_some())
            {
                if reference != self.dom.root_ref() && reference != parent {
                    self.dom.transfer_within(reference, parent);
                }
            }
            return;
        }
        // The first parent-less instance is the DataModel root itself.
        let parent_ref = match parent {
            None => {
                if self.root_server_id.is_none() {
                    self.root_server_id = Some(id);
                    self.refs.insert(id, self.dom.root_ref());
                    self.resolve_pending_refs(id, self.dom.root_ref());
                    self.apply_props(self.dom.root_ref(), props);
                    self.drain_pending(id);
                    return;
                }
                self.dom.root_ref()
            }
            // (A referent whose instance was deleted since counts as not here:
            // inserting under it panicked the editor in a live join.)
            Some(pid) => match self.refs.get(pid).filter(|r| self.dom.get_by_ref(*r).is_some()) {
                Some(r) => r,
                // The wire never sends the DataModel itself: services arrive
                // with its referent as their parent (13 in the captured join).
                // Workspace's parent is always the DataModel, so bind it there.
                None if class == "Workspace" && self.root_server_id.is_none() => {
                    self.root_server_id = Some(pid);
                    self.refs.insert(pid, self.dom.root_ref());
                    self.drain_pending(pid);
                    self.dom.root_ref()
                }
                // A listed service the server never sends (ReplicatedFirst):
                // made here, as the native client makes its services.
                None if self.services.contains_key(&pid) => {
                    self.service_instance(pid)
                }
                None => {
                    // Parent not here yet: park it.
                    self.pending
                        .entry(pid)
                        .or_default()
                        .push(PendingInstance { id, class, props });
                    return;
                }
            },
        };
        let r = self.insert_child(parent_ref, id, class, props);
        self.drain_pending_into(id, r);
    }

    fn insert_child(
        &mut self,
        parent: Ref,
        id: u64,
        class: Ustr,
        mut props: Vec<PreparedProp>,
    ) -> Ref {
        // An explicit wire Name always wins, including an empty name: each
        // is applied in order, so the last one stays. Replication omits Name
        // when it matches the native constructor default, which can differ
        // from the class name.
        let name = props.iter_mut().rev().find_map(|p| match &mut p.value {
            Prepared::Name(name) => Some(std::mem::take(name)),
            _ => None,
        });
        let name = name.unwrap_or_else(|| default_instance_name(class.as_str()).to_owned());
        let r = self.dom.insert(
            parent,
            InstanceBuilder::empty()
                .with_class(class)
                .with_name(name)
                .with_prop_map(rbx_dom_weak::PropMap::with_capacity(props.len())),
        );
        self.refs.insert(id, r);
        self.resolve_pending_refs(id, r);
        for prop in props {
            // (the name is already the one the instance keeps)
            if !matches!(prop.value, Prepared::Name(_)) {
                self.apply_prop(r, prop);
            }
        }
        r
    }

    fn apply_props(&mut self, r: Ref, props: Vec<PreparedProp>) {
        for prop in props {
            self.apply_prop(r, prop);
        }
    }

    fn apply_prop(&mut self, r: Ref, prop: PreparedProp) {
        let PreparedProp { mut name, value } = prop;
        // Content properties (MeshContent, TextureContent …) keep their
        // own name for every class, MeshPart's too: Document::prop gives
        // the legacy name (TextureID) the twin's id as a string, as
        // Studio reads it. (Stored under TextureID, MeshPart.TextureID
        // read a Content and TextureContent the empty default: captured
        // run r1.) A legacy value kept beside it would win in readers.
        if name.as_str().ends_with("Content") {
            if let Some(inst) = self.dom.get_by_ref_mut(r) {
                for legacy in content_legacy_names(name.as_str()) {
                    inst.properties.remove(&ustr(legacy));
                }
            }
        }
        if let Prepared::Ref(id) = value {
            // A later update supersedes any unresolved earlier reference.
            self.pending_ref_targets.remove(&(r, name));
            let resolved = id.and_then(|id| self.refs.get(id));
            if let Some(id) = id.filter(|_| resolved.is_none()) {
                self.pending_refs.entry(id).or_default().push((r, name));
                self.pending_ref_targets.insert((r, name), id);
            }
            if let Some(inst) = self.dom.get_by_ref_mut(r) {
                inst.properties.insert(name, Variant::Ref(resolved.unwrap_or_else(Ref::none)));
            }
            return;
        }
        let Some(inst) = self.dom.get_by_ref_mut(r) else { return };
        // On Sound, Roblox replicates `PlaybackSpeed` under its deprecated
        // wire name `Pitch`. Map class-scoped so `AudioPitchShifter.Pitch`
        // keeps its own `Pitch` property.
        if inst.class.as_str() == "Sound" && name.as_str() == "Pitch" {
            name = ustr("PlaybackSpeed");
        }
        match value {
            Prepared::Name(text) => inst.name = text,
            // A union's geometry handle: its contents if they've arrived
            // on the 0xa5 channel, else wait for them. A later value
            // supersedes an earlier unresolved one.
            Prepared::NetAsset(handle) => {
                let target = (r, name);
                self.waiting_asset_targets.remove(&target);
                match handle.map(|id| (id, self.net_assets.get(&id))) {
                    Some((_, Some(asset))) => {
                        inst.properties.insert(name, Variant::NetAssetRef(asset.clone()));
                    }
                    Some((id, None)) => {
                        inst.properties.remove(&name);
                        self.waiting_asset_targets.insert(target, id);
                        self.waiting_assets.entry(id).or_default().push(target);
                    }
                    None => {
                        inst.properties.remove(&name);
                    }
                }
            }
            Prepared::Value(value) => {
                // Studio keeps one value per twin pair and the wire carries
                // only the canonical property: a local twin kept beside it
                // would shadow the server's new value in readers.
                clear_stale_local_twin(inst, name.as_str());
                inst.properties.insert(name, value);
            }
            Prepared::Ref(_) | Prepared::Unstored => {}
        }
    }

    fn resolve_pending_refs(&mut self, id: u64, referent: Ref) {
        if let Some(waiting) = self.pending_refs.remove(&id) {
            for target in waiting {
                if self.pending_ref_targets.get(&target) != Some(&id) {
                    continue;
                }
                self.pending_ref_targets.remove(&target);
                if let Some(inst) = self.dom.get_by_ref_mut(target.0) {
                    inst.properties.insert(target.1, Variant::Ref(referent));
                    self.resolved_refs.push(target);
                }
            }
        }
    }

    /// A parent `id` now exists at `parent_ref`: attach any parked children.
    fn drain_pending_into(&mut self, id: u64, parent_ref: Ref) {
        if let Some(children) = self.pending.remove(&id) {
            for c in children {
                // Its referent already names an instance of its class: a
                // listed service made early for children that came first.
                // The server has one; its record fills that one (a second
                // copy held the properties while lookups by name found the
                // first: Lighting without its TimeOfDay).
                let existing = self.refs.get(c.id).filter(|r| self.dom.get_by_ref(*r).is_some_and(|i| i.class == c.class));
                let r = match existing {
                    Some(r) => {
                        self.apply_props(r, c.props);
                        if r != self.dom.root_ref() && r != parent_ref {
                            self.dom.transfer_within(r, parent_ref);
                        }
                        r
                    }
                    None => self.insert_child(parent_ref, c.id, c.class, c.props),
                };
                self.drain_pending_into(c.id, r);
            }
        }
    }
    /// The live instance of listed service `id`, made under the root (or an
    /// existing unbound one of its class bound) on first use.
    fn service_instance(&mut self, id: u64) -> Ref {
        if let Some(r) = self.refs.get(id).filter(|r| self.dom.get_by_ref(*r).is_some()) {
            return r;
        }
        let class = ustr(&self.services[&id]);
        let root = self.dom.root_ref();
        let existing = self.dom.root().children().iter().copied().find(|&c| {
            self.refs.server_id(c).is_none() && self.dom.get_by_ref(c).is_some_and(|i| i.class == class)
        });
        let r = match existing {
            Some(r) => {
                self.refs.insert(id, r);
                r
            }
            None => {
                let name = PreparedProp { name: ustr("Name"), value: Prepared::Name(class.to_string()) };
                self.insert_child(root, id, class, vec![name])
            }
        };
        self.drain_pending_into(id, r);
        r
    }

    fn drain_pending(&mut self, id: u64) {
        let r = self.refs.get(id).unwrap_or(self.dom.root_ref());
        self.drain_pending_into(id, r);
    }
}

/// Removes a local-only twin when the server updates its canonical replicated
/// counterpart, so `Document::prop` derives the twin from the server's value.
fn clear_stale_local_twin(inst: &mut rbx_dom_weak::Instance, name: &str) {
    let class = inst.class.as_str();
    match (class, name) {
        ("Lighting", "TimeOfDay") => {
            inst.properties.remove(&ustr("ClockTime"));
        }
        ("ScreenGui", "ScreenInsets") => {
            inst.properties.remove(&ustr("IgnoreGuiInset"));
        }
        ("Script" | "LocalScript", "Disabled") => {
            inst.properties.remove(&ustr("Enabled"));
        }
        ("WeldConstraint", "State") => {
            inst.properties.remove(&ustr("Enabled"));
        }
        ("MaterialService", "Use2022MaterialsXml") => {
            inst.properties.remove(&ustr("Use2022Materials"));
        }
        ("Humanoid", "Health_XML") => {
            inst.properties.remove(&ustr("Health"));
        }
        ("DoubleConstrainedValue" | "IntConstrainedValue", "value") => {
            inst.properties.remove(&ustr("Value"));
            inst.properties.remove(&ustr("ConstrainedValue"));
        }
        ("Sound", "PlaybackSpeed") => {
            inst.properties.remove(&ustr("Pitch"));
        }
        ("TrussPart", "Style") => {
            inst.properties.remove(&ustr("style"));
        }
        ("UICorner", "TopLeftRadius" | "TopRightRadius" | "BottomLeftRadius" | "BottomRightRadius") => {
            inst.properties.remove(&ustr("CornerRadius"));
        }
        ("BodyColors", "HeadColor3") => { inst.properties.remove(&ustr("HeadColor")); }
        ("BodyColors", "LeftArmColor3") => { inst.properties.remove(&ustr("LeftArmColor")); }
        ("BodyColors", "LeftLegColor3") => { inst.properties.remove(&ustr("LeftLegColor")); }
        ("BodyColors", "RightArmColor3") => { inst.properties.remove(&ustr("RightArmColor")); }
        ("BodyColors", "RightLegColor3") => { inst.properties.remove(&ustr("RightLegColor")); }
        ("BodyColors", "TorsoColor3") => { inst.properties.remove(&ustr("TorsoColor")); }
        (_, "Color") if rustudio_core::doc::is_a(class, "BasePart") => {
            inst.properties.remove(&ustr("BrickColor"));
        }
        _ => {}
    }
}

/// The legacy names whose Content twin is `twin`.
fn content_legacy_names(twin: &str) -> Vec<&'static str> {
    rustudio_core::doc::content_legacy_names(twin)
}

/// The Name an instance has when the wire leaves it out: the class's
/// constructor default (Studio 0.748; the same table as
/// `rustudio_core::doc::default_instance_name`, which this crate can't
/// depend on: the app crate's test keeps the two equal).
pub fn default_instance_name(class: &str) -> &str {
    match class {
        "BindableEvent" => "Event",
        "BindableFunction" => "Function",
        "WedgePart" => "Wedge",
        "CornerWedgePart" => "CornerWedge",
        "UnionOperation" => "Union",
        "BloomEffect" => "Bloom",
        "BlurEffect" => "Blur",
        "ColorCorrectionEffect" => "ColorCorrection",
        "ColorGradingEffect" => "ColorGrading",
        "DepthOfFieldEffect" => "DepthOfField",
        "SunRaysEffect" => "SunRays",
        "TouchTransmitter" => "TouchInterest",
        // Measured 2026-11-21: Instance.new(class).Name in Studio for every
        // creatable class (measured in Studio).
        "AnimationGraphDefinition" | "AnimationNodeDefinition" | "AnimationValueNodeDefinition" |
        "AnimationValueOutputDefinition" | "Annotation" | "AudioSearchParams" |
        "BubbleChatMessageProperties" | "CompositeValueCurve" | "CurveAnimation" |
        "DataStoreGetOptions" | "DataStoreIncrementOptions" | "DataStoreOptions" |
        "DataStoreSetOptions" | "EulerRotationCurve" | "ExperienceInviteOptions" | "FloatCurve" |
        "GetTextBoundsParams" | "HiddenSurfaceRemovalAsset" | "HumanoidController" | "MarkerCurve" |
        "PartOperationAsset" | "PluginAction" | "ReflectionMetadata" | "ReflectionMetadataCallbacks" |
        "ReflectionMetadataClass" | "ReflectionMetadataClasses" | "ReflectionMetadataEnum" |
        "ReflectionMetadataEnumItem" | "ReflectionMetadataEnums" | "ReflectionMetadataEvents" |
        "ReflectionMetadataFunctions" | "ReflectionMetadataMember" | "ReflectionMetadataProperties" |
        "ReflectionMetadataYieldFunctions" | "RotationCurve" | "StateMachineTransitionDefinition" |
        "TeleportOptions" | "TextChatMessageProperties" | "ValueCurve" | "Vector3Curve" |
        "VehicleController" | "VisualizationMode" | "VisualizationModeCategory" | "WorkspaceAnnotation" => "Instance",
        "BinaryStringValue" | "BoolValue" | "BrickColorValue" | "CFrameValue" | "Color3Value" |
        "IntValue" | "NumberValue" | "ObjectValue" | "RayValue" | "StringValue" | "Vector3Value" => "Value",
        "BlockMesh" | "FileMesh" | "SpecialMesh" => "Mesh",
        "Pants" | "Shirt" => "Clothing",
        "BodyColors" => "Body Colors",
        "GeneratedFolder" => "Folder",
        "IntersectOperation" => "Intersection",
        "NegateOperation" => "NegativePart",
        "NumberPose" => "Pose",
        "ShirtGraphic" => "Shirt Graphic",
        "TrussPart" => "Truss",
        _ => class,
    }
}

/// The wire value for an editor value whose wire form isn't one of the plain
/// `PropValue`s: the inverse of [`typed_variant`] (plus Content, BrickColor,
/// OptionalCFrame, Tags and SharedString), so these edits reach a Team Create
/// server. The writer picks the bytes' framing from the server's schema type.
pub fn typed_value(v: &Variant) -> Option<PropValue> {
    let mut b = Vec::new();
    let mut f = |x: f32| b.extend_from_slice(&x.to_le_bytes());
    let typed = |ty: u8, bytes: Vec<u8>| Some(PropValue::Typed { ty, bytes });
    match v {
        Variant::UDim(u) => {
            f(u.scale);
            b.extend_from_slice(&u.offset.to_le_bytes());
            typed(0x0d, b)
        }
        Variant::UDim2(u) => {
            for d in [u.x, u.y] {
                b.extend_from_slice(&d.scale.to_le_bytes());
                b.extend_from_slice(&d.offset.to_le_bytes());
            }
            typed(0x0e, b)
        }
        Variant::Ray(r) => {
            for x in [
                r.origin.x,
                r.origin.y,
                r.origin.z,
                r.direction.x,
                r.direction.y,
                r.direction.z,
            ] {
                f(x);
            }
            typed(0x0f, b)
        }
        Variant::Faces(faces) => {
            b.extend_from_slice(&u32::from(faces.bits()).to_le_bytes());
            typed(0x10, b)
        }
        Variant::Axes(axes) => {
            b.extend_from_slice(&u32::from(axes.bits()).to_le_bytes());
            typed(0x11, b)
        }
        Variant::BrickColor(c) => {
            b.extend_from_slice(&(*c as u16).to_le_bytes());
            typed(0x12, b)
        }
        Variant::Vector2int16(v) => {
            for c in [v.x, v.y] {
                b.extend_from_slice(&c.to_le_bytes());
            }
            typed(0x18, b)
        }
        Variant::Vector3int16(v) => {
            for c in [v.x, v.y, v.z] {
                b.extend_from_slice(&c.to_le_bytes());
            }
            typed(0x19, b)
        }
        Variant::NumberSequence(s) => {
            for k in &s.keypoints {
                f(k.time);
                f(k.value);
                f(k.envelope);
            }
            typed(0x23, b)
        }
        Variant::ColorSequence(s) => {
            for k in &s.keypoints {
                f(k.time);
                f(k.color.r);
                f(k.color.g);
                f(k.color.b);
                f(0.0);
            }
            typed(0x26, b)
        }
        Variant::NumberRange(r) => {
            f(r.min);
            f(r.max);
            typed(0x25, b)
        }
        Variant::Rect(r) => {
            f(r.min.x);
            f(r.min.y);
            f(r.max.x);
            f(r.max.y);
            typed(0x28, b)
        }
        Variant::PhysicalProperties(rbx_types::PhysicalProperties::Default) => typed(0x29, b),
        Variant::PhysicalProperties(rbx_types::PhysicalProperties::Custom(c)) => {
            for x in [c.density(), c.friction(), c.elasticity(), c.friction_weight(), c.elasticity_weight(), c.acoustic_absorption()] {
                f(x);
            }
            typed(0x29, b)
        }
        Variant::Region3(r) => {
            for x in [r.min.x, r.min.y, r.min.z, r.max.x, r.max.y, r.max.z] {
                f(x);
            }
            typed(0x2a, b)
        }
        Variant::Region3int16(r) => {
            for c in [r.min.x, r.min.y, r.min.z, r.max.x, r.max.y, r.max.z] {
                b.extend_from_slice(&c.to_le_bytes());
            }
            typed(0x2b, b)
        }
        Variant::OptionalCFrame(None) => typed(0x32, b),
        Variant::OptionalCFrame(Some(cf)) => {
            for x in [
                cf.position.x,
                cf.position.y,
                cf.position.z,
                cf.orientation.x.x,
                cf.orientation.x.y,
                cf.orientation.x.z,
                cf.orientation.y.x,
                cf.orientation.y.y,
                cf.orientation.y.z,
                cf.orientation.z.x,
                cf.orientation.z.y,
                cf.orientation.z.z,
            ] {
                f(x);
            }
            typed(0x32, b)
        }
        Variant::UniqueId(id) => {
            b.extend_from_slice(&(id.random() as u64).to_le_bytes());
            b.extend_from_slice(&id.time().to_le_bytes());
            b.extend_from_slice(&id.index().to_le_bytes());
            typed(0x34, b)
        }
        Variant::Font(font) => {
            b.extend_from_slice(&font.weight.as_u16().to_le_bytes());
            b.push(font.style.as_u8());
            b.extend_from_slice(&(font.family.len() as u32).to_le_bytes());
            b.extend_from_slice(font.family.as_bytes());
            let face = font.cached_face_id.as_deref().unwrap_or("");
            b.extend_from_slice(&(face.len() as u32).to_le_bytes());
            b.extend_from_slice(face.as_bytes());
            typed(0x36, b)
        }
        Variant::SecurityCapabilities(caps) => {
            b.extend_from_slice(&caps.bits().to_le_bytes());
            typed(0x37, b)
        }
        Variant::Content(c) => match c.value() {
            rbx_types::ContentType::Uri(u) => Some(PropValue::String(u.clone())),
            rbx_types::ContentType::None => Some(PropValue::String(String::new())),
            _ => None,
        },
        Variant::ContentId(c) => Some(PropValue::String(c.as_str().to_string())),
        Variant::Tags(t) => Some(PropValue::SharedString(t.encode())),
        Variant::SharedString(s) => Some(PropValue::SharedString(s.data().to_vec())),
        _ => None,
    }
}

/// The Roblox value for a `PropValue:Typed` payload (docs/TEAMCREATE.md "Property
/// value encodings"). Before this, these types were kept raw and dropped, so
/// live instances fell back to class defaults: every ParticleEmitter's
/// Size / Transparency / Color / Lifetime / Speed, every GUI's UDim2, Fonts
/// and CustomPhysicalProperties.
pub(crate) fn typed_variant(ty: u8, b: &[u8]) -> Option<Variant> {
    use rbx_types as t;
    let f = |i: usize| -> Option<f32> { Some(f32::from_le_bytes(b.get(i * 4..i * 4 + 4)?.try_into().ok()?)) };
    let i32_at = |o: usize| -> Option<i32> { Some(i32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?)) };
    let u32_at = |o: usize| -> Option<u32> { Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?)) };
    let i16_at = |o: usize| -> Option<i16> { Some(i16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?)) };
    Some(match ty {
        0x0d => Variant::UDim(t::UDim::new(f(0)?, i32_at(4)?)),
        0x0e => Variant::UDim2(t::UDim2::new(
            t::UDim::new(f(0)?, i32_at(4)?),
            t::UDim::new(f(2)?, i32_at(12)?),
        )),
        0x0f => Variant::Ray(t::Ray::new(
            t::Vector3::new(f(0)?, f(1)?, f(2)?),
            t::Vector3::new(f(3)?, f(4)?, f(5)?),
        )),
        0x10 => Variant::Faces(t::Faces::from_bits((u32_at(0)? as u8) & 0x3f)?),
        0x11 => Variant::Axes(t::Axes::from_bits((u32_at(0)? as u8) & 0x07)?),
        0x12 => {
            let n = u16::from_le_bytes(b.get(0..2)?.try_into().ok()?);
            Variant::BrickColor(t::BrickColor::from_number(n)?)
        }
        0x18 => Variant::Vector2int16(t::Vector2int16::new(i16_at(0)?, i16_at(2)?)),
        0x19 => Variant::Vector3int16(t::Vector3int16::new(i16_at(0)?, i16_at(2)?, i16_at(4)?)),
        0x23 => Variant::NumberSequence(t::NumberSequence {
            keypoints: b
                .chunks_exact(12)
                .map(|k| {
                    let g = |i: usize| f32::from_le_bytes(k[i * 4..i * 4 + 4].try_into().unwrap());
                    t::NumberSequenceKeypoint::new(g(0), g(1), g(2))
                })
                .collect(),
        }),
        0x26 => Variant::ColorSequence(t::ColorSequence {
            keypoints: b
                .chunks_exact(20)
                .map(|k| {
                    let g = |i: usize| f32::from_le_bytes(k[i * 4..i * 4 + 4].try_into().unwrap());
                    t::ColorSequenceKeypoint::new(g(0), t::Color3::new(g(1), g(2), g(3)))
                })
                .collect(),
        }),
        0x25 => Variant::NumberRange(t::NumberRange::new(f(0)?, f(1)?)),
        0x28 => Variant::Rect(t::Rect::new(t::Vector2::new(f(0)?, f(1)?), t::Vector2::new(f(2)?, f(3)?))),
        0x29 => match b.len() {
            0 => Variant::PhysicalProperties(t::PhysicalProperties::Default),
            _ => Variant::PhysicalProperties(t::PhysicalProperties::Custom(
                t::CustomPhysicalProperties::new(
                    f(0)?, f(1)?, f(2)?, f(3)?, f(4)?,
                    // AcousticAbsorption: its own field when sent (flag bit 1), else Roblox's default 1.
                    if b.len() >= 24 { f(5)? } else { 1.0 },
                ),
            )),
        },
        0x2a => Variant::Region3(t::Region3::new(
            t::Vector3::new(f(0)?, f(1)?, f(2)?),
            t::Vector3::new(f(3)?, f(4)?, f(5)?),
        )),
        0x2b => Variant::Region3int16(t::Region3int16::new(
            t::Vector3int16::new(i16_at(0)?, i16_at(2)?, i16_at(4)?),
            t::Vector3int16::new(i16_at(6)?, i16_at(8)?, i16_at(10)?),
        )),
        0x32 => match b.len() {
            0 => Variant::OptionalCFrame(None),
            48 => Variant::OptionalCFrame(Some(t::CFrame::new(
                t::Vector3::new(f(0)?, f(1)?, f(2)?),
                t::Matrix3::new(
                    t::Vector3::new(f(3)?, f(4)?, f(5)?),
                    t::Vector3::new(f(6)?, f(7)?, f(8)?),
                    t::Vector3::new(f(9)?, f(10)?, f(11)?),
                ),
            ))),
            _ => return None,
        },
        0x34 => {
            let random = u64::from_le_bytes(b.get(0..8)?.try_into().ok()?) as i64;
            let time = u32_at(8)?;
            let index = u32_at(12)?;
            Variant::UniqueId(t::UniqueId::new(index, time, random))
        }
        0x36 => {
            let weight = u16::from_le_bytes(b.get(0..2)?.try_into().ok()?);
            let style = *b.get(2)?;
            let n = u32::from_le_bytes(b.get(3..7)?.try_into().ok()?) as usize;
            let family = std::str::from_utf8(b.get(7..7 + n)?).ok()?;
            let o = 7 + n;
            let m = u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?) as usize;
            let face = std::str::from_utf8(b.get(o + 4..o + 4 + m)?).ok()?;
            let mut font = t::Font::new(
                family,
                t::FontWeight::from_u16(weight).unwrap_or_default(),
                t::FontStyle::from_u8(style).unwrap_or_default(),
            );
            if !face.is_empty() {
                font.cached_face_id = Some(face.to_string());
            }
            Variant::Font(font)
        }
        0x37 => {
            let bits = u64::from_le_bytes(b.get(0..8)?.try_into().ok()?);
            Variant::SecurityCapabilities(t::SecurityCapabilities::from_bits(bits))
        }
        _ => return None,
    })
}

fn to_variant(v: &PropValue, name: &str) -> Option<Variant> {
    // The wire interns Tags as a SharedString; the DOM/file type is Tags.
    if name == "Tags" {
        let bytes = match v {
            PropValue::String(text) => text.as_bytes(),
            PropValue::BinaryString(bytes) | PropValue::SharedString(bytes)
            | PropValue::CachedSharedString { bytes, .. } => bytes.as_slice(),
            _ => return None,
        };
        return Some(Variant::Tags(rbx_types::Tags::decode(bytes).ok()?));
    }
    if name.ends_with("Content") || matches!(name, "MeshId" | "TextureID" | "HSRAssetId" | "DisplayImage") {
        if let PropValue::String(uri) = v {
            return Some(Variant::Content(if uri.is_empty() {
                rbx_types::Content::default()
            } else {
                rbx_types::Content::from_uri(uri.clone())
            }));
        }
    }
    if name == "MaterialColors" {
        let bytes = match v {
            PropValue::String(text) => text.as_bytes(),
            PropValue::BinaryString(bytes)
            | PropValue::SharedString(bytes)
            | PropValue::CachedSharedString { bytes, .. } => bytes.as_slice(),
            _ => return None,
        };
        return Some(Variant::BinaryString(bytes.to_vec().into()));
    }
    if name=="Attributes" {
        let bytes=match v {PropValue::String(text)=>text.as_bytes(),PropValue::BinaryString(bytes)=>bytes.as_slice(),_=>return None};
        let attributes=if bytes.is_empty() {rbx_types::Attributes::new()} else {rbx_types::Attributes::from_reader(bytes).ok()?};
        return Some(Variant::Attributes(attributes));
    }
    if let PropValue::Typed { ty, bytes } = v {
        return typed_variant(*ty, bytes);
    }
    let variant = match v {
        PropValue::Bool(b) => Variant::Bool(*b),
        PropValue::Int(i) => i32::try_from(*i).map(Variant::Int32).unwrap_or(Variant::Int64(*i)),
        PropValue::Int64(i) => Variant::Int64(*i),
        PropValue::Float(f) => Variant::Float64(*f),
        PropValue::Float32(f) => Variant::Float32(*f),
        PropValue::String(s) => Variant::String(s.clone()),
        PropValue::BinaryString(bytes)=>Variant::BinaryString(bytes.clone().into()),
        PropValue::SharedString(bytes) | PropValue::CachedSharedString { bytes, .. }
            if name == "Source" =>
        {
            Variant::String(String::from_utf8(bytes.clone()).ok()?)
        }
        PropValue::SharedString(bytes) | PropValue::CachedSharedString { bytes, .. } => {
            Variant::SharedString(rbx_types::SharedString::new(bytes.clone()))
        }
        PropValue::Enum(e) | PropValue::EnumItem { value: e, .. } => Variant::Enum(rbx_types::Enum::from_u32(*e)),
        PropValue::Vector2([x, y]) => Variant::Vector2(rbx_types::Vector2::new(*x, *y)),
        PropValue::Vector3([x, y, z]) => Variant::Vector3(rbx_types::Vector3::new(*x, *y, *z)),
        PropValue::Color3([r, g, b]) => Variant::Color3(rbx_types::Color3::new(*r, *g, *b)),
        PropValue::Color3uint8([r, g, b]) => {
            Variant::Color3uint8(rbx_types::Color3uint8::new(*r, *g, *b))
        }
        PropValue::CFrame { pos, rot } => Variant::CFrame(rbx_types::CFrame::new(
            rbx_types::Vector3::new(pos[0], pos[1], pos[2]),
            rbx_types::Matrix3::new(
                rbx_types::Vector3::new(rot[0], rot[1], rot[2]),
                rbx_types::Vector3::new(rot[3], rot[4], rot[5]),
                rbx_types::Vector3::new(rot[6], rot[7], rot[8]),
            ),
        )),
        PropValue::Ref(_) | PropValue::NetAssetHandle(_) | PropValue::Raw(_) | PropValue::Typed { .. } | PropValue::SharedHash(_) | PropValue::Array(_) | PropValue::Dictionary(_) => return None,
    };
    Some(match (name, variant) {
        ("WorldPivotData", Variant::CFrame(cf)) => Variant::OptionalCFrame(Some(cf)),
        (_, value) => value,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A collaborator's new instance naming a parent this client already
    /// deleted is parked, not inserted (inserting under the stale referent
    /// panicked the editor in a live join).
    #[test]
    fn new_instance_under_a_deleted_parent_does_not_panic() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance { id: 1, class: "DataModel".into(), parent: None, props: vec![] });
        m.apply(RepOp::NewInstance { id: 2, class: "Workspace".into(), parent: Some(1), props: vec![] });
        m.apply(RepOp::NewInstance { id: 3, class: "Folder".into(), parent: Some(2), props: vec![] });
        m.apply(RepOp::DeleteInstance { id: 3 });
        m.apply(RepOp::NewInstance { id: 4, class: "Part".into(), parent: Some(3), props: vec![] });
        assert!(m.dom.descendants().all(|i| i.class.as_str() != "Part"));
    }

    /// A Model's scale arrives as ScaleFactor and is kept as Model.Scale
    /// (what Model:GetScale and the Animator read), as a file's is.
    #[test]
    fn model_scale_factor_is_kept_as_scale() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance { id: 1, class: "DataModel".into(), parent: None, props: vec![] });
        m.apply(RepOp::NewInstance { id: 2, class: "Model".into(), parent: Some(1), props: vec![("ScaleFactor".into(), PropValue::Float32(0.042))] });
        let r = m.reference(2).unwrap();
        let props = &m.dom.get_by_ref(r).unwrap().properties;
        assert_eq!(props.get(&ustr("Scale")), Some(&Variant::Float32(0.042)));
        assert!(props.get(&ustr("ScaleFactor")).is_none());
    }

    #[test]
    fn live_mesh_group_keeps_the_mesh_child_name() {
        let mut model = LiveModel::new();
        for (id, class, parent, name) in [
            (1, "DataModel", None, None),
            (2, "Model", Some(1), Some("MeshGroup")),
            (3, "Part", Some(2), Some("Handle")),
            (4, "SpecialMesh", Some(3), None),
            (5, "SpecialMesh", Some(3), Some("CustomMesh")),
        ] {
            model.apply(RepOp::NewInstance {
                id,
                class: class.into(),
                parent,
                props: name
                    .map(|name| ("Name".into(), PropValue::String(name.into())))
                    .into_iter()
                    .collect(),
            });
        }

        let mesh_group = model.reference(2).unwrap();
        let mut dom = model.dom;
        let clone = dom.clone_within(mesh_group);
        let handle = dom.get_by_ref(clone).unwrap().children()[0];
        let meshes: Vec<_> = dom
            .get_by_ref(handle)
            .unwrap()
            .children()
            .iter()
            .map(|child| dom.get_by_ref(*child).unwrap().name.as_str())
            .collect();
        assert_eq!(meshes, ["Mesh", "CustomMesh"]);
    }

    #[test]
    fn omitted_names_use_constructor_defaults_and_explicit_names_win() {
        let mut m = LiveModel::new();
        for (class, expected) in [("BindableEvent", "Event"), ("BindableFunction", "Function"), ("WedgePart", "Wedge"), ("CornerWedgePart", "CornerWedge"), ("UnionOperation", "Union"), ("Part", "Part"), ("LocalScript", "LocalScript"), ("IntValue", "Value"), ("SpecialMesh", "Mesh"), ("BodyColors", "Body Colors"), ("TrussPart", "Truss"), ("TeleportOptions", "Instance")] {
            let r = m.insert_child(m.dom.root_ref(), 1, ustr(class), Vec::new());
            assert_eq!(m.dom.get_by_ref(r).unwrap().name, expected);
            let r = m.insert_child(m.dom.root_ref(), 2, ustr(class), vec![prepare_prop("Name", PropValue::String("".into()))]);
            assert_eq!(m.dom.get_by_ref(r).unwrap().name, "");
        }
        // Names are applied in order: the last one sent stays.
        let names = ["First", "Second"].map(|n| prepare_prop("Name", PropValue::String(n.into())));
        let r = m.insert_child(m.dom.root_ref(), 3, ustr("Part"), names.into());
        assert_eq!(m.dom.get_by_ref(r).unwrap().name, "Second");
    }

    /// MeshPart's TextureContent stays TextureContent (Document::prop reads
    /// TextureID through it, as a string), and replaces a kept TextureID.
    #[test]
    fn mesh_part_content_keeps_its_name() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance { id: 1, class: "DataModel".into(), parent: None, props: vec![] });
        m.apply(RepOp::NewInstance { id: 2, class: "MeshPart".into(), parent: Some(1), props: vec![] });
        let r = m.reference(2).unwrap();
        m.dom.get_by_ref_mut(r).unwrap().properties.insert(rbx_dom_weak::ustr("TextureID"), Variant::String("old".into()));
        m.apply(RepOp::ChangeProperty { id: 2, name: "TextureContent".into(), value: PropValue::String("rbxassetid://12345678".into()) });
        let props = &m.dom.get_by_ref(r).unwrap().properties;
        assert!(props.get(&rbx_dom_weak::ustr("TextureID")).is_none());
        assert_eq!(
            props.get(&rbx_dom_weak::ustr("TextureContent")),
            Some(&Variant::Content(rbx_types::Content::from_uri("rbxassetid://12345678")))
        );
    }

    /// These asset links arrive as text, in a new instance or as a later
    /// change, and have to be stored as Content. Kept as text, they stopped a
    /// .rbxl save, and with PackageIdSerialize a saved .rbxlx didn't open.
    #[test]
    fn live_asset_links_can_be_saved_and_opened_again() {
        use rbx_types::Content;
        use rustudio_core::doc::Document;
        for (class, wire, name) in [
            ("PackageLink", "PackageIdSerialize", "PackageContent"),
            ("PackageLink", "PackageContentSerialize", "PackageContent"),
            ("InputBinding", "DisplayImage", "DisplayImage"),
        ] {
            let stored = |dom: &WeakDom| {
                let inst = dom.descendants().find(|i| i.class == class).unwrap();
                inst.properties.get(&ustr(name)).cloned()
            };
            let mut m = LiveModel::new();
            m.apply(RepOp::NewInstance { id: 1, class: "DataModel".into(), parent: None, props: vec![] });
            m.apply(RepOp::NewInstance { id: 2, class: "Workspace".into(), parent: Some(1), props: vec![] });
            for (step, uri) in ["rbxassetid://9111823334", "rbxassetid://12345678", ""].into_iter().enumerate() {
                let value = PropValue::String(uri.into());
                m.apply(match step {
                    0 => RepOp::NewInstance { id: 3, class: class.into(), parent: Some(2), props: vec![(wire.into(), value)] },
                    _ => RepOp::ChangeProperty { id: 3, name: wire.into(), value },
                });
                let link = if uri.is_empty() { Content::none() } else { Content::from_uri(uri) };
                let link = Some(Variant::Content(link));
                assert_eq!(stored(m.dom()), link, "{wire} {uri:?}");
                let doc = Document::from_play_dom(m.dom().clone(), "Live".into());
                for xml in [false, true] {
                    let bytes = doc.encode_all(xml).unwrap_or_else(|e| panic!("{wire} {uri:?}, xml {xml}: {e}"));
                    let saved = Document::decode(&bytes).unwrap_or_else(|e| panic!("{wire} {uri:?}, xml {xml}: {e}"));
                    assert_eq!(stored(&saved), link, "{wire} {uri:?}, xml {xml}");
                }
            }
        }
    }

    /// SetAttribute(name, nil) arrives as the nil type byte alone (captured
    /// run r1, the attributes step): it removes the attribute.
    #[test]
    fn a_nil_attribute_body_removes_it() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance { id: 1, class: "DataModel".into(), parent: None, props: vec![] });
        m.apply(RepOp::NewInstance { id: 2, class: "Folder".into(), parent: Some(1), props: vec![] });
        let attrs = |m: &LiveModel| match m.dom.get_by_ref(m.reference(2).unwrap()).unwrap().properties.get(&rbx_dom_weak::ustr("Attributes")) {
            Some(Variant::Attributes(a)) => a.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
            _ => vec![],
        };
        m.apply(RepOp::ChangeAttribute { id: 2, name: "a_bool".into(), value: vec![0x03, 1] });
        m.apply(RepOp::ChangeAttribute { id: 2, name: "b".into(), value: vec![0x03, 0] });
        assert_eq!(attrs(&m), ["a_bool", "b"]);
        m.apply(RepOp::ChangeAttribute { id: 2, name: "a_bool".into(), value: vec![0x01] });
        assert_eq!(attrs(&m), ["b"]);
    }

    /// Every listed service exists, as in Studio (the server never sends an
    /// empty ReplicatedFirst); one the server sends later fills that one.
    #[test]
    fn listed_services_exist_and_their_records_fill_them() {
        let mut m = LiveModel::new();
        m.apply(RepOp::Services(vec![(0x20, "ReplicatedFirst".into()), (0x21, "Lighting".into()), (0xe, "Workspace".into())]));
        let count = |m: &LiveModel, class: &str| m.dom.descendants().filter(|i| i.class.as_str() == class).count();
        assert_eq!(count(&m, "ReplicatedFirst"), 1);
        let rf = m.reference(0x20).unwrap();
        assert_eq!(m.dom.get_by_ref(rf).unwrap().name, "ReplicatedFirst");
        assert_eq!(m.dom.get_by_ref(rf).unwrap().parent(), m.dom.root_ref());
        // The services arrive with the DataModel's referent as their parent.
        m.apply(RepOp::NewInstance { id: 0xe, class: "Workspace".into(), parent: Some(0xd), props: vec![] });
        m.apply(RepOp::NewInstance {
            id: 0x21,
            class: "Lighting".into(),
            parent: Some(0xd),
            props: vec![("GlobalShadows".into(), PropValue::Bool(true))],
        });
        m.apply(RepOp::NewInstance { id: 0x30, class: "Folder".into(), parent: Some(0x20), props: vec![] });
        assert_eq!(count(&m, "Lighting"), 1);
        assert_eq!(count(&m, "Workspace"), 1);
        let lighting = m.reference(0x21).unwrap();
        assert_eq!(m.dom.get_by_ref(lighting).unwrap().parent(), m.dom.root_ref());
        assert_eq!(m.dom.get_by_ref(lighting).unwrap().properties.get(&rbx_dom_weak::ustr("GlobalShadows")), Some(&Variant::Bool(true)));
        assert_eq!(m.dom.get_by_ref(m.reference(0x30).unwrap()).unwrap().parent(), rf);
    }

    #[test]
    fn local_create_echo_updates_the_existing_instance() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance {
            id: 1,
            class: "DataModel".into(),
            parent: None,
            props: vec![],
        });
        let r = m.dom.insert(
            m.dom.root_ref(),
            InstanceBuilder::new("Folder").with_name("Local"),
        );
        let id = (12u64 << 32) | 1;
        m.bind_local(id, r);
        m.apply(RepOp::NewInstance {
            id,
            class: "Folder".into(),
            parent: Some(1),
            props: vec![("Name".into(), PropValue::String("Echo".into()))],
        });
        assert_eq!(m.dom.root().children(), &[r]);
        assert_eq!(m.dom.get_by_ref(r).unwrap().name, "Echo");
        m.bind_local(id + 1, r);
        assert!(m.reference(id).is_none());
        m.apply(RepOp::DeleteInstance { id });
        assert!(m.dom.get_by_ref(r).is_some());
    }

    #[test]
    fn builds_tree_from_ops_including_out_of_order() {
        let mut m = LiveModel::new();
        // Root DataModel (no parent).
        m.apply(RepOp::NewInstance {
            id: 1,
            class: "DataModel".into(),
            parent: None,
            props: vec![],
        });
        // Child arrives BEFORE its parent (Part before Workspace).
        m.apply(RepOp::NewInstance {
            id: 3,
            class: "Part".into(),
            parent: Some(2),
            props: vec![("Name".into(), PropValue::String("Brick".into()))],
        });
        // Now the parent (Workspace under root).
        m.apply(RepOp::NewInstance {
            id: 2,
            class: "Workspace".into(),
            parent: Some(1),
            props: vec![("Name".into(), PropValue::String("Workspace".into()))],
        });
        // The orphan should now be attached.
        assert_eq!(m.instance_count(), 3);

        let root = m.dom().root_ref();
        let ws = m.dom().get_by_ref(root).unwrap().children()[0];
        let ws_inst = m.dom().get_by_ref(ws).unwrap();
        assert_eq!(ws_inst.class, "Workspace");
        assert_eq!(ws_inst.children().len(), 1);
        let part = m.dom().get_by_ref(ws_inst.children()[0]).unwrap();
        assert_eq!(part.class, "Part");
        assert_eq!(part.name, "Brick");
    }

    #[test]
    fn shared_sources_and_forward_object_references_are_preserved() {
        let mut model = LiveModel::new();
        model.apply(RepOp::NewInstance {
            id: 1,
            class: "DataModel".into(),
            parent: None,
            props: vec![],
        });
        model.apply(RepOp::NewInstance {
            id: 2,
            class: "LocalScript".into(),
            parent: Some(1),
            props: vec![
                (
                    "Source".into(),
                    PropValue::SharedString(b"return 42".to_vec()),
                ),
                ("Object".into(), PropValue::Ref(Some(3))),
            ],
        });
        model.apply(RepOp::NewInstance {
            id: 3,
            class: "Part".into(),
            parent: Some(1),
            props: vec![],
        });
        let script = model.refs.get(2).unwrap();
        let part = model.refs.get(3).unwrap();
        let inst = model.dom.get_by_ref(script).unwrap();
        assert_eq!(
            inst.properties.get(&"Source".into()),
            Some(&Variant::String("return 42".into()))
        );
        assert_eq!(
            inst.properties.get(&"Object".into()),
            Some(&Variant::Ref(part))
        );
        model.apply(RepOp::ChangeProperty {
            id: 2,
            name: "Object".into(),
            value: PropValue::Ref(Some(4)),
        });
        model.apply(RepOp::ChangeProperty {
            id: 2,
            name: "Object".into(),
            value: PropValue::Ref(None),
        });
        model.apply(RepOp::NewInstance {
            id: 4,
            class: "Part".into(),
            parent: Some(1),
            props: vec![],
        });
        assert_eq!(
            model
                .dom
                .get_by_ref(script)
                .unwrap()
                .properties
                .get(&"Object".into()),
            Some(&Variant::Ref(Ref::none()))
        );
    }

    /// A Team Create stream can send an instance before the one a reference
    /// of it names (an AnimationConstraint before the next part's rig
    /// attachment): the reference is filled in when that instance arrives,
    /// and reported, so the editor's copy, which took the constraint with a
    /// nil Attachment0, gets it too.
    #[test]
    fn a_forward_reference_filled_in_later_is_reported() {
        let mut m = LiveModel::new();
        let new = |id: u64, class: &str, parent: u64, props: Vec<(String, PropValue)>| RepOp::NewInstance {
            id,
            class: class.into(),
            parent: Some(parent),
            props,
        };
        m.apply(RepOp::NewInstance { id: 1, class: "DataModel".into(), parent: None, props: vec![] });
        m.apply(new(2, "MeshPart", 1, vec![]));
        m.apply(new(
            3,
            "AnimationConstraint",
            2,
            vec![("Attachment0".into(), PropValue::Ref(Some(5))), ("Attachment1".into(), PropValue::Ref(Some(4)))],
        ));
        m.apply(new(4, "Attachment", 2, vec![]));
        // Attachment1 named an instance that came later in the same stream.
        let joint = m.reference(3).unwrap();
        assert_eq!(m.take_resolved_refs(), vec![(joint, rbx_dom_weak::ustr("Attachment1"))]);
        m.apply(new(6, "MeshPart", 1, vec![]));
        m.apply(new(5, "Attachment", 6, vec![]));
        assert_eq!(m.take_resolved_refs(), vec![(joint, rbx_dom_weak::ustr("Attachment0"))]);
        let a0 = m.reference(5).unwrap();
        assert_eq!(m.dom().get_by_ref(joint).unwrap().properties.get(&rbx_dom_weak::ustr("Attachment0")), Some(&Variant::Ref(a0)));
        // A reference superseded before its instance came is not reported.
        m.apply(RepOp::ChangeProperty { id: 3, name: "Attachment0".into(), value: PropValue::Ref(Some(8)) });
        m.apply(RepOp::ChangeProperty { id: 3, name: "Attachment0".into(), value: PropValue::Ref(Some(5)) });
        m.apply(new(8, "Attachment", 6, vec![]));
        assert!(m.take_resolved_refs().is_empty());
    }

    #[test]
    fn property_change_and_delete() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance {
            id: 1,
            class: "DataModel".into(),
            parent: None,
            props: vec![],
        });
        m.apply(RepOp::NewInstance {
            id: 2,
            class: "Part".into(),
            parent: Some(1),
            props: vec![("Name".into(), PropValue::String("P".into()))],
        });
        m.apply(RepOp::ChangeProperty {
            id: 2,
            name: "Anchored".into(),
            value: PropValue::Bool(true),
        });
        let root = m.dom().root_ref();
        let part = m.dom().get_by_ref(root).unwrap().children()[0];
        let anchored = m
            .dom()
            .get_by_ref(part)
            .unwrap()
            .properties
            .iter()
            .find(|(k, _)| k.as_str() == "Anchored")
            .map(|(_, v)| v.clone());
        assert!(matches!(anchored, Some(Variant::Bool(true))));
        m.apply(RepOp::DeleteInstance { id: 2 });
        assert_eq!(m.dom().get_by_ref(root).unwrap().children().len(), 0);
    }

    /// ReplicatedFirst is only in SET_GLOBALS' service table; its children
    /// name it as parent and must not stay parked (Place A: ReplicatedFirst.First
    /// never showed, so a plugin re-added it under a local ReplicatedFirst).
    #[test]
    fn listed_services_hold_their_children_and_bind_local_copies() {
        use crate::replicator::{top_services, SchemaClass};
        let class = |name: &str| SchemaClass { name: name.into(), props: vec![], events: vec![] };
        let schema = crate::replicator::Schema {
            classes: vec![class("Folder"), class("ReplicatedFirst"), class("Workspace"), class("Lighting")],
            ..Default::default()
        };
        // flags, terrain flag, 5 bytes, peer scope 8, u32 0, count 3, then
        // (reference, u16 class, two flags) as in the Place A join capture.
        let mut body = vec![1, 0, 0, 0, 0, 0, 1, 8, 0, 0, 0, 0, 3];
        for (id, class) in [(0x2110u32, 1u16), (0xe, 2), (0x3d6d, 3)] {
            body.push(1);
            body.extend_from_slice(&id.to_le_bytes());
            body.extend_from_slice(&class.to_le_bytes());
            body.extend_from_slice(&[1, 1]);
        }
        let services = top_services(&schema, &body).unwrap();
        assert_eq!(services[0], (0x2110, "ReplicatedFirst".to_string()));
        assert!(top_services(&schema, &body[..body.len() - 1]).is_err());

        let mut m = LiveModel::new();
        m.apply(RepOp::Services(services));
        // A child of ReplicatedFirst before Workspace (and the DataModel) is known.
        m.apply(RepOp::NewInstance { id: 0x2f13, class: "Folder".into(), parent: Some(0x2110), props: vec![("Name".into(), PropValue::String("First".into()))] });
        m.apply(RepOp::NewInstance { id: 0xe, class: "Workspace".into(), parent: Some(0xd), props: vec![] });
        m.apply(RepOp::NewInstance { id: 0x3d6d, class: "Lighting".into(), parent: Some(0xd), props: vec![] });
        let root = m.dom().root_ref();
        let first = m.dom().get_by_ref(m.reference(0x2f13).unwrap()).unwrap();
        let rf = m.dom().get_by_ref(first.parent()).unwrap();
        assert_eq!((rf.class.as_str(), rf.parent()), ("ReplicatedFirst", root));
        assert_eq!(m.dom().get_by_ref(m.reference(0x3d6d).unwrap()).unwrap().parent(), root, "services still bind under the root");
        assert_eq!(m.dom().get_by_ref(root).unwrap().children().len(), 3);
        assert_eq!(m.unbound_service("ReplicatedFirst"), None, "already bound");
        // A locally made copy (GetService before the list) is the one bound.
        let mut m = LiveModel::new();
        let root = m.dom().root_ref();
        let local = m.dom_mut().insert(root, InstanceBuilder::new("ReplicatedFirst"));
        m.apply(RepOp::Services(vec![(0x2110, "ReplicatedFirst".into())]));
        assert_eq!(m.server_id(local), Some(0x2110));
        assert_eq!(m.dom().root().children().len(), 1);
        // Unbound again (its server copy deleted), it is free to bind.
        m.unbind(local);
        assert_eq!(m.server_id(local), None);
        assert_eq!(m.unbound_service("ReplicatedFirst"), Some(0x2110));
        m.bind_local(0x2110, local);
        assert_eq!(m.unbound_service("ReplicatedFirst"), None);
    }

    /// A listed service's own record parked before the DataModel's referent
    /// is known, then a child of it (which makes the service early), then
    /// Workspace: one service, with the server's properties and the child
    /// (a test place join 2026-11-20 had two Lightings, the child
    /// one without TimeOfDay, so the view showed 14:00 for a night place).
    #[test]
    fn a_parked_service_record_fills_the_service_made_for_its_children() {
        let mut m = LiveModel::new();
        m.apply(RepOp::Services(vec![(0x3d6d, "Lighting".into()), (0xe, "Workspace".into())]));
        let tod = vec![("TimeOfDay".to_string(), PropValue::String("02:48:00".into()))];
        m.apply(RepOp::NewInstance { id: 0x3d6d, class: "Lighting".into(), parent: Some(0xd), props: tod });
        m.apply(RepOp::NewInstance { id: 0x4000, class: "Sky".into(), parent: Some(0x3d6d), props: vec![] });
        m.apply(RepOp::NewInstance { id: 0xe, class: "Workspace".into(), parent: Some(0xd), props: vec![] });
        let root = m.dom().root_ref();
        let lightings: Vec<Ref> = m.dom().get_by_ref(root).unwrap().children().iter().copied()
            .filter(|c| m.dom().get_by_ref(*c).unwrap().class == "Lighting").collect();
        assert_eq!(lightings.len(), 1, "one Lighting, as the server has");
        let l = m.dom().get_by_ref(lightings[0]).unwrap();
        assert_eq!(m.reference(0x3d6d), Some(lightings[0]));
        assert_eq!(l.properties.get(&rbx_dom_weak::ustr("TimeOfDay")), Some(&Variant::String("02:48:00".into())));
        assert_eq!(l.children().len(), 1, "the Sky stays under it");
        // A ClockTime kept locally (a script's write) gives way to the
        // server's next TimeOfDay: Studio holds one time of day.
        m.dom_mut().get_by_ref_mut(lightings[0]).unwrap().properties.insert(rbx_dom_weak::ustr("ClockTime"), Variant::Float32(14.0));
        // Later changes reach the same instance.
        m.apply(RepOp::ChangeProperty { id: 0x3d6d, name: "TimeOfDay".into(), value: PropValue::String("21:00:00".into()) });
        let l = m.dom().get_by_ref(lightings[0]).unwrap();
        assert_eq!(l.properties.get(&rbx_dom_weak::ustr("TimeOfDay")), Some(&Variant::String("21:00:00".into())));
        assert_eq!(l.properties.get(&rbx_dom_weak::ustr("ClockTime")), None, "the stale ClockTime is gone");
    }

    #[test]
    fn omitted_effect_names_are_the_constructor_defaults() {
        let mut m = LiveModel::new();
        for (class, expected) in [("BloomEffect", "Bloom"), ("ColorCorrectionEffect", "ColorCorrection"), ("DepthOfFieldEffect", "DepthOfField"), ("SunRaysEffect", "SunRays"), ("BlurEffect", "Blur"), ("TouchTransmitter", "TouchInterest"), ("Atmosphere", "Atmosphere")] {
            let id = 0x9000 + expected.len() as u64 * 7 + class.len() as u64;
            m.apply(RepOp::NewInstance { id, class: class.into(), parent: None, props: vec![] });
            if let Some(r) = m.reference(id).filter(|r| *r != m.dom().root_ref()) {
                assert_eq!(m.dom().get_by_ref(r).unwrap().name, expected, "{class}");
            }
        }
        assert_eq!(default_instance_name("Part"), "Part");
    }

    /// Two instances sent under one referent (a referent handed out twice):
    /// both stay visible, neither keeps the referent, and it is reported.
    #[test]
    fn one_referent_for_two_instances_binds_neither() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance { id: 1, class: "DataModel".into(), parent: None, props: vec![] });
        m.apply(RepOp::NewInstance { id: 2, class: "Folder".into(), parent: Some(1), props: vec![("Name".into(), PropValue::String("Game".into()))] });
        let x = (5u64 << 32) | 4;
        let named = |n: &str| vec![("Name".to_string(), PropValue::String(n.into()))];
        m.apply(RepOp::NewInstance { id: x, class: "Folder".into(), parent: Some(2), props: named("LocalMapAssets") });
        let folder = m.reference(x).unwrap();
        // The same referent again for the same class is an update, as before.
        m.apply(RepOp::NewInstance { id: x, class: "Folder".into(), parent: Some(2), props: named("LocalMapAssets") });
        assert!(m.take_conflicts().is_empty());
        m.apply(RepOp::NewInstance { id: x, class: "ModuleScript".into(), parent: Some(2), props: named("Audio") });
        let conflicts = m.take_conflicts();
        assert_eq!(conflicts.len(), 1);
        let (id, first, second) = conflicts[0];
        assert_eq!((id, first), (x, folder));
        assert_eq!(m.dom().get_by_ref(first).unwrap().name, "LocalMapAssets", "the folder keeps its own name");
        assert_eq!(m.dom().get_by_ref(second).unwrap().class.as_str(), "ModuleScript");
        assert_eq!((m.server_id(first), m.server_id(second)), (None, None));
        assert!(m.lost_referent(first) && m.lost_referent(second));
    }

    /// The constructor names past the short list (a SpecialMesh left as
    /// "Mesh" comes without a Name); an explicit Name still wins, and a
    /// parked child gets the same treatment.
    #[test]
    fn default_names_apply_to_direct_and_parked_children() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance { id: 1, class: "DataModel".into(), parent: None, props: vec![] });
        // The mesh arrives before its part: parked, then attached under the part.
        m.apply(RepOp::NewInstance { id: 3, class: "SpecialMesh".into(), parent: Some(2), props: vec![] });
        m.apply(RepOp::NewInstance { id: 4, class: "StringValue".into(), parent: Some(2), props: vec![("Name".into(), PropValue::String("Named".into()))] });
        assert_eq!(m.parked_count(), 2);
        assert_eq!(m.parked_sample(1).len(), 1);
        m.apply(RepOp::NewInstance { id: 2, class: "Part".into(), parent: Some(1), props: vec![("Name".into(), PropValue::String("ring".into()))] });
        m.apply(RepOp::NewInstance { id: 5, class: "WedgePart".into(), parent: Some(1), props: vec![] });
        let part = m.reference(2).unwrap();
        let kids: Vec<(String, String)> = m
            .dom()
            .get_by_ref(part)
            .unwrap()
            .children()
            .iter()
            .map(|c| {
                let i = m.dom().get_by_ref(*c).unwrap();
                (i.class.to_string(), i.name.clone())
            })
            .collect();
        assert_eq!(kids, vec![("SpecialMesh".to_string(), "Mesh".to_string()), ("StringValue".to_string(), "Named".to_string())]);
        assert_eq!(m.dom().get_by_ref(m.reference(5).unwrap()).unwrap().name, "Wedge");
        assert_eq!(m.parked_count(), 0);
    }

    #[test]
    fn sound_pitch_updates_playback_speed_without_affecting_audio_pitch_shifter() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance { id: 1, class: "DataModel".into(), parent: None, props: vec![] });
        m.apply(RepOp::NewInstance {
            id: 2,
            class: "Sound".into(),
            parent: Some(1),
            props: vec![("Pitch".into(), PropValue::Float32(1.5))],
        });
        let snd = m.reference(2).unwrap();
        assert_eq!(
            m.dom().get_by_ref(snd).unwrap().properties.get(&ustr("PlaybackSpeed")),
            Some(&Variant::Float32(1.5))
        );
        assert!(m.dom().get_by_ref(snd).unwrap().properties.get(&ustr("Pitch")).is_none());

        m.dom_mut().get_by_ref_mut(snd).unwrap().properties.insert(ustr("Pitch"), Variant::Float32(0.5));
        m.apply(RepOp::ChangeProperty {
            id: 2,
            name: "Pitch".into(),
            value: PropValue::Float32(2.0),
        });
        assert_eq!(
            m.dom().get_by_ref(snd).unwrap().properties.get(&ustr("PlaybackSpeed")),
            Some(&Variant::Float32(2.0))
        );
        assert!(m.dom().get_by_ref(snd).unwrap().properties.get(&ustr("Pitch")).is_none());

        m.apply(RepOp::NewInstance {
            id: 3,
            class: "AudioPitchShifter".into(),
            parent: Some(1),
            props: vec![("Pitch".into(), PropValue::Float32(1.25))],
        });
        let aps = m.reference(3).unwrap();
        assert_eq!(
            m.dom().get_by_ref(aps).unwrap().properties.get(&ustr("Pitch")),
            Some(&Variant::Float32(1.25))
        );
        assert!(m.dom().get_by_ref(aps).unwrap().properties.get(&ustr("PlaybackSpeed")).is_none());
    }
}
