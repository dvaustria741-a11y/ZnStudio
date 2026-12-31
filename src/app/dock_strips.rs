//! Desktop UI on touch screens. Reserve the three edges before laying out
//! the dock so neither the scene nor the panel contents sit under a button.
use super::{native_tab_enabled, RustudioApp, Tab};
use crate::panels::Spot;
use egui::{pos2, vec2, Align2, FontId, Rect, Sense, Ui};
use egui_dock::{Node, NodeIndex, Tree};
use rustudio_engine::{theme, ti};

/// The split separating a panel from the document group determines its edge.
/// A vertical split *inside* a sidebar still belongs to that same sidebar.
fn edge(tree: &Tree<Tab>, mut panel: NodeIndex, mut doc: NodeIndex) -> Spot {
    if panel == doc {
        return Spot::Center;
    }
    while panel.level() > doc.level() {
        panel = panel.parent().unwrap();
    }
    while doc.level() > panel.level() {
        doc = doc.parent().unwrap();
    }
    while panel.parent() != doc.parent() {
        panel = panel.parent().unwrap();
        doc = doc.parent().unwrap();
    }
    match &tree[panel.parent().unwrap()] {
        Node::Horizontal(_) if panel.is_left() => Spot::Left,
        Node::Horizontal(_) => Spot::Right,
        _ => Spot::Bottom,
    }
}

fn glyph(tab: Tab) -> &'static str {
    match tab {
        Tab::Toolbox => "tools",
        Tab::TerrainEditor => "mountain",
        Tab::Explorer => "list-tree",
        Tab::Properties => "list-details",
        Tab::Output => "terminal-2",
        Tab::AssetManager => "folders",
        Tab::Drafts => "file-pencil",
        Tab::Assistant => "sparkles",
        Tab::Generator => "palette",
        Tab::FileSync => "folder-code",
        Tab::Bytecode => "file-code",
        Tab::ReShade => "color-filter",
        Tab::AvatarSettings => "user-cog",
        Tab::ControllerEmulator => "device-gamepad-2",
        Tab::Profiler => "chart-bar",
        _ => "puzzle",
    }
}

const RAIL: f32 = 22.0;
const FOOT: f32 = 18.0;
const SIDE_GAP: f32 = 10.0;

struct Button {
    tab: Tab,
    title: String,
    active: bool,
    length: f32,
}

// Place strip buttons sequentially in fixed order so opening or closing a
// panel never jumps or swaps other buttons on the rail.
fn positions(buttons: &[Button], gap: f32) -> Vec<(usize, f32)> {
    let mut placed = Vec::with_capacity(buttons.len());
    let mut offset = 0.0;
    for (i, b) in buttons.iter().enumerate() {
        placed.push((i, offset));
        offset += b.length + gap;
    }
    placed
}

/// True when two tabs on the same side are explicitly stacked vertically
/// (e.g. Explorer above Properties) rather than competing for the same slot.
fn vertical_pair(a: Tab, b: Tab) -> bool {
    if a == b {
        return true;
    }
    let (ak, bk) = (a.key(), b.key());
    let stacks_with = |src: &str, dst: &str| {
        crate::panels::placement(src).near.iter().any(|n| {
            matches!(
                n,
                crate::panels::Near::Above(k, _) | crate::panels::Near::Below(k, _) if *k == dst
            )
        })
    };
    stacks_with(ak, bk) || stacks_with(bk, ak)
}

fn strip_button(
    ui: &mut Ui,
    button: &Button,
    bottom: bool,
    style: &egui_dock::Style,
) -> egui::Response {
    let size = if bottom {
        vec2(button.length, FOOT)
    } else {
        vec2(RAIL, button.length)
    };
    let (r, response) = ui.allocate_exact_size(size, Sense::click());
    let state = if button.active {
        &style.tab.active
    } else if response.hovered() || response.is_pointer_button_down_on() {
        &style.tab.hovered
    } else {
        &style.tab.inactive
    };
    let p = ui.painter();
    p.rect_filled(r, 0.0, state.bg_fill);
    if bottom {
        p.text(
            r.left_center() + vec2(25.0, 0.0),
            Align2::LEFT_CENTER,
            &button.title,
            FontId::proportional(11.5),
            state.text_color,
        );
        p.vline(
            r.right() - 0.5,
            r.y_range(),
            (1.0, style.tab_bar.hline_color),
        );
    }
    let icon = if bottom {
        Rect::from_center_size(r.left_center() + vec2(14.0, 0.0), vec2(14.0, 14.0))
    } else {
        Rect::from_center_size(r.center(), vec2(16.0, 16.0))
    };
    ti::paint(p, icon, glyph(button.tab), state.text_color);
    response
}

fn remember_edges(strips: &mut Vec<(Tab, Spot)>, tree: &Tree<Tab>, doc: NodeIndex) {
    // Keep the last edge while a panel is collapsed. Re-evaluate it
    // whenever the user rearranges the real desktop dock.
    for (i, node) in tree.iter().enumerate() {
        let Some(leaf) = node.get_leaf() else {
            continue;
        };
        let spot = edge(tree, NodeIndex(i), doc);
        for &tab in leaf.tabs() {
            if matches!(tab, Tab::Viewport | Tab::Script(_) | Tab::PlayClient(_)) {
                continue;
            }
            if let Some(entry) = strips.iter_mut().find(|(t, _)| *t == tab) {
                entry.1 = spot;
            } else if spot != Spot::Center {
                strips.push((tab, spot));
            }
        }
    }
}

impl RustudioApp {
    pub(super) fn reserve_dock_strips(&mut self, bounds: Rect) -> Rect {
        let Some((doc, _)) = self.dock.find_main_surface_tab(&Tab::Viewport) else {
            return bounds;
        };
        if bounds.width() < 140.0 || bounds.height() < 64.0 {
            return bounds;
        }
        let tree = self.dock.main_surface();
        let mut strips = std::mem::take(&mut self.ed.ui.space.strips);
        strips.retain(|(tab, _)| match tab {
            Tab::Plugin(n) => {
                self.ed.ui.space.collapsed_widgets.contains(n)
                    || self.dock.find_main_surface_tab(tab).is_some()
            }
            _ => true,
        });
        if strips.is_empty() {
            for tab in [
                Tab::Toolbox,
                Tab::TerrainEditor,
                Tab::Explorer,
                Tab::Properties,
                Tab::Output,
                Tab::AssetManager,
            ] {
                strips.push((tab, crate::panels::placement(tab.key()).spot));
            }
            // Saved topology includes panels that were collapsed at shutdown.
            if let Some(crate::panels::Home::Topology(json)) = self.panels.homes.get("__topology") {
                if let Ok(saved) = serde_json::from_str::<
                    egui_dock::DockState<crate::layout_store::SavedTab>,
                >(json)
                {
                    let dock = saved.filter_map_tabs(|t| t.to_tab());
                    if let Some((doc, _)) = dock.find_main_surface_tab(&Tab::Viewport) {
                        remember_edges(&mut strips, dock.main_surface(), doc);
                    }
                }
            }
        }
        remember_edges(&mut strips, tree, doc);
        self.ed.ui.space.strips = strips;
        self.heal_competing_touch_panels();
        let mut content = bounds;
        for side in [Spot::Left, Spot::Right, Spot::Bottom] {
            if self.strip_tabs(side).next().is_some() {
                match side {
                    Spot::Left => content.min.x += RAIL,
                    Spot::Right => content.max.x -= RAIL,
                    _ => content.max.y -= FOOT,
                }
            }
        }
        content
    }

    fn strip_tabs(&self, side: Spot) -> impl Iterator<Item = Tab> + '_ {
        self.ed
            .ui
            .space
            .strips
            .iter()
            .filter_map(move |&(tab, spot)| {
                (spot == side
                    && native_tab_enabled(tab, &self.ed)
                    && !self.ed.ui.floating_tabs.contains(&tab)
                    && !self
                        .ed
                        .ui
                        .popped
                        .iter()
                        .any(|(_, tabs)| tabs.contains(&tab)))
                .then_some(tab)
            })
    }

    /// On touch desktop, switches competing panels registered on the same side
    /// (e.g. Toolbox ↔ Terrain Editor on Left, Output ↔ Assets on Bottom) in
    /// place instead of showing both side-by-side or competing for tab space.
    /// Returns `true` if `tab` was placed/activated in place.
    pub(super) fn switch_touch_side_panel(&mut self, tab: Tab) -> bool {
        let p = crate::panels::placement(tab.key());
        if p.floats || !matches!(p.spot, Spot::Left | Spot::Right | Spot::Bottom) {
            return false;
        }
        let side = self
            .ed
            .ui
            .space
            .strips
            .iter()
            .find(|(t, _)| *t == tab)
            .map(|(_, s)| *s)
            .unwrap_or(p.spot);
        if !matches!(side, Spot::Left | Spot::Right | Spot::Bottom) {
            return false;
        }
        let Some((doc, _)) = self.dock.find_main_surface_tab(&Tab::Viewport) else {
            return false;
        };
        let tree = self.dock.main_surface();
        let mut competitors: Vec<Tab> = Vec::new();
        let mut host: Option<NodeIndex> = None;
        for (i, node) in tree.iter().enumerate() {
            let Some(leaf) = node.get_leaf() else { continue };
            if edge(tree, NodeIndex(i), doc) != side {
                continue;
            }
            for &other in leaf.tabs() {
                if other == tab || matches!(other, Tab::Viewport | Tab::Script(_) | Tab::PlayClient(_)) {
                    continue;
                }
                if !vertical_pair(tab, other) {
                    if host.is_none() {
                        host = Some(NodeIndex(i));
                    }
                    competitors.push(other);
                }
            }
        }
        if competitors.is_empty() {
            return false;
        }
        let already = self.dock.find_main_surface_tab(&tab);
        if already.is_none() {
            if let Some(n) = host {
                let tree = self.dock.main_surface_mut();
                tree.set_focused_node(n);
                tree.push_to_focused_leaf(tab);
            }
        }
        for other in competitors {
            if let Tab::Plugin(n) = other {
                if !self.ed.ui.space.collapsed_widgets.contains(&n) {
                    self.ed.ui.space.collapsed_widgets.push(n);
                }
            }
            self.panels.take(&mut self.dock, &other);
        }
        if let Some(at) = self.dock.find_main_surface_tab(&tab) {
            let _ = self.dock.set_active_tab(egui_dock::TabPath {
                surface: egui_dock::SurfaceIndex::main(),
                node: at.0,
                tab: at.1,
            });
            return true;
        }
        false
    }

    /// Heals any already-saved touch-desktop layout that has two competing
    /// same-spot panels open simultaneously (e.g. Terrain Editor and Toolbox
    /// split side-by-side on Left), keeping one per non-paired slot.
    fn heal_competing_touch_panels(&mut self) {
        let Some((doc, _)) = self.dock.find_main_surface_tab(&Tab::Viewport) else {
            return;
        };
        let mut to_close: Vec<Tab> = Vec::new();
        let tree = self.dock.main_surface();
        for side in [Spot::Left, Spot::Right, Spot::Bottom] {
            let mut kept: Vec<Tab> = Vec::new();
            for (i, node) in tree.iter().enumerate() {
                let Some(leaf) = node.get_leaf() else { continue };
                if edge(tree, NodeIndex(i), doc) != side {
                    continue;
                }
                // Check the leaf's active tab first so it wins over inactive tabs.
                let active = leaf.tabs().get(leaf.active.0).copied();
                for other in active.into_iter().chain(leaf.tabs().iter().copied()) {
                    if matches!(other, Tab::Viewport | Tab::Script(_) | Tab::PlayClient(_))
                        || kept.contains(&other)
                        || to_close.contains(&other)
                    {
                        continue;
                    }
                    if kept.iter().any(|&k| !vertical_pair(k, other)) {
                        to_close.push(other);
                    } else {
                        kept.push(other);
                    }
                }
            }
        }
        for tab in to_close {
            if let Tab::Plugin(n) = tab {
                if !self.ed.ui.space.collapsed_widgets.contains(&n) {
                    self.ed.ui.space.collapsed_widgets.push(n);
                }
            }
            self.panels.take(&mut self.dock, &tab);
        }
    }

    // Paint the fixed edge rails and bottom strip for touch desktop.
    pub(super) fn paint_dock_strips(
        &mut self,
        ui: &mut Ui,
        content: Rect,
        style: &egui_dock::Style,
    ) {
        let bounds = ui.max_rect();
        let tree = self.dock.main_surface();
        if self.dock.find_main_surface_tab(&Tab::Viewport).is_none() {
            return;
        }
        let mut request = None;
        for side in [Spot::Left, Spot::Right, Spot::Bottom] {
            let bottom = side == Spot::Bottom;
            let strip = match side {
                Spot::Left => Rect::from_min_max(bounds.min, content.left_bottom()),
                Spot::Right => {
                    Rect::from_min_max(content.right_top(), pos2(bounds.right(), content.bottom()))
                }
                _ => Rect::from_min_max(
                    content.left_bottom(),
                    pos2(content.right(), bounds.bottom()),
                ),
            };
            if !strip.is_positive() {
                continue;
            }
            let mut buttons = Vec::new();
            for tab in self.strip_tabs(side) {
                let title = match tab {
                    Tab::Plugin(n) => self.ed.plugin_widget_title(n),
                    Tab::Addon(id) => self.ed.addon_panel_title(id),
                    Tab::AssetManager => "Assets".into(),
                    _ => tab.title().to_owned(),
                };
                let length = if bottom {
                    ui.painter()
                        .layout_no_wrap(title.clone(), FontId::proportional(11.5), theme::text())
                        .size()
                        .x
                        .ceil()
                        + 34.0
                } else {
                    style.tab_bar.height.max(24.0)
                };
                let active = self
                    .dock
                    .find_main_surface_tab(&tab)
                    .and_then(|(n, i)| tree[n].get_leaf().map(|leaf| leaf.active == i))
                    .unwrap_or(false);
                buttons.push(Button {
                    tab,
                    title,
                    active,
                    length,
                });
            }
            let slots = positions(&buttons, if bottom { 0.0 } else { SIDE_GAP });
            let mut bar = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt(("strip", side as u8))
                    .max_rect(strip),
            );
            bar.set_clip_rect(strip);
            bar.painter().rect_filled(strip, 0.0, style.tab_bar.bg_fill);
            bar.spacing_mut().item_spacing = egui::Vec2::ZERO;
            egui::ScrollArea::new([bottom, !bottom])
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(&mut bar, |ui| {
                    let layout = if bottom {
                        egui::Layout::left_to_right(egui::Align::Min)
                    } else {
                        egui::Layout::top_down(egui::Align::Min)
                    };
                    ui.with_layout(layout, |ui| {
                        let mut cursor = 0.0;
                        for (index, offset) in slots {
                            let b = &buttons[index];
                            ui.add_space(offset - cursor);
                            let response = ui
                                .push_id(b.tab.key(), |ui| strip_button(ui, b, bottom, style))
                                .inner;
                            if response.on_hover_text(&b.title).clicked() {
                                request = Some((b.tab, Some(!b.active)));
                            }
                            cursor = offset + b.length;
                        }
                    });
                });
        }
        if let Some((Tab::Plugin(n), Some(false))) = request {
            self.ed.ui.space.collapsed_widgets.push(n);
        }
        self.ed.ui.panel_requests.extend(request);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_dock::DockState;

    #[test]
    fn strip_buttons_keep_fixed_positions_when_toggled() {
        let button = |tab, active: bool, length| Button {
            tab,
            title: tab.title().into(),
            active,
            length,
        };
        let open = [
            button(Tab::Explorer, true, 24.0),
            button(Tab::Properties, true, 24.0),
        ];
        let closed = [
            button(Tab::Explorer, true, 24.0),
            button(Tab::Properties, false, 24.0),
        ];
        let explorer_closed = [
            button(Tab::Explorer, false, 24.0),
            button(Tab::Properties, true, 24.0),
        ];
        assert_eq!(positions(&open, SIDE_GAP), [(0, 0.0), (1, 34.0)]);
        assert_eq!(positions(&closed, SIDE_GAP), [(0, 0.0), (1, 34.0)]);
        assert_eq!(positions(&explorer_closed, SIDE_GAP), [(0, 0.0), (1, 34.0)]);
        let bottom = [
            button(Tab::Output, false, 70.0),
            button(Tab::AssetManager, true, 64.0),
        ];
        assert_eq!(positions(&bottom, 0.0), [(0, 0.0), (1, 70.0)]);
    }

    #[test]
    fn touch_desktop_switches_same_spot_panels_and_keeps_vertical_pairs() {
        let _mode =
            rustudio_core::rustudio_settings::override_ui_mode_for_thread(Some(false), Some(true));
        let ctx = egui::Context::default();
        let mut app = RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        // Open Toolbox on Left, then switch to Terrain Editor on the same spot:
        // Toolbox must switch cleanly to Terrain Editor instead of showing both.
        if app.dock.find_main_surface_tab(&Tab::Toolbox).is_none() {
            crate::panels::place(&mut app.dock, Tab::Toolbox, &app.panels.homes);
        }
        assert!(app.dock.find_main_surface_tab(&Tab::Toolbox).is_some());
        assert!(app.switch_touch_side_panel(Tab::TerrainEditor));
        assert!(app.dock.find_main_surface_tab(&Tab::TerrainEditor).is_some());
        assert!(app.dock.find_main_surface_tab(&Tab::Toolbox).is_none());
        // Switching back to Toolbox replaces Terrain Editor in place.
        assert!(app.switch_touch_side_panel(Tab::Toolbox));
        assert!(app.dock.find_main_surface_tab(&Tab::Toolbox).is_some());
        assert!(app.dock.find_main_surface_tab(&Tab::TerrainEditor).is_none());
        // Explorer and Properties are a vertical pair on Right and stay open together.
        if app.dock.find_main_surface_tab(&Tab::Explorer).is_none() {
            crate::panels::place(&mut app.dock, Tab::Explorer, &app.panels.homes);
        }
        if app.dock.find_main_surface_tab(&Tab::Properties).is_none() {
            crate::panels::place(&mut app.dock, Tab::Properties, &app.panels.homes);
        }
        assert!(app.dock.find_main_surface_tab(&Tab::Explorer).is_some());
        assert!(app.dock.find_main_surface_tab(&Tab::Properties).is_some());
        assert!(!app.switch_touch_side_panel(Tab::Properties));
        assert!(app.dock.find_main_surface_tab(&Tab::Explorer).is_some());
        assert!(app.dock.find_main_surface_tab(&Tab::Properties).is_some());
        // Healing a saved broken layout with Terrain + Toolbox open simultaneously
        // on Left removes the duplicate so they never compete for space.
        let (vp, _) = app.dock.find_main_surface_tab(&Tab::Viewport).unwrap();
        let _ = app
            .dock
            .main_surface_mut()
            .split_left(vp, 0.2, vec![Tab::TerrainEditor]);
        assert!(app.dock.find_main_surface_tab(&Tab::Toolbox).is_some());
        assert!(app.dock.find_main_surface_tab(&Tab::TerrainEditor).is_some());
        app.heal_competing_touch_panels();
        let left_count = usize::from(app.dock.find_main_surface_tab(&Tab::Toolbox).is_some())
            + usize::from(app.dock.find_main_surface_tab(&Tab::TerrainEditor).is_some());
        assert_eq!(left_count, 1);
    }

    #[test]
    fn nested_panels_follow_the_document_split() {
        let mut dock = DockState::new(vec![Tab::Viewport]);
        let tree = dock.main_surface_mut();
        let [doc, left] = tree.split_left(NodeIndex::root(), 0.7, vec![Tab::Explorer]);
        let [explorer, props] = tree.split_below(left, 0.5, vec![Tab::Properties]);
        let [doc, output] = tree.split_below(doc, 0.7, vec![Tab::Output]);
        let [doc, tools] = tree.split_right(doc, 0.7, vec![Tab::Toolbox]);
        assert_eq!(edge(tree, doc, doc), Spot::Center);
        assert_eq!(edge(tree, explorer, doc), Spot::Left);
        assert_eq!(edge(tree, props, doc), Spot::Left);
        assert_eq!(edge(tree, tools, doc), Spot::Right);
        assert_eq!(edge(tree, output, doc), Spot::Bottom);
    }

    #[test]
    fn touch_desktop_reserves_edges_and_shows_history_and_captions() {
        let _mode =
            rustudio_core::rustudio_settings::override_ui_mode_for_thread(Some(false), Some(true));
        let ctx = egui::Context::default();
        let mut app = RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        app.ed.ui.space.compact = true;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            egui::Panel::top("testbar").show(ui, |ui| app.ed.studio_top_row(ui));
            egui::Panel::top("toolbar").show(ui, |ui| app.ed.studio_ribbon(ui));
            egui::CentralPanel::default().show(ui, |ui| {
                let outer = ui.max_rect();
                let inner = app.reserve_dock_strips(outer);
                assert!(inner.right() < outer.right());
                assert_eq!(inner.bottom(), outer.bottom() - FOOT);
                assert_eq!(outer.top(), inner.top());
            });
        });
        out.textures_delta.clear();
        assert!(app.ed.ui_rects["test.undo"].right() <= app.ed.ui_rects["test.redo"].left());
        assert!(!app.ed.ui_rects.contains_key("test.fly_pad"));
        assert!(!app.ed.ui_rects.contains_key("test.device_simulator"));
        assert_eq!(app.ed.hud.ribbon_rect.unwrap().height(), 38.0);
    }

    #[test]
    fn touch_side_panel_switch_keeps_the_shared_edge_size() {
        let _mode =
            rustudio_core::rustudio_settings::override_ui_mode_for_thread(Some(false), Some(true));
        let ctx = egui::Context::default();
        let mut app = RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        // Start with Viewport + AssetManager docked on the Right.
        app.dock = DockState::new(vec![Tab::Viewport]);
        app.dock
            .main_surface_mut()
            .split_right(NodeIndex::root(), 0.52, vec![Tab::AssetManager]);
        app.ed.ui.space.strips = vec![
            (Tab::Explorer, Spot::Right),
            (Tab::Properties, Spot::Right),
            (Tab::AssetManager, Spot::Right),
        ];
        app.dock_size_tracker.refresh(&app.dock);
        // Simulate first-frame seeding / user resizing AssetManager to 0.48 width.
        app.panels.set_size(Spot::Right, 0.48);

        assert!(app.switch_touch_side_panel(Tab::Properties));
        let (spot, props_frac) =
            crate::panels::measure_panel_edge_size(&app.dock, Tab::Properties).unwrap();
        assert_eq!(spot, Spot::Right);
        assert!((props_frac - 0.48).abs() < 1e-3);
        app.dock_size_tracker.refresh(&app.dock);

        // Simulate user resizing Properties to 0.31 width.
        if let Node::Horizontal(s) = &mut app.dock.main_surface_mut()[NodeIndex::root()] {
            s.fraction = 1.0 - 0.31;
        }
        assert!(app.dock_size_tracker.sync_after_dock_ui(&app.dock, &mut app.panels, true));
        assert_eq!(app.panels.saved_size(Tab::Properties, Spot::Right), Some(0.31));

        assert!(app.switch_touch_side_panel(Tab::AssetManager));
        let (_, am_frac) =
            crate::panels::measure_panel_edge_size(&app.dock, Tab::AssetManager).unwrap();
        assert!((am_frac - 0.31).abs() < 1e-3);

        assert!(app.switch_touch_side_panel(Tab::Properties));
        let (_, props_frac2) =
            crate::panels::measure_panel_edge_size(&app.dock, Tab::Properties).unwrap();
        assert!(
            (props_frac2 - 0.31).abs() < 1e-3,
            "Properties should restore 0.31, got {props_frac2}"
        );
    }
}
