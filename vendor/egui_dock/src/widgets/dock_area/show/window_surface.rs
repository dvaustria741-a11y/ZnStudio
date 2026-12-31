use egui::{
    Align, Color32, CornerRadius, CursorIcon, Frame, Layout, PointerButton, Pos2, Rect, Response,
    RichText, Sense, Shape, Stroke, Ui, UiBuilder, Vec2, WidgetText, pos2, vec2,
};

use crate::{
    DockArea, NodeIndex, Style, SurfaceIndex, TabViewer,
    dock_area::{state::State, tab_removal::TabRemoval},
    utils::{fade_visuals, rect_set_size_centered},
};

impl<Tab> DockArea<'_, Tab> {
    pub(super) fn show_window_surface(
        &mut self,
        ui: &Ui,
        surf_index: SurfaceIndex,
        tab_viewer: &mut impl TabViewer<Tab = Tab>,
        state: &mut State,
        fade_style: Option<(&Style, f32, SurfaceIndex)>,
    ) {
        // Restored layouts can contain a window whose last tab was removed.
        // Discard it before looking up a title or rendering its node tree.
        if self.dock_state[surf_index].num_tabs() == 0 {
            self.dock_state.remove_surface(surf_index);
            return;
        }

        // Construct egui window
        let id = format!("window {surf_index:?}").into();
        let bounds = self.window_bounds.unwrap();
        let open = true;
        if let Some((surface, origin, pointer_origin)) = state.floating_drag
            && surface == surf_index
            && let Some(pointer) = ui.ctx().pointer_interact_pos()
        {
            self.dock_state.get_window_state_mut(surf_index).unwrap()
                .set_position(origin + (pointer - pointer_origin));
        }
        let window = self
            .dock_state
            .get_window_state_mut(surf_index)
            .unwrap()
            .create_window(id, bounds);

        // Calculate fading of the window (if any)
        let (fade_factor, fade_style) = match fade_style {
            Some((style, factor, surface_index)) => {
                if surface_index == surf_index {
                    (1.0, None)
                } else {
                    (factor, Some((style, factor)))
                }
            }
            None => (1.0, None),
        };

        // Get galley of currently selected node as a window title
        let title = {
            let node_id = self.dock_state[surf_index]
                .focused_leaf()
                .unwrap_or_else(|| {
                    for node_index in self.dock_state[surf_index].breadth_first_index_iter() {
                        if self.dock_state[surf_index][node_index].is_leaf() {
                            return node_index;
                        }
                    }
                    unreachable!("a window surface should never be empty")
                });
            let leaf = self.dock_state[surf_index][node_id].get_leaf_mut().unwrap();
            tab_viewer
                .title(&mut leaf.tabs[leaf.active.0])
                .color(ui.visuals().widgets.noninteractive.fg_stroke.color)
        };

        // Iterate through every node in dock_state[surf_index], and sum up the number of tabs in them
        let mut tab_count = 0;
        for node_index in self.dock_state[surf_index].breadth_first_index_iter() {
            if self.dock_state[surf_index][node_index].is_leaf() {
                tab_count += self.dock_state[surf_index][node_index].tabs_count();
            }
        }

        // Fade window frame (if necessary)
        let mut frame = Frame::window(ui.style());
        if fade_factor != 1.0 {
            frame.fill = frame.fill.linear_multiply(fade_factor);
            frame.stroke.color = frame.stroke.color.linear_multiply(fade_factor);
            frame.shadow.color = frame.shadow.color.linear_multiply(fade_factor);
        }

        let tab_bar_height = self.style.as_ref().unwrap().tab_bar.height;
        let minimized = self
            .dock_state
            .get_window_state(surf_index)
            .unwrap()
            .is_minimized();
        if minimized {
            let height = tab_bar_height;
            window
                .resizable([true, false])
                .max_height(height)
                .min_height(height)
        } else if self.dock_state[surf_index].is_collapsed() {
            let height = self.dock_state[surf_index].collapsed_leaf_count() as f32 * tab_bar_height;
            window
                .resizable([true, false])
                .max_height(height)
                .min_height(height)
        } else {
            window
        }
        .frame(frame)
        .show(ui.ctx(), |ui| {
            // Fade inner ui (if necessary)
            if fade_factor != 1.0 {
                fade_visuals(ui.visuals_mut(), fade_factor);
            }
            if minimized {
                self.minimized_body(
                    ui,
                    state,
                    surf_index,
                    fade_style.map(|(style, _)| style),
                    title,
                    tab_count,
                )
            } else {
                self.render_nodes(ui, tab_viewer, state, surf_index, fade_style);
            }
        });

        if !open {
            self.to_remove.push(TabRemoval::Window(surf_index));
        }
    }

    pub(super) fn begin_floating_window_drag(
        &self,
        ui: &Ui,
        state: &mut State,
        surface: SurfaceIndex,
        fallback_origin: Pos2,
    ) {
        if !ui.input(|i| i.pointer.primary_down()) {
            return;
        }
        let Some(pointer_pos) = ui.ctx().pointer_interact_pos() else {
            return;
        };
        if state.floating_drag.is_none() {
            let origin = ui
                .ctx()
                .memory(|mem| mem.area_rect(ui.layer_id().id))
                .map_or(fallback_origin, |rect| rect.min);
            let pointer_origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(pointer_pos);
            state.floating_drag = Some((surface, origin, pointer_origin));
            if pointer_pos != pointer_origin {
                ui.ctx().request_repaint();
            }
        }
    }

    fn minimized_body(
        &mut self,
        ui: &mut Ui,
        state: &mut State,
        surface_index: SurfaceIndex,
        fade_style: Option<&Style>,
        title: WidgetText,
        tab_count: usize,
    ) {
        ui.horizontal(|ui| {
            let style = fade_style.unwrap_or_else(|| self.style.as_ref().unwrap());
            let (tabbar_outer_rect, _) = ui.allocate_exact_size(
                vec2(Style::TAB_EXPAND_BUTTON_SIZE, style.tab_bar.height),
                Sense::hover(),
            );
            ui.painter().rect_filled(
                tabbar_outer_rect,
                style.tab_bar.corner_radius,
                style.tab_bar.bg_fill,
            );
            self.window_expand(ui, surface_index, tabbar_outer_rect, fade_style);
            ui.add(egui::Label::new(title).selectable(false));
            if tab_count > 1 {
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("+{}", tab_count - 1))
                            .color(ui.visuals().weak_text_color()),
                    )
                    .selectable(false),
                );
            }
            ui.allocate_space(ui.available_size());
            let drag_rect = Rect::from_min_max(
                pos2(tabbar_outer_rect.right(), tabbar_outer_rect.top()),
                pos2(ui.min_rect().right(), tabbar_outer_rect.bottom()),
            );
            if drag_rect.width() > 0.0 {
                let drag_resp = ui.interact(
                    drag_rect,
                    self.id
                        .with((surface_index, "surface"))
                        .with("minimized_drag_bar"),
                    Sense::drag(),
                );
                if drag_resp.dragged_by(PointerButton::Primary) {
                    ui.output_mut(|o| o.cursor_icon = CursorIcon::Grabbing);
                    self.begin_floating_window_drag(
                        ui,
                        state,
                        surface_index,
                        tabbar_outer_rect.min,
                    );
                } else if drag_resp.hovered() {
                    ui.output_mut(|o| o.cursor_icon = CursorIcon::Grab);
                }
            }
        });
    }

    /// Draws the expand window button.
    fn window_expand(
        &mut self,
        ui: &mut Ui,
        surface_index: SurfaceIndex,
        tabbar_outer_rect: Rect,
        fade_style: Option<&Style>,
    ) {
        let rect = tabbar_outer_rect;

        let ui = &mut ui.new_child(
            UiBuilder::new()
                .max_rect(rect)
                .layout(Layout::left_to_right(Align::Center))
                .id_salt((surface_index, "window_expand")),
        );

        let (rect, mut response) = ui.allocate_exact_size(ui.available_size(), Sense::click());

        response = response.on_hover_cursor(CursorIcon::PointingHand);

        let style = fade_style.unwrap_or_else(|| self.style.as_ref().unwrap());
        let color = if response.hovered() || response.has_focus() {
            ui.painter().rect_filled(
                rect,
                CornerRadius::ZERO,
                style.buttons.minimize_window_bg_fill,
            );
            style.buttons.minimize_window_active_color
        } else {
            style.buttons.minimize_window_color
        };

        let mut arrow_rect = rect;

        rect_set_size_centered(&mut arrow_rect, Vec2::splat(Style::TAB_EXPAND_ARROW_SIZE));

        Self::draw_chevron_right(ui, &mut response, style, color, arrow_rect);

        // Draw button right border.
        ui.painter().vline(
            rect.right(),
            rect.y_range(),
            Stroke::new(
                ui.ctx().pixels_per_point().recip(),
                style.buttons.minimize_window_border_color,
            ),
        );

        if response.clicked() {
            self.window_toggle_minimized(surface_index);
        }
    }

    fn draw_chevron_right(
        ui: &mut Ui,
        response: &mut Response,
        style: &Style,
        color: Color32,
        arrow_rect: Rect,
    ) {
        ui.painter().add(Shape::convex_polygon(
            // Arrow pointing rightwards.
            vec![
                arrow_rect.left_top(),
                arrow_rect.center(),
                arrow_rect.left_bottom(),
            ],
            color,
            Stroke::NONE,
        ));

        // Chevron pointing rightwards.
        ui.painter().add(Shape::convex_polygon(
            vec![
                arrow_rect.center_top(),
                arrow_rect.right_center(),
                arrow_rect.center_bottom(),
            ],
            color,
            Stroke::NONE,
        ));
        let color = if response.hovered() || response.has_focus() {
            style.buttons.minimize_window_bg_fill
        } else {
            style.tab_bar.bg_fill
        };
        ui.painter().add(Shape::convex_polygon(
            vec![
                arrow_rect
                    .center_top()
                    .lerp(arrow_rect.center_bottom(), 0.25),
                arrow_rect.center().lerp(arrow_rect.right_center(), 0.5),
                arrow_rect
                    .center_top()
                    .lerp(arrow_rect.center_bottom(), 0.75),
            ],
            color,
            Stroke::NONE,
        ));
    }

    pub(super) fn window_toggle_minimized(&mut self, surf_index: SurfaceIndex) {
        let minimized = self
            .dock_state
            .get_window_state(surf_index)
            .unwrap()
            .is_minimized();
        let surface = &mut self.dock_state[surf_index];

        if surface.root_node().is_some_and(|node| node.is_collapsed()) {
            // The window is already fully collapsed,
            // so `expanded_height` has already been set.
            // We don't need to set `new` either.
            if let Some(window_state) = self.dock_state.get_window_state_mut(surf_index) {
                window_state.toggle_minimized();
            }
        } else if minimized {
            if let Some(window_state) = self.dock_state.get_window_state_mut(surf_index) {
                window_state.set_new(true);
                window_state.toggle_minimized();
            }
        } else {
            let root_index = NodeIndex::root();
            let surface_height = if surface.root_node().is_some() {
                surface[root_index].rect().unwrap().height()
            } else {
                0.0
            };
            if let Some(window_state) = self.dock_state.get_window_state_mut(surf_index) {
                window_state.set_expanded_height(surface_height);
                window_state.toggle_minimized();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DockState;
    use egui::{Event, Id, Modifiers, RawInput};

    struct DummyViewer;
    impl TabViewer for DummyViewer {
        type Tab = String;
        fn id(&mut self, tab: &mut Self::Tab) -> egui::Id {
            egui::Id::new(&*tab)
        }
        fn title(&mut self, tab: &mut Self::Tab) -> WidgetText {
            tab.as_str().into()
        }
        fn ui(&mut self, ui: &mut Ui, _tab: &mut Self::Tab) {
            ui.allocate_space(ui.available_size());
        }
    }

    fn run_frame(
        ctx: &egui::Context,
        dock: &mut DockState<String>,
        events: Vec<Event>,
    ) {
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                DockArea::new(dock).show_inside(ui, &mut DummyViewer);
            });
        });
        out.textures_delta.clear();
    }

    fn window_rect(ctx: &egui::Context, surf: SurfaceIndex) -> Rect {
        let id = Id::from(format!("window {surf:?}"));
        ctx.memory(|mem| mem.area_rect(id)).expect("floating window rect")
    }

    #[test]
    fn floating_window_ignores_body_drag_and_moves_from_top_bar() {
        let mut dock = DockState::new(vec!["Main".to_string()]);
        let surf = dock.add_window(vec!["Terrain Editor".to_string(), "Extra".to_string()]);
        dock.get_window_state_mut(surf)
            .unwrap()
            .set_position(pos2(100.0, 100.0));
        dock.get_window_state_mut(surf)
            .unwrap()
            .set_size(vec2(320.0, 260.0));

        let ctx = egui::Context::default();
        run_frame(&ctx, &mut dock, vec![]);
        run_frame(&ctx, &mut dock, vec![]);
        let before = window_rect(&ctx, surf);

        // Dragging blank body space must NOT move the floating window.
        let body_start = pos2(before.center().x, before.center().y + 30.0);
        let body_end = body_start + vec2(90.0, 70.0);
        run_frame(
            &ctx,
            &mut dock,
            vec![
                Event::PointerMoved(body_start),
                Event::PointerButton {
                    pos: body_start,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        run_frame(&ctx, &mut dock, vec![Event::PointerMoved(body_end)]);
        run_frame(
            &ctx,
            &mut dock,
            vec![
                Event::PointerMoved(body_end),
                Event::PointerButton {
                    pos: body_end,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        run_frame(&ctx, &mut dock, vec![]);
        let after_body = window_rect(&ctx, surf);
        assert!(
            (after_body.min - before.min).length() < 1.0,
            "dragging blank panel body must not move window: before={before:?} after={after_body:?}"
        );

        // Dragging the empty top tab bar strip MUST move the floating window.
        let bar_start = pos2(before.right() - 60.0, before.top() + 14.0);
        let bar_end = bar_start + vec2(80.0, 50.0);
        run_frame(
            &ctx,
            &mut dock,
            vec![
                Event::PointerMoved(bar_start),
                Event::PointerButton {
                    pos: bar_start,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        run_frame(&ctx, &mut dock, vec![Event::PointerMoved(bar_end)]);
        run_frame(
            &ctx,
            &mut dock,
            vec![
                Event::PointerMoved(bar_end),
                Event::PointerButton {
                    pos: bar_end,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        run_frame(&ctx, &mut dock, vec![]);
        let after_bar = window_rect(&ctx, surf);
        let delta = after_bar.min - before.min;
        assert!(
            (delta.x - 80.0).abs() < 4.0 && (delta.y - 50.0).abs() < 4.0,
            "dragging top bar must move floating window by ~(80, 50): delta={delta:?} before={before:?} after={after_bar:?}"
        );
    }
}
