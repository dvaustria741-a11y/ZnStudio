//! A Play peer sees the already filtered host-side client document. Its IDs
//! are the wire IDs. Neither server refs nor guest-local refs are trusted
//! as names for objects in a different DataModel.
use super::*;
use rbx_dom_weak::{Ustr, WeakDom};
use rustudio_core::doc::{Mark, Marks, Reader};
use rustudio_core::{terrain::Voxels, terrain_store};
use rustudio_engine::runtime::{RemoteMsg, Xfer};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub(super) enum CallKind {
    Event,
    Unreliable,
    Invoke(u64),
    Reply(u64, bool),
    Tool(bool),
}

#[derive(Serialize, Deserialize)]
pub(super) struct Call {
    pub inst: Ref,
    pub kind: CallKind,
    pub args: Vec<Xfer>,
}

impl Call {
    pub fn from_vm(msg: RemoteMsg, refs: &rustudio_core::RefMap) -> Option<Self> {
        let kind = match msg.kind {
            RemoteKind::Event => CallKind::Event,
            RemoteKind::UnreliableEvent => CallKind::Unreliable,
            RemoteKind::Invoke(id) => CallKind::Invoke(id),
            RemoteKind::Reply(id, ok) => CallKind::Reply(id, ok),
            RemoteKind::ToolEvent(name) => CallKind::Tool(name == "Activated"),
        };
        let inst = if matches!(kind, CallKind::Reply(..)) {
            Ref::none()
        } else {
            *refs.get(&msg.inst)?
        };
        let mut args = msg.args;
        for arg in &mut args {
            arg.remap_refs(&|r| refs.get(&r).copied());
        }
        Some(Self { inst, kind, args })
    }
}

#[derive(Serialize, Deserialize)]
pub(super) enum Motion {
    Pose(Xform),
    Linear(Vec3),
    Angular(Vec3, bool),
}

#[derive(Serialize, Deserialize)]
pub(super) enum ToHost {
    Simulated(Vec<super::bodies::State>),
    Predict(Vec<Ref>),
    Input(rustudio_engine::input_stream::InputFrame),
    Bodies(Vec<(Ref, Motion)>),
    Calls(Vec<Call>),
    Movement([f32; 3], bool),
    Stream(u64, [f32; 3]),
    CancelStream(u64),
    Tracks(Ref, Vec<rustudio_engine::anim_replicate::ClientTrackSnap>),
    MemoryPressure(bool),
    TouchInterest(Vec<Ref>),
    Collected(Vec<(Ref, u64)>),
}

#[derive(Serialize, Deserialize)]
pub(super) struct Update {
    pub simulation: Option<Box<super::simulation::Frame>>,
    pub lifecycle: Vec<(Ref, PlayerSignal, Ref)>,
    pub bodies: Vec<super::bodies::Grant>,
    pub ack: Option<super::sync::Ack>,
    pub schemas: super::input::Schemas,
    pub welcome: Option<(String, Ref)>,
    pub rtt: Option<f32>,
    pub persistent_loaded: bool,
    pub changes: Vec<Change>,
    pub scripts: Vec<Ref>,
    pub calls: Vec<Call>,
    pub streamed: Vec<u64>,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Change {
    Create {
        id: Ref,
        parent: Ref,
        class: String,
        name: String,
        props: Vec<(String, Variant)>,
    },
    Refresh(Ref, String, Vec<(String, Variant)>),
    Set(Ref, String, Option<Variant>),
    /// Solver motion bypasses Changed and respects guest-local anchoring.
    Moved(Ref, rbx_dom_weak::types::CFrame),
    Attribute(Ref, String, Option<Variant>),
    Parent(Ref, Ref),
    Remove(Ref),
    Park(Ref, u64),
    Departure(replicate::Departure),
    Terrain(
        Ref,
        Vec<[i32; 3]>,
        #[serde(serialize_with = "blob")] Vec<u8>,
    ),
}

fn blob<S: serde::Serializer>(v: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_bytes(v)
}

pub(super) fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, String> {
    rmp_serde::to_vec(value).map_err(|e| format!("Cannot encode Play frame: {e}"))
}

pub(super) fn decode<T: serde::de::DeserializeOwned>(data: &[u8]) -> Result<T, String> {
    let mut codec = rmp_serde::Deserializer::from_read_ref(data);
    codec.set_max_depth(128);
    T::deserialize(&mut codec).map_err(|e| format!("Invalid Play frame: {e}"))
}

#[derive(Default)]
pub(super) struct Publisher {
    // Child -> parent at the last publication. Only a tree edit needs
    // membership checks. Ordinary physics ticks touch changed properties.
    parents: HashMap<Ref, Ref>,
    children: HashMap<Ref, HashSet<Ref>>,
    // The last reliable publication of this peer's filtered terrain.
    // Never transmit a process-local stand-in or use another peer's base.
    terrain: Option<(Ref, u64, u64)>,
}

impl Publisher {
    fn property(&mut self, d: &Document, r: Ref, key: Ustr, incremental: bool) -> Option<Change> {
        let i = d.dom.get_by_ref(r)?;
        if key == "SmoothGrid" {
            let grid = self.terrain.take();
            if let Some(Variant::BinaryString(raw)) = i.properties.get(&key) {
                if let Some(shared) = terrain_store::resolve(raw.as_ref()) {
                    let Ok(shared) = shared else {
                        return Some(Change::Set(r, key.to_string(), None));
                    };
                    let base = grid
                        .and_then(|(old, store, rev)| (incremental && old == r && store == shared.id()).then_some(rev));
                    let patch = shared.encode_since(base);
                    self.terrain = Some((r, shared.id(), patch.revision));
                    if let Some(keys) = patch.keys {
                        return (!keys.is_empty()).then_some(Change::Terrain(r, keys, patch.bytes));
                    }
                    return Some(Change::Set(
                        r,
                        key.to_string(),
                        Some(Variant::BinaryString(patch.bytes.into())),
                    ));
                }
            }
        }
        let value = if key == "Name" {
            Some(Variant::String(i.name.clone()))
        } else if key == "Source"
            && i.class == "Script"
            && rustudio_render::scene::enum_u32(d.prop(r, "RunContext")) != Some(2)
        {
            None
        } else {
            i.properties.get(&key).cloned()
        };
        Some(Change::Set(r, key.to_string(), value))
    }

    fn visit(&mut self, d: &Document, r: Ref, resync: bool, out: &mut Vec<Change>) {
        let Some(i) = d.dom.get_by_ref(r) else { return };
        let old = self.parents.insert(r, i.parent());
        if old != Some(i.parent()) {
            if let Some(p) = old {
                self.unlink(p, r);
                out.push(Change::Parent(r, i.parent()));
            }
            self.children.entry(i.parent()).or_default().insert(r);
        }
        if old.is_none() || resync {
            let props = i
                .properties
                .iter()
                .filter_map(|(key, _)| match self.property(d, r, *key, false)? {
                    Change::Set(_, name, Some(v)) => Some((name, v)),
                    _ => None,
                })
                .collect();
            if old.is_none() {
                out.push(Change::Create {
                    id: r,
                    parent: i.parent(),
                    class: i.class.to_string(),
                    name: i.name.clone(),
                    props,
                });
            } else {
                out.push(Change::Refresh(r, i.name.clone(), props));
            }
        }
    }

    fn unlink(&mut self, parent: Ref, r: Ref) {
        if let Some(children) = self.children.get_mut(&parent) {
            children.remove(&r);
            if children.is_empty() {
                self.children.remove(&parent);
            }
        }
    }

    fn remove(&mut self, root: Ref, out: &mut Vec<Change>, parked: &impl Fn(Ref) -> Option<u64>) {
        let Some(&p) = self.parents.get(&root) else {
            return;
        };
        self.unlink(p, root);
        // A previously visible child may have streamed out in the same
        // tick that its parent was deleted, or vice versa. Split only at
        // boundaries and remove nested subtrees before their old parents.
        let first = out.len();
        let mut stack = vec![(root, None)];
        while let Some((r, parent_epoch)) = stack.pop() {
            let epoch = parked(r);
            if r == root || epoch != parent_epoch {
                out.push(match epoch {
                    Some(epoch) => Change::Park(r, epoch),
                    None => Change::Remove(r),
                });
            }
            self.parents.remove(&r);
            if let Some(children) = self.children.remove(&r) {
                stack.extend(children.into_iter().map(|c| (c, epoch)));
            }
        }
        out[first..].reverse();
    }

    pub fn published(&self, id: Ref) -> bool {
        self.parents.contains_key(&id)
    }

    #[cfg(test)]
    pub fn changes(&mut self, d: &mut Document) -> Vec<Change> {
        self.collect(d, HashMap::new(), &HashSet::new(), |_| None)
    }

    pub fn collect(
        &mut self,
        d: &mut Document,
        mut attributes: HashMap<Ref, HashSet<String>>,
        authored_poses: &HashSet<Ref>,
        parked: impl Fn(Ref) -> Option<u64>,
    ) -> Vec<Change> {
        let mut out = Vec::new();
        let mut tree = Vec::new();
        let mut props = Vec::new();
        let mut seen = HashSet::new();
        let resync = match d.marks_for(Reader::PlayNetwork) {
            Marks::All => true,
            Marks::Some(marks) => {
                for mark in marks {
                    match mark {
                        Mark::Tree(r) => tree.push(r),
                        Mark::Prop(r, key) if seen.insert((r, key)) => props.push((r, key)),
                        _ => {}
                    }
                }
                false
            }
        };
        let root = d.dom.root_ref();
        let first = self.parents.is_empty();
        if first {
            self.parents.reserve(d.dom.len());
            for i in d.dom.descendants() {
                self.visit(d, i.referent(), false, &mut out);
            }
            return out;
        }
        if resync {
            self.terrain = None;
            let mut live = HashSet::with_capacity(self.parents.len());
            for i in d.dom.descendants() {
                live.insert(i.referent());
                self.visit(d, i.referent(), true, &mut out);
            }
            // Only roots of missing subtrees need a removal on the wire.
            let removed = self
                .parents
                .iter()
                .filter_map(|(&r, p)| (!live.contains(&r) && live.contains(p)).then_some(r))
                .collect::<Vec<_>>();
            for r in removed {
                self.remove(r, &mut out, &parked);
            }
            return out;
        } else {
            // A subtree can be constructed before its root receives a parent.
            // Always transmit ancestors before children, once per batch.
            let mut visited = HashSet::new();
            for &r in &tree {
                if visited.contains(&r) || (r != root && !d.is_ancestor(root, r)) {
                    continue;
                }
                let mut top = r;
                while let Some(i) = d.dom.get_by_ref(top) {
                    if i.parent().is_none() || self.parents.contains_key(&i.parent()) {
                        break;
                    }
                    top = i.parent();
                }
                for i in d.dom.descendants_of(top) {
                    if visited.insert(i.referent()) {
                        self.visit(d, i.referent(), false, &mut out);
                    }
                }
            }
            for (r, key) in props {
                if self.parents.contains_key(&r) {
                    if key == "Attributes" {
                        // The host-side Runtime knows the exact keys. Keep the
                        // large map out of the stream for ordinary script writes.
                        if let Some(names) = attributes.remove(&r) {
                            let map = d.dom.get_by_ref(r).and_then(|i| i.properties.get(&key));
                            for name in names {
                                let value = match map {
                                    Some(Variant::Attributes(a)) => a.get(name.as_str()).cloned(),
                                    _ => None,
                                };
                                out.push(Change::Attribute(r, name, value));
                            }
                            continue;
                        }
                    }
                    if key == "CFrame" && !authored_poses.contains(&r) {
                        // Studio physics replication:
                        // skip physics CFrame replication if this part's AssemblyRootPart has
                        // not been replicated to the peer (e.g. server-only Camera CFrameLock).
                        let asm_root = rustudio_engine::runtime::domains::world::part::with_graph(d, |g| g.root(d, r));
                        if asm_root != r && !self.parents.contains_key(&asm_root) {
                            continue;
                        }
                        if let Some(Variant::CFrame(cf)) = d.dom.get_by_ref(r).and_then(|i| i.properties.get(&key)) {
                            out.push(Change::Moved(r, *cf));
                            continue;
                        }
                    }
                    out.extend(self.property(d, r, key, true));
                    if key == "RunContext" && d.class_of(r).as_deref() == Some("Script") {
                        out.extend(self.property(d, r, ustr("Source"), true));
                    }
                }
            }
        }
        // Visit surviving moves first. An object reparented out of a deleted
        // subtree in this batch must survive. Only a journal reset scans the map.
        for r in tree {
            if self.parents.contains_key(&r) && r != root && !d.is_ancestor(root, r) {
                self.remove(r, &mut out, &parked);
            }
        }
        out
    }
}

fn builder(id: Ref, class: String, name: String, props: Vec<(String, Variant)>) -> InstanceBuilder {
    InstanceBuilder::new(class)
        .with_referent(id)
        .with_name(name)
        .with_properties(props)
}

pub(super) fn bootstrap(title: String, changes: Vec<Change>) -> Result<Document, String> {
    let mut changes = changes.into_iter();
    let Some(Change::Create {
        id,
        parent,
        class,
        name,
        props,
    }) = changes.next()
    else {
        return Err("Missing Play root".into());
    };
    if id.is_none() || parent.is_some() || class != "DataModel" {
        return Err("Invalid Play root".into());
    }
    let mut dom = WeakDom::new(builder(id, class, name, props));
    for change in changes {
        let Change::Create {
            id,
            parent,
            class,
            name,
            props,
        } = change
        else {
            return Err("Invalid join data".into());
        };
        if id.is_none() || dom.get_by_ref(id).is_some() || dom.get_by_ref(parent).is_none() {
            return Err("Invalid join tree".into());
        }
        dom.insert(parent, builder(id, class, name, props));
    }
    Ok(Document::from_play_dom(dom, title))
}

#[derive(Default)]
pub(super) struct Delta {
    pub ops: Vec<RepOp>,
    pub cleared: Vec<(Ref, String)>,
    pub park_roots: Vec<Ref>,
    pub parked: Vec<(Ref, u64)>,
    pub departures: Vec<replicate::Departure>,
}

fn tags(v: Option<&Variant>) -> HashSet<String> {
    match v {
        Some(Variant::Tags(t)) => t.iter().map(str::to_owned).collect(),
        Some(Variant::BinaryString(b)) => rbx_dom_weak::types::Tags::decode(b.as_ref())
            .map(|t| t.iter().map(str::to_owned).collect())
            .unwrap_or_default(),
        _ => Default::default(),
    }
}

fn set(
    d: &mut Document,
    id: Ref,
    key: String,
    v: Option<Variant>,
    ops: &mut Vec<RepOp>,
    cleared: &mut Vec<(Ref, String)>,
) {
    let Some(i) = d.dom.get_by_ref_mut(id) else { return };
    let prop = ustr(&key);
    if key == "Name" {
        let Some(Variant::String(n)) = v else { return };
        if i.name == n {
            return;
        }
        i.name = n;
        ops.push(RepOp::Name(id));
    } else {
        let old = i.properties.get(&prop);
        if old == v.as_ref() {
            return;
        }
        match key.as_str() {
            "Attributes" => {
                // Use the normal per-key path to preserve client-only keys and
                // fire AttributeChanged, including for deletions.
                let empty = rbx_dom_weak::types::Attributes::new();
                let before = match old {
                    Some(Variant::Attributes(a)) => a,
                    _ => &empty,
                };
                let after = match v.as_ref() {
                    Some(Variant::Attributes(a)) => a,
                    _ => &empty,
                };
                for (name, value) in after.iter() {
                    if !before
                        .get(name.as_str())
                        .is_some_and(|prev| rbx_dom_weak::same_variant(prev, value))
                    {
                        ops.push(RepOp::Attr(id, name.clone()));
                    }
                }
                for (name, _) in before.iter() {
                    if after.get(name.as_str()).is_none() {
                        ops.push(RepOp::Attr(id, name.clone()));
                    }
                }
            }
            "Tags" => {
                let (before, after) = (tags(old), tags(v.as_ref()));
                ops.extend(
                    before
                        .symmetric_difference(&after)
                        .map(|name| RepOp::Tag(id, name.clone())),
                );
            }
            _ if v.is_none() => cleared.push((id, key)),
            _ => ops.push(RepOp::Prop(id, key)),
        }
        if let Some(v) = v {
            i.properties.insert(prop, v);
        } else {
            i.properties.remove(&prop);
        }
    }
    d.mark_prop(id, prop);
}

/// The mirror and client share a guest-local grid. Materialize the base
/// once, on the first patch, so static places keep their original blob.
#[derive(Default)]
pub(super) struct TerrainMirror(Option<(Ref, Arc<terrain_store::Shared>)>);

impl TerrainMirror {
    fn forget(&mut self, id: Ref) {
        if self.0.as_ref().is_some_and(|(r, _)| *r == id) {
            self.0 = None;
        }
    }

    fn patch(&mut self, d: &Document, id: Ref, keys: Vec<[i32; 3]>, bytes: Vec<u8>) -> Result<Variant, String> {
        let Some(Variant::BinaryString(raw)) = d.dom.get_by_ref(id).and_then(|i| i.properties.get(&ustr("SmoothGrid")))
        else {
            return Err("Missing Play terrain base".into());
        };
        if terrain_store::stand_in_of(&bytes).is_some() {
            return Err("Invalid Play terrain patch".into());
        }
        let patch = Voxels::decode(&bytes)?;
        let shared = match terrain_store::stand_in_of(raw.as_ref()) {
            Some((store, _)) => {
                &self
                    .0
                    .as_ref()
                    .filter(|(r, grid)| *r == id && grid.id() == store)
                    .ok_or("Unknown Play terrain base")?
                    .1
            }
            None => {
                &self
                    .0
                    .insert((id, terrain_store::Shared::from_voxels(Voxels::decode(raw.as_ref())?)))
                    .1
            }
        };
        shared.mirror(&patch, keys, |_| true);
        Ok(Variant::BinaryString(shared.stand_in().into()))
    }
}

pub(super) fn apply(d: &mut Document, changes: Vec<Change>, terrain: &mut TerrainMirror) -> Result<Delta, String> {
    let mut cleared = Vec::new();
    let mut departures = Vec::new();
    let mut park_roots = Vec::new();
    let mut parked = Vec::new();
    let mut ops = Vec::with_capacity(changes.len());
    for change in changes {
        match change {
            Change::Create {
                id,
                parent,
                class,
                name,
                props,
            } => {
                if id.is_none() || d.dom.get_by_ref(id).is_some() || d.dom.get_by_ref(parent).is_none() {
                    return Err("Invalid Play creation".into());
                }
                d.dom.insert(parent, builder(id, class, name, props));
                d.mark_tree(id);
                ops.push(RepOp::Parent(id));
            }
            Change::Refresh(id, name, props) => {
                terrain.forget(id);
                let Some(i) = d.dom.get_by_ref(id) else { continue };
                let keys: HashSet<_> = props.iter().map(|(key, _)| ustr(key)).collect();
                let removed = i
                    .properties
                    .iter()
                    .filter_map(|(k, _)| (!keys.contains(k)).then(|| k.to_string()))
                    .collect::<Vec<_>>();
                for k in removed {
                    set(d, id, k, None, &mut ops, &mut cleared);
                }
                set(
                    d,
                    id,
                    "Name".into(),
                    Some(Variant::String(name)),
                    &mut ops,
                    &mut cleared,
                );
                for (k, v) in props {
                    set(d, id, k, Some(v), &mut ops, &mut cleared);
                }
            }
            Change::Attribute(id, name, value) => {
                let Some(i) = d.dom.get_by_ref_mut(id) else { continue };
                let key = ustr("Attributes");
                if !matches!(i.properties.get(&key), Some(Variant::Attributes(_))) {
                    if value.is_none() {
                        continue;
                    }
                    i.properties.insert(key, Variant::Attributes(Default::default()));
                }
                let Some(Variant::Attributes(attrs)) = i.properties.get_mut(&key) else {
                    continue;
                };
                if attrs.get(name.as_str()) == value.as_ref() {
                    continue;
                }
                if let Some(v) = value {
                    attrs.insert(name.clone(), v);
                } else {
                    attrs.remove(name.as_str());
                }
                d.mark_prop(id, key);
                ops.push(RepOp::Attr(id, name));
            }
            Change::Terrain(id, keys, bytes) => {
                let value = terrain.patch(d, id, keys, bytes)?;
                set(d, id, "SmoothGrid".into(), Some(value), &mut ops, &mut cleared);
            }
            Change::Moved(id, frame) => {
                let Some(i) = d.dom.get_by_ref_mut(id) else { continue };
                let key = ustr("CFrame");
                let value = Variant::CFrame(frame);
                if i.properties.get(&key) != Some(&value) {
                    i.properties.insert(key, value);
                    d.mark_prop(id, key);
                    ops.push(RepOp::Moved(id));
                }
            }
            Change::Set(id, key, v) => {
                if key == "SmoothGrid" {
                    terrain.forget(id);
                }
                set(d, id, key, v, &mut ops, &mut cleared);
            }
            Change::Parent(id, p) => {
                if id == p
                    || id == d.dom.root_ref()
                    || d.dom.get_by_ref(p).is_none()
                    || d.dom.get_by_ref(id).is_none()
                    || d.is_ancestor(id, p)
                {
                    return Err("Invalid Play parent".into());
                }
                d.dom.transfer_within(id, p);
                d.mark_tree(id);
                ops.push(RepOp::Parent(id));
            }
            Change::Departure(event) => departures.push(event),
            Change::Remove(id) | Change::Park(id, _) => {
                if id == d.dom.root_ref() {
                    return Err("Invalid Play removal".into());
                }
                if d.dom.get_by_ref(id).is_some() {
                    if let Change::Park(_, generation) = change {
                        park_roots.push(id);
                        parked.extend(d.dom.descendants_of(id).map(|i| (i.referent(), generation)));
                    } else {
                        ops.push(RepOp::Destroy(id));
                    }
                    d.dom.destroy(id);
                    if terrain.0.as_ref().is_some_and(|(r, _)| !d.exists(*r)) {
                        terrain.0 = None;
                    }
                    d.mark_tree(id);
                }
            }
        }
    }
    Ok(Delta {
        ops,
        cleared,
        park_roots,
        parked,
        departures,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene() -> Document {
        Document::from_play_dom(WeakDom::new(InstanceBuilder::new("DataModel")), "play".into())
    }

    fn copy(doc: &mut Document, publisher: &mut Publisher) -> Document {
        let b = encode(&publisher.changes(doc)).unwrap();
        bootstrap("copy".into(), decode(&b).unwrap()).unwrap()
    }

    #[test]
    fn scripted_teleports_and_solver_motion_use_distinct_replication_paths() {
        use rbx_dom_weak::types::{CFrame, Vector3};
        let mut host = scene();
        let part = host.dom.insert(host.dom.root_ref(), InstanceBuilder::new("Part"));
        let mut publisher = Publisher::default();
        let mut mirror = copy(&mut host, &mut publisher);
        let key = ustr("CFrame");
        let mut updates = TerrainMirror::default();
        for (x, authored) in [(1., false), (2., true), (3., false)] {
            let cf = CFrame::new(Vector3::new(x, 0., 0.), CFrame::identity().orientation);
            host.set_prop_live(part, key, Variant::CFrame(cf));
            let written = if authored { HashSet::from([part]) } else { HashSet::new() };
            let changes = publisher.collect(&mut host, HashMap::new(), &written, |_| None);
            let bytes = encode(&changes).unwrap();
            let delta = apply(&mut mirror, decode(&bytes).unwrap(), &mut updates).unwrap();
            match delta.ops.as_slice() {
                [RepOp::Prop(id, name)] if authored => assert!(*id == part && name == "CFrame"),
                [RepOp::Moved(id)] if !authored => assert_eq!(*id, part),
                _ => panic!("wrong pose delivery for {x}"),
            }
            assert_eq!(mirror.prop(part, "CFrame"), Some(Variant::CFrame(cf)));
        }
    }

    #[test]
    fn moving_a_child_out_before_deletion_preserves_its_identity() {
        let mut d = scene();
        let root = d.dom.root_ref();
        let a = d.dom.insert(root, InstanceBuilder::new("Folder"));
        let b = d.dom.insert(a, InstanceBuilder::new("Folder"));
        let c = d.dom.insert(a, InstanceBuilder::new("Folder"));
        let mut publisher = Publisher::default();
        let mut mirror = copy(&mut d, &mut publisher);
        d.dom.transfer_within(b, root);
        d.dom.destroy(a);
        d.mark_tree(a);
        d.mark_tree(b);
        let changes = publisher.changes(&mut d);
        assert_eq!(changes.len(), 2);
        apply(&mut mirror, changes, &mut TerrainMirror::default()).unwrap();
        assert_eq!(mirror.dom.get_by_ref(b).unwrap().parent(), root);
        assert!(!mirror.exists(a) && !mirror.exists(c));
        assert_eq!(publisher.parents.len(), 2);
        assert!(!publisher.children.contains_key(&a));
        assert!(publisher.changes(&mut d).is_empty());
    }

    #[test]
    fn streaming_split_departure_keeps_only_the_parked_subtree_across_journal_reset() {
        for reset in [false, true] {
            let mut d = scene();
            let root = d.dom.root_ref();
            let model = d.dom.insert(root, InstanceBuilder::new("Model"));
            let part = d.dom.insert(model, InstanceBuilder::new("Part"));
            let child = d.dom.insert(part, InstanceBuilder::new("Attachment"));
            let mut publisher = Publisher::default();
            let mut mirror = copy(&mut d, &mut publisher);
            d.dom.transfer_within(part, Ref::none());
            d.dom.destroy(model);
            if reset {
                d.mark_all();
            } else {
                d.mark_tree(model);
                d.mark_tree(part);
            }
            let changes = publisher.collect(&mut d, HashMap::new(), &HashSet::new(), |r| {
                (r == part || r == child).then_some(42)
            });
            let delta = apply(
                &mut mirror,
                decode(&encode(&changes).unwrap()).unwrap(),
                &mut TerrainMirror::default(),
            )
            .unwrap();
            assert_eq!(delta.park_roots, [part]);
            assert_eq!(delta.parked, [(part, 42), (child, 42)]);
            assert!(delta
                .ops
                .iter()
                .any(|op| matches!(op, RepOp::Destroy(id) if *id == model)));
            assert!(!publisher.published(part) && !publisher.published(child));
            assert!(!mirror.exists(part));
            d.dom.transfer_within(part, root);
            d.mark_tree(part);
            apply(
                &mut mirror,
                publisher.changes(&mut d),
                &mut TerrainMirror::default(),
            )
            .unwrap();
            assert_eq!(mirror.dom.get_by_ref(child).unwrap().parent(), part);
        }
    }

    #[test]
    fn journal_reset_removes_deleted_properties_and_subtrees() {
        let mut d = scene();
        let root = d.dom.root_ref();
        let a = d
            .dom
            .insert(root, InstanceBuilder::new("Part").with_property("Transparency", 0.4f32));
        let b = d.dom.insert(a, InstanceBuilder::new("Folder"));
        let mut publisher = Publisher::default();
        let mut mirror = copy(&mut d, &mut publisher);
        d.dom
            .get_by_ref_mut(a)
            .unwrap()
            .properties
            .remove(&ustr("Transparency"));
        d.dom.destroy(b);
        d.mark_all();
        let delta = apply(&mut mirror, publisher.changes(&mut d), &mut TerrainMirror::default()).unwrap();
        assert_eq!(delta.cleared, vec![(a, "Transparency".into())]);
        assert!(mirror
            .dom
            .get_by_ref(a)
            .unwrap()
            .properties
            .get(&ustr("Transparency"))
            .is_none());
        assert!(!mirror.exists(b));
    }

    #[test]
    fn streamed_terrain_sends_only_changed_chunks_and_recovers_on_refresh() {
        let mut d = scene();
        let ws = d.dom.insert(d.dom.root_ref(), InstanceBuilder::new("Workspace"));
        let id = d.dom.insert(ws, InstanceBuilder::new("Terrain"));
        let rock = rustudio_core::terrain::material_index("Rock").unwrap();
        let shared = terrain_store::Shared::new();
        assert!(shared.write((-128..128).map(|x| ([x * 32, 0, 0], (rock, 255, 0)))));
        let publish = |d: &mut Document, grid: &terrain_store::Shared| {
            d.set_prop_live(id, ustr("SmoothGrid"), Variant::BinaryString(grid.stand_in().into()));
        };
        let same = |mirror: &Document, grid: &terrain_store::Shared| {
            let guest = Voxels::from_dom(&mirror.dom).unwrap().unwrap();
            assert_eq!(guest.encode(), grid.read(Voxels::encode));
        };
        publish(&mut d, &shared);
        let mut publisher = Publisher::default();
        let mut mirror = copy(&mut d, &mut publisher);
        assert!(!terrain_store::has_stand_in(&mirror.dom));
        same(&mirror, &shared);
        let mut terrain = TerrainMirror::default();
        assert!(shared.write([([-32, 0, 0], (rock, 123, 0))]));
        assert!(shared.write([([-32, 0, 0], (rock, 142, 0))]));
        publish(&mut d, &shared);
        let changes = publisher.changes(&mut d);
        assert!(matches!(changes.as_slice(), [Change::Terrain(r, keys, _)] if *r == id && keys == &[[-1,0,0]]));
        let frame = encode(&changes).unwrap();
        let whole = encode(&[Change::Set(
            id,
            "SmoothGrid".into(),
            Some(Variant::BinaryString(shared.read(Voxels::encode).into())),
        )])
        .unwrap();
        eprintln!(
            "one edit in 256 chunks, whole {} bytes, delta {} bytes",
            whole.len(),
            frame.len()
        );
        assert!(frame.len() * 100 < whole.len());
        let delta = apply(&mut mirror, decode(&frame).unwrap(), &mut terrain).unwrap();
        assert!(matches!(delta.ops.as_slice(), [RepOp::Prop(r,k)] if *r == id && k == "SmoothGrid"));
        same(&mirror, &shared);
        let local = terrain.0.as_ref().unwrap().1.id();
        assert_ne!(local, shared.id());
        // Stream one chunk out and one in. The other chunks stay in place.
        assert!(shared.write([([-32, 0, 0], (0, 0, 0)), ([8192, 0, 0], (rock, 255, 0))]));
        publish(&mut d, &shared);
        let frame = encode(&publisher.changes(&mut d)).unwrap();
        apply(&mut mirror, decode(&frame).unwrap(), &mut terrain).unwrap();
        assert_eq!(terrain.0.as_ref().unwrap().1.id(), local);
        same(&mirror, &shared);
        // A removal-only patch has a valid empty grid.
        assert!(shared.write([([8192, 0, 0], (0, 0, 0))]));
        publish(&mut d, &shared);
        apply(&mut mirror, publisher.changes(&mut d), &mut terrain).unwrap();
        same(&mirror, &shared);
        d.mark_all();
        apply(&mut mirror, publisher.changes(&mut d), &mut terrain).unwrap();
        assert!(terrain.0.is_none());
        same(&mirror, &shared);
        let replacement = terrain_store::Shared::new();
        assert!(replacement.write([([128, 1, 0], (rock, 255, 0))]));
        publish(&mut d, &replacement);
        let changes = publisher.changes(&mut d);
        assert!(matches!(changes.as_slice(), [Change::Set(_, k, _)] if k == "SmoothGrid"));
        apply(&mut mirror, changes, &mut terrain).unwrap();
        same(&mirror, &replacement);
    }

    #[test]
    fn server_script_source_never_leaves_host_and_binary_values_survive() {
        let mut d = scene();
        let root = d.dom.root_ref();
        let server = d.dom.insert(
            root,
            InstanceBuilder::new("Script").with_property("Source", "host-only"),
        );
        let client = d.dom.insert(
            root,
            InstanceBuilder::new("LocalScript").with_property("Source", "print(1)"),
        );
        let bytes = Variant::BinaryString(vec![0, 128, 255].into());
        let p = d.dom.insert(
            root,
            InstanceBuilder::new("Part").with_property("MaterialData", bytes.clone()),
        );
        let mut publisher = Publisher::default();
        let mirror = copy(&mut d, &mut publisher);
        assert!(!mirror
            .dom
            .get_by_ref(server)
            .unwrap()
            .properties
            .contains_key(&ustr("Source")));
        assert_eq!(mirror.prop(client, "Source"), Some(Variant::String("print(1)".into())));
        assert_eq!(mirror.prop(p, "MaterialData"), Some(bytes));
    }

    #[test]
    fn changed_keys_are_coalesced_and_only_changed_subtrees_are_sent() {
        let mut d = scene();
        let root = d.dom.root_ref();
        let a = d.dom.insert(root, InstanceBuilder::new("Folder"));
        for _ in 0..1000 {
            d.dom.insert(root, InstanceBuilder::new("Part"));
        }
        let mut publisher = Publisher::default();
        let mut mirror = copy(&mut d, &mut publisher);
        let b = d.dom.insert(a, InstanceBuilder::new("Folder"));
        d.mark_tree(b);
        for v in [0.3f32, 0.6] {
            d.set_prop_live(a, ustr("Test"), Variant::Float32(v));
        }
        let changes = publisher.changes(&mut d);
        assert_eq!(changes.len(), 2);
        apply(&mut mirror, changes, &mut TerrainMirror::default()).unwrap();
        assert_eq!(mirror.prop(a, "Test"), Some(Variant::Float32(0.6)));
        assert!(mirror.exists(b));
        d.dom.destroy(b);
        d.mark_tree(b);
        assert!(matches!(&publisher.changes(&mut d)[..], [Change::Remove(r)] if *r == b));
    }
    #[test]
    fn only_changed_attribute_keys_reach_the_vm_even_after_a_resync() {
        use rbx_dom_weak::types::Attributes;
        let mut d = scene();
        let mut attrs = Attributes::new();
        for n in 0..512 {
            attrs.insert(format!("fixed{n}"), Variant::Float64(n as f64));
        }
        let key = ustr("Attributes");
        let r = d.dom.insert(
            d.dom.root_ref(),
            InstanceBuilder::new("Folder").with_property("Attributes", Variant::Attributes(attrs.clone())),
        );
        let mut publisher = Publisher::default();
        let mut mirror = copy(&mut d, &mut publisher);
        attrs.insert("Step".into(), Variant::Float64(42.));
        d.set_prop_live(r, key, Variant::Attributes(attrs.clone()));
        let changes = publisher.collect(
            &mut d,
            HashMap::from([(r, HashSet::from(["Step".into()]))]),
            &HashSet::new(),
            |_| None,
        );
        assert!(encode(&changes).unwrap().len() < 128);
        let delta = apply(&mut mirror, changes, &mut TerrainMirror::default()).unwrap();
        assert!(matches!(delta.ops.as_slice(), [RepOp::Attr(id, name)] if *id==r && name=="Step"));
        attrs.remove("Step");
        attrs.insert("fixed2".into(), Variant::Float64(7.));
        d.set_prop_live(r, key, Variant::Attributes(attrs));
        d.mark_all();
        let delta = apply(&mut mirror, publisher.changes(&mut d), &mut TerrainMirror::default()).unwrap();
        assert_eq!(delta.ops.len(), 2);
        assert!(delta
            .ops
            .iter()
            .all(|op| matches!(op, RepOp::Attr(_, name) if name=="Step" || name=="fixed2")));
    }
}
