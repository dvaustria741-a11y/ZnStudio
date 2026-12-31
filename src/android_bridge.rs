//! Platform bridge for touch/mobile browsers (`wasm32`) and native preview.
//!
//! Provides safe-area insets (`env(safe-area-inset-*)`), web haptics
//! (`navigator.vibrate`), clipboard/share helpers, `localStorage` persistence
//! for custom `MobileLayoutConfig`s, and automatic mobile-browser detection.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum HapticKind {
    Tick = 0,
    Click = 1,
    Heavy = 2,
    Double = 3,
}

static HAPTICS_ENABLED: AtomicBool = AtomicBool::new(true);
static ORIENTATION_MODE: AtomicU8 = AtomicU8::new(0);
static NATIVE_KEYBOARD_ACCESSORY_HIDDEN: AtomicBool = AtomicBool::new(false);
static KEYBOARD_AUTOCORRECT_ENABLED: AtomicBool = AtomicBool::new(false);

/// The text last copied. Tests run side by side in one process, so each has
/// a clipboard of its own.
fn last_clipboard<R>(f: impl FnOnce(&mut String) -> R) -> R {
    #[cfg(not(test))]
    {
        static LAST: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
        f(&mut LAST.lock().unwrap_or_else(|e| e.into_inner()))
    }
    #[cfg(test)]
    {
        thread_local!(static LAST: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) });
        LAST.with_borrow_mut(f)
    }
}

/// Frame-scoped egui temp key indicating that the currently focused text input
/// wants OS soft-keyboard autocorrect and predictive suggestions (used by
/// natural-language inputs such as the AI Assistant chat composer; code and
/// identifier inputs stay raw by default).
pub const AUTOCORRECT_ENABLED_FRAME_KEY: &str = "rustudio_autocorrect_enabled_frame";

/// Marks the currently focused text input as wanting OS autocorrect /
/// predictive suggestions for the current frame.
pub fn mark_autocorrect_enabled_for_frame(ctx: &egui::Context) {
    let frame_nr = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| d.insert_temp(egui::Id::new(AUTOCORRECT_ENABLED_FRAME_KEY), frame_nr));
}

/// Returns `true` if a focused natural-language text input opted in to OS
/// autocorrect for the current frame.
pub fn is_autocorrect_enabled_for_frame(ctx: &egui::Context) -> bool {
    let frame_nr = ctx.cumulative_frame_nr();
    ctx.data(|d| d.get_temp::<u64>(egui::Id::new(AUTOCORRECT_ENABLED_FRAME_KEY))) == Some(frame_nr)
}

/// Returns raw `[left, top, right, bottom]` safe-area insets in unzoomed
/// platform logical units (Android `dp`, iOS `pt`, Web CSS `px`).
///
/// Prefer [`safe_insets_for`] when positioning egui widgets so UI zoom
/// (`ctx.zoom_factor()`) is accounted for consistently.
pub fn safe_insets_dp(_ppp: f32) -> [f32; 4] {
    #[cfg(target_os = "ios")]
    {
        return rustudio_core::ios_ffi::safe_insets_dp();
    }
    #[cfg(target_os = "android")]
    {
        return rustudio_core::android_ffi::safe_insets_dp();
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(insets) = read_js_insets("__rswSafeInsets") {
            return insets;
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    [0.0; 4]
}

/// Scales raw platform safe-area insets (Android `dp`, iOS `pt`, Web CSS `px`)
/// into egui logical points for the active `zoom_factor`.
pub fn scale_insets_for_zoom(insets: [f32; 4], zoom: f32) -> [f32; 4] {
    let z = if zoom.is_finite() { zoom.max(0.5) } else { 1.0 };
    insets.map(|v| if v.is_finite() { v.max(0.0) / z } else { 0.0 })
}

/// Returns `[left, top, right, bottom]` safe-area insets in egui logical points
/// (adjusted for `ctx.zoom_factor()`).
pub fn safe_insets_for(ctx: &egui::Context) -> [f32; 4] {
    scale_insets_for_zoom(safe_insets_dp(ctx.pixels_per_point()), ctx.zoom_factor())
}

/// Shrinks `rect` by `[left, top, right, bottom]` insets, clamping so the
/// resulting rectangle stays inside `rect` with positive width and height.
pub fn inset_rect(rect: egui::Rect, insets: [f32; 4]) -> egui::Rect {
    if !rect.is_positive() {
        return rect;
    }
    let [l, t, r, b] = insets.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
    let max_x = (rect.max.x - r).max(rect.min.x + 1.0);
    let max_y = (rect.max.y - b).max(rect.min.y + 1.0);
    let min_x = (rect.min.x + l).min(max_x - 1.0).max(rect.min.x);
    let min_y = (rect.min.y + t).min(max_y - 1.0).max(rect.min.y);
    egui::Rect::from_min_max(egui::pos2(min_x, min_y), egui::pos2(max_x, max_y))
}

/// Returns `ctx.content_rect()` shrunk by [`safe_insets_for`], keeping UI
/// clear of camera cutouts and system safe areas.
pub fn safe_rect_for(ctx: &egui::Context) -> egui::Rect {
    inset_rect(ctx.content_rect(), safe_insets_for(ctx))
}

/// Returns raw `[left, top, right, bottom]` safe-area insets for Roblox Play
/// mode in unzoomed platform logical units (symmetrical horizontal notch insets
/// and `bottom = 0` on landscape, matching Roblox's native client and Studio's
/// Device Simulator).
///
/// Prefer [`play_safe_insets_for`] when feeding egui-space viewports.
pub fn play_safe_insets_dp(_ppp: f32) -> [f32; 4] {
    #[cfg(target_os = "ios")]
    {
        let [l, t, r, b] = rustudio_core::ios_ffi::safe_insets_dp();
        let horiz = l.max(r);
        return if horiz > 0.0 { [horiz, t, horiz, 0.0] } else { [l, t, r, b] };
    }
    #[cfg(target_os = "android")]
    {
        let [l, t, r, b] = rustudio_core::android_ffi::safe_insets_dp();
        let horiz = l.max(r);
        return if horiz > 0.0 { [horiz, t, horiz, 0.0] } else { [l, t, r, b] };
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(insets) = read_js_insets("__rswPlaySafeInsets") {
            return insets;
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    safe_insets_dp(_ppp)
}

/// Returns `[left, top, right, bottom]` safe-area insets for Roblox Play mode
/// in egui logical points (adjusted for `ctx.zoom_factor()`).
pub fn play_safe_insets_for(ctx: &egui::Context) -> [f32; 4] {
    scale_insets_for_zoom(play_safe_insets_dp(ctx.pixels_per_point()), ctx.zoom_factor())
}

#[cfg(target_arch = "wasm32")]
fn read_js_insets(fn_name: &str) -> Option<[f32; 4]> {
    let win = web_sys::window()?;
    let fn_val = js_sys::Reflect::get(&win, &fn_name.into()).ok()?;
    let func = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(fn_val).ok()?;
    let arr_val = func.call0(&wasm_bindgen::JsValue::NULL).ok()?;
    let arr = js_sys::Array::from(&arr_val);
    if arr.length() < 4 {
        return None;
    }
    let l = arr.get(0).as_f64().unwrap_or(0.0).max(0.0) as f32;
    let t = arr.get(1).as_f64().unwrap_or(0.0).max(0.0) as f32;
    let r = arr.get(2).as_f64().unwrap_or(0.0).max(0.0) as f32;
    let b = arr.get(3).as_f64().unwrap_or(0.0).max(0.0) as f32;
    Some([l, t, r, b])
}

pub fn ime_height_dp(_ppp: f32) -> f32 {
    #[cfg(target_os = "ios")]
    {
        return rustudio_core::ios_ffi::ime_height_dp();
    }
    #[cfg(target_os = "android")]
    {
        return rustudio_core::android_ffi::ime_height_dp();
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Ok(fn_val) = js_sys::Reflect::get(&win, &"__rswImeHeight".into()) {
                if let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(fn_val) {
                    if let Ok(v) = func.call0(&wasm_bindgen::JsValue::NULL) {
                        return v.as_f64().unwrap_or(0.0).max(0.0) as f32;
                    }
                }
            }
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    0.0
}

/// Scales a raw platform soft-keyboard / IME height (Android `dp`, iOS `pt`,
/// Web CSS `px`) into egui logical points for the active `zoom_factor`.
pub fn scale_ime_height_for_zoom(ime_h: f32, zoom: f32) -> f32 {
    let z = if zoom.is_finite() { zoom.max(0.5) } else { 1.0 };
    if ime_h.is_finite() { ime_h.max(0.0) / z } else { 0.0 }
}

/// Returns the soft-keyboard / IME height in egui logical points (adjusted for
/// `ctx.zoom_factor()`). Prefer this over [`ime_height_dp`] whenever comparing
/// against `ctx.content_rect()` or positioning egui widgets.
pub fn ime_height_for(ctx: &egui::Context) -> f32 {
    scale_ime_height_for_zoom(ime_height_dp(ctx.pixels_per_point()), ctx.zoom_factor())
}

pub fn is_ime_visible() -> bool {
    ime_height_dp(1.0) > 40.0
}

/// Returns `true` once when the browser's hidden text input lost focus
/// externally (e.g. user tapped iOS Safari's keyboard Done `✓` button).
pub fn take_input_blurred() -> bool {
    #[cfg(target_os = "ios")]
    {
        let blurred = rustudio_core::ios_ffi::take_input_blurred();
        if blurred {
            ios_ime_state::note_blurred();
        }
        return blurred;
    }
    #[cfg(target_os = "android")]
    {
        let blurred = rustudio_core::android_ffi::take_input_blurred();
        if blurred {
            android_ime_state::note_blurred();
        }
        return blurred;
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Ok(fn_val) = js_sys::Reflect::get(&win, &"__rswTakeInputBlurred".into()) {
                if let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(fn_val) {
                    if let Ok(v) = func.call0(&wasm_bindgen::JsValue::NULL) {
                        return v.as_bool().unwrap_or(false);
                    }
                }
            }
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    false
}

pub fn sync_keyboard(_wants_keyboard: bool) -> bool {
    false
}

#[cfg(target_os = "android")]
mod android_ime_state {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    pub struct State {
        pub shown: bool,
        pub shown_at: Option<Instant>,
        pub hide_since: Option<Instant>,
        pub last_focused: Option<eframe::egui::Id>,
        pub just_shown_now: bool,
        pub pending_blur: bool,
        pub last_ime_open: bool,
        pub logged_focus_drop: bool,
    }

    pub static STATE: Mutex<State> = Mutex::new(State {
        shown: false,
        shown_at: None,
        hide_since: None,
        last_focused: None,
        just_shown_now: false,
        pending_blur: false,
        last_ime_open: false,
        logged_focus_drop: false,
    });

    pub fn note_shown() {
        if let Ok(mut st) = STATE.lock() {
            st.shown = true;
            st.shown_at = Some(Instant::now());
            st.hide_since = None;
            st.just_shown_now = true;
            st.pending_blur = false;
            st.logged_focus_drop = false;
        }
    }

    pub fn note_hidden() {
        if let Ok(mut st) = STATE.lock() {
            st.shown = false;
            st.shown_at = None;
            st.hide_since = None;
            st.last_focused = None;
            st.just_shown_now = false;
            st.pending_blur = false;
            st.logged_focus_drop = false;
        }
    }

    pub fn note_blurred() {
        if let Ok(mut st) = STATE.lock() {
            let in_grace = st
                .shown_at
                .is_some_and(|t| t.elapsed() <= Duration::from_millis(450));
            if !in_grace {
                st.pending_blur = true;
            }
        }
    }

    pub fn recently_shown(within: Duration) -> bool {
        STATE
            .lock()
            .ok()
            .and_then(|st| st.shown_at)
            .is_some_and(|t| t.elapsed() <= within)
    }
}

pub fn keyboard_recently_shown(within: std::time::Duration) -> bool {
    #[cfg(target_os = "android")]
    {
        return android_ime_state::recently_shown(within);
    }
    #[cfg(target_os = "ios")]
    {
        return ios_ime_state::recently_shown(within);
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = within;
        false
    }
}

/// Shared state for edge-triggered, debounced iOS keyboard and native UIKit
/// text-selection synchronization (`IosBridge.swift` / `RustudioIosTextInputView`).
#[cfg(target_os = "ios")]
mod ios_ime_state {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    pub struct State {
        pub shown: bool,
        pub shown_at: Option<Instant>,
        pub hide_since: Option<Instant>,
        pub last_focused: Option<eframe::egui::Id>,
        pub just_shown_now: bool,
        pub pending_blur: bool,
        pub had_synced_snapshot: bool,
        pub last_sync_fingerprint: u64,
    }

    pub static STATE: Mutex<State> = Mutex::new(State {
        shown: false,
        shown_at: None,
        hide_since: None,
        last_focused: None,
        just_shown_now: false,
        pending_blur: false,
        had_synced_snapshot: false,
        last_sync_fingerprint: 0,
    });

    pub fn note_shown() {
        if let Ok(mut st) = STATE.lock() {
            st.shown = true;
            st.shown_at = Some(Instant::now());
            st.hide_since = None;
            st.just_shown_now = true;
            st.pending_blur = false;
        }
    }

    pub fn note_hidden() {
        if let Ok(mut st) = STATE.lock() {
            st.shown = false;
            st.shown_at = None;
            st.hide_since = None;
            st.last_focused = None;
            st.just_shown_now = false;
            st.pending_blur = false;
        }
    }

    pub fn note_blurred() {
        if let Ok(mut st) = STATE.lock() {
            let in_grace = st
                .shown_at
                .is_some_and(|t| t.elapsed() <= Duration::from_millis(450));
            if !in_grace {
                st.pending_blur = true;
            }
        }
    }

    pub fn recently_shown(within: Duration) -> bool {
        STATE
            .lock()
            .ok()
            .and_then(|st| st.shown_at)
            .is_some_and(|t| t.elapsed() <= within)
    }
}

/// Builds the compact JSON payload consumed by `IosBridge.swift`'s
/// `rustudio_ios_sync_text_selection` and returns `(fingerprint, json)`.
///
/// All coordinates are converted from egui logical points into UIKit window
/// points by applying `extra_y` (any keyboard-lift delta applied at the end
/// of this frame) and multiplying by `zoom_factor`.
#[cfg(any(target_os = "ios", test))]
pub(crate) fn build_ios_text_selection_payload(
    snap: &eframe::egui::widgets::text_edit::RustudioFocusedTextSnapshot,
    want_keyboard: bool,
    autocorrect: bool,
    extra_y: f32,
    zoom_factor: f32,
    overlays: &[eframe::egui::Rect],
) -> (u64, String) {
    use std::hash::{Hash as _, Hasher as _};

    let scale = if zoom_factor.is_finite() && zoom_factor > 0.05 {
        zoom_factor
    } else {
        1.0
    };
    let map_rect = |r: eframe::egui::Rect| -> [f32; 4] {
        let x = (r.min.x * scale * 10.0).round() * 0.1;
        let y = ((r.min.y + extra_y) * scale * 10.0).round() * 0.1;
        let w = (r.width().max(0.0) * scale * 10.0).round() * 0.1;
        let h = (r.height().max(0.0) * scale * 10.0).round() * 0.1;
        [x, y, w, h]
    };

    let field_rect = map_rect(snap.field_rect);
    let mapped_overlays: Vec<[f32; 4]> = overlays.iter().copied().map(map_rect).collect();

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    snap.widget_id.value().hash(&mut hasher);
    snap.editable.hash(&mut hasher);
    snap.multiline.hash(&mut hasher);
    want_keyboard.hash(&mut hasher);
    autocorrect.hash(&mut hasher);
    snap.keep_selection_responder.hash(&mut hasher);
    for v in field_rect {
        v.to_bits().hash(&mut hasher);
    }
    for ov in &mapped_overlays {
        for v in ov {
            v.to_bits().hash(&mut hasher);
        }
    }
    snap.window_base_char.hash(&mut hasher);
    snap.total_chars.hash(&mut hasher);
    snap.sel_start_utf16.hash(&mut hasher);
    snap.sel_end_utf16.hash(&mut hasher);
    snap.text.hash(&mut hasher);
    snap.rows.len().hash(&mut hasher);
    for row in &snap.rows {
        for v in map_rect(row.rect) {
            v.to_bits().hash(&mut hasher);
        }
        row.start_utf16.hash(&mut hasher);
        row.end_utf16.hash(&mut hasher);
        row.ends_with_newline.hash(&mut hasher);
        row.x_offsets.len().hash(&mut hasher);
        if let Some(&first_x) = row.x_offsets.first() {
            ((first_x * scale * 10.0).round() * 0.1).to_bits().hash(&mut hasher);
        }
        if let Some(&last_x) = row.x_offsets.last() {
            ((last_x * scale * 10.0).round() * 0.1).to_bits().hash(&mut hasher);
        }
        // Hash exact glyph X coordinates on rows containing the caret/selection
        // so horizontal edits or reflows on any line always resync UIKit's caret.
        if snap.sel_end_utf16 >= row.start_utf16 && snap.sel_start_utf16 <= row.end_utf16 {
            for &gx in &row.x_offsets {
                ((gx * scale * 10.0).round() * 0.1).to_bits().hash(&mut hasher);
            }
        }
    }
    let fingerprint = hasher.finish();

    #[derive(serde::Serialize)]
    struct RowOut {
        r: [f32; 4],
        s: u32,
        e: u32,
        nl: bool,
        x: Vec<f32>,
    }
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct PayloadOut<'a> {
        widget_id: u64,
        editable: bool,
        multiline: bool,
        want_keyboard: bool,
        keep_selection_responder: bool,
        autocorrect: bool,
        field_rect: [f32; 4],
        overlays: Vec<[f32; 4]>,
        base_char: usize,
        total_chars: usize,
        text: &'a str,
        sel_start: u32,
        sel_end: u32,
        rows: Vec<RowOut>,
    }

    let rows: Vec<RowOut> = snap
        .rows
        .iter()
        .map(|row| RowOut {
            r: map_rect(row.rect),
            s: row.start_utf16,
            e: row.end_utf16,
            nl: row.ends_with_newline,
            x: row
                .x_offsets
                .iter()
                .map(|&gx| (gx * scale * 10.0).round() * 0.1)
                .collect(),
        })
        .collect();

    let payload = PayloadOut {
        widget_id: snap.widget_id.value(),
        editable: snap.editable,
        multiline: snap.multiline,
        want_keyboard,
        keep_selection_responder: snap.keep_selection_responder,
        autocorrect,
        field_rect,
        overlays: mapped_overlays,
        base_char: snap.window_base_char,
        total_chars: snap.total_chars,
        text: &snap.text,
        sel_start: snap.sel_start_utf16,
        sel_end: snap.sel_end_utf16,
        rows,
    };

    let json = serde_json::to_string(&payload).unwrap_or_default();
    (fingerprint, json)
}

/// Mirror the editable responder branches in IosBridge.applySyncedSnapshot.
/// Only that widget should defer caret painting to UITextInteraction.
#[cfg(any(target_os = "ios", test))]
pub(crate) fn sync_ios_caret_owner(
    ctx: &eframe::egui::Context,
    snap: Option<&eframe::egui::widgets::text_edit::RustudioFocusedTextSnapshot>,
    want_keyboard: bool,
) {
    use eframe::egui::Id;
    let key = Id::new(eframe::egui::widgets::text_edit::RUSTUDIO_NATIVE_CARET_OWNER_KEY);
    let changed = ctx.data_mut(|d| {
        let owner = snap.filter(|s| {
            s.editable
                && s.requires_egui_focus
                && s.field_rect.is_positive()
                && (want_keyboard || s.keep_selection_responder || s.sel_start_utf16 < s.sel_end_utf16)
                && d.get_temp::<bool>(Id::new("rustudio_ios_native_sel_enabled")).unwrap_or(true)
        }).map(|s| s.widget_id);
        if d.get_temp::<Id>(key) == owner {
            return false;
        }
        if let Some(id) = owner {
            d.insert_temp(key, id);
        } else {
            d.remove::<Id>(key);
        }
        true
    });
    // The current frame has already been painted. Redraw once on handoff.
    if changed {
        ctx.request_repaint();
    }
}

/// Edge-triggered, debounced iOS keyboard controller + native UIKit
/// `UITextInput` / `UITextInteraction` text-selection synchronizer.
///
/// Mirrors `sync_android_keyboard` so 1-frame focus/IME hiccups never dismiss
/// and re-open the iOS software keyboard while dragging selection handles or
/// tapping overlays, and syncs the focused `TextEdit`'s visible text window
/// and row glyph geometry to `IosBridge.swift`.
#[cfg(target_os = "ios")]
pub fn sync_ios_keyboard_and_selection(ctx: &eframe::egui::Context, lift_delta: f32) {
    use eframe::egui::widgets::text_edit::{
        RUSTUDIO_FOCUSED_TEXT_SNAPSHOT_KEY, RustudioFocusedTextSnapshot,
    };

    track_ios_ime_telemetry(ctx);

    let frame_nr = ctx.cumulative_frame_nr();
    let focused = ctx.memory(|m| m.focused());
    let focused_is_readonly_select =
        focused == Some(eframe::egui::Id::new(crate::assistant::ui::ASSISTANT_SELECT_EDIT_ID));
    let script_ime_suppressed = ctx.data(|d| {
        d.get_temp::<u64>(eframe::egui::Id::new(
            crate::script_editor::SCRIPT_IME_SUPPRESSED_FRAME_KEY,
        ))
    }) == Some(frame_nr);
    let o_ime = ctx.output(|o| o.ime.is_some());
    let te_foc = ctx.text_edit_focused();
    let snap = ctx
        .data(|d| {
            d.get_temp::<RustudioFocusedTextSnapshot>(eframe::egui::Id::new(
                RUSTUDIO_FOCUSED_TEXT_SNAPSHOT_KEY,
            ))
        })
        .filter(|s| s.frame == frame_nr && (!s.requires_egui_focus || focused == Some(s.widget_id)));
    let snap_is_readonly = snap.as_ref().is_some_and(|s| !s.editable);
    let wants_ime = !focused_is_readonly_select
        && !script_ime_suppressed
        && !snap_is_readonly
        && (o_ime || te_foc);

    let ffi_blurred = rustudio_core::ios_ffi::take_input_blurred();

    let Ok(mut st) = ios_ime_state::STATE.lock() else {
        return;
    };

    let blurred = ffi_blurred || std::mem::take(&mut st.pending_blur);
    if blurred {
        let applied = st.shown
            && (!wants_ime
                || st
                    .shown_at
                    .is_none_or(|t| t.elapsed() > std::time::Duration::from_millis(450)));
        if applied {
            sync_ios_caret_owner(ctx, None, false);
            st.shown = false;
            st.shown_at = None;
            st.hide_since = None;
            st.last_focused = None;
            st.just_shown_now = false;
            if st.had_synced_snapshot {
                st.had_synced_snapshot = false;
                st.last_sync_fingerprint = 0;
                rustudio_core::ios_ffi::clear_text_selection();
            }
            ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
            return;
        }
    }

    // Debounced keyboard state machine: never let a 1-frame `o.ime = None` blip
    // dismiss and reopen the keyboard mid-drag.
    let effective_want_keyboard;
    if wants_ime {
        st.hide_since = None;
        let just_shown = std::mem::take(&mut st.just_shown_now);
        if !st.shown {
            st.shown = true;
            st.shown_at = Some(std::time::Instant::now());
            st.last_focused = focused;
            effective_want_keyboard = true;
            if snap.is_none() {
                // Non-TextEdit IME consumer (e.g. Play-mode Roblox TextBox).
                rustudio_core::ios_ffi::show_keyboard();
            }
        } else if just_shown {
            st.last_focused = focused;
            effective_want_keyboard = true;
        } else {
            st.last_focused = focused;
            effective_want_keyboard = true;
        }
    } else if st.shown {
        st.just_shown_now = false;
        // Immediate hide when Script Editor explicitly suppressed IME (e.g. Text Select
        // toggle), otherwise debounce 180 ms to absorb 1-frame UI transitions.
        let now = std::time::Instant::now();
        let since = *st.hide_since.get_or_insert(now);
        let debounce_done = script_ime_suppressed
            || now.duration_since(since) >= std::time::Duration::from_millis(180);
        if debounce_done {
            st.shown = false;
            st.shown_at = None;
            st.hide_since = None;
            st.last_focused = None;
            effective_want_keyboard = false;
            if snap.is_none() {
                rustudio_core::ios_ffi::hide_keyboard();
            }
        } else {
            effective_want_keyboard = true;
            ctx.request_repaint_after(std::time::Duration::from_millis(60));
        }
    } else {
        effective_want_keyboard = false;
    }

    sync_ios_caret_owner(ctx, snap.as_ref(), effective_want_keyboard);
    // Sync focused `TextEdit` snapshot (or clear when no TextEdit is focused).
    if let Some(ref s) = snap {
        // Collect any visible egui Areas painted strictly above `s.layer_id` that
        // overlap `s.field_rect` (autocomplete popups, floating pills, modals, menus)
        // so UIKit's `hitTest` passes touches on those overlays straight to egui.
        let mut overlays: Vec<eframe::egui::Rect> = ctx.memory(|m| {
            let mut above = false;
            let mut out = Vec::new();
            for layer in m.layer_ids() {
                if s.requires_egui_focus {
                    if layer == s.layer_id {
                        above = true;
                        continue;
                    }
                    if !above {
                        continue;
                    }
                } else {
                    // Non-egui focus owners (Play-mode Roblox TextBox drawn inside the
                    // viewport) sit beneath Middle/Foreground/Tooltip HUD overlays.
                    if matches!(layer.order, eframe::egui::Order::Background) {
                        continue;
                    }
                }
                if !m.areas().is_visible(&layer) {
                    continue;
                }
                if let Some(rect) = m.area_rect(layer.id) {
                    let t = ctx.layer_transform_to_global(layer).unwrap_or_default();
                    let g = t * rect;
                    if g.is_positive() && g.intersects(s.field_rect) {
                        out.push(g);
                    }
                }
            }
            out
        });
        // Also append any explicit overlay rects registered for this frame (e.g. Script
        // Editor inline pills/popups rendered on the same layer).
        ctx.data(|d| {
            let f = d
                .get_temp::<u64>(eframe::egui::Id::new("rustudio_ios_text_overlay_rects_frame"))
                .unwrap_or(0);
            if f == frame_nr {
                if let Some(extra) = d.get_temp::<Vec<eframe::egui::Rect>>(eframe::egui::Id::new(
                    "rustudio_ios_text_overlay_rects",
                )) {
                    for r in extra {
                        if r.is_positive() && r.intersects(s.field_rect) {
                            overlays.push(r);
                        }
                    }
                }
            }
        });

        let autocorrect = is_autocorrect_enabled_for_frame(ctx);
        let (fp, json) = build_ios_text_selection_payload(
            s,
            effective_want_keyboard,
            autocorrect,
            -lift_delta,
            ctx.zoom_factor(),
            &overlays,
        );
        if !st.had_synced_snapshot || st.last_sync_fingerprint != fp {
            st.had_synced_snapshot = true;
            st.last_sync_fingerprint = fp;
            rustudio_core::ios_ffi::sync_text_selection(&json);
        }
    } else if st.had_synced_snapshot {
        st.had_synced_snapshot = false;
        st.last_sync_fingerprint = 0;
        rustudio_core::ios_ffi::clear_text_selection();
    }
}

/// Logs lightweight, zero-PII IME focus-loss / inset-crossing transitions on
/// iOS so keyboard issues show up directly in mobile telemetry logs.
#[cfg(target_os = "ios")]
pub fn track_ios_ime_telemetry(ctx: &eframe::egui::Context) {
    use std::sync::Mutex;
    struct IosImeDiag {
        last_focused: Option<eframe::egui::Id>,
        last_ime_open: bool,
        last_shown_at: Option<std::time::Instant>,
    }
    static IOS_DIAG: Mutex<IosImeDiag> = Mutex::new(IosImeDiag {
        last_focused: None,
        last_ime_open: false,
        last_shown_at: None,
    });
    let ime_h = rustudio_core::ios_ffi::ime_height_dp();
    let ime_open = ime_h > 40.0;
    let focused = ctx.memory(|m| m.focused());
    let o_ime = ctx.output(|o| o.ime.is_some());
    let te_foc = ctx.text_edit_focused();
    let Ok(mut st) = IOS_DIAG.lock() else { return };
    if ime_open != st.last_ime_open {
        let ms = st.last_shown_at.map(|t| t.elapsed().as_millis()).unwrap_or(0);
        rustudio_core::android_telemetry::push(
            "ime",
            &format!(
                "ime_h open={}->{ime_open} h={ime_h:.0} foc={focused:?} o_ime={o_ime} te_foc={te_foc} since_ms={ms}",
                st.last_ime_open,
            ),
        );
        st.last_ime_open = ime_open;
    }
    if focused != st.last_focused {
        if let Some(prev) = st.last_focused {
            if focused.is_none() && (ime_open || st.last_shown_at.is_some_and(|t| t.elapsed().as_secs() < 5)) {
                let (any_click, any_press, esc, enter, touches, ptr) = ctx.input(|i| {
                    (
                        i.pointer.any_click(),
                        i.pointer.any_pressed(),
                        i.key_pressed(eframe::egui::Key::Escape),
                        i.key_pressed(eframe::egui::Key::Enter),
                        i.any_touches(),
                        i.pointer.interact_pos().or(i.pointer.latest_pos()),
                    )
                });
                let lift = ctx
                    .data(|d| d.get_temp::<f32>(eframe::egui::Id::new("ios_keyboard_lift")))
                    .unwrap_or(0.0);
                let prev_rect = ctx.read_response(prev).map(|r| r.rect);
                let ms = st.last_shown_at.map(|t| t.elapsed().as_millis()).unwrap_or(0);
                rustudio_core::android_telemetry::push(
                    "ime",
                    &format!(
                        "focus_drop prev={prev:?} h={ime_h:.0} since_ms={ms} o_ime={o_ime} te_foc={te_foc} clk={any_click} prs={any_press} esc={esc} ent={enter} tch={touches} lift={lift:.1} ptr={ptr:?} rect={prev_rect:?}"
                    ),
                );
            }
        }
        if focused.is_some() && (o_ime || te_foc) {
            st.last_shown_at = Some(std::time::Instant::now());
        }
        st.last_focused = focused;
    }
}

/// Edge-triggered, debounced Android soft-keyboard controller backed by
/// `RustudioActivity`'s `ImeBridgeView`. Shares state with `show_keyboard_now`
/// and `hide_keyboard_now` so manual show/hide calls never desync debounce
/// tracking, and syncs user-initiated keyboard dismissal back to egui focus.
#[cfg(target_os = "android")]
pub fn sync_android_keyboard(ctx: &eframe::egui::Context) {
    let focused = ctx.memory(|m| m.focused());
    let focused_is_readonly_select =
        focused == Some(eframe::egui::Id::new(crate::assistant::ui::ASSISTANT_SELECT_EDIT_ID));
    let script_ime_suppressed = ctx.data(|d| {
        d.get_temp::<u64>(eframe::egui::Id::new(
            crate::script_editor::SCRIPT_IME_SUPPRESSED_FRAME_KEY,
        ))
    }) == Some(ctx.cumulative_frame_nr());
    let o_ime = ctx.output(|o| o.ime.is_some());
    let te_foc = ctx.text_edit_focused();
    let wants_ime = !focused_is_readonly_select && !script_ime_suppressed && (o_ime || te_foc);
    // Poll IME inset height so external dismissals (e.g. Android back/chevron
    // on Start Page or floating windows) always latch `inputBlurred`.
    let ime_h = rustudio_core::android_ffi::ime_height_dp();
    let ime_open = ime_h > 40.0;
    let ffi_blurred = rustudio_core::android_ffi::take_input_blurred();

    let Ok(mut st) = android_ime_state::STATE.lock() else { return };
    let since_show_ms = st.shown_at.map(|t| t.elapsed().as_millis()).unwrap_or(0);
    if ime_open != st.last_ime_open {
        rustudio_core::android_telemetry::push(
            "ime",
            &format!(
                "ime_h open={}->{ime_open} h={ime_h:.0} shown={} foc={focused:?} o_ime={o_ime} te_foc={te_foc} since_ms={since_show_ms}",
                st.last_ime_open, st.shown,
            ),
        );
        st.last_ime_open = ime_open;
    }
    let blurred = ffi_blurred || std::mem::take(&mut st.pending_blur);
    if blurred {
        let applied = st.shown
            && (!wants_ime
                || st.shown_at.is_none_or(|t| t.elapsed() > std::time::Duration::from_millis(450)));
        rustudio_core::android_telemetry::push(
            "ime",
            &format!(
                "blur applied={applied} h={ime_h:.0} since_ms={since_show_ms} shown={} foc={focused:?}",
                st.shown,
            ),
        );
        if applied {
            st.shown = false;
            st.shown_at = None;
            st.hide_since = None;
            st.last_focused = None;
            st.just_shown_now = false;
            st.logged_focus_drop = false;
            ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
            return;
        }
    }

    if wants_ime {
        st.hide_since = None;
        st.logged_focus_drop = false;
        let just_shown = std::mem::take(&mut st.just_shown_now);
        if !st.shown {
            st.shown = true;
            st.shown_at = Some(std::time::Instant::now());
            st.last_focused = focused;
            rustudio_core::android_telemetry::push(
                "ime",
                &format!("show foc={focused:?} h={ime_h:.0} o_ime={o_ime} te_foc={te_foc}"),
            );
            rustudio_core::android_ffi::show_keyboard();
        } else if just_shown {
            // `show_keyboard_now()` already opened the keyboard earlier this frame;
            // adopt `focused` without issuing a duplicate `showKeyboard()` call.
            st.last_focused = focused;
        } else if focused != st.last_focused {
            // Focus switched directly between two text inputs while the soft
            // keyboard remained open: restart the IME session so stale
            // composing text from the old widget cannot backspace into the new.
            let prev = st.last_focused;
            st.last_focused = focused;
            rustudio_core::android_telemetry::push(
                "ime",
                &format!("restart prev={prev:?} next={focused:?} h={ime_h:.0} since_ms={since_show_ms}"),
            );
            rustudio_core::android_ffi::show_keyboard();
        }
        // `RustudioActivity` wakes the event loop directly via
        // `nativeImeEventsDirty` -> `android_ffi::set_input_wake_callback`,
        // so we do not spin at 30 Hz polling `imeQueue` while idle with the
        // soft keyboard open.
    } else if st.shown {
        st.just_shown_now = false;
        if !st.logged_focus_drop {
            st.logged_focus_drop = true;
            let (any_click, any_press, esc, enter, touches, ptr) = ctx.input(|i| {
                (
                    i.pointer.any_click(),
                    i.pointer.any_pressed(),
                    i.key_pressed(eframe::egui::Key::Escape),
                    i.key_pressed(eframe::egui::Key::Enter),
                    i.any_touches(),
                    i.pointer.interact_pos().or(i.pointer.latest_pos()),
                )
            });
            let lift = ctx
                .data(|d| d.get_temp::<f32>(eframe::egui::Id::new("ios_keyboard_lift")))
                .unwrap_or(0.0);
            let prev = st.last_focused;
            let prev_rect = prev.and_then(|id| ctx.read_response(id)).map(|r| r.rect);
            rustudio_core::android_telemetry::push(
                "ime",
                &format!(
                    "focus_drop prev={prev:?} cur={focused:?} h={ime_h:.0} since_ms={since_show_ms} o_ime={o_ime} te_foc={te_foc} clk={any_click} prs={any_press} esc={esc} ent={enter} tch={touches} lift={lift:.1} ptr={ptr:?} rect={prev_rect:?}"
                ),
            );
        }
        let now = std::time::Instant::now();
        let since = *st.hide_since.get_or_insert(now);
        if now.duration_since(since) >= std::time::Duration::from_millis(180) {
            rustudio_core::android_telemetry::push(
                "ime",
                &format!(
                    "hide reason=debounce prev={:?} h={ime_h:.0} since_ms={since_show_ms}",
                    st.last_focused,
                ),
            );
            st.shown = false;
            st.shown_at = None;
            st.hide_since = None;
            st.last_focused = None;
            st.logged_focus_drop = false;
            rustudio_core::android_ffi::hide_keyboard();
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(60));
        }
    }
}

pub fn keep_keyboard_alive() {
    #[cfg(target_os = "android")]
    {
        rustudio_core::android_ffi::reset_ime_composition();
    }
}
pub fn show_keyboard_now() {
    #[cfg(target_os = "ios")]
    {
        ios_ime_state::note_shown();
        rustudio_core::android_telemetry::push("ime", "show_now ios");
        rustudio_core::ios_ffi::show_keyboard();
    }
    #[cfg(target_os = "android")]
    {
        android_ime_state::note_shown();
        rustudio_core::android_telemetry::push("ime", "show_now android");
        rustudio_core::android_ffi::show_keyboard();
    }
}
pub fn hide_keyboard_now() {
    #[cfg(target_os = "ios")]
    {
        ios_ime_state::note_hidden();
        rustudio_core::android_telemetry::push("ime", "hide_now ios");
        rustudio_core::ios_ffi::hide_keyboard();
    }
    #[cfg(target_os = "android")]
    {
        android_ime_state::note_hidden();
        rustudio_core::android_telemetry::push("ime", "hide_now android");
        rustudio_core::android_ffi::hide_keyboard();
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Some(doc) = win.document() {
                if let Some(el) = doc.active_element() {
                    let tag = el.tag_name();
                    let is_text_input = tag.eq_ignore_ascii_case("INPUT")
                        || tag.eq_ignore_ascii_case("TEXTAREA")
                        || wasm_bindgen::JsCast::dyn_ref::<web_sys::HtmlElement>(&el)
                            .is_some_and(|h| h.is_content_editable());
                    if is_text_input {
                        if let Ok(html) = wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlElement>(el) {
                            let _ = html.blur();
                        }
                    }
                }
            }
        }
    }
}
pub fn push_ime_text(_text: String) {}

/// Hides or restores the platform's native keyboard accessory bar (iOS
/// `inputAccessoryView` / iPadOS `inputAssistantItem`) when Rustudio renders
/// its own script-editor toolbar directly above the keyboard.
pub fn set_native_keyboard_accessory_hidden(hidden: bool) {
    let prev = NATIVE_KEYBOARD_ACCESSORY_HIDDEN.swap(hidden, Ordering::Relaxed);
    if prev != hidden {
        #[cfg(target_os = "ios")]
        rustudio_core::ios_ffi::set_keyboard_accessory_hidden(hidden);
    }
}

/// Toggles OS soft-keyboard autocorrect / predictive suggestions (enabled for
/// natural-language inputs like the AI Assistant chat composer; disabled for
/// code, identifiers, and search inputs).
pub fn set_keyboard_autocorrect(enabled: bool) {
    let prev = KEYBOARD_AUTOCORRECT_ENABLED.swap(enabled, Ordering::Relaxed);
    if prev != enabled {
        #[cfg(target_os = "ios")]
        rustudio_core::ios_ffi::set_keyboard_autocorrect(enabled);
        #[cfg(target_os = "android")]
        rustudio_core::android_ffi::set_keyboard_autocorrect(enabled);
    }
}

/// Publishes canvas-CSS-pixel rectangles `[x0, y0, x1, y1]` for text-editable
/// Roblox GUI objects (`single_tap`: `TextBox` / active inline edit;
/// `double_tap`: Edit-mode `TextLabel` / `TextButton`) so mobile web browsers
/// (especially iOS / iPadOS Safari) can synchronously focus `eframe`'s hidden
/// `text_agent` `<input>` inside `touchend` even on fast taps or release-triggered
/// clicks. Cached so JS is only touched when the rectangles change.
pub fn sync_web_text_rects(single_tap: &[[f32; 4]], double_tap: &[[f32; 4]]) {
    #[cfg(target_arch = "wasm32")]
    {
        use std::cell::RefCell;
        thread_local! {
            static LAST: RefCell<(Vec<[u32; 4]>, Vec<[u32; 4]>)> = const { RefCell::new((Vec::new(), Vec::new())) };
        }
        let quant = |rects: &[[f32; 4]]| -> Vec<[u32; 4]> {
            rects
                .iter()
                .map(|r| r.map(|v| (v.round().clamp(-32768.0, 32768.0) as i32) as u32))
                .collect()
        };
        let q_single = quant(single_tap);
        let q_double = quant(double_tap);
        let changed = LAST.with(|cell| {
            let mut prev = cell.borrow_mut();
            if prev.0 == q_single && prev.1 == q_double {
                false
            } else {
                prev.0 = q_single;
                prev.1 = q_double;
                true
            }
        });
        if !changed {
            return;
        }
        if let Some(win) = web_sys::window() {
            let to_js = |rects: &[[f32; 4]]| -> js_sys::Array {
                let arr = js_sys::Array::new_with_length((rects.len() * 4) as u32);
                for (i, r) in rects.iter().enumerate() {
                    let base = (i * 4) as u32;
                    arr.set(base, wasm_bindgen::JsValue::from_f64(r[0] as f64));
                    arr.set(base + 1, wasm_bindgen::JsValue::from_f64(r[1] as f64));
                    arr.set(base + 2, wasm_bindgen::JsValue::from_f64(r[2] as f64));
                    arr.set(base + 3, wasm_bindgen::JsValue::from_f64(r[3] as f64));
                }
                arr
            };
            let _ = js_sys::Reflect::set(&win, &"__rswTextRects".into(), &to_js(single_tap));
            let _ = js_sys::Reflect::set(&win, &"__rswDoubleTapTextRects".into(), &to_js(double_tap));
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    let _ = (single_tap, double_tap);
}

pub fn set_orientation(mode: u8) {
    let clamped = mode.min(3);
    ORIENTATION_MODE.store(clamped, Ordering::Relaxed);
    #[cfg(target_os = "ios")]
    rustudio_core::ios_ffi::set_orientation(clamped);
    #[cfg(target_os = "android")]
    rustudio_core::android_ffi::set_orientation(clamped);
}

pub fn orientation_mode() -> u8 {
    ORIENTATION_MODE.load(Ordering::Relaxed)
}

pub fn orientation_label(mode: u8) -> &'static str {
    match mode {
        1 => "Landscape",
        2 => "Portrait",
        3 => "Locked",
        _ => "Auto",
    }
}

pub fn set_haptics_enabled(enabled: bool) {
    HAPTICS_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn haptics_enabled() -> bool {
    HAPTICS_ENABLED.load(Ordering::Relaxed)
}

pub fn haptic(kind: HapticKind) {
    if !HAPTICS_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    #[cfg(target_os = "ios")]
    {
        rustudio_core::ios_ffi::haptic(kind as u8);
    }
    #[cfg(target_os = "android")]
    {
        rustudio_core::android_ffi::haptic(kind as u8);
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Ok(fn_val) = js_sys::Reflect::get(&win, &"__rswHaptic".into()) {
                if let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(fn_val) {
                    let _ = func.call1(&wasm_bindgen::JsValue::NULL, &wasm_bindgen::JsValue::from(kind as u32));
                }
            }
        }
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    let _ = kind;
}

pub fn clipboard_set(text: &str) {
    last_clipboard(|last| *last = text.to_string());
    #[cfg(target_os = "ios")]
    rustudio_core::ios_ffi::clipboard_set(text);
    #[cfg(target_os = "android")]
    rustudio_core::android_ffi::clipboard_set(text);
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Ok(fn_val) = js_sys::Reflect::get(&win, &"__rswCopyText".into()) {
                if let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(fn_val) {
                    let _ = func.call1(&wasm_bindgen::JsValue::NULL, &wasm_bindgen::JsValue::from_str(text));
                }
            }
        }
    }
}

/// Non-blocking check for whether Paste actions should appear enabled.
/// Never invokes interactive browser prompts (`window.prompt`) on `wasm32`,
/// and never blocks `android_main` on a UI-thread `CountDownLatch` or triggers
/// Android 12+ clipboard-access toasts on Android.
pub fn has_clipboard_text() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        // On Web, reading the system clipboard synchronously is impossible
        // without opening a modal `window.prompt`; keep Paste buttons enabled
        // so only an explicit user Paste click triggers `__rswPromptPaste`.
        return true;
    }
    #[cfg(target_os = "android")]
    {
        return rustudio_core::android_ffi::has_clipboard_text()
            || last_clipboard(|last| !last.is_empty());
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    {
        clipboard_get().is_some()
    }
}

pub fn clipboard_get() -> Option<String> {
    #[cfg(target_os = "ios")]
    if let Some(s) = rustudio_core::ios_ffi::clipboard_get() {
        last_clipboard(|last| last.clone_from(&s));
        return Some(s);
    }
    #[cfg(target_os = "android")]
    if let Some(s) = rustudio_core::android_ffi::clipboard_get() {
        last_clipboard(|last| last.clone_from(&s));
        return Some(s);
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Ok(fn_val) = js_sys::Reflect::get(&win, &"__rswPromptPaste".into()) {
                if let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(fn_val) {
                    if let Ok(v) = func.call0(&wasm_bindgen::JsValue::NULL) {
                        if let Some(s) = v.as_string() {
                            if !s.trim().is_empty() {
                                return Some(s);
                            }
                        }
                    }
                }
            }
        }
    }
    last_clipboard(|last| (!last.is_empty()).then(|| last.clone()))
}

pub fn share_text(title: &str, text: &str) -> bool {
    clipboard_set(text);
    #[cfg(target_os = "ios")]
    {
        return rustudio_core::ios_ffi::share_text(title, text);
    }
    #[cfg(target_os = "android")]
    {
        return rustudio_core::android_ffi::share_text(title, text);
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Ok(fn_val) = js_sys::Reflect::get(&win, &"__rswShareText".into()) {
                if let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(fn_val) {
                    if let Ok(v) = func.call2(
                        &wasm_bindgen::JsValue::NULL,
                        &wasm_bindgen::JsValue::from_str(title),
                        &wasm_bindgen::JsValue::from_str(text),
                    ) {
                        return v.as_bool().unwrap_or(false);
                    }
                }
            }
        }
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    let _ = (title, text);
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    false
}

pub fn open_url(url: &str) {
    #[cfg(target_os = "ios")]
    rustudio_core::ios_ffi::open_url(url);
    #[cfg(target_os = "android")]
    rustudio_core::android_ffi::open_url(url);
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            let _ = win.open_with_url_and_target(url, "_blank");
        }
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    {
        let _ = url;
    }
}

/// Persists the customizable Mobile UI layout in `localStorage` on web, or disk on native.
pub fn save_mobile_layout(layout: &rustudio_core::mobile_layout::MobileLayoutConfig) {
    #[cfg(target_arch = "wasm32")]
    {
        if let Ok(json) = layout.to_json_pretty() {
            if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
                let _ = storage.set_item("rustudio_mobile_layout_v1", &json);
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        layout.save_to_disk();
    }
}

/// Loads the saved customizable Mobile UI layout from `localStorage` on web, or disk on native.
pub fn load_mobile_layout() -> rustudio_core::mobile_layout::MobileLayoutConfig {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
            if let Ok(Some(raw)) = storage.get_item("rustudio_mobile_layout_v1") {
                let saved_version = serde_json::from_str::<serde_json::Value>(&raw)
                    .ok()
                    .and_then(|v| v.get("version")?.as_u64())
                    .unwrap_or(1) as u32;
                if let Ok(mut prev) = rustudio_core::mobile_layout::MobileLayoutConfig::decode_import(&raw) {
                    if prev.layout.migrate_saved(saved_version) {
                        save_mobile_layout(&prev.layout);
                    }
                    return prev.layout;
                }
            }
        }
        return rustudio_core::mobile_layout::MobileLayoutConfig::default_ergonomic();
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        rustudio_core::mobile_layout::MobileLayoutConfig::load_or_default()
    }
}

/// Detects whether the current browser is a touch-primary phone/tablet with no
/// fine mouse pointer (ignores `?mobile=0` UI layout overrides).
pub fn is_touch_browser() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Ok(fn_val) = js_sys::Reflect::get(&win, &"__rswIsMobile".into()) {
                if let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(fn_val) {
                    if let Ok(v) = func.call0(&wasm_bindgen::JsValue::NULL) {
                        return v.as_bool().unwrap_or(false);
                    }
                }
            }
        }
    }
    false
}

#[cfg(target_arch = "wasm32")]
pub fn web_layout_override() -> Option<bool> {
    let search = web_sys::window()?.location().search().ok()?;
    search.trim_start_matches('?').split('&').find_map(|p| match p {
        "mobile=1" | "mobile=true" => Some(true),
        "mobile=0" | "mobile=false" => Some(false),
        _ => None,
    })
}

/// Detects whether the current browser should default to Mobile UI (a touch
/// phone, or explicitly requested via `?mobile=1` / suppressed via `?mobile=0`).
/// iPads and >=600dp Android tablets default to Desktop Studio layout while
/// keeping `is_touch_browser() == true`.
pub fn detect_mobile_browser() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(forced) = web_layout_override() {
            return forced;
        }
        if let Some(win) = web_sys::window() {
            if !is_touch_browser() {
                return false;
            }
            let nav = win.navigator();
            let ua = nav.user_agent().unwrap_or_default();
            let is_ipad = ua.contains("iPad")
                || (ua.contains("Macintosh") && nav.max_touch_points() > 1);
            if is_ipad {
                return false;
            }
            if ua.contains("Android") {
                let sw = js_sys::Reflect::get(&win, &"screen".into())
                    .ok()
                    .and_then(|s| {
                        let w = js_sys::Reflect::get(&s, &"width".into()).ok()?.as_f64()? as f32;
                        let h = js_sys::Reflect::get(&s, &"height".into()).ok()?.as_f64()? as f32;
                        (w > 0.0 && h > 0.0).then(|| w.min(h))
                    })
                    .unwrap_or_else(|| {
                        let w = win.inner_width().ok().and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                        let h = win.inner_height().ok().and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                        w.min(h)
                    });
                if rustudio_core::rustudio_settings::android_prefers_desktop_ui(sw) {
                    return false;
                }
            }
            return true;
        }
    }
    is_touch_browser()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_insets_for_zoom_compensates_for_ui_scale() {
        // A 40dp left camera cutout at 0.8x UI zoom spans 50 egui logical pts.
        let scaled = scale_insets_for_zoom([40.0, 0.0, 0.0, 16.0], 0.8);
        assert!((scaled[0] - 50.0).abs() < 1e-4);
        assert_eq!(scaled[1], 0.0);
        assert_eq!(scaled[2], 0.0);
        assert!((scaled[3] - 20.0).abs() < 1e-4);

        // Zoom clamped below 0.5 and invalid/negative values handled safely.
        let clamped = scale_insets_for_zoom([30.0, -5.0, f32::NAN, 10.0], 0.1);
        assert!((clamped[0] - 60.0).abs() < 1e-4);
        assert_eq!(clamped[1], 0.0);
        assert_eq!(clamped[2], 0.0);
        assert!((clamped[3] - 20.0).abs() < 1e-4);

        let nan_zoom = scale_insets_for_zoom([24.0, 12.0, 0.0, 0.0], f32::NAN);
        assert_eq!(nan_zoom, [24.0, 12.0, 0.0, 0.0]);
    }

    #[test]
    fn scale_ime_height_for_zoom_compensates_for_mobile_ui_scale() {
        // iPhone default zoom is 0.85: a 370pt keyboard + toolbar occupies
        // ~435.3 egui logical points.
        let scaled = scale_ime_height_for_zoom(370.0, 0.85);
        assert!((scaled - (370.0 / 0.85)).abs() < 1e-3);

        // Zoom below 0.5 clamps to 0.5; invalid inputs return 0.
        assert!((scale_ime_height_for_zoom(300.0, 0.1) - 600.0).abs() < 1e-4);
        assert_eq!(scale_ime_height_for_zoom(-10.0, 0.85), 0.0);
        assert_eq!(scale_ime_height_for_zoom(f32::NAN, 0.85), 0.0);
        assert_eq!(scale_ime_height_for_zoom(240.0, f32::NAN), 240.0);
    }

    #[test]
    fn inset_rect_shrinks_and_clamps_non_empty() {
        let full = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(800.0, 400.0));
        let safe = inset_rect(full, [48.0, 24.0, 12.0, 16.0]);
        assert_eq!(safe.min, egui::pos2(48.0, 24.0));
        assert_eq!(safe.max, egui::pos2(788.0, 384.0));

        // Zero insets preserve the exact rect.
        assert_eq!(inset_rect(full, [0.0; 4]), full);

        // Extreme insets still keep a valid positive rect inside `full`.
        let tiny = inset_rect(full, [999.0, 999.0, 999.0, 999.0]);
        assert!(tiny.is_positive());
        assert!(full.contains_rect(tiny));
    }

    #[test]
    fn autocorrect_flag_is_scoped_to_current_frame() {
        let ctx = egui::Context::default();
        let mut saw_frame1 = false;
        let mut saw_frame2 = false;
        let mut out1 = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(!is_autocorrect_enabled_for_frame(ui.ctx()));
            mark_autocorrect_enabled_for_frame(ui.ctx());
            saw_frame1 = is_autocorrect_enabled_for_frame(ui.ctx());
        });
        out1.textures_delta.clear();
        assert!(saw_frame1);
        let mut out2 = ctx.run_ui(egui::RawInput::default(), |ui| {
            // Next frame without opt-in must default back to false (scripts stay raw).
            saw_frame2 = is_autocorrect_enabled_for_frame(ui.ctx());
        });
        out2.textures_delta.clear();
        assert!(!saw_frame2);
    }

    #[test]
    fn ios_text_selection_payload_fingerprint_tracks_middle_row_caret_geometry() {
        use eframe::egui::widgets::text_edit::{RustudioFocusedTextRow, RustudioFocusedTextSnapshot};
        let mut snap = RustudioFocusedTextSnapshot {
            frame: 1,
            widget_id: egui::Id::new("script_edit"),
            layer_id: egui::LayerId::new(egui::Order::Middle, egui::Id::new("editor")),
            editable: true,
            multiline: true,
            password: false,
            field_rect: egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(320.0, 240.0)),
            window_base_char: 0,
            total_chars: 11,
            text: "aaa\nbbb\nccc".into(),
            sel_start_utf16: 6,
            sel_end_utf16: 6,
            sel_start_char: 6,
            sel_end_char: 6,
            rows: vec![
                RustudioFocusedTextRow {
                    rect: egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(24.0, 16.0)),
                    start_utf16: 0,
                    end_utf16: 3,
                    ends_with_newline: true,
                    x_offsets: vec![10.0, 18.0, 26.0, 34.0],
                },
                RustudioFocusedTextRow {
                    rect: egui::Rect::from_min_size(egui::pos2(10.0, 26.0), egui::vec2(24.0, 16.0)),
                    start_utf16: 4,
                    end_utf16: 7,
                    ends_with_newline: true,
                    x_offsets: vec![10.0, 18.0, 26.0, 34.0],
                },
                RustudioFocusedTextRow {
                    rect: egui::Rect::from_min_size(egui::pos2(10.0, 42.0), egui::vec2(24.0, 16.0)),
                    start_utf16: 8,
                    end_utf16: 11,
                    ends_with_newline: false,
                    x_offsets: vec![10.0, 18.0, 26.0, 34.0],
                },
            ],
            keep_selection_responder: false,
            requires_egui_focus: true,
        };
        let (fp1, _) = build_ios_text_selection_payload(&snap, true, false, 0.0, 1.0, &[]);
        // Mutate only the middle row's caret glyph X offset (first & last rows unchanged).
        snap.rows[1].x_offsets[2] = 28.0;
        let (fp2, _) = build_ios_text_selection_payload(&snap, true, false, 0.0, 1.0, &[]);
        assert_ne!(fp1, fp2, "middle-row caret X change must invalidate sync fingerprint");

        // Non-positive field_rect must not claim native caret ownership (egui keeps drawing its caret).
        let ctx = egui::Context::default();
        let owner_key = egui::Id::new(eframe::egui::widgets::text_edit::RUSTUDIO_NATIVE_CARET_OWNER_KEY);
        sync_ios_caret_owner(&ctx, Some(&snap), true);
        assert_eq!(ctx.data(|d| d.get_temp::<egui::Id>(owner_key)), Some(snap.widget_id));
        snap.field_rect = egui::Rect::ZERO;
        sync_ios_caret_owner(&ctx, Some(&snap), true);
        assert_eq!(ctx.data(|d| d.get_temp::<egui::Id>(owner_key)), None);
    }
}
