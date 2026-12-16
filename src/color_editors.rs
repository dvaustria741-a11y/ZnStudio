//! Studio's two colour editors in the Properties panel, as the Studio
//! an offline Studio runs show them
//! color-dialog.png):
//!
//! - BrickColor: the `ColorPickerPopup` (368 × 400): Studio's palette as a
//!   honeycomb of pointy-top hexagons (26 × 29 px, 27.75 px apart, rows
//!   24 px apart, every row half a cell in from the one above), rows of 7, 8,
//!   … 13 … 8, 7 cells holding `BrickColor.palette(0 … 126)` in order, then
//!   a row of 12 greys, then a "More Colors" button. The current colour has a
//!   2-px red ring outside a 2-px yellow one. The hovered colour's name shows
//!   beside the pointer (Studio's names, Studio.App.RobloxCustomWidgets.
//!   BrickColor<n>).
//! - Color3: Qt's `QColorDialog` "Select Color" (522 × 399): 48 basic colours
//!   (Qt's fixed set), Pick Screen Color, 16 custom colours, Add to Custom
//!   Colors, the hue × saturation field (220 × 200, drawn at value 200, hue
//!   falling left to right, saturation falling downwards), the value strip
//!   with its arrow, the current colour's swatch, Hue / Sat / Val and Red /
//!   Green / Blue spin boxes, the Hex field, OK and Cancel. Studio applies
//!   the colour to the part live while the dialog is open; OK keeps it as
//!   one undo step, Cancel puts the old colour back (measured).

use egui::{Align2, Color32, CornerRadius, FontFamily, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use rbx_dom_weak::types::BrickColor;
use rustudio_engine::{theme, ti};

use crate::properties::text as prop_text;

fn classic_bg() -> Color32 { theme::panel() }
fn classic_button() -> Color32 { if theme::is_dark() { Color32::from_rgb(53, 55, 65) } else { theme::panel_alt() } }
fn classic_button_hover() -> Color32 { if theme::is_dark() { Color32::from_rgb(63, 65, 77) } else { theme::hover_bg() } }
fn classic_field() -> Color32 { if theme::is_dark() { Color32::from_rgb(40, 41, 49) } else { theme::panel_dark() } }
fn classic_edge_dark() -> Color32 { if theme::is_dark() { Color32::from_rgb(32, 34, 39) } else { theme::divider() } }
fn classic_edge_light() -> Color32 { if theme::is_dark() { Color32::from_rgb(53, 55, 65) } else { theme::divider() } }
fn classic_title_bg() -> Color32 { if theme::is_dark() { Color32::from_rgb(32, 34, 39) } else { theme::menu_bar() } }
const UI_FONT: f32 = 12.5;

/// `BrickColor.palette(0 … 127)`, read from Studio.
pub const PALETTE: [u16; 128] = [
    141, 301, 107, 26, 1012, 303, 1011, 304, 28, 1018, 302, 305, 306, 307, 308, 1021, 309, 310, 1019, 135, 102, 23,
    1010, 312, 313, 37, 1022, 1020, 1027, 311, 315, 1023, 1031, 316, 151, 317, 318, 319, 1024, 314, 1013, 1006, 321,
    322, 104, 1008, 119, 323, 324, 325, 320, 11, 1026, 1016, 1032, 1015, 327, 1005, 1009, 29, 328, 1028, 208, 45, 329,
    330, 331, 1004, 21, 332, 333, 24, 334, 226, 1029, 335, 336, 342, 343, 338, 1007, 339, 133, 106, 340, 341, 1001, 1,
    9, 1025, 337, 344, 345, 1014, 105, 346, 347, 348, 349, 1030, 125, 101, 350, 192, 351, 352, 353, 354, 1002, 5, 18,
    217, 355, 356, 153, 357, 358, 359, 360, 38, 361, 362, 199, 194, 363, 364, 365, 1003,
];
/// The grey row under the honeycomb (captured, left to right).
pub const GREY_ROW: [u16; 12] = [1003, 199, 194, 1002, 325, 348, 26, 302, 311, 320, 335, 1001];

pub const POPUP_SIZE: Vec2 = Vec2::new(368.0, 400.0);
const HEX_R: f32 = 14.5;

/// Every cell of the popup: (BrickColor number, centre from the popup's top
/// left). The honeycomb first (palette order), then the grey row.
pub fn popup_cells() -> Vec<(u16, Vec2)> {
    let mut out = Vec::with_capacity(139);
    let mut i = 0;
    for row in 0..13 {
        let k = row.min(12 - row) as f32;
        let n = 7 + row.min(12 - row);
        for c in 0..n {
            out.push((PALETTE[i], Vec2::new(100.5 - 13.875 * k + 27.75 * c as f32, 22.9 + 24.0 * row as f32)));
            i += 1;
        }
    }
    for (c, n) in GREY_ROW.iter().enumerate() {
        out.push((*n, Vec2::new(30.8 + 27.75 * c as f32, 339.5)));
    }
    out
}

fn more_colors_rect(origin: Pos2) -> Rect {
    Rect::from_min_size(origin + Vec2::new(10.0, 365.0), Vec2::new(348.0, 29.0))
}

fn hexagon(c: Pos2, r: f32) -> Vec<Pos2> {
    (0..6)
        .map(|i| {
            let a = std::f32::consts::FRAC_PI_3 * i as f32 - std::f32::consts::FRAC_PI_2;
            Pos2::new(c.x + r * a.cos(), c.y + r * a.sin())
        })
        .collect()
}

fn rgb_of(n: u16) -> [u8; 3] {
    BrickColor::from_number(n).map(rustudio_render::scene::brick_rgb).unwrap_or([163, 162, 165])
}

pub struct BrickPopup {
    /// The property it edits ("BrickColor", or a BrickColorValue's "Value").
    pub prop: String,
    pub origin: Pos2,
    pub opened_frame: u64,
    pub hovered: Option<u16>,
}

/// Where the popup is drawn: under its cell, kept on screen.
pub fn popup_origin(ctx: &egui::Context, pop: &BrickPopup) -> Pos2 {
    let screen = ctx.content_rect();
    Pos2::new(
        pop.origin.x.min(screen.max.x - POPUP_SIZE.x).max(screen.min.x),
        pop.origin.y.min(screen.max.y - POPUP_SIZE.y).max(screen.min.y),
    )
}

pub enum BrickPick {
    None,
    Picked(BrickColor),
    MoreColors,
    Close,
}

/// Draws the BrickColor popup; what the user did with it.
pub fn brick_popup_ui(ctx: &egui::Context, pop: &mut BrickPopup, current: Option<BrickColor>, frame: u64) -> BrickPick {
    let mut out = BrickPick::None;
    let origin = popup_origin(ctx, pop);
    let area = egui::Area::new(egui::Id::new("brickcolor_popup"))
        .order(egui::Order::Foreground)
        .fixed_pos(origin)
        .show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(POPUP_SIZE, Sense::click());
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 0.0, classic_bg());
            let hover = resp.hover_pos();
            pop.hovered = None;
            let cur = current.map(|b| b as u16);
            let mut ring_drawn = false;
            for (n, off) in popup_cells() {
                let c = rect.min + off;
                let rgb = rgb_of(n);
                let fill = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                let edge = Color32::from_rgb((rgb[0] as f32 * 0.64) as u8, (rgb[1] as f32 * 0.64) as u8, (rgb[2] as f32 * 0.64) as u8);
                painter.add(egui::Shape::convex_polygon(hexagon(c, HEX_R), fill, Stroke::new(1.5, edge)));
                let inside = hover.is_some_and(|h| (h - c).length() < HEX_R * 0.9);
                if inside {
                    pop.hovered = Some(n);
                }
                if Some(n) == cur && !ring_drawn {
                    ring_drawn = true;
                    painter.add(egui::Shape::closed_line(hexagon(c, HEX_R + 0.5), Stroke::new(2.0, Color32::from_rgb(255, 255, 0))));
                    painter.add(egui::Shape::closed_line(hexagon(c, HEX_R + 2.5), Stroke::new(2.0, Color32::from_rgb(255, 0, 0))));
                } else if inside {
                    painter.add(egui::Shape::closed_line(hexagon(c, HEX_R + 0.5), Stroke::new(2.0, Color32::WHITE)));
                }
            }
            let mr = more_colors_rect(rect.min);
            painter.rect_filled(mr, 2.0, classic_button());
            painter.text(mr.center(), egui::Align2::CENTER_CENTER, "More Colors", FontId::proportional(UI_FONT), prop_text());
            if resp.clicked() {
                let clicked_cell = resp
                    .interact_pointer_pos()
                    .and_then(|p| {
                        popup_cells()
                            .into_iter()
                            .find(|(_, off)| (p - (rect.min + *off)).length() < HEX_R * 0.95)
                            .map(|(n, _)| n)
                    })
                    .or(pop.hovered);
                if let Some(n) = clicked_cell {
                    if let Some(b) = BrickColor::from_number(n) {
                        out = BrickPick::Picked(b);
                    }
                } else if resp.interact_pointer_pos().is_some_and(|p| mr.contains(p)) {
                    out = BrickPick::MoreColors;
                }
            }
            if let (Some(n), Some(h)) = (pop.hovered, hover) {
                let name = BrickColor::from_number(n).map(|b| b.to_string()).unwrap_or_default();
                let layer = egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("brickcolor_name"));
                let p = ctx.layer_painter(layer);
                let g = p.layout_no_wrap(name, FontId::proportional(UI_FONT), prop_text());
                let r = Rect::from_min_size(h + Vec2::new(14.0, 18.0), g.size() + Vec2::new(10.0, 6.0));
                p.rect_filled(r, 2.0, classic_field());
                p.rect_stroke(r, 2.0, Stroke::new(1.0, classic_edge_dark()), egui::StrokeKind::Inside);
                p.galley(r.min + Vec2::new(5.0, 3.0), g, prop_text());
            }
            rect
        });
    let rect = area.inner;
    let (pressed, esc) = ctx.input(|i| (i.pointer.any_pressed().then(|| i.pointer.interact_pos()).flatten(), i.key_pressed(egui::Key::Escape)));
    if esc || (frame > pop.opened_frame && pressed.is_some_and(|p| !rect.contains(p))) {
        if matches!(out, BrickPick::None) {
            out = BrickPick::Close;
        }
    }
    out
}

// ------------------------------------------------------------ Select Color

pub const DIALOG_SIZE: Vec2 = Vec2::new(522.0, 399.0);
const TITLE_H: f32 = 26.0;
const FIELD_RECT: (f32, f32, f32, f32) = (248.0, 21.0, 220.0, 200.0);
const STRIP_RECT: (f32, f32, f32, f32) = (486.0, 21.0, 13.0, 200.0);
const SWATCH_RECT: (f32, f32, f32, f32) = (248.0, 244.0, 58.0, 106.0);

fn r(o: Pos2, (x, y, w, h): (f32, f32, f32, f32)) -> Rect {
    Rect::from_min_size(o + Vec2::new(x, y), Vec2::new(w, h))
}

/// Qt's basic colours (QColorDialog's standard set) at row, column.
pub fn basic_color(row: usize, col: usize) -> [u8; 3] {
    let red = if row < 3 { [0, 170] } else { [85, 255] }[col % 2];
    let green = [0, 85, 170, 255][col / 2];
    let blue = [0, 127, 255][row % 3];
    [red, green, blue]
}

/// QColor::getHsv: hue 0–359 (−1 for greys, shown as 0), saturation and value 0–255.
pub fn rgb_to_hsv(c: [u8; 3]) -> (i32, i32, i32) {
    let (r, g, b) = (c[0] as f64, c[1] as f64, c[2] as f64);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let v = max;
    let s = if max > 0.0 { d * 255.0 / max } else { 0.0 };
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * (((g - b) / d) % 6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    let h = if h < 0.0 { h + 360.0 } else { h };
    ((h.round() as i32) % 360, s.round() as i32, v.round() as i32)
}

pub fn hsv_to_rgb(h: i32, s: i32, v: i32) -> [u8; 3] {
    let (h, s, v) = ((h.rem_euclid(360)) as f64, s.clamp(0, 255) as f64 / 255.0, v.clamp(0, 255) as f64 / 255.0);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    [((r + m) * 255.0).round() as u8, ((g + m) * 255.0).round() as u8, ((b + m) * 255.0).round() as u8]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum ColorInputMode {
    #[default]
    Rgb,
    Hsv,
}

pub struct ColorDialog {
    pub prop: String,
    /// The objects it edits, with their colour before the dialog opened.
    pub originals: Vec<(rbx_dom_weak::types::Ref, rbx_dom_weak::types::Variant)>,
    pub rgb: [u8; 3],
    pub hsv: (i32, i32, i32),
    /// Initial colour when the dialog opened (used for Before/After comparison).
    initial_rgb: [u8; 3],
    /// The spin box or hex field being typed into: (index, text).
    edit: Option<(usize, String)>,
    pub picking: bool,
    pick_at: Option<Pos2>,
    texture: Option<egui::TextureHandle>,
    sv_texture: Option<(i32, egui::TextureHandle)>,
    hue_texture: Option<egui::TextureHandle>,
    modern_mode: ColorInputMode,
    modern_pos: Option<Pos2>,
    copied_until: Option<f64>,
    scrub_accum: f32,
    pub opened_frame: u64,
    /// Content-area origin (dragged by the title bar); initialized on first frame.
    pub pos: Option<Pos2>,
}

pub enum DialogOut {
    None,
    Changed([u8; 3]),
    Ok,
    Cancel,
}

impl ColorDialog {
    pub fn new(prop: &str, originals: Vec<(rbx_dom_weak::types::Ref, rbx_dom_weak::types::Variant)>, rgb: [u8; 3], frame: u64) -> Self {
        ColorDialog {
            prop: prop.to_string(),
            originals,
            rgb,
            hsv: rgb_to_hsv(rgb),
            initial_rgb: rgb,
            edit: None,
            picking: false,
            pick_at: None,
            texture: None,
            sv_texture: None,
            hue_texture: None,
            modern_mode: ColorInputMode::Rgb,
            modern_pos: None,
            copied_until: None,
            scrub_accum: 0.0,
            opened_frame: frame,
            pos: None,
        }
    }

    pub fn origin(&self, ctx: &egui::Context) -> Pos2 {
        clamp_dialog_origin(ctx, self.pos.unwrap_or_else(|| dialog_origin(ctx)))
    }

    fn set_rgb(&mut self, c: [u8; 3]) {
        self.rgb = c;
        let (h, s, v) = rgb_to_hsv(c);
        // Greys keep the hue the user had (Qt does the same).
        self.hsv = (if s == 0 { self.hsv.0 } else { h }, s, v);
    }

    fn set_hsv(&mut self, h: i32, s: i32, v: i32) {
        self.hsv = (h.rem_euclid(360), s.clamp(0, 255), v.clamp(0, 255));
        self.rgb = hsv_to_rgb(self.hsv.0, self.hsv.1, self.hsv.2);
    }

    /// Qt's field image: hue across, saturation down, value 200.
    fn field_texture(&mut self, ctx: &egui::Context) -> egui::TextureId {
        if self.texture.is_none() {
            let (w, h) = (FIELD_RECT.2 as usize, FIELD_RECT.3 as usize);
            let mut img = egui::ColorImage::new([w, h], vec![Color32::BLACK; w * h]);
            for y in 0..h {
                for x in 0..w {
                    let hue = 360 - (x as i32) * 360 / (w as i32 - 1);
                    let sat = 255 - (y as i32) * 255 / (h as i32 - 1);
                    let c = hsv_to_rgb(hue, sat, 200);
                    img.pixels[y * w + x] = Color32::from_rgb(c[0], c[1], c[2]);
                }
            }
            self.texture = Some(ctx.load_texture("qt_color_field", img, egui::TextureOptions::NEAREST));
        }
        self.texture.as_ref().map(|t| t.id()).unwrap_or_default()
    }

    /// Smooth 2D Saturation (X: 0..1) × Value (Y: 1..0) texture for the active hue.
    fn sv_square_texture(&mut self, ctx: &egui::Context) -> egui::TextureId {
        let hue = self.hsv.0.rem_euclid(360);
        let needs_rebuild = !matches!(&self.sv_texture, Some((cached_h, _)) if *cached_h == hue);
        if needs_rebuild {
            const N: usize = 128;
            let mut img = egui::ColorImage::new([N, N], vec![Color32::BLACK; N * N]);
            let pure = hsv_to_rgb(hue, 255, 255);
            let (pr, pg, pb) = (pure[0] as f32, pure[1] as f32, pure[2] as f32);
            let inv = 1.0 / (N as f32 - 1.0);
            for y in 0..N {
                let v = 1.0 - (y as f32) * inv;
                for x in 0..N {
                    let s = (x as f32) * inv;
                    let r = ((255.0 + (pr - 255.0) * s) * v).round().clamp(0.0, 255.0) as u8;
                    let g = ((255.0 + (pg - 255.0) * s) * v).round().clamp(0.0, 255.0) as u8;
                    let b = ((255.0 + (pb - 255.0) * s) * v).round().clamp(0.0, 255.0) as u8;
                    img.pixels[y * N + x] = Color32::from_rgb(r, g, b);
                }
            }
            if let Some((cached_h, handle)) = &mut self.sv_texture {
                *cached_h = hue;
                handle.set(img, egui::TextureOptions::LINEAR);
            } else {
                let handle = ctx.load_texture("modern_color_sv", img, egui::TextureOptions::LINEAR);
                self.sv_texture = Some((hue, handle));
            }
        }
        self.sv_texture.as_ref().map(|(_, t)| t.id()).unwrap_or_default()
    }

    /// Smooth 360-step horizontal Hue rainbow texture.
    fn hue_strip_texture(&mut self, ctx: &egui::Context) -> egui::TextureId {
        if self.hue_texture.is_none() {
            const W: usize = 360;
            let mut img = egui::ColorImage::new([W, 1], vec![Color32::BLACK; W]);
            for x in 0..W {
                let c = hsv_to_rgb(x as i32, 255, 255);
                img.pixels[x] = Color32::from_rgb(c[0], c[1], c[2]);
            }
            self.hue_texture = Some(ctx.load_texture("modern_color_hue", img, egui::TextureOptions::LINEAR));
        }
        self.hue_texture.as_ref().map(|t| t.id()).unwrap_or_default()
    }
}

fn button(ui: &mut egui::Ui, rect: Rect, label: &str) -> bool {
    let resp = ui.interact(rect, ui.id().with(("qtbtn", label)), Sense::click());
    let fill = if resp.hovered() { classic_button_hover() } else { classic_button() };
    ui.painter().rect_filled(rect, 2.0, fill);
    if !theme::is_dark() {
        ui.painter().rect_stroke(rect, 2.0, Stroke::new(1.0, theme::divider()), StrokeKind::Inside);
    }
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, label, FontId::proportional(UI_FONT), prop_text());
    resp.clicked()
}

fn sunken(p: &egui::Painter, rect: Rect) {
    // Qt's sunken frame: dark top / left, light bottom / right.
    p.line_segment([Pos2::new(rect.min.x - 0.5, rect.min.y - 1.0), Pos2::new(rect.min.x - 0.5, rect.max.y)], Stroke::new(1.0, classic_edge_dark()));
    p.line_segment([Pos2::new(rect.min.x - 1.0, rect.min.y - 0.5), Pos2::new(rect.max.x, rect.min.y - 0.5)], Stroke::new(1.0, classic_edge_dark()));
    p.line_segment([Pos2::new(rect.max.x + 0.5, rect.min.y), Pos2::new(rect.max.x + 0.5, rect.max.y + 1.0)], Stroke::new(1.0, classic_edge_light()));
    p.line_segment([Pos2::new(rect.min.x, rect.max.y + 0.5), Pos2::new(rect.max.x + 1.0, rect.max.y + 0.5)], Stroke::new(1.0, classic_edge_light()));
}

/// Where the dialog's content (the 522 × 399 Qt client area) starts.
pub fn dialog_origin(ctx: &egui::Context) -> Pos2 {
    let s = ctx.content_rect();
    Pos2::new((s.center().x - DIALOG_SIZE.x * 0.5).round(), (s.center().y - (DIALOG_SIZE.y + TITLE_H) * 0.5).round() + TITLE_H)
}

/// Clamps the dialog's content origin so the entire dialog (including its title
/// bar) stays inside `ctx.content_rect()`.
pub fn clamp_dialog_origin(ctx: &egui::Context, pos: Pos2) -> Pos2 {
    let s = ctx.content_rect();
    let min_x = s.min.x;
    let max_x = (s.max.x - DIALOG_SIZE.x).max(min_x);
    let min_y = s.min.y + TITLE_H;
    let max_y = (s.max.y - DIALOG_SIZE.y).max(min_y);
    Pos2::new(pos.x.clamp(min_x, max_x).round(), pos.y.clamp(min_y, max_y).round())
}

/// Draws the Select Color dialog (modal); what changed.
///
/// Renders the sleek theme-aware Modern Color Picker when the optional built-in
/// `rustudio.modern-color-picker` addon is enabled, and preserves the classic
/// Studio / Qt `Select Color` dialog by default.
pub fn color_dialog_ui(ctx: &egui::Context, d: &mut ColorDialog, custom: &mut [Option<[u8; 3]>; 16], frame: u64) -> DialogOut {
    if crate::addons::modern_color_picker_enabled()
        || std::env::var("RUSTUDIO_MODERN_COLOR_PICKER").as_deref() == Ok("1")
    {
        modern_color_dialog_ui(ctx, d, custom, frame)
    } else {
        classic_color_dialog_ui(ctx, d, custom, frame)
    }
}

fn poll_screen_pick(ctx: &egui::Context, d: &mut ColorDialog) -> Option<[u8; 3]> {
    let at = d.pick_at?;
    let shot = ctx.input(|i| {
        i.raw.events.iter().find_map(|e| match e {
            egui::Event::Screenshot { image, .. } => Some(image.clone()),
            _ => None,
        })
    })?;
    let ppp = ctx.pixels_per_point();
    let (x, y) = ((at.x * ppp) as usize, (at.y * ppp) as usize);
    d.pick_at = None;
    if x < shot.size[0] && y < shot.size[1] {
        let c = shot.pixels[y * shot.size[0] + x];
        d.set_rgb([c.r(), c.g(), c.b()]);
        return Some(d.rgb);
    }
    None
}

fn classic_color_dialog_ui(ctx: &egui::Context, d: &mut ColorDialog, custom: &mut [Option<[u8; 3]>; 16], frame: u64) -> DialogOut {
    let mut out = DialogOut::None;
    let initial = *d.pos.get_or_insert_with(|| dialog_origin(ctx));
    let o = clamp_dialog_origin(ctx, initial);
    d.pos = Some(o);
    let tex = d.field_texture(ctx);
    // A screen pick in flight: the screenshot arrives a frame later.
    if let Some(rgb) = poll_screen_pick(ctx, d) {
        out = DialogOut::Changed(rgb);
    }
    let backdrop = egui::Area::new(egui::Id::new("color_dialog_block"))
        .order(egui::Order::Foreground)
        .fixed_pos(ctx.content_rect().min)
        .show(ctx, |ui| ui.allocate_exact_size(ctx.content_rect().size(), Sense::click()).1);
    if d.picking && backdrop.inner.clicked() {
        if let Some(p) = backdrop.inner.interact_pointer_pos() {
            d.pick_at = Some(p);
            d.picking = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
        }
    }
    egui::Area::new(egui::Id::new("color_dialog"))
        .order(egui::Order::Foreground)
        .fixed_pos(o - Vec2::new(0.0, TITLE_H))
        .show(ctx, |ui| {
            ui.ctx().move_to_top(ui.layer_id());
            let full = Rect::from_min_size(o - Vec2::new(0.0, TITLE_H), DIALOG_SIZE + Vec2::new(0.0, TITLE_H));
            let (_, _) = ui.allocate_exact_size(full.size(), Sense::click());
            let p = ui.painter().clone();
            p.rect_filled(full.expand(1.0), 0.0, classic_edge_dark());
            let title = Rect::from_min_size(full.min, Vec2::new(DIALOG_SIZE.x, TITLE_H));
            p.rect_filled(title, 0.0, classic_title_bg());
            p.text(title.center(), egui::Align2::CENTER_CENTER, "Select Color", FontId::proportional(UI_FONT), prop_text());
            let close = Rect::from_center_size(Pos2::new(title.max.x - 14.0, title.center().y), Vec2::splat(16.0));
            let title_drag_rect = Rect::from_min_max(title.min, Pos2::new(close.min.x - 4.0, title.max.y));
            let title_resp = ui.interact(title_drag_rect, ui.id().with("title_drag"), Sense::drag());
            if title_resp.dragged() {
                d.pos = Some(clamp_dialog_origin(ctx, o + title_resp.drag_delta()));
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            } else if title_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
            rustudio_engine::ti::paint(&p, close, "x", prop_text());
            if ui.interact(close, ui.id().with("close"), Sense::click()).clicked() {
                out = DialogOut::Cancel;
            }
            p.rect_filled(Rect::from_min_size(o, DIALOG_SIZE), 0.0, classic_bg());
            let font = FontId::proportional(UI_FONT);
            p.text(o + Vec2::new(11.0, 18.0), egui::Align2::LEFT_CENTER, "Basic colors", font.clone(), prop_text());
            p.text(o + Vec2::new(11.0, 258.0), egui::Align2::LEFT_CENTER, "Custom colors", font.clone(), prop_text());
            // Basic and custom colour cells (18 × 14 on a 28 × 24 pitch).
            let mut picked: Option<[u8; 3]> = None;
            for row in 0..8 {
                for col in 0..8 {
                    let (y0, c) = if row < 6 { (37.0 + 24.0 * row as f32, Some(basic_color(row, col))) } else { (277.0 + 24.0 * (row - 6) as f32, custom[(row - 6) * 8 + col].or(Some([255, 255, 255]))) };
                    let cell = Rect::from_min_size(o + Vec2::new(16.0 + 28.0 * col as f32, y0), Vec2::new(18.0, 14.0));
                    p.rect_stroke(cell.expand(2.0), 0.0, Stroke::new(1.0, classic_edge_dark()), egui::StrokeKind::Inside);
                    let c = c.unwrap_or([255, 255, 255]);
                    p.rect_filled(cell, 0.0, Color32::from_rgb(c[0], c[1], c[2]));
                    if ui.interact(cell.expand(2.0), ui.id().with(("cell", row, col)), Sense::click()).clicked() {
                        picked = Some(c);
                    }
                }
            }
            if let Some(c) = picked {
                d.set_rgb(c);
                out = DialogOut::Changed(d.rgb);
            }
            if button(ui, Rect::from_min_size(o + Vec2::new(11.0, 182.0), Vec2::new(224.0, 25.0)), "Pick Screen Color") {
                d.picking = true;
            }
            if button(ui, Rect::from_min_size(o + Vec2::new(11.0, 326.0), Vec2::new(224.0, 25.0)), "Add to Custom Colors") {
                // Qt fills the next slot column by column (two rows).
                let n = custom.iter().position(|c| c.is_none()).unwrap_or(0);
                let slot = (n % 2) * 8 + n / 2;
                custom[slot.min(15)] = Some(d.rgb);
                if custom.iter().all(|c| c.is_some()) && n == 0 {
                    custom.iter_mut().for_each(|c| *c = None);
                    custom[0] = Some(d.rgb);
                }
            }
            // The hue × saturation field and its crosshair.
            let field = r(o, FIELD_RECT);
            sunken(&p, field);
            p.image(tex, field, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
            let fresp = ui.interact(field, ui.id().with("field"), Sense::click_and_drag());
            if let Some(q) = fresp.interact_pointer_pos().filter(|_| fresp.is_pointer_button_down_on() || fresp.clicked()) {
                let x = (q.x - field.min.x).clamp(0.0, field.width() - 1.0) as i32;
                let y = (q.y - field.min.y).clamp(0.0, field.height() - 1.0) as i32;
                let hue = 360 - x * 360 / (field.width() as i32 - 1);
                let sat = 255 - y * 255 / (field.height() as i32 - 1);
                d.set_hsv(hue, sat, d.hsv.2);
                out = DialogOut::Changed(d.rgb);
            }
            let cx = field.min.x + ((360 - d.hsv.0) * (field.width() as i32 - 1) / 360) as f32;
            let cy = field.min.y + ((255 - d.hsv.1) * (field.height() as i32 - 1) / 255) as f32;
            let fp = ui.painter_at(field);
            fp.rect_filled(Rect::from_min_size(Pos2::new(cx - 9.0, cy), Vec2::new(20.0, 2.0)), 0.0, Color32::BLACK);
            fp.rect_filled(Rect::from_min_size(Pos2::new(cx, cy - 9.0), Vec2::new(2.0, 20.0)), 0.0, Color32::BLACK);
            // The value strip: this hue and saturation from value 255 to 0.
            let strip = r(o, STRIP_RECT);
            sunken(&p, strip);
            let top = hsv_to_rgb(d.hsv.0, d.hsv.1, 255);
            let mut mesh = egui::Mesh::default();
            let tc = Color32::from_rgb(top[0], top[1], top[2]);
            mesh.colored_vertex(strip.left_top(), tc);
            mesh.colored_vertex(strip.right_top(), tc);
            mesh.colored_vertex(strip.right_bottom(), Color32::BLACK);
            mesh.colored_vertex(strip.left_bottom(), Color32::BLACK);
            mesh.add_triangle(0, 1, 2);
            mesh.add_triangle(0, 2, 3);
            p.add(mesh);
            let sresp = ui.interact(strip.expand2(Vec2::new(0.0, 0.0)).with_max_x(strip.max.x + 8.0), ui.id().with("strip"), Sense::click_and_drag());
            if let Some(q) = sresp.interact_pointer_pos().filter(|_| sresp.is_pointer_button_down_on() || sresp.clicked()) {
                let y = (q.y - strip.min.y).clamp(0.0, strip.height() - 1.0) as i32;
                let val = 255 - y * 255 / (strip.height() as i32 - 1);
                d.set_hsv(d.hsv.0, d.hsv.1, val);
                out = DialogOut::Changed(d.rgb);
            }
            let ay = strip.min.y + ((255 - d.hsv.2) * (strip.height() as i32 - 1) / 255) as f32;
            p.add(egui::Shape::convex_polygon(
                vec![Pos2::new(strip.max.x + 1.5, ay), Pos2::new(strip.max.x + 6.5, ay - 5.0), Pos2::new(strip.max.x + 6.5, ay + 5.0)],
                prop_text(),
                Stroke::NONE,
            ));
            // The swatch.
            let sw = r(o, SWATCH_RECT);
            sunken(&p, sw);
            p.rect_filled(sw, 0.0, Color32::from_rgb(d.rgb[0], d.rgb[1], d.rgb[2]));
            // Spin boxes and the hex field.
            let spins: [(&str, f32, f32, i32, i32); 6] = [
                ("Hue:", 363.0, 243.0, d.hsv.0, 359),
                ("Sat:", 363.0, 270.0, d.hsv.1, 255),
                ("Val:", 363.0, 297.0, d.hsv.2, 255),
                ("Red:", 462.0, 243.0, d.rgb[0] as i32, 255),
                ("Green:", 462.0, 270.0, d.rgb[1] as i32, 255),
                ("Blue:", 462.0, 297.0, d.rgb[2] as i32, 255),
            ];
            let mut changed: Option<(usize, i32)> = None;
            for (i, (label, x, y, value, max)) in spins.iter().enumerate() {
                let rect = Rect::from_min_size(o + Vec2::new(*x, *y), Vec2::new(43.0, 21.0));
                p.text(Pos2::new(rect.min.x - 5.0, rect.center().y), egui::Align2::RIGHT_CENTER, *label, font.clone(), prop_text());
                if let Some(v) = spin_box(ui, rect, i, *value, *max, &mut d.edit) {
                    changed = Some((i, v));
                }
            }
            if let Some((i, v)) = changed {
                match i {
                    0 => d.set_hsv(v, d.hsv.1, d.hsv.2),
                    1 => d.set_hsv(d.hsv.0, v, d.hsv.2),
                    2 => d.set_hsv(d.hsv.0, d.hsv.1, v),
                    _ => {
                        let mut c = d.rgb;
                        c[i - 3] = v.clamp(0, 255) as u8;
                        d.set_rgb(c);
                    }
                }
                out = DialogOut::Changed(d.rgb);
            }
            let hex = Rect::from_min_size(o + Vec2::new(363.0, 329.0), Vec2::new(93.0, 21.0));
            p.text(Pos2::new(hex.min.x - 5.0, hex.center().y), egui::Align2::RIGHT_CENTER, "Hex:", font.clone(), prop_text());
            p.rect_filled(hex, 0.0, classic_field());
            let shown = format!("#{:02x}{:02x}{:02x}", d.rgb[0], d.rgb[1], d.rgb[2]);
            let mut text = match &d.edit {
                Some((6, t)) => t.clone(),
                _ => shown.clone(),
            };
            let resp = ui.put(hex.shrink2(Vec2::new(4.0, 2.0)), egui::TextEdit::singleline(&mut text).frame(egui::Frame::NONE).font(font.clone()).text_color(prop_text()));
            if resp.has_focus() {
                d.edit = Some((6, text.clone()));
            }
            if resp.lost_focus() {
                if let Some(c) = parse_hex(&text) {
                    d.set_rgb(c);
                    out = DialogOut::Changed(d.rgb);
                }
                if matches!(d.edit, Some((6, _))) {
                    d.edit = None;
                }
            }
            if button(ui, Rect::from_min_size(o + Vec2::new(355.0, 363.0), Vec2::new(75.0, 25.0)), "OK") {
                out = DialogOut::Ok;
            }
            if button(ui, Rect::from_min_size(o + Vec2::new(436.0, 363.0), Vec2::new(75.0, 25.0)), "Cancel") {
                out = DialogOut::Cancel;
            }
            if d.picking {
                p.text(o + Vec2::new(123.0, 216.0), egui::Align2::CENTER_CENTER, "Click anywhere to pick", font.clone(), prop_text());
            }
        });
    let (esc, enter) = ctx.input(|i| (i.key_pressed(egui::Key::Escape), i.key_pressed(egui::Key::Enter)));
    if frame > d.opened_frame && d.edit.is_none() {
        if esc {
            out = DialogOut::Cancel;
        } else if enter {
            out = DialogOut::Ok;
        }
    }
    out
}

pub fn parse_hex(s: &str) -> Option<[u8; 3]> {
    let s = s.trim().trim_start_matches('#');
    (s.len() == 6).then_some(())?;
    let v = u32::from_str_radix(s, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

/// A Qt spin box: the number (typed into when clicked) and up / down arrows.
fn spin_box(ui: &mut egui::Ui, rect: Rect, idx: usize, value: i32, max: i32, edit: &mut Option<(usize, String)>) -> Option<i32> {
    let p = ui.painter().clone();
    p.rect_filled(rect, 0.0, classic_field());
    let arrows = Rect::from_min_max(Pos2::new(rect.max.x - 12.0, rect.min.y), rect.max);
    let up = Rect::from_min_max(arrows.min, Pos2::new(arrows.max.x, arrows.center().y));
    let down = Rect::from_min_max(Pos2::new(arrows.min.x, arrows.center().y), arrows.max);
    rustudio_engine::ti::paint(&p, Rect::from_center_size(up.center() + Vec2::new(0.0, 1.5), Vec2::splat(9.0)), "chevron-up", prop_text());
    rustudio_engine::ti::paint(&p, Rect::from_center_size(down.center() - Vec2::new(0.0, 1.5), Vec2::splat(9.0)), "chevron-down", prop_text());
    let mut out = None;
    if ui.interact(up, ui.id().with(("spin_up", idx)), Sense::click()).clicked() {
        out = Some(if idx == 0 { (value + 1).rem_euclid(360) } else { (value + 1).min(max) });
    }
    if ui.interact(down, ui.id().with(("spin_down", idx)), Sense::click()).clicked() {
        out = Some(if idx == 0 { (value - 1).rem_euclid(360) } else { (value - 1).max(0) });
    }
    let mut text = match edit {
        Some((i, t)) if *i == idx => t.clone(),
        _ => value.to_string(),
    };
    let field = Rect::from_min_max(rect.min + Vec2::new(4.0, 2.0), Pos2::new(arrows.min.x - 1.0, rect.max.y - 2.0));
    let resp = ui.put(field, egui::TextEdit::singleline(&mut text).frame(egui::Frame::NONE).font(FontId::proportional(UI_FONT)).text_color(prop_text()));
    if resp.has_focus() {
        *edit = Some((idx, text.clone()));
        let (wheel, enter) = ui.input(|i| (i.smooth_scroll_delta.y, i.key_pressed(egui::Key::Enter)));
        if wheel != 0.0 {
            out = Some((value + wheel.signum() as i32).clamp(0, max));
        }
        if enter {
            out = text.trim().parse::<i32>().ok().map(|v| v.clamp(0, max));
        }
    }
    if resp.lost_focus() {
        if out.is_none() {
            out = text.trim().parse::<i32>().ok().map(|v| v.clamp(0, max));
        }
        if matches!(edit, Some((i, _)) if *i == idx) {
            *edit = None;
        }
    }
    out.filter(|v| *v != value)
}

// ------------------------------------------------------------ Modern Select Color (Optional Addon)

const MODERN_DIALOG_WIDTH: f32 = 364.0;
const MODERN_PADDING: f32 = 14.0;
const MODERN_HEADER_H: f32 = 38.0;
const MODERN_SWATCH_SIZE: f32 = 22.0;
const MODERN_SWATCH_GAP: f32 = 6.5;
const MODERN_SWATCHES_PER_ROW: usize = 12;

/// Harmonious quick-pick swatches spanning Studio neutrals and vibrant accents.
const QUICK_SWATCHES: [[u8; 3]; 12] = [
    [255, 255, 255],
    [163, 162, 165],
    [75, 78, 86],
    [27, 29, 34],
    [239, 68, 68],
    [249, 115, 22],
    [234, 179, 8],
    [34, 197, 94],
    [6, 182, 212],
    [59, 130, 246],
    [139, 92, 246],
    [236, 72, 153],
];

fn modern_dialog_size(saved_count: usize) -> Vec2 {
    // 1 row fits up to 11 saved colors + the `+` save button (= 12 cells).
    let saved_rows = (saved_count + 1).div_ceil(MODERN_SWATCHES_PER_ROW).max(1);
    let extra_rows = saved_rows.saturating_sub(1) as f32;
    let h = 532.0 + extra_rows * (MODERN_SWATCH_SIZE + 6.0);
    Vec2::new(MODERN_DIALOG_WIDTH, h)
}

fn modern_dialog_origin(ctx: &egui::Context, size: Vec2) -> Pos2 {
    let s = ctx.content_rect();
    Pos2::new(
        (s.center().x - size.x * 0.5).round(),
        (s.center().y - size.y * 0.5).round(),
    )
}

fn clamp_modern_origin(ctx: &egui::Context, pos: Pos2, size: Vec2) -> Pos2 {
    let s = ctx.content_rect();
    let min_x = s.min.x;
    let max_x = (s.max.x - size.x).max(min_x);
    let min_y = s.min.y;
    let max_y = (s.max.y - size.y).max(min_y);
    Pos2::new(pos.x.clamp(min_x, max_x).round(), pos.y.clamp(min_y, max_y).round())
}

fn save_custom_color(custom: &mut [Option<[u8; 3]>; 16], rgb: [u8; 3]) {
    if custom.iter().any(|c| *c == Some(rgb)) {
        return;
    }
    if let Some(slot) = custom.iter_mut().find(|c| c.is_none()) {
        *slot = Some(rgb);
    } else {
        custom.rotate_left(1);
        custom[15] = Some(rgb);
    }
}

fn blend_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    Color32::from_rgb(
        (a.r() as f32 * inv + b.r() as f32 * t).round() as u8,
        (a.g() as f32 * inv + b.g() as f32 * t).round() as u8,
        (a.b() as f32 * inv + b.b() as f32 * t).round() as u8,
    )
}

fn modern_color_dialog_ui(
    ctx: &egui::Context,
    d: &mut ColorDialog,
    custom: &mut [Option<[u8; 3]>; 16],
    frame: u64,
) -> DialogOut {
    let mut out = DialogOut::None;
    let saved_count = custom.iter().filter(|c| c.is_some()).count();
    let size = modern_dialog_size(saved_count);
    let initial = *d
        .modern_pos
        .get_or_insert_with(|| modern_dialog_origin(ctx, size));
    let o = clamp_modern_origin(ctx, initial, size);
    d.modern_pos = Some(o);

    let sv_tex = d.sv_square_texture(ctx);
    let hue_tex = d.hue_strip_texture(ctx);

    if let Some(rgb) = poll_screen_pick(ctx, d) {
        out = DialogOut::Changed(rgb);
    }

    let was_editing_text = d.edit.is_some() || ctx.egui_wants_keyboard_input();

    // Subtle dimmed backdrop scrim that blocks clicks behind the modal (and catches screen-pick clicks).
    let screen = ctx.content_rect();
    let backdrop = egui::Area::new(egui::Id::new("color_dialog_block"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
            let scrim = if theme::is_dark() {
                Color32::from_rgba_unmultiplied(0, 0, 0, 105)
            } else {
                Color32::from_rgba_unmultiplied(15, 20, 32, 60)
            };
            ui.painter().rect_filled(rect, 0.0, scrim);
            resp
        });
    if d.picking && backdrop.inner.clicked() {
        if let Some(p) = backdrop.inner.interact_pointer_pos() {
            d.pick_at = Some(p);
            d.picking = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
        }
    }

    let now = ctx.input(|i| i.time);
    let just_copied = d.copied_until.is_some_and(|until| now < until);
    if just_copied {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }

    let bg_panel = theme::panel();
    let bg_surface = theme::panel_dark();
    let bg_control = theme::panel_alt();
    let bg_hover = theme::hover_bg();
    let border = theme::divider();
    let fg = theme::text();
    let fg_dim = theme::text_dim();
    let accent = theme::accent();
    let select = theme::select();
    let select_bg = theme::select_bg();
    let is_dark = theme::is_dark();

    let uv_full = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    let inner_w = size.x - MODERN_PADDING * 2.0;

    egui::Area::new(egui::Id::new("color_dialog_modern"))
        .order(egui::Order::Foreground)
        .fixed_pos(o)
        .show(ctx, |ui| {
            ui.ctx().move_to_top(ui.layer_id());
            let full = Rect::from_min_size(o, size);
            let (_, _) = ui.allocate_exact_size(size, Sense::click());
            let p = ui.painter().clone();

            // Soft layered elevation shadow.
            let shadow_outer = if is_dark {
                Color32::from_rgba_unmultiplied(0, 0, 0, 56)
            } else {
                Color32::from_rgba_unmultiplied(15, 23, 42, 26)
            };
            let shadow_inner = if is_dark {
                Color32::from_rgba_unmultiplied(0, 0, 0, 88)
            } else {
                Color32::from_rgba_unmultiplied(15, 23, 42, 42)
            };
            p.rect_filled(full.translate(Vec2::new(0.0, 4.0)).expand(4.0), CornerRadius::same(13), shadow_outer);
            p.rect_filled(full.translate(Vec2::new(0.0, 2.0)).expand(1.5), CornerRadius::same(11), shadow_inner);

            // Modal card surface + crisp border.
            p.rect_filled(full, CornerRadius::same(10), bg_panel);
            p.rect_stroke(full, CornerRadius::same(10), Stroke::new(1.0, border), StrokeKind::Inside);

            // --- Header bar (draggable) ---
            let header = Rect::from_min_size(full.min, Vec2::new(size.x, MODERN_HEADER_H));
            let close_btn = Rect::from_center_size(
                Pos2::new(header.max.x - 19.0, header.center().y),
                Vec2::splat(24.0),
            );
            let drag_rect = Rect::from_min_max(header.min, Pos2::new(close_btn.min.x - 6.0, header.max.y));
            let drag_resp = ui.interact(drag_rect, ui.id().with("modern_title_drag"), Sense::drag());
            if drag_resp.dragged() {
                d.modern_pos = Some(clamp_modern_origin(ctx, o + drag_resp.drag_delta(), size));
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            } else if drag_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }

            let icon_r = Rect::from_center_size(
                Pos2::new(header.min.x + MODERN_PADDING + 8.0, header.center().y),
                Vec2::splat(15.0),
            );
            ti::paint(&p, icon_r, "palette", accent);
            p.text(
                Pos2::new(icon_r.max.x + 8.0, header.center().y),
                Align2::LEFT_CENTER,
                "Select Color",
                FontId::new(13.5, FontFamily::Name("bold".into())),
                fg,
            );

            let close_resp = ui.interact(close_btn, ui.id().with("modern_close"), Sense::click());
            if close_resp.hovered() {
                p.rect_filled(close_btn, CornerRadius::same(6), bg_hover);
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            ti::paint(
                &p,
                Rect::from_center_size(close_btn.center(), Vec2::splat(14.0)),
                "x",
                if close_resp.hovered() { fg } else { fg_dim },
            );
            if close_resp.clicked() {
                out = DialogOut::Cancel;
            }

            p.line_segment(
                [Pos2::new(full.min.x + 1.0, header.max.y), Pos2::new(full.max.x - 1.0, header.max.y)],
                Stroke::new(1.0, border),
            );

            let x0 = full.min.x + MODERN_PADDING;
            let mut y = header.max.y + 12.0;

            // --- 1. Large Smooth 2D Saturation / Value Square ---
            let sv_rect = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(inner_w, 164.0));
            p.add(
                egui::epaint::RectShape::filled(sv_rect, CornerRadius::same(6), Color32::WHITE)
                    .with_texture(sv_tex, uv_full),
            );
            p.rect_stroke(
                sv_rect,
                CornerRadius::same(6),
                Stroke::new(1.0, if is_dark { Color32::from_white_alpha(24) } else { border }),
                StrokeKind::Inside,
            );
            let sv_resp = ui.interact(sv_rect, ui.id().with("modern_sv"), Sense::click_and_drag());
            if sv_resp.hovered() || sv_resp.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
            }
            if let Some(q) = sv_resp
                .interact_pointer_pos()
                .filter(|_| sv_resp.is_pointer_button_down_on() || sv_resp.clicked())
            {
                let sat = (((q.x - sv_rect.min.x) / sv_rect.width()).clamp(0.0, 1.0) * 255.0).round() as i32;
                let val = ((1.0 - (q.y - sv_rect.min.y) / sv_rect.height()).clamp(0.0, 1.0) * 255.0).round() as i32;
                if sat != d.hsv.1 || val != d.hsv.2 {
                    d.set_hsv(d.hsv.0, sat, val);
                    d.edit = None;
                    out = DialogOut::Changed(d.rgb);
                }
            }
            let sv_handle = Pos2::new(
                sv_rect.min.x + (d.hsv.1 as f32 / 255.0) * sv_rect.width(),
                sv_rect.min.y + ((255 - d.hsv.2) as f32 / 255.0) * sv_rect.height(),
            );
            let cur_color = Color32::from_rgb(d.rgb[0], d.rgb[1], d.rgb[2]);
            let sv_r = if sv_resp.dragged() { 7.5 } else { 6.5 };
            p.circle_filled(sv_handle + Vec2::new(0.0, 1.0), sv_r + 1.5, Color32::from_black_alpha(95));
            p.circle_filled(sv_handle, sv_r, cur_color);
            p.circle_stroke(sv_handle, sv_r, Stroke::new(2.0, Color32::WHITE));
            p.circle_stroke(sv_handle, sv_r + 1.25, Stroke::new(0.75, Color32::from_black_alpha(120)));

            y = sv_rect.max.y + 10.0;

            // --- 2. Horizontal Hue Rainbow Slider ---
            let hue_hit = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(inner_w, 20.0));
            let hue_track = Rect::from_center_size(hue_hit.center(), Vec2::new(inner_w, 12.0));
            p.add(
                egui::epaint::RectShape::filled(hue_track, CornerRadius::same(6), Color32::WHITE)
                    .with_texture(hue_tex, uv_full),
            );
            p.rect_stroke(
                hue_track,
                CornerRadius::same(6),
                Stroke::new(1.0, if is_dark { Color32::from_white_alpha(24) } else { border }),
                StrokeKind::Inside,
            );
            let hue_resp = ui.interact(hue_hit, ui.id().with("modern_hue"), Sense::click_and_drag());
            if hue_resp.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            } else if hue_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if let Some(q) = hue_resp
                .interact_pointer_pos()
                .filter(|_| hue_resp.is_pointer_button_down_on() || hue_resp.clicked())
            {
                let hue = (((q.x - hue_track.min.x) / hue_track.width()).clamp(0.0, 1.0) * 359.0).round() as i32;
                if hue != d.hsv.0 {
                    d.set_hsv(hue, d.hsv.1, d.hsv.2);
                    d.edit = None;
                    out = DialogOut::Changed(d.rgb);
                }
            }
            let pure_hue = hsv_to_rgb(d.hsv.0, 255, 255);
            let hue_knob = Pos2::new(
                hue_track.min.x + (d.hsv.0 as f32 / 359.0) * hue_track.width(),
                hue_track.center().y,
            );
            let hue_r = if hue_resp.dragged() { 8.5 } else { 7.5 };
            p.circle_filled(hue_knob + Vec2::new(0.0, 1.0), hue_r + 1.0, Color32::from_black_alpha(90));
            p.circle_filled(hue_knob, hue_r, Color32::from_rgb(pure_hue[0], pure_hue[1], pure_hue[2]));
            p.circle_stroke(hue_knob, hue_r, Stroke::new(2.0, Color32::WHITE));
            p.circle_stroke(hue_knob, hue_r + 1.25, Stroke::new(0.75, Color32::from_black_alpha(120)));

            y = hue_hit.max.y + 10.0;

            // --- 3. Live Before / After Comparison Swatch + Hex Input + Copy + Eyedropper ---
            let label_font = FontId::proportional(11.0);
            let swatch_w = 104.0;
            let half_w = swatch_w * 0.5;
            let hex_x = x0 + swatch_w + 10.0;
            let hex_w = inner_w - swatch_w - 10.0 - 30.0 - 6.0 - 30.0 - 6.0;

            p.text(Pos2::new(x0 + half_w * 0.5, y + 6.0), Align2::CENTER_CENTER, "Before", label_font.clone(), fg_dim);
            p.text(Pos2::new(x0 + half_w * 1.5, y + 6.0), Align2::CENTER_CENTER, "After", label_font.clone(), fg_dim);
            p.text(Pos2::new(hex_x, y + 6.0), Align2::LEFT_CENTER, "Hex", label_font.clone(), fg_dim);
            y += 16.0;

            let row_h = 30.0;
            let before_rect = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(half_w, row_h));
            let after_rect = Rect::from_min_size(Pos2::new(x0 + half_w, y), Vec2::new(half_w, row_h));
            let pair_rect = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(swatch_w, row_h));

            let orig_col = Color32::from_rgb(d.initial_rgb[0], d.initial_rgb[1], d.initial_rgb[2]);
            p.rect_filled(before_rect, CornerRadius { nw: 6, sw: 6, ne: 0, se: 0 }, orig_col);
            p.rect_filled(after_rect, CornerRadius { nw: 0, sw: 0, ne: 6, se: 6 }, cur_color);
            p.line_segment(
                [Pos2::new(before_rect.max.x, pair_rect.min.y + 1.0), Pos2::new(before_rect.max.x, pair_rect.max.y - 1.0)],
                Stroke::new(1.0, Color32::from_black_alpha(60)),
            );
            p.rect_stroke(pair_rect, CornerRadius::same(6), Stroke::new(1.0, border), StrokeKind::Inside);

            let before_resp = ui
                .interact(before_rect, ui.id().with("modern_before_swatch"), Sense::click())
                .on_hover_text(format!(
                    "Click to revert to original (#{:02X}{:02X}{:02X})",
                    d.initial_rgb[0], d.initial_rgb[1], d.initial_rgb[2]
                ));
            if before_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                p.rect_stroke(
                    before_rect.shrink(1.0),
                    CornerRadius { nw: 5, sw: 5, ne: 0, se: 0 },
                    Stroke::new(1.5, select),
                    StrokeKind::Inside,
                );
            }
            if before_resp.clicked() && d.rgb != d.initial_rgb {
                d.set_rgb(d.initial_rgb);
                d.edit = None;
                out = DialogOut::Changed(d.rgb);
            }

            // Hex input box (#RRGGBB)
            let hex_rect = Rect::from_min_size(Pos2::new(hex_x, y), Vec2::new(hex_w, row_h));
            let shown_hex = format!("#{:02X}{:02X}{:02X}", d.rgb[0], d.rgb[1], d.rgb[2]);
            let mut hex_text = match &d.edit {
                Some((6, t)) => t.clone(),
                _ => shown_hex.clone(),
            };
            let hex_focused = matches!(d.edit, Some((6, _)));
            p.rect_filled(hex_rect, CornerRadius::same(6), bg_surface);
            p.rect_stroke(
                hex_rect,
                CornerRadius::same(6),
                Stroke::new(1.0, if hex_focused { select } else { border }),
                StrokeKind::Inside,
            );
            let hex_inner = Rect::from_min_max(
                hex_rect.min + Vec2::new(8.0, 5.0),
                hex_rect.max - Vec2::new(6.0, 5.0),
            );
            let hex_resp = ui.put(
                hex_inner,
                egui::TextEdit::singleline(&mut hex_text)
                    .frame(egui::Frame::NONE)
                    .font(FontId::monospace(12.5))
                    .text_color(fg),
            );
            if hex_resp.has_focus() {
                if hex_resp.changed() {
                    if let Some(c) = parse_hex(&hex_text) {
                        if c != d.rgb {
                            d.set_rgb(c);
                            out = DialogOut::Changed(d.rgb);
                        }
                    }
                }
                d.edit = Some((6, hex_text.clone()));
            }
            if hex_resp.lost_focus() {
                if let Some(c) = parse_hex(&hex_text) {
                    if c != d.rgb {
                        d.set_rgb(c);
                        out = DialogOut::Changed(d.rgb);
                    }
                }
                if matches!(d.edit, Some((6, _))) {
                    d.edit = None;
                }
            }

            // Copy Hex button
            let copy_rect = Rect::from_min_size(Pos2::new(hex_rect.max.x + 6.0, y), Vec2::splat(row_h));
            let copy_resp = ui
                .interact(copy_rect, ui.id().with("modern_copy_hex"), Sense::click())
                .on_hover_text(if just_copied { "Copied!" } else { "Copy hex code" });
            p.rect_filled(
                copy_rect,
                CornerRadius::same(6),
                if copy_resp.hovered() { bg_hover } else { bg_control },
            );
            p.rect_stroke(
                copy_rect,
                CornerRadius::same(6),
                Stroke::new(1.0, if just_copied { theme::success() } else { border }),
                StrokeKind::Inside,
            );
            if copy_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            ti::paint(
                &p,
                Rect::from_center_size(copy_rect.center(), Vec2::splat(15.0)),
                if just_copied { "check" } else { "copy" },
                if just_copied { theme::success() } else { fg },
            );
            if copy_resp.clicked() {
                ctx.copy_text(shown_hex);
                d.copied_until = Some(now + 1.4);
            }

            // Eyedropper button
            let eye_rect = Rect::from_min_size(Pos2::new(copy_rect.max.x + 6.0, y), Vec2::splat(row_h));
            let eye_resp = ui
                .interact(eye_rect, ui.id().with("modern_eyedropper"), Sense::click())
                .on_hover_text("Pick screen color");
            let eye_bg = if d.picking {
                select_bg
            } else if eye_resp.hovered() {
                bg_hover
            } else {
                bg_control
            };
            p.rect_filled(eye_rect, CornerRadius::same(6), eye_bg);
            p.rect_stroke(
                eye_rect,
                CornerRadius::same(6),
                Stroke::new(1.0, if d.picking { select } else { border }),
                StrokeKind::Inside,
            );
            if eye_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let eye_fg = if d.picking {
                if is_dark { theme::selection_text() } else { fg }
            } else {
                fg
            };
            ti::paint(
                &p,
                Rect::from_center_size(eye_rect.center(), Vec2::splat(15.0)),
                "color-picker",
                eye_fg,
            );
            if eye_resp.clicked() {
                d.picking = !d.picking;
            }

            y += row_h + 12.0;

            // --- 4. Segmented RGB / HSV Switcher + Scrubbable Numeric Fields ---
            let seg_track = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(96.0, 22.0));
            p.rect_filled(seg_track, CornerRadius::same(5), bg_surface);
            p.rect_stroke(seg_track, CornerRadius::same(5), Stroke::new(1.0, border), StrokeKind::Inside);

            for (idx, (mode, lbl)) in [(ColorInputMode::Rgb, "RGB"), (ColorInputMode::Hsv, "HSV")].iter().enumerate() {
                let seg_w = seg_track.width() * 0.5;
                let seg_r = Rect::from_min_size(
                    Pos2::new(seg_track.min.x + idx as f32 * seg_w, seg_track.min.y),
                    Vec2::new(seg_w, seg_track.height()),
                )
                .shrink(2.0);
                let active = d.modern_mode == *mode;
                let seg_resp = ui.interact(seg_r, ui.id().with(("modern_mode", idx)), Sense::click());
                if seg_resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if active {
                    p.rect_filled(seg_r, CornerRadius::same(4), select_bg);
                    p.rect_stroke(seg_r, CornerRadius::same(4), Stroke::new(0.75, select), StrokeKind::Inside);
                } else if seg_resp.hovered() {
                    p.rect_filled(seg_r, CornerRadius::same(4), bg_hover);
                }
                let txt_col = if active {
                    if is_dark { theme::selection_text() } else { fg }
                } else {
                    fg_dim
                };
                p.text(
                    seg_r.center(),
                    Align2::CENTER_CENTER,
                    *lbl,
                    FontId::new(11.0, if active { FontFamily::Name("bold".into()) } else { FontFamily::Proportional }),
                    txt_col,
                );
                if seg_resp.clicked() && !active {
                    d.modern_mode = *mode;
                    d.edit = None;
                }
            }

            p.text(
                Pos2::new(x0 + inner_w, seg_track.center().y),
                Align2::RIGHT_CENTER,
                "Drag or click to edit",
                FontId::proportional(10.5),
                fg_dim,
            );

            y = seg_track.max.y + 7.0;

            let field_gap = 8.0;
            let field_w = (inner_w - field_gap * 2.0) / 3.0;
            let field_h = 28.0;
            let channels: [(&str, i32, i32, bool); 3] = match d.modern_mode {
                ColorInputMode::Rgb => [
                    ("R", d.rgb[0] as i32, 255, false),
                    ("G", d.rgb[1] as i32, 255, false),
                    ("B", d.rgb[2] as i32, 255, false),
                ],
                ColorInputMode::Hsv => [
                    ("H", d.hsv.0, 359, true),
                    ("S", d.hsv.1, 255, false),
                    ("V", d.hsv.2, 255, false),
                ],
            };

            let mut channel_change: Option<(usize, i32)> = None;
            for (idx, (prefix, cur_val, max_val, wrap)) in channels.iter().enumerate() {
                let rect = Rect::from_min_size(
                    Pos2::new(x0 + idx as f32 * (field_w + field_gap), y),
                    Vec2::new(field_w, field_h),
                );
                if let Some(new_val) = modern_channel_field(
                    ui,
                    rect,
                    idx,
                    prefix,
                    *cur_val,
                    *max_val,
                    *wrap,
                    &mut d.scrub_accum,
                ) {
                    channel_change = Some((idx, new_val));
                }
            }
            if let Some((idx, v)) = channel_change {
                match d.modern_mode {
                    ColorInputMode::Rgb => {
                        let mut c = d.rgb;
                        c[idx] = v.clamp(0, 255) as u8;
                        d.set_rgb(c);
                    }
                    ColorInputMode::Hsv => match idx {
                        0 => d.set_hsv(v, d.hsv.1, d.hsv.2),
                        1 => d.set_hsv(d.hsv.0, v, d.hsv.2),
                        _ => d.set_hsv(d.hsv.0, d.hsv.1, v),
                    },
                }
                d.edit = None;
                out = DialogOut::Changed(d.rgb);
            }

            y += field_h + 12.0;

            // --- 5. Quick Swatches + Saved Custom Swatches ---
            p.text(Pos2::new(x0, y + 6.0), Align2::LEFT_CENTER, "Quick Swatches", label_font.clone(), fg_dim);
            y += 16.0;

            for (idx, &sw) in QUICK_SWATCHES.iter().enumerate() {
                let sw_rect = Rect::from_min_size(
                    Pos2::new(x0 + idx as f32 * (MODERN_SWATCH_SIZE + MODERN_SWATCH_GAP), y),
                    Vec2::splat(MODERN_SWATCH_SIZE),
                );
                if paint_modern_swatch(ui, sw_rect, ui.id().with(("quick_sw", idx)), sw, sw == d.rgb) {
                    d.set_rgb(sw);
                    d.edit = None;
                    out = DialogOut::Changed(d.rgb);
                }
            }

            y += MODERN_SWATCH_SIZE + 10.0;

            p.text(Pos2::new(x0, y + 6.0), Align2::LEFT_CENTER, "Saved Colors", label_font, fg_dim);
            y += 16.0;

            let saved_entries: Vec<(usize, [u8; 3])> = custom
                .iter()
                .enumerate()
                .filter_map(|(slot, c)| c.map(|rgb| (slot, rgb)))
                .collect();
            let mut remove_slot: Option<usize> = None;
            for (vis_idx, (slot, sw)) in saved_entries.iter().enumerate() {
                let col_idx = vis_idx % MODERN_SWATCHES_PER_ROW;
                let row_idx = vis_idx / MODERN_SWATCHES_PER_ROW;
                let sw_rect = Rect::from_min_size(
                    Pos2::new(
                        x0 + col_idx as f32 * (MODERN_SWATCH_SIZE + MODERN_SWATCH_GAP),
                        y + row_idx as f32 * (MODERN_SWATCH_SIZE + 6.0),
                    ),
                    Vec2::splat(MODERN_SWATCH_SIZE),
                );
                let resp = ui
                    .interact(sw_rect, ui.id().with(("saved_sw", *slot)), Sense::click())
                    .on_hover_text(format!("#{:02X}{:02X}{:02X} · Right-click to remove", sw[0], sw[1], sw[2]));
                draw_swatch_visual(&p, sw_rect, *sw, *sw == d.rgb, resp.hovered());
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    d.set_rgb(*sw);
                    d.edit = None;
                    out = DialogOut::Changed(d.rgb);
                } else if resp.secondary_clicked() {
                    remove_slot = Some(*slot);
                }
            }
            if let Some(slot) = remove_slot {
                custom[slot] = None;
            }

            // `+` button to save current color
            let add_idx = saved_entries.len();
            let add_col = add_idx % MODERN_SWATCHES_PER_ROW;
            let add_row = add_idx / MODERN_SWATCHES_PER_ROW;
            let add_rect = Rect::from_min_size(
                Pos2::new(
                    x0 + add_col as f32 * (MODERN_SWATCH_SIZE + MODERN_SWATCH_GAP),
                    y + add_row as f32 * (MODERN_SWATCH_SIZE + 6.0),
                ),
                Vec2::splat(MODERN_SWATCH_SIZE),
            );
            let add_resp = ui
                .interact(add_rect, ui.id().with("modern_add_custom"), Sense::click())
                .on_hover_text("Save current color");
            p.rect_filled(
                add_rect,
                CornerRadius::same(5),
                if add_resp.hovered() { bg_hover } else { bg_control },
            );
            p.rect_stroke(
                add_rect,
                CornerRadius::same(5),
                Stroke::new(1.0, if add_resp.hovered() { select } else { border }),
                StrokeKind::Inside,
            );
            if add_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            ti::paint(
                &p,
                Rect::from_center_size(add_rect.center(), Vec2::splat(13.0)),
                "plus",
                if add_resp.hovered() { fg } else { fg_dim },
            );
            if add_resp.clicked() {
                save_custom_color(custom, d.rgb);
            }
            if saved_entries.is_empty() {
                p.text(
                    Pos2::new(add_rect.max.x + 8.0, add_rect.center().y),
                    Align2::LEFT_CENTER,
                    "Click + to save current color",
                    FontId::proportional(11.0),
                    fg_dim,
                );
            }

            // --- 6. Clean Footer with Cancel + Accent OK ---
            let footer_h = 52.0;
            let footer_top = full.max.y - footer_h;
            p.line_segment(
                [Pos2::new(full.min.x + 1.0, footer_top), Pos2::new(full.max.x - 1.0, footer_top)],
                Stroke::new(1.0, border),
            );

            let footer_mid_y = footer_top + footer_h * 0.5;
            if d.picking {
                p.text(
                    Pos2::new(x0, footer_mid_y),
                    Align2::LEFT_CENTER,
                    "Click anywhere to pick…",
                    FontId::proportional(11.5),
                    select,
                );
            } else {
                let summary = match d.modern_mode {
                    ColorInputMode::Rgb => format!("HSV {}°, {}, {}", d.hsv.0, d.hsv.1, d.hsv.2),
                    ColorInputMode::Hsv => format!("RGB {}, {}, {}", d.rgb[0], d.rgb[1], d.rgb[2]),
                };
                p.text(
                    Pos2::new(x0, footer_mid_y),
                    Align2::LEFT_CENTER,
                    summary,
                    FontId::monospace(11.0),
                    fg_dim,
                );
            }

            let btn_w = 74.0;
            let btn_h = 30.0;
            let ok_rect = Rect::from_center_size(
                Pos2::new(full.max.x - MODERN_PADDING - btn_w * 0.5, footer_mid_y),
                Vec2::new(btn_w, btn_h),
            );
            let cancel_rect = Rect::from_center_size(
                Pos2::new(ok_rect.min.x - 8.0 - btn_w * 0.5, footer_mid_y),
                Vec2::new(btn_w, btn_h),
            );

            let cancel_resp = ui.interact(cancel_rect, ui.id().with("modern_cancel"), Sense::click());
            p.rect_filled(
                cancel_rect,
                CornerRadius::same(6),
                if cancel_resp.hovered() { bg_hover } else { bg_control },
            );
            p.rect_stroke(cancel_rect, CornerRadius::same(6), Stroke::new(1.0, border), StrokeKind::Inside);
            if cancel_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            p.text(cancel_rect.center(), Align2::CENTER_CENTER, "Cancel", FontId::proportional(12.5), fg);
            if cancel_resp.clicked() {
                out = DialogOut::Cancel;
            }

            let ok_resp = ui.interact(ok_rect, ui.id().with("modern_ok"), Sense::click());
            let ok_fill = if ok_resp.hovered() {
                blend_color(accent, if is_dark { Color32::WHITE } else { Color32::BLACK }, 0.12)
            } else {
                accent
            };
            p.rect_filled(ok_rect, CornerRadius::same(6), ok_fill);
            if ok_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            p.text(
                ok_rect.center(),
                Align2::CENTER_CENTER,
                "OK",
                FontId::new(12.5, FontFamily::Name("bold".into())),
                theme::text_on(ok_fill),
            );
            if ok_resp.clicked() {
                out = DialogOut::Ok;
            }
        });

    let (esc, enter) = ctx.input(|i| (i.key_pressed(egui::Key::Escape), i.key_pressed(egui::Key::Enter)));
    if frame > d.opened_frame && !was_editing_text && d.edit.is_none() {
        if esc {
            if d.picking {
                d.picking = false;
            } else {
                out = DialogOut::Cancel;
            }
        } else if enter {
            out = DialogOut::Ok;
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn modern_channel_field(
    ui: &mut egui::Ui,
    rect: Rect,
    idx: usize,
    prefix: &str,
    value: i32,
    max: i32,
    wrap: bool,
    scrub_accum: &mut f32,
) -> Option<i32> {
    let p = ui.painter().clone();
    p.rect_filled(rect, CornerRadius::same(6), theme::panel_dark());
    let badge_w = 24.0;
    let badge_rect = Rect::from_min_size(rect.min, Vec2::new(badge_w, rect.height()));
    let val_rect = Rect::from_min_max(Pos2::new(badge_rect.max.x + 2.0, rect.min.y + 2.0), rect.max - Vec2::new(4.0, 2.0));

    let badge_resp = ui.interact(badge_rect, ui.id().with(("modern_ch_scrub", idx)), Sense::drag());
    let mut new_val = value;
    let mut changed = false;

    if badge_resp.hovered() || badge_resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    if badge_resp.drag_started() {
        *scrub_accum = 0.0;
    }
    if badge_resp.dragged() {
        *scrub_accum += badge_resp.drag_delta().x * 0.65;
        let steps = scrub_accum.trunc() as i32;
        if steps != 0 {
            *scrub_accum -= steps as f32;
            new_val = if wrap {
                (value + steps).rem_euclid(max + 1)
            } else {
                (value + steps).clamp(0, max)
            };
            if new_val != value {
                changed = true;
            }
        }
    }

    let mut drag_val = new_val;
    let dv_resp = ui.scope_builder(egui::UiBuilder::new().max_rect(val_rect), |ui| {
        let vis = &mut ui.style_mut().visuals;
        vis.widgets.inactive.bg_fill = Color32::TRANSPARENT;
        vis.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        vis.widgets.inactive.bg_stroke = Stroke::NONE;
        vis.widgets.hovered.bg_fill = Color32::TRANSPARENT;
        vis.widgets.hovered.weak_bg_fill = Color32::TRANSPARENT;
        vis.widgets.hovered.bg_stroke = Stroke::NONE;
        vis.widgets.active.bg_fill = Color32::TRANSPARENT;
        vis.widgets.active.weak_bg_fill = Color32::TRANSPARENT;
        vis.widgets.active.bg_stroke = Stroke::NONE;
        ui.style_mut().override_font_id = Some(FontId::monospace(12.5));
        ui.centered_and_justified(|ui| {
            let mut dv = egui::DragValue::new(&mut drag_val).speed(0.5);
            if !wrap {
                dv = dv.range(0..=max);
            } else {
                dv = dv.range(-360..=720);
            }
            ui.add(dv)
        })
        .inner
    }).inner;

    if dv_resp.changed() {
        let clamped = if wrap {
            drag_val.rem_euclid(max + 1)
        } else {
            drag_val.clamp(0, max)
        };
        if clamped != value {
            new_val = clamped;
            changed = true;
        }
    }

    let active = badge_resp.dragged() || dv_resp.dragged() || dv_resp.has_focus();
    let hovered = badge_resp.hovered() || dv_resp.hovered();
    p.rect_filled(
        badge_rect.shrink(1.0),
        CornerRadius { nw: 5, sw: 5, ne: 0, se: 0 },
        if active { theme::select_bg() } else { theme::panel_alt() },
    );
    p.line_segment(
        [Pos2::new(badge_rect.max.x, rect.min.y + 1.0), Pos2::new(badge_rect.max.x, rect.max.y - 1.0)],
        Stroke::new(1.0, theme::divider()),
    );
    p.text(
        badge_rect.center(),
        Align2::CENTER_CENTER,
        prefix,
        FontId::new(11.0, FontFamily::Name("bold".into())),
        if active {
            if theme::is_dark() { theme::selection_text() } else { theme::text() }
        } else {
            theme::text_dim()
        },
    );
    p.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0, if active { theme::select() } else if hovered { theme::text_dim() } else { theme::divider() }),
        StrokeKind::Inside,
    );

    changed.then_some(new_val)
}

fn draw_swatch_visual(p: &egui::Painter, rect: Rect, rgb: [u8; 3], selected: bool, hovered: bool) {
    let col = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
    p.rect_filled(rect, CornerRadius::same(5), col);
    let stroke = if selected {
        Stroke::new(2.0, theme::select())
    } else if hovered {
        Stroke::new(1.5, theme::text())
    } else {
        Stroke::new(1.0, if theme::is_dark() { Color32::from_white_alpha(28) } else { theme::divider() })
    };
    p.rect_stroke(rect, CornerRadius::same(5), stroke, StrokeKind::Inside);
    if selected {
        p.rect_stroke(rect.shrink(2.0), CornerRadius::same(3), Stroke::new(1.0, Color32::WHITE), StrokeKind::Inside);
    }
}

fn paint_modern_swatch(
    ui: &mut egui::Ui,
    rect: Rect,
    id: egui::Id,
    rgb: [u8; 3],
    selected: bool,
) -> bool {
    let resp = ui
        .interact(rect, id, Sense::click())
        .on_hover_text(format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]));
    draw_swatch_visual(ui.painter(), rect, rgb, selected, resp.hovered());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Studio's palette fills the honeycomb in order; Qt's basic colours and
    /// HSV match the captured dialog (grey 163, 162, 165 is hue 260, sat 5).
    #[test]
    fn studio_layouts() {
        let cells = popup_cells();
        assert_eq!(cells.len(), 139);
        assert_eq!(cells[0].0, 141);
        assert!((cells[57].1.x - 17.0).abs() < 0.5 && (cells[57].1.y - 166.9).abs() < 0.5);
        assert_eq!(cells[126].0, 365);
        assert_eq!(basic_color(0, 1), [170, 0, 0]);
        assert_eq!(basic_color(4, 3), [255, 85, 127]);
        assert_eq!(rgb_to_hsv([163, 162, 165]), (260, 5, 165));
        assert_eq!(hsv_to_rgb(0, 255, 255), [255, 0, 0]);
        assert_eq!(parse_hex("#a3a2a5"), Some([163, 162, 165]));
    }

    #[test]
    fn dialog_origin_clamps_inside_viewport() {
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            ..Default::default()
        };
        let mut clamped_tl = Pos2::ZERO;
        let mut clamped_br = Pos2::ZERO;
        let mut dialog_pos = Pos2::ZERO;
        ctx.run_ui(raw, |_| {
            clamped_tl = clamp_dialog_origin(&ctx, Pos2::new(-100.0, -50.0));
            clamped_br = clamp_dialog_origin(&ctx, Pos2::new(5000.0, 5000.0));
            let mut d = ColorDialog::new("Color", Vec::new(), [10, 20, 30], 1);
            d.pos = Some(Pos2::new(120.0, 150.0));
            dialog_pos = d.origin(&ctx);
        })
        .textures_delta
        .clear();
        assert_eq!(clamped_tl, Pos2::new(0.0, TITLE_H));
        assert_eq!(clamped_br, Pos2::new(1280.0 - DIALOG_SIZE.x, 800.0 - DIALOG_SIZE.y));
        assert_eq!(dialog_pos, Pos2::new(120.0, 150.0));
    }

    #[test]
    fn modern_dialog_renders_centered_and_clamps_in_dark_and_light() {
        let _guard = crate::addons::THEME_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev_palette = theme::palette();

        let ctx = egui::Context::default();
        ti::install(&ctx);
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0));
        let mut d = ColorDialog::new("Color", Vec::new(), [51, 95, 255], 1);
        let mut custom = [None; 16];
        custom[0] = Some([239, 68, 68]);

        let expected_size = modern_dialog_size(1);
        let mut out_first = DialogOut::Cancel;
        let mut clamped_tl = Pos2::ZERO;
        let mut clamped_br = Pos2::ZERO;

        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(viewport),
                ..Default::default()
            },
            |_| {
                out_first = modern_color_dialog_ui(&ctx, &mut d, &mut custom, 1);
                clamped_tl = clamp_modern_origin(&ctx, Pos2::new(-80.0, -40.0), expected_size);
                clamped_br = clamp_modern_origin(&ctx, Pos2::new(5000.0, 5000.0), expected_size);
            },
        )
        .textures_delta
        .clear();

        assert!(matches!(out_first, DialogOut::None));
        assert_eq!(d.initial_rgb, [51, 95, 255]);
        assert_eq!(
            d.modern_pos,
            Some(Pos2::new(
                (640.0 - expected_size.x * 0.5).round(),
                (400.0 - expected_size.y * 0.5).round(),
            ))
        );
        assert_eq!(clamped_tl, Pos2::ZERO);
        assert_eq!(
            clamped_br,
            Pos2::new(1280.0 - expected_size.x, 800.0 - expected_size.y)
        );
        assert!(d.sv_texture.is_some());
        assert!(d.hue_texture.is_some());

        // Render under Light appearance as well.
        let mut light = theme::UiThemePalette::studio_dark();
        light.appearance = theme::Appearance::Light;
        light.panel = Color32::WHITE;
        light.text = Color32::from_rgb(27, 29, 34);
        theme::set_palette(&light);

        // Clicking Before swatch reverts to original color after a change.
        d.set_rgb([10, 200, 30]);
        let before_center = Pos2::new(
            d.modern_pos.unwrap().x + MODERN_PADDING + 26.0,
            d.modern_pos.unwrap().y + MODERN_HEADER_H + 12.0 + 164.0 + 10.0 + 20.0 + 10.0 + 16.0 + 15.0,
        );
        // Settle layout after the initial Area sizing pass + hover pointer on the swatch.
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(viewport),
                events: vec![egui::Event::PointerMoved(before_center)],
                ..Default::default()
            },
            |_| {
                let _ = modern_color_dialog_ui(&ctx, &mut d, &mut custom, 2);
            },
        )
        .textures_delta
        .clear();
        for (step, pressed) in [true, false].into_iter().enumerate() {
            let events = vec![
                egui::Event::PointerMoved(before_center),
                egui::Event::PointerButton {
                    pos: before_center,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ];
            let mut frame_out = DialogOut::None;
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(viewport),
                    events,
                    ..Default::default()
                },
                |_| {
                    frame_out = modern_color_dialog_ui(&ctx, &mut d, &mut custom, 3 + step as u64);
                },
            )
            .textures_delta
            .clear();
            if !pressed {
                assert!(
                    matches!(frame_out, DialogOut::Changed([51, 95, 255])),
                    "expected Changed([51, 95, 255]), got rgb={:?}, before_center={:?}, layer={:?}, modern_pos={:?}",
                    d.rgb,
                    before_center,
                    ctx.layer_id_at(before_center),
                    d.modern_pos
                );
            }
        }
        assert_eq!(d.rgb, [51, 95, 255]);

        // Pressing Enter confirms with DialogOut::Ok; Escape cancels with DialogOut::Cancel.
        let mut enter_out = DialogOut::None;
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(viewport),
                events: vec![egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |_| {
                enter_out = modern_color_dialog_ui(&ctx, &mut d, &mut custom, 3);
            },
        )
        .textures_delta
        .clear();
        assert!(matches!(enter_out, DialogOut::Ok));

        let mut esc_out = DialogOut::None;
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(viewport),
                events: vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |_| {
                esc_out = modern_color_dialog_ui(&ctx, &mut d, &mut custom, 4);
            },
        )
        .textures_delta
        .clear();
        assert!(matches!(esc_out, DialogOut::Cancel));

        theme::set_palette(&prev_palette);
    }

    #[test]
    fn save_custom_color_deduplicates_and_rotates_when_full() {
        let mut custom = [None; 16];
        save_custom_color(&mut custom, [10, 20, 30]);
        save_custom_color(&mut custom, [10, 20, 30]);
        assert_eq!(custom.iter().filter(|c| c.is_some()).count(), 1);
        assert_eq!(custom[0], Some([10, 20, 30]));

        for i in 1..16u8 {
            save_custom_color(&mut custom, [i, i, i]);
        }
        assert!(custom.iter().all(|c| c.is_some()));
        // Saving a 17th unique color drops the oldest (slot 0) and appends at slot 15.
        save_custom_color(&mut custom, [250, 251, 252]);
        assert_eq!(custom[0], Some([1, 1, 1]));
        assert_eq!(custom[15], Some([250, 251, 252]));
    }
}
