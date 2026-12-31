use std::ops::RangeInclusive;

use egui::{
    Align, Align2, Button, Color32, CornerRadius, CursorIcon, Frame, Id, Key, LayerId, Layout,
    NumExt, Order, Popup, PopupCloseBehavior, Rect, Response, ScrollArea, Sense, Shape, Stroke,
    StrokeKind, TextStyle, Ui, UiBuilder, Vec2, WidgetText, emath::TSTransform, epaint::TextShape,
    lerp, pos2, vec2,
};

use crate::NodePath;
use crate::dock_area::tab_removal::{ForcedRemoval, TabRemoval};
use crate::node::LeafNode;
use crate::tab_viewer::OnCloseResponse;
use crate::{
    DockArea, Node, NodeIndex, Style, SurfaceIndex, TabAddAlign, TabIndex, TabStyle, TabViewer,
    dock_area::{
        drag_and_drop::{DragData, DragDropState, HoverData, TreeComponent},
        state::State,
    },
    utils::{fade_visuals, rect_set_size_centered, rect_stroke_box},
};

fn tab_body_id(dock_area_id: Id, path: NodePath, tab_id: Id) -> Id {
    dock_area_id.with((path.surface, "surface")).with(tab_id)
}

fn paint_horizontal_fade(
    painter: &egui::Painter,
    rect: Rect,
    left_color: Color32,
    right_color: Color32,
) {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let mut mesh = egui::Mesh::default();
    mesh.vertices = vec![
        egui::epaint::Vertex {
            pos: rect.left_top(),
            uv: egui::epaint::WHITE_UV,
            color: left_color,
        },
        egui::epaint::Vertex {
            pos: rect.right_top(),
            uv: egui::epaint::WHITE_UV,
            color: right_color,
        },
        egui::epaint::Vertex {
            pos: rect.right_bottom(),
            uv: egui::epaint::WHITE_UV,
            color: right_color,
        },
        egui::epaint::Vertex {
            pos: rect.left_bottom(),
            uv: egui::epaint::WHITE_UV,
            color: left_color,
        },
    ];
    mesh.indices = vec![0, 1, 2, 0, 2, 3];
    painter.add(Shape::mesh(mesh));
}

impl<Tab> DockArea<'_, Tab> {
    pub(super) fn show_leaf(
        &mut self,
        ui: &mut Ui,
        state: &mut State,
        path: NodePath,
        tab_viewer: &mut impl TabViewer<Tab = Tab>,
        fade_style: Option<(&Style, f32)>,
    ) {
        assert!(self.dock_state[path].is_leaf());
        let collapsed = self.dock_state[path].is_collapsed();

        let rect = self.dock_state[path]
            .rect()
            .expect("This node must be a leaf");

        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }

        let ui = &mut ui.new_child(
            UiBuilder::new()
                .max_rect(rect)
                .layout(Layout::top_down_justified(Align::Min))
                .id_salt((path.node, "node")),
        );
        let spacing = ui.spacing().item_spacing;
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        ui.set_clip_rect(rect);

        if self.dock_state[path].tabs_count() == 0 {
            return;
        }

        let leaf = self
            .dock_state
            .leaf(path)
            .expect("This node must be a leaf");
        let no_bar = tab_viewer.no_tab_bar(&leaf.tabs);
        let tab_bar_hidden = self.hidable_tab_bars && leaf.tab_bar_hidden;
        let style = fade_style.map(|(style, _)| style);

        let tabbar_rect = if no_bar {
            Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 0.0))
        } else if !tab_bar_hidden {
            self.tab_bar(ui, state, path, tab_viewer, style, collapsed)
        } else {
            // use the top margin of the tab body as a tab bar
            let style = style.unwrap_or_else(|| self.style.as_ref().unwrap());
            let drag_height = style
                .tab
                .tab_body
                .hidden_tab_bar_drag_height
                .unwrap_or(style.tab.tab_body.inner_margin.top as f32);
            let drag_size = vec2(ui.available_width(), drag_height);
            Rect::from_min_size(ui.cursor().min, drag_size)
        };
        self.tab_body(
            ui,
            state,
            path,
            tab_viewer,
            spacing,
            tabbar_rect,
            fade_style,
            collapsed,
        );

        if tab_bar_hidden && !no_bar {
            self.hidden_tab_bar_controls(ui, state, path, tabbar_rect, style);
        }

        let tabs = self.dock_state[path]
            .tabs_mut()
            .expect("This node must be a leaf here");
        for (tab_index, tab) in tabs.iter_mut().enumerate() {
            if tab_viewer.force_close(tab) {
                self.to_remove.push(TabRemoval::Tab(
                    (path, TabIndex(tab_index)).into(),
                    ForcedRemoval(true),
                ));
            }
        }
    }

    /// Draws controls for the hidden tab bar: a triangle button to show it,
    /// a right-click context menu, and drag handling on the top margin.
    fn hidden_tab_bar_controls(
        &mut self,
        ui: &mut Ui,
        state: &mut State,
        path: NodePath,
        tabbar_rect: Rect,
        fade_style: Option<&Style>,
    ) {
        let style = fade_style.unwrap_or_else(|| self.style.as_ref().unwrap());
        let btn_size = style.buttons.show_tab_bar_size;
        let btn_expand = style.buttons.show_tab_bar_hover_expand;
        let btn_color = style.buttons.show_tab_bar_color;
        let btn_active_color = style.buttons.show_tab_bar_active_color;

        // register the drag area first so the button takes priority over it
        let drag_id = self
            .id
            .with((path.surface, "surface"))
            .with((path.node, "node"))
            .with("hidden_tab_bar_drag");
        let drag_response = ui.interact(tabbar_rect, drag_id, Sense::click_and_drag());

        // triangle button in the top-left corner to show the tab bar
        let btn_rect = Rect::from_min_size(tabbar_rect.left_top(), Vec2::splat(btn_size));
        let btn_id = self
            .id
            .with((path.surface, "surface"))
            .with((path.node, "node"))
            .with("show_tab_bar_btn");
        let btn_response = ui.interact(btn_rect, btn_id, Sense::click());
        let (draw_rect, color) = if btn_response.hovered() {
            let expanded_size = Vec2::splat(btn_size + btn_expand);
            (
                Rect::from_min_size(btn_rect.left_top(), expanded_size),
                btn_active_color,
            )
        } else {
            (btn_rect, btn_color)
        };
        ui.painter().add(Shape::convex_polygon(
            vec![
                draw_rect.left_top(),
                draw_rect.right_top(),
                draw_rect.left_bottom(),
            ],
            color,
            Stroke::NONE,
        ));
        if btn_response.clicked() {
            self.dock_state[path]
                .get_leaf_mut()
                .expect("This node must be a leaf")
                .tab_bar_hidden = false;
        }

        let on_button = btn_response.hovered()
            || btn_response.clicked()
            || btn_response.is_pointer_button_down_on()
            || ui
                .input(|i| i.pointer.press_origin())
                .is_some_and(|o| btn_rect.contains(o));

        // right-click context menu to show the tab bar
        if self.tab_context_menus && !on_button {
            let show_button = Button::new(
                &self
                    .dock_state
                    .translations
                    .tab_context_menu
                    .show_tab_bar_button,
            );
            drag_response.context_menu(|ui| {
                if ui.add(show_button).clicked() {
                    self.dock_state[path]
                        .get_leaf_mut()
                        .expect("This node must be a leaf")
                        .tab_bar_hidden = false;
                    ui.close();
                }
            });
        }

        // allow tab to be draggable via the top margin of the tab body

        let drag_enabled = style
            .tab
            .tab_body
            .hidden_tab_bar_drag_height
            .is_none_or(|h| h > 0.0);
        if drag_enabled && !on_button {
            if !path.surface.is_main() {
                if drag_response.dragged_by(egui::PointerButton::Primary) {
                    ui.output_mut(|o| o.cursor_icon = CursorIcon::Grabbing);
                    self.begin_floating_window_drag(ui, state, path.surface, tabbar_rect.min);
                    if self.draggable_tabs
                        && self.dock_state[path.surface].num_tabs() == 1
                        && ui.input(|i| i.pointer.is_decidedly_dragging())
                    {
                        let active = self.dock_state[path]
                            .get_leaf()
                            .expect("This node must be a leaf")
                            .active;
                        self.try_initiate_tab_drag(ui, state, path, active);
                    }
                } else if drag_response.hovered() {
                    ui.output_mut(|o| o.cursor_icon = CursorIcon::Grab);
                }
            } else if self.draggable_tabs {
                if drag_response.hovered() {
                    ui.output_mut(|o| o.cursor_icon = CursorIcon::Grab);
                }
                let is_being_dragged = ui.ctx().is_being_dragged(drag_id)
                    && ui.input(|i| i.pointer.is_decidedly_dragging());
                if is_being_dragged {
                    ui.output_mut(|o| o.cursor_icon = CursorIcon::Grabbing);
                    let active = self.dock_state[path]
                        .get_leaf()
                        .expect("This node must be a leaf")
                        .active;
                    self.try_initiate_tab_drag(ui, state, path, active);
                }
            }
        }
    }

    fn tab_bar(
        &mut self,
        ui: &mut Ui,
        state: &mut State,
        path: NodePath,
        tab_viewer: &mut impl TabViewer<Tab = Tab>,
        fade_style: Option<&Style>,
        collapsed: bool,
    ) -> Rect {
        assert!(self.dock_state[path].is_leaf());

        let style = fade_style.unwrap_or_else(|| self.style.as_ref().unwrap());
        let (tabbar_outer_rect, tabbar_response) = ui.allocate_exact_size(
            vec2(ui.available_width(), style.tab_bar.height),
            Sense::hover(),
        );
        ui.painter().rect_filled(
            tabbar_outer_rect,
            style.tab_bar.corner_radius,
            style.tab_bar.bg_fill,
        );

        let full_tabbar_rect = tabbar_outer_rect;
        let fill_tab_bar = {
            let leaf = self
                .dock_state
                .leaf_mut(path)
                .expect("This node must be a leaf");
            tab_viewer
                .fill_tab_bar(&leaf.tabs)
                .unwrap_or(style.tab_bar.fill_tab_bar)
        };
        let mut tabbar_outer_rect = tabbar_outer_rect - style.tab_bar.inner_margin;
        let bar_return_rect = tabbar_outer_rect;
        if !fill_tab_bar {
            let px = ui.ctx().pixels_per_point().recip();
            ui.painter().hline(
                tabbar_outer_rect.x_range(),
                tabbar_outer_rect.bottom() - px,
                (px, style.tab_bar.hline_color),
            );
            tabbar_outer_rect = tabbar_outer_rect
                - egui::Margin {
                    left: 4,
                    right: 0,
                    top: 2,
                    bottom: 0,
                };
        }

        let mut available_width = tabbar_outer_rect.width();
        let scroll_bar_width = available_width;
        if available_width == 0.0 {
            return bar_return_rect;
        }

        // Reserve space for the buttons at the ends of the tab bar.

        if self.show_add_buttons {
            available_width -= Style::TAB_ADD_BUTTON_SIZE;
        }

        if self.show_leaf_close_all_buttons {
            available_width -= Style::TAB_CLOSE_ALL_BUTTON_SIZE;
        }

        if self.show_leaf_collapse_buttons {
            available_width -= Style::TAB_COLLAPSE_BUTTON_SIZE;
        }

        let base_available_width = available_width.at_least(0.0);
        let tab_count = self
            .dock_state
            .leaf_mut(path)
            .expect("This node must be a leaf")
            .tabs
            .len();
        let can_overflow_menu = style.tab_bar.show_overflow_menu && tab_count > 1;
        let actual_width_id = self
            .id
            .with((path.surface, path.node, "tab_bar_actual_width"));
        let prev_actual_width = ui.ctx().data(|d| d.get_temp::<f32>(actual_width_id));
        let reserved_overflow =
            can_overflow_menu && prev_actual_width.is_some_and(|w| w > base_available_width + 1.0);
        if reserved_overflow {
            available_width = (available_width - Style::TAB_OVERFLOW_BUTTON_SIZE).at_least(0.0);
        }

        let (actual_width, tab_hovered, active_tab_rect, clip_rect) = {
            let leaf = self
                .dock_state
                .leaf_mut(path)
                .expect("This node must be a leaf");

            let tabbar_inner_rect = Rect::from_min_size(
                (tabbar_outer_rect.min - pos2(-leaf.scroll, 0.0)
                    + vec2(
                        if self.show_leaf_collapse_buttons {
                            Style::TAB_COLLAPSE_BUTTON_SIZE
                        } else {
                            0.0
                        },
                        0.0,
                    ))
                .to_pos2(),
                vec2(tabbar_outer_rect.width(), tabbar_outer_rect.height()),
            );

            let tabs_ui = &mut ui.new_child(
                UiBuilder::new()
                    .max_rect(tabbar_inner_rect)
                    .layout(Layout::left_to_right(Align::Center))
                    .id_salt("tabs"),
            );

            let mut clip_rect = tabbar_outer_rect;
            clip_rect.set_width(available_width);
            if self.show_leaf_collapse_buttons {
                clip_rect = clip_rect.translate(vec2(Style::TAB_COLLAPSE_BUTTON_SIZE, 0.0));
            }
            tabs_ui.set_clip_rect(clip_rect);

            // Desired size for tabs in "expanded" mode.
            let prefered_width = fill_tab_bar.then_some(available_width / (leaf.tabs.len() as f32));

            let (tab_hovered, active_tab_rect) = self.tabs(
                tabs_ui,
                state,
                path,
                tab_viewer,
                tabbar_outer_rect,
                prefered_width,
                fade_style,
            );

            // Draw hline from tab end to edge of tab bar.
            let px = ui.ctx().pixels_per_point().recip();
            let style = fade_style.unwrap_or_else(|| self.style.as_ref().unwrap());

            let add_tab_align = style.buttons.add_tab_align;
            let tabs_right = tabs_ui.min_rect().right().min(clip_rect.right());

            ui.painter().hline(
                tabs_right..=tabbar_outer_rect.right(),
                tabbar_outer_rect.bottom() - px,
                (px, style.tab_bar.hline_color),
            );

            let measured_width = tabs_ui.min_rect().width();
            ui.ctx()
                .data_mut(|d| d.insert_temp(actual_width_id, measured_width));
            let show_overflow = can_overflow_menu && measured_width > base_available_width + 1.0;
            if show_overflow != reserved_overflow {
                ui.ctx().request_repaint();
            }

            let right_end_offset = if self.show_leaf_close_all_buttons {
                Style::TAB_CLOSE_ALL_BUTTON_SIZE
            } else {
                0.0
            } + if self.show_add_buttons
                && matches!(add_tab_align, TabAddAlign::Right)
            {
                Style::TAB_ADD_BUTTON_SIZE
            } else {
                0.0
            };

            if show_overflow {
                let overflow_rect = Rect::from_min_max(
                    pos2(
                        tabbar_outer_rect.right()
                            - right_end_offset
                            - Style::TAB_OVERFLOW_BUTTON_SIZE,
                        full_tabbar_rect.top(),
                    ),
                    pos2(
                        tabbar_outer_rect.right() - right_end_offset,
                        tabbar_outer_rect.bottom() - px,
                    ),
                );
                let visible_w = (base_available_width - Style::TAB_OVERFLOW_BUTTON_SIZE).at_least(0.0);
                let leaf_scroll = self.dock_state[path]
                    .get_leaf()
                    .map_or(0.0, |l| l.scroll);
                let bg = style.tab_bar.bg_fill;
                // Subtle fades at clipped edges so overflowing labels soften into the bar.
                if leaf_scroll + measured_width > visible_w + 1.0 {
                    let fade_w = 18.0_f32.min(visible_w * 0.25);
                    let fade_rect = Rect::from_min_max(
                        pos2(overflow_rect.left() - fade_w, full_tabbar_rect.top()),
                        pos2(overflow_rect.left(), tabbar_outer_rect.bottom() - px),
                    );
                    paint_horizontal_fade(ui.painter(), fade_rect, Color32::TRANSPARENT, bg);
                }
                if leaf_scroll < -1.0 {
                    let fade_w = 14.0_f32.min(visible_w * 0.2);
                    let fade_rect = Rect::from_min_max(
                        pos2(clip_rect.left(), full_tabbar_rect.top()),
                        pos2(clip_rect.left() + fade_w, tabbar_outer_rect.bottom() - px),
                    );
                    paint_horizontal_fade(ui.painter(), fade_rect, bg, Color32::TRANSPARENT);
                }
                // Solid backing behind the `▾` button covers any first-frame tab bleed.
                ui.painter().rect_filled(overflow_rect, CornerRadius::ZERO, bg);
                self.tab_overflow_menu(ui, path, tab_viewer, overflow_rect, fade_style);
            }

            // Add button at the ends of the tab bar.
            if self.show_add_buttons {
                let offset = match add_tab_align {
                    TabAddAlign::Left => {
                        (clip_rect.width() - tabs_ui.min_rect().width()).at_least(0.0)
                    }
                    TabAddAlign::Right => 0.0,
                } + if self.show_leaf_close_all_buttons {
                    Style::TAB_CLOSE_ALL_BUTTON_SIZE
                } else {
                    0.0
                };
                self.tab_plus(ui, path, tab_viewer, tabbar_outer_rect, offset, fade_style);
            }

            if self.show_leaf_close_all_buttons {
                // Current leaf contains non-closable tabs.
                let disabled = self
                    .dock_state
                    .leaf_mut(path)
                    .map(|leaf| !leaf.tabs.iter_mut().all(|tab| tab_viewer.is_closeable(tab)))
                    .expect("This node must be a leaf");

                // Current window contains non-closable tabs.
                let close_window_disabled = disabled
                    || !self.dock_state[path.surface].iter_mut().all(|node| {
                        node.get_leaf_mut().is_none_or(|leaf| {
                            leaf.tabs.iter_mut().all(|tab| tab_viewer.is_closeable(tab))
                        })
                    });

                self.tab_close_all(
                    ui,
                    path,
                    tabbar_outer_rect,
                    fade_style,
                    disabled,
                    close_window_disabled,
                )
            }

            if self.show_leaf_collapse_buttons {
                self.tab_collapse(ui, path, tabbar_outer_rect, fade_style, collapsed)
            }

            // Allow dragging a floating window from the empty portion of its top tab bar.
            if !path.surface.is_main() {
                let empty_left = tabs_right
                    + if self.show_add_buttons && matches!(add_tab_align, TabAddAlign::Left) {
                        Style::TAB_ADD_BUTTON_SIZE
                    } else {
                        0.0
                    };
                let right_buttons_width = right_end_offset
                    + if show_overflow {
                        Style::TAB_OVERFLOW_BUTTON_SIZE
                    } else {
                        0.0
                    };
                let empty_right = tabbar_outer_rect.right() - right_buttons_width;
                if empty_right > empty_left {
                    let drag_rect = Rect::from_min_max(
                        pos2(empty_left, full_tabbar_rect.top()),
                        pos2(empty_right, full_tabbar_rect.bottom()),
                    );
                    let drag_resp = ui.interact(
                        drag_rect,
                        self.id
                            .with((path.surface, "surface"))
                            .with((path.node, "node"))
                            .with("window_drag_bar"),
                        Sense::drag(),
                    );
                    if drag_resp.dragged_by(egui::PointerButton::Primary) {
                        ui.output_mut(|o| o.cursor_icon = CursorIcon::Grabbing);
                        self.begin_floating_window_drag(
                            ui,
                            state,
                            path.surface,
                            full_tabbar_rect.min,
                        );
                    } else if drag_resp.hovered() {
                        ui.output_mut(|o| o.cursor_icon = CursorIcon::Grab);
                    }
                }
            }

            (measured_width, tab_hovered, active_tab_rect, clip_rect)
        };

        let show_overflow = can_overflow_menu && actual_width > base_available_width + 1.0;
        let tabs_available_width = if show_overflow {
            (base_available_width - Style::TAB_OVERFLOW_BUTTON_SIZE).at_least(0.0)
        } else {
            base_available_width
        };

        // Keep a newly activated tab (clicked directly, picked from the overflow
        // menu, or activated programmatically) scrolled fully into view. Run for
        // 2 frames after activation so an inactive tab that grows when gaining
        // its active buttons also fits completely, without fighting manual scroll.
        let prev_active_id = self
            .id
            .with((path.surface, path.node, "tab_bar_prev_active"));
        let ensure_frames_id = self
            .id
            .with((path.surface, path.node, "tab_bar_ensure_visible"));
        let cur_active = self.dock_state[path]
            .get_leaf()
            .expect("This node must be a leaf")
            .active;
        let prev_active = ui.ctx().data(|d| d.get_temp::<TabIndex>(prev_active_id));
        let mut ensure_frames = ui
            .ctx()
            .data(|d| d.get_temp::<u8>(ensure_frames_id))
            .unwrap_or(0);
        if prev_active != Some(cur_active) {
            ui.ctx()
                .data_mut(|d| d.insert_temp(prev_active_id, cur_active));
            ensure_frames = 2;
        }
        if ensure_frames > 0 {
            ensure_frames -= 1;
            ui.ctx()
                .data_mut(|d| d.insert_temp(ensure_frames_id, ensure_frames));
            if let Some(active_rect) = active_tab_rect {
                let leaf = self.dock_state[path]
                    .get_leaf_mut()
                    .expect("This node must be a leaf");
                let vis_left = clip_rect.left();
                let vis_right = clip_rect.left() + tabs_available_width;
                let mut adjusted = false;
                if active_rect.right() > vis_right + 0.5 {
                    leaf.scroll -= active_rect.right() - vis_right;
                    adjusted = true;
                } else if active_rect.left() < vis_left - 0.5 {
                    leaf.scroll += vis_left - active_rect.left();
                    adjusted = true;
                }
                if adjusted {
                    ui.ctx().request_repaint();
                }
            }
        }

        self.tab_bar_scroll(
            ui,
            state,
            path,
            actual_width,
            tabs_available_width,
            scroll_bar_width,
            &tabbar_response,
            tab_hovered,
            fade_style,
        );

        bar_return_rect
    }

    #[allow(clippy::too_many_arguments)]
    fn tabs(
        &mut self,
        tabs_ui: &mut Ui,
        state: &mut State,
        path: NodePath,
        tab_viewer: &mut impl TabViewer<Tab = Tab>,
        tabbar_outer_rect: Rect,
        preferred_width: Option<f32>,
        fade: Option<&Style>,
    ) -> (bool, Option<Rect>) {
        let mut tab_hovered = false;
        let mut active_tab_rect = None;

        assert!(self.dock_state[path].is_leaf());

        let focused = self.dock_state.focused_leaf();
        let tabs_len = {
            let tabs = self.dock_state[path]
                .tabs()
                .expect("This node must be a leaf here");
            tabs.len()
        };

        for tab_index in 0..tabs_len {
            let id = self
                .id
                .with((path.surface, "surface"))
                .with((path.node, "node"))
                .with((tab_index, "tab"));
            let tab_index = TabIndex(tab_index);
            let is_being_dragged = tabs_ui.ctx().is_being_dragged(id)
                && tabs_ui.input(|i| i.pointer.is_decidedly_dragging())
                && self.draggable_tabs;

            if is_being_dragged {
                tabs_ui.output_mut(|o| o.cursor_icon = CursorIcon::Grabbing);
            }

            let (is_active, is_leaf_active, label, icon_size, tab_style, closeable, pop_out) = {
                let leaf = self.dock_state[path]
                    .get_leaf_mut()
                    .expect("This node must be a leaf");
                let style = fade.unwrap_or_else(|| self.style.as_ref().unwrap());
                let tab_style = tab_viewer
                    .leaf_tab_style_override(&leaf.tabs, &leaf.tabs[tab_index.0], &style.tab)
                    .unwrap_or_else(|| style.tab.clone());
                let is_leaf_active = leaf.active == tab_index;
                let show_buttons = !tab_style.buttons_on_active_only || is_leaf_active;
                (
                    is_leaf_active || is_being_dragged,
                    is_leaf_active,
                    tab_viewer.title(&mut leaf.tabs[tab_index.0]),
                    tab_viewer.tab_icon(&mut leaf.tabs[tab_index.0]),
                    tab_style,
                    tab_viewer.is_closeable(&leaf.tabs[tab_index.0]),
                    (show_buttons && tab_viewer.show_pop_out_button(&leaf.tabs[tab_index.0]))
                        .then(|| {
                            (
                                tab_viewer.pop_out_tooltip(&leaf.tabs[tab_index.0]),
                                tab_viewer.pop_out_docks_back(&leaf.tabs[tab_index.0]),
                            )
                        }),
                )
            };

            let can_close = self.show_close_buttons && closeable;
            let show_close_button =
                can_close && (!tab_style.buttons_on_active_only || is_leaf_active);

            let live_window_drag = !path.surface.is_main()
                && self.dock_state[path.surface].num_tabs() == 1;
            if is_being_dragged && live_window_drag {
                self.try_initiate_tab_drag(tabs_ui, state, path, tab_index);
            }
            let (response, title_id) = if is_being_dragged && !live_window_drag {
                let layer_id = LayerId::new(Order::Tooltip, id);
                let response = tabs_ui
                    .scope_builder(UiBuilder::new().layer_id(layer_id), |ui| {
                        let (resp, close_resp, pop_resp, icon_rect) = self.tab_title(
                            tab_viewer, ui,
                            &tab_style,
                            id,
                            label,
                            icon_size,
                            is_active && Some(path) == focused,
                            is_active,
                            is_being_dragged,
                            preferred_width,
                            show_close_button,
                            pop_out.clone(),
                            fade,
                        );
                        if let Some(ir) = icon_rect {
                            let leaf = self.dock_state[path]
                                .get_leaf_mut()
                                .expect("This node must be a leaf");
                            tab_viewer.paint_tab_icon(ui, &mut leaf.tabs[tab_index.0], ir);
                        }
                        (resp, close_resp, pop_resp)
                    })
                    .response;
                let title_id = response.id;

                let response =
                    tabs_ui.interact(response.rect, id.with("dragged"), Sense::click_and_drag());

                if let Some(delta) = self.try_initiate_tab_drag(tabs_ui, state, path, tab_index) {
                    tabs_ui
                        .ctx()
                        .transform_layer_shapes(layer_id, TSTransform::new(delta, 1.0));
                }

                (response, title_id)
            } else {
                if tab_index.0 != 0 {
                    tabs_ui.allocate_space(vec2(tab_style.spacing, 0.0));
                }
                let (mut response, close_response, pop_response, icon_rect) = self.tab_title(
                    tab_viewer, tabs_ui,
                    &tab_style,
                    id,
                    label,
                    icon_size,
                    is_active && Some(path) == focused,
                    is_active,
                    is_being_dragged,
                    preferred_width,
                    show_close_button,
                    pop_out.clone(),
                    fade,
                );
                if let Some(ir) = icon_rect {
                    let leaf = self.dock_state[path]
                        .get_leaf_mut()
                        .expect("This node must be a leaf");
                    tab_viewer.paint_tab_icon(tabs_ui, &mut leaf.tabs[tab_index.0], ir);
                }
                let title_id = response.id;
                let close_clicked = close_response.is_some_and(|res| res.clicked());
                if pop_response.is_some_and(|res| res.clicked()) {
                    let leaf = self.dock_state[path]
                        .get_leaf_mut()
                        .expect("This node must be a leaf");
                    tab_viewer.on_pop_out(&mut leaf.tabs[tab_index.0]);
                }
                let is_lonely_tab = self.dock_state[path.surface].num_tabs() == 1;

                if self.show_tab_name_on_hover {
                    let tabs = self.dock_state[path]
                        .tabs_mut()
                        .expect("This node must be a leaf");
                    let tab = &mut tabs[tab_index.0];
                    response = response.on_hover_ui(|ui| {
                        ui.label(tab_viewer.title(tab));
                    });
                }

                if self.tab_context_menus {
                    let eject_button =
                        Button::new(&self.dock_state.translations.tab_context_menu.eject_button);
                    let close_button =
                        Button::new(&self.dock_state.translations.tab_context_menu.close_button);
                    let hide_tab_bar_button = Button::new(
                        &self
                            .dock_state
                            .translations
                            .tab_context_menu
                            .hide_tab_bar_button,
                    );

                    response.context_menu(|ui| {
                        let leaf = self.dock_state[path]
                            .get_leaf_mut()
                            .expect("This node must be a leaf");
                        let tab = &mut leaf.tabs[tab_index.0];

                        tab_viewer.context_menu(ui, tab, path);
                        if (path.surface.is_main() || !is_lonely_tab)
                            && tab_viewer.allowed_in_windows(tab)
                            && tab_viewer.show_eject_in_context_menu(tab)
                            && ui.add(eject_button).clicked()
                        {
                            self.to_detach.push((path, tab_index).into());
                            ui.close();
                        }
                        if can_close && ui.add(close_button).clicked() {
                            match tab_viewer.on_close(tab) {
                                OnCloseResponse::Close => self.to_remove.push(TabRemoval::Tab(
                                    (path, tab_index).into(),
                                    ForcedRemoval(false),
                                )),
                                OnCloseResponse::Focus => {
                                    leaf.active = tab_index;
                                    self.new_focused = Some(path);
                                }
                                OnCloseResponse::Ignore => (),
                            }
                            ui.close();
                        }
                        if self.hidable_tab_bars && ui.add(hide_tab_bar_button).clicked() {
                            leaf.tab_bar_hidden = true;
                        }
                    });
                }

                if close_clicked {
                    self.to_remove.push(TabRemoval::Tab(
                        (path, tab_index).into(),
                        ForcedRemoval(false),
                    ));
                }

                if let Some(pos) = state.last_hover_pos {
                    // Use response.rect.contains instead of
                    // response.hovered as the dragged tab covers
                    // the underlying tab
                    if state.drag_start.is_some() && response.rect.contains(pos) {
                        self.tab_hover_rect = Some((response.rect, tab_index));
                    }
                }

                (response, title_id)
            };

            if response.hovered() {
                tab_hovered = true;
            }

            // Paint hline below each tab unless its active (or option says otherwise).
            let leaf = self.dock_state.leaf_mut(path).unwrap();
            let style = fade.unwrap_or_else(|| self.style.as_ref().unwrap());
            let tab_style = tab_viewer.leaf_tab_style_override(
                &leaf.tabs,
                &leaf.tabs[tab_index.0],
                &style.tab,
            );
            let tab = &mut leaf.tabs[tab_index.0];
            let tab_style = tab_style.as_ref().unwrap_or(&style.tab);

            if !is_active || tab_style.hline_below_active_tab_name {
                let px = tabs_ui.ctx().pixels_per_point().recip();
                tabs_ui.painter().hline(
                    response.rect.x_range(),
                    tabbar_outer_rect.bottom() - px,
                    (px, style.tab_bar.hline_color),
                );
            }

            if response.clicked()
                || (tabs_ui.memory(|m| m.has_focus(title_id))
                    && tabs_ui.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Space)))
            {
                leaf.active = tab_index;
                self.new_focused = Some(path);
            }

            if leaf.active == tab_index && !is_being_dragged {
                active_tab_rect = Some(response.rect);
            }

            tab_viewer.on_tab_button(tab, &response);

            if self.show_close_buttons && tab_viewer.is_closeable(tab) && response.middle_clicked()
            {
                self.to_remove.push(TabRemoval::Tab(
                    (path, tab_index).into(),
                    ForcedRemoval(false),
                ));
            }
        }

        (tab_hovered, active_tab_rect)
    }

    /// rustudio: draws the pinned `▾` overflow tab-picker button at the right end
    /// of an overflowing multi-tab leaf.
    fn tab_overflow_menu(
        &mut self,
        ui: &mut Ui,
        path: NodePath,
        tab_viewer: &mut impl TabViewer<Tab = Tab>,
        rect: Rect,
        fade_style: Option<&Style>,
    ) {
        let mut child = ui.new_child(
            UiBuilder::new()
                .max_rect(rect)
                .layout(Layout::left_to_right(Align::Center))
                .id_salt((path.surface, path.node, "tab_overflow")),
        );

        let (btn_rect, mut response) =
            child.allocate_exact_size(child.available_size(), Sense::click());
        response = response
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text("Show all tabs");

        let popup_id = child.id().with("tab_overflow_popup");
        let is_open = Popup::is_id_open(child.ctx(), popup_id);
        let style = fade_style.unwrap_or_else(|| self.style.as_ref().unwrap());
        let hot = response.hovered() || response.has_focus() || is_open;
        let color = if hot {
            style.buttons.close_tab_active_color
        } else {
            style.buttons.close_tab_color
        };

        if hot {
            let pill = btn_rect.shrink2(vec2(2.0, 3.0));
            child
                .painter()
                .rect_filled(pill, CornerRadius::same(3), style.buttons.close_tab_bg_fill);
        }

        let c = btn_rect.center();
        let stroke = Stroke::new(1.3_f32, color);
        child
            .painter()
            .line_segment([pos2(c.x - 3.5, c.y - 1.5), pos2(c.x, c.y + 2.0)], stroke);
        child
            .painter()
            .line_segment([pos2(c.x, c.y + 2.0), pos2(c.x + 3.5, c.y - 1.5)], stroke);

        Popup::from_toggle_button_response(&response)
            .id(popup_id)
            .align(egui::RectAlign::BOTTOM_END)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_min_width(168.0);
                let tabs_len = self.dock_state[path]
                    .tabs()
                    .map_or(0, |t| t.len());
                ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    for i in 0..tabs_len {
                        let tab_idx = TabIndex(i);
                        let (is_active, title, can_close) = {
                            let leaf = self
                                .dock_state
                                .leaf_mut(path)
                                .expect("This node must be a leaf");
                            let is_active = leaf.active == tab_idx;
                            let title = tab_viewer.title(&mut leaf.tabs[i]);
                            let can_close =
                                self.show_close_buttons && tab_viewer.is_closeable(&leaf.tabs[i]);
                            (is_active, title, can_close)
                        };

                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let close_w = if can_close { 20.0 } else { 0.0 };
                            let label_w = (ui.available_width() - close_w).at_least(80.0);
                            let (row_rect, row_resp) = ui.allocate_exact_size(
                                vec2(label_w, 22.0),
                                Sense::click(),
                            );
                            let row_resp = row_resp.on_hover_cursor(CursorIcon::PointingHand);
                            let bg = if row_resp.hovered() {
                                ui.visuals().widgets.hovered.bg_fill
                            } else if is_active {
                                ui.visuals().selection.bg_fill.gamma_multiply(0.35)
                            } else {
                                Color32::TRANSPARENT
                            };
                            if bg != Color32::TRANSPARENT {
                                ui.painter().rect_filled(row_rect, CornerRadius::same(3), bg);
                            }
                            // Active dot indicator
                            if is_active {
                                ui.painter().circle_filled(
                                    pos2(row_rect.left() + 8.0, row_rect.center().y),
                                    2.5,
                                    ui.visuals().selection.bg_fill,
                                );
                            }
                            let text_left = row_rect.left() + 17.0;
                            let max_w = (row_rect.right() - text_left - 4.0).at_least(20.0);
                            let galley = title.into_galley(
                                ui,
                                Some(egui::TextWrapMode::Truncate),
                                max_w,
                                TextStyle::Button,
                            );
                            let text_color = if is_active || row_resp.hovered() {
                                ui.visuals().strong_text_color()
                            } else {
                                ui.visuals().text_color()
                            };
                            ui.painter().add(TextShape::new(
                                pos2(text_left, row_rect.center().y - galley.size().y * 0.5),
                                galley,
                                text_color,
                            ));
                            if row_resp.clicked() {
                                if let Ok(leaf) = self.dock_state.leaf_mut(path) {
                                    leaf.active = tab_idx;
                                    self.new_focused = Some(path);
                                }
                                ui.close();
                            }

                            if can_close {
                                let (x_rect, x_resp) =
                                    ui.allocate_exact_size(vec2(18.0, 22.0), Sense::click());
                                let x_resp = x_resp
                                    .on_hover_cursor(CursorIcon::PointingHand)
                                    .on_hover_text("Close tab");
                                let x_hot = x_resp.hovered() || x_resp.has_focus();
                                if x_hot {
                                    ui.painter().rect_filled(
                                        x_rect.shrink2(vec2(1.0, 3.0)),
                                        CornerRadius::same(3),
                                        style.buttons.close_tab_bg_fill,
                                    );
                                }
                                let x_col = if x_hot {
                                    style.buttons.close_tab_active_color
                                } else {
                                    style.buttons.close_tab_color
                                };
                                let mut g = x_rect;
                                rect_set_size_centered(&mut g, Vec2::splat(7.5));
                                ui.painter().line_segment(
                                    [g.left_top(), g.right_bottom()],
                                    Stroke::new(1.0_f32, x_col),
                                );
                                ui.painter().line_segment(
                                    [g.right_top(), g.left_bottom()],
                                    Stroke::new(1.0_f32, x_col),
                                );
                                if x_resp.clicked() {
                                    self.to_remove.push(TabRemoval::Tab(
                                        (path, tab_idx).into(),
                                        ForcedRemoval(false),
                                    ));
                                    ui.close();
                                }
                            }
                        });
                    }
                });
            });
    }

    /// Draws the tab add button.
    #[allow(clippy::too_many_arguments)]
    fn tab_plus(
        &mut self,
        ui: &mut Ui,
        path: NodePath,
        tab_viewer: &mut impl TabViewer<Tab = Tab>,
        tabbar_outer_rect: Rect,
        offset: f32,
        fade_style: Option<&Style>,
    ) {
        let rect = Rect::from_min_max(
            tabbar_outer_rect.right_top() - vec2(Style::TAB_ADD_BUTTON_SIZE + offset, 0.0),
            tabbar_outer_rect.right_bottom() - vec2(offset, 2.0),
        );

        let ui = &mut ui.new_child(
            UiBuilder::new()
                .max_rect(rect)
                .layout(Layout::left_to_right(Align::Center))
                .id_salt((path.node, "tab_add")),
        );

        let (rect, mut response) = ui.allocate_exact_size(ui.available_size(), Sense::click());

        response = response.on_hover_cursor(CursorIcon::PointingHand);

        let style = fade_style.unwrap_or_else(|| self.style.as_ref().unwrap());
        let color = if response.hovered() || response.has_focus() {
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, style.buttons.add_tab_bg_fill);
            style.buttons.add_tab_active_color
        } else {
            style.buttons.add_tab_color
        };

        let mut plus_rect = rect;

        rect_set_size_centered(&mut plus_rect, Vec2::splat(Style::TAB_ADD_PLUS_SIZE));

        ui.painter().line_segment(
            [plus_rect.center_top(), plus_rect.center_bottom()],
            Stroke::new(1.0_f32, color),
        );
        ui.painter().line_segment(
            [plus_rect.right_center(), plus_rect.left_center()],
            Stroke::new(1.0_f32, color),
        );

        // Draw button left border.
        ui.painter().vline(
            rect.left(),
            rect.y_range(),
            Stroke::new(
                ui.ctx().pixels_per_point().recip(),
                style.buttons.add_tab_border_color,
            ),
        );

        let popup_id = ui.id().with("tab_add_popup");
        if self.show_add_popup {
            Popup::from_toggle_button_response(&response)
                .id(popup_id)
                .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    tab_viewer.add_popup(ui, path);
                });
        }

        if response.clicked() {
            tab_viewer.on_add(path);
        }
    }

    /// Draws the close all button.
    #[allow(clippy::too_many_arguments)]
    #[allow(unused_assignments)]
    fn tab_close_all(
        &mut self,
        ui: &mut Ui,
        path: NodePath,
        tabbar_outer_rect: Rect,
        fade_style: Option<&Style>,
        disabled: bool,
        close_window_disabled: bool,
    ) {
        let rect = Rect::from_min_max(
            tabbar_outer_rect.right_top() - vec2(Style::TAB_CLOSE_ALL_BUTTON_SIZE, 0.0),
            tabbar_outer_rect.right_bottom() - vec2(0.0, 2.0),
        );

        let ui = &mut ui.new_child(
            UiBuilder::new()
                .max_rect(rect)
                .layout(Layout::left_to_right(Align::Center))
                .id_salt((path.node, "tab_close_all")),
        );

        let (rect, mut response) = ui.allocate_exact_size(ui.available_size(), Sense::click());

        let style = fade_style.unwrap_or_else(|| self.style.as_ref().unwrap());

        // Whether we're on "secondary button mode" due to modifier keys
        let on_secondary_button = self.is_on_secondary_button(path.surface, ui, &response);

        let mut stroke_color = if disabled {
            style.buttons.close_all_tabs_disabled_color
        } else if response.hovered() || response.has_focus() {
            if !(close_window_disabled && on_secondary_button) {
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::ZERO,
                    style.buttons.close_all_tabs_bg_fill,
                );
            }
            style.buttons.close_all_tabs_active_color
        } else {
            style.buttons.close_all_tabs_color
        };

        let mut close_all_rect = rect;

        rect_set_size_centered(&mut close_all_rect, Vec2::splat(Style::TAB_CLOSE_ALL_SIZE));

        if !disabled {
            response = response.on_hover_cursor(CursorIcon::PointingHand);
        }

        if on_secondary_button {
            // Close the entire window
            if close_window_disabled {
                stroke_color = style.buttons.close_all_tabs_disabled_color;
                response = response
                    .on_hover_cursor(CursorIcon::NotAllowed)
                    .on_hover_text(
                        self.dock_state
                            .translations
                            .leaf
                            .close_all_button_disabled_tooltip
                            .as_str(),
                    );
            }
            Self::draw_close_window_symbol(ui, stroke_color, close_all_rect);
        } else {
            // Close all tabs in this leaf
            if !disabled {
                if !path.surface.is_main() && self.secondary_button_context_menu {
                    response.context_menu(|ui| {
                        ui.add_enabled_ui(!close_window_disabled, |ui| {
                            if ui
                                .button(&self.dock_state.translations.leaf.close_all_button)
                                .on_disabled_hover_text(
                                    self.dock_state
                                        .translations
                                        .leaf
                                        .close_all_button_disabled_tooltip
                                        .as_str(),
                                )
                                .clicked()
                            {
                                self.to_remove.push(TabRemoval::Window(path.surface));
                            }
                        });
                    });
                }
            } else {
                response = response
                    .on_hover_cursor(CursorIcon::NotAllowed)
                    .on_hover_text(
                        self.dock_state
                            .translations
                            .leaf
                            .close_button_disabled_tooltip
                            .as_str(),
                    );
            }

            if response.clicked() {
                if on_secondary_button {
                    if !close_window_disabled {
                        self.to_remove.push(TabRemoval::Window(path.surface));
                    }
                } else if !disabled {
                    self.to_remove.push(TabRemoval::Node(path));
                }
            }

            ui.painter().line_segment(
                [close_all_rect.left_top(), close_all_rect.right_bottom()],
                Stroke::new(1.0_f32, stroke_color),
            );
            ui.painter().line_segment(
                [close_all_rect.right_top(), close_all_rect.left_bottom()],
                Stroke::new(1.0_f32, stroke_color),
            );
        }

        // Draw button left border.
        ui.painter().vline(
            rect.left(),
            rect.y_range(),
            Stroke::new(
                ui.ctx().pixels_per_point().recip(),
                style.buttons.close_all_tabs_border_color,
            ),
        );

        if !disabled && !on_secondary_button {
            response = self.show_tooltip_hints(path.surface, response);
        }
    }

    /// Draws the collapse button.
    fn tab_collapse(
        &mut self,
        ui: &mut Ui,
        path: NodePath,
        tabbar_outer_rect: Rect,
        fade_style: Option<&Style>,
        collapsed: bool,
    ) {
        let rect = Rect::from_min_max(
            tabbar_outer_rect.left_top(),
            tabbar_outer_rect.left_bottom() + vec2(Style::TAB_COLLAPSE_BUTTON_SIZE, 0.0),
        );

        let ui = &mut ui.new_child(
            UiBuilder::new()
                .max_rect(rect)
                .layout(Layout::left_to_right(Align::Center))
                .id_salt((path.node, "tab_collapse")),
        );

        let (rect, mut response) = ui.allocate_exact_size(ui.available_size(), Sense::click());

        response = response.on_hover_cursor(CursorIcon::PointingHand);

        let style = fade_style.unwrap_or_else(|| self.style.as_ref().unwrap());

        // Whether we're on "secondary button mode" due to modifier keys
        let on_secondary_button = self.is_on_secondary_button(path.surface, ui, &response);

        let color = if response.hovered() || response.has_focus() {
            ui.painter().rect_filled(
                rect,
                CornerRadius::ZERO,
                style.buttons.collapse_tabs_bg_fill,
            );
            style.buttons.collapse_tabs_active_color
        } else {
            style.buttons.collapse_tabs_color
        };

        let mut arrow_rect = rect;
        rect_set_size_centered(&mut arrow_rect, Vec2::splat(Style::TAB_COLLAPSE_ARROW_SIZE));

        if on_secondary_button {
            // Collapse the entire window
            Self::draw_chevron_down(ui, style, color, arrow_rect);
        } else {
            // Draw arrow.
            Self::draw_arrow(collapsed, ui, color, arrow_rect);
        }

        // Draw button right border.
        ui.painter().vline(
            rect.right(),
            rect.y_range(),
            Stroke::new(
                ui.ctx().pixels_per_point().recip(),
                style.buttons.collapse_tabs_border_color,
            ),
        );

        if response.clicked() {
            if on_secondary_button {
                self.window_toggle_minimized(path.surface);
            } else {
                self.dock_state[path].set_collapsed(!collapsed);
                self.dock_state[path.surface].node_update_collapsed(path.node);
                self.window_update_collapsed(path);
            }
        }

        if !path.surface.is_main() && self.secondary_button_context_menu {
            response.context_menu(|ui| {
                if ui
                    .button(&self.dock_state.translations.leaf.minimize_button)
                    .clicked()
                {
                    ui.close();
                    self.window_toggle_minimized(path.surface);
                }
            });
        }

        if !on_secondary_button {
            self.show_tooltip_hints(path.surface, response);
        }
    }

    fn show_tooltip_hints(&mut self, surface_index: SurfaceIndex, response: Response) -> Response {
        if !surface_index.is_main()
            && self.show_secondary_button_hint
            && (self.secondary_button_context_menu || self.secondary_button_on_modifier)
        {
            let hint = if self.secondary_button_context_menu && self.secondary_button_on_modifier {
                &self
                    .dock_state
                    .translations
                    .leaf
                    .minimize_button_modifier_menu_hint
            } else if self.secondary_button_context_menu {
                &self.dock_state.translations.leaf.minimize_button_menu_hint
            } else {
                &self
                    .dock_state
                    .translations
                    .leaf
                    .minimize_button_modifier_hint
            };
            return response.on_hover_text(hint);
        }
        response
    }

    fn is_on_secondary_button(
        &self,
        surface_index: SurfaceIndex,
        ui: &mut Ui,
        response: &Response,
    ) -> bool {
        !surface_index.is_main()
            && self.secondary_button_on_modifier
            && ui.input(|i| {
                i.modifiers
                    .matches_logically(self.secondary_button_modifiers)
            })
            && (response.hovered() || response.has_focus() || response.is_pointer_button_down_on())
    }

    fn draw_close_window_symbol(ui: &mut Ui, stroke_color: Color32, close_all_rect: Rect) {
        ui.painter().add(Shape::line(
            vec![
                close_all_rect
                    .right_center()
                    .lerp(close_all_rect.right_bottom(), 0.5),
                close_all_rect.right_bottom(),
                close_all_rect.left_bottom(),
                close_all_rect.left_top(),
                close_all_rect
                    .center_top()
                    .lerp(close_all_rect.left_top(), 0.5),
            ],
            Stroke::new(1.0_f32, stroke_color),
        ));
        ui.painter().line_segment(
            [close_all_rect.center_top(), close_all_rect.right_center()],
            Stroke::new(1.0_f32, stroke_color),
        );
        ui.painter().line_segment(
            [close_all_rect.center(), close_all_rect.right_top()],
            Stroke::new(1.0_f32, stroke_color),
        );
    }

    /// Checks if a drag has exceeded the movement threshold, and if so,
    /// stores DragData for the given tab. Returns the drag delta if stored.
    fn try_initiate_tab_drag(
        &self,
        ui: &Ui,
        state: &mut State,
        path: NodePath,
        tab_index: TabIndex,
    ) -> Option<Vec2> {
        let pointer_pos = ui.ctx().pointer_interact_pos()?;
        if !path.surface.is_main() && self.dock_state[path.surface].num_tabs() == 1 {
            self.begin_floating_window_drag(
                ui,
                state,
                path.surface,
                self.dock_state[path].rect().unwrap().min,
            );
        }
        let start = *state.drag_start.get_or_insert(pointer_pos);
        let delta = pointer_pos - start;
        (delta.x.abs() > 30.0 || delta.y.abs() > 6.0).then(|| {
            ui.memory_mut(|mem| {
                mem.data.insert_temp(
                    self.id.with("drag_data"),
                    Some(DragData {
                        src: TreeComponent::Tab((path, tab_index).into()),
                        rect: self.dock_state[path].rect().unwrap(),
                    }),
                );
            });
            delta
        })
    }

    fn draw_arrow(collapsed: bool, ui: &mut Ui, color: Color32, arrow_rect: Rect) {
        ui.painter().add(Shape::convex_polygon(
            if collapsed {
                // Arrow pointing rightwards.
                vec![
                    arrow_rect.left_top(),
                    arrow_rect.right_center(),
                    arrow_rect.left_bottom(),
                ]
            } else {
                // Arrow pointing downwards.
                vec![
                    arrow_rect.left_top(),
                    arrow_rect.right_top(),
                    arrow_rect.center_bottom(),
                ]
            },
            color,
            Stroke::NONE,
        ));
    }

    fn draw_chevron_down(ui: &mut Ui, style: &Style, color: Color32, arrow_rect: Rect) {
        ui.painter().add(Shape::convex_polygon(
            // Arrow pointing downwards.
            vec![
                arrow_rect.left_top(),
                arrow_rect.right_top(),
                arrow_rect.center(),
            ],
            color,
            Stroke::NONE,
        ));

        // Chevron pointing downwards.
        ui.painter().add(Shape::convex_polygon(
            vec![
                arrow_rect.left_center(),
                arrow_rect.right_center(),
                arrow_rect.center_bottom(),
            ],
            color,
            Stroke::NONE,
        ));
        let color = style.buttons.minimize_window_bg_fill;
        ui.painter().add(Shape::convex_polygon(
            vec![
                arrow_rect
                    .left_center()
                    .lerp(arrow_rect.right_center(), 0.25),
                arrow_rect
                    .left_center()
                    .lerp(arrow_rect.right_center(), 0.75),
                arrow_rect.center().lerp(arrow_rect.center_bottom(), 0.5),
            ],
            color,
            Stroke::NONE,
        ));
    }

    /// Updates the collapsed state of the node and its parents.
    fn window_update_collapsed(&mut self, path: NodePath) {
        let surface = &mut self.dock_state[path.surface];
        let collapsed = surface[path.node].is_collapsed();
        if !collapsed {
            if let Some(window_state) = self.dock_state.get_window_state_mut(path.surface) {
                window_state.set_new(true);
            }
        } else if surface.root_node().is_some_and(|root| root.is_collapsed()) {
            let root_index = NodeIndex::root();
            let surface_height = if surface.root_node().is_some() {
                surface[root_index].rect().unwrap().height()
            } else {
                0.0
            };
            if let Some(window_state) = self.dock_state.get_window_state_mut(path.surface) {
                window_state.set_expanded_height(surface_height);
            }
        }
    }

    /// * `active` means "the tab that is opened in the parent panel".
    /// * `focused` means "the tab that was last interacted with".
    ///
    /// Returns the main button response plus the response of the close button, if any.
    #[allow(clippy::too_many_arguments)]
    fn tab_title(
        &mut self,
        tab_viewer: &impl TabViewer,
        ui: &mut Ui,
        tab_style: &TabStyle,
        id: Id,
        label: WidgetText,
        icon_size: Option<f32>,
        focused: bool,
        active: bool,
        is_being_dragged: bool,
        preferred_width: Option<f32>,
        show_close_button: bool,
        pop_out: Option<(String, bool)>,
        fade: Option<&Style>,
    ) -> (Response, Option<Response>, Option<Response>, Option<Rect>) {
        let style = fade.unwrap_or_else(|| self.style.as_ref().unwrap());
        let x_spacing = 7.0;
        let icon_gap = 5.0;
        let icon_extra = icon_size.map_or(0.0, |s| s + icon_gap);
        let tab_h = ui.available_height();
        let close_button_size = if show_close_button {
            Style::TAB_CLOSE_BUTTON_SIZE.min(tab_h)
        } else {
            0.0
        };

        // rustudio: the pop-out button sits just left of the close button.
        let pop_button_size = if pop_out.is_some() {
            (Style::TAB_CLOSE_BUTTON_SIZE.min(tab_h) * 0.9).round()
        } else {
            0.0
        };

        let full_label = label.text().to_owned();
        let max_text_width = match preferred_width {
            Some(pw) => (pw - icon_extra - 2.0 * x_spacing - close_button_size - pop_button_size)
                .at_least(32.0),
            None => 180.0,
        };
        let galley = label.into_galley(
            ui,
            Some(egui::TextWrapMode::Truncate),
            max_text_width,
            TextStyle::Button,
        );
        let elided = galley.elided;
        let text_width = galley.size().x + icon_extra + 2.0 * x_spacing;

        // Compute total width of the tab bar.
        let minimum_width = tab_style
            .minimum_width
            .unwrap_or(0.0)
            .at_least(text_width + close_button_size + pop_button_size);
        let tab_width = preferred_width.unwrap_or(0.0).at_least(minimum_width);

        let (_, tab_rect) = ui.allocate_space(vec2(tab_width, tab_h));
        let mut response = ui.interact(tab_rect, id, Sense::click_and_drag());
        if ui.ctx().dragged_id().is_none() && self.draggable_tabs {
            response = response.on_hover_cursor(CursorIcon::Grab);
        }
        if elided && !self.show_tab_name_on_hover {
            response = response.on_hover_text(full_label);
        }

        let tab_style = if focused || is_being_dragged {
            if response.has_focus() {
                &tab_style.focused_with_kb_focus
            } else {
                &tab_style.focused
            }
        } else if active {
            if response.has_focus() {
                &tab_style.active_with_kb_focus
            } else {
                &tab_style.active
            }
        } else if response.hovered() {
            &tab_style.hovered
        } else if response.has_focus() {
            &tab_style.inactive_with_kb_focus
        } else {
            &tab_style.inactive
        };

        // Draw the full tab first and then the stroke on top to avoid the stroke
        // mixing with the background color.
        let painted = active && tab_viewer.paint_active_tab_background(ui, tab_rect);
        if !painted && tab_style.bg_fill != Color32::TRANSPARENT {
            ui.painter()
                .rect_filled(tab_rect, tab_style.corner_radius, tab_style.bg_fill);
        }
        let stroke_rect = rect_stroke_box(tab_rect, 1.0);
        if tab_style.outline_color != Color32::TRANSPARENT {
            ui.painter().rect_stroke(
                stroke_rect,
                tab_style.corner_radius,
                Stroke::new(1.0_f32, tab_style.outline_color),
                StrokeKind::Inside,
            );
        }
        if active && !painted && !is_being_dragged && tab_style.bg_fill != Color32::TRANSPARENT {
            // Make the tab name area connect with the tab ui area.
            ui.painter().hline(
                RangeInclusive::new(
                    stroke_rect.min.x + f32::max(tab_style.corner_radius.sw.into(), 1.5),
                    stroke_rect.max.x - f32::max(tab_style.corner_radius.se.into(), 1.5),
                ),
                stroke_rect.bottom(),
                Stroke::new(2.0_f32, tab_style.bg_fill),
            );
        }

        let mut text_rect = tab_rect;
        text_rect.set_width(text_rect.width() - close_button_size - pop_button_size);
        let content_w = galley.size().x + icon_extra;
        let center = Align2::CENTER_CENTER.pos_in_rect(&text_rect.shrink2(vec2(x_spacing, 0.0)));
        let start_x = center.x - content_w / 2.0;
        let icon_rect = icon_size.map(|s| {
            Rect::from_center_size(pos2(start_x + s * 0.5, center.y), Vec2::splat(s))
        });
        let text_pos = pos2(start_x + icon_extra, center.y - galley.size().y / 2.0);

        ui.painter()
            .add(TextShape::new(text_pos, galley, tab_style.text_color));

        // rustudio: the pop-out button (a box with an arrow leaving it).
        let pop_response = pop_out.map(|(tip, back)| {
            let mut pop_rect = tab_rect;
            pop_rect.set_left(text_rect.right());
            pop_rect.set_right(text_rect.right() + pop_button_size);
            pop_rect = Rect::from_center_size(pop_rect.center(), Vec2::splat(pop_button_size));
            let pop_response = ui
                .interact(pop_rect, id.with("pop-out-button"), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text(tip);
            let hot = pop_response.hovered() || pop_response.has_focus();
            let color = if hot {
                style.buttons.close_tab_active_color
            } else {
                style.buttons.close_tab_color
            };
            if hot {
                ui.painter().rect_filled(pop_rect, 2.0, style.buttons.close_tab_bg_fill);
            }
            let mut g = pop_rect;
            rect_set_size_centered(&mut g, Vec2::splat(Style::TAB_CLOSE_X_SIZE + 1.0));
            let stroke = Stroke::new(1.0_f32, color);
            let p = ui.painter();
            // An open box (top and right edges broken where the arrow leaves).
            let mid = g.left() + g.width() * 0.5;
            let midy = g.top() + g.height() * 0.5;
            p.line_segment([g.left_top(), pos2(mid, g.top())], stroke);
            p.line_segment([g.left_top(), g.left_bottom()], stroke);
            p.line_segment([g.left_bottom(), g.right_bottom()], stroke);
            p.line_segment([g.right_bottom(), pos2(g.right(), midy)], stroke);
            // The arrow, from the middle out through the top-right corner
            // (or, docking back, from that corner into the middle).
            let corner = g.right_top() + vec2(1.0, -1.0);
            p.line_segment([g.center(), corner], stroke);
            if back {
                let c = g.center();
                p.line_segment([c, c + vec2(4.0, 0.0)], stroke);
                p.line_segment([c, c + vec2(0.0, -4.0)], stroke);
            } else {
                p.line_segment([corner, corner + vec2(-4.0, 0.0)], stroke);
                p.line_segment([corner, corner + vec2(0.0, 4.0)], stroke);
            }
            pop_response
        });

        let close_response = show_close_button.then(|| {
            let mut close_button_rect = tab_rect;
            close_button_rect.set_left(text_rect.right() + pop_button_size);
            close_button_rect =
                Rect::from_center_size(close_button_rect.center(), Vec2::splat(close_button_size));

            let close_response = ui
                .interact(close_button_rect, id.with("close-button"), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);

            let color = if close_response.hovered() || close_response.has_focus() {
                style.buttons.close_tab_active_color
            } else {
                style.buttons.close_tab_color
            };

            if close_response.hovered() || close_response.has_focus() {
                let mut corner_radius = tab_style.corner_radius;
                corner_radius.nw = 0;
                corner_radius.sw = 0;

                ui.painter().rect_filled(
                    close_button_rect,
                    corner_radius,
                    style.buttons.close_tab_bg_fill,
                );
            }

            let mut x_rect = close_button_rect;
            rect_set_size_centered(&mut x_rect, Vec2::splat(Style::TAB_CLOSE_X_SIZE));
            ui.painter().line_segment(
                [x_rect.left_top(), x_rect.right_bottom()],
                Stroke::new(1.0_f32, color),
            );
            ui.painter().line_segment(
                [x_rect.right_top(), x_rect.left_bottom()],
                Stroke::new(1.0_f32, color),
            );

            close_response
        });

        (response, close_response, pop_response, icon_rect)
    }

    #[allow(clippy::too_many_arguments)]
    fn tab_bar_scroll(
        &mut self,
        ui: &mut Ui,
        state: &State,
        path: NodePath,
        actual_width: f32,
        available_width: f32,
        scroll_bar_width: f32,
        tabbar_response: &Response,
        tab_hovered: bool,
        fade_style: Option<&Style>,
    ) {
        if available_width <= 0.0 {
            return;
        }

        let leaf = self.dock_state[path]
            .get_leaf_mut()
            .expect("This node must be a leaf");
        let overflow = (actual_width - available_width).at_least(0.0);
        let style = fade_style.unwrap_or_else(|| self.style.as_ref().unwrap());

        // Compare to 1.0 and not 0.0 to avoid drawing a scroll bar due
        // to floating point precision issue during tab drawing.
        if overflow > 1.0 {
            if style.tab_bar.show_scroll_bar_on_overflow {
                // Draw scroll bar
                let bar_height = 7.5;
                let (scroll_bar_rect, _scroll_bar_response) = ui.allocate_exact_size(
                    vec2(scroll_bar_width, bar_height),
                    Sense::click_and_drag(),
                );

                // Compute scroll bar handle position and size.
                let overflow_ratio = actual_width / available_width;
                let scroll_ratio = -leaf.scroll / overflow;

                let scroll_bar_handle_size = overflow_ratio.recip() * scroll_bar_rect.width();
                let scroll_bar_handle_start = lerp(
                    scroll_bar_rect.left()..=scroll_bar_rect.right() - scroll_bar_handle_size,
                    scroll_ratio,
                );
                let scroll_bar_handle_rect = Rect::from_min_size(
                    pos2(scroll_bar_handle_start, scroll_bar_rect.min.y),
                    vec2(scroll_bar_handle_size, bar_height),
                );

                let scroll_bar_handle_response = ui.interact(
                    scroll_bar_handle_rect,
                    self.id.with((path.node, "node")),
                    Sense::drag(),
                );

                // Coefficient to apply to input displacements so that we move the scroll by the correct amount.
                let points_to_scroll_coefficient =
                    overflow / (scroll_bar_rect.width() - scroll_bar_handle_size);

                leaf.scroll -=
                    scroll_bar_handle_response.drag_delta().x * points_to_scroll_coefficient;

                if let Some(pos) = state.last_hover_pos
                    && scroll_bar_rect.contains(pos)
                {
                    leaf.scroll += ui.input(|i| i.smooth_scroll_delta.y + i.smooth_scroll_delta.x)
                        * points_to_scroll_coefficient;
                }

                // Draw the bar.
                ui.painter()
                    .rect_filled(scroll_bar_rect, 0.0, ui.visuals().extreme_bg_color);

                ui.painter().rect_filled(
                    scroll_bar_handle_rect,
                    bar_height / 2.0,
                    ui.visuals()
                        .widgets
                        .style(&scroll_bar_handle_response)
                        .bg_fill,
                );
            }

            // Handle user input.
            if tabbar_response.hovered() || tab_hovered {
                leaf.scroll += ui.input(|i| i.smooth_scroll_delta.y + i.smooth_scroll_delta.x);
            }
        }

        leaf.scroll = leaf.scroll.clamp(-overflow, 0.0);
    }

    #[allow(clippy::too_many_arguments)]
    fn tab_body(
        &mut self,
        ui: &mut Ui,
        state: &State,
        path: NodePath,
        tab_viewer: &mut impl TabViewer<Tab = Tab>,
        spacing: Vec2,
        tabbar_rect: Rect,
        fade: Option<(&Style, f32)>,
        collapsed: bool,
    ) {
        let (body_rect, _body_response) =
            ui.allocate_exact_size(ui.available_size_before_wrap(), Sense::hover());

        let leaf = self
            .dock_state
            .leaf_mut(path)
            .expect("This node must be a leaf");
        let LeafNode {
            rect,
            viewport,
            tabs,
            active,
            ..
        } = leaf;
        if !tabs.is_empty() && active.0 >= tabs.len() {
            active.0 = tabs.len() - 1;
        }
        if !collapsed && let Some(tab) = tabs.get_mut(active.0) {
            if *viewport != body_rect {
                *viewport = body_rect;
                tab_viewer.on_rect_changed(tab);
            }

            if ui.input(|i| i.pointer.any_click())
                && let Some(pos) = state.last_hover_pos
                && body_rect.contains(pos)
                && !tabbar_rect.contains(pos)
                && Some(ui.layer_id()) == ui.ctx().layer_id_at(pos)
            {
                self.new_focused = Some(path);
            }

            let (style, fade_factor) = fade.unwrap_or_else(|| (self.style.as_ref().unwrap(), 1.0));
            let tabs_styles = tab_viewer.tab_style_override(tab, &style.tab);

            let tabs_style = tabs_styles.as_ref().unwrap_or(&style.tab);

            if tab_viewer.clear_background(tab) {
                ui.painter().rect_filled(
                    body_rect,
                    tabs_style.tab_body.corner_radius,
                    tabs_style.tab_body.bg_fill,
                );
            }

            // Construct a new ui with the correct tab id.
            //
            // We are forced to use `Ui::new` because other methods (eg: push_id) always mix
            // the provided id with their own which would cause tabs to change id when moved
            // from node to node.
            let id = tab_body_id(self.id, path, tab_viewer.id(tab));
            ui.ctx().check_for_id_clash(id, body_rect, "a tab with id");
            let ui = &mut Ui::new(
                ui.ctx().clone(),
                id,
                UiBuilder::new().max_rect(body_rect).layer_id(ui.layer_id()),
            );
            ui.set_clip_rect(Rect::from_min_max(ui.cursor().min, ui.clip_rect().max));

            // Use initial spacing for ui.
            ui.spacing_mut().item_spacing = spacing;

            // Offset the background rectangle up to hide the top border behind the clip rect.
            // To avoid anti-aliasing lines when the stroke width is not divisible by two, we
            // need to calculate the effective anti-aliased stroke width.
            let effective_stroke_width = (tabs_style.tab_body.stroke.width / 2.0).ceil() * 2.0;
            let tab_body_rect = Rect::from_min_max(
                ui.clip_rect().min - vec2(0.0, effective_stroke_width),
                ui.clip_rect().max,
            );
            ui.painter().rect_stroke(
                rect_stroke_box(tab_body_rect, tabs_style.tab_body.stroke.width),
                tabs_style.tab_body.corner_radius,
                tabs_style.tab_body.stroke,
                StrokeKind::Inside,
            );

            ScrollArea::new(tab_viewer.scroll_bars(tab)).show(ui, |ui| {
                Frame::new()
                    .inner_margin(tabs_style.tab_body.inner_margin)
                    .show(ui, |ui| {
                        if fade_factor != 1.0 {
                            fade_visuals(ui.visuals_mut(), fade_factor);
                        }
                        let available_rect = ui.available_rect_before_wrap();
                        ui.expand_to_include_rect(available_rect);
                        tab_viewer.ui(ui, tab);
                    });
            });
        }

        // change hover destination
        if let Some(pointer) = state.last_hover_pos {
            // Prevent borrow checker issues.
            let rect = rect.to_owned();

            // if the dragged tab isn't allowed in a window,
            // it's unnecessary to change the hover state
            let is_dragged_valid = match &state.dnd {
                Some(DragDropState {
                    drag: DragData { src, .. },
                    ..
                }) => match *src {
                    TreeComponent::Tab(src_path) => {
                        if let Node::Leaf(leaf) =
                            &mut self.dock_state[src_path.surface][src_path.node]
                        {
                            tab_viewer.allowed_in_windows(&mut leaf.tabs[src_path.tab.0])
                                || path.surface == SurfaceIndex::main()
                        } else {
                            true
                        }
                    }
                    _ => unreachable!("collections of nodes can't be dragged (yet)"),
                },
                _ => true,
            };

            // Use rect.contains instead of response.hovered as the dragged tab covers
            // the underlying responses.
            // The moving window follows the pointer, so let the surfaces beneath
            // it supply docking targets instead of targeting its own tab bar.
            let moving_source = state.floating_drag
                .is_some_and(|(surface, _, _)| surface == path.surface);
            if state.drag_start.is_some() && rect.contains(pointer) && is_dragged_valid
                && !moving_source
            {
                let on_title_bar = tabbar_rect.contains(pointer);
                let (dst, tab) = {
                    match self.tab_hover_rect {
                        Some((rect, tab_index)) => {
                            (TreeComponent::Tab((path, tab_index).into()), Some(rect))
                        }
                        None => (
                            TreeComponent::Node(path),
                            on_title_bar.then_some(tabbar_rect),
                        ),
                    }
                };

                ui.memory_mut(|mem| {
                    mem.data.insert_temp(
                        self.id.with("hover_data"),
                        Some(HoverData { rect, dst, tab }),
                    );
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::tab_body_id;
    use crate::{NodeIndex, NodePath, SurfaceIndex};
    use egui::Id;

    #[test]
    fn tab_body_ids_differ_between_surfaces() {
        let dock_area_id = Id::new("dock-area");
        let tab_id = Id::new("same-tab");
        let node = NodeIndex::root();

        let main = NodePath {
            surface: SurfaceIndex::main(),
            node,
        };
        let detached = NodePath {
            surface: SurfaceIndex(1),
            node,
        };

        assert_ne!(
            tab_body_id(dock_area_id, main, tab_id),
            tab_body_id(dock_area_id, detached, tab_id)
        );
    }
}
