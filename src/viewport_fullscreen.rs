//! Immersive desktop viewport. The dock tree is never resized or replaced:
//! app.rs simply skips drawing it until the original window is restored.

use std::collections::BTreeSet;
use std::time::Duration;

use egui::{Context, Event, Key, KeyboardShortcut, Modifiers, RawInput, ViewportCommand};
use rustudio_core::time::Instant;
use rustudio_engine::theme;

use crate::app::Editor;

const HINT_TIME: Duration = Duration::from_secs(2);
const RESTORE_TIMEOUT: Duration = Duration::from_millis(150);

pub(crate) fn supported() -> bool {
    !cfg!(target_arch = "wasm32")
}

/// Desktop OS windows toggle OS-level fullscreen via the window manager.
/// Android and iOS surfaces are already edge-to-edge and ignore or reject
/// `ViewportCommand::Fullscreen`, so fullscreen hides editor chrome in-place.
fn manages_os_window() -> bool {
    !cfg!(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
}

/// Touch/mobile environments may have no hardware keyboard (`F11` / `Esc`),
/// so keep a compact floating exit button reachable while chrome is hidden.
fn needs_touch_exit() -> bool {
    cfg!(any(target_os = "android", target_os = "ios"))
        || rustudio_core::rustudio_settings::mobile_ui()
        || rustudio_core::rustudio_settings::touch_device()
}

struct Session {
    entered: Instant,
    window_was_fullscreen: bool,
    game_was_fullscreen: bool,
    was_playing: bool,
    acknowledged: bool,
    original_content_size: egui::Vec2,
}

struct Restoring {
    requested: Instant,
    original_content_size: egui::Vec2,
    fullscreen_content_size: egui::Vec2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Toggle,
    Exit,
    Stop,
}

/// Transient state only: never serialized with the user layout.
#[derive(Default)]
pub(crate) struct State {
    session: Option<Session>,
    pending: Option<Action>,
    swallowed: BTreeSet<Key>,
    reopen_panels: bool,
    save_layout: bool,
    restoring: Option<Restoring>,
}

impl State {
    pub(crate) fn active(&self) -> bool {
        self.session.is_some()
    }

    pub(crate) fn hiding_chrome(&self) -> bool {
        self.active() || self.restoring.is_some()
    }

    /// A close/open confirmation needs the editor immediately.
    pub(crate) fn finish_restoring(&mut self) {
        self.restoring = None;
    }

    pub(crate) fn take_save_layout(&mut self) -> bool {
        std::mem::take(&mut self.save_layout)
    }

    pub(crate) fn take_reopen_panels(&mut self) -> bool {
        std::mem::take(&mut self.reopen_panels)
    }
}

fn matches_binding(binding: KeyboardShortcut, key: Key, mods: Modifiers) -> bool {
    binding.logical_key == key
        && mods.matches_logically(binding.modifiers)
        && mods.shift == binding.modifiers.shift
        && mods.alt == binding.modifiers.alt
}

fn wm_exit_decision(
    manage_window: bool,
    acknowledged: bool,
    focused: bool,
    fullscreen: Option<bool>,
    elapsed: Duration,
) -> (bool, bool) {
    if !manage_window {
        return (false, false);
    }
    let externally_left = acknowledged && focused && fullscreen == Some(false);
    let refused = !acknowledged && focused && fullscreen == Some(false) && elapsed >= HINT_TIME;
    (externally_left, refused)
}

fn restore_ready(
    windowed: bool,
    current_size: egui::Vec2,
    original_size: egui::Vec2,
    fullscreen_size: egui::Vec2,
    elapsed: Duration,
) -> bool {
    if !windowed {
        return false;
    }
    let returned_to_original = (current_size - original_size).length() <= 2.0;
    let left_fullscreen_size = (fullscreen_size - original_size).length() > 2.0
        && (current_size - fullscreen_size).length() > 2.0;
    returned_to_original || left_fullscreen_size || elapsed >= RESTORE_TIMEOUT
}

fn action_for_key(
    bindings: &[(KeyboardShortcut, &'static str)],
    active: bool,
    escape_captured: bool,
    key: Key,
    mods: Modifiers,
) -> Option<Action> {
    // Keep F11 as an emergency exit even if unbound or rebound. Escape is
    // driven by the user's `exit_viewport_fullscreen` binding and left to the
    // game during Play so the in-game Escape menu remains reachable.
    if active && mods.is_none() && key == Key::F11 {
        return Some(Action::Exit);
    }
    for &(binding, action) in bindings {
        if !matches_binding(binding, key, mods) {
            continue;
        }
        match action {
            "full_screen" => return Some(Action::Toggle),
            "exit_viewport_fullscreen" if active && (key != Key::Escape || !escape_captured) => return Some(Action::Exit),
            "stop" if active => return Some(Action::Stop),
            _ => {}
        }
    }
    None
}

impl Editor {
    /// Reserve the immersive shortcuts before the physical key tracker and
    /// game see them, including repeats and the corresponding release.
    pub(crate) fn fullscreen_input(&mut self, raw: &mut RawInput) {
        if raw.viewport_id != egui::ViewportId::ROOT
            || !raw.events.iter().any(|event| matches!(event, Event::Key { .. } | Event::WindowFocused(false)))
        {
            return;
        }
        let active = self.viewport_fullscreen.hiding_chrome();
        let enabled = supported() && !self.start.visible && !self.harness.run.no_ui
            && !self.plugin_bar.shortcuts.open;
        let captured = active
            && (self.game.play_game_input() || (self.game.is_multi_window() && self.game.focused_play_client().is_some()));
        let bindings = if enabled {
            let mut keys = self.ui.shortcuts.global_bindings().to_vec();
            keys.extend_from_slice(self.ui.shortcuts.non_global_bindings());
            keys
        } else {
            Vec::new()
        };
        let state = &mut self.viewport_fullscreen;
        raw.events.retain(|event| {
            match event {
                Event::WindowFocused(false) => {
                    state.swallowed.clear();
                }
                Event::Key { key, physical_key, modifiers, pressed, repeat, .. } => {
                    let physical = physical_key.unwrap_or(*key);
                    if !pressed {
                        return !state.swallowed.remove(&physical);
                    }
                    if state.swallowed.contains(&physical) {
                        return false;
                    }
                    if enabled {
                        if let Some(action) = action_for_key(&bindings, active, captured, *key, *modifiers) {
                            state.swallowed.insert(physical);
                            if !repeat && state.pending.is_none() {
                                state.pending = Some(action);
                            }
                            return false;
                        }
                    }
                }
                _ => {}
            }
            true
        });
    }

    pub(crate) fn toggle_viewport_fullscreen(&mut self, ctx: &Context) {
        if self.viewport_fullscreen.active() {
            self.leave_viewport_fullscreen(ctx);
            return;
        }
        if self.viewport_fullscreen.restoring.is_some() || !supported() || self.start.visible || self.harness.run.no_ui {
            return;
        }
        // Do not interrupt an edit drag/selection transaction mid-gesture.
        if self.drag.is_some() || self.part_drag.is_some() || self.marquee.is_some() {
            return;
        }
        let manage_window = manages_os_window();
        let window_was_fullscreen = if manage_window {
            ctx.input(|i| i.viewport().fullscreen).unwrap_or(self.game.fullscreen)
        } else {
            true
        };
        self.viewport_fullscreen.save_layout = true;
        self.viewport_fullscreen.session = Some(Session {
            entered: Instant::now(),
            window_was_fullscreen,
            game_was_fullscreen: self.game.fullscreen,
            was_playing: self.game.is_playing(),
            acknowledged: !manage_window || window_was_fullscreen,
            original_content_size: ctx.content_rect().size(),
        });
        // Clear editor keyboard focus and popup layers before the game owns
        // the entire root view. The dock's active tabs stay untouched.
        ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
        egui::Popup::close_all(ctx);
        self.ui.viewport_menu_pos = None;
        self.ui.viewport_menu_rect = None;
        self.mobile_ui.menu_open = false;
        self.mobile_ui.insert_open = false;
        self.mobile_ui.open_dropdown = None;
        self.mobile_ui.tool_settings_popover = None;
        self.mobile_ui.context_popover = None;
        self.game.fullscreen = true;
        if manage_window {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
        }
        ctx.request_repaint();
    }

    pub(crate) fn leave_viewport_fullscreen(&mut self, ctx: &Context) {
        let Some(session) = self.viewport_fullscreen.session.take() else { return };
        self.viewport_fullscreen.reopen_panels = true;
        let manage_window = manages_os_window();
        // Do not run DockArea over the fullscreen-sized root during the
        // asynchronous exit resize. The first dock frame uses the old window.
        if manage_window
            && !session.window_was_fullscreen
            && ctx.input(|i| i.viewport().fullscreen) != Some(false)
        {
            self.viewport_fullscreen.restoring = Some(Restoring {
                requested: Instant::now(),
                original_content_size: session.original_content_size,
                fullscreen_content_size: ctx.content_rect().size(),
            });
        }
        self.game.fullscreen = session.game_was_fullscreen;
        self.game.release_game_mouse(ctx);
        if manage_window {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(session.window_was_fullscreen));
        }
        ctx.request_repaint();
    }

    /// Called after the shared Play tick, before any editor chrome is drawn.
    pub(crate) fn fullscreen_dispatch(&mut self, ctx: &Context) {
        match self.viewport_fullscreen.pending.take() {
            Some(Action::Toggle) => self.toggle_viewport_fullscreen(ctx),
            Some(Action::Exit) => self.leave_viewport_fullscreen(ctx),
            Some(Action::Stop) => {
                if self.game.is_playing() {
                    self.stop_play();
                }
                self.leave_viewport_fullscreen(ctx);
            }
            None => {}
        }
        if let Some(restoring) = &self.viewport_fullscreen.restoring {
            let current = ctx.content_rect().size();
            let windowed = ctx.input(|i| i.viewport().fullscreen) != Some(true);
            let elapsed = restoring.requested.elapsed();
            // Compositors (especially tiling WMs) may restore to a different
            // windowed size or keep the same size as fullscreen; avoid stalling
            // chrome restoration waiting for an exact original rect match.
            if restore_ready(windowed, current, restoring.original_content_size, restoring.fullscreen_content_size, elapsed) {
                self.viewport_fullscreen.finish_restoring();
            } else if elapsed >= HINT_TIME {
                self.viewport_fullscreen.finish_restoring();
                self.warn("Viewport Fullscreen: window manager did not confirm exit");
            } else {
                ctx.request_repaint_after(Duration::from_millis(16));
            }
        }
        let Some(session) = self.viewport_fullscreen.session.as_mut() else { return };
        let manage_window = manages_os_window();
        let (fullscreen, focused) = ctx.input(|i| (i.viewport().fullscreen, i.focused));
        if !manage_window || fullscreen == Some(true) {
            session.acknowledged = true;
        }
        // Do not mistake the asynchronous entry resize (or alt-tab) for exit.
        let (externally_left, refused) = wm_exit_decision(
            manage_window,
            session.acknowledged,
            focused,
            fullscreen,
            session.entered.elapsed(),
        );
        let stopped = session.was_playing && !self.game.is_playing();
        session.was_playing |= self.game.is_playing();
        if refused {
            self.warn("Viewport Fullscreen was not accepted by the window manager");
        }
        if externally_left || refused || stopped || self.start.visible || !supported() || !self.game.fullscreen {
            self.leave_viewport_fullscreen(ctx);
        }
    }

    pub(crate) fn fullscreen_hint(&mut self, ctx: &Context) {
        let Some(session) = &self.viewport_fullscreen.session else { return };
        let elapsed = session.entered.elapsed();
        if needs_touch_exit() {
            let screen = ctx.content_rect();
            let insets = crate::android_bridge::safe_insets_for(ctx);
            let pill_w = 68.0;
            let pill_h = 30.0;
            let pos = egui::pos2(
                (screen.max.x - insets[2].max(10.0) - pill_w).max(screen.min.x + insets[0].max(8.0)),
                screen.min.y + insets[1].max(10.0),
            );
            let mut exit_clicked = false;
            egui::Area::new(egui::Id::new("viewport_fullscreen_exit"))
                .order(egui::Order::Foreground)
                .fixed_pos(pos)
                .constrain(false)
                .show(ctx, |ui| {
                    let bg = theme::panel_dark().gamma_multiply(0.80);
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(pill_w, pill_h), egui::Sense::click());
                    let fill = if resp.is_pointer_button_down_on() {
                        theme::accent()
                    } else {
                        bg
                    };
                    let fg = if resp.is_pointer_button_down_on() {
                        theme::text_on(fill)
                    } else {
                        theme::text()
                    };
                    ui.painter().rect(
                        rect,
                        egui::CornerRadius::same(15),
                        fill,
                        egui::Stroke::new(1.0, theme::divider().gamma_multiply(0.85)),
                        egui::StrokeKind::Inside,
                    );
                    let icon_r = egui::Rect::from_center_size(
                        egui::pos2(rect.min.x + 17.0, rect.center().y),
                        egui::vec2(14.0, 14.0),
                    );
                    rustudio_engine::ti::paint(ui.painter(), icon_r, "minimize", fg);
                    ui.painter().text(
                        egui::pos2(rect.min.x + 29.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        "Exit",
                        egui::FontId::proportional(12.5),
                        fg,
                    );
                    if resp.clicked() {
                        exit_clicked = true;
                    }
                });
            if exit_clicked {
                crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                self.leave_viewport_fullscreen(ctx);
            }
            return;
        }
        if elapsed >= HINT_TIME {
            return;
        }
        // Painted only, so it cannot take game mouse/keyboard input.
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("viewport_fullscreen_hint")));
        let text = painter.layout_no_wrap("F11 to exit fullscreen".into(), egui::FontId::proportional(14.0), theme::text());
        let rect = egui::Rect::from_center_size(
            egui::pos2(ctx.content_rect().center().x, ctx.content_rect().top() + 30.0),
            text.size() + egui::vec2(24.0, 12.0),
        );
        painter.rect_filled(rect, 6.0, theme::panel_dark());
        painter.galley(rect.center() - text.size() * 0.5, text, theme::text());
        ctx.request_repaint_after(HINT_TIME.saturating_sub(elapsed));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bindings() -> [(KeyboardShortcut, &'static str); 3] {
        [
            (KeyboardShortcut::new(Modifiers::NONE, Key::F11), "full_screen"),
            (KeyboardShortcut::new(Modifiers::NONE, Key::Escape), "exit_viewport_fullscreen"),
            (KeyboardShortcut::new(Modifiers::SHIFT, Key::F5), "stop"),
        ]
    }

    #[test]
    fn fullscreen_shortcuts_respect_game_capture_and_unbinding() {
        let b = bindings();
        assert_eq!(action_for_key(&b, false, false, Key::F11, Modifiers::NONE), Some(Action::Toggle));
        assert_eq!(action_for_key(&b, false, false, Key::Escape, Modifiers::NONE), None);
        assert_eq!(action_for_key(&b, true, false, Key::Escape, Modifiers::NONE), Some(Action::Exit));
        assert_eq!(action_for_key(&b, true, true, Key::Escape, Modifiers::NONE), None);
        assert_eq!(action_for_key(&b, true, true, Key::F11, Modifiers::NONE), Some(Action::Exit));
        assert_eq!(action_for_key(&b, true, true, Key::F5, Modifiers::SHIFT), Some(Action::Stop));
        assert_eq!(action_for_key(&b, true, true, Key::W, Modifiers::NONE), None);
        // Unbinding Escape removes Escape exit while F11 stays an emergency exit.
        assert_eq!(action_for_key(&[], true, false, Key::Escape, Modifiers::NONE), None);
        assert_eq!(action_for_key(&[], true, true, Key::F11, Modifiers::NONE), Some(Action::Exit));
    }

    #[test]
    fn restore_ready_handles_tiling_and_floating_wms() {
        let orig = egui::vec2(1280.0, 720.0);
        let full = egui::vec2(1920.0, 1080.0);
        // Still fullscreen: wait.
        assert!(!restore_ready(false, full, orig, full, Duration::from_millis(10)));
        // Windowed, not resized yet: wait briefly.
        assert!(!restore_ready(true, full, orig, full, Duration::from_millis(10)));
        // Floating WM restored exact original size: immediate.
        assert!(restore_ready(true, orig, orig, full, Duration::from_millis(10)));
        // Tiling WM restored to a different tiled size: immediate.
        assert!(restore_ready(true, egui::vec2(960.0, 1080.0), orig, full, Duration::from_millis(10)));
        // Single tiled window whose original size already matched fullscreen: immediate once windowed.
        assert!(restore_ready(true, full, full, full, Duration::from_millis(10)));
        // Short fallback timeout prevents multi-second stalls.
        assert!(restore_ready(true, full, orig, full, RESTORE_TIMEOUT));
    }

    #[test]
    fn fullscreen_is_transient_by_default() {
        let mut state = State::default();
        assert!(!state.active());
        assert!(!state.hiding_chrome());
        assert!(!state.take_reopen_panels());
        state.reopen_panels = true;
        assert!(state.take_reopen_panels());
        assert!(!state.take_reopen_panels());
    }

    #[test]
    fn mobile_in_place_fullscreen_ignores_wm_state() {
        // On Android/iOS (`manage_window = false`), `viewport().fullscreen` is
        // never driven by a desktop WM and must not trigger refusal/exit.
        assert_eq!(wm_exit_decision(false, false, true, Some(false), HINT_TIME), (false, false));
        assert_eq!(wm_exit_decision(false, true, true, Some(false), Duration::ZERO), (false, false));
        // Desktop WM refusal & external exit continue working as before.
        assert_eq!(wm_exit_decision(true, false, true, Some(false), HINT_TIME), (false, true));
        assert_eq!(wm_exit_decision(true, true, true, Some(false), Duration::ZERO), (true, false));
    }
}
