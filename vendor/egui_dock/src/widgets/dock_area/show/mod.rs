use duplicate::duplicate;
use egui::{
    Context, CornerRadius, CursorIcon, EventFilter, Key, Pos2, Rect, Sense, StrokeKind, Ui, Vec2,
};
use paste::paste;

use super::{drag_and_drop::TreeComponent, state::State, tab_removal::TabRemoval};
use crate::NodePath;
use crate::dock_area::tab_removal::ForcedRemoval;
use crate::tab_viewer::OnCloseResponse;
use crate::{
    AllowedSplits, DockArea, Node, NodeIndex, OverlayType, Style, SurfaceIndex, TabDestination,
    TabViewer,
    utils::{expand_to_pixel, fade_dock_style, map_to_pixel},
};

mod leaf;
mod main_surface;
mod window_surface;

/// Shared `egui` context temp-data key storing `(pass_nr, Vec<Rect>)` of all
/// dock separator interactive rects (full strip + touch grab notch) for the
/// current pass, populated before leaf tabs render.
pub const SEPARATOR_HIT_RECTS_ID: &str = "egui_dock_separator_hit_rects";

/// Shared `egui` context temp-data key storing `(pass_nr, cur_drag, prev_drag)`
/// indicating whether any dock separator is actively being dragged.
pub const SEPARATOR_DRAG_STATE_ID: &str = "egui_dock_separator_drag_state";

const TOUCH_NOTCH_HALF_W: f32 = 16.0;
const TOUCH_NOTCH_HALF_LEN: f32 = 26.0;

/// Returns all dock separator interactive hit rectangles (including touch grab
/// notches) laid out during the current `egui` pass.
pub fn separator_hit_rects(ctx: &Context) -> Vec<Rect> {
    let pass_nr = ctx.cumulative_pass_nr();
    ctx.data(|d| {
        d.get_temp::<(u64, Vec<Rect>)>(egui::Id::new(SEPARATOR_HIT_RECTS_ID))
            .filter(|(p, _)| *p == pass_nr)
            .map(|(_, rects)| rects)
            .unwrap_or_default()
    })
}

/// Returns `true` if `pos` falls inside any dock separator hit strip or touch
/// grab notch laid out during the current `egui` pass.
pub fn point_hits_separator(ctx: &Context, pos: Pos2) -> bool {
    let pass_nr = ctx.cumulative_pass_nr();
    ctx.data(|d| {
        d.get_temp::<(u64, Vec<Rect>)>(egui::Id::new(SEPARATOR_HIT_RECTS_ID))
            .is_some_and(|(p, rects)| p == pass_nr && rects.iter().any(|r| r.contains(pos)))
    })
}

/// Returns `true` if any dock separator is currently being dragged (or was
/// being dragged on the immediately preceding pass).
pub fn is_dragging_separator(ctx: &Context) -> bool {
    let pass_nr = ctx.cumulative_pass_nr();
    ctx.data(|d| {
        d.get_temp::<(u64, bool, bool)>(egui::Id::new(SEPARATOR_DRAG_STATE_ID))
            .is_some_and(|(p, cur, prev)| p == pass_nr && (cur || prev))
    })
}

fn separator_hit_geometry(
    rect: Rect,
    fraction: f32,
    is_horizontal: bool,
    style: &Style,
) -> (Rect, Rect, Option<Rect>) {
    let mut separator = rect;
    if is_horizontal {
        let midpoint = rect.min.x + rect.width() * fraction;
        separator.min.x = midpoint - style.separator.width * 0.5;
        separator.max.x = midpoint + style.separator.width * 0.5;
        let interact_rect =
            separator.expand2(Vec2::new(style.separator.extra_interact_width / 2.0, 0.0));
        let notch_rect = if style.separator.extra_interact_width > 0.0 {
            let center = separator.center();
            let half_len = TOUCH_NOTCH_HALF_LEN.min(separator.height() * 0.5);
            let nr = Rect::from_min_max(
                Pos2::new(center.x - TOUCH_NOTCH_HALF_W, center.y - half_len),
                Pos2::new(center.x + TOUCH_NOTCH_HALF_W, center.y + half_len),
            );
            nr.is_positive().then_some(nr)
        } else {
            None
        };
        (separator, interact_rect, notch_rect)
    } else {
        let midpoint = rect.min.y + rect.height() * fraction;
        separator.min.y = midpoint - style.separator.width * 0.5;
        separator.max.y = midpoint + style.separator.width * 0.5;
        let interact_rect =
            separator.expand2(Vec2::new(0.0, style.separator.extra_interact_width / 2.0));
        let notch_rect = if style.separator.extra_interact_width > 0.0 {
            let center = separator.center();
            let half_len = TOUCH_NOTCH_HALF_LEN.min(separator.width() * 0.5);
            let nr = Rect::from_min_max(
                Pos2::new(center.x - half_len, center.y - TOUCH_NOTCH_HALF_W),
                Pos2::new(center.x + half_len, center.y + TOUCH_NOTCH_HALF_W),
            );
            nr.is_positive().then_some(nr)
        } else {
            None
        };
        (separator, interact_rect, notch_rect)
    }
}

fn axis_bounds(rect: Rect, is_horizontal: bool) -> (f32, f32) {
    if is_horizontal {
        (rect.min.x, rect.max.x)
    } else {
        (rect.min.y, rect.max.y)
    }
}

fn is_same_axis_active_split<Tab>(
    tree: &crate::Tree<Tab>,
    node: NodeIndex,
    is_horizontal: bool,
) -> bool {
    if is_horizontal {
        tree[node].is_horizontal()
    } else {
        tree[node].is_vertical()
            && !tree[node.left()].is_collapsed()
            && !tree[node.right()].is_collapsed()
    }
}

fn same_axis_leaf_count<Tab>(
    tree: &crate::Tree<Tab>,
    node: NodeIndex,
    is_horizontal: bool,
) -> usize {
    if is_same_axis_active_split(tree, node, is_horizontal) {
        same_axis_leaf_count(tree, node.left(), is_horizontal)
            + same_axis_leaf_count(tree, node.right(), is_horizontal)
    } else {
        1
    }
}

fn min_same_axis_extent<Tab>(
    tree: &crate::Tree<Tab>,
    node: NodeIndex,
    is_horizontal: bool,
    sep_w: f32,
    min_leaf: f32,
) -> f32 {
    if is_same_axis_active_split(tree, node, is_horizontal) {
        min_same_axis_extent(tree, node.left(), is_horizontal, sep_w, min_leaf)
            + sep_w
            + min_same_axis_extent(tree, node.right(), is_horizontal, sep_w, min_leaf)
    } else {
        let cur = tree[node].rect().map_or(min_leaf, |r| {
            let (a, b) = axis_bounds(r, is_horizontal);
            (b - a).max(0.0)
        });
        min_leaf.min(cur)
    }
}

fn adjust_same_axis_subtree<Tab>(
    tree: &mut crate::Tree<Tab>,
    node: NodeIndex,
    new_min: f32,
    new_max: f32,
    is_horizontal: bool,
    sep_w: f32,
    min_leaf: f32,
    pixels_per_point: f32,
) {
    if !is_same_axis_active_split(tree, node, is_horizontal) {
        return;
    }
    let (old_rect, old_fraction) = match &tree[node] {
        Node::Horizontal(s) | Node::Vertical(s) => (s.rect, s.fraction),
        _ => return,
    };
    let (old_min, old_max) = axis_bounds(old_rect, is_horizontal);
    let old_range = old_max - old_min;
    let new_range = new_max - new_min;
    if old_range <= 0.0 || new_range <= 0.0 {
        return;
    }
    let old_mid = old_min + old_range * old_fraction;
    let left_idx = node.left();
    let right_idx = node.right();
    let left_min = min_same_axis_extent(tree, left_idx, is_horizontal, sep_w, min_leaf);
    let right_min = min_same_axis_extent(tree, right_idx, is_horizontal, sep_w, min_leaf);

    let sep_half = sep_w * 0.5;
    let low = new_min + left_min + sep_half;
    let high = new_max - right_min - sep_half;
    let target_mid = if low <= high {
        old_mid.clamp(low, high)
    } else {
        (new_min + new_max) * 0.5
    };
    let new_fraction = ((target_mid - new_min) / new_range).clamp(0.0, 1.0);
    if let Node::Horizontal(s) | Node::Vertical(s) = &mut tree[node] {
        s.fraction = new_fraction;
    }

    let old_left_max = map_to_pixel(old_mid - sep_half, pixels_per_point, f32::round);
    let new_left_max = map_to_pixel(target_mid - sep_half, pixels_per_point, f32::round);
    if (new_min - old_min).abs() > 1e-3 || (new_left_max - old_left_max).abs() > 1e-3 {
        adjust_same_axis_subtree(
            tree,
            left_idx,
            new_min,
            new_left_max,
            is_horizontal,
            sep_w,
            min_leaf,
            pixels_per_point,
        );
    }

    let old_right_min = map_to_pixel(old_mid + sep_half, pixels_per_point, f32::round);
    let new_right_min = map_to_pixel(target_mid + sep_half, pixels_per_point, f32::round);
    if (new_right_min - old_right_min).abs() > 1e-3 || (new_max - old_max).abs() > 1e-3 {
        adjust_same_axis_subtree(
            tree,
            right_idx,
            new_right_min,
            new_max,
            is_horizontal,
            sep_w,
            min_leaf,
            pixels_per_point,
        );
    }
}

/// Move a split's divider toward `target_mid` while keeping non-adjacent
/// same-orientation sibling dividers at their existing screen positions until
/// an adjacent pane reaches its minimum size.
pub fn resize_split_preserving_siblings<Tab>(
    tree: &mut crate::Tree<Tab>,
    node: NodeIndex,
    is_horizontal: bool,
    target_mid: f32,
    sep_w: f32,
    extra: f32,
    pixels_per_point: f32,
) {
    let (rect, old_fraction) = match &tree[node] {
        Node::Horizontal(s) | Node::Vertical(s) => (s.rect, s.fraction),
        _ => return,
    };
    let (rect_min, rect_max) = axis_bounds(rect, is_horizontal);
    let range = rect_max - rect_min;
    if range <= 0.0 {
        return;
    }
    let left_idx = node.left();
    let right_idx = node.right();
    let left_leaves = same_axis_leaf_count(tree, left_idx, is_horizontal);
    let right_leaves = same_axis_leaf_count(tree, right_idx, is_horizontal);
    let total_leaves = left_leaves + right_leaves;

    if total_leaves == 2 {
        let min_frac = (extra / range).min(1.0);
        let max_frac = 1.0 - min_frac;
        let (min_frac, max_frac) = (min_frac.min(max_frac), max_frac.max(min_frac));
        let new_fraction = ((target_mid - rect_min) / range).clamp(min_frac, max_frac);
        if let Node::Horizontal(s) | Node::Vertical(s) = &mut tree[node] {
            s.fraction = new_fraction;
        }
        return;
    }

    let sep_half = sep_w * 0.5;
    let avail = (range - (total_leaves.saturating_sub(1) as f32) * sep_w).max(0.0);
    let min_leaf = if (total_leaves as f32) * extra <= avail {
        extra
    } else {
        (avail / (total_leaves as f32 + 1.0)).min(extra)
    };
    let left_min = min_same_axis_extent(tree, left_idx, is_horizontal, sep_w, min_leaf);
    let right_min = min_same_axis_extent(tree, right_idx, is_horizontal, sep_w, min_leaf);

    let low = rect_min + left_min + sep_half;
    let high = rect_max - right_min - sep_half;
    let clamped_mid = if low <= high {
        target_mid.clamp(low, high)
    } else {
        rect_min + range * old_fraction
    };
    let new_fraction = ((clamped_mid - rect_min) / range).clamp(0.0, 1.0);
    if let Node::Horizontal(s) | Node::Vertical(s) = &mut tree[node] {
        s.fraction = new_fraction;
    }

    let new_left_max = map_to_pixel(clamped_mid - sep_half, pixels_per_point, f32::round);
    let new_right_min = map_to_pixel(clamped_mid + sep_half, pixels_per_point, f32::round);
    adjust_same_axis_subtree(
        tree,
        left_idx,
        rect_min,
        new_left_max,
        is_horizontal,
        sep_w,
        min_leaf,
        pixels_per_point,
    );
    adjust_same_axis_subtree(
        tree,
        right_idx,
        new_right_min,
        rect_max,
        is_horizontal,
        sep_w,
        min_leaf,
        pixels_per_point,
    );
}

impl<Tab> DockArea<'_, Tab> {
    /// Shows the docking hierarchy inside a [`Ui`].
    pub fn show_inside(mut self, ui: &mut Ui, tab_viewer: &mut impl TabViewer<Tab = Tab>) {
        self.style
            .get_or_insert(Style::from_egui(ui.style().as_ref()));
        self.window_bounds.get_or_insert(ui.ctx().content_rect());

        let pass_nr = ui.ctx().cumulative_pass_nr();
        ui.ctx().data_mut(|d| {
            let rects_id = egui::Id::new(SEPARATOR_HIT_RECTS_ID);
            let (stored_pass, rects) = d.get_temp_mut_or_default::<(u64, Vec<Rect>)>(rects_id);
            if *stored_pass != pass_nr {
                *stored_pass = pass_nr;
                rects.clear();
            }
            let drag_id = egui::Id::new(SEPARATOR_DRAG_STATE_ID);
            let (drag_pass, cur_drag, prev_drag) =
                d.get_temp_mut_or_default::<(u64, bool, bool)>(drag_id);
            if *drag_pass != pass_nr {
                *prev_drag = *cur_drag && (*drag_pass + 1 == pass_nr);
                *cur_drag = false;
                *drag_pass = pass_nr;
            }
        });

        let mut state = State::load(ui.ctx(), self.id);

        // Delay hover position one frame. On touch screens hover_pos() is None when any_released()
        if !ui.input(|i| i.pointer.any_released()) {
            state.last_hover_pos = ui.input(|i| i.pointer.hover_pos());
        }

        let (drag_data, hover_data) = ui.memory_mut(|mem| {
            (
                mem.data.remove_temp(self.id.with("drag_data")).flatten(),
                mem.data.remove_temp(self.id.with("hover_data")).flatten(),
            )
        });

        if let (Some(source), Some(hover)) = (drag_data, hover_data) {
            let style = self.style.as_ref().unwrap();
            state.set_drag_and_drop(source, hover, ui.ctx(), style);
            let tab_dst = self.show_drag_drop_overlay(ui, &mut state, tab_viewer);
            if ui.input(|i| i.pointer.primary_released())
                && let Some(destination) = tab_dst
                && !(state.floating_drag.is_some()
                    && matches!(destination, TabDestination::Window(_)))
            {
                let source = {
                    match state.dnd.as_ref().unwrap().drag.src {
                        TreeComponent::Tab(src) => src,
                        _ => todo!(
                            "collections of tabs, like nodes and surfaces can't be docked (yet)"
                        ),
                    }
                };
                let src_tab_count = self.dock_state[source.node_path()].tabs_count();
                self.dock_state.move_tab(source, destination);
                // unhide tab bar on the source leaf when a tab is dragged out
                if self.hidable_tab_bars
                    && let Ok(leaf) = self.dock_state.leaf_mut(source.node_path())
                    && leaf.tabs.len() < src_tab_count
                    && leaf.tab_bar_hidden
                {
                    leaf.tab_bar_hidden = false;
                }
            }
        }

        if ui.input(|i| i.pointer.primary_released()) {
            if let Some((surface, origin, pointer_origin)) = state.floating_drag
                && let Some(pointer) = ui.ctx().pointer_interact_pos().or(state.last_hover_pos)
                && self.dock_state.is_surface_valid(surface)
                && let Some(window) = self.dock_state.get_window_state_mut(surface)
            {
                window.set_position(origin + (pointer - pointer_origin));
            }
            state.reset_drag();
        } else if state.floating_drag.is_some() && !ui.input(|i| i.pointer.primary_down()) {
            state.floating_drag = None;
        }

        let style = self.style.as_ref().unwrap();
        let fade_surface = if style.overlay.surface_fade_opacity < 1.0 {
            self.hovered_window_surface(&mut state, style.overlay.feel.fade_hold_time, ui.ctx())
        } else {
            state.window_fade = None;
            None
        };
        let fade_style = {
            fade_surface.is_some().then(|| {
                let mut fade_style = style.clone();
                fade_dock_style(&mut fade_style, style.overlay.surface_fade_opacity);
                (fade_style, style.overlay.surface_fade_opacity)
            })
        };

        for &surface_index in self.dock_state.valid_surface_indices().iter() {
            self.show_surface_inside(
                surface_index,
                ui,
                tab_viewer,
                &mut state,
                fade_style.as_ref().map(|(style, factor)| {
                    (style, *factor, fade_surface.unwrap_or(SurfaceIndex::main()))
                }),
            );
        }

        for removal in self.to_remove.drain(..).rev() {
            match removal {
                TabRemoval::Tab(path, ForcedRemoval(is_forced)) => {
                    if is_forced {
                        self.dock_state.remove_tab(path);
                    } else {
                        let leaf = &mut self.dock_state.leaf_mut(path.node_path()).unwrap();
                        match tab_viewer.on_close(&mut leaf.tabs[path.tab.0]) {
                            OnCloseResponse::Close => {
                                self.dock_state.remove_tab(path);
                            }
                            OnCloseResponse::Focus => {
                                leaf.active = path.tab;
                                self.new_focused = Some(path.node_path());
                            }
                            OnCloseResponse::Ignore => {
                                // no-op
                            }
                        }
                    }
                }
                TabRemoval::Node(path) => {
                    let mut all_tabs_are_closable = true;
                    for tab in self.dock_state[path].iter_tabs_mut() {
                        if !(tab_viewer.is_closeable(tab)
                            && matches!(tab_viewer.on_close(tab), OnCloseResponse::Close))
                        {
                            all_tabs_are_closable = false;
                        }
                    }
                    if all_tabs_are_closable {
                        self.dock_state.remove_leaf(path);
                    }
                }
                TabRemoval::Window(surface) => {
                    let mut all_tabs_are_closable = true;
                    for node in self.dock_state[surface].iter_mut() {
                        for tab in node.iter_tabs_mut() {
                            if !(tab_viewer.is_closeable(tab)
                                && matches!(tab_viewer.on_close(tab), OnCloseResponse::Close))
                            {
                                all_tabs_are_closable = false;
                            }
                        }
                    }
                    if all_tabs_are_closable {
                        self.dock_state.remove_surface(surface);
                    }
                }
            }
        }

        for path in self.to_detach.drain(..).rev() {
            let mouse_pos = state.last_hover_pos;
            self.dock_state.detach_tab(
                path,
                Rect::from_min_size(
                    mouse_pos.unwrap_or(Pos2::ZERO),
                    self.dock_state[path.node_path()]
                        .rect()
                        .map_or(Vec2::new(100., 150.), |rect| rect.size()),
                ),
            );
        }

        if let Some(focused) = self.new_focused {
            self.dock_state.set_focused_node_and_surface(focused);
        }

        state.store(ui.ctx(), self.id);
    }

    /// Returns some when windows are fading, and what surface index is being hovered over
    #[inline(always)]
    fn hovered_window_surface(
        &self,
        state: &mut State,
        hold_time: f32,
        ctx: &Context,
    ) -> Option<SurfaceIndex> {
        if let Some(dnd_state) = &state.dnd
            && dnd_state.is_locked(self.style.as_ref().unwrap(), ctx)
        {
            state.window_fade =
                Some((ctx.input(|i| i.time), dnd_state.hover.dst.surface_address()));
        }

        state.window_fade.and_then(|(time, surface)| {
            ctx.request_repaint();
            (hold_time > (ctx.input(|i| i.time) - time) as f32).then_some(surface)
        })
    }

    /// Resolve where a dragged tab would land given it's dropped this frame, returns `None` when the resulting drop is an invalid move.
    fn show_drag_drop_overlay(
        &mut self,
        ui: &Ui,
        state: &mut State,
        tab_viewer: &impl TabViewer<Tab = Tab>,
    ) -> Option<TabDestination> {
        let drag_state = state.dnd.as_mut().unwrap();
        let style = self.style.as_ref().unwrap();

        let deserted_node = {
            match (
                drag_state.drag.src.node_address(),
                drag_state.hover.dst.node_address(),
            ) {
                ((src_surf, Some(src_node)), (dst_surf, Some(dst_node))) => {
                    src_surf == dst_surf
                        && src_node == dst_node
                        && self.dock_state[src_surf][src_node].tabs_count() == 1
                }
                _ => false,
            }
        };

        // Not all scenarios can house all splits.
        let restricted_splits = if drag_state.hover.dst.is_surface() || deserted_node {
            AllowedSplits::None
        } else {
            AllowedSplits::All
        };
        let allowed_splits = self.allowed_splits & restricted_splits;

        let allowed_in_window = match drag_state.drag.src {
            TreeComponent::Tab(path) => {
                let Node::Leaf(leaf) = &mut self.dock_state[path.node_path()] else {
                    unreachable!("tab drags can only come from leaf nodes")
                };
                tab_viewer.allowed_in_windows(&mut leaf.tabs[path.tab.0])
            }
            _ => todo!("collections of tabs, like nodes or surfaces, can't be dragged! (yet)"),
        };

        if let Some(pointer) = state.last_hover_pos {
            drag_state.pointer = pointer;
        }

        let window_bounds = self.window_bounds.unwrap();
        let live_window_drag = state.floating_drag.is_some();
        match (style.overlay.overlay_type, drag_state.is_on_title_bar()) {
            (OverlayType::HighlightedAreas, _) | (_, true) => drag_state.resolve_traditional(
                ui,
                style,
                allowed_splits,
                allowed_in_window,
                window_bounds,
                live_window_drag,
            ),
            (OverlayType::Widgets, false) => drag_state.resolve_icon_based(
                ui,
                style,
                allowed_splits,
                allowed_in_window,
                window_bounds,
                live_window_drag,
            ),
        }
    }

    /// Show a single surface of a [`DockState`].
    fn show_surface_inside(
        &mut self,
        surf_index: SurfaceIndex,
        ui: &mut Ui,
        tab_viewer: &mut impl TabViewer<Tab = Tab>,
        state: &mut State,
        fade_style: Option<(&Style, f32, SurfaceIndex)>,
    ) {
        if surf_index.is_main() {
            self.show_root_surface_inside(ui, tab_viewer, state);
        } else {
            self.show_window_surface(ui, surf_index, tab_viewer, state, fade_style);
        }
    }

    fn render_nodes(
        &mut self,
        ui: &mut Ui,
        tab_viewer: &mut impl TabViewer<Tab = Tab>,
        state: &mut State,
        surf_index: SurfaceIndex,
        fade_style: Option<(&Style, f32)>,
    ) {
        // First compute all rect sizes in the node graph.
        let max_rect = self.allocate_area_for_root_node(ui, surf_index);
        for node_index in self.dock_state[surf_index].breadth_first_index_iter() {
            let path = NodePath {
                surface: surf_index,
                node: node_index,
            };
            if self.dock_state[path].is_parent() {
                self.compute_rect_sizes(ui, path, max_rect);
            }
        }

        // Publish separator interactive hit rects (including touch grab notches)
        // before leaf bodies render so raw touch handlers in leaf tabs (e.g.
        // 3D viewport camera/thumbstick) can yield to overhanging separators on
        // the very first TouchPhase::Start frame.
        {
            let sep_style = fade_style
                .map(|(style, _)| style)
                .unwrap_or_else(|| self.style.as_ref().unwrap());
            let mut hit_rects = Vec::new();
            for node_index in self.dock_state[surf_index].breadth_first_index_iter() {
                let path = NodePath {
                    surface: surf_index,
                    node: node_index,
                };
                if !self.dock_state[path].is_parent() {
                    continue;
                }
                if (self.dock_state[path.left_node()].is_collapsed()
                    || self.dock_state[path.right_node()].is_collapsed())
                    && self.dock_state[path].is_vertical()
                {
                    continue;
                }
                let (rect, fraction, is_horizontal) = match &self.dock_state[path] {
                    Node::Horizontal(split) => (split.rect, split.fraction, true),
                    Node::Vertical(split) => (split.rect, split.fraction, false),
                    _ => continue,
                };
                let (_, interact_rect, notch_rect) =
                    separator_hit_geometry(rect, fraction, is_horizontal, sep_style);
                if interact_rect.is_positive() {
                    hit_rects.push(interact_rect);
                }
                if let Some(nr) = notch_rect {
                    hit_rects.push(nr);
                }
            }
            if !hit_rects.is_empty() {
                let pass_nr = ui.ctx().cumulative_pass_nr();
                ui.ctx().data_mut(|d| {
                    let rects_id = egui::Id::new(SEPARATOR_HIT_RECTS_ID);
                    let (stored_pass, rects) =
                        d.get_temp_mut_or_default::<(u64, Vec<Rect>)>(rects_id);
                    if *stored_pass != pass_nr {
                        *stored_pass = pass_nr;
                        rects.clear();
                    }
                    rects.extend(hit_rects);
                });
            }
        }

        // Then, draw the bodies of each leaves.
        for node_index in self.dock_state[surf_index].breadth_first_index_iter() {
            let path = NodePath {
                surface: surf_index,
                node: node_index,
            };
            if self.dock_state[path].is_leaf() {
                self.show_leaf(ui, state, path, tab_viewer, fade_style);
            }
        }

        // Finally, draw separators so that their "interaction zone" is above
        // bodies (see `SeparatorStyle::extra_interact_width`).
        let fade_style = fade_style.map(|(style, _)| style);
        for node_index in self.dock_state[surf_index].breadth_first_index_iter() {
            let path = NodePath {
                surface: surf_index,
                node: node_index,
            };
            if self.dock_state[surf_index][node_index].is_parent() {
                self.show_separator(ui, path, fade_style);
            }
        }
    }

    fn allocate_area_for_root_node(&mut self, ui: &mut Ui, surface: SurfaceIndex) -> Rect {
        let style = self.style.as_ref().unwrap();
        let mut rect = ui.available_rect_before_wrap();

        if let Some(margin) = style.dock_area_padding {
            rect.min += margin.left_top();
            rect.max -= margin.right_bottom();
        }

        ui.painter().rect_stroke(
            rect,
            style.main_surface_border_rounding,
            style.main_surface_border_stroke,
            StrokeKind::Inside,
        );
        if surface == SurfaceIndex::main() {
            rect = rect.expand(-style.main_surface_border_stroke.width / 2.0);
        }
        ui.allocate_rect(rect, Sense::hover());

        if self.dock_state[surface].is_empty() {
            return rect;
        }
        self.dock_state[surface][NodeIndex::root()].set_rect(rect);
        rect
    }

    fn compute_rect_sizes(&mut self, ui: &Ui, path: NodePath, max_rect: Rect) {
        assert!(self.dock_state[path].is_parent());

        let style = self.style.as_ref().unwrap();
        let pixels_per_point = ui.ctx().pixels_per_point();

        let left_collapsed_count = self.dock_state[path.left_node()].collapsed_leaf_count();
        let right_collapsed_count = self.dock_state[path.right_node()].collapsed_leaf_count();
        let left_collapsed = self.dock_state[path.left_node()].is_collapsed();
        let right_collapsed = self.dock_state[path.right_node()].is_collapsed();

        if (left_collapsed || right_collapsed)
            && let Node::Vertical(split) = &mut self.dock_state[path.surface][path.node]
        {
            let rect = split.rect();
            debug_assert!(!rect.any_nan() && rect.is_finite());
            let rect = expand_to_pixel(rect, pixels_per_point);

            if left_collapsed {
                // EITHER only left collapsed OR left and right both collapsed
                let border_y = rect.min.y + (left_collapsed_count as f32) * style.tab_bar.height;
                let left_separator_border = map_to_pixel(
                    border_y - style.separator.width * 0.5,
                    pixels_per_point,
                    f32::round,
                );
                let right_separator_border = map_to_pixel(
                    border_y + style.separator.width * 0.5,
                    pixels_per_point,
                    f32::round,
                );
                let left = rect
                    .intersect(Rect::everything_above(left_separator_border))
                    .intersect(max_rect);
                let right = rect
                    .intersect(Rect::everything_below(right_separator_border))
                    .intersect(max_rect);
                self.dock_state[path.left_node()].set_rect(left);
                self.dock_state[path.right_node()].set_rect(right);
            } else {
                // Only right collapsed
                let border_y = rect.max.y - (right_collapsed_count as f32) * style.tab_bar.height;
                let left_separator_border = map_to_pixel(
                    border_y - style.separator.width * 0.5,
                    pixels_per_point,
                    f32::round,
                );
                let right_separator_border = map_to_pixel(
                    border_y + style.separator.width * 0.5,
                    pixels_per_point,
                    f32::round,
                );
                let left = rect
                    .intersect(Rect::everything_above(left_separator_border))
                    .intersect(max_rect);
                let right = rect
                    .intersect(Rect::everything_below(right_separator_border))
                    .intersect(max_rect);
                self.dock_state[path.left_node()].set_rect(left);
                self.dock_state[path.right_node()].set_rect(right);
            }
            return;
        }

        duplicate! {
            [
                orientation   dim_point  dim_size  left_of    right_of;
                [Horizontal]  [x]        [width]   [left_of]  [right_of];
                [Vertical]    [y]        [height]  [above]    [below];
            ]
            if let Node::orientation(split) = &mut self.dock_state[path.surface][path.node] {
                let rect = split.rect;
                debug_assert!(!rect.any_nan() && rect.is_finite());
                let rect = expand_to_pixel(rect, pixels_per_point);

                let dim_size = rect.dim_size();
                let midpoint = if dim_size > 0.0 {
                    rect.min.dim_point + dim_size * split.fraction
                } else {
                    rect.min.dim_point
                };

                let left_separator_border = map_to_pixel(
                    midpoint - style.separator.width * 0.5,
                    pixels_per_point,
                    f32::round
                );
                let right_separator_border = map_to_pixel(
                    midpoint + style.separator.width * 0.5,
                    pixels_per_point,
                    f32::round
                );

                paste! {
                    let left = rect.intersect(Rect::[<everything_ left_of>](left_separator_border)).intersect(max_rect);
                    let right = rect.intersect(Rect::[<everything_ right_of>](right_separator_border)).intersect(max_rect);
                }

                self.dock_state[path.left_node()].set_rect(left);
                self.dock_state[path.right_node()].set_rect(right);
            }
        }
    }

    fn show_separator(&mut self, ui: &mut Ui, path: NodePath, fade_style: Option<&Style>) {
        assert!(self.dock_state[path.surface][path.node].is_parent());

        // If either of the children is collapsed, we don't want the user to interact with the separator
        if (self.dock_state[path.left_node()].is_collapsed()
            || self.dock_state[path.right_node()].is_collapsed())
            && self.dock_state[path.surface][path.node].is_vertical()
        {
            return;
        }

        let style = fade_style.unwrap_or_else(|| self.style.as_ref().unwrap());
        let pixels_per_point = ui.ctx().pixels_per_point();
        let mut pending_target_mid: Option<(bool, f32)> = None;
        let mut any_dragged = false;

        duplicate! {
            [
                orientation   dim_point  dim_size  other_dim_point  other_dim_size  is_horiz;
                [Horizontal]  [x]        [width]   [y]              [height]        [true];
                [Vertical]    [y]        [height]  [x]              [width]         [false];
            ]
            if let Node::orientation(split) = &mut self.dock_state[path.surface][path.node] {
                let rect = split.rect;
                let (mut separator, interact_rect, notch_rect) =
                    separator_hit_geometry(rect, split.fraction, is_horiz, style);

                let response = ui.allocate_rect(interact_rect, Sense::click_and_drag())
                    .on_hover_and_drag_cursor(paste!{ CursorIcon::[<Resize orientation>]});

                // On touch-widened separators, add a centered 32×52dp drag-only grab notch
                // (orthogonal to the divider orientation) so the full-height hit strip stays
                // thin and clear of adjacent panel edge controls (e.g. Explorer chevrons)
                // while still offering a generous thumb grab handle in the center.
                let notch_response = notch_rect.map(|nr| {
                    ui.allocate_rect(nr, Sense::drag())
                        .on_hover_and_drag_cursor(paste!{ CursorIcon::[<Resize orientation>]})
                });

                let should_respond_to_arrow_keys = ui.input(|i| i.modifiers.command || i.modifiers.shift);

                if response.has_focus() {
                    // Prevent the default behaviour of removing focus from the separators when the
                    // arrow keys are pressed
                    ui.memory_mut(|m| m.set_focus_lock_filter(response.id, EventFilter {
                        horizontal_arrows: should_respond_to_arrow_keys,
                        vertical_arrows: should_respond_to_arrow_keys,
                        tab: false,
                        escape: false
                    }));
                }

                let arrow_key_offset = if response.has_focus() && should_respond_to_arrow_keys {
                    if ui.input(|i| i.key_pressed(Key::ArrowUp)) {
                        Some(egui::vec2(0., -16.))
                    } else if ui.input(|i| i.key_pressed(Key::ArrowDown)) {
                        Some(egui::vec2(0., 16.))
                    } else if ui.input(|i| i.key_pressed(Key::ArrowLeft)) {
                        Some(egui::vec2(-16., 0.))
                    } else if ui.input(|i| i.key_pressed(Key::ArrowRight)) {
                        Some(egui::vec2(16., 0.))
                    } else {
                        None
                    }
                } else {
                    None
                };

                let midpoint = rect.min.dim_point + rect.dim_size() * split.fraction;
                separator.min.dim_point = map_to_pixel(
                    midpoint - style.separator.width * 0.5,
                    pixels_per_point,
                    f32::round,
                );
                separator.max.dim_point = map_to_pixel(
                    midpoint + style.separator.width * 0.5,
                    pixels_per_point,
                    f32::round,
                );

                let notch_dragged = notch_response.as_ref().is_some_and(|r| r.dragged());
                let notch_hovered = notch_response.as_ref().is_some_and(|r| r.hovered());
                let dragged = response.dragged() || notch_dragged;
                let hovered = response.hovered() || notch_hovered;
                any_dragged |= dragged;

                let color = if dragged {
                    style.separator.color_dragged
                } else if hovered || response.has_focus() {
                    style.separator.color_hovered
                } else {
                    style.separator.color_idle
                };

                ui.painter().rect_filled(separator, CornerRadius::ZERO, color);

                if style.separator.extra_interact_width > 0.0 && separator.other_dim_size() >= 18.0 {
                    let center = separator.center();
                    let pill_half_w: f32 = if dragged || hovered { 3.0 } else { 2.5 };
                    let pill_half_len: f32 = (if dragged || hovered { 16.0_f32 } else { 14.0_f32 })
                        .min((separator.other_dim_size() - 6.0) * 0.5);
                    if pill_half_len > 2.0 {
                        let mut pill = Rect::from_center_size(center, Vec2::ZERO);
                        pill.min.dim_point = center.dim_point - pill_half_w;
                        pill.max.dim_point = center.dim_point + pill_half_w;
                        pill.min.other_dim_point = center.other_dim_point - pill_half_len;
                        pill.max.other_dim_point = center.other_dim_point + pill_half_len;
                        let pill_color = if dragged {
                            style.separator.color_dragged
                        } else if hovered {
                            style.separator.color_hovered
                        } else {
                            ui.visuals().text_color().gamma_multiply(0.32)
                        };
                        ui.painter().rect_filled(pill, CornerRadius::same(3), pill_color);
                    }
                }

                // Update 'fraction' interaction after drawing separator,
                // otherwise it may overlap on other separator / bodies when
                // shrunk fast.
                let range = rect.max.dim_point - rect.min.dim_point;
                if range > 0.0 {
                    let active_drag_resp = if notch_dragged {
                        notch_response.as_ref()
                    } else if response.dragged() {
                        Some(&response)
                    } else {
                        None
                    };
                    if let Some(arrow_offset) = arrow_key_offset {
                        if arrow_offset.dim_point != 0.0 {
                            pending_target_mid = Some((is_horiz, midpoint + arrow_offset.dim_point));
                        }
                    } else if response.double_clicked() {
                        pending_target_mid = Some((is_horiz, rect.min.dim_point + range * 0.5));
                    } else if let Some(drag_resp) = active_drag_resp {
                        let drag_key = self
                            .id
                            .with(("separator_drag_offset", path.surface, path.node));
                        let drag_started = drag_resp.drag_started();
                        if let Some(pointer_pos) = drag_resp
                            .interact_pointer_pos()
                            .or_else(|| ui.ctx().pointer_interact_pos())
                        {
                            let grab_offset = if drag_started {
                                let origin = ui
                                    .input(|i| i.pointer.press_origin())
                                    .unwrap_or(pointer_pos);
                                let offset = midpoint - origin.dim_point;
                                ui.ctx().data_mut(|d| d.insert_temp(drag_key, offset));
                                if (pointer_pos.dim_point - origin.dim_point).abs() > 0.0 {
                                    Some(offset)
                                } else {
                                    None
                                }
                            } else {
                                Some(
                                    ui.ctx()
                                        .data(|d| d.get_temp::<f32>(drag_key))
                                        .unwrap_or(0.0),
                                )
                            };
                            if let Some(offset) = grab_offset {
                                pending_target_mid = Some((is_horiz, pointer_pos.dim_point + offset));
                            }
                        } else if !drag_started {
                            let delta = drag_resp.drag_delta().dim_point;
                            if delta != 0.0 {
                                pending_target_mid = Some((is_horiz, midpoint + delta));
                            }
                        }
                    }
                }
            }
        }

        if any_dragged {
            let pass_nr = ui.ctx().cumulative_pass_nr();
            ui.ctx().data_mut(|d| {
                let drag_id = egui::Id::new(SEPARATOR_DRAG_STATE_ID);
                let (drag_pass, cur_drag, _) =
                    d.get_temp_mut_or_default::<(u64, bool, bool)>(drag_id);
                *drag_pass = pass_nr;
                *cur_drag = true;
            });
        }

        if let Some((is_horizontal, target_mid)) = pending_target_mid {
            let sep_w = style.separator.width;
            let extra = style.separator.extra;
            resize_split_preserving_siblings(
                &mut self.dock_state[path.surface],
                path.node,
                is_horizontal,
                target_mid,
                sep_w,
                extra,
                pixels_per_point,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DockState;

    struct MeasureViewer<'a> {
        viewport_rect: &'a mut Option<Rect>,
        notch_hit_during_leaf: &'a mut Option<bool>,
        center_hit_during_leaf: &'a mut Option<bool>,
    }

    impl TabViewer for MeasureViewer<'_> {
        type Tab = &'static str;
        fn id(&mut self, tab: &mut Self::Tab) -> egui::Id {
            egui::Id::new(&*tab)
        }

        fn title(&mut self, tab: &mut Self::Tab) -> egui::WidgetText {
            (*tab).into()
        }

        fn ui(&mut self, ui: &mut Ui, tab: &mut Self::Tab) {
            if *tab == "Viewport" {
                let r = ui.max_rect();
                *self.viewport_rect = Some(r);
                let inside_left_notch = Pos2::new(r.min.x + 8.0, r.center().y);
                *self.notch_hit_during_leaf = Some(point_hits_separator(ui.ctx(), inside_left_notch));
                *self.center_hit_during_leaf = Some(point_hits_separator(ui.ctx(), r.center()));
            }
        }
    }

    fn layout_tree_rects(
        tree: &mut crate::Tree<&'static str>,
        root_rect: Rect,
        sep_w: f32,
        ppp: f32,
    ) {
        tree[NodeIndex::root()].set_rect(root_rect);
        for idx in tree.breadth_first_index_iter() {
            if !tree[idx].is_parent() {
                continue;
            }
            let (rect, frac, horiz) = match &tree[idx] {
                Node::Horizontal(s) => (s.rect, s.fraction, true),
                Node::Vertical(s) => (s.rect, s.fraction, false),
                _ => continue,
            };
            let rect = expand_to_pixel(rect, ppp);
            if horiz {
                let mid = rect.min.x + rect.width() * frac;
                let lb = map_to_pixel(mid - sep_w * 0.5, ppp, f32::round);
                let rb = map_to_pixel(mid + sep_w * 0.5, ppp, f32::round);
                tree[idx.left()].set_rect(rect.intersect(Rect::everything_left_of(lb)));
                tree[idx.right()].set_rect(rect.intersect(Rect::everything_right_of(rb)));
            } else {
                let mid = rect.min.y + rect.height() * frac;
                let lb = map_to_pixel(mid - sep_w * 0.5, ppp, f32::round);
                let rb = map_to_pixel(mid + sep_w * 0.5, ppp, f32::round);
                tree[idx.left()].set_rect(rect.intersect(Rect::everything_above(lb)));
                tree[idx.right()].set_rect(rect.intersect(Rect::everything_below(rb)));
            }
        }
    }

    fn leaf_rect(dock: &DockState<&'static str>, name: &'static str) -> Rect {
        let loc = dock.find_tab(&name).expect("tab exists");
        dock[loc.node_path()].rect().expect("leaf has rect")
    }

    #[test]
    fn nested_horizontal_drag_keeps_right_panel_fixed() {
        // Default Studio-like structure: Horizontal(Toolbox, Horizontal(Viewport, Properties))
        let mut dock = DockState::new(vec!["Viewport"]);
        let _ = dock.main_surface_mut().split_right(NodeIndex::root(), 0.4666667, vec!["Properties"]);
        let _ = dock.main_surface_mut().split_left(NodeIndex::root(), 0.25, vec!["Toolbox"]);

        let root_rect = Rect::from_min_max(Pos2::ZERO, Pos2::new(1000.0, 500.0));
        let sep_w = 4.0;
        let extra = 175.0;
        layout_tree_rects(dock.main_surface_mut(), root_rect, sep_w, 1.0);

        let props_before = leaf_rect(&dock, "Properties");
        let toolbox_before = leaf_rect(&dock, "Toolbox");
        let vp_before = leaf_rect(&dock, "Viewport");

        // Drag the left separator (Toolbox | Viewport) right by +100px.
        let old_mid = root_rect.min.x + root_rect.width() * 0.25;
        resize_split_preserving_siblings(
            dock.main_surface_mut(),
            NodeIndex::root(),
            true,
            old_mid + 100.0,
            sep_w,
            extra,
            1.0,
        );
        layout_tree_rects(dock.main_surface_mut(), root_rect, sep_w, 1.0);

        let props_after = leaf_rect(&dock, "Properties");
        let toolbox_after = leaf_rect(&dock, "Toolbox");
        let vp_after = leaf_rect(&dock, "Viewport");

        assert!(
            (props_after.width() - props_before.width()).abs() <= 1.0,
            "Properties width should stay fixed: before={} after={}",
            props_before.width(),
            props_after.width()
        );
        assert!(
            (toolbox_after.width() - (toolbox_before.width() + 100.0)).abs() <= 1.0,
            "Toolbox should grow by 100px: before={} after={}",
            toolbox_before.width(),
            toolbox_after.width()
        );
        assert!(
            (vp_after.width() - (vp_before.width() - 100.0)).abs() <= 1.0,
            "Viewport should shrink by 100px: before={} after={}",
            vp_before.width(),
            vp_after.width()
        );

        // Now drag back left by -140px; Properties must STILL stay fixed.
        let cur_mid = match &dock.main_surface()[NodeIndex::root()] {
            Node::Horizontal(s) => root_rect.min.x + root_rect.width() * s.fraction,
            _ => unreachable!(),
        };
        resize_split_preserving_siblings(
            dock.main_surface_mut(),
            NodeIndex::root(),
            true,
            cur_mid - 140.0,
            sep_w,
            extra,
            1.0,
        );
        layout_tree_rects(dock.main_surface_mut(), root_rect, sep_w, 1.0);
        let props_after_back = leaf_rect(&dock, "Properties");
        assert!(
            (props_after_back.width() - props_before.width()).abs() <= 1.0,
            "Properties width should stay fixed on reverse drag: before={} after={}",
            props_before.width(),
            props_after_back.width()
        );
    }

    #[test]
    fn nested_horizontal_drag_pushes_sibling_only_after_center_hits_min() {
        let mut dock = DockState::new(vec!["Viewport"]);
        let _ = dock.main_surface_mut().split_right(NodeIndex::root(), 0.3333333, vec!["Properties"]);
        let _ = dock.main_surface_mut().split_left(NodeIndex::root(), 0.25, vec!["Toolbox"]);

        let root_rect = Rect::from_min_max(Pos2::ZERO, Pos2::new(1000.0, 500.0));
        let sep_w = 4.0;
        let extra = 175.0;
        layout_tree_rects(dock.main_surface_mut(), root_rect, sep_w, 1.0);

        // Drag Toolbox separator far right (+200px, past Viewport's 175px min).
        resize_split_preserving_siblings(
            dock.main_surface_mut(),
            NodeIndex::root(),
            true,
            450.0,
            sep_w,
            extra,
            1.0,
        );
        layout_tree_rects(dock.main_surface_mut(), root_rect, sep_w, 1.0);

        let vp = leaf_rect(&dock, "Viewport");
        let props = leaf_rect(&dock, "Properties");
        let tb = leaf_rect(&dock, "Toolbox");
        assert!(
            (vp.width() - extra).abs() <= 1.0,
            "Viewport should hold at minimum ({extra}), got {}",
            vp.width()
        );
        assert!(
            (tb.width() - 448.0).abs() <= 1.0,
            "Toolbox should reach 448px, got {}",
            tb.width()
        );
        assert!(
            props.width() >= extra - 1.0,
            "Properties must stay >= min ({extra}), got {}",
            props.width()
        );

        // Dragging back left should grow Viewport while keeping Properties at its pushed width.
        let pushed_props_w = props.width();
        resize_split_preserving_siblings(
            dock.main_surface_mut(),
            NodeIndex::root(),
            true,
            300.0,
            sep_w,
            extra,
            1.0,
        );
        layout_tree_rects(dock.main_surface_mut(), root_rect, sep_w, 1.0);
        let props_after = leaf_rect(&dock, "Properties");
        assert!(
            (props_after.width() - pushed_props_w).abs() <= 1.0,
            "Properties should stay at pushed width {pushed_props_w}, got {}",
            props_after.width()
        );
    }

    #[test]
    fn nested_left_spine_and_vertical_splits_preserve_siblings() {
        // Horizontal(Horizontal(A, B), C): dragging right divider must keep A fixed.
        let mut dock = DockState::new(vec!["B"]);
        let _ = dock.main_surface_mut().split_left(NodeIndex::root(), 0.4, vec!["A"]);
        let _ = dock.main_surface_mut().split_right(NodeIndex::root(), 0.7, vec!["C"]);

        let root_rect = Rect::from_min_max(Pos2::ZERO, Pos2::new(1000.0, 600.0));
        layout_tree_rects(dock.main_surface_mut(), root_rect, 4.0, 1.0);
        let a_before = leaf_rect(&dock, "A");

        resize_split_preserving_siblings(
            dock.main_surface_mut(),
            NodeIndex::root(),
            true,
            600.0,
            4.0,
            175.0,
            1.0,
        );
        layout_tree_rects(dock.main_surface_mut(), root_rect, 4.0, 1.0);
        let a_after = leaf_rect(&dock, "A");
        assert!(
            (a_after.width() - a_before.width()).abs() <= 1.0,
            "Leftmost pane A should stay fixed when dragging right divider: before={} after={}",
            a_before.width(),
            a_after.width()
        );

        // Vertical(Top, Vertical(Mid, Bottom)): dragging top divider must keep Bottom fixed.
        let mut vdock = DockState::new(vec!["Mid"]);
        let _ = vdock.main_surface_mut().split_below(NodeIndex::root(), 0.5, vec!["Bottom"]);
        let _ = vdock.main_surface_mut().split_above(NodeIndex::root(), 0.3, vec!["Top"]);
        layout_tree_rects(vdock.main_surface_mut(), root_rect, 4.0, 1.0);
        let bottom_before = leaf_rect(&vdock, "Bottom");

        resize_split_preserving_siblings(
            vdock.main_surface_mut(),
            NodeIndex::root(),
            false,
            240.0,
            4.0,
            100.0,
            1.0,
        );
        layout_tree_rects(vdock.main_surface_mut(), root_rect, 4.0, 1.0);
        let bottom_after = leaf_rect(&vdock, "Bottom");
        assert!(
            (bottom_after.height() - bottom_before.height()).abs() <= 1.0,
            "Bottom pane should stay fixed when dragging top divider: before={} after={}",
            bottom_before.height(),
            bottom_after.height()
        );
    }

    #[test]
    fn separator_hit_rects_published_before_leaf_body_runs() {
        let mut dock = DockState::new(vec!["Viewport"]);
        let _ = dock.main_surface_mut().split_left(NodeIndex::root(), 0.25, vec!["Toolbox"]);
        let ctx = Context::default();
        let mut viewport_rect = None;
        let mut notch_hit = None;
        let mut center_hit = None;

        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_max(Pos2::ZERO, Pos2::new(1000.0, 500.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let mut style = Style::from_egui(ui.style().as_ref());
                style.separator.width = 4.0;
                style.separator.extra_interact_width = 5.0;
                DockArea::new(&mut dock).style(style).show_inside(
                    ui,
                    &mut MeasureViewer {
                        viewport_rect: &mut viewport_rect,
                        notch_hit_during_leaf: &mut notch_hit,
                        center_hit_during_leaf: &mut center_hit,
                    },
                );
            });
        });

        out.textures_delta.clear();
        let vp = viewport_rect.expect("viewport leaf rendered");
        assert_eq!(
            notch_hit,
            Some(true),
            "left separator grab notch overhanging into viewport must be reported before leaf runs"
        );
        assert_eq!(
            center_hit,
            Some(false),
            "viewport center must not be reported as hitting a dock separator"
        );

        // On a subsequent pass without DockArea (e.g. Mobile UI), stale rects must not match.
        let mut stale_hit = None;
        let mut out = ctx.run_ui(raw, |ui| {
            stale_hit = Some(point_hits_separator(ui.ctx(), Pos2::new(vp.min.x + 8.0, vp.center().y)));
        });
        out.textures_delta.clear();
        assert_eq!(stale_hit, Some(false));
    }

    #[test]
    fn separator_touch_drag_after_far_right_tap_does_not_jump_left() {
        let mut dock = DockState::new(vec!["Viewport"]);
        let _ = dock
            .main_surface_mut()
            .split_right(NodeIndex::root(), 0.65, vec!["Properties"]);
        let ctx = Context::default();

        let run = |dock: &mut DockState<&'static str>, events: Vec<egui::Event>| {
            let mut vp_rect = None;
            let mut nh = None;
            let mut ch = None;
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_max(Pos2::ZERO, Pos2::new(1000.0, 500.0))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        let mut style = Style::from_egui(ui.style().as_ref());
                        style.separator.width = 4.0;
                        style.separator.extra_interact_width = 5.0;
                        style.separator.extra = 175.0;
                        DockArea::new(dock).style(style).show_inside(
                            ui,
                            &mut MeasureViewer {
                                viewport_rect: &mut vp_rect,
                                notch_hit_during_leaf: &mut nh,
                                center_hit_during_leaf: &mut ch,
                            },
                        );
                    });
            });
            out.textures_delta.clear();
        };

        let sep_mid = |dock: &DockState<&'static str>| -> f32 {
            match &dock.main_surface()[NodeIndex::root()] {
                Node::Horizontal(s) => s.rect.min.x + s.rect.width() * s.fraction,
                other => panic!("expected horizontal root, got {other:?}"),
            }
        };

        // Initial layout pass.
        run(&mut dock, vec![]);
        let initial_mid = sep_mid(&dock);
        assert!((initial_mid - 650.0).abs() <= 1.0, "initial mid={initial_mid}");

        // Simulate tapping the far-right rail at x=980 WITHOUT PointerGone
        // (matching iOS/Android where PointerGone is stripped to preserve touch hover).
        let rail_pos = Pos2::new(980.0, 250.0);
        run(
            &mut dock,
            vec![
                egui::Event::Touch {
                    device_id: egui::TouchDeviceId(1),
                    id: egui::TouchId(1),
                    phase: egui::TouchPhase::Start,
                    pos: rail_pos,
                    force: None,
                },
                egui::Event::PointerMoved(rail_pos),
                egui::Event::PointerButton {
                    pos: rail_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        run(
            &mut dock,
            vec![
                egui::Event::Touch {
                    device_id: egui::TouchDeviceId(1),
                    id: egui::TouchId(1),
                    phase: egui::TouchPhase::End,
                    pos: rail_pos,
                    force: None,
                },
                egui::Event::PointerButton {
                    pos: rail_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );

        // Touch down on the separator notch (6px right of center). Must NOT jump left!
        let grab_pos = Pos2::new(656.0, 250.0);
        run(
            &mut dock,
            vec![
                egui::Event::Touch {
                    device_id: egui::TouchDeviceId(1),
                    id: egui::TouchId(2),
                    phase: egui::TouchPhase::Start,
                    pos: grab_pos,
                    force: None,
                },
                egui::Event::PointerMoved(grab_pos),
                egui::Event::PointerButton {
                    pos: grab_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        let mid_after_press = sep_mid(&dock);
        assert!(
            (mid_after_press - 650.0).abs() <= 1.0,
            "touch-down on separator must not jump left from previous tap: mid={mid_after_press}"
        );

        // Drag 100px left -> separator tracks 1:1 to 550px.
        let drag_left = Pos2::new(556.0, 250.0);
        run(
            &mut dock,
            vec![
                egui::Event::Touch {
                    device_id: egui::TouchDeviceId(1),
                    id: egui::TouchId(2),
                    phase: egui::TouchPhase::Move,
                    pos: drag_left,
                    force: None,
                },
                egui::Event::PointerMoved(drag_left),
            ],
        );
        let mid_after_left = sep_mid(&dock);
        assert!(
            (mid_after_left - 550.0).abs() <= 1.0,
            "separator should move 1:1 to 550, got {mid_after_left}"
        );

        // Drag far right past the 175px minimum (clamp at 825), then pull back slightly
        // to 920 (still past clamp): separator must stay at 825 instead of drifting left.
        let past_clamp = Pos2::new(980.0, 250.0);
        run(&mut dock, vec![egui::Event::PointerMoved(past_clamp)]);
        assert!((sep_mid(&dock) - 825.0).abs() <= 1.0);

        let still_past_clamp = Pos2::new(920.0, 250.0);
        run(&mut dock, vec![egui::Event::PointerMoved(still_past_clamp)]);
        assert!(
            (sep_mid(&dock) - 825.0).abs() <= 1.0,
            "reversing while still past clamp must not detach separator left, got {}",
            sep_mid(&dock)
        );

        // Drag back inside valid range to x=706 -> separator aligns cleanly to 700.
        let back_inside = Pos2::new(706.0, 250.0);
        run(&mut dock, vec![egui::Event::PointerMoved(back_inside)]);
        assert!(
            (sep_mid(&dock) - 700.0).abs() <= 1.0,
            "separator should re-align cleanly to 700, got {}",
            sep_mid(&dock)
        );
    }
}
