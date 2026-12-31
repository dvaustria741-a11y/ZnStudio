//! Touch-friendly floating `Cut | Copy | Paste | Select All` callout menu and
//! stationary long-press handler for focused `TextEdit` widgets (and other
//! `RustudioFocusedTextSnapshot` owners) on Android and non-iOS touch screens.
//!
//! On native iOS, Apple's `UITextInteraction` renders the system callout menu,
//! so this module stays inactive unless native iOS text selection is disabled.

use eframe::egui;
use eframe::egui::widgets::text_edit::{
    RUSTUDIO_FOCUSED_TEXT_SNAPSHOT_KEY, RUSTUDIO_NATIVE_TEXT_CMDS_KEY, RustudioFocusedTextSnapshot,
    RustudioNativeTextCommand,
};
use eframe::egui::{Color32, Pos2, Rect, RichText, Stroke, TouchId, TouchPhase, Vec2};
use rustudio_core::time::Instant;
use rustudio_engine::theme;

/// Global-coordinate rect of the currently rendered floating text action bar.
pub const TOUCH_TEXT_MENU_RECT_KEY: &str = "rustudio_touch_text_menu_rect";
/// Frame number when `TOUCH_TEXT_MENU_RECT_KEY` was last rendered.
pub const TOUCH_TEXT_MENU_FRAME_KEY: &str = "rustudio_touch_text_menu_frame";
/// `egui::Id` of the focused text widget that owns the current floating bar.
pub const TOUCH_TEXT_MENU_OWNER_KEY: &str = "rustudio_touch_text_menu_owner";
/// `(owner_id, until_frame)` keeping focus alive across a floating-bar action
/// (press, click, and the next frame's event delivery).
pub const TOUCH_TEXT_KEEP_FOCUS_KEY: &str = "rustudio_touch_text_keep_focus";

const TOUCH_TEXT_SUPPRESS_KEY: &str = "rustudio_touch_text_menu_suppress";
const TOUCH_TEXT_STATE_KEY: &str = "rustudio_touch_text_menu_state";
const TOUCH_TEXT_PENDING_ACTION_KEY: &str = "rustudio_touch_text_pending_action";

const TOUCH_SEL_HANDLES_KEY: &str = "rustudio_touch_sel_handles";
const TOUCH_SEL_HANDLES_FRAME_KEY: &str = "rustudio_touch_sel_handles_frame";
const TOUCH_SEL_HANDLES_OWNER_KEY: &str = "rustudio_touch_sel_handles_owner";

/// Stationary long-press threshold in seconds — intentionally slightly shorter
/// than `TouchScroll`'s `HOLD_PASS_S` (0.36 s) so holding down on already-
/// selected text opens the callout bar *before* `TouchScroll` flushes its
/// buffered `PointerButton { pressed: true }` and collapses the selection.
const LONG_PRESS_SECS: f32 = 0.34;
const LONG_PRESS_MAX_DRIFT_DP: f32 = 12.0;

#[derive(Clone, Debug)]
enum PendingTouchTextAction {
    Copy,
    Cut,
    Paste(String),
    SelectAll {
        widget_id_raw: u64,
        total_chars: usize,
    },
}

#[derive(Clone, Default)]
struct MenuUiState {
    /// Widget whose bar was explicitly opened by a long-press (or kept open
    /// after tapping `Select All`), even when caret-only.
    force_open_widget: Option<egui::Id>,
    /// Screen-space anchor of the most recent long-press.
    force_anchor: Option<Pos2>,
    /// Selection `(widget_id, sel_start, sel_end)` for which the user already
    /// dismissed the auto-shown bar (e.g. after tapping `Copy` or pressing Esc).
    dismissed_selection: Option<(egui::Id, usize, usize)>,
    /// Measured pill size `(btn_mask, size)` from the previous frame for accurate
    /// horizontal clamping without jumping when the visible buttons change.
    last_pill_size: Option<(u8, Vec2)>,
    /// Brief non-interactive `"Copied"` confirmation chip `(pos, until_time_s)`.
    copied_toast: Option<(Pos2, f64)>,
}

struct ActiveHold {
    touch_id: TouchId,
    start_pos: Pos2,
    cur_pos: Pos2,
    started_at: Instant,
    widget_id: egui::Id,
    fired: bool,
}

/// Stateful per-app touch long-press detector driven from `raw_input_hook`.
#[derive(Default)]
pub struct TouchTextMenuController {
    hold: Option<ActiveHold>,
}

/// Suppresses the generic touch text action bar for `widget_id` on the current
/// frame (used by editors that already render their own custom touch clipboard
/// bar, such as the Script Editor and AI Assistant).
pub fn suppress_for(ctx: &egui::Context, widget_id: egui::Id) {
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| {
        d.insert_temp(egui::Id::new(TOUCH_TEXT_SUPPRESS_KEY), (widget_id, frame));
    });
}

fn is_suppressed(ctx: &egui::Context, widget_id: egui::Id, frame_nr: u64) -> bool {
    ctx.data(|d| {
        d.get_temp::<(egui::Id, u64)>(egui::Id::new(TOUCH_TEXT_SUPPRESS_KEY))
            .is_some_and(|(id, f)| id == widget_id && frame_nr.saturating_sub(f) <= 1)
    })
}

/// Returns `true` when the touch text callout bar should be active on this
/// platform and input mode.
pub fn is_enabled(ctx: &egui::Context) -> bool {
    let native_ios = cfg!(target_os = "ios")
        && ctx.data(|d| {
            d.get_temp::<bool>(egui::Id::new("rustudio_ios_native_sel_enabled"))
                .unwrap_or(true)
        });
    if native_ios || crate::virtual_mouse::is_physical_mouse_active() {
        return false;
    }
    cfg!(target_os = "android")
        || rustudio_core::rustudio_settings::touch_device()
        || ctx.input(|i| i.has_touch_screen())
}

/// Returns `true` if `pos` hits the currently visible floating text action bar
/// (used by `TouchScroll` to avoid intercepting taps on the bar).
pub fn menu_rect_contains(ctx: &egui::Context, pos: Pos2) -> bool {
    let cur = ctx.cumulative_frame_nr();
    ctx.data(|d| {
        let f = d
            .get_temp::<u64>(egui::Id::new(TOUCH_TEXT_MENU_FRAME_KEY))
            .unwrap_or(0);
        if cur.saturating_sub(f) <= 2 {
            d.get_temp::<Rect>(egui::Id::new(TOUCH_TEXT_MENU_RECT_KEY))
                .is_some_and(|r| r.contains(pos))
        } else {
            false
        }
    })
}

/// Returns `true` when `widget_id` has an active focus-hold window from a
/// recent floating-bar button click or long-press.
pub fn keep_focus_active(ctx: &egui::Context, widget_id: egui::Id) -> bool {
    let cur = ctx.cumulative_frame_nr();
    ctx.data(|d| {
        d.get_temp::<(egui::Id, u64)>(egui::Id::new(TOUCH_TEXT_KEEP_FOCUS_KEY))
            .is_some_and(|(owner, until)| owner == widget_id && cur <= until)
    })
}

/// Returns `true` when `pos` (in global egui points) lands on a touch text
/// overlay owned by `widget_id` (either its floating `Cut | Copy | Paste | Select All`
/// bar or one of its draggable blue teardrop selection handles), or when a
/// handle drag / floating-bar action is actively holding focus for `widget_id`.
///
/// Inline editors like Properties (`text_cell_on`) and Explorer rename call this
/// so tapping a selection handle or floating bar button never counts as an
/// outside click that closes the edit cell.
pub fn overlay_owns_pointer(ctx: &egui::Context, widget_id: egui::Id, pos: Option<Pos2>) -> bool {
    let cur = ctx.cumulative_frame_nr();
    if keep_focus_active(ctx, widget_id) {
        return true;
    }
    let dragging_handle = ctx.data(|d| {
        d.get_temp::<(bool, usize)>(widget_id.with("rustudio_sel_handle_drag"))
            .is_some()
    }) && ctx.input(|i| i.pointer.primary_down());
    if dragging_handle {
        return true;
    }
    let Some(p) = pos else {
        return false;
    };
    ctx.data(|d| {
        let mf = d
            .get_temp::<u64>(egui::Id::new(TOUCH_TEXT_MENU_FRAME_KEY))
            .unwrap_or(0);
        let m_owner = d.get_temp::<egui::Id>(egui::Id::new(TOUCH_TEXT_MENU_OWNER_KEY));
        if m_owner == Some(widget_id)
            && cur.saturating_sub(mf) <= 2
            && d.get_temp::<Rect>(egui::Id::new(TOUCH_TEXT_MENU_RECT_KEY))
                .is_some_and(|r| r.contains(p))
        {
            return true;
        }
        let hf = d
            .get_temp::<u64>(egui::Id::new(TOUCH_SEL_HANDLES_FRAME_KEY))
            .unwrap_or(0);
        let h_owner = d.get_temp::<egui::Id>(egui::Id::new(TOUCH_SEL_HANDLES_OWNER_KEY));
        if h_owner == Some(widget_id)
            && cur.saturating_sub(hf) <= 2
            && d.get_temp::<Vec<Rect>>(egui::Id::new(TOUCH_SEL_HANDLES_KEY))
                .is_some_and(|rs| rs.iter().any(|r| r.contains(p)))
        {
            return true;
        }
        false
    })
}

fn set_keep_focus(ctx: &egui::Context, widget_id: egui::Id, until_frame: u64) {
    ctx.data_mut(|d| {
        d.insert_temp(
            egui::Id::new(TOUCH_TEXT_KEEP_FOCUS_KEY),
            (widget_id, until_frame),
        );
    });
}

fn queue_action(ctx: &egui::Context, action: PendingTouchTextAction) {
    ctx.data_mut(|d| {
        d.insert_temp(egui::Id::new(TOUCH_TEXT_PENDING_ACTION_KEY), action);
    });
}

fn push_native_text_cmd(ctx: &egui::Context, cmd: RustudioNativeTextCommand) {
    let key = egui::Id::new(RUSTUDIO_NATIVE_TEXT_CMDS_KEY);
    ctx.data_mut(|d| {
        let mut cmds = d
            .get_temp::<Vec<RustudioNativeTextCommand>>(key)
            .unwrap_or_default();
        cmds.push(cmd);
        d.insert_temp(key, cmds);
    });
}

fn active_snapshot(
    ctx: &egui::Context,
    max_frame_age: u64,
) -> Option<RustudioFocusedTextSnapshot> {
    let cur = ctx.cumulative_frame_nr();
    let focused = ctx.memory(|m| m.focused());
    ctx.data(|d| {
        d.get_temp::<RustudioFocusedTextSnapshot>(egui::Id::new(RUSTUDIO_FOCUSED_TEXT_SNAPSHOT_KEY))
    })
    .filter(|s| {
        cur.saturating_sub(s.frame) <= max_frame_age
            && (!s.requires_egui_focus || focused == Some(s.widget_id))
            && !is_suppressed(ctx, s.widget_id, cur)
    })
}

fn sel_handles_contain(ctx: &egui::Context, pos: Pos2) -> bool {
    let cur = ctx.cumulative_frame_nr();
    ctx.data(|d| {
        let f = d
            .get_temp::<u64>(egui::Id::new(TOUCH_SEL_HANDLES_FRAME_KEY))
            .unwrap_or(0);
        if cur.saturating_sub(f) <= 2 {
            d.get_temp::<Vec<Rect>>(egui::Id::new(TOUCH_SEL_HANDLES_KEY))
                .is_some_and(|rs| rs.iter().any(|r| r.contains(pos)))
        } else {
            false
        }
    })
}

fn layer_above_snapshot_at(ctx: &egui::Context, snap: &RustudioFocusedTextSnapshot, pos: Pos2) -> bool {
    let Some(hit_layer) = ctx.layer_id_at(pos) else {
        return false;
    };
    if hit_layer == snap.layer_id {
        return false;
    }
    ctx.memory(|m| {
        let mut seen_snap = false;
        for layer in m.layer_ids() {
            if layer == snap.layer_id {
                seen_snap = true;
                continue;
            }
            if seen_snap && layer == hit_layer {
                return true;
            }
        }
        false
    })
}

/// Converts a UTF-16 offset within `snap.text` to a char offset within `snap.text`.
fn utf16_to_local_char(text: &str, target_utf16: u32) -> usize {
    let mut u16_acc: u32 = 0;
    for (ci, ch) in text.chars().enumerate() {
        if u16_acc >= target_utf16 {
            return ci;
        }
        u16_acc = u16_acc.saturating_add(ch.len_utf16() as u32);
    }
    text.chars().count()
}

/// Finds the nearest local character index inside `snap.text` for a screen-space `pos`.
fn local_char_index_at_pos(snap: &RustudioFocusedTextSnapshot, pos: Pos2) -> Option<usize> {
    if snap.rows.is_empty() {
        return None;
    }
    let row = snap
        .rows
        .iter()
        .min_by(|a, b| {
            let da = if pos.y < a.rect.min.y {
                a.rect.min.y - pos.y
            } else if pos.y > a.rect.max.y {
                pos.y - a.rect.max.y
            } else {
                0.0
            };
            let db = if pos.y < b.rect.min.y {
                b.rect.min.y - pos.y
            } else if pos.y > b.rect.max.y {
                pos.y - b.rect.max.y
            } else {
                0.0
            };
            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
        })?;
    if row.x_offsets.is_empty() {
        return Some(utf16_to_local_char(&snap.text, row.start_utf16));
    }
    let mut best_i = 0usize;
    let mut best_dist = f32::INFINITY;
    for (i, &x) in row.x_offsets.iter().enumerate() {
        let d = (x - pos.x).abs();
        if d < best_dist {
            best_dist = d;
            best_i = i;
        }
    }
    let utf16 = row
        .start_utf16
        .saturating_add(best_i as u32)
        .min(row.end_utf16);
    Some(utf16_to_local_char(&snap.text, utf16))
}

/// Returns a sensible `(lo, hi)` char range around `char_idx` for a long-press
/// word selection.
fn word_range_at(text: &str, char_idx: usize) -> Option<(usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let idx = char_idx.min(chars.len().saturating_sub(1));
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    if is_word(chars[idx]) {
        let mut lo = idx;
        while lo > 0 && is_word(chars[lo - 1]) {
            lo -= 1;
        }
        let mut hi = idx + 1;
        while hi < chars.len() && is_word(chars[hi]) {
            hi += 1;
        }
        return Some((lo, hi));
    }
    if !chars[idx].is_whitespace() {
        let mut lo = idx;
        while lo > 0 && !chars[lo - 1].is_whitespace() && !is_word(chars[lo - 1]) {
            lo -= 1;
        }
        let mut hi = idx + 1;
        while hi < chars.len() && !chars[hi].is_whitespace() && !is_word(chars[hi]) {
            hi += 1;
        }
        return Some((lo, hi));
    }
    None
}

/// Extracts the currently selected slice from `snap.text` if the entire
/// selection lies inside `snap`'s visible text window.
fn selected_text_in_window(snap: &RustudioFocusedTextSnapshot) -> Option<String> {
    if snap.sel_start_char >= snap.sel_end_char {
        return None;
    }
    let win_len = snap.text.chars().count();
    let win_end = snap.window_base_char + win_len;
    if snap.sel_start_char < snap.window_base_char || snap.sel_end_char > win_end {
        return None;
    }
    let lo = snap.sel_start_char - snap.window_base_char;
    let hi = snap.sel_end_char - snap.window_base_char;
    let start_b = snap
        .text
        .char_indices()
        .nth(lo)
        .map(|(b, _)| b)
        .unwrap_or(snap.text.len());
    let end_b = snap
        .text
        .char_indices()
        .nth(hi)
        .map(|(b, _)| b)
        .unwrap_or(snap.text.len());
    (start_b < end_b).then(|| snap.text[start_b..end_b].to_string())
}

/// Computes the screen-space bounding rectangle of the active selection range
/// within `snap`, clamped to `snap.field_rect`.
fn selection_rect_for_snapshot(snap: &RustudioFocusedTextSnapshot) -> Option<Rect> {
    if snap.rows.is_empty() {
        return None;
    }
    let sel_s = snap.sel_start_utf16;
    let sel_e = snap.sel_end_utf16;
    let mut bounds: Option<Rect> = None;
    for row in &snap.rows {
        if sel_s == sel_e {
            if sel_s >= row.start_utf16 && sel_s <= row.end_utf16 {
                let idx = (sel_s - row.start_utf16) as usize;
                let x = row
                    .x_offsets
                    .get(idx)
                    .copied()
                    .unwrap_or(row.rect.min.x);
                bounds = Some(Rect::from_min_max(
                    Pos2::new(x, row.rect.min.y),
                    Pos2::new(x, row.rect.max.y),
                ));
                break;
            }
        } else if row.end_utf16 >= sel_s && row.start_utf16 <= sel_e {
            let lo = sel_s.max(row.start_utf16) - row.start_utf16;
            let hi = sel_e.min(row.end_utf16) - row.start_utf16;
            let x0 = row
                .x_offsets
                .get(lo as usize)
                .copied()
                .unwrap_or(row.rect.min.x);
            let x1 = row
                .x_offsets
                .get(hi as usize)
                .copied()
                .unwrap_or(row.rect.max.x);
            let r = Rect::from_min_max(
                Pos2::new(x0.min(x1), row.rect.min.y),
                Pos2::new(x0.max(x1), row.rect.max.y),
            );
            bounds = Some(match bounds {
                Some(acc) => acc.union(r),
                None => r,
            });
        }
    }
    bounds.map(|r| {
        if snap.field_rect.is_positive() {
            let clamped = r.intersect(snap.field_rect.expand(4.0));
            if clamped.is_positive() || (clamped.width() >= 0.0 && clamped.height() > 0.0) {
                clamped
            } else {
                snap.field_rect
            }
        } else {
            r
        }
    })
}

impl TouchTextMenuController {
    /// Runs from `RustudioApp::raw_input_hook` *before* `TouchScroll::process`
    /// to:
    /// 1. Deliver any queued floating-bar action (`Copy` / `Cut` / `Paste` /
    ///    `SelectAll`) into `raw.events` / `RUSTUDIO_NATIVE_TEXT_CMDS_KEY`.
    /// 2. Detect stationary touch long-presses inside the focused text widget
    ///    and open the floating callout bar *without* collapsing an existing
    ///    selection.
    pub fn pre_input_hook(
        &mut self,
        ctx: &egui::Context,
        raw: &mut egui::RawInput,
        touch_scroll: Option<&mut crate::touch_scroll::TouchScroll>,
    ) {
        self.pre_input_hook_at(ctx, raw, touch_scroll, Instant::now());
    }

    pub(crate) fn pre_input_hook_at(
        &mut self,
        ctx: &egui::Context,
        raw: &mut egui::RawInput,
        mut touch_scroll: Option<&mut crate::touch_scroll::TouchScroll>,
        now: Instant,
    ) {
        // 1. Drain any pending action triggered by tapping the floating pill last frame.
        if let Some(action) = ctx.data_mut(|d| {
            let key = egui::Id::new(TOUCH_TEXT_PENDING_ACTION_KEY);
            let a = d.get_temp::<PendingTouchTextAction>(key);
            if a.is_some() {
                d.remove::<PendingTouchTextAction>(key);
            }
            a
        }) {
            match action {
                PendingTouchTextAction::Copy => {
                    raw.events.push(egui::Event::Copy);
                }
                PendingTouchTextAction::Cut => {
                    raw.events.push(egui::Event::Cut);
                }
                PendingTouchTextAction::Paste(text) => {
                    if !text.is_empty() {
                        raw.events.push(egui::Event::Paste(text));
                    }
                }
                PendingTouchTextAction::SelectAll {
                    widget_id_raw,
                    total_chars,
                } => {
                    push_native_text_cmd(
                        ctx,
                        RustudioNativeTextCommand::SetSelection {
                            widget_id_raw,
                            start_char: 0,
                            end_char: total_chars,
                        },
                    );
                }
            }
        }

        let has_touch_ev = raw
            .events
            .iter()
            .any(|e| matches!(e, egui::Event::Touch { .. }));
        if !has_touch_ev && !is_enabled(ctx) {
            self.hold = None;
            return;
        }
        let native_ios = cfg!(target_os = "ios")
            && ctx.data(|d| {
                d.get_temp::<bool>(egui::Id::new("rustudio_ios_native_sel_enabled"))
                    .unwrap_or(true)
            });
        if native_ios || crate::virtual_mouse::is_physical_mouse_active() {
            self.hold = None;
            return;
        }

        let snap = active_snapshot(ctx, 2);
        let Some(snap) = snap else {
            self.hold = None;
            return;
        };

        // If focus switched away from the held widget, cancel the pending hold.
        if self
            .hold
            .as_ref()
            .is_some_and(|h| h.widget_id != snap.widget_id)
        {
            self.hold = None;
        }

        let mut suppress_primary_pointer_events = self.hold.as_ref().is_some_and(|h| h.fired);

        for ev in &raw.events {
            let egui::Event::Touch { id, phase, pos, .. } = *ev else {
                continue;
            };
            match phase {
                TouchPhase::Start => {
                    if self.hold.is_none() {
                        if snap.field_rect.expand(4.0).contains(pos)
                            && !sel_handles_contain(ctx, pos)
                            && !menu_rect_contains(ctx, pos)
                            && !layer_above_snapshot_at(ctx, &snap, pos)
                        {
                            self.hold = Some(ActiveHold {
                                touch_id: id,
                                start_pos: pos,
                                cur_pos: pos,
                                started_at: now,
                                widget_id: snap.widget_id,
                                fired: false,
                            });
                        }
                    } else if self.hold.as_ref().is_some_and(|h| h.touch_id != id) {
                        // Second finger down (pinch/multi-touch): abort hold.
                        self.hold = None;
                    }
                }
                TouchPhase::Move => {
                    if let Some(h) = self.hold.as_mut().filter(|h| h.touch_id == id) {
                        h.cur_pos = pos;
                        if !h.fired && pos.distance(h.start_pos) > LONG_PRESS_MAX_DRIFT_DP {
                            self.hold = None;
                        }
                    }
                }
                TouchPhase::End | TouchPhase::Cancel => {
                    if let Some(h) = self.hold.as_ref().filter(|h| h.touch_id == id) {
                        if h.fired {
                            suppress_primary_pointer_events = true;
                        }
                        self.hold = None;
                    }
                }
            }
        }

        if let Some(h) = self.hold.as_mut() {
            if !h.fired {
                let elapsed = now.saturating_duration_since(h.started_at).as_secs_f32();
                if elapsed >= LONG_PRESS_SECS {
                    h.fired = true;
                    suppress_primary_pointer_events = true;
                    if let Some(ts) = touch_scroll.as_deref_mut() {
                        ts.cancel_pending_press();
                    }
                    crate::android_bridge::haptic(crate::android_bridge::HapticKind::Click);
                    let cur_frame = ctx.cumulative_frame_nr();
                    set_keep_focus(ctx, snap.widget_id, cur_frame + 3);

                    // If nothing is selected yet, select the word under the finger
                    // (standard Android/iOS long-press behavior). If text is already
                    // selected (e.g. a Properties cell), preserve the existing
                    // selection so the user can immediately tap Copy or Cut.
                    if snap.sel_start_char == snap.sel_end_char
                        && !snap.text.is_empty()
                        && !snap.password
                    {
                        if let Some(local_idx) = local_char_index_at_pos(&snap, h.start_pos) {
                            if let Some((lo, hi)) = word_range_at(&snap.text, local_idx) {
                                push_native_text_cmd(
                                    ctx,
                                    RustudioNativeTextCommand::SetSelection {
                                        widget_id_raw: snap.widget_id.value(),
                                        start_char: snap.window_base_char + lo,
                                        end_char: snap.window_base_char + hi,
                                    },
                                );
                            }
                        }
                    }

                    // Force-open the floating bar at the long-press anchor.
                    let st_key = egui::Id::new(TOUCH_TEXT_STATE_KEY);
                    ctx.data_mut(|d| {
                        let mut st = d.get_temp::<MenuUiState>(st_key).unwrap_or_default();
                        st.force_open_widget = Some(snap.widget_id);
                        st.force_anchor = Some(h.start_pos);
                        st.dismissed_selection = None;
                        d.insert_temp(st_key, st);
                    });
                    ctx.request_repaint();
                } else {
                    ctx.request_repaint_after(std::time::Duration::from_millis(32));
                }
            }
        }

        if suppress_primary_pointer_events {
            raw.events.retain(|ev| {
                !matches!(
                    ev,
                    egui::Event::PointerButton {
                        button: egui::PointerButton::Primary,
                        ..
                    }
                )
            });
        }
    }
}

/// Computes the screen-space top-left position for the floating Cut/Copy/Paste
/// pill so it stays strictly inside the safe screen bounds above the soft
/// keyboard, clearing selection teardrop handles above or below `sel_rect`.
fn compute_menu_pos(
    sel_rect: Rect,
    anchor_x: f32,
    screen: Rect,
    insets: [f32; 4],
    ime_h: f32,
    est_w: f32,
    est_h: f32,
) -> Pos2 {
    let safe_left = screen.min.x + insets[0].max(8.0);
    let safe_right = (screen.max.x - insets[2].max(8.0)).max(safe_left + 1.0);
    let safe_top = screen.min.y + insets[1].max(6.0);
    let bottom_inset = if ime_h > 0.0 {
        ime_h + 8.0
    } else {
        insets[3].max(8.0)
    };
    let usable_bottom = (screen.max.y - bottom_inset).max(safe_top + est_h.max(36.0) + 4.0);
    let max_y = (usable_bottom - est_h).max(safe_top);

    // Leave clearance above/below the selection for the teardrop handle knobs (~24dp).
    let above_y = sel_rect.min.y - 24.0 - est_h;
    let below_y = sel_rect.max.y + 24.0;
    let y = if above_y >= safe_top && above_y <= max_y {
        above_y
    } else if below_y >= safe_top && below_y <= max_y {
        below_y
    } else {
        let space_above = (sel_rect.min.y - safe_top).max(0.0);
        let space_below = (usable_bottom - sel_rect.max.y).max(0.0);
        if space_above >= space_below {
            above_y.clamp(safe_top, max_y)
        } else {
            below_y.clamp(safe_top, max_y)
        }
    };
    let max_x = (safe_right - est_w).max(safe_left);
    let x = (anchor_x - est_w * 0.5).clamp(safe_left, max_x);
    Pos2::new(x, y)
}

/// Renders the floating `Cut | Copy | Paste | Select All` callout bar for the
/// currently focused touch text widget (and any brief `"Copied"` toast).
///
/// Called near the end of each frame (inside `finish_mobile_ime_and_clipboard`)
/// so every `TextEdit` across Properties, Explorer, Start Page, Settings,
/// Modals, and Output gets touch copy/paste automatically.
pub fn show(ctx: &egui::Context) {
    let st_key = egui::Id::new(TOUCH_TEXT_STATE_KEY);
    let mut st = ctx
        .data(|d| d.get_temp::<MenuUiState>(st_key))
        .unwrap_or_default();
    let now = ctx.input(|i| i.time);

    // Paint brief non-interactive "Copied" chip if active.
    if let Some((toast_pos, until)) = st.copied_toast {
        if now < until {
            let lift = ctx
                .data(|d| d.get_temp::<f32>(egui::Id::new("ios_keyboard_lift")))
                .unwrap_or(0.0);
            egui::Area::new(egui::Id::new("rustudio_touch_text_copied_toast"))
                .order(egui::Order::Tooltip)
                .interactable(false)
                .pivot(egui::Align2::CENTER_CENTER)
                .fixed_pos(Pos2::new(toast_pos.x, toast_pos.y + lift))
                .show(ctx, |ui| {
                    egui::Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(24, 27, 34, 240))
                        .stroke(Stroke::new(1.0, theme::success()))
                        .corner_radius(8.0)
                        .inner_margin(egui::Margin::symmetric(10, 4))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new("Copied")
                                    .size(12.0)
                                    .strong()
                                    .color(theme::success()),
                            );
                        });
                });
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        } else {
            st.copied_toast = None;
        }
    }

    if !is_enabled(ctx) {
        clear_menu_rect(ctx);
        ctx.data_mut(|d| d.insert_temp(st_key, st));
        return;
    }

    let frame_nr = ctx.cumulative_frame_nr();
    let Some(snap) = active_snapshot(ctx, 0) else {
        // Inline controls reuse the same ID and range when reopened. A Copy
        // dismissal only belongs to the previous focus session.
        st.dismissed_selection = None;
        st.force_open_widget = None;
        st.force_anchor = None;
        clear_menu_rect(ctx);
        ctx.data_mut(|d| d.insert_temp(st_key, st));
        return;
    };

    if st.force_open_widget != Some(snap.widget_id) {
        st.force_open_widget = None;
        st.force_anchor = None;
    }

    // Hide while actively dragging a blue teardrop selection handle, and clear
    // any dismissal so the bar reappears cleanly on handle release.
    let (primary_down, primary_pressed, press_pos, esc, typed) = ctx.input(|i| {
        let typed = i.events.iter().any(|e| match e {
            egui::Event::Text(s) => !s.is_empty(),
            egui::Event::Ime(egui::ImeEvent::Commit(s)) => !s.is_empty(),
            egui::Event::Key {
                key: egui::Key::Backspace | egui::Key::Delete,
                pressed: true,
                ..
            } => true,
            _ => false,
        });
        (
            i.pointer.primary_down(),
            i.pointer.primary_pressed(),
            i.pointer.interact_pos().or_else(|| i.pointer.press_origin()),
            i.key_pressed(egui::Key::Escape),
            typed,
        )
    });

    let dragging_handle = primary_down
        && ctx.data(|d| {
            d.get_temp::<(bool, usize)>(snap.widget_id.with("rustudio_sel_handle_drag"))
                .is_some()
        });
    if dragging_handle {
        st.dismissed_selection = None;
        clear_menu_rect(ctx);
        ctx.data_mut(|d| d.insert_temp(st_key, st));
        return;
    }

    let has_selection = snap.sel_start_char < snap.sel_end_char;
    let sel_key = (snap.widget_id, snap.sel_start_char, snap.sel_end_char);

    if esc || typed {
        st.force_open_widget = None;
        st.force_anchor = None;
        if has_selection {
            st.dismissed_selection = Some(sel_key);
        }
        clear_menu_rect(ctx);
        ctx.data_mut(|d| d.insert_temp(st_key, st));
        return;
    }

    // Clear stale dismissal if the selection range or widget changed.
    if st.dismissed_selection.is_some_and(|d| d != sel_key) {
        st.dismissed_selection = None;
    }

    let should_show = (has_selection && st.dismissed_selection != Some(sel_key))
        || st.force_open_widget == Some(snap.widget_id);
    if !should_show {
        clear_menu_rect(ctx);
        ctx.data_mut(|d| d.insert_temp(st_key, st));
        return;
    }

    let can_copy = !snap.password && has_selection;
    let can_cut = snap.editable && !snap.password && has_selection;
    let can_paste = snap.editable
        && (crate::android_bridge::has_clipboard_text()
            || (st.force_open_widget == Some(snap.widget_id) && !has_selection));
    let all_selected = snap.total_chars > 0
        && snap.sel_start_char == 0
        && snap.sel_end_char >= snap.total_chars;
    let can_select_all = snap.total_chars > 0 && !all_selected;

    if !can_copy && !can_cut && !can_paste && !can_select_all {
        clear_menu_rect(ctx);
        ctx.data_mut(|d| d.insert_temp(st_key, st));
        return;
    }

    // Compute screen-space anchor rectangle and clamp inside safe screen area above IME.
    let screen = ctx.content_rect();
    let insets = crate::android_bridge::safe_insets_for(ctx);
    let ime_h = crate::android_bridge::ime_height_for(ctx);
    let sel_rect = selection_rect_for_snapshot(&snap)
        .filter(|r| r.height() > 0.0 && r.min.x.is_finite() && r.min.y.is_finite())
        .or_else(|| {
            (snap.field_rect.height() > 0.0
                && snap.field_rect.min.x.is_finite()
                && snap.field_rect.min.y.is_finite())
            .then_some(snap.field_rect)
        })
        .unwrap_or_else(|| {
            Rect::from_center_size(
                Pos2::new(screen.center().x, screen.min.y + insets[1].max(6.0) + 80.0),
                Vec2::new(80.0, 20.0),
            )
        });
    let anchor_x = if has_selection {
        sel_rect.center().x
    } else {
        st.force_anchor.map_or(sel_rect.center().x, |a| a.x)
    };

    let btn_mask: u8 = (u8::from(can_cut))
        | (u8::from(can_copy) << 1)
        | (u8::from(can_paste) << 2)
        | (u8::from(can_select_all) << 3);
    let cached_size = st
        .last_pill_size
        .filter(|(m, _)| *m == btn_mask)
        .map(|(_, s)| s);
    let est_w = cached_size.map_or_else(
        || {
            let mut w = 12.0_f32;
            let mut count = 0usize;
            if can_cut {
                w += 38.0;
                count += 1;
            }
            if can_copy {
                w += 46.0;
                count += 1;
            }
            if can_paste {
                w += 48.0;
                count += 1;
            }
            if can_select_all {
                w += 72.0;
                count += 1;
            }
            w + count.saturating_sub(1) as f32 * 4.0
        },
        |s| s.x,
    );
    let est_h = cached_size.map_or(36.0, |s| s.y);

    let clamped_pos = compute_menu_pos(sel_rect, anchor_x, screen, insets, ime_h, est_w, est_h);

    // Compensate for `lift_for_keyboard`'s per-layer Y translation so the bar
    // renders at exact screen coordinates `clamped_pos`.
    let lift = ctx
        .data(|d| d.get_temp::<f32>(egui::Id::new("ios_keyboard_lift")))
        .unwrap_or(0.0);
    let local_pos = Pos2::new(clamped_pos.x, clamped_pos.y + lift);

    let mut action_taken: Option<&'static str> = None;
    let mut keep_focus_now = false;

    let area_out = egui::Area::new(egui::Id::new("rustudio_touch_text_action_bar"))
        .order(egui::Order::Tooltip)
        .fixed_pos(local_pos)
        .default_size(Vec2::new(est_w, est_h))
        .constrain(false)
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(Color32::from_rgba_unmultiplied(
                    theme::panel().r(),
                    theme::panel().g(),
                    theme::panel().b(),
                    246,
                ))
                .stroke(Stroke::new(1.0, theme::divider()))
                .corner_radius(9.0)
                .shadow(egui::epaint::Shadow {
                    offset: [0, 4],
                    blur: 14,
                    spread: 0,
                    color: Color32::from_black_alpha(130),
                })
                .inner_margin(egui::Margin::symmetric(6, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let mut pill_btn = |ui: &mut egui::Ui, label: &str, primary: bool| -> bool {
                            let fill = if primary {
                                theme::accent()
                            } else {
                                Color32::from_rgba_unmultiplied(255, 255, 255, 20)
                            };
                            let fg = if primary {
                                theme::text_on(theme::accent())
                            } else {
                                theme::text()
                            };
                            let resp = ui.add(
                                egui::Button::new(
                                    RichText::new(label).size(12.5).color(fg).strong(),
                                )
                                .fill(fill)
                                .corner_radius(6.0)
                                .min_size(Vec2::new(0.0, 28.0)),
                            );
                            if resp.is_pointer_button_down_on() || resp.clicked() {
                                keep_focus_now = true;
                            }
                            resp.clicked()
                        };

                        if can_cut && pill_btn(ui, "Cut", false) {
                            action_taken = Some("cut");
                        }
                        if can_copy && pill_btn(ui, "Copy", true) {
                            action_taken = Some("copy");
                        }
                        if can_paste && pill_btn(ui, "Paste", !can_copy) {
                            action_taken = Some("paste");
                        }
                        if can_select_all && pill_btn(ui, "Select All", false) {
                            action_taken = Some("select_all");
                        }
                    });
                });
        });

    let global_rect = Rect::from_min_size(
        Pos2::new(area_out.response.rect.min.x, area_out.response.rect.min.y - lift),
        area_out.response.rect.size(),
    );
    if (global_rect.size() - Vec2::new(est_w, est_h)).length() > 1.0 {
        ctx.request_repaint();
    }
    st.last_pill_size = Some((btn_mask, global_rect.size()));

    if keep_focus_now {
        if snap.requires_egui_focus {
            ctx.memory_mut(|m| m.request_focus(snap.widget_id));
        }
        set_keep_focus(ctx, snap.widget_id, frame_nr + 2);
    }

    match action_taken {
        Some("copy") => {
            if let Some(selected) = selected_text_in_window(&snap) {
                crate::android_bridge::clipboard_set(&selected);
                ctx.copy_text(selected);
            } else {
                queue_action(ctx, PendingTouchTextAction::Copy);
            }
            crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
            st.dismissed_selection = Some(sel_key);
            st.force_open_widget = None;
            st.force_anchor = None;
            st.copied_toast = Some((global_rect.center(), now + 0.9));
            clear_menu_rect(ctx);
            ctx.request_repaint();
        }
        Some("cut") => {
            if let Some(selected) = selected_text_in_window(&snap) {
                crate::android_bridge::clipboard_set(&selected);
            }
            queue_action(ctx, PendingTouchTextAction::Cut);
            crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
            st.force_open_widget = None;
            st.force_anchor = None;
            clear_menu_rect(ctx);
            ctx.request_repaint();
        }
        Some("paste") => {
            if let Some(clip) = crate::android_bridge::clipboard_get() {
                let norm = clip.replace("\r\n", "\n").replace('\r', "\n");
                if !norm.is_empty() {
                    queue_action(ctx, PendingTouchTextAction::Paste(norm));
                }
            }
            crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
            st.force_open_widget = None;
            st.force_anchor = None;
            clear_menu_rect(ctx);
            ctx.request_repaint();
        }
        Some("select_all") => {
            queue_action(
                ctx,
                PendingTouchTextAction::SelectAll {
                    widget_id_raw: snap.widget_id.value(),
                    total_chars: snap.total_chars,
                },
            );
            crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
            st.dismissed_selection = None;
            st.force_open_widget = Some(snap.widget_id);
            store_menu_rect(ctx, snap.widget_id, frame_nr, global_rect);
            ctx.request_repaint();
        }
        _ => {
            // Tapping anywhere outside the bar dismisses a force-opened bar.
            if primary_pressed
                && press_pos.is_some_and(|p| !global_rect.contains(p))
            {
                st.force_open_widget = None;
                st.force_anchor = None;
            }
            store_menu_rect(ctx, snap.widget_id, frame_nr, global_rect);
        }
    }

    ctx.data_mut(|d| d.insert_temp(st_key, st));
}

fn store_menu_rect(ctx: &egui::Context, owner: egui::Id, frame_nr: u64, rect: Rect) {
    ctx.data_mut(|d| {
        d.insert_temp(egui::Id::new(TOUCH_TEXT_MENU_RECT_KEY), rect);
        d.insert_temp(egui::Id::new(TOUCH_TEXT_MENU_FRAME_KEY), frame_nr);
        d.insert_temp(egui::Id::new(TOUCH_TEXT_MENU_OWNER_KEY), owner);
    });
}

fn clear_menu_rect(ctx: &egui::Context) {
    ctx.data_mut(|d| {
        d.remove::<Rect>(egui::Id::new(TOUCH_TEXT_MENU_RECT_KEY));
        d.remove::<u64>(egui::Id::new(TOUCH_TEXT_MENU_FRAME_KEY));
        d.remove::<egui::Id>(egui::Id::new(TOUCH_TEXT_MENU_OWNER_KEY));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn touch_ev(id: u64, phase: TouchPhase, pos: Pos2) -> egui::Event {
        egui::Event::Touch {
            device_id: egui::TouchDeviceId(1),
            id: TouchId(id),
            phase,
            pos,
            force: None,
        }
    }

    fn ptr_btn(pos: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn screen_raw(events: Vec<egui::Event>, time: f64) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 480.0))),
            time: Some(time),
            events,
            ..Default::default()
        }
    }

    #[test]
    fn word_range_selects_identifiers_and_skips_whitespace() {
        assert_eq!(word_range_at("hello world", 1), Some((0, 5)));
        assert_eq!(word_range_at("hello world", 7), Some((6, 11)));
        assert_eq!(word_range_at("hello world", 5), None);
        assert_eq!(word_range_at("foo_bar=123", 4), Some((0, 7)));
        assert_eq!(word_range_at("", 0), None);
    }

    #[test]
    fn touch_selection_shows_action_bar_clamped_and_copies_without_blur() {
        let _touch = rustudio_core::rustudio_settings::override_ui_mode_for_thread(
            Some(true),
            Some(true),
        );
        let ctx = egui::Context::default();
        let edit_id = egui::Id::new("test_prop_texture");
        let mut text = "http://www.roblox.com/asset/?id=10362389968680".to_string();

        // Frame 0: focus the TextEdit near the right edge of the screen (like Properties)
        // with all text selected.
        ctx.memory_mut(|m| m.request_focus(edit_id));
        let mut st = egui::text_edit::TextEditState::default();
        st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(text.chars().count()),
        )));
        st.store(&ctx, edit_id);

        let run_frame = |ctx: &egui::Context,
                         raw: egui::RawInput,
                         text: &mut String,
                         ctrl: &mut TouchTextMenuController,
                         ts: &mut crate::touch_scroll::TouchScroll,
                         now: Instant| {
            let mut raw = raw;
            ctrl.pre_input_hook_at(ctx, &mut raw, Some(ts), now);
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.put(
                        Rect::from_min_size(Pos2::new(620.0, 200.0), Vec2::new(165.0, 24.0)),
                        egui::TextEdit::singleline(text).id(edit_id),
                    );
                });
                show(ui.ctx());
            });
            out.textures_delta.clear();
            out
        };

        let mut ctrl = TouchTextMenuController::default();
        let mut ts = crate::touch_scroll::TouchScroll::default();
        let t0 = Instant::now();

        // Clear clipboard before rendering so button set (Cut | Copy) is stable.
        crate::android_bridge::clipboard_set("");
        let _ = run_frame(&ctx, screen_raw(vec![], 0.05), &mut text, &mut ctrl, &mut ts, t0);
        let _ = run_frame(
            &ctx,
            screen_raw(vec![], 0.08),
            &mut text,
            &mut ctrl,
            &mut ts,
            t0 + Duration::from_millis(30),
        );
        let menu_rect = ctx
            .data(|d| d.get_temp::<Rect>(egui::Id::new(TOUCH_TEXT_MENU_RECT_KEY)))
            .expect("floating Cut/Copy/Paste bar should appear for selected TextEdit on touch");
        assert!(
            menu_rect.max.x <= 800.0 - 7.5 && menu_rect.min.x >= 7.5,
            "floating bar must stay clamped inside screen bounds: {menu_rect:?}"
        );
        assert!(
            overlay_owns_pointer(&ctx, edit_id, Some(menu_rect.center())),
            "overlay_owns_pointer must protect focus for taps inside the floating bar"
        );

        // Tap the Copy button (second button after Cut, around right-center of the pill).
        let copy_pos = Pos2::new(menu_rect.min.x + menu_rect.width() * 0.65, menu_rect.center().y);
        let _ = run_frame(
            &ctx,
            screen_raw(
                vec![
                    egui::Event::PointerMoved(copy_pos),
                    ptr_btn(copy_pos, true),
                ],
                0.2,
            ),
            &mut text,
            &mut ctrl,
            &mut ts,
            t0 + Duration::from_millis(100),
        );
        let out = run_frame(
            &ctx,
            screen_raw(
                vec![
                    egui::Event::PointerMoved(copy_pos),
                    ptr_btn(copy_pos, false),
                ],
                0.25,
            ),
            &mut text,
            &mut ctrl,
            &mut ts,
            t0 + Duration::from_millis(150),
        );
        let copied_cmd = out.platform_output.commands.iter().any(|c| {
            matches!(c, egui::OutputCommand::CopyText(s) if s == &text)
        });
        assert!(
            copied_cmd,
            "tapping Copy must emit OutputCommand::CopyText with full selected text; got {:?}",
            out.platform_output.commands
        );
        assert!(
            ctx.memory(|m| m.has_focus(edit_id)),
            "tapping Copy must keep TextEdit focused"
        );

        // Closing and reopening a property reuses its widget ID and selects
        // exactly the same range. Copy should dismiss only the original menu.
        ctx.memory_mut(|m| m.surrender_focus(edit_id));
        ctx.run_ui(screen_raw(vec![], 0.3), |ui| show(ui.ctx())).textures_delta.clear();
        ctx.memory_mut(|m| m.request_focus(edit_id));
        let mut reopened = egui::text_edit::TextEditState::default();
        reopened.cursor.set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(text.chars().count()),
        )));
        reopened.store(&ctx, edit_id);
        let _ = run_frame(&ctx, screen_raw(vec![], 0.4), &mut text, &mut ctrl, &mut ts, t0 + Duration::from_millis(300));
        assert!(ctx.data(|d| d.get_temp::<Rect>(egui::Id::new(TOUCH_TEXT_MENU_RECT_KEY))).is_some(),
            "reselecting the same value after Copy should reopen the menu");
    }

    #[test]
    fn long_press_on_selected_text_preserves_selection_and_reopens_menu() {
        let _touch = rustudio_core::rustudio_settings::override_ui_mode_for_thread(
            Some(true),
            Some(true),
        );
        let ctx = egui::Context::default();
        let edit_id = egui::Id::new("test_long_press_preserve");
        let mut text = "rbxassetid://123456789".to_string();

        ctx.memory_mut(|m| m.request_focus(edit_id));
        let mut st = egui::text_edit::TextEditState::default();
        st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(text.chars().count()),
        )));
        st.store(&ctx, edit_id);

        let mut ctrl = TouchTextMenuController::default();
        let mut ts = crate::touch_scroll::TouchScroll::default();
        let t0 = Instant::now();
        let text_len = text.chars().count();

        let step = |text: &mut String,
                    ctrl: &mut TouchTextMenuController,
                    ts: &mut crate::touch_scroll::TouchScroll,
                    raw: egui::RawInput,
                    now: Instant|
         -> Rect {
            let mut raw = raw;
            ctrl.pre_input_hook_at(&ctx, &mut raw, Some(ts), now);
            ts.process(&mut raw, |_| true);
            let mut rect = Rect::NOTHING;
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let resp = ui.put(
                        Rect::from_min_size(Pos2::new(100.0, 200.0), Vec2::new(220.0, 26.0)),
                        egui::TextEdit::singleline(text).id(edit_id),
                    );
                    rect = resp.rect;
                });
                show(ui.ctx());
            });
            out.textures_delta.clear();
            rect
        };

        // Frame 0: establish snapshot with full selection.
        let field_rect = step(&mut text, &mut ctrl, &mut ts, screen_raw(vec![], 0.0), t0);
        // Simulate dismissed state (as if user dismissed or menu wasn't open yet).
        ctx.data_mut(|d| {
            let mut mst = d
                .get_temp::<MenuUiState>(egui::Id::new(TOUCH_TEXT_STATE_KEY))
                .unwrap_or_default();
            mst.dismissed_selection = Some((edit_id, 0, text_len));
            d.insert_temp(egui::Id::new(TOUCH_TEXT_STATE_KEY), mst);
        });
        let _ = step(
            &mut text,
            &mut ctrl,
            &mut ts,
            screen_raw(vec![], 0.05),
            t0 + Duration::from_millis(50),
        );
        assert!(
            ctx.data(|d| d.get_temp::<Rect>(egui::Id::new(TOUCH_TEXT_MENU_RECT_KEY)))
                .is_none(),
            "dismissed menu should stay hidden before long-press"
        );

        // User holds finger down on the selected text.
        let p = field_rect.center();
        let _ = step(
            &mut text,
            &mut ctrl,
            &mut ts,
            screen_raw(
                vec![
                    touch_ev(1, TouchPhase::Start, p),
                    egui::Event::PointerMoved(p),
                    ptr_btn(p, true),
                ],
                0.10,
            ),
            t0 + Duration::from_millis(100),
        );
        // Advance past LONG_PRESS_SECS (0.34 s).
        let _ = step(
            &mut text,
            &mut ctrl,
            &mut ts,
            screen_raw(vec![touch_ev(1, TouchPhase::Move, p)], 0.50),
            t0 + Duration::from_millis(500),
        );
        // Lift finger.
        let _ = step(
            &mut text,
            &mut ctrl,
            &mut ts,
            screen_raw(
                vec![
                    touch_ev(1, TouchPhase::End, p),
                    ptr_btn(p, false),
                ],
                0.55,
            ),
            t0 + Duration::from_millis(550),
        );

        let range = egui::TextEdit::load_state(&ctx, edit_id)
            .and_then(|s| s.cursor.char_range())
            .expect("selection must remain present");
        let [a, b] = range.sorted_cursors();
        assert_eq!(
            (a.index.0, b.index.0),
            (0, text.chars().count()),
            "long-pressing already-selected text must NOT collapse the selection"
        );
        assert!(
            ctx.data(|d| d.get_temp::<Rect>(egui::Id::new(TOUCH_TEXT_MENU_RECT_KEY)))
                .is_some(),
            "long-press must reopen the floating Cut/Copy/Paste menu"
        );
    }

    #[test]
    fn long_press_on_unselected_text_selects_word_and_opens_menu() {
        let _touch = rustudio_core::rustudio_settings::override_ui_mode_for_thread(
            Some(true),
            Some(true),
        );
        let ctx = egui::Context::default();
        let edit_id = egui::Id::new("test_long_press_word");
        let mut text = "alpha beta gamma".to_string();

        ctx.memory_mut(|m| m.request_focus(edit_id));
        let mut st = egui::text_edit::TextEditState::default();
        st.cursor
            .set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(0))));
        st.store(&ctx, edit_id);

        let mut ctrl = TouchTextMenuController::default();
        let mut ts = crate::touch_scroll::TouchScroll::default();
        let t0 = Instant::now();

        let step = |text: &mut String,
                    ctrl: &mut TouchTextMenuController,
                    ts: &mut crate::touch_scroll::TouchScroll,
                    raw: egui::RawInput,
                    now: Instant|
         -> Rect {
            let mut raw = raw;
            ctrl.pre_input_hook_at(&ctx, &mut raw, Some(ts), now);
            ts.process(&mut raw, |_| true);
            let mut rect = Rect::NOTHING;
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let resp = ui.put(
                        Rect::from_min_size(Pos2::new(100.0, 200.0), Vec2::new(220.0, 26.0)),
                        egui::TextEdit::singleline(text).id(edit_id),
                    );
                    rect = resp.rect;
                });
                show(ui.ctx());
            });
            out.textures_delta.clear();
            rect
        };

        let field_rect = step(&mut text, &mut ctrl, &mut ts, screen_raw(vec![], 0.0), t0);
        // Hold down on "alpha" near the left side of the field.
        let p = Pos2::new(field_rect.min.x + 14.0, field_rect.center().y);
        let _ = step(
            &mut text,
            &mut ctrl,
            &mut ts,
            screen_raw(
                vec![
                    touch_ev(2, TouchPhase::Start, p),
                    egui::Event::PointerMoved(p),
                    ptr_btn(p, true),
                ],
                0.10,
            ),
            t0 + Duration::from_millis(100),
        );
        let _ = step(
            &mut text,
            &mut ctrl,
            &mut ts,
            screen_raw(vec![touch_ev(2, TouchPhase::Move, p)], 0.50),
            t0 + Duration::from_millis(500),
        );
        let _ = step(
            &mut text,
            &mut ctrl,
            &mut ts,
            screen_raw(
                vec![
                    touch_ev(2, TouchPhase::End, p),
                    ptr_btn(p, false),
                ],
                0.55,
            ),
            t0 + Duration::from_millis(550),
        );

        let range = egui::TextEdit::load_state(&ctx, edit_id)
            .and_then(|s| s.cursor.char_range())
            .expect("word selection must be set");
        let [a, b] = range.sorted_cursors();
        assert_eq!(
            &text[a.index.0..b.index.0],
            "alpha",
            "long-pressing on unselected text should select the word under the finger"
        );
        assert!(
            ctx.data(|d| d.get_temp::<Rect>(egui::Id::new(TOUCH_TEXT_MENU_RECT_KEY)))
                .is_some(),
            "long-press should open the floating Cut/Copy/Paste menu"
        );
    }

    #[test]
    fn suppressed_widget_hides_generic_touch_menu() {
        let _touch = rustudio_core::rustudio_settings::override_ui_mode_for_thread(
            Some(true),
            Some(true),
        );
        let ctx = egui::Context::default();
        let edit_id = egui::Id::new("test_suppressed_editor");
        let mut text = "local x = 1".to_string();

        ctx.memory_mut(|m| m.request_focus(edit_id));
        let mut st = egui::text_edit::TextEditState::default();
        st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(text.len()),
        )));
        st.store(&ctx, edit_id);

        let mut out = ctx.run_ui(screen_raw(vec![], 0.1), |ui| {
            ui.add(egui::TextEdit::singleline(&mut text).id(edit_id));
            suppress_for(ui.ctx(), edit_id);
            show(ui.ctx());
        });
        out.textures_delta.clear();

        assert!(
            ctx.data(|d| d.get_temp::<Rect>(egui::Id::new(TOUCH_TEXT_MENU_RECT_KEY)))
                .is_none(),
            "suppressed widgets (Script Editor / Assistant) must not get a duplicate generic bar"
        );
    }

    #[test]
    fn cut_and_paste_actions_mutate_text_and_keep_focus() {
        let _touch = rustudio_core::rustudio_settings::override_ui_mode_for_thread(
            Some(true),
            Some(true),
        );
        let ctx = egui::Context::default();
        let edit_id = egui::Id::new("test_cut_paste");
        let mut text = "hello world".to_string();

        ctx.memory_mut(|m| m.request_focus(edit_id));
        let mut st = egui::text_edit::TextEditState::default();
        st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(5),
        )));
        st.store(&ctx, edit_id);

        let mut ctrl = TouchTextMenuController::default();
        let mut ts = crate::touch_scroll::TouchScroll::default();
        let t0 = Instant::now();

        let run = |text: &mut String,
                   ctrl: &mut TouchTextMenuController,
                   ts: &mut crate::touch_scroll::TouchScroll,
                   raw: egui::RawInput,
                   now: Instant| {
            let mut raw = raw;
            ctrl.pre_input_hook_at(&ctx, &mut raw, Some(ts), now);
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.put(
                        Rect::from_min_size(Pos2::new(120.0, 200.0), Vec2::new(220.0, 26.0)),
                        egui::TextEdit::singleline(text).id(edit_id),
                    );
                });
                show(ui.ctx());
            });
            out.textures_delta.clear();
        };

        // Frame 0 + 1: render pill with Cut | Copy | Select All and let Area size settle.
        crate::android_bridge::clipboard_set("");
        run(&mut text, &mut ctrl, &mut ts, screen_raw(vec![], 0.0), t0);
        run(
            &mut text,
            &mut ctrl,
            &mut ts,
            screen_raw(vec![], 0.02),
            t0 + Duration::from_millis(20),
        );
        let menu_rect = ctx
            .data(|d| d.get_temp::<Rect>(egui::Id::new(TOUCH_TEXT_MENU_RECT_KEY)))
            .expect("floating bar should appear for partial selection");
        let cut_pos = Pos2::new(menu_rect.min.x + 22.0, menu_rect.center().y);

        // Press and release Cut.
        run(
            &mut text,
            &mut ctrl,
            &mut ts,
            screen_raw(vec![egui::Event::PointerMoved(cut_pos), ptr_btn(cut_pos, true)], 0.05),
            t0 + Duration::from_millis(50),
        );
        run(
            &mut text,
            &mut ctrl,
            &mut ts,
            screen_raw(vec![egui::Event::PointerMoved(cut_pos), ptr_btn(cut_pos, false)], 0.10),
            t0 + Duration::from_millis(100),
        );
        // Next frame delivers queued Event::Cut.
        run(
            &mut text,
            &mut ctrl,
            &mut ts,
            screen_raw(vec![], 0.15),
            t0 + Duration::from_millis(150),
        );
        assert_eq!(text, " world", "Cut should remove the selected prefix");
        assert!(
            ctx.memory(|m| m.has_focus(edit_id)),
            "Cut must keep TextEdit focused"
        );
        assert_eq!(
            crate::android_bridge::clipboard_get().as_deref(),
            Some("hello"),
            "Cut should place cut text on clipboard"
        );

        // Queue Paste via action and verify it inserts at caret.
        queue_action(&ctx, PendingTouchTextAction::Paste("greetings".to_string()));
        run(
            &mut text,
            &mut ctrl,
            &mut ts,
            screen_raw(vec![], 0.20),
            t0 + Duration::from_millis(200),
        );
        assert_eq!(text, "greetings world", "Paste should insert clipboard text at caret");
        assert!(
            ctx.memory(|m| m.has_focus(edit_id)),
            "Paste must keep TextEdit focused"
        );
    }

    #[test]
    fn floating_bar_renders_above_foreground_drawer_and_clamps_near_top_and_ime() {
        let _touch = rustudio_core::rustudio_settings::override_ui_mode_for_thread(
            Some(true),
            Some(true),
        );
        let ctx = egui::Context::default();
        let edit_id = egui::Id::new("test_anim_id_in_drawer");
        let mut text = "rbxassetid://10362389968680".to_string();

        // Frame 0: open the Order::Foreground drawer so the Area finishes its initial sizing pass.
        let render_drawer = |text: &mut String, t: f64| {
            let mut out = ctx.run_ui(screen_raw(vec![], t), |ui| {
                egui::Area::new(egui::Id::new("mock_mobile_drawer_sheet"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(Pos2::new(500.0, 20.0))
                    .default_size(Vec2::new(290.0, 400.0))
                    .constrain(false)
                    .show(ui.ctx(), |ui| {
                        ui.put(
                            Rect::from_min_size(Pos2::new(520.0, 28.0), Vec2::new(260.0, 24.0)),
                            egui::TextEdit::singleline(text).id(edit_id),
                        );
                    });
                show(ui.ctx());
            });
            out.textures_delta.clear();
        };
        render_drawer(&mut text, 0.02);

        // Now focus and select all in the TextEdit inside the Foreground drawer.
        ctx.memory_mut(|m| m.request_focus(edit_id));
        let mut st = egui::text_edit::TextEditState::default();
        st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(text.chars().count()),
        )));
        st.store(&ctx, edit_id);

        render_drawer(&mut text, 0.05);
        render_drawer(&mut text, 0.10);

        let menu_rect = ctx
            .data(|d| d.get_temp::<Rect>(egui::Id::new(TOUCH_TEXT_MENU_RECT_KEY)))
            .expect("floating bar must appear for TextEdit inside Foreground drawer");
        let bar_layer = egui::LayerId::new(
            egui::Order::Tooltip,
            egui::Id::new("rustudio_touch_text_action_bar"),
        );
        let drawer_layer = egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("mock_mobile_drawer_sheet"),
        );
        assert!(
            bar_layer.order > drawer_layer.order,
            "floating action bar must sit on Order::Tooltip above Order::Foreground drawers"
        );
        // Field is near the top edge (y=28), so the bar must place cleanly below it inside screen bounds.
        assert!(
            menu_rect.min.y >= 52.0 && menu_rect.max.y <= 480.0 - 8.0,
            "near-top field should flip floating bar below selection: {menu_rect:?}"
        );

        // Verify compute_menu_pos clamps strictly inside safe insets and above soft keyboard.
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0));
        let insets = [24.0, 16.0, 32.0, 12.0];
        let ime_h = 220.0;
        let sel_low = Rect::from_min_size(Pos2::new(720.0, 160.0), Vec2::new(70.0, 22.0));
        let pos = compute_menu_pos(sel_low, sel_low.center().x, screen, insets, ime_h, 180.0, 36.0);
        assert!(
            pos.x >= 24.0 && pos.x + 180.0 <= 800.0 - 32.0 + 0.5,
            "horizontal position must respect left/right safe insets: {pos:?}"
        );
        assert!(
            pos.y >= 16.0 && pos.y + 36.0 <= 400.0 - 220.0 - 8.0 + 0.5,
            "vertical position must stay strictly above soft keyboard: {pos:?}"
        );
    }
}
