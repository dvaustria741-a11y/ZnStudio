//! Rustudio Web (`eframe` + `egui-wgpu` + `rustudio-core` + `rustudio-render`).
//!
//! Milestone 1: Live 3D Roblox place/model viewer in the browser over WebGPU
//! (with automatic WebGL2 fallback), Explorer/Inspector panel, fly/orbit
//! cameras, and drag-and-drop / file picker support for `.rbxl`/`.rbxlx`/`.rbxm`/`.rbxmx`.

pub mod viewer;

use egui::{Color32, RichText};
use rustudio_core::time::Instant;

use crate::viewer::PlaceViewer;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RightTab {
    Explorer,
    Diagnostics,
}

pub struct WebShellApp {
    viewer: PlaceViewer,
    right_tab: RightTab,
    last_frame: Instant,
    smoothed_fps: f32,
    frame_count: u64,
}

impl WebShellApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        apply_studio_theme(&cc.egui_ctx);
        let viewer = PlaceViewer::new(cc);
        Self {
            viewer,
            right_tab: RightTab::Explorer,
            last_frame: Instant::now(),
            smoothed_fps: 60.0,
            frame_count: 0,
        }
    }
}

fn apply_studio_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = Color32::from_rgb(37, 37, 38);
    visuals.panel_fill = Color32::from_rgb(37, 37, 38);
    visuals.extreme_bg_color = Color32::from_rgb(25, 25, 27);
    visuals.faint_bg_color = Color32::from_rgb(45, 45, 48);
    visuals.selection.bg_fill = Color32::from_rgb(11, 90, 175);
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals_of(egui::Theme::Dark, visuals);
}

impl eframe::App for WebShellApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32().clamp(1e-4, 0.1);
        self.last_frame = now;
        let inst_fps = (1.0 / dt).clamp(1.0, 1000.0);
        self.smoothed_fps = self.smoothed_fps * 0.9 + inst_fps * 0.1;
        self.frame_count = self.frame_count.saturating_add(1);

        let ctx = ui.ctx().clone();
        self.viewer.poll_incoming_files(&ctx);

        // Top Studio bar
        egui::Panel::top("top_bar")
            .exact_size(36.0)
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(
                        RichText::new("Rustudio Web")
                            .strong()
                            .size(14.5)
                            .color(Color32::from_rgb(235, 238, 244)),
                    );
                    ui.separator();

                    if ui.button("Open Place…").clicked() {
                        self.viewer.open_file_dialog(ctx.clone());
                    }
                    if ui.button("Demo").clicked() {
                        self.viewer.load_demo();
                    }
                    if ui.button("Baseplate").clicked() {
                        self.viewer.load_baseplate();
                    }

                    ui.separator();
                    let cam_label = if self.viewer.orbit_mode { "Camera: Orbit" } else { "Camera: Fly" };
                    if ui.selectable_label(self.viewer.orbit_mode, cam_label).clicked() {
                        self.viewer.orbit_mode = !self.viewer.orbit_mode;
                    }
                    if ui.selectable_label(self.viewer.show_grid, "Grid").clicked() {
                        self.viewer.show_grid = !self.viewer.show_grid;
                    }
                    if ui.selectable_label(self.viewer.show_shadows, "Shadows").clicked() {
                        self.viewer.show_shadows = !self.viewer.show_shadows;
                    }
                    if ui.button("Frame (F)").clicked() {
                        self.viewer.frame_all();
                    }

                    ui.separator();
                    let mut clock = self.viewer.clock_time();
                    ui.label("Time:");
                    let slider = egui::Slider::new(&mut clock, 0.0..=24.0)
                        .step_by(0.25)
                        .fixed_decimals(1)
                        .suffix("h");
                    if ui.add_sized([110.0, 18.0], slider).changed() {
                        self.viewer.set_clock_time(clock);
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let backend_label = self
                            .viewer
                            .caps
                            .as_ref()
                            .map(|c| format!("{:?}", c.backend))
                            .unwrap_or_else(|| "No GPU".to_owned());
                        ui.label(
                            RichText::new(format!(
                                "{backend_label}  |  {:.0} FPS  |  {} parts",
                                self.smoothed_fps,
                                self.viewer.scene.parts.len()
                            ))
                            .monospace()
                            .color(Color32::from_rgb(165, 175, 190)),
                        );
                    });
                });
            });

        // Bottom status strip
        egui::Panel::bottom("status_bar")
            .exact_size(24.0)
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    if let Some(err) = &self.viewer.last_error {
                        ui.colored_label(Color32::from_rgb(245, 120, 120), err);
                    } else {
                        ui.label(
                            RichText::new(&self.viewer.status)
                                .small()
                                .color(Color32::from_rgb(175, 184, 200)),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!(
                                "Place: {}  |  Terrain tris: {}  |  Lights: {}",
                                self.viewer.doc.title,
                                self.viewer.terrain_tris,
                                self.viewer.drawn_lights
                            ))
                            .small()
                            .monospace()
                            .color(Color32::from_rgb(145, 152, 165)),
                        );
                    });
                });
            });

        // Right side panel (Explorer / GPU Diagnostics)
        egui::Panel::right("right_panel")
            .default_size(300.0)
            .resizable(true)
            .show(ui, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.right_tab, RightTab::Explorer, "Explorer");
                    ui.selectable_value(&mut self.right_tab, RightTab::Diagnostics, "GPU & Roadmap");
                });
                ui.separator();

                match self.right_tab {
                    RightTab::Explorer => self.viewer.explorer_ui(ui),
                    RightTab::Diagnostics => self.diagnostics_ui(ui),
                }
            });

        // Central 3D wgpu viewport
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                self.viewer.draw_viewport(ui, dt);
            });

        ctx.request_repaint();
    }
}

impl WebShellApp {
    fn diagnostics_ui(&self, ui: &mut egui::Ui) {
        ui.heading("GPU & Renderer");
        ui.separator();
        if let Some(c) = &self.viewer.caps {
            egui::Grid::new("gpu_grid")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Adapter");
                    ui.label(RichText::new(if c.name.is_empty() { "Browser GPU" } else { &c.name }).strong());
                    ui.end_row();

                    ui.label("Backend");
                    ui.label(RichText::new(format!("{:?}", c.backend)).monospace());
                    ui.end_row();

                    ui.label("Device Type");
                    ui.label(RichText::new(format!("{:?}", c.device_type)).monospace());
                    ui.end_row();

                    ui.label("Max Texture 2D");
                    ui.label(format!("{} px", c.limits.max_texture_dimension_2d));
                    ui.end_row();

                    ui.label("Sampled Tex / Stage");
                    ui.label(format!("{}", c.limits.max_sampled_textures_per_shader_stage));
                    ui.end_row();

                    ui.label("Compute Shaders");
                    ui.label(if c.compute() {
                        RichText::new("Yes").color(Color32::from_rgb(110, 220, 130))
                    } else {
                        RichText::new("No (CPU fallback)").color(Color32::from_rgb(240, 190, 95))
                    });
                    ui.end_row();

                    ui.label("Render Binding Set");
                    ui.label(if c.reduced_bindings() {
                        "Reduced (<24 tex/stage)"
                    } else {
                        "Full (24+ tex/stage)"
                    });
                    ui.end_row();

                    ui.label("Sampled MSAA");
                    ui.label(if c.sampled_msaa() { "4x MSAA" } else { "1x (WebGL2)" });
                    ui.end_row();
                });
        } else {
            ui.colored_label(Color32::from_rgb(240, 110, 110), "No wgpu RenderState.");
        }

        ui.add_space(12.0);
        ui.heading("Milestones");
        ui.separator();
        let milestones = [
            ("M0", "Fork, Web Toolchain & Boot Shell", true),
            ("M1", "Browser 3D Place Viewer (core + render)", true),
            ("M2", "Full Browser Studio Editor (Edit Mode)", false),
            ("M3", "Luau VM on WASM (luau0-src + engine)", false),
            ("M4", "Play Mode (Rapier3D + Player + GUIs)", false),
            ("M5", "WASM Size, Caching & Responsive UX", false),
            ("M6", "Optional Backend Proxy (Assets & Cloud)", false),
            ("M7", "Hosting, Playwright CI & Team Create", false),
        ];
        for (code, title, done) in milestones {
            ui.horizontal(|ui| {
                let color = if done {
                    Color32::from_rgb(110, 220, 130)
                } else {
                    Color32::from_rgb(130, 135, 145)
                };
                ui.label(RichText::new(code).monospace().strong().color(color));
                ui.label(title);
            });
        }
    }
}
