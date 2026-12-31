use super::*;
use egui::{
    pos2, vec2, Align2, Color32, CornerRadius, FontId, Frame, Rect, RichText, Sense, Stroke,
    StrokeKind, Ui,
};
use rustudio_engine::{theme, ti};

fn surface() -> Frame {
    Frame::new()
        .fill(theme::panel())
        .inner_margin(22)
        .corner_radius(14)
        .stroke(Stroke::new(1., theme::divider()))
        .shadow(egui::epaint::Shadow {
            offset: [0, 8],
            blur: 28,
            spread: 1,
            color: Color32::from_black_alpha(if theme::is_dark() { 95 } else { 42 }),
        })
}

fn well() -> Frame {
    Frame::new()
        .fill(if theme::is_dark() {
            theme::bg()
        } else {
            theme::panel_alt()
        })
        .inner_margin(egui::Margin::symmetric(12, 10))
        .corner_radius(10)
        .stroke(Stroke::new(1., theme::divider().gamma_multiply(0.75)))
}

fn name(title: &str) -> &str {
    title
        .strip_suffix(".rbxlx")
        .or_else(|| title.strip_suffix(".rbxl"))
        .unwrap_or(title)
}

fn tint(color: Color32) -> Color32 {
    theme::panel().lerp_to_gamma(color, if theme::is_dark() { 0.20 } else { 0.11 })
}

pub(super) fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < 100.0 * KB {
        format!("{:.1} KB", b / KB)
    } else if b < MB {
        format!("{:.0} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}

fn format_count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn format_elapsed(d: Duration) -> String {
    let secs = d.as_secs_f32();
    if secs < 60.0 {
        format!("{secs:.1}s")
    } else {
        let total = d.as_secs();
        format!("{}m {:02}s", total / 60, total % 60)
    }
}

fn format_rate(bytes: u64, elapsed: Duration) -> Option<String> {
    let secs = elapsed.as_secs_f64();
    if bytes == 0 || secs < 0.15 {
        return None;
    }
    Some(format!("{}/s", format_bytes((bytes as f64 / secs) as u64)))
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

fn action(ui: &mut Ui, label: &str, width: f32, primary: bool) -> bool {
    let fill = if primary {
        theme::accent()
    } else {
        theme::panel_alt()
    };
    let ink = if primary {
        theme::text_on(fill)
    } else {
        theme::text()
    };
    let button = egui::Button::new(RichText::new(label).size(13.5).strong().color(ink))
        .fill(fill)
        .corner_radius(9.)
        .stroke(if primary {
            Stroke::NONE
        } else {
            Stroke::new(1., theme::divider())
        });
    ui.add_sized([width, 40.], button)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

fn icon(ui: &Ui, center: egui::Pos2, size: f32, glyph: &str, color: Color32) {
    ti::paint(
        ui.painter(),
        Rect::from_center_size(center, vec2(size, size)),
        glyph,
        color,
    );
}

fn pill_icon_button(
    ui: &mut Ui,
    glyph: &str,
    label: &str,
    font_size: f32,
    height: f32,
) -> egui::Response {
    let font = FontId::proportional(font_size);
    let text_w = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), theme::text())
        .size()
        .x;
    let icon_size = (font_size + 1.5).clamp(13., 16.);
    let pad_x = 10.0;
    let gap = 6.0;
    let width = pad_x + icon_size + gap + text_w + pad_x;
    let (r, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let bg = if resp.hovered() || resp.has_focus() {
        theme::hover_bg()
    } else {
        theme::panel_alt()
    };
    ui.painter().rect_filled(r, CornerRadius::same(8), bg);
    ui.painter().rect_stroke(
        r,
        CornerRadius::same(8),
        Stroke::new(1., theme::divider()),
        StrokeKind::Inside,
    );
    icon(
        ui,
        pos2(r.left() + pad_x + icon_size * 0.5, r.center().y),
        icon_size,
        glyph,
        theme::text(),
    );
    ui.painter().text(
        pos2(r.left() + pad_x + icon_size + gap, r.center().y),
        Align2::LEFT_CENTER,
        label,
        font,
        theme::text(),
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn paint_badge(p: &egui::Painter, thumb: Rect, label: &str, dot_color: Color32) {
    let font = FontId::proportional(10.5);
    let text_w = p
        .layout_no_wrap(label.to_owned(), font.clone(), Color32::WHITE)
        .size()
        .x;
    let w = (text_w + 22.0).min((thumb.width() - 16.0).max(28.0));
    let b = Rect::from_min_size(thumb.min + vec2(8.0, 8.0), vec2(w, 20.0));
    p.rect_filled(b, CornerRadius::same(10), Color32::from_black_alpha(185));
    p.rect_stroke(
        b,
        CornerRadius::same(10),
        Stroke::new(0.75, Color32::from_white_alpha(45)),
        StrokeKind::Inside,
    );
    p.circle_filled(pos2(b.min.x + 8.5, b.center().y), 3.0, dot_color);
    p.text(
        pos2(b.min.x + 15.0, b.center().y),
        Align2::LEFT_CENTER,
        label,
        font,
        Color32::WHITE,
    );
}

// The place title is private until the selected editor approves the connection.
pub(crate) struct DeviceCard {
    pub title: String,
    pub subtitle: String,
    pub texture: Option<(egui::TextureId, egui::Vec2)>,
    nearby: Option<Computer>,
}

impl DeviceCard {
    pub fn paired(&self) -> bool {
        self.nearby.is_none()
    }

    pub fn paint_nearby_thumb(&self, p: &egui::Painter, r: Rect, top_radius: u8) {
        let top_cr = CornerRadius {
            nw: top_radius,
            ne: top_radius,
            sw: 0,
            se: 0,
        };
        let bg = if theme::is_dark() {
            theme::panel_alt()
        } else {
            theme::bg()
        };
        p.rect_filled(r, top_cr, bg);
        let top_half = Rect::from_min_max(r.min, pos2(r.max.x, r.center().y));
        p.rect_filled(
            top_half,
            top_cr,
            theme::accent().gamma_multiply(if theme::is_dark() { 0.08 } else { 0.05 }),
        );
        let badge_side = (r.height().min(r.width()) * 0.44).clamp(40.0, 60.0);
        let badge_rect = Rect::from_center_size(r.center(), vec2(badge_side, badge_side));
        p.rect_filled(badge_rect, CornerRadius::same(14), tint(theme::accent()));
        p.rect_stroke(
            badge_rect,
            CornerRadius::same(14),
            Stroke::new(1.0, theme::accent().gamma_multiply(0.35)),
            StrokeKind::Inside,
        );
        let icon_size = badge_side * 0.56;
        ti::paint(
            p,
            Rect::from_center_size(r.center(), vec2(icon_size, icon_size)),
            "device-desktop",
            theme::accent(),
        );
        paint_badge(p, r, "LAN", theme::accent());
        p.line_segment(
            [pos2(r.min.x, r.max.y), pos2(r.max.x, r.max.y)],
            Stroke::new(1.0, theme::divider().gamma_multiply(0.5)),
        );
    }

    pub fn paint_paired_overlay(&self, p: &egui::Painter, r: Rect, hovered: bool) {
        paint_badge(p, r, "Paired", theme::success());
        let play_r = Rect::from_center_size(
            pos2(r.max.x - 20.0, r.max.y - 20.0),
            vec2(26.0, 26.0),
        );
        let bg = if hovered {
            theme::accent()
        } else {
            Color32::from_black_alpha(175)
        };
        p.circle_filled(play_r.center(), 13.0, bg);
        p.circle_stroke(
            play_r.center(),
            13.0,
            Stroke::new(1.0, Color32::from_white_alpha(if hovered { 90 } else { 45 })),
        );
        ti::paint(
            p,
            Rect::from_center_size(play_r.center() + vec2(1.0, 0.0), vec2(13.0, 13.0)),
            "player-play-filled",
            Color32::WHITE,
        );
    }

    pub fn interact(&self, response: egui::Response, state: &mut DevicePlay) {
        if self.nearby.is_none() && std::mem::take(&mut state.reveal_card) {
            response.scroll_to_me(None);
        }
        let action_label = if self.nearby.is_some() {
            "Pair & play"
        } else {
            "Play again"
        };
        let hint = if self.subtitle == action_label {
            format!("{} · {action_label}", self.title)
        } else {
            format!("{} · {}\n{action_label}", self.title, self.subtitle)
        };
        let response = response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(hint);
        if response.clicked() {
            let result = match &self.nearby {
                Some(pc) => state.connect(pc.clone()),
                None => state.play(),
            };
            if let Err(err) = result {
                state.fail(err);
            }
        }
    }
}

impl DevicePlay {
    pub(crate) fn resume_search(&mut self, ctx: &egui::Context, game: &Game) {
        if !matches!(self.phase, Phase::Idle) || self.open || self.user_stopped_search {
            return;
        }
        #[cfg(target_os = "ios")]
        {
            let first = ctx.data_mut(|d| {
                let checked =
                    d.get_temp_mut_or_default::<bool>(egui::Id::new("device-auto-browse"));
                !std::mem::replace(checked, true)
            });
            if first && discovery_pref().is_file() {
                self.browse(game);
                self.passive_browse = true;
            }
        }
        #[cfg(not(target_os = "ios"))]
        {
            let _ = ctx;
            self.browse(game);
            self.passive_browse = true;
        }
    }

    pub(crate) fn find_devices(&mut self, game: &Game) {
        if matches!(self.phase, Phase::Idle) && !self.open {
            self.user_stopped_search = false;
            self.browse(game);
            self.passive_browse = false;
        }
    }

    pub(crate) fn active_for_mobile_home(&self) -> bool {
        match self.phase {
            Phase::Paired if self.from_start => true,
            Phase::Browsing => !self.cached_devices.is_empty(),
            _ => false,
        }
    }

    pub(crate) fn cached_device_count(&self) -> usize {
        match self.phase {
            Phase::Paired if self.from_start => 1,
            Phase::Browsing => self.cached_devices.len(),
            _ => 0,
        }
    }

    pub(crate) fn device_cards(&mut self) -> Vec<DeviceCard> {
        match self.phase {
            Phase::Paired if self.from_start => vec![DeviceCard {
                title: self.computer.clone(),
                subtitle: name(&self.place).to_owned(),
                texture: self.artwork.as_ref().map(|t| (t.id(), t.size_vec2())),
                nearby: None,
            }],
            Phase::Browsing => {
                let should_refresh = self
                    .devices_refreshed_at
                    .is_none_or(|t| t.elapsed() >= Duration::from_millis(300));
                if should_refresh {
                    if let Some(discovery) = self.discovery.as_mut() {
                        match discovery.list() {
                            Ok(mut pcs) => {
                                pcs.sort_by(|a, b| a.name.cmp(&b.name));
                                self.cached_devices = pcs;
                                self.devices_refreshed_at = Some(Instant::now());
                            }
                            Err(err) => {
                                self.fail(err);
                                return vec![];
                            }
                        }
                    }
                }
                let multiple = self.cached_devices.len() > 1;
                self.cached_devices
                    .iter()
                    .cloned()
                    .map(|pc| DeviceCard {
                        title: pc.display_name().to_owned(),
                        subtitle: if multiple {
                            pc.addr.ip().to_string()
                        } else {
                            "Pair & play".into()
                        },
                        texture: None,
                        nearby: Some(pc),
                    })
                    .collect()
            }
            _ => vec![],
        }
    }

    pub(crate) fn device_action(&mut self, ui: &mut Ui, game: &Game, touch: bool) {
        let (label, glyph) = match self.phase {
            Phase::Idle if !self.open => ("Find computers", "search"),
            Phase::Browsing if touch || !self.passive_browse => ("Stop searching", "x"),
            Phase::Paired if self.from_start => ("Disconnect", "plug-connected-x"),
            _ => return,
        };
        if pill_icon_button(
            ui,
            glyph,
            label,
            if touch { 13. } else { 12.5 },
            if touch { 34. } else { 26. },
        )
        .clicked()
        {
            match self.phase {
                Phase::Idle => self.find_devices(game),
                Phase::Browsing => self.stop_search(),
                Phase::Paired => *self = Self::default(),
                _ => {}
            }
        }
    }

    pub(crate) fn device_status(
        &mut self,
        ui: &mut Ui,
        game: &Game,
        empty: bool,
        touch: bool,
        show_idle_card: bool,
    ) {
        if matches!(self.phase, Phase::Idle) && !self.open {
            if !show_idle_card {
                return;
            }
            well().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (icon_r, _) = ui.allocate_exact_size(vec2(36., 36.), Sense::hover());
                    ui.painter()
                        .rect_filled(icon_r, CornerRadius::same(10), tint(theme::accent()));
                    icon(ui, icon_r.center(), 19., "wifi", theme::accent());
                    ui.add_space(6.);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.;
                        ui.label(
                            RichText::new("Play places from another computer")
                                .size(if touch { 14. } else { 13.5 })
                                .strong()
                                .color(theme::text()),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(
                                    "On the host computer, open a place and choose Test → Test on Another Device… to play live over Wi-Fi.",
                                )
                                .size(if touch { 12.5 } else { 12. })
                                .color(theme::text_dim()),
                            )
                            .wrap(),
                        );
                    });
                });
            });
            return;
        }
        if empty && matches!(self.phase, Phase::Browsing) {
            if self.passive_browse && !touch {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 7.;
                    let (dot_r, _) = ui.allocate_exact_size(vec2(10., 16.), Sense::hover());
                    let pulse = 0.45 + 0.55 * (0.5 + 0.5 * (ui.input(|i| i.time as f32) * 2.4).sin());
                    ui.painter().circle_filled(
                        dot_r.center(),
                        3.2,
                        theme::accent().gamma_multiply(pulse),
                    );
                    ui.label(
                        RichText::new("Listening for nearby Rustudio hosts on LAN")
                            .size(12.5)
                            .color(theme::text_dim()),
                    );
                    ui.label(
                        RichText::new("·  Test → Test on Another Device… on a host PC")
                            .size(12.)
                            .color(theme::text_dim().gamma_multiply(0.75)),
                    );
                });
                return;
            }
            let timed_out = !self.passive_browse
                && self
                    .since
                    .is_some_and(|t| t.elapsed() > Duration::from_secs(10));
            let heading = if timed_out {
                "No nearby computers found yet"
            } else {
                "Looking for nearby computers…"
            };
            let hint = if timed_out {
                "Check that both devices are on the same Wi-Fi network, allow local network access, and choose Test → Test on Another Device… on the host."
            } else {
                "On the host computer, open a place and choose Test → Test on Another Device… to appear here."
            };
            let mut retry = false;
            well().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (icon_r, _) = ui.allocate_exact_size(vec2(32., 32.), Sense::hover());
                    ui.painter().rect_filled(
                        icon_r,
                        CornerRadius::same(9),
                        if timed_out {
                            tint(theme::warn())
                        } else {
                            tint(theme::accent())
                        },
                    );
                    if self.passive_browse || timed_out {
                        icon(
                            ui,
                            icon_r.center(),
                            17.,
                            if timed_out { "wifi" } else { "search" },
                            if timed_out {
                                theme::warn()
                            } else {
                                theme::accent()
                            },
                        );
                    } else {
                        ui.put(
                            icon_r,
                            egui::Spinner::new().size(16.).color(theme::accent()),
                        );
                    }
                    ui.add_space(6.);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.;
                        ui.label(
                            RichText::new(heading)
                                .size(if touch { 13.5 } else { 13. })
                                .strong()
                                .color(theme::text()),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(hint)
                                    .size(if touch { 12.5 } else { 12. })
                                    .color(theme::text_dim()),
                            )
                            .wrap(),
                        );
                        if timed_out {
                            ui.add_space(4.);
                            if pill_icon_button(ui, "refresh", "Search again", 12., 28.).clicked() {
                                retry = true;
                            }
                        }
                    });
                });
            });
            if retry {
                self.browse(game);
                self.passive_browse = false;
            }
        } else if matches!(self.phase, Phase::Paired) && !self.note.is_empty() {
            let mut dismiss = false;
            Frame::new()
                .fill(tint(theme::warn()))
                .inner_margin(egui::Margin::symmetric(12, 8))
                .corner_radius(9)
                .stroke(Stroke::new(1., theme::warn().gamma_multiply(0.45)))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(ti::text("alert-triangle", 15.).color(theme::warn()));
                        ui.add(
                            egui::Label::new(
                                RichText::new(&self.note)
                                    .size(12.5)
                                    .color(theme::text()),
                            )
                            .wrap(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_sized(
                                    [22., 22.],
                                    egui::Button::new(ti::text("x", 13.).color(theme::text_dim()))
                                        .frame(false),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                dismiss = true;
                            }
                        });
                    });
                });
            if dismiss {
                self.note.clear();
            }
            ui.add_space(6.);
        }
    }

    fn stop_search(&mut self) {
        #[cfg(target_os = "ios")]
        let _ = std::fs::remove_file(discovery_pref());
        *self = Self::default();
        self.user_stopped_search = true;
    }
}

#[cfg(target_os = "ios")]
pub(super) fn discovery_pref() -> std::path::PathBuf {
    rustudio_core::paths::config().join("rustudio/device-discovery")
}

impl DevicePlay {
    pub(crate) fn idle(&self) -> bool {
        matches!(self.phase, Phase::Idle)
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub(crate) fn is_paired(&self) -> bool {
        matches!(self.phase, Phase::Paired)
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub(crate) fn show_toolbar_controls(&self) -> bool {
        match self.phase {
            Phase::Idle | Phase::Browsing => false,
            Phase::Paired => !self.note.is_empty(),
            _ => true,
        }
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub(crate) fn disconnect(&mut self) {
        *self = Self::default();
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl DevicePlay {
    fn sync_fraction(&self) -> Option<f32> {
        if self.sync_total_bytes > 0 {
            Some((self.sync_sent_bytes as f32 / self.sync_total_bytes as f32).clamp(0.0, 1.0))
        } else {
            None
        }
    }

    pub(crate) fn live_session_pill(&self, ui: &mut Ui) {
        let peer = truncate_chars(self.peer_display_name(), 16);
        let rtt = self.rtt_ms();
        let label = match rtt {
            Some(ms) => format!("On {peer} · {ms} ms"),
            None => format!("On {peer}"),
        };
        let font = FontId::proportional(12.);
        let text_w = ui
            .painter()
            .layout_no_wrap(label.clone(), font.clone(), theme::text())
            .size()
            .x;
        let width = (text_w + 40.).min(ui.available_width().max(64.));
        let (r, resp) = ui.allocate_exact_size(vec2(width, 24.), Sense::hover());
        ui.painter()
            .rect_filled(r, CornerRadius::same(6), tint(theme::success()));
        ui.painter().rect_stroke(
            r,
            CornerRadius::same(6),
            Stroke::new(1., theme::success().gamma_multiply(0.38)),
            StrokeKind::Inside,
        );
        ui.painter()
            .circle_filled(pos2(r.left() + 10., r.center().y), 3.2, theme::success());
        icon(
            ui,
            pos2(r.left() + 24., r.center().y),
            14.,
            self.peer_kind.icon(),
            theme::success(),
        );
        ui.painter().with_clip_rect(r.shrink2(vec2(4., 0.))).text(
            pos2(r.left() + 34., r.center().y),
            Align2::LEFT_CENTER,
            label,
            font,
            theme::text(),
        );
        let mut tip = format!("Playing on {}", self.peer_display_name());
        if let Some(ip) = self.peer_ip_string() {
            tip.push_str(&format!(" ({ip})"));
        }
        if let Some(ms) = rtt {
            tip.push_str(&format!("\nLAN latency: {ms} ms"));
        }
        if let Some(stream) = &self.local_stream {
            let st = stream.stats();
            if st.fetched_files > 0 || st.cache_hits > 0 || st.in_flight > 0 || st.queued > 0 {
                tip.push_str(&format!(
                    "\nLocal assets: {} streamed ({})",
                    format_count(st.fetched_files),
                    format_bytes(st.fetched_bytes)
                ));
                if st.cache_hits > 0 {
                    tip.push_str(&format!(
                        " · {} cached ({} saved)",
                        format_count(st.cache_hits),
                        format_bytes(st.bytes_saved)
                    ));
                }
                if st.in_flight + st.queued > 0 {
                    tip.push_str(&format!(" · {} loading", st.in_flight + st.queued));
                }
            }
        } else if let Some(srv) = &self.local_server {
            if srv.served_files > 0 || srv.validated_hits > 0 {
                tip.push_str(&format!(
                    "\nLocal assets served: {} ({})",
                    format_count(srv.served_files),
                    format_bytes(srv.served_bytes)
                ));
                if srv.validated_hits > 0 {
                    tip.push_str(&format!(" · {} cache hits", format_count(srv.validated_hits)));
                }
            }
        }
        tip.push_str("\nClick Stop (Shift+F5) to end this run.");
        resp.on_hover_text(tip);
    }

    pub(crate) fn session_controls(&mut self, ui: &mut Ui) -> Rect {
        let peer_short = truncate_chars(self.peer_display_name(), 14);
        let (label, tip, dot_color, is_busy) = match self.phase {
            Phase::Advertising(..) => (
                "Waiting for device…".to_owned(),
                "Show connection instructions".to_owned(),
                theme::accent(),
                true,
            ),
            Phase::Paired => (
                if !self.peer_name.is_empty() {
                    format!("Play on {peer_short}")
                } else {
                    "Play on device".to_owned()
                },
                if self.note.is_empty() {
                    format!(
                        "Start another playtest on {} with your latest edits",
                        self.peer_display_name()
                    )
                } else {
                    format!(
                        "{}\nClick to try starting another playtest on {}.",
                        self.note,
                        self.peer_display_name()
                    )
                },
                if self.note.is_empty() {
                    theme::success()
                } else {
                    theme::warn()
                },
                false,
            ),
            Phase::Connecting(..) | Phase::AwaitEditor(_) | Phase::Verify(_) => (
                "Confirm pairing…".to_owned(),
                "Show 6-digit pairing verification dialog".to_owned(),
                theme::accent(),
                true,
            ),
            Phase::Preparing(..) => (
                if self.preparing_scanned > 0 {
                    format!("Scanning ({})…", self.preparing_scanned)
                } else {
                    "Preparing…".to_owned()
                },
                "Scanning local place assets for your device".to_owned(),
                theme::accent(),
                true,
            ),
            Phase::Sending(..) | Phase::Encoding(..) => {
                let text = match self.sync_fraction() {
                    Some(f) => format!("Syncing {:.0}%…", f * 100.0),
                    None => "Syncing…".to_owned(),
                };
                (
                    text,
                    "Click to inspect asset transfer progress".to_owned(),
                    theme::accent(),
                    true,
                )
            }
            _ => (
                "Starting…".to_owned(),
                format!("Launching playtest on {}", self.peer_display_name()),
                theme::accent(),
                true,
            ),
        };
        let connected = matches!(self.phase, Phase::Paired);
        let compact = ui.available_width() < 560.;
        let font = FontId::proportional(12.);
        let width = if compact {
            30.
        } else {
            let text_w = ui
                .painter()
                .layout_no_wrap(label.clone(), font.clone(), theme::text())
                .size()
                .x;
            (text_w + 46.).clamp(96., 224.)
        };
        let (r, resp) = ui.allocate_exact_size(vec2(width, 24.), Sense::click());
        let resp = resp
            .on_hover_text(tip)
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &label));
        let ink = if connected {
            theme::success()
        } else {
            theme::accent()
        };
        let bg = if resp.hovered() || resp.has_focus() {
            theme::hover_bg()
        } else if connected {
            tint(theme::success())
        } else {
            theme::panel_alt()
        };
        ui.painter().rect_filled(r, CornerRadius::same(6), bg);
        ui.painter().rect_stroke(
            r,
            CornerRadius::same(6),
            Stroke::new(
                1.,
                if connected {
                    theme::success().gamma_multiply(0.38)
                } else {
                    theme::divider().gamma_multiply(0.85)
                },
            ),
            StrokeKind::Inside,
        );
        if compact {
            icon(ui, r.center(), 15., self.peer_kind.icon(), ink);
        } else {
            let pulse = if is_busy {
                ui.ctx().request_repaint_after(Duration::from_millis(60));
                let t = ui.input(|i| i.time as f32) * 3.2;
                0.5 + 0.5 * t.sin()
            } else {
                1.0
            };
            ui.painter().circle_filled(
                pos2(r.left() + 10., r.center().y),
                3.0,
                dot_color.gamma_multiply(0.45 + 0.55 * pulse),
            );
            icon(
                ui,
                pos2(r.left() + 23., r.center().y),
                14.,
                self.peer_kind.icon(),
                if connected {
                    theme::success()
                } else {
                    theme::text()
                },
            );
            let text_clip = Rect::from_min_max(
                pos2(r.left() + 33., r.top()),
                pos2(r.right() - 6., r.bottom()),
            );
            ui.painter().with_clip_rect(text_clip).text(
                pos2(r.left() + 33., r.center().y),
                Align2::LEFT_CENTER,
                &label,
                font,
                theme::text(),
            );
        }
        if resp.clicked() {
            match self.phase {
                Phase::Paired => {
                    if let Err(e) = self.replay_on_device() {
                        self.fail(e);
                    }
                }
                Phase::Advertising(..) => {
                    self.open = !self.open;
                }
                Phase::Verify(_) => {
                    self.open = true;
                }
                Phase::Preparing(..) | Phase::Sending(..) | Phase::Encoding(..) | Phase::Requested | Phase::Joining(_) => {
                    self.toolbar_popover = !self.toolbar_popover;
                }
                _ => {}
            }
        }
        if !self.running() {
            let cancel_tip = if connected {
                format!("Disconnect {}", self.peer_display_name())
            } else if self.ever_paired {
                "Cancel launch".to_owned()
            } else {
                "Cancel device test".to_owned()
            };
            if ui
                .add_sized(
                    [24., 24.],
                    egui::Button::new(
                        ti::text(if connected { "plug-connected-x" } else { "x" }, 15.)
                            .color(theme::text_dim()),
                    )
                    .frame(false),
                )
                .on_hover_text(cancel_tip)
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                if self.ever_paired && !connected {
                    self.end(true, true);
                } else {
                    *self = Self::default();
                }
            }
        }
        if matches!(self.phase, Phase::Advertising(..)) {
            let mut stop_waiting = false;
            let pc_name = discovery::advertised_name();
            let lan_ip = discovery::local_lan_ipv4().map(|ip| ip.to_string());
            egui::Popup::from_response(&resp)
                .open_bool(&mut self.open)
                .frame(surface().inner_margin(16))
                .width(296.)
                .show(|ui| {
                    ui.spacing_mut().item_spacing.y = 8.;
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(15.).color(theme::accent()));
                        ui.label(
                            RichText::new("Waiting for a device")
                                .size(15.)
                                .strong()
                                .color(theme::text()),
                        );
                    });
                    well().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(ti::text("broadcast", 16.).color(theme::accent()));
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.;
                                ui.label(
                                    RichText::new(&pc_name)
                                        .size(13.)
                                        .strong()
                                        .color(theme::text()),
                                );
                                let sub = match &lan_ip {
                                    Some(ip) => format!("Visible on Wi-Fi · {ip}"),
                                    None => "Visible on your local network".to_owned(),
                                };
                                ui.label(RichText::new(sub).size(11.5).color(theme::text_dim()));
                            });
                        });
                    });
                    for (idx, step) in [
                        "Open Rustudio on another device on the same Wi-Fi.",
                        "Open Devices on the Start Page, choose Find computers, and pick this computer.",
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        ui.horizontal_top(|ui| {
                            let (nr, _) = ui.allocate_exact_size(vec2(18., 18.), Sense::hover());
                            ui.painter().circle_filled(nr.center(), 9., tint(theme::accent()));
                            ui.painter().text(
                                nr.center(),
                                Align2::CENTER_CENTER,
                                format!("{}", idx + 1),
                                FontId::proportional(11.),
                                theme::accent(),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(step).size(12.5).color(theme::text()),
                                )
                                .wrap(),
                            );
                        });
                    }
                    ui.add_space(2.);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Keep editing while waiting.")
                                .color(theme::text_dim())
                                .size(11.5),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let btn = egui::Button::new(
                                RichText::new("Stop").size(12.).color(theme::text()),
                            )
                            .corner_radius(7.)
                            .fill(theme::panel_alt())
                            .stroke(Stroke::new(1., theme::divider()));
                            if ui
                                .add(btn)
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                stop_waiting = true;
                            }
                        });
                    });
                });
            if stop_waiting {
                *self = Self::default();
            }
        } else if matches!(
            self.phase,
            Phase::Preparing(..)
                | Phase::Sending(..)
                | Phase::Encoding(..)
                | Phase::Requested
                | Phase::Joining(_)
        ) {
            let mut cancel_launch = false;
            let frac = self.sync_fraction();
            let sent_bytes = self.sync_sent_bytes;
            let total_bytes = self.sync_total_bytes;
            let sent_files = self.sync_sent_files;
            let total_files = self.sync_total_files;
            let peer = self.peer_display_name().to_owned();
            egui::Popup::from_response(&resp)
                .open_bool(&mut self.toolbar_popover)
                .frame(surface().inner_margin(16))
                .width(276.)
                .show(|ui| {
                    ui.spacing_mut().item_spacing.y = 8.;
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(15.).color(theme::accent()));
                        ui.label(
                            RichText::new(format!("Sending to {peer}"))
                                .size(14.)
                                .strong()
                                .color(theme::text()),
                        );
                    });
                    if let Some(f) = frac {
                        let w = ui.available_width();
                        let (bar_r, _) = ui.allocate_exact_size(vec2(w, 7.), Sense::hover());
                        ui.painter()
                            .rect_filled(bar_r, CornerRadius::same(4), theme::divider());
                        ui.painter().rect_filled(
                            Rect::from_min_size(bar_r.min, vec2(w * f, bar_r.height())),
                            CornerRadius::same(4),
                            theme::accent(),
                        );
                        ui.label(
                            RichText::new(format!(
                                "{:.0}% · {} / {} · {}/{} assets",
                                f * 100.0,
                                format_bytes(sent_bytes),
                                format_bytes(total_bytes),
                                sent_files,
                                total_files
                            ))
                            .size(12.)
                            .color(theme::text_dim()),
                        );
                    } else {
                        ui.label(
                            RichText::new("Preparing place snapshot and local assets…")
                                .size(12.)
                                .color(theme::text_dim()),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn = egui::Button::new(
                            RichText::new("Cancel launch").size(12.).color(theme::text()),
                        )
                        .corner_radius(7.)
                        .fill(theme::panel_alt())
                        .stroke(Stroke::new(1., theme::divider()));
                        if ui
                            .add(btn)
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            cancel_launch = true;
                        }
                    });
                });
            if cancel_launch {
                self.end(true, true);
            }
        } else if matches!(self.phase, Phase::Paired) && !self.note.is_empty() {
            let note = self.note.clone();
            let mut dismiss = false;
            egui::Popup::from_response(&resp)
                .open_bool(&mut self.toolbar_popover)
                .frame(surface().inner_margin(14))
                .width(276.)
                .show(|ui| {
                    ui.spacing_mut().item_spacing.y = 8.;
                    ui.horizontal(|ui| {
                        ui.label(ti::text("alert-triangle", 16.).color(theme::warn()));
                        ui.label(
                            RichText::new("Could not start Device Play")
                                .size(13.5)
                                .strong()
                                .color(theme::text()),
                        );
                    });
                    ui.add(
                        egui::Label::new(RichText::new(&note).size(12.).color(theme::text_dim()))
                            .wrap(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Dismiss").size(12.).color(theme::text()),
                                )
                                .corner_radius(7.)
                                .fill(theme::panel_alt())
                                .stroke(Stroke::new(1., theme::divider())),
                            )
                            .clicked()
                        {
                            dismiss = true;
                        }
                    });
                });
            if dismiss {
                self.note.clear();
                self.toolbar_popover = false;
            }
        }
        r
    }
}

// Match both ends of a connection with the same two-device motif.
fn link_art(ui: &mut Ui, right_glyph: &str, busy: bool) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 54.), Sense::hover());
    let c = r.center();
    let color = theme::accent();
    let track_l = c.x - 36.;
    let track_r = c.x + 36.;
    ui.painter().line_segment(
        [pos2(track_l, c.y), pos2(track_r, c.y)],
        Stroke::new(1.5, theme::divider().gamma_multiply(0.8)),
    );
    let phase = if busy {
        ui.ctx().request_repaint();
        ui.input(|i| i.time as f32) * 3.8
    } else {
        0.
    };
    for i in -2..=2 {
        let wave = if busy {
            0.5 + 0.5 * (phase - i as f32 * 0.85).cos()
        } else {
            1.0
        };
        let alpha = 0.28 + 0.72 * wave;
        let radius = if busy { 2.0 + 1.1 * wave } else { 2.4 };
        ui.painter().circle_filled(
            pos2(c.x + i as f32 * 11., c.y),
            radius,
            color.gamma_multiply(alpha),
        );
    }
    for (dx, glyph) in [(-64., "device-desktop"), (64., right_glyph)] {
        let center = c + vec2(dx, 0.);
        let box_r = Rect::from_center_size(center, vec2(48., 48.));
        ui.painter()
            .rect_filled(box_r, CornerRadius::same(13), tint(color));
        ui.painter().rect_stroke(
            box_r,
            CornerRadius::same(13),
            Stroke::new(1.1, color.gamma_multiply(0.38)),
            StrokeKind::Inside,
        );
        icon(ui, center, 23., glyph, theme::text());
    }
    ui.add_space(6.);
}

fn meta_chip_width(ui: &Ui, label: &str, has_dot: bool) -> f32 {
    let font = FontId::proportional(11.5);
    let text_w = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font, theme::text_dim())
        .size()
        .x;
    (if has_dot { 18. } else { 9. }) + text_w + 9.
}

fn paint_meta_chip(ui: &mut Ui, label: &str, dot: Option<Color32>) {
    let font = FontId::proportional(11.5);
    let pad_l = if dot.is_some() { 18. } else { 9. };
    let w = meta_chip_width(ui, label, dot.is_some());
    let (r, _) = ui.allocate_exact_size(vec2(w, 22.), Sense::hover());
    let bg = if theme::is_dark() {
        theme::bg()
    } else {
        theme::panel_alt()
    };
    ui.painter().rect_filled(r, CornerRadius::same(11), bg);
    ui.painter().rect_stroke(
        r,
        CornerRadius::same(11),
        Stroke::new(1., theme::divider().gamma_multiply(0.8)),
        StrokeKind::Inside,
    );
    if let Some(col) = dot {
        ui.painter()
            .circle_filled(pos2(r.left() + 9.5, r.center().y), 3.0, col);
    }
    ui.painter().text(
        pos2(r.left() + pad_l, r.center().y),
        Align2::LEFT_CENTER,
        label,
        font,
        theme::text_dim(),
    );
}

fn paint_progress_bar(ui: &mut Ui, w: f32, fraction: Option<f32>) {
    let (r, _) = ui.allocate_exact_size(vec2(w, 8.), Sense::hover());
    ui.painter().rect_filled(
        r,
        CornerRadius::same(4),
        theme::divider().gamma_multiply(0.75),
    );
    match fraction {
        Some(f) => {
            let clamped = f.clamp(0.0, 1.0);
            if clamped > 0.0 {
                let fill_w = (w * clamped).max(8.0);
                let fill = Rect::from_min_size(r.min, vec2(fill_w, r.height()));
                ui.painter()
                    .rect_filled(fill, CornerRadius::same(4), theme::accent());
            }
        }
        None => {
            ui.ctx().request_repaint();
            let t = ((ui.input(|i| i.time as f32) * 0.72) % 1.0 + 1.0) % 1.0;
            let bar_w = (w * 0.34).max(32.0);
            let x = r.left() - bar_w + (w + bar_w) * t;
            let seg = Rect::from_min_size(pos2(x, r.top()), vec2(bar_w, r.height())).intersect(r);
            if seg.width() > 1.0 {
                ui.painter().rect_filled(
                    seg,
                    CornerRadius::same(4),
                    theme::accent().gamma_multiply(0.85),
                );
            }
        }
    }
}

fn paint_metric_grid(ui: &mut Ui, items: &[(&str, String)]) {
    if items.is_empty() {
        return;
    }
    let gap = 8.0;
    let total_w = ui.available_width();
    let cols = if items.len() == 1 { 1 } else { 2 };
    let cell_w = ((total_w - gap * (cols - 1) as f32) / cols as f32).max(80.0);
    let cell_bg = if theme::is_dark() {
        theme::panel().lerp_to_gamma(theme::bg(), 0.45)
    } else {
        theme::panel()
    };
    let label_font = FontId::proportional(10.5);
    let value_font = FontId::proportional(12.5);
    for row in items.chunks(cols) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (label, value) in row {
                let (r, _) = ui.allocate_exact_size(vec2(cell_w, 40.), Sense::hover());
                ui.painter()
                    .rect_filled(r, CornerRadius::same(8), cell_bg);
                ui.painter().rect_stroke(
                    r,
                    CornerRadius::same(8),
                    Stroke::new(1., theme::divider().gamma_multiply(0.55)),
                    StrokeKind::Inside,
                );
                let inner = r.shrink2(vec2(9., 5.));
                ui.painter().with_clip_rect(inner).text(
                    pos2(inner.left(), inner.top() + 5.),
                    Align2::LEFT_CENTER,
                    *label,
                    label_font.clone(),
                    theme::text_dim(),
                );
                ui.painter().with_clip_rect(inner).text(
                    pos2(inner.left(), inner.bottom() - 7.),
                    Align2::LEFT_CENTER,
                    value,
                    value_font.clone(),
                    theme::text(),
                );
            }
        });
    }
}

fn paint_code_boxes(ui: &mut Ui, w: f32, code: &str) {
    let chars: Vec<char> = code.chars().take(6).collect();
    let gap_inner = 6.0;
    let gap_group = 16.0;
    let box_w = ((w - gap_inner * 4.0 - gap_group) / 6.0).clamp(32.0, 48.0);
    let box_h = (box_w * 1.24).clamp(44.0, 58.0);
    let total_w = box_w * 6.0 + gap_inner * 4.0 + gap_group;
    let (r, _) = ui.allocate_exact_size(vec2(total_w, box_h), Sense::hover());
    let tile_bg = if theme::is_dark() {
        theme::bg()
    } else {
        theme::panel_alt()
    };
    let tile_stroke = Stroke::new(1.2, theme::divider());
    let font = FontId::monospace((box_h * 0.50).clamp(22.0, 28.0));
    let mut x = r.left();
    for i in 0..6 {
        let tile = Rect::from_min_size(pos2(x, r.top()), vec2(box_w, box_h));
        ui.painter()
            .rect_filled(tile, CornerRadius::same(10), tile_bg);
        ui.painter()
            .rect_stroke(tile, CornerRadius::same(10), tile_stroke, StrokeKind::Inside);
        let ch = chars.get(i).copied().unwrap_or('·');
        ui.painter().text(
            tile.center(),
            Align2::CENTER_CENTER,
            ch.to_string(),
            font.clone(),
            theme::text(),
        );
        x += box_w + if i == 2 { gap_group } else { gap_inner };
    }
}

fn paint_stage_rail(ui: &mut Ui, w: f32, active_step: usize) {
    let steps = ["Connect", "Assets", "Play"];
    let (r, _) = ui.allocate_exact_size(vec2(w, 42.), Sense::hover());
    let seg_w = w / steps.len() as f32;
    let font = FontId::proportional(11.5);
    let node_y = r.top() + 13.;
    let label_y = r.bottom() - 8.;
    for (i, label) in steps.iter().enumerate() {
        let cx = r.left() + seg_w * (i as f32 + 0.5);
        let done = i < active_step;
        let current = i == active_step;
        let col = if done {
            theme::success()
        } else if current {
            theme::accent()
        } else {
            theme::text_dim()
        };
        if i + 1 < steps.len() {
            let next_cx = r.left() + seg_w * (i as f32 + 1.5);
            ui.painter().line_segment(
                [pos2(cx + 14., node_y), pos2(next_cx - 14., node_y)],
                Stroke::new(
                    2.0,
                    if done {
                        theme::success().gamma_multiply(0.65)
                    } else {
                        theme::divider().gamma_multiply(0.85)
                    },
                ),
            );
        }
        let center = pos2(cx, node_y);
        if current {
            ui.painter()
                .circle_filled(center, 12.5, col.gamma_multiply(0.18));
        }
        ui.painter().circle_filled(
            center,
            9.5,
            if done || current {
                tint(col)
            } else if theme::is_dark() {
                theme::bg()
            } else {
                theme::panel_alt()
            },
        );
        ui.painter().circle_stroke(
            center,
            9.5,
            Stroke::new(
                if current { 1.5 } else { 1.1 },
                if done || current {
                    col.gamma_multiply(0.85)
                } else {
                    theme::divider()
                },
            ),
        );
        if done {
            ti::paint(
                ui.painter(),
                Rect::from_center_size(center, vec2(11., 11.)),
                "check",
                col,
            );
        } else if current {
            ui.painter().circle_filled(center, 3.2, col);
        } else {
            ui.painter().text(
                center,
                Align2::CENTER_CENTER,
                (i + 1).to_string(),
                FontId::proportional(10.),
                theme::text_dim(),
            );
        }
        ui.painter().text(
            pos2(cx, label_y),
            Align2::CENTER_CENTER,
            *label,
            font.clone(),
            if current {
                theme::text()
            } else if done {
                theme::text().gamma_multiply(0.85)
            } else {
                theme::text_dim()
            },
        );
    }
}

impl DevicePlay {
    fn panel(&mut self, ui: &mut Ui, game: &Game) -> Result<bool, String> {
        let w = ui.available_width();
        ui.spacing_mut().item_spacing.y = 6.;
        let mut cancel = false;
        let title = |ui: &mut Ui, text: &str| {
            ui.label(
                RichText::new(text)
                    .size(18.5)
                    .strong()
                    .color(theme::text()),
            );
        };
        let detail = |ui: &mut Ui, text: &str| {
            ui.add(
                egui::Label::new(RichText::new(text).size(13.).color(theme::text_dim())).wrap(),
            );
        };
        match &self.phase {
            Phase::Idle => {
                let badge_color = if self.was_connected {
                    theme::text_dim()
                } else {
                    theme::warn()
                };
                let (br, _) = ui.allocate_exact_size(vec2(48., 48.), Sense::hover());
                ui.painter()
                    .circle_filled(br.center(), 24., tint(badge_color));
                icon(
                    ui,
                    br.center(),
                    24.,
                    if self.was_connected {
                        "plug-connected-x"
                    } else {
                        "alert-circle"
                    },
                    badge_color,
                );
                ui.add_space(4.);
                title(
                    ui,
                    if self.was_connected {
                        "Connection ended"
                    } else {
                        "Couldn't connect"
                    },
                );
                ui.add_space(2.);
                well().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    detail(
                        ui,
                        if self.note.is_empty() {
                            "The connection to the other device was closed."
                        } else {
                            &self.note
                        },
                    );
                });
                ui.add_space(10.);
                let retry_label = if self.from_start {
                    "Search again"
                } else {
                    "Try again"
                };
                ui.horizontal(|ui| {
                    cancel = action(ui, "Close", w * 0.36, false);
                    if action(ui, retry_label, ui.available_width(), true) {
                        if self.from_start {
                            self.browse(game);
                        } else {
                            #[cfg(not(any(target_os = "ios", target_os = "android")))]
                            self.advertise(game);
                        }
                    }
                });
            }
            Phase::Verify(code) => {
                let guest = self.peer.is_some();
                let right_glyph = if guest {
                    if rustudio_core::rustudio_settings::mobile_ui() {
                        "device-mobile"
                    } else {
                        discovery::local_device_info().1.icon()
                    }
                } else {
                    self.peer_kind.icon()
                };
                if ui.ctx().content_rect().height() > 410. {
                    link_art(ui, right_glyph, false);
                }
                let heading = if guest {
                    "Confirm on host computer".to_owned()
                } else if !self.peer_name.is_empty() {
                    format!("Pair with {}", truncate_chars(&self.peer_name, 20))
                } else {
                    "Pair another device".to_owned()
                };
                title(ui, &heading);
                let peer_ip = self.peer_ip_string();
                let meta = if guest {
                    match &peer_ip {
                        Some(ip) => format!("{}  ·  {ip}", self.computer),
                        None => self.computer.clone(),
                    }
                } else {
                    let place_name = name(&self.place);
                    match &peer_ip {
                        Some(ip) => format!("{place_name}  ·  {ip}"),
                        None => place_name.to_owned(),
                    }
                };
                ui.add(
                    egui::Label::new(RichText::new(meta).size(13.).color(theme::text_dim()))
                        .truncate(),
                );
                ui.add_space(10.);
                paint_code_boxes(ui, w, code);
                ui.add_space(8.);
                ui.horizontal_top(|ui| {
                    ui.label(ti::text("shield-check", 15.).color(theme::success()));
                    detail(
                        ui,
                        if guest {
                            "Make sure these six digits match the host computer, then approve there to start."
                        } else {
                            "Approve only if the same six digits appear on the other device. Shares this place and local assets until disconnect."
                        },
                    );
                });
                ui.add_space(10.);
                if guest {
                    cancel = action(ui, "Cancel", w, false);
                } else {
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    {
                        let mut allow = false;
                        ui.horizontal(|ui| {
                            cancel = action(ui, "Decline", w * 0.36, false);
                            allow = action(ui, "Pair & play", ui.available_width(), true);
                        });
                        if allow {
                            self.approve(game)?;
                        }
                    }
                    #[cfg(any(target_os = "android", target_os = "ios"))]
                    {
                        cancel = action(ui, "Decline", w, false);
                    }
                }
            }
            Phase::Receiving
            | Phase::Saving(..)
            | Phase::Waiting
            | Phase::AwaitGame(_)
            | Phase::Connecting(..)
            | Phase::AwaitEditor(_)
            | Phase::Joining(_)
            | Phase::Running => {
                let right_glyph = if rustudio_core::rustudio_settings::mobile_ui() {
                    "device-mobile"
                } else {
                    discovery::local_device_info().1.icon()
                };
                if ui.ctx().content_rect().height() > 410. {
                    link_art(ui, right_glyph, true);
                }
                let (active_step, status) = match self.phase {
                    Phase::Connecting(..) | Phase::AwaitEditor(_) => (0, "Connecting to host…"),
                    Phase::Waiting => (1, "Preparing playtest…"),
                    Phase::Receiving | Phase::Saving(..) => (1, "Syncing project assets…"),
                    Phase::AwaitGame(_) | Phase::Joining(_) => (2, "Opening game channel…"),
                    _ => (2, "Joining game…"),
                };
                title(ui, status);
                let host_label = if self.computer.is_empty() {
                    self.peer_display_name()
                } else {
                    &self.computer
                };
                let subtitle = if self.place.is_empty() {
                    host_label.to_owned()
                } else {
                    format!("{}  ·  {}", name(&self.place), host_label)
                };
                ui.add(
                    egui::Label::new(
                        RichText::new(subtitle)
                            .size(13.)
                            .color(theme::text_dim()),
                    )
                    .truncate(),
                );
                // Connection metadata chips: Host IP, LAN mode, live RTT.
                let peer_ip = self.peer_ip_string();
                let rtt = self.rtt_ms();
                let route_label = if matches!(self.phase, Phase::Connecting(..)) {
                    "Direct LAN"
                } else if self.reverse || matches!(self.phase, Phase::AwaitEditor(_)) {
                    "Reverse LAN"
                } else {
                    "Direct LAN"
                };
                ui.add_space(2.);
                let mut chips: Vec<(String, Option<Color32>)> = Vec::with_capacity(3);
                if let Some(ip) = &peer_ip {
                    chips.push((ip.clone(), None));
                }
                chips.push((
                    route_label.to_owned(),
                    Some(if self.reverse {
                        theme::accent()
                    } else {
                        theme::text_dim()
                    }),
                ));
                if let Some(ms) = rtt {
                    let dot = if ms < 25 {
                        theme::success()
                    } else if ms < 80 {
                        theme::accent()
                    } else {
                        theme::warn()
                    };
                    chips.push((format!("{ms} ms"), Some(dot)));
                }
                let chip_gap = 6.0;
                let chips_w: f32 = chips
                    .iter()
                    .map(|(l, d)| meta_chip_width(ui, l, d.is_some()))
                    .sum::<f32>()
                    + chip_gap * chips.len().saturating_sub(1) as f32;
                let pad_left = ((w - chips_w) * 0.5).max(0.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = chip_gap;
                    if pad_left > 0.0 {
                        ui.add_space(pad_left);
                    }
                    for (label, dot) in &chips {
                        paint_meta_chip(ui, label, *dot);
                    }
                });
                ui.add_space(6.);
                paint_stage_rail(ui, w, active_step);
                ui.add_space(6.);

                let phase_elapsed = match self.phase {
                    Phase::Connecting(..) | Phase::AwaitEditor(_) => self
                        .connect_started_at
                        .or(self.since)
                        .map(|t| t.elapsed())
                        .unwrap_or_default(),
                    Phase::Receiving | Phase::Saving(..) => self
                        .sync_started_at
                        .or(self.since)
                        .map(|t| t.elapsed())
                        .unwrap_or_default(),
                    Phase::Running => self
                        .join_started_at
                        .or(self.since)
                        .map(|t| t.elapsed())
                        .unwrap_or_default(),
                    _ => self.since.map(|t| t.elapsed()).unwrap_or_default(),
                };
                let join_prog = self.session.as_ref().and_then(|s| s.join_progress());

                well().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 8.;
                    let bar_w = ui.available_width();
                    match self.phase {
                        Phase::Connecting(..) => {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Dialing host over LAN UDP…")
                                        .size(12.5)
                                        .strong()
                                        .color(theme::text()),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(format_elapsed(phase_elapsed))
                                                .size(11.5)
                                                .color(theme::text_dim()),
                                        );
                                    },
                                );
                            });
                            paint_progress_bar(ui, bar_w, None);
                            detail(
                                ui,
                                "Automatically falls back to host callback if a firewall blocks inbound UDP.",
                            );
                        }
                        Phase::AwaitEditor(_) => {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Requesting host callback…")
                                        .size(12.5)
                                        .strong()
                                        .color(theme::text()),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(format_elapsed(phase_elapsed))
                                                .size(11.5)
                                                .color(theme::text_dim()),
                                        );
                                    },
                                );
                            });
                            paint_progress_bar(ui, bar_w, None);
                            detail(
                                ui,
                                "Advertising join request via mDNS so the host can dial out past its firewall.",
                            );
                        }
                        Phase::Waiting => {
                            ui.horizontal(|ui| {
                                let msg = if self.preparing_scanned > 0 {
                                    "Host is scanning local place assets…"
                                } else {
                                    "Waiting for host manifest…"
                                };
                                ui.label(
                                    RichText::new(msg)
                                        .size(12.5)
                                        .strong()
                                        .color(theme::text()),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(format_elapsed(phase_elapsed))
                                                .size(11.5)
                                                .color(theme::text_dim()),
                                        );
                                    },
                                );
                            });
                            paint_progress_bar(ui, bar_w, None);
                            let mut metrics = Vec::new();
                            if self.preparing_scanned > 0 {
                                metrics.push((
                                    "ASSETS SCANNED",
                                    format_count(self.preparing_scanned),
                                ));
                            }
                            if self.host_instances > 0 {
                                metrics.push((
                                    "PLACE INSTANCES",
                                    format_count(self.host_instances),
                                ));
                            }
                            if self.host_local_content {
                                metrics.push(("LOCAL CONTENT", "On-demand stream".into()));
                            }
                            paint_metric_grid(ui, &metrics);
                        }
                        Phase::Receiving | Phase::Saving(..) => {
                            let (done, total, done_files, total_files, cached) = match self.phase {
                                Phase::Saving(_, d, t, df, tf) => {
                                    (d, t, df, tf, self.downloads.cached_files)
                                }
                                _ => (
                                    self.downloads.done,
                                    self.downloads.total,
                                    self.downloads.done_files,
                                    self.downloads.total_files,
                                    self.downloads.cached_files,
                                ),
                            };
                            let fraction = (done as f32 / total.max(1) as f32).clamp(0.0, 1.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("{:.0}% synced", fraction * 100.0))
                                        .size(12.5)
                                        .strong()
                                        .color(theme::text()),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(format_elapsed(phase_elapsed))
                                                .size(11.5)
                                                .color(theme::text_dim()),
                                        );
                                    },
                                );
                            });
                            paint_progress_bar(ui, bar_w, Some(fraction));
                            let mut metrics = vec![
                                (
                                    "TRANSFERRED",
                                    format!("{} / {}", format_bytes(done), format_bytes(total)),
                                ),
                                (
                                    "FILES",
                                    format!(
                                        "{} / {}",
                                        format_count(done_files),
                                        format_count(total_files)
                                    ),
                                ),
                            ];
                            if let Some(rate) = format_rate(done, phase_elapsed) {
                                metrics.push(("SPEED", rate));
                            }
                            if cached > 0 {
                                metrics.push(("CACHED", format!("{} reused", format_count(cached))));
                            }
                            paint_metric_grid(ui, &metrics);
                        }
                        Phase::AwaitGame(_) | Phase::Joining(_) => {
                            ui.horizontal(|ui| {
                                let msg = if self.reverse {
                                    "Waiting for host game server…"
                                } else {
                                    "Connecting to host game server…"
                                };
                                ui.label(
                                    RichText::new(msg)
                                        .size(12.5)
                                        .strong()
                                        .color(theme::text()),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(format_elapsed(phase_elapsed))
                                                .size(11.5)
                                                .color(theme::text_dim()),
                                        );
                                    },
                                );
                            });
                            paint_progress_bar(ui, bar_w, None);
                            let mut metrics = Vec::new();
                            if self.host_instances > 0 {
                                metrics.push(("INSTANCES", format_count(self.host_instances)));
                            }
                            metrics.push((
                                "LOCAL ASSETS",
                                if self.host_local_content {
                                    "On-demand stream".into()
                                } else if self.downloads.total_files > 0 {
                                    format!("{} ready", format_count(self.downloads.total_files))
                                } else {
                                    "None needed".into()
                                },
                            ));
                            paint_metric_grid(ui, &metrics);
                        }
                        Phase::Running => {
                            let prog = join_prog.unwrap_or_default();
                            let fraction = if self.host_instances > 0 && prog.instances_received > 0
                            {
                                Some(
                                    (prog.instances_received as f32 / self.host_instances as f32)
                                        .clamp(0.0, 0.99),
                                )
                            } else {
                                None
                            };
                            let stage_text = if prog.chunks_received == 0 {
                                "Host is packaging the initial place snapshot…"
                            } else if self.host_instances > 0
                                && prog.instances_received >= self.host_instances
                            {
                                "Starting client scripts & initializing scene…"
                            } else {
                                "Streaming place snapshot from host…"
                            };
                            ui.horizontal(|ui| {
                                let left = match fraction {
                                    Some(f) => format!("{:.0}% · {stage_text}", f * 100.0),
                                    None => stage_text.to_owned(),
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(left)
                                            .size(12.5)
                                            .strong()
                                            .color(theme::text()),
                                    )
                                    .truncate(),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(format_elapsed(phase_elapsed))
                                                .size(11.5)
                                                .color(theme::text_dim()),
                                        );
                                    },
                                );
                            });
                            paint_progress_bar(ui, bar_w, fraction);
                            let instances_val = if self.host_instances > 0 {
                                if prog.instances_received > 0 {
                                    format!(
                                        "{} / {}",
                                        format_count(prog.instances_received),
                                        format_count(self.host_instances)
                                    )
                                } else {
                                    format_count(self.host_instances)
                                }
                            } else if prog.instances_received > 0 {
                                format_count(prog.instances_received)
                            } else {
                                "Preparing…".into()
                            };
                            let snapshot_val = if prog.bytes_received > 0 {
                                if prog.chunks_received > 1 {
                                    format!(
                                        "{} ({} chunks)",
                                        format_bytes(prog.bytes_received),
                                        prog.chunks_received
                                    )
                                } else {
                                    format_bytes(prog.bytes_received)
                                }
                            } else {
                                "Waiting…".into()
                            };
                            let speed_val = format_rate(prog.bytes_received, phase_elapsed)
                                .unwrap_or_else(|| "—".into());
                            let assets_val = if self.host_local_content {
                                "Streams on demand".into()
                            } else if self.downloads.total_files > 0 {
                                format!(
                                    "{} ({})",
                                    format_count(self.downloads.total_files),
                                    format_bytes(self.downloads.total)
                                )
                            } else {
                                "Synced".into()
                            };
                            paint_metric_grid(
                                ui,
                                &[
                                    ("INSTANCES", instances_val),
                                    ("SNAPSHOT", snapshot_val),
                                    ("THROUGHPUT", speed_val),
                                    ("LOCAL ASSETS", assets_val),
                                ],
                            );
                        }
                        _ => {}
                    }
                });
                ui.add_space(8.);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Esc to cancel")
                            .size(11.5)
                            .color(theme::text_dim().gamma_multiply(0.8)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn = egui::Button::new(
                            RichText::new("Cancel").size(13.).strong().color(theme::text()),
                        )
                        .fill(theme::panel_alt())
                        .corner_radius(8.)
                        .stroke(Stroke::new(1., theme::divider()));
                        if ui
                            .add_sized([108., 34.], btn)
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            cancel = true;
                        }
                    });
                });
            }
            _ => {}
        }
        let mut stopped = false;
        let escape = ui
            .ctx()
            .input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        if cancel || escape {
            if self.running() {
                self.end(true, false);
                stopped = true;
            } else if self.ever_paired
                && !matches!(self.phase, Phase::Idle | Phase::Verify(_))
            {
                // Keep the pairing intact when cancelling a replay or asset sync.
                self.end(true, true);
            } else {
                *self = Self::default();
            }
        }
        Ok(stopped)
    }
}

impl Editor {
    pub(crate) fn device_play_window(&mut self, ctx: &egui::Context) {
        let from_start = self.device_play.from_start;
        let state = &mut self.device_play;
        if !state.open
            || (!state.from_start && !matches!(state.phase, Phase::Idle | Phase::Verify(_)))
        {
            return;
        }
        let screen = ctx.content_rect();
        let width = (screen.width() - 48.).clamp(276., 412.);
        let response = egui::Modal::new(egui::Id::new("device-play"))
            .frame(surface())
            .backdrop_color(Color32::from_black_alpha(if theme::is_dark() {
                140
            } else {
                95
            }))
            .show(ctx, |ui| {
                ui.set_width(width);
                let max_h = (screen.height() - 56.).max(160.);
                egui::ScrollArea::vertical()
                    .min_scrolled_height(max_h)
                    .max_height(max_h)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| state.panel(ui, &self.game)).inner
                    })
                    .inner
            });
        match response.inner {
            Ok(true) => {
                if self.game.is_playing() {
                    self.stop_play();
                }
                if from_start {
                    self.game.reset_place_caches();
                    self.show_start_page();
                }
            }
            Ok(false) => {}
            Err(e) => self.device_play.fail(e),
        }
    }
}

/// Visual preview fixtures used by `RUSTUDIO_UI_SHOTS=device_play*` to screenshot
/// every Device Play state deterministically without requiring two live devices.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl DevicePlay {
    pub(crate) fn preview_waiting(&mut self, game: &Game) {
        self.advertise(game);
        self.open = true;
    }

    pub(crate) fn preview_host_verify(&mut self, game: &Game) {
        *self = Self::default();
        self.doc = game.doc.id;
        self.place = game.doc.title.clone();
        self.peer_name = "iPhone 16 Pro".into();
        self.peer_kind = DeviceKind::Phone;
        self.peer = None;
        self.was_connected = true;
        self.set(Phase::Verify("482917".into()));
        self.open = true;
    }

    pub(crate) fn preview_host_paired(&mut self, game: &Game) {
        *self = Self::default();
        self.doc = game.doc.id;
        self.place = game.doc.title.clone();
        self.peer_name = "iPhone 16 Pro".into();
        self.peer_kind = DeviceKind::Phone;
        self.ever_paired = true;
        self.was_connected = true;
        self.set(Phase::Paired);
        self.open = false;
    }

    pub(crate) fn preview_host_syncing(&mut self, game: &Game) {
        *self = Self::default();
        self.doc = game.doc.id;
        self.place = game.doc.title.clone();
        self.peer_name = "iPhone 16 Pro".into();
        self.peer_kind = DeviceKind::Phone;
        self.ever_paired = true;
        self.was_connected = true;
        self.sync_total_bytes = 24_500_000;
        self.sync_sent_bytes = 15_680_000;
        self.sync_total_files = 42;
        self.sync_sent_files = 27;
        self.toolbar_popover = true;
        self.set(Phase::Sending(
            Arc::new(media::Pack::preview_empty()),
            game.doc.place_revision,
        ));
    }

    pub(crate) fn preview_start_idle(&mut self, game: &Game) {
        *self = Self::default();
        self.doc = game.doc.id;
        self.from_start = true;
    }

    pub(crate) fn preview_start_discovered(&mut self, game: &Game) {
        *self = Self::default();
        self.doc = game.doc.id;
        self.from_start = true;
        self.devices_refreshed_at = Some(Instant::now());
        self.cached_devices = vec![
            Computer {
                name: "Rustudio - Dev-Workstation (49152)".into(),
                addr: ([192, 168, 1, 42], 49152).into(),
                addrs: vec![Ipv4Addr::new(192, 168, 1, 42)],
                lobby: "preview1".into(),
            },
            Computer {
                name: "Rustudio - MacBook-Pro (49153)".into(),
                addr: ([192, 168, 1, 88], 49153).into(),
                addrs: vec![Ipv4Addr::new(192, 168, 1, 88)],
                lobby: "preview2".into(),
            },
        ];
        self.set(Phase::Browsing);
    }

    pub(crate) fn preview_start_paired(&mut self, ctx: &egui::Context, game: &Game) {
        *self = Self::default();
        self.doc = game.doc.id;
        self.from_start = true;
        self.computer = "Dev-Workstation".into();
        self.peer_name = "Dev-Workstation".into();
        self.place = "ValleyRPG.rbxl".into();
        self.ever_paired = true;
        self.was_connected = true;
        // Generate a crisp synthetic 3D-style sunset/terrain preview card image.
        let (w, h) = (352usize, 224usize);
        let mut rgb = vec![0u8; w * h * 3];
        for y in 0..h {
            let fy = y as f32 / h as f32;
            for x in 0..w {
                let fx = x as f32 / w as f32;
                let horizon = 0.56 + 0.06 * (fx * 6.2).sin() + 0.03 * (fx * 13.0).cos();
                let (r, g, b) = if fy < horizon {
                    let t = (fy / horizon).clamp(0.0, 1.0);
                    (
                        (42.0 + 170.0 * t * t) as u8,
                        (76.0 + 120.0 * t) as u8,
                        (155.0 + 70.0 * (1.0 - t)) as u8,
                    )
                } else {
                    let t = ((fy - horizon) / (1.0 - horizon)).clamp(0.0, 1.0);
                    (
                        (46.0 + 28.0 * (1.0 - t)) as u8,
                        (98.0 + 48.0 * (1.0 - t)) as u8,
                        (56.0 + 22.0 * (1.0 - t)) as u8,
                    )
                };
                let idx = (y * w + x) * 3;
                rgb[idx] = r;
                rgb[idx + 1] = g;
                rgb[idx + 2] = b;
            }
        }
        let img = egui::ColorImage::from_rgb([w, h], &rgb);
        self.artwork = Some(ctx.load_texture(
            "device-place-preview",
            img,
            egui::TextureOptions::LINEAR,
        ));
        self.set(Phase::Paired);
    }

    pub(crate) fn preview_guest_verify(&mut self, game: &Game) {
        *self = Self::default();
        self.doc = game.doc.id;
        self.from_start = true;
        self.computer = "Dev-Workstation".into();
        self.peer_name = "Dev-Workstation".into();
        self.peer = Some(([192, 168, 1, 42], 49152).into());
        self.was_connected = true;
        self.set(Phase::Verify("482917".into()));
        self.open = true;
    }

    pub(crate) fn preview_guest_syncing(&mut self, game: &Game) {
        *self = Self::default();
        self.doc = game.doc.id;
        self.from_start = true;
        self.computer = "Dev-Workstation".into();
        self.place = "ValleyRPG.rbxl".into();
        self.peer = Some(([192, 168, 1, 42], 49152).into());
        self.ever_paired = true;
        self.was_connected = true;
        self.downloads.total = 24_500_000;
        self.downloads.done = 15_680_000;
        self.downloads.total_files = 42;
        self.downloads.done_files = 27;
        self.downloads.cached_files = 14;
        self.set(Phase::Receiving);
        self.open = true;
    }

    pub(crate) fn preview_error(&mut self, game: &Game) {
        *self = Self::default();
        self.doc = game.doc.id;
        self.from_start = true;
        self.was_connected = false;
        self.note = "No response from the PC. Check that both devices are on the same Wi-Fi network and allow local network access.".into();
        self.open = true;
    }
}
