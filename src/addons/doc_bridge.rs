//! Safe read snapshot and undoable write command queue bridging programmable
//! RusTudio addons (`rustudio.doc`) with `rustudio_core::doc::Document`.
//!
//! Reads execute against a lazily-refreshed [`DocSnapshot`] rebuilt only when
//! `(journal_end, selection, title, root_ref)` changes, and writes queue
//! [`DocCommand`] values applied via `Document`'s native Ctrl+Z undoable
//! transactions.

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use rbx_dom_weak::types::{
    Attributes, Color3, Content, ContentId, Enum, Ref, Tags, Variant, Vector3,
};
use rbx_dom_weak::{InstanceBuilder, ustr};
use rustudio_account::cloud::CreatorKind;
use rustudio_core::doc::Document;

/// Stable opaque string key for an instance [`Ref`] inside Luau addons.
pub fn ref_id(r: Ref) -> String {
    format!("{r:?}")
}

/// Curated scalar/vector/color/reference value exchanged between `Document` and Luau.
#[derive(Clone, Debug, PartialEq)]
pub enum DocValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    Vector3([f32; 3]),
    Color3([f32; 3]),
    Ref(String),
}

impl DocValue {
    pub fn from_variant(v: &Variant, ref_to_id: &HashMap<Ref, String>) -> Option<Self> {
        match v {
            Variant::Bool(b) => Some(Self::Bool(*b)),
            Variant::Int32(n) => Some(Self::Int(*n as i64)),
            Variant::Int64(n) => Some(Self::Int(*n)),
            Variant::Float32(f) => Some(Self::Float(*f as f64)),
            Variant::Float64(f) => Some(Self::Float(*f)),
            Variant::String(s) => Some(Self::String(s.clone())),
            Variant::ContentId(c) => Some(Self::String(c.as_str().to_string())),
            Variant::Content(c) => c.as_uri().map(|u| Self::String(u.to_string())),
            Variant::Vector3(v3) => Some(Self::Vector3([v3.x, v3.y, v3.z])),
            Variant::CFrame(cf) => Some(Self::Vector3([cf.position.x, cf.position.y, cf.position.z])),
            Variant::Color3(c) => Some(Self::Color3([c.r, c.g, c.b])),
            Variant::Enum(e) => Some(Self::Int(e.to_u32() as i64)),
            Variant::Ref(r) => ref_to_id.get(r).cloned().map(Self::Ref),
            _ => None,
        }
    }

    pub fn to_variant_matching(&self, existing: Option<&Variant>, id_to_ref: &HashMap<String, Ref>) -> Option<Variant> {
        match (self, existing) {
            (Self::Bool(b), _) => Some(Variant::Bool(*b)),
            (Self::Int(n), Some(Variant::Int64(_))) => Some(Variant::Int64(*n)),
            (Self::Int(n), Some(Variant::Float32(_))) => Some(Variant::Float32(*n as f32)),
            (Self::Int(n), Some(Variant::Float64(_))) => Some(Variant::Float64(*n as f64)),
            (Self::Int(n), Some(Variant::Enum(_))) => Some(Variant::Enum(Enum::from_u32((*n).max(0) as u32))),
            (Self::Int(n), _) => Some(Variant::Int32(*n as i32)),
            (Self::Float(f), Some(Variant::Float64(_))) => Some(Variant::Float64(*f)),
            (Self::Float(f), Some(Variant::Int32(_))) => Some(Variant::Int32(*f as i32)),
            (Self::Float(f), Some(Variant::Int64(_))) => Some(Variant::Int64(*f as i64)),
            (Self::Float(f), _) => Some(Variant::Float32(*f as f32)),
            (Self::String(s), Some(Variant::ContentId(_))) => {
                Some(Variant::ContentId(ContentId::from(s.clone())))
            }
            (Self::String(s), Some(Variant::Content(_))) => {
                Some(Variant::Content(Content::from_uri(s.clone())))
            }
            (Self::String(s), _) => Some(Variant::String(s.clone())),
            (Self::Vector3([x, y, z]), Some(Variant::CFrame(cf))) => {
                let mut next = *cf;
                next.position = Vector3::new(*x, *y, *z);
                Some(Variant::CFrame(next))
            }
            (Self::Vector3([x, y, z]), _) => Some(Variant::Vector3(Vector3::new(*x, *y, *z))),
            (Self::Color3([r, g, b]), _) => Some(Variant::Color3(Color3::new(*r, *g, *b))),
            (Self::Ref(id), _) => id_to_ref.get(id).copied().map(Variant::Ref),
        }
    }

    pub fn to_attr_variant(&self) -> Variant {
        match self {
            Self::Bool(b) => Variant::Bool(*b),
            Self::Int(n) => Variant::Float64(*n as f64),
            Self::Float(f) => Variant::Float64(*f),
            Self::String(s) => Variant::String(s.clone()),
            Self::Vector3([x, y, z]) => Variant::Vector3(Vector3::new(*x, *y, *z)),
            Self::Color3([r, g, b]) => Variant::Color3(Color3::new(*r, *g, *b)),
            Self::Ref(id) => Variant::String(id.clone()),
        }
    }
}

/// Snapshot of a single Roblox instance for safe read-only addon inspection.
#[derive(Clone, Debug)]
pub struct DocNode {
    pub id: String,
    pub r: Ref,
    pub name: String,
    pub class: String,
    pub parent_id: Option<String>,
    pub children_ids: Vec<String>,
    pub full_path: String,
    pub source: Option<String>,
    pub tags: Vec<String>,
    pub attributes: BTreeMap<String, DocValue>,
    pub props: BTreeMap<String, DocValue>,
}

/// Cloud place identity exposed to addons when the open place came from Roblox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudDocInfo {
    pub place_id: u64,
    pub universe_id: u64,
    pub creator_id: u64,
    pub is_group: bool,
    pub creator_name: String,
}

/// Lightweight document metadata tracked per frame without cloning the DOM tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DocMeta {
    pub title: String,
    pub cloud: Option<CloudDocInfo>,
    pub root_ref: Option<Ref>,
    pub root_id: String,
    pub journal_end: u64,
    pub selection: Vec<String>,
    pub selection_refs: Vec<Ref>,
}

impl DocMeta {
    /// Returns `true` when this metadata still matches `doc` with zero edits or selection changes.
    pub fn matches_document(&self, doc: &Document) -> bool {
        self.root_ref == Some(doc.dom.root_ref())
            && self.journal_end == doc.journal_end()
            && self.title == doc.title
            && self.selection_refs == doc.selection
            && self.cloud == snapshot_cloud_info(doc)
    }

    /// Captures O(selection.len()) metadata from `doc` without traversing the DOM tree.
    pub fn from_document(doc: &Document) -> Self {
        let root_ref = doc.dom.root_ref();
        Self {
            title: doc.title.clone(),
            cloud: snapshot_cloud_info(doc),
            root_ref: Some(root_ref),
            root_id: ref_id(root_ref),
            journal_end: doc.journal_end(),
            selection: doc.selection.iter().copied().map(ref_id).collect(),
            selection_refs: doc.selection.clone(),
        }
    }
}

/// Cached read-only snapshot of an open [`Document`].
///
/// Heavy tree collections are `Rc`-shared so selection-only updates are O(selection.len()).
#[derive(Clone, Debug, Default)]
pub struct DocSnapshot {
    pub title: String,
    pub cloud: Option<CloudDocInfo>,
    pub root_ref: Option<Ref>,
    pub root_id: String,
    pub journal_end: u64,
    pub selection: Vec<String>,
    pub selection_refs: Vec<Ref>,
    pub nodes: Rc<HashMap<String, DocNode>>,
    pub id_to_ref: Rc<HashMap<String, Ref>>,
    pub ref_to_id: Rc<HashMap<Ref, String>>,
    /// DFS pre-order list of all instance IDs under root.
    pub order: Rc<Vec<String>>,
    /// Exact class name -> DFS-ordered list of instance IDs for O(1) class lookups.
    pub by_class: Rc<HashMap<String, Vec<String>>>,
}

pub(crate) fn snapshot_cloud_info(doc: &Document) -> Option<CloudDocInfo> {
    doc.cloud.as_ref().map(|c| CloudDocInfo {
        place_id: c.place_id,
        universe_id: c.universe_id,
        creator_id: c.creator_id,
        is_group: c.creator_type == CreatorKind::Group,
        creator_name: c.creator_name.clone(),
    })
}

impl DocSnapshot {
    /// Returns `true` when this snapshot still matches `doc` with zero edits or selection changes.
    pub fn matches_document(&self, doc: &Document) -> bool {
        self.root_ref == Some(doc.dom.root_ref())
            && self.journal_end == doc.journal_end()
            && self.title == doc.title
            && self.cloud == snapshot_cloud_info(doc)
            && self.selection_refs == doc.selection
    }

    /// Cheap O(selection.len()) clone when only `doc.selection` changed on an unchanged tree.
    pub fn with_updated_selection(&self, doc: &Document) -> Self {
        let mut next = self.clone();
        next.selection_refs = doc.selection.clone();
        next.selection = doc
            .selection
            .iter()
            .filter_map(|r| self.ref_to_id.get(r).cloned())
            .collect();
        next
    }

    /// Captures a fresh snapshot of `doc` (only called on demand when an addon reads the DOM tree).
    pub fn from_document(doc: &Document) -> Self {
        let _prof =
            rustudio_core::profiler::scope("addon_doc_snapshot", rustudio_core::profiler::Cat::Ui);
        let root_ref = doc.dom.root_ref();
        let mut id_to_ref = HashMap::new();
        let mut ref_to_id = HashMap::new();
        let mut order_refs = Vec::new();

        // First pass: collect DFS order and ref <-> id maps so Ref properties resolve cleanly.
        let mut stack = vec![root_ref];
        while let Some(r) = stack.pop() {
            let Some(inst) = doc.dom.get_by_ref(r) else {
                continue;
            };
            let id = ref_id(r);
            ref_to_id.insert(r, id.clone());
            id_to_ref.insert(id, r);
            order_refs.push(r);
            for &ch in inst.children().iter().rev() {
                stack.push(ch);
            }
        }

        let mut nodes = HashMap::with_capacity(order_refs.len());
        let mut order = Vec::with_capacity(order_refs.len());
        let mut by_class: HashMap<String, Vec<String>> = HashMap::new();
        let mut path_cache: HashMap<Ref, String> = HashMap::with_capacity(order_refs.len());

        for r in order_refs {
            let Some(inst) = doc.dom.get_by_ref(r) else {
                continue;
            };
            let id = ref_to_id[&r].clone();
            let parent_ref = inst.parent();
            let parent_id = if r == root_ref {
                None
            } else {
                ref_to_id.get(&parent_ref).cloned()
            };
            let full_path = if r == root_ref {
                "game".to_string()
            } else if parent_ref == root_ref {
                inst.name.clone()
            } else if let Some(pp) = path_cache.get(&parent_ref) {
                format!("{pp}.{}", inst.name)
            } else {
                inst.name.clone()
            };
            path_cache.insert(r, full_path.clone());

            let children_ids: Vec<String> = inst
                .children()
                .iter()
                .filter_map(|c| ref_to_id.get(c).cloned())
                .collect();

            let mut source = None;
            let mut tags = Vec::new();
            let mut attributes = BTreeMap::new();
            let mut props = BTreeMap::new();

            for (k, v) in &inst.properties {
                let key = k.as_str();
                match (key, v) {
                    ("Source", Variant::String(s)) => {
                        source = Some(s.clone());
                    }
                    ("Tags", Variant::Tags(t)) => {
                        tags = t.iter().map(str::to_string).collect();
                    }
                    ("Attributes", Variant::Attributes(attrs)) => {
                        for (ak, av) in attrs.iter() {
                            if let Some(dv) = DocValue::from_variant(av, &ref_to_id) {
                                attributes.insert(ak.clone(), dv);
                            }
                        }
                    }
                    _ => {
                        if let Some(dv) = DocValue::from_variant(v, &ref_to_id) {
                            props.insert(key.to_string(), dv);
                        }
                    }
                }
            }

            let class_name = inst.class.to_string();
            by_class
                .entry(class_name.clone())
                .or_default()
                .push(id.clone());
            nodes.insert(
                id.clone(),
                DocNode {
                    id: id.clone(),
                    r,
                    name: inst.name.clone(),
                    class: class_name,
                    parent_id,
                    children_ids,
                    full_path,
                    source,
                    tags,
                    attributes,
                    props,
                },
            );
            order.push(id);
        }

        let selection: Vec<String> = doc
            .selection
            .iter()
            .filter_map(|r| ref_to_id.get(r).cloned())
            .collect();

        Self {
            title: doc.title.clone(),
            cloud: snapshot_cloud_info(doc),
            root_ref: Some(root_ref),
            root_id: ref_to_id.get(&root_ref).cloned().unwrap_or_default(),
            journal_end: doc.journal_end(),
            selection,
            selection_refs: doc.selection.clone(),
            nodes: Rc::new(nodes),
            id_to_ref: Rc::new(id_to_ref),
            ref_to_id: Rc::new(ref_to_id),
            order: Rc::new(order),
            by_class: Rc::new(by_class),
        }
    }

    /// Returns all descendants of `start_id` in DFS pre-order (excluding `start_id` itself).
    pub fn descendants_of(&self, start_id: &str) -> Vec<&DocNode> {
        let Some(root) = self.nodes.get(start_id) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut stack: Vec<&str> = root.children_ids.iter().rev().map(String::as_str).collect();
        while let Some(id) = stack.pop() {
            let Some(node) = self.nodes.get(id) else {
                continue;
            };
            out.push(node);
            for ch in node.children_ids.iter().rev() {
                stack.push(ch.as_str());
            }
        }
        out
    }
}

/// Undoable document or editor navigation command queued by a programmable addon.
#[derive(Clone, Debug)]
pub enum DocCommand {
    SetSelection(Vec<String>),
    OpenScript {
        ref_id: String,
        line: Option<usize>,
    },
    OpenPanel(String),
    Rename {
        ref_id: String,
        name: String,
    },
    SetProp {
        ref_id: String,
        prop: String,
        value: DocValue,
    },
    BatchSetProps {
        label: String,
        edits: Vec<(String, String, DocValue)>,
    },
    SetAttribute {
        ref_id: String,
        name: String,
        value: Option<DocValue>,
    },
    AddTag {
        ref_id: String,
        tag: String,
    },
    RemoveTag {
        ref_id: String,
        tag: String,
    },
    Create {
        class: String,
        parent_id: String,
        name: Option<String>,
    },
    Reparent {
        ref_ids: Vec<String>,
        new_parent_id: String,
    },
    Delete {
        ref_ids: Vec<String>,
    },
}

/// Side-effects produced when applying queued [`DocCommand`]s to `Document`.
#[derive(Clone, Debug, Default)]
pub struct AppliedDocEffects {
    pub open_scripts: Vec<(Ref, Option<usize>)>,
    pub open_panels: Vec<String>,
    pub mutated: bool,
}

/// Applies all queued [`DocCommand`]s to `doc` using undoable `Document` transactions.
pub fn apply_doc_commands(
    doc: &mut Document,
    snap: &DocSnapshot,
    cmds: Vec<DocCommand>,
) -> AppliedDocEffects {
    let mut effects = AppliedDocEffects::default();
    if cmds.is_empty() {
        return effects;
    }

    for cmd in cmds {
        match cmd {
            DocCommand::SetSelection(ids) => {
                let refs: Vec<Ref> = ids
                    .iter()
                    .filter_map(|id| snap.id_to_ref.get(id).copied())
                    .filter(|r| doc.dom.get_by_ref(*r).is_some())
                    .collect();
                doc.selection = refs;
                effects.mutated = true;
            }
            DocCommand::OpenScript { ref_id, line } => {
                if let Some(&r) = snap.id_to_ref.get(&ref_id) {
                    if doc.dom.get_by_ref(r).is_some() {
                        effects.open_scripts.push((r, line));
                    }
                }
            }
            DocCommand::OpenPanel(panel_id) => {
                effects.open_panels.push(panel_id);
            }
            DocCommand::Rename { ref_id, name } => {
                if let Some(&r) = snap.id_to_ref.get(&ref_id) {
                    if doc.dom.get_by_ref(r).is_some() && !name.is_empty() {
                        doc.rename(r, &name);
                        effects.mutated = true;
                    }
                }
            }
            DocCommand::SetProp {
                ref_id,
                prop,
                value,
            } => {
                if let Some(&r) = snap.id_to_ref.get(&ref_id) {
                    if doc.dom.get_by_ref(r).is_some() {
                        if prop == "Name" {
                            if let DocValue::String(s) = value {
                                doc.rename(r, &s);
                                effects.mutated = true;
                            }
                        } else {
                            let existing = doc.prop(r, &prop);
                            if let Some(variant) =
                                value.to_variant_matching(existing.as_ref(), &snap.id_to_ref)
                            {
                                doc.set_props(
                                    &format!("Addon: Set {prop}"),
                                    vec![(r, ustr(&prop), variant)],
                                    None,
                                );
                                effects.mutated = true;
                            }
                        }
                    }
                }
            }
            DocCommand::BatchSetProps { label, edits } => {
                let mut prop_changes = Vec::with_capacity(edits.len());
                for (ref_id, prop, value) in edits {
                    let Some(&r) = snap.id_to_ref.get(&ref_id) else {
                        continue;
                    };
                    if doc.dom.get_by_ref(r).is_none() {
                        continue;
                    }
                    if prop == "Name" {
                        if let DocValue::String(s) = value {
                            if !s.is_empty() {
                                doc.rename(r, &s);
                                effects.mutated = true;
                            }
                        }
                        continue;
                    }
                    let existing = doc.prop(r, &prop);
                    if let Some(variant) =
                        value.to_variant_matching(existing.as_ref(), &snap.id_to_ref)
                    {
                        prop_changes.push((r, ustr(&prop), variant));
                    }
                }
                if !prop_changes.is_empty() {
                    let tx_label = if label.trim().is_empty() {
                        "Addon: Batch Edit".to_string()
                    } else {
                        label
                    };
                    doc.set_props(&tx_label, prop_changes, None);
                    effects.mutated = true;
                }
            }
            DocCommand::SetAttribute {
                ref_id,
                name,
                value,
            } => {
                if let Some(&r) = snap.id_to_ref.get(&ref_id) {
                    if doc.dom.get_by_ref(r).is_some() && !name.is_empty() {
                        let mut attrs = match doc.prop(r, "Attributes") {
                            Some(Variant::Attributes(a)) => a,
                            _ => Attributes::new(),
                        };
                        match value {
                            Some(v) => {
                                attrs.insert(name.clone(), v.to_attr_variant());
                            }
                            None => {
                                attrs.remove(name.as_str());
                            }
                        }
                        doc.set_props(
                            &format!("Addon: Set Attribute {name}"),
                            vec![(r, ustr("Attributes"), Variant::Attributes(attrs))],
                            None,
                        );
                        effects.mutated = true;
                    }
                }
            }
            DocCommand::AddTag { ref_id, tag } => {
                if let Some(&r) = snap.id_to_ref.get(&ref_id) {
                    let trimmed = tag.trim();
                    if doc.dom.get_by_ref(r).is_some() && !trimmed.is_empty() {
                        let mut tags: Vec<String> = match doc.prop(r, "Tags") {
                            Some(Variant::Tags(t)) => t.iter().map(str::to_string).collect(),
                            _ => Vec::new(),
                        };
                        if !tags.iter().any(|t| t == trimmed) {
                            tags.push(trimmed.to_string());
                            doc.set_props(
                                "Addon: Add Tag",
                                vec![(r, ustr("Tags"), Variant::Tags(Tags::from(tags)))],
                                None,
                            );
                            effects.mutated = true;
                        }
                    }
                }
            }
            DocCommand::RemoveTag { ref_id, tag } => {
                if let Some(&r) = snap.id_to_ref.get(&ref_id) {
                    if doc.dom.get_by_ref(r).is_some() {
                        let mut tags: Vec<String> = match doc.prop(r, "Tags") {
                            Some(Variant::Tags(t)) => t.iter().map(str::to_string).collect(),
                            _ => Vec::new(),
                        };
                        let before = tags.len();
                        tags.retain(|t| t != &tag);
                        if tags.len() != before {
                            doc.set_props(
                                "Addon: Remove Tag",
                                vec![(r, ustr("Tags"), Variant::Tags(Tags::from(tags)))],
                                None,
                            );
                            effects.mutated = true;
                        }
                    }
                }
            }
            DocCommand::Create {
                class,
                parent_id,
                name,
            } => {
                if let Some(&parent) = snap.id_to_ref.get(&parent_id) {
                    if doc.dom.get_by_ref(parent).is_some() && !class.trim().is_empty() {
                        let inst_name = name
                            .filter(|n| !n.trim().is_empty())
                            .unwrap_or_else(|| class.clone());
                        let builder = InstanceBuilder::new(class).with_name(inst_name);
                        let _ = doc.insert(parent, builder);
                        effects.mutated = true;
                    }
                }
            }
            DocCommand::Reparent {
                ref_ids,
                new_parent_id,
            } => {
                if let Some(&new_parent) = snap.id_to_ref.get(&new_parent_id) {
                    let refs: Vec<Ref> = ref_ids
                        .iter()
                        .filter_map(|id| snap.id_to_ref.get(id).copied())
                        .filter(|r| doc.dom.get_by_ref(*r).is_some())
                        .collect();
                    if !refs.is_empty() && doc.dom.get_by_ref(new_parent).is_some() {
                        doc.reparent(&refs, new_parent);
                        effects.mutated = true;
                    }
                }
            }
            DocCommand::Delete { ref_ids } => {
                let refs: Vec<Ref> = ref_ids
                    .iter()
                    .filter_map(|id| snap.id_to_ref.get(id).copied())
                    .filter(|r| *r != doc.dom.root_ref() && doc.dom.get_by_ref(*r).is_some())
                    .collect();
                if !refs.is_empty() {
                    doc.remove(&refs);
                    effects.mutated = true;
                }
            }
        }
    }

    effects
}
