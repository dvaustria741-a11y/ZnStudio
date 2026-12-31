//! Studio's editing tools during Play.
//!
//! Play starts with no tool selected, so the mouse is the game's; Stop brings
//! back the tool Edit had. A tool picked meanwhile works on the DataModel of
//! the view it is used in: the Server's in the main viewport, a client's in
//! that Client window. Each Client window has its own drag, hover and box, and
//! its document its own selection, so nothing of one DataModel is ever drawn
//! or edited through another's.

use egui::PointerButton;
use rbx_dom_weak::types::Ref;
use rustudio_core::doc::Document;

use crate::app::{Editor, SelectionInfo, Tool};
use crate::game_view::ClientView;

/// The editing tools as Play found them.
pub(crate) struct EditTools {
    tool: Tool,
    lock_return_tool: Option<Tool>,
    lock_return_dragger: Option<&'static str>,
    terrain: Option<crate::terrain_editor::Tool>,
    /// The tool plugins were last told is selected (GetSelectedRibbonTool).
    reported: Option<Tool>,
}

/// A DataModel as the ribbon, the menus and the shortcuts act on it.
pub(crate) struct ActView<'a> {
    pub(crate) doc: &'a Document,
    scene: &'a rustudio_render::scene::Scene,
    info: Option<&'a std::cell::RefCell<SelectionInfo>>,
    /// It is a Client window's.
    pub(crate) client: bool,
    /// Explorer shows it too.
    in_explorer: bool,
}

impl ActView<'_> {
    fn with_info<R>(&self, f: impl FnOnce(&mut SelectionInfo) -> R) -> R {
        let fresh = Default::default();
        let mut info = SelectionInfo::current(self.info.unwrap_or(&fresh), self.doc, self.scene);
        f(&mut info)
    }

    /// The selected parts.
    pub(crate) fn parts(&self) -> std::rc::Rc<Vec<Ref>> {
        self.with_info(|info| info.parts())
    }

    pub(crate) fn parts_all(&self, prop: &'static str) -> bool {
        self.with_info(|info| info.all(self.doc, prop))
    }

    /// Whether action `a` can be done here. Files and imports are read and
    /// written in the background, into the main document; server scripts never
    /// run on a client; its camera is the game's.
    pub(crate) fn supports(&self, a: &str) -> bool {
        match a {
            "import_model" | "import_3d" | "character" | "script" | "focus" => !self.client,
            "rename" => self.in_explorer,
            a => !(self.client && a.starts_with("character:")),
        }
    }
}

/// Actions on what is selected (or into it), for `run_action` and `ui_action`:
/// they work on the DataModel in front. The others are the editor's own.
pub(crate) fn acts_on_selection(a: &str) -> bool {
    matches!(
        a,
        "undo"
            | "redo"
            | "cut"
            | "copy"
            | "paste"
            | "paste_into"
            | "paste_original"
            | "paste_into_original"
            | "duplicate"
            | "delete"
            | "rename"
            | "group"
            | "group_folder"
            | "ungroup"
            | "union"
            | "intersect"
            | "negate"
            | "separate"
            | "lock"
            | "anchor"
            | "unlock_all"
            | "select_all"
            | "rotate_selection"
            | "tilt_selection"
            | "focus"
            | "insert_object"
            | "part"
            | "gui"
            | "script"
            | "attachment"
            | "weld"
    ) || ["part_", "class:", "constraint:"].iter().any(|p| a.starts_with(p))
}

/// What the tools keep for one view: the main viewport's is in the Editor's
/// own fields, a Client window's is swapped in while that window is worked on.
#[derive(Default)]
pub(crate) struct ToolView {
    hover: Option<Ref>,
    hover_pick: crate::viewport::HoverPick,
    hover_outline_refs: (Option<(Ref, u64, u64)>, Vec<Ref>),
    drag: Option<crate::viewport::GizmoDrag>,
    pinch_scale: Option<crate::viewport::PinchScaleDrag>,
    part_drag: Option<crate::part_drag::PartDrag>,
    marquee: Option<egui::Pos2>,
    marquee_base: Vec<Ref>,
    marquee_centres: crate::viewport::MarqueeCentres,
    adorn_picks: Vec<crate::viewport::AdornPick>,
    gizmo_points: Vec<(crate::viewport::Handle, egui::Pos2)>,
    outline_cache: std::cell::RefCell<crate::viewport::OutlineCache>,
    selection_info: std::cell::RefCell<SelectionInfo>,
    last_selection: Vec<Ref>,
}

impl ToolView {
    fn swap(&mut self, ed: &mut Editor) {
        use std::mem::swap;
        swap(&mut self.hover, &mut ed.hover);
        swap(&mut self.hover_pick, &mut ed.hover_pick);
        swap(&mut self.hover_outline_refs, &mut ed.hover_outline_refs);
        swap(&mut self.drag, &mut ed.drag);
        swap(&mut self.pinch_scale, &mut ed.pinch_scale);
        swap(&mut self.part_drag, &mut ed.part_drag);
        swap(&mut self.marquee, &mut ed.marquee);
        swap(&mut self.marquee_base, &mut ed.marquee_base);
        swap(&mut self.marquee_centres, &mut ed.marquee_centres);
        swap(&mut self.adorn_picks, &mut ed.adorn_picks);
        swap(&mut self.gizmo_points, &mut ed.gizmo_points);
        swap(&mut self.outline_cache, &mut ed.outline_cache);
        swap(&mut self.selection_info, &mut ed.selection_info);
        swap(&mut self.last_selection, &mut ed.last_selection);
    }

    pub(crate) fn dragging(&self) -> bool {
        self.drag.is_some() || self.part_drag.is_some() || self.marquee.is_some()
    }
}

impl Editor {
    /// Puts the tools away for a playtest that is about to start (a drag that
    /// runs ends in the edit document).
    pub(crate) fn suspend_edit_tools(&mut self) {
        if self.edit_tools.is_none() {
            self.release_tools(self.game.viewport_rect, None);
            self.edit_tools = Some(EditTools {
                tool: self.tool,
                lock_return_tool: self.lock_return_tool,
                lock_return_dragger: self.lock_return_dragger,
                terrain: self.terrain_ed.tool,
                reported: None,
            });
        }
        self.terrain_ed.clear_active_tool();
        self.part_comments.cursor_mode = false;
        self.props.ref_pick = None;
        self.set_idle_tools(Tool::None);
    }

    /// No gesture runs in any view, and `tool` is selected.
    fn set_idle_tools(&mut self, tool: Tool) {
        self.tool = tool;
        self.lock_return_tool = None;
        self.lock_return_dragger = None;
        self.drag = None;
        self.pinch_scale = None;
        self.part_drag = None;
        self.marquee = None;
        self.hover = None;
        self.client_tools.clear();
    }

    /// Follows the playtest's state, whichever way it started or ended, and
    /// tells the game whether a tool has the left button. Once a frame before
    /// input is captured, and right after Play starts or stops.
    pub(crate) fn sync_play_tools(&mut self) {
        if self.game.is_playing() || self.game.is_play_starting() {
            if self.edit_tools.is_none() {
                self.suspend_edit_tools();
            }
            // (a plugin's copy in a running DataModel picked a ribbon tool)
            if let Some(tool) = crate::plugin_host::api::studio::take_play_tool() {
                if let Some(tool) = crate::plugin_host::ui_ribbon::tool_for_ribbon(&tool) {
                    self.tool = tool;
                }
            }
            let tool = self.tool;
            if let Some(edit) = self.edit_tools.as_mut().filter(|e| e.reported != Some(tool)) {
                edit.reported = Some(tool);
                crate::plugin_host::api::studio::set_ribbon_tool(crate::plugin_host::ui_ribbon::ribbon_tool_name(tool));
                if tool != Tool::None {
                    self.deactivate_play_plugins();
                }
            }
            if let Some(s) = self.game.play.as_ref() {
                self.client_tools.retain(|(id, _)| s.client_windows.iter().any(|w| w.client_id == *id));
            }
        } else if let Some(edit) = self.edit_tools.take() {
            self.set_idle_tools(edit.tool);
            self.lock_return_tool = edit.lock_return_tool;
            self.lock_return_dragger = edit.lock_return_dragger;
            if self.native_tool_loaded(crate::plugin_host::builtin_suite::TERRAIN_EDITOR_ID) {
                self.terrain_ed.tool = edit.terrain;
            }
            if self.plugins.active_plugin().is_none() {
                let name = crate::plugin_host::ui_ribbon::ribbon_tool_name(self.tool);
                crate::plugin_host::api::studio::set_ribbon_tool(name);
            }
        }
        // (fullscreen and --no-ui show the game alone, without the tools)
        self.game.studio_tool = self.game.is_playing()
            && self.tool != Tool::None
            && !self.harness.run.no_ui
            && !self.viewport_fullscreen.hiding_chrome();
    }

    /// Selects the edit DataModel's tool: the one Stop brings back while a
    /// playtest runs.
    pub(crate) fn set_edit_tool(&mut self, tool: Tool) {
        *self.edit_tool_mut() = tool;
    }

    pub(crate) fn edit_tool_mut(&mut self) -> &mut Tool {
        match self.edit_tools.as_mut() {
            Some(edit) => &mut edit.tool,
            None => &mut self.tool,
        }
    }

    /// Picking a ribbon tool deactivates the active plugin: during Play, the
    /// one in a running DataModel (the edit DataModel's keeps its state).
    fn deactivate_play_plugins(&mut self) {
        for side in self.game.play_sides() {
            self.game.queue_play_side(side, |rt, _, _| crate::plugin_host::deactivate_active(rt));
        }
    }

    /// Select / Move / Scale / Rotate are Roblox's dragger plugins. Those run
    /// in the edit DataModel only, so during Play the built-in tools stand in.
    pub(crate) fn roblox_draggers(&self) -> bool {
        self.edit_tools.is_none()
            && self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::Draggers)
    }

    /// The built-in Select / Move / Scale / Rotate can be used.
    pub(crate) fn native_draggers(&self) -> bool {
        self.native_tool_loaded(crate::plugin_host::builtin_suite::DRAGGERS_ID)
            || (self.edit_tools.is_some()
                && self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::Draggers))
    }

    /// The Client window whose DataModel Explorer and Properties show, None
    /// for the main document.
    pub(crate) fn inspected_client_window(&self) -> Option<usize> {
        let s = self.game.play.as_ref().filter(|s| s.multi_window)?;
        s.inspected_client.filter(|&idx| idx < s.client_windows.len())
    }

    /// The Client window whose DataModel the ribbon, menus and shortcuts act
    /// on, None for the main document: the view last used, which Explorer and
    /// Properties follow. With Explorer pinned to a client it is the view that
    /// has the focus.
    fn front_client(&self) -> Option<usize> {
        let s = self.game.play.as_ref().filter(|s| s.multi_window)?;
        let front = if self.ui.play_inspect_pinned { s.focused_client } else { s.inspected_client };
        front.filter(|&idx| idx < s.client_windows.len())
    }

    /// What the ribbon, menus and shortcuts act on.
    pub(crate) fn act_view(&self) -> ActView<'_> {
        let front = if self.in_client.is_some() { None } else { self.front_client() };
        let in_explorer = self.in_client.is_some() || front == self.inspected_client_window();
        let window = front.and_then(|idx| self.game.play.as_ref()?.client_windows.get(idx));
        match window {
            Some(w) => ActView {
                doc: &w.doc,
                scene: &w.scene,
                info: self.client_tools.iter().find(|(id, _)| *id == w.client_id).map(|(_, v)| &v.selection_info),
                client: true,
                in_explorer,
            },
            None => ActView {
                doc: &self.game.doc,
                scene: &self.game.scene,
                info: Some(&self.selection_info),
                client: self.in_client.is_some(),
                in_explorer,
            },
        }
    }

    /// Runs `f` on what the ribbon, menus and shortcuts act on.
    pub(crate) fn in_front_view(&mut self, f: impl FnOnce(&mut Self)) {
        match self.front_client() {
            Some(idx) => self.in_client_view(idx, f),
            None => f(self),
        }
    }

    /// Runs `f` on the main document, or on `client`'s if it still plays.
    pub(crate) fn in_view_of(&mut self, client: Option<u64>, f: impl FnOnce(&mut Self)) {
        let Some(id) = client else { return f(self) };
        let idx = self.game.play.as_ref().and_then(|s| s.client_windows.iter().position(|w| w.client_id == id));
        if let Some(idx) = idx {
            self.in_client_view(idx, f);
        }
    }

    /// Material is Roblox's picker plugin; it works on the edit DataModel
    /// only, so during Play the built-in one stands in.
    pub(crate) fn roblox_material_picker(&self) -> bool {
        self.edit_tools.is_none()
            && self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::MaterialPicker)
    }

    pub(crate) fn native_material_picker(&self) -> bool {
        self.native_tool_loaded(crate::plugin_host::builtin_suite::MATERIAL_PICKER_ID)
            || (self.edit_tools.is_some()
                && self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::MaterialPicker))
    }

    /// The document Explorer and Properties show.
    pub(crate) fn inspected_doc(&self) -> &Document {
        self.inspected_client_window()
            .and_then(|idx| self.game.play.as_ref()?.client_windows.get(idx))
            .map_or(&self.game.doc, |w| &w.doc)
    }

    /// Runs `f` on what Explorer and Properties show.
    pub(crate) fn in_inspected_view(&mut self, f: impl FnOnce(&mut Self)) {
        match self.inspected_client_window() {
            Some(idx) => self.in_client_view(idx, f),
            None => f(self),
        }
    }

    /// Runs `f` with Client window `idx`'s document, selection, scene, camera
    /// and drags in place of the main view's. Within such a call it runs `f`
    /// on the view already there.
    pub(crate) fn in_client_view(&mut self, idx: usize, f: impl FnOnce(&mut Self)) {
        if self.in_client.is_some() {
            return f(self);
        }
        let Some(id) = self.game.play.as_ref().and_then(|s| s.client_windows.get(idx)).map(|w| w.client_id) else {
            return;
        };
        let at = self.client_tools.iter().position(|(client, _)| *client == id);
        let mut view = at.map(|at| self.client_tools.swap_remove(at).1).unwrap_or_default();
        self.game.swap_client_window_view(idx);
        view.swap(self);
        self.in_client = Some(id);
        f(self);
        self.in_client = None;
        view.swap(self);
        let back = self.game.swap_client_window_view(idx);
        debug_assert!(back, "a Client window closed while it was worked on");
        self.client_tools.push((id, view));
    }

    /// Drops what left the DataModel from the selection (destroyed, streamed
    /// out, a respawned character's old body), and a drag of nothing else.
    pub(crate) fn prune_play_selection(&mut self) {
        let doc = &mut self.game.doc;
        if doc.selection.is_empty() {
            return;
        }
        let root = doc.dom.root_ref();
        if doc.selection.iter().all(|&r| doc.is_ancestor(root, r)) {
            return;
        }
        let mut selection = std::mem::take(&mut doc.selection);
        selection.retain(|&r| doc.is_ancestor(root, r));
        doc.selection = selection;
        if doc.selection.is_empty() {
            self.drag = None;
            self.part_drag = None;
        }
    }

    /// One Client window: the game's view with its selection and the selected
    /// tool over it.
    pub(crate) fn client_view_ui(&mut self, ui: &mut egui::Ui, idx: usize, focused: bool, in_app: bool) {
        let (started, dt) = (self.harness.run.started, self.ui.play_client_frame_dt);
        let Some(view) = self.game.render_client_window_opts(ui, idx, started, dt, focused, in_app) else {
            return;
        };
        let shown = self.game.studio_tool_active(Some(idx))
            && !rustudio_core::profiler::pixel_inspect::armed();
        let Some(win) = self.game.play.as_ref().and_then(|s| s.client_windows.get(idx)) else { return };
        let id = win.client_id;
        let dragging = self.client_tools.iter().any(|(client, v)| *client == id && v.dragging());
        if !shown && !dragging && win.doc.selection.is_empty() {
            return;
        }
        self.in_client_view(idx, |ed| ed.client_tools_ui(ui, id, &view, shown, focused));
    }

    /// The tools over Client window `client`, with its view swapped in.
    /// `shown`: a tool has the left button here; it is used in the `focused`
    /// window.
    fn client_tools_ui(&mut self, ui: &mut egui::Ui, client: u64, view: &ClientView, shown: bool, focused: bool) {
        let ctx = ui.ctx().clone();
        let resp = &view.resp;
        let rect = resp.rect;
        self.prune_play_selection();
        self.game.scene.sync(&mut self.game.doc);

        let usable = shown && focused;
        let (pressed, down, turning, at, origin, m) = ctx.input(|i| {
            (
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.pointer.secondary_down(),
                i.pointer.interact_pos(),
                i.pointer.press_origin(),
                i.modifiers,
            )
        });
        let (ctrl, alt, shift) = (m.command, m.alt, m.shift);
        let pointer = usable.then(|| resp.interact_pointer_pos().or_else(|| resp.hover_pos())).flatten();
        let transforms = shown && !matches!(self.tool, Tool::None | Tool::Lock);
        let running = |ed: &Self| ed.drag.is_some() || ed.part_drag.is_some() || ed.marquee.is_some();
        let handles = if transforms && pointer.is_some() && !running(self) { self.handles(rect) } else { Vec::new() };
        let hover_handle = pointer
            .filter(|_| !turning)
            .and_then(|p| self.handle_at(rect, &handles, p));

        if usable && transforms && !running(self) {
            // A handle is held from the press, the part under it or a box
            // from the first drag motion.
            let drag_started = resp.drag_started_by(PointerButton::Primary);
            if drag_started || (pressed && resp.is_pointer_button_down_on()) {
                if let Some(p) = origin.or(pointer) {
                    if let Some(h) = self.handle_at(rect, &handles, p) {
                        self.start_drag(rect, h, p);
                    } else if drag_started && !alt {
                        self.begin_body_drag(rect, p, ctrl || shift);
                    }
                }
            }
        }
        // A window of its own has its own keys, which the editor's shortcuts
        // do not see (app.rs `shortcuts`).
        if usable && ctx.viewport_id() != egui::ViewportId::ROOT && self.game.gui.focus.is_none() && !running(self) {
            let bindings = self.ui.shortcuts.non_global_bindings().to_vec();
            let delete = ctx.input_mut(|i| bindings.iter().any(|(k, a)| *a == "delete" && i.consume_shortcut(k)));
            if delete {
                self.run_action("delete");
            }
        }
        let held_handle = self.drag.is_some();
        if running(self) {
            self.drag_keys(&ctx);
            match at {
                Some(p) if down && usable => self.drag_tools_to(rect, p, ctrl, alt, shift),
                _ => self.release_tools(rect, at),
            }
        }
        if usable && !held_handle && resp.clicked_by(PointerButton::Primary) {
            if let Some(p) = pointer.or(at) {
                if self.tool == Tool::Lock {
                    if let Some(target) = self.pick_lock_target(rect, p, alt) {
                        self.toggle_lock_on_target(target);
                    }
                } else {
                    let hit = self.click_target(rect, p, alt);
                    self.select_clicked(hit, ctrl || shift);
                }
            }
        }
        self.hover = pointer
            .filter(|&p| {
                rect.contains(p)
                    && hover_handle.is_none()
                    && !turning
                    && !running(self)
                    && !self.clean_view
                    && !ctx.input(|i| i.any_touches())
                    && (self.tool == Tool::Lock || self.screen_gui_at(p).is_none())
            })
            .and_then(|p| self.hover_pick(&ctx, rect, p, alt));

        self.game.scene.sync(&mut self.game.doc);
        if self.clean_view {
            return;
        }
        let painter = ui.painter_at(rect);
        let px_per_pt = self.gpu_px_per_pt(rect, Some(client));
        let selected = self.draw_selection_outline(&painter, rect, px_per_pt);
        let show_hover = self.tool == Tool::Lock || crate::studio_settings::flag("Studio", "Show Hover Over", true);
        let hovered = self
            .hover
            .filter(|&h| show_hover && (self.tool == Tool::Lock || !self.selection_contains(h)))
            .and_then(|h| self.draw_hover(&painter, rect, h, false, px_per_pt));
        // (a background window's kept picture has its outlines already)
        if view.drawn {
            let hover_refs = std::mem::take(&mut self.hover_outline_refs.1);
            self.draw_gpu_outlines(
                Some(client),
                [
                    selected.as_ref().map(|(refs, c, px)| (refs.as_slice(), *c, *px)),
                    hovered.map(|(c, px)| (hover_refs.as_slice(), c, px)),
                    None,
                ],
            );
            self.hover_outline_refs.1 = hover_refs;
        }
        if transforms {
            let handles = if self.part_drag.is_some() { Vec::new() } else { self.handles(rect) };
            self.draw_tool_handles(&painter, rect, &handles, hover_handle, shift);
        }
        if let Some(p) = pointer.filter(|_| self.tool == Tool::Lock && resp.hovered()) {
            self.draw_lock_badge(&ctx, &painter, rect, p);
        }
        self.draw_gui_gizmos(&ctx, &painter, rect, None);
        self.draw_marquee(&painter, pointer);
        self.draw_drag_overlays(&painter, rect);
        self.draw_drag_hotkeys(&painter, rect);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::app::{Harness, RustudioApp};
    use egui::{pos2, vec2, Event, Pos2, Rect};
    use glam::Vec3;
    use rbx_dom_weak::{types::Variant, InstanceBuilder};
    use rustudio_engine::runtime::{RunMode, Side};
    use rustudio_player::play::ClientWindowState;

    const VIEW: Rect = Rect { min: Pos2::ZERO, max: pos2(800.0, 600.0) };
    /// In the middle of the view.
    const TARGET: Vec3 = Vec3::new(0.0, 60.0, 0.0);

    /// The tool a plugin picks in Play is one for the process, and the next
    /// editor that looks takes it: the test whose plugin picks one holds this
    /// alone, the others that play share it.
    static PICKED_TOOL: std::sync::RwLock<()> = std::sync::RwLock::new(());

    type NoPicks = std::sync::RwLockReadGuard<'static, ()>;

    fn no_picks() -> NoPicks {
        PICKED_TOOL.read().unwrap_or_else(|e| e.into_inner())
    }

    struct Test {
        app: Box<RustudioApp>,
        ctx: egui::Context,
        time: f64,
        /// What the views look at.
        look: Vec3,
        /// The Client windows are windows of their own.
        popped: bool,
        _no_picks: Option<NoPicks>,
    }

    impl Test {
        /// `clients` players in Client windows, an anchored part "Target" in
        /// every DataModel, and no scripts of Roblox's own.
        fn playing(clients: usize) -> Self {
            Self::playing_with(clients, Some(no_picks()), |_| {})
        }

        /// `playing`, with the place changed by `setup` first.
        fn playing_with(clients: usize, no_picks: Option<NoPicks>, setup: impl FnOnce(&mut Editor)) -> Self {
            let ctx = egui::Context::default();
            rustudio_engine::ti::install(&ctx);
            let mut app = Box::new(RustudioApp::new_in(&ctx, None, None, None, Harness::test_empty(), false));
            let ed = &mut app.ed;
            ed.start.visible = false;
            ed.harness.run.no_ui = false;
            ed.game.fixed_dt = Some(1.0 / 60.0);
            ed.game.default_player_scripts = false;
            ed.game.play_shows_client = false;
            ed.game.snap_move = false;
            ed.collisions = false;
            ed.clean_view = false;
            let root = ed.game.doc.dom.root_ref();
            let players = ed.game.doc.find_child(root, "Players").expect("Players");
            ed.game.doc.set_prop_live(players, "CharacterAutoLoads".into(), Variant::Bool(false));
            let ws = ed.game.doc.workspace().expect("Workspace");
            ed.game.doc.insert(
                ws,
                InstanceBuilder::new("Part")
                    .with_name("Target")
                    .with_property("Anchored", true)
                    .with_property("Size", rustudio_core::math::rv3(Vec3::splat(4.0)))
                    .with_property(
                        "CFrame",
                        rustudio_core::math::Xform { pos: TARGET, rot: glam::Mat3::IDENTITY }.to_cframe(),
                    ),
            );
            setup(ed);
            ed.start_play_multi(clients);
            let mut test = Self { app, ctx, time: 0.0, look: TARGET, popped: false, _no_picks: no_picks };
            let joined = "assert(game.Players.LocalPlayer.PlayerGui and workspace.Target)";
            let ready = (0..600).any(|_| {
                test.tick(1);
                (0..clients).all(|idx| test.ed().game.run_luau_client(idx, joined).is_none())
            });
            assert!(ready, "the clients joined");
            let s = test.app.ed.game.play.as_mut().expect("playing");
            s.multi_window = true;
            s.client_windows = s
                .client_ids
                .iter()
                .map(|&id| ClientWindowState::new(id, format!("Player{id}")))
                .collect();
            test.tick(4);
            test.app.ed.game.cam.set_rotation(glam::Mat3::IDENTITY);
            test
        }

        fn ed(&mut self) -> &mut Editor {
            &mut self.app.ed
        }

        fn tick(&mut self, frames: usize) {
            for _ in 0..frames {
                self.app.ed.play_tick(&self.ctx, 1.0 / 60.0);
            }
        }

        /// One UI frame of the Server's view (None) or a Client window. What
        /// it hands the game stays queued until the next `tick`.
        fn view(&mut self, client: Option<usize>, events: Vec<Event>) -> egui::FullOutput {
            self.time += 1.0 / 60.0;
            let ed = &mut self.app.ed;
            let popped = self.popped && client.is_some();
            ed.game.cam.pos = self.look + Vec3::Z * 30.0;
            let cam = ed.game.cam.clone();
            let s = ed.game.play.as_mut().expect("playing");
            s.focused_client = client;
            s.inspected_client = client;
            for w in &mut s.client_windows {
                w.cam = cam.clone();
            }
            ed.game.frame_no += 1;
            let mut raw = egui::RawInput {
                screen_rect: Some(VIEW),
                time: Some(self.time),
                predicted_dt: 1.0 / 60.0,
                focused: true,
                events,
                ..Default::default()
            };
            if popped {
                raw.viewport_id = egui::ViewportId::from_hash_of("client window");
                raw.viewports.insert(raw.viewport_id, Default::default());
            }
            let ctx = self.ctx.clone();
            let mut out = ctx.run_ui(raw, |ui| {
                ed.sync_play_tools();
                if popped {
                    let id = ed.game.play.as_ref().unwrap().client_windows[client.unwrap()].client_id;
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ui, |ui| crate::app::draw_popped_client(ed, ui, id));
                    return;
                }
                ed.game.pre_capture_focused_client_input(&ctx);
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| match client {
                    Some(idx) => ed.client_view_ui(ui, idx, true, true),
                    None => ed.viewport_ui(ui),
                });
            });
            out.textures_delta.clear();
            out
        }

        fn click(&mut self, client: Option<usize>, p: Pos2) {
            self.view(client, vec![Event::PointerMoved(p)]);
            self.view(client, vec![button(p, PointerButton::Primary, true)]);
            self.view(client, vec![button(p, PointerButton::Primary, false)]);
        }

        fn drag(&mut self, client: Option<usize>, from: Pos2, to: Pos2) {
            self.view(client, vec![Event::PointerMoved(from)]);
            self.view(client, vec![button(from, PointerButton::Primary, true)]);
            for k in 1..=4 {
                self.view(client, vec![Event::PointerMoved(from.lerp(to, k as f32 / 4.0))]);
                self.tick(1);
            }
            self.view(client, vec![button(to, PointerButton::Primary, false)]);
            self.tick(4);
        }

        fn doc(&self, client: Option<usize>) -> &Document {
            match client {
                Some(idx) => &self.app.ed.game.play.as_ref().unwrap().client_windows[idx].doc,
                None => &self.app.ed.game.doc,
            }
        }

        fn target(&self, client: Option<usize>) -> Option<Ref> {
            let doc = self.doc(client);
            doc.find_named(doc.workspace()?, "Target")
        }

        /// Makes that view the one in front.
        fn front(&mut self, client: Option<usize>) {
            let s = self.app.ed.game.play.as_mut().expect("playing");
            s.focused_client = client;
            s.inspected_client = client;
        }

        fn select(&mut self, client: Option<usize>, refs: Vec<Ref>) {
            let game = &mut self.app.ed.game;
            match client {
                Some(idx) => game.play.as_mut().unwrap().client_windows[idx].doc.selection = refs,
                None => game.doc.selection = refs,
            }
        }

        /// A menu or ribbon action, then what it does reaches the game.
        fn act(&mut self, a: &str) {
            let ctx = self.ctx.clone();
            self.app.ed.ui_action(&ctx, a);
            self.tick(3);
        }

        /// `code` holds in that DataModel.
        #[track_caller]
        fn check(&mut self, client: Option<usize>, code: &str) {
            let code = format!("assert({code}, 'not so')");
            let err = match client {
                Some(idx) => self.ed().game.run_luau_client(idx, &code),
                None => self.ed().game.run_luau(Side::Server, &code),
            };
            assert_eq!(err, None, "client {client:?}: {code}");
        }

        fn server(&mut self, code: &str) {
            assert_eq!(self.ed().game.run_luau(Side::Server, code), None, "{code}");
        }

        fn outlined(&mut self, client: Option<usize>) -> Vec<Ref> {
            let painter = self.ctx.clone().debug_painter();
            let mut parts = Vec::new();
            let mut outline = |ed: &mut Editor| {
                if let Some((refs, ..)) = ed.draw_selection_outline(&painter, VIEW, Some(1.0)) {
                    parts = refs.to_vec();
                }
            };
            match client {
                Some(idx) => self.app.ed.in_client_view(idx, outline),
                None => outline(&mut self.app.ed),
            }
            parts
        }

        /// Target.Position.X as that DataModel's own scripts see it.
        fn script_x_is_moved(&mut self, client: Option<usize>, moved: bool) {
            let op = if moved { ">" } else { "<" };
            let code = format!(
                "local x = workspace.Target.Position.X; assert(x {op} 0.5, 'Target.Position.X is ' .. x)"
            );
            let err = match client {
                Some(idx) => self.ed().game.run_luau_client(idx, &code),
                None => self.ed().game.run_luau(Side::Server, &code),
            };
            assert_eq!(err, None, "client {client:?}, moved {moved}");
        }

        /// The Move tool's +X arrow in that view, and a point further along.
        fn x_arrow(&mut self, client: Option<usize>) -> (Pos2, Pos2) {
            self.view(client, Vec::new());
            let points = match client {
                Some(idx) => {
                    let id = self.app.ed.game.play.as_ref().unwrap().client_windows[idx].client_id;
                    &self.app.ed.client_tools.iter().find(|(c, _)| *c == id).expect("tool view").1.gizmo_points
                }
                None => &self.app.ed.gizmo_points,
            };
            let at = points
                .iter()
                .find(|(h, _)| h.tool == Tool::Move && h.axis == 0 && h.sign > 0.0)
                .expect("+X arrow drawn")
                .1;
            (at, at + vec2(120.0, 0.0))
        }
    }

    fn button(pos: Pos2, button: PointerButton, pressed: bool) -> Event {
        Event::PointerButton { pos, button, pressed, modifiers: egui::Modifiers::NONE }
    }

    #[test]
    fn play_starts_without_a_tool_and_stop_restores_it() {
        let _no_picks = no_picks();
        let ctx = egui::Context::default();
        let mut app = RustudioApp::new_in(&ctx, None, None, None, Harness::test_empty(), false);
        let ed = &mut app.ed;
        ed.harness.run.no_ui = false;
        ed.game.fixed_dt = Some(1.0 / 60.0);
        ed.game.default_player_scripts = false;
        for start in [0, 1, 2] {
            ed.tool = Tool::Move;
            match start {
                0 => ed.start_play(RunMode::Play),
                1 => ed.start_play(RunMode::Run),
                _ => ed.start_play_multi(2),
            }
            assert!(ed.game.is_playing());
            assert_eq!(ed.tool, Tool::None, "start {start}");
            assert!(!ed.game.studio_tool, "the mouse is the game's");

            ed.trigger_dragger_or_native(Tool::Scale, "ScaleDragger");
            ed.sync_play_tools();
            assert_eq!(ed.tool, Tool::Scale);
            assert!(ed.game.studio_tool);
            ed.trigger_dragger_or_native(Tool::Scale, "ScaleDragger");
            ed.sync_play_tools();
            assert_eq!(ed.tool, Tool::None, "picking the selected tool again puts it away");
            assert!(!ed.game.studio_tool);

            ed.trigger_dragger_or_native(Tool::Rotate, "RotateDragger");
            ed.stop_play();
            assert_eq!(ed.tool, Tool::Move, "Stop brings Edit's tool back");
            assert!(!ed.game.studio_tool);
        }
        // An edit plugin's SelectRibbonTool is about the tool Stop restores.
        ed.start_play(RunMode::Run);
        ed.set_edit_tool(Tool::Rotate);
        assert_eq!(ed.tool, Tool::None);
        ed.stop_play();
        assert_eq!(ed.tool, Tool::Rotate);
    }

    /// Leave and a kick go through the server's BindToClose as Stop does; the
    /// tools stay Play's until it has ended.
    #[test]
    fn stop_leave_and_kick_bring_edits_tool_back_when_the_server_has_closed() {
        for way in ["stop", "leave", "kick"] {
            let mut t = Test::playing(1);
            t.ed().set_edit_tool(Tool::Rotate);
            // (a fixed step ends the session at once)
            t.ed().game.fixed_dt = None;
            // (it closes when the test says so: a wait in seconds can end
            // before the clicks below on a busy machine)
            t.server("game:BindToClose(function() repeat task.wait() until workspace:GetAttribute('MayClose') end)");
            t.ed().tool = Tool::Move;
            t.click(Some(0), VIEW.center());
            assert!(!t.doc(Some(0)).selection.is_empty());
            if way == "kick" {
                t.server("game.Players:GetPlayers()[1]:Kick('bye')");
                t.tick(3);
                t.view(Some(0), Vec::new());
                assert!(!t.app.ed.game.studio_tool_active(Some(0)), "the notice's Leave can be pressed");
            }
            if way == "stop" {
                t.ed().request_stop();
            } else {
                t.ed().game.play.as_mut().unwrap().game.leave_request = true;
                t.tick(1);
            }
            assert!(t.ed().game.is_closing(), "{way}: the server's callback runs");
            assert_eq!(t.app.ed.tool, Tool::Move, "{way}");
            // An edit on the client that has left.
            let part = t.target(Some(0)).expect("still shown");
            t.select(Some(0), vec![part]);
            t.act("lock");
            t.click(Some(0), VIEW.center());

            t.server("workspace:SetAttribute('MayClose', true)");
            // (well before Roblox's 30 s deadline, which would close it too)
            let asked = rustudio_core::time::Instant::now();
            while t.app.ed.game.is_playing() {
                assert!(asked.elapsed().as_secs() < 20, "{way}: the session ends");
                t.tick(1);
            }
            let ed = t.ed();
            assert_eq!(ed.tool, Tool::Rotate, "{way}: Edit's tool");
            assert!(ed.client_tools.is_empty() && ed.edit_tools.is_none() && ed.in_client.is_none(), "{way}");
            assert!(!ed.game.studio_tool, "{way}");
            let part = t.target(None).expect("the edit document's");
            assert!(!matches!(t.doc(None).prop(part, "Locked"), Some(Variant::Bool(true))), "{way}");
        }
    }

    #[test]
    fn a_client_that_leaves_takes_its_selection_and_tool_state_along() {
        let mut t = Test::playing(2);
        t.ed().tool = Tool::Move;
        for idx in [0, 1] {
            t.click(Some(idx), VIEW.center());
        }
        let stays = t.app.ed.game.play.as_ref().unwrap().client_windows[1].client_id;
        assert_eq!(t.app.ed.client_tools.len(), 2);
        assert!(t.ed().remove_play_client(0));
        t.view(Some(0), Vec::new());
        assert_eq!(t.app.ed.client_tools.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [stays]);
        let part = t.target(Some(0)).unwrap();
        assert_eq!(t.outlined(Some(0)), [part], "the other client's is its own still");
        t.ed().stop_play();
    }

    /// With the game in a single view (no Client windows) the keyboard is the
    /// game's whether or not a tool is picked: Enter presses the GUI object
    /// it has selected, Delete deletes nothing.
    #[test]
    fn a_single_game_views_keys_are_the_games_with_and_without_a_tool() {
        let mut t = Test::playing(1);
        let s = t.ed().game.play.as_mut().unwrap();
        s.multi_window = false;
        s.client_windows.clear();
        (s.focused_client, s.inspected_client) = (None, None);
        t.ed().show_play_client(0);
        t.tick(2);
        let made = t.ed().game.run_luau_client(
            0,
            "local gui = Instance.new('ScreenGui') \
             local b = Instance.new('TextButton') \
             b.Size = UDim2.fromOffset(120, 80) b.Parent = gui \
             b.Activated:Connect(function() b.Name = b.Name .. '!' end) b.Name = 'Pressed' \
             gui.Parent = game.Players.LocalPlayer.PlayerGui \
             game:GetService('GuiService').SelectedObject = b",
        );
        assert_eq!(made, None);
        t.tick(3);
        let press = |t: &mut Test, key: egui::Key| {
            t.time += 1.0 / 60.0;
            let event = |pressed| Event::Key {
                key,
                physical_key: Some(key),
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            let raw = egui::RawInput {
                screen_rect: Some(VIEW),
                time: Some(t.time),
                focused: true,
                events: vec![event(true), event(false)],
                ..Default::default()
            };
            let ctx = t.ctx.clone();
            let ed = t.ed();
            ed.game.frame_no += 1;
            let mut out = ctx.run_ui(raw, |ui| {
                ed.sync_play_tools();
                ed.shortcuts(&ctx);
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| ed.viewport_ui(ui));
            });
            out.textures_delta.clear();
            t.tick(3);
        };
        for (tool, name) in [(Tool::None, "Pressed!"), (Tool::Move, "Pressed!!")] {
            t.ed().tool = tool;
            t.ed().game.cam.set_rotation(glam::Mat3::IDENTITY);
            t.click(None, VIEW.center());
            t.tick(1);
            let part = t.target(None).expect("replicated");
            let picked: &[Ref] = if tool == Tool::None { &[] } else { &[part] };
            assert_eq!(t.doc(None).selection, picked, "{tool:?}: the left button");
            t.select(None, vec![part]);
            press(&mut t, egui::Key::Enter);
            t.check(Some(0), &format!("game.Players.LocalPlayer.PlayerGui.ScreenGui['{name}']"));
            press(&mut t, egui::Key::Delete);
            t.check(Some(0), "workspace:FindFirstChild('Target')");
            t.check(None, "workspace:FindFirstChild('Target')");
        }
        t.ed().stop_play();
    }

    /// --playtest-only, whole frames of it: the game alone, whatever is
    /// selected and whichever tool Edit had.
    #[test]
    fn a_playtest_window_has_no_tool_outline_or_editor_keys() {
        let _no_picks = no_picks();
        let ctx = egui::Context::default();
        rustudio_engine::ti::install(&ctx);
        let mut harness = Harness::test_empty();
        harness.run.playtest_only = true;
        let mut app = Box::new(RustudioApp::new_in(&ctx, None, None, None, harness, false));
        let ed = &mut app.ed;
        ed.game.fixed_dt = Some(1.0 / 60.0);
        ed.game.default_player_scripts = false;
        let root = ed.game.doc.dom.root_ref();
        let players = ed.game.doc.find_child(root, "Players").expect("Players");
        ed.game.doc.set_prop_live(players, "CharacterAutoLoads".into(), Variant::Bool(false));
        let ws = ed.game.doc.workspace().expect("Workspace");
        let part = InstanceBuilder::new("Part").with_name("Target").with_property("Anchored", true);
        ed.game.doc.insert(ws, part);
        ed.tool = Tool::Move;
        ed.start_play(RunMode::Play);

        let mut time = 0.0;
        let mut frame = |app: &mut RustudioApp, events: Vec<Event>| {
            time += 1.0 / 60.0;
            let raw = egui::RawInput {
                screen_rect: Some(VIEW),
                time: Some(time),
                focused: true,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| app.frame(ui));
            out.textures_delta.clear();
            out.shapes.len()
        };
        let target = |app: &RustudioApp| {
            let doc = &app.ed.game.doc;
            doc.find_named(doc.workspace()?, "Target")
        };
        let shown = (0..600).any(|_| {
            frame(&mut app, Vec::new());
            app.ed.game.play_game_input() && target(&app).is_some()
        });
        assert!(shown, "one view, the client's");
        for _ in 0..5 {
            frame(&mut app, Vec::new());
        }
        let part = target(&app).unwrap();
        let bare = frame(&mut app, Vec::new());
        app.ed.game.doc.selection = vec![part];
        assert_eq!(frame(&mut app, Vec::new()), bare, "no outline, no handles");

        use egui::{Key, Modifiers};
        for (key, modifiers) in [
            (Key::Delete, Modifiers::NONE),
            (Key::F2, Modifiers::NONE),
            (Key::Num2, Modifiers::COMMAND),
            (Key::D, Modifiers::COMMAND),
            (Key::X, Modifiers::COMMAND),
            (Key::G, Modifiers::COMMAND),
        ] {
            let event = Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers };
            frame(&mut app, vec![event]);
            frame(&mut app, Vec::new());
            assert_eq!(app.ed.tool, Tool::None, "{key:?}");
            assert!(!app.ed.game.studio_tool, "{key:?}");
            let kept = "assert(#workspace:QueryDescendants('#Target') == 1 and workspace.Target.Parent == workspace)";
            assert_eq!(app.ed.game.run_luau(Side::Server, kept), None, "{key:?}");
            assert_eq!(app.ed.game.run_luau_client(0, kept), None, "{key:?}");
        }
        app.ed.stop_play();
    }

    #[test]
    fn a_tool_on_a_client_selects_and_moves_only_that_clients_part() {
        let mut t = Test::playing(2);
        t.ed().tool = Tool::Move;
        t.click(Some(0), VIEW.center());
        let part = t.target(Some(0)).expect("replicated");
        assert_eq!(t.doc(Some(0)).selection, [part]);
        assert!(t.doc(None).selection.is_empty(), "the Server's selection is its own");
        assert!(t.doc(Some(1)).selection.is_empty(), "so is the other client's");

        let (from, to) = t.x_arrow(Some(0));
        t.drag(Some(0), from, to);
        assert!(t.app.ed.client_tools.iter().all(|(_, v)| !v.dragging()));
        t.script_x_is_moved(Some(0), true);
        t.script_x_is_moved(Some(1), false);
        t.script_x_is_moved(None, false);
        assert_eq!(t.doc(Some(0)).selection, [part], "still selected after the drag");
        t.ed().stop_play();
    }

    #[test]
    fn a_tool_on_the_server_moves_the_part_for_everyone() {
        let mut t = Test::playing(1);
        t.ed().tool = Tool::Move;
        t.click(None, VIEW.center());
        let part = t.target(None).expect("server part");
        assert_eq!(t.doc(None).selection, [part]);
        assert!(t.doc(Some(0)).selection.is_empty());

        let (from, to) = t.x_arrow(None);
        t.drag(None, from, to);
        t.tick(10);
        t.script_x_is_moved(None, true);
        t.script_x_is_moved(Some(0), true);
        t.ed().stop_play();
    }

    #[test]
    fn a_selection_box_on_a_client_selects_there() {
        let mut t = Test::playing(1);
        t.ed().tool = Tool::Select;
        t.drag(Some(0), pos2(20.0, 20.0), pos2(780.0, 580.0));
        let part = t.target(Some(0)).expect("replicated");
        assert!(t.doc(Some(0)).selection.contains(&part));
        assert!(t.doc(None).selection.is_empty());
        t.ed().stop_play();
    }

    #[test]
    fn a_clients_selection_is_outlined_in_its_own_view_until_it_is_gone() {
        let mut t = Test::playing(2);
        let part = t.target(Some(0)).expect("replicated");
        let bare = t.view(Some(0), Vec::new()).shapes.len();
        // (as Explorer selects it, with no tool)
        t.ed().game.play.as_mut().unwrap().client_windows[0].doc.selection = vec![part];
        assert!(t.view(Some(0), Vec::new()).shapes.len() > bare, "an outline is drawn");
        assert_eq!(t.view(Some(1), Vec::new()).shapes.len(), bare, "not on the other client");

        assert_eq!(t.outlined(Some(0)), [part]);
        assert!(t.outlined(Some(1)).is_empty());
        assert!(t.outlined(None).is_empty(), "nor on the Server");

        // Destroyed on the server while a drag of it runs on the client.
        t.ed().tool = Tool::Move;
        let (from, _) = t.x_arrow(Some(0));
        t.view(Some(0), vec![Event::PointerMoved(from)]);
        t.view(Some(0), vec![button(from, PointerButton::Primary, true)]);
        t.view(Some(0), vec![Event::PointerMoved(from + vec2(15.0, 0.0))]);
        assert!(t.app.ed.client_tools.iter().any(|(_, v)| v.drag.is_some()));
        assert_eq!(t.ed().game.run_luau(Side::Server, "workspace.Target:Destroy()"), None);
        t.tick(6);
        assert_eq!(t.target(Some(0)), None, "gone from the client");
        t.view(Some(0), vec![Event::PointerMoved(from + vec2(30.0, 0.0))]);
        assert!(t.doc(Some(0)).selection.is_empty());
        assert!(t.app.ed.client_tools.iter().all(|(_, v)| !v.dragging()));
        assert!(t.outlined(Some(0)).is_empty());
        t.view(Some(0), vec![button(from, PointerButton::Primary, false)]);
        t.ed().stop_play();
    }

    #[test]
    fn actions_work_on_the_view_in_front_only() {
        let mut t = Test::playing(1);
        let (server, client) = (t.target(None).unwrap(), t.target(Some(0)).unwrap());
        t.select(None, vec![server]);
        t.select(Some(0), vec![client]);
        t.view(Some(0), Vec::new());

        t.front(Some(0));
        assert_eq!(t.ed().action_state("anchor"), (true, Some(true)));
        t.act("anchor");
        t.check(Some(0), "not workspace.Target.Anchored");
        t.check(None, "workspace.Target.Anchored");
        assert_eq!(t.ed().action_state("anchor"), (true, Some(false)), "the client's");
        t.front(None);
        assert_eq!(t.ed().action_state("anchor"), (true, Some(true)), "the server's");
        assert!(!t.ed().action_state("undo").0, "the client's change is not the server's to undo");
        t.act("undo");
        t.check(Some(0), "not workspace.Target.Anchored");
        t.front(Some(0));
        t.act("undo");
        t.check(Some(0), "workspace.Target.Anchored");

        t.act("lock");
        t.act("group");
        t.check(Some(0), "workspace.Model.Target.Locked");
        t.check(None, "workspace.Target.Parent == workspace and not workspace.Target.Locked");
        t.act("ungroup");
        t.check(Some(0), "workspace.Target.Parent == workspace");
        let part = t.target(Some(0)).unwrap();
        t.select(Some(0), vec![part]);
        t.act("class:Fire");
        t.check(Some(0), "workspace.Target:FindFirstChildOfClass('Fire')");
        t.check(None, "#workspace.Target:GetChildren() == 0");

        // Deleted and brought back on the client.
        let client = t.target(Some(0)).unwrap();
        t.select(Some(0), vec![client]);
        t.act("duplicate");
        t.check(Some(0), "#workspace:QueryDescendants('#Target') == 2");
        t.act("delete");
        t.check(Some(0), "#workspace:QueryDescendants('#Target') == 1");
        t.act("undo");
        t.check(Some(0), "#workspace:QueryDescendants('#Target') == 2");
        t.check(None, "#workspace:QueryDescendants('#Target') == 1");

        // The server's reach the client by replication, and only its own undo
        // takes them back.
        t.front(None);
        t.act("lock");
        t.check(None, "workspace.Target.Locked");
        t.front(Some(0));
        t.act("undo");
        t.check(None, "workspace.Target.Locked");
        t.front(None);
        t.act("undo");
        t.check(None, "not workspace.Target.Locked");

        // What a client cannot do is off there.
        for a in ["script", "import_model", "import_3d", "character", "focus", "union", "weld"] {
            t.front(Some(0));
            assert!(!t.ed().action_state(a).0, "{a}");
        }
        t.front(None);
        assert!(t.ed().action_state("script").0);
        t.ed().stop_play();
    }

    #[test]
    fn the_delete_key_is_the_games_unless_a_tool_is_picked() {
        let mut t = Test::playing(1);
        let (server, client) = (t.target(None).unwrap(), t.target(Some(0)).unwrap());
        t.select(None, vec![server]);
        t.select(Some(0), vec![client]);
        t.front(Some(0));
        let key = |t: &mut Test| {
            let ctx = t.ctx.clone();
            let event = Event::Key {
                key: egui::Key::Delete,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            ctx.begin_pass(egui::RawInput { events: vec![event], focused: true, ..Default::default() });
            t.ed().sync_play_tools();
            t.ed().shortcuts(&ctx);
            ctx.end_pass().textures_delta.clear();
            t.tick(3);
        };
        key(&mut t);
        t.check(Some(0), "workspace:FindFirstChild('Target')");
        t.ed().tool = Tool::Select;
        key(&mut t);
        t.check(Some(0), "not workspace:FindFirstChild('Target')");
        t.check(None, "workspace:FindFirstChild('Target')");
        t.ed().stop_play();
    }

    #[test]
    fn undo_and_redo_keys_follow_the_setting_in_a_playtest() {
        use egui::{Key, Modifiers};
        use rustudio_core::rustudio_settings::set_bool;
        let press = |t: &mut Test, key, modifiers| {
            let ctx = t.ctx.clone();
            for pressed in [true, false] {
                let event = Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
                ctx.begin_pass(egui::RawInput { events: vec![event], focused: true, ..Default::default() });
                t.ed().sync_play_tools();
                t.ed().shortcuts(&ctx);
                ctx.end_pass().textures_delta.clear();
            }
            t.tick(3);
        };
        let (changed, unchanged) = ("workspace.Target.Locked", "not workspace.Target.Locked");
        // The Server's view, and a Client's window while its game has the keys.
        for view in [None, Some(0)] {
            let mut t = Test::playing(1);
            let part = t.target(view).unwrap();
            t.select(view, vec![part]);
            t.view(view, Vec::new());
            t.act("lock");
            t.check(view, changed);
            press(&mut t, Key::Z, Modifiers::COMMAND);
            t.check(view, changed);
            set_bool("playtest_disable_undo", false);
            press(&mut t, Key::D, Modifiers::COMMAND);
            t.check(view, "#workspace:QueryDescendants('#Target') == 1");
            for redo in [(Key::Y, Modifiers::COMMAND), (Key::Z, Modifiers::COMMAND | Modifiers::SHIFT)] {
                press(&mut t, Key::Z, Modifiers::COMMAND);
                t.check(view, unchanged);
                press(&mut t, redo.0, redo.1);
                t.check(view, changed);
            }
            set_bool("playtest_disable_undo", true);
            press(&mut t, Key::Z, Modifiers::COMMAND);
            t.check(view, changed);
            // The menu's Undo works all the same.
            t.act("undo");
            t.check(view, unchanged);
            press(&mut t, Key::Y, Modifiers::COMMAND);
            t.check(view, unchanged);
            t.ed().stop_play();
        }
    }

    #[test]
    fn a_selected_character_part_goes_with_the_character_that_respawned() {
        let mut t = Test::playing(1);
        t.server("game.Players:GetPlayers()[1]:LoadCharacter()");
        t.tick(30);
        let head = |t: &Test| {
            let doc = t.doc(Some(0));
            let model = doc.find_named(doc.workspace()?, "Player1")?;
            doc.find_named(model, "Head")
        };
        let place = |t: &mut Test, r: Ref| {
            let Some(Variant::CFrame(cf)) = t.doc(Some(0)).prop(r, "CFrame") else { panic!("Head.CFrame") };
            t.look = rustudio_core::math::v3(cf.position);
        };
        let old = head(&t).expect("the character's Head");
        t.select(Some(0), vec![old]);
        t.ed().tool = Tool::Move;
        place(&mut t, old);
        t.view(Some(0), Vec::new());
        assert_eq!(t.outlined(Some(0)), [old]);
        let (from, _) = t.x_arrow(Some(0));
        t.view(Some(0), vec![Event::PointerMoved(from)]);
        t.view(Some(0), vec![button(from, PointerButton::Primary, true)]);
        t.view(Some(0), vec![Event::PointerMoved(from + vec2(15.0, 0.0))]);
        assert!(t.app.ed.client_tools.iter().any(|(_, v)| v.drag.is_some()));

        t.server("game.Players:GetPlayers()[1]:LoadCharacter()");
        t.tick(30);
        let new = head(&t).expect("the new character's Head");
        assert_ne!(new, old);
        t.view(Some(0), vec![Event::PointerMoved(from + vec2(30.0, 0.0))]);
        assert!(t.doc(Some(0)).selection.is_empty());
        assert!(t.outlined(Some(0)).is_empty());
        assert!(t.app.ed.client_tools.iter().all(|(_, v)| !v.dragging()));
        t.view(Some(0), vec![button(from, PointerButton::Primary, false)]);
        t.tick(2);

        place(&mut t, new);
        t.click(Some(0), VIEW.center());
        let picked = t.doc(Some(0)).selection.clone();
        assert_eq!(picked, [t.doc(Some(0)).dom.get_by_ref(new).unwrap().parent()], "the new character");
        assert!(t.outlined(Some(0)).contains(&new));
        t.ed().stop_play();
    }

    #[test]
    fn a_selected_part_that_streams_out_is_deselected_and_can_be_picked_again() {
        let mut t = Test::playing_with(1, Some(no_picks()), |ed| {
            let ws = ed.game.doc.workspace().unwrap();
            for (name, value) in [
                ("StreamingEnabled", Variant::Bool(true)),
                ("StreamingMinRadius", Variant::Int32(64)),
                ("StreamingTargetRadius", Variant::Int32(128)),
                ("StreamOutBehavior", Variant::Enum(rbx_dom_weak::types::Enum::from_u32(2))),
            ] {
                ed.game.doc.set_prop_live(ws, name.into(), value);
            }
        });
        t.server(
            "local f = Instance.new('Part') f.Name = 'Focus' f.Anchored = true f.Position = Vector3.new(0, 40, 0) \
             f.Parent = workspace game.Players:GetPlayers()[1].ReplicationFocus = f",
        );
        t.tick(60);
        t.ed().tool = Tool::Move;
        t.click(Some(0), VIEW.center());
        let part = t.target(Some(0)).expect("streamed in");
        assert_eq!(t.outlined(Some(0)), [part]);

        t.server("workspace.Focus.Position = Vector3.new(4096, 40, 0)");
        t.tick(400);
        assert_eq!(t.target(Some(0)), None, "streamed out");
        t.view(Some(0), Vec::new());
        assert!(t.doc(Some(0)).selection.is_empty());
        assert!(t.outlined(Some(0)).is_empty());
        t.click(Some(0), VIEW.center());
        assert!(t.doc(Some(0)).selection.is_empty(), "nothing is there to pick");

        t.server("workspace.Focus.Position = Vector3.new(0, 40, 0)");
        t.tick(120);
        let part = t.target(Some(0)).expect("streamed back in");
        assert!(t.doc(Some(0)).selection.is_empty());
        t.click(Some(0), VIEW.center());
        assert_eq!(t.outlined(Some(0)), [part]);
        t.ed().stop_play();
    }

    #[test]
    fn a_client_in_a_window_of_its_own_has_the_tools_too() {
        let mut t = Test::playing(2);
        t.popped = true;
        t.click(Some(1), VIEW.center());
        let w = &t.app.ed.game.play.as_ref().unwrap().client_windows[1];
        assert!(!w.on_root_window && !w.pending_input.ray_clicks.is_empty(), "the game's click");
        t.tick(1);

        t.ed().tool = Tool::Move;
        t.click(Some(1), VIEW.center());
        let part = t.target(Some(1)).unwrap();
        assert_eq!(t.doc(Some(1)).selection, [part]);
        assert_eq!(t.outlined(Some(1)), [part]);
        let w = &t.app.ed.game.play.as_ref().unwrap().client_windows[1];
        assert!(w.pending_input.ray_clicks.is_empty() && w.pending_input.buttons.is_empty(), "the tool's click");
        let (from, to) = t.x_arrow(Some(1));
        t.drag(Some(1), from, to);
        t.script_x_is_moved(Some(1), true);
        t.script_x_is_moved(Some(0), false);
        t.script_x_is_moved(None, false);

        let delete = Event::Key {
            key: egui::Key::Delete,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        t.view(Some(1), vec![delete]);
        t.tick(3);
        t.check(Some(1), "not workspace:FindFirstChild('Target')");
        t.check(Some(0), "workspace:FindFirstChild('Target')");
        t.ed().stop_play();
    }

    #[test]
    fn plugins_in_play_hear_the_selection_and_the_tool_of_their_datamodel() {
        crate::plugin_host::tests::temp_data();
        let _alone = PICKED_TOOL.write().unwrap_or_else(|e| e.into_inner());
        let source = r#"
            local Run, Selection = game:GetService("RunService"), game:GetService("Selection")
            if Run:IsEdit() then return end
            local side = if Run:IsServer() then "server" else "client"
            plugin.Deactivation:Connect(function() print(side, "deactivated") end)
            Selection.SelectionChanged:Connect(function()
                local picked = Selection:Get()
                print(side, "selected", #picked, plugin:GetSelectedRibbonTool().Name)
                if #picked == 2 then
                    plugin:SelectRibbonTool(Enum.RibbonTool.Rotate, UDim2.new())
                end
            end)
            plugin:Activate(false)
        "#;
        let mut t = Test::playing_with(1, None, |ed| {
            let mut dom = rbx_dom_weak::WeakDom::new(InstanceBuilder::new("DataModel"));
            let root = dom.root_ref();
            dom.insert(root, InstanceBuilder::new("Script").with_property("Source", source.to_string()));
            ed.plugins
                .load(crate::plugin_host::PluginSource::Tree {
                    name: "user_tools.rbxmx".into(),
                    asset_id: None,
                    dom: std::sync::Arc::new(dom),
                })
                .unwrap();
            ed.plugins.tick(&mut ed.game.doc, 1.0 / 60.0, true, false);
        });
        let heard = |t: &Test, line: &str| t.app.ed.game.log.iter().filter(|l| l.text.contains(line)).count();
        // Selects `refs` afresh until `done`: the ribbon tool plugins read is
        // one for the process, and tests running beside this one set it too.
        let picks = |t: &mut Test, client: Option<usize>, refs: Vec<Ref>, done: &dyn Fn(&Test) -> bool| {
            (0..30).any(|_| {
                t.select(client, Vec::new());
                t.tick(1);
                t.ed().edit_tools.as_mut().unwrap().reported = None;
                t.view(client, Vec::new());
                t.select(client, refs.clone());
                t.tick(1);
                t.view(client, Vec::new());
                done(t)
            })
        };
        let (server, client) = (t.target(None).unwrap(), t.target(Some(0)).unwrap());

        assert!(picks(&mut t, Some(0), vec![client], &|t| heard(t, "client selected 1 None") > 0));
        assert_eq!(heard(&t, "server selected"), 0);

        t.ed().tool = Tool::Move;
        t.view(Some(0), Vec::new());
        t.tick(3);
        assert_eq!(heard(&t, "server deactivated"), 1);
        assert_eq!(heard(&t, "client deactivated"), 1);
        let client_heard = heard(&t, "client selected 1");
        assert!(picks(&mut t, None, vec![server], &|t| heard(t, "server selected 1 Move") > 0));
        assert_eq!(heard(&t, "client selected 1"), client_heard);

        // The client's copy picks a ribbon tool itself.
        let workspace = t.doc(Some(0)).workspace().unwrap();
        assert!(picks(&mut t, Some(0), vec![client, workspace], &|t| t.app.ed.tool == Tool::Rotate));
        t.ed().tool = Tool::None;
        t.ed().stop_play();
        assert_ne!(t.app.ed.tool, Tool::Rotate, "Edit's tool is back");
    }

    #[test]
    fn clicks_reach_the_game_only_without_a_tool() {
        let mut t = Test::playing(1);
        let made = t.ed().game.run_luau_client(
            0,
            "local gui = Instance.new('ScreenGui') \
             local b = Instance.new('TextButton') \
             b.Size = UDim2.fromOffset(120, 80) b.Parent = gui \
             gui.Parent = game.Players.LocalPlayer.PlayerGui",
        );
        assert_eq!(made, None);
        t.tick(4);
        let on_button = pos2(40.0, 80.0);
        let pressed_gui = |w: &ClientWindowState| {
            w.pending_gui_events.iter().any(|e| {
                matches!(e, rustudio_engine::gui::GuiEvent::Fire(_, name, _) if name.starts_with("MouseButton1"))
            })
        };
        for tool in [Tool::None, Tool::Select, Tool::Move] {
            t.ed().tool = tool;
            t.view(Some(0), Vec::new());
            t.tick(1);
            t.click(Some(0), VIEW.center());
            t.click(Some(0), on_button);
            let games = tool == Tool::None;
            let w = &t.app.ed.game.play.as_ref().unwrap().client_windows[0];
            assert_eq!(!w.pending_input.ray_clicks.is_empty(), games, "{tool:?}: ClickDetectors");
            assert_eq!(w.pending_input.buttons.iter().any(|&(b, _)| b == 1), games, "{tool:?}: Tools, Mouse");
            assert_eq!(w.pending_uis_mouse.iter().any(|&(b, ..)| b == 1), games, "{tool:?}: UserInputService");
            assert_eq!(pressed_gui(w), games, "{tool:?}: GuiButtons");

            // The right button turns the game's camera either way.
            t.tick(1);
            t.view(Some(0), vec![Event::PointerMoved(VIEW.center())]);
            t.view(Some(0), vec![button(VIEW.center(), PointerButton::Secondary, true)]);
            let w = &t.app.ed.game.play.as_ref().unwrap().client_windows[0];
            assert!(w.pending_uis_mouse.iter().any(|&(b, down, _)| b == 2 && down), "{tool:?}: right button");
            t.view(Some(0), vec![button(VIEW.center(), PointerButton::Secondary, false)]);
            t.tick(1);
        }
        t.ed().stop_play();
    }

    #[test]
    fn undoing_a_client_property_override_fires_changed() {
        let mut t = Test::playing(1);
        let client = t.target(Some(0)).unwrap();
        t.select(Some(0), vec![client]);
        t.view(Some(0), Vec::new());
        t.front(Some(0));
        assert_eq!(t.ed().game.run_luau_client(0, r#"
            local part = workspace.Target
            part:GetPropertyChangedSignal("Locked"):Connect(function()
                part:SetAttribute("ObservedLocked", part.Locked)
            end)
        "#), None);
        t.act("lock");
        t.check(Some(0), "workspace.Target.Locked");
        t.check(Some(0), "workspace.Target:GetAttribute('ObservedLocked') == true");
        t.act("undo");
        t.check(Some(0), "not workspace.Target.Locked");
        t.check(Some(0), "workspace.Target:GetAttribute('ObservedLocked') == false");
        t.ed().stop_play();
    }
}
