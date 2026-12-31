//! Drawing the Asset Manager panel 1:1 with Roblox Studio's modern Asset
//! Manager, in rustudio's dark Studio theme (`theme.rs`) and Tabler icons.

use egui::{Align2, Color32, FontFamily, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};
use rbx_dom_weak::types::Ref;

use super::{
    Action, AssetEntry, AssetKind, AssetManager, Folder, FolderDialog, ImportStatus, OwnershipFilter, PlaceDialog,
    Scope, SortBy, SortDir, ViewMode,
};
use crate::toolbox::thumbs::Thumb;
use crate::toolbox::ui::ToolboxDrag;
use rustudio_engine::theme;

/// The Asset Manager search box's narrowest width.
const SEARCH_MIN_W: f32 = 110.0;

#[inline] fn tile() -> Color32 { theme::panel_alt() }
#[inline] fn tile_hover() -> Color32 { if theme::is_dark() && theme::hover_bg() == theme::panel_alt() { theme::active_tab() } else { theme::hover_bg() } }
#[inline] fn row_alt() -> Color32 { theme::faint_bg() }
#[inline] fn chip_bg() -> Color32 { theme::active_tab() }
const LINK: Color32 = Color32::from_rgb(82, 156, 255);
const GOOD: Color32 = Color32::from_rgb(57, 196, 104);
const FOLDER_GOLD: Color32 = Color32::from_rgb(228, 179, 76);

/// Drag payload for moving an asset into a folder inside Asset Manager.
#[derive(Debug, Clone, Copy)]
pub struct FolderAssetDrag(pub u64);

fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("medium".into()))
}

fn icon(p: &egui::Painter, r: Rect, name: &str, c: Color32) {
    rustudio_engine::ti::paint(p, r, name, c);
}

fn kind_color(k: AssetKind) -> Color32 {
    match k {
        AssetKind::Model => Color32::from_rgb(100, 176, 255),
        AssetKind::MeshPart => Color32::from_rgb(120, 210, 190),
        AssetKind::Image => Color32::from_rgb(245, 178, 72),
        AssetKind::Audio => Color32::from_rgb(176, 132, 255),
        AssetKind::Animation => Color32::from_rgb(95, 208, 128),
        AssetKind::Package => Color32::from_rgb(235, 130, 95),
        AssetKind::Video => Color32::from_rgb(240, 110, 150),
        AssetKind::Font => Color32::from_rgb(200, 200, 215),
        AssetKind::Plugin => Color32::from_rgb(115, 190, 255),
        AssetKind::Place => Color32::from_rgb(82, 156, 255),
    }
}

fn icon_btn(ui: &mut egui::Ui, name: &str, size: f32, active: bool, enabled: bool, tip: &str) -> egui::Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(size), sense);
    let bg = if active {
        theme::select_bg()
    } else if enabled && resp.hovered() {
        tile_hover()
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(r, 4.0, bg);
    }
    let fg = if !enabled {
        theme::text_dim().gamma_multiply(0.55)
    } else if active {
        Color32::WHITE
    } else {
        theme::text()
    };
    icon(ui.painter(), r.shrink(size * 0.2), name, fg);
    if tip.is_empty() { resp } else { resp.on_hover_text(tip) }
}

fn dark_popup(ui: &egui::Ui, id: &str, pos: Pos2, add: impl FnOnce(&mut egui::Ui)) -> bool {
    let frame = egui::Frame::new()
        .fill(theme::panel_dark())
        .stroke(Stroke::new(1.0, theme::divider()))
        .corner_radius(6.0)
        .inner_margin(8.0);
    egui::Popup::new(ui.id().with(id), ui.ctx().clone(), pos, ui.layer_id())
        .kind(egui::PopupKind::Menu)
        .align_alternatives(&[])
        .frame(frame)
        .show(|ui| {
            ui.set_style(ui.ctx().style_of(egui::Theme::Dark));
            ui.visuals_mut().override_text_color = Some(theme::text());
            add(ui);
        })
        .is_none_or(|popup| popup.response.clicked_elsewhere() || ui.input(|i| i.key_pressed(egui::Key::Escape)))
}

fn format_short_date(iso: &str) -> &str {
    if iso.len() >= 10 { &iso[..10] } else { iso }
}

fn format_bytes(b: u64) -> String {
    if b >= 1_048_576 {
        format!("{:.1} MB", b as f64 / 1_048_576.0)
    } else if b >= 1024 {
        format!("{:.0} KB", b as f64 / 1024.0)
    } else {
        format!("{b} B")
    }
}

/// Context passed from `Editor` so `ui.rs` stays decoupled from `Editor` internals.
pub struct DrawCtx<'a> {
    pub project_name: &'a str,
    pub universe_id: Option<u64>,
    pub place_id: Option<u64>,
    pub root_place_id: Option<u64>,
    pub instance_name: &'a dyn Fn(Ref) -> String,
}

impl AssetManager {
    pub fn show(&mut self, ui: &mut egui::Ui, dctx: &DrawCtx<'_>) {
        // The experience's places load whatever the scope (one request): the
        // sidebar's Places count read 0 until Places was opened.
        if let Some(u) = dctx.universe_id.filter(|_| self.persist.scope != Scope::Local) {
            if self.places.universe_id != u {
                self.places.root_place_id = dctx.root_place_id.filter(|&id| id > 0);
            } else if let Some(root) = dctx.root_place_id.filter(|&id| id > 0) {
                if self.places.root_place_id != Some(root) {
                    self.places.root_place_id = Some(root);
                    for p in &mut self.places.places {
                        p.is_start_place = p.id == root;
                    }
                    self.bump_data_gen();
                }
            }
            self.ensure_places(u, false);
        }
        // Ensure cloud data is requested for the active scope when signed in.
        match &self.persist.scope {
            Scope::Places => {}
            Scope::MyInventory { .. } => self.ensure_inventory("user", None, false),
            Scope::Group { group_id, .. } => {
                let gid = *group_id;
                let key = format!("group:{gid}");
                self.ensure_inventory(&key, Some(gid), false);
            }
            Scope::Local | Scope::Experience | Scope::RecentUploads => {}
        }

        // If user typed a numeric ID or rbxassetid:// URI, trigger a lookup.
        if let Some(id) = super::parse_asset_id(&self.query).filter(|_| self.persist.scope != Scope::Local) {
            self.lookup_asset_id(id);
        }

        let total_rect = ui.available_rect_before_wrap();
        ui.painter().rect_filled(total_rect, 0.0, theme::panel());

        let visible = self.visible_entries_arc();

        // Top toolbar (mezzanine).
        let toolbar_h = 34.0;
        let toolbar_rect = Rect::from_min_size(total_rect.min, Vec2::new(total_rect.width(), toolbar_h));
        let narrow = total_rect.width() < 420.0;
        let narrow_sidebar_id = ui.id().with("am_narrow_sidebar_open");
        let mut narrow_sidebar_open = narrow
            && ui.ctx().data(|d| d.get_temp::<bool>(narrow_sidebar_id).unwrap_or(false));
        self.draw_toolbar(ui, toolbar_rect, dctx, narrow, &mut narrow_sidebar_open);

        let mut content_top = toolbar_rect.bottom();

        // Active filter chips strip (only when filters are active).
        if self.active_filter_count() > 0 && self.persist.scope != Scope::Places {
            let chips_h = 28.0;
            let chips_rect = Rect::from_min_size(Pos2::new(total_rect.min.x, content_top), Vec2::new(total_rect.width(), chips_h));
            self.draw_filter_chips(ui, chips_rect);
            content_top = chips_rect.bottom();
        }

        // Bottom status bar.
        let status_h = if self.persist.scope == Scope::Local {
            if total_rect.width() < 540.0 { 53.0 } else { 31.0 }
        } else { 24.0 };
        let status_rect = Rect::from_min_size(
            Pos2::new(total_rect.min.x, (total_rect.max.y - status_h).max(content_top)),
            Vec2::new(total_rect.width(), status_h),
        );

        let body_rect = Rect::from_min_max(Pos2::new(total_rect.min.x, content_top), Pos2::new(total_rect.max.x, status_rect.min.y));

        // Adaptive sidebar & details drawer layout.
        let show_sidebar = self.persist.sidebar_open && !narrow;
        let sidebar_w = if show_sidebar {
            self.persist.sidebar_width.clamp(140.0, (body_rect.width() * 0.42).max(140.0))
        } else {
            0.0
        };
        let show_details = self.persist.details_open && body_rect.width() - sidebar_w >= 460.0;
        let details_w = if show_details { 244.0 } else { 0.0 };

        if show_sidebar {
            let side_rect = Rect::from_min_size(body_rect.min, Vec2::new(sidebar_w, body_rect.height()));
            self.draw_sidebar(ui, side_rect, dctx);

            // Draggable splitter between sidebar and content.
            let split_rect = Rect::from_min_size(Pos2::new(side_rect.max.x - 2.0, body_rect.min.y), Vec2::new(5.0, body_rect.height()));
            let split_resp = ui.interact(split_rect, ui.id().with("am_side_split"), Sense::drag());
            if split_resp.hovered() || split_resp.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            if split_resp.dragged() {
                self.persist.sidebar_width = (self.persist.sidebar_width + split_resp.drag_delta().x).clamp(140.0, 340.0);
                self.mark_dirty();
            }
            ui.painter().line_segment(
                [Pos2::new(side_rect.max.x, body_rect.min.y), Pos2::new(side_rect.max.x, body_rect.max.y)],
                Stroke::new(1.0, if split_resp.hovered() || split_resp.dragged() { theme::accent() } else { theme::divider() }),
            );
        }

        let main_rect = Rect::from_min_max(
            Pos2::new(body_rect.min.x + sidebar_w + if show_sidebar { 1.0 } else { 0.0 }, body_rect.min.y),
            Pos2::new(body_rect.max.x - details_w, body_rect.max.y),
        );
        if self.persist.scope == Scope::Local {
            self.draw_local(ui, main_rect, status_rect);
        } else {
            self.draw_main(ui, main_rect, &visible, dctx);
            self.draw_status_bar(ui, status_rect, visible.len());
        }

        if show_details {
            let det_rect = Rect::from_min_max(Pos2::new(main_rect.max.x, body_rect.min.y), body_rect.max);
            ui.painter().line_segment(
                [Pos2::new(det_rect.min.x, det_rect.min.y), Pos2::new(det_rect.min.x, det_rect.max.y)],
                Stroke::new(1.0, theme::divider()),
            );
            self.draw_details(ui, det_rect, &visible, dctx);
        } else if self.persist.scope == Scope::Local && self.persist.details_open {
            // Keep the info button usable when the dock cannot fit the drawer.
            let mut open = true;
            egui::Window::new("Asset Details")
                .id(ui.id().with("local_asset_details"))
                .open(&mut open)
                .default_size(Vec2::new(244.0, 320.0))
                .show(ui.ctx(), |ui| self.draw_local_details(ui, dctx));
            if !open {
                self.persist.details_open = false;
                self.mark_dirty();
            }
        }

        // Slide-over sidebar overlay in narrow layouts (e.g. mobile 360px drawer).
        if narrow && narrow_sidebar_open && body_rect.height() > 20.0 {
            let overlay_w = (body_rect.width() * 0.72).clamp(180.0, 260.0).min(body_rect.width());
            let side_rect = Rect::from_min_size(body_rect.min, Vec2::new(overlay_w, body_rect.height()));
            let scrim_rect = Rect::from_min_max(Pos2::new(side_rect.max.x, body_rect.min.y), body_rect.max);
            if scrim_rect.width() > 1.0 {
                ui.painter().rect_filled(scrim_rect, 0.0, Color32::from_black_alpha(120));
                if ui.interact(scrim_rect, ui.id().with("am_narrow_scrim"), Sense::click()).clicked() {
                    narrow_sidebar_open = false;
                }
            }
            let scope_before = self.persist.scope.clone();
            ui.painter().rect_filled(side_rect, 0.0, theme::panel_dark());
            self.draw_sidebar(ui, side_rect, dctx);
            ui.painter().line_segment(
                [Pos2::new(side_rect.max.x, body_rect.min.y), Pos2::new(side_rect.max.x, body_rect.max.y)],
                Stroke::new(1.0, theme::divider()),
            );
            if self.persist.scope != scope_before {
                narrow_sidebar_open = false;
            }
        }
        ui.ctx().data_mut(|d| d.insert_temp(narrow_sidebar_id, narrow_sidebar_open));


        // Allocate the whole rect so parent scroll/dock stays clean.
        ui.allocate_rect(total_rect, Sense::hover());

        // Modals (Folder Create/Rename, Place Create/Rename & Bulk Import).
        self.draw_folder_dialog(ui.ctx());
        self.draw_place_dialog(ui.ctx());
        self.draw_import_modal(ui.ctx(), dctx.universe_id);
    }

    // ------------------------------------------------------------------ toolbar

    fn draw_toolbar(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        dctx: &DrawCtx<'_>,
        narrow: bool,
        narrow_sidebar_open: &mut bool,
    ) {
        ui.painter().rect_filled(rect, 0.0, theme::panel_dark());
        ui.painter().line_segment(
            [Pos2::new(rect.min.x, rect.max.y), Pos2::new(rect.max.x, rect.max.y)],
            Stroke::new(1.0, theme::divider()),
        );

        let inner = rect.shrink2(Vec2::new(6.0, 4.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::left_to_right(egui::Align::Center)));
        child.spacing_mut().item_spacing.x = 4.0;

        // Sidebar toggle.
        let side_open = if narrow { *narrow_sidebar_open } else { self.persist.sidebar_open };
        let side_icon = if side_open { "layout-sidebar-left-collapse" } else { "layout-sidebar-left-expand" };
        if icon_btn(&mut child, side_icon, 24.0, false, true, "Toggle Sidebar").clicked() {
            if narrow {
                *narrow_sidebar_open = !*narrow_sidebar_open;
            } else {
                self.persist.sidebar_open = !self.persist.sidebar_open;
                self.mark_dirty();
            }
        }

        // Leave room for search and the view controls in small docks.
        if rect.width() >= 400.0 {
            if icon_btn(&mut child, "chevron-left", 22.0, false, !self.back.is_empty(), "Back").clicked() {
                self.go_back();
            }
            if icon_btn(&mut child, "chevron-right", 22.0, false, !self.forward.is_empty(), "Forward").clicked() {
                self.go_forward();
            }
        }

        // Breadcrumbs get what the right-hand controls leave (six 24 px
        // buttons, Import/New Place, the search box at its narrowest), clipped
        // there, and none when that's too little to read.
        let in_places = matches!(self.persist.scope, Scope::Places);
        let compact = child.available_width() < 520.0;
        let import_w = if compact { 26.0 } else if in_places { 92.0 } else { 72.0 };
        let right_w = 6.0 * 24.0 + import_w + 8.0 * 4.0 + SEARCH_MIN_W;
        let room = child.available_width() - right_w - 6.0;
        if room >= 48.0 {
            let h = child.available_height();
            child.allocate_ui_with_layout(Vec2::new(room, h), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_max_width(room);
                let clip = ui.max_rect().intersect(ui.clip_rect());
                ui.set_clip_rect(clip);
                ui.spacing_mut().item_spacing.x = 4.0;
                self.draw_breadcrumbs(ui, dctx);
            });
        }

        // Right-aligned controls + flexible search bar.
        child.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;

            // Refresh.
            if icon_btn(ui, "refresh", 24.0, false, true, "Refresh").clicked() {
                self.refresh_current(dctx.universe_id);
            }

            self.view_controls(ui);

            // Primary action pill: "New Place" in Places scope, "Import" elsewhere.
            if in_places {
                let can_add = dctx.universe_id.is_some() && self.signed_in;
                let btn_size = Vec2::new(import_w, 24.0);
                let (btn_r, btn_resp) = ui.allocate_exact_size(
                    btn_size,
                    if can_add { Sense::click() } else { Sense::hover() },
                );
                let btn_bg = if !can_add {
                    theme::panel_alt()
                } else if btn_resp.hovered() {
                    Color32::from_rgb(70, 114, 255)
                } else {
                    theme::accent()
                };
                let btn_fg = if can_add {
                    theme::text_on(btn_bg)
                } else {
                    theme::text_dim()
                };
                ui.painter().rect_filled(btn_r, 4.0, btn_bg);
                if compact {
                    icon(ui.painter(), Rect::from_center_size(btn_r.center(), Vec2::splat(14.0)), "plus", btn_fg);
                } else {
                    icon(ui.painter(), Rect::from_min_size(btn_r.min + Vec2::new(7.0, 5.0), Vec2::splat(14.0)), "plus", btn_fg);
                    ui.painter().text(
                        Pos2::new(btn_r.min.x + 25.0, btn_r.center().y),
                        Align2::LEFT_CENTER,
                        "New Place",
                        medium(12.0),
                        btn_fg,
                    );
                }
                let tip = if can_add {
                    "Add a new sub-place to this experience"
                } else {
                    "Save this place to Roblox and sign in to add a sub-place"
                };
                if btn_resp.on_hover_text(tip).clicked() {
                    if let Some(u) = dctx.universe_id {
                        self.open_create_place_dialog(u);
                    }
                }
            } else {
                let import_size = Vec2::new(import_w, 24.0);
                let (imp_r, imp_resp) = ui.allocate_exact_size(import_size, Sense::click());
                let imp_bg = if imp_resp.hovered() {
                    Color32::from_rgb(70, 114, 255)
                } else {
                    theme::accent()
                };
                ui.painter().rect_filled(imp_r, 4.0, imp_bg);
                if compact {
                    icon(ui.painter(), Rect::from_center_size(imp_r.center(), Vec2::splat(14.0)), "upload", theme::text_on(imp_bg));
                } else {
                    icon(ui.painter(), Rect::from_min_size(imp_r.min + Vec2::new(7.0, 5.0), Vec2::splat(14.0)), "upload", theme::text_on(imp_bg));
                    ui.painter().text(
                        Pos2::new(imp_r.min.x + 25.0, imp_r.center().y),
                        Align2::LEFT_CENTER,
                        "Import",
                        medium(12.0),
                        theme::text_on(imp_bg),
                    );
                }
                if imp_resp.on_hover_text("Bulk import images, audio, models, or meshes").clicked() {
                    self.actions.push(Action::OpenImportDialog);
                }
            }

            // Search box (takes remaining width up to 240px).
            let search_w = ui.available_width().clamp(48.0, 240.0);
            let (sr, _) = ui.allocate_exact_size(Vec2::new(search_w, 24.0), Sense::hover());
            ui.painter().rect_filled(sr, 4.0, theme::panel_alt());
            ui.painter().rect_stroke(sr, 4.0, Stroke::new(1.0, theme::divider()), StrokeKind::Inside);
            icon(
                ui.painter(),
                Rect::from_min_size(sr.min + Vec2::new(6.0, 5.0), Vec2::splat(14.0)),
                "search",
                theme::text_dim(),
            );
            let clear_w = if self.query.is_empty() { 4.0 } else { 20.0 };
            let edit_r = Rect::from_min_max(sr.min + Vec2::new(23.0, 2.0), Pos2::new(sr.max.x - clear_w, sr.max.y - 2.0));
            ui.put(
                edit_r,
                egui::TextEdit::singleline(&mut self.query)
                    .frame(egui::Frame::NONE)
                    .hint_text(RichText::new(if self.persist.scope == Scope::Local { "Search local assets..." } else { "Search or paste Asset ID..." }).color(theme::text_dim()).size(12.0))
                    .font(FontId::proportional(12.0)),
            );
            if !self.query.is_empty() {
                let cr = Rect::from_min_size(Pos2::new(sr.max.x - 19.0, sr.min.y + 4.0), Vec2::splat(16.0));
                let cresp = ui.interact(cr, ui.id().with("am_clear_q"), Sense::click());
                icon(ui.painter(), cr.shrink(2.0), "x", if cresp.hovered() { theme::text() } else { theme::text_dim() });
                if cresp.clicked() {
                    self.query.clear();
                }
            }
        });
    }

    fn view_controls(&mut self, ui: &mut egui::Ui) {
        // Details drawer toggle.
        if icon_btn(ui, "info-circle", 24.0, self.persist.details_open, true, "Toggle Asset Details").clicked() {
            self.persist.details_open = !self.persist.details_open;
            self.mark_dirty();
        }

        // Grid / List segmented toggle.
        let is_list = self.persist.view == ViewMode::List;
        if icon_btn(ui, "list", 24.0, is_list, true, "List View").clicked() {
            self.persist.view = ViewMode::List;
            self.mark_dirty();
        }
        if icon_btn(ui, "layout-grid", 24.0, !is_list, true, "Grid View").clicked() {
            self.persist.view = ViewMode::Grid;
            self.mark_dirty();
        }

        // Sort button + popup.
        let sort_resp = icon_btn(ui, "arrows-sort", 24.0, self.sort_popup, true, "Sort");
        if sort_resp.clicked() {
            self.sort_popup = !self.sort_popup;
            self.filter_popup = false;
        }
        if self.sort_popup {
            let pos = Pos2::new((sort_resp.rect.right() - 170.0).max(4.0), sort_resp.rect.bottom() + 4.0);
            let mut close = false;
            let local = self.persist.scope == Scope::Local;
            let (by, dir, options): (_, _, &[SortBy]) = if local {
                (&mut self.local.sort_by, &mut self.local.sort_dir, &[SortBy::Name, SortBy::AssetType, SortBy::Uses])
            } else {
                (&mut self.persist.sort_by, &mut self.persist.sort_dir, &SortBy::ALL)
            };
            let dismiss = dark_popup(ui, "am_sort_pop", pos, |ui| {
                ui.set_min_width(160.0);
                ui.label(RichText::new("Sort By").font(bold(11.5)).color(theme::text_dim()));
                ui.add_space(4.0);
                for &s in options {
                    let sel = *by == s;
                    let r = ui.selectable_label(sel, s.label());
                    if r.clicked() {
                        if sel {
                            *dir = dir.flip();
                        } else {
                            *by = s;
                        }
                        close = true;
                    }
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.selectable_label(*dir == SortDir::Asc, "↑ Ascending").clicked() {
                        *dir = SortDir::Asc;
                        close = true;
                    }
                    if ui.selectable_label(*dir == SortDir::Desc, "↓ Descending").clicked() {
                        *dir = SortDir::Desc;
                        close = true;
                    }
                });
            });
            if close && !local { self.mark_dirty(); }
            if close || (dismiss && !sort_resp.clicked()) {
                self.sort_popup = false;
            }
        }

        // Filter button + active blue dot + popup.
        let active_n = self.active_filter_count();
        let filter_resp = icon_btn(ui, "filter", 24.0, self.filter_popup || active_n > 0, true, "Filter Assets");
        if active_n > 0 {
            ui.painter().circle_filled(
                Pos2::new(filter_resp.rect.right() - 4.0, filter_resp.rect.top() + 4.0),
                3.5,
                theme::select(),
            );
        }
        if filter_resp.clicked() {
            self.filter_popup = !self.filter_popup;
            self.sort_popup = false;
        }
        if self.filter_popup {
            let pos = Pos2::new((filter_resp.rect.right() - 200.0).max(4.0), filter_resp.rect.bottom() + 4.0);
            let dismiss = dark_popup(ui, "am_filter_pop", pos, |ui| {
                ui.set_width(190.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Filters").font(bold(12.0)));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if active_n > 0 && ui.link(RichText::new("Clear all").size(11.5).color(LINK)).clicked() {
                            self.clear_filters();
                        }
                    });
                });
                if self.persist.scope == Scope::Local {
                    ui.separator();
                    self.local.draw_filters(ui);
                    return;
                }
                if matches!(self.persist.scope, Scope::MyInventory { .. } | Scope::Group { .. }) {
                    ui.separator();
                    ui.label(RichText::new("Source").size(11.0).color(theme::text_dim()));
                    for own in [OwnershipFilter::All, OwnershipFilter::Creations, OwnershipFilter::Inventory] {
                        if ui.radio(self.persist.ownership == own, own.label()).clicked() {
                            self.persist.ownership = own;
                            self.mark_dirty();
                        }
                    }
                }
                ui.separator();
                ui.label(RichText::new("Asset Type").size(11.0).color(theme::text_dim()));
                for kind in AssetKind::FILTERABLE {
                    let mut on = self.persist.type_filters.contains(&kind);
                    if ui.checkbox(&mut on, kind.plural()).changed() {
                        if on {
                            self.persist.type_filters.push(kind);
                        } else {
                            self.persist.type_filters.retain(|k| *k != kind);
                        }
                        self.mark_dirty();
                    }
                }
            });
            if dismiss && !filter_resp.clicked() {
                self.filter_popup = false;
            }
        }
    }

    fn draw_breadcrumbs(&mut self, ui: &mut egui::Ui, dctx: &DrawCtx<'_>) {
        let mut crumbs: Vec<(String, Scope)> = Vec::new();
        match &self.persist.scope {
            Scope::Places => {
                crumbs.push((dctx.project_name.to_string(), Scope::Experience));
                crumbs.push(("Places".into(), Scope::Places));
            }
            Scope::Experience => {
                crumbs.push((dctx.project_name.to_string(), Scope::Experience));
                crumbs.push(("In Experience".into(), Scope::Experience));
            }
            Scope::Local => {
                crumbs.push((dctx.project_name.to_string(), Scope::Experience));
                crumbs.push(("Local Assets".into(), Scope::Local));
            }
            Scope::RecentUploads => {
                crumbs.push(("Recent".into(), Scope::RecentUploads));
                crumbs.push(("Uploads".into(), Scope::RecentUploads));
            }
            Scope::MyInventory { folder } => {
                crumbs.push(("My Inventory".into(), Scope::MyInventory { folder: None }));
                if let Some(fid) = folder {
                    for (id, name) in self.folder_breadcrumbs(fid) {
                        crumbs.push((name, Scope::MyInventory { folder: Some(id) }));
                    }
                }
            }
            Scope::Group { group_id, folder } => {
                let gname = self
                    .group_name(*group_id)
                    .unwrap_or_else(|| format!("Group {group_id}"));
                crumbs.push((gname, Scope::Group { group_id: *group_id, folder: None }));
                if let Some(fid) = folder {
                    for (id, name) in self.folder_breadcrumbs(fid) {
                        crumbs.push((name, Scope::Group { group_id: *group_id, folder: Some(id) }));
                    }
                }
            }
        }

        let last_idx = crumbs.len().saturating_sub(1);
        for (i, (label, target)) in crumbs.into_iter().enumerate() {
            if i > 0 {
                ui.label(RichText::new("›").color(theme::text_dim()).size(12.5));
            }
            let is_last = i == last_idx;
            let text = if is_last {
                RichText::new(&label).font(medium(12.5)).color(theme::text())
            } else {
                RichText::new(&label).size(12.5).color(theme::text_dim())
            };
            let resp = ui.add(egui::Label::new(text).truncate().sense(Sense::click()));
            if resp.clicked() && !is_last {
                self.navigate(target);
            }
        }
    }

    fn draw_filter_chips(&mut self, ui: &mut egui::Ui, rect: Rect) {
        ui.painter().rect_filled(rect, 0.0, theme::panel());
        ui.painter().line_segment(
            [Pos2::new(rect.min.x, rect.max.y), Pos2::new(rect.max.x, rect.max.y)],
            Stroke::new(1.0, theme::divider()),
        );
        let inner = rect.shrink2(Vec2::new(8.0, 3.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::left_to_right(egui::Align::Center)));
        child.spacing_mut().item_spacing.x = 6.0;

        if self.persist.scope == Scope::Local {
            self.local.filters.retain(|label| !draw_chip(&mut child, label).clicked());
        } else {
            if self.persist.ownership != OwnershipFilter::All {
                if draw_chip(&mut child, self.persist.ownership.label()).clicked() {
                    self.persist.ownership = OwnershipFilter::All;
                    self.mark_dirty();
                }
            }
            let kinds = self.persist.type_filters.clone();
            for k in kinds {
                if draw_chip(&mut child, k.plural()).clicked() {
                    self.persist.type_filters.retain(|x| *x != k);
                    self.mark_dirty();
                }
            }
        }
        if child.link(RichText::new("Clear all").size(11.5).color(LINK)).clicked() {
            self.clear_filters();
        }
    }

    fn clear_filters(&mut self) {
        if self.persist.scope == Scope::Local {
            self.local.filters.clear();
        } else {
            self.persist.type_filters.clear();
            self.persist.ownership = OwnershipFilter::All;
            self.mark_dirty();
        }
    }

    // ------------------------------------------------------------------ sidebar

    fn draw_sidebar(&mut self, ui: &mut egui::Ui, rect: Rect, dctx: &DrawCtx<'_>) {
        ui.painter().rect_filled(rect, 0.0, theme::panel_dark());
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(Vec2::new(4.0, 6.0))));
        let mobile = cfg!(target_os = "android") || rustudio_core::rustudio_settings::mobile_ui();
        egui::ScrollArea::vertical()
            .id_salt("am_sidebar")
            .scroll_source(egui::scroll_area::ScrollSource {
                scroll_bar: true,
                drag: if mobile {
                    egui::scroll_area::DragScroll::Always
                } else {
                    egui::scroll_area::DragScroll::OnTouch
                },
                mouse_wheel: true,
            })
            .show(&mut child, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;

            // --- PROJECT ---
            if sidebar_section(ui, dctx.project_name, &mut self.project_expanded) {
                if sidebar_item(
                    ui,
                    "box",
                    "In Experience",
                    matches!(self.persist.scope, Scope::Experience),
                    Some(self.experience_assets.len()),
                    10.0,
                )
                .clicked()
                {
                    self.navigate(Scope::Experience);
                }
                let local = self.persist.scope == Scope::Local;
                if sidebar_item(ui, "folder", "Local Assets", local, local.then_some(self.local.rows.len()), 10.0).clicked() {
                    self.query.clear();
                    self.navigate(Scope::Local);
                    ui.ctx().request_repaint();
                }
                let places_count = if dctx.universe_id.is_some() { Some(self.places.places.len()) } else { None };
                let places_resp = sidebar_item(
                    ui,
                    "map-pin",
                    "Places",
                    matches!(self.persist.scope, Scope::Places),
                    places_count,
                    10.0,
                );
                if places_resp.clicked() {
                    self.navigate(Scope::Places);
                }
                if let Some(u) = dctx.universe_id {
                    places_resp.context_menu(|ui| {
                        if self.signed_in && ui.button("Add New Place...").clicked() {
                            self.open_create_place_dialog(u);
                            ui.close();
                        }
                        if ui.button("Refresh").clicked() {
                            self.ensure_places(u, true);
                            ui.close();
                        }
                    });
                }
            }

            ui.add_space(6.0);

            // --- INVENTORIES ---
            if sidebar_section(ui, "INVENTORIES", &mut self.inventories_expanded) {
                let user_count = self.inventories.get("user").filter(|c| c.loaded).map(|c| c.items.len());
                let my_resp = sidebar_item(
                    ui,
                    "user",
                    "My Inventory",
                    matches!(self.persist.scope, Scope::MyInventory { folder: None }),
                    user_count,
                    10.0,
                );
                if my_resp.clicked() {
                    self.navigate(Scope::MyInventory { folder: None });
                }
                my_resp.context_menu(|ui| {
                    if ui.button("New Folder...").clicked() {
                        self.folder_dialog = Some(FolderDialog::Create {
                            root: "user".into(),
                            parent: None,
                            name: "New Folder".into(),
                        });
                        ui.close();
                    }
                    if ui.button("Refresh").clicked() {
                        self.ensure_inventory("user", None, true);
                        ui.close();
                    }
                });
                self.draw_sidebar_folders(ui, "user", None, None, 22.0);

                // Groups sub-section.
                if sidebar_section(ui, "Groups", &mut self.groups_expanded) {
                    if !self.signed_in {
                        ui.horizontal(|ui| {
                            ui.add_space(16.0);
                            ui.label(RichText::new("Sign in to view groups").size(11.5).color(theme::text_dim()));
                        });
                    } else if self.groups_loading {
                        ui.horizontal(|ui| {
                            ui.add_space(16.0);
                            ui.spinner();
                            ui.label(RichText::new("Loading groups...").size(11.5).color(theme::text_dim()));
                        });
                    } else if let Some(Ok(groups)) = self.groups.clone() {
                        let visible_groups: Vec<(u64, String)> = groups
                            .into_iter()
                            .filter(|(id, _)| !self.persist.hidden_groups.contains(id))
                            .collect();
                        if visible_groups.is_empty() {
                            ui.horizontal(|ui| {
                                ui.add_space(16.0);
                                ui.label(RichText::new("No groups").size(11.5).color(theme::text_dim()));
                            });
                        }
                        for (gid, gname) in visible_groups {
                            let root = format!("group:{gid}");
                            let gcount = self.inventories.get(&root).filter(|c| c.loaded).map(|c| c.items.len());
                            let active = matches!(self.persist.scope, Scope::Group { group_id, folder: None } if group_id == gid);
                            let resp = sidebar_item(ui, "users", &gname, active, gcount, 16.0);
                            if resp.clicked() {
                                self.navigate(Scope::Group { group_id: gid, folder: None });
                            }
                            resp.context_menu(|ui| {
                                if ui.button("New Folder...").clicked() {
                                    self.folder_dialog = Some(FolderDialog::Create {
                                        root: root.clone(),
                                        parent: None,
                                        name: "New Folder".into(),
                                    });
                                    ui.close();
                                }
                                if ui.button("Hide Group").clicked() {
                                    self.persist.hidden_groups.insert(gid);
                                    if matches!(self.persist.scope, Scope::Group { group_id, .. } if group_id == gid) {
                                        self.navigate(Scope::MyInventory { folder: None });
                                    }
                                    self.mark_dirty();
                                    ui.close();
                                }
                            });
                            self.draw_sidebar_folders(ui, &root, Some(gid), None, 28.0);
                        }
                        if !self.persist.hidden_groups.is_empty() {
                            ui.horizontal(|ui| {
                                ui.add_space(16.0);
                                if ui.link(RichText::new(format!("Show {} hidden group(s)", self.persist.hidden_groups.len())).size(11.0).color(LINK)).clicked() {
                                    self.persist.hidden_groups.clear();
                                    self.mark_dirty();
                                }
                            });
                        }
                    } else if let Some(Err(_)) = &self.groups {
                        ui.horizontal(|ui| {
                            ui.add_space(16.0);
                            if ui.link(RichText::new("Retry loading groups").size(11.5).color(LINK)).clicked() {
                                self.fetch_groups();
                            }
                        });
                    }
                }
            }

            ui.add_space(6.0);

            // --- RECENT ---
            if sidebar_section(ui, "RECENT", &mut self.recent_expanded) {
                if sidebar_item(
                    ui,
                    "clock",
                    "Uploads",
                    matches!(self.persist.scope, Scope::RecentUploads),
                    Some(self.persist.recent_uploads.len()),
                    10.0,
                )
                .clicked()
                {
                    self.navigate(Scope::RecentUploads);
                }
            }
        });
    }

    fn draw_sidebar_folders(&mut self, ui: &mut egui::Ui, root: &str, group_id: Option<u64>, parent: Option<&str>, indent: f32) {
        let children = self.child_folders(root, parent);
        for f in children {
            let active = match &self.persist.scope {
                Scope::MyInventory { folder } if group_id.is_none() => folder.as_deref() == Some(f.id.as_str()),
                Scope::Group { group_id: g, folder } if group_id == Some(*g) => folder.as_deref() == Some(f.id.as_str()),
                _ => false,
            };
            let resp = sidebar_item(ui, "folder", &f.name, active, Some(f.asset_ids.len()), indent);
            // Drop target for dragging an asset into this folder.
            if resp.dnd_hover_payload::<FolderAssetDrag>().is_some() {
                ui.painter().rect_stroke(resp.rect, 4.0, Stroke::new(1.5, theme::select()), StrokeKind::Inside);
            }
            if let Some(drag) = resp.dnd_release_payload::<FolderAssetDrag>() {
                self.add_asset_to_folder(drag.0, &f.id);
            }
            if resp.clicked() {
                let target = match group_id {
                    Some(gid) => Scope::Group { group_id: gid, folder: Some(f.id.clone()) },
                    None => Scope::MyInventory { folder: Some(f.id.clone()) },
                };
                self.navigate(target);
            }
            resp.context_menu(|ui| {
                if ui.button("New Subfolder...").clicked() {
                    self.folder_dialog = Some(FolderDialog::Create {
                        root: root.to_string(),
                        parent: Some(f.id.clone()),
                        name: "New Folder".into(),
                    });
                    ui.close();
                }
                if ui.button("Rename...").clicked() {
                    self.folder_dialog = Some(FolderDialog::Rename {
                        folder_id: f.id.clone(),
                        name: f.name.clone(),
                    });
                    ui.close();
                }
                if ui.button(RichText::new("Delete Folder").color(theme::error())).clicked() {
                    self.delete_folder(&f.id);
                    ui.close();
                }
            });
            self.draw_sidebar_folders(ui, root, group_id, Some(&f.id), indent + 12.0);
        }
    }

    // ------------------------------------------------------------------ main content

    fn draw_main(&mut self, ui: &mut egui::Ui, rect: Rect, visible: &[AssetEntry], dctx: &DrawCtx<'_>) {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));

        // Scope-specific banners / signed-out / empty states.
        match &self.persist.scope {
            Scope::Places => {
                if dctx.universe_id.is_none() {
                    draw_empty_state(
                        &mut child,
                        "map-pin",
                        "Local Place",
                        "Save or publish this place to Roblox to view and manage all places in your experience.",
                        Some(("Save to Roblox", Action::SaveToRoblox)),
                        &mut self.actions,
                    );
                    return;
                }
                if !self.signed_in {
                    draw_empty_state(
                        &mut child,
                        "user-off",
                        "Signed Out",
                        "Sign in to your Roblox account to view experience places.",
                        Some(("Sign In", Action::OpenAccount)),
                        &mut self.actions,
                    );
                    return;
                }
                if self.places.loading && self.places.places.is_empty() {
                    draw_loading_state(&mut child, "Loading places...");
                    return;
                }
                if let Some(err) = self.places.error.clone() {
                    let mut retry = false;
                    draw_error_state(&mut child, &err, || retry = true);
                    if retry {
                        if let Some(u) = dctx.universe_id {
                            self.ensure_places(u, true);
                        }
                    }
                    return;
                }
            }
            Scope::MyInventory { .. } | Scope::Group { .. } => {
                if !self.signed_in {
                    draw_empty_state(
                        &mut child,
                        "user-off",
                        "Sign In to Browse Inventory",
                        "Sign in to access your Roblox inventory, creations, and group assets.",
                        Some(("Sign In", Action::OpenAccount)),
                        &mut self.actions,
                    );
                    return;
                }
                if let Some(root) = self.persist.scope.folder_root() {
                    if let Some(cache) = self.inventories.get(&root) {
                        if cache.loading && cache.items.is_empty() {
                            draw_loading_state(&mut child, "Loading assets...");
                            return;
                        }
                        if let Some(err) = &cache.error {
                            if cache.items.is_empty() {
                                let msg = err.describe();
                                let mut retry = false;
                                draw_error_state(&mut child, &msg, || retry = true);
                                if retry {
                                    self.refresh_current(dctx.universe_id);
                                }
                                return;
                            }
                        }
                    }
                }
            }
            Scope::Local => return,
            Scope::Experience => {
                if visible.is_empty() && self.query.is_empty() && self.active_filter_count() == 0 {
                    if self.is_experience_scanning() {
                        draw_loading_state(&mut child, "Scanning assets in place...");
                    } else {
                        draw_empty_state(
                            &mut child,
                            "box",
                            "No Assets Referenced in Place",
                            "Meshes, images, sounds, animations, and packages used by instances in this place will appear here automatically.",
                            Some(("Import Assets", Action::OpenImportDialog)),
                            &mut self.actions,
                        );
                    }
                    return;
                }
            }
            Scope::RecentUploads => {
                if visible.is_empty() && self.query.is_empty() {
                    draw_empty_state(
                        &mut child,
                        "upload",
                        "No Recent Uploads",
                        "Files you upload via Import will appear here for quick insertion.",
                        Some(("Import Assets", Action::OpenImportDialog)),
                        &mut self.actions,
                    );
                    return;
                }
            }
        }

        let subfolders: Vec<Folder> = if let Some(root) = self.persist.scope.folder_root() {
            if self.query.trim().is_empty() {
                self.child_folders(&root, self.persist.scope.folder_id())
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

        if visible.is_empty() && subfolders.is_empty() {
            if matches!(self.persist.scope, Scope::Places) && self.query.trim().is_empty() {
                if let Some(u) = dctx.universe_id {
                    let mut add_clicked = false;
                    child.vertical_centered(|ui| {
                        let avail_h = ui.available_height();
                        ui.add_space((avail_h * 0.25).max(16.0));
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::hover());
                        icon(ui.painter(), ir, "map-pin", theme::text_dim());
                        ui.add_space(6.0);
                        ui.label(RichText::new("No Places Found").font(bold(13.5)));
                        ui.add_space(3.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new("Add a new sub-place to this experience to manage multiple places.")
                                    .size(12.0)
                                    .color(theme::text_dim()),
                            )
                            .wrap(),
                        );
                        ui.add_space(10.0);
                        if primary_btn(ui, "Add New Place").clicked() {
                            add_clicked = true;
                        }
                    });
                    if add_clicked {
                        self.open_create_place_dialog(u);
                    }
                    return;
                }
            }
            draw_empty_state(
                &mut child,
                "search",
                "No Matching Assets",
                "Try clearing your search or adjusting the active asset type filters.",
                None,
                &mut self.actions,
            );
            return;
        }

        // Background context menu (Add New Place / New Folder / Import / Refresh).
        let bg_resp = child.interact(rect, child.id().with("am_bg_ctx"), Sense::click());
        if bg_resp.clicked() {
            self.clear_selected();
            self.anchor = None;
        }
        bg_resp.context_menu(|ui| {
            if matches!(self.persist.scope, Scope::Places) {
                if let Some(u) = dctx.universe_id {
                    if self.signed_in && ui.button("Add New Place...").clicked() {
                        self.open_create_place_dialog(u);
                        ui.close();
                    }
                }
                if ui.button("Refresh").clicked() {
                    self.refresh_current(dctx.universe_id);
                    ui.close();
                }
                return;
            }
            if let Some(root) = self.persist.scope.folder_root() {
                if ui.button("New Folder...").clicked() {
                    self.folder_dialog = Some(FolderDialog::Create {
                        root,
                        parent: self.persist.scope.folder_id().map(str::to_string),
                        name: "New Folder".into(),
                    });
                    ui.close();
                }
            }
            if self.signed_in && dctx.universe_id.is_some() && ui.button("Review Asset Permissions...").clicked() {
                self.actions.push(Action::ReviewPermissions);
                ui.close();
            }
            if ui.button("Re-upload Animations...").clicked() {
                self.actions.push(Action::ReuploadAnimations);
                ui.close();
            }
            if ui.button("Import Assets...").clicked() {
                self.actions.push(Action::OpenImportDialog);
                ui.close();
            }
            if ui.button("Refresh").clicked() {
                self.refresh_current(dctx.universe_id);
                ui.close();
            }
        });

        // Quick action strip in "In Experience" so Desktop, Web, and Mobile users
        // can launch animation re-uploading without needing a right-click menu.
        if matches!(self.persist.scope, Scope::Experience) {
            let anim_count = self.experience_anim_count;
            egui::Frame::new()
                .fill(theme::panel_dark())
                .inner_margin(egui::Margin::symmetric(8, 5))
                .stroke(Stroke::new(1.0, theme::divider()))
                .show(&mut child, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .button(RichText::new("Re-upload Animations…").size(11.5))
                                .on_hover_text(
                                    "Download accessible animations and re-upload them under your account or group",
                                )
                                .clicked()
                            {
                                self.actions.push(Action::ReuploadAnimations);
                            }
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                let summary = if anim_count == 0 {
                                    "Animations in scripts or instances".to_string()
                                } else if anim_count == 1 {
                                    "1 animation in place".to_string()
                                } else {
                                    format!("{anim_count} animations in place")
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(summary).size(11.5).color(theme::text_dim()),
                                    )
                                    .truncate(),
                                );
                            });
                        });
                    });
                });
        }

        match self.persist.view {
            ViewMode::Grid => self.draw_grid(&mut child, &subfolders, visible, dctx.universe_id),
            ViewMode::List => self.draw_list(&mut child, &subfolders, visible, dctx.universe_id),
        }
    }

    // ------------------------------------------------------------------ grid view

    fn draw_grid(&mut self, ui: &mut egui::Ui, subfolders: &[Folder], visible: &[AssetEntry], universe_id: Option<u64>) {
        let pad = 8.0;
        let gap = 8.0;
        let tile_w = self.persist.tile_size.clamp(72.0, 180.0);
        let tile_h = tile_w + 42.0;

        // Only the rows on screen are drawn (a group with 8290 experiences
        // assets drew every tile each frame: 18 fps).
        let mobile = cfg!(target_os = "android") || rustudio_core::rustudio_settings::mobile_ui();
        egui::ScrollArea::vertical()
            .id_salt("am_grid_scroll")
            .scroll_source(egui::scroll_area::ScrollSource {
                scroll_bar: true,
                drag: if mobile {
                    egui::scroll_area::DragScroll::Always
                } else {
                    egui::scroll_area::DragScroll::OnTouch
                },
                mouse_wheel: true,
            })
            .show_viewport(ui, |ui, viewport| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.add_space(pad);
            let avail_w = (ui.available_width() - pad * 2.0).max(tile_w);
            let cols = (((avail_w + gap) / (tile_w + gap)).floor() as usize).max(1);
            let actual_w = ((avail_w - gap * (cols as f32 - 1.0)) / cols as f32).min(tile_w + 24.0);

            let total_items = subfolders.len() + visible.len();
            let rows = total_items.div_ceil(cols);
            let row_h = tile_h + gap;
            let first = (((viewport.min.y - pad) / row_h).floor().max(0.0) as usize).min(rows);
            let last = ((((viewport.max.y - pad) / row_h).ceil().max(0.0) as usize) + 1).min(rows).max(first);
            ui.add_space(first as f32 * row_h);
            for row in first..last {
                ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), tile_h), egui::Layout::left_to_right(egui::Align::Min), |ui| {
                    ui.add_space(pad);
                    ui.spacing_mut().item_spacing.x = gap;
                    for col in 0..cols {
                        let idx = row * cols + col;
                        if idx < subfolders.len() {
                            self.draw_folder_card(ui, &subfolders[idx], Vec2::new(actual_w, tile_h));
                        } else if let Some(a) = visible.get(idx - subfolders.len()) {
                            self.draw_asset_card(ui, a, visible, Vec2::new(actual_w, tile_h), universe_id);
                        } else {
                            break;
                        }
                    }
                });
                ui.add_space(gap);
            }
            ui.add_space((rows - last) as f32 * row_h);

            self.draw_load_more_footer(ui);
            ui.add_space(pad);
        });
    }

    fn draw_folder_card(&mut self, ui: &mut egui::Ui, folder: &Folder, size: Vec2) {
        let (r, resp) = ui.allocate_exact_size(size, Sense::click());
        let dnd_hover = resp.dnd_hover_payload::<FolderAssetDrag>().is_some();
        let bg = if dnd_hover {
            theme::select_bg()
        } else if resp.hovered() {
            tile_hover()
        } else {
            tile()
        };
        ui.painter().rect_filled(r, 6.0, bg);
        if dnd_hover {
            ui.painter().rect_stroke(r, 6.0, Stroke::new(1.5, theme::select()), StrokeKind::Inside);
        }

        let thumb_h = size.x;
        let thumb_r = Rect::from_min_size(r.min + Vec2::splat(4.0), Vec2::new(size.x - 8.0, thumb_h - 8.0));
        ui.painter().rect_filled(thumb_r, 4.0, theme::panel_dark());
        icon(ui.painter(), Rect::from_center_size(thumb_r.center(), Vec2::splat(thumb_r.width() * 0.48)), "folder-filled", FOLDER_GOLD);

        let text_r = Rect::from_min_max(Pos2::new(r.min.x + 6.0, r.min.y + thumb_h), r.max - Vec2::new(6.0, 4.0));
        ui.painter().with_clip_rect(text_r).text(
            Pos2::new(text_r.min.x, text_r.min.y + 2.0),
            Align2::LEFT_TOP,
            &folder.name,
            medium(12.0),
            theme::text(),
        );
        ui.painter().with_clip_rect(text_r).text(
            Pos2::new(text_r.min.x, text_r.min.y + 18.0),
            Align2::LEFT_TOP,
            format!("{} items", folder.asset_ids.len()),
            FontId::proportional(10.5),
            theme::text_dim(),
        );

        if let Some(drag) = resp.dnd_release_payload::<FolderAssetDrag>() {
            self.add_asset_to_folder(drag.0, &folder.id);
        }
        if resp.double_clicked() {
            let next = self.persist.scope.with_folder(Some(folder.id.clone()));
            self.navigate(next);
        }
        resp.context_menu(|ui| {
            if ui.button("Open").clicked() {
                let next = self.persist.scope.with_folder(Some(folder.id.clone()));
                self.navigate(next);
                ui.close();
            }
            if ui.button("Rename...").clicked() {
                self.folder_dialog = Some(FolderDialog::Rename {
                    folder_id: folder.id.clone(),
                    name: folder.name.clone(),
                });
                ui.close();
            }
            if ui.button(RichText::new("Delete").color(theme::error())).clicked() {
                self.delete_folder(&folder.id);
                ui.close();
            }
        });
    }

    fn draw_asset_card(&mut self, ui: &mut egui::Ui, entry: &AssetEntry, visible: &[AssetEntry], size: Vec2, universe_id: Option<u64>) {
        let selected = self.is_selected(entry.id);
        let mobile = cfg!(target_os = "android") || rustudio_core::rustudio_settings::mobile_ui();
        let (r, resp) = ui.allocate_exact_size(
            size,
            if mobile { Sense::click() } else { Sense::click_and_drag() },
        );
        let bg = if selected {
            theme::select_bg()
        } else if resp.hovered() {
            tile_hover()
        } else {
            tile()
        };
        ui.painter().rect_filled(r, 6.0, bg);
        if selected {
            ui.painter().rect_stroke(r, 6.0, Stroke::new(1.5, theme::select()), StrokeKind::Inside);
        }

        let thumb_h = size.x;
        let thumb_r = Rect::from_min_size(r.min + Vec2::splat(4.0), Vec2::new(size.x - 8.0, thumb_h - 8.0));
        ui.painter().rect_filled(thumb_r, 4.0, theme::panel_dark());

        // Thumbnail image (async from Roblox thumbnails API).
        match self.thumbs.get(entry.id, 150) {
            Thumb::Ready(tex) => {
                ui.painter().image(
                    tex.id(),
                    thumb_r,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            _ => {
                icon(
                    ui.painter(),
                    Rect::from_center_size(thumb_r.center(), Vec2::splat(thumb_r.width() * 0.42)),
                    entry.kind.icon(),
                    kind_color(entry.kind),
                );
            }
        }

        // Bottom-left type badge pill.
        let badge_r = Rect::from_min_size(Pos2::new(thumb_r.min.x + 4.0, thumb_r.max.y - 20.0), Vec2::splat(16.0));
        ui.painter().rect_filled(badge_r, 3.0, Color32::from_rgba_unmultiplied(20, 22, 27, 210));
        icon(ui.painter(), badge_r.shrink(2.0), entry.kind.icon(), kind_color(entry.kind));

        // Start Place pill badge.
        if entry.is_start_place {
            let sp_r = Rect::from_min_size(thumb_r.min + Vec2::new(4.0, 4.0), Vec2::new(40.0, 16.0));
            ui.painter().rect_filled(sp_r, 3.0, theme::accent());
            ui.painter().text(sp_r.center(), Align2::CENTER_CENTER, "Start", bold(10.0), theme::text_on(theme::accent()));
        }

        // Audio hover Play/Stop button.
        let mut clicked_audio = false;
        if entry.kind == AssetKind::Audio && (resp.hovered() || self.playing_audio == Some(entry.id)) {
            let playing = self.playing_audio == Some(entry.id);
            let btn_r = Rect::from_min_size(Pos2::new(thumb_r.max.x - 24.0, thumb_r.max.y - 24.0), Vec2::splat(20.0));
            let bresp = ui.interact(btn_r, ui.id().with(("am_aud", entry.id)), Sense::click());
            ui.painter().circle_filled(btn_r.center(), 10.0, if playing { theme::accent() } else { Color32::from_rgba_unmultiplied(20, 22, 27, 220) });
            icon(
                ui.painter(),
                btn_r.shrink(4.0),
                if playing { "player-stop-filled" } else { "player-play-filled" },
                Color32::WHITE,
            );
            if bresp.clicked() {
                clicked_audio = true;
                if playing {
                    self.actions.push(Action::StopAudio);
                } else {
                    self.actions.push(Action::PreviewAudio(entry.id));
                }
            }
        }

        // Asset name + subtle type/usage subtitle.
        let text_r = Rect::from_min_max(Pos2::new(r.min.x + 6.0, r.min.y + thumb_h), r.max - Vec2::new(6.0, 4.0));
        ui.painter().with_clip_rect(text_r).text(
            Pos2::new(text_r.min.x, text_r.min.y + 2.0),
            Align2::LEFT_TOP,
            &entry.name,
            FontId::proportional(11.5),
            if selected { Color32::WHITE } else { theme::text() },
        );
        let sub = if !entry.usages.is_empty() {
            format!("{} • {}x", entry.kind.label(), entry.usages.len())
        } else if !entry.creator_name.is_empty() {
            entry.creator_name.clone()
        } else {
            entry.kind.label().to_string()
        };
        ui.painter().with_clip_rect(text_r).text(
            Pos2::new(text_r.min.x, text_r.min.y + 18.0),
            Align2::LEFT_TOP,
            sub,
            FontId::proportional(10.0),
            theme::text_dim(),
        );

        // Selection, double-click, drag-and-drop.
        if !clicked_audio && resp.clicked() {
            self.handle_select(ui, entry.id, visible);
        }
        if !clicked_audio && resp.double_clicked() {
            if entry.kind == AssetKind::Place {
                self.actions.push(Action::OpenPlace(entry.id));
            } else {
                self.actions.push(Action::Insert { entry: entry.clone(), into_selection: false });
            }
        }
        if resp.drag_started() && entry.kind != AssetKind::Place {
            if ui.input(|i| i.modifiers.alt) {
                egui::DragAndDrop::set_payload(ui.ctx(), FolderAssetDrag(entry.id));
            } else {
                self.actions.push(Action::RegisterDragAsset(entry.clone()));
                egui::DragAndDrop::set_payload(ui.ctx(), ToolboxDrag(entry.id));
            }
        }

        self.attach_asset_context_menu(&resp, entry, universe_id);
    }

    // ------------------------------------------------------------------ list view

    fn draw_list(&mut self, ui: &mut egui::Ui, subfolders: &[Folder], visible: &[AssetEntry], universe_id: Option<u64>) {
        // Sticky column header.
        let hdr_h = 26.0;
        let (hdr_r, hdr_resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), hdr_h), Sense::click());
        ui.painter().rect_filled(hdr_r, 0.0, theme::panel_dark());
        ui.painter().line_segment(
            [Pos2::new(hdr_r.min.x, hdr_r.max.y), Pos2::new(hdr_r.max.x, hdr_r.max.y)],
            Stroke::new(1.0, theme::divider()),
        );

        let cols = self.persist.columns.clone();
        let show_usages = cols.usages && matches!(self.persist.scope, Scope::Experience);
        let w = hdr_r.width();
        let mut right_used = 0.0;
        let w_usages = if show_usages { 72.0 } else { 0.0 };
        let w_mod = if cols.modified { 92.0 } else { 0.0 };
        let w_creator = if cols.creator { 120.0 } else { 0.0 };
        let w_id = if cols.id { 96.0 } else { 0.0 };
        let w_type = if cols.asset_type { 84.0 } else { 0.0 };
        right_used += w_usages + w_mod + w_creator + w_id + w_type;
        let w_name = (w - right_used).max(140.0);

        let mut x = hdr_r.min.x;
        let mut draw_hdr = |label: &str, width: f32, sort: Option<SortBy>| {
            if width <= 0.0 {
                return;
            }
            let r = Rect::from_min_size(Pos2::new(x, hdr_r.min.y), Vec2::new(width, hdr_h));
            let resp = ui.interact(r, ui.id().with(("am_col", label)), Sense::click());
            let arrow = match sort {
                Some(s) if self.persist.sort_by == s => match self.persist.sort_dir {
                    SortDir::Asc => " ▲",
                    SortDir::Desc => " ▼",
                },
                _ => "",
            };
            ui.painter().with_clip_rect(r.shrink2(Vec2::new(6.0, 0.0))).text(
                Pos2::new(r.min.x + 8.0, r.center().y),
                Align2::LEFT_CENTER,
                format!("{label}{arrow}"),
                medium(11.5),
                if resp.hovered() { theme::text() } else { theme::text_dim() },
            );
            if let Some(s) = sort {
                if resp.clicked() {
                    if self.persist.sort_by == s {
                        self.persist.sort_dir = self.persist.sort_dir.flip();
                    } else {
                        self.persist.sort_by = s;
                        self.persist.sort_dir = SortDir::Asc;
                    }
                    self.mark_dirty();
                }
            }
            x += width;
        };

        draw_hdr("Name", w_name, Some(SortBy::Name));
        draw_hdr("Type", w_type, Some(SortBy::AssetType));
        draw_hdr("Asset ID", w_id, Some(SortBy::Id));
        draw_hdr("Creator", w_creator, Some(SortBy::Creator));
        draw_hdr("Modified", w_mod, Some(SortBy::Modified));
        draw_hdr("Usages", w_usages, None);

        // Right-click header to toggle columns.
        hdr_resp.context_menu(|ui| {
            ui.label(RichText::new("Columns").font(bold(11.5)).color(theme::text_dim()));
            ui.separator();
            if ui.checkbox(&mut self.persist.columns.asset_type, "Type").changed() { self.mark_dirty(); }
            if ui.checkbox(&mut self.persist.columns.id, "Asset ID").changed() { self.mark_dirty(); }
            if ui.checkbox(&mut self.persist.columns.creator, "Creator").changed() { self.mark_dirty(); }
            if ui.checkbox(&mut self.persist.columns.modified, "Modified").changed() { self.mark_dirty(); }
            if ui.checkbox(&mut self.persist.columns.usages, "Usages (In Experience)").changed() { self.mark_dirty(); }
        });

        let row_h = 28.0;
        let mobile = cfg!(target_os = "android") || rustudio_core::rustudio_settings::mobile_ui();
        egui::ScrollArea::vertical()
            .id_salt("am_list_scroll")
            .scroll_source(egui::scroll_area::ScrollSource {
                scroll_bar: true,
                drag: if mobile {
                    egui::scroll_area::DragScroll::Always
                } else {
                    egui::scroll_area::DragScroll::OnTouch
                },
                mouse_wheel: true,
            })
            .show_viewport(ui, |ui, viewport| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let mut row_idx = 0usize;

            for f in subfolders {
                let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), Sense::click());
                let bg = if resp.hovered() { tile_hover() } else if row_idx % 2 == 1 { row_alt() } else { theme::panel() };
                ui.painter().rect_filled(r, 0.0, bg);
                icon(ui.painter(), Rect::from_min_size(r.min + Vec2::new(8.0, 6.0), Vec2::splat(16.0)), "folder-filled", FOLDER_GOLD);
                ui.painter().text(Pos2::new(r.min.x + 30.0, r.center().y), Align2::LEFT_CENTER, &f.name, medium(12.0), theme::text());
                if w_type > 0.0 {
                    ui.painter().text(Pos2::new(r.min.x + w_name + 8.0, r.center().y), Align2::LEFT_CENTER, "Folder", FontId::proportional(11.5), theme::text_dim());
                }
                if resp.double_clicked() {
                    let next = self.persist.scope.with_folder(Some(f.id.clone()));
                    self.navigate(next);
                }
                row_idx += 1;
            }

            // Only the rows on screen are drawn (see draw_grid).
            let start = subfolders.len() as f32 * row_h;
            let n = visible.len();
            let first = (((viewport.min.y - start) / row_h).floor().max(0.0) as usize).min(n);
            let last = ((((viewport.max.y - start) / row_h).ceil().max(0.0) as usize) + 1).min(n).max(first);
            ui.add_space(first as f32 * row_h);
            row_idx += first;
            for entry in &visible[first..last] {
                let selected = self.is_selected(entry.id);
                let (r, resp) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), row_h),
                    if mobile { Sense::click() } else { Sense::click_and_drag() },
                );
                let bg = if selected {
                    theme::select_bg()
                } else if resp.hovered() {
                    tile_hover()
                } else if row_idx % 2 == 1 {
                    row_alt()
                } else {
                    theme::panel()
                };
                ui.painter().rect_filled(r, 0.0, bg);

                let icon_r = Rect::from_min_size(r.min + Vec2::new(8.0, 4.0), Vec2::splat(20.0));
                match self.thumbs.get(entry.id, 150) {
                    Thumb::Ready(tex) => {
                        ui.painter().image(tex.id(), icon_r, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                    }
                    _ => {
                        icon(ui.painter(), icon_r.shrink(2.0), entry.kind.icon(), kind_color(entry.kind));
                    }
                }

                let mut cx = r.min.x;
                let name_clip = Rect::from_min_size(Pos2::new(cx + 34.0, r.min.y), Vec2::new((w_name - 38.0).max(40.0), row_h));
                ui.painter().with_clip_rect(name_clip).text(
                    Pos2::new(cx + 34.0, r.center().y),
                    Align2::LEFT_CENTER,
                    if entry.is_start_place { format!("{}  [Start]", entry.name) } else { entry.name.clone() },
                    FontId::proportional(12.0),
                    if selected { Color32::WHITE } else { theme::text() },
                );
                cx += w_name;

                if w_type > 0.0 {
                    ui.painter().text(Pos2::new(cx + 8.0, r.center().y), Align2::LEFT_CENTER, entry.kind.label(), FontId::proportional(11.5), kind_color(entry.kind));
                    cx += w_type;
                }
                if w_id > 0.0 {
                    ui.painter().text(Pos2::new(cx + 8.0, r.center().y), Align2::LEFT_CENTER, entry.id.to_string(), FontId::monospace(11.0), theme::text_dim());
                    cx += w_id;
                }
                if w_creator > 0.0 {
                    let clip = Rect::from_min_size(Pos2::new(cx + 8.0, r.min.y), Vec2::new((w_creator - 12.0).max(20.0), row_h));
                    ui.painter().with_clip_rect(clip).text(Pos2::new(cx + 8.0, r.center().y), Align2::LEFT_CENTER, &entry.creator_name, FontId::proportional(11.5), theme::text_dim());
                    cx += w_creator;
                }
                if w_mod > 0.0 {
                    ui.painter().text(Pos2::new(cx + 8.0, r.center().y), Align2::LEFT_CENTER, format_short_date(&entry.updated), FontId::proportional(11.0), theme::text_dim());
                    cx += w_mod;
                }
                if w_usages > 0.0 {
                    ui.painter().text(Pos2::new(cx + 8.0, r.center().y), Align2::LEFT_CENTER, format!("{}", entry.usages.len()), FontId::proportional(11.5), theme::text_dim());
                }

                if resp.clicked() {
                    self.handle_select(ui, entry.id, visible);
                }
                if resp.double_clicked() {
                    if entry.kind == AssetKind::Place {
                        self.actions.push(Action::OpenPlace(entry.id));
                    } else {
                        self.actions.push(Action::Insert { entry: entry.clone(), into_selection: false });
                    }
                }
                if resp.drag_started() && entry.kind != AssetKind::Place {
                    self.actions.push(Action::RegisterDragAsset(entry.clone()));
                    egui::DragAndDrop::set_payload(ui.ctx(), ToolboxDrag(entry.id));
                }
                self.attach_asset_context_menu(&resp, entry, universe_id);
                row_idx += 1;
            }
            ui.add_space((n - last) as f32 * row_h);

            self.draw_load_more_footer(ui);
        });
    }

    fn draw_load_more_footer(&mut self, ui: &mut egui::Ui) {
        let Some(root) = self.persist.scope.folder_root() else { return };
        let Some(cache) = self.inventories.get(&root) else { return };
        if cache.loading {
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.spinner();
                ui.label(RichText::new("Loading more assets...").size(11.5).color(theme::text_dim()));
            });
        } else if cache.has_more {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                if ui.button("Load More").clicked() {
                    let gid = match self.persist.scope {
                        Scope::Group { group_id, .. } => Some(group_id),
                        _ => None,
                    };
                    self.load_more_inventory(&root, gid);
                }
            });
        }
    }

    // ------------------------------------------------------------------ details drawer

    fn draw_details(&mut self, ui: &mut egui::Ui, rect: Rect, visible: &[AssetEntry], dctx: &DrawCtx<'_>) {
        ui.painter().rect_filled(rect, 0.0, theme::panel_dark());
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(10.0)));

        child.horizontal(|ui| {
            ui.label(RichText::new("Asset Details").font(bold(12.5)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_btn(ui, "x", 20.0, false, true, "Close Details").clicked() {
                    self.persist.details_open = false;
                    self.mark_dirty();
                }
            });
        });
        child.separator();

        if self.persist.scope == Scope::Local {
            self.draw_local_details(&mut child, dctx);
            return;
        }
        let sel_id = self.selected.last().copied();
        let owned_fallback;
        let entry: Option<&AssetEntry> = match sel_id {
            Some(id) => match visible.iter().find(|a| a.id == id) {
                Some(found) => Some(found),
                None => {
                    owned_fallback = self.find_entry(id);
                    owned_fallback.as_ref()
                }
            },
            None => None,
        };

        let Some(entry) = entry else {
            child.add_space(24.0);
            child.vertical_centered(|ui| {
                ui.label(RichText::new("Select an asset to view its details.").size(12.0).color(theme::text_dim()));
            });
            return;
        };

        let mobile = cfg!(target_os = "android") || rustudio_core::rustudio_settings::mobile_ui();
        egui::ScrollArea::vertical()
            .id_salt("am_details_scroll")
            .scroll_source(egui::scroll_area::ScrollSource {
                scroll_bar: true,
                drag: if mobile {
                    egui::scroll_area::DragScroll::Always
                } else {
                    egui::scroll_area::DragScroll::OnTouch
                },
                mouse_wheel: true,
            })
            .show(&mut child, |ui| {
            // Preview image.
            let prev_w = ui.available_width().min(180.0);
            ui.vertical_centered(|ui| {
                let (pr, _) = ui.allocate_exact_size(Vec2::splat(prev_w), Sense::hover());
                ui.painter().rect_filled(pr, 6.0, theme::panel());
                match self.thumbs.get(entry.id, 420) {
                    Thumb::Ready(tex) => {
                        ui.painter().image(tex.id(), pr.shrink(2.0), Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                    }
                    _ => {
                        icon(ui.painter(), Rect::from_center_size(pr.center(), Vec2::splat(52.0)), entry.kind.icon(), kind_color(entry.kind));
                    }
                }
            });

            ui.add_space(8.0);
            ui.label(RichText::new(&entry.name).font(bold(13.5)));
            ui.label(RichText::new(entry.kind.label()).size(11.5).color(kind_color(entry.kind)));
            ui.add_space(8.0);

            // Primary action buttons.
            ui.horizontal(|ui| {
                if entry.kind == AssetKind::Place {
                    if primary_btn(ui, "Open Place").clicked() {
                        self.actions.push(Action::OpenPlace(entry.id));
                    }
                    if let Some(u) = dctx.universe_id {
                        if self.signed_in && ui.button("Rename").clicked() {
                            self.open_rename_place_dialog(u, entry.id, entry.name.clone());
                        }
                    }
                    if ui.button("Copy ID").clicked() {
                        self.actions.push(Action::CopyText(entry.id.to_string(), format!("Copied Place ID {}", entry.id)));
                    }
                } else {
                    if primary_btn(ui, "Insert").clicked() {
                        self.actions.push(Action::Insert { entry: entry.clone(), into_selection: false });
                    }
                    if ui.button("Copy ID").clicked() {
                        self.actions.push(Action::CopyText(format!("rbxassetid://{}", entry.id), format!("Copied rbxassetid://{}", entry.id)));
                    }
                }
            });

            if entry.kind == AssetKind::Audio {
                ui.add_space(4.0);
                let playing = self.playing_audio == Some(entry.id);
                if ui.button(if playing { "⏹ Stop Preview" } else { "▶ Play Audio Preview" }).clicked() {
                    if playing {
                        self.actions.push(Action::StopAudio);
                    } else {
                        self.actions.push(Action::PreviewAudio(entry.id));
                    }
                }
            }

            ui.add_space(10.0);
            ui.separator();

            detail_row(ui, "Asset ID", &entry.id.to_string());
            detail_row(ui, "URI", &format!("rbxassetid://{}", entry.id));
            if !entry.creator_name.is_empty() {
                detail_row(ui, "Creator", &entry.creator_name);
            }
            if !entry.created.is_empty() {
                detail_row(ui, "Created", format_short_date(&entry.created));
            }
            if !entry.updated.is_empty() {
                detail_row(ui, "Updated", format_short_date(&entry.updated));
            }
            if !entry.description.is_empty() {
                ui.add_space(6.0);
                ui.label(RichText::new("Description").size(11.0).color(theme::text_dim()));
                ui.label(RichText::new(&entry.description).size(11.5));
            }

            if !entry.usages.is_empty() {
                ui.add_space(8.0);
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("Usages in Place ({})", entry.usages.len())).font(medium(11.5)));
                    if ui.link(RichText::new("Select all").size(11.0).color(LINK)).clicked() {
                        self.actions.push(Action::SelectInstances(entry.usages.as_ref().clone()));
                    }
                });
                for &r in entry.usages.iter().take(20) {
                    let label = (dctx.instance_name)(r);
                    if ui.selectable_label(false, RichText::new(label).size(11.5)).clicked() {
                        self.actions.push(Action::SelectInstances(vec![r]));
                    }
                }
            }

            ui.add_space(10.0);
            let url = if entry.kind == AssetKind::Place {
                format!("https://www.roblox.com/games/{}", entry.id)
            } else {
                format!("https://create.roblox.com/dashboard/creations/store/{}/configure", entry.id)
            };
            if ui.link(RichText::new("Open on Roblox ↗").size(11.5).color(LINK)).clicked() {
                self.actions.push(Action::OpenUrl(url));
            }
        });
    }

    // ------------------------------------------------------------------ status bar

    fn draw_status_bar(&mut self, ui: &mut egui::Ui, rect: Rect, count: usize) {
        ui.painter().rect_filled(rect, 0.0, theme::panel_dark());
        ui.painter().line_segment(
            [Pos2::new(rect.min.x, rect.min.y), Pos2::new(rect.max.x, rect.min.y)],
            Stroke::new(1.0, theme::divider()),
        );
        let inner = rect.shrink2(Vec2::new(8.0, 2.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::left_to_right(egui::Align::Center)));

        let left_text = if self.selected.is_empty() {
            format!("{count} item{}", if count == 1 { "" } else { "s" })
        } else {
            format!("{} selected of {count} item{}", self.selected.len(), if count == 1 { "" } else { "s" })
        };
        child.label(RichText::new(left_text).size(11.0).color(theme::text_dim()));

        if self.pool.busy.load(std::sync::atomic::Ordering::Relaxed) > 0 {
            child.add_space(8.0);
            child.spinner();
        }

        child.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if self.persist.view == ViewMode::Grid {
                let slider = egui::Slider::new(&mut self.persist.tile_size, 76.0..=164.0)
                    .show_value(false)
                    .trailing_fill(true);
                if ui.add_sized(Vec2::new(84.0, 14.0), slider).on_hover_text("Tile Size").changed() {
                    self.mark_dirty();
                }
                ui.label(RichText::new("Size").size(10.5).color(theme::text_dim()));
            }
        });
    }

    // ------------------------------------------------------------------ context menu & selection

    fn handle_select(&mut self, ui: &egui::Ui, id: u64, visible: &[AssetEntry]) {
        let mods = ui.input(|i| i.modifiers);
        if mods.shift {
            if let Some(anchor) = self.anchor {
                let a = visible.iter().position(|e| e.id == anchor);
                let b = visible.iter().position(|e| e.id == id);
                if let (Some(i0), Some(i1)) = (a, b) {
                    let (lo, hi) = if i0 <= i1 { (i0, i1) } else { (i1, i0) };
                    self.set_selected(visible[lo..=hi].iter().map(|e| e.id).collect());
                    return;
                }
            }
        }
        if mods.ctrl || mods.command {
            self.toggle_selected(id);
            self.anchor = Some(id);
        } else {
            self.set_selected(vec![id]);
            self.anchor = Some(id);
        }
    }

    fn attach_asset_context_menu(&mut self, resp: &egui::Response, entry: &AssetEntry, universe_id: Option<u64>) {
        resp.context_menu(|ui| {
            if entry.kind == AssetKind::Place {
                if ui.button("Open Place").clicked() {
                    self.actions.push(Action::OpenPlace(entry.id));
                    ui.close();
                }
                if let Some(u) = universe_id {
                    if self.signed_in && ui.button("Rename...").clicked() {
                        self.open_rename_place_dialog(u, entry.id, entry.name.clone());
                        ui.close();
                    }
                }
                if ui.button("Copy Place ID").clicked() {
                    self.actions.push(Action::CopyText(entry.id.to_string(), format!("Copied Place ID {}", entry.id)));
                    ui.close();
                }
                if let Some(u) = universe_id {
                    if self.signed_in {
                        ui.separator();
                        if ui.button("Add New Place...").clicked() {
                            self.open_create_place_dialog(u);
                            ui.close();
                        }
                    }
                }
                ui.separator();
                if ui.button("Open on Roblox").clicked() {
                    self.actions.push(Action::OpenUrl(format!("https://www.roblox.com/games/{}", entry.id)));
                    ui.close();
                }
                return;
            }

            if ui.button("Insert").clicked() {
                self.actions.push(Action::Insert { entry: entry.clone(), into_selection: false });
                ui.close();
            }
            if ui.button("Insert Into Selection").clicked() {
                self.actions.push(Action::Insert { entry: entry.clone(), into_selection: true });
                ui.close();
            }
            ui.separator();
            if ui.button("Copy ID (rbxassetid://...)").clicked() {
                self.actions.push(Action::CopyText(
                    format!("rbxassetid://{}", entry.id),
                    format!("Copied rbxassetid://{}", entry.id),
                ));
                ui.close();
            }
            if ui.button("Copy Numeric ID").clicked() {
                self.actions.push(Action::CopyText(entry.id.to_string(), format!("Copied {}", entry.id)));
                ui.close();
            }
            ui.separator();
            if ui.button("View Details").clicked() {
                self.set_selected(vec![entry.id]);
                self.persist.details_open = true;
                self.mark_dirty();
                ui.close();
            }
            if !entry.usages.is_empty() && ui.button(format!("Select Usages ({})", entry.usages.len())).clicked() {
                self.actions.push(Action::SelectInstances(entry.usages.as_ref().clone()));
                ui.close();
            }
            if let Some(root) = self.persist.scope.folder_root() {
                let folders: Vec<Folder> = self.persist.folders.iter().filter(|f| f.root == root).cloned().collect();
                if !folders.is_empty() {
                    ui.menu_button("Add to Folder", |ui| {
                        for f in &folders {
                            if ui.button(&f.name).clicked() {
                                self.add_asset_to_folder(entry.id, &f.id);
                                ui.close();
                            }
                        }
                    });
                }
                if let Some(cur_fid) = self.persist.scope.folder_id().map(str::to_string) {
                    if ui.button("Remove from Folder").clicked() {
                        self.remove_asset_from_folder(entry.id, &cur_fid);
                        ui.close();
                    }
                }
            }
            ui.separator();
            if ui.button("Open on Creator Hub").clicked() {
                self.actions.push(Action::OpenUrl(format!(
                    "https://create.roblox.com/dashboard/creations/store/{}/configure",
                    entry.id
                )));
                ui.close();
            }
        });
    }

    // ------------------------------------------------------------------ modals

    fn draw_folder_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dlg) = self.folder_dialog.take() else { return };
        let title = match &dlg {
            FolderDialog::Create { .. } => "New Folder",
            FolderDialog::Rename { .. } => "Rename Folder",
        };
        let mut open = true;
        let mut commit = false;
        let mut cancelled = false;
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(260.0);
                let name = match &mut dlg {
                    FolderDialog::Create { name, .. } | FolderDialog::Rename { name, .. } => name,
                };
                ui.label("Folder name:");
                let resp = ui.add(egui::TextEdit::singleline(name).desired_width(250.0));
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    commit = true;
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if primary_btn(ui, "Save").clicked() {
                        commit = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancelled = true;
                    }
                });
            });
        if cancelled {
            open = false;
        }
        if commit {
            match dlg {
                FolderDialog::Create { root, parent, name } => {
                    self.create_folder(root, parent, name);
                }
                FolderDialog::Rename { folder_id, name } => {
                    self.rename_folder(&folder_id, name);
                }
            }
        } else if open {
            self.folder_dialog = Some(dlg);
        }
    }

    fn draw_place_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dlg) = self.place_dialog.take() else { return };
        let (title, submit_label, busy_label) = match &dlg {
            PlaceDialog::Create { .. } => ("Add New Place", "Create", "Creating place on Roblox..."),
            PlaceDialog::Rename { .. } => ("Rename Place", "Save", "Renaming place..."),
        };
        let mut open = true;
        let mut commit = false;
        let mut cancelled = false;
        let is_submitting = match &dlg {
            PlaceDialog::Create { submitting, .. } | PlaceDialog::Rename { submitting, .. } => *submitting,
        };
        let mut win = egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO);
        if !is_submitting {
            win = win.open(&mut open);
        }
        win.show(ctx, |ui| {
            ui.set_min_width(290.0);
            let (name, submitting, focus_requested) = match &mut dlg {
                PlaceDialog::Create { name, submitting, focus_requested, .. }
                | PlaceDialog::Rename { name, submitting, focus_requested, .. } => {
                    (name, submitting, focus_requested)
                }
            };
            ui.label("Place name:");
            let mut te = egui::TextEdit::singleline(name)
                .desired_width(280.0)
                .hint_text("e.g. Lobby, Dungeon, Arena");
            if *submitting {
                te = te.interactive(false);
            }
            let resp = ui.add(te);
            if !*focus_requested {
                *focus_requested = true;
                resp.request_focus();
                if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), resp.id) {
                    let len = name.chars().count();
                    state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(len),
                    )));
                    state.store(ui.ctx(), resp.id);
                }
            }
            let can_submit = !*submitting && !name.trim().is_empty();
            if can_submit && resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                commit = true;
            }
            if !*submitting && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                cancelled = true;
            }
            if let PlaceDialog::Create { open_after, submitting, .. } = &mut dlg {
                ui.add_space(6.0);
                ui.add_enabled(!*submitting, egui::Checkbox::new(open_after, "Open new place after creating"));
            }
            let (submitting, error) = match &dlg {
                PlaceDialog::Create { submitting, error, .. }
                | PlaceDialog::Rename { submitting, error, .. } => (*submitting, error.as_deref()),
            };
            if let Some(err) = error {
                ui.add_space(6.0);
                ui.add(egui::Label::new(RichText::new(err).size(11.5).color(theme::error())).wrap());
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if submitting {
                    ui.spinner();
                    ui.label(RichText::new(busy_label).size(11.5).color(theme::text_dim()));
                } else {
                    ui.add_enabled_ui(can_submit, |ui| {
                        if primary_btn(ui, submit_label).clicked() {
                            commit = true;
                        }
                    });
                    if ui.button("Cancel").clicked() {
                        cancelled = true;
                    }
                }
            });
        });

        if cancelled && !is_submitting {
            open = false;
        }
        if commit && !is_submitting {
            match &mut dlg {
                PlaceDialog::Create { universe_id, name, open_after, submitting, error, .. } => {
                    *submitting = true;
                    *error = None;
                    let u = *universe_id;
                    let n = name.clone();
                    let open_now = *open_after;
                    self.place_dialog = Some(dlg);
                    self.submit_create_place(u, n, open_now);
                    return;
                }
                PlaceDialog::Rename { universe_id, place_id, name, submitting, error, .. } => {
                    *submitting = true;
                    *error = None;
                    let u = *universe_id;
                    let p = *place_id;
                    let n = name.clone();
                    self.place_dialog = Some(dlg);
                    self.submit_rename_place(u, p, n);
                    return;
                }
            }
        }
        if open {
            self.place_dialog = Some(dlg);
        }
    }

    fn draw_import_modal(&mut self, ctx: &egui::Context, universe_id: Option<u64>) {
        let Some(mut modal) = self.import_modal.take() else { return };
        let mut open = true;
        let mut close_clicked = false;
        let mut add_files_clicked = false;
        let mut start_upload = false;
        let mut local_imports: Vec<(usize, std::path::PathBuf, Option<Vec<u8>>)> = Vec::new();
        let groups = self.groups.as_ref().and_then(|r| r.as_ref().ok()).cloned().unwrap_or_default();

        let screen = ctx.content_rect();
        let safe = screen.shrink(12.0);
        let def_size = Vec2::new(540.0, 380.0).min(safe.size().max(Vec2::new(280.0, 220.0)));
        let def_pos = egui::pos2(
            (screen.center().x - def_size.x * 0.5).max(safe.min.x),
            (screen.center().y - def_size.y * 0.5).max(safe.min.y),
        );
        egui::Window::new("Asset Manager — Bulk Import")
            .id(egui::Id::new("asset_manager_bulk_import"))
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(true)
            .movable(true)
            .constrain_to(safe)
            .default_size(def_size)
            .default_pos(def_pos)
            .frame(
                egui::Frame::window(&ctx.global_style())
                    .fill(theme::panel())
                    .stroke(egui::Stroke::new(1.0, theme::divider()))
                    .inner_margin(egui::Margin::same(12)),
            )
            .open(&mut open)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Destination:");
                    let cur_label = match modal.target_group {
                        None => "My Inventory".to_string(),
                        Some(gid) => groups
                            .iter()
                            .find(|(id, _)| *id == gid)
                            .map(|(_, n)| n.clone())
                            .unwrap_or_else(|| format!("Group {gid}")),
                    };
                    egui::ComboBox::from_id_salt("am_imp_dest")
                        .selected_text(cur_label)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut modal.target_group, None, "My Inventory");
                            for (gid, gname) in &groups {
                                ui.selectable_value(&mut modal.target_group, Some(*gid), gname);
                            }
                        });
                });
                ui.separator();

                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    for (idx, item) in modal.items.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            let (ir, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                            icon(ui.painter(), ir, item.kind.icon(), kind_color(item.kind));
                            ui.add_enabled(
                                matches!(item.status, ImportStatus::Pending),
                                egui::TextEdit::singleline(&mut item.display_name).desired_width(180.0),
                            );
                            ui.label(RichText::new(item.asset_type).size(11.5).color(theme::text_dim()));
                            ui.label(RichText::new(format_bytes(item.size_bytes)).size(11.0).color(theme::text_dim()));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| match &item.status {
                                ImportStatus::Pending => {
                                    ui.label(RichText::new("Ready").size(11.0).color(theme::text_dim()));
                                }
                                ImportStatus::Uploading => {
                                    ui.spinner();
                                    ui.label(RichText::new("Uploading...").size(11.0).color(LINK));
                                }
                                ImportStatus::Done(id) => {
                                    ui.label(RichText::new(format!("✔ {id}")).size(11.0).color(GOOD));
                                }
                                ImportStatus::LocalImported => {
                                    ui.label(RichText::new("✔ Inserted locally").size(11.0).color(GOOD));
                                }
                                ImportStatus::Failed(e) => {
                                    ui.label(RichText::new("Failed").size(11.0).color(theme::error())).on_hover_text(e);
                                }
                            });
                        });
                        if !item.missing_companions.is_empty()
                            && matches!(item.status, ImportStatus::Pending | ImportStatus::Failed(_))
                        {
                            ui.indent(ui.id().with(("missing_comp", idx)), |ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "Missing companion file(s): {} — click \"Add Files…\" to select them, or import a .zip / .glb",
                                        item.missing_companions.join(", ")
                                    ))
                                    .size(11.0)
                                    .color(theme::warn()),
                                );
                            });
                        }
                    }
                });

                ui.separator();
                ui.horizontal(|ui| {
                    let has_uploadable = modal.items.iter().any(|i| {
                        matches!(i.status, ImportStatus::Pending) && i.mime != "application/zip"
                    });
                    if self.signed_in {
                        ui.add_enabled_ui(has_uploadable && !modal.uploading, |ui| {
                            if primary_btn(ui, "Upload to Roblox").clicked() {
                                start_upload = true;
                            }
                        });
                    } else {
                        ui.label(RichText::new("Sign in to upload to Roblox.").size(11.5).color(theme::warn()));
                        if ui.button("Sign In").clicked() {
                            self.actions.push(Action::OpenAccount);
                        }
                    }
                    let is_local_importable = |p: &std::path::Path| {
                        p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(rustudio_core::asset_import::is_supported_import_ext)
                    };
                    let is_local_ready = |i: &super::ImportItem| {
                        matches!(i.status, ImportStatus::Pending | ImportStatus::Failed(_))
                            && is_local_importable(&i.path)
                    };
                    let has_local_items = modal.items.iter().any(is_local_ready);
                    if has_local_items && ui.button("Insert Locally").clicked() {
                        for (idx, item) in modal.items.iter().enumerate() {
                            if is_local_ready(item) {
                                local_imports.push((idx, item.path.clone(), item.bytes.clone()));
                            }
                        }
                    }
                    if !modal.uploading && ui.button("Add Files…").clicked() {
                        add_files_clicked = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Close").clicked() {
                            close_clicked = true;
                        }
                    });
                });
            });

        if close_clicked {
            open = false;
        }
        if add_files_clicked {
            self.actions.push(Action::OpenImportDialog);
        }

        for (index, path, bytes) in local_imports {
            self.actions.push(Action::ImportLocalModel { index, path, bytes });
        }

        if start_upload {
            if universe_id.is_some() {
                self.log.push((false, "Upload does not change experience access. After insertion, use Review Asset Permissions in the Asset Manager menu.".into()));
            }
            if let Some(sess) = self.session.as_ref().map(|s| s.downloader()) {
                modal.uploading = true;
                let gid = modal.target_group;
                for (index, item) in modal.items.iter_mut().enumerate() {
                    if !matches!(item.status, ImportStatus::Pending) || item.mime == "application/zip" {
                        continue;
                    }
                    item.status = ImportStatus::Uploading;
                    let item_clone = item.clone();
                    let sess_clone = sess.downloader();
                    #[cfg(not(target_arch = "wasm32"))]
                    self.pool.spawn(move |_| {
                        let result =
                            super::api::upload_import_item(&sess_clone, &item_clone, gid);
                        Some(super::Msg::UploadFinished { index, result })
                    });
                    #[cfg(target_arch = "wasm32")]
                    self.pool.spawn_web(move |_| async move {
                        let result =
                            super::api::upload_import_item_async(&sess_clone, &item_clone, gid)
                                .await;
                        Some(super::Msg::UploadFinished { index, result })
                    });
                }
            }
        }

        if open {
            self.import_modal = Some(modal);
        }
    }

    fn refresh_current(&mut self, universe_id: Option<u64>) {
        match &self.persist.scope {
            Scope::Places => {
                if let Some(u) = universe_id {
                    self.ensure_places(u, true);
                }
            }
            Scope::Local => self.local.invalidate(),
            Scope::Experience => {
                self.experience_rev = u64::MAX;
            }
            Scope::MyInventory { .. } => self.ensure_inventory("user", None, true),
            Scope::Group { group_id, .. } => {
                let gid = *group_id;
                let key = format!("group:{gid}");
                self.ensure_inventory(&key, Some(gid), true);
            }
            Scope::RecentUploads => {}
        }
        self.thumbs.retry_failed();
    }

    fn group_name(&self, gid: u64) -> Option<String> {
        self.groups
            .as_ref()?
            .as_ref()
            .ok()?
            .iter()
            .find(|(id, _)| *id == gid)
            .map(|(_, n)| n.clone())
    }
}

// ------------------------------------------------------------------ small UI helpers

fn sidebar_section(ui: &mut egui::Ui, title: &str, expanded: &mut bool) -> bool {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 22.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r, 4.0, tile());
    }
    let chev = if *expanded { "chevron-down" } else { "chevron-right" };
    icon(ui.painter(), Rect::from_min_size(r.min + Vec2::new(4.0, 5.0), Vec2::splat(12.0)), chev, theme::text_dim());
    ui.painter().with_clip_rect(r.shrink2(Vec2::new(4.0, 0.0))).text(
        Pos2::new(r.min.x + 19.0, r.center().y),
        Align2::LEFT_CENTER,
        title,
        bold(10.5),
        theme::text_dim(),
    );
    if resp.clicked() {
        *expanded = !*expanded;
    }
    *expanded
}

fn sidebar_item(ui: &mut egui::Ui, icon_name: &str, label: &str, active: bool, count: Option<usize>, indent: f32) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 24.0), Sense::click());
    let bg = if active {
        theme::select_bg()
    } else if resp.hovered() {
        tile()
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(r, 4.0, bg);
    }
    let fg = if active { Color32::WHITE } else { theme::text() };
    let ic = if icon_name == "folder" { FOLDER_GOLD } else if active { Color32::WHITE } else { theme::text_dim() };
    icon(ui.painter(), Rect::from_min_size(Pos2::new(r.min.x + indent, r.min.y + 5.0), Vec2::splat(14.0)), icon_name, ic);

    let count_w = if count.is_some() { 30.0 } else { 4.0 };
    let text_clip = Rect::from_min_max(Pos2::new(r.min.x + indent + 19.0, r.min.y), Pos2::new(r.max.x - count_w, r.max.y));
    ui.painter().with_clip_rect(text_clip).text(
        Pos2::new(text_clip.min.x, r.center().y),
        Align2::LEFT_CENTER,
        label,
        if active { medium(12.0) } else { FontId::proportional(12.0) },
        fg,
    );
    if let Some(n) = count {
        ui.painter().text(
            Pos2::new(r.max.x - 6.0, r.center().y),
            Align2::RIGHT_CENTER,
            n.to_string(),
            FontId::proportional(10.5),
            if active { Color32::from_rgb(190, 215, 255) } else { theme::text_dim() },
        );
    }
    resp
}

fn draw_chip(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let text = format!("{label}  ×");
    let galley = ui.painter().layout_no_wrap(text, FontId::proportional(11.0), theme::text());
    let (r, resp) = ui.allocate_exact_size(Vec2::new(galley.size().x + 14.0, 20.0), Sense::click());
    ui.painter().rect_filled(r, 10.0, if resp.hovered() { tile_hover() } else { chip_bg() });
    ui.painter().galley(Pos2::new(r.min.x + 7.0, r.center().y - galley.size().y * 0.5), galley, theme::text());
    resp
}

fn primary_btn(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(label.to_string(), medium(12.0), Color32::PLACEHOLDER);
    let (r, resp) = ui.allocate_exact_size(Vec2::new(galley.size().x + 20.0, 26.0), Sense::click());
    let bg = if resp.hovered() { Color32::from_rgb(70, 114, 255) } else { theme::accent() };
    ui.painter().rect_filled(r, 4.0, bg);
    ui.painter().galley(r.center() - galley.size() * 0.5, galley, theme::text_on(bg));
    resp
}

fn detail_row(ui: &mut egui::Ui, key: &str, val: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{key}:")).size(11.5).color(theme::text_dim()));
        ui.label(RichText::new(val).size(11.5));
    });
}

pub(super) fn draw_empty_state(
    ui: &mut egui::Ui,
    icon_name: &str,
    title: &str,
    body: &str,
    cta: Option<(&str, Action)>,
    actions: &mut Vec<Action>,
) {
    ui.vertical_centered(|ui| {
        let avail_h = ui.available_height();
        ui.add_space((avail_h * 0.25).max(16.0));
        let (ir, _) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::hover());
        icon(ui.painter(), ir, icon_name, theme::text_dim());
        ui.add_space(6.0);
        ui.label(RichText::new(title).font(bold(13.5)));
        ui.add_space(3.0);
        ui.add(egui::Label::new(RichText::new(body).size(12.0).color(theme::text_dim())).wrap());
        if let Some((btn_label, act)) = cta {
            ui.add_space(10.0);
            if primary_btn(ui, btn_label).clicked() {
                actions.push(act);
            }
        }
    });
}

fn draw_loading_state(ui: &mut egui::Ui, msg: &str) {
    ui.vertical_centered(|ui| {
        let avail_h = ui.available_height();
        ui.add_space((avail_h * 0.32).max(20.0));
        ui.spinner();
        ui.add_space(6.0);
        ui.label(RichText::new(msg).size(12.0).color(theme::text_dim()));
    });
}

fn draw_error_state(ui: &mut egui::Ui, msg: &str, mut on_retry: impl FnMut()) {
    ui.vertical_centered(|ui| {
        let avail_h = ui.available_height();
        ui.add_space((avail_h * 0.28).max(20.0));
        ui.label(RichText::new("Could not load assets").font(bold(13.0)).color(theme::error()));
        ui.add_space(4.0);
        ui.add(egui::Label::new(RichText::new(msg).size(11.5).color(theme::text_dim())).wrap());
        ui.add_space(8.0);
        if ui.button("Retry").clicked() {
            on_retry();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect_text_y(shapes: &[egui::epaint::ClippedShape], needle: &str) -> Vec<f32> {
        let mut ys = Vec::new();
        for cs in shapes {
            fn walk(shape: &egui::Shape, needle: &str, ys: &mut Vec<f32>) {
                match shape {
                    egui::Shape::Text(t) => {
                        if t.galley.text().contains(needle) {
                            ys.push(t.pos.y);
                        }
                    }
                    egui::Shape::Vec(v) => {
                        for s in v {
                            walk(s, needle, ys);
                        }
                    }
                    _ => {}
                }
            }
            walk(&cs.shape, needle, &mut ys);
        }
        ys
    }

    #[test]
    fn experience_quick_action_strip_does_not_swallow_asset_grid() {
        let mut am = AssetManager::default();
        am.persist.scope = Scope::Experience;
        am.persist.view = ViewMode::Grid;
        am.experience_assets = vec![
            AssetEntry {
                id: 14038853412,
                name: "EquipAnim (14038853412)".into(),
                kind: AssetKind::Animation,
                creator_name: "In Experience".into(),
                creator_id: 0,
                creator_verified: false,
                created: String::new(),
                updated: String::new(),
                description: String::new(),
                is_start_place: false,
                usages: std::sync::Arc::default(),
                is_creation: false,
                raw: None,
            },
            AssetEntry {
                id: 999,
                name: "TreeMesh (999)".into(),
                kind: AssetKind::MeshPart,
                creator_name: "In Experience".into(),
                creator_id: 0,
                creator_verified: false,
                created: String::new(),
                updated: String::new(),
                description: String::new(),
                is_start_place: false,
                usages: std::sync::Arc::default(),
                is_creation: false,
                raw: None,
            },
        ];

        am.experience_anim_count = 1;
        let visible = am.experience_assets.clone();
        let dctx = DrawCtx {
            project_name: "TestPlace",
            universe_id: None,
            place_id: None,
            root_place_id: None,
            instance_name: &|_| String::new(),
        };

        let ctx = egui::Context::default();
        ctx.set_fonts(rustudio_fonts::bundled_fonts());
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 420.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 420.0));
                    am.draw_main(ui, rect, &visible, &dctx);
                });
        });
        out.textures_delta.clear();

        let strip_ys = collect_text_y(&out.shapes, "1 animation in place");
        assert!(
            !strip_ys.is_empty(),
            "expected quick-action strip label to be drawn"
        );
        assert!(
            strip_ys[0] < 48.0,
            "quick-action strip should stay pinned at the top, got y={}",
            strip_ys[0]
        );

        let tile_ys = collect_text_y(&out.shapes, "EquipAnim");
        assert!(
            !tile_ys.is_empty(),
            "expected asset grid tiles to be visible below quick-action strip"
        );
        assert!(
            tile_ys[0] < 360.0,
            "expected first asset tile inside the visible panel, got y={}",
            tile_ys[0]
        );
    }
}
