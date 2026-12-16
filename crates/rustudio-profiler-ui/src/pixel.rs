//! Pixel Path Inspector panel inside the Profiler's GPU tab.
//!
//! Styled to match `rustudio-profiler-ui`'s native design system (`theme.rs` +
//! Tabler icons via `rustudio_engine::ti`): pinned loupe & colour hero header,
//! segmented sub-views (`All | Passes | Shader | World | GUI`), horizontal
//! colour-evolution journey strip, proportional pass-delta & WGSL lighting
//! energy bars, depth-railed 3D ray hits, and light/GUI attribution tables.

use std::collections::HashMap;

use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Layout, Pos2, Rect, RichText, Sense, Stroke,
    StrokeKind, Ui, Vec2,
};
use rustudio_core::profiler::pixel_inspect::{
    self, ColorSpace, PixelInspectResult, PixelPickRequest, ShaderFragmentSample,
};

use crate::theme::{self, badge, checkbox, elide, fill, hline, lift, mono, mono_big, seg, small, strong, text_width, tint, tiny};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SubView {
    #[default]
    All,
    Passes,
    Shader,
    World,
    Gui,
}

pub(crate) struct State {
    pub view: SubView,
    pub split_ratio: f32,
    pub hide_unchanged_passes: bool,
    pub show_unpainted_gui: bool,
    pub selected_pass_id: Option<String>,
    pub expanded_pass_id: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            view: SubView::All,
            split_ratio: 0.42,
            hide_unchanged_passes: false,
            show_unpainted_gui: false,
            selected_pass_id: None,
            expanded_pass_id: None,
        }
    }
}

/// Empty/armed/pending state shown when the inspector pane is open before a
/// pixel capture finishes.
pub(crate) fn show_empty(ui: &mut Ui, pending: bool) {
    let rect = ui.max_rect();
    fill(ui, rect, theme::bg());
    let card_w = (rect.width() - 40.0).clamp(220.0, 360.0);
    let card_h = 152.0;
    let card = Rect::from_center_size(rect.center(), Vec2::new(card_w, card_h));
    let p = ui.painter();
    p.rect(
        card,
        CornerRadius::same(6),
        theme::panel(),
        Stroke::new(1.0, theme::line()),
        StrokeKind::Inside,
    );

    let icon_rect = Rect::from_center_size(
        Pos2::new(card.center().x, card.top() + 34.0),
        Vec2::splat(26.0),
    );
    let icon_bg = Rect::from_center_size(icon_rect.center(), Vec2::splat(40.0));
    p.rect_filled(icon_bg, CornerRadius::same(8), tint(theme::accent(), 0.16));
    p.rect_stroke(
        icon_bg,
        CornerRadius::same(8),
        Stroke::new(1.0, tint(theme::accent(), 0.35)),
        StrokeKind::Inside,
    );
    rustudio_engine::ti::paint(
        p,
        icon_rect,
        if pending { "refresh" } else { "color-picker" },
        lift(theme::accent()),
    );

    let title = if pending {
        "Capturing pixel path…"
    } else {
        "Click any pixel in the 3D viewport"
    };
    p.text(
        Pos2::new(card.center().x, card.top() + 74.0),
        Align2::CENTER_CENTER,
        title,
        strong(13.5, ui),
        theme::white(),
    );

    let sub = if pending {
        "Reading GPU pass taps & WGSL fragment probe"
    } else {
        "Inspects GPU passes, WGSL math, 3D ray hits, lights & 2D GUI"
    };
    let sub_elided = elide(ui, sub, &small(), card_w - 28.0);
    p.text(
        Pos2::new(card.center().x, card.top() + 97.0),
        Align2::CENTER_CENTER,
        sub_elided,
        small(),
        theme::muted(),
    );

    if !pending {
        let hint = "Press Esc to cancel";
        let hw = text_width(ui, hint, &tiny()) + 16.0;
        let hr = Rect::from_center_size(
            Pos2::new(card.center().x, card.bottom() - 24.0),
            Vec2::new(hw, 20.0),
        );
        p.rect(
            hr,
            CornerRadius::same(3),
            theme::deep(),
            Stroke::new(1.0, theme::line2()),
            StrokeKind::Inside,
        );
        p.text(hr.center(), Align2::CENTER_CENTER, hint, tiny(), theme::faint());
    }
}

pub(crate) fn show(
    ui: &mut Ui,
    state: &mut State,
    res: &PixelInspectResult,
    pass_ms: &HashMap<String, f64>,
    can_select: bool,
    on_toast: &mut Option<String>,
) {
    let full = ui.max_rect();
    fill(ui, full, theme::bg());

    // 1. Pinned Hero Header (Loupe + Colour + Metadata + Actions)
    let hero_h = 104.0;
    let hero_rect = Rect::from_min_size(full.left_top(), Vec2::new(full.width(), hero_h));
    fill(ui, hero_rect, theme::panel());
    hline(ui, hero_rect.left(), hero_rect.right(), hero_rect.bottom() - 1.0, theme::line());
    {
        let mut hu = crate::region(ui, hero_rect.shrink2(Vec2::new(12.0, 10.0)), "px-hero");
        show_hero(&mut hu, res, on_toast);
    }

    // 2. Pinned Sub-Navigation Bar (Segmented View + Contextual Filter)
    let nav_h = 34.0;
    let nav_rect = Rect::from_min_size(
        Pos2::new(full.left(), hero_rect.bottom()),
        Vec2::new(full.width(), nav_h),
    );
    fill(ui, nav_rect, theme::bg());
    hline(ui, nav_rect.left(), nav_rect.right(), nav_rect.bottom() - 1.0, theme::line2());
    {
        let mut nu = crate::region(ui, nav_rect.shrink2(Vec2::new(12.0, 0.0)), "px-nav");
        nu.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let changed_passes = res.passes.iter().filter(|p| p.ran && p.changed).count();
            let frag_count = res.shader_probe.as_ref().map_or(0, |p| p.overdraw_count);
            let world_count = res.world_hits.len();
            let gui_count = res.gui_layers.iter().filter(|g| g.painted).count();
            let wide = nav_rect.width() >= 480.0;
            let labels = if wide {
                [
                    "All".to_string(),
                    format!("Passes ({changed_passes})"),
                    format!("Shader ({frag_count})"),
                    format!("World ({world_count})"),
                    format!("GUI ({gui_count})"),
                ]
            } else {
                [
                    "All".into(),
                    "Passes".into(),
                    "Shader".into(),
                    "World".into(),
                    "GUI".into(),
                ]
            };
            let refs: [&str; 5] = [
                &labels[0],
                &labels[1],
                &labels[2],
                &labels[3],
                &labels[4],
            ];
            let cur = match state.view {
                SubView::All => 0,
                SubView::Passes => 1,
                SubView::Shader => 2,
                SubView::World => 3,
                SubView::Gui => 4,
            };
            if let Some(next) = seg(ui, &refs, cur) {
                state.view = match next {
                    0 => SubView::All,
                    1 => SubView::Passes,
                    2 => SubView::Shader,
                    3 => SubView::World,
                    _ => SubView::Gui,
                };
            }

            if nav_rect.width() >= 540.0 {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    match state.view {
                        SubView::All | SubView::Passes => {
                            if checkbox(ui, state.hide_unchanged_passes, "Changed only", None) {
                                state.hide_unchanged_passes = !state.hide_unchanged_passes;
                            }
                        }
                        SubView::Gui => {
                            if checkbox(ui, state.show_unpainted_gui, "Hidden containers", None) {
                                state.show_unpainted_gui = !state.show_unpainted_gui;
                            }
                        }
                        _ => {}
                    }
                });
            }
        });
    }

    // 3. Scrollable Content Body
    let content_rect = Rect::from_min_max(Pos2::new(full.left(), nav_rect.bottom()), full.right_bottom());
    let mut body_ui = crate::region(ui, content_rect, "px-body");
    egui::ScrollArea::vertical()
        .id_salt("pixel-inspector-scroll-v2")
        .auto_shrink([false, false])
        .show(&mut body_ui, |ui| {
            egui::Frame::NONE
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width().max(160.0));
                    match state.view {
                        SubView::All => {
                            show_color_journey(ui, state, res);
                            ui.add_space(10.0);
                            show_active_paths(ui, res);
                            ui.add_space(10.0);
                            show_pass_waterfall(ui, state, res, pass_ms);
                            ui.add_space(12.0);
                            show_shader_probe(ui, res);
                            ui.add_space(12.0);
                            show_world_hits(ui, res, can_select);
                            ui.add_space(12.0);
                            show_lighting(ui, res, can_select);
                            ui.add_space(12.0);
                            show_gui_layers(ui, state, res, can_select);
                        }
                        SubView::Passes => {
                            show_color_journey(ui, state, res);
                            ui.add_space(10.0);
                            show_pass_waterfall(ui, state, res, pass_ms);
                        }
                        SubView::Shader => {
                            show_shader_probe(ui, res);
                        }
                        SubView::World => {
                            show_world_hits(ui, res, can_select);
                            ui.add_space(12.0);
                            show_lighting(ui, res, can_select);
                        }
                        SubView::Gui => {
                            show_gui_layers(ui, state, res, can_select);
                        }
                    }
                    ui.add_space(12.0);
                });
        });
}

fn show_hero(ui: &mut Ui, res: &PixelInspectResult, on_toast: &mut Option<String>) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        draw_loupe(ui, res, 81.0);

        let avail = ui.available_rect_before_wrap();
        let actions_w = 90.0;
        let mid_w = (avail.width() - actions_w - 8.0).max(120.0);

        ui.allocate_ui_with_layout(
            Vec2::new(mid_w, 82.0),
            Layout::top_down(Align::LEFT),
            |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                // Top row: Big Swatch + Hex + RGB
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let [r, g, b, a] = res.final_srgb;
                    let col = Color32::from_rgba_unmultiplied(r, g, b, a);
                    draw_color_swatch(ui, col, Vec2::new(24.0, 24.0), 4.0);
                    let hex = format!("#{r:02X}{g:02X}{b:02X}");
                    let hex_resp = ui.add(
                        egui::Label::new(
                            RichText::new(&hex)
                                .font(mono_big())
                                .color(theme::white()),
                        )
                        .sense(Sense::click()),
                    );
                    if hex_resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if hex_resp.on_hover_text("Click to copy hex colour").clicked() {
                        ui.ctx().copy_text(hex.clone());
                        *on_toast = Some(format!("Copied {hex}"));
                    }
                    ui.label(
                        RichText::new(format!("rgb({r}, {g}, {b})"))
                            .font(mono())
                            .color(theme::muted()),
                    );
                    if let Some([hr, hg, hb, _]) = res.final_hdr {
                        if mid_w >= 300.0 {
                            ui.label(
                                RichText::new(format!("· HDR ({hr:.2}, {hg:.2}, {hb:.2})"))
                                    .font(mono())
                                    .color(theme::faint()),
                            );
                        }
                    }
                });

                // Second row: Coordinates
                let coords = format!(
                    "Texel ({}, {}) / {}×{}   UV ({:.3}, {:.3})   Pt ({:.0}, {:.0})",
                    res.texel[0],
                    res.texel[1],
                    res.display_size[0],
                    res.display_size[1],
                    res.uv[0],
                    res.uv[1],
                    res.viewport_pos[0],
                    res.viewport_pos[1],
                );
                ui.add(
                    egui::Label::new(RichText::new(coords).font(mono()).color(theme::muted()))
                        .truncate(),
                );

                // Third row: Pipeline metadata badges
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(4.0, 3.0);
                    badge(ui, &res.backend, theme::panel2(), theme::text());
                    badge(ui, &res.binding_tier, theme::panel2(), theme::muted());
                    badge(
                        ui,
                        &format!("{}× MSAA", res.msaa_samples),
                        theme::panel2(),
                        theme::muted(),
                    );
                    badge(
                        ui,
                        &res.lighting_style,
                        tint(theme::accent(), 0.16),
                        lift(theme::accent()),
                    );
                    badge(
                        ui,
                        &format!("exp {:.2}", res.exposure),
                        theme::panel2(),
                        theme::muted(),
                    );
                });
            },
        );

        // Right: Compact icon buttons
        ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if icon_btn(ui, "x", "Close pixel inspector", false).clicked() {
                pixel_inspect::clear_result();
                pixel_inspect::set_armed(false);
                ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
            }
            if icon_btn(ui, "copy", "Copy full JSON report", false).clicked() {
                if let Ok(json) = serde_json::to_string_pretty(res) {
                    ui.ctx().copy_text(json);
                    *on_toast = Some("Copied pixel path JSON".to_string());
                }
            }
            if icon_btn(ui, "refresh", "Re-sample same pixel", false).clicked() {
                pixel_inspect::request_pick(PixelPickRequest {
                    uv: res.uv,
                    include_shader_probe: pixel_inspect::include_shader_probe(),
                });
            }
        });
    });
}

fn draw_loupe(ui: &mut Ui, res: &PixelInspectResult, side: f32) {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
    let hovered = resp.hovered();
    if hovered != pixel_inspect::loupe_hovered() {
        pixel_inspect::set_loupe_hovered(hovered);
        ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
    }
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(4), theme::deep());
    let n = res.loupe_size as usize;
    let mut hover_tip: Option<String> = None;
    if n > 0 && res.loupe_rgba.len() >= n * n * 4 {
        let cell = side / n as f32;
        let mid = n / 2;
        for y in 0..n {
            for x in 0..n {
                let i = (y * n + x) * 4;
                let (r, g, b) = (res.loupe_rgba[i], res.loupe_rgba[i + 1], res.loupe_rgba[i + 2]);
                let c = Color32::from_rgb(r, g, b);
                let cr = Rect::from_min_size(
                    Pos2::new(rect.left() + x as f32 * cell, rect.top() + y as f32 * cell),
                    Vec2::splat(cell),
                );
                p.rect_filled(cr, 0.0, c);
                if let Some(hp) = resp.hover_pos() {
                    if cr.contains(hp) {
                        let dx = x as i32 - mid as i32;
                        let dy = y as i32 - mid as i32;
                        hover_tip = Some(format!(
                            "Offset ({dx:+}, {dy:+}) · #{r:02X}{g:02X}{b:02X} · rgb({r}, {g}, {b})"
                        ));
                    }
                }
            }
        }
        // Subtle 1px pixel grid
        let grid_col = Color32::from_rgba_unmultiplied(0, 0, 0, 38);
        for k in 1..n {
            let off = k as f32 * cell;
            p.vline(rect.left() + off, rect.top()..=rect.bottom(), Stroke::new(1.0, grid_col));
            p.hline(rect.left()..=rect.right(), rect.top() + off, Stroke::new(1.0, grid_col));
        }
        // Center target reticle
        let center_r = Rect::from_min_size(
            Pos2::new(rect.left() + mid as f32 * cell, rect.top() + mid as f32 * cell),
            Vec2::splat(cell),
        );
        p.rect_stroke(center_r, 0.0, Stroke::new(1.5, Color32::WHITE), StrokeKind::Inside);
        p.rect_stroke(center_r.expand(1.0), 0.0, Stroke::new(1.0, Color32::from_rgba_unmultiplied(0, 0, 0, 200)), StrokeKind::Outside);
    }
    p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, theme::line()), StrokeKind::Inside);
    if let Some(tip) = hover_tip {
        resp.on_hover_text(tip);
    }
}

/// Horizontal colour-evolution breadcrumb across every GPU pass that modified
/// the pixel.
fn show_color_journey(ui: &mut Ui, state: &mut State, res: &PixelInspectResult) {
    let steps: Vec<_> = res
        .passes
        .iter()
        .filter(|t| t.ran && t.changed && t.after_rgba.is_some())
        .collect();
    if steps.is_empty() {
        return;
    }
    theme::section(ui, "Colour Evolution", false);
    egui::ScrollArea::horizontal()
        .id_salt("px-journey-scroll")
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for (i, tap) in steps.iter().enumerate() {
                    if i > 0 {
                        let (ar, _) = ui.allocate_exact_size(Vec2::new(12.0, 44.0), Sense::hover());
                        rustudio_engine::ti::paint(
                            ui.painter(),
                            Rect::from_center_size(ar.center(), Vec2::splat(11.0)),
                            "chevron-right",
                            theme::faint(),
                        );
                    }
                    let short = short_pass_name(&tap.id);
                    let w = (text_width(ui, short, &tiny()) + 20.0).max(66.0);
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 46.0), Sense::click());
                    let selected = state.selected_pass_id.as_deref() == Some(tap.id.as_str());
                    let border = if selected {
                        theme::accent()
                    } else if resp.hovered() {
                        theme::muted()
                    } else {
                        theme::line()
                    };
                    let p = ui.painter();
                    p.rect(
                        r,
                        CornerRadius::same(4),
                        theme::panel(),
                        Stroke::new(1.0, border),
                        StrokeKind::Inside,
                    );
                    if let Some(after) = tap.after_rgba {
                        let col = tap_color32(after, tap.space);
                        let swatch_r = Rect::from_min_size(
                            Pos2::new(r.left() + 1.0, r.top() + 1.0),
                            Vec2::new(r.width() - 2.0, 18.0),
                        );
                        p.rect_filled(
                            swatch_r,
                            CornerRadius { nw: 3, ne: 3, sw: 0, se: 0 },
                            col,
                        );
                    }
                    p.text(
                        Pos2::new(r.center().x, r.top() + 28.0),
                        Align2::CENTER_CENTER,
                        short,
                        tiny(),
                        if selected { theme::white() } else { theme::text() },
                    );
                    let sub = if !tap.notes.is_empty() && tap.id == "ssao" {
                        tap.notes.clone()
                    } else {
                        format!("Δ{:.2}", tap.delta)
                    };
                    p.text(
                        Pos2::new(r.center().x, r.top() + 39.0),
                        Align2::CENTER_CENTER,
                        elide(ui, &sub, &FontId::monospace(9.5), w - 8.0),
                        FontId::monospace(9.5),
                        theme::faint(),
                    );
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if resp.clicked() {
                        state.selected_pass_id = Some(tap.id.clone());
                        state.expanded_pass_id = Some(tap.id.clone());
                    }
                }
            });
        });
}

fn show_active_paths(ui: &mut Ui, res: &PixelInspectResult) {
    if res.active_paths.is_empty() {
        return;
    }
    theme::section(ui, "Active Code & Render Paths", true);
    let mut card_w = ui.available_width();
    if card_w < 120.0 {
        card_w = 120.0;
    }
    egui::Frame::NONE
        .fill(theme::panel())
        .stroke(Stroke::new(1.0, theme::line2()))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_width((card_w - 20.0).max(100.0));
            ui.spacing_mut().item_spacing.y = 4.0;
            for line in &res.active_paths {
                let (tag, rest) = line
                    .split_once(": ")
                    .map(|(a, b)| (Some(a), b))
                    .unwrap_or((None, line.as_str()));
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if let Some(t) = tag {
                        let c = match t {
                            "Pipeline" => theme::muted(),
                            "3D Surface" => theme::accent(),
                            "Shader Probe" => Color32::from_rgb(0xb4, 0x8e, 0xad),
                            "Lighting" => theme::warn(),
                            "GPU Passes" => theme::good(),
                            "2D GUI" => Color32::from_rgb(0x88, 0xc0, 0xd0),
                            _ => theme::muted(),
                        };
                        badge(ui, t, tint(c, 0.2), lift(c));
                    }
                    ui.label(RichText::new(rest).font(small()).color(theme::text()));
                });
            }
        });
}

fn show_pass_waterfall(
    ui: &mut Ui,
    state: &mut State,
    res: &PixelInspectResult,
    pass_ms: &HashMap<String, f64>,
) {
    let changed_count = res.passes.iter().filter(|p| p.ran && p.changed).count();
    let ran_count = res.passes.iter().filter(|p| p.ran).count();
    theme::section(
        ui,
        &format!("GPU Pass Waterfall · {changed_count} changed / {ran_count} ran"),
        true,
    );

    let max_delta = res
        .passes
        .iter()
        .filter(|t| t.ran)
        .map(|t| t.delta)
        .fold(0.001f32, f32::max);

    let total_w = ui.available_width().max(260.0);
    let ms_w = 56.0;
    let delta_w = if total_w >= 420.0 { 96.0 } else { 54.0 };
    let swatch_w = 56.0;
    let name_w = (total_w - ms_w - delta_w - swatch_w).max(110.0);

    // Table header
    let (hr, _) = ui.allocate_exact_size(Vec2::new(total_w, 24.0), Sense::hover());
    fill(ui, hr, theme::panel());
    hline(ui, hr.left(), hr.right(), hr.top(), theme::line());
    hline(ui, hr.left(), hr.right(), hr.bottom() - 1.0, theme::line());
    let hp = ui.painter();
    hp.text(Pos2::new(hr.left() + 10.0, hr.center().y), Align2::LEFT_CENTER, "PASS", tiny(), theme::faint());
    hp.text(Pos2::new(hr.left() + name_w, hr.center().y), Align2::LEFT_CENTER, "COLOUR", tiny(), theme::faint());
    hp.text(Pos2::new(hr.left() + name_w + swatch_w, hr.center().y), Align2::LEFT_CENTER, "DELTA", tiny(), theme::faint());
    hp.text(Pos2::new(hr.right() - 8.0, hr.center().y), Align2::RIGHT_CENTER, "GPU", tiny(), theme::faint());

    let mut visible = 0usize;
    for tap in &res.passes {
        if state.hide_unchanged_passes && !(tap.ran && tap.changed) {
            continue;
        }
        visible += 1;
        let selected = state.selected_pass_id.as_deref() == Some(tap.id.as_str());
        let expanded = state.expanded_pass_id.as_deref() == Some(tap.id.as_str());
        let rh = 28.0;
        let (rr, resp) = ui.allocate_exact_size(Vec2::new(total_w, rh), Sense::click());
        let bg = if selected {
            theme::sel_row()
        } else if resp.hovered() {
            theme::panel2()
        } else if visible % 2 == 0 {
            theme::panel()
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter().rect_filled(rr, 0.0, bg);
        }
        if tap.ran && tap.changed {
            ui.painter().rect_filled(
                Rect::from_min_size(rr.left_top(), Vec2::new(3.0, rh)),
                0.0,
                theme::good(),
            );
        } else if tap.ran {
            ui.painter().rect_filled(
                Rect::from_min_size(rr.left_top(), Vec2::new(2.0, rh)),
                0.0,
                theme::line(),
            );
        }
        hline(ui, rr.left(), rr.right(), rr.bottom() - 1.0, theme::line2());

        let p = ui.painter();
        let cy = rr.center().y;
        // Expand chevron
        rustudio_engine::ti::paint(
            p,
            Rect::from_center_size(Pos2::new(rr.left() + 12.0, cy), Vec2::splat(11.0)),
            if expanded { "chevron-down" } else { "chevron-right" },
            if tap.ran { theme::muted() } else { theme::faint() },
        );

        let name_col = if tap.ran && tap.changed {
            theme::white()
        } else if tap.ran {
            theme::text()
        } else {
            theme::faint()
        };
        let label = elide(ui, &tap.label, &small(), name_w - 26.0);
        p.text(Pos2::new(rr.left() + 22.0, cy), Align2::LEFT_CENTER, label, small(), name_col);

        // Swatches (before -> after)
        let sx = rr.left() + name_w;
        if let Some(after) = tap.after_rgba {
            if let Some(before) = tap.before_rgba {
                let bspace = if tap.id == "postfx_image" {
                    ColorSpace::HdrLinear
                } else {
                    tap.space
                };
                paint_swatch_rect(p, Rect::from_min_size(Pos2::new(sx, cy - 6.0), Vec2::splat(12.0)), tap_color32(before, bspace), 2.0);
                p.text(Pos2::new(sx + 18.0, cy), Align2::CENTER_CENTER, "›", small(), theme::faint());
                paint_swatch_rect(p, Rect::from_min_size(Pos2::new(sx + 24.0, cy - 6.0), Vec2::splat(12.0)), tap_color32(after, tap.space), 2.0);
            } else {
                paint_swatch_rect(p, Rect::from_min_size(Pos2::new(sx + 24.0, cy - 6.0), Vec2::splat(12.0)), tap_color32(after, tap.space), 2.0);
            }
        } else {
            p.text(Pos2::new(sx + 24.0, cy), Align2::LEFT_CENTER, "—", mono(), theme::faint());
        }

        // Delta bar + value
        let dx = sx + swatch_w;
        if tap.ran && tap.after_rgba.is_some() {
            let frac = (tap.delta / max_delta).clamp(0.0, 1.0);
            if delta_w >= 80.0 {
                let track = Rect::from_min_size(Pos2::new(dx, cy - 2.5), Vec2::new(36.0, 5.0));
                p.rect_filled(track, 2.0, theme::deep());
                if tap.changed {
                    let bar = Rect::from_min_size(track.left_top(), Vec2::new((36.0 * frac).max(2.0), 5.0));
                    p.rect_filled(bar, 2.0, theme::accent());
                }
                p.text(
                    Pos2::new(dx + 42.0, cy),
                    Align2::LEFT_CENTER,
                    if tap.changed { format!("{:.3}", tap.delta) } else { "0".into() },
                    FontId::monospace(11.0),
                    if tap.changed { theme::text() } else { theme::faint() },
                );
            } else {
                p.text(
                    Pos2::new(dx, cy),
                    Align2::LEFT_CENTER,
                    if tap.changed { format!("{:.2}", tap.delta) } else { "0".into() },
                    FontId::monospace(11.0),
                    if tap.changed { theme::accent() } else { theme::faint() },
                );
            }
        }

        // GPU pass time
        if let Some(key) = &tap.gpu_pass_key {
            if let Some(&ms) = pass_ms.get(key) {
                p.text(
                    Pos2::new(rr.right() - 8.0, cy),
                    Align2::RIGHT_CENTER,
                    format!("{ms:.2} ms"),
                    FontId::monospace(11.0),
                    theme::muted(),
                );
            }
        }

        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() {
            state.selected_pass_id = Some(tap.id.clone());
            if expanded {
                state.expanded_pass_id = None;
            } else {
                state.expanded_pass_id = Some(tap.id.clone());
            }
        }

        if expanded {
            egui::Frame::NONE
                .fill(theme::deep())
                .inner_margin(egui::Margin::symmetric(24, 6))
                .show(ui, |ui| {
                    ui.set_width((total_w - 48.0).max(120.0));
                    let space_tag = match tap.space {
                        ColorSpace::HdrLinear => "Linear HDR",
                        ColorSpace::Srgb8 => "sRGB 0..1",
                    };
                    if let Some(b) = tap.before_rgba {
                        let btag = if tap.id == "postfx_image" { "Linear HDR" } else { space_tag };
                        theme::kv(ui, &format!("Before ({btag})"), &format!("({:.4}, {:.4}, {:.4}, {:.2})", b[0], b[1], b[2], b[3]), theme::muted());
                    }
                    if let Some(a) = tap.after_rgba {
                        theme::kv(ui, &format!("After ({space_tag})"), &format!("({:.4}, {:.4}, {:.4}, {:.2})", a[0], a[1], a[2], a[3]), theme::white());
                    }
                    if !tap.notes.is_empty() {
                        theme::kv(ui, "Notes", &tap.notes, theme::text());
                    }
                });
            let r = ui.available_rect_before_wrap();
            hline(ui, r.left(), r.right(), r.top(), theme::line2());
        }
    }
    if visible == 0 {
        ui.add_space(6.0);
        ui.label(RichText::new("No changed passes match the current filter.").font(small()).color(theme::faint()));
    }
}

fn show_shader_probe(ui: &mut Ui, res: &PixelInspectResult) {
    theme::section(ui, "WGSL Shader Probe", true);
    let Some(probe) = &res.shader_probe else {
        egui::Frame::NONE
            .fill(theme::panel())
            .stroke(Stroke::new(1.0, theme::line2()))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                let note = res
                    .shader_probe_note
                    .as_deref()
                    .unwrap_or("Shader probe unavailable on this GPU adapter.");
                ui.label(RichText::new(note).font(small()).color(theme::muted()));
            });
        return;
    };

    // Overdraw status strip
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (ov_col, ov_txt) = if probe.overdraw_count <= 1 {
            (theme::good(), format!("{} fragment · no overdraw", probe.overdraw_count))
        } else if probe.overdraw_count == 2 {
            (theme::accent(), format!("{} fragments", probe.overdraw_count))
        } else {
            (theme::warn(), format!("{} fragments · overdraw", probe.overdraw_count))
        };
        badge(ui, &ov_txt, tint(ov_col, 0.2), lift(ov_col));
        if probe.overdraw_count > 16 {
            badge(ui, "capped at 16", tint(theme::bad(), 0.2), lift(theme::bad()));
        }
    });
    ui.add_space(6.0);

    if probe.fragments.is_empty() {
        ui.label(
            RichText::new("No main-scene WGSL fragments ran at this texel (cleared background or overlay-only).")
                .font(small())
                .color(theme::muted()),
        );
        return;
    }

    for (i, frag) in probe.fragments.iter().enumerate() {
        show_shader_fragment(ui, i, frag);
        if i + 1 < probe.fragments.len() {
            ui.add_space(8.0);
        }
    }
}

fn show_shader_fragment(ui: &mut Ui, idx: usize, f: &ShaderFragmentSample) {
    let w = ui.available_width().max(200.0);
    egui::Frame::NONE
        .fill(theme::panel())
        .stroke(Stroke::new(1.0, theme::line()))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width((w - 20.0).max(160.0));
            // Card header: index + stage + flags + depth/alpha
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(5.0, 3.0);
                badge(ui, &format!("#{idx_1}", idx_1 = idx + 1), theme::deep(), theme::white());
                ui.label(
                    RichText::new(stage_display_name(&f.stage))
                        .font(strong(12.5, ui))
                        .color(theme::white()),
                );
                for fl in &f.flags {
                    let c = match fl.as_str() {
                        "Glass" | "Transparent" => Color32::from_rgb(0x88, 0xc0, 0xd0),
                        "Neon" | "Emissive" => theme::warn(),
                        "ShadowMap" | "PBR" => theme::good(),
                        _ => theme::accent(),
                    };
                    badge(ui, fl, tint(c, 0.18), lift(c));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("z {:.5} · α {:.2}", f.depth, f.alpha))
                            .font(FontId::monospace(11.0))
                            .color(theme::muted()),
                    );
                });
            });

            ui.add_space(6.0);
            let r = ui.available_rect_before_wrap();
            hline(ui, r.left(), r.right(), r.top(), theme::line2());
            ui.add_space(6.0);

            // Surface properties row: Albedo + Normal + 5 visual gauges
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(10.0, 5.0);
                // Albedo chip
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    draw_color_swatch(ui, lin_color32(f.albedo), Vec2::splat(14.0), 2.0);
                    ui.label(RichText::new("Albedo").font(tiny()).color(theme::faint()));
                    ui.label(
                        RichText::new(format!("({:.2}, {:.2}, {:.2})", f.albedo[0], f.albedo[1], f.albedo[2]))
                            .font(FontId::monospace(11.0))
                            .color(theme::text()),
                    );
                });
                // Normal chip
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    let nc = Color32::from_rgb(
                        ((f.normal[0] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0) as u8,
                        ((f.normal[1] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0) as u8,
                        ((f.normal[2] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0) as u8,
                    );
                    draw_color_swatch(ui, nc, Vec2::splat(14.0), 7.0);
                    ui.label(RichText::new("Normal").font(tiny()).color(theme::faint()));
                    ui.label(
                        RichText::new(format!("({:.2}, {:.2}, {:.2})", f.normal[0], f.normal[1], f.normal[2]))
                            .font(FontId::monospace(11.0))
                            .color(theme::text()),
                    );
                });
            });

            ui.add_space(6.0);
            // 0..1 mini gauges
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(10.0, 4.0);
                mini_gauge(ui, "Rough", f.roughness, theme::muted());
                mini_gauge(ui, "F0", f.metallic_f0, theme::accent());
                mini_gauge(ui, "Shadow", f.shadow_factor, theme::good());
                mini_gauge(ui, "Skylight", f.skylight, Color32::from_rgb(0x88, 0xc0, 0xd0));
                mini_gauge(ui, "GridSun", f.lightgrid_sun, theme::warn());
                if f.fog_factor > 0.001 {
                    mini_gauge(ui, "Fog", f.fog_factor, theme::muted());
                }
            });

            // Lighting energy contribution bars
            let terms: [(&str, [f32; 3]); 8] = [
                ("Ambient", f.ambient),
                ("Outdoor Sky", f.outdoor_sky),
                ("Env Diffuse", f.env_diffuse),
                ("Env Specular", f.env_specular),
                ("Sun Diffuse", f.sun_diffuse),
                ("Sun Specular", f.sun_specular),
                ("Local Diffuse", f.local_diffuse),
                ("Local Specular", f.local_specular),
            ];
            let active_terms: Vec<(&str, [f32; 3], f32)> = terms
                .iter()
                .filter_map(|&(name, rgb)| {
                    let lum = (0.2126 * rgb[0].max(0.0) + 0.7152 * rgb[1].max(0.0) + 0.0722 * rgb[2].max(0.0)).max(0.0);
                    let mag = rgb[0].abs() + rgb[1].abs() + rgb[2].abs();
                    (mag > 1e-4).then_some((name, rgb, lum))
                })
                .collect();

            if !active_terms.is_empty() {
                ui.add_space(8.0);
                let total_lum: f32 = active_terms.iter().map(|t| t.2).sum::<f32>().max(1e-4);
                let row_w = ui.available_width().max(180.0);
                for (name, rgb, lum) in &active_terms {
                    let share = (*lum / total_lum).clamp(0.0, 1.0);
                    let (rr, _) = ui.allocate_exact_size(Vec2::new(row_w, 20.0), Sense::hover());
                    let p = ui.painter();
                    let cy = rr.center().y;
                    let sw = lin_color32(*rgb);
                    paint_swatch_rect(p, Rect::from_min_size(Pos2::new(rr.left(), cy - 5.0), Vec2::splat(10.0)), sw, 2.0);
                    p.text(Pos2::new(rr.left() + 16.0, cy), Align2::LEFT_CENTER, *name, small(), theme::muted());

                    let rgb_str = format!("({:.3}, {:.3}, {:.3})", rgb[0], rgb[1], rgb[2]);
                    let val_r = p.text(Pos2::new(rr.right(), cy), Align2::RIGHT_CENTER, rgb_str, FontId::monospace(11.0), theme::text());
                    let pct_r = p.text(
                        Pos2::new(val_r.left() - 8.0, cy),
                        Align2::RIGHT_CENTER,
                        format!("{:>3.0}%", share * 100.0),
                        FontId::monospace(10.5),
                        theme::faint(),
                    );
                    let bar_left = rr.left() + 114.0;
                    let bar_right = (pct_r.left() - 8.0).max(bar_left);
                    if bar_right - bar_left >= 24.0 {
                        let bw = bar_right - bar_left;
                        let tr = Rect::from_min_size(Pos2::new(bar_left, cy - 3.0), Vec2::new(bw, 6.0));
                        p.rect_filled(tr, 2.0, theme::deep());
                        let fill_col = if sw.r() < 40 && sw.g() < 40 && sw.b() < 40 {
                            theme::accent()
                        } else {
                            sw
                        };
                        p.rect_filled(
                            Rect::from_min_size(tr.left_top(), Vec2::new((bw * share).max(2.0), 6.0)),
                            2.0,
                            fill_col,
                        );
                    }
                }
            }

            // Final Output Linear row
            ui.add_space(6.0);
            let r = ui.available_rect_before_wrap();
            hline(ui, r.left(), r.right(), r.top(), theme::line2());
            ui.add_space(5.0);
            let row_w = ui.available_width().max(160.0);
            let (or, _) = ui.allocate_exact_size(Vec2::new(row_w, 20.0), Sense::hover());
            let p = ui.painter();
            let cy = or.center().y;
            paint_swatch_rect(p, Rect::from_min_size(Pos2::new(or.left(), cy - 6.0), Vec2::splat(12.0)), lin_color32(f.output_linear), 2.0);
            p.text(Pos2::new(or.left() + 18.0, cy), Align2::LEFT_CENTER, "Output Linear", strong(12.0, ui), theme::white());
            p.text(
                Pos2::new(or.right(), cy),
                Align2::RIGHT_CENTER,
                format!("({:.3}, {:.3}, {:.3})", f.output_linear[0], f.output_linear[1], f.output_linear[2]),
                mono(),
                theme::white(),
            );
        });
}

fn show_world_hits(ui: &mut Ui, res: &PixelInspectResult, can_select: bool) {
    theme::section(ui, &format!("3D World Ray Stack · {} hit{}", res.world_hits.len(), if res.world_hits.len() == 1 { "" } else { "s" }), true);
    if res.world_hits.is_empty() {
        ui.label(RichText::new("Camera ray missed all 3D geometry (hit sky).").font(small()).color(theme::muted()));
        return;
    }

    let w = ui.available_width().max(200.0);
    for (i, hit) in res.world_hits.iter().enumerate() {
        let is_primary = !hit.occluded_by_opaque && i == 0;
        let card_bg = if is_primary {
            theme::panel()
        } else {
            theme::deep()
        };
        let border = if is_primary { theme::line() } else { theme::line2() };

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            // Depth rail node
            let (rail, _) = ui.allocate_exact_size(Vec2::new(14.0, 44.0), Sense::hover());
            let rp = ui.painter();
            if i > 0 {
                rp.vline(rail.center().x, rail.top()..=rail.center().y - 5.0, Stroke::new(1.5, theme::line()));
            }
            if i + 1 < res.world_hits.len() {
                rp.vline(rail.center().x, rail.center().y + 5.0..=rail.bottom() + 8.0, Stroke::new(1.5, theme::line()));
            }
            if hit.occluded_by_opaque {
                rp.circle_stroke(rail.center(), 4.0, Stroke::new(1.5, theme::faint()));
            } else {
                rp.circle_filled(rail.center(), 4.5, if is_primary { theme::accent() } else { theme::good() });
            }

            egui::Frame::NONE
                .fill(card_bg)
                .stroke(Stroke::new(1.0, border))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(egui::Margin::symmetric(9, 6))
                .show(ui, |ui| {
                    ui.set_width((w - 42.0).max(140.0));
                    let (parent, leaf) = split_path(&hit.path);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        draw_color_swatch(
                            ui,
                            Color32::from_rgb(hit.color[0], hit.color[1], hit.color[2]),
                            Vec2::splat(12.0),
                            2.0,
                        );
                        ui.label(
                            RichText::new(leaf)
                                .font(strong(12.5, ui))
                                .color(if hit.occluded_by_opaque { theme::muted() } else { theme::white() }),
                        );
                        if !parent.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(parent)
                                        .font(tiny())
                                        .color(theme::faint()),
                                )
                                .truncate(),
                            );
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if can_select {
                                if let Some(r) = hit.instance_ref {
                                    if icon_btn(ui, "arrow-up-right", "Select in Explorer", false).clicked() {
                                        pixel_inspect::request_select_instance(r);
                                    }
                                }
                            }
                            ui.label(
                                RichText::new(format!("{:.1} st", hit.distance))
                                    .font(FontId::monospace(11.0))
                                    .color(theme::muted()),
                            );
                        });
                    });
                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(5.0, 3.0);
                        badge(ui, &hit.class_name, theme::deep(), theme::text());
                        badge(ui, &hit.material, theme::panel2(), theme::muted());
                        badge(
                            ui,
                            &hit.render_path,
                            tint(theme::accent(), 0.16),
                            lift(theme::accent()),
                        );
                        if hit.transparency > 0.001 {
                            badge(
                                ui,
                                &format!("transp {:.2}", hit.transparency),
                                tint(Color32::from_rgb(0x88, 0xc0, 0xd0), 0.18),
                                lift(Color32::from_rgb(0x88, 0xc0, 0xd0)),
                            );
                        }
                        if hit.occluded_by_opaque {
                            badge(ui, "occluded", theme::deep(), theme::faint());
                        }
                    });
                    if !hit.assets.is_empty() {
                        ui.add_space(3.0);
                        ui.label(
                            RichText::new(hit.assets.join("  ·  "))
                                .font(FontId::monospace(10.5))
                                .color(theme::faint()),
                        );
                    }
                });
        });
        if i + 1 < res.world_hits.len() {
            ui.add_space(5.0);
        }
    }
}

fn show_lighting(ui: &mut Ui, res: &PixelInspectResult, can_select: bool) {
    theme::section(ui, "Lighting, Shadows & PostFX", true);
    let Some(l) = &res.lighting else {
        ui.label(RichText::new("No 3D surface hit to sample lighting.").font(small()).color(theme::muted()));
        return;
    };

    let w = ui.available_width().max(200.0);
    egui::Frame::NONE
        .fill(theme::panel())
        .stroke(Stroke::new(1.0, theme::line2()))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width((w - 20.0).max(160.0));
            let casc = l
                .sun_cascade
                .map_or_else(|| "Outside cascades".to_string(), |c| format!("Cascade {c}"));
            theme::kv(
                ui,
                "Sun & Shadows",
                &format!(
                    "{casc} · irrad {:.2} · {}",
                    l.sun_irradiance,
                    if l.sun_shadows_enabled { "shadows on" } else { "shadows off" }
                ),
                theme::text(),
            );
            if let (Some(sky), Some(sun)) = (l.lightgrid_skylight, l.lightgrid_sun) {
                theme::kv(ui, "LightGrid Voxel", &format!("skylight {sky:.2} · sun_vis {sun:.2}"), theme::text());
            }
            theme::kv(
                ui,
                "Environment IBL",
                &format!(
                    "diff {:.2} · spec {:.2} · probe {:.2}",
                    l.env_diffuse_scale, l.env_specular_scale, l.env_probe_blend
                ),
                theme::muted(),
            );
            theme::kv(
                ui,
                "Fog & Atmosphere",
                &format!(
                    "fog {} · density {:.2}",
                    if l.fog_enabled { "on" } else { "off" },
                    l.atmosphere_density
                ),
                theme::muted(),
            );

            if !l.active_postfx.is_empty() {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(4.0, 3.0);
                    ui.label(RichText::new("PostFX").font(tiny()).color(theme::faint()));
                    for fx in &l.active_postfx {
                        badge(ui, fx, tint(theme::accent(), 0.16), lift(theme::accent()));
                    }
                });
            }

            if !l.local_lights.is_empty() {
                ui.add_space(6.0);
                let r = ui.available_rect_before_wrap();
                hline(ui, r.left(), r.right(), r.top(), theme::line2());
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("LOCAL LIGHTS COVERING HIT ({})", l.local_lights.len()))
                        .font(tiny())
                        .color(theme::faint())
                        .extra_letter_spacing(0.5),
                );
                ui.add_space(3.0);
                for ll in &l.local_lights {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        draw_color_swatch(ui, lin_color32(ll.color), Vec2::splat(10.0), 5.0);
                        let (_, leaf) = split_path(&ll.path);
                        ui.label(RichText::new(leaf).font(small()).color(theme::white()));
                        badge(ui, &ll.kind, theme::deep(), theme::muted());
                        let sm_col = if ll.shadow_mode.starts_with("ShadowMap") {
                            theme::good()
                        } else if ll.shadow_mode.starts_with("Voxel") {
                            theme::accent()
                        } else {
                            theme::faint()
                        };
                        badge(ui, &ll.shadow_mode, tint(sm_col, 0.16), lift(sm_col));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if can_select {
                                if let Some(r) = ll.instance_ref {
                                    if icon_btn(ui, "arrow-up-right", "Select light in Explorer", false).clicked() {
                                        pixel_inspect::request_select_instance(r);
                                    }
                                }
                            }
                            ui.label(
                                RichText::new(format!("{:.1}/{:.0}st", ll.distance, ll.range))
                                    .font(FontId::monospace(10.5))
                                    .color(theme::muted()),
                            );
                        });
                    });
                }
            }
        });
}

fn show_gui_layers(ui: &mut Ui, state: &mut State, res: &PixelInspectResult, can_select: bool) {
    let painted_count = res.gui_layers.iter().filter(|g| g.painted).count();
    theme::section(
        ui,
        &format!("2D GUI & Overlays · {painted_count} painted / {} total", res.gui_layers.len()),
        true,
    );
    let w = ui.available_width().max(200.0);
    let mut shown = 0usize;
    for g in &res.gui_layers {
        if !state.show_unpainted_gui && !g.painted {
            continue;
        }
        shown += 1;
        egui::Frame::NONE
            .fill(if g.painted { theme::panel() } else { theme::deep() })
            .stroke(Stroke::new(1.0, theme::line2()))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(egui::Margin::symmetric(9, 5))
            .show(ui, |ui| {
                ui.set_width((w - 18.0).max(140.0));
                let (parent, leaf) = split_path(&g.path);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(
                        RichText::new(leaf)
                            .font(strong(12.0, ui))
                            .color(if g.painted { theme::white() } else { theme::muted() }),
                    );
                    if !parent.is_empty() {
                        ui.add(
                            egui::Label::new(RichText::new(parent).font(tiny()).color(theme::faint()))
                                .truncate(),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if can_select {
                            if let Some(r) = g.instance_ref {
                                if icon_btn(ui, "arrow-up-right", "Select GUI in Explorer", false).clicked() {
                                    pixel_inspect::request_select_instance(r);
                                }
                            }
                        }
                        ui.label(
                            RichText::new(format!("Z={}", g.z_index))
                                .font(FontId::monospace(11.0))
                                .color(theme::muted()),
                        );
                    });
                });
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(4.0, 2.0);
                    badge(ui, &g.class_name, theme::deep(), theme::text());
                    let lc = if g.layer.contains("CoreGui") {
                        theme::warn()
                    } else if g.layer.contains("ViewportFrame") {
                        theme::good()
                    } else {
                        Color32::from_rgb(0x88, 0xc0, 0xd0)
                    };
                    badge(ui, &g.layer, tint(lc, 0.18), lift(lc));
                    if g.blocks_input {
                        badge(ui, "blocks input", tint(theme::warn(), 0.2), lift(theme::warn()));
                    }
                    if !g.painted {
                        badge(ui, "transparent", theme::deep(), theme::faint());
                    }
                });
            });
        ui.add_space(4.0);
    }
    if shown == 0 {
        ui.label(
            RichText::new("No painted 2D GUI elements cover this pixel.")
                .font(small())
                .color(theme::muted()),
        );
    }
}

fn mini_gauge(ui: &mut Ui, label: &str, value: f32, col: Color32) {
    let frac = value.clamp(0.0, 1.0);
    let w = 92.0;
    let (r, _) = ui.allocate_exact_size(Vec2::new(w, 24.0), Sense::hover());
    let p = ui.painter();
    p.text(Pos2::new(r.left(), r.top() + 5.0), Align2::LEFT_CENTER, label, tiny(), theme::faint());
    p.text(
        Pos2::new(r.right(), r.top() + 5.0),
        Align2::RIGHT_CENTER,
        format!("{value:.2}"),
        FontId::monospace(10.5),
        theme::text(),
    );
    let tr = Rect::from_min_size(Pos2::new(r.left(), r.bottom() - 7.0), Vec2::new(w, 4.0));
    p.rect_filled(tr, 2.0, theme::deep());
    p.rect_filled(
        Rect::from_min_size(tr.left_top(), Vec2::new((w * frac).max(if frac > 0.0 { 2.0 } else { 0.0 }), 4.0)),
        2.0,
        col,
    );
}

fn icon_btn(ui: &mut Ui, icon: &str, tooltip: &str, active: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::click());
    let bg = if active {
        theme::seg_on()
    } else if resp.hovered() {
        theme::panel2()
    } else {
        theme::panel()
    };
    let stroke = if active {
        theme::primary_line()
    } else if resp.hovered() {
        theme::muted()
    } else {
        theme::line()
    };
    let fg = if active || resp.hovered() { theme::white() } else { theme::muted() };
    let p = ui.painter();
    p.rect(rect, CornerRadius::same(3), bg, Stroke::new(1.0, stroke), StrokeKind::Inside);
    rustudio_engine::ti::paint(p, Rect::from_center_size(rect.center(), Vec2::splat(13.0)), icon, fg);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.on_hover_text(tooltip)
}

fn draw_color_swatch(ui: &mut Ui, col: Color32, size: Vec2, radius: f32) {
    let (r, _) = ui.allocate_exact_size(size, Sense::hover());
    paint_swatch_rect(ui.painter(), r, col, radius);
}

fn paint_swatch_rect(p: &egui::Painter, r: Rect, col: Color32, radius: f32) {
    if col.a() < 255 {
        p.rect_filled(r, radius, Color32::from_gray(72));
        let half = r.size() * 0.5;
        p.rect_filled(Rect::from_min_size(r.min, half), 0.0, Color32::from_gray(116));
        p.rect_filled(Rect::from_min_size(r.min + half, half), 0.0, Color32::from_gray(116));
    }
    p.rect_filled(r, radius, col);
    p.rect_stroke(r, radius, Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 35)), StrokeKind::Inside);
}

fn split_path(path: &str) -> (&str, &str) {
    match path.rsplit_once('.') {
        Some((p, leaf)) => (p, leaf),
        None => ("", path),
    }
}

fn short_pass_name(id: &str) -> &'static str {
    match id {
        "scene" => "Scene",
        "split_see_through" => "Water/Glass",
        "ssao" => "SSAO",
        "world_gui_fx" => "WorldFX",
        "forcefield" => "ForceField",
        "dof" => "DoF",
        "bloom" => "Bloom",
        "sunrays" => "SunRays",
        "blur" => "Blur",
        "postfx_image" => "Tonemap",
        "adorn3d" => "Adorn3D",
        "highlights" => "Highlights",
        _ => "Pass",
    }
}

fn stage_display_name(stage: &str) -> &'static str {
    match stage {
        "part" => "Part PBR (shader.wgsl::part_shade)",
        "part_low" => "Part Low-Detail (shade_opaque_low)",
        "decal_low" => "Decal Low-Detail (shade_decal_low)",
        "terrain" => "Terrain (SmoothCluster)",
        "sky" => "Sky / Atmosphere (fs_sky)",
        "water" => "Terrain Water (SmoothWater)",
        "grass" => "Decoration Grass (fs_grass)",
        _ => "Fragment",
    }
}

fn lin_color32(rgb: [f32; 3]) -> Color32 {
    let [r, g, b] = pixel_inspect::linear_to_srgb_u8(rgb);
    Color32::from_rgb(r, g, b)
}

fn tap_color32(rgba: [f32; 4], space: ColorSpace) -> Color32 {
    match space {
        ColorSpace::HdrLinear => lin_color32([rgba[0], rgba[1], rgba[2]]),
        ColorSpace::Srgb8 => Color32::from_rgb(
            (rgba[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
            (rgba[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
            (rgba[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        ),
    }
}
