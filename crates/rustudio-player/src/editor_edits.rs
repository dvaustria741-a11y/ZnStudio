//! The editor's changes to a Play presentation document, on their way to the
//! DataModel it mirrors. The editor (Explorer, Properties, the transform
//! tools) writes the mirror; its journal marks are read here and applied to
//! the running side as a script's own writes would be, so Changed fires and a
//! server edit replicates while a client edit stays with that client.

use rbx_dom_weak::{
    types::{Ref, Variant},
    Instance, InstanceBuilder, Ustr,
};
use rustudio_core::doc::{Document, Mark, Marks, Reader};

pub(crate) enum EditorEdit {
    Name(Ref, String),
    Property(Ref, Ustr, Option<Variant>),
    Tree(Vec<Instance>),
    Remove(Ref),
    /// What is selected in this DataModel (its Selection service).
    Select(Vec<Ref>),
}

#[cfg(not(target_arch = "wasm32"))]
impl EditorEdit {
    /// Whether this changes the place, not only what is selected.
    pub(crate) fn changes_model(&self) -> bool {
        !matches!(self, EditorEdit::Select(_))
    }
}

/// The edits since the last publication: this is the presentation document's
/// RenderSnapshot reader, which each applied publication advances, so only the
/// editor's changes are found. `sent` is the selection last handed over.
pub(crate) fn take_doc_edits(doc: &mut Document, sent: &mut Vec<Ref>) -> Vec<EditorEdit> {
    let marks = doc.marks_for(Reader::RenderSnapshot);
    let mut edits = Vec::new();
    let mut seen_props = rustc_hash::FxHashSet::default();
    let mut seen_tree = rustc_hash::FxHashSet::default();
    if let Marks::Some(marks) = marks {
        for mark in marks {
            match mark {
                Mark::Tree(r) if seen_tree.insert(r) => {
                    if doc.exists(r) {
                        edits.push(EditorEdit::Tree(doc.dom.descendants_of(r).cloned().collect()));
                    } else {
                        edits.push(EditorEdit::Remove(r));
                    }
                }
                Mark::Prop(r, key) if seen_props.insert((r, key)) => {
                    if let Some(node) = doc.dom.get_by_ref(r) {
                        if key == "Name" {
                            edits.push(EditorEdit::Name(r, node.name.clone()));
                        } else {
                            // Undo can remove a stored override. Send its effective
                            // default through the usual Changed and replication path.
                            let value = node.properties.get(&key).cloned().or_else(|| doc.prop_key(r, key));
                            edits.push(EditorEdit::Property(r, key, value));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if doc.selection != *sent {
        sent.clone_from(&doc.selection);
        edits.push(EditorEdit::Select(doc.selection.clone()));
    }
    edits
}

pub(crate) fn apply_doc_edits(rt: &rustudio_engine::runtime::Runtime, edits: Vec<EditorEdit>) {
    for edit in edits {
        match edit {
            EditorEdit::Name(r, name) => rt.apply_name(r, &name),
            EditorEdit::Property(r, key, Some(value)) => {
                rt.apply_prop(r, &key, value);
                rt.sync_editor_sound(r, &key);
            }
            EditorEdit::Property(r, key, None) => {
                rt.reset_prop_default(r, &key);
                rt.sync_editor_sound(r, &key);
            }
            // (it goes for good once no script holds it: the collector's)
            EditorEdit::Remove(r) => rt.apply_parent(r, Ref::none()),
            EditorEdit::Tree(nodes) => {
                for (index, node) in nodes.into_iter().enumerate() {
                    let r = node.referent();
                    let parent = node.parent();
                    let attach = if let Some(mut w) = rt.world_mut() {
                        let d = w.dm();
                        if parent.is_some() && !d.exists(parent) {
                            false
                        } else {
                            let new = !d.exists(r);
                            if new {
                                let builder = InstanceBuilder::new(node.class).with_referent(r)
                                    .with_name(node.name).with_prop_map(node.properties);
                                d.dom.insert(Ref::none(), builder);
                                d.mark_tree(r);
                            }
                            (new || index == 0)
                                && d.dom.get_by_ref(r).is_some_and(|node| node.parent() != parent)
                        }
                    } else {
                        false
                    };
                    if attach {
                        rt.apply_parent(r, parent);
                    }
                }
            }
            EditorEdit::Select(refs) => {
                let service = rt.world_mut().and_then(|mut w| {
                    let d = w.dm();
                    d.selection = refs.into_iter().filter(|&r| d.exists(r)).collect();
                    d.find_child(d.dom.root_ref(), "Selection")
                });
                if let Some(s) = service {
                    rt.fire(s, "SelectionChanged", vec![]);
                    rt.fire(s, "SelectionChangedThisFrame", vec![]);
                }
            }
        }
    }
    rt.dispatch();
}
