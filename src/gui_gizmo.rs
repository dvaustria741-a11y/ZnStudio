//! Native 2D GUI editing gizmos for edit-mode `ScreenGui` `GuiObject`s.
//!
//! Features:
//! - Hover & selection outlines (plus subtle dashed parent-container outline).
//! - Single-select and multi-select group bounding box with 8 oriented resize
//!   handles and a top rotation handle (with magnetic 90° snapping).
//! - Draggable `AnchorPoint` crosshair (compensating `Position` so the box stays
//!   visually fixed, snapping to 0 / 0.5 / 1).
//! - Drag-to-move (single & multi-select), `UIListLayout` drag-to-reorder
//!   (`LayoutOrder`), and layout/constraint awareness (`UIPadding`, `UIScale`,
//!   `UIAspectRatioConstraint`, `UISizeConstraint`, `UIGridLayout`, etc.).
//! - Alignment snap guides, equal-gap spacing detection & bars, edge-distance
//!   rulers (while moving or `Alt`-hovering), and numeric measurement pills.
//! - Arrow-key pixel nudging (`1 px`, `Shift+Arrow` = `10 px`).
//! - Direct in-place text editing (single-click for `TextBox`, double-click
//!   for `TextLabel` / `TextButton`) using the engine's native caret & selection.
//! - Single-step undo/redo commits and `Escape` cancel.

use egui::{
    Color32, CursorIcon, FontId, Key, Painter, PointerButton, Pos2, Rect, Response, Shape, Stroke,
    StrokeKind, Vec2,
};
use rbx_dom_weak::types::{Ref, UDim, UDim2, Variant, Vector2 as RbxVec2};
use rbx_dom_weak::ustr;
use rustudio_core::doc::{self, enum_u32, f32_of, Document};
use rustudio_engine::gui::GuiBox;
use rustudio_engine::theme;

use crate::app::Editor;

const HANDLE_RADIUS_DESKTOP: f32 = 4.0;
const HANDLE_RADIUS_TOUCH: f32 = 5.0;
const HANDLE_HIT_DESKTOP: f32 = 9.0;
const HANDLE_HIT_TOUCH: f32 = 22.0;
const ANCHOR_HIT_DESKTOP: f32 = 8.5;
const ANCHOR_HIT_TOUCH: f32 = 18.0;
const ROTATE_STEM_PX: f32 = 22.0;
const ROTATE_HANDLE_RADIUS: f32 = 5.0;
const SNAP_THRESHOLD_PX: f32 = 5.0;
const ROTATE_SNAP_90_DEG: f32 = 4.5;
const ANCHOR_SNAP_EPS: f32 = 0.05;

fn gui_precise_pointer() -> bool {
    rustudio_core::rustudio_settings::virtual_mouse_enabled()
        || crate::virtual_mouse::is_physical_mouse_active()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuiHandle {
    Resize { hx: i8, hy: i8 },
    Rotate,
    AnchorPoint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParentLayout {
    None,
    List { horizontal: bool },
    Locked(&'static str),
}

#[derive(Clone, Debug)]
struct GuiDragTarget {
    r: Ref,
    parent_size: Vec2,
    parent_rot: f32,
    ui_scale: f32,
    start_box: GuiBox,
    start_pos: UDim2,
    start_size: UDim2,
    start_rot: f32,
    anchor: [f32; 2],
    aspect_ratio: Option<f32>,
    min_size: Vec2,
    max_size: Vec2,
    orig_pos: Option<Variant>,
    orig_size: Option<Variant>,
    orig_rot: Option<Variant>,
    orig_anchor: Option<Variant>,
}

#[derive(Clone, Debug)]
struct ListReorderItem {
    r: Ref,
    orig_order: Option<Variant>,
    start_box: GuiBox,
}

#[derive(Clone, Debug)]
enum GuiDragKind {
    Move,
    Resize { hx: i8, hy: i8 },
    GroupResize { hx: i8, hy: i8, group_box: GuiBox },
    Rotate { center_canvas: Pos2, start_angle_rad: f32, snapped_90: bool },
    GroupRotate { center_canvas: Pos2, start_angle_rad: f32, snapped_90: bool },
    AnchorPoint,
    ListReorder {
        horizontal: bool,
        dragged: Ref,
        siblings: Vec<ListReorderItem>,
        insert_line: Option<(Pos2, Pos2)>,
    },
}

#[derive(Clone, Copy, Debug)]
struct SnapGuide {
    a: Pos2,
    b: Pos2,
}

#[derive(Clone, Debug)]
struct DistanceRuler {
    a: Pos2,
    b: Pos2,
    label: String,
    is_gap: bool,
}

#[derive(Clone, Debug)]
pub struct GuiGizmoDrag {
    kind: GuiDragKind,
    start_canvas: Pos2,
    targets: Vec<GuiDragTarget>,
    guides: Vec<SnapGuide>,
    rulers: Vec<DistanceRuler>,
    readout: Option<(Pos2, String, bool)>,
}

#[derive(Clone, Debug)]
pub struct InlineTextEdit {
    pub r: Ref,
    pub text: String,
    pub orig: Option<Variant>,
    pub multiline: bool,
}

#[derive(Default)]
pub struct GuiGizmoState {
    pub drag: Option<GuiGizmoDrag>,
    pub inline_text: Option<InlineTextEdit>,
    inline_history: egui::util::undoer::Undoer<String>,
    /// Screen-space rect of the floating GUI quick-action toolbar (used to block
    /// viewport/gizmo click-through when tapping toolbar buttons).
    toolbar_rect: Option<Rect>,
}

impl GuiGizmoState {
    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn is_editing_text(&self) -> bool {
        self.inline_text.is_some()
    }

    pub(crate) fn inline_history_available(&self, redo: bool) -> Option<bool> {
        let text = &self.inline_text.as_ref()?.text;
        Some(if redo { self.inline_history.has_redo(text) } else { self.inline_history.has_undo(text) })
    }
}

#[derive(Clone, Copy)]
struct CanvasMapper {
    origin: Pos2,
    pointer_map: Option<egui::emath::TSTransform>,
}

impl CanvasMapper {
    fn from_editor(ed: &Editor, rect: Rect) -> Self {
        if let Some(dev) = &ed.game.device {
            return Self {
                origin: dev.safe_rect_dev().min,
                pointer_map: Some(dev.pointer_transform()),
            };
        }
        let origin = ed.game.gui.device.map_or(rect.min, |d| d.screen.min);
        Self {
            origin,
            pointer_map: ed.game.gui.pointer_map,
        }
    }

    fn to_screen(self, c: Pos2) -> Pos2 {
        let dev = self.origin + c.to_vec2();
        self.pointer_map.map_or(dev, |m| m.inverse() * dev)
    }

    fn to_canvas(self, p: Pos2) -> Pos2 {
        let dev = self.pointer_map.map_or(p, |m| m * p);
        (dev - self.origin).to_pos2()
    }
}

/// Returns true if `r` is a `GuiObject` inside an edit-mode `ScreenGui` (not a
/// `SurfaceGui` or `BillboardGui`).
fn is_screen_gui_object(doc: &Document, r: Ref) -> bool {
    let Some(cls) = doc.class_of(r) else { return false };
    if !doc::is_a(cls.as_str(), "GuiObject") {
        return false;
    }
    let mut cur = r;
    while let Some(inst) = doc.dom.get_by_ref(cur) {
        let p = inst.parent();
        if p.is_none() {
            return false;
        }
        let Some(pcls) = doc.class_of(p) else { return false };
        match pcls.as_str() {
            "ScreenGui" => return true,
            "SurfaceGui" | "BillboardGui" | "AdGui" => return false,
            _ => cur = p,
        }
    }
    false
}

fn is_text_editable_gui(doc: &Document, r: Ref) -> bool {
    matches!(
        doc.class_of(r).as_deref(),
        Some("TextLabel" | "TextButton" | "TextBox")
    )
}

/// Selected top-level `GuiObject`s (skipping descendants whose ancestor is also
/// selected so group moves/resizes/rotates don't apply twice).
fn selected_screen_guis(ed: &Editor) -> Vec<Ref> {
    let mut raw: Vec<Ref> = ed
        .game
        .doc
        .selection
        .iter()
        .copied()
        .filter(|&r| is_screen_gui_object(&ed.game.doc, r) && ed.game.gui.layout.contains_key(&r))
        .collect();
    if raw.len() <= 1 {
        return raw;
    }
    let set: rustc_hash::FxHashSet<Ref> = raw.iter().copied().collect();
    raw.retain(|&r| {
        let mut cur = r;
        while let Some(inst) = ed.game.doc.dom.get_by_ref(cur) {
            let p = inst.parent();
            if p.is_none() {
                break;
            }
            if set.contains(&p) {
                return false;
            }
            cur = p;
        }
        true
    });
    raw
}

fn read_udim2(doc: &Document, r: Ref, prop: &str, default: UDim2) -> UDim2 {
    match doc.prop(r, prop) {
        Some(Variant::UDim2(u)) => u,
        _ => default,
    }
}

fn read_udim(doc: &Document, r: Ref, prop: &str) -> UDim {
    match doc.prop(r, prop) {
        Some(Variant::UDim(u)) => u,
        _ => UDim::new(0.0, 0),
    }
}

fn read_f32(doc: &Document, r: Ref, prop: &str, default: f32) -> f32 {
    f32_of(doc.prop(r, prop)).unwrap_or(default)
}

fn read_anchor(doc: &Document, r: Ref) -> [f32; 2] {
    match doc.prop(r, "AnchorPoint") {
        Some(Variant::Vector2(v)) => [v.x, v.y],
        _ => [0.0, 0.0],
    }
}

fn read_vec2(doc: &Document, r: Ref, prop: &str, default: Vec2) -> Vec2 {
    match doc.prop(r, prop) {
        Some(Variant::Vector2(v)) => Vec2::new(v.x, v.y),
        _ => default,
    }
}

/// Product of `UIScale.Scale` on `r` and all its ancestors up to `ScreenGui`.
pub(crate) fn ancestor_ui_scale(doc: &Document, r: Ref) -> f32 {
    let mut scale = 1.0f32;
    let mut cur = Some(r);
    while let Some(node) = cur.filter(|n| n.is_some()) {
        if let Some(inst) = doc.dom.get_by_ref(node) {
            for &c in inst.children() {
                if doc.class_of(c).as_deref() == Some("UIScale") {
                    let s = read_f32(doc, c, "Scale", 1.0);
                    if s.is_finite() && s > 0.0 {
                        scale *= s;
                    }
                }
            }
            if inst.class == "ScreenGui" {
                break;
            }
            cur = Some(inst.parent());
        } else {
            break;
        }
    }
    scale.max(0.01)
}

/// Inner content rect (pos, size) of `parent` in canvas coordinates after
/// subtracting any child `UIPadding`.
fn parent_padded_rect(doc: &Document, parent: Ref, pb: GuiBox, ui_scale: f32) -> (Pos2, Vec2) {
    let mut left = 0.0f32;
    let mut right = 0.0f32;
    let mut top = 0.0f32;
    let mut bottom = 0.0f32;
    if let Some(inst) = doc.dom.get_by_ref(parent) {
        if let Some(&pad) = inst
            .children()
            .iter()
            .find(|&&c| doc.class_of(c).as_deref() == Some("UIPadding"))
        {
            let pl = read_udim(doc, pad, "PaddingLeft");
            let pr = read_udim(doc, pad, "PaddingRight");
            let pt = read_udim(doc, pad, "PaddingTop");
            let pbot = read_udim(doc, pad, "PaddingBottom");
            left = pl.scale * pb.size[0] + pl.offset as f32 * ui_scale;
            right = pr.scale * pb.size[0] + pr.offset as f32 * ui_scale;
            top = pt.scale * pb.size[1] + pt.offset as f32 * ui_scale;
            bottom = pbot.scale * pb.size[1] + pbot.offset as f32 * ui_scale;
        }
    }
    let w = (pb.size[0] - left - right).max(1.0);
    let h = (pb.size[1] - top - bottom).max(1.0);
    (Pos2::new(pb.pos[0] + left, pb.pos[1] + top), Vec2::new(w, h))
}

fn parent_layout_kind(doc: &Document, r: Ref) -> ParentLayout {
    let Some(inst) = doc.dom.get_by_ref(r) else { return ParentLayout::None };
    let parent = inst.parent();
    let Some(pinst) = doc.dom.get_by_ref(parent) else { return ParentLayout::None };
    for &c in pinst.children() {
        match doc.class_of(c).as_deref() {
            Some("UIListLayout") => {
                // FillDirection: Horizontal = 0, Vertical = 1 (Roblox default: Vertical = 1).
                let horizontal = enum_u32(doc.prop(c, "FillDirection")).unwrap_or(1) == 0;
                return ParentLayout::List { horizontal };
            }
            Some("UIGridLayout") => return ParentLayout::Locked("Grid"),
            Some("UIPageLayout") => return ParentLayout::Locked("Page"),
            Some("UITableLayout") => return ParentLayout::Locked("Table"),
            _ => {}
        }
    }
    ParentLayout::None
}

fn child_aspect_and_size_limits(doc: &Document, r: Ref) -> (Option<f32>, Vec2, Vec2) {
    let mut aspect = None;
    let mut min_sz = Vec2::new(1.0, 1.0);
    let mut max_sz = Vec2::new(f32::INFINITY, f32::INFINITY);
    if let Some(inst) = doc.dom.get_by_ref(r) {
        for &c in inst.children() {
            match doc.class_of(c).as_deref() {
                Some("UIAspectRatioConstraint") => {
                    let ar = read_f32(doc, c, "AspectRatio", 1.0);
                    if ar.is_finite() && ar > 1e-4 {
                        aspect = Some(ar);
                    }
                }
                Some("UISizeConstraint") => {
                    let mn = read_vec2(doc, c, "MinSize", Vec2::ZERO);
                    let mx = read_vec2(doc, c, "MaxSize", Vec2::splat(f32::INFINITY));
                    min_sz = Vec2::new(min_sz.x.max(mn.x.max(1.0)), min_sz.y.max(mn.y.max(1.0)));
                    max_sz = Vec2::new(
                        if mx.x > 0.0 && mx.x.is_finite() { max_sz.x.min(mx.x) } else { max_sz.x },
                        if mx.y > 0.0 && mx.y.is_finite() { max_sz.y.min(mx.y) } else { max_sz.y },
                    );
                }
                _ => {}
            }
        }
    }
    (aspect, min_sz, max_sz)
}

/// Computes local axes `(u, v)` and the 4 oriented corners `[TL, TR, BR, BL]` in
/// GUI canvas space for a `GuiBox`.
fn box_frame(gb: GuiBox) -> (Pos2, Vec2, Vec2, [Pos2; 4]) {
    let center = Pos2::new(gb.pos[0] + gb.size[0] * 0.5, gb.pos[1] + gb.size[1] * 0.5);
    let rad = gb.rot.to_radians();
    let (s, c) = rad.sin_cos();
    let u = Vec2::new(c, s);
    let v = Vec2::new(-s, c);
    let hx = gb.size[0] * 0.5;
    let hy = gb.size[1] * 0.5;
    let corners = [
        center - u * hx - v * hy,
        center + u * hx - v * hy,
        center + u * hx + v * hy,
        center - u * hx + v * hy,
    ];
    (center, u, v, corners)
}

fn anchor_canvas_pos(gb: GuiBox, anchor: [f32; 2]) -> Pos2 {
    let (center, u, v, _) = box_frame(gb);
    center + u * ((anchor[0] - 0.5) * gb.size[0]) + v * ((anchor[1] - 0.5) * gb.size[1])
}

/// Axis-aligned bounding box in canvas space enclosing all selected `GuiBox`es.
fn group_bounding_box(boxes: &[GuiBox]) -> Option<GuiBox> {
    if boxes.is_empty() {
        return None;
    }
    let mut lo = Pos2::new(f32::INFINITY, f32::INFINITY);
    let mut hi = Pos2::new(f32::NEG_INFINITY, f32::NEG_INFINITY);
    for &gb in boxes {
        let (_, _, _, corners) = box_frame(gb);
        for c in corners {
            lo.x = lo.x.min(c.x);
            lo.y = lo.y.min(c.y);
            hi.x = hi.x.max(c.x);
            hi.y = hi.y.max(c.y);
        }
    }
    Some(GuiBox {
        pos: [lo.x, lo.y],
        size: [(hi.x - lo.x).max(1.0), (hi.y - lo.y).max(1.0)],
        rot: 0.0,
        ..Default::default()
    })
}

fn handle_canvas_pos(gb: GuiBox, hx: i8, hy: i8) -> Pos2 {
    let (center, u, v, _) = box_frame(gb);
    center + u * (hx as f32 * gb.size[0] * 0.5) + v * (hy as f32 * gb.size[1] * 0.5)
}

fn rotate_handle_screen_pos(gb: GuiBox, mapper: CanvasMapper) -> (Pos2, Pos2) {
    let (center, _, _, _) = box_frame(gb);
    let top_mid = handle_canvas_pos(gb, 0, -1);
    let top_s = mapper.to_screen(top_mid);
    let center_s = mapper.to_screen(center);
    let mut up = top_s - center_s;
    let len = up.length();
    up = if len > 1e-3 {
        up / len
    } else {
        let rad = gb.rot.to_radians();
        Vec2::new(rad.sin(), -rad.cos())
    };
    (top_s, top_s + up * ROTATE_STEM_PX)
}

const RESIZE_HANDLES: [(i8, i8); 8] = [
    (-1, -1),
    (0, -1),
    (1, -1),
    (1, 0),
    (1, 1),
    (0, 1),
    (-1, 1),
    (-1, 0),
];

fn resize_cursor(hx: i8, hy: i8, rot_deg: f32) -> CursorIcon {
    let base = (hy as f32).atan2(hx as f32);
    let angle = (base + rot_deg.to_radians()).rem_euclid(std::f32::consts::PI);
    let sector = ((angle / std::f32::consts::FRAC_PI_4).round() as i32).rem_euclid(4);
    match sector {
        0 => CursorIcon::ResizeHorizontal,
        1 => CursorIcon::ResizeNwSe,
        2 => CursorIcon::ResizeVertical,
        _ => CursorIcon::ResizeNeSw,
    }
}

fn hit_test_handles(
    gb: GuiBox,
    anchor: Option<[f32; 2]>,
    allow_resize: bool,
    allow_rotate: bool,
    mapper: CanvasMapper,
    p_screen: Pos2,
    hit_px: f32,
    anchor_hit_px: f32,
) -> Option<GuiHandle> {
    let mut best: Option<(f32, GuiHandle)> = None;
    if allow_resize {
        for &(hx, hy) in &RESIZE_HANDLES {
            let hp = mapper.to_screen(handle_canvas_pos(gb, hx, hy));
            let d = (hp - p_screen).length();
            if d <= hit_px && best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, GuiHandle::Resize { hx, hy }));
            }
        }
    }
    if allow_rotate {
        let (_, rot_pos) = rotate_handle_screen_pos(gb, mapper);
        let d_rot = (rot_pos - p_screen).length();
        if d_rot <= hit_px + 2.0 && best.is_none_or(|(bd, _)| d_rot < bd) {
            best = Some((d_rot, GuiHandle::Rotate));
        }
    }
    if let Some(ap) = anchor {
        // AnchorPoint handle only wins if a corner resize handle isn't sitting
        // directly on top of it (e.g. AnchorPoint (0, 0) overlaps NW handle!).
        let on_corner = (ap[0].abs() < 0.02 || (ap[0] - 1.0).abs() < 0.02)
            && (ap[1].abs() < 0.02 || (ap[1] - 1.0).abs() < 0.02);
        if best.is_none() || !on_corner {
            let ap_s = mapper.to_screen(anchor_canvas_pos(gb, ap));
            let d_ap = (ap_s - p_screen).length();
            if d_ap <= anchor_hit_px && best.is_none_or(|(bd, _)| d_ap < bd) {
                best = Some((d_ap, GuiHandle::AnchorPoint));
            }
        }
    }
    best.map(|(_, h)| h)
}

fn point_in_box_canvas(gb: GuiBox, p: Pos2) -> bool {
    let (center, u, v, _) = box_frame(gb);
    let d = p - center;
    d.dot(u).abs() <= gb.size[0].abs() * 0.5 && d.dot(v).abs() <= gb.size[1].abs() * 0.5
}

/// Applies a pixel delta along one axis of a `UDim`, preserving Scale-only mode
/// when `scale != 0 && offset == 0` (matching Roblox Studio's UIEditor), and
/// compensating for ancestor `UIScale` on Offset values.
pub(crate) fn apply_udim_delta_scaled(start: UDim, delta_px: f32, parent_dim: f32, ui_scale: f32) -> UDim {
    if start.scale.abs() > 1e-6 && start.offset == 0 && parent_dim.abs() > 1e-3 {
        let s = start.scale + delta_px / parent_dim;
        UDim::new((s * 10_000.0).round() / 10_000.0, 0)
    } else {
        let unscaled = delta_px / ui_scale.max(0.01);
        UDim::new(start.scale, start.offset.saturating_add(unscaled.round() as i32))
    }
}

#[cfg(test)]
pub(crate) fn apply_udim_delta(start: UDim, delta_px: f32, parent_dim: f32) -> UDim {
    apply_udim_delta_scaled(start, delta_px, parent_dim, 1.0)
}

fn rotate_vec2(v: Vec2, rad: f32) -> Vec2 {
    let (s, c) = rad.sin_cos();
    Vec2::new(v.x * c - v.y * s, v.x * s + v.y * c)
}

/// Computes snapped rotation degrees for GUI rotation, including magnetic
/// snapping to multiples of `90°` (`0°`, `±90°`, `±180°`, `±270°`, …) whenever
/// within `±4.5°`.
///
/// - `free` (`Ctrl`/`Cmd`): bypasses all snapping (including magnetic 90° snap).
/// - `shift`: snaps to `15°` steps when `snap_rotate` is off, or bypasses
///   `rotate_inc` when `snap_rotate` is on.
pub(crate) fn snap_gui_rotation(
    raw_deg: f32,
    snap_rotate: bool,
    rotate_inc: f32,
    shift: bool,
    free: bool,
) -> (f32, bool) {
    if free {
        let mut out = (raw_deg * 10.0).round() / 10.0;
        if out == 0.0 {
            out = 0.0;
        }
        return (out, false);
    }

    let nearest_90 = (raw_deg / 90.0).round() * 90.0;
    let near_90 = (raw_deg - nearest_90).abs() <= ROTATE_SNAP_90_DEG;

    let mut out = if snap_rotate {
        if shift {
            // Shift temporarily bypasses snap (matching 3D Rotate gizmo).
            (raw_deg * 10.0).round() / 10.0
        } else if near_90 {
            nearest_90
        } else if rotate_inc > 0.0 {
            rustudio_core::math::snap(raw_deg, rotate_inc)
        } else {
            (raw_deg * 10.0).round() / 10.0
        }
    } else if shift {
        // Holding Shift when Rotate Snap is off snaps to 15° steps.
        (raw_deg / 15.0).round() * 15.0
    } else if near_90 {
        // Magnetic snap to 90° multiples during free rotation!
        nearest_90
    } else {
        (raw_deg * 10.0).round() / 10.0
    };

    if out == 0.0 {
        out = 0.0;
    }
    let snapped_90 = !shift && (out - nearest_90).abs() < 1e-3;
    (out, snapped_90)
}

/// Computes the updated `(Position, Size, new_px_size)` for a single resize
/// step, respecting `AnchorPoint`, `Rotation`, `UIScale`, `UIPadding` parent
/// dimensions, `Shift`/constraint aspect-ratio lock, `UISizeConstraint`, and
/// `Alt` symmetric scaling.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_gui_resize_ext(
    start_box: GuiBox,
    start_pos: UDim2,
    start_size: UDim2,
    obj_local_rot_deg: f32,
    anchor: [f32; 2],
    parent_size: Vec2,
    ui_scale: f32,
    hx: i8,
    hy: i8,
    delta_canvas: Vec2,
    lock_aspect: bool,
    forced_aspect: Option<f32>,
    min_size: Vec2,
    max_size: Vec2,
    symmetric: bool,
) -> (UDim2, UDim2, Vec2) {
    let (_, u, v, _) = box_frame(start_box);
    let du = delta_canvas.dot(u);
    let dv = delta_canvas.dot(v);
    let mult = if symmetric { 2.0 } else { 1.0 };
    let mut dw = if hx != 0 { hx as f32 * du * mult } else { 0.0 };
    let mut dh = if hy != 0 { hy as f32 * dv * mult } else { 0.0 };

    let start_w = start_box.size[0].max(1.0);
    let start_h = start_box.size[1].max(1.0);
    if let Some(ar) = forced_aspect {
        if hx != 0 && hy == 0 {
            dh = (start_w + dw).max(1.0) / ar - start_h;
        } else if hy != 0 && hx == 0 {
            dw = (start_h + dh).max(1.0) * ar - start_w;
        } else if hx != 0 && hy != 0 {
            if (dw / start_w).abs() >= (dh / start_h).abs() {
                dh = (start_w + dw).max(1.0) / ar - start_h;
            } else {
                dw = (start_h + dh).max(1.0) * ar - start_w;
            }
        }
    } else if lock_aspect && hx != 0 && hy != 0 {
        let aspect = start_w / start_h;
        if (dw / start_w).abs() >= (dh / start_h).abs() {
            dh = dw / aspect;
        } else {
            dw = dh * aspect;
        }
    }

    let min_w = (min_size.x * ui_scale).max(1.0);
    let min_h = (min_size.y * ui_scale).max(1.0);
    let max_w = if max_size.x.is_finite() { (max_size.x * ui_scale).max(min_w) } else { f32::INFINITY };
    let max_h = if max_size.y.is_finite() { (max_size.y * ui_scale).max(min_h) } else { f32::INFINITY };

    let new_w = (start_box.size[0] + dw).clamp(min_w, max_w);
    let new_h = (start_box.size[1] + dh).clamp(min_h, max_h);
    let actual_dw = new_w - start_box.size[0];
    let actual_dh = new_h - start_box.size[1];

    let new_size = UDim2::new(
        apply_udim_delta_scaled(start_size.x, actual_dw, parent_size.x, ui_scale),
        apply_udim_delta_scaled(start_size.y, actual_dh, parent_size.y, ui_scale),
    );
    // Derive position compensation from the quantized size delta so odd-pixel
    // Offset resizes don't double-round independently from `new_size`.
    let q_dw = (new_size.x.scale - start_size.x.scale) * parent_size.x
        + (new_size.x.offset - start_size.x.offset) as f32 * ui_scale;
    let q_dh = (new_size.y.scale - start_size.y.scale) * parent_size.y
        + (new_size.y.offset - start_size.y.offset) as f32 * ui_scale;

    let sx = if symmetric || hx == 0 {
        0.0
    } else if hx > 0 {
        anchor[0] * q_dw
    } else {
        -(1.0 - anchor[0]) * q_dw
    };
    let sy = if symmetric || hy == 0 {
        0.0
    } else if hy > 0 {
        anchor[1] * q_dh
    } else {
        -(1.0 - anchor[1]) * q_dh
    };

    let pos_delta_parent = rotate_vec2(Vec2::new(sx, sy), obj_local_rot_deg.to_radians());

    let new_pos = UDim2::new(
        apply_udim_delta_scaled(start_pos.x, pos_delta_parent.x, parent_size.x, ui_scale),
        apply_udim_delta_scaled(start_pos.y, pos_delta_parent.y, parent_size.y, ui_scale),
    );
    (new_pos, new_size, Vec2::new(start_box.size[0] + q_dw, start_box.size[1] + q_dh))
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_gui_resize(
    start_box: GuiBox,
    start_pos: UDim2,
    start_size: UDim2,
    obj_local_rot_deg: f32,
    anchor: [f32; 2],
    parent_size: Vec2,
    _parent_rot_deg: f32,
    hx: i8,
    hy: i8,
    delta_canvas: Vec2,
    lock_aspect: bool,
    symmetric: bool,
) -> (UDim2, UDim2, Vec2) {
    compute_gui_resize_ext(
        start_box,
        start_pos,
        start_size,
        obj_local_rot_deg,
        anchor,
        parent_size,
        1.0,
        hx,
        hy,
        delta_canvas,
        lock_aspect,
        None,
        Vec2::splat(1.0),
        Vec2::splat(f32::INFINITY),
        symmetric,
    )
}

/// Computes new `(AnchorPoint, Position)` when dragging the AnchorPoint to
/// `new_anchor`, keeping the object's visual screen position completely fixed.
pub(crate) fn compute_anchor_compensation(
    start_box: GuiBox,
    start_pos: UDim2,
    start_anchor: [f32; 2],
    new_anchor: [f32; 2],
    obj_local_rot_deg: f32,
    parent_size: Vec2,
    ui_scale: f32,
) -> ([f32; 2], UDim2) {
    let local_shift = Vec2::new(
        (new_anchor[0] - start_anchor[0]) * start_box.size[0],
        (new_anchor[1] - start_anchor[1]) * start_box.size[1],
    );
    let parent_shift = rotate_vec2(local_shift, obj_local_rot_deg.to_radians());
    let new_pos = UDim2::new(
        apply_udim_delta_scaled(start_pos.x, parent_shift.x, parent_size.x, ui_scale),
        apply_udim_delta_scaled(start_pos.y, parent_shift.y, parent_size.y, ui_scale),
    );
    (new_anchor, new_pos)
}

struct SnapTargets {
    xs: Vec<(f32, f32, f32)>,
    ys: Vec<(f32, f32, f32)>,
    siblings: Vec<Rect>,
    parent_rect: Option<Rect>,
}

fn collect_snap_targets(ed: &Editor, target_ref: Ref, excluded: &[Ref]) -> SnapTargets {
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    let mut siblings = Vec::new();
    let mut parent_rect = None;
    let Some(inst) = ed.game.doc.dom.get_by_ref(target_ref) else {
        return SnapTargets { xs, ys, siblings, parent_rect };
    };
    let parent = inst.parent();
    if parent.is_none() {
        return SnapTargets { xs, ys, siblings, parent_rect };
    }
    if let Some(&pb) = ed.game.gui.layout.get(&parent) {
        let ui_scale = ancestor_ui_scale(&ed.game.doc, parent);
        let (pmin, psize) = parent_padded_rect(&ed.game.doc, parent, pb, ui_scale);
        let prect = Rect::from_min_size(pmin, psize);
        parent_rect = Some(prect);
        let (x0, y0, x1, y1) = (prect.min.x, prect.min.y, prect.max.x, prect.max.y);
        let (xm, ym) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
        xs.push((x0, y0, y1));
        xs.push((xm, y0, y1));
        xs.push((x1, y0, y1));
        ys.push((y0, x0, x1));
        ys.push((ym, x0, x1));
        ys.push((y1, x0, x1));
    }
    if let Some(pinst) = ed.game.doc.dom.get_by_ref(parent) {
        for &sib in pinst.children() {
            if sib == target_ref || excluded.contains(&sib) {
                continue;
            }
            if let Some(sb) = ed.game.gui.layout.get(&sib) {
                if sb.size[0] <= 0.0 || sb.size[1] <= 0.0 {
                    continue;
                }
                let (x0, y0) = (sb.pos[0], sb.pos[1]);
                let (x1, y1) = (x0 + sb.size[0], y0 + sb.size[1]);
                let (xm, ym) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
                siblings.push(Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1)));
                xs.push((x0, y0, y1));
                xs.push((xm, y0, y1));
                xs.push((x1, y0, y1));
                ys.push((y0, x0, x1));
                ys.push((ym, x0, x1));
                ys.push((y1, x0, x1));
            }
        }
    }
    SnapTargets { xs, ys, siblings, parent_rect }
}

fn find_best_snap(candidates: &[f32], targets: &[(f32, f32, f32)], threshold: f32) -> Option<(f32, f32, f32, f32)> {
    let mut best: Option<(f32, f32, f32, f32, f32)> = None;
    for &c in candidates {
        for &(t, smin, smax) in targets {
            let diff = t - c;
            let dist = diff.abs();
            if dist <= threshold && best.is_none_or(|(bd, ..)| dist < bd) {
                best = Some((dist, diff, t, smin, smax));
            }
        }
    }
    best.map(|(_, diff, t, smin, smax)| (diff, t, smin, smax))
}

/// Detects equal-gap spacing between `moved` and visible siblings along X or Y.
/// Returns `(snap_delta, gap_rulers)` when within `threshold` px.
fn find_equal_gap_x(moved: Rect, siblings: &[Rect], threshold: f32) -> Option<(f32, Vec<DistanceRuler>)> {
    let overlapping: Vec<Rect> = siblings
        .iter()
        .copied()
        .filter(|s| s.max.y > moved.min.y && s.min.y < moved.max.y)
        .collect();
    if overlapping.len() < 2 {
        return None;
    }
    // 1. Centered between nearest left sibling A and nearest right sibling B.
    let left_sib = overlapping
        .iter()
        .filter(|s| s.max.x <= moved.min.x + threshold)
        .max_by(|a, b| a.max.x.total_cmp(&b.max.x));
    let right_sib = overlapping
        .iter()
        .filter(|s| s.min.x >= moved.max.x - threshold)
        .min_by(|a, b| a.min.x.total_cmp(&b.min.x));
    if let (Some(a), Some(b)) = (left_sib, right_sib) {
        let gap_l = moved.min.x - a.max.x;
        let gap_r = b.min.x - moved.max.x;
        if gap_l >= -threshold && gap_r >= -threshold && (gap_l - gap_r).abs() <= threshold * 2.0 {
            let target_gap = (gap_l + gap_r) * 0.5;
            let dx = (a.max.x + target_gap) - moved.min.x;
            if dx.abs() <= threshold {
                let y = moved.center().y;
                let lbl = format!("{}", target_gap.round().max(0.0) as i32);
                return Some((
                    dx,
                    vec![
                        DistanceRuler { a: Pos2::new(a.max.x, y), b: Pos2::new(moved.min.x + dx, y), label: lbl.clone(), is_gap: true },
                        DistanceRuler { a: Pos2::new(moved.max.x + dx, y), b: Pos2::new(b.min.x, y), label: lbl, is_gap: true },
                    ],
                ));
            }
        }
    }
    // 2. Three-in-a-row equal gap: [A] --g-- [B] --g-- [moved] or [moved] --g-- [A] --g-- [B]
    let mut sorted = overlapping;
    sorted.sort_by(|a, b| a.min.x.total_cmp(&b.min.x));
    for pair in sorted.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let g = b.min.x - a.max.x;
        if g < 2.0 {
            continue;
        }
        // Check moved to the right of b
        let want_right = b.max.x + g;
        if (moved.min.x - want_right).abs() <= threshold {
            let dx = want_right - moved.min.x;
            let y = moved.center().y;
            let lbl = format!("{}", g.round() as i32);
            return Some((
                dx,
                vec![
                    DistanceRuler { a: Pos2::new(a.max.x, y), b: Pos2::new(b.min.x, y), label: lbl.clone(), is_gap: true },
                    DistanceRuler { a: Pos2::new(b.max.x, y), b: Pos2::new(want_right, y), label: lbl, is_gap: true },
                ],
            ));
        }
        // Check moved to the left of a
        let want_left = a.min.x - g - moved.width();
        if (moved.min.x - want_left).abs() <= threshold {
            let dx = want_left - moved.min.x;
            let y = moved.center().y;
            let lbl = format!("{}", g.round() as i32);
            return Some((
                dx,
                vec![
                    DistanceRuler { a: Pos2::new(want_left + moved.width(), y), b: Pos2::new(a.min.x, y), label: lbl.clone(), is_gap: true },
                    DistanceRuler { a: Pos2::new(a.max.x, y), b: Pos2::new(b.min.x, y), label: lbl, is_gap: true },
                ],
            ));
        }
    }
    None
}

fn find_equal_gap_y(moved: Rect, siblings: &[Rect], threshold: f32) -> Option<(f32, Vec<DistanceRuler>)> {
    let overlapping: Vec<Rect> = siblings
        .iter()
        .copied()
        .filter(|s| s.max.x > moved.min.x && s.min.x < moved.max.x)
        .collect();
    if overlapping.len() < 2 {
        return None;
    }
    let top_sib = overlapping
        .iter()
        .filter(|s| s.max.y <= moved.min.y + threshold)
        .max_by(|a, b| a.max.y.total_cmp(&b.max.y));
    let bot_sib = overlapping
        .iter()
        .filter(|s| s.min.y >= moved.max.y - threshold)
        .min_by(|a, b| a.min.y.total_cmp(&b.min.y));
    if let (Some(a), Some(b)) = (top_sib, bot_sib) {
        let gap_t = moved.min.y - a.max.y;
        let gap_b = b.min.y - moved.max.y;
        if gap_t >= -threshold && gap_b >= -threshold && (gap_t - gap_b).abs() <= threshold * 2.0 {
            let target_gap = (gap_t + gap_b) * 0.5;
            let dy = (a.max.y + target_gap) - moved.min.y;
            if dy.abs() <= threshold {
                let x = moved.center().x;
                let lbl = format!("{}", target_gap.round().max(0.0) as i32);
                return Some((
                    dy,
                    vec![
                        DistanceRuler { a: Pos2::new(x, a.max.y), b: Pos2::new(x, moved.min.y + dy), label: lbl.clone(), is_gap: true },
                        DistanceRuler { a: Pos2::new(x, moved.max.y + dy), b: Pos2::new(x, b.min.y), label: lbl, is_gap: true },
                    ],
                ));
            }
        }
    }
    let mut sorted = overlapping;
    sorted.sort_by(|a, b| a.min.y.total_cmp(&b.min.y));
    for pair in sorted.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let g = b.min.y - a.max.y;
        if g < 2.0 {
            continue;
        }
        let want_bot = b.max.y + g;
        if (moved.min.y - want_bot).abs() <= threshold {
            let dy = want_bot - moved.min.y;
            let x = moved.center().x;
            let lbl = format!("{}", g.round() as i32);
            return Some((
                dy,
                vec![
                    DistanceRuler { a: Pos2::new(x, a.max.y), b: Pos2::new(x, b.min.y), label: lbl.clone(), is_gap: true },
                    DistanceRuler { a: Pos2::new(x, b.max.y), b: Pos2::new(x, want_bot), label: lbl, is_gap: true },
                ],
            ));
        }
        let want_top = a.min.y - g - moved.height();
        if (moved.min.y - want_top).abs() <= threshold {
            let dy = want_top - moved.min.y;
            let x = moved.center().x;
            let lbl = format!("{}", g.round() as i32);
            return Some((
                dy,
                vec![
                    DistanceRuler { a: Pos2::new(x, want_top + moved.height()), b: Pos2::new(x, a.min.y), label: lbl.clone(), is_gap: true },
                    DistanceRuler { a: Pos2::new(x, a.max.y), b: Pos2::new(x, b.min.y), label: lbl, is_gap: true },
                ],
            ));
        }
    }
    None
}

/// Builds 4 edge-distance rulers from `child` to `parent` edges.
fn edge_distance_rulers(child: Rect, parent: Rect) -> Vec<DistanceRuler> {
    let mut out = Vec::with_capacity(4);
    let cy = child.center().y.clamp(parent.min.y, parent.max.y);
    let cx = child.center().x.clamp(parent.min.x, parent.max.x);
    let dl = child.min.x - parent.min.x;
    if dl.abs() >= 2.0 {
        out.push(DistanceRuler {
            a: Pos2::new(parent.min.x, cy),
            b: Pos2::new(child.min.x, cy),
            label: format!("{}", dl.round() as i32),
            is_gap: false,
        });
    }
    let dr = parent.max.x - child.max.x;
    if dr.abs() >= 2.0 {
        out.push(DistanceRuler {
            a: Pos2::new(child.max.x, cy),
            b: Pos2::new(parent.max.x, cy),
            label: format!("{}", dr.round() as i32),
            is_gap: false,
        });
    }
    let dt = child.min.y - parent.min.y;
    if dt.abs() >= 2.0 {
        out.push(DistanceRuler {
            a: Pos2::new(cx, parent.min.y),
            b: Pos2::new(cx, child.min.y),
            label: format!("{}", dt.round() as i32),
            is_gap: false,
        });
    }
    let db = parent.max.y - child.max.y;
    if db.abs() >= 2.0 {
        out.push(DistanceRuler {
            a: Pos2::new(cx, child.max.y),
            b: Pos2::new(cx, parent.max.y),
            label: format!("{}", db.round() as i32),
            is_gap: false,
        });
    }
    out
}

fn draw_dashed_line(painter: &Painter, a: Pos2, b: Pos2, stroke: Stroke, dash: f32, gap: f32) {
    let d = b - a;
    let len = d.length();
    if len <= 1e-2 {
        return;
    }
    let dir = d / len;
    let mut t = 0.0;
    while t < len {
        let t1 = (t + dash).min(len);
        painter.line_segment([a + dir * t, a + dir * t1], stroke);
        t += dash + gap;
    }
}

fn draw_dashed_quad(painter: &Painter, pts: &[Pos2; 4], stroke: Stroke, dash: f32, gap: f32) {
    for i in 0..4 {
        draw_dashed_line(painter, pts[i], pts[(i + 1) % 4], stroke, dash, gap);
    }
}

fn draw_pill(painter: &Painter, pos: Pos2, text: &str, highlight: bool) {
    let galley = painter.layout_no_wrap(text.to_string(), FontId::proportional(12.5), Color32::WHITE);
    let r = Rect::from_center_size(pos, galley.size() + Vec2::new(10.0, 6.0));
    let bg = if highlight {
        Color32::from_rgb(30, 82, 165)
    } else {
        Color32::from_rgb(30, 30, 30)
    };
    let border = if highlight {
        Color32::from_rgb(120, 195, 255)
    } else {
        Color32::from_rgb(90, 90, 90)
    };
    painter.rect_filled(r, 3.0, bg);
    painter.rect_stroke(r, 3.0, Stroke::new(1.0, border), StrokeKind::Inside);
    painter.galley(r.min + Vec2::new(5.0, 3.0), galley, Color32::WHITE);
}

fn draw_rulers(painter: &Painter, mapper: CanvasMapper, rulers: &[DistanceRuler], color: Color32, gap_color: Color32) {
    let font = FontId::proportional(10.5);
    for r in rulers {
        let a = mapper.to_screen(r.a);
        let b = mapper.to_screen(r.b);
        let len = (b - a).length();
        if len < 4.0 {
            continue;
        }
        let c = if r.is_gap { gap_color } else { color };
        let stroke = Stroke::new(1.1, c);
        if r.is_gap {
            painter.line_segment([a, b], stroke);
        } else {
            draw_dashed_line(painter, a, b, stroke, 4.0, 3.0);
        }
        // End ticks perpendicular to the ruler.
        let dir = (b - a) / len;
        let perp = Vec2::new(-dir.y, dir.x) * 3.5;
        painter.line_segment([a - perp, a + perp], stroke);
        painter.line_segment([b - perp, b + perp], stroke);
        if len >= 22.0 {
            let mid = Pos2::new((a.x + b.x) * 0.5, (a.y + b.y) * 0.5);
            let gal = painter.layout_no_wrap(r.label.clone(), font.clone(), Color32::WHITE);
            let br = Rect::from_center_size(mid, gal.size() + Vec2::new(6.0, 3.0));
            painter.rect_filled(br, 2.5, Color32::from_rgba_unmultiplied(24, 26, 32, 220));
            painter.rect_stroke(br, 2.5, Stroke::new(1.0, c), StrokeKind::Inside);
            painter.galley(br.min + Vec2::new(3.0, 1.5), gal, Color32::WHITE);
        }
    }
}

impl Editor {
    /// True when a Roblox built-in plugin with stem `stem` (e.g. `"UIEditor"` or
    /// `"LightGuides"`) is currently running in the plugin host.
    pub(crate) fn roblox_builtin_running(&self, stem: &str) -> bool {
        let target = format!("builtin_{stem}.rbxm");
        self.plugins
            .loaded()
            .iter()
            .any(|p| p.running && p.name.eq_ignore_ascii_case(&target))
    }

    /// Edit mode: the wheel over a StarterGui ScrollingFrame scrolls its canvas
    /// (Shift scrolls sideways). Returns true if a frame took the wheel, so the
    /// camera should not zoom.
    pub(crate) fn scroll_edit_gui(&mut self, rect: Rect, p: Pos2, notches: f32, shift: bool) -> bool {
        if self.game.is_playing() || !self.ui.show_gui || !self.starter_gui_shown() {
            return false;
        }
        let at = CanvasMapper::from_editor(self, rect).to_canvas(p);
        let doc = &self.game.doc;
        let shown = |mut r: Ref| {
            while let Some(inst) = doc.dom.get_by_ref(r) {
                let off = |name| matches!(doc.prop(r, name), Some(Variant::Bool(false)));
                if off("Visible") || (inst.class.as_str() == "ScreenGui" && off("Enabled")) {
                    return false;
                }
                r = inst.parent();
            }
            true
        };

        // The smallest scrollable frame under the pointer is the innermost one.
        let target = self
            .game
            .gui
            .layout
            .iter()
            .filter_map(|(&r, &gb)| {
                if doc.class_of(r).as_deref() != Some("ScrollingFrame")
                    || !is_screen_gui_object(doc, r)
                    || !point_in_box_canvas(gb, at)
                    || !shown(r)
                {
                    return None;
                }
                let canvas = gb.canvas?;
                let window = gb.window.unwrap_or(gb.size);
                let max = [(canvas[0] - window[0]).max(0.0), (canvas[1] - window[1]).max(0.0)];
                (max[0] > 0.0 || max[1] > 0.0).then_some((r, gb.size[0].abs() * gb.size[1].abs(), max))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        let Some((r, _, max)) = target else {
            return false;
        };

        let mut pos = match doc.prop(r, "CanvasPosition") {
            Some(Variant::Vector2(v)) => [v.x, v.y],
            _ => [0.0, 0.0],
        };
        let axis = if (shift && max[0] > 0.0) || max[1] <= 0.0 { 0 } else { 1 };
        let next = (pos[axis].clamp(0.0, max[axis]) - notches * rustudio_core::mech::GUI_SCROLL_PX_PER_NOTCH)
            .clamp(0.0, max[axis]);
        if next != pos[axis] {
            pos[axis] = next;
            self.game.doc.set_props(
                "Scroll canvas",
                vec![(
                    r,
                    ustr("CanvasPosition"),
                    Variant::Vector2(RbxVec2::new(pos[0], pos[1])),
                )],
                Some(format!("canvas:{r:?}")),
            );
        }
        true
    }

    fn native_ui_editor_active(&self) -> bool {
        !self.game.is_playing()
            && !self.clean_view
            && self.ui.show_gui
            && self.starter_gui_shown()
            && self.native_tool_loaded(crate::plugin_host::builtin_suite::UI_EDITOR_ID)
            && !self.roblox_builtin_running("UIEditor")
    }

    /// True when Arrow keys should nudge selected edit-mode `ScreenGui`
    /// `GuiObject`s instead of flying the 3D viewport camera.
    pub(crate) fn gui_gizmo_owns_arrows(&self, ctx: &egui::Context) -> bool {
        self.native_ui_editor_active()
            && self.gui_gizmo.drag.is_none()
            && self.gui_gizmo.inline_text.is_none()
            && !ctx.input(|i| i.pointer.secondary_down())
            && !selected_screen_guis(self).is_empty()
    }

    /// Screen-space bounding rect of the currently selected GUI gizmo (including
    /// resize, rotate, and anchor handle padding) so overlapping touch controls
    /// such as the mobile fly joystick can yield on the first touch frame.
    pub(crate) fn selected_screen_gui_bounds(&self, rect: Rect) -> Option<Rect> {
        if !self.native_ui_editor_active() {
            return None;
        }
        let selected = selected_screen_guis(self);
        let gb = if selected.len() == 1 {
            self.game.gui.layout.get(&selected[0]).copied()?
        } else if selected.len() > 1 {
            let boxes: Vec<GuiBox> = selected
                .iter()
                .filter_map(|r| self.game.gui.layout.get(r).copied())
                .collect();
            group_bounding_box(&boxes)?
        } else {
            return None;
        };
        let mapper = CanvasMapper::from_editor(self, rect);
        let (_, _, _, corners) = box_frame(gb);
        let mut r = Rect::from_two_pos(mapper.to_screen(corners[0]), mapper.to_screen(corners[2]));
        for &c in &corners {
            r = r.union(Rect::from_center_size(mapper.to_screen(c), Vec2::ZERO));
        }
        let (_, rot_pos) = rotate_handle_screen_pos(gb, mapper);
        r = r.union(Rect::from_center_size(rot_pos, Vec2::ZERO));
        let pad = if !gui_precise_pointer()
            && (cfg!(any(target_os = "android", target_os = "ios"))
                || rustudio_core::rustudio_settings::mobile_ui()
                || rustudio_core::rustudio_settings::touch_device())
        {
            HANDLE_HIT_TOUCH
        } else {
            HANDLE_HIT_DESKTOP
        };
        Some(r.expand(pad))
    }

    /// True if screen point `p` lands on an active GUI gizmo handle (resize,
    /// rotate, anchor) or inside an already-selected `ScreenGui` `GuiObject`
    /// (or while a GUI drag / inline text edit is active) — used so mobile
    /// touch look-around, long-press, and the fly pad yield to UI editing
    /// without letting unselected full-screen `StarterGui` frames block camera
    /// movement or altitude controls.
    pub(crate) fn gui_gizmo_wants_pointer(&self, rect: Rect, p: Pos2) -> bool {
        if !self.native_ui_editor_active() {
            return false;
        }
        if self.gui_gizmo.is_dragging() || self.gui_gizmo.is_editing_text() {
            return true;
        }
        let mapper = CanvasMapper::from_editor(self, rect);
        let touch = !gui_precise_pointer()
            && (cfg!(any(target_os = "android", target_os = "ios"))
                || rustudio_core::rustudio_settings::mobile_ui()
                || rustudio_core::rustudio_settings::touch_device());
        let hit_px = if touch { HANDLE_HIT_TOUCH } else { HANDLE_HIT_DESKTOP };
        let anchor_hit_px = if touch { ANCHOR_HIT_TOUCH } else { ANCHOR_HIT_DESKTOP };
        let selected = selected_screen_guis(self);
        let (gizmo_box, allow_resize, allow_rotate, anchor_opt) = if selected.len() == 1 {
            let r = selected[0];
            let gb = self.game.gui.layout.get(&r).copied();
            let locked = matches!(parent_layout_kind(&self.game.doc, r), ParentLayout::Locked(_));
            let ap = if !locked { Some(read_anchor(&self.game.doc, r)) } else { None };
            (gb, !locked, !locked, ap)
        } else if selected.len() > 1 {
            let boxes: Vec<GuiBox> = selected
                .iter()
                .filter_map(|r| self.game.gui.layout.get(r).copied())
                .collect();
            let any_locked = selected
                .iter()
                .any(|&r| matches!(parent_layout_kind(&self.game.doc, r), ParentLayout::Locked(_)));
            (group_bounding_box(&boxes), !any_locked, !any_locked, None)
        } else {
            (None, false, false, None)
        };
        if self.gui_gizmo.toolbar_rect.is_some_and(|tb| tb.contains(p)) {
            return true;
        }
        if gizmo_box.is_some_and(|gb| {
            hit_test_handles(gb, anchor_opt, allow_resize, allow_rotate, mapper, p, hit_px, anchor_hit_px)
                .is_some()
        }) {
            return true;
        }
        let canvas_p = mapper.to_canvas(p);
        selected.iter().any(|&r| {
            self.game
                .gui
                .layout
                .get(&r)
                .is_some_and(|gb| point_in_box_canvas(*gb, canvas_p))
        })
    }

    pub(crate) fn clear_mobile_touch_nav(&mut self) {
        self.mobile_ui.look_touch = None;
        self.mobile_ui.long_press = None;
        self.mobile_ui.joystick_touch = None;
        self.mobile_ui.joystick_mouse_origin = None;
        self.mobile_ui.altitude_touch = None;
    }

    fn make_gui_drag_target(&self, r: Ref) -> Option<GuiDragTarget> {
        let start_box = *self.game.gui.layout.get(&r)?;
        let inst = self.game.doc.dom.get_by_ref(r)?;
        let parent = inst.parent();
        let ui_scale = ancestor_ui_scale(&self.game.doc, r);
        let (parent_size, parent_rot) = if parent.is_some() {
            self.game
                .gui
                .layout
                .get(&parent)
                .map(|&pb| {
                    let p_scale = ancestor_ui_scale(&self.game.doc, parent);
                    let (_, psize) = parent_padded_rect(&self.game.doc, parent, pb, p_scale);
                    (psize, pb.rot)
                })
                .unwrap_or((Vec2::new(1.0, 1.0), 0.0))
        } else {
            (Vec2::new(1.0, 1.0), 0.0)
        };
        let (aspect_ratio, min_size, max_size) = child_aspect_and_size_limits(&self.game.doc, r);
        let orig_pos = inst.properties.get(&ustr("Position")).cloned();
        let orig_size = inst.properties.get(&ustr("Size")).cloned();
        let orig_rot = inst.properties.get(&ustr("Rotation")).cloned();
        let orig_anchor = inst.properties.get(&ustr("AnchorPoint")).cloned();
        Some(GuiDragTarget {
            r,
            parent_size,
            parent_rot,
            ui_scale,
            start_box,
            start_pos: read_udim2(&self.game.doc, r, "Position", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0))),
            start_size: read_udim2(&self.game.doc, r, "Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100))),
            start_rot: read_f32(&self.game.doc, r, "Rotation", 0.0),
            anchor: read_anchor(&self.game.doc, r),
            aspect_ratio,
            min_size,
            max_size,
            orig_pos,
            orig_size,
            orig_rot,
            orig_anchor,
        })
    }

    fn cancel_gui_drag(&mut self) {
        let Some(drag) = self.gui_gizmo.drag.take() else { return };
        if let GuiDragKind::ListReorder { siblings, .. } = drag.kind {
            for s in siblings {
                if let Some(v) = s.orig_order {
                    self.game.doc.set_prop_live(s.r, ustr("LayoutOrder"), v);
                }
            }
            return;
        }
        for t in drag.targets {
            if let Some(v) = t.orig_pos {
                self.game.doc.set_prop_live(t.r, ustr("Position"), v);
            }
            if let Some(v) = t.orig_size {
                self.game.doc.set_prop_live(t.r, ustr("Size"), v);
            }
            if let Some(v) = t.orig_rot {
                self.game.doc.set_prop_live(t.r, ustr("Rotation"), v);
            }
            if let Some(v) = t.orig_anchor {
                self.game.doc.set_prop_live(t.r, ustr("AnchorPoint"), v);
            }
        }
    }

    fn finish_gui_drag(&mut self) {
        let Some(drag) = self.gui_gizmo.drag.take() else { return };
        let mut changes = Vec::new();
        if let GuiDragKind::ListReorder { siblings, .. } = &drag.kind {
            for s in siblings {
                if let Some(new_v) = self
                    .game
                    .doc
                    .dom
                    .get_by_ref(s.r)
                    .and_then(|i| i.properties.get(&ustr("LayoutOrder")).cloned())
                {
                    if s.orig_order.as_ref() != Some(&new_v) {
                        changes.push((s.r, ustr("LayoutOrder"), s.orig_order.clone(), new_v));
                    }
                }
            }
            if !changes.is_empty() {
                self.game.doc.record_props("Reorder GUI", changes);
            }
            return;
        }
        for t in &drag.targets {
            let Some(inst) = self.game.doc.dom.get_by_ref(t.r) else { continue };
            let mut push_if_changed = |prop: &str, orig: &Option<Variant>| {
                if let Some(new_v) = inst.properties.get(&ustr(prop)).cloned() {
                    if orig.as_ref() != Some(&new_v) {
                        changes.push((t.r, ustr(prop), orig.clone(), new_v));
                    }
                }
            };
            match drag.kind {
                GuiDragKind::Move => push_if_changed("Position", &t.orig_pos),
                GuiDragKind::Resize { .. } | GuiDragKind::GroupResize { .. } => {
                    push_if_changed("Position", &t.orig_pos);
                    push_if_changed("Size", &t.orig_size);
                }
                GuiDragKind::Rotate { .. } => push_if_changed("Rotation", &t.orig_rot),
                GuiDragKind::GroupRotate { .. } => {
                    push_if_changed("Position", &t.orig_pos);
                    push_if_changed("Rotation", &t.orig_rot);
                }
                GuiDragKind::AnchorPoint => {
                    push_if_changed("AnchorPoint", &t.orig_anchor);
                    push_if_changed("Position", &t.orig_pos);
                }
                GuiDragKind::ListReorder { .. } => {}
            }
        }
        if !changes.is_empty() {
            let label = match drag.kind {
                GuiDragKind::Move => "Move GUI",
                GuiDragKind::Resize { .. } | GuiDragKind::GroupResize { .. } => "Resize GUI",
                GuiDragKind::Rotate { .. } | GuiDragKind::GroupRotate { .. } => "Rotate GUI",
                GuiDragKind::AnchorPoint => "Move AnchorPoint",
                GuiDragKind::ListReorder { .. } => "Reorder GUI",
            };
            self.game.doc.record_props(label, changes);
        }
    }

    pub(crate) fn finish_inline_text(&mut self, commit: bool) {
        let Some(ed) = self.gui_gizmo.inline_text.take() else { return };
        self.gui_gizmo.inline_history.clear();
        self.game.gui.blur_inline_edit(ed.r);
        if !commit {
            if let Some(orig) = ed.orig {
                self.game.doc.set_prop_live(ed.r, ustr("Text"), orig);
            }
            return;
        }
        let new_v = Variant::String(ed.text);
        if ed.orig.as_ref() != Some(&new_v) {
            self.game.doc.set_prop_live(ed.r, ustr("Text"), new_v.clone());
            self.game.doc.record_props("Edit Text", vec![(ed.r, ustr("Text"), ed.orig, new_v)]);
        }
    }

    pub(crate) fn step_inline_history(&mut self, ctx: &egui::Context, redo: bool) {
        let Some(ed) = self.gui_gizmo.inline_text.as_mut() else { return };
        let history = &mut self.gui_gizmo.inline_history;
        let next = if redo { history.redo(&ed.text) } else { history.undo(&ed.text) };
        let Some(next) = next else { return };
        ed.text.clone_from(next);
        self.game.doc.set_prop_live(ed.r, ustr("Text"), Variant::String(next.clone()));
        self.game.gui.focus_inline_edit(ctx, &self.game.doc, ed.r, None, false);
    }

    pub(crate) fn start_inline_text(
        &mut self,
        ctx: &egui::Context,
        r: Ref,
        click_canvas: Option<Pos2>,
        select_all: bool,
    ) {
        if !is_text_editable_gui(&self.game.doc, r) {
            return;
        }
        self.clear_mobile_touch_nav();
        if self.gui_gizmo.inline_text.as_ref().is_some_and(|e| e.r != r) {
            self.finish_inline_text(true);
        }
        let orig = self
            .game
            .doc
            .dom
            .get_by_ref(r)
            .and_then(|i| i.properties.get(&ustr("Text")).cloned());
        let text = match &orig {
            Some(Variant::String(s)) => s.clone(),
            _ => String::new(),
        };
        let is_textbox = self.game.doc.class_of(r).is_some_and(|c| c.as_str() == "TextBox");
        let multiline = is_textbox
            && matches!(self.game.doc.prop(r, "MultiLine"), Some(Variant::Bool(true)));
        self.game
            .gui
            .focus_inline_edit(ctx, &self.game.doc, r, click_canvas, select_all);
        self.gui_gizmo.inline_history.clear();
        self.gui_gizmo.inline_history.add_undo(&text);
        self.gui_gizmo.inline_text = Some(InlineTextEdit {
            r,
            text,
            orig,
            multiline,
        });
    }

    fn handle_gui_arrow_nudge(&mut self, ctx: &egui::Context, selected: &[Ref]) -> bool {
        if selected.is_empty()
            || self.gui_gizmo.drag.is_some()
            || self.gui_gizmo.inline_text.is_some()
            || ctx.egui_wants_keyboard_input()
            || self.plugin_ui.has_text_focus()
            || ctx.input(|i| i.pointer.secondary_down())
        {
            return false;
        }
        let (dx, dy, shift) = ctx.input_mut(|i| {
            let shift = i.modifiers.shift;
            if i.modifiers.ctrl || i.modifiers.command || i.modifiers.alt {
                return (0.0, 0.0, shift);
            }
            let mut dx = 0.0f32;
            let mut dy = 0.0f32;
            let m = if shift { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE };
            if i.consume_key(m, Key::ArrowLeft) { dx -= 1.0; }
            if i.consume_key(m, Key::ArrowRight) { dx += 1.0; }
            if i.consume_key(m, Key::ArrowUp) { dy -= 1.0; }
            if i.consume_key(m, Key::ArrowDown) { dy += 1.0; }
            (dx, dy, shift)
        });
        if dx == 0.0 && dy == 0.0 {
            return false;
        }
        let step = if shift { 10.0 } else { 1.0 };
        let delta = Vec2::new(dx * step, dy * step);
        let mut changes = Vec::new();
        for &r in selected {
            if parent_layout_kind(&self.game.doc, r) != ParentLayout::None {
                continue;
            }
            let Some(t) = self.make_gui_drag_target(r) else { continue };
            let dp = rotate_vec2(delta, (-t.parent_rot).to_radians());
            let nudge_axis = |start: UDim, d: f32, parent_dim: f32, ui_scale: f32| -> UDim {
                if start.scale.abs() > 1e-6 && start.offset == 0 && parent_dim.abs() > 1e-3 {
                    apply_udim_delta_scaled(start, d, parent_dim, ui_scale)
                } else if d.abs() > 1e-4 {
                    // Guarantee >= 1 offset unit per arrow tap even under UIScale > 2.0.
                    let raw = d / ui_scale.max(0.01);
                    let off = if raw.round() == 0.0 {
                        d.signum() as i32
                    } else {
                        raw.round() as i32
                    };
                    UDim::new(start.scale, start.offset.saturating_add(off))
                } else {
                    start
                }
            };
            let new_pos = UDim2::new(
                nudge_axis(t.start_pos.x, dp.x, t.parent_size.x, t.ui_scale),
                nudge_axis(t.start_pos.y, dp.y, t.parent_size.y, t.ui_scale),
            );
            let new_v = Variant::UDim2(new_pos);
            if t.orig_pos.as_ref() != Some(&new_v) {
                self.game.doc.set_prop_live(r, ustr("Position"), new_v.clone());
                changes.push((r, ustr("Position"), t.orig_pos, new_v));
            }
        }
        if !changes.is_empty() {
            self.game.doc.record_props("Nudge GUI", changes);
        }
        true
    }

    /// Handles pointer & keyboard input for native 2D GUI gizmos (single &
    /// multi-select resize/rotate/move, draggable AnchorPoint, UIListLayout
    /// reorder, arrow-key nudging, single-click `TextBox` editing, and
    /// double-click direct in-place text editing).
    /// Returns `true` if GUI gizmo input was consumed.
    pub(crate) fn gui_gizmo_input(
        &mut self,
        ctx: &egui::Context,
        rect: Rect,
        resp: &Response,
        pointer: Option<Pos2>,
        blocked: bool,
    ) -> bool {
        if !self.native_ui_editor_active() {
            if self.gui_gizmo.drag.is_some() {
                self.finish_gui_drag();
            }
            if self.gui_gizmo.inline_text.is_some() {
                self.finish_inline_text(true);
            }
            return false;
        }

        let mapper = CanvasMapper::from_editor(self, rect);
        let touch = !gui_precise_pointer()
            && (cfg!(any(target_os = "android", target_os = "ios"))
                || rustudio_core::rustudio_settings::mobile_ui());
        let hit_px = if touch { HANDLE_HIT_TOUCH } else { HANDLE_HIT_DESKTOP };
        let anchor_hit_px = if touch { ANCHOR_HIT_TOUCH } else { ANCHOR_HIT_DESKTOP };
        let (shift, ctrl, alt, esc, primary_down, primary_pressed) = ctx.input(|i| {
            (
                i.modifiers.shift,
                i.modifiers.ctrl || i.modifiers.command,
                i.modifiers.alt,
                i.key_pressed(Key::Escape),
                i.pointer.primary_down(),
                i.pointer.primary_pressed(),
            )
        });

        // 0. Active direct in-place text edit (commit if blocked, egui took focus, or selection moved).
        if let Some(ed_ref) = self.gui_gizmo.inline_text.as_ref().map(|e| e.r) {
            if blocked
                || ctx.egui_wants_keyboard_input()
                || !self.game.doc.exists(ed_ref)
                || !self.game.doc.selection.contains(&ed_ref)
            {
                self.finish_inline_text(true);
            }
        }

        // 1. Active drag update / cancel / finish.
        if self.gui_gizmo.drag.is_some() {
            self.clear_mobile_touch_nav();
            if esc {
                self.cancel_gui_drag();
                return true;
            }
            if !primary_down || resp.drag_stopped_by(PointerButton::Primary) {
                self.finish_gui_drag();
                return true;
            }
            if let Some(p_screen) = ctx.input(|i| i.pointer.interact_pos()).or(pointer) {
                self.update_gui_drag(mapper, p_screen, shift, ctrl);
            }
            return true;
        }

        if blocked || self.drag.is_some() || self.part_drag.is_some() || self.marquee.is_some() {
            return false;
        }
        if let Some(tb) = self.gui_gizmo.toolbar_rect {
            if pointer.is_some_and(|p| tb.contains(p))
                || ctx.input(|i| i.pointer.press_origin().is_some_and(|p| tb.contains(p)))
            {
                return true;
            }
        }

        let selected = selected_screen_guis(self);

        // Compute active gizmo box (single object or multi-select group box).
        let (gizmo_box, single_target, allow_resize, allow_rotate, anchor_opt) = if selected.len() == 1 {
            let r = selected[0];
            let gb = self.game.gui.layout.get(&r).copied();
            let layout = parent_layout_kind(&self.game.doc, r);
            let locked = matches!(layout, ParentLayout::Locked(_));
            let ap = if !locked { Some(read_anchor(&self.game.doc, r)) } else { None };
            (gb, Some(r), !locked, !locked, ap)
        } else if selected.len() > 1 {
            let boxes: Vec<GuiBox> = selected
                .iter()
                .filter_map(|r| self.game.gui.layout.get(r).copied())
                .collect();
            let any_locked = selected
                .iter()
                .any(|&r| matches!(parent_layout_kind(&self.game.doc, r), ParentLayout::Locked(_)));
            (group_bounding_box(&boxes), None, !any_locked, !any_locked, None)
        } else {
            (None, None, false, false, None)
        };

        let hovered_handle = gizmo_box.and_then(|gb| {
            let p = pointer?;
            hit_test_handles(gb, anchor_opt, allow_resize, allow_rotate, mapper, p, hit_px, anchor_hit_px)
                .map(|h| (gb, h))
        });

        if let Some((gb, h)) = hovered_handle {
            match h {
                GuiHandle::Resize { hx, hy } => ctx.set_cursor_icon(resize_cursor(hx, hy, gb.rot)),
                GuiHandle::Rotate => ctx.set_cursor_icon(CursorIcon::Grab),
                GuiHandle::AnchorPoint => ctx.set_cursor_icon(CursorIcon::Crosshair),
            }
        }

        // 1a. Active direct in-place text editing (native caret & selection inside the element).
        if let Some((ed_r, ed_multiline)) = self.gui_gizmo.inline_text.as_ref().map(|ed| (ed.r, ed.multiline)) {
            let bindings = self.ui.shortcuts.non_global_bindings();
            let history = ctx.input_mut(|i| {
                bindings.iter().find_map(|&(ks, action)| {
                    matches!(action, "undo" | "redo")
                        .then(|| i.consume_shortcut(&ks).then_some(action == "redo"))
                        .flatten()
                })
            });
            if let Some(redo) = history {
                self.step_inline_history(ctx, redo);
            }
            let step = self
                .game
                .gui
                .inline_edit_keyboard(ctx, &self.game.doc, ed_r, ed_multiline);
            if let Some(new_text) = step.text {
                if let Some(live) = self.gui_gizmo.inline_text.as_mut() {
                    live.text = new_text.clone();
                }
                self.game
                    .doc
                    .set_prop_live(ed_r, ustr("Text"), Variant::String(new_text));
            }
            if let Some(commit) = step.finish {
                self.finish_inline_text(commit);
                return true;
            }
            if let Some(live) = self.gui_gizmo.inline_text.as_ref() {
                self.gui_gizmo.inline_history.feed_state(ctx.input(|i| i.time), &live.text);
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(530));

            let in_box = pointer
                .and_then(|p| {
                    self.game
                        .gui
                        .layout
                        .get(&ed_r)
                        .map(|&gb| point_in_box_canvas(gb, mapper.to_canvas(p)))
                })
                .unwrap_or(false);
            // Preserve a text selection drag past resize handles and outside
            // the box. The press origin determines the operation for the drag.
            let selecting = !primary_pressed && primary_down && self.game.gui.inline_selecting(ed_r);
            if selecting || (hovered_handle.is_none() && in_box) {
                ctx.set_cursor_icon(CursorIcon::Text);
                let double_clicked = resp.double_clicked_by(PointerButton::Primary) && !alt;
                let pressed = primary_pressed && !alt;
                let dragging = (resp.dragged_by(PointerButton::Primary) || primary_down) && !alt;
                if let Some(p_screen) = ctx.input(|i| i.pointer.interact_pos()).or(pointer) {
                    self.game.gui.inline_edit_pointer(
                        ctx,
                        &self.game.doc,
                        ed_r,
                        mapper.to_canvas(p_screen),
                        pressed,
                        double_clicked,
                        dragging,
                        shift,
                    );
                }
                if pressed || double_clicked || dragging || resp.clicked_by(PointerButton::Primary) {
                    return true;
                }
            } else if primary_pressed && !alt {
                // Clicking a gizmo handle or outside the element commits the text edit cleanly.
                self.finish_inline_text(true);
                ctx.request_repaint();
            }
        }

        // 1b. Arrow-key nudging for selected GUI objects.
        if self.handle_gui_arrow_nudge(ctx, &selected) {
            return true;
        }

        // 1c. Single-click a TextBox for immediate in-place editing (just like in-game).
        if self.gui_gizmo.inline_text.is_none()
            && hovered_handle.is_none()
            && resp.clicked_by(PointerButton::Primary)
            && !alt
            && !ctrl
            && !shift
        {
            if let Some(p_screen) = pointer {
                if let Some(hit) = self.screen_gui_at(p_screen) {
                    if self.game.doc.class_of(hit).is_some_and(|c| c.as_str() == "TextBox") {
                        if !self.game.doc.selection.contains(&hit) || self.game.doc.selection.len() != 1 {
                            self.select(vec![hit]);
                        }
                        self.start_inline_text(ctx, hit, Some(mapper.to_canvas(p_screen)), false);
                        return true;
                    }
                }
            }
        }

        // 1d. Double-click a TextLabel / TextButton (or TextBox) for direct in-place text edit.
        if self.gui_gizmo.inline_text.is_none()
            && hovered_handle.is_none()
            && resp.double_clicked_by(PointerButton::Primary)
            && !alt
        {
            if let Some(p_screen) = pointer {
                if let Some(hit) = self.screen_gui_at(p_screen) {
                    if is_text_editable_gui(&self.game.doc, hit) {
                        if !self.game.doc.selection.contains(&hit) {
                            self.select(vec![hit]);
                        }
                        self.start_inline_text(ctx, hit, None, true);
                        return true;
                    }
                }
            }
        }

        // 2. Start drag on handle or inside a ScreenGui object (Alt+Left-Drag orbits the camera).
        if resp.drag_started_by(PointerButton::Primary) && !alt {
            let start = ctx.input(|i| i.pointer.press_origin()).or(pointer);
            if let Some(p_screen) = start {
                let start_canvas = mapper.to_canvas(p_screen);
                // 2a. Handle drag (single or multi-select group).
                if let Some((gb, handle)) = gizmo_box.and_then(|gb| {
                    hit_test_handles(gb, anchor_opt, allow_resize, allow_rotate, mapper, p_screen, hit_px, anchor_hit_px)
                        .map(|h| (gb, h))
                }) {
                    if let Some(r) = single_target {
                        if let Some(t) = self.make_gui_drag_target(r) {
                            let kind = match handle {
                                GuiHandle::Resize { hx, hy } => GuiDragKind::Resize { hx, hy },
                                GuiHandle::Rotate => {
                                    let (center, _, _, _) = box_frame(gb);
                                    let d = start_canvas - center;
                                    GuiDragKind::Rotate {
                                        center_canvas: center,
                                        start_angle_rad: d.y.atan2(d.x),
                                        snapped_90: false,
                                    }
                                }
                                GuiHandle::AnchorPoint => GuiDragKind::AnchorPoint,
                            };
                            self.gui_gizmo.drag = Some(GuiGizmoDrag {
                                kind,
                                start_canvas,
                                targets: vec![t],
                                guides: Vec::new(),
                                rulers: Vec::new(),
                                readout: None,
                            });
                            self.update_gui_drag(mapper, p_screen, shift, ctrl);
                            return true;
                        }
                    } else {
                        // Multi-select group resize / rotate.
                        let targets: Vec<GuiDragTarget> = selected
                            .iter()
                            .filter_map(|&r| self.make_gui_drag_target(r))
                            .collect();
                        if !targets.is_empty() {
                            let kind = match handle {
                                GuiHandle::Resize { hx, hy } => GuiDragKind::GroupResize { hx, hy, group_box: gb },
                                GuiHandle::Rotate => {
                                    let (center, _, _, _) = box_frame(gb);
                                    let d = start_canvas - center;
                                    GuiDragKind::GroupRotate {
                                        center_canvas: center,
                                        start_angle_rad: d.y.atan2(d.x),
                                        snapped_90: false,
                                    }
                                }
                                GuiHandle::AnchorPoint => unreachable!(),
                            };
                            self.gui_gizmo.drag = Some(GuiGizmoDrag {
                                kind,
                                start_canvas,
                                targets,
                                guides: Vec::new(),
                                rulers: Vec::new(),
                                readout: None,
                            });
                            self.update_gui_drag(mapper, p_screen, shift, ctrl);
                            return true;
                        }
                    }
                }

                // 2b. Move drag (or UIListLayout reorder drag).
                let hit_selected = selected.iter().rev().copied().find(|&r| {
                    self.game
                        .gui
                        .layout
                        .get(&r)
                        .is_some_and(|gb| point_in_box_canvas(*gb, start_canvas))
                });
                // On touchscreens, require tapping to select a `ScreenGui` object before
                // dragging it (matching 3D part drag behavior) so dragging across an
                // unselected HUD/overlay still rotates the camera.
                #[cfg(test)]
                let mobile_on = crate::viewport::gizmo_tests::test_mobile_ui_override()
                    .unwrap_or_else(rustudio_core::rustudio_settings::mobile_ui);
                #[cfg(not(test))]
                let mobile_on = rustudio_core::rustudio_settings::mobile_ui();
                let touch_drag_nav = !gui_precise_pointer()
                    && (cfg!(any(target_os = "android", target_os = "ios"))
                        || mobile_on
                        || rustudio_core::rustudio_settings::touch_device());
                if !ctrl && !shift && self.game.doc.selection.len() == 1 && selected.len() == 1 {
                    if let Some(hit) = self.screen_gui_at(p_screen).filter(|&r| {
                        hit_selected == Some(r)
                            && self.game.doc.class_of(r).is_some_and(|c| c.as_str() == "TextBox")
                            && self.game.gui.textbox_text_at(r, start_canvas)
                    }) {
                        self.start_inline_text(ctx, hit, Some(start_canvas), false);
                        if let Some(cur) = ctx.input(|i| i.pointer.interact_pos()) {
                            self.game.gui.inline_edit_pointer(
                                ctx, &self.game.doc, hit, mapper.to_canvas(cur), false, false, true, false,
                            );
                        }
                        return true;
                    }
                }
                let move_refs = if hit_selected.is_some() {
                    selected
                } else if !touch_drag_nav {
                    if let Some(hit) = self.screen_gui_at(p_screen) {
                        if !self.game.doc.selection.contains(&hit) {
                            self.select(vec![hit]);
                        }
                        vec![hit]
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                };

                // Single item inside a UIListLayout? Start LayoutOrder reorder drag!
                if move_refs.len() == 1 {
                    let r = move_refs[0];
                    match parent_layout_kind(&self.game.doc, r) {
                        ParentLayout::List { horizontal } => {
                            if let Some(parent) = self.game.doc.dom.get_by_ref(r).map(|i| i.parent()) {
                                let mut siblings: Vec<ListReorderItem> = self
                                    .game
                                    .doc
                                    .dom
                                    .get_by_ref(parent)
                                    .map(|p| {
                                        p.children()
                                            .iter()
                                            .copied()
                                            .filter(|&c| {
                                                self.game
                                                    .doc
                                                    .class_of(c)
                                                    .is_some_and(|cl| doc::is_a(cl.as_str(), "GuiObject"))
                                                    && self.game.gui.layout.contains_key(&c)
                                            })
                                            .filter_map(|c| {
                                                let sb = *self.game.gui.layout.get(&c)?;
                                                let orig_order = self
                                                    .game
                                                    .doc
                                                    .dom
                                                    .get_by_ref(c)
                                                    .and_then(|i| i.properties.get(&ustr("LayoutOrder")).cloned());
                                                Some(ListReorderItem { r: c, orig_order, start_box: sb })
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                if siblings.len() >= 2 {
                                    siblings.sort_by(|a, b| {
                                        let ca = if horizontal {
                                            a.start_box.pos[0] + a.start_box.size[0] * 0.5
                                        } else {
                                            a.start_box.pos[1] + a.start_box.size[1] * 0.5
                                        };
                                        let cb = if horizontal {
                                            b.start_box.pos[0] + b.start_box.size[0] * 0.5
                                        } else {
                                            b.start_box.pos[1] + b.start_box.size[1] * 0.5
                                        };
                                        ca.total_cmp(&cb)
                                    });
                                    self.gui_gizmo.drag = Some(GuiGizmoDrag {
                                        kind: GuiDragKind::ListReorder {
                                            horizontal,
                                            dragged: r,
                                            siblings,
                                            insert_line: None,
                                        },
                                        start_canvas,
                                        targets: Vec::new(),
                                        guides: Vec::new(),
                                        rulers: Vec::new(),
                                        readout: None,
                                    });
                                    if let Some(cur) = pointer {
                                        self.update_gui_drag(mapper, cur, shift, ctrl);
                                    }
                                    return true;
                                }
                            }
                            return true;
                        }
                        ParentLayout::Locked(_) => return true,
                        ParentLayout::None => {}
                    }
                }

                if !move_refs.is_empty() {
                    let targets: Vec<GuiDragTarget> = move_refs
                        .into_iter()
                        .filter(|&r| parent_layout_kind(&self.game.doc, r) == ParentLayout::None)
                        .filter_map(|r| self.make_gui_drag_target(r))
                        .collect();
                    if !targets.is_empty() {
                        self.gui_gizmo.drag = Some(GuiGizmoDrag {
                            kind: GuiDragKind::Move,
                            start_canvas,
                            targets,
                            guides: Vec::new(),
                            rulers: Vec::new(),
                            readout: None,
                        });
                        if let Some(cur) = pointer {
                            self.update_gui_drag(mapper, cur, shift, ctrl);
                        }
                        return true;
                    }
                }
            }
        }

        // Prevent a single click on a gizmo handle from falling through to 3D deselect.
        if hovered_handle.is_some() && ctx.input(|i| i.pointer.primary_pressed() || i.pointer.primary_released()) {
            return true;
        }

        hovered_handle.is_some()
    }

    fn update_gui_drag(&mut self, mapper: CanvasMapper, p_screen: Pos2, shift: bool, ctrl: bool) {
        let cur_canvas = mapper.to_canvas(p_screen);
        let Some(mut drag) = self.gui_gizmo.drag.clone() else { return };
        let show_snap = crate::studio_settings::flag("Studio", "DraggerShowTargetSnap", true) && !shift;
        let show_meas = crate::studio_settings::flag("Studio", "DraggerShowMeasurement", true);

        let mut guides = Vec::new();
        let mut rulers = Vec::new();
        let mut readout = None;

        match &mut drag.kind {
            GuiDragKind::Move => {
                let mut delta = cur_canvas - drag.start_canvas;
                if drag.targets.len() == 1 {
                    let t = &drag.targets[0];
                    let excluded = [t.r];
                    let snap = collect_snap_targets(self, t.r, &excluded);
                    if show_snap && t.start_box.rot.abs() < 0.05 {
                        let x0 = t.start_box.pos[0] + delta.x;
                        let x1 = x0 + t.start_box.size[0];
                        let xm = (x0 + x1) * 0.5;
                        let y0 = t.start_box.pos[1] + delta.y;
                        let y1 = y0 + t.start_box.size[1];
                        let ym = (y0 + y1) * 0.5;
                        let mut snapped_x = false;
                        if let Some((dx, gx, smin, smax)) = find_best_snap(&[x0, xm, x1], &snap.xs, SNAP_THRESHOLD_PX) {
                            delta.x += dx;
                            snapped_x = true;
                            guides.push(SnapGuide {
                                a: Pos2::new(gx, smin.min(y0)),
                                b: Pos2::new(gx, smax.max(y1)),
                            });
                        }
                        if !snapped_x {
                            let moved = Rect::from_min_size(
                                Pos2::new(t.start_box.pos[0] + delta.x, t.start_box.pos[1] + delta.y),
                                Vec2::new(t.start_box.size[0], t.start_box.size[1]),
                            );
                            if let Some((dx, gap_rulers)) = find_equal_gap_x(moved, &snap.siblings, SNAP_THRESHOLD_PX) {
                                delta.x += dx;
                                rulers.extend(gap_rulers);
                            }
                        }
                        let mut snapped_y = false;
                        if let Some((dy, gy, smin, smax)) = find_best_snap(&[y0, ym, y1], &snap.ys, SNAP_THRESHOLD_PX) {
                            delta.y += dy;
                            snapped_y = true;
                            let nx0 = t.start_box.pos[0] + delta.x;
                            let nx1 = nx0 + t.start_box.size[0];
                            guides.push(SnapGuide {
                                a: Pos2::new(smin.min(nx0), gy),
                                b: Pos2::new(smax.max(nx1), gy),
                            });
                        }
                        if !snapped_y {
                            let moved = Rect::from_min_size(
                                Pos2::new(t.start_box.pos[0] + delta.x, t.start_box.pos[1] + delta.y),
                                Vec2::new(t.start_box.size[0], t.start_box.size[1]),
                            );
                            if let Some((dy, gap_rulers)) = find_equal_gap_y(moved, &snap.siblings, SNAP_THRESHOLD_PX) {
                                delta.y += dy;
                                rulers.extend(gap_rulers);
                            }
                        }
                    }
                    // Edge-distance rulers to parent container.
                    if show_meas {
                        if let Some(prect) = snap.parent_rect {
                            let moved = Rect::from_min_size(
                                Pos2::new(t.start_box.pos[0] + delta.x, t.start_box.pos[1] + delta.y),
                                Vec2::new(t.start_box.size[0], t.start_box.size[1]),
                            );
                            rulers.extend(edge_distance_rulers(moved, prect));
                        }
                    }
                }
                for t in &drag.targets {
                    let dp = rotate_vec2(delta, (-t.parent_rot).to_radians());
                    let new_pos = UDim2::new(
                        apply_udim_delta_scaled(t.start_pos.x, dp.x, t.parent_size.x, t.ui_scale),
                        apply_udim_delta_scaled(t.start_pos.y, dp.y, t.parent_size.y, t.ui_scale),
                    );
                    self.game.doc.set_prop_live(t.r, ustr("Position"), Variant::UDim2(new_pos));
                }
                if show_meas {
                    if let Some(t) = drag.targets.last() {
                        let nx = (t.start_box.pos[0] + delta.x).round() as i32;
                        let ny = (t.start_box.pos[1] + delta.y).round() as i32;
                        let anchor = mapper.to_screen(Pos2::new(
                            t.start_box.pos[0] + delta.x + t.start_box.size[0] * 0.5,
                            t.start_box.pos[1] + delta.y + t.start_box.size[1],
                        )) + Vec2::new(0.0, 18.0);
                        readout = Some((anchor, format!("{nx}, {ny}"), false));
                    }
                }
            }
            GuiDragKind::Resize { hx, hy } => {
                let (hx, hy) = (*hx, *hy);
                if let Some(t) = drag.targets.first() {
                    let mut delta = cur_canvas - drag.start_canvas;
                    if show_snap && !ctrl && t.start_box.rot.abs() < 0.05 {
                        let excluded = [t.r];
                        let snap = collect_snap_targets(self, t.r, &excluded);
                        let (mut x0, mut y0) = (t.start_box.pos[0], t.start_box.pos[1]);
                        let (mut x1, mut y1) = (x0 + t.start_box.size[0], y0 + t.start_box.size[1]);
                        if hx < 0 {
                            x0 += delta.x;
                            if let Some((dx, gx, smin, smax)) = find_best_snap(&[x0], &snap.xs, SNAP_THRESHOLD_PX) {
                                delta.x += dx;
                                x0 += dx;
                                guides.push(SnapGuide { a: Pos2::new(gx, smin.min(y0)), b: Pos2::new(gx, smax.max(y1)) });
                            }
                        } else if hx > 0 {
                            x1 += delta.x;
                            if let Some((dx, gx, smin, smax)) = find_best_snap(&[x1], &snap.xs, SNAP_THRESHOLD_PX) {
                                delta.x += dx;
                                x1 += dx;
                                guides.push(SnapGuide { a: Pos2::new(gx, smin.min(y0)), b: Pos2::new(gx, smax.max(y1)) });
                            }
                        }
                        if hy < 0 {
                            y0 += delta.y;
                            if let Some((dy, gy, smin, smax)) = find_best_snap(&[y0], &snap.ys, SNAP_THRESHOLD_PX) {
                                delta.y += dy;
                                guides.push(SnapGuide { a: Pos2::new(smin.min(x0), gy), b: Pos2::new(smax.max(x1), gy) });
                            }
                        } else if hy > 0 {
                            y1 += delta.y;
                            if let Some((dy, gy, smin, smax)) = find_best_snap(&[y1], &snap.ys, SNAP_THRESHOLD_PX) {
                                delta.y += dy;
                                guides.push(SnapGuide { a: Pos2::new(smin.min(x0), gy), b: Pos2::new(smax.max(x1), gy) });
                            }
                        }
                    }
                    let (new_pos, new_size, px_size) = compute_gui_resize_ext(
                        t.start_box,
                        t.start_pos,
                        t.start_size,
                        t.start_rot,
                        t.anchor,
                        t.parent_size,
                        t.ui_scale,
                        hx,
                        hy,
                        delta,
                        shift,
                        t.aspect_ratio,
                        t.min_size,
                        t.max_size,
                        ctrl,
                    );
                    self.game.doc.set_prop_live(t.r, ustr("Position"), Variant::UDim2(new_pos));
                    self.game.doc.set_prop_live(t.r, ustr("Size"), Variant::UDim2(new_size));
                    if show_meas {
                        readout = Some((
                            p_screen + Vec2::new(0.0, 22.0),
                            format!("{} × {}", px_size.x.round() as i32, px_size.y.round() as i32),
                            false,
                        ));
                    }
                }
            }
            GuiDragKind::GroupResize { hx, hy, group_box } => {
                let (hx, hy, gb) = (*hx, *hy, *group_box);
                let delta = cur_canvas - drag.start_canvas;
                let mult = if ctrl { 2.0 } else { 1.0 };
                let mut dw = if hx != 0 { hx as f32 * delta.x * mult } else { 0.0 };
                let mut dh = if hy != 0 { hy as f32 * delta.y * mult } else { 0.0 };
                let ow = gb.size[0].max(1.0);
                let oh = gb.size[1].max(1.0);
                if shift && hx != 0 && hy != 0 {
                    let ar = ow / oh;
                    if (dw / ow).abs() >= (dh / oh).abs() {
                        dh = dw / ar;
                    } else {
                        dw = dh * ar;
                    }
                }
                let nw = (ow + dw).max(4.0);
                let nh = (oh + dh).max(4.0);
                let sx = nw / ow;
                let sy = nh / oh;
                let old_min = Pos2::new(gb.pos[0], gb.pos[1]);
                let new_min = Pos2::new(
                    if ctrl {
                        old_min.x - (nw - ow) * 0.5
                    } else if hx < 0 {
                        old_min.x - (nw - ow)
                    } else {
                        old_min.x
                    },
                    if ctrl {
                        old_min.y - (nh - oh) * 0.5
                    } else if hy < 0 {
                        old_min.y - (nh - oh)
                    } else {
                        old_min.y
                    },
                );
                for t in &drag.targets {
                    let old_ap = anchor_canvas_pos(t.start_box, t.anchor);
                    let new_ap = Pos2::new(
                        new_min.x + (old_ap.x - old_min.x) * sx,
                        new_min.y + (old_ap.y - old_min.y) * sy,
                    );
                    let dp_canvas = new_ap - old_ap;
                    let dp_parent = rotate_vec2(dp_canvas, (-t.parent_rot).to_radians());
                    let new_pos = UDim2::new(
                        apply_udim_delta_scaled(t.start_pos.x, dp_parent.x, t.parent_size.x, t.ui_scale),
                        apply_udim_delta_scaled(t.start_pos.y, dp_parent.y, t.parent_size.y, t.ui_scale),
                    );
                    let d_w = t.start_box.size[0] * (sx - 1.0);
                    let d_h = t.start_box.size[1] * (sy - 1.0);
                    let new_size = UDim2::new(
                        apply_udim_delta_scaled(t.start_size.x, d_w, t.parent_size.x, t.ui_scale),
                        apply_udim_delta_scaled(t.start_size.y, d_h, t.parent_size.y, t.ui_scale),
                    );
                    self.game.doc.set_prop_live(t.r, ustr("Position"), Variant::UDim2(new_pos));
                    self.game.doc.set_prop_live(t.r, ustr("Size"), Variant::UDim2(new_size));
                }
                if show_meas {
                    readout = Some((
                        p_screen + Vec2::new(0.0, 22.0),
                        format!("{} × {}", nw.round() as i32, nh.round() as i32),
                        false,
                    ));
                }
            }
            GuiDragKind::Rotate { center_canvas, start_angle_rad, snapped_90 } => {
                if let Some(t) = drag.targets.first() {
                    let d = cur_canvas - *center_canvas;
                    if d.length_sq() > 1e-2 {
                        let cur_angle = d.y.atan2(d.x);
                        let mut delta_deg = (cur_angle - *start_angle_rad).to_degrees();
                        while delta_deg > 180.0 { delta_deg -= 360.0; }
                        while delta_deg < -180.0 { delta_deg += 360.0; }
                        let raw_rot = t.start_rot + delta_deg;
                        let (new_rot, is_90) = snap_gui_rotation(
                            raw_rot,
                            self.game.snap_rotate,
                            self.game.rotate_inc,
                            shift,
                            ctrl,
                        );
                        *snapped_90 = is_90;
                        self.game.doc.set_prop_live(t.r, ustr("Rotation"), Variant::Float32(new_rot));
                        if show_meas {
                            let text = if (new_rot.fract()).abs() < 0.05 {
                                format!("{:.0}°", new_rot)
                            } else {
                                format!("{:.1}°", new_rot)
                            };
                            readout = Some((p_screen + Vec2::new(0.0, -22.0), text, is_90));
                        }
                    }
                }
            }
            GuiDragKind::GroupRotate { center_canvas, start_angle_rad, snapped_90 } => {
                let d = cur_canvas - *center_canvas;
                if d.length_sq() > 1e-2 {
                    let cur_angle = d.y.atan2(d.x);
                    let mut raw_delta = (cur_angle - *start_angle_rad).to_degrees();
                    while raw_delta > 180.0 { raw_delta -= 360.0; }
                    while raw_delta < -180.0 { raw_delta += 360.0; }
                    let (delta_deg, is_90) = snap_gui_rotation(
                        raw_delta,
                        self.game.snap_rotate,
                        self.game.rotate_inc,
                        shift,
                        ctrl,
                    );
                    *snapped_90 = is_90;
                    let rad = delta_deg.to_radians();
                    for t in &drag.targets {
                        let old_ap = anchor_canvas_pos(t.start_box, t.anchor);
                        let rel = old_ap - *center_canvas;
                        let new_ap = *center_canvas + rotate_vec2(rel, rad);
                        let dp_parent = rotate_vec2(new_ap - old_ap, (-t.parent_rot).to_radians());
                        let new_pos = UDim2::new(
                            apply_udim_delta_scaled(t.start_pos.x, dp_parent.x, t.parent_size.x, t.ui_scale),
                            apply_udim_delta_scaled(t.start_pos.y, dp_parent.y, t.parent_size.y, t.ui_scale),
                        );
                        let new_rot = ((t.start_rot + delta_deg) * 10.0).round() / 10.0;
                        self.game.doc.set_prop_live(t.r, ustr("Position"), Variant::UDim2(new_pos));
                        self.game.doc.set_prop_live(t.r, ustr("Rotation"), Variant::Float32(new_rot));
                    }
                    if show_meas {
                        let text = if delta_deg.fract().abs() < 0.05 {
                            format!("{:+.0}°", delta_deg)
                        } else {
                            format!("{:+.1}°", delta_deg)
                        };
                        readout = Some((p_screen + Vec2::new(0.0, -22.0), text, is_90));
                    }
                }
            }
            GuiDragKind::AnchorPoint => {
                if let Some(t) = drag.targets.first() {
                    let (center, u, v, _) = box_frame(t.start_box);
                    let rel = cur_canvas - center;
                    let mut ax = rel.dot(u) / t.start_box.size[0].max(1.0) + 0.5;
                    let mut ay = rel.dot(v) / t.start_box.size[1].max(1.0) + 0.5;
                    let mut snapped = false;
                    if !shift {
                        for snap_v in [0.0f32, 0.5, 1.0] {
                            if (ax - snap_v).abs() <= ANCHOR_SNAP_EPS {
                                ax = snap_v;
                                snapped = true;
                            }
                            if (ay - snap_v).abs() <= ANCHOR_SNAP_EPS {
                                ay = snap_v;
                                snapped = true;
                            }
                        }
                    }
                    ax = (ax * 100.0).round() / 100.0;
                    ay = (ay * 100.0).round() / 100.0;
                    let (new_ap, new_pos) = compute_anchor_compensation(
                        t.start_box,
                        t.start_pos,
                        t.anchor,
                        [ax, ay],
                        t.start_rot,
                        t.parent_size,
                        t.ui_scale,
                    );
                    self.game.doc.set_prop_live(
                        t.r,
                        ustr("AnchorPoint"),
                        Variant::Vector2(RbxVec2::new(new_ap[0], new_ap[1])),
                    );
                    self.game.doc.set_prop_live(t.r, ustr("Position"), Variant::UDim2(new_pos));
                    if show_meas {
                        readout = Some((
                            p_screen + Vec2::new(0.0, -22.0),
                            format!("Anchor: {:.2}, {:.2}", new_ap[0], new_ap[1]),
                            snapped,
                        ));
                    }
                }
            }
            GuiDragKind::ListReorder { horizontal, dragged, siblings, insert_line } => {
                let horiz = *horizontal;
                let dragged_ref = *dragged;
                let others: Vec<&ListReorderItem> = siblings.iter().filter(|s| s.r != dragged_ref).collect();
                let cursor_coord = if horiz { cur_canvas.x } else { cur_canvas.y };
                let mut insert_idx = others.len();
                for (idx, item) in others.iter().enumerate() {
                    let mid = if horiz {
                        item.start_box.pos[0] + item.start_box.size[0] * 0.5
                    } else {
                        item.start_box.pos[1] + item.start_box.size[1] * 0.5
                    };
                    if cursor_coord < mid {
                        insert_idx = idx;
                        break;
                    }
                }
                let mut ordered: Vec<Ref> = others.iter().map(|s| s.r).collect();
                ordered.insert(insert_idx, dragged_ref);
                for (i, r) in ordered.iter().enumerate() {
                    self.game
                        .doc
                        .set_prop_live(*r, ustr("LayoutOrder"), Variant::Int32(i as i32));
                }
                // Compute insertion bar position in canvas coords.
                *insert_line = if let Some(target_item) = others.get(insert_idx) {
                    let b = target_item.start_box;
                    if horiz {
                        Some((Pos2::new(b.pos[0] - 2.0, b.pos[1]), Pos2::new(b.pos[0] - 2.0, b.pos[1] + b.size[1])))
                    } else {
                        Some((Pos2::new(b.pos[0], b.pos[1] - 2.0), Pos2::new(b.pos[0] + b.size[0], b.pos[1] - 2.0)))
                    }
                } else if let Some(last_item) = others.last() {
                    let b = last_item.start_box;
                    if horiz {
                        Some((Pos2::new(b.pos[0] + b.size[0] + 2.0, b.pos[1]), Pos2::new(b.pos[0] + b.size[0] + 2.0, b.pos[1] + b.size[1])))
                    } else {
                        Some((Pos2::new(b.pos[0], b.pos[1] + b.size[1] + 2.0), Pos2::new(b.pos[0] + b.size[0], b.pos[1] + b.size[1] + 2.0)))
                    }
                } else {
                    None
                };
                if show_meas {
                    readout = Some((p_screen + Vec2::new(0.0, -22.0), format!("LayoutOrder: {insert_idx}"), false));
                }
            }
        }

        drag.guides = guides;
        drag.rulers = rulers;
        drag.readout = readout;
        self.gui_gizmo.drag = Some(drag);
    }

    /// Outlines the `selected` ScreenGui objects where the GUI was laid out.
    fn draw_gui_selection(&self, painter: &Painter, rect: Rect, selected: &[Ref]) {
        let mapper = CanvasMapper::from_editor(self, rect);
        let thick = crate::studio_settings::selection_outline_px().clamp(1.0, 4.0);
        let multi = selected.len() > 1;
        for &r in selected {
            let Some(&gb) = self.game.gui.layout.get(&r) else { continue };
            let (_, _, _, corners) = box_frame(gb);
            let pts: Vec<Pos2> = corners.iter().map(|&c| mapper.to_screen(c)).collect();
            let col = if multi && Some(&r) == selected.last() {
                crate::studio_settings::color("Studio", "Active Color", Color32::from_rgb(255, 128, 0))
            } else {
                theme::select()
            };
            let width = if multi { (thick * 0.8).max(1.0) } else { thick.min(1.5) };
            // Subtle dark halo behind the selection border keeps outlines crisp
            // against both bright white and dark UI frames.
            painter.add(Shape::closed_line(
                pts.clone(),
                Stroke::new(width + 1.5, Color32::from_rgba_unmultiplied(12, 16, 24, 150)),
            ));
            painter.add(Shape::closed_line(pts, Stroke::new(width, col)));
        }
    }

    /// Paints the 2D GUI gizmo overlays and inline text editor (when open).
    pub(crate) fn draw_gui_gizmos(&mut self, ctx: &egui::Context, painter: &Painter, rect: Rect, pointer: Option<Pos2>) {
        self.gui_gizmo.toolbar_rect = None;
        if !self.native_ui_editor_active() {
            // (a running game's GUI has no handles, only its selection shown)
            if self.game.is_playing() && self.ui.show_gui {
                self.draw_gui_selection(&painter.with_clip_rect(rect), rect, &selected_screen_guis(self));
            }
            return;
        }

        let mapper = CanvasMapper::from_editor(self, rect);
        let clip_painter = painter.with_clip_rect(rect);
        let touch = !gui_precise_pointer()
            && (cfg!(any(target_os = "android", target_os = "ios"))
                || rustudio_core::rustudio_settings::mobile_ui());
        let handle_r = if touch { HANDLE_RADIUS_TOUCH } else { HANDLE_RADIUS_DESKTOP };
        let hit_px = if touch { HANDLE_HIT_TOUCH } else { HANDLE_HIT_DESKTOP };
        let anchor_hit_px = if touch { ANCHOR_HIT_TOUCH } else { ANCHOR_HIT_DESKTOP };

        let sel_color = theme::select();
        let active_sel_color = crate::studio_settings::color("Studio", "Active Color", Color32::from_rgb(255, 128, 0));
        let hover_color = crate::studio_settings::color("Studio", "Hover Over Color", Color32::from_rgb(178, 229, 255));
        let active_handle_color = crate::studio_settings::color("Studio", "DraggerActiveColor", Color32::from_rgb(255, 214, 92));
        let snap_color = crate::studio_settings::color("Studio", "Pivot Snap To Geometry Color", Color32::from_rgb(255, 0, 255));
        let gap_color = Color32::from_rgb(255, 95, 145);
        let ruler_color = Color32::from_rgb(95, 195, 255);
        let sel_thick = crate::studio_settings::selection_outline_px().clamp(1.0, 4.0);
        let hover_thick = crate::studio_settings::hover_outline_px().clamp(1.0, 4.0);
        let show_hover = crate::studio_settings::flag("Studio", "Show Hover Over", true);
        let show_meas = crate::studio_settings::flag("Studio", "DraggerShowMeasurement", true);
        let alt_held = ctx.input(|i| i.modifiers.alt);

        let selected = selected_screen_guis(self);
        let multi = selected.len() > 1;
        let primary_sel = selected.last().copied();

        // 1. Hover outline on an unselected ScreenGui GuiObject under pointer.
        if show_hover && self.gui_gizmo.drag.is_none() && self.drag.is_none() && self.part_drag.is_none() {
            if let Some(p) = pointer {
                if let Some(hovered) = self.screen_gui_at(p) {
                    if !selected.contains(&hovered) {
                        if let Some(&gb) = self.game.gui.layout.get(&hovered) {
                            let (_, _, _, corners) = box_frame(gb);
                            let pts: Vec<Pos2> = corners.iter().map(|&c| mapper.to_screen(c)).collect();
                            clip_painter.add(Shape::closed_line(pts, Stroke::new(hover_thick, hover_color)));
                        }
                    }
                }
            }
        }

        // 2. Subtle dashed outline around parent GuiObject container.
        if let Some(r) = primary_sel {
            if let Some(parent) = self.game.doc.dom.get_by_ref(r).map(|i| i.parent()) {
                if self
                    .game
                    .doc
                    .class_of(parent)
                    .is_some_and(|c| doc::is_a(c.as_str(), "GuiObject"))
                {
                    if let Some(&pb) = self.game.gui.layout.get(&parent) {
                        let (_, _, _, corners) = box_frame(pb);
                        let pts = [
                            mapper.to_screen(corners[0]),
                            mapper.to_screen(corners[1]),
                            mapper.to_screen(corners[2]),
                            mapper.to_screen(corners[3]),
                        ];
                        draw_dashed_quad(
                            &clip_painter,
                            &pts,
                            Stroke::new(1.0, sel_color.gamma_multiply(0.5)),
                            4.0,
                            4.0,
                        );
                    }
                }
            }
        }

        // 3. Selection outlines for all selected ScreenGui GuiObjects.
        self.draw_gui_selection(&clip_painter, rect, &selected);

        // 4. Active gizmo box (single object or multi-select group box), handles & AnchorPoint.
        let (gizmo_box, layout_badge, allow_resize, allow_rotate, anchor_opt) = if selected.len() == 1 {
            let r = selected[0];
            let gb = self.game.gui.layout.get(&r).copied();
            let layout = parent_layout_kind(&self.game.doc, r);
            let badge = match layout {
                ParentLayout::None => None,
                ParentLayout::List { .. } => Some("List"),
                ParentLayout::Locked(lbl) => Some(lbl),
            };
            let locked = matches!(layout, ParentLayout::Locked(_));
            let ap = if !locked { Some(read_anchor(&self.game.doc, r)) } else { None };
            (gb, badge, !locked, !locked, ap)
        } else if selected.len() > 1 {
            let boxes: Vec<GuiBox> = selected
                .iter()
                .filter_map(|r| self.game.gui.layout.get(r).copied())
                .collect();
            let any_locked = selected
                .iter()
                .any(|&r| matches!(parent_layout_kind(&self.game.doc, r), ParentLayout::Locked(_)));
            (group_bounding_box(&boxes), None, !any_locked, !any_locked, None)
        } else {
            (None, None, false, false, None)
        };

        if let Some(gb) = gizmo_box {
            // For multi-select, draw dashed outer group bounding box.
            if multi {
                let (_, _, _, corners) = box_frame(gb);
                let pts = [
                    mapper.to_screen(corners[0]),
                    mapper.to_screen(corners[1]),
                    mapper.to_screen(corners[2]),
                    mapper.to_screen(corners[3]),
                ];
                draw_dashed_quad(&clip_painter, &pts, Stroke::new(sel_thick, sel_color), 6.0, 4.0);
            }

            // Layout controller badge (List / Grid / Page / Table).
            if let Some(lbl) = layout_badge {
                let tl = mapper.to_screen(handle_canvas_pos(gb, -1, -1));
                let font = FontId::proportional(10.0);
                let gal = clip_painter.layout_no_wrap(lbl.to_string(), font, Color32::WHITE);
                let br = Rect::from_min_size(tl + Vec2::new(4.0, -gal.size().y - 6.0), gal.size() + Vec2::new(8.0, 3.0));
                clip_painter.rect_filled(br, 2.5, Color32::from_rgba_unmultiplied(40, 88, 160, 225));
                clip_painter.galley(br.min + Vec2::new(4.0, 1.5), gal, Color32::WHITE);
            }

            let hovered_h = if self.gui_gizmo.drag.is_none() {
                pointer.and_then(|p| {
                    hit_test_handles(gb, anchor_opt, allow_resize, allow_rotate, mapper, p, hit_px, anchor_hit_px)
                })
            } else {
                None
            };
            let active_h = self.gui_gizmo.drag.as_ref().and_then(|d| match d.kind {
                GuiDragKind::Resize { hx, hy } | GuiDragKind::GroupResize { hx, hy, .. } => {
                    Some(GuiHandle::Resize { hx, hy })
                }
                GuiDragKind::Rotate { .. } | GuiDragKind::GroupRotate { .. } => Some(GuiHandle::Rotate),
                GuiDragKind::AnchorPoint => Some(GuiHandle::AnchorPoint),
                GuiDragKind::Move | GuiDragKind::ListReorder { .. } => None,
            });

            // Rotation stem & handle.
            if allow_rotate {
                let (top_s, rot_s) = rotate_handle_screen_pos(gb, mapper);
                let rot_hot = hovered_h == Some(GuiHandle::Rotate) || active_h == Some(GuiHandle::Rotate);
                let snapped_90 = self.gui_gizmo.drag.as_ref().is_some_and(|d| {
                    matches!(
                        d.kind,
                        GuiDragKind::Rotate { snapped_90: true, .. }
                            | GuiDragKind::GroupRotate { snapped_90: true, .. }
                    )
                });
                let dark_ink = Color32::from_rgb(24, 28, 36);
                let stem_col = if snapped_90 { snap_color } else { Color32::from_rgba_unmultiplied(235, 240, 250, 220) };
                clip_painter.line_segment([top_s, rot_s], Stroke::new(2.5, dark_ink));
                clip_painter.line_segment([top_s, rot_s], Stroke::new(1.25, stem_col));
                let r_rad = if touch { ROTATE_HANDLE_RADIUS + 1.0 } else { ROTATE_HANDLE_RADIUS };
                clip_painter.circle_filled(
                    rot_s,
                    r_rad,
                    if snapped_90 {
                        snap_color
                    } else if rot_hot {
                        active_handle_color
                    } else {
                        dark_ink
                    },
                );
                clip_painter.circle_stroke(rot_s, r_rad, Stroke::new(1.5, if rot_hot { active_handle_color } else { Color32::WHITE }));
            }

            // 8 resize handles (crisp dark-filled / white-bordered squares).
            if allow_resize {
                let dark_ink = Color32::from_rgb(22, 26, 34);
                for &(hx, hy) in &RESIZE_HANDLES {
                    let h = GuiHandle::Resize { hx, hy };
                    let p = mapper.to_screen(handle_canvas_pos(gb, hx, hy));
                    let hot = hovered_h == Some(h) || active_h == Some(h);
                    let fill = if hot { active_handle_color } else { dark_ink };
                    let border = if hot { dark_ink } else { Color32::WHITE };
                    let hr = Rect::from_center_size(p, Vec2::splat(handle_r * 2.0));
                    clip_painter.rect_filled(hr, 1.5, fill);
                    clip_painter.rect_stroke(hr, 1.5, Stroke::new(1.25, border), StrokeKind::Outside);
                }
            }

            // Draggable AnchorPoint dot/crosshair (single selection).
            // Skip overlapping a corner/edge handle when idle so corner handles stay clean.
            if let Some(anchor) = anchor_opt {
                let ap_hot = hovered_h == Some(GuiHandle::AnchorPoint) || active_h == Some(GuiHandle::AnchorPoint);
                let on_handle_point = (anchor[0] == 0.0 || anchor[0] == 0.5 || anchor[0] == 1.0)
                    && (anchor[1] == 0.0 || anchor[1] == 0.5 || anchor[1] == 1.0)
                    && !(anchor[0] == 0.5 && anchor[1] == 0.5);
                if ap_hot || !on_handle_point {
                    let ap = mapper.to_screen(anchor_canvas_pos(gb, anchor));
                    let dark_ink = Color32::from_rgb(22, 26, 34);
                    let fill = if ap_hot { active_handle_color } else { dark_ink };
                    let ring = if ap_hot { active_sel_color } else { Color32::WHITE };
                    clip_painter.circle_filled(ap, 3.0, fill);
                    clip_painter.circle_stroke(ap, 3.5, Stroke::new(1.25, ring));
                }
            }

            // Floating GUI quick-action bar below (or above) the selected GuiObject
            // when idle: Scale↔Offset, Center, Fill Parent, Z-Index -/+, Duplicate, Delete.
            if self.gui_gizmo.drag.is_none() && self.gui_gizmo.inline_text.is_none() && !selected.is_empty() {
                self.draw_gui_quick_toolbar(ctx, rect, gb, mapper, &selected);
            }
        }

        // 5. Alt-hover edge-distance rulers when idle on a single selected GuiObject.
        if alt_held && show_meas && self.gui_gizmo.drag.is_none() && selected.len() == 1 {
            let r = selected[0];
            if let Some(&gb) = self.game.gui.layout.get(&r) {
                let snap = collect_snap_targets(self, r, &[r]);
                if let Some(prect) = snap.parent_rect {
                    let child = Rect::from_min_size(Pos2::new(gb.pos[0], gb.pos[1]), Vec2::new(gb.size[0], gb.size[1]));
                    let hover_rulers = edge_distance_rulers(child, prect);
                    draw_rulers(&clip_painter, mapper, &hover_rulers, ruler_color, gap_color);
                }
            }
        }

        // 6. Active drag guides, rulers, ListReorder insertion bar, and readout pill.
        if let Some(drag) = &self.gui_gizmo.drag {
            for g in &drag.guides {
                clip_painter.line_segment(
                    [mapper.to_screen(g.a), mapper.to_screen(g.b)],
                    Stroke::new(1.25, snap_color),
                );
            }
            if !drag.rulers.is_empty() {
                draw_rulers(&clip_painter, mapper, &drag.rulers, ruler_color, gap_color);
            }
            if let GuiDragKind::ListReorder { insert_line: Some((a, b)), .. } = &drag.kind {
                clip_painter.line_segment(
                    [mapper.to_screen(*a), mapper.to_screen(*b)],
                    Stroke::new(3.0, active_handle_color),
                );
            }
            if let Some((pos, text, hi)) = &drag.readout {
                draw_pill(&clip_painter, *pos, text, *hi);
            }
        }
    }

    /// Floating quick-action toolbar docked neatly under (or above) the active
    /// ScreenGui selection for 1-tap Scale↔Offset conversion, centering,
    /// filling parent, ZIndex adjustments, duplicate, and delete.
    fn draw_gui_quick_toolbar(
        &mut self,
        ctx: &egui::Context,
        vp_rect: Rect,
        gb: GuiBox,
        mapper: CanvasMapper,
        selected: &[Ref],
    ) {
        let (_, _, _, corners) = box_frame(gb);
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for &c in &corners {
            let s = mapper.to_screen(c);
            min_x = min_x.min(s.x);
            max_x = max_x.max(s.x);
            min_y = min_y.min(s.y);
            max_y = max_y.max(s.y);
        }
        let btn_sz = 26.0_f32;
        let gap = 4.0_f32;
        let pad_x = 8.0_f32;
        let pad_y = 5.0_f32;
        let count = 7_usize;
        let bar_w = count as f32 * btn_sz + (count - 1) as f32 * gap + pad_x * 2.0;
        let bar_h = btn_sz + pad_y * 2.0;
        let cx = ((min_x + max_x) * 0.5).clamp(vp_rect.min.x + bar_w * 0.5 + 6.0, (vp_rect.max.x - bar_w * 0.5 - 6.0).max(vp_rect.min.x + bar_w * 0.5 + 6.0));
        let below_y = max_y + 16.0;
        let y = if below_y + bar_h + 6.0 <= vp_rect.max.y {
            below_y
        } else {
            (min_y - ROTATE_STEM_PX - bar_h - 14.0).max(vp_rect.min.y + 6.0)
        };
        let pos = Pos2::new((cx - bar_w * 0.5).round(), y.round());

        let mut act: Option<&'static str> = None;
        let area = egui::Area::new(egui::Id::new("gui_gizmo_quick_toolbar"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(18, 20, 26, 240))
                    .stroke(Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 32)))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(pad_x as i8, pad_y as i8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            let mut qbtn = |glyph: &str, tip: &str, danger: bool| -> bool {
                                let (r, resp) = ui.allocate_exact_size(Vec2::splat(btn_sz), egui::Sense::click());
                                if resp.hovered() {
                                    ui.painter().rect_filled(
                                        r,
                                        5.0,
                                        if danger {
                                            Color32::from_rgba_unmultiplied(220, 50, 50, 55)
                                        } else {
                                            Color32::from_rgba_unmultiplied(255, 255, 255, 28)
                                        },
                                    );
                                }
                                let col = if danger {
                                    Color32::from_rgb(245, 110, 110)
                                } else {
                                    Color32::from_rgb(232, 236, 245)
                                };
                                rustudio_engine::ti::paint(ui.painter(), r.shrink(5.0), glyph, col);
                                resp.on_hover_text(tip).clicked()
                            };
                            if qbtn("percentage", "Convert Position & Size between Scale and Offset", false) {
                                act = Some("scale_offset");
                            }
                            if qbtn("focus-centered", "Center in Parent (AnchorPoint 0.5, Position 0.5)", false) {
                                act = Some("center");
                            }
                            if qbtn("arrows-maximize", "Fill Parent (Size 1,0,1,0)", false) {
                                act = Some("fill");
                            }
                            if qbtn("arrow-bar-to-up", "Bring Forward (ZIndex + 1)", false) {
                                act = Some("z_up");
                            }
                            if qbtn("arrow-bar-to-down", "Send Backward (ZIndex - 1)", false) {
                                act = Some("z_down");
                            }
                            if qbtn("copy", "Duplicate GUI Object", false) {
                                act = Some("duplicate");
                            }
                            if qbtn("trash", "Delete GUI Object", true) {
                                act = Some("delete");
                            }
                        });
                    });
            });
        self.gui_gizmo.toolbar_rect = Some(area.response.rect);

        let Some(action) = act else { return };
        let apply_changes = |ed: &mut Editor, label: &str, changes: Vec<(Ref, rbx_dom_weak::Ustr, Option<Variant>, Variant)>| {
            if changes.is_empty() {
                return;
            }
            for &(r, key, _, ref val) in &changes {
                ed.game.doc.set_prop_live(r, key, val.clone());
            }
            ed.game.doc.record_props(label, changes);
        };
        match action {
            "duplicate" => {
                self.ui_action(ctx, "duplicate");
            }
            "delete" => {
                self.ui_action(ctx, "delete");
            }
            "scale_offset" => {
                let mut changes = Vec::new();
                for &r in selected {
                    let Some(t) = self.make_gui_drag_target(r) else { continue };
                    let p_size = Vec2::new(t.parent_size.x.max(1.0), t.parent_size.y.max(1.0));
                    let cur_pos = t.start_pos;
                    let cur_size = t.start_size;
                    let mostly_offset = cur_size.x.offset.abs() > 0 || cur_size.y.offset.abs() > 0
                        || cur_pos.x.offset.abs() > 0 || cur_pos.y.offset.abs() > 0;
                    let (new_pos, new_size) = if mostly_offset {
                        let px = cur_pos.x.scale + cur_pos.x.offset as f32 / p_size.x;
                        let py = cur_pos.y.scale + cur_pos.y.offset as f32 / p_size.y;
                        let sx = cur_size.x.scale + cur_size.x.offset as f32 / p_size.x;
                        let sy = cur_size.y.scale + cur_size.y.offset as f32 / p_size.y;
                        (
                            UDim2::new(UDim::new((px * 1000.0).round() / 1000.0, 0), UDim::new((py * 1000.0).round() / 1000.0, 0)),
                            UDim2::new(UDim::new((sx * 1000.0).round() / 1000.0, 0), UDim::new((sy * 1000.0).round() / 1000.0, 0)),
                        )
                    } else {
                        let px = (cur_pos.x.scale * p_size.x + cur_pos.x.offset as f32).round() as i32;
                        let py = (cur_pos.y.scale * p_size.y + cur_pos.y.offset as f32).round() as i32;
                        let sx = (cur_size.x.scale * p_size.x + cur_size.x.offset as f32).round() as i32;
                        let sy = (cur_size.y.scale * p_size.y + cur_size.y.offset as f32).round() as i32;
                        (
                            UDim2::new(UDim::new(0.0, px), UDim::new(0.0, py)),
                            UDim2::new(UDim::new(0.0, sx), UDim::new(0.0, sy)),
                        )
                    };
                    changes.push((r, ustr("Position"), t.orig_pos, Variant::UDim2(new_pos)));
                    changes.push((r, ustr("Size"), t.orig_size, Variant::UDim2(new_size)));
                }
                apply_changes(self, "Convert GUI Scale/Offset", changes);
            }
            "center" => {
                let mut changes = Vec::new();
                for &r in selected {
                    changes.push((r, ustr("AnchorPoint"), self.game.doc.prop(r, "AnchorPoint"), Variant::Vector2(RbxVec2::new(0.5, 0.5))));
                    changes.push((r, ustr("Position"), self.game.doc.prop(r, "Position"), Variant::UDim2(UDim2::new(UDim::new(0.5, 0), UDim::new(0.5, 0)))));
                }
                apply_changes(self, "Center GUI", changes);
            }
            "fill" => {
                let mut changes = Vec::new();
                for &r in selected {
                    changes.push((r, ustr("AnchorPoint"), self.game.doc.prop(r, "AnchorPoint"), Variant::Vector2(RbxVec2::new(0.0, 0.0))));
                    changes.push((r, ustr("Position"), self.game.doc.prop(r, "Position"), Variant::UDim2(UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))));
                    changes.push((r, ustr("Size"), self.game.doc.prop(r, "Size"), Variant::UDim2(UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0)))));
                }
                apply_changes(self, "Fill Parent GUI", changes);
            }
            "z_up" | "z_down" => {
                let delta = if action == "z_up" { 1 } else { -1 };
                let mut changes = Vec::new();
                for &r in selected {
                    let old = self.game.doc.prop(r, "ZIndex");
                    let cur = match old {
                        Some(Variant::Int32(v)) => v,
                        Some(Variant::Int64(v)) => v as i32,
                        _ => 1,
                    };
                    changes.push((r, ustr("ZIndex"), old, Variant::Int32(cur.saturating_add(delta))));
                }
                apply_changes(self, if delta > 0 { "Bring GUI Forward" } else { "Send GUI Backward" }, changes);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_text_undo_and_redo_do_not_move_the_document_history() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx, None, None, None, crate::app::Harness::test_empty(), false,
        );
        let ed = &mut app.ed;
        let tb = ed.game.doc.insert(
            ed.game.doc.dom.root_ref(),
            rbx_dom_weak::InstanceBuilder::new("TextBox").with_property("Text", "before"),
        );
        ctx.run_ui(Default::default(), |ui| {
            ed.start_inline_text(ui.ctx(), tb, None, false);
            assert!(!ed.action_state("undo").0);
            ed.gui_gizmo.inline_text.as_mut().unwrap().text = "after".into();
            ed.game.doc.set_prop_live(tb, ustr("Text"), Variant::String("after".into()));
            assert!(ed.action_state("undo").0);
            ed.ui_action(ui.ctx(), "undo");
            assert_eq!(ed.game.doc.prop(tb, "Text"), Some(Variant::String("before".into())));
            assert!(ed.action_state("redo").0);
            ed.ui_action(ui.ctx(), "redo");
            assert_eq!(ed.game.doc.prop(tb, "Text"), Some(Variant::String("after".into())));
            ed.finish_inline_text(true);
        }).textures_delta.clear();
        assert_eq!(ed.game.doc.undo().as_deref(), Some("Edit Text"));
        assert_eq!(ed.game.doc.prop(tb, "Text"), Some(Variant::String("before".into())));
    }

    #[test]
    fn udim_delta_preserves_scale_only_and_offset_modes() {
        let s = apply_udim_delta(UDim::new(0.5, 0), 100.0, 400.0);
        assert!((s.scale - 0.75).abs() < 1e-4);
        assert_eq!(s.offset, 0);

        let o = apply_udim_delta(UDim::new(0.0, 50), 25.0, 400.0);
        assert_eq!(o.scale, 0.0);
        assert_eq!(o.offset, 75);

        let m = apply_udim_delta(UDim::new(0.5, 10), -15.0, 400.0);
        assert_eq!(m.scale, 0.5);
        assert_eq!(m.offset, -5);

        // UIScale 2.0 divides offset delta by 2.0 so cursor stays 1:1.
        let scaled = apply_udim_delta_scaled(UDim::new(0.0, 20), 40.0, 400.0, 2.0);
        assert_eq!(scaled.offset, 40);
    }

    #[test]
    fn resize_respects_anchor_point_and_pins_opposite_edge() {
        let start_box = GuiBox { pos: [100.0, 100.0], size: [200.0, 100.0], rot: 0.0, ..Default::default() };
        let parent = Vec2::new(1000.0, 1000.0);

        let (pos, size, px) = compute_gui_resize(
            start_box,
            UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100)),
            UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 100)),
            0.0,
            [0.0, 0.0],
            parent,
            0.0,
            1,
            0,
            Vec2::new(40.0, 0.0),
            false,
            false,
        );
        assert_eq!(pos.x.offset, 100);
        assert_eq!(size.x.offset, 240);
        assert!((px.x - 240.0).abs() < 1e-3);

        let (pos, size, _) = compute_gui_resize(
            start_box,
            UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100)),
            UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 100)),
            0.0,
            [0.0, 0.0],
            parent,
            0.0,
            -1,
            0,
            Vec2::new(-30.0, 0.0),
            false,
            false,
        );
        assert_eq!(pos.x.offset, 70);
        assert_eq!(size.x.offset, 230);

        let (pos, size, _) = compute_gui_resize(
            start_box,
            UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 150)),
            UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 100)),
            0.0,
            [0.5, 0.5],
            parent,
            0.0,
            1,
            0,
            Vec2::new(40.0, 0.0),
            false,
            false,
        );
        assert_eq!(pos.x.offset, 220);
        assert_eq!(size.x.offset, 240);

        let (pos, size, _) = compute_gui_resize(
            start_box,
            UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 150)),
            UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 100)),
            0.0,
            [0.5, 0.5],
            parent,
            0.0,
            1,
            0,
            Vec2::new(20.0, 0.0),
            false,
            true,
        );
        assert_eq!(pos.x.offset, 200);
        assert_eq!(size.x.offset, 240);
    }

    #[test]
    fn resize_locks_aspect_ratio_on_shift_corner_drag() {
        let start_box = GuiBox { pos: [0.0, 0.0], size: [200.0, 100.0], rot: 0.0, ..Default::default() };
        let (_, size, px) = compute_gui_resize(
            start_box,
            UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)),
            UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 100)),
            0.0,
            [0.0, 0.0],
            Vec2::new(1000.0, 1000.0),
            0.0,
            1,
            1,
            Vec2::new(100.0, 10.0),
            true,
            false,
        );
        assert_eq!(size.x.offset, 300);
        assert_eq!(size.y.offset, 150);
        assert!((px.x / px.y - 2.0).abs() < 1e-3);
    }

    #[test]
    fn resize_handles_rotated_gui_object() {
        let start_box = GuiBox { pos: [100.0, 100.0], size: [200.0, 100.0], rot: 90.0, ..Default::default() };
        let (pos, size, px) = compute_gui_resize(
            start_box,
            UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 150)),
            UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 100)),
            90.0,
            [0.5, 0.5],
            Vec2::new(1000.0, 1000.0),
            0.0,
            1,
            0,
            Vec2::new(0.0, 40.0),
            false,
            false,
        );
        assert_eq!(size.x.offset, 240);
        assert_eq!(size.y.offset, 100);
        assert!((px.x - 240.0).abs() < 1e-3);
        assert_eq!(pos.x.offset, 200);
        assert_eq!(pos.y.offset, 170);
    }

    #[test]
    fn find_best_snap_picks_nearest_target_within_threshold() {
        let targets = [(0.0, 0.0, 500.0), (250.0, 0.0, 500.0), (500.0, 0.0, 500.0)];
        let hit = find_best_snap(&[197.0, 247.0, 297.0], &targets, 5.0);
        let (diff, gx, _, _) = hit.expect("should snap to center");
        assert!((diff - 3.0).abs() < 1e-4);
        assert!((gx - 250.0).abs() < 1e-4);
        assert!(find_best_snap(&[100.0, 150.0, 200.0], &targets, 5.0).is_none());
    }

    #[test]
    fn rotation_magnetically_snaps_near_90_degree_multiples() {
        // Free rotation near 0, 90, 180, -90 snaps cleanly to exact multiples of 90.
        assert_eq!(snap_gui_rotation(87.2, false, 15.0, false, false), (90.0, true));
        assert_eq!(snap_gui_rotation(93.8, false, 15.0, false, false), (90.0, true));
        assert_eq!(snap_gui_rotation(-2.5, false, 15.0, false, false), (0.0, true));
        assert_eq!(snap_gui_rotation(-88.0, false, 15.0, false, false), (-90.0, true));
        assert_eq!(snap_gui_rotation(177.0, false, 15.0, false, false), (180.0, true));
        // Away from 90 multiples during free rotation -> stays free.
        assert_eq!(snap_gui_rotation(42.3, false, 15.0, false, false), (42.3, false));
        // Shift with snap_rotate=false snaps to 15° steps.
        assert_eq!(snap_gui_rotation(42.3, false, 15.0, true, false), (45.0, false));
        // Shift with snap_rotate=true bypasses snap cleanly.
        assert_eq!(snap_gui_rotation(88.5, true, 15.0, true, false), (88.5, false));
        // Ctrl (free=true) bypasses ALL snapping, including magnetic 90° snap.
        assert_eq!(snap_gui_rotation(88.5, false, 15.0, false, true), (88.5, false));
        assert_eq!(snap_gui_rotation(88.5, true, 15.0, false, true), (88.5, false));
        // With snap_rotate=true and odd increment (e.g. 20°), still magnetically snaps to 90°.
        assert_eq!(snap_gui_rotation(87.0, true, 20.0, false, false), (90.0, true));
    }

    #[test]
    fn anchor_compensation_keeps_visual_box_stationary() {
        let start_box = GuiBox { pos: [100.0, 50.0], size: [200.0, 100.0], rot: 0.0, ..Default::default() };
        let (ap, pos) = compute_anchor_compensation(
            start_box,
            UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 50)),
            [0.0, 0.0],
            [0.5, 0.5],
            0.0,
            Vec2::new(1000.0, 1000.0),
            1.0,
        );
        assert_eq!(ap, [0.5, 0.5]);
        assert_eq!(pos.x.offset, 200);
        assert_eq!(pos.y.offset, 100);
    }

    #[test]
    fn equal_gap_snaps_centered_between_two_siblings() {
        let sibs = [
            Rect::from_min_size(Pos2::new(0.0, 50.0), Vec2::new(100.0, 40.0)),
            Rect::from_min_size(Pos2::new(300.0, 50.0), Vec2::new(100.0, 40.0)),
        ];
        // Exact center for width 100 between x=100 and x=300 is x=150 (gaps 50 & 50).
        // Place at x=152 (off by 2px -> within 5px threshold).
        let moved = Rect::from_min_size(Pos2::new(152.0, 50.0), Vec2::new(100.0, 40.0));
        let (dx, rulers) = find_equal_gap_x(moved, &sibs, 5.0).expect("should detect equal gap");
        assert!((dx - (-2.0)).abs() < 1e-3);
        assert_eq!(rulers.len(), 2);
        assert_eq!(rulers[0].label, "50");
    }

    #[test]
    fn canvas_mapper_aligns_gizmo_with_device_emulator_safe_area_insets() {
        use rustudio_core::devices::Orientation;

        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx, None, None, None, crate::app::Harness::test_empty(), false,
        );
        let ed = &mut app.ed;
        ed.harness.no_plugins = false;
        ed.clean_view = false;
        ed.sync_native_builtins();
        let sg = ed.game.doc.find_child(ed.game.doc.dom.root_ref(), "StarterGui")
            .unwrap_or_else(|| ed.game.doc.insert(
                ed.game.doc.dom.root_ref(),
                rbx_dom_weak::InstanceBuilder::new("StarterGui"),
            ));
        let screen_gui = ed.game.doc.insert(sg, rbx_dom_weak::InstanceBuilder::new("ScreenGui"));
        let frame = ed.game.doc.insert(
            screen_gui,
            rbx_dom_weak::InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, 20), UDim::new(0.0, 10)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 120), UDim::new(0.0, 80))),
        );
        ed.game.doc.selection = vec![frame];
        ed.device_sim.shown = true;
        ed.device_sim.select(Some("iphone_16"));

        let panel = Rect::from_min_size(Pos2::new(0.0, 0.0), Vec2::new(1280.0, 720.0));

        // 1) Landscape: Dynamic Island is on the left (`safe.left > 0`).
        ed.device_sim.orientation = Orientation::Landscape;
        let dev_land = ed.device_sim.view(panel, 1.0).expect("iPhone 16 landscape view");
        assert!(dev_land.safe.left > 0.0, "iPhone 16 landscape must have left safe-area inset");
        ed.game.device = Some(dev_land.clone());
        ed.game.gui.device = Some(rustudio_engine::gui::DeviceFrame {
            screen: dev_land.screen_rect_dev(),
            scale: dev_land.k,
        });
        ed.game.gui.pointer_map = Some(dev_land.pointer_transform());
        let gb = GuiBox { pos: [20.0, 10.0], size: [120.0, 80.0], rot: 0.0, ..Default::default() };
        ed.game.gui.layout.insert(frame, gb);

        let mapper = CanvasMapper::from_editor(ed, dev_land.screen_win);
        let expected_tl = dev_land.to_window(dev_land.safe_rect_dev().min + Vec2::new(20.0, 10.0));
        let actual_tl = mapper.to_screen(Pos2::new(20.0, 10.0));
        assert!(
            (actual_tl - expected_tl).length() < 1e-3,
            "landscape gizmo top-left {actual_tl:?} must match rendered safe-area pos {expected_tl:?}"
        );
        assert!(
            (mapper.to_canvas(actual_tl) - Pos2::new(20.0, 10.0)).length() < 1e-3,
            "to_canvas must round-trip back to canvas coordinates"
        );
        let center_rendered = dev_land.to_window(dev_land.safe_rect_dev().min + Vec2::new(80.0, 50.0));
        let shifted_into_notch = dev_land.to_window(Pos2::new(20.0 + 5.0, 50.0));
        assert!(
            ed.gui_gizmo_wants_pointer(dev_land.screen_win, center_rendered),
            "pointer over rendered Frame must hit gizmo"
        );
        assert!(
            !ed.gui_gizmo_wants_pointer(dev_land.screen_win, shifted_into_notch),
            "pointer in notch/left-shifted region must NOT hit gizmo"
        );

        // 2) Portrait: Dynamic Island is at the top (`safe.top > 0`).
        ed.device_sim.orientation = Orientation::Portrait;
        let dev_port = ed.device_sim.view(panel, 1.0).expect("iPhone 16 portrait view");
        assert!(dev_port.safe.top > 0.0, "iPhone 16 portrait must have top safe-area inset");
        ed.game.device = Some(dev_port.clone());
        ed.game.gui.device = Some(rustudio_engine::gui::DeviceFrame {
            screen: dev_port.screen_rect_dev(),
            scale: dev_port.k,
        });
        ed.game.gui.pointer_map = Some(dev_port.pointer_transform());

        let mapper_p = CanvasMapper::from_editor(ed, dev_port.screen_win);
        let expected_tl_p = dev_port.to_window(dev_port.safe_rect_dev().min + Vec2::new(20.0, 10.0));
        let actual_tl_p = mapper_p.to_screen(Pos2::new(20.0, 10.0));
        assert!(
            (actual_tl_p - expected_tl_p).length() < 1e-3,
            "portrait gizmo top-left {actual_tl_p:?} must match rendered safe-area pos {expected_tl_p:?}"
        );
    }
}
