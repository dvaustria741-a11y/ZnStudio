//! The centred "Opening / Joining Team Create" dialog: the place's icon and
//! name, each step of the open with its time, and live counters (instances,
//! batches, time since the last data) so a slow join is visibly alive and a
//! stuck one is visibly stuck.

use rustudio_core::time::{Duration, Instant};

use egui::{Color32, RichText};
use rustudio_net::live::JoinStage;

use crate::app::Editor;
use rustudio_engine::theme;

/// No data for this long during a step: say it may be stuck.
const STALL: Duration = Duration::from_secs(20);
/// Matchmaking longer than this: reassure the user Roblox is slow to allocate.
const SLOW_MATCHMAKING: Duration = Duration::from_secs(30);

pub struct JoinProgress {
    pub place: u64,
    version: Option<u64>,
    pub(crate) as_copy: bool,
    pub(crate) hint: Option<crate::start_page::CloudOpenHint>,
    pub universe: u64,
    pub name: String,
    pub experience: String,
    started: Instant,
    /// The lookup (resolving the place, Team Create check) took this long.
    lookup: Option<Duration>,
    /// The join step under way (None: still looking the place up).
    stage: Option<JoinStage>,
    stage_started: Instant,
    done: Vec<(JoinStage, Duration)>,
    waiting: Option<(u32, String)>,
    pub instances: usize,
    batches: usize,
    last_data: Option<Instant>,
    pub error: Option<String>,
    failed_after: Option<Duration>,
    total_failed_after: Option<Duration>,
}

impl JoinProgress {
    pub fn new(place: u64) -> Self {
        Self::opening(place, None, false)
    }

    pub fn opening(place: u64, version: Option<u64>, as_copy: bool) -> Self {
        let now = Instant::now();
        JoinProgress {
            place,
            version,
            as_copy: as_copy || version.is_some(),
            hint: None,
            universe: 0,
            name: String::new(),
            experience: String::new(),
            started: now,
            lookup: None,
            stage: None,
            stage_started: now,
            done: Vec::new(),
            waiting: None,
            instances: 0,
            batches: 0,
            last_data: None,
            error: None,
            failed_after: None,
            total_failed_after: None,
        }
    }

    /// True when this in-flight progress already tracks the same open request.
    pub fn matches_opening(&self, place: u64, version: Option<u64>, as_copy: bool) -> bool {
        self.error.is_none()
            && self.place == place
            && self.version == version
            && self.as_copy == (as_copy || version.is_some())
    }

    /// The place was looked up and has Team Create on.
    pub fn found(&mut self, universe: u64, name: &str, experience: &str) {
        self.universe = universe;
        self.name = name.to_string();
        self.experience = experience.to_string();
        if self.lookup.is_none() {
            self.lookup = Some(self.stage_started.elapsed());
            self.stage_started = Instant::now();
        }
    }

    pub fn stage(&mut self, s: JoinStage) {
        if self.lookup.is_none() {
            self.lookup = Some(self.stage_started.elapsed());
        }
        if self.stage.is_some_and(|c| c >= s) {
            return;
        }
        if let Some(c) = self.stage {
            self.done.push((c, self.stage_started.elapsed()));
        }
        self.stage = Some(s);
        self.stage_started = Instant::now();
        self.waiting = None;
    }

    pub fn waiting(&mut self, attempt: u32, message: String) {
        self.waiting = Some((attempt, message));
        self.last_data = Some(Instant::now());
    }

    pub fn data(&mut self, instances: usize) {
        self.stage(JoinStage::Receiving);
        self.batches += 1;
        self.instances = instances;
        self.last_data = Some(Instant::now());
    }

    pub fn progress(&mut self, instances: usize, batches: usize) {
        self.stage(JoinStage::Receiving);
        self.batches = batches;
        self.instances = instances;
        self.last_data = Some(Instant::now());
    }

    /// The open failed: the step under way and total elapsed clock both stop.
    pub fn fail(&mut self, e: String) {
        if self.error.is_none() {
            self.failed_after = Some(self.stage_started.elapsed());
            self.total_failed_after = Some(self.started.elapsed());
            self.error = Some(e);
        }
    }

    /// Total time spent on this join attempt (frozen once failed).
    pub fn total_elapsed(&self) -> Duration {
        self.total_failed_after.unwrap_or_else(|| self.started.elapsed())
    }

    fn joining(&self) -> bool {
        self.stage.is_some() || self.universe != 0
    }

    /// How long nothing has happened in the current step.
    fn quiet(&self) -> Duration {
        let since = self.last_data.map_or(self.stage_started, |t| t.max(self.stage_started));
        since.elapsed()
    }
}

fn secs(d: Duration) -> String {
    let s = d.as_secs_f32();
    if s < 60.0 { format!("{s:.1}s") } else { format!("{}m {:02}s", s as u64 / 60, s as u64 % 60) }
}

fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

enum Mark {
    Done(Duration),
    Now(Duration),
    Failed(Duration),
    Later,
}

fn step_row(ui: &mut egui::Ui, label: &str, mark: Mark, detail: Option<(String, Color32)>) {
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(egui::vec2(w, 24.0), egui::Sense::hover());
    let ir = egui::Rect::from_center_size(egui::pos2(r.min.x + 9.0, r.center().y), egui::vec2(16.0, 16.0));
    let p = ui.painter();
    let (text, time) = match &mark {
        Mark::Done(d) => {
            rustudio_engine::ti::paint(p, ir, "circle-check-filled", theme::select());
            (theme::text_dim(), secs(*d))
        }
        Mark::Now(d) => {
            egui::Spinner::new().size(14.0).color(theme::text()).paint_at(ui, ir);
            (theme::text(), secs(*d))
        }
        Mark::Failed(d) => {
            rustudio_engine::ti::paint(p, ir, "circle-x-filled", theme::error());
            (theme::text(), secs(*d))
        }
        Mark::Later => {
            p.circle_stroke(ir.center(), 6.0, egui::Stroke::new(1.5, theme::divider()));
            (theme::text_dim().gamma_multiply(0.7), String::new())
        }
    };
    let font = egui::FontId::proportional(13.0);
    p.text(egui::pos2(r.min.x + 28.0, r.center().y), egui::Align2::LEFT_CENTER, label, font.clone(), text);
    p.text(egui::pos2(r.max.x, r.center().y), egui::Align2::RIGHT_CENTER, time, egui::FontId::monospace(12.0), theme::text_dim());
    if let Some((d, c)) = detail {
        ui.horizontal(|ui| {
            ui.add_space(28.0);
            ui.add(egui::Label::new(RichText::new(d).size(12.0).color(c)).wrap());
        });
        ui.add_space(2.0);
    }
}

impl Editor {
    /// The dialog, while a place opens or a Team Create join runs.
    pub fn join_modal(&mut self, ctx: &egui::Context) {
        let Some(j) = &self.cloud.join else { return };
        let icon = self.cloud.icon(j.universe);
        let is_failed = j.error.is_some();
        let retry_place = j.place;
        let retry_version = j.version;
        let retry_copy = j.as_copy;
        let retry_hint = j.hint.clone();
        let mut open_copy = false;
        let mut cancel = false;
        let mut retry = false;
        egui::Modal::new(egui::Id::new("join_modal"))
            .frame(
                egui::Frame::new()
                    .fill(theme::panel_dark())
                    .stroke(egui::Stroke::new(1.0, theme::divider()))
                    .corner_radius(8.0)
                    .inner_margin(22.0),
            )
            .show(ctx, |ui| {
                ui.set_width(400.0);
                ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                // The place.
                ui.vertical_centered(|ui| {
                    let size = egui::vec2(96.0, 96.0);
                    match &icon {
                        Some(t) => {
                            ui.add(egui::Image::new(t).fit_to_exact_size(size).corner_radius(10.0));
                        }
                        None => {
                            let (r, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                            ui.painter().rect_filled(r, 10.0, theme::panel_alt());
                            rustudio_engine::ti::paint(ui.painter(), r.shrink(28.0), "world", theme::text_dim());
                        }
                    }
                    ui.add_space(14.0);
                    let title = if j.name.is_empty() { format!("Place {}", j.place) } else { j.name.clone() };
                    ui.label(RichText::new(title).size(17.0).strong().color(theme::text()));
                    if !j.experience.is_empty() && j.experience != j.name {
                        ui.add_space(3.0);
                        ui.label(RichText::new(&j.experience).size(12.5).color(theme::text_dim()));
                    }
                    ui.add_space(14.0);
                    let head = match (&j.error, j.joining()) {
                        (Some(_), true) => "Couldn't join Team Create",
                        (Some(_), false) => "Couldn't open the place",
                        (None, true) => "Joining Team Create…",
                        (None, false) => "Opening place…",
                    };
                    ui.label(RichText::new(head).size(14.0).color(if j.error.is_some() { theme::error() } else { theme::text() }));
                });
                ui.add_space(16.0);

                // The steps.
                egui::Frame::new()
                    .fill(theme::bg())
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let failed = j.error.is_some();
                        let lookup = match j.lookup {
                            Some(d) => Mark::Done(d),
                            None if failed => Mark::Failed(j.failed_after.unwrap_or_default()),
                            None => Mark::Now(j.stage_started.elapsed()),
                        };
                        let lookup_label = if self.cloud.open_when_ready.is_some() && j.lookup.is_none() {
                            "Checking Roblox session"
                        } else {
                            "Looking up the place"
                        };
                        step_row(ui, lookup_label, lookup, None);
                        if !j.joining() {
                            return;
                        }
                        for s in JoinStage::ALL {
                            let mark = if let Some((_, d)) = j.done.iter().find(|(d, _)| *d == s) {
                                Mark::Done(*d)
                            } else if j.stage == Some(s) && failed {
                                Mark::Failed(j.failed_after.unwrap_or_default())
                            } else if j.stage == Some(s) {
                                Mark::Now(j.stage_started.elapsed())
                            } else {
                                Mark::Later
                            };
                            let now = matches!(mark, Mark::Now(_));
                            let detail = match s {
                                JoinStage::Matchmaking if now => Some(match &j.waiting {
                                    Some((n, m)) if !m.is_empty() => format!("Roblox is starting the server (check {n}): {m}"),
                                    Some((n, _)) => format!("Roblox is starting the server (check {n})"),
                                    None => "Requesting a server for this place".into(),
                                }),
                                JoinStage::Handshake if now => Some("Waiting for the server to start sending the place".into()),
                                JoinStage::Receiving if now || j.batches > 0 => Some(format!(
                                    "{} instances · {} batches{}",
                                    thousands(j.instances),
                                    thousands(j.batches),
                                    j.last_data.filter(|_| now).map(|t| format!(" · last data {} ago", secs(t.elapsed()))).unwrap_or_default()
                                )),
                                _ => None,
                            };
                            step_row(ui, s.label(), mark, detail.map(|d| (d, theme::text_dim())));
                        }
                        if !failed && j.stage == Some(JoinStage::Matchmaking) && j.stage_started.elapsed() > SLOW_MATCHMAKING {
                            ui.add_space(4.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new("Roblox is taking longer than usual to allocate a Team Create server. Still waiting…")
                                        .size(12.0)
                                        .color(theme::warn()),
                                )
                                .wrap(),
                            );
                        } else if !failed && j.stage.is_some() && j.quiet() > STALL {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!(
                                    "Nothing from Roblox for {}. The server may be slow to start; Cancel and try again if this keeps going.",
                                    secs(j.quiet())
                                ))
                                .size(12.0)
                                .color(theme::warn()),
                            );
                        }
                    });
                if let Some(e) = &j.error {
                    ui.add_space(10.0);
                    ui.add(egui::Label::new(RichText::new(e).size(12.5).color(theme::error())).wrap());
                    if j.stage.is_some() && !retry_copy && retry_place != 0 {
                        ui.add_space(8.0);
                        ui.label("You can work on the last saved version offline. Live edits will be missing.");
                        open_copy = ui.button("Open Local Copy").clicked();
                    }
                }

                // Footer.
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("Elapsed {}", secs(j.total_elapsed()))).size(12.0).color(theme::text_dim()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = if j.error.is_some() { "Close" } else { "Cancel" };
                        if ui.add(egui::Button::new(label).min_size(egui::vec2(76.0, 26.0))).clicked() {
                            cancel = true;
                        }
                        if j.error.is_some() && retry_place != 0 {
                            ui.add_space(8.0);
                            if ui.add(egui::Button::new("Retry").min_size(egui::vec2(76.0, 26.0))).clicked() {
                                retry = true;
                            }
                        }
                    });
                });
            });
        if !is_failed {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if retry || open_copy {
            self.cloud.join = None;
            self.cloud.open_hint = retry_hint;
            self.perform_open_cloud(retry_place, retry_version, retry_copy || open_copy);
        } else if cancel {
            self.cancel_join();
        }
    }

    /// Stops a join or open still under way (dropping the session cancels
    /// its worker) and closes the dialog.
    pub fn cancel_join(&mut self) {
        let failed = self.cloud.join.take().is_some_and(|j| j.error.is_some());
        if !failed {
            self.cloud.open_when_ready = None;
            if self.live_join_pending() {
                self.cloud.drop_live();
            }
            self.cloud.cancel_open();
            self.info("Cancelled opening the place");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_preserves_snapshot_and_copy_requests() {
        let snapshot = JoinProgress::opening(42, Some(12), false);
        assert_eq!(snapshot.version, Some(12));
        assert!(snapshot.as_copy);
        assert!(JoinProgress::opening(42, None, true).as_copy);
        assert!(!JoinProgress::new(42).as_copy);
    }

    #[test]
    fn fail_freezes_step_and_total_elapsed_clocks() {
        let mut progress = JoinProgress::new(132617167100275);
        progress.stage(JoinStage::Matchmaking);
        std::thread::sleep(std::time::Duration::from_millis(15));
        progress.fail("matchmaker never became ready".into());
        let frozen_total = progress.total_elapsed();
        let frozen_step = progress.failed_after.expect("failed_after set");
        std::thread::sleep(std::time::Duration::from_millis(25));
        assert_eq!(progress.total_elapsed(), frozen_total);
        assert_eq!(progress.failed_after, Some(frozen_step));
    }

    #[test]
    fn matches_opening_and_cancel_clears_open_when_ready() {
        let mut progress = JoinProgress::opening(93294940618117, None, false);
        assert!(progress.matches_opening(93294940618117, None, false));
        assert!(!progress.matches_opening(93294940618117, None, true));
        assert!(!progress.matches_opening(1, None, false));
        progress.fail("boom".into());
        assert!(!progress.matches_opening(93294940618117, None, false));

        let mut app = crate::app::RustudioApp::new_in(
            &egui::Context::default(),
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        let ed = &mut app.ed;
        ed.show_start_page();
        ed.cloud.open_when_ready = Some((93294940618117, None, false));
        ed.cloud.join = Some(JoinProgress::opening(93294940618117, None, false));
        assert_eq!(ed.place_caption(""), "Opening Place 93294940618117… - Rustudio");

        ed.cancel_join();
        assert!(ed.cloud.open_when_ready.is_none());
        assert!(ed.cloud.join.is_none());
        assert_eq!(ed.place_caption(""), "Rustudio");
    }
}
