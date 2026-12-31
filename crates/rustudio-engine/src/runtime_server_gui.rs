//! A play server's GUI layout, on demand.
//!
//! A server has no screen and draws no GUI: it lays a tree out when a script
//! reads one of its boxes (AbsoluteSize, AbsolutePosition, TextBounds and the
//! like; `ext::abs_now` works the read out), and from that read on lays the
//! tree out at each frame, firing Changed for the boxes that moved since the
//! last frame's layout. Studio 0.747, REE server gui_server:
//! - "signals three frames, no read 0 0 0": nothing laid out before a read;
//! - "just after the read 0 0 0", "a frame after the read 1 1 1": the read
//!   itself fires nothing, the next frame's layout does (from the zero box);
//! - "two frames after a resize, no read 2 2 1": a tree once read keeps being
//!   laid out; "read at once 140 70 ... a frame after 3 2 1": a read doesn't
//!   stand in for the frame's layout;
//! - "added to a gui read once through a frame signals 1": a read anywhere in
//!   a LayerCollector's tree lays that tree out; "a gui read once, then moved
//!   1": wherever it moves in the DataModel; "a gui read once, out and back
//!   0": not once it left the DataModel; "a frame read once in a folder 0":
//!   no LayerCollector, nothing laid out.
//! StyleQueries on a server see the sizes these frames laid out (REE server
//! style_queries: 0, 0 for a GUI never read).
//!
//! Nothing runs at a frame while no tree was read, nor while the place is
//! unchanged since the last layout.

use super::ext::{abs_now, layout_props, AbsBox};
use super::{world, RunMode, Side, World};
use mlua::{Lua, Value};
use rbx_dom_weak::types::Ref;
use rustudio_core::doc;

#[derive(Default)]
pub struct ServerGui {
    /// The LayerCollectors a script read a box in or under.
    roots: rustc_hash::FxHashSet<Ref>,
    /// Roots newly added or directly invalidated since the last step.
    dirty_roots: rustc_hash::FxHashSet<Ref>,
    /// The boxes the last frame's layout gave (their Changed fired).
    laid: rustc_hash::FxHashMap<Ref, AbsBox>,
    /// Which root in `roots` each `laid` entry belongs to, for O(1) dirty lookup and pruning.
    laid_root: rustc_hash::FxHashMap<Ref, Ref>,
    /// Last seen drawn box size for each root (catches DockWidgetPluginGui updates).
    root_drawn: rustc_hash::FxHashMap<Ref, Option<[f32; 2]>>,
    /// Document journal cursor at the last `step` scan.
    journal_pos: u64,
    /// True once `step` has initialized `journal_pos`.
    initialized: bool,
    /// Number of layout passes executed (test diagnostic).
    #[cfg(test)]
    layout_passes: u64,
}

/// Whether `w` lays its GUI out on demand: a play server (Studio's edit
/// DataModel lays out on its view).
pub(crate) fn on_demand(w: &World) -> bool {
    w.side == Side::Server && w.mode != RunMode::Edit
}

fn enclosing_layer_collector(d: &doc::Document, mut cur: Ref) -> Option<Ref> {
    for _ in 0..64 {
        let Some(i) = d.dom.get_by_ref(cur) else { break };
        if doc::is_a(&i.class, "LayerCollector") {
            return Some(cur);
        }
        cur = i.parent();
    }
    None
}

/// A script read a layout property of `r`: its LayerCollector's tree is laid
/// out from the next frame on.
pub(crate) fn note_read(w: &mut World, r: Ref) {
    if !on_demand(w) {
        return;
    }
    if let Some(root) = enclosing_layer_collector(w.d(), r) {
        if w.server_gui.roots.insert(root) {
            w.server_gui.dirty_roots.insert(root);
        }
    }
}

/// Marks the tracked LayerCollector containing `r` (if any) dirty after a child
/// was removed or destroyed under `r` (including `UIComponent`s like `UIScale`).
pub(crate) fn note_layout_change(w: &mut World, r: Ref) {
    if w.server_gui.roots.is_empty() || !on_demand(w) {
        return;
    }
    if let Some(&root) = w.server_gui.laid_root.get(&r) {
        if w.server_gui.roots.contains(&root) {
            w.server_gui.dirty_roots.insert(root);
        }
    }
    if let Some(root) = enclosing_layer_collector(w.d(), r) {
        if w.server_gui.roots.contains(&root) {
            w.server_gui.dirty_roots.insert(root);
        }
    }
}

/// The size the last frame's layout gave `r` (0, 0 when none did).
pub(crate) fn laid_size(w: &World, r: Ref) -> [f32; 2] {
    w.server_gui.laid.get(&r).map_or([0.0; 2], |b| b.size)
}

fn in_data_model(d: &doc::Document, r: Ref) -> bool {
    let top = d.dom.root_ref();
    let mut cur = r;
    for _ in 0..256 {
        if cur == top {
            return true;
        }
        match d.dom.get_by_ref(cur) {
            Some(i) => cur = i.parent(),
            None => return false,
        }
    }
    false
}

fn mark_owning_tracked_roots(
    d: &doc::Document,
    roots: &rustc_hash::FxHashSet<Ref>,
    laid_root: &rustc_hash::FxHashMap<Ref, Ref>,
    dirty_roots: &mut rustc_hash::FxHashSet<Ref>,
    r: Ref,
) {
    if roots.contains(&r) {
        dirty_roots.insert(r);
    }
    if let Some(&old_root) = laid_root.get(&r) {
        if roots.contains(&old_root) {
            dirty_roots.insert(old_root);
        }
    }
    if let Some(cur_root) = enclosing_layer_collector(d, r) {
        if roots.contains(&cur_root) {
            dirty_roots.insert(cur_root);
        }
    }
}

/// The frame's layout of the trees scripts read: fires Changed for every
/// box that moved since the last one.
pub fn step(lua: &Lua) -> mlua::Result<()> {
    let _scope = rustudio_core::bench::scope("server_gui");
    let fires = {
        let mut w = world(lua)?;
        if w.server_gui.roots.is_empty() || !on_demand(&w) {
            return Ok(());
        }
        let end = w.d().journal_end();
        let styled_marks = std::mem::take(&mut w.styled_layout_marks);

        // Drop roots that left the DataModel and prune their laid entries.
        let mut removed_roots = Vec::new();
        {
            let d = w.d();
            for &root in &w.server_gui.roots {
                if !in_data_model(d, root) {
                    removed_roots.push(root);
                }
            }
        }
        for root in removed_roots {
            w.server_gui.roots.remove(&root);
            w.server_gui.dirty_roots.remove(&root);
            w.server_gui.root_drawn.remove(&root);
            let sg = &mut w.server_gui;
            sg.laid_root.retain(|r, owning| {
                if *owning == root {
                    sg.laid.remove(r);
                    false
                } else {
                    true
                }
            });
        }
        if w.server_gui.roots.is_empty() {
            w.server_gui.journal_pos = end;
            w.server_gui.initialized = true;
            return Ok(());
        }

        // Collect only tracked roots touched by layout-relevant journal/style marks
        // or drawn-box changes, avoiding O(N) layout work on physics-only server steps.
        let mut dirty_roots = std::mem::take(&mut w.server_gui.dirty_roots);
        let props = layout_props();
        // `abs_all` starts true and is otherwise only cleared by `fire_layout_changes`
        // (client/edit), so consume it here on the play server.
        let was_abs_all = std::mem::replace(&mut w.abs_all, false);
        let all_dirty = if !w.server_gui.initialized || was_abs_all {
            true
        } else if end != w.server_gui.journal_pos {
            let World { doc, server_gui, .. } = &mut *w;
            let d = doc.as_ref().expect("checked by World::d");
            if let Some(marks) = d.marks_since(server_gui.journal_pos) {
                for mark in marks {
                    match *mark {
                        doc::Mark::Prop(r, name) => {
                            if name.as_str() != "Name" && !props.contains(&name) {
                                continue;
                            }
                            mark_owning_tracked_roots(d, &server_gui.roots, &server_gui.laid_root, &mut dirty_roots, r);
                        }
                        doc::Mark::Tree(r) => {
                            mark_owning_tracked_roots(d, &server_gui.roots, &server_gui.laid_root, &mut dirty_roots, r);
                        }
                    }
                }
                false
            } else {
                true
            }
        } else {
            false
        };
        if !all_dirty && !styled_marks.is_empty() {
            let World { doc, server_gui, .. } = &mut *w;
            let d = doc.as_ref().expect("checked by World::d");
            for mark in &styled_marks {
                let r = match *mark {
                    doc::Mark::Prop(r, _) | doc::Mark::Tree(r) => r,
                };
                mark_owning_tracked_roots(d, &server_gui.roots, &server_gui.laid_root, &mut dirty_roots, r);
            }
        }
        if all_dirty {
            dirty_roots.extend(w.server_gui.roots.iter().copied());
        } else {
            let World { input, server_gui, .. } = &mut *w;
            for &root in &server_gui.roots {
                let drawn = input.gui_layout.get(&root).map(|b| b.size);
                if server_gui.root_drawn.get(&root).copied() != Some(drawn) {
                    dirty_roots.insert(root);
                }
            }
        }
        w.server_gui.journal_pos = end;
        w.server_gui.initialized = true;
        dirty_roots.retain(|r| w.server_gui.roots.contains(r));
        if dirty_roots.is_empty() {
            return Ok(());
        }

        #[cfg(test)]
        {
            w.server_gui.layout_passes += 1;
        }
        let mut fires: Vec<(Ref, &'static str)> = Vec::new();
        let mut seen_all: rustc_hash::FxHashSet<Ref> = Default::default();
        for &root in &dirty_roots {
            let drawn = w.input.gui_layout.get(&root).map(|b| b.size);
            w.server_gui.root_drawn.insert(root, drawn);
            let mut guis = Vec::new();
            {
                let d = w.d();
                let mut stack = vec![root];
                while let Some(r) = stack.pop() {
                    let Some(i) = d.dom.get_by_ref(r) else { continue };
                    if doc::is_a(&i.class, "GuiBase2d") {
                        guis.push(r);
                    }
                    stack.extend(i.children().iter().rev().copied());
                }
            }
            for r in guis {
                seen_all.insert(r);
                let now = abs_now(&mut w, r);
                let was = w.server_gui.laid.get(&r).copied().unwrap_or(AbsBox { pos: [0.0; 2], size: [0.0; 2], rot: 0.0 });
                if was.pos != now.pos {
                    fires.push((r, "AbsolutePosition"));
                }
                if was.size != now.size {
                    fires.push((r, "AbsoluteSize"));
                }
                if was.rot != now.rot {
                    fires.push((r, "AbsoluteRotation"));
                }
                w.server_gui.laid.insert(r, now);
                w.server_gui.laid_root.insert(r, root);
            }
        }
        // Prune descendants removed from dirty roots after all dirty roots have been
        // updated, so cross-collector reparents update `laid_root` deterministically
        // without order-dependent clobbering.
        let sg = &mut w.server_gui;
        sg.laid_root.retain(|r, owning| {
            if dirty_roots.contains(owning) && !seen_all.contains(r) {
                sg.laid.remove(r);
                false
            } else {
                true
            }
        });
        fires
    };
    if fires.is_empty() {
        return Ok(());
    }
    let mut w = world(lua)?;
    for (r, name) in fires {
        let pname = Value::String(lua.create_string(name)?);
        w.fire(r, "Changed", vec![pname]);
        w.fire(r, &format!("Changed:{name}"), vec![]);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::runtime::{RunMode, Runtime, Side, World};
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_core::doc::Document;

    #[test]
    fn server_gui_skips_workspace_only_ticks_and_updates_on_gui_changes() {
        let rt = Runtime::new().unwrap();
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let ws = doc.find_child(root, "Workspace").unwrap();
        let part = doc.dom.insert(ws, InstanceBuilder::new("Part").with_name("MovingPart"));
        let sg = doc.dom.insert(root, InstanceBuilder::new("ScreenGui").with_name("ServerUi"));
        let frame = doc.dom.insert(sg, InstanceBuilder::new("Frame").with_name("Box"));
        let _ = (part, frame);
        let mut w = World::new(doc, RunMode::Play);
        w.side = Side::Server;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.lua
            .load(
                r#"
                local sg = game:FindFirstChild("ServerUi")
                local f = sg:FindFirstChild("Box")
                f.Size = UDim2.fromOffset(120, 60)
                _G.size_fires = 0
                f:GetPropertyChangedSignal("AbsoluteSize"):Connect(function()
                    _G.size_fires += 1
                end)
                -- Reading AbsoluteSize enables on-demand server layout for ServerUi.
                _G.read0 = f.AbsoluteSize
                "#,
            )
            .exec()
            .unwrap();

        // First step lays out ServerUi and fires AbsoluteSize Changed once.
        rt.step_tasks(1.0 / 60.0);
        rt.dispatch();
        let (fires1, passes1) = (
            rt.lua.globals().get::<i64>("size_fires").unwrap(),
            rt.world_mut().unwrap().server_gui.layout_passes,
        );
        assert_eq!(fires1, 1);
        assert_eq!(passes1, 1);

        // Unrelated Workspace part mutations (CFrame / Position / Velocity)
        // must NOT trigger another server_gui layout pass.
        for i in 0..10 {
            rt.lua
                .load(format!(
                    "workspace.MovingPart.CFrame = CFrame.new({}, 5, 0)",
                    i as f64
                ))
                .exec()
                .unwrap();
            rt.step_tasks(1.0 / 60.0);
            rt.dispatch();
        }
        assert_eq!(
            rt.world_mut().unwrap().server_gui.layout_passes,
            1,
            "Workspace-only ticks must not re-layout ServerGui"
        );

        // A GUI size change inside ServerUi must trigger layout and fire Changed.
        rt.lua
            .load("game.ServerUi.Box.Size = UDim2.fromOffset(240, 90)")
            .exec()
            .unwrap();
        rt.step_tasks(1.0 / 60.0);
        rt.dispatch();
        assert_eq!(rt.lua.globals().get::<i64>("size_fires").unwrap(), 2);
        assert_eq!(rt.world_mut().unwrap().server_gui.layout_passes, 2);

        // Removing a UIScale child from Box must also invalidate and update layout.
        rt.lua
            .load(
                r#"
                local s = Instance.new("UIScale")
                s.Scale = 2
                s.Parent = game.ServerUi.Box
                _G.scale = s
                "#,
            )
            .exec()
            .unwrap();
        rt.step_tasks(1.0 / 60.0);
        rt.dispatch();
        assert_eq!(rt.lua.globals().get::<i64>("size_fires").unwrap(), 3);
        rt.lua.load("_G.scale:Destroy()").exec().unwrap();
        rt.step_tasks(1.0 / 60.0);
        rt.dispatch();
        assert_eq!(rt.lua.globals().get::<i64>("size_fires").unwrap(), 4);
    }

    #[test]
    fn server_gui_cross_collector_reparent_updates_both_roots() {
        let rt = Runtime::new().unwrap();
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let sg1 = doc.dom.insert(root, InstanceBuilder::new("ScreenGui").with_name("Sg1"));
        let sg2 = doc.dom.insert(root, InstanceBuilder::new("ScreenGui").with_name("Sg2"));
        let scale2 = doc.dom.insert(sg2, InstanceBuilder::new("UIScale").with_name("Scale2"));
        let frame = doc.dom.insert(sg1, InstanceBuilder::new("Frame").with_name("Mover"));
        let _ = (scale2, frame);
        let mut w = World::new(doc, RunMode::Play);
        w.side = Side::Server;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.lua
            .load(
                r#"
                game.Sg2.Scale2.Scale = 2
                local f = game.Sg1.Mover
                f.Size = UDim2.fromOffset(100, 50)
                _G.size_fires = 0
                f:GetPropertyChangedSignal("AbsoluteSize"):Connect(function()
                    _G.size_fires += 1
                end)
                -- Track both ScreenGuis.
                local _ = game.Sg1.AbsoluteSize
                local _ = game.Sg2.AbsoluteSize
                "#,
            )
            .exec()
            .unwrap();
        rt.step_tasks(1.0 / 60.0);
        rt.dispatch();
        assert_eq!(rt.lua.globals().get::<i64>("size_fires").unwrap(), 1);
        assert_eq!(
            rt.world_mut().unwrap().server_gui.laid.get(&frame).map(|b| b.size),
            Some([100.0, 50.0])
        );

        // Reparent Mover from Sg1 (scale 1) into Sg2 (scale 2): Sg2 MUST be marked dirty
        // even though Mover's stale `laid_root` still pointed to Sg1!
        rt.lua.load("game.Sg1.Mover.Parent = game.Sg2").exec().unwrap();
        rt.step_tasks(1.0 / 60.0);
        rt.dispatch();
        assert_eq!(
            rt.world_mut().unwrap().server_gui.laid.get(&frame).map(|b| b.size),
            Some([200.0, 100.0]),
            "reparented frame must re-layout under new ScreenGui"
        );
        assert_eq!(
            rt.world_mut().unwrap().server_gui.laid_root.get(&frame).copied(),
            Some(sg2)
        );
        assert_eq!(rt.lua.globals().get::<i64>("size_fires").unwrap(), 2);
    }
}
