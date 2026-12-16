//! The GPU tab: each timed pass's mean and worst time per GPU frame over
//! the selection, its share of the GPU's timed work, its history, and the
//! interactive Pixel Path Inspector.
//! Timestamp queries run while the profiler records.

use std::collections::HashMap;

use egui::{Align, Align2, CursorIcon, Layout, Pos2, Rect, Sense, Ui, Vec2};
use rustudio_core::profiler::{analysis, pixel_inspect, Capture, Cat, FrameKind};

use crate::theme::*;
use crate::{display_name, ProfilerWindow, Sel};

/// "gpu: scene (opaque, terrain, …)" → "Scene (opaque, terrain, …)".
fn pass_title(name: &str) -> String {
    let words: Vec<String> = display_name(name)
        .split(' ')
        .map(|w| match w {
            "ssao" => "SSAO".to_string(),
            "gui" => "GUI".to_string(),
            "ui" => "UI".to_string(),
            "egui" => "egui".to_string(),
            w => w.to_string(),
        })
        .collect();
    let n = words.join(" ");
    let mut c = n.chars();
    match c.next() {
        Some(f) if f.is_lowercase() && !n.starts_with("egui") => {
            f.to_uppercase().collect::<String>() + c.as_str()
        }
        _ => n,
    }
}

pub(crate) fn show(w: &mut ProfilerWindow, ui: &mut Ui, cap: &Capture) {
    let r = ui.max_rect();
    // the selection, or the last two seconds of GPU frames
    let (t0, t1) = match w.sel {
        Sel::Range(a, b) => (a, b),
        Sel::Frame(_) => w.sel_range(cap),
        Sel::Latest => {
            let f = cap.frames_of(FrameKind::Gpu);
            match (f.len().checked_sub(120.min(f.len())), f.back()) {
                (Some(i), Some(l)) if !f.is_empty() => (f[i].start, l.end),
                _ => cap.time_range().unwrap_or((0, 1)),
            }
        }
    };
    let (passes, per_frame) = analysis::gpu_passes(cap, t0, t1);
    let pass_ms: HashMap<String, f64> = passes
        .iter()
        .map(|p| (cap.name(p.name).to_string(), p.avg_ns as f64 / 1e6))
        .collect();
    let pixel_res = pixel_inspect::latest_result();
    let armed = pixel_inspect::armed();
    let pending = pixel_inspect::is_pending();
    let freeze = pixel_inspect::freeze_frame();
    let probe_on = pixel_inspect::include_shader_probe();

    let bar = Rect::from_min_size(r.left_top(), Vec2::new(r.width(), SUBBAR_H));
    hline(ui, bar.left(), bar.right(), bar.bottom() - 1.0, crate::theme::line2());
    {
        let mut c = crate::region(ui, bar.shrink2(Vec2::new(10.0, 0.0)), "gpu-bar");
        c.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(
                egui::RichText::new(format!("GPU frame {:.1} ms", per_frame as f64 / 1e6))
                    .font(strong(13.0, ui))
                    .color(crate::theme::white()),
            );
            let gpu = if cap.meta.gpu.is_empty() {
                "GPU unknown".to_string()
            } else {
                cap.meta.gpu.clone()
            };
            let frames = analysis::frames_in(cap, FrameKind::Gpu, t0, t1).count();
            let info = format!("· {gpu} · {frames} GPU frames");

            // Reserve room on the right for our crisp native buttons
            let show_extra = armed || pixel_res.is_some();
            let btn_reserve = if show_extra { 310.0 } else { 140.0 };
            let info_w = (ui.available_width() - btn_reserve).max(40.0);
            if info_w > 60.0 {
                ui.allocate_ui_with_layout(
                    Vec2::new(info_w, 20.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_width(info_w);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(info)
                                    .font(body())
                                    .color(crate::theme::muted()),
                            )
                            .truncate(),
                        );
                    },
                );
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let inspect_label = if pending {
                    "Capturing…"
                } else if armed {
                    "Picking Pixel"
                } else {
                    "Inspect Pixel"
                };
                let inspect_kind = if armed || pending {
                    BtnKind::Primary
                } else {
                    BtnKind::Normal
                };
                if button_ex(
                    ui,
                    inspect_label,
                    inspect_kind,
                    if armed && !pending { Some(good()) } else { None },
                    if armed && !pending { None } else { Some("color-picker") },
                )
                .on_hover_text("Click any pixel in the 3D viewport to inspect every GPU pass, WGSL shader term, 3D surface, light, and 2D GUI layer that produced it")
                .clicked()
                {
                    pixel_inspect::set_armed(!armed);
                    ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                }
                if show_extra {
                    if button_ex(
                        ui,
                        if freeze { "Frozen" } else { "Freeze" },
                        if freeze { BtnKind::On } else { BtnKind::Normal },
                        None,
                        Some(if freeze { "player-play" } else { "player-pause" }),
                    )
                    .on_hover_text("Pause Play simulation ticks while inspecting pixels")
                    .clicked()
                    {
                        pixel_inspect::set_freeze_frame(!freeze);
                    }
                    if button_ex(
                        ui,
                        "Shader Probe",
                        if probe_on { BtnKind::On } else { BtnKind::Normal },
                        None,
                        Some("cpu"),
                    )
                    .on_hover_text("Capture per-fragment WGSL shading terms & overdraw count via @group(3) probe buffer")
                    .clicked()
                    {
                        pixel_inspect::set_include_shader_probe(!probe_on);
                    }
                }
            });
        });
    }

    let body = Rect::from_min_max(Pos2::new(r.left(), bar.bottom()), r.right_bottom());
    let show_pixel_pane = pixel_res.is_some() || armed || pending;
    let side_by_side = show_pixel_pane && body.width() >= 780.0;

    let (table_rect, pixel_rect, sep_rect) = if show_pixel_pane {
        if side_by_side {
            let ratio = w.pixel.split_ratio.clamp(0.24, 0.68);
            let split_x = (body.left() + body.width() * ratio).round();
            let sep = Rect::from_min_max(
                Pos2::new(split_x - 3.0, body.top()),
                Pos2::new(split_x + 3.0, body.bottom()),
            );
            (
                Rect::from_min_max(body.left_top(), Pos2::new(split_x, body.bottom())),
                Some(Rect::from_min_max(Pos2::new(split_x + 1.0, body.top()), body.right_bottom())),
                Some(sep),
            )
        } else {
            let split_y = (body.top() + body.height() * 0.34).round();
            (
                Rect::from_min_max(body.left_top(), Pos2::new(body.right(), split_y)),
                Some(Rect::from_min_max(Pos2::new(body.left(), split_y + 1.0), body.right_bottom())),
                None,
            )
        }
    } else {
        (body, None, None)
    };

    // Map gpu_timing pass key -> (changed, ran, tap_id) from the active pixel capture
    let mut pixel_pass_status: HashMap<&str, (bool, bool, &str)> = HashMap::new();
    if let Some(ref res) = pixel_res {
        for tap in &res.passes {
            if let Some(key) = tap.gpu_pass_key.as_deref() {
                let entry = pixel_pass_status.entry(key).or_insert((false, false, tap.id.as_str()));
                entry.0 |= tap.changed;
                entry.1 |= tap.ran;
            }
        }
    }

    if passes.is_empty() {
        let msg = if w.cfg.gpu_timing {
            "No GPU timings in this range yet (adapter needs timestamp queries inside encoders)"
        } else {
            "GPU timing is off (Customize > Display)"
        };
        ui.painter().text(
            table_rect.center(),
            Align2::CENTER_CENTER,
            elide(ui, msg, &body_font(), table_rect.width() - 24.0),
            body_font(),
            crate::theme::faint(),
        );
    } else {
        let tw = table_rect.width();
        let compact = tw < 580.0;
        let avg_w = if compact { 64.0 } else { 100.0 };
        let max_w = if compact { 64.0 } else { 120.0 };
        let share_w = if compact {
            (tw - 150.0 - avg_w - max_w).clamp(72.0, 180.0)
        } else {
            (tw - 240.0 - avg_w - max_w - 140.0).clamp(130.0, 560.0)
        };
        let hist_w = if !compact && tw >= 240.0 + avg_w + max_w + share_w + 140.0 {
            140.0
        } else {
            0.0
        };
        let cols = [
            ("Pass", 0.0),
            ("Avg ms", avg_w),
            ("Max ms", max_w),
            ("Share", share_w),
            ("History", hist_w),
        ];
        let fixed: f32 = cols.iter().map(|c| c.1).sum();
        let name_w = (tw - fixed).max(140.0);
        let head = Rect::from_min_size(table_rect.left_top(), Vec2::new(tw, 28.0));
        fill(ui, head, crate::theme::panel());
        hline(ui, head.left(), head.right(), head.bottom() - 1.0, crate::theme::line());
        let hf = tiny();
        let p = ui.painter();
        let mut x = head.left();
        for (i, (t, wd)) in cols.iter().enumerate() {
            let wd = if i == 0 { name_w } else { *wd };
            if wd <= 0.0 {
                continue;
            }
            let lbl = t.to_uppercase();
            match i {
                1 | 2 => p.text(
                    Pos2::new(x + wd - 10.0, head.center().y),
                    Align2::RIGHT_CENTER,
                    lbl,
                    hf.clone(),
                    crate::theme::faint(),
                ),
                _ => p.text(
                    Pos2::new(x + 10.0, head.center().y),
                    Align2::LEFT_CENTER,
                    lbl,
                    hf.clone(),
                    crate::theme::faint(),
                ),
            };
            x += wd;
        }
        let rh = w.prefs.style.row_height() + 6.0;
        let color = w.prefs.style.cat_color(Cat::Gpu);
        let mut inner = crate::region(
            ui,
            Rect::from_min_max(Pos2::new(table_rect.left(), head.bottom()), table_rect.right_bottom()),
            "gpu-rows",
        );
        egui::ScrollArea::vertical()
            .id_salt("gpu-pass-scroll")
            .auto_shrink([false, false])
            .show(&mut inner, |ui| {
                for pass in &passes {
                    let raw_name = cap.name(pass.name);
                    let px_info = pixel_pass_status.get(raw_name).copied();
                    let changed_px = px_info.is_some_and(|(chg, _, _)| chg);
                    let is_sel = px_info.is_some_and(|(_, _, tid)| {
                        w.pixel.selected_pass_id.as_deref() == Some(tid)
                    });
                    let (rr, resp) = ui.allocate_exact_size(Vec2::new(tw, rh), Sense::click());
                    if is_sel {
                        ui.painter().rect_filled(rr, 0.0, crate::theme::sel_row());
                    } else if changed_px {
                        ui.painter()
                            .rect_filled(rr, 0.0, tint(crate::theme::good(), 0.12));
                    } else if resp.hovered() {
                        ui.painter()
                            .rect_filled(rr, 0.0, crate::theme::panel().gamma_multiply(0.6));
                    }
                    if changed_px {
                        ui.painter().rect_filled(
                            Rect::from_min_size(rr.left_top(), Vec2::new(3.0, rh)),
                            0.0,
                            crate::theme::good(),
                        );
                    }
                    if resp.clicked() {
                        if let Some((_, _, tap_id)) = px_info {
                            w.pixel.selected_pass_id = Some(tap_id.to_string());
                            w.pixel.expanded_pass_id = Some(tap_id.to_string());
                        }
                    }
                    hline(ui, rr.left(), rr.right(), rr.bottom() - 1.0, crate::theme::line2());
                    let p = ui.painter();
                    let cy = rr.center().y;
                    let row_swatch = match px_info {
                        Some((true, _, _)) => crate::theme::good(),
                        Some((false, _, _)) => crate::theme::faint(),
                        None => color,
                    };
                    swatch(ui, Pos2::new(rr.left() + 10.0, cy - 5.0), row_swatch);
                    let row_text = match px_info {
                        Some((true, _, _)) => crate::theme::white(),
                        Some((false, _, _)) => crate::theme::muted(),
                        None => crate::theme::text(),
                    };
                    let badge_space = if changed_px { 24.0 } else { 0.0 };
                    let title = elide(
                        ui,
                        &pass_title(raw_name),
                        &body_font(),
                        (name_w - 30.0 - badge_space).max(30.0),
                    );
                    p.text(
                        Pos2::new(rr.left() + 25.0, cy),
                        Align2::LEFT_CENTER,
                        title,
                        body_font(),
                        row_text,
                    );
                    if changed_px {
                        let br = Rect::from_center_size(
                            Pos2::new(rr.left() + name_w - 14.0, cy),
                            Vec2::new(16.0, 15.0),
                        );
                        p.rect_filled(br, 2.0, tint(crate::theme::good(), 0.22));
                        p.text(
                            br.center(),
                            Align2::CENTER_CENTER,
                            "Δ",
                            egui::FontId::proportional(10.0),
                            lift(crate::theme::good()),
                        );
                    }
                    let mut x = rr.left() + name_w;
                    let off = pass.frames_present == 0;
                    let avg = if off {
                        "off".to_string()
                    } else {
                        format!("{:.2}", pass.avg_ns as f64 / 1e6)
                    };
                    p.text(
                        Pos2::new(x + avg_w - 10.0, cy),
                        Align2::RIGHT_CENTER,
                        avg,
                        mono(),
                        if off { crate::theme::faint() } else { row_text },
                    );
                    x += avg_w;
                    p.text(
                        Pos2::new(x + max_w - 10.0, cy),
                        Align2::RIGHT_CENTER,
                        format!("{:.2}", pass.max_ns as f64 / 1e6),
                        mono(),
                        row_text,
                    );
                    x += max_w;
                    let share = pass.share as f32;
                    let bw = share * (share_w - 52.0).max(20.0);
                    p.rect_filled(
                        Rect::from_min_size(Pos2::new(x + 8.0, cy - 2.5), Vec2::new(bw.max(2.0), 5.0)),
                        2.5,
                        row_swatch,
                    );
                    p.text(
                        Pos2::new(x + 14.0 + bw, cy),
                        Align2::LEFT_CENTER,
                        format!("{:.1}%", share * 100.0),
                        mono(),
                        row_text,
                    );
                    x += share_w;
                    let n = pass.history.len().saturating_sub(1).max(1).min(pass.history.len());
                    let hist: Vec<f64> = pass.history[..n]
                        .iter()
                        .rev()
                        .take(60)
                        .rev()
                        .map(|v| *v as f64)
                        .collect();
                    if hist_w > 0.0 {
                        sparkline(
                            p,
                            Rect::from_min_size(Pos2::new(x + 8.0, rr.top() + 7.0), Vec2::new(116.0, rh - 14.0)),
                            &hist,
                            row_swatch,
                        );
                    }
                    let tip = format!(
                        "{}\nmean {:.3} ms · worst {:.3} ms · in {} of {} GPU frames",
                        pass_title(raw_name),
                        pass.avg_ns as f64 / 1e6,
                        pass.max_ns as f64 / 1e6,
                        pass.frames_present,
                        pass.history.len()
                    );
                    resp.on_hover_text(tip);
                }
            });
    }

    if let Some(pr) = pixel_rect {
        if let Some(sep) = sep_rect {
            let sresp = ui.interact(sep, ui.id().with("gpu-pixel-split"), Sense::drag());
            let active = sresp.hovered() || sresp.dragged();
            if active {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
            }
            if sresp.dragged() {
                if let Some(pos) = ui.ctx().pointer_latest_pos() {
                    w.pixel.split_ratio =
                        ((pos.x - body.left()) / body.width().max(1.0)).clamp(0.24, 0.68);
                }
            }
            let sep_col = if active { crate::theme::accent() } else { crate::theme::line() };
            vline(ui, pr.left() - 1.0, pr.top(), pr.bottom(), sep_col);
        } else {
            hline(ui, pr.left(), pr.right(), pr.top() - 1.0, crate::theme::line());
        }

        let mut pane = crate::region(ui, pr, "pixel-inspector-pane");
        if let Some(ref res) = pixel_res {
            let mut toast_msg = None;
            crate::pixel::show(
                &mut pane,
                &mut w.pixel,
                res,
                &pass_ms,
                w.can_open_scripts,
                &mut toast_msg,
            );
            if let Some(msg) = toast_msg {
                w.toast(msg);
            }
        } else {
            crate::pixel::show_empty(&mut pane, pending);
        }
    }
}

fn body_font() -> egui::FontId {
    body()
}
