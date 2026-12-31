//! Session-only multi-panel layout. The ordinary drawer remains the entry point.
//! Slot assignments are independent of the HUD preset and phone orientation.
use super::{glass_border, glass_ink, glass_surface, icon_pill, Editor, MobileDrawer as Tool};
use egui::{pos2, vec2, Align2, Context, FontId, Id, Pos2, Rect, Sense, Ui, Vec2};
use rustudio_engine::{theme, ti};

const SIDE_STRIP: f32 = 30.0;
const SIDE_GAP: f32 = 5.0;
const BAR_STRIP: f32 = 26.0;
const BAR_GAP: f32 = 5.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    Left,
    Right,
    Bottom,
    Float(Rect),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct DockedPanel {
    tool: Tool,
    place: Place,
    collapsed: bool,
}

#[derive(Default)]
pub(super) struct Workspace {
    panels: Vec<DockedPanel>,
    pub(super) view: Option<Rect>,
    active: bool,
    frames: Vec<PanelFrame>,
    camera: Option<Motion>,
    resizing: Option<Tool>,
}

#[derive(Clone, Copy)]
struct PanelFrame {
    tool: Tool,
    place: Place,
    motion: Motion,
}

// Retarget from the last painted frame, including when a tap reverses a slide.
#[derive(Clone, Copy)]
struct Motion {
    rect: Rect,
    alpha: f32,
    from: (Rect, f32),
    to: (Rect, f32),
    progress: f32,
}

impl Motion {
    fn new(rect: Rect, alpha: f32) -> Self {
        Self {
            rect,
            alpha,
            from: (rect, alpha),
            to: (rect, alpha),
            progress: 1.0,
        }
    }

    fn advance(&mut self, target: Rect, alpha: f32, dt: f32) -> bool {
        if self.to != (target, alpha) {
            self.from = (self.rect, self.alpha);
            self.to = (target, alpha);
            self.progress = 0.0;
        }
        self.progress = (self.progress + dt / if alpha == 0.0 { 0.16 } else { 0.21 }).min(1.0);
        let t = super::ease_out_cubic(self.progress);
        self.rect = Rect::from_min_max(
            self.from.0.min.lerp(target.min, t),
            self.from.0.max.lerp(target.max, t),
        );
        self.alpha = egui::lerp(self.from.1..=alpha, t);
        self.progress < 1.0
    }
}

impl Tool {
    pub(super) fn modular(self) -> bool {
        matches!(
            self,
            Self::Explorer
                | Self::Properties
                | Self::Output
                | Self::Toolbox
                | Self::Terrain
                | Self::Assets
                | Self::Assistant
                | Self::Browser
        )
    }
}

#[derive(Clone, Copy)]
struct Layout {
    safe: Rect,
    portrait: bool,
}

impl Layout {
    fn new(screen: Rect, insets: [f32; 4], ime: f32) -> Self {
        let portrait = screen.height() > screen.width();
        let [l, t, r, b] = insets;
        let safe = Rect::from_min_max(
            screen.min + vec2(l.max(8.0), t + if portrait { 106.0 } else { 65.0 }),
            screen.max
                - vec2(
                    r + if portrait { 8.0 } else { 66.0 },
                    (b + if portrait { 72.0 } else { 8.0 }).max(ime + 6.0),
                ),
        );
        Self { safe, portrait }
    }

    fn floating(self, center: Pos2) -> Rect {
        self.fit(Rect::from_center_size(center, vec2(310.0, 264.0)))
    }

    fn fit(self, rect: Rect) -> Rect {
        let size = rect
            .size()
            .max(vec2(212.0, 150.0))
            .min(self.safe.size().max(Vec2::ZERO));
        let min = rect.min.max(self.safe.min).min(self.safe.max - size);
        Rect::from_min_size(min, size)
    }

    fn inner(self, panels: &[DockedPanel]) -> Rect {
        let mut s = self.safe;
        let has_collapsed = |slot| panels.iter().any(|p| p.place == slot && p.collapsed);
        // Only reserve collapse-strip space while a panel on that edge is
        // actually collapsed (and not on the edge that hosts the main dock).
        if self.portrait {
            if has_collapsed(Place::Left) {
                s.min.y += BAR_STRIP + BAR_GAP;
            }
        } else {
            if has_collapsed(Place::Left) {
                s.min.x += SIDE_STRIP + SIDE_GAP;
            }
            if has_collapsed(Place::Bottom) {
                s.max.y -= BAR_STRIP + BAR_GAP;
            }
        }
        s
    }

    fn slot(self, place: Place, panels: &[DockedPanel]) -> Rect {
        if let Place::Float(rect) = place {
            return self.fit(rect);
        }
        let s = self.inner(panels);
        let has_open = |slot| panels.iter().any(|p| p.place == slot && !p.collapsed);
        if self.portrait {
            // Keep top and bottom inspectors readable when rotating a phone.
            let stacked = has_open(Place::Bottom) && has_open(Place::Right);
            let h = (s.height() * if stacked { 0.245 } else { 0.31 }).min(310.0);
            let y = match place {
                Place::Left => s.top(),
                Place::Right if stacked => s.bottom() - 2.0 * h - 6.0,
                _ => s.bottom() - h,
            };
            return Rect::from_min_size(pos2(s.left(), y), vec2(s.width(), h));
        }
        let w = (s.width() * 0.295)
            .clamp(204.0, 330.0)
            .min(s.width() * 0.40);
        match place {
            Place::Left => Rect::from_min_size(s.min, vec2(w, s.height())),
            Place::Right => Rect::from_min_size(pos2(s.right() - w, s.top()), vec2(w, s.height())),
            _ => {
                let left = s.left() + if has_open(Place::Left) { w + 7.0 } else { 0.0 };
                let right = s.right() - if has_open(Place::Right) { w + 7.0 } else { 0.0 };
                let height = (s.height() * 0.42)
                    .clamp(156.0, 270.0)
                    .min(s.height() * 0.62);
                Rect::from_min_max(pos2(left, s.bottom() - height), pos2(right, s.bottom()))
            }
        }
    }

    fn panel_rect(self, panel: DockedPanel, panels: &[DockedPanel]) -> Rect {
        let r = self.slot(panel.place, panels);
        if matches!(panel.place, Place::Float(_)) && panel.collapsed {
            Rect::from_min_size(r.min, vec2(r.width(), 36.0))
        } else {
            r
        }
    }

    fn tucked(self, r: Rect, place: Place) -> Rect {
        r.translate(match place {
            Place::Float(_) => vec2(0.0, 14.0),
            Place::Left if self.portrait => vec2(0.0, -36.0),
            Place::Left => vec2(-36.0, 0.0),
            Place::Right if !self.portrait => vec2(36.0, 0.0),
            _ => vec2(0.0, 36.0),
        })
    }

    fn target(self, point: Pos2) -> Option<Place> {
        if self.portrait && point.y < self.safe.top() + 32.0 {
            Some(Place::Left)
        } else if point.y > self.safe.bottom() - 34.0 {
            Some(Place::Bottom)
        } else if point.x < self.safe.left() + 44.0 {
            Some(Place::Left)
        } else if point.x > self.safe.right() - 44.0 {
            Some(Place::Right)
        } else {
            None
        }
    }
}

impl Workspace {
    pub(super) fn is_open(&self, tool: Tool) -> bool {
        self.panels.iter().any(|p| p.tool == tool && !p.collapsed)
    }

    pub(super) fn is_docked_collapsed(&self, tool: Tool) -> bool {
        self.panels.iter().any(|p| p.tool == tool && p.collapsed)
    }

    fn toggle_collapsed(&mut self, tool: Tool) {
        if let Some(p) = self.panels.iter_mut().find(|p| p.tool == tool) {
            p.collapsed = !p.collapsed;
        }
    }

    pub(super) fn forget_assistant(&mut self) {
        self.close(Tool::Assistant);
        self.frames.retain(|f| f.tool != Tool::Assistant);
        if self.resizing == Some(Tool::Assistant) {
            self.resizing = None;
        }
    }

    fn close(&mut self, tool: Tool) {
        self.panels.retain(|p| p.tool != tool);
    }

    fn place(&mut self, tool: Tool, place: Place, layout: Layout) {
        let old = self
            .panels
            .iter()
            .find(|p| p.tool == tool)
            .map(|p| p.place);
        self.panels.retain(|p| p.tool != tool);
        if !matches!(place, Place::Float(_)) {
            // Moving onto an occupied side swaps the two tools, never closes one.
            if let Some(other) = self.panels.iter_mut().find(|p| p.place == place) {
                other.place =
                    old.unwrap_or_else(|| Place::Float(layout.floating(layout.safe.center())));
            }
        }
        self.panels.push(DockedPanel {
            tool,
            place,
            collapsed: false,
        });
        self.panels
            .sort_by_key(|p| matches!(p.place, Place::Float(_)));
    }

    pub(super) fn toggle(&mut self, tool: Tool, ctx: &Context) -> bool {
        if self.panels.is_empty() || !tool.modular() {
            return false;
        }
        if let Some(panel) = self.panels.iter_mut().find(|p| p.tool == tool) {
            panel.collapsed = !panel.collapsed;
        } else {
            let layout = Layout::new(
                ctx.content_rect(),
                crate::android_bridge::safe_insets_for(ctx),
                0.0,
            );
            let mut choices = [Place::Right, Place::Left, Place::Bottom];
            if tool == Tool::Output {
                choices.rotate_right(1);
            }
            let place = choices
                .into_iter()
                .find(|slot| !self.panels.iter().any(|p| p.place == *slot))
                .unwrap_or_else(|| {
                    Place::Float(layout.floating(
                        layout.safe.center()
                            + Vec2::splat(16.0 * self.panels.len().saturating_sub(3) as f32),
                    ))
                });
            self.place(tool, place, layout);
        }
        true
    }

    pub(super) fn prepare(
        &mut self,
        ctx: &Context,
        screen: Rect,
        insets: [f32; 4],
        ime: f32,
        visible: bool,
    ) {
        self.active = visible;
        self.view = None;
        if !visible || (self.panels.is_empty() && self.frames.is_empty()) {
            self.frames.clear();
            self.camera = None;
            return;
        }
        let layout = Layout::new(screen, insets, ime);
        if layout.safe.width() < 160.0 || layout.safe.height() < 80.0 {
            return;
        }
        let mut view = layout.inner(&self.panels);
        for &panel in &self.panels {
            if panel.collapsed {
                continue;
            }
            let r = layout.slot(panel.place, &self.panels);
            match panel.place {
                Place::Float(_) => continue,
                Place::Left if layout.portrait => view.min.y = r.bottom(),
                Place::Left => view.min.x = r.right(),
                Place::Right if !layout.portrait => view.max.x = r.left(),
                _ => view.max.y = view.bottom().min(r.top()),
            }
        }
        // A tall floating inspector can cover an entire side of the remaining
        // scene. Keep the controls clear if the other side is still usable.
        for &panel in &self.panels {
            if panel.collapsed {
                continue;
            }
            let Place::Float(r) = panel.place else { continue };
            let covered = layout.fit(r).intersect(view);
            if !covered.is_positive() || covered.height() < view.height() * 0.5 {
                continue;
            }
            if covered.left() - view.left() >= 240.0 && view.right() - covered.right() < 140.0 {
                view.max.x = covered.left();
            } else if view.right() - covered.right() >= 240.0
                && covered.left() - view.left() < 140.0
            {
                view.min.x = covered.right();
            }
        }
        let dt = ctx.input(|i| i.unstable_dt).clamp(0.001, 0.05);
        let resizing = self.resizing.take();
        let mut moving = false;
        let is_visible_panel =
            |p: &DockedPanel| !p.collapsed || matches!(p.place, Place::Float(_));
        for &panel in self.panels.iter().filter(|p| is_visible_panel(p)) {
            if !self.frames.iter().any(|f| f.tool == panel.tool) {
                let start = layout.tucked(layout.panel_rect(panel, &self.panels), panel.place);
                self.frames.push(PanelFrame {
                    tool: panel.tool,
                    place: panel.place,
                    motion: Motion::new(start, 0.0),
                });
            }
        }
        let panels = &self.panels;
        self.frames.retain_mut(|frame| {
            if let Some(&panel) = panels
                .iter()
                .find(|p| p.tool == frame.tool && is_visible_panel(p))
            {
                frame.place = panel.place;
                let rect = layout.panel_rect(panel, panels);
                // Keep the resize grip directly under the finger.
                moving |= frame.motion.advance(
                    rect,
                    1.0,
                    if resizing == Some(frame.tool) {
                        1.0
                    } else {
                        dt
                    },
                );
                true
            } else {
                let target = if frame.motion.to.1 == 0.0 {
                    frame.motion.to.0
                } else {
                    layout.tucked(frame.motion.rect, frame.place)
                };
                let closing = frame.motion.advance(target, 0.0, dt);
                moving |= closing;
                closing
            }
        });
        if self.panels.is_empty() && self.frames.is_empty() {
            self.camera = None;
            return;
        }
        let camera = self.camera.get_or_insert_with(|| Motion::new(screen, 1.0));
        moving |= camera.advance(
            if panels.is_empty() { screen } else { view },
            if panels.is_empty() { 0.0 } else { 1.0 },
            if resizing.is_some() { 1.0 } else { dt },
        );
        self.view = camera.rect.is_positive().then_some(camera.rect);
        if moving {
            ctx.request_repaint();
        }
    }
}

fn placement_menu(
    response: &egui::Response,
    layout: Layout,
    current: Option<Place>,
) -> Option<Place> {
    let mut next = None;
    egui::Popup::menu(response).show(|ui| {
        ui.set_min_width(152.0);
        ui.spacing_mut().interact_size.y = 32.0;
        for (slot, icon, label) in [
            (
                Place::Left,
                "layout-sidebar",
                if layout.portrait {
                    "Dock top"
                } else {
                    "Dock left"
                },
            ),
            (
                Place::Right,
                "layout-sidebar-right",
                if layout.portrait {
                    "Dock lower"
                } else {
                    "Dock right"
                },
            ),
            (Place::Bottom, "layout-bottombar", "Dock bottom"),
            (
                Place::Float(layout.floating(layout.safe.center())),
                "external-link",
                "Float",
            ),
        ] {
            let selected = current
                .is_some_and(|p| std::mem::discriminant(&p) == std::mem::discriminant(&slot));
            let mut text = egui::text::LayoutJob::default();
            ti::text(icon, 16.0).append_to(
                &mut text,
                ui.style(),
                egui::FontSelection::Default,
                egui::Align::Center,
            );
            egui::RichText::new(format!("   {label}"))
                .size(13.0)
                .append_to(
                    &mut text,
                    ui.style(),
                    egui::FontSelection::Default,
                    egui::Align::Center,
                );
            if ui.selectable_label(selected, text).clicked() {
                next = Some(slot);
                ui.close();
            }
        }
    });
    next
}

fn dock_pill_button(ui: &mut Ui, show_label: bool, tip: &str) -> egui::Response {
    let size = vec2(if show_label { 58.0 } else { 28.0 }, 26.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let hot = resp.hovered() || resp.is_pointer_button_down_on();
        let p = ui.painter();
        let fill = if hot {
            theme::accent().gamma_multiply(0.28)
        } else {
            glass_ink(22)
        };
        let stroke = if hot {
            egui::Stroke::new(1.0, theme::accent())
        } else {
            egui::Stroke::new(1.0, glass_ink(55))
        };
        p.rect_filled(rect, 7.0, fill);
        p.rect_stroke(rect, 7.0, stroke, egui::StrokeKind::Inside);
        let ink = theme::text();
        if show_label {
            let icon_rect = Rect::from_center_size(
                pos2(rect.left() + 13.0, rect.center().y),
                Vec2::splat(14.0),
            );
            ti::paint(p, icon_rect, "layout-dashboard", ink);
            p.text(
                pos2(rect.left() + 23.0, rect.center().y),
                Align2::LEFT_CENTER,
                "Dock",
                FontId::proportional(11.5),
                ink,
            );
        } else {
            ti::paint(
                p,
                Rect::from_center_size(rect.center(), Vec2::splat(15.0)),
                "layout-dashboard",
                ink,
            );
        }
    }
    resp.on_hover_text(tip)
}

fn paint_drop_preview(
    ctx: &Context,
    id: Id,
    layout: Layout,
    dest: Place,
    target: Option<Place>,
    panels: &[DockedPanel],
) {
    let paint = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        id.with("preview"),
    ));
    let ghost = layout.slot(dest, panels);
    paint.rect_filled(ghost, 12.0, theme::accent().gamma_multiply(0.20));
    paint.rect_stroke(
        ghost,
        12.0,
        (2.0, theme::accent()),
        egui::StrokeKind::Inside,
    );
    let badge = Rect::from_center_size(ghost.center(), vec2(108.0, 30.0));
    paint.rect_filled(badge, 9.0, glass_surface(255));
    paint.text(
        badge.center(),
        Align2::CENTER_CENTER,
        match target {
            Some(Place::Left) if layout.portrait => "Dock top",
            Some(Place::Left) => "Dock left",
            Some(Place::Right) if layout.portrait => "Dock lower",
            Some(Place::Right) => "Dock right",
            Some(Place::Bottom) => "Dock bottom",
            _ => "Float",
        },
        FontId::proportional(13.0),
        theme::text(),
    );
}

fn edge_strip_pill(
    ctx: &Context,
    id: Id,
    rect: Rect,
    panel: DockedPanel,
    horizontal: bool,
) -> egui::Response {
    let mut clicked = None;
    egui::Area::new(id)
        .fixed_pos(rect.min)
        .movable(false)
        .constrain(false)
        .order(egui::Order::Middle)
        .default_size(rect.size())
        .fade_in(false)
        .show(ctx, |ui| {
            let (r, resp) = ui.allocate_exact_size(rect.size(), Sense::click());
            let open = !panel.collapsed;
            let hot = resp.hovered() || resp.is_pointer_button_down_on();
            let p = ui.painter();
            let fill = if open {
                theme::accent().gamma_multiply(if hot { 0.92 } else { 0.80 })
            } else if hot {
                glass_surface(252)
            } else {
                glass_surface(225)
            };
            let stroke = if open {
                egui::Stroke::new(1.0, theme::accent())
            } else if hot {
                egui::Stroke::new(1.0, glass_ink(95))
            } else {
                glass_border()
            };
            let ink = if open {
                theme::text_on(theme::accent())
            } else {
                theme::text()
            };
            p.rect_filled(r, 8.0, fill);
            p.rect_stroke(r, 8.0, stroke, egui::StrokeKind::Inside);
            if horizontal {
                ti::paint(
                    p,
                    Rect::from_center_size(pos2(r.left() + 14.0, r.center().y), Vec2::splat(14.5)),
                    panel.tool.icon(),
                    ink,
                );
                p.text(
                    pos2(r.left() + 25.0, r.center().y),
                    Align2::LEFT_CENTER,
                    panel.tool.label(),
                    FontId::proportional(11.5),
                    ink,
                );
            } else {
                ti::paint(
                    p,
                    Rect::from_center_size(r.center(), Vec2::splat(16.0)),
                    panel.tool.icon(),
                    ink,
                );
            }
            let tip = if open {
                format!("Collapse {}", panel.tool.label())
            } else {
                format!("Expand {}", panel.tool.label())
            };
            clicked = Some(resp.on_hover_text(tip));
        });
    clicked.expect("edge strip area always renders")
}

fn collapse_icon_and_tip(place: Place, portrait: bool, collapsed: bool) -> (&'static str, &'static str) {
    match place {
        Place::Left if portrait => ("chevron-up", "Collapse top"),
        Place::Left => ("chevron-left", "Collapse left"),
        Place::Right if portrait => ("chevron-down", "Collapse bottom"),
        Place::Right => ("chevron-right", "Collapse right"),
        Place::Bottom => ("chevron-down", "Collapse bottom"),
        Place::Float(_) if collapsed => ("chevron-down", "Expand panel"),
        Place::Float(_) => ("chevron-up", "Collapse panel"),
    }
}

impl Editor {
    pub(super) fn mobile_drawer_drag_handle(
        &mut self,
        ui: &mut Ui,
        tool: Tool,
        drawer_rect: Rect,
        title: &str,
    ) {
        if !tool.modular() || self.game.is_playing() {
            let font = FontId::proportional(13.5);
            let text_w = ui
                .fonts_mut(|f| f.layout_no_wrap(title.to_owned(), font.clone(), theme::text()))
                .size()
                .x;
            let (rect, _) = ui.allocate_exact_size(vec2(text_w + 6.0, 26.0), Sense::hover());
            if ui.is_rect_visible(rect) {
                ui.painter().text(
                    rect.left_center() + vec2(3.0, 0.0),
                    Align2::LEFT_CENTER,
                    title,
                    font,
                    theme::text(),
                );
            }
            return;
        }
        let font = FontId::proportional(13.5);
        let text_w = ui
            .fonts_mut(|f| f.layout_no_wrap(title.to_owned(), font.clone(), theme::text()))
            .size()
            .x;
        let handle_w = (text_w + 26.0).min((ui.available_width() - 4.0).max(40.0));
        let (grip, drag) = ui.allocate_exact_size(vec2(handle_w, 26.0), Sense::drag());
        if ui.is_rect_visible(grip) {
            let p = ui.painter();
            let icon_color = if drag.hovered() || drag.dragged() {
                theme::text()
            } else {
                theme::text_dim()
            };
            ti::paint(
                p,
                Rect::from_center_size(grip.left_center() + vec2(8.0, 0.0), Vec2::splat(15.0)),
                "grip-vertical",
                icon_color,
            );
            p.with_clip_rect(grip).text(
                grip.left_center() + vec2(20.0, 0.0),
                Align2::LEFT_CENTER,
                title,
                font,
                theme::text(),
            );
        }
        let drag = drag.on_hover_text("Drag to dock or float");
        if drag.dragged() || drag.drag_stopped() {
            let ctx = ui.ctx().clone();
            if let Some(pt) = ctx.input(|i| i.pointer.interact_pos().or(i.pointer.latest_pos())) {
                let id = Id::new(("mobile-drawer-drag", tool as u8));
                let active_id = id.with("active");
                let offset_id = id.with("offset");
                let origin = ctx
                    .input(|i| i.pointer.press_origin())
                    .unwrap_or(grip.center());
                if drag.drag_started() {
                    ctx.data_mut(|d| {
                        d.insert_temp(active_id, false);
                        d.insert_temp(offset_id, origin - drawer_rect.min);
                    });
                }
                let mut active = ctx.data(|d| d.get_temp::<bool>(active_id)).unwrap_or(false);
                if !active && (pt - origin).length() >= 14.0 {
                    active = true;
                    ctx.data_mut(|d| d.insert_temp(active_id, true));
                }
                if active {
                    let layout = Layout::new(
                        ctx.content_rect(),
                        crate::android_bridge::safe_insets_for(&ctx),
                        0.0,
                    );
                    let offset = ctx
                        .data(|d| d.get_temp::<Vec2>(offset_id))
                        .unwrap_or(grip.center() - drawer_rect.min);
                    let mut window = layout.floating(drawer_rect.center());
                    window = layout.fit(Rect::from_min_size(
                        pt - vec2(offset.x.clamp(0.0, window.width() - 12.0), offset.y),
                        window.size(),
                    ));
                    let target = layout.target(pt);
                    let dest = target.unwrap_or(Place::Float(window));
                    if drag.drag_stopped() {
                        ctx.data_mut(|d| d.insert_temp(active_id, false));
                        self.mobile_ui.workspace.place(tool, dest, layout);
                        self.mobile_ui.open_drawer = None;
                        self.mobile_ui.anims.last_drawer = None;
                        self.mobile_ui.anims.drawer = 0.0;
                        ctx.request_repaint();
                    } else {
                        paint_drop_preview(
                            &ctx,
                            id,
                            layout,
                            dest,
                            target,
                            &self.mobile_ui.workspace.panels,
                        );
                    }
                } else if drag.drag_stopped() {
                    ctx.data_mut(|d| d.insert_temp(active_id, false));
                }
            }
        }
    }

    pub(super) fn mobile_dock_button(&mut self, ui: &mut Ui, tool: Tool, show_label: bool) {
        if !tool.modular() || self.game.is_playing() {
            return;
        }
        let response = dock_pill_button(ui, show_label, "Dock or float panel");
        let ctx = ui.ctx();
        let layout = Layout::new(
            ctx.content_rect(),
            crate::android_bridge::safe_insets_for(ctx),
            0.0,
        );
        if let Some(place) = placement_menu(&response, layout, None) {
            self.mobile_ui.workspace.place(tool, place, layout);
            self.mobile_ui.open_drawer = None;
            self.mobile_ui.anims.last_drawer = None;
            self.mobile_ui.anims.drawer = 0.0;
            ctx.request_repaint();
        }
    }

    pub(super) fn mobile_workspace(
        &mut self,
        ctx: &Context,
        screen: Rect,
        insets: [f32; 4],
        ime: f32,
    ) {
        if !self.mobile_ui.workspace.active
            || (self.mobile_ui.workspace.panels.is_empty() && self.mobile_ui.workspace.view.is_none())
            || self.mobile_ui.open_drawer.is_some()
        {
            return;
        }
        let layout = Layout::new(screen, insets, ime);
        if layout.safe.width() < 160.0 || layout.safe.height() < 80.0 {
            return;
        }
        let panels = self.mobile_ui.workspace.panels.clone();
        // Show edge pills only for collapsed panels on edges that don't already
        // host the main Mobile UI panel dock (Right in landscape, Bottom in portrait).
        let mut toggled_edge: Option<Tool> = None;
        let inner = layout.inner(&panels);
        if layout.portrait {
            if let Some(p) = panels.iter().find(|p| p.place == Place::Left && p.collapsed) {
                let w = (p.tool.label().len() as f32 * 6.8 + 36.0).clamp(76.0, 128.0);
                let rect = Rect::from_min_size(layout.safe.min, vec2(w, BAR_STRIP));
                if edge_strip_pill(ctx, Id::new(("mobile-strip", p.tool as u8)), rect, *p, true)
                    .clicked()
                {
                    toggled_edge = Some(p.tool);
                }
            }
        } else {
            if let Some(p) = panels.iter().find(|p| p.place == Place::Left && p.collapsed) {
                let rect = Rect::from_min_size(layout.safe.min, vec2(SIDE_STRIP, 34.0));
                if edge_strip_pill(
                    ctx,
                    Id::new(("mobile-strip", p.tool as u8)),
                    rect,
                    *p,
                    false,
                )
                .clicked()
                {
                    toggled_edge = Some(p.tool);
                }
            }
            if let Some(p) = panels.iter().find(|p| p.place == Place::Bottom && p.collapsed) {
                let w = (p.tool.label().len() as f32 * 6.8 + 36.0).clamp(78.0, 134.0);
                let rect = Rect::from_min_size(
                    pos2(inner.left(), layout.safe.bottom() - BAR_STRIP),
                    vec2(w, BAR_STRIP),
                );
                if edge_strip_pill(ctx, Id::new(("mobile-strip", p.tool as u8)), rect, *p, true)
                    .clicked()
                {
                    toggled_edge = Some(p.tool);
                }
            }
        }
        if let Some(tool) = toggled_edge {
            self.mobile_ui.workspace.toggle_collapsed(tool);
            ctx.request_repaint();
        }
        for frame in self.mobile_ui.workspace.frames.clone() {
            let PanelFrame {
                tool,
                place,
                motion,
            } = frame;
            let r = motion.rect;
            let floating = matches!(place, Place::Float(_));
            let shaded = floating
                && panels
                    .iter()
                    .find(|p| p.tool == tool)
                    .is_some_and(|p| p.collapsed);
            let id = Id::new(("mobile-panel", tool as u8));
            egui::Area::new(id)
                .fixed_pos(r.min)
                .movable(false)
                .constrain(false)
                .order(if floating {
                    egui::Order::Foreground
                } else {
                    egui::Order::Middle
                })
                .default_size(r.size())
                .interactable(motion.to.1 > 0.0)
                .fade_in(false)
                .show(ctx, |ui| {
                    ui.set_opacity(motion.alpha);
                    if motion.to.1 == 0.0 {
                        ui.disable();
                    }
                    let (outer, _) = ui.allocate_exact_size(r.size(), Sense::hover());
                    let p = ui.painter().clone();
                    if floating {
                        p.rect_filled(
                            outer.translate(vec2(0.0, 4.0)).expand(3.0),
                            15.0,
                            egui::Color32::from_black_alpha(45),
                        );
                    }
                    p.rect_filled(outer, 12.0, glass_surface(249));
                    p.rect_stroke(outer, 12.0, glass_border(), egui::StrokeKind::Inside);
                    let header = Rect::from_min_size(outer.min, vec2(outer.width(), 36.0));
                    if !shaded {
                        p.hline(
                            header.x_range().shrink(7.0),
                            header.bottom(),
                            glass_border(),
                        );
                    }
                    let mut head = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(header.shrink2(vec2(5.0, 3.0)))
                            .layout(egui::Layout::right_to_left(egui::Align::Center)),
                    );
                    head.spacing_mut().item_spacing.x = 2.0;
                    if icon_pill(&mut head, "x", 28.0, false, theme::text(), "Close").clicked() {
                        self.mobile_ui.workspace.close(tool);
                    }
                    let (col_icon, col_tip) = collapse_icon_and_tip(place, layout.portrait, shaded);
                    if icon_pill(&mut head, col_icon, 28.0, false, theme::text(), col_tip)
                        .clicked()
                    {
                        self.mobile_ui.workspace.toggle_collapsed(tool);
                    }
                    let menu = dock_pill_button(&mut head, false, "Dock or float");
                    if let Some(to) = placement_menu(&menu, layout, Some(place)) {
                        self.mobile_ui.workspace.place(tool, to, layout);
                    }
                    if !floating
                        && header.width() > 260.0
                        && icon_pill(
                            &mut head,
                            "external-link",
                            28.0,
                            false,
                            theme::text(),
                            "Float",
                        )
                        .clicked()
                    {
                        self.mobile_ui.workspace.place(
                            tool,
                            Place::Float(layout.floating(layout.safe.center())),
                            layout,
                        );
                    }
                    if tool == Tool::Explorer
                        && header.width() > 270.0
                        && icon_pill(
                            &mut head,
                            "list-check",
                            28.0,
                            self.explorer.multi_select,
                            theme::text(),
                            "Multi-select",
                        )
                        .clicked()
                    {
                        self.explorer.multi_select = !self.explorer.multi_select;
                    }
                    let grip = head.available_rect_before_wrap();
                    let drag = head.interact(grip, id.with("move"), Sense::drag());
                    ti::paint(
                        &p,
                        Rect::from_center_size(
                            grip.left_center() + vec2(10.0, 0.0),
                            Vec2::splat(16.0),
                        ),
                        "grip-vertical",
                        theme::text_dim(),
                    );
                    let title = if tool == Tool::Output {
                        "Output"
                    } else {
                        tool.title()
                    };
                    p.with_clip_rect(grip).text(
                        grip.left_center() + vec2(23.0, 0.0),
                        Align2::LEFT_CENTER,
                        title,
                        FontId::proportional(13.5),
                        theme::text(),
                    );
                    if drag.dragged() || drag.drag_stopped() {
                        if let Some(pt) =
                            ctx.input(|i| i.pointer.interact_pos().or(i.pointer.latest_pos()))
                        {
                            let offset_id = id.with("drag-offset");
                            if drag.drag_started() {
                                let from = ctx
                                    .input(|i| i.pointer.press_origin())
                                    .unwrap_or(grip.center());
                                ctx.data_mut(|d| d.insert_temp(offset_id, from - outer.min));
                            }
                            let offset = ctx
                                .data(|d| d.get_temp::<Vec2>(offset_id))
                                .unwrap_or(grip.center() - outer.min);
                            let mut window = if floating {
                                if let Some(Place::Float(saved)) = panels
                                    .iter()
                                    .find(|p| p.tool == tool)
                                    .map(|p| p.place)
                                {
                                    layout.fit(saved)
                                } else {
                                    r
                                }
                            } else {
                                layout.floating(r.center())
                            };
                            window = layout.fit(Rect::from_min_size(
                                pt - vec2(offset.x.clamp(0.0, window.width() - 12.0), offset.y),
                                window.size(),
                            ));
                            let target = layout.target(pt);
                            let dest = target.unwrap_or(Place::Float(window));
                            if drag.drag_stopped() {
                                self.mobile_ui.workspace.place(tool, dest, layout);
                            } else {
                                paint_drop_preview(ctx, id, layout, dest, target, &panels);
                            }
                        }
                    }
                    if shaded {
                        return;
                    }
                    let mut body = outer.shrink(7.0);
                    body.min.y = header.bottom() + 5.0;
                    if floating {
                        body.max.y -= 9.0;
                        let grip =
                            Rect::from_min_size(outer.max - Vec2::splat(23.0), Vec2::splat(23.0));
                        let resize = ui.interact(grip, id.with("resize"), Sense::drag());
                        for d in [6.0, 10.0] {
                            let corner = outer.max - vec2(5.0, 5.0);
                            p.line_segment(
                                [corner - vec2(d, 0.0), corner - vec2(0.0, d)],
                                (1.5, glass_ink(135)),
                            );
                        }
                        if resize.dragged() {
                            self.mobile_ui.workspace.resizing = Some(tool);
                            let size = (outer.size() + resize.drag_delta())
                                .min(layout.safe.max - outer.min);
                            self.mobile_ui.workspace.place(
                                tool,
                                Place::Float(layout.fit(Rect::from_min_size(outer.min, size))),
                                layout,
                            );
                        }
                    }
                    let mut ui = ui.new_child(
                        egui::UiBuilder::new()
                            .id(Id::new(("mobile_drawer_body", tool as u8)))
                            .max_rect(body),
                    );
                    ui.set_clip_rect(body);
                    self.mobile_panel_body(tool, &mut ui);
                });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docking_eases_and_reverses_from_the_current_frame() {
        let a = Rect::from_min_size(Pos2::ZERO, vec2(250.0, 200.0));
        let b = a.translate(vec2(400.0, 0.0));
        let mut m = Motion::new(a, 0.0);
        assert!(m.advance(b, 1.0, 0.08));
        let mid = m.rect;
        assert!(mid.left() > 0.0 && mid.left() < b.left());
        assert!(m.advance(a, 0.0, 0.0));
        assert_eq!(m.rect, mid);
        assert!(!m.advance(a, 0.0, 0.16));
        assert_eq!((m.rect, m.alpha), (a, 0.0));
    }

    fn layout(w: f32, h: f32) -> Layout {
        Layout::new(Rect::from_min_size(Pos2::ZERO, vec2(w, h)), [0.0; 4], 0.0)
    }

    #[test]
    fn dropping_on_an_occupied_edge_swaps_without_losing_either_tool() {
        let mut ws = Workspace::default();
        let l = layout(1000.0, 463.0);
        ws.place(Tool::Explorer, Place::Left, l);
        ws.place(Tool::Properties, Place::Right, l);
        ws.place(Tool::Explorer, Place::Right, l);
        assert_eq!(
            ws.panels,
            [
                DockedPanel {
                    tool: Tool::Properties,
                    place: Place::Left,
                    collapsed: false,
                },
                DockedPanel {
                    tool: Tool::Explorer,
                    place: Place::Right,
                    collapsed: false,
                }
            ]
        );
        let win = Place::Float(l.floating(l.safe.center()));
        ws.place(Tool::Explorer, win, l);
        ws.place(Tool::Explorer, Place::Left, l);
        assert!(ws.panels.contains(&DockedPanel {
            tool: Tool::Properties,
            place: win,
            collapsed: false,
        }));
        assert!(ws.panels.contains(&DockedPanel {
            tool: Tool::Explorer,
            place: Place::Left,
            collapsed: false,
        }));
        assert_eq!(ws.panels.len(), 2);
    }

    #[test]
    fn docked_panels_fit_and_floating_headers_stay_reachable_after_rotation() {
        let panels = [
            DockedPanel {
                tool: Tool::Explorer,
                place: Place::Left,
                collapsed: false,
            },
            DockedPanel {
                tool: Tool::Properties,
                place: Place::Right,
                collapsed: false,
            },
            DockedPanel {
                tool: Tool::Output,
                place: Place::Bottom,
                collapsed: false,
            },
        ];
        for l in [
            layout(1000.0, 463.0),
            layout(430.0, 900.0),
            layout(844.0, 390.0),
        ] {
            let inner = l.inner(&panels);
            for (i, p) in panels.iter().enumerate() {
                let rect = l.slot(p.place, &panels);
                assert!(rect.is_positive() && inner.expand(0.1).contains_rect(rect));
                for other in &panels[..i] {
                    assert!(!rect.intersects(l.slot(other.place, &panels)));
                }
            }
            let window = l.floating(pos2(1040.0, 901.0));
            assert!(l.safe.expand(0.1).contains_rect(window));
        }
    }

    #[test]
    fn collapsing_docked_panel_keeps_slot_and_reclaims_space() {
        let mut ws = Workspace::default();
        let l = layout(844.0, 390.0);
        ws.place(Tool::Terrain, Place::Left, l);
        ws.place(Tool::Output, Place::Bottom, l);
        let bottom_with_left_open = l.slot(Place::Bottom, &ws.panels);
        let left_open = l.slot(Place::Left, &ws.panels);
        assert!(ws.is_open(Tool::Terrain));
        // While open, no edge strip wastes space: Left and Bottom sit flush against safe edges.
        assert_eq!(left_open.left(), l.safe.left());
        assert_eq!(bottom_with_left_open.bottom(), l.safe.bottom());

        ws.toggle_collapsed(Tool::Terrain);
        assert!(!ws.is_open(Tool::Terrain));
        assert!(ws.panels.iter().any(|p| p.tool == Tool::Terrain && p.place == Place::Left));
        let bottom_with_left_collapsed = l.slot(Place::Bottom, &ws.panels);
        assert!(bottom_with_left_collapsed.left() < bottom_with_left_open.left());
        // Edge strip space on Left is reserved only while collapsed so the pill never overlaps panels.
        assert!(bottom_with_left_collapsed.left() >= l.safe.left() + SIDE_STRIP + SIDE_GAP - 0.1);

        // Toggling re-expands Terrain in its remembered Left slot.
        ws.toggle_collapsed(Tool::Terrain);
        assert!(ws.is_open(Tool::Terrain));
        assert_eq!(ws.panels.iter().find(|p| p.tool == Tool::Terrain).unwrap().place, Place::Left);
    }
}
