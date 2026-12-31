//! What a player sees of the microphone (the engine's microphone.rs) over the
//! game: the question whether it may be used, asked once and kept in the
//! settings, and while it is on a button that says so and mutes it. The place
//! can neither cover, hide nor press them: they are the window's own.

use egui::{Align2, Color32, RichText, Vec2};
use rustudio_core::rustudio_settings;
use rustudio_engine::microphone::{self, Status};

use crate::game::Game;

impl Game {
    /// At the end of every frame of a window, whatever it shows: the
    /// microphone may be on behind the server's view or a script.
    pub fn show_microphone(&self, ctx: &egui::Context) {
        let screen = ctx.content_rect();
        let view = self.viewport_rect.intersect(screen);
        let core_gui_here = self.show_core_gui
            && self.client_core_gui_drawn_pass.get() == Some(ctx.cumulative_pass_nr());
        self.show_microphone_at(ctx, if view.is_positive() { view } else { screen }, core_gui_here);
    }

    pub(crate) fn show_microphone_at(&self, ctx: &egui::Context, view: egui::Rect, core_gui_here: bool) {
        let microphone = microphone::shared();
        let status = microphone.status();
        if status.is_asking {
            if let Some(is_allowed) = ask(ctx) {
                rustudio_settings::set_microphone(is_allowed);
            }
        }
        // (Roblox's own button only counts when the Client's CoreGui was
        // actually rendered on this window this frame, and it can't say what
        // is wrong.)
        let roblox_button_visible = status.has_button && core_gui_here;
        if status.is_wanted && (!roblox_button_visible || status.problem.is_some()) {
            if button(ctx, view, &status) {
                microphone.set_muted(!status.is_muted);
            }
            // (it can open, fail or close without the game redrawing)
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }
}

/// The answer, once there is one.
fn ask(ctx: &egui::Context) -> Option<bool> {
    let mut answer = None;
    egui::Modal::new(egui::Id::new("microphone_question")).show(ctx, |ui| {
        ui.set_max_width(400.0);
        ui.label(RichText::new("Use your microphone?").size(18.0).strong());
        ui.add_space(6.0);
        ui.label(
            "This place has voice chat. If you allow it, rustudio opens your microphone while you play \
             a place that uses your voice, sends what you say to the other players in the session \
             and lets the place react to it. Nothing of it goes to Roblox unless you allow that too.",
        );
        ui.add_space(4.0);
        ui.label(
            "A button over the game shows when it is on and mutes it. It is off when you stop playing. \
             You can change this in Studio Settings > rustudio > Privacy.",
        );
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui.button("Allow microphone").clicked() {
                answer = Some(true);
            }
            if ui.button("Don't allow").clicked() {
                answer = Some(false);
            }
        });
    });
    answer
}

/// Whether the button was pressed.
fn button(ctx: &egui::Context, view: egui::Rect, status: &Status) -> bool {
    let (icon, text, color, hint) = match status {
        Status { is_muted: true, .. } => {
            ("microphone-off", "Muted", Color32::from_rgb(235, 90, 90), "Your microphone is off. Click to unmute.")
        }
        Status { is_open: true, .. } => {
            ("microphone", "Microphone on", Color32::from_rgb(90, 210, 120), "Your microphone is on. Click to mute.")
        }
        Status { problem: Some(problem), .. } => {
            ("microphone-off", "No microphone", Color32::from_rgb(235, 180, 80), problem.as_str())
        }
        _ => ("microphone", "Opening microphone", Color32::GRAY, "Click to mute."),
    };
    egui::Area::new(egui::Id::new("microphone_button"))
        .order(egui::Order::Foreground)
        .pivot(Align2::CENTER_TOP)
        .fixed_pos(view.center_top() + Vec2::new(0.0, 8.0))
        .constrain_to(view)
        .show(ctx, |ui| {
            let label = (rustudio_engine::ti::text(icon, 16.0).color(color), RichText::new(text).color(Color32::WHITE));
            let look = egui::Button::new(label).fill(Color32::from_black_alpha(190)).corner_radius(14.0);
            ui.add(look.min_size(Vec2::new(0.0, 28.0))).on_hover_text(hint).clicked()
        })
        .inner
}
