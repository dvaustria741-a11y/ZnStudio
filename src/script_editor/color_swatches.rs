//! Inline clickable `Color3` swatches for the Script Editor:
//! - Pure Luau scanner detecting literal `Color3.fromRGB`, `Color3.new`,
//!   `Color3.fromHex`, and `Color3.fromHSV` calls while skipping comments,
//!   string literals, and non-literal expressions.
//! - Format-preserving round-trip serializer back to Luau source.
//! - Inline swatch renderer & hit-tester aligned to `egui::Galley` metrics
//!   (via zero-byte `LayoutJob` leading space so `TextEdit` caret/selection
//!   offsets remain 100% exact).
//! - Compact floating HSV/RGB/Hex color picker popup anchored to the swatch.

use std::ops::Range;

use egui::text::CCursor;
use egui::{Align2, Color32, FontId, Mesh, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Vec2};
use rustudio_engine::theme;

use super::decor;

// ------------------------------------------------------------------ types

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Color3Kind {
    /// `Color3.fromRGB(r, g, b)` with numeric arguments `0..=255`.
    FromRgb {
        open_pad: String,
        sep: String,
        close_pad: String,
    },
    /// `Color3.new(r, g, b)` with float arguments `0..=1`.
    New {
        open_pad: String,
        sep: String,
        close_pad: String,
    },
    /// `Color3.fromHex("#RRGGBB")` / `Color3.fromHex("RRGGBB")` / `#RGB` / `RGB`.
    FromHex {
        open_pad: String,
        close_pad: String,
        quote: char,
        has_hash: bool,
        uppercase: bool,
    },
    /// `Color3.fromHSV(h, s, v)` with float arguments `0..=1`.
    FromHsv {
        open_pad: String,
        sep: String,
        close_pad: String,
    },
}

impl Color3Kind {
    pub fn ctor_label(&self) -> &'static str {
        match self {
            Color3Kind::FromRgb { .. } => "Color3.fromRGB",
            Color3Kind::New { .. } => "Color3.new",
            Color3Kind::FromHex { .. } => "Color3.fromHex",
            Color3Kind::FromHsv { .. } => "Color3.fromHSV",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ColorSwatch {
    /// Exact byte range of `Color3.<ctor>(...)` in the script source.
    pub range: Range<usize>,
    /// Constructor form and preserved formatting style.
    pub kind: Color3Kind,
    /// Clamped opaque sRGB preview color.
    pub color: Color32,
    /// HSV channels in `0.0..=1.0`.
    pub hsv: [f32; 3],
}

// ------------------------------------------------------------------ color math & formatting

/// Converts HSV (`h`, `s`, `v` in `0.0..=1.0`) to sRGB (`0.0..=1.0`).
pub fn hsv_to_rgb_f32(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h = if h.is_finite() { h.rem_euclid(1.0) } else { 0.0 };
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let h6 = h * 6.0;
    let i = h6.floor() as i32;
    let f = h6 - i as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    match i.rem_euclid(6) {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

/// Converts sRGB (`r`, `g`, `b` in `0.0..=1.0`) to HSV (`0.0..=1.0`).
pub fn rgb_to_hsv_f32(r: f32, g: f32, b: f32) -> [f32; 3] {
    let r = r.clamp(0.0, 1.0);
    let g = g.clamp(0.0, 1.0);
    let b = b.clamp(0.0, 1.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let v = max;
    let s = if max > 0.0 { d / max } else { 0.0 };
    let mut h = if d <= f32::EPSILON {
        0.0
    } else if (max - r).abs() <= f32::EPSILON {
        ((g - b) / d) / 6.0
    } else if (max - g).abs() <= f32::EPSILON {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    if h < 0.0 {
        h += 1.0;
    }
    [h.clamp(0.0, 1.0), s.clamp(0.0, 1.0), v.clamp(0.0, 1.0)]
}

fn color32_from_rgb_f32(rgb: [f32; 3]) -> Color32 {
    Color32::from_rgb(
        (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

/// Formats a normalized float in `0.0..=1.0` with up to 3 decimal places
/// and no trailing zeros (e.g. `0`, `0.5`, `0.25`, `1`).
pub fn format_compact_float(v: f32) -> String {
    let clamped = v.clamp(0.0, 1.0);
    let mut s = format!("{clamped:.3}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s.is_empty() || s == "-0" {
        "0".to_string()
    } else {
        s
    }
}

/// Formats a `Color3` constructor back into clean Luau source matching `kind`.
pub fn format_color3(kind: &Color3Kind, color: Color32, hsv: Option<[f32; 3]>) -> String {
    match kind {
        Color3Kind::FromRgb {
            open_pad,
            sep,
            close_pad,
        } => {
            format!(
                "Color3.fromRGB({open_pad}{}{sep}{}{sep}{}{close_pad})",
                color.r(),
                color.g(),
                color.b(),
            )
        }
        Color3Kind::New {
            open_pad,
            sep,
            close_pad,
        } => {
            let r = format_compact_float(color.r() as f32 / 255.0);
            let g = format_compact_float(color.g() as f32 / 255.0);
            let b = format_compact_float(color.b() as f32 / 255.0);
            format!("Color3.new({open_pad}{r}{sep}{g}{sep}{b}{close_pad})")
        }
        Color3Kind::FromHex {
            open_pad,
            close_pad,
            quote,
            has_hash,
            uppercase,
        } => {
            let hash = if *has_hash { "#" } else { "" };
            let hex = if *uppercase {
                format!("{:02X}{:02X}{:02X}", color.r(), color.g(), color.b())
            } else {
                format!("{:02x}{:02x}{:02x}", color.r(), color.g(), color.b())
            };
            format!("Color3.fromHex({open_pad}{quote}{hash}{hex}{quote}{close_pad})")
        }
        Color3Kind::FromHsv {
            open_pad,
            sep,
            close_pad,
        } => {
            let [h, s, v] = hsv.unwrap_or_else(|| {
                rgb_to_hsv_f32(
                    color.r() as f32 / 255.0,
                    color.g() as f32 / 255.0,
                    color.b() as f32 / 255.0,
                )
            });
            let hs = format_compact_float(h);
            let ss = format_compact_float(s);
            let vs = format_compact_float(v);
            format!("Color3.fromHSV({open_pad}{hs}{sep}{ss}{sep}{vs}{close_pad})")
        }
    }
}

// ------------------------------------------------------------------ Luau scanner

/// Scans `src` for literal `Color3.{fromRGB,new,fromHex,fromHSV}(...)` calls,
/// skipping Luau line comments (`--`), block comments (`--[[ ... ]]`), and
/// string literals (`"..."`, `'...'`, `` `...` ``, `[[ ... ]]`).
pub fn find_swatches(src: &str) -> Vec<ColorSwatch> {
    if !src.contains("Color3") {
        return Vec::new();
    }
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut prev_sig: Option<u8> = None;

    while i < b.len() {
        let c = b[i];
        // Line comment (`--`) or long block comment (`--[[...]]` / `--[==[...]==]`)
        if c == b'-' && b.get(i + 1) == Some(&b'-') {
            i = long_bracket_end(src, i + 2)
                .unwrap_or_else(|| src[i..].find('\n').map_or(src.len(), |p| i + p));
            continue;
        }
        // Quoted or interpolated string literal
        if c == b'"' || c == b'\'' || c == b'`' {
            let quote = c;
            i += 1;
            while i < b.len() {
                let ch = b[i];
                if ch == b'\\' {
                    i = (i + 2).min(b.len());
                    continue;
                }
                if ch == quote {
                    i += 1;
                    break;
                }
                if ch == b'\n' && quote != b'`' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            prev_sig = Some(quote);
            continue;
        }
        // Long bracket string literal (`[[...]]` / `[==[...]==]`)
        if c == b'[' {
            if let Some(end) = long_bracket_end(src, i) {
                i = end;
                prev_sig = Some(b']');
                continue;
            }
        }
        // Whitespace does not alter previous significant token
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Identifier
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            i += 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            if &src[start..i] == "Color3" && !matches!(prev_sig, Some(b'.' | b':')) {
                if let Some(sw) = parse_color3_call(src, start) {
                    i = sw.range.end;
                    out.push(sw);
                    prev_sig = Some(b')');
                    continue;
                }
            }
            prev_sig = Some(b'a');
            continue;
        }
        // Other single-byte or UTF-8 token
        prev_sig = Some(c);
        i += 1;
        while i < b.len() && !src.is_char_boundary(i) {
            i += 1;
        }
    }

    out
}

/// Fast helper returning only the sorted start byte offsets of every matched `Color3` swatch.
pub fn find_swatch_starts(src: &str) -> Vec<usize> {
    find_swatches(src).into_iter().map(|s| s.range.start).collect()
}

fn long_bracket_end(src: &str, at: usize) -> Option<usize> {
    let b = src.as_bytes();
    if b.get(at) != Some(&b'[') {
        return None;
    }
    let mut j = at + 1;
    let mut level = 0usize;
    while b.get(j) == Some(&b'=') {
        level += 1;
        j += 1;
    }
    if b.get(j) != Some(&b'[') {
        return None;
    }
    let close = format!("]{}]", "=".repeat(level));
    Some(
        src[j + 1..]
            .find(&close)
            .map_or(src.len(), |p| j + 1 + p + close.len()),
    )
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn capture_inline_ws(src: &str, start: usize, end: usize) -> String {
    let slice = &src[start..end];
    if slice.contains('\n') || slice.contains('\r') || slice.len() > 8 {
        String::new()
    } else {
        slice.to_string()
    }
}

fn parse_color3_call(src: &str, start: usize) -> Option<ColorSwatch> {
    let b = src.as_bytes();
    let mut i = skip_ws(b, start + 6);
    if b.get(i) != Some(&b'.') {
        return None;
    }
    i = skip_ws(b, i + 1);
    let method_start = i;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
        i += 1;
    }
    let method = &src[method_start..i];
    if !matches!(method, "fromRGB" | "new" | "fromHex" | "fromHSV") {
        return None;
    }
    i = skip_ws(b, i);
    if b.get(i) != Some(&b'(') {
        return None;
    }
    i += 1;
    let open_ws_start = i;
    i = skip_ws(b, i);
    let open_pad = capture_inline_ws(src, open_ws_start, i);

    if method == "fromHex" {
        let quote_b = *b.get(i)?;
        if quote_b != b'"' && quote_b != b'\'' {
            return None;
        }
        let quote = quote_b as char;
        i += 1;
        let lit_start = i;
        while i < b.len() && b[i] != quote_b {
            if b[i] == b'\\' || b[i] == b'\n' || b[i] == b'\r' {
                return None;
            }
            i += 1;
        }
        if b.get(i) != Some(&quote_b) {
            return None;
        }
        let hex_raw = &src[lit_start..i];
        i += 1;
        let close_ws_start = i;
        i = skip_ws(b, i);
        let close_pad = capture_inline_ws(src, close_ws_start, i);
        if b.get(i) != Some(&b')') {
            return None;
        }
        let end = i + 1;
        let (color, has_hash, uppercase) = parse_hex_literal(hex_raw)?;
        let hsv = rgb_to_hsv_f32(
            color.r() as f32 / 255.0,
            color.g() as f32 / 255.0,
            color.b() as f32 / 255.0,
        );
        return Some(ColorSwatch {
            range: start..end,
            kind: Color3Kind::FromHex {
                open_pad,
                close_pad,
                quote,
                has_hash,
                uppercase,
            },
            color,
            hsv,
        });
    }

    // 3 numeric literal arguments separated by `,`
    let (v0, next_i) = parse_luau_number(src, i)?;
    i = next_i;
    let sep0_start = i;
    i = skip_ws(b, i);
    if b.get(i) != Some(&b',') {
        return None;
    }
    i += 1;
    i = skip_ws(b, i);
    let sep_raw = &src[sep0_start..i];
    let sep = if sep_raw.contains('\n') || sep_raw.contains('\r') || sep_raw.len() > 8 {
        ", ".to_string()
    } else {
        sep_raw.to_string()
    };

    let (v1, next_i) = parse_luau_number(src, i)?;
    i = skip_ws(b, next_i);
    if b.get(i) != Some(&b',') {
        return None;
    }
    i = skip_ws(b, i + 1);

    let (v2, next_i) = parse_luau_number(src, i)?;
    let close_ws_start = next_i;
    i = skip_ws(b, next_i);
    let close_pad = capture_inline_ws(src, close_ws_start, i);
    if b.get(i) != Some(&b')') {
        return None;
    }
    let end = i + 1;

    match method {
        "fromRGB" => {
            let r = v0.clamp(0.0, 255.0).round() as u8;
            let g = v1.clamp(0.0, 255.0).round() as u8;
            let bl = v2.clamp(0.0, 255.0).round() as u8;
            let color = Color32::from_rgb(r, g, bl);
            let hsv = rgb_to_hsv_f32(r as f32 / 255.0, g as f32 / 255.0, bl as f32 / 255.0);
            Some(ColorSwatch {
                range: start..end,
                kind: Color3Kind::FromRgb {
                    open_pad,
                    sep,
                    close_pad,
                },
                color,
                hsv,
            })
        }
        "new" => {
            let rf = v0.clamp(0.0, 1.0) as f32;
            let gf = v1.clamp(0.0, 1.0) as f32;
            let bf = v2.clamp(0.0, 1.0) as f32;
            let color = color32_from_rgb_f32([rf, gf, bf]);
            let hsv = rgb_to_hsv_f32(rf, gf, bf);
            Some(ColorSwatch {
                range: start..end,
                kind: Color3Kind::New {
                    open_pad,
                    sep,
                    close_pad,
                },
                color,
                hsv,
            })
        }
        "fromHSV" => {
            let h_raw = v0 as f32;
            let h = if (0.0..=1.0).contains(&h_raw) {
                h_raw
            } else {
                h_raw.rem_euclid(1.0)
            };
            let s = (v1 as f32).clamp(0.0, 1.0);
            let v = (v2 as f32).clamp(0.0, 1.0);
            let rgb = hsv_to_rgb_f32(h, s, v);
            let color = color32_from_rgb_f32(rgb);
            Some(ColorSwatch {
                range: start..end,
                kind: Color3Kind::FromHsv {
                    open_pad,
                    sep,
                    close_pad,
                },
                color,
                hsv: [h, s, v],
            })
        }
        _ => None,
    }
}

/// Parses `#RRGGBB`, `RRGGBB`, `#RGB`, or `RGB`.
/// Returns `(Color32, has_hash, uppercase)`.
pub fn parse_hex_literal(raw: &str) -> Option<(Color32, bool, bool)> {
    let (has_hash, digits) = match raw.strip_prefix('#') {
        Some(rest) => (true, rest),
        None => (false, raw),
    };
    if digits.len() != 6 && digits.len() != 3 {
        return None;
    }
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let has_upper = digits.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = digits.bytes().any(|b| b.is_ascii_lowercase());
    let uppercase = if has_lower && !has_upper { false } else { true };

    let color = if digits.len() == 6 {
        let v = u32::from_str_radix(digits, 16).ok()?;
        Color32::from_rgb(((v >> 16) & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, (v & 0xFF) as u8)
    } else {
        let b = digits.as_bytes();
        let nibble = |c: u8| -> Option<u8> {
            match c {
                b'0'..=b'9' => Some(c - b'0'),
                b'a'..=b'f' => Some(c - b'a' + 10),
                b'A'..=b'F' => Some(c - b'A' + 10),
                _ => None,
            }
        };
        let r = nibble(b[0])? * 17;
        let g = nibble(b[1])? * 17;
        let bl = nibble(b[2])? * 17;
        Color32::from_rgb(r, g, bl)
    };
    Some((color, has_hash, uppercase))
}

/// Parses a Luau numeric literal (decimal, float, scientific, `0x` hex, `0b` binary,
/// with optional unary sign and `_` separators) at byte offset `start`.
fn parse_luau_number(src: &str, start: usize) -> Option<(f64, usize)> {
    let b = src.as_bytes();
    let mut i = start;
    let mut sign = 1.0f64;
    if let Some(&c) = b.get(i) {
        if c == b'-' {
            sign = -1.0;
            i += 1;
        } else if c == b'+' {
            i += 1;
        }
    }
    if i >= b.len() {
        return None;
    }
    // Hex or binary integer literal (`0x...`, `0b...`)
    if b[i] == b'0' && matches!(b.get(i + 1), Some(b'x' | b'X' | b'b' | b'B')) {
        let radix = if matches!(b[i + 1], b'x' | b'X') { 16 } else { 2 };
        i += 2;
        let mut buf = String::new();
        while i < b.len() {
            let c = b[i];
            if c == b'_' {
                i += 1;
                continue;
            }
            if (radix == 16 && c.is_ascii_hexdigit()) || (radix == 2 && (c == b'0' || c == b'1')) {
                buf.push(c as char);
                i += 1;
            } else {
                break;
            }
        }
        if buf.is_empty() || b.get(i).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') {
            return None;
        }
        let val = u64::from_str_radix(&buf, radix).ok()? as f64 * sign;
        return val.is_finite().then_some((val, i));
    }

    // Decimal integer / float / scientific notation
    let mut buf = String::new();
    let mut saw_digit = false;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_digit() {
            saw_digit = true;
            buf.push(c as char);
            i += 1;
        } else if c == b'_' && saw_digit {
            i += 1;
        } else {
            break;
        }
    }
    if b.get(i) == Some(&b'.') && b.get(i + 1) != Some(&b'.') {
        buf.push('.');
        i += 1;
        while i < b.len() {
            let c = b[i];
            if c.is_ascii_digit() {
                saw_digit = true;
                buf.push(c as char);
                i += 1;
            } else if c == b'_' {
                i += 1;
            } else {
                break;
            }
        }
    }
    if !saw_digit {
        return None;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        buf.push('e');
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            buf.push(b[i] as char);
            i += 1;
        }
        let mut exp_digits = false;
        while i < b.len() {
            let c = b[i];
            if c.is_ascii_digit() {
                exp_digits = true;
                buf.push(c as char);
                i += 1;
            } else if c == b'_' && exp_digits {
                i += 1;
            } else {
                break;
            }
        }
        if !exp_digits {
            return None;
        }
    }
    // Reject trailing identifier characters like `123abc`
    if b.get(i).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_') {
        return None;
    }
    let val = buf.parse::<f64>().ok()? * sign;
    val.is_finite().then_some((val, i))
}

// ------------------------------------------------------------------ inline swatch rendering

/// Computes crisp pixel size for inline swatches scaled to the editor's row height.
pub fn swatch_size_for_row(row_h: f32) -> f32 {
    (row_h * 0.66).clamp(9.0, 14.0).round()
}

/// Horizontal leading-space slot reserved directly before each `Color3` token.
/// Includes `1px` left breathing room, the square itself, and `3px` gap before `'C'`.
pub fn swatch_slot_width(swatch_size: f32) -> f32 {
    swatch_size + 4.0
}

pub struct SwatchInteraction {
    pub hovered_any: bool,
    pub clicked: Option<(usize, Rect)>,
}

/// Paints all visible inline `Color3` swatches inside the `TextEdit` galley and
/// performs click/hover hit-testing without shifting any `TextEdit` char indices.
#[allow(clippy::too_many_arguments)]
pub fn paint_and_interact_swatches(
    ui: &mut egui::Ui,
    galley: &egui::Galley,
    galley_pos: Pos2,
    src: &str,
    swatches: &[ColorSwatch],
    row_h: f32,
    swatch_size: f32,
    editor_bg: Color32,
    active_range: Option<&Range<usize>>,
    id_salt: egui::Id,
) -> SwatchInteraction {
    if swatches.is_empty() {
        return SwatchInteraction {
            hovered_any: false,
            clicked: None,
        };
    }

    let clip = ui.clip_rect();
    let mut hovered_any = false;
    let mut clicked = None;

    // Incrementally convert sorted byte starts to UTF-8 char indices in O(N) total.
    let mut prev_byte = 0usize;
    let mut prev_char = 0usize;

    for (idx, sw) in swatches.iter().enumerate() {
        if sw.range.start > src.len() || sw.range.end > src.len() {
            continue;
        }
        prev_char += src[prev_byte..sw.range.start].chars().count();
        prev_byte = sw.range.start;

        let c_rect = galley
            .pos_from_cursor(CCursor::new(prev_char))
            .translate(galley_pos.to_vec2());

        // Vertical viewport culling
        if c_rect.max.y < clip.min.y - row_h || c_rect.min.y > clip.max.y + row_h {
            continue;
        }

        let has_leading_gap = c_rect.min.x >= galley_pos.x + swatch_size + 2.0;
        let swatch_rect = if has_leading_gap {
            Rect::from_min_size(
                Pos2::new(
                    (c_rect.min.x - 3.0 - swatch_size).round(),
                    (c_rect.center().y - swatch_size * 0.5).round(),
                ),
                Vec2::splat(swatch_size),
            )
        } else {
            // Fallback when word-wrap breaks immediately before `Color3`: draw a crisp
            // bottom color bar under `Color3` so text is never overlapped.
            let end_char = prev_char + 6;
            let end_rect = galley
                .pos_from_cursor(CCursor::new(end_char))
                .translate(galley_pos.to_vec2());
            let w = (end_rect.min.x - c_rect.min.x).max(swatch_size);
            Rect::from_min_size(
                Pos2::new(c_rect.min.x.round(), (c_rect.max.y - 3.0).round()),
                Vec2::new(w, 3.0),
            )
        };

        // Horizontal viewport culling
        if swatch_rect.max.x < clip.min.x - 4.0 || swatch_rect.min.x > clip.max.x + 4.0 {
            continue;
        }

        let hit_rect = swatch_rect.expand2(Vec2::new(1.5, 2.0)).intersect(clip);
        let sw_id = id_salt.with(("color3_swatch", idx));
        let resp = ui.interact(hit_rect, sw_id, Sense::click_and_drag());

        let is_active = active_range.is_some_and(|r| r == &sw.range);
        let is_hovered = resp.hovered();
        if is_hovered {
            hovered_any = true;
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        let border = swatch_border_color(sw.color, editor_bg, is_hovered, is_active);
        let radius = if has_leading_gap { 2.0 } else { 1.0 };
        let painter = ui.painter();
        painter.rect_filled(swatch_rect, radius, sw.color);
        painter.rect_stroke(
            swatch_rect,
            radius,
            Stroke::new(if is_active || is_hovered { 1.5 } else { 1.0 }, border),
            StrokeKind::Inside,
        );

        let tip = format!(
            "#{:02X}{:02X}{:02X}  ({} - click to edit)",
            sw.color.r(),
            sw.color.g(),
            sw.color.b(),
            sw.kind.ctor_label()
        );
        let resp = resp.on_hover_text(tip);
        if resp.clicked() {
            clicked = Some((idx, swatch_rect));
        }
    }

    SwatchInteraction {
        hovered_any,
        clicked,
    }
}

fn swatch_border_color(
    fill: Color32,
    editor_bg: Color32,
    hovered: bool,
    active: bool,
) -> Color32 {
    if active {
        return theme::accent();
    }
    let lum = 0.299 * fill.r() as f32 + 0.587 * fill.g() as f32 + 0.114 * fill.b() as f32;
    if hovered {
        return if lum > 180.0 {
            Color32::from_rgb(30, 32, 40)
        } else {
            Color32::WHITE
        };
    }
    let bg_lum = 0.299 * editor_bg.r() as f32
        + 0.587 * editor_bg.g() as f32
        + 0.114 * editor_bg.b() as f32;
    if bg_lum < 128.0 {
        if lum < 52.0 {
            Color32::from_rgba_unmultiplied(215, 220, 232, 145)
        } else {
            Color32::from_rgba_unmultiplied(255, 255, 255, 72)
        }
    } else if lum > 205.0 {
        Color32::from_rgba_unmultiplied(36, 40, 48, 150)
    } else {
        theme::divider()
    }
}

// ------------------------------------------------------------------ floating color picker popup

const QUICK_PALETTE: [Color32; 10] = [
    Color32::from_rgb(255, 255, 255),
    Color32::from_rgb(192, 192, 192),
    Color32::from_rgb(107, 114, 128),
    Color32::from_rgb(0, 0, 0),
    Color32::from_rgb(239, 68, 68),
    Color32::from_rgb(249, 115, 22),
    Color32::from_rgb(234, 179, 8),
    Color32::from_rgb(34, 197, 94),
    Color32::from_rgb(59, 130, 246),
    Color32::from_rgb(168, 85, 247),
];

#[derive(Debug, Clone)]
pub struct ColorPickerPopup {
    /// Current byte range of the `Color3.*(...)` call in `ScriptBuf::text`.
    pub range: Range<usize>,
    /// Constructor form and formatting style to preserve.
    pub kind: Color3Kind,
    /// Anchor rect of the clicked swatch in screen coordinates.
    pub anchor: Rect,
    /// Original color when the popup was opened (for one-click reset).
    pub original_color: Color32,
    pub original_hsv: [f32; 3],
    pub original_literal: String,
    /// Full script snapshot before the first color edit (for clean 1-step undo).
    pub original_text: String,
    /// Exact literal currently expected at `self.range` in `ScriptBuf::text`.
    pub last_literal: String,
    /// Current edited color & HSV values.
    pub color: Color32,
    pub hsv: [f32; 3],
    /// Editable hex input buffer while focused.
    pub hex_input: String,
    /// Frame number when opened so the opening click does not immediately dismiss it.
    pub opened_frame: u64,
    /// True once the pre-edit undo snapshot has been pushed onto `TextEditState`.
    pub undo_pushed: bool,
}

impl ColorPickerPopup {
    pub fn open(sw: &ColorSwatch, src: &str, anchor: Rect, frame: u64) -> Self {
        let literal = src.get(sw.range.clone()).unwrap_or_default().to_string();
        let hex_input = format!("#{:02X}{:02X}{:02X}", sw.color.r(), sw.color.g(), sw.color.b());
        Self {
            range: sw.range.clone(),
            kind: sw.kind.clone(),
            anchor,
            original_color: sw.color,
            original_hsv: sw.hsv,
            original_literal: literal.clone(),
            original_text: src.to_string(),
            last_literal: literal,
            color: sw.color,
            hsv: sw.hsv,
            hex_input,
            opened_frame: frame,
            undo_pushed: false,
        }
    }

    fn set_from_rgb(&mut self, c: Color32) {
        self.color = c;
        let [h, s, v] = rgb_to_hsv_f32(
            c.r() as f32 / 255.0,
            c.g() as f32 / 255.0,
            c.b() as f32 / 255.0,
        );
        // Keep the user's hue when scrubbing through pure grey/black/white.
        self.hsv = [if s <= f32::EPSILON { self.hsv[0] } else { h }, s, v];
        self.hex_input = format!("#{:02X}{:02X}{:02X}", c.r(), c.g(), c.b());
    }

    fn set_from_hsv(&mut self, h: f32, s: f32, v: f32) {
        self.hsv = [h.clamp(0.0, 1.0), s.clamp(0.0, 1.0), v.clamp(0.0, 1.0)];
        self.color = color32_from_rgb_f32(hsv_to_rgb_f32(self.hsv[0], self.hsv[1], self.hsv[2]));
        self.hex_input = format!(
            "#{:02X}{:02X}{:02X}",
            self.color.r(),
            self.color.g(),
            self.color.b()
        );
    }

    pub fn formatted_literal(&self) -> String {
        format_color3(&self.kind, self.color, Some(self.hsv))
    }
}

pub enum PickerEvent {
    None,
    Changed(String),
    Close { restore_focus: bool },
}

/// Renders the compact floating color picker popup anchored to the clicked swatch.
pub fn draw_color_picker_popup(
    ctx: &egui::Context,
    picker: &mut ColorPickerPopup,
    editor_id: egui::Id,
    frame: u64,
) -> PickerEvent {
    const POPUP_W: f32 = 224.0;
    const EST_POPUP_H: f32 = 266.0;
    const FIELD_W: f32 = 208.0;
    const FIELD_H: f32 = 128.0;
    const HUE_H: f32 = 14.0;

    let screen = ctx.content_rect();
    let prefer_below = picker.anchor.max.y + 4.0 + EST_POPUP_H <= screen.max.y - 6.0;
    let raw_y = if prefer_below {
        picker.anchor.max.y + 4.0
    } else {
        picker.anchor.min.y - EST_POPUP_H - 4.0
    };
    let pos = Pos2::new(
        picker
            .anchor
            .min
            .x
            .clamp(screen.min.x + 6.0, (screen.max.x - POPUP_W - 6.0).max(screen.min.x + 6.0)),
        raw_y.clamp(
            screen.min.y + 6.0,
            (screen.max.y - EST_POPUP_H - 6.0).max(screen.min.y + 6.0),
        ),
    );

    let mut color_changed = false;
    let mut reset_to_original = false;
    let mut close_clicked = false;

    let area = egui::Area::new(editor_id.with("color3_picker_popup"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .show(ctx, |ui| {
            ctx.move_to_top(ui.layer_id());
            egui::Frame::NONE
                .fill(theme::panel())
                .stroke(Stroke::new(1.0, theme::divider()))
                .corner_radius(6.0)
                .shadow(egui::epaint::Shadow {
                    offset: [0, 4],
                    blur: 14,
                    spread: 0,
                    color: Color32::from_black_alpha(130),
                })
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.set_width(FIELD_W);
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);

                    // 1. Header: old/new split swatch + constructor label + close button
                    ui.horizontal(|ui| {
                        let (split_rect, split_resp) =
                            ui.allocate_exact_size(Vec2::new(28.0, 18.0), Sense::click());
                        let mid_x = split_rect.center().x;
                        let left_half = Rect::from_min_max(
                            split_rect.min,
                            Pos2::new(mid_x, split_rect.max.y),
                        );
                        let right_half = Rect::from_min_max(
                            Pos2::new(mid_x, split_rect.min.y),
                            split_rect.max,
                        );
                        ui.painter().rect_filled(left_half, 2.0, picker.original_color);
                        ui.painter().rect_filled(right_half, 2.0, picker.color);
                        ui.painter().rect_stroke(
                            split_rect,
                            2.0,
                            Stroke::new(1.0, theme::divider()),
                            StrokeKind::Inside,
                        );
                        if split_resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if split_resp
                            .on_hover_text("Original / Current (click to reset)")
                            .clicked()
                            && picker.color != picker.original_color
                        {
                            picker.color = picker.original_color;
                            picker.hsv = picker.original_hsv;
                            picker.hex_input = format!(
                                "#{:02X}{:02X}{:02X}",
                                picker.color.r(),
                                picker.color.g(),
                                picker.color.b()
                            );
                            reset_to_original = true;
                        }

                        ui.label(
                            egui::RichText::new(picker.kind.ctor_label())
                                .monospace()
                                .size(11.5)
                                .color(theme::text()),
                        );

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if decor::crisp_icon_btn(ui, "x", false, "Close (Esc)") {
                                close_clicked = true;
                            }
                        });
                    });

                    // 2. 2D Saturation x Value square
                    let (sv_rect, sv_resp) =
                        ui.allocate_exact_size(Vec2::new(FIELD_W, FIELD_H), Sense::click_and_drag());
                    paint_sv_square(ui.painter(), sv_rect, picker.hsv[0]);
                    ui.painter().rect_stroke(
                        sv_rect,
                        3.0,
                        Stroke::new(1.0, theme::divider()),
                        StrokeKind::Inside,
                    );
                    if let Some(p) = sv_resp
                        .interact_pointer_pos()
                        .filter(|_| sv_resp.is_pointer_button_down_on() || sv_resp.clicked())
                    {
                        let s = ((p.x - sv_rect.min.x) / sv_rect.width()).clamp(0.0, 1.0);
                        let v = (1.0 - (p.y - sv_rect.min.y) / sv_rect.height()).clamp(0.0, 1.0);
                        picker.set_from_hsv(picker.hsv[0], s, v);
                        color_changed = true;
                    }
                    let cx = sv_rect.min.x + picker.hsv[1] * sv_rect.width();
                    let cy = sv_rect.min.y + (1.0 - picker.hsv[2]) * sv_rect.height();
                    ui.painter()
                        .circle_stroke(Pos2::new(cx, cy), 5.5, Stroke::new(1.5, Color32::WHITE));
                    ui.painter().circle_stroke(
                        Pos2::new(cx, cy),
                        4.2,
                        Stroke::new(1.0, Color32::from_rgb(20, 20, 24)),
                    );

                    // 3. Horizontal Hue rainbow bar
                    let (hue_rect, hue_resp) =
                        ui.allocate_exact_size(Vec2::new(FIELD_W, HUE_H), Sense::click_and_drag());
                    paint_hue_bar(ui.painter(), hue_rect);
                    ui.painter().rect_stroke(
                        hue_rect,
                        3.0,
                        Stroke::new(1.0, theme::divider()),
                        StrokeKind::Inside,
                    );
                    if let Some(p) = hue_resp
                        .interact_pointer_pos()
                        .filter(|_| hue_resp.is_pointer_button_down_on() || hue_resp.clicked())
                    {
                        let h = ((p.x - hue_rect.min.x) / hue_rect.width()).clamp(0.0, 1.0);
                        picker.set_from_hsv(h, picker.hsv[1], picker.hsv[2]);
                        color_changed = true;
                    }
                    let hx = (hue_rect.min.x + picker.hsv[0] * hue_rect.width())
                        .clamp(hue_rect.min.x + 2.0, hue_rect.max.x - 2.0);
                    let thumb = Rect::from_center_size(
                        Pos2::new(hx, hue_rect.center().y),
                        Vec2::new(5.0, HUE_H + 2.0),
                    );
                    ui.painter().rect_filled(thumb, 2.0, Color32::WHITE);
                    ui.painter().rect_stroke(
                        thumb,
                        2.0,
                        Stroke::new(1.0, Color32::from_rgb(24, 24, 28)),
                        StrokeKind::Inside,
                    );

                    // 4. Compact RGB drag values + Hex input
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        let mut r = picker.color.r();
                        let mut g = picker.color.g();
                        let mut b = picker.color.b();
                        let mut rgb_edited = false;
                        for (lbl, val) in [("R", &mut r), ("G", &mut g), ("B", &mut b)] {
                            ui.label(
                                egui::RichText::new(lbl)
                                    .size(10.5)
                                    .color(theme::text_dim()),
                            );
                            if ui
                                .add(
                                    egui::DragValue::new(val)
                                        .range(0..=255)
                                        .speed(1.0)
                                        .max_decimals(0),
                                )
                                .changed()
                            {
                                rgb_edited = true;
                            }
                        }
                        if rgb_edited {
                            picker.set_from_rgb(Color32::from_rgb(r, g, b));
                            color_changed = true;
                        }

                        let hex_id = editor_id.with("color3_hex_input");
                        let hex_resp = egui::Frame::NONE
                            .fill(theme::panel_dark())
                            .stroke(Stroke::new(1.0, theme::divider()))
                            .corner_radius(3.0)
                            .inner_margin(egui::Margin::symmetric(4, 2))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut picker.hex_input)
                                        .id(hex_id)
                                        .frame(egui::Frame::NONE)
                                        .font(FontId::monospace(11.0))
                                        .desired_width(54.0),
                                )
                            })
                            .inner;
                        if hex_resp.changed() {
                            let trimmed = picker.hex_input.trim();
                            let digits = trimmed.strip_prefix('#').unwrap_or(trimmed);
                            if digits.len() == 6 {
                                if let Some((c, _, _)) = parse_hex_literal(trimmed) {
                                    let saved_input = picker.hex_input.clone();
                                    picker.set_from_rgb(c);
                                    picker.hex_input = saved_input;
                                    color_changed = true;
                                }
                            }
                        }
                        if hex_resp.lost_focus()
                            || (hex_resp.has_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                        {
                            if let Some((c, _, _)) = parse_hex_literal(picker.hex_input.trim()) {
                                picker.set_from_rgb(c);
                                color_changed = true;
                            } else {
                                picker.hex_input = format!(
                                    "#{:02X}{:02X}{:02X}",
                                    picker.color.r(),
                                    picker.color.g(),
                                    picker.color.b()
                                );
                            }
                        }
                    });

                    // 5. Compact 10-swatch quick palette strip
                    let (pal_rect, _) =
                        ui.allocate_exact_size(Vec2::new(FIELD_W, 15.0), Sense::hover());
                    let n = QUICK_PALETTE.len() as f32;
                    let gap = 4.0;
                    let cell_w = ((FIELD_W - gap * (n - 1.0)) / n).floor();
                    for (idx, col) in QUICK_PALETTE.iter().copied().enumerate() {
                        let cell = Rect::from_min_size(
                            Pos2::new(pal_rect.min.x + idx as f32 * (cell_w + gap), pal_rect.min.y),
                            Vec2::new(cell_w, 15.0),
                        );
                        let resp = ui.interact(
                            cell,
                            editor_id.with(("color3_quick", idx)),
                            Sense::click(),
                        );
                        ui.painter().rect_filled(cell, 2.0, col);
                        let stroke_col = if resp.hovered() {
                            theme::accent()
                        } else {
                            swatch_border_color(col, theme::panel(), false, false)
                        };
                        ui.painter().rect_stroke(
                            cell,
                            2.0,
                            Stroke::new(if resp.hovered() { 1.5 } else { 1.0 }, stroke_col),
                            StrokeKind::Inside,
                        );
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if resp.clicked() {
                            picker.set_from_rgb(col);
                            color_changed = true;
                        }
                    }

                    // 6. Live formatted Luau preview line
                    let preview = picker.formatted_literal();
                    let (prev_rect, _) =
                        ui.allocate_exact_size(Vec2::new(FIELD_W, 14.0), Sense::hover());
                    ui.painter().with_clip_rect(prev_rect).text(
                        Pos2::new(prev_rect.min.x, prev_rect.center().y),
                        Align2::LEFT_CENTER,
                        preview,
                        FontId::monospace(10.5),
                        theme::text_dim(),
                    );
                });
        });

    let popup_rect = area.response.rect;

    if reset_to_original {
        return PickerEvent::Changed(picker.original_literal.clone());
    }
    if color_changed {
        return PickerEvent::Changed(picker.formatted_literal());
    }
    if close_clicked {
        return PickerEvent::Close {
            restore_focus: true,
        };
    }

    let (esc, pressed_outside) = ctx.input(|i| {
        let esc = i.key_pressed(egui::Key::Escape);
        let outside = frame > picker.opened_frame
            && i.pointer.any_pressed()
            && i.pointer
                .interact_pos()
                .is_some_and(|p| !popup_rect.contains(p));
        (esc, outside)
    });
    if esc {
        return PickerEvent::Close {
            restore_focus: true,
        };
    }
    if pressed_outside {
        return PickerEvent::Close {
            restore_focus: false,
        };
    }

    PickerEvent::None
}

fn paint_sv_square(painter: &egui::Painter, rect: Rect, hue: f32) {
    const STEPS: usize = 16;
    let mut mesh = Mesh::default();
    let cols = STEPS + 1;
    for iy in 0..=STEPS {
        let v = 1.0 - iy as f32 / STEPS as f32;
        let y = rect.min.y + (iy as f32 / STEPS as f32) * rect.height();
        for ix in 0..=STEPS {
            let s = ix as f32 / STEPS as f32;
            let x = rect.min.x + s * rect.width();
            let col = color32_from_rgb_f32(hsv_to_rgb_f32(hue, s, v));
            mesh.colored_vertex(Pos2::new(x, y), col);
        }
    }
    for iy in 0..STEPS {
        for ix in 0..STEPS {
            let tl = (iy * cols + ix) as u32;
            let tr = tl + 1;
            let bl = ((iy + 1) * cols + ix) as u32;
            let br = bl + 1;
            mesh.add_triangle(tl, tr, br);
            mesh.add_triangle(tl, br, bl);
        }
    }
    painter.add(Shape::mesh(mesh));
}

fn paint_hue_bar(painter: &egui::Painter, rect: Rect) {
    const STOPS: [Color32; 7] = [
        Color32::from_rgb(255, 0, 0),
        Color32::from_rgb(255, 255, 0),
        Color32::from_rgb(0, 255, 0),
        Color32::from_rgb(0, 255, 255),
        Color32::from_rgb(0, 0, 255),
        Color32::from_rgb(255, 0, 255),
        Color32::from_rgb(255, 0, 0),
    ];
    let mut mesh = Mesh::default();
    let segs = (STOPS.len() - 1) as f32;
    for (idx, &col) in STOPS.iter().enumerate() {
        let x = rect.min.x + (idx as f32 / segs) * rect.width();
        mesh.colored_vertex(Pos2::new(x, rect.min.y), col);
        mesh.colored_vertex(Pos2::new(x, rect.max.y), col);
    }
    for idx in 0..(STOPS.len() - 1) {
        let a = (idx * 2) as u32;
        mesh.add_triangle(a, a + 2, a + 3);
        mesh.add_triangle(a, a + 3, a + 1);
    }
    painter.add(Shape::mesh(mesh));
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_from_rgb_and_clamps_preview() {
        let src = "local a = Color3.fromRGB(255, 128, 0)\nlocal b = Color3.fromRGB(300, -12, 64.6)\n";
        let sw = find_swatches(src);
        assert_eq!(sw.len(), 2);
        assert_eq!(&src[sw[0].range.clone()], "Color3.fromRGB(255, 128, 0)");
        assert_eq!(sw[0].color, Color32::from_rgb(255, 128, 0));
        assert_eq!(&src[sw[1].range.clone()], "Color3.fromRGB(300, -12, 64.6)");
        assert_eq!(sw[1].color, Color32::from_rgb(255, 0, 65));
    }

    #[test]
    fn parses_color3_new_and_formats_compact_floats() {
        let src = "local c = Color3.new(0.5, 0.25, 1)";
        let sw = find_swatches(src);
        assert_eq!(sw.len(), 1);
        assert_eq!(&src[sw[0].range.clone()], "Color3.new(0.5, 0.25, 1)");
        assert_eq!(sw[0].color, Color32::from_rgb(128, 64, 255));

        assert_eq!(format_compact_float(0.0), "0");
        assert_eq!(format_compact_float(1.0), "1");
        assert_eq!(format_compact_float(0.5), "0.5");
        assert_eq!(format_compact_float(0.25), "0.25");
        assert_eq!(format_compact_float(0.125), "0.125");
        assert_eq!(
            format_color3(&sw[0].kind, Color32::from_rgb(0, 255, 0), None),
            "Color3.new(0, 1, 0)"
        );
    }

    #[test]
    fn parses_from_hex_variants_and_preserves_quote_hash_and_case() {
        let src = concat!(
            "local a = Color3.fromHex(\"#FF8800\")\n",
            "local b = Color3.fromHex(\"ff8800\")\n",
            "local c = Color3.fromHex('#0F8')\n",
            "local d = Color3.fromHex('0f8')\n",
        );
        let sw = find_swatches(src);
        assert_eq!(sw.len(), 4);

        assert_eq!(sw[0].color, Color32::from_rgb(255, 136, 0));
        assert_eq!(
            format_color3(&sw[0].kind, Color32::from_rgb(0x1A, 0x2B, 0x3C), None),
            "Color3.fromHex(\"#1A2B3C\")"
        );

        assert_eq!(sw[1].color, Color32::from_rgb(255, 136, 0));
        assert_eq!(
            format_color3(&sw[1].kind, Color32::from_rgb(0x1A, 0x2B, 0x3C), None),
            "Color3.fromHex(\"1a2b3c\")"
        );

        assert_eq!(sw[2].color, Color32::from_rgb(0, 255, 136));
        assert_eq!(
            format_color3(&sw[2].kind, Color32::from_rgb(0xAB, 0xCD, 0xEF), None),
            "Color3.fromHex('#ABCDEF')"
        );

        assert_eq!(sw[3].color, Color32::from_rgb(0, 255, 136));
        assert_eq!(
            format_color3(&sw[3].kind, Color32::from_rgb(0xAB, 0xCD, 0xEF), None),
            "Color3.fromHex('abcdef')"
        );
    }

    #[test]
    fn parses_from_hsv_and_round_trips() {
        let src = concat!(
            "local r = Color3.fromHSV(0, 1, 1)\n",
            "local g = Color3.fromHSV(0.3333, 1, 1)\n",
            "local b = Color3.fromHSV(0.6667, 1, 1)\n",
        );
        let sw = find_swatches(src);
        assert_eq!(sw.len(), 3);
        assert_eq!(sw[0].color, Color32::from_rgb(255, 0, 0));
        assert_eq!(sw[1].color, Color32::from_rgb(0, 255, 0));
        assert_eq!(sw[2].color, Color32::from_rgb(0, 0, 255));

        assert_eq!(
            format_color3(&sw[0].kind, Color32::from_rgb(0, 255, 255), None),
            "Color3.fromHSV(0.5, 1, 1)"
        );
        assert_eq!(
            format_color3(&sw[0].kind, Color32::from_rgb(255, 0, 0), Some([0.25, 0.5, 0.75])),
            "Color3.fromHSV(0.25, 0.5, 0.75)"
        );
    }

    #[test]
    fn ignores_comments_and_string_literals() {
        let src = concat!(
            "-- Color3.fromRGB(255, 0, 0)\n",
            "--[[ Color3.new(1, 0, 0) ]]\n",
            "--[==[ Color3.fromHex(\"#FF0000\") ]==]\n",
            "local s1 = \"Color3.fromRGB(1, 2, 3)\"\n",
            "local s2 = 'Color3.fromHSV(0.5, 1, 1)'\n",
            "local s3 = [[Color3.fromHex(\"#123456\")]]\n",
            "local s4 = `Color3.fromRGB(10, 20, 30)`\n",
            "local real = Color3.fromRGB(12, 34, 56)\n",
        );
        let sw = find_swatches(src);
        assert_eq!(sw.len(), 1);
        assert_eq!(&src[sw[0].range.clone()], "Color3.fromRGB(12, 34, 56)");
        assert_eq!(sw[0].color, Color32::from_rgb(12, 34, 56));
    }

    #[test]
    fn ignores_non_literal_and_invalid_arguments() {
        let src = concat!(
            "local a = Color3.fromRGB(x, 0, 0)\n",
            "local b = Color3.fromRGB(100 + 50, 0, 0)\n",
            "local c = Color3.fromRGB(255, 0)\n",
            "local d = Color3.fromRGB(255, 0, 0, 255)\n",
            "local e = Color3.fromHex(\"#ZZZZZZ\")\n",
            "local f = Color3.fromHex(\"#12345\")\n",
            "local g = Color3.fromHex(varHex)\n",
            "local h = MyColor3.fromRGB(255, 0, 0)\n",
            "local i = pkg.Color3.fromRGB(255, 0, 0)\n",
        );
        assert!(find_swatches(src).is_empty());
    }

    #[test]
    fn preserves_spacing_style_and_handles_multiple_on_same_line() {
        let src = "local pair = { Color3.fromRGB(10,20,30), Color3.fromRGB( 40, 50, 60 ) }\nlocal next = Color3.new(0, 0.5, 1)";
        let sw = find_swatches(src);
        assert_eq!(sw.len(), 3);
        assert_eq!(&src[sw[0].range.clone()], "Color3.fromRGB(10,20,30)");
        assert_eq!(&src[sw[1].range.clone()], "Color3.fromRGB( 40, 50, 60 )");
        assert_eq!(&src[sw[2].range.clone()], "Color3.new(0, 0.5, 1)");

        assert_eq!(
            format_color3(&sw[0].kind, Color32::from_rgb(1, 2, 3), None),
            "Color3.fromRGB(1,2,3)"
        );
        assert_eq!(
            format_color3(&sw[1].kind, Color32::from_rgb(4, 5, 6), None),
            "Color3.fromRGB( 4, 5, 6 )"
        );
        assert_eq!(
            format_color3(&sw[2].kind, Color32::from_rgb(255, 0, 255), None),
            "Color3.new(1, 0, 1)"
        );
    }

    #[test]
    fn supports_luau_numeric_literal_forms_and_round_trip_replacement() {
        let mut src = "local c = Color3.fromRGB(0xFF, 0b1000_0000, 1e1)\nlocal d = Color3.new(.5, 1., 0)".to_string();
        let sw = find_swatches(&src);
        assert_eq!(sw.len(), 2);
        assert_eq!(sw[0].color, Color32::from_rgb(255, 128, 10));
        assert_eq!(sw[1].color, Color32::from_rgb(128, 255, 0));

        let replacement = format_color3(&sw[0].kind, Color32::from_rgb(10, 20, 30), None);
        src.replace_range(sw[0].range.clone(), &replacement);
        assert_eq!(
            src,
            "local c = Color3.fromRGB(10, 20, 30)\nlocal d = Color3.new(.5, 1., 0)"
        );
        let sw2 = find_swatches(&src);
        assert_eq!(sw2.len(), 2);
        assert_eq!(sw2[0].color, Color32::from_rgb(10, 20, 30));
        assert_eq!(sw2[1].color, Color32::from_rgb(128, 255, 0));
    }
}
