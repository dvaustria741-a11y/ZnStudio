//! Script editor visual decorations & Character-Creator-inspired floating chrome:
//! - Active-line highlight, vertical indent guides, matching bracket/block highlights
//! - Sticky scroll header for enclosing functions
//! - Inline Team Create draft diff gutter bars (added / modified / deleted)
//! - Overview scrollbar marker strip (errors, warnings, search hits, diff, caret)
//! - Floating Find & Replace bar, Go-to-Line pill, Signature Help pill, Hover card,
//!   and Find-in-All-Scripts window.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use rbx_dom_weak::types::Ref;
use rustudio_engine::runtime::{DiagSeverity, ScriptDiag};
use rustudio_engine::theme;
use crate::studio_settings as settings;
use rustudio_engine::ti;

use super::analysis::{AnalysisResult, HoverInfo, SignatureHelp};
use super::edit_ops::{FindState, GlobalFindHit, GlobalFindState, GotoLineState};
use super::{tokenize, Tok};

// ------------------------------------------------------------------ bracket & block matching

/// Finds matching `()` / `{}` / `[]` or Luau block keyword (`function`/`if`/`for`/`while`/`do`/`repeat`
/// paired with `end`/`until`) around `cursor_byte`. Returns both token byte ranges.
pub fn matching_pair(src: &str, cursor_byte: usize) -> Option<(Range<usize>, Range<usize>)> {
    let toks: Vec<(Range<usize>, Tok)> = tokenize(src)
        .into_iter()
        .filter(|(r, t)| *t != Tok::Comment && !(*t == Tok::Plain && src[r.clone()].trim().is_empty()))
        .collect();

    // Locate token touching `cursor_byte` (prefer token ending at cursor, then starting at cursor).
    let at_idx = toks
        .iter()
        .position(|(r, _)| cursor_byte > r.start && cursor_byte <= r.end)
        .or_else(|| toks.iter().position(|(r, _)| cursor_byte == r.start))?;

    let (ref cur_r, cur_t) = toks[at_idx];
    let w = &src[cur_r.clone()];

    // 1. Bracket pair
    let bracket_open = |s: &str| match s {
        "(" => Some(")"),
        "{" => Some("}"),
        "[" => Some("]"),
        _ => None,
    };
    let bracket_close = |s: &str| match s {
        ")" => Some("("),
        "}" => Some("{"),
        "]" => Some("["),
        _ => None,
    };
    if let Some(close) = bracket_open(w) {
        let mut depth = 0i32;
        for (r, _) in &toks[at_idx..] {
            let s = &src[r.clone()];
            if s == w {
                depth += 1;
            } else if s == close {
                depth -= 1;
                if depth == 0 {
                    return Some((cur_r.clone(), r.clone()));
                }
            }
        }
        return None;
    }
    if let Some(open) = bracket_close(w) {
        let mut depth = 0i32;
        for (r, _) in toks[..=at_idx].iter().rev() {
            let s = &src[r.clone()];
            if s == w {
                depth += 1;
            } else if s == open {
                depth -= 1;
                if depth == 0 {
                    return Some((r.clone(), cur_r.clone()));
                }
            }
        }
        return None;
    }

    // 2. Luau block keyword pair (`function`/`then`/`do`/`repeat` <-> `end`/`until`)
    if cur_t != Tok::Keyword {
        return None;
    }
    let is_opener = matches!(w, "function" | "then" | "do" | "repeat");
    let is_closer = matches!(w, "end" | "until");
    if is_opener {
        let mut depth = 0i32;
        for (r, t) in &toks[at_idx..] {
            if *t != Tok::Keyword { continue; }
            match &src[r.clone()] {
                "function" | "then" | "do" | "repeat" => depth += 1,
                "end" | "until" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((cur_r.clone(), r.clone()));
                    }
                }
                _ => {}
            }
        }
    } else if is_closer {
        let mut depth = 0i32;
        for (r, t) in toks[..=at_idx].iter().rev() {
            if *t != Tok::Keyword { continue; }
            match &src[r.clone()] {
                "end" | "until" => depth += 1,
                "function" | "then" | "do" | "repeat" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((r.clone(), cur_r.clone()));
                    }
                }
                _ => {}
            }
        }
    }
    None
}

// ------------------------------------------------------------------ function spans (sticky scroll + outline)

#[derive(Debug, Clone)]
pub struct FnSpan {
    pub name: String,
    pub header: String,
    pub start_line: usize, // 1-based
    pub end_line: usize,   // 1-based
}

/// Computes every multi-line `function` / `local function` span in `src` for
/// Sticky Scroll and the Quick Outline menu.
pub fn function_spans(src: &str) -> Vec<FnSpan> {
    let mut starts = vec![0usize];
    for (i, b) in src.bytes().enumerate() {
        if b == b'\n' {
            starts.push(i + 1);
        }
    }
    let line_of = |byte: usize| -> usize {
        match starts.binary_search(&byte) {
            Ok(i) => i + 1,
            Err(i) => i.max(1),
        }
    };
    let line_text = |ln: usize| -> String {
        let ls = starts.get(ln.saturating_sub(1)).copied().unwrap_or(0);
        let le = starts.get(ln).map_or(src.len(), |n| n.saturating_sub(1));
        src[ls..le].trim().to_string()
    };

    let toks: Vec<(Range<usize>, Tok)> = tokenize(src)
        .into_iter()
        .filter(|(r, t)| *t != Tok::Comment && !(*t == Tok::Plain && src[r.clone()].trim().is_empty()))
        .collect();

    // Stack of (is_if, Option<(name, header, start_line)>)
    let mut stack: Vec<(bool, Option<(String, String, usize)>)> = Vec::new();
    let mut out = Vec::new();
    let mut prev: Option<&str> = None;
    let mut if_stack: Vec<bool> = Vec::new();
    let mut prev_was_expr_else = false;

    for (idx, (r, t)) in toks.iter().enumerate() {
        let w = &src[r.clone()];
        let was_expr_else = std::mem::take(&mut prev_was_expr_else);
        if *t == Tok::Keyword {
            match w {
                "if" => {
                    let is_expr = was_expr_else
                        || matches!(
                            prev,
                            Some(
                                "=" | "return" | "and" | "or" | "not" | "(" | "[" | "," | "{"
                                    | "+" | "-" | "*" | "/" | "%" | "^" | "#" | "<" | ">" | "~"
                                    | "." | ".."
                            )
                        )
                        || (prev == Some("then") && if_stack.last() == Some(&true));
                    if_stack.push(is_expr);
                }
                "then" => {
                    if if_stack.last() != Some(&true) {
                        stack.push((true, None));
                    }
                }
                "else" => {
                    if if_stack.last() == Some(&true) {
                        if_stack.pop();
                        prev_was_expr_else = true;
                    }
                }
                "do" | "repeat" => stack.push((false, None)),
                "function" => {
                    let ln = line_of(r.start);
                    // Extract function name if present (e.g. `local function StartRain(...)` or `function M:Foo(...)`)
                    let mut name = String::new();
                    let mut k = idx + 1;
                    while let Some((nr, nt)) = toks.get(k) {
                        let nw = &src[nr.clone()];
                        if nw == "(" {
                            break;
                        }
                        if matches!(
                            nt,
                            Tok::Plain
                                | Tok::Global
                                | Tok::FunctionCall
                                | Tok::MethodCall
                                | Tok::Property
                                | Tok::SelfVar
                                | Tok::TypeAnnotation
                                | Tok::Op
                        )
                            && (nw == "." || nw == ":" || nw.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
                        {
                            name.push_str(nw);
                            k += 1;
                        } else {
                            break;
                        }
                    }
                    if !name.is_empty() {
                        stack.push((false, Some((name, line_text(ln), ln))));
                    } else {
                        stack.push((false, None));
                    }
                }
                "end" | "until" => {
                    if let Some((is_if, entry)) = stack.pop() {
                        if is_if && if_stack.last() == Some(&false) {
                            if_stack.pop();
                        }
                        if let Some((name, header, start_line)) = entry {
                            let end_line = line_of(r.end);
                            if end_line > start_line {
                                out.push(FnSpan { name, header, start_line, end_line });
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        prev = Some(w);
    }
    out.sort_by_key(|f| f.start_line);
    out
}

// ------------------------------------------------------------------ inline draft diff

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineDiff {
    Added,
    Modified,
    DeletedAfter,
}

/// Fast line-level diff between Team Create server `base` and local draft
/// `current`. Returns a map of 1-based line number -> `LineDiff`.
pub fn compute_line_diff(base: &str, current: &str) -> HashMap<usize, LineDiff> {
    let mut out = HashMap::new();
    if base == current {
        return out;
    }
    let a: Vec<&str> = base.lines().collect();
    let b: Vec<&str> = current.lines().collect();

    // Trim matching prefix & suffix first so large files diff in microseconds.
    let mut pre = 0usize;
    while pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    let mut suf = 0usize;
    while suf + pre < a.len() && suf + pre < b.len() && a[a.len() - 1 - suf] == b[b.len() - 1 - suf] {
        suf += 1;
    }
    let a_mid = &a[pre..a.len() - suf];
    let b_mid = &b[pre..b.len() - suf];

    if a_mid.is_empty() {
        for idx in 0..b_mid.len() {
            out.insert(pre + idx + 1, LineDiff::Added);
        }
        return out;
    }
    if b_mid.is_empty() {
        out.insert(pre.max(1), LineDiff::DeletedAfter);
        return out;
    }

    // Use LCS when the changed region is modest; fall back to set check for huge pastes.
    if a_mid.len() * b_mid.len() <= 250_000 {
        let m = a_mid.len();
        let n = b_mid.len();
        let mut dp = vec![0u32; (m + 1) * (n + 1)];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * (n + 1) + j] = if a_mid[i] == b_mid[j] {
                    dp[(i + 1) * (n + 1) + (j + 1)] + 1
                } else {
                    dp[(i + 1) * (n + 1) + j].max(dp[i * (n + 1) + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        let mut pending_del = 0usize;
        while i < m || j < n {
            if i < m && j < n && a_mid[i] == b_mid[j] {
                if pending_del > 0 {
                    out.insert((pre + j).max(1), LineDiff::DeletedAfter);
                    pending_del = 0;
                }
                i += 1;
                j += 1;
            } else if i < m && (j == n || dp[(i + 1) * (n + 1) + j] >= dp[i * (n + 1) + (j + 1)]) {
                pending_del += 1;
                i += 1;
            } else {
                let kind = if pending_del > 0 {
                    pending_del -= 1;
                    LineDiff::Modified
                } else {
                    LineDiff::Added
                };
                out.insert(pre + j + 1, kind);
                j += 1;
            }
        }
        if pending_del > 0 {
            out.insert((pre + j).max(1), LineDiff::DeletedAfter);
        }
    } else {
        let a_set: HashSet<&str> = a_mid.iter().copied().collect();
        for (idx, line) in b_mid.iter().enumerate() {
            if !a_set.contains(line) {
                out.insert(pre + idx + 1, LineDiff::Modified);
            }
        }
    }
    out
}

// ------------------------------------------------------------------ canvas overlays

/// Themeable colors for script editor canvas overlays, diff gutter, and overview ruler.
#[derive(Debug, Clone, Copy)]
pub struct DecorColors {
    pub gutter_bg: Color32,
    pub active_line_bg: Color32,
    pub indent_guide: Color32,
    pub indent_guide_active: Color32,
    pub diff_added: Color32,
    pub diff_modified: Color32,
    pub diff_removed: Color32,
    pub overview_bg: Color32,
    pub overview_thumb: Color32,
    pub overview_caret: Color32,
    pub overview_search: Color32,
    pub overview_warn: Color32,
    pub overview_error: Color32,
    pub whitespace: Color32,
    pub ruler: Color32,
}

impl Default for DecorColors {
    fn default() -> Self {
        let gutter_bg = theme::panel_dark();
        Self {
            gutter_bg,
            active_line_bg: Color32::from_rgba_unmultiplied(255, 255, 255, 10),
            indent_guide: Color32::from_rgba_unmultiplied(255, 255, 255, 16),
            indent_guide_active: Color32::from_rgba_unmultiplied(120, 170, 255, 42),
            diff_added: Color32::from_rgb(78, 201, 120),
            diff_modified: Color32::from_rgb(78, 161, 255),
            diff_removed: Color32::from_rgb(224, 90, 90),
            overview_bg: gutter_bg,
            overview_thumb: Color32::from_rgba_unmultiplied(185, 200, 230, 100),
            overview_caret: Color32::from_rgba_unmultiplied(235, 240, 255, 210),
            overview_search: Color32::from_rgb(90, 165, 255),
            overview_warn: theme::warn(),
            overview_error: theme::error(),
            whitespace: settings::color("Studio", "Whitespace Color", Color32::GRAY),
            ruler: settings::color("Studio", "Ruler Color", Color32::GRAY),
        }
    }
}

fn ruler_columns(value: &str) -> Vec<usize> {
    let mut columns: Vec<_> = value.split(',')
        .filter_map(|s| s.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .collect();
    columns.sort_unstable();
    columns.dedup();
    columns
}

fn with_ruler_columns(value: &str, mut f: impl FnMut(usize)) {
    thread_local! {
        static CACHE: std::cell::RefCell<(String, Vec<usize>)> =
            const { std::cell::RefCell::new((String::new(), Vec::new())) };
    }
    CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.0 != value {
            cache.0.clear();
            cache.0.push_str(value);
            cache.1 = ruler_columns(value);
        }
        for &column in &cache.1 {
            f(column);
        }
    });
}

/// Collects background overlay shapes (active-line highlight, indent guides,
/// whitespace markers, word occurrences) so they can be inserted into a
/// pre-allocated painter slot behind `TextEdit`'s text galley.
pub struct BackdropSink {
    clip_rect: Rect,
    shapes: Vec<egui::Shape>,
}

impl BackdropSink {
    pub fn new(clip_rect: Rect) -> Self {
        Self { clip_rect, shapes: Vec::new() }
    }

    pub fn clip_rect(&self) -> Rect {
        self.clip_rect
    }

    pub fn rect_filled(&mut self, rect: Rect, rounding: impl Into<egui::CornerRadius>, fill: Color32) {
        self.shapes.push(egui::Shape::rect_filled(rect, rounding, fill));
    }

    pub fn circle_filled(&mut self, center: Pos2, radius: f32, fill: Color32) {
        self.shapes.push(egui::Shape::circle_filled(center, radius, fill));
    }

    pub fn line_segment(&mut self, points: [Pos2; 2], stroke: impl Into<Stroke>) {
        self.shapes.push(egui::Shape::line_segment(points, stroke));
    }

    pub fn vline(&mut self, x: f32, y: egui::Rangef, stroke: impl Into<Stroke>) {
        self.shapes.push(egui::Shape::line_segment([Pos2::new(x, y.min), Pos2::new(x, y.max)], stroke));
    }

    pub fn into_shape(self) -> egui::Shape {
        if self.shapes.is_empty() {
            egui::Shape::Noop
        } else {
            egui::Shape::Vec(self.shapes)
        }
    }
}

// Use the laid-out glyphs so tabs, wrapping and horizontal scrolling stay aligned.
fn paint_whitespace(painter: &mut BackdropSink, origin: Pos2, galley: &egui::Galley, color: Color32) {
    let clip = painter.clip_rect().translate(-origin.to_vec2());
    let start = galley.rows.partition_point(|row| row.rect().bottom() < clip.top());
    for row in &galley.rows[start..] {
        if row.rect().top() > clip.bottom() { break; }
        let left = origin.x + row.pos.x;
        let y = origin.y + row.rect().center().y;
        // Glyphs in a bidi/RTL row are stored in logical order, so their x
        // positions are not guaranteed to be monotonic.
        for g in &row.glyphs {
            if g.chr != ' ' && g.chr != '\t' { continue; }
            let gx = row.pos.x + g.pos.x;
            if gx + g.advance_width < clip.left() || gx > clip.right() { continue; }
            let x = left + g.pos.x;
            match g.chr {
                ' ' => { painter.circle_filled(Pos2::new(x + g.advance_width * 0.5, y), 1.1, color); }
                '\t' => {
                    let start_x = x + 2.0;
                    let end = x + g.advance_width - 2.0;
                    if end > start_x {
                        let stroke = Stroke::new(1.0, color);
                        painter.line_segment([Pos2::new(start_x, y), Pos2::new(end, y)], stroke);
                        if end > x + 4.0 {
                            let barb = (end - start_x).min(3.0);
                            for dy in [-3.0, 3.0] {
                                painter.line_segment([Pos2::new(end - barb, y + dy), Pos2::new(end, y)], stroke);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Paints matching-word occurrence highlight rectangles behind the
/// already-laid-out `galley` rows inside `painter.clip_rect()`, avoiding
/// `LayoutJob` / `Galley` rebuilds when moving the caret.
pub(super) fn paint_word_occurrences(
    painter: &mut BackdropSink,
    origin: Pos2,
    galley: &egui::Galley,
    src: &str,
    word: &str,
    color: Color32,
    multiline_index: Option<&super::MultilineIndex>,
) {
    if word.is_empty() || color == Color32::TRANSPARENT || galley.text() != src {
        return;
    }
    let clip = painter.clip_rect().translate(-origin.to_vec2());
    let start_row = galley.rows.partition_point(|row| row.rect().bottom() < clip.top());
    if start_row >= galley.rows.len() {
        return;
    }
    let end_row = start_row
        + galley.rows[start_row..].partition_point(|row| row.rect().top() <= clip.bottom());
    if start_row >= end_row {
        return;
    }

    let start_chars: usize = galley.rows[..start_row]
        .iter()
        .map(|r| r.char_count_including_newline().0)
        .sum();
    let mut byte_idx = if src.is_ascii() {
        start_chars.min(src.len())
    } else {
        src.char_indices()
            .nth(start_chars)
            .map_or(src.len(), |(b, _)| b)
    };

    let mut row_spans: Vec<(usize, usize, usize)> = Vec::with_capacity(end_row - start_row);
    let vis_start_byte = byte_idx;
    for (offset, row) in galley.rows[start_row..end_row].iter().enumerate() {
        let r_start = byte_idx;
        if src.is_ascii() {
            byte_idx = (byte_idx + row.glyphs.len()).min(src.len());
        } else {
            for ch in src[byte_idx..].chars().take(row.glyphs.len()) {
                byte_idx += ch.len_utf8();
            }
        }
        let r_end = byte_idx;
        row_spans.push((start_row + offset, r_start, r_end));
        if row.ends_with_newline && byte_idx < src.len() && src.as_bytes()[byte_idx] == b'\n' {
            byte_idx += 1;
        }
    }
    let vis_end_byte = byte_idx;
    if vis_start_byte >= vis_end_byte {
        return;
    }

    let tok_start = src[..vis_start_byte].rfind('\n').map_or(0, |p| p + 1);
    let tok_end = src[vis_end_byte..]
        .find('\n')
        .map_or(src.len(), |p| vis_end_byte + p);
    let init_state = super::multiline_state_at_byte(src, tok_start, multiline_index);
    let matches: Vec<Range<usize>> =
        super::tokenize_highlight_window(src, tok_start, tok_end, init_state)
            .into_iter()
            .filter(|(r, tok)| {
                r.end > vis_start_byte
                    && r.start < vis_end_byte
                    && super::is_occurrence_ident_tok(*tok)
                    && &src[r.clone()] == word
            })
            .map(|(r, _)| r)
            .collect();
    if matches.is_empty() {
        return;
    }

    let mut mi = 0usize;
    for (row_idx, r_start, r_end) in row_spans {
        while mi < matches.len() && matches[mi].end <= r_start {
            mi += 1;
        }
        let row = &galley.rows[row_idx];
        let row_rect = row.rect();
        let mut k = mi;
        while k < matches.len() && matches[k].start < r_end {
            let m = &matches[k];
            let sub_start = m.start.max(r_start);
            let sub_end = m.end.min(r_end);
            if sub_start < sub_end {
                let col_start = src[r_start..sub_start].chars().count();
                let col_end = col_start + src[sub_start..sub_end].chars().count();
                if let Some(glyphs) = row.glyphs.get(col_start..col_end) {
                    if !glyphs.is_empty() {
                        let mut min_x = f32::INFINITY;
                        let mut max_x = f32::NEG_INFINITY;
                        for g in glyphs {
                            min_x = min_x.min(g.pos.x);
                            max_x = max_x.max(g.pos.x + g.advance_width);
                        }
                        if max_x > min_x {
                            let rect = Rect::from_min_max(
                                Pos2::new(origin.x + row.pos.x + min_x, origin.y + row_rect.top()),
                                Pos2::new(origin.x + row.pos.x + max_x, origin.y + row_rect.bottom()),
                            );
                            if rect.intersects(painter.clip_rect()) {
                                painter.rect_filled(rect, 2.0, color);
                            }
                        }
                    }
                }
            }
            k += 1;
        }
    }
}

/// Paints active-line highlight and crisp vertical indent guides behind the code.
#[allow(clippy::too_many_arguments)]
pub fn paint_editor_guides(
    painter: &mut BackdropSink,
    galley_pos: Pos2,
    editor_rect: Rect,
    galley: &egui::Galley,
    src: &str,
    row_h: f32,
    char_w: f32,
    tab_width: usize,
    caret_line: Option<usize>,
    caret_band_y: Option<(f32, f32)>,
    colors: &DecorColors,
) {
    let tab_w = tab_width.max(1) as f32;
    // 1. Active-line highlight (prefer exact galley cursor row bounds to avoid
    //    any cumulative subpixel row-height drift on lower lines).
    if let Some((y0, y1)) = caret_band_y.or_else(|| {
        caret_line.map(|cl| {
            let y = galley_pos.y + cl.saturating_sub(1) as f32 * row_h;
            (y, y + row_h)
        })
    }) {
        let band = Rect::from_min_max(
            Pos2::new(editor_rect.min.x, y0),
            Pos2::new(editor_rect.max.x, y1),
        );
        if settings::flag("Studio", "Highlight Current Line", true) {
            let tint = settings::overlay_color("Current Line Highlight Color", colors.active_line_bg, 0.32);
            painter.rect_filled(band, 0.0, tint);
        }
    }

    if settings::flag("Studio", "Show Whitespace", false) {
        paint_whitespace(painter, galley_pos, galley, colors.whitespace);
    }
    if let Some(settings::Val::Str(value)) = settings::get("Studio", "Rulers") {
        if !value.is_empty() {
            let color = colors.ruler;
            let clip = painter.clip_rect();
            with_ruler_columns(&value, |column| {
                let x = galley_pos.x + column as f32 * char_w;
                if clip.x_range().contains(x) {
                    painter.vline(x, clip.y_range(), Stroke::new(1.0, color));
                }
            });
        }
    }
    if !settings::flag("Studio", "EnableIndentationRulers", true) { return; }
    let guide_col = settings::overlay_color("IndentationRulerColor", colors.indent_guide, 0.45);
    let active_guide_col = settings::overlay_color("IndentationRulerColor", colors.indent_guide_active, 0.85);
    let clip = painter.clip_rect();
    let first_vis = (((clip.min.y - galley_pos.y) / row_h).floor().max(0.0) as usize).saturating_sub(1);
    let last_vis = (((clip.max.y - galley_pos.y) / row_h).ceil().max(0.0) as usize) + 1;

    // Determine caret's indent level so we can highlight its active scope guide subtly.
    let mut caret_cols = 0usize;
    let lines: Vec<&str> = src.split('\n').collect();
    if let Some(cl) = caret_line.and_then(|l| l.checked_sub(1)) {
        if let Some(line) = lines.get(cl) {
            caret_cols = leading_columns(line, tab_width);
        }
    }

    for (idx, line) in lines.iter().enumerate().skip(first_vis).take(last_vis - first_vis + 1) {
        let cols = if line.trim().is_empty() {
            // Blank lines inherit the minimum indent of nearest non-blank neighbors.
            let prev = lines[..idx].iter().rev().find(|l| !l.trim().is_empty()).map_or(0, |l| leading_columns(l, tab_width));
            let next = lines[idx + 1..].iter().find(|l| !l.trim().is_empty()).map_or(0, |l| leading_columns(l, tab_width));
            prev.min(next)
        } else {
            leading_columns(line, tab_width)
        };
        let levels = cols / tab_width.max(1);
        if levels == 0 {
            continue;
        }
        let y0 = galley_pos.y + idx as f32 * row_h;
        let y1 = y0 + row_h;
        for lv in 1..=levels {
            let x = (galley_pos.x + (lv as f32 * tab_w - tab_w) * char_w).round() + 0.5;
            let col = if caret_cols >= lv * tab_width && caret_line.is_some_and(|cl| cl.abs_diff(idx + 1) <= 24) {
                active_guide_col
            } else {
                guide_col
            };
            painter.line_segment([Pos2::new(x, y0), Pos2::new(x, y1)], Stroke::new(1.0, col));
        }
    }
}

fn leading_columns(line: &str, tab_width: usize) -> usize {
    let mut col = 0usize;
    for c in line.chars() {
        match c {
            ' ' => col += 1,
            '\t' => col = (col / tab_width + 1) * tab_width,
            _ => break,
        }
    }
    col
}

/// Paints crisp `2px` Team Create draft diff bars on the right edge of the gutter.
pub fn paint_diff_gutter(
    painter: &egui::Painter,
    gutter_rect: Rect,
    galley_y: f32,
    row_h: f32,
    diff: &HashMap<usize, LineDiff>,
    colors: &DecorColors,
) {
    if diff.is_empty() {
        return;
    }
    let x = gutter_rect.max.x - 2.5;
    for (&line, &kind) in diff {
        let y = galley_y + line.saturating_sub(1) as f32 * row_h;
        match kind {
            LineDiff::Added => {
                let r = Rect::from_min_max(Pos2::new(x, y + 1.0), Pos2::new(x + 2.0, y + row_h - 1.0));
                painter.rect_filled(r, 1.0, colors.diff_added);
            }
            LineDiff::Modified => {
                let r = Rect::from_min_max(Pos2::new(x, y + 1.0), Pos2::new(x + 2.0, y + row_h - 1.0));
                painter.rect_filled(r, 1.0, colors.diff_modified);
            }
            LineDiff::DeletedAfter => {
                let r = Rect::from_min_max(Pos2::new(x - 1.5, y + row_h - 2.0), Pos2::new(x + 2.0, y + row_h + 1.0));
                painter.rect_filled(r, 0.5, colors.diff_removed);
            }
        }
    }
}

/// Paints the overview scrollbar ruler showing the visible viewport band,
/// errors, warnings, search hits, draft diff markers, and current caret line.
/// Clicking or dragging returns the target 1-based line to center in view.
/// Unified VS Code-style scrollbar + overview ruler on the right edge of the
/// script editor: renders a draggable rounded scroll thumb together with draft
/// diff, search hit, diagnostic, and caret ticks in a single vertical track.
/// Returns the new target vertical scroll offset (`0.0..=max_scroll`) while
/// clicked or dragged.
#[allow(clippy::too_many_arguments)]
pub fn paint_overview_ruler(
    ui: &mut egui::Ui,
    rect: Rect,
    total_lines: usize,
    diags: &[ScriptDiag],
    search_lines: &[usize],
    diff: &HashMap<usize, LineDiff>,
    caret_line: Option<usize>,
    scroll_y: f32,
    content_h: f32,
    viewport_h: f32,
    colors: &DecorColors,
) -> Option<f32> {
    let id = ui.id().with("script_overview_ruler");
    let resp = ui.interact(rect, id, Sense::click_and_drag());
    let p = ui.painter();
    p.rect_filled(rect, 0.0, colors.overview_bg);
    p.line_segment(
        [Pos2::new(rect.min.x + 0.5, rect.min.y), Pos2::new(rect.min.x + 0.5, rect.max.y)],
        Stroke::new(1.0, theme::divider()),
    );

    let track_h = rect.height().max(1.0);
    let content_h = content_h.max(viewport_h).max(1.0);
    let max_scroll = (content_h - viewport_h).max(0.0);
    let visible_frac = (viewport_h / content_h).clamp(0.0, 1.0);
    let thumb_h = (visible_frac * track_h).clamp(26.0_f32.min(track_h), track_h);
    let travel = (track_h - thumb_h).max(0.0);
    let scroll_frac = if max_scroll > 0.5 {
        (scroll_y / max_scroll).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let thumb_y0 = rect.min.y + scroll_frac * travel;
    let thumb_rect = Rect::from_min_max(
        Pos2::new(rect.min.x + 2.5, thumb_y0 + 1.0),
        Pos2::new(rect.max.x - 1.5, (thumb_y0 + thumb_h - 1.0).max(thumb_y0 + 6.0)),
    );
    if max_scroll > 0.5 {
        let base_a = colors.overview_thumb.a() as f32;
        let alpha = if resp.dragged() || resp.is_pointer_button_down_on() {
            (base_a * 1.48).clamp(40.0, 220.0) as u8
        } else if resp.hovered() {
            (base_a * 1.08).clamp(32.0, 180.0) as u8
        } else {
            (base_a * 0.68).clamp(24.0, 140.0) as u8
        };
        p.rect_filled(
            thumb_rect,
            3.5,
            Color32::from_rgba_unmultiplied(
                colors.overview_thumb.r(),
                colors.overview_thumb.g(),
                colors.overview_thumb.b(),
                alpha,
            ),
        );
    }

    if settings::flag("Studio", "Enable Scrollbar Markers", true) {
        let denom = total_lines.max(1) as f32;
        let y_of = |line: usize| -> f32 {
            let frac = line.saturating_sub(1) as f32 / denom;
            rect.min.y + frac * track_h
        };

        // Draft diff markers (left 3px)
        for (&ln, &kind) in diff {
            let y = y_of(ln);
            let col = match kind {
                LineDiff::Added => colors.diff_added,
                LineDiff::Modified => colors.diff_modified,
                LineDiff::DeletedAfter => colors.diff_removed,
            };
            p.rect_filled(Rect::from_min_size(Pos2::new(rect.min.x + 2.0, y), Vec2::new(2.5, 2.5)), 0.5, col);
        }
        // Search hit markers (center)
        for &ln in search_lines {
            let y = y_of(ln);
            p.rect_filled(
                Rect::from_min_size(Pos2::new(rect.min.x + 3.0, y), Vec2::new(rect.width() - 5.0, 2.5)),
                0.5,
                colors.overview_search,
            );
        }
        // Warning markers
        for d in diags.iter().filter(|d| d.severity == DiagSeverity::Warning) {
            let y = y_of(d.line);
            p.rect_filled(
                Rect::from_min_size(Pos2::new(rect.min.x + 2.0, y), Vec2::new(rect.width() - 3.0, 3.0)),
                0.5,
                colors.overview_warn,
            );
        }
        // Error markers (on top)
        for d in diags.iter().filter(|d| d.severity == DiagSeverity::Error) {
            let y = y_of(d.line);
            p.rect_filled(
                Rect::from_min_size(Pos2::new(rect.min.x + 2.0, y), Vec2::new(rect.width() - 3.0, 3.0)),
                0.5,
                colors.overview_error,
            );
        }
        // Current caret line marker
        if let Some(cl) = caret_line {
            let y = y_of(cl);
            p.rect_filled(
                Rect::from_min_size(Pos2::new(rect.min.x + 1.5, y), Vec2::new(rect.width() - 3.0, 2.0)),
                0.5,
                colors.overview_caret,
            );
        }
    }

    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let grab_id = id.with("grab");
    if max_scroll > 0.5 && travel > 0.5 {
        if let Some(pos) = resp.interact_pointer_pos() {
            if resp.drag_started() || (resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed())) {
                let grab = if pos.y >= thumb_y0 && pos.y <= thumb_y0 + thumb_h {
                    pos.y - thumb_y0
                } else {
                    thumb_h * 0.5
                };
                ui.ctx().data_mut(|d| d.insert_temp(grab_id, grab));
            }
            if resp.clicked() || resp.dragged() || resp.is_pointer_button_down_on() {
                let grab = ui
                    .ctx()
                    .data(|d| d.get_temp::<f32>(grab_id))
                    .unwrap_or(thumb_h * 0.5);
                let target_frac = ((pos.y - grab - rect.min.y) / travel).clamp(0.0, 1.0);
                return Some(target_frac * max_scroll);
            }
        }
    }
    if !resp.is_pointer_button_down_on() && !resp.dragged() {
        ui.ctx().data_mut(|d| d.remove::<f32>(grab_id));
    }
    None
}

// ------------------------------------------------------------------ floating overlays

/// Clean `char_builder`-style toggle pill for Find bar (`Aa`, `ab`, `.*`).
fn toggle_chip(ui: &mut egui::Ui, label: &str, active: &mut bool, tip: &str) -> bool {
    let font = FontId::monospace(11.0);
    let tw = ui.fonts_mut(|f| f.layout_no_wrap(label.into(), font.clone(), theme::text()).size().x);
    let (r, resp) = ui.allocate_exact_size(Vec2::new((tw + 10.0).max(22.0), 20.0), Sense::click());
    let p = ui.painter();
    if *active {
        p.rect_filled(r, 4.0, theme::accent());
    } else if resp.hovered() {
        p.rect_filled(r, 4.0, theme::hover_bg());
    } else {
        p.rect_filled(r, 4.0, theme::panel());
        p.rect_stroke(r, 4.0, Stroke::new(1.0, theme::divider()), StrokeKind::Inside);
    }
    p.text(
        r.center(),
        Align2::CENTER_CENTER,
        label,
        font,
        if *active { theme::text_on(theme::accent()) } else { theme::text_dim() },
    );
    let clicked = resp.on_hover_text(tip).clicked();
    if clicked {
        *active = !*active;
    }
    clicked
}

/// Clean icon button matching `char_builder.rs` aesthetics.
pub fn crisp_icon_btn(ui: &mut egui::Ui, icon: &str, active: bool, tip: &str) -> bool {
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::click());
    let p = ui.painter();
    if active {
        p.rect_filled(r, 4.0, theme::active_tab());
        p.rect_stroke(r, 4.0, Stroke::new(1.0, theme::accent()), StrokeKind::Inside);
    } else if resp.hovered() {
        p.rect_filled(r, 4.0, theme::hover_bg());
    }
    let col = if active || resp.hovered() { Color32::WHITE } else { theme::text_dim() };
    ti::paint(p, Rect::from_center_size(r.center(), Vec2::splat(13.5)), icon, col);
    resp.on_hover_text(tip).clicked()
}

pub enum FindAction {
    None,
    Jump(Range<usize>),
    ReplaceCurrent,
    ReplaceAll,
}

/// Floating Find & Replace bar docked cleanly inside the script editor's top-right.
pub fn draw_find_bar(
    ui: &mut egui::Ui,
    find: &mut FindState,
    matches: &[Range<usize>],
    id_salt: egui::Id,
) -> FindAction {
    let mut act = FindAction::None;
    egui::Frame::NONE
        .fill(theme::panel())
        .stroke(Stroke::new(1.0, theme::divider()))
        .corner_radius(6.0)
        .shadow(egui::epaint::Shadow {
            offset: [0, 4],
            blur: 14,
            spread: 0,
            color: Color32::from_black_alpha(120),
        })
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_min_width(350.0);
            ui.horizontal(|ui| {
                if crisp_icon_btn(
                    ui,
                    if find.show_replace { "chevron-down" } else { "chevron-right" },
                    false,
                    "Toggle Replace (Ctrl+H)",
                ) {
                    find.show_replace = !find.show_replace;
                }
                let qid = id_salt.with("find_query");
                let resp = egui::Frame::NONE
                    .fill(theme::panel_dark())
                    .stroke(Stroke::new(1.0, theme::divider()))
                    .corner_radius(4.0)
                    .inner_margin(egui::Margin::symmetric(6, 3))
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut find.query)
                                .id(qid)
                                .frame(egui::Frame::NONE)
                                .hint_text("Find…")
                                .desired_width(146.0),
                        )
                    })
                    .inner;
                if find.focus_query {
                    resp.request_focus();
                    find.focus_query = false;
                }
                if resp.changed() {
                    find.current = 0;
                    if let Some(m) = matches.first() {
                        act = FindAction::Jump(m.clone());
                    }
                }
                toggle_chip(ui, "Aa", &mut find.match_case, "Match Case");
                toggle_chip(ui, "ab", &mut find.whole_word, "Whole Word");
                toggle_chip(ui, ".*", &mut find.use_regex, "Regular Expression");

                let count_label = if find.query.is_empty() {
                    String::new()
                } else if matches.is_empty() {
                    "No results".into()
                } else {
                    format!("{} of {}", (find.current % matches.len()) + 1, matches.len())
                };
                if !count_label.is_empty() {
                    ui.label(
                        egui::RichText::new(count_label)
                            .size(11.0)
                            .color(if matches.is_empty() { theme::error() } else { theme::text_dim() }),
                    );
                }

                let enter = resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let shift = ui.input(|i| i.modifiers.shift);
                let prev_click = crisp_icon_btn(ui, "arrow-up", false, "Previous match (Shift+Enter)")
                    || (enter && shift);
                let next_click = crisp_icon_btn(ui, "arrow-down", false, "Next match (Enter)")
                    || (enter && !shift);
                if !matches.is_empty() {
                    if next_click {
                        find.current = (find.current + 1) % matches.len();
                        act = FindAction::Jump(matches[find.current].clone());
                    } else if prev_click {
                        find.current = (find.current + matches.len() - 1) % matches.len();
                        act = FindAction::Jump(matches[find.current].clone());
                    }
                }
                if crisp_icon_btn(ui, "x", false, "Close (Esc)")
                    || ui.input(|i| i.key_pressed(egui::Key::Escape))
                {
                    find.open = false;
                }
            });

            if find.show_replace {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_space(26.0);
                    egui::Frame::NONE
                        .fill(theme::panel_dark())
                        .stroke(Stroke::new(1.0, theme::divider()))
                        .corner_radius(4.0)
                        .inner_margin(egui::Margin::symmetric(6, 3))
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut find.replace_with)
                                    .id(id_salt.with("replace_query"))
                                    .frame(egui::Frame::NONE)
                                    .hint_text("Replace with…")
                                    .desired_width(146.0),
                            );
                        });
                    if ui
                        .add_enabled(!matches.is_empty(), egui::Button::new(egui::RichText::new("Replace").size(11.5)).corner_radius(4.0))
                        .clicked()
                    {
                        act = FindAction::ReplaceCurrent;
                    }
                    if ui
                        .add_enabled(!matches.is_empty(), egui::Button::new(egui::RichText::new("Replace All").size(11.5)).corner_radius(4.0))
                        .clicked()
                    {
                        act = FindAction::ReplaceAll;
                    }
                });
            }
        });
    act
}

/// Compact floating Go-to-Line pill (`Ctrl+G`). Returns target 1-based line on Enter.
pub fn draw_goto_line_bar(
    ui: &mut egui::Ui,
    goto: &mut GotoLineState,
    total_lines: usize,
    id_salt: egui::Id,
) -> Option<usize> {
    let mut target = None;
    egui::Frame::NONE
        .fill(theme::panel_dark())
        .stroke(Stroke::new(1.0, theme::divider()))
        .corner_radius(6.0)
        .inner_margin(egui::Margin::symmetric(8, 5))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("Go to line (1–{total_lines}):"))
                        .size(11.5)
                        .color(theme::text_dim()),
                );
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut goto.input)
                        .id(id_salt.with("goto_line"))
                        .desired_width(64.0),
                );
                if goto.focus {
                    resp.request_focus();
                    goto.focus = false;
                }
                if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    if let Ok(ln) = goto.input.trim().parse::<usize>() {
                        target = Some(ln.clamp(1, total_lines.max(1)));
                        goto.open = false;
                    }
                }
                if crisp_icon_btn(ui, "x", false, "Close (Esc)")
                    || ui.input(|i| i.key_pressed(egui::Key::Escape))
                {
                    goto.open = false;
                }
            });
        });
    target
}

/// Floating signature help pill rendered cleanly above the active caret.
pub fn paint_signature_popup(ctx: &egui::Context, caret_rect: Rect, sig: &SignatureHelp) {
    let pos = Pos2::new(caret_rect.min.x, (caret_rect.min.y - 30.0).max(8.0));
    egui::Area::new(egui::Id::new("script_sig_help"))
        .order(egui::Order::Tooltip)
        .fixed_pos(pos)
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(theme::panel_dark())
                .stroke(Stroke::new(1.0, theme::divider()))
                .corner_radius(5.0)
                .inner_margin(egui::Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.label(
                            egui::RichText::new(format!("{}(", sig.callee))
                                .monospace()
                                .size(11.5)
                                .color(theme::text()),
                        );
                        for (idx, param) in sig.params.iter().enumerate() {
                            if idx > 0 {
                                ui.label(egui::RichText::new(", ").monospace().size(11.5).color(theme::text_dim()));
                            }
                            let active = idx == sig.active_param
                                || (sig.active_param >= sig.params.len()
                                    && idx + 1 == sig.params.len()
                                    && param.starts_with("..."));
                            let mut rt = egui::RichText::new(param).monospace().size(11.5);
                            if active {
                                rt = rt.strong().color(Color32::from_rgb(130, 195, 255));
                            } else {
                                rt = rt.color(theme::text_dim());
                            }
                            ui.label(rt);
                        }
                        let tail = match &sig.ret {
                            Some(r) => format!(") -> {r}"),
                            None => ")".into(),
                        };
                        ui.label(egui::RichText::new(tail).monospace().size(11.5).color(theme::text()));
                    });
                });
        });
}

/// Unified floating hover card combining type/symbol info and diagnostics at pointer.
pub fn paint_hover_card(
    ctx: &egui::Context,
    anchor: Pos2,
    hover: Option<&HoverInfo>,
    diags: &[&ScriptDiag],
) {
    if hover.is_none() && diags.is_empty() {
        return;
    }
    let pos = Pos2::new(anchor.x + 12.0, anchor.y + 18.0);
    egui::Area::new(egui::Id::new("script_hover_card"))
        .order(egui::Order::Tooltip)
        .fixed_pos(pos)
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(theme::panel_dark())
                .stroke(Stroke::new(1.0, theme::divider()))
                .corner_radius(6.0)
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.set_max_width(440.0);
                    if let Some(h) = hover {
                        ui.label(egui::RichText::new(&h.title).monospace().size(12.0).color(theme::text()));
                        if let Some(det) = &h.detail {
                            ui.label(egui::RichText::new(det).size(11.0).color(theme::text_dim()));
                        }
                        if h.goto.is_some() {
                            ui.label(
                                egui::RichText::new("Ctrl+Click or F12 to go to definition")
                                    .size(10.5)
                                    .color(theme::text_dim()),
                            );
                        }
                    }
                    if hover.is_some() && !diags.is_empty() {
                        ui.add_space(4.0);
                        ui.separator();
                        ui.add_space(2.0);
                    }
                    for d in diags {
                        let (icon, col) = match d.severity {
                            DiagSeverity::Error => ("✖", theme::error()),
                            DiagSeverity::Warning => ("⚠", theme::warn()),
                        };
                        ui.label(
                            egui::RichText::new(format!("{icon} {}", d.message))
                                .size(11.5)
                                .color(col),
                        );
                    }
                });
        });
}

/// Sleek modal window for `Ctrl+Shift+F` Find in All Scripts.
/// Returns `(script_ref, line)` when the user clicks a search result.
pub fn draw_global_find_window(
    ctx: &egui::Context,
    state: &mut GlobalFindState,
    refresh_hits: impl FnOnce(&str, bool, bool, usize) -> Vec<GlobalFindHit>,
) -> Option<(Ref, usize)> {
    if !state.open {
        return None;
    }
    let mut jump = None;
    let mut open = state.open;
    let mut esc_close = false;
    let frame = egui::Frame::window(&ctx.global_style())
        .fill(theme::panel())
        .stroke(Stroke::new(1.0, theme::divider()))
        .corner_radius(6.0)
        .inner_margin(egui::Margin::same(12));
    let screen = ctx.content_rect();
    let default_w = 560.0_f32.min(screen.width() - 40.0).max(400.0);
    let default_h = 400.0_f32.min(screen.height() - 80.0).max(240.0);
    let default_pos = Pos2::new(
        (screen.center().x - default_w * 0.5).max(16.0),
        (screen.center().y - default_h * 0.5 - 24.0).max(56.0),
    );
    let mobile = rustudio_core::rustudio_settings::mobile_ui();
    let contents = |ui: &mut egui::Ui| {
        let live = settings::flag("Studio", "EnableFindOnType", true);
        let limit = settings::studio("MaxFindReplaceAllResults", 20000.0).max(0.0) as usize;
        let mut submit = false;
        ui.horizontal(|ui| {
            let input_w = (ui.available_width() - if live { 68.0 } else { 126.0 }).max(70.0);
            let resp = egui::Frame::NONE
                .fill(theme::panel_dark())
                .stroke(Stroke::new(1.0, theme::divider()))
                .corner_radius(4.0)
                .inner_margin(egui::Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut state.query)
                            .id(egui::Id::new("script_global_find_input"))
                            .frame(egui::Frame::NONE)
                            .hint_text("Search across all scripts…")
                            .desired_width(input_w - 16.0),
                    )
                })
                .inner;
            if state.focus {
                resp.request_focus();
                state.focus = false;
            }
            toggle_chip(ui, "Aa", &mut state.match_case, "Match Case");
            toggle_chip(ui, "ab", &mut state.whole_word, "Whole Word");
            if !live {
                submit = ui.button("Find").clicked()
                    || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                if submit { resp.request_focus(); }
            }
        });

        let key = format!("{}|{}|{}|{limit}", state.query, state.match_case, state.whole_word);
        if submit || key != state.last_query_key {
            state.rows.clear();
            state.hits.clear();
            if !state.query.is_empty() && (live || submit) {
                state.hits = refresh_hits(&state.query, state.match_case, state.whole_word, limit);
                for (i, hit) in state.hits.iter().enumerate() {
                    if i == 0 || state.hits[i - 1].script_ref != hit.script_ref {
                        state.rows.push((i, true));
                    }
                    state.rows.push((i, false));
                }
                state.last_query_key = key;
            } else {
                state.last_query_key.clear();
            }
        }

        ui.add_space(6.0);
        let status = if state.query.is_empty() {
            "Search every Script, LocalScript, and ModuleScript in this place.".to_string()
        } else if state.last_query_key.is_empty() {
            "Press Enter or click Find to search.".to_string()
        } else if state.hits.len() == limit {
            format!("Showing up to {limit} matches (Max Results)")
        } else {
            format!("{} match{} across scripts", state.hits.len(), if state.hits.len() == 1 { "" } else { "es" })
        };
        ui.label(egui::RichText::new(status).size(11.5).color(theme::text_dim()));
        ui.add_space(4.0);
        ui.separator();

        let row_h = if mobile { 36.0 } else { 22.0 };
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, row_h, state.rows.len(), |ui, visible| {
                for &(i, header) in &state.rows[visible] {
                    let hit = &state.hits[i];
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h),
                        if header { Sense::hover() } else { Sense::click() });
                    if header {
                        ui.painter().text(r.left_center(), Align2::LEFT_CENTER, &hit.script_path,
                            FontId::proportional(12.0), theme::text());
                        continue;
                    }
                    if resp.hovered() {
                        ui.painter().rect_filled(r, 4.0, theme::hover_bg());
                    }
                    let line_tag = format!("{:>4}", hit.line);
                    ui.painter().text(
                        Pos2::new(r.min.x + 6.0, r.center().y),
                        Align2::LEFT_CENTER,
                        &line_tag,
                        FontId::monospace(11.0),
                        theme::text_dim(),
                    );
                    ui.painter().text(
                        Pos2::new(r.min.x + 42.0, r.center().y),
                        Align2::LEFT_CENTER,
                        &hit.preview,
                        FontId::monospace(11.5),
                        theme::text(),
                    );
                    if resp.clicked() {
                        jump = Some((hit.script_ref, hit.line));
                    }
                }
            });

        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            esc_close = true;
        }
    };
    if mobile {
        // The script drawer occupies the foreground. Keep search above it and
        // leave the results accessible when the landscape keyboard opens.
        let [left, top, right, bottom] = crate::android_bridge::safe_insets_for(ctx);
        let keyboard = crate::android_bridge::ime_height_for(ctx);
        let safe = Rect::from_min_max(
            screen.min + Vec2::new(left, top),
            screen.max - Vec2::new(right, bottom.max(keyboard)),
        );
        let id = egui::Id::new("mobile_script_global_find");
        let area = egui::Modal::default_area(id)
            .anchor(Align2::CENTER_CENTER, safe.center() - screen.center());
        let response = egui::Modal::new(id).area(area).frame(frame).show(ctx, |ui| {
            ui.set_width((safe.width() - 40.0).clamp(220.0, 560.0));
            ui.set_height((safe.height() - 40.0).clamp(105.0, 400.0));
            ui.horizontal(|ui| {
                ui.strong("Find in All Scripts");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Done").clicked() {
                        open = false;
                    }
                });
            });
            contents(ui);
        });
        open &= !response.should_close();
    } else {
        egui::Window::new("Find in All Scripts")
            .id(egui::Id::new("script_global_find"))
            .collapsible(false)
            .resizable(true)
            .default_pos(default_pos)
            .default_size([default_w, default_h])
            .min_size([400.0, 240.0])
            .frame(frame)
            .open(&mut open)
            .show(ctx, contents);
    }
    state.open = open && !esc_close && jump.is_none();
    jump
}

/// Suppress unused import warnings when only partial API is used in tests.
#[allow(dead_code)]
fn _keep_analysis_type(_: &AnalysisResult) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rulers_ignore_invalid_and_duplicate_columns() {
        assert_eq!(ruler_columns("120, 80, 0, invalid, -1, 80, "), [80, 120]);
        assert!(ruler_columns("").is_empty());
    }

    #[test]
    fn whitespace_marks_only_spaces_and_tabs_in_visible_rows() {
        let ctx = egui::Context::default();
        let mut count = 0usize;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let painter = ui.painter().with_clip_rect(Rect::from_min_size(Pos2::ZERO, Vec2::splat(200.0)));
            let galley = painter.layout_no_wrap("a b\tc".into(), FontId::monospace(14.0), Color32::WHITE);
            let mut backdrop = BackdropSink::new(painter.clip_rect());
            paint_whitespace(&mut backdrop, Pos2::ZERO, &galley, Color32::RED);
            paint_whitespace(&mut backdrop, Pos2::new(0.0, 300.0), &galley, Color32::RED);
            count = backdrop.shapes.iter().filter(|s| match s {
                egui::Shape::Circle(c) => c.fill == Color32::RED,
                egui::Shape::LineSegment { stroke, .. } => stroke.color == Color32::RED,
                _ => false,
            }).count();
        });
        out.textures_delta.clear();
        assert_eq!(count, 4, "one dot and three arrow segments");
    }

    #[test]
    fn matching_pair_finds_brackets_and_luau_blocks() {
        let src = "local function foo(a, b)\n    return (a + b)\nend";
        let open_p = src.find("(a + b)").unwrap();
        let (a, b) = matching_pair(src, open_p + 1).expect("paren pair");
        assert_eq!(&src[a], "(");
        assert_eq!(&src[b], ")");

        let fn_pos = src.find("function").unwrap();
        let (fa, fb) = matching_pair(src, fn_pos + 2).expect("function..end");
        assert_eq!(&src[fa], "function");
        assert_eq!(&src[fb], "end");
    }

    #[test]
    fn line_diff_marks_added_modified_and_deleted() {
        let base = "local a = 1\nlocal b = 2\nlocal c = 3\n";
        let cur = "local a = 1\nlocal b = 99\nlocal extra = true\nlocal c = 3\n";
        let d = compute_line_diff(base, cur);
        assert_eq!(d.get(&2), Some(&LineDiff::Modified));
        assert_eq!(d.get(&3), Some(&LineDiff::Added));
        assert_eq!(d.get(&1), None);
    }

    #[test]
    fn function_spans_tracks_enclosing_functions() {
        let src = "local function Alpha()\n    local x = 1\nend\n\nlocal function Beta(a)\n    if a then\n        print(a)\n    end\nend\n";
        let fns = function_spans(src);
        assert_eq!(fns.len(), 2);
        assert_eq!((fns[0].name.as_str(), fns[0].start_line, fns[0].end_line), ("Alpha", 1, 3));
        assert_eq!((fns[1].name.as_str(), fns[1].start_line, fns[1].end_line), ("Beta", 5, 9));
    }
}
