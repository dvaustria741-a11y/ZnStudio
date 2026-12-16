//! Local clip commands shared by the timeline, rig viewport and touch menu.
use super::{
    history,
    model::{EasingDirection, EasingStyle, KeyInterpolationMode, KeyframePatch},
    ops, playback, selection,
    state::{
        is_selection_empty, ActiveDialog, Clipboard, EditorMode, EditorState, PlayState, ToolMode,
    },
};
use egui::{Context, Event, Key, KeyboardShortcut, Modifiers};

#[derive(Clone, Copy)]
enum Action {
    Reset(ops::Reset),
    Interpolate(KeyInterpolationMode),
    Insert,
    SelectFrame,
    Play,
    Reverse,
    Loop,
    Tool,
    Space,
    Step(i32),
    Jump(bool),
    Boundary(bool),
    Fit,
    Undo,
    Redo,
    Copy,
    Cut,
    Paste,
    Delete,
    SelectAll,
}

use Action::*;
const NONE: Modifiers = Modifiers::NONE;
const SHIFT: Modifiers = Modifiers::SHIFT;
const ALT: Modifiers = Modifiers::ALT;
const CMD: Modifiers = Modifiers::COMMAND;

// Keep shortcuts and their discoverable, clickable menu entries together.
const CLIP: &[(Modifiers, Key, Action, &str)] = &[
    (ALT, Key::R, Reset(ops::Reset::Rotation), "Reset rotation"),
    (ALT, Key::G, Reset(ops::Reset::Position), "Reset position"),
    (
        Modifiers { shift: true, ..ALT },
        Key::R,
        Reset(ops::Reset::Both),
        "Reset pose",
    ),
    (NONE, Key::K, Insert, "Insert keys"),
    (SHIFT, Key::K, SelectFrame, "Select keys at playhead"),
    (
        NONE,
        Key::H,
        Interpolate(KeyInterpolationMode::Constant),
        "Hold (Constant)",
    ),
    (
        NONE,
        Key::L,
        Interpolate(KeyInterpolationMode::Linear),
        "Linear",
    ),
    (
        NONE,
        Key::B,
        Interpolate(KeyInterpolationMode::Cubic),
        "Smooth (Cubic)",
    ),
    (NONE, Key::Space, Play, "Play / pause"),
    (SHIFT, Key::Space, Reverse, "Reverse / pause"),
    (SHIFT, Key::P, Loop, "Toggle looping"),
    (NONE, Key::R, Tool, "Move / rotate"),
    (CMD, Key::L, Space, "Local / world"),
    (NONE, Key::ArrowLeft, Step(-1), "Previous frame"),
    (NONE, Key::ArrowRight, Step(1), "Next frame"),
    (SHIFT, Key::ArrowLeft, Jump(false), "Previous key"),
    (SHIFT, Key::ArrowRight, Jump(true), "Next key"),
    (NONE, Key::Home, Boundary(false), "Start"),
    (NONE, Key::End, Boundary(true), "End"),
];

fn action(key: Key, mut mods: Modifiers, timeline: bool) -> Option<Action> {
    // Normalize egui's platform command bit, including external iPad keyboards.
    if mods.ctrl || mods.command || mods.mac_cmd {
        if mods.alt || (mods.ctrl && mods.mac_cmd) {
            return None;
        }
        mods = Modifiers {
            shift: mods.shift,
            ..CMD
        };
    }
    for &(m, k, action, _) in CLIP {
        if key == k && mods == m {
            return Some(action);
        }
    }
    match (key, mods) {
        (Key::Z, CMD) => Some(Undo),
        (Key::Y, CMD) => Some(Redo),
        (Key::Z, m) if m == CMD | SHIFT => Some(Redo),
        _ if !timeline => None,
        (Key::F, NONE) => Some(Fit),
        (Key::A, CMD) => Some(SelectAll),
        (Key::C, CMD) => Some(Copy),
        (Key::X, CMD) => Some(Cut),
        (Key::V, CMD) => Some(Paste),
        (Key::Delete | Key::Backspace, NONE) => Some(Delete),
        _ => None,
    }
}

pub(crate) fn reset_pressed(ctx: &Context) -> bool {
    ctx.input(|i| {
        i.events.iter().any(|event| {
            matches!(
                event, Event::Key { key, modifiers, pressed: true, .. }
                    if matches!(action(*key, *modifiers, false), Some(Reset(_)))
            )
        })
    })
}

pub(crate) fn block(ctx: &Context) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("clip_keys_blocked"), pass));
}

// The on-screen keyboard itself owns the pointer while a pinned key is
// pressed. Forward that pass to the visible timeline, never to the rig below it.
pub(crate) fn virtual_input(ctx: &Context) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("clip_virtual_keys"), pass));
}

fn from_virtual_keyboard(ctx: &Context) -> bool {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<u64>(egui::Id::new("clip_virtual_keys"))) == Some(pass)
}

pub(crate) fn available(ctx: &Context) -> bool {
    let pass = ctx.cumulative_pass_nr();
    !ctx.egui_wants_keyboard_input()
        && !egui::Popup::is_any_open(ctx)
        && ctx.memory(|m| m.top_modal_layer().is_none())
        && ctx.data(|d| d.get_temp::<u64>(egui::Id::new("clip_keys_blocked"))) != Some(pass)
        && ctx.input(|i| i.focused)
        && (from_virtual_keyboard(ctx) || !ctx.input(|i| i.pointer.any_down()))
}

pub(crate) fn panel(ui: &egui::Ui, rect: egui::Rect, state: &mut EditorState) -> bool {
    let targeted = from_virtual_keyboard(ui.ctx())
        || ui.rect_contains_pointer(rect)
        || (ui.ctx().pointer_hover_pos().is_none()
            && rustudio_core::rustudio_settings::mobile_ui());
    targeted && handle(ui.ctx(), state, true)
}

pub(super) fn handle(ctx: &Context, state: &mut EditorState, timeline: bool) -> bool {
    if state.menus.show_clip_menu
        || state.menus.show_clip_selector
        || !matches!(state.active_dialog, ActiveDialog::None)
        || state.drag_context.is_some()
        || state.viewport_dragger.dragging
    {
        block(ctx);
        return false;
    }
    if state.animation_data.is_none()
        || state.rig_cache.root_ref.is_none()
        || (!timeline && from_virtual_keyboard(ctx))
        || !available(ctx)
    {
        return false;
    }
    let mut actions = Vec::new();
    ctx.input_mut(|i| {
        i.events.retain(|event| {
            let Event::Key {
                key,
                pressed: true,
                modifiers,
                repeat,
                ..
            } = event
            else {
                return true;
            };
            let Some(cmd) = action(*key, *modifiers, timeline) else {
                return true;
            };
            if !repeat || matches!(cmd, Step(_) | Jump(_)) {
                actions.push(cmd);
            }
            false
        });
    });
    let mut step = false;
    for cmd in actions {
        step |= run(state, cmd, timeline);
    }
    if state.playback.play_state != PlayState::Pause || step {
        ctx.request_repaint();
    }
    step
}

fn enabled(state: &EditorState, cmd: Action) -> bool {
    let editable = !state.read_only && state.playback.play_state == PlayState::Pause;
    match cmd {
        Interpolate(_) => editable && !is_selection_empty(&state.selected_keyframes),
        Reset(_) => {
            editable
                && (!state.selected_tracks.is_empty()
                    || !is_selection_empty(&state.selected_keyframes))
        }
        Insert => editable && !state.selected_tracks.is_empty(),
        Loop | Cut | Paste | Delete | Undo | Redo => !state.read_only,
        _ => true,
    }
}

pub(super) fn menu(ui: &mut egui::Ui, state: &mut EditorState) -> bool {
    let mut step = false;
    ui.menu_button("Clip shortcuts", |ui| {
        egui::ScrollArea::vertical()
            .max_height((ui.ctx().content_rect().height() - 60.).max(120.))
            .show(ui, |ui| {
                for &(mods, key, cmd, label) in CLIP {
                    if matches!(
                        cmd,
                        Insert
                            | Interpolate(KeyInterpolationMode::Constant)
                            | Play
                            | Tool
                            | Step(-1)
                    ) {
                        ui.separator();
                    }
                    let shortcut = ui.ctx().format_shortcut(&KeyboardShortcut::new(mods, key));
                    if ui
                        .add_enabled(
                            enabled(state, cmd),
                            egui::Button::new(label).shortcut_text(shortcut),
                        )
                        .clicked()
                    {
                        step |= run(state, cmd, true);
                        ui.close();
                    }
                }
            });
    });
    step
}

fn run(state: &mut EditorState, cmd: Action, timeline: bool) -> bool {
    if !enabled(state, cmd) {
        return false;
    }
    let tick = state.playback.playhead;
    let end = state
        .animation_data
        .as_ref()
        .map_or(0, |a| a.metadata.end_tick);
    match cmd {
        Reset(part) => return ops::reset_transforms(state, part, timeline),
        Insert => return ops::insert_keys(state, "Root", &state.selected_tracks.clone(), tick),
        SelectFrame => selection::select_keyframes_at_tick(state, tick, false),
        Interpolate(mode) => {
            let patch = if state.is_channel_animation() {
                KeyframePatch {
                    interpolation_mode: Some(Some(mode)),
                    ..Default::default()
                }
            } else {
                let (style, direction) = match mode {
                    KeyInterpolationMode::Constant => (EasingStyle::Constant, EasingDirection::Out),
                    KeyInterpolationMode::Linear => (EasingStyle::Linear, EasingDirection::In),
                    KeyInterpolationMode::Cubic => (EasingStyle::CubicV2, EasingDirection::InOut),
                };
                KeyframePatch {
                    easing_style: Some(Some(style)),
                    easing_direction: Some(Some(direction)),
                    ..Default::default()
                }
            };
            ops::set_selected_keyframe_data(state, patch);
            return true;
        }
        Play => {
            if state.playback.play_state == PlayState::Pause && tick >= end && end > 0 {
                playback::set_playhead(state, 0);
            }
            playback::toggle_play(state);
        }
        Reverse => {
            if state.playback.play_state != PlayState::Reverse && tick == 0 {
                playback::set_playhead(state, end);
            }
            playback::toggle_reverse(state);
        }
        Loop => {
            history::add_waypoint(state);
            playback::toggle_looping(state);
        }
        Tool => {
            state.viewport_dragger.tool = match state.viewport_dragger.tool {
                ToolMode::Rotate => ToolMode::Move,
                ToolMode::Move => ToolMode::Rotate,
            }
        }
        Space => state.viewport_dragger.world_space ^= true,
        Step(n) => playback::step_frame(state, n),
        Jump(false) => playback::skip_to_prev_keyframe(state),
        Jump(true) => playback::skip_to_next_keyframe(state),
        Boundary(false) => playback::set_playhead(state, 0),
        Boundary(true) => playback::skip_to_end(state),
        Fit if state.editor_mode == EditorMode::Curves => {
            super::ui_curve_editor::fit_curve_view(state)
        }
        Fit => {}
        Undo => return history::undo(state),
        Redo => return history::redo(state),
        SelectAll => selection::select_all_keyframes(state),
        Copy | Cut | Delete => {
            if !state.selected_events.is_empty() {
                if !matches!(cmd, Delete) {
                    super::events::copy_selected_events(state);
                }
                if !matches!(cmd, Copy) {
                    super::events::delete_selected_events(state);
                }
            } else {
                if !matches!(cmd, Delete) {
                    ops::copy_selected_keyframes(state);
                }
                if !matches!(cmd, Copy) {
                    ops::delete_selected_keyframes(state);
                }
            }
            return !matches!(cmd, Copy);
        }
        Paste => {
            if matches!(state.clipboard, Clipboard::Events(_)) {
                super::events::paste_events(state, tick);
            } else {
                ops::paste_keyframes(state, tick);
            }
            return true;
        }
    }
    state.playback.playhead != tick
}
