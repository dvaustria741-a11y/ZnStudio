//! An open project folder (src/project.rs reads it): the place it builds,
//! which instance came from which file, the watcher that brings changes on
//! disk in, and the write-back of edits made in rustudio.
//!
//! Rules kept here:
//! - only edits to synced instances are written, each to its own file, in
//!   place (same name, extension and line endings); nothing outside the
//!   project's mapped paths (and its project files) is ever written;
//! - a file is written only when its bytes would change, so opening a
//!   project and saving it untouched changes no file;
//! - changes on disk reach the open place within the watcher's debounce
//!   (mech::PROJECT_DEBOUNCE_MS) in edit mode; during Play they wait and are
//!   applied when Play stops (so the next Play has them);
//! - removed files go to the desktop trash (XDG), never deleted outright.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use rbx_dom_weak::types::Ref;
use rbx_dom_weak::ustr;

use rustudio_core::doc::{self, Document};
use crate::project::{self, Origin, Reader, Snap};

#[path = "project_write.rs"]
pub(crate) mod write;
#[path = "project_sourcemap.rs"]
pub mod sourcemap;

pub struct ProjectState {
    /// The project file and its folder.
    pub file: PathBuf,
    pub root: PathBuf,
    /// What its paths may resolve into (project::bound): the git repository
    /// holding it, or its folder; None when settings allow any path.
    pub bound: Option<PathBuf>,
    pub name: String,
    /// Where instances outside the mapped paths are saved.
    pub place: Option<PathBuf>,
    ignore: Vec<glob::Pattern>,
    /// The project's mapped paths (writes never leave them).
    pub mapped: Vec<PathBuf>,
    /// Synced instance → where it came from.
    pub map: HashMap<Ref, Origin>,
    /// File bytes as last read or written (what's on disk, as far as we know).
    pub disk: HashMap<PathBuf, Vec<u8>>,
    /// Which document the map belongs to (Play swaps documents).
    pub doc_id: u64,
    watcher: Option<notify::RecommendedWatcher>,
    events: Option<mpsc::Receiver<notify::Result<notify::Event>>>,
    /// Changes seen on disk, applied once quiet for the debounce.
    pending: HashSet<PathBuf>,
    /// Paths that experienced structural filesystem events (create, remove,
    /// rename) during the current debounce window so rapid delete→recreate
    /// cycles are never filtered out by byte comparison.
    pending_structural: HashSet<PathBuf>,
    pending_since: Option<std::time::Instant>,
    /// A non-synced instance changed since load / save (Ctrl+S writes the place).
    pub place_dirty: bool,
    /// Files changed during Play: applied when Play stops.
    pub reapply_after_play: bool,
    pub warnings: Vec<String>,
    /// The project's settings (src/project_config.rs).
    pub config: std::sync::Arc<crate::project_config::ProjectConfig>,
    /// The sourcemap needs writing (after a load or a change to the tree).
    pub sourcemap_dirty: bool,
    /// Files written / trashed (the self-test and Output read it).
    pub log: Vec<String>,
}

/// Opens a project file: the place plus the project's tree.
pub fn open(file: &Path) -> Result<(Document, ProjectState), String> {
    let file = std::fs::canonicalize(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let root = file.parent().unwrap_or(Path::new("/")).to_path_buf();
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let pj: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    let name = pj.get("name").and_then(|n| n.as_str()).unwrap_or("project").to_string();
    // Ignore globs: Rojo's globIgnorePaths, Argon's ignoreGlobs.
    let ignore: Vec<glob::Pattern> = ["globIgnorePaths", "ignoreGlobs"]
        .iter()
        .filter_map(|k| pj.get(*k).and_then(|v| v.as_array()))
        .flatten()
        .filter_map(|g| g.as_str().and_then(|g| glob::Pattern::new(g).ok()))
        .collect();
    let (config, config_warnings) = crate::project_config::ProjectConfig::load(&file, &pj);
    let config = std::sync::Arc::new(config);
    crate::project_config::set_active(Some(config.clone()));
    let place = find_place(&root, &name);
    let mut doc = match &place {
        Some(p) => Document::open(p)?,
        None => {
            let mut d = Document::empty();
            d.ensure_services();
            d
        }
    };
    doc.title = format!("{name} (project)");
    let mut reader = Reader::new(&root, &ignore);
    let tree = reader.project_file(&file).ok_or("the project file has no tree")?;
    let mut st = ProjectState {
        file: file.clone(),
        bound: reader.bound.clone(),
        root: root.clone(),
        name,
        place: place.clone(),
        ignore: ignore.clone(),
        mapped: Vec::new(),
        map: HashMap::new(),
        disk: HashMap::new(),
        doc_id: doc.id,
        watcher: None,
        events: None,
        pending: HashSet::new(),
        pending_structural: HashSet::new(),
        pending_since: None,
        place_dirty: false,
        reapply_after_play: false,
        warnings: config_warnings.into_iter().chain(std::mem::take(&mut reader.warnings)).collect(),
        config,
        sourcemap_dirty: true,
        log: Vec::new(),
    };
    st.disk = std::mem::take(&mut reader.read);
    st.disk.insert(file.clone(), text.into_bytes());
    collect_mapped(&tree, &mut st.mapped);
    // The tree's root is the DataModel: its children go over the place's.
    let dm = doc.dom.root_ref();
    for c in tree.children {
        st.apply(&mut doc, dm, c);
    }
    st.map.insert(dm, tree.origin.unwrap_or(Origin::Node { project: file, json_path: Vec::new() }));
    doc.mark_all();
    // The project reader starts from here: what loading did isn't an edit.
    let _ = doc.marks_for(doc::Reader::Project);
    st.watch();
    st.update_sourcemap(&doc);
    Ok((doc, st))
}

/// Attaches a project to a document that is already open (File Sync,
/// src/file_sync): reads the project, starts watching its folder, and leaves
/// the document alone (the caller matches the tree to it and fills `map`).
pub fn attach(file: &Path, doc: &Document) -> Result<(ProjectState, Snap), String> {
    let file = std::fs::canonicalize(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let root = file.parent().unwrap_or(Path::new("/")).to_path_buf();
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let pj: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    let name = pj.get("name").and_then(|n| n.as_str()).unwrap_or("project").to_string();
    let ignore: Vec<glob::Pattern> = ["globIgnorePaths", "ignoreGlobs"]
        .iter()
        .filter_map(|k| pj.get(*k).and_then(|v| v.as_array()))
        .flatten()
        .filter_map(|g| g.as_str().and_then(|g| glob::Pattern::new(g).ok()))
        .collect();
    let (config, config_warnings) = crate::project_config::ProjectConfig::load(&file, &pj);
    let mut st = ProjectState {
        file: file.clone(),
        bound: project::bound(&root),
        root,
        name,
        place: None,
        ignore,
        mapped: Vec::new(),
        map: HashMap::new(),
        disk: HashMap::new(),
        doc_id: doc.id,
        watcher: None,
        events: None,
        pending: HashSet::new(),
        pending_structural: HashSet::new(),
        pending_since: None,
        place_dirty: false,
        reapply_after_play: false,
        warnings: config_warnings,
        config: std::sync::Arc::new(config),
        sourcemap_dirty: false,
        log: Vec::new(),
    };
    let tree = st.read_tree().ok_or_else(|| format!("{}: the project file has no tree", file.display()))?;
    st.watch();
    Ok((st, tree))
}

/// `<name>.rbxl(x)` beside the project file, else the only place file there.
fn find_place(root: &Path, name: &str) -> Option<PathBuf> {
    for ext in ["rbxl", "rbxlx"] {
        let p = root.join(format!("{name}.{ext}"));
        if p.is_file() {
            return Some(p);
        }
    }
    let places: Vec<PathBuf> = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension().is_some_and(|x| x == "rbxl" || x == "rbxlx")
        })
        .collect();
    (places.len() == 1).then(|| places[0].clone())
}

fn collect_mapped(s: &Snap, out: &mut Vec<PathBuf>) {
    match &s.origin {
        Some(Origin::Dir { dir, .. }) => {
            out.push(dir.clone());
            return;
        }
        Some(Origin::File { file, data, .. }) | Some(Origin::Model { file, data, .. }) => {
            out.push(file.clone());
            out.push(data.clone());
            return;
        }
        _ => {}
    }
    for c in &s.children {
        collect_mapped(c, out);
    }
}

impl ProjectState {
    /// Whether a path is inside the project's mapped paths (or is one of its
    /// project files): the only places rustudio writes.
    pub fn writable(&self, p: &Path) -> bool {
        self.bound.as_deref().is_none_or(|b| project::within(b, p)) && (p == self.file || self.mapped.iter().any(|m| p.starts_with(m)))
    }

    /// Puts a snapshot under `parent`, replacing a same-named child the place
    /// already has (files are the truth), and records where it came from.
    fn apply(&mut self, doc: &mut Document, parent: Ref, s: Snap) -> Ref {
        // Only a place-file instance can be taken over: one already loaded
        // from a file is a same-named sibling (Argon keeps those apart with
        // UUID-suffixed folders and originalName).
        let existing = doc.dom.get_by_ref(parent).and_then(|p| {
            p.children().iter().copied().find(|c| {
                !self.map.contains_key(c) && doc.dom.get_by_ref(*c).is_some_and(|i| i.name == s.name)
            })
        });
        // A project node without $path over an instance of the same class
        // (a service, or a folder the place has): kept, with its unknown
        // children when the node says so.
        let keep_existing = existing.filter(|e| {
            doc.dom.get_by_ref(*e).is_some_and(|i| i.class == s.class.as_str()) && s.dom.is_none()
        });
        let r = match keep_existing {
            Some(e) => {
                if let Some(i) = doc.dom.get_by_ref_mut(e) {
                    for (k, v) in &s.props {
                        i.properties.insert(ustr(k), v.clone());
                    }
                }
                if !s.keep_unknowns {
                    let kids: Vec<Ref> = doc.dom.get_by_ref(e).map(|i| i.children().to_vec()).unwrap_or_default();
                    for k in kids {
                        doc.dom.destroy(k);
                    }
                }
                e
            }
            None => {
                if let Some(e) = existing {
                    doc.dom.destroy(e);
                }
                // A new instance: built with its whole subtree.
                let r = self.build(doc, parent, &s);
                if let Some(o) = s.origin.clone() {
                    self.map.insert(r, o);
                }
                return r;
            }
        };
        if let Some(o) = s.origin.clone() {
            self.map.insert(r, o);
        }
        if s.dom.is_none() {
            for c in s.children {
                self.apply(doc, r, c);
            }
        }
        r
    }

    /// A new instance (and its subtree) for a snapshot.
    fn build(&mut self, doc: &mut Document, parent: Ref, s: &Snap) -> Ref {
        if let Some((dom, kids)) = &s.dom {
            // A model file: its instance (or a Folder of several), named after the file.
            let mut tmp = rbx_dom_weak::WeakDom::new(rbx_dom_weak::InstanceBuilder::new("Folder"));
            let copies = dom.clone_multiple_into_external(kids, &mut tmp);
            let (root, inner) = if copies.len() == 1 {
                (copies[0], Vec::new())
            } else {
                (tmp.root_ref(), copies)
            };
            let r = if inner.is_empty() {
                let c = dom_clone(&tmp, root, doc, parent);
                if let Some(i) = doc.dom.get_by_ref_mut(c) {
                    i.name = s.name.clone();
                }
                c
            } else {
                let f = doc.dom.insert(parent, rbx_dom_weak::InstanceBuilder::new("Folder").with_name(s.name.clone()));
                for k in inner {
                    dom_clone(&tmp, k, doc, f);
                }
                f
            };
            if let Some(i) = doc.dom.get_by_ref_mut(r) {
                for (k, v) in &s.props {
                    i.properties.insert(ustr(k), v.clone());
                }
            }
            let file = s.origin.as_ref().and_then(|o| o.key()).map(Path::to_path_buf);
            if let Some(file) = file {
                let inside: Vec<Ref> = doc.dom.descendants_of(r).map(|i| i.referent()).filter(|x| *x != r).collect();
                for d in inside {
                    self.map.insert(d, Origin::InModel { file: file.clone() });
                }
            }
            return r;
        }
        let r = doc.dom.insert(parent, project::builder(s));
        for c in &s.children {
            let cr = self.build(doc, r, c);
            if let Some(o) = c.origin.clone() {
                self.map.insert(cr, o);
            }
        }
        r
    }
}

/// Copies `r` (with its subtree) from `from` into the document under `parent`.
fn dom_clone(from: &rbx_dom_weak::WeakDom, r: Ref, doc: &mut Document, parent: Ref) -> Ref {
    let c = from.clone_into_external(r, &mut doc.dom);
    doc.dom.transfer_within(c, parent);
    c
}

impl ProjectState {
    /// Starts watching the project folder.
    fn watch(&mut self) {
        use notify::Watcher;
        let (tx, rx) = mpsc::channel();
        match notify::recommended_watcher(tx) {
            Ok(mut w) => {
                if let Err(e) = w.watch(&self.root, notify::RecursiveMode::Recursive) {
                    self.warnings.push(format!("can't watch {}: {e}", self.root.display()));
                    return;
                }
                self.watcher = Some(w);
                self.events = Some(rx);
            }
            Err(e) => self.warnings.push(format!("file watcher unavailable: {e}")),
        }
    }

    /// Paths changed on disk since the last call that are really different
    /// from what rustudio last read or wrote (its own writes come back as
    /// events and are dropped here).
    pub fn poll_disk(&mut self) -> Option<HashSet<PathBuf>> {
        if let Some(rx) = &self.events {
            while let Ok(ev) = rx.try_recv() {
                let Ok(ev) = ev else { continue };
                if matches!(ev.kind, notify::EventKind::Access(_)) {
                    continue;
                }
                let is_structural = matches!(
                    ev.kind,
                    notify::EventKind::Create(_)
                        | notify::EventKind::Remove(_)
                        | notify::EventKind::Modify(notify::event::ModifyKind::Name(_))
                );
                for p in ev.paths {
                    if p.components().any(|c| c.as_os_str() == ".git") {
                        continue;
                    }
                    if is_structural {
                        self.pending_structural.insert(p.clone());
                    }
                    self.pending.insert(p);
                    self.pending_since = Some(std::time::Instant::now());
                }
            }
        }
        let since = self.pending_since?;
        if since.elapsed().as_millis() < rustudio_core::mech::PROJECT_DEBOUNCE_MS as u128 {
            return None;
        }
        self.pending_since = None;
        let structural = std::mem::take(&mut self.pending_structural);
        let changed: HashSet<PathBuf> = std::mem::take(&mut self.pending)
            .into_iter()
            .filter(|p| {
                if structural.contains(p) {
                    return true;
                }
                let now = std::fs::read(p).ok();
                let known = self.disk.get(p);
                match (now, known) {
                    (Some(a), Some(b)) => a != *b,
                    (None, None) => p.is_dir() || !p.exists(),
                    _ => true,
                }
            })
            .collect();
        (!changed.is_empty()).then_some(changed)
    }
}

impl ProjectState {
    /// Reads the project's tree again (File Sync): what was read becomes what
    /// is known to be on disk, and the mapped paths follow the project file.
    /// The project's own settings are active while it reads.
    pub fn read_tree(&mut self) -> Option<Snap> {
        let before = crate::project_config::active();
        crate::project_config::set_active(Some(self.config.clone()));
        let ignore = self.ignore.clone();
        let root = self.root.clone();
        let mut reader = Reader::new(&root, &ignore);
        let tree = reader.project_file(&self.file);
        crate::project_config::set_active(before);
        self.warnings.extend(std::mem::take(&mut reader.warnings));
        let tree = tree?;
        self.disk = std::mem::take(&mut reader.read);
        if let Ok(b) = std::fs::read(&self.file) {
            self.disk.insert(self.file.clone(), b);
        }
        self.mapped.clear();
        collect_mapped(&tree, &mut self.mapped);
        Some(tree)
    }
}

// ------------------------------------------------------------ disk → place

impl ProjectState {
    /// Re-reads the project and brings the place in line with the files,
    /// keeping the instances that still match their file (so selection, open
    /// script tabs and references survive). Returns how many instances
    /// changed.
    pub fn reconcile(&mut self, doc: &mut Document) -> usize {
        let ignore = self.ignore.clone();
        let root = self.root.clone();
        let mut reader = Reader::new(&root, &ignore);
        let Some(tree) = reader.project_file(&self.file) else {
            return 0;
        };
        let old_disk = std::mem::take(&mut self.disk);
        self.disk = std::mem::take(&mut reader.read);
        if let Ok(b) = std::fs::read(&self.file) {
            self.disk.insert(self.file.clone(), b);
        }
        self.warnings.extend(reader.warnings);
        self.mapped.clear();
        collect_mapped(&tree, &mut self.mapped);
        let mut n = 0;
        let dm = doc.dom.root_ref();
        for c in tree.children {
            let existing = doc.dom.get_by_ref(dm).and_then(|p| {
                p.children()
                    .iter()
                    .copied()
                    .find(|x| doc.dom.get_by_ref(*x).is_some_and(|i| i.name == c.name))
            });
            match existing {
                Some(e) => n += self.reconcile_one(doc, e, c, &old_disk),
                None => {
                    let r = self.build(doc, dm, &c);
                    if let Some(o) = c.origin.clone() {
                        self.map.insert(r, o);
                    }
                    doc.mark_tree(r);
                    n += 1;
                }
            }
        }
        // What reconciling did isn't an edit to write back.
        let _ = doc.marks_for(doc::Reader::Project);
        n
    }

    fn reconcile_one(
        &mut self,
        doc: &mut Document,
        r: Ref,
        s: Snap,
        old_disk: &HashMap<PathBuf, Vec<u8>>,
    ) -> usize {
        let parent = doc.dom.get_by_ref(r).map(|i| i.parent()).unwrap_or_else(Ref::none);
        let class_same = doc.dom.get_by_ref(r).is_some_and(|i| i.class == s.class.as_str());
        // A model file that changed (or a class change): rebuilt whole.
        let is_model = matches!(s.origin, Some(Origin::Model { .. }));
        let model_changed = is_model
            && s.origin
                .as_ref()
                .and_then(|o| o.key())
                .is_some_and(|k| old_disk.get(k) != self.disk.get(k));
        if !class_same || model_changed {
            self.unmap_subtree(doc, r);
            doc.dom.destroy(r);
            doc.mark_tree(parent);
            let nr = self.build(doc, parent, &s);
            if let Some(o) = s.origin.clone() {
                self.map.insert(nr, o);
            }
            doc.mark_tree(nr);
            return 1;
        }
        let mut n = 0;
        if let Some(o) = s.origin.clone() {
            self.map.insert(r, o);
        }
        if doc.dom.get_by_ref(r).is_some_and(|i| i.name != s.name) {
            if let Some(i) = doc.dom.get_by_ref_mut(r) {
                i.name = s.name.clone();
            }
            doc.mark_prop(r, ustr("Name"));
            n += 1;
        }
        for (k, v) in &s.props {
            let same = doc.dom.get_by_ref(r).and_then(|i| i.properties.get(&ustr(k))) == Some(v);
            if !same {
                if let Some(i) = doc.dom.get_by_ref_mut(r) {
                    i.properties.insert(ustr(k), v.clone());
                }
                doc.mark_prop(r, ustr(k));
                n += 1;
            }
        }
        // A model file's insides are rebuilt only when the file changed.
        if is_model {
            return n;
        }
        // Children: synced ones matched by their file (or project node path).
        let kids: Vec<Ref> = doc.dom.get_by_ref(r).map(|i| i.children().to_vec()).unwrap_or_default();
        let mut used: HashSet<Ref> = HashSet::new();
        for c in s.children {
            let found = kids.iter().copied().find(|k| {
                !used.contains(k)
                    && match (self.map.get(k), &c.origin) {
                        (
                            Some(Origin::Node { json_path: a, .. }),
                            Some(Origin::Node { json_path: b, .. }),
                        ) => a == b,
                        (Some(o), Some(co)) => o.key().is_some() && o.key() == co.key(),
                        _ => false,
                    }
            });
            match found {
                Some(k) => {
                    used.insert(k);
                    n += self.reconcile_one(doc, k, c, old_disk);
                }
                None => {
                    let nr = self.build(doc, r, &c);
                    if let Some(o) = c.origin.clone() {
                        self.map.insert(nr, o);
                    }
                    used.insert(nr);
                    doc.mark_tree(nr);
                    n += 1;
                }
            }
        }
        // Synced children whose file is gone.
        for k in kids {
            let synced_file = self.map.get(&k).is_some_and(|o| o.key().is_some());
            if synced_file && !used.contains(&k) {
                self.unmap_subtree(doc, k);
                doc.dom.destroy(k);
                doc.mark_tree(r);
                n += 1;
            }
        }
        n
    }

    fn unmap_subtree(&mut self, doc: &Document, r: Ref) {
        for d in doc.dom.descendants_of(r) {
            self.map.remove(&d.referent());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::Variant;
    use rbx_dom_weak::InstanceBuilder;

    fn named(doc: &Document, parent: Ref, name: &str) -> Option<Ref> {
        doc.dom.get_by_ref(parent)?.children().iter().copied().find(|c| {
            doc.dom.get_by_ref(*c).is_some_and(|i| i.name == name)
        })
    }

    /// A project on disk with one script open in a tab that has the keyboard.
    /// Gives what a frame runs: the tab drawn with these events, then the tick.
    struct OpenTab {
        dir: PathBuf,
        ctx: egui::Context,
        app: Box<crate::app::RustudioApp>,
        script: Ref,
    }

    impl OpenTab {
        fn new(tag: &str, text: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("rustudio-test-tab-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(
                dir.join("default.project.json"),
                r#"{"name":"T","tree":{"$className":"DataModel","ReplicatedStorage":{"Src":{"$path":"src"}}}}"#,
            )
            .unwrap();
            std::fs::write(dir.join("src/Main.luau"), text).unwrap();
            let ctx = egui::Context::default();
            let mut harness = crate::app::Harness::test_empty();
            harness.no_plugins = true;
            harness.no_addons = true;
            let mut app = Box::new(crate::app::RustudioApp::new_in(&ctx, None, None, None, harness, false));
            app.ed.open_project(&dir.join("default.project.json"));
            let script = app.ed.game.doc.dom.descendants().find(|i| i.name == "Main").unwrap().referent();
            let mut tab = OpenTab { dir, ctx, app, script };
            tab.frame(vec![]);
            tab.caret(text.chars().count());
            tab.ctx.memory_mut(|m| m.request_focus(egui::Id::new(("script_text", script))));
            tab.frame(vec![]);
            tab
        }

        fn caret(&self, at: usize) {
            let id = egui::Id::new(("script_text", self.script));
            let mut st = egui::TextEdit::load_state(&self.ctx, id).unwrap_or_default();
            st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(at))));
            st.store(&self.ctx, id);
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0))),
                events,
                ..Default::default()
            };
            let (ed, script) = (&mut self.app.ed, self.script);
            let mut out = self.ctx.run_ui(raw, |ui| {
                ed.project_tick();
                egui::CentralPanel::default().show(ui, |ui| ed.script_tab_ui(ui, script));
            });
            out.textures_delta.clear();
        }

        fn typed(&mut self, text: &str) {
            self.frame(vec![egui::Event::Text(text.into())]);
        }

        fn place(&self) -> String {
            match self.app.ed.game.doc.prop(self.script, "Source") {
                Some(Variant::String(s)) => s,
                _ => String::new(),
            }
        }

        fn file(&self) -> String {
            std::fs::read_to_string(self.dir.join("src/Main.luau")).unwrap()
        }

        /// Frames until `done`, at most ten seconds.
        fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !done(self) {
                assert!(std::time::Instant::now() < end, "{what}: place {:?}, file {:?}", self.place(), self.file());
                std::thread::sleep(std::time::Duration::from_millis(20));
                self.frame(vec![]);
            }
        }
    }

    impl Drop for OpenTab {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// The file changes on disk (another editor, a git pull) while its tab has
    /// the keyboard: the next key adds to the new text, it doesn't write the
    /// old one over it.
    #[test]
    fn a_focused_script_tab_follows_its_file() {
        let mut tab = OpenTab::new("follow", "local a = 1\nlocal b = 2");
        tab.typed("0");
        tab.until("typing", |t| t.file() == "local a = 1\nlocal b = 20");
        std::fs::write(tab.dir.join("src/Main.luau"), "-- pulled\nlocal a = 1\nlocal b = 20").unwrap();
        tab.until("the change on disk", |t| t.place().starts_with("-- pulled"));
        tab.typed("5");
        tab.frame(vec![]);
        assert_eq!(tab.place(), "-- pulled\nlocal a = 1\nlocal b = 205", "the caret stays where it was in the text");
        assert_eq!(tab.file(), "-- pulled\nlocal a = 1\nlocal b = 205");
    }

    /// RUSTUDIO_PROJECTS=dir1:dir2…: each opened, re-read from disk and
    /// written back without edits — every file must stay byte-identical
    /// (run on /tmp copies of real projects).
    #[test]
    #[ignore]
    fn untouched_round_trip_real_projects() {
        let Ok(list) = std::env::var("RUSTUDIO_PROJECTS") else { return };
        fn hash_tree(d: &Path, out: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    hash_tree(&p, out);
                } else if let Ok(b) = std::fs::read(&p) {
                    out.insert(p, b);
                }
            }
        }
        for dir in list.split(':') {
            let dir = Path::new(dir);
            let mut before = Default::default();
            hash_tree(dir, &mut before);
            let file = crate::project::project_files(dir)[0].clone();
            let (mut doc, mut st) = open(&file).unwrap();
            st.write_back(&mut doc);
            let n = st.reconcile(&mut doc);
            st.write_back(&mut doc);
            let mut after = Default::default();
            hash_tree(dir, &mut after);
            let changed: Vec<_> = after.iter().filter(|(p, b)| before.get(*p) != Some(*b)).map(|(p, _)| p.clone()).collect();
            println!(
                "{}: {} files, {} synced instances, reconcile changed {n}, files changed {}, log {:?}",
                dir.display(),
                before.len(),
                st.map.len(),
                changed.len(),
                st.log
            );
            assert!(changed.is_empty() && after.len() == before.len() && n == 0, "{changed:?}");
        }
    }

    /// Creating, renaming, editing a property of, moving and removing synced
    /// instances each change exactly the right files.
    #[test]
    fn write_back_structure() {
        let dir = std::env::temp_dir().join(format!("rustudio-test-proj-{}", std::process::id()));
        let _ = std::fs::create_dir_all(dir.join("src/Server/Sub"));
        std::fs::write(
            dir.join("default.project.json"),
            r#"{"name":"T","tree":{"$className":"DataModel","ServerScriptService":{"Server":{"$path":"src/Server"}}}}"#,
        )
        .unwrap();
        std::fs::write(dir.join("src/Server/A.server.luau"), "print(1)\n").unwrap();
        std::fs::write(dir.join("src/Server/Sub/B.luau"), "return 1\n").unwrap();
        // The trash for this test stays in /tmp.
        std::env::set_var("RUSTUDIO_TRASH_DIR", dir.join("xdg/Trash"));
        let (mut doc, mut st) = open(&dir.join("default.project.json")).unwrap();
        let root = doc.dom.root_ref();
        let server = named(&doc, named(&doc, root, "ServerScriptService").unwrap(), "Server").unwrap();
        let a = named(&doc, server, "A").unwrap();
        let sub = named(&doc, server, "Sub").unwrap();

        // New script → new file.
        let c = doc.insert(server, InstanceBuilder::new("LocalScript").with_name("C").with_property("Source", "-- c\n".to_string()));
        st.write_back(&mut doc);
        assert_eq!(std::fs::read_to_string(dir.join("src/Server/C.client.luau")).unwrap(), "-- c\n");
        // Rename → the file follows.
        doc.rename(a, "A2");
        st.write_back(&mut doc);
        assert!(dir.join("src/Server/A2.server.luau").is_file() && !dir.join("src/Server/A.server.luau").exists());
        // A rename that only changes case → the file follows too, also on a
        // case-insensitive disk (macOS, Windows), where the new name already
        // "exists" because it is the old file.
        let listed = |d: &str| -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(dir.join(d))
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        };
        doc.rename(a, "a2");
        st.write_back(&mut doc);
        let names = listed("src/Server");
        assert!(names.contains(&"a2.server.luau".to_string()) && !names.contains(&"A2.server.luau".to_string()), "{names:?}");
        doc.rename(a, "A2");
        st.write_back(&mut doc);
        // A new script whose file name is taken (a same-named sibling) gets
        // C_2.client.luau, and keeps its own name on re-opening.
        let c2 = doc.insert(server, InstanceBuilder::new("LocalScript").with_name("C").with_property("Source", "-- c2\n".to_string()));
        st.write_back(&mut doc);
        assert_eq!(std::fs::read_to_string(dir.join("src/Server/C_2.client.luau")).unwrap(), "-- c2\n");
        {
            let (doc2, _) = open(&dir.join("default.project.json")).unwrap();
            let server2 = named(&doc2, named(&doc2, doc2.dom.root_ref(), "ServerScriptService").unwrap(), "Server").unwrap();
            let names: Vec<String> = doc2.dom.get_by_ref(server2).unwrap().children().iter().map(|c| doc2.dom.get_by_ref(*c).unwrap().name.clone()).collect();
            assert!(!names.iter().any(|n| n == "C_2"), "{names:?}");
        }
        doc.remove(&[c2]);
        st.write_back(&mut doc);
        // A property → its .meta.json.
        doc.set_props("t", vec![(a, ustr("Disabled"), Variant::Bool(true))], None);
        st.write_back(&mut doc);
        let meta = std::fs::read_to_string(dir.join("src/Server/A2.meta.json")).unwrap();
        assert!(meta.contains("\"Disabled\": true"), "{meta}");
        // Reparent into Sub → moved.
        doc.reparent(&[c], sub);
        st.write_back(&mut doc);
        assert!(dir.join("src/Server/Sub/C.client.luau").is_file() && !dir.join("src/Server/C.client.luau").exists());
        // Remove → to the trash, not gone.
        doc.remove(&[c]);
        st.write_back(&mut doc);
        assert!(!dir.join("src/Server/Sub/C.client.luau").exists());
        assert!(dir.join("xdg/Trash/files/C.client.luau").is_file());
        // A new Part → a .model.json.
        let _p = doc.insert(sub, InstanceBuilder::new("Part").with_name("Box").with_property("Anchored", true));
        st.write_back(&mut doc);
        let m = std::fs::read_to_string(dir.join("src/Server/Sub/Box.model.json")).unwrap();
        assert!(m.contains("\"ClassName\": \"Part\"") && m.contains("\"Anchored\": true"), "{m}");
        // Nothing ever written outside the mapped paths.
        assert!(st.log.iter().all(|l| !l.contains("outside")), "{:?}", st.log);
        // Re-opening reads it all back.
        let (doc2, _) = open(&dir.join("default.project.json")).unwrap();
        let server2 = named(&doc2, named(&doc2, doc2.dom.root_ref(), "ServerScriptService").unwrap(), "Server").unwrap();
        let a2 = named(&doc2, server2, "A2").unwrap();
        assert_eq!(doc2.prop(a2, "Disabled"), Some(Variant::Bool(true)));
        assert!(named(&doc2, named(&doc2, server2, "Sub").unwrap(), "Box").is_some());
    }

    /// A `$path` that leaves the project folder (`..`, an absolute path, or a
    /// symlink) is neither read nor writable.
    #[test]
    fn path_outside_project_is_refused() {
        let base = std::env::temp_dir().join(format!("rustudio-test-escape-{}", std::process::id()));
        let dir = base.join("proj");
        let _ = std::fs::create_dir_all(dir.join("src"));
        let secret = base.join("outside.txt");
        std::fs::write(&secret, "secret").unwrap();
        let abs = secret.to_string_lossy().replace('\\', "/");
        #[cfg(unix)]
        {
            let _ = std::os::unix::fs::symlink(&secret, dir.join("link.txt"));
            let _ = std::os::unix::fs::symlink(&secret, dir.join("src/inner.txt"));
            let _ = std::os::unix::fs::symlink(&base, dir.join("up"));
        }
        std::fs::write(
            dir.join("default.project.json"),
            format!(
                r#"{{"name":"T","tree":{{"$className":"DataModel","ReplicatedStorage":{{
                    "Dots":{{"$path":"../outside.txt"}},
                    "Abs":{{"$path":"{abs}"}},
                    "Link":{{"$path":"link.txt"}},
                    "UpDir":{{"$path":"up"}},
                    "Src":{{"$path":"src"}}}}}}}}"#
            ),
        )
        .unwrap();
        let (doc, st) = open(&dir.join("default.project.json")).unwrap();
        let rs = named(&doc, doc.dom.root_ref(), "ReplicatedStorage").unwrap();
        for n in ["Dots", "Abs", "Link", "UpDir"] {
            let r = named(&doc, rs, n).unwrap();
            assert_eq!(doc.dom.get_by_ref(r).unwrap().class.as_str(), "Folder", "{n}");
            assert!(doc.dom.get_by_ref(r).unwrap().children().is_empty(), "{n}");
        }
        let src = named(&doc, rs, "Src").unwrap();
        assert!(named(&doc, src, "inner").is_none());
        assert!(!doc.dom.descendants().any(|i| i.properties.values().any(|v| matches!(v, Variant::String(s) if s == "secret"))));
        assert!(st.mapped.iter().all(|m| project::within(&st.root, m)), "{:?}", st.mapped);
        assert!(!st.writable(&secret) && !st.writable(&base.join("new.txt")));
        assert!(!st.writable(&dir.join("src/inner.txt")) && !st.writable(&dir.join("up/outside.txt")));
        assert!(st.writable(&st.root.join("src/New.luau")));
        assert!(!project::within(&dir, &dir.join("src/../../outside.txt")));
        #[cfg(unix)]
        {
            let _ = std::os::unix::fs::symlink(base.join("gone.txt"), dir.join("src/Dangling.luau"));
            assert!(!st.writable(&st.root.join("src/Dangling.luau")));
            // The filesystem follows deep/ before `..`: base/outside.txt.
            let _ = std::fs::create_dir_all(base.join("deep"));
            let _ = std::os::unix::fs::symlink(base.join("deep"), dir.join("deep"));
            assert!(!project::within(&dir, &dir.join("deep/../outside.txt")));
            assert!(!project::within(&dir, &dir.join("link.txt/../x")));
            std::fs::remove_file(&st.file).unwrap();
            std::os::unix::fs::symlink(&secret, &st.file).unwrap();
            assert!(!st.writable(&st.file));
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Inside a git repository the bound is the repository: a test project
    /// in `tests/ui/x/` maps `../../../src`, while a
    /// path out of the repository is still refused.
    #[test]
    fn path_inside_the_repository_is_allowed() {
        let base = std::env::temp_dir().join(format!("rustudio-test-repo-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        // ProjectState stores paths relative to the canonical project file.
        let base = std::fs::canonicalize(base).unwrap();
        let repo = base.join("game");
        let proj = repo.join("tests/ui/hud");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir_all(repo.join("src/Shared")).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(repo.join("src/Shared/Util.luau"), "return 1").unwrap();
        std::fs::write(base.join("outside.txt"), "secret").unwrap();
        std::fs::write(
            proj.join("test.project.json"),
            r#"{"name":"T","tree":{"$className":"DataModel","ReplicatedStorage":{
                "Shared":{"$path":"../../../src/Shared"},
                "Out":{"$path":"../../../../outside.txt"}}}}"#,
        )
        .unwrap();
        let (doc, st) = open(&proj.join("test.project.json")).unwrap();
        let rs = named(&doc, doc.dom.root_ref(), "ReplicatedStorage").unwrap();
        let shared = named(&doc, rs, "Shared").unwrap();
        assert!(named(&doc, shared, "Util").is_some());
        let out = named(&doc, rs, "Out").unwrap();
        assert!(doc.dom.get_by_ref(out).unwrap().children().is_empty());
        assert!(!doc.dom.descendants().any(|i| i.properties.values().any(|v| matches!(v, Variant::String(s) if s == "secret"))));
        assert!(st.writable(&repo.join("src/Shared/Util.luau")));
        assert!(!st.writable(&base.join("outside.txt")));
        // A repository at or above home doesn't widen the bound.
        let canon_repo = std::fs::canonicalize(&repo).unwrap();
        assert_eq!(project::repo_root_below_for_test(&proj, Some(&canon_repo)), std::fs::canonicalize(&proj).unwrap());
        // A stray `.git` folder without HEAD (no repository) doesn't count.
        std::fs::remove_file(repo.join(".git/HEAD")).unwrap();
        assert_eq!(project::repo_root_below_for_test(&proj, None), std::fs::canonicalize(&proj).unwrap());
        let _ = std::fs::remove_dir_all(&base);
    }
}
