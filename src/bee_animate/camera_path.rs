//! Camera position is a spatial cubic. The speed graph independently remaps time.
use super::{
    extras::{camera_curve, CameraFxState, CameraKey},
    project::move_key,
    ui::BeeExtrasAction,
};
use crate::{
    anim_editor::{
        model::Tick,
        state::ToolMode,
        viewport_dragger::{self, DragAmount, GizmoHandle},
    },
    plugin_host::native::NativeViewportCtx,
};
use egui::{Align2, Color32, CursorIcon, FontId, Painter, Pos2, Rect, Sense, Stroke, Ui, Vec2};
use glam::Vec3;
use rustudio_core::rustudio_settings::mobile_ui;
use rustudio_core::math::Xform;
use rustudio_render::camera::Camera;

impl CameraFxState {
    // At the last key, keep the preceding shot editable. This is where the
    // playhead sits immediately after capturing the second view.
    pub(super) fn segment(&self, tick: Tick) -> Option<(Tick, Tick)> {
        let first = *self.keys.keys().next()?;
        let last = *self.keys.keys().next_back()?;
        if first == last {
            return None;
        }
        let t = tick.clamp(first, last - 1);
        Some((
            *self.keys.range(..=t).next_back()?.0,
            *self.keys.range(t + 1..).next()?.0,
        ))
    }

    /// Inserts or updates a camera key at `tick`. When inserting a brand-new key
    /// strictly inside an existing curved segment `[start, end]`, subdivides the
    /// cubic Bézier with de Casteljau so the two halves preserve the curve cleanly.
    pub(super) fn insert_key(&mut self, tick: Tick, key: CameraKey) {
        if !self.keys.contains_key(&tick) {
            if let (Some((&start, start_key)), Some((&end, end_key))) = (
                self.keys.range(..tick).next_back(),
                self.keys.range(tick + 1..).next(),
            ) {
                if let Some([out_off, in_off]) = self.path_offsets.get(&start).copied() {
                    let frac = ((tick - start) as f32 / (end - start).max(1) as f32).clamp(0., 1.);
                    let u = camera_curve(frac, self.easing.get(&start).copied().unwrap_or([0., 1.]));
                    let a = start_key.pos;
                    let b = end_key.pos;
                    let p0 = a;
                    let p1 = a.lerp(b, 1. / 3.) + Vec3::from(out_off);
                    let p2 = a.lerp(b, 2. / 3.) + Vec3::from(in_off);
                    let p3 = b;
                    let q0 = p0.lerp(p1, u);
                    let q1 = p1.lerp(p2, u);
                    let q2 = p2.lerp(p3, u);
                    let r0 = q0.lerp(q1, u);
                    let r1 = q1.lerp(q2, u);
                    let mid = key.pos;
                    let left = [
                        (q0 - a.lerp(mid, 1. / 3.)).to_array(),
                        (r0 - a.lerp(mid, 2. / 3.)).to_array(),
                    ];
                    let right = [
                        (r1 - mid.lerp(b, 1. / 3.)).to_array(),
                        (q2 - mid.lerp(b, 2. / 3.)).to_array(),
                    ];
                    let set_if_curved =
                        |map: &mut std::collections::BTreeMap<Tick, [[f32; 3]; 2]>,
                         k: Tick,
                         offs: [[f32; 3]; 2]| {
                            if Vec3::from(offs[0]).length_squared() < 1e-6
                                && Vec3::from(offs[1]).length_squared() < 1e-6
                            {
                                map.remove(&k);
                            } else {
                                map.insert(k, offs);
                            }
                        };
                    set_if_curved(&mut self.path_offsets, start, left);
                    set_if_curved(&mut self.path_offsets, tick, right);
                }
            }
        }
        self.keys.insert(tick, key);
    }

    pub(super) fn retime(&mut self, from: Tick, to: Tick) -> bool {
        let prev_before = self.keys.range(..from).next_back().map(|(&k, _)| k);
        let next_before = self.keys.range(from + 1..).next().map(|(&k, _)| k);
        if !move_key(&mut self.keys, from, to) {
            return false;
        }
        let prev_after = self.keys.range(..to).next_back().map(|(&k, _)| k);
        let next_after = self.keys.range(to + 1..).next().map(|(&k, _)| k);
        let crossed = prev_before != prev_after || next_before != next_after;
        let old_easing = self.easing.remove(&from);
        let old_offsets = self.path_offsets.remove(&from);
        if crossed {
            // Endpoints of the affected segments changed; do not transplant a
            // curve onto an unrelated keyframe pair.
            self.easing.remove(&to);
            self.path_offsets.remove(&to);
            if let Some(p) = prev_before {
                self.path_offsets.remove(&p);
            }
            if let Some(p) = prev_after {
                self.path_offsets.remove(&p);
            }
        } else {
            if let Some(v) = old_easing {
                self.easing.insert(to, v);
            } else {
                self.easing.remove(&to);
            }
            if let Some(v) = old_offsets {
                self.path_offsets.insert(to, v);
            } else {
                self.path_offsets.remove(&to);
            }
        }
        if let Some(last) = self.keys.keys().next_back().copied() {
            self.easing.remove(&last);
            self.path_offsets.remove(&last);
        }
        true
    }

    pub(super) fn remove_key(&mut self, tick: Tick) {
        self.keys.remove(&tick);
        self.easing.remove(&tick);
        self.path_offsets.remove(&tick);
        if let Some(last) = self.keys.keys().next_back().copied() {
            self.easing.remove(&last);
            self.path_offsets.remove(&last);
        }
    }

    pub(super) fn path_position(&self, start: Tick, a: Vec3, b: Vec3, t: f32) -> Vec3 {
        eval_path(a, b, self.path_offsets.get(&start).copied(), t)
    }
}

fn eval_path(a: Vec3, b: Vec3, offsets: Option<[[f32; 3]; 2]>, t: f32) -> Vec3 {
    let line = a.lerp(b, t);
    let Some([outgoing, incoming]) = offsets else {
        return line;
    };
    // The cubic through collinear, evenly spaced controls reduces to
    // lerp. Only the two interior Bernstein terms change as we bend it.
    line + Vec3::from(outgoing).lerp(Vec3::from(incoming), t) * (3. * t * (1. - t))
}

const GOLD: Color32 = Color32::from_rgb(255, 190, 84);
const BLUE: Color32 = Color32::from_rgb(76, 192, 255);
const LABELS: [&str; 3] = ["Start", "End", "Bend"];

#[derive(Clone, Copy)]
struct Shot {
    start: Tick,
    end: Tick,
    a: Vec3,
    b: Vec3,
}

impl Shot {
    fn new(fx: &CameraFxState, start: Tick, end: Tick) -> Self {
        Self {
            start,
            end,
            a: fx.keys[&start].pos,
            b: fx.keys[&end].pos,
        }
    }

    fn handles(self, fx: &CameraFxState) -> [Vec3; 3] {
        let [out, inc] = fx
            .path_offsets
            .get(&self.start)
            .copied()
            .unwrap_or_default();
        [
            self.a.lerp(self.b, 1. / 3.) + Vec3::from(out),
            self.a.lerp(self.b, 2. / 3.) + Vec3::from(inc),
            fx.path_position(self.start, self.a, self.b, 0.5),
        ]
    }

    // Offsets use the fixed world axes, independent of the editor camera.
    // The two inner cubic basis functions each contribute 3/8 at t = 1/2.
    fn offset(self, fx: &CameraFxState, handle: usize) -> Vec3 {
        let offsets = fx
            .path_offsets
            .get(&self.start)
            .copied()
            .unwrap_or_default()
            .map(Vec3::from);
        if handle == 2 {
            (offsets[0] + offsets[1]) * (3. / 8.)
        } else {
            offsets[handle]
        }
    }

    fn draw(
        self,
        painter: &Painter,
        fx: &CameraFxState,
        tick: Tick,
        project: impl Fn(Vec3) -> Option<Pos2>,
        hot: Option<usize>,
    ) {
        let ink = Color32::from_rgb(21, 26, 37);
        let blue = BLUE;
        let gold = GOLD;
        let points = self.handles(fx).map(&project);
        let ends = [project(self.a), project(self.b)];
        for (end, handle) in ends.into_iter().zip(points) {
            if let (Some(a), Some(b)) = (end, handle) {
                painter.line_segment([a, b], Stroke::new(2.5, ink));
                painter.line_segment([a, b], Stroke::new(1., gold));
            }
        }
        let offsets = fx.path_offsets.get(&self.start).copied();
        let mut runs: Vec<Vec<Pos2>> = Vec::new();
        let mut run: Vec<Pos2> = Vec::with_capacity(49);
        if let Some(p) = ends[0] {
            run.push(p);
        }
        for i in 1..=48 {
            if let Some(p) = project(eval_path(self.a, self.b, offsets, i as f32 / 48.)) {
                run.push(p);
            } else if run.len() >= 2 {
                runs.push(std::mem::take(&mut run));
            } else {
                run.clear();
            }
        }
        if run.len() >= 2 {
            runs.push(run);
        }
        for pts in &runs {
            painter.add(egui::Shape::line(pts.clone(), Stroke::new(4., ink)));
        }
        for pts in runs {
            painter.add(egui::Shape::line(pts, Stroke::new(2., blue)));
        }
        for p in ends.into_iter().flatten() {
            painter.rect_filled(Rect::from_center_size(p, Vec2::splat(12.)), 2., ink);
            painter.rect_filled(
                Rect::from_center_size(p, Vec2::splat(8.)),
                1.,
                Color32::WHITE,
            );
        }
        for (i, p) in points.into_iter().enumerate() {
            if let Some(p) = p {
                let r = if hot == Some(i) { 8. } else { 5. } + if mobile_ui() { 3. } else { 0. };
                painter.circle(
                    p,
                    r,
                    if i == 2 { blue } else { gold },
                    Stroke::new(1.5, ink),
                );
            }
        }
        let time = (tick - self.start) as f32 / (self.end - self.start) as f32;
        let t = camera_curve(
            time.clamp(0., 1.),
            fx.easing.get(&self.start).copied().unwrap_or([0., 1.]),
        );
        if let Some(p) = project(eval_path(self.a, self.b, offsets, t)) {
            painter.circle_stroke(p, 9., Stroke::new(4., ink));
            painter.circle_stroke(p, 9., Stroke::new(2., Color32::WHITE));
        }
    }
}

fn hit(points: [Option<Pos2>; 3], cursor: Pos2) -> Option<usize> {
    let radius = if mobile_ui() { 22. } else { 12. };
    points
        .into_iter()
        .enumerate()
        .filter_map(|(i, p)| Some((i, p?.distance(cursor))))
        .filter(|(_, dist)| *dist <= radius)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

// A release and subsequent mouse movement can arrive in one frame.
fn drag_cursor(ctx: &egui::Context) -> Option<Pos2> {
    ctx.input(|i| {
        if i.pointer.primary_down() {
            return i.pointer.interact_pos();
        }
        i.events.iter().find_map(|event| match event {
            egui::Event::PointerButton {
                button: egui::PointerButton::Primary,
                pressed: false,
                pos,
                ..
            } => Some(*pos),
            _ => None,
        })
    })
}

#[derive(Clone, Copy)]
struct Drag {
    start: Tick,
    handle: usize,
    origin: Pos2,
    offsets: [[f32; 3]; 2],
    right: Vec3,
    up: Vec3,
}

impl Drag {
    fn apply(self, fx: &mut CameraFxState, cursor: Pos2) {
        let d = cursor - self.origin;
        let delta = self.right * d.x - self.up * d.y;
        move_handle(fx, self.start, self.handle, self.offsets, delta);
    }
}

pub(super) fn move_handle(
    fx: &mut CameraFxState,
    start: Tick,
    handle: usize,
    mut offsets: [[f32; 3]; 2],
    delta: Vec3,
) {
    if handle == 2 {
        // Both controls contribute 3/8 at halfway. Keep the midpoint
        // under the cursor while preserving the difference in tangents.
        offsets = offsets.map(|v| (Vec3::from(v) + delta * (4. / 3.)).to_array());
    } else {
        let v = &mut offsets[handle];
        *v = (Vec3::from(*v) + delta).to_array();
    }
    if !offsets.iter().flatten().all(|v| v.is_finite()) {
        return;
    }
    for v in offsets.iter_mut().flatten() {
        if v.abs() < 1e-6 {
            *v = 0.;
        }
    }
    if offsets.iter().flatten().all(|v| v.abs() < 1e-6) {
        fx.path_offsets.remove(&start);
    } else {
        fx.path_offsets.insert(start, offsets);
    }
}

struct AxisDrag {
    arrow: GizmoHandle,
    pivot: Vec3,
    direction: Vec3,
    start_param: f32,
    amount: DragAmount,
}

impl AxisDrag {
    fn begin(arrow: GizmoHandle, pivot: Vec3, ray: rustudio_core::math::Ray) -> Option<Self> {
        let direction = Vec3::AXES[arrow.axis] * arrow.sign;
        Some(Self {
            arrow,
            pivot,
            direction,
            start_param: ray.closest_on_line(pivot, direction)?,
            amount: DragAmount::default(),
        })
    }

    fn delta(&mut self, ray: rustudio_core::math::Ray, snap: Option<f32>, shift: bool) -> Vec3 {
        let distance = self.amount.axis_distance(
            ray.closest_on_line(self.pivot, self.direction),
            self.start_param,
            snap,
            shift,
            true,
        );
        self.direction * distance
    }
}

fn move_arrows(rect: Rect, cam: &Camera, point: Vec3) -> Vec<(GizmoHandle, Vec<Pos2>)> {
    let pivot = Xform {
        pos: point,
        rot: glam::Mat3::IDENTITY,
    };
    let mut arrows = viewport_dragger::build_gizmo_handles(rect, cam, &pivot, ToolMode::Move);
    // When looking squarely across the shot, two world axes can project
    // onto the same line. Keep one arrow on each side so both remain usable.
    let mut signs = [0.; 3];
    for (a, p) in &arrows {
        if a.sign < 0. || signs[a.axis] != 0. {
            continue;
        }
        for (b, q) in &arrows {
            if b.axis <= a.axis || signs[b.axis] != 0. {
                continue;
            }
            let x = p[1] - p[0];
            let y = q[1] - q[0];
            let lx = x.length();
            let ly = y.length();
            // Only flip when both arrows have visible screen length AND project
            // nearly along the same direction; foreshortening an orthogonal axis
            // must not delete valid arrows.
            if lx > 4. && ly > 4. && x.normalized().dot(y.normalized()) > 0.94 {
                signs[a.axis] = 1.;
                signs[b.axis] = -b.sign;
                break;
            }
        }
    }
    arrows.retain(|(h, _)| signs[h.axis] == 0. || signs[h.axis] == h.sign);
    arrows
}

#[derive(Default)]
pub(super) struct PathEditor {
    selected: Option<usize>,
    height: bool,
    move_gizmo: bool,
    viewport_drag: Option<(Drag, Option<AxisDrag>, bool)>,
    graph_drag: Option<(Drag, Pos2)>,
}

fn bend(fx: &mut CameraFxState, start: Tick, axis: Vec3, length: f32) {
    let bend = length.max(1.) * 0.4;
    for v in fx.path_offsets.entry(start).or_default() {
        let p = Vec3::from(*v);
        *v = (p + axis * (bend - p.dot(axis))).to_array();
    }
}

impl PathEditor {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn panel(
        &mut self,
        ui: &mut Ui,
        fx: &mut CameraFxState,
        (start, end): (Tick, Tick),
        tick: Tick,
        fps: u32,
        cam: &mut Camera,
        act: &mut BeeExtrasAction,
    ) -> Option<Tick> {
        let shot = Shot::new(fx, start, end);
        let chord = shot.b - shot.a;
        let along = chord.normalize_or(Vec3::X);
        let sideways = along.cross(Vec3::Y).normalize_or(Vec3::Z);
        let frame = |t: Tick| {
            (t as f32 * fps as f32 / crate::anim_editor::constants::TICK_FREQUENCY as f32).round()
                as i32
        };
        let mut preview = None;
        ui.horizontal_wrapped(|ui| {
            if crate::anim_editor::surfaces::primary(ui, "Show in 3D")
                .on_hover_text("Unlock the viewport and fit both keys and their handles")
                .clicked()
            {
                fx.enabled = true;
                fx.lock_viewport = false;
                fx.pip_preview = true;
                let center = shot.a.lerp(shot.b, 0.5);
                let radius = shot
                    .handles(fx)
                    .into_iter()
                    .map(|p| p.distance(center))
                    .fold(chord.length() * 0.5, f32::max);
                cam.select_view(sideways + sideways.cross(along));
                let size = ui.ctx().content_rect().size();
                let w = size.x * (1. - cam.ndc_offset.x.abs());
                let h = size.y * (1. - cam.ndc_offset.y.abs());
                let scale = (size.y / w.min(h).max(1.)).max(1.);
                cam.frame(center, radius.max(1.) * scale);
                act.framed_path = true;
                ui.ctx().request_repaint();
            }
            if ui
                .button("Preview")
                .on_hover_text("Play from the first key of this shot")
                .clicked()
            {
                fx.enabled = true;
                if !fx.lock_viewport {
                    fx.pip_preview = true;
                }
                preview = Some(start);
            }
            super::timeline::capture_button(ui, fx, tick, cam, act, false);
        });
        let card = crate::anim_editor::surfaces::card(ui).inner_margin(8);
        card.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.strong(format!("Path   {} → {}", frame(start), frame(end)));
                if ui.button("Add arc").clicked() {
                    bend(fx, start, sideways, chord.length());
                    self.selected = Some(2);
                    act.needs_rig_step = true;
                }
                if ui
                    .add_enabled(
                        fx.path_offsets.contains_key(&start),
                        egui::Button::new("Straighten"),
                    )
                    .clicked()
                {
                    fx.path_offsets.remove(&start);
                    act.needs_rig_step = true;
                }
            });
            if !fx.enabled || fx.lock_viewport {
                ui.label("Tap Show in 3D to unlock the view and edit the path.");
            } else {
                self.handle_controls(ui, shot, fx, act);
            }
        });
        egui::CollapsingHeader::new("2D views and presets")
            .default_open(false)
            .show(ui, |ui| self.graph(ui, fx, (start, end), tick, act));
        if act.needs_rig_step {
            act.pause_path = true;
        }
        preview
    }

    fn handle_controls(
        &mut self,
        ui: &mut Ui,
        shot: Shot,
        fx: &mut CameraFxState,
        act: &mut BeeExtrasAction,
    ) {
        let selected = self.selected.get_or_insert(2);
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 2. * ui.spacing().item_spacing.x) / 3.;
            for i in [0, 2, 1] {
                let (r, resp) = ui.allocate_exact_size(Vec2::new(width, 36.), Sense::click());
                if resp.clicked() {
                    *selected = i;
                }
                let color = if i == 2 { BLUE } else { GOLD };
                let active = i == *selected;
                let p = ui.painter();
                p.rect_filled(
                    r,
                    6.,
                    if active {
                        color.gamma_multiply(0.20)
                    } else {
                        ui.visuals().widgets.inactive.weak_bg_fill
                    },
                );
                if active || resp.hovered() {
                    p.rect_stroke(r, 6., Stroke::new(1., color), egui::StrokeKind::Inside);
                }
                p.circle_filled(r.center() - Vec2::new(20., 0.), 5., color);
                p.text(
                    r.center() + Vec2::new(7., 0.),
                    Align2::CENTER_CENTER,
                    LABELS[i],
                    FontId::proportional(13.),
                    ui.visuals().text_color(),
                );
            }
        });
        let i = *selected;
        ui.horizontal_wrapped(|ui| {
            if crate::anim_editor::surfaces::toggle(ui, &mut self.move_gizmo, "Move gizmo")
                .changed()
            {
                act.pause_path = true;
                self.viewport_drag = None;
            }
            ui.weak(if self.move_gizmo {
                "Drag an arrow or a dot."
            } else {
                "Drag a dot freely."
            });
        });
        let offset = shot.offset(fx, i);
        let mut value = offset;
        let speed = (shot.a.distance(shot.b) / 250.).clamp(0.01, 5.);
        ui.push_id(("path_offset", shot.start, i), |ui| {
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 2. * ui.spacing().item_spacing.x) / 3.;
                for (axis, label) in ["X", "Y", "Z"].into_iter().enumerate() {
                    let prefix = egui::RichText::new(format!("{label} ")).strong().color(crate::viewport::gizmo_color(axis));
                    let field = egui::DragValue::new(&mut value[axis])
                        .speed(speed)
                        .prefix(prefix)
                        .max_decimals(3)
                        .update_while_editing(false);
                    let response = ui.add_sized([width, 36.], field)
                        .on_hover_text("Drag to adjust or tap to enter a value. Zero aligns with the straight path.");
                    act.pause_path |= response.dragged() || response.has_focus();
                }
            });
        });
        if value != offset && value.is_finite() {
            let offsets = fx
                .path_offsets
                .get(&shot.start)
                .copied()
                .unwrap_or_default();
            move_handle(fx, shot.start, i, offsets, value - offset);
            act.needs_rig_step = true;
        }
    }

    pub(super) fn graph(
        &mut self,
        ui: &mut Ui,
        fx: &mut CameraFxState,
        (start, end): (Tick, Tick),
        tick: Tick,
        act: &mut BeeExtrasAction,
    ) {
        let shot = Shot::new(fx, start, end);
        let chord = shot.b - shot.a;
        let along = chord.normalize_or(Vec3::X);
        let sideways = along.cross(Vec3::Y).normalize_or(Vec3::Z);
        let up = ui
            .horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.;
                ui.spacing_mut().button_padding.x = 5.;
                ui.selectable_value(&mut self.height, false, "Sideways")
                    .on_hover_text("Bend left or right along the shot");
                ui.selectable_value(&mut self.height, true, "Height")
                    .on_hover_text("Bend up or down along the shot");
                ui.separator();
                let axis = if self.height {
                    sideways.cross(along)
                } else {
                    sideways
                };
                if ui
                    .button("Arc")
                    .on_hover_text("Bend the path in this plane")
                    .clicked()
                {
                    bend(fx, start, axis, chord.length());
                    act.needs_rig_step = true;
                }
                let curved = fx.path_offsets.contains_key(&start);
                if ui
                    .add_enabled(curved, egui::Button::new("Flip"))
                    .on_hover_text("Mirror the bend in this plane")
                    .clicked()
                {
                    for v in fx.path_offsets.get_mut(&start).unwrap() {
                        let p = Vec3::from(*v);
                        *v = (p - 2. * axis * p.dot(axis)).to_array();
                    }
                    act.needs_rig_step = true;
                }
                if ui
                    .add_enabled(curved, egui::Button::new("Straight"))
                    .on_hover_text("Clear both path handles")
                    .clicked()
                {
                    fx.path_offsets.remove(&start);
                    act.needs_rig_step = true;
                }
                axis
            })
            .inner;
        let height = if mobile_ui() {
            (ui.clip_rect().height() - 146.).clamp(90., 152.)
        } else {
            112.
        };
        let (rect, mut response) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 6., Color32::from_rgb(24, 29, 39));
        let flatten = |p: Vec3| Vec2::new((p - shot.a).dot(along), -(p - shot.a).dot(up));
        let handles = shot.handles(fx);
        let mut bounds = Rect::from_two_pos(Pos2::ZERO, flatten(shot.b).to_pos2());
        for p in handles {
            bounds.extend_with(flatten(p).to_pos2());
        }
        let scale = ((rect.width() - 40.).max(1.) / bounds.width().max(1.))
            .min((rect.height() - 32.) / bounds.height().max(0.01));
        let origin = rect.center() - bounds.center().to_vec2() * scale;
        // Only handles capture a drag, so swiping the rest scrolls the panel.
        // Keep the projection fixed through the release frame, then refit.
        self.graph_drag = self.graph_drag.filter(|(d, _)| {
            d.start == start
                && ui.input(|i| i.pointer.primary_down() || i.pointer.primary_released())
        });
        let (origin, scale) = self
            .graph_drag
            .map_or((origin, scale), |(d, p)| (p, d.right.length().recip()));
        let to_screen = |p| origin + flatten(p) * scale;
        let project = |p| Some(to_screen(p));
        for (i, handle) in handles.into_iter().enumerate() {
            let size = if mobile_ui() { 44. } else { 24. };
            let target = Rect::from_center_size(to_screen(handle), Vec2::splat(size));
            response |= ui.interact(
                target.intersect(rect),
                ui.id().with(("path_handle", i)),
                Sense::drag(),
            );
        }
        painter.hline(
            rect.x_range(),
            origin.y,
            Stroke::new(1., Color32::from_gray(68)),
        );
        let hot = response
            .hover_pos()
            .and_then(|p| hit(handles.map(project), p));
        if response.drag_started() {
            if let Some(origin_px) = ui.input(|i| i.pointer.press_origin()) {
                if let Some(handle) = hit(handles.map(project), origin_px) {
                    self.selected = Some(handle);
                    self.graph_drag = Some((
                        Drag {
                            start,
                            handle,
                            origin: origin_px,
                            offsets: fx.path_offsets.get(&start).copied().unwrap_or_default(),
                            right: along / scale,
                            up: up / scale,
                        },
                        origin,
                    ));
                }
            }
        }
        let down = ui.input(|i| i.pointer.primary_down());
        if let Some((drag, _)) = self.graph_drag {
            if let Some(p) = drag_cursor(ui.ctx()) {
                drag.apply(fx, p);
                act.needs_rig_step = true;
            }
            if down {
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            }
        } else if hot.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }
        shot.draw(
            &painter,
            fx,
            tick,
            project,
            self.graph_drag.map(|(d, _)| d.handle).or(hot),
        );
        // Clear the frozen projection after drawing the release frame and
        // request one repaint so touchscreens refit immediately without hover.
        if !down && self.graph_drag.take().is_some() {
            ui.ctx().request_repaint();
        }
        if mobile_ui() {
            ui.weak("Drag blue to bend the path. Gold adjusts each end.");
        } else {
            ui.small("Drag blue to bend the path or gold to fine-tune it.");
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn viewport(
        &mut self,
        v: &NativeViewportCtx<'_>,
        fx: &mut CameraFxState,
        tick: Tick,
        editing: bool,
        playing: bool,
        view: Rect,
        monitor: Option<Rect>,
    ) -> bool {
        let Some((start, end)) = fx
            .segment(tick)
            .filter(|_| editing && fx.enabled && !fx.lock_viewport)
        else {
            self.viewport_drag = None;
            return false;
        };
        let shot = Shot::new(fx, start, end);
        let project = |p| v.cam.project(v.rect, p);
        let handles = shot.handles(fx);
        let (cursor, pressed, down, secondary_down, modifiers) = v.ctx.input(|i| {
            (
                i.pointer.interact_pos(),
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.pointer.secondary_down(),
                i.modifiers,
            )
        });
        let painter = v.painter.with_clip_rect(view);
        let pointer = cursor
            .filter(|_| {
                !modifiers.alt
                    && !secondary_down
                    && (v.resp.hovered() || pressed)
                    && v.resp.sense.interactive()
            })
            .filter(|p| {
                view.contains(*p) && (!fx.pip_preview || !monitor.is_some_and(|r| r.contains(*p)))
            });
        if self
            .viewport_drag
            .as_ref()
            .is_some_and(|(d, _, _)| d.start != start)
        {
            self.viewport_drag = None;
        }
        let selected = self.selected.unwrap_or(2);
        let show_gizmo = self.move_gizmo && !playing;
        let mut arrows = if show_gizmo && (self.viewport_drag.is_none() || pressed) {
            move_arrows(v.rect, v.cam, handles[selected])
        } else {
            Vec::new()
        };
        // Keep every dot selectable, even where an arrow crosses the path.
        let hot = pointer.and_then(|p| hit(handles.map(project), p));
        let arrow = pointer
            .filter(|_| hot.is_none())
            .and_then(|p| viewport_dragger::hit_test_handles(&arrows, p));
        if pressed {
            self.viewport_drag = pointer.and_then(|origin| {
                let handle = hot.or_else(|| arrow.map(|_| selected))?;
                let pivot = handles[handle];
                let axis = match arrow {
                    Some(h) => Some(AxisDrag::begin(h, pivot, v.cam.ray(v.rect, origin))?),
                    None => None,
                };
                self.selected = Some(handle);
                let units = v.cam.world_per_px(v.rect, pivot);
                let moved = axis.is_some();
                Some((
                    Drag {
                        start,
                        handle,
                        origin,
                        offsets: fx.path_offsets.get(&start).copied().unwrap_or_default(),
                        right: v.cam.right() * units,
                        up: v.cam.up() * units,
                    },
                    axis,
                    moved,
                ))
            });
        }
        let dragging = self.viewport_drag.is_some();
        let mut active_arrow = None;
        if let Some((d, axis, moved)) = &mut self.viewport_drag {
            if let Some(p) = drag_cursor(v.ctx) {
                if let Some(axis) = axis {
                    active_arrow = Some(axis.arrow);
                    let delta = axis.delta(v.cam.ray(v.rect, p), v.snap_move, modifiers.shift);
                    move_handle(fx, d.start, d.handle, d.offsets, delta);
                    v.ctx.request_repaint();
                } else {
                    // Require a small deadzone before mutating the curve on a
                    // free dot press so tapping a handle to attach the Move
                    // gizmo doesn't jitter the path.
                    if !*moved && (p - d.origin).length() >= 5.0 {
                        *moved = true;
                    }
                    if *moved {
                        d.apply(fx, p);
                        v.ctx.request_repaint();
                    }
                }
            }
            if show_gizmo {
                arrows = move_arrows(v.rect, v.cam, shot.handles(fx)[d.handle]);
            }
            v.ctx.set_cursor_icon(CursorIcon::Grabbing);
        } else if hot.is_some() || arrow.is_some() {
            v.ctx.set_cursor_icon(CursorIcon::Grab);
        }
        if !down {
            self.viewport_drag = None;
        }
        if show_gizmo {
            viewport_dragger::draw_gizmo_handles(
                &painter,
                &arrows,
                arrow.filter(|_| !dragging),
                active_arrow,
            );
        }
        let active = if show_gizmo || dragging {
            self.selected
        } else {
            hot.or(self.selected)
        };
        shot.draw(&painter, fx, tick, project, Some(active.unwrap_or(2)));
        dragging
    }
}

#[test]
fn free_drag_and_world_axis_edits_keep_the_keys_fixed() {
    let mut fx = CameraFxState::default();
    let mut cam = Camera::default();
    cam.yaw = 0.7;
    cam.pitch = -0.4;
    for (tick, pos) in [(0, Vec3::ZERO), (2400, Vec3::X * 12.)] {
        cam.pos = pos;
        fx.keys
            .insert(tick, super::extras::CameraKey::capture(&cam));
    }
    let shot = Shot::new(&fx, 0, 2400);
    let [start, end, _] = shot.handles(&fx);
    let drag = Drag {
        start: 0,
        handle: 0,
        origin: Pos2::ZERO,
        offsets: [[0.; 3]; 2],
        right: cam.right() * 0.1,
        up: cam.up() * 0.1,
    };
    drag.apply(&mut fx, Pos2::new(20., -10.));
    let moved = shot.handles(&fx)[0];
    assert!((moved - start).dot(cam.forward()).abs() < 1e-5);
    let offsets = fx.path_offsets[&0];
    let original = shot.offset(&fx, 0);
    move_handle(&mut fx, 0, 0, offsets, Vec3::Z * 3.);
    assert_eq!(shot.offset(&fx, 0), original + Vec3::Z * 3.);
    let [a, b, mid] = shot.handles(&fx);
    assert!((a - moved - Vec3::Z * 3.).length() < 1e-5);
    assert_eq!(b, end);
    let offsets = fx.path_offsets[&0];
    let bend = shot.offset(&fx, 2);
    move_handle(&mut fx, 0, 2, offsets, Vec3::Y);
    assert!((shot.offset(&fx, 2) - bend - Vec3::Y).length() < 1e-5);
    let [a2, b2, mid2] = shot.handles(&fx);
    assert!((mid2 - mid - Vec3::Y).length() < 1e-5);
    assert!(((b2 - a2) - (b - a)).length() < 1e-5);
    for (t, p) in [(0., shot.a), (1., shot.b)] {
        assert_eq!(fx.path_position(0, shot.a, shot.b, t), p);
    }
}

#[test]
fn camera_move_gizmo_keeps_each_axis_pickable_and_snaps_from_the_grab() {
    let _mode =
        rustudio_core::rustudio_settings::override_ui_mode_for_thread(Some(true), Some(true));
    let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(375., 812.));
    let mut cam = Camera::default();
    cam.ndc_offset.y = 0.5;
    cam.select_view(Vec3::Y + Vec3::Z);
    cam.frame(Vec3::ZERO, 12.);
    let pivot = Vec3::ZERO;
    let arrows = move_arrows(rect, &cam, pivot);
    for axis in 0..3 {
        let (arrow, line) = arrows.iter().find(|(a, _)| a.axis == axis).unwrap();
        assert_eq!(
            viewport_dragger::hit_test_handles(&arrows, line[1]),
            Some(*arrow)
        );
        let dir = Vec3::AXES[axis] * arrow.sign;
        let ray = |t| cam.ray(rect, cam.project(rect, pivot + dir * t).unwrap());
        let mut drag = AxisDrag::begin(*arrow, pivot, ray(2.)).unwrap();
        assert_eq!(drag.delta(ray(2.), Some(1.), false), Vec3::ZERO);
        assert_eq!(drag.delta(ray(3.7), Some(1.), false), dir * 2.);
        let fine = drag.delta(ray(4.7), Some(1.), true);
        assert!((fine - dir * 2.1).length() < 1e-4);
    }
    assert!(!PathEditor::default().move_gizmo);
}

#[test]
fn insert_key_subdivides_curve_and_cross_key_retime_does_not_transplant() {
    let mut fx = CameraFxState::default();
    let key = |pos| CameraKey {
        pos,
        yaw: 0.,
        pitch: 0.,
        fov_deg: 70.,
    };
    fx.keys.insert(0, key(Vec3::ZERO));
    fx.keys.insert(2400, key(Vec3::X * 12.));
    fx.easing.insert(0, [1. / 3., 2. / 3.]); // Linear
    fx.path_offsets.insert(0, [[0., 6., 0.], [0., 6., 0.]]);
    let orig_25 = fx.path_position(0, Vec3::ZERO, Vec3::X * 12., 0.25);
    let orig_50 = fx.path_position(0, Vec3::ZERO, Vec3::X * 12., 0.50);
    let orig_75 = fx.path_position(0, Vec3::ZERO, Vec3::X * 12., 0.75);

    // Inserting a key right on the midpoint subdivides the cubic identically.
    fx.insert_key(1200, key(orig_50));
    let left_mid = fx.path_position(0, Vec3::ZERO, orig_50, 0.5);
    let right_mid = fx.path_position(1200, orig_50, Vec3::X * 12., 0.5);
    assert!((left_mid - orig_25).length() < 1e-4, "{left_mid} vs {orig_25}");
    assert!((right_mid - orig_75).length() < 1e-4, "{right_mid} vs {orig_75}");

    // Cross-key retime (moving key 0 across key 1200 to 1800) drops the broken
    // curve offsets instead of transplanting 0's curve onto [1800, 2400].
    assert!(fx.retime(0, 1800));
    assert!(!fx.path_offsets.contains_key(&1800));
    assert!(!fx.path_offsets.contains_key(&1200));
}

#[test]
fn move_arrows_keeps_both_orthogonal_signs_when_one_axis_is_foreshortened() {
    let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(800., 600.));
    let mut cam = Camera::default();
    // Look ~6 degrees off the Z axis along the X/Y diagonal so Z is foreshortened
    // (~12px) while X and Y are 45° apart from Z and 90° from each other.
    cam.select_view(Vec3::new(0.08, 0.08, 1.0));
    cam.frame(Vec3::ZERO, 12.);
    let arrows = move_arrows(rect, &cam, Vec3::ZERO);
    // Both +X/-X and +Y/-Y must stay present (foreshortened Z must not prune them).
    assert_eq!(arrows.iter().filter(|(a, _)| a.axis == 0).count(), 2);
    assert_eq!(arrows.iter().filter(|(a, _)| a.axis == 1).count(), 2);
}

#[test]
fn viewport_tap_selects_handle_without_mutating_and_drag_moves_past_deadzone() {
    let ctx = egui::Context::default();
    let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(800., 600.));
    let mut cam = Camera::default();
    cam.select_view(Vec3::new(0., 0.3, 1.));
    cam.frame(Vec3::new(5., 0., 0.), 12.);
    let mut fx = CameraFxState {
        enabled: true,
        ..Default::default()
    };
    for (tick, pos) in [(0, Vec3::ZERO), (2400, Vec3::X * 10.)] {
        fx.keys.insert(
            tick,
            CameraKey {
                pos,
                yaw: 0.,
                pitch: 0.,
                fov_deg: 70.,
            },
        );
    }
    let mut editor = PathEditor {
        move_gizmo: true,
        ..Default::default()
    };
    let shot = Shot::new(&fx, 0, 2400);
    let start_handle_px = cam.project(rect, shot.handles(&fx)[0]).unwrap();
    let mut doc = rustudio_core::doc::Document::new_place();
    let scene = rustudio_render::scene::Scene::default();
    let mut run_step = |editor: &mut PathEditor, fx: &mut CameraFxState, events: Vec<egui::Event>| {
        let mut dragging = false;
        let mut reqs = Vec::new();
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(rect),
                events,
                ..Default::default()
            },
            |ui| {
                let resp = ui.allocate_rect(rect, Sense::click_and_drag());
                let painter = ui.painter();
                let v = NativeViewportCtx {
                    ctx: &ctx,
                    painter,
                    rect,
                    resp: &resp,
                    cam: &cam,
                    scene: &scene,
                    doc: &mut doc,
                    is_playing: false,
                    studio_tool: crate::app::Tool::Select,
                    snap_move: None,
                    snap_rot: None,
                    requests: &mut reqs,
                };
                dragging = editor.viewport(&v, fx, 0, true, false, rect, None);
            },
        );
        out.textures_delta.clear();
        dragging
    };
    // Press on Start dot + 2px jitter + release: selects handle 0 without mutating curve.
    let jitter = start_handle_px + Vec2::new(2., 1.);
    assert!(run_step(
        &mut editor,
        &mut fx,
        vec![
            egui::Event::PointerMoved(start_handle_px),
            egui::Event::PointerButton {
                pos: start_handle_px,
                pressed: true,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            },
        ],
    ));
    assert!(run_step(
        &mut editor,
        &mut fx,
        vec![egui::Event::PointerMoved(jitter)],
    ));
    run_step(
        &mut editor,
        &mut fx,
        vec![egui::Event::PointerButton {
            pos: jitter,
            pressed: false,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    assert_eq!(editor.selected, Some(0));
    assert!(fx.path_offsets.is_empty(), "2px tap jitter should not bend curve");

    // Dragging 30px past the deadzone mutates the curve cleanly.
    let dragged_pos = start_handle_px + Vec2::new(0., -30.);
    run_step(
        &mut editor,
        &mut fx,
        vec![
            egui::Event::PointerMoved(start_handle_px),
            egui::Event::PointerButton {
                pos: start_handle_px,
                pressed: true,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            },
        ],
    );
    run_step(
        &mut editor,
        &mut fx,
        vec![egui::Event::PointerMoved(dragged_pos)],
    );
    run_step(
        &mut editor,
        &mut fx,
        vec![egui::Event::PointerButton {
            pos: dragged_pos,
            pressed: false,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    assert!(fx.path_offsets.contains_key(&0), "30px drag should bend curve");
}
