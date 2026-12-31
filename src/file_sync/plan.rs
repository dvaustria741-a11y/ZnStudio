//! What File Sync changes in the open place: the project tree (src/project.rs
//! reads it) matched to the place's instances by name and class, compared,
//! and turned into steps — create, set a property, delete — each with the
//! file it came from, for the preview, the log and the change count.
//!
//! - **Scope.** At attach the whole tree is compared; after that only the
//!   nodes whose files changed on disk (a change to a folder covers what is
//!   inside it). So a file saved changes only its own instance, whatever
//!   else differs between the place and the files ("Place wins" leaves
//!   those differences until their files change).
//! - **Creates** (`Opts::create_missing`, Live Hydrate at attach): a node the
//!   place lacks is built with its subtree; one the place has with another
//!   class is replaced (counted as a replace in the preview).
//! - **Deletes**: an instance that came from a file (`known`) whose file is
//!   gone; and, unless unknowns are kept (the setting, or the node's
//!   `$ignoreUnknownInstances` / keepUnknowns), instances under a mapped
//!   folder that no file describes. Services and the DataModel's children
//!   that aren't mapped folders are never touched.
//! - **Only Code Mode**: only scripts and instances with scripts inside.
//! - Model files (.rbxm / .rbxmx) are not compared at attach (their
//!   instances are kept); when the file changes the instance is rebuilt.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::ustr;
use rustudio_core::doc::Document;

use crate::mcp::project_apply::{clone_snap, count, create};
use crate::mcp::tree;
use crate::project::{Origin, Snap};

/// Which nodes are compared.
#[derive(Clone, Debug, PartialEq)]
pub enum Scope {
    /// The whole tree (attach, the project file changed, "Sync all now").
    All,
    /// Only what these changed paths (files or folders) feed.
    Paths(HashSet<PathBuf>),
}

impl Scope {
    pub fn merge(&mut self, other: Scope) {
        match (&mut *self, other) {
            (Scope::All, _) => {}
            (_, Scope::All) => *self = Scope::All,
            (Scope::Paths(a), Scope::Paths(b)) => a.extend(b),
        }
    }

    fn touches(&self, o: Option<&Origin>) -> bool {
        match self {
            Scope::All => true,
            Scope::Paths(changed) => o.is_some_and(|o| origin_paths(o).iter().any(|p| changed.iter().any(|c| p.starts_with(c)))),
        }
    }
}

/// The paths an origin is read from.
fn origin_paths(o: &Origin) -> Vec<&Path> {
    match o {
        Origin::Node { project, .. } => vec![project.as_path()],
        Origin::File { file, data, .. } | Origin::Model { file, data, .. } => vec![file.as_path(), data.as_path()],
        Origin::Dir { dir, init, data } => {
            let mut v = vec![dir.as_path(), data.as_path()];
            if let Some((f, _)) = init {
                v.push(f.as_path());
            }
            v
        }
        Origin::InModel { file } => vec![file.as_path()],
    }
}

/// The file a node is read from (for the log), if any.
pub fn origin_file(o: Option<&Origin>) -> Option<PathBuf> {
    match o? {
        Origin::Node { project, .. } => Some(project.clone()),
        Origin::File { file, .. } | Origin::Model { file, .. } | Origin::InModel { file } => Some(file.clone()),
        Origin::Dir { dir, init, .. } => Some(init.as_ref().map(|(f, _)| f.clone()).unwrap_or_else(|| dir.clone())),
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Opts {
    /// Build instances for nodes the place lacks.
    pub create_missing: bool,
    /// Leave instances no file describes alone.
    pub keep_unknowns: bool,
    /// Only scripts and instances with scripts inside.
    pub code_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// It came from a file that is gone.
    FileGone,
    /// No file describes it (a mapped folder without Keep Unknowns).
    Unknown,
}

pub enum Step {
    Create { parent: Ref, snap: Box<Snap>, replace: Option<Ref>, file: Option<PathBuf> },
    Set { r: Ref, prop: String, value: Variant, file: Option<PathBuf> },
    Delete { r: Ref, why: Why, file: Option<PathBuf> },
}

#[derive(Default)]
pub struct Plan {
    pub steps: Vec<Step>,
    /// Things left alone and why (missing with Live Hydrate off, a model
    /// not compared, an instance that can't be replaced).
    pub notes: Vec<String>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// (creates, sets, deletes); a create that replaces counts as both.
    pub fn counts(&self) -> (usize, usize, usize) {
        let (mut c, mut s, mut d) = (0, 0, 0);
        for st in &self.steps {
            match st {
                Step::Create { replace, .. } => {
                    c += 1;
                    d += replace.is_some() as usize;
                }
                Step::Set { .. } => s += 1,
                Step::Delete { .. } => d += 1,
            }
        }
        (c, s, d)
    }

    /// Scripts whose Source this plan sets.
    pub fn sources(&self) -> usize {
        self.steps.iter().filter(|s| matches!(s, Step::Set { prop, .. } if prop == "Source")).count()
    }
}

pub fn is_script(class: &str) -> bool {
    rustudio_core::doc::is_a(class, "LuaSourceContainer")
}

/// Whether a snapshot is or holds a script.
fn snap_has_code(s: &Snap) -> bool {
    if is_script(&s.class) {
        return true;
    }
    if let Some((d, kids)) = &s.dom {
        return kids.iter().any(|k| d.descendants_of(*k).any(|i| is_script(i.class.as_str())));
    }
    s.children.iter().any(snap_has_code)
}

/// Whether an instance is or holds a script.
pub fn has_code(doc: &Document, r: Ref) -> bool {
    doc.dom.descendants_of(r).any(|i| is_script(i.class.as_str()))
}

/// A copy of a snapshot without the parts that hold no code.
fn code_only_copy(s: &Snap) -> Snap {
    let mut c = clone_snap(s);
    fn prune(s: &mut Snap) {
        s.children.retain(snap_has_code);
        for c in &mut s.children {
            prune(c);
        }
    }
    prune(&mut c);
    c
}

/// How a project node's children pair with an instance's children: each
/// node's instance (same name and class, first unused), the same-named one
/// of another class it would replace, and the instance's children left over.
struct Pairing {
    same: Vec<Option<Ref>>,
    other: Vec<Option<Ref>>,
    left: Vec<Ref>,
}

fn pair(doc: &Document, r: Ref, nodes: &[Snap]) -> Pairing {
    let kids: Vec<Ref> = doc.dom.get_by_ref(r).map(|i| i.children().to_vec()).unwrap_or_default();
    let mut used: HashSet<Ref> = HashSet::new();
    let mut same = Vec::with_capacity(nodes.len());
    for c in nodes {
        let k = kids.iter().copied().find(|k| !used.contains(k) && doc.dom.get_by_ref(*k).is_some_and(|i| i.name == c.name && i.class == c.class.as_str()));
        if let Some(k) = k {
            used.insert(k);
        }
        same.push(k);
    }
    let mut other = Vec::with_capacity(nodes.len());
    for (i, c) in nodes.iter().enumerate() {
        let k = if same[i].is_some() {
            None
        } else {
            kids.iter().copied().find(|k| !used.contains(k) && doc.dom.get_by_ref(*k).is_some_and(|i| i.name == c.name))
        };
        if let Some(k) = k {
            used.insert(k);
        }
        other.push(k);
    }
    let left = kids.into_iter().filter(|k| !used.contains(k)).collect();
    Pairing { same, other, left }
}

/// Which instance each project node is (where the place has it): the File
/// Sync map, which write-back and "came from a file" deletes go by.
pub fn match_map(doc: &Document, tree: &Snap) -> HashMap<Ref, Origin> {
    let mut map = HashMap::new();
    fn walk(doc: &Document, s: &Snap, r: Ref, map: &mut HashMap<Ref, Origin>) {
        if let Some(o) = &s.origin {
            map.insert(r, o.clone());
        }
        if s.dom.is_some() {
            if let Some(file) = s.origin.as_ref().and_then(|o| o.key()) {
                for d in doc.dom.descendants_of(r).skip(1) {
                    map.insert(d.referent(), Origin::InModel { file: file.to_path_buf() });
                }
            }
            return;
        }
        let p = pair(doc, r, &s.children);
        for (c, k) in s.children.iter().zip(p.same) {
            if let Some(k) = k {
                walk(doc, c, k, map);
            }
        }
    }
    walk(doc, tree, doc.dom.root_ref(), &mut map);
    map
}

/// Compares the tree with the place within `scope`. `known` is the last
/// map (instances that came from files).
pub fn plan(doc: &Document, tree: &Snap, scope: &Scope, known: &HashMap<Ref, Origin>, opts: Opts) -> Plan {
    let mut p = Plan::default();
    walk(doc, tree, doc.dom.root_ref(), false, scope, known, opts, &mut p);
    p
}

#[allow(clippy::too_many_arguments)]
fn walk(doc: &Document, s: &Snap, r: Ref, parent_in: bool, scope: &Scope, known: &HashMap<Ref, Origin>, opts: Opts, p: &mut Plan) {
    let Some(inst) = doc.dom.get_by_ref(r) else { return };
    let here = parent_in || scope.touches(s.origin.as_ref());
    let file = origin_file(s.origin.as_ref());
    if here && (!opts.code_only || is_script(inst.class.as_str())) {
        for (k, v) in &s.props {
            if doc.prop(r, k).as_ref() != Some(v) {
                p.steps.push(Step::Set { r, prop: k.clone(), value: v.clone(), file: file.clone() });
            }
        }
    }
    let pairing = pair(doc, r, &s.children);
    for (i, c) in s.children.iter().enumerate() {
        let c_in = here || scope.touches(c.origin.as_ref());
        let c_file = origin_file(c.origin.as_ref());
        if opts.code_only && !snap_has_code(c) {
            continue;
        }
        match pairing.same[i] {
            Some(k) if c.dom.is_some() => {
                // A model file: rebuilt when it changed, else kept as it is.
                if c_in && matches!(scope, Scope::Paths(_)) {
                    p.steps.push(Step::Create { parent: r, snap: Box::new(clone_snap(c)), replace: Some(k), file: c_file });
                }
            }
            Some(k) => walk(doc, c, k, here, scope, known, opts, p),
            None => {
                if !c_in {
                    continue;
                }
                if !opts.create_missing {
                    p.notes.push(format!("{}: not in the place (Live Hydrate is off)", child_path(doc, r, &c.name)));
                    continue;
                }
                let replace = pairing.other[i];
                if let Some(k) = replace {
                    if !doc.can_edit_structure(k) {
                        p.notes.push(format!("{}: the place has a {} there that can't be replaced", tree::path(doc, k), doc.class_of(k).map(|c| c.to_string()).unwrap_or_default()));
                        continue;
                    }
                }
                if c.dom.is_none() && !rustudio_core::doc::is_creatable_class(&c.class) {
                    p.notes.push(format!(
                        "{}: class {} is not creatable and cannot be created",
                        child_path(doc, r, &c.name),
                        c.class
                    ));
                    continue;
                }
                let mut snap = if opts.code_only { code_only_copy(c) } else { clone_snap(c) };
                prune_uncreatable(&mut snap, &child_path(doc, r, &c.name), &mut p.notes);
                p.steps.push(Step::Create { parent: r, snap: Box::new(snap), replace, file: c_file });
            }
        }
    }
    // The instance's children no node describes.
    let keeps = opts.keep_unknowns || s.keep_unknowns || !matches!(s.origin, Some(Origin::Dir { .. }));
    for k in pairing.left {
        if !doc.can_edit_structure(k) || (opts.code_only && !has_code(doc, k)) {
            continue;
        }
        let came_from = known.get(&k).filter(|o| o.key().is_some());
        let gone = came_from.is_some_and(|o| here || scope.touches(Some(o)));
        if gone {
            p.steps.push(Step::Delete { r: k, why: Why::FileGone, file: origin_file(came_from) });
        } else if here && !keeps && came_from.is_none() {
            p.steps.push(Step::Delete { r: k, why: Why::Unknown, file: None });
        }
    }
}

/// Drops non-creatable descendants from a newly planned snapshot subtree so
/// invalid `$className` / `.model.json` entries cannot reach the document or
/// Team Create server, recording a note for each skipped node.
fn prune_uncreatable(s: &mut Snap, base_path: &str, notes: &mut Vec<String>) {
    if s.dom.is_some() {
        return;
    }
    let mut kept = Vec::with_capacity(s.children.len());
    for mut c in std::mem::take(&mut s.children) {
        let cp = format!("{base_path}.{}", c.name);
        if c.dom.is_none() && !rustudio_core::doc::is_creatable_class(&c.class) {
            notes.push(format!("{cp}: class {} is not creatable and cannot be created", c.class));
            continue;
        }
        prune_uncreatable(&mut c, &cp, notes);
        kept.push(c);
    }
    s.children = kept;
}

fn child_path(doc: &Document, parent: Ref, name: &str) -> String {
    let pp = tree::path(doc, parent);
    if pp == "game" { name.to_string() } else { format!("{pp}.{name}") }
}

/// One line of the preview / log for a step, with the path as it is now.
pub struct Line {
    pub kind: &'static str,
    pub path: String,
    pub class: String,
    pub prop: Option<String>,
    pub file: Option<PathBuf>,
    /// (old, new) for a text property (Source…), else short values.
    pub old: Option<String>,
    pub new: Option<String>,
    pub instances: usize,
}

fn text_of(v: &Variant) -> String {
    match v {
        Variant::String(s) => s.clone(),
        other => format!("{other:?}"),
    }
}

pub fn lines(doc: &Document, plan: &Plan) -> Vec<Line> {
    plan.steps
        .iter()
        .map(|s| match s {
            Step::Create { parent, snap, replace, file } => Line {
                kind: if replace.is_some() { "replace" } else { "create" },
                path: child_path(doc, *parent, &snap.name),
                class: snap.class.clone(),
                prop: None,
                file: file.clone(),
                old: None,
                new: snap.props.iter().find(|(k, _)| k == "Source").map(|(_, v)| text_of(v)),
                instances: count(snap),
            },
            Step::Set { r, prop, value, file } => Line {
                kind: "set",
                path: tree::path(doc, *r),
                class: doc.class_of(*r).map(|c| c.to_string()).unwrap_or_default(),
                prop: Some(prop.clone()),
                file: file.clone(),
                old: Some(doc.prop(*r, prop).map(|v| text_of(&v)).unwrap_or_default()),
                new: Some(text_of(value)),
                instances: 1,
            },
            Step::Delete { r, why, file } => Line {
                kind: match why {
                    Why::FileGone => "delete",
                    Why::Unknown => "delete unknown",
                },
                path: tree::path(doc, *r),
                class: doc.class_of(*r).map(|c| c.to_string()).unwrap_or_default(),
                prop: None,
                file: file.clone(),
                old: None,
                new: None,
                instances: doc.dom.descendants_of(*r).count(),
            },
        })
        .collect()
}

/// What applying did, for the log: (step line, outcome).
pub struct Applied {
    pub path: String,
    pub what: String,
    pub file: Option<PathBuf>,
    /// The instance, for scripts whose Source was set (live commits).
    pub source_set: Option<Ref>,
    /// Local instances touched by this step (for attributing Team Create failures).
    pub refs: Vec<Ref>,
    pub error: Option<String>,
}

/// Applies a plan as document edits (undoable, journaled: a live Team
/// Create document sends them).
pub fn apply(doc: &mut Document, plan: Plan) -> Vec<Applied> {
    let mut out = Vec::new();
    let mut sets: Vec<(Ref, rbx_dom_weak::Ustr, Variant)> = Vec::new();
    for step in plan.steps {
        match step {
            Step::Set { r, prop, value, file } => {
                let source = (prop == "Source").then_some(r);
                let what = match &value {
                    Variant::String(s) if prop == "Source" => format!("Source ({} lines)", s.lines().count()),
                    _ => format!("set {prop}"),
                };
                out.push(Applied { path: tree::path(doc, r), what, file, source_set: source, refs: vec![r], error: None });
                sets.push((r, ustr(&prop), value));
            }
            Step::Create { parent, snap, replace, file } => {
                let path = child_path(doc, parent, &snap.name);
                let mut refs = Vec::new();
                if let Some(old) = replace {
                    refs.extend(doc.subtree(old));
                    doc.remove(&[old]);
                }
                let n = count(&snap);
                let what = match (replace.is_some(), n) {
                    (true, n) => format!("replaced ({n} instance(s))"),
                    (false, 1) => format!("created {}", snap.class),
                    (false, n) => format!("created {} with {} inside", snap.class, n - 1),
                };
                let error = match create(doc, parent, &snap) {
                    Ok(r) => {
                        refs.extend(doc.subtree(r));
                        None
                    }
                    Err(e) => Some(e),
                };
                out.push(Applied { path, what, file, source_set: None, refs, error });
            }
            Step::Delete { r, why, file } => {
                let path = tree::path(doc, r);
                let refs = doc.subtree(r);
                let n = refs.len();
                let gone = doc.remove(&[r]);
                let what = format!("deleted ({n} instance(s){})", if why == Why::Unknown { ", no file describes it" } else { ", its file is gone" });
                out.push(Applied { path, what, file, source_set: None, refs, error: (gone == 0).then(|| "it couldn't be deleted".into()) });
            }
        }
    }
    if !sets.is_empty() {
        doc.set_props("File Sync", sets, None);
    }
    out
}

/// Where a queued create goes: an instance the place has, or one an earlier
/// item of the same queue made.
#[derive(Clone, Copy, Debug)]
pub enum Target {
    Ref(Ref),
    Made(usize),
}

/// Approximate payload byte weight of a single property value for live batch
/// budgeting.
fn variant_payload_bytes(v: &Variant) -> usize {
    match v {
        Variant::String(s) => s.len() + 16,
        Variant::BinaryString(b) => AsRef::<[u8]>::as_ref(b).len() + 16,
        Variant::SharedString(s) => s.data().len() + 24,
        Variant::Attributes(a) => {
            let mut tmp = Vec::new();
            a.to_writer(&mut tmp).map_or(64, |_| tmp.len() + 16)
        }
        Variant::Tags(t) => t.iter().map(|s| s.len() + 4).sum::<usize>() + 16,
        _ => 32,
    }
}

/// Approximate payload byte weight of one `Snap` (without descending into
/// already-split children).
fn snap_payload_bytes(s: &Snap) -> usize {
    64 + s.name.len() + s.class.len() + s.props.iter().map(|(k, v)| k.len() + variant_payload_bytes(v)).sum::<usize>()
}

/// One item of a live apply sent in batches (Team Create drops oversized
/// bursts): a create without its children (they follow as their own items,
/// parents first), a deferred internal `Ref` property fixup, a set or a delete.
pub enum Queued {
    Create { parent: Target, slot: usize, snap: Box<Snap>, replace: Option<Ref>, file: Option<PathBuf>, top: bool },
    SetRef { owner: Target, prop: String, target: Target },
    Set { r: Ref, prop: String, value: Variant, file: Option<PathBuf> },
    Delete { r: Ref, why: Why, file: Option<PathBuf> },
}

/// A plan cut into batch items; `made` holds what each create made.
pub struct LiveQueue {
    pub items: std::collections::VecDeque<Queued>,
    pub made: Vec<Option<Ref>>,
    /// Instances touched by the latest batch (including non-top child creates).
    pub touched: Vec<Ref>,
    /// Newly created `(Ref, Origin)` pairs from the latest batch (for
    /// incremental map updates without rescanning the entire place DOM).
    pub created_origins: Vec<(Ref, Origin)>,
    /// Deleted `Ref`s from the latest batch (for incremental map cleanup).
    pub deleted_refs: Vec<Ref>,
    /// Instances in the whole queue, and sent so far.
    pub total: usize,
    pub sent: usize,
    pub last: Option<std::time::Instant>,
}

impl LiveQueue {
    pub fn new(plan: Plan) -> LiveQueue {
        let mut q = LiveQueue {
            items: Default::default(),
            made: Vec::new(),
            touched: Vec::new(),
            created_origins: Vec::new(),
            deleted_refs: Vec::new(),
            total: 0,
            sent: 0,
            last: None,
        };
        // Sets first (the scripts already there), creates, deferred Ref fixups, deletes last.
        let mut deferred_refs: Vec<(usize, String, Target)> = Vec::new();
        let mut later = Vec::new();
        for step in plan.steps {
            match step {
                Step::Set { r, prop, value, file } => {
                    q.total += 1;
                    q.items.push_back(Queued::Set { r, prop, value, file });
                }
                Step::Create { parent, snap, replace, file } => {
                    q.push_create(Target::Ref(parent), *snap, replace, file, true, &mut deferred_refs);
                }
                Step::Delete { r, why, file } => later.push(Queued::Delete { r, why, file }),
            }
        }
        for (owner_slot, prop, target) in deferred_refs {
            q.items.push_back(Queued::SetRef { owner: Target::Made(owner_slot), prop, target });
        }
        q.total += later.len();
        q.items.extend(later);
        q
    }

    fn push_create(
        &mut self,
        parent: Target,
        mut snap: Snap,
        replace: Option<Ref>,
        file: Option<PathBuf>,
        top: bool,
        deferred_refs: &mut Vec<(usize, String, Target)>,
    ) {
        if let Some((dom, kids)) = snap.dom.take() {
            self.push_model_dom(parent, &dom, &kids, &snap, replace, file, top, deferred_refs);
            return;
        }
        let slot = self.made.len();
        self.made.push(None);
        let children = std::mem::take(&mut snap.children);
        self.total += 1;
        self.items.push_back(Queued::Create { parent, slot, snap: Box::new(snap), replace, file, top });
        for c in children {
            let f = origin_file(c.origin.as_ref());
            self.push_create(Target::Made(slot), c, None, f, false, deferred_refs);
        }
    }

    /// Expands a `.rbxm` / `.rbxmx` model `WeakDom` parent-first into normal
    /// per-instance `Queued::Create` items so large models obey live batch
    /// instance/byte budgets, deferring internal `Ref` properties until every
    /// instance in the model has been created.
    #[allow(clippy::too_many_arguments)]
    fn push_model_dom(
        &mut self,
        parent: Target,
        dom: &rbx_dom_weak::WeakDom,
        kids: &[Ref],
        model_snap: &Snap,
        replace: Option<Ref>,
        file: Option<PathBuf>,
        top: bool,
        deferred_refs: &mut Vec<(usize, String, Target)>,
    ) {
        let model_file = model_snap.origin.as_ref().and_then(|o| o.key()).map(Path::to_path_buf);
        let mut dom_to_slot: HashMap<Ref, usize> = HashMap::new();
        let mut raw_refs: Vec<(usize, String, Ref)> = Vec::new();

        #[allow(clippy::too_many_arguments)]
        fn walk_dom(
            q: &mut LiveQueue,
            dom: &rbx_dom_weak::WeakDom,
            r: Ref,
            parent: Target,
            override_name: Option<&str>,
            extra_props: &[(String, Variant)],
            origin: Option<Origin>,
            replace: Option<Ref>,
            file: Option<PathBuf>,
            top: bool,
            model_file: Option<&PathBuf>,
            dom_to_slot: &mut HashMap<Ref, usize>,
            raw_refs: &mut Vec<(usize, String, Ref)>,
        ) {
            let Some(inst) = dom.get_by_ref(r) else { return };
            if !rustudio_core::doc::is_creatable_class(inst.class.as_str()) {
                return;
            }
            let slot = q.made.len();
            q.made.push(None);
            dom_to_slot.insert(r, slot);
            let mut props = Vec::with_capacity(inst.properties.len() + extra_props.len());
            for (k, v) in &inst.properties {
                if let Variant::Ref(target) = v {
                    if !target.is_none() {
                        raw_refs.push((slot, k.to_string(), *target));
                        continue;
                    }
                }
                props.push((k.to_string(), v.clone()));
            }
            for (k, v) in extra_props {
                props.retain(|(n, _)| n != k);
                props.push((k.clone(), v.clone()));
            }
            let node = Snap {
                name: override_name.map(String::from).unwrap_or_else(|| inst.name.clone()),
                class: inst.class.to_string(),
                props,
                children: Vec::new(),
                origin,
                keep_unknowns: false,
                dom: None,
            };
            q.total += 1;
            q.items.push_back(Queued::Create { parent, slot, snap: Box::new(node), replace, file, top });
            for &child in inst.children() {
                let child_origin = model_file.map(|f| Origin::InModel { file: f.clone() });
                walk_dom(
                    q,
                    dom,
                    child,
                    Target::Made(slot),
                    None,
                    &[],
                    child_origin,
                    None,
                    model_file.cloned(),
                    false,
                    model_file,
                    dom_to_slot,
                    raw_refs,
                );
            }
        }

        if kids.len() == 1 {
            walk_dom(
                self,
                dom,
                kids[0],
                parent,
                Some(&model_snap.name),
                &model_snap.props,
                model_snap.origin.clone(),
                replace,
                file,
                top,
                model_file.as_ref(),
                &mut dom_to_slot,
                &mut raw_refs,
            );
        } else {
            let slot = self.made.len();
            self.made.push(None);
            let wrapper = Snap {
                name: model_snap.name.clone(),
                class: "Folder".into(),
                props: model_snap.props.clone(),
                children: Vec::new(),
                origin: model_snap.origin.clone(),
                keep_unknowns: model_snap.keep_unknowns,
                dom: None,
            };
            self.total += 1;
            self.items.push_back(Queued::Create { parent, slot, snap: Box::new(wrapper), replace, file: file.clone(), top });
            for &k in kids {
                let child_origin = model_file.as_ref().map(|f| Origin::InModel { file: f.clone() });
                walk_dom(
                    self,
                    dom,
                    k,
                    Target::Made(slot),
                    None,
                    &[],
                    child_origin,
                    None,
                    file.clone(),
                    false,
                    model_file.as_ref(),
                    &mut dom_to_slot,
                    &mut raw_refs,
                );
            }
        }
        for (owner_slot, prop, target_dom_ref) in raw_refs {
            if let Some(&target_slot) = dom_to_slot.get(&target_dom_ref) {
                deferred_refs.push((owner_slot, prop, Target::Made(target_slot)));
            }
        }
    }

    pub fn is_done(&self) -> bool {
        self.items.is_empty()
    }

    /// Applies items until about `budget` instances went (at least one item).
    pub fn apply_batch(&mut self, doc: &mut Document, budget: usize) -> Vec<Applied> {
        self.apply_batch_with_bytes(doc, budget, usize::MAX)
    }

    /// Applies items until either `budget` instances or `byte_budget` payload
    /// bytes have been applied (always making progress with at least one item).
    /// Returns what was applied, for the log (creates inside a new folder are
    /// folded into its line).
    pub fn apply_batch_with_bytes(
        &mut self,
        doc: &mut Document,
        budget: usize,
        byte_budget: usize,
    ) -> Vec<Applied> {
        let mut out = Vec::new();
        let mut used = 0usize;
        let mut used_bytes = 0usize;
        let mut sets: Vec<(Ref, rbx_dom_weak::Ustr, Variant)> = Vec::new();
        let max_inst = budget.max(1);
        let max_bytes = byte_budget.max(1);
        while let Some(item) = self.items.front() {
            let (weight, item_bytes) = match item {
                Queued::Create { snap, .. } => (count(snap), snap_payload_bytes(snap)),
                Queued::Set { prop, value, .. } => (1, 32 + prop.len() + variant_payload_bytes(value)),
                Queued::SetRef { prop, .. } => (0, 32 + prop.len()),
                Queued::Delete { .. } => (1, 24),
            };
            if used > 0 && (used + weight > max_inst || used_bytes + item_bytes > max_bytes) {
                break;
            }
            used += weight;
            used_bytes += item_bytes;
            self.sent += weight;
            match self.items.pop_front().unwrap() {
                Queued::Set { r, prop, value, file } => {
                    let source = (prop == "Source").then_some(r);
                    let what = match &value {
                        Variant::String(s) if prop == "Source" => format!("Source ({} lines)", s.lines().count()),
                        _ => format!("set {prop}"),
                    };
                    self.touched.push(r);
                    out.push(Applied { path: tree::path(doc, r), what, file, source_set: source, refs: vec![r], error: None });
                    sets.push((r, ustr(&prop), value));
                }
                Queued::SetRef { owner, prop, target } => {
                    let resolve = |t: Target| match t {
                        Target::Ref(r) => Some(r),
                        Target::Made(i) => self.made.get(i).copied().flatten(),
                    };
                    if let (Some(owner_ref), Some(target_ref)) = (resolve(owner), resolve(target)) {
                        if doc.dom.get_by_ref(owner_ref).is_some() && doc.dom.get_by_ref(target_ref).is_some() {
                            self.touched.push(owner_ref);
                            sets.push((owner_ref, ustr(&prop), Variant::Ref(target_ref)));
                        }
                    }
                }
                Queued::Delete { r, why, file } => {
                    let path = tree::path(doc, r);
                    let refs = doc.subtree(r);
                    let n = refs.len();
                    self.touched.extend(refs.iter().copied());
                    self.deleted_refs.extend(refs.iter().copied());
                    let gone = doc.remove(&[r]);
                    let what = format!("deleted ({n} instance(s){})", if why == Why::Unknown { ", no file describes it" } else { ", its file is gone" });
                    out.push(Applied { path, what, file, source_set: None, refs, error: (gone == 0).then(|| "it couldn't be deleted".into()) });
                }
                Queued::Create { parent, slot, snap, replace, file, top } => {
                    let parent = match parent {
                        Target::Ref(r) => Some(r),
                        Target::Made(i) => self.made.get(i).copied().flatten(),
                    };
                    let Some(parent) = parent.filter(|p| doc.dom.get_by_ref(*p).is_some()) else {
                        out.push(Applied { path: snap.name.clone(), what: "not created".into(), file, source_set: None, refs: Vec::new(), error: Some("its parent wasn't created".into()) });
                        continue;
                    };
                    let path = child_path(doc, parent, &snap.name);
                    let mut refs = Vec::new();
                    if let Some(old) = replace {
                        let old_sub = doc.subtree(old);
                        self.deleted_refs.extend(old_sub.iter().copied());
                        refs.extend(old_sub);
                        doc.remove(&[old]);
                    }
                    let origin = snap.origin.clone();
                    match create(doc, parent, &snap) {
                        Ok(r) => {
                            self.made[slot] = Some(r);
                            if let Some(o) = origin {
                                self.created_origins.push((r, o));
                            }
                            refs.extend(doc.subtree(r));
                            self.touched.extend(refs.iter().copied());
                            if top {
                                out.push(Applied { path, what: format!("created {}", snap.class), file, source_set: None, refs, error: None });
                            }
                        }
                        Err(e) => out.push(Applied { path, what: "not created".into(), file, source_set: None, refs, error: Some(e) }),
                    }
                }
            }
        }
        if !sets.is_empty() {
            doc.set_props("File Sync", sets, None);
        }
        self.last = Some(std::time::Instant::now());
        out
    }
}

/// One mapped path of the project and where it lands in the place.
#[derive(Clone, Debug, PartialEq)]
pub struct MapRow {
    /// "ServerScriptService.Game".
    pub place: String,
    /// "src/server/" (a folder ends in /) or "src/x.client.luau".
    pub disk: String,
    /// The place has it.
    pub has: bool,
    /// The class the files make.
    pub class: String,
    /// Files under it (a folder), else 1.
    pub files: usize,
}

/// The project's mapped paths and where they land in the place.
pub fn mappings(doc: &Document, tree: &Snap, root: &Path) -> Vec<MapRow> {
    let mut out = Vec::new();
    fn files(s: &Snap) -> usize {
        let own = matches!(s.origin, Some(Origin::File { .. }) | Some(Origin::Model { .. }) | Some(Origin::Dir { init: Some(_), .. })) as usize;
        own + s.children.iter().map(files).sum::<usize>()
    }
    fn walk(doc: &Document, s: &Snap, r: Option<Ref>, path: &str, root: &Path, out: &mut Vec<MapRow>) {
        let disk = match &s.origin {
            // Shown with `/` on every OS, like the project file's paths.
            Some(Origin::Dir { dir, .. }) => Some(format!("{}/", dir.strip_prefix(root).unwrap_or(dir).display()).replace('\\', "/")),
            Some(Origin::File { file, .. }) | Some(Origin::Model { file, .. }) => Some(file.strip_prefix(root).unwrap_or(file).display().to_string().replace('\\', "/")),
            _ => None,
        };
        if let Some(d) = disk {
            out.push(MapRow { place: path.to_string(), disk: d, has: r.is_some(), class: s.class.clone(), files: files(s).max(1) });
            return;
        }
        let p = r.map(|r| pair(doc, r, &s.children));
        for (i, c) in s.children.iter().enumerate() {
            let k = p.as_ref().and_then(|p| p.same[i]);
            let cp = if path.is_empty() { c.name.clone() } else { format!("{path}.{}", c.name) };
            walk(doc, c, k, &cp, root, out);
        }
    }
    walk(doc, tree, Some(doc.dom.root_ref()), "", root, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;

    struct Fixture {
        dir: PathBuf,
        doc: Document,
    }

    /// A project mapping ServerScriptService.Game to src/server and a place
    /// that has Game with Main (old source), Stale (no file) and a Part.
    fn fixture(tag: &str) -> Fixture {
        let dir = std::env::temp_dir().join(format!("rustudio-filesync-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/server/Lib")).unwrap();
        std::fs::write(
            dir.join("default.project.json"),
            r#"{"name": "t", "tree": {"$className": "DataModel", "ServerScriptService": {"$className": "ServerScriptService", "Game": {"$path": "src/server"}}}}"#,
        )
        .unwrap();
        std::fs::write(dir.join("src/server/Main.server.luau"), "print('new')\n").unwrap();
        std::fs::write(dir.join("src/server/Lib/init.luau"), "return {}\n").unwrap();
        std::fs::write(dir.join("src/server/Other.luau"), "return 1\n").unwrap();
        let mut doc = Document::empty();
        doc.ensure_services();
        let sss = doc.find_child(doc.dom.root_ref(), "ServerScriptService").unwrap();
        let game = doc.dom.insert(sss, InstanceBuilder::new("Folder").with_name("Game"));
        doc.dom.insert(game, InstanceBuilder::new("Script").with_name("Main").with_property("Source", "print('old')\n"));
        doc.dom.insert(game, InstanceBuilder::new("ModuleScript").with_name("Other").with_property("Source", "return 0\n"));
        doc.dom.insert(game, InstanceBuilder::new("ModuleScript").with_name("Stale"));
        doc.dom.insert(game, InstanceBuilder::new("Part").with_name("Prop"));
        Fixture { dir, doc }
    }

    fn read(dir: &Path) -> Snap {
        crate::mcp::project_apply::read(&dir.join("default.project.json")).unwrap().0
    }

    fn kinds(doc: &Document, p: &Plan) -> Vec<String> {
        lines(doc, p).iter().map(|l| format!("{} {}{}", l.kind, l.path, l.prop.as_ref().map(|p| format!(".{p}")).unwrap_or_default())).collect()
    }

    #[test]
    fn nested_project_folder_takes_the_project_name() {
        // @rbxts-js/react ships default.project.json named "React" and is
        // required as `@rbxts-js.React`; Rojo names the folder from `name`.
        let dir = std::env::temp_dir().join(format!("rustudio-filesync-nested-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("pkgs/react/src")).unwrap();
        std::fs::create_dir_all(dir.join("pkgs/plain/src")).unwrap();
        std::fs::write(
            dir.join("default.project.json"),
            r#"{"name": "t", "tree": {"$className": "DataModel", "ReplicatedStorage": {"$className": "ReplicatedStorage", "Pkgs": {"$path": "pkgs"}}}}"#,
        )
        .unwrap();
        std::fs::write(dir.join("pkgs/react/default.project.json"), r#"{"name": "React", "tree": {"$path": "src"}}"#).unwrap();
        std::fs::write(dir.join("pkgs/react/src/init.luau"), "return {}\n").unwrap();
        std::fs::write(dir.join("pkgs/plain/default.project.json"), r#"{"tree": {"$path": "src"}}"#).unwrap();
        std::fs::write(dir.join("pkgs/plain/src/init.luau"), "return {}\n").unwrap();
        let tree = read(&dir);
        let rs = tree.children.iter().find(|c| c.name == "ReplicatedStorage").unwrap();
        let pkgs = rs.children.iter().find(|c| c.name == "Pkgs").unwrap();
        let mut names: Vec<_> = pkgs.children.iter().map(|c| (c.name.as_str(), c.class.as_str())).collect();
        names.sort();
        assert_eq!(names, [("React", "ModuleScript"), ("plain", "ModuleScript")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    const ALL_IN: Opts = Opts { create_missing: true, keep_unknowns: false, code_only: false };

    #[test]
    fn attach_plans_the_whole_tree_with_the_safety_options() {
        let f = fixture("attach");
        let tree = read(&f.dir);
        let none = HashMap::new();
        let k = kinds(&f.doc, &plan(&f.doc, &tree, &Scope::All, &none, ALL_IN));
        assert_eq!(
            k,
            [
                "create ServerScriptService.Game.Lib",
                "set ServerScriptService.Game.Main.Source",
                "set ServerScriptService.Game.Other.Source",
                "delete unknown ServerScriptService.Game.Stale",
                "delete unknown ServerScriptService.Game.Prop",
            ]
        );
        // Keep Unknowns: nothing deleted; Live Hydrate off: nothing created.
        let keep = Opts { keep_unknowns: true, create_missing: false, ..ALL_IN };
        let p = plan(&f.doc, &tree, &Scope::All, &none, keep);
        assert_eq!(kinds(&f.doc, &p), ["set ServerScriptService.Game.Main.Source", "set ServerScriptService.Game.Other.Source"]);
        assert!(p.notes.iter().any(|n| n.contains("Game.Lib") && n.contains("Live Hydrate")), "{:?}", p.notes);
        // Only Code Mode: the Part (no code) is left alone.
        let code = Opts { code_only: true, ..ALL_IN };
        let k = kinds(&f.doc, &plan(&f.doc, &tree, &Scope::All, &none, code));
        assert!(k.contains(&"delete unknown ServerScriptService.Game.Stale".to_string()) && !k.iter().any(|l| l.contains("Prop")), "{k:?}");
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[test]
    fn a_changed_file_touches_only_its_instance() {
        let mut f = fixture("scope");
        let tree = read(&f.dir);
        // Place wins at attach: nothing applied, only the map made.
        let map = match_map(&f.doc, &tree);
        let main_file = std::fs::canonicalize(f.dir.join("src/server/Main.server.luau")).unwrap();
        let scope = Scope::Paths([main_file.clone()].into());
        let p = plan(&f.doc, &tree, &scope, &map, ALL_IN);
        assert_eq!(kinds(&f.doc, &p), ["set ServerScriptService.Game.Main.Source"], "Other differs too but its file didn't change");
        assert_eq!(p.steps.iter().filter_map(|s| if let Step::Set { file, .. } = s { file.clone() } else { None }).next(), Some(main_file));
        let out = apply(&mut f.doc, p);
        assert!(out[0].source_set.is_some() && out[0].error.is_none());
        let main = tree::resolve(&f.doc, "ServerScriptService.Game.Main").unwrap();
        assert_eq!(f.doc.prop(main, "Source"), Some(Variant::String("print('new')\n".into())));

        // A new file and a removed file (one that came from a file).
        let root = std::fs::canonicalize(&f.dir).unwrap();
        std::fs::write(root.join("src/server/New.client.luau"), "print(2)\n").unwrap();
        std::fs::remove_file(root.join("src/server/Other.luau")).unwrap();
        let tree = read(&f.dir);
        let scope = Scope::Paths([root.join("src/server/New.client.luau"), root.join("src/server/Other.luau")].into());
        let p = plan(&f.doc, &tree, &scope, &map, ALL_IN);
        assert_eq!(kinds(&f.doc, &p), ["create ServerScriptService.Game.New", "delete ServerScriptService.Game.Other"]);
        // Stale (no file, unknown) and Prop are outside the scope: kept.
        apply(&mut f.doc, p);
        assert!(tree::resolve(&f.doc, "ServerScriptService.Game.Stale").is_ok());
        assert_eq!(f.doc.class_of(tree::resolve(&f.doc, "ServerScriptService.Game.New").unwrap()).unwrap().as_str(), "LocalScript");
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[test]
    fn a_removed_file_deletes_even_with_keep_unknowns() {
        let f = fixture("gone");
        let tree = read(&f.dir);
        let map = match_map(&f.doc, &tree);
        let root = std::fs::canonicalize(&f.dir).unwrap();
        std::fs::remove_file(root.join("src/server/Other.luau")).unwrap();
        let tree = read(&f.dir);
        let keep = Opts { keep_unknowns: true, ..ALL_IN };
        let p = plan(&f.doc, &tree, &Scope::Paths([root.join("src/server/Other.luau")].into()), &map, keep);
        assert_eq!(kinds(&f.doc, &p), ["delete ServerScriptService.Game.Other"]);
        assert_eq!(p.counts(), (0, 0, 1));
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[test]
    fn applied_twice_leaves_nothing_and_maps_every_file() {
        let mut f = fixture("again");
        let tree = read(&f.dir);
        let p = plan(&f.doc, &tree, &Scope::All, &HashMap::new(), ALL_IN);
        assert_eq!(p.counts(), (1, 2, 2));
        apply(&mut f.doc, p);
        let again = plan(&f.doc, &tree, &Scope::All, &HashMap::new(), ALL_IN);
        assert!(again.is_empty(), "{:?}", kinds(&f.doc, &again));
        let map = match_map(&f.doc, &tree);
        let lib = tree::resolve(&f.doc, "ServerScriptService.Game.Lib").unwrap();
        assert!(matches!(map.get(&lib), Some(Origin::Dir { .. })));
        let m = mappings(&f.doc, &tree, &std::fs::canonicalize(&f.dir).unwrap());
        assert_eq!(m.len(), 1);
        assert_eq!((m[0].place.as_str(), m[0].disk.as_str(), m[0].has, m[0].class.as_str(), m[0].files), ("ServerScriptService.Game", "src/server/", true, "Folder", 3));
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    /// A live apply cut into batches builds the same place as one apply:
    /// parents before children, each batch within its budget.
    #[test]
    fn a_live_queue_builds_the_same_place_in_batches() {
        let mut f = fixture("queue");
        let root = std::fs::canonicalize(&f.dir).unwrap();
        for i in 0..12 {
            std::fs::create_dir_all(root.join(format!("src/server/Lib/Sub{}", i % 3))).unwrap();
            std::fs::write(root.join(format!("src/server/Lib/Sub{}/M{i}.luau", i % 3)), format!("return {i}\n")).unwrap();
        }
        let tree = read(&f.dir);
        let p = plan(&f.doc, &tree, &Scope::All, &HashMap::new(), ALL_IN);
        let mut q = LiveQueue::new(p);
        let total = q.total;
        assert!(total > 16, "{total}");
        let mut batches = 0;
        while !q.is_done() {
            let before = q.sent;
            let out = q.apply_batch(&mut f.doc, 5);
            assert!(q.sent - before <= 5, "batch of {}", q.sent - before);
            assert!(out.iter().all(|a| a.error.is_none()), "{:?}", out.iter().map(|a| &a.error).collect::<Vec<_>>());
            batches += 1;
        }
        assert_eq!(q.sent, total);
        assert!(batches >= total / 5);
        // Nothing left to do: the queue built what one apply would.
        let again = plan(&f.doc, &tree, &Scope::All, &HashMap::new(), ALL_IN);
        assert!(again.is_empty(), "{:?}", kinds(&f.doc, &again));
        assert!(tree::resolve(&f.doc, "ServerScriptService.Game.Lib.Sub2.M11").is_ok());
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[test]
    fn stress_1000_instances_with_nested_packages_and_byte_budget() {
        let dir = std::env::temp_dir().join(format!(
            "rustudio-filesync-stress1k-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Packages")).unwrap();
        std::fs::create_dir_all(dir.join("src/ReplicatedStorage/TopbarPlus/Icon/Packages")).unwrap();
        std::fs::write(
            dir.join("src/ReplicatedStorage/TopbarPlus/Icon/Packages/init.meta.json"),
            r#"{"ignoreUnknownInstances": true}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("src/ReplicatedStorage/TopbarPlus/Icon/Packages/GoodSignal.lua"),
            "return {}\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("default.project.json"),
            r#"{
              "name": "Stress1K",
              "tree": {
                "$className": "DataModel",
                "ReplicatedStorage": {
                  "$path": "src/ReplicatedStorage",
                  "Packages": { "$path": "Packages" }
                }
              }
            }"#,
        )
        .unwrap();
        // Create 20 groups × 50 scripts = 1,000 ModuleScripts (~4 KiB each in group 0 to exercise byte budgeting).
        let big_body = "-- stress payload line\n".repeat(200);
        for g in 0..20 {
            let group_dir = dir.join(format!("Packages/Group{g:02}"));
            std::fs::create_dir_all(&group_dir).unwrap();
            for i in 0..50 {
                let body = if g == 0 {
                    format!("{big_body}return {i}\n")
                } else {
                    format!("return {g} * 100 + {i}\n")
                };
                std::fs::write(group_dir.join(format!("Mod{i:02}.luau")), body).unwrap();
            }
        }

        let mut doc = Document::empty();
        doc.ensure_services();
        let tree = read(&dir);
        let p = plan(&doc, &tree, &Scope::All, &HashMap::new(), ALL_IN);
        let mut q = LiveQueue::new(p);
        assert!(q.total >= 1020, "expected >=1020 items, got {}", q.total);

        let mut batches = 0usize;
        let mut byte_limited_batches = 0usize;
        while !q.is_done() {
            let before = q.sent;
            let out = q.apply_batch_with_bytes(&mut doc, 40, 16 * 1024);
            let sent_now = q.sent - before;
            assert!(sent_now <= 40, "instance budget exceeded: {sent_now}");
            if sent_now < 40 && !q.is_done() {
                byte_limited_batches += 1;
            }
            assert!(
                out.iter().all(|a| a.error.is_none()),
                "errors: {:?}",
                out.iter().filter_map(|a| a.error.as_deref()).collect::<Vec<_>>()
            );
            batches += 1;
        }
        assert!(byte_limited_batches > 0, "expected large scripts to trigger byte budget");
        assert!(batches > 25, "expected many batches, got {batches}");

        // Nested Packages folders must be Folders, never the Packages service.
        let pkgs = tree::resolve(&doc, "ReplicatedStorage.Packages").unwrap();
        assert_eq!(doc.class_of(pkgs).unwrap().as_str(), "Folder");
        let icon_pkgs = tree::resolve(&doc, "ReplicatedStorage.TopbarPlus.Icon.Packages").unwrap();
        assert_eq!(doc.class_of(icon_pkgs).unwrap().as_str(), "Folder");
        assert!(tree::resolve(&doc, "ReplicatedStorage.Packages.Group19.Mod49").is_ok());

        // Zero drift after streaming completes.
        let again = plan(&doc, &tree, &Scope::All, &HashMap::new(), ALL_IN);
        assert!(again.is_empty(), "{:?}", kinds(&doc, &again));

        // Rapid churn: edit, rename, delete, recreate.
        let map = match_map(&doc, &tree);
        std::fs::write(dir.join("Packages/Group00/Mod00.luau"), "return 'edited'\n").unwrap();
        std::fs::rename(
            dir.join("Packages/Group00/Mod01.luau"),
            dir.join("Packages/Group00/Mod01Renamed.luau"),
        )
        .unwrap();
        std::fs::remove_file(dir.join("Packages/Group00/Mod02.luau")).unwrap();
        let tree2 = read(&dir);
        let p2 = plan(&doc, &tree2, &Scope::All, &map, ALL_IN);
        let mut q2 = LiveQueue::new(p2);
        while !q2.is_done() {
            let out = q2.apply_batch_with_bytes(&mut doc, 40, 16 * 1024);
            assert!(out.iter().all(|a| a.error.is_none()));
        }
        let m0 = tree::resolve(&doc, "ReplicatedStorage.Packages.Group00.Mod00").unwrap();
        assert_eq!(doc.prop(m0, "Source"), Some(Variant::String("return 'edited'\n".into())));
        assert!(tree::resolve(&doc, "ReplicatedStorage.Packages.Group00.Mod01").is_err());
        assert!(tree::resolve(&doc, "ReplicatedStorage.Packages.Group00.Mod01Renamed").is_ok());
        assert!(tree::resolve(&doc, "ReplicatedStorage.Packages.Group00.Mod02").is_err());
        let again2 = plan(&doc, &tree2, &Scope::All, &match_map(&doc, &tree2), ALL_IN);
        assert!(again2.is_empty(), "{:?}", kinds(&doc, &again2));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_queue_splits_rbxm_model_and_resolves_internal_refs_across_batches() {
        let dir = std::env::temp_dir().join(format!(
            "rustudio-filesync-model-split-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("default.project.json"),
            r#"{"name": "M", "tree": {"$className": "DataModel", "Workspace": {"$path": "src"}}}"#,
        )
        .unwrap();

        // Build a 4-instance model with internal Ref properties (PrimaryPart, Part0, Part1).
        let mut model_dom = rbx_dom_weak::WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = model_dom.root_ref();
        let rig = model_dom.insert(root, InstanceBuilder::new("Model").with_name("Rig"));
        let p0 = model_dom.insert(rig, InstanceBuilder::new("Part").with_name("RootPart"));
        let p1 = model_dom.insert(rig, InstanceBuilder::new("Part").with_name("Torso"));
        let joint = model_dom.insert(p0, InstanceBuilder::new("Motor6D").with_name("Waist"));
        model_dom
            .get_by_ref_mut(rig)
            .unwrap()
            .properties
            .insert(ustr("PrimaryPart"), Variant::Ref(p0));
        let j = model_dom.get_by_ref_mut(joint).unwrap();
        j.properties.insert(ustr("Part0"), Variant::Ref(p0));
        j.properties.insert(ustr("Part1"), Variant::Ref(p1));
        let mut rbxm = Vec::new();
        rustudio_core::doc::binary_to_writer(&mut rbxm, &model_dom, &[rig]).unwrap();
        std::fs::write(dir.join("src/Rig.rbxm"), rbxm).unwrap();

        let mut doc = Document::empty();
        doc.ensure_services();
        let tree = read(&dir);
        let p = plan(&doc, &tree, &Scope::All, &HashMap::new(), ALL_IN);
        let mut q = LiveQueue::new(p);
        assert_eq!(q.total, 4, "model should expand into 4 per-instance create items");

        let mut batches = 0usize;
        while !q.is_done() {
            let out = q.apply_batch_with_bytes(&mut doc, 2, usize::MAX);
            assert!(out.iter().all(|a| a.error.is_none()));
            batches += 1;
        }
        assert!(batches >= 2, "expected model to span multiple batches, got {batches}");

        let new_rig = tree::resolve(&doc, "Workspace.Rig").unwrap();
        let new_p0 = tree::resolve(&doc, "Workspace.Rig.RootPart").unwrap();
        let new_p1 = tree::resolve(&doc, "Workspace.Rig.Torso").unwrap();
        let new_joint = tree::resolve(&doc, "Workspace.Rig.RootPart.Waist").unwrap();
        assert_eq!(doc.prop(new_rig, "PrimaryPart"), Some(Variant::Ref(new_p0)));
        assert_eq!(doc.prop(new_joint, "Part0"), Some(Variant::Ref(new_p0)));
        assert_eq!(doc.prop(new_joint, "Part1"), Some(Variant::Ref(new_p1)));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
