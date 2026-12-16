//! The bar's menus and popovers: the device dropdown, Display scaling, and
//! the network and performance popovers (shown greyed: Rustudio simulates
//! neither) and the touch controls' help.

use egui::{pos2, vec2, Align2, CornerRadius, FontId, Rect, RichText, Sense, Stroke};
use rustudio_core::devices::{self, DeviceRef, FormButton};
use rustudio_core::mech;
use rustudio_engine::theme;
use rustudio_player::device_view::Scaling;

use super::toolbar::{form_icon, form_key, FORMS};
use super::{DeviceSim, Popup};

/// Shows the open popup under its bar button. Returns the action picked
/// and whether it should close (a pick, or a press outside it).
pub fn show(ctx: &egui::Context, sim: &DeviceSim, anchor: Rect, max_height: f32) -> (Option<String>, bool) {
    let Some(which) = sim.popup else { return (None, false) };
    let mobile = rustudio_core::rustudio_settings::mobile_ui();
    let right_aligned = !matches!(which, Popup::Devices);
    let pivot = if right_aligned { Align2::RIGHT_TOP } else { Align2::LEFT_TOP };
    let at = if right_aligned { anchor.right_bottom() + vec2(0.0, 4.0) } else { anchor.left_bottom() + vec2(0.0, 4.0) };
    let mut picked = None;
    let mut area_builder = egui::Area::new(egui::Id::new(("devsim_popup", which as u8)))
        .order(egui::Order::Foreground)
        .pivot(pivot)
        .fixed_pos(at);
    if mobile {
        area_builder = area_builder.constrain_to(ctx.content_rect().shrink(8.0));
    }
    let area = area_builder.show(ctx, |ui| {
        let frame = if mobile {
            egui::Frame::popup(ui.style())
                .fill(theme::bg())
                .stroke(Stroke::new(1.0, theme::divider()))
                .corner_radius(10.0)
                .inner_margin(egui::Margin::same(6))
        } else {
            egui::Frame::popup(ui.style())
                .fill(theme::bg())
                .corner_radius(6.0)
                .inner_margin(egui::Margin::same(4))
        };
        frame.show(ui, |ui| match which {
            Popup::Devices => picked = devices_menu(ui, sim, max_height, mobile),
            Popup::Scaling => picked = scaling_menu(ui, sim, mobile),
            Popup::Lan => lan_popover(ui),
            Popup::Quality => quality_popover(ui, sim),
            Popup::Touch => touch_popover(ui),
        });
    });
    let outside = ctx.input(|i| {
        i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !area.response.rect.contains(p) && !anchor.contains(p))
    });
    let keep_open = picked.as_deref().is_some_and(|a| a.starts_with("device_form:"));
    let close = (picked.is_some() && !keep_open) || outside || ctx.input(|i| i.key_pressed(egui::Key::Escape));
    (picked, close)
}

/// One menu row; `check` draws Studio's tick in the left column.
fn row(ui: &mut egui::Ui, width: f32, text: &str, check: bool, chip: Option<&str>, enabled: bool, mobile: bool) -> egui::Response {
    let h = if mobile { 30.0 } else { mech::DEVICE_MENU_ROW };
    let (r, resp) = ui.allocate_exact_size(vec2(width, h), if enabled { Sense::click() } else { Sense::hover() });
    let p = ui.painter();
    if enabled && resp.hovered() {
        p.rect_filled(r, if mobile { 6.0 } else { 4.0 }, theme::hover_bg());
    } else if mobile && check {
        p.rect_filled(r, 6.0, theme::active_tab());
    }
    let col = if enabled { theme::text() } else { theme::text_dim() };
    let font = FontId::proportional(if mobile { 13.0 } else { 12.0 });
    let tick_col = if mobile && check { theme::accent() } else { col };
    if check {
        let tick_s = if mobile { 12.0 } else { 10.0 };
        rustudio_engine::ti::paint(p, Rect::from_center_size(pos2(r.min.x + if mobile { 11.0 } else { 8.0 }, r.center().y), vec2(tick_s, tick_s)), "check", tick_col);
    }
    let left = r.min.x + if mobile { 22.0 } else { 16.0 };
    let mut right = r.max.x - 4.0;
    if let Some(c) = chip {
        let g = p.layout_no_wrap(c.to_string(), FontId::proportional(if mobile { 11.0 } else { 11.0 }), theme::text());
        let ch = if mobile { 18.0 } else { 15.0 };
        let cr = Rect::from_min_size(pos2(right - g.size().x - 8.0, r.center().y - ch / 2.0), vec2(g.size().x + 8.0, ch));
        p.rect_filled(cr, 4.0, theme::device_chip_bg());
        p.galley(pos2(cr.min.x + 4.0, cr.center().y - g.size().y / 2.0), g, theme::text());
        right = cr.min.x - 6.0;
    }
    // names past the column end in an ellipsis
    let mut job = egui::text::LayoutJob::single_section(text.to_string(), egui::TextFormat::simple(font, col));
    job.wrap = egui::text::TextWrapping::truncate_at_width((right - left).max(10.0));
    let g = p.layout_job(job);
    p.galley(pos2(left, r.center().y - g.size().y / 2.0), g, col);
    resp
}

fn header(ui: &mut egui::Ui, width: f32, text: &str, mobile: bool) {
    let h = if mobile { 22.0 } else { mech::DEVICE_MENU_ROW };
    let (r, _) = ui.allocate_exact_size(vec2(width, h), Sense::hover());
    ui.painter().text(
        pos2(r.min.x + if mobile { 8.0 } else { 16.0 }, r.center().y),
        Align2::LEFT_CENTER,
        text,
        FontId::proportional(11.0),
        theme::text_dim(),
    );
}

fn divider(ui: &mut egui::Ui, width: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(width, 7.0), Sense::hover());
    ui.painter().hline(r.x_range(), r.center().y, egui::Stroke::new(1.0, theme::divider()));
}

fn form_short_label(b: FormButton) -> &'static str {
    match b {
        FormButton::Mobile => "Phone",
        FormButton::Desktop => "PC",
        FormButton::Console => "Console",
        FormButton::Headset => "VR",
    }
}

/// The device dropdown: the current form's devices by group, each with its
/// size, the current one ticked, then "Manage devices".
fn devices_menu(ui: &mut egui::Ui, sim: &DeviceSim, max_height: f32, mobile: bool) -> Option<String> {
    let w = if mobile {
        (ui.ctx().content_rect().width() - 32.0).clamp(248.0, 296.0)
    } else {
        mech::DEVICE_MENU_WIDTH
    };
    let mut picked = None;
    if mobile {
        let gap = 4.0;
        let seg_w = ((w - gap * 3.0) / 4.0).floor().max(48.0);
        let cur_form = sim.form();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for b in FORMS {
                let active = b == cur_form;
                let (r, resp) = ui.allocate_exact_size(vec2(seg_w, 30.0), Sense::click());
                let bg = if active {
                    theme::accent()
                } else if resp.hovered() {
                    theme::hover_bg()
                } else {
                    theme::device_pill_bg()
                };
                let fg = if active { theme::text_on(bg) } else { theme::text() };
                ui.painter().rect_filled(r, CornerRadius::same(7), bg);
                let icon_r = Rect::from_center_size(pos2(r.min.x + 12.0, r.center().y), vec2(13.0, 13.0));
                rustudio_engine::ti::paint(ui.painter(), icon_r, form_icon(b), fg);
                ui.painter().text(
                    pos2(r.min.x + 22.0, r.center().y),
                    Align2::LEFT_CENTER,
                    form_short_label(b),
                    FontId::proportional(11.0),
                    fg,
                );
                if resp.clicked() && !active {
                    picked = Some(format!("device_form:{}", form_key(b)));
                }
            }
        });
        divider(ui, w);
    }
    let groups = devices::dropdown(sim.form(), &visible_custom(sim));
    let scroll_h = if mobile { (max_height - 110.0).max(80.0) } else { max_height.max(60.0) };
    egui::ScrollArea::vertical().max_height(scroll_h).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = if mobile { 2.0 } else { 0.0 };
        for (i, g) in groups.iter().enumerate() {
            if i > 0 {
                divider(ui, w);
            }
            header(ui, w, g.title, mobile);
            for item in &g.items {
                match item {
                    DeviceRef::Current => {
                        if row(ui, w, "Current device", sim.device.is_none(), None, true, mobile).clicked() {
                            picked = Some("device:none".to_string());
                        }
                    }
                    DeviceRef::Device(d) => {
                        if sim.custom.hidden_standard.contains(&d.id) {
                            continue;
                        }
                        let size = format!("{} \u{00d7} {}", d.size[0], d.size[1]);
                        if row(ui, w, &d.name, sim.device.as_deref() == Some(&d.id), Some(&size), true, mobile).clicked() {
                            picked = Some(format!("device:{}", d.id));
                        }
                    }
                }
            }
        }
        if !mobile {
            divider(ui, w);
            if row(ui, w, "Manage devices", false, None, true, false).clicked() {
                picked = Some("device_manage".to_string());
            }
        }
    });
    if mobile {
        divider(ui, w);
        let s_gap = 4.0;
        let s_w = ((w - s_gap * 2.0) / 3.0).floor().max(64.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = s_gap;
            for (mode, label, key) in [
                (Scaling::FitToWindow, "Fit", "fit"),
                (Scaling::ActualResolution, "1:1", "actual"),
                (Scaling::PhysicalSize, "Physical", "physical"),
            ] {
                let active = sim.scaling == mode;
                let (r, resp) = ui.allocate_exact_size(vec2(s_w, 26.0), Sense::click());
                let bg = if active {
                    theme::accent()
                } else if resp.hovered() {
                    theme::hover_bg()
                } else {
                    theme::device_pill_bg()
                };
                let fg = if active { theme::text_on(bg) } else { theme::text() };
                ui.painter().rect_filled(r, CornerRadius::same(6), bg);
                ui.painter().text(r.center(), Align2::CENTER_CENTER, label, FontId::proportional(11.5), fg);
                if resp.clicked() && !active {
                    picked = Some(format!("device_scaling:{key}"));
                }
            }
        });
        ui.add_space(2.0);
        if row(ui, w, "Manage devices", false, None, true, true).clicked() {
            picked = Some("device_manage".to_string());
        }
    }
    picked
}

fn visible_custom(sim: &DeviceSim) -> Vec<devices::Device> {
    sim.custom.devices.clone()
}

/// Display scaling: the three modes, ticked, then Calibrate.
fn scaling_menu(ui: &mut egui::Ui, sim: &DeviceSim, mobile: bool) -> Option<String> {
    let w = if mobile { 216.0 } else { 160.0 };
    let mut picked = None;
    ui.spacing_mut().item_spacing.y = if mobile { 2.0 } else { 0.0 };
    for (mode, label, key) in [
        (Scaling::PhysicalSize, "Physical size", "physical"),
        (Scaling::ActualResolution, "Actual resolution", "actual"),
        (Scaling::FitToWindow, "Fit to window", "fit"),
    ] {
        if row(ui, w, label, sim.scaling == mode, None, true, mobile).clicked() {
            picked = Some(format!("device_scaling:{key}"));
        }
    }
    divider(ui, w);
    if row(ui, w, "Calibrate physical scaling", false, None, true, mobile).clicked() {
        picked = Some("device_calibrate".to_string());
    }
    picked
}

fn combo(ui: &mut egui::Ui, label: &str, value: &str, options: &[&str]) {
    ui.horizontal(|ui| {
        label_cell(ui, 130.0, RichText::new(label).size(12.0).color(theme::text_dim()));
        ui.add_enabled_ui(false, |ui| {
            egui::ComboBox::from_id_salt(("devsim_combo", label)).selected_text(value).width(110.0).show_ui(ui, |ui| {
                for o in options {
                    let _ = ui.selectable_label(*o == value, *o);
                }
            });
        });
    });
}

/// A popover's left-aligned label column (Studio's).
fn label_cell(ui: &mut egui::Ui, w: f32, text: RichText) {
    ui.allocate_ui_with_layout(vec2(w, 18.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.set_min_width(w);
        ui.label(text);
    });
}

fn unit_field(ui: &mut egui::Ui, label: &str, value: &str, unit: &str) {
    ui.horizontal(|ui| {
        label_cell(ui, 100.0, RichText::new(label).size(12.0).color(theme::text_dim()));
        let mut v = value.to_string();
        ui.add_enabled(false, egui::TextEdit::singleline(&mut v).desired_width(130.0));
        ui.label(RichText::new(unit).size(12.0).color(theme::text_dim()));
    });
}

fn loss_row(ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        label_cell(ui, 100.0, RichText::new("Packet loss").size(12.0).color(theme::text_dim()));
        let mut v = 0.0f32;
        ui.add_enabled(false, egui::Slider::new(&mut v, 0.0..=100.0).show_value(false));
        ui.label(RichText::new("0.00%").size(12.0).color(theme::text_dim()));
    });
}

/// A section of a popover with Studio's open triangle.
fn section(ui: &mut egui::Ui, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    egui::CollapsingHeader::new(RichText::new(title).size(12.0)).id_salt(("devsim_section", title)).default_open(true).show(ui, body);
}

/// Network simulation (Studio's popover, every control greyed: Rustudio
/// doesn't simulate the network).
fn lan_popover(ui: &mut egui::Ui) {
    ui.set_width((ui.ctx().content_rect().width() - 32.0).clamp(220.0, 290.0));
    ui.label(RichText::new("Network simulation").size(14.0));
    ui.add_space(4.0);
    combo(ui, "Preset", "Current Device", &["Current Device"]);
    for side in ["Inbound", "Outbound"] {
        section(ui, side, |ui| {
            unit_field(ui, "Latency", "0", "ms");
            loss_row(ui);
            unit_field(ui, "Jitter", "0", "ms");
        });
    }
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.add_enabled_ui(false, |ui| {
            let _ = ui.button("Apply");
            let _ = ui.button("Save");
            let _ = ui.button("Reset");
        });
    });
}

/// Performance simulation (Studio's popover, every control greyed:
/// Rustudio doesn't simulate graphics quality or memory). The quality is
/// the device's own level; Device RAM shows 4 GB while memory isn't
/// simulated, as Studio's did for an iPhone 14 (6 GB; estimate: Studio's
/// default).
fn quality_popover(ui: &mut egui::Ui, sim: &DeviceSim) {
    ui.set_width((ui.ctx().content_rect().width() - 32.0).clamp(220.0, 290.0));
    let d = sim.current();
    let q = d.map_or("Automatic".to_string(), |d| d.quality.to_string());
    ui.label(RichText::new("Performance simulation").size(14.0));
    ui.add_space(4.0);
    section(ui, "Graphics", |ui| {
        combo(ui, "Mode", if d.is_some() { "Selected device" } else { "Not simulated" }, &["Not simulated", "Selected device", "Manual"]);
        combo(ui, "Edit quality", &q, &[q.as_str()]);
        combo(ui, "Play quality", &q, &[q.as_str()]);
    });
    section(ui, "Memory", |ui| {
        combo(ui, "Mode", "Not simulated", &["Not simulated", "Selected device", "Manual"]);
        combo(ui, "Device RAM", "4 GB", &["4 GB"]);
        combo(ui, "Background", "Low", &["Low", "Mid", "High"]);
    });
}

/// The touch controls' help (Studio's text).
fn touch_popover(ui: &mut egui::Ui) {
    ui.set_width(230.0);
    ui.label(RichText::new("While playtesting:").size(12.0));
    ui.label(RichText::new("Pinch + rotate: LeftAlt + Drag").size(12.0).color(theme::text_dim()));
    ui.label(RichText::new("Two-finger pan: LeftAlt + LeftShift + Drag").size(12.0).color(theme::text_dim()));
}
