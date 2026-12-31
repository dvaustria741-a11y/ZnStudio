//! Daily script editing operations: file indent auto-detection, auto-`end`
//! block closing, line/selection shortcuts (`Ctrl+/`, `Alt+Up/Down`,
//! `Shift+Alt+Down`, `Tab`/`Shift+Tab`, `Ctrl+D`, `Ctrl+G`, `F12`), and
//! Find / Replace / Find in All Scripts.

use std::collections::HashMap;
use std::ops::Range;

use egui::text::{CCursor, CCursorRange};
use egui::{Event, Key};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::WeakDom;

use super::indent;
use super::{tokenize, Tok};

// ------------------------------------------------------------------ indent detection

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIndent {
    pub spaces: bool,
    pub width: usize,
}

impl FileIndent {
    pub fn unit(self) -> String {
        if self.spaces { " ".repeat(self.width) } else { "\t".to_string() }
    }

    pub fn status_label(self) -> String {
        if self.spaces {
            format!("Spaces: {}", self.width)
        } else {
            format!("Tabs: {}", self.width)
        }
    }
}

/// Auto-detects whether `src` uses tabs or spaces (and 2 vs 4 space width),
/// falling back to `cfg` when the script has no indented lines yet.
pub fn detect_file_indent(src: &str, cfg: &indent::Cfg) -> FileIndent {
    let mut tab_lines = 0usize;
    let mut space_lines = 0usize;
    let mut diff_counts: HashMap<usize, usize> = HashMap::new();
    let mut prev_spaces: Option<usize> = None;

    for line in src.lines().take(400) {
        let trimmed = line.trim_start_matches([' ', '\t']);
        if trimmed.is_empty() || trimmed.starts_with("--") {
            continue;
        }
        let ws = &line[..line.len() - trimmed.len()];
        if ws.is_empty() {
            prev_spaces = Some(0);
            continue;
        }
        if ws.starts_with('\t') {
            tab_lines += 1;
            prev_spaces = None;
        } else if ws.bytes().all(|b| b == b' ') {
            space_lines += 1;
            let n = ws.len();
            if let Some(prev) = prev_spaces {
                let d = n.abs_diff(prev);
                if matches!(d, 2 | 4 | 8) {
                    *diff_counts.entry(d).or_insert(0) += 1;
                }
            } else if matches!(n, 2 | 4) {
                *diff_counts.entry(n).or_insert(0) += 1;
            }
            prev_spaces = Some(n);
        }
    }

    if tab_lines == 0 && space_lines == 0 {
        return FileIndent { spaces: cfg.spaces, width: cfg.width };
    }
    if space_lines > tab_lines {
        let width = if diff_counts.get(&2).copied().unwrap_or(0)
            > diff_counts.get(&4).copied().unwrap_or(0)
        {
            2
        } else {
            cfg.width.max(2)
        };
        FileIndent { spaces: true, width }
    } else {
        FileIndent { spaces: false, width: cfg.width }
    }
}

// ------------------------------------------------------------------ auto-end detection

/// Returns `"end"` or `"until "` if the line ending at `at` opens a Luau block
/// that is currently unclosed in the script (more openers than closers).
pub fn auto_close_block_keyword(src: &str, at: usize) -> Option<&'static str> {
    let before = &src[..at.min(src.len())];
    let ls = before.rfind('\n').map_or(0, |p| p + 1);
    let line = &before[ls..];

    // Check if this line itself leaves an open block on the stack.
    let mut line_opened: Option<&'static str> = None;
    let mut line_depth = 0i32;
    let mut prev_kw: Option<&str> = None;
    let mut line_expr_depth = 0i32;
    let mut line_in_elseif = false;
    for (r, tok) in tokenize(line) {
        if tok == Tok::Comment {
            continue;
        }
        let w = &line[r];
        if tok == Tok::Plain && w.trim().is_empty() {
            continue;
        }
        let after_accessor = matches!(prev_kw, Some("." | ":"));
        if !after_accessor {
            match (tok, w) {
                (Tok::Keyword, "if") => {
                    let is_expr = matches!(
                        prev_kw,
                        Some("=" | "return" | "and" | "or" | "not" | "(" | "," | "{" | "[")
                    ) || (line_expr_depth > 0
                        && matches!(prev_kw, Some("then" | "else" | "elseif")));
                    if is_expr {
                        line_expr_depth += 1;
                    } else {
                        line_in_elseif = false;
                    }
                }
                (Tok::Keyword, "elseif") if line_expr_depth == 0 => {
                    line_in_elseif = true;
                }
                (Tok::Keyword, "else") if line_expr_depth > 0 => {
                    line_expr_depth -= 1;
                }
                (Tok::Keyword, "function" | "do") => {
                    line_depth += 1;
                    line_opened = Some("end");
                }
                (Tok::Keyword, "then") => {
                    if line_expr_depth == 0 {
                        if line_in_elseif {
                            line_in_elseif = false;
                        } else {
                            line_depth += 1;
                            line_opened = Some("end");
                        }
                    }
                }
                (Tok::Keyword, "repeat") => {
                    line_depth += 1;
                    line_opened = Some("until ");
                }
                (Tok::Keyword, "end" | "until") => {
                    line_depth -= 1;
                    if line_depth <= 0 {
                        line_opened = None;
                    }
                }
                _ => {}
            }
        }
        prev_kw = Some(w);
    }
    let closer = line_opened?;
    if line_depth <= 0 {
        return None;
    }

    // Count net block balance across the entire file; only insert `end`/`until`
    // if there is genuinely an unclosed block (balance > 0).
    let mut balance = 0i32;
    let mut prev: Option<&str> = None;
    let mut expr_depth = 0i32;
    let mut in_elseif = false;
    for (r, tok) in tokenize(src) {
        if tok == Tok::Comment {
            continue;
        }
        let w = &src[r];
        if tok == Tok::Plain && w.trim().is_empty() {
            continue;
        }
        let after_accessor = matches!(prev, Some("." | ":"));
        if !after_accessor {
            match (tok, w) {
                (Tok::Keyword, "if") => {
                    // Only treat `if` after `then`/`else`/`elseif` as an `if`-expression
                    // when already inside an `if`-expression; otherwise `if a then\n if b then`
                    // and `else\n if b then` are normal statement blocks that need their own `end`.
                    let is_expr = matches!(
                        prev,
                        Some("=" | "return" | "and" | "or" | "not" | "(" | "," | "{" | "[")
                    ) || (expr_depth > 0
                        && matches!(prev, Some("then" | "else" | "elseif")));
                    if is_expr {
                        expr_depth += 1;
                    } else {
                        in_elseif = false;
                    }
                }
                (Tok::Keyword, "elseif") if expr_depth == 0 => {
                    in_elseif = true;
                }
                (Tok::Keyword, "then") => {
                    if expr_depth == 0 {
                        if in_elseif {
                            in_elseif = false;
                        } else {
                            balance += 1;
                        }
                    }
                }
                (Tok::Keyword, "else") => {
                    if expr_depth > 0 {
                        expr_depth -= 1;
                    }
                }
                (Tok::Keyword, "function" | "do" | "repeat") => balance += 1,
                (Tok::Keyword, "end" | "until") => balance -= 1,
                _ => {}
            }
        }
        prev = Some(w);
    }

    if balance > 0 { Some(closer) } else { None }
}

// ------------------------------------------------------------------ keyboard shortcuts

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutOutcome {
    pub text_changed: bool,
    pub open_find: bool,
    pub open_replace: bool,
    pub open_global_find: bool,
    pub open_goto_line: bool,
    pub goto_definition: bool,
    pub format_document: bool,
    pub close_tab: bool,
    pub next_tab: bool,
}

fn byte_of(text: &str, ch: usize) -> usize {
    text.char_indices().nth(ch).map_or(text.len(), |(i, _)| i)
}

fn char_of(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].chars().count()
}

fn line_start(src: &str, at: usize) -> usize {
    src[..at.min(src.len())].rfind('\n').map_or(0, |p| p + 1)
}

fn line_end(src: &str, at: usize) -> usize {
    let at = at.min(src.len());
    src[at..].find('\n').map_or(src.len(), |p| at + p)
}

pub(crate) fn push_undo(state: &mut egui::text_edit::TextEditState, snap: &str, sec: usize, pri: usize) {
    let r = if pri == sec {
        CCursorRange::one(CCursor::new(char_of(snap, pri)))
    } else {
        CCursorRange::two(CCursor::new(char_of(snap, sec)), CCursor::new(char_of(snap, pri)))
    };
    let mut undoer = state.undoer();
    undoer.add_undo(&(r, snap.to_owned()));
    state.set_undoer(undoer);
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Where a selection's end goes when the lines from `ls` became `out`. It stays on its
/// line: what was removed after it doesn't pull it back into the line above, where the
/// byte could fall inside a letter such as `é`.
fn selection_end(b: usize, total_delta: isize, start: usize, ls: usize, out: &str) -> usize {
    let last_line = ls + out.rfind('\n').map_or(0, |p| p + 1);
    b.saturating_add_signed(total_delta).max(start).max(last_line)
}

/// Toggle `-- ` comments on lines spanning `a..b`. Returns new `(sec, pri)`.
pub fn toggle_comment(text: &mut String, sec: usize, pri: usize) -> (usize, usize) {
    let (a, b) = (sec.min(pri), sec.max(pri));
    let ls = line_start(text, a);
    let eff_b = if b > a && b > 0 && text.as_bytes().get(b - 1) == Some(&b'\n') {
        b - 1
    } else {
        b
    };
    let le = line_end(text, eff_b);
    let (out, first_delta, total_delta) = comment_replacement(&text[ls..le]);
    text.replace_range(ls..le, &out);
    if sec == pri {
        let np = ((pri as isize + first_delta).max(ls as isize) as usize).min(text.len());
        (np, np)
    } else {
        let na = ((a as isize + first_delta).max(ls as isize) as usize).min(text.len());
        let nb = selection_end(b, total_delta, na, ls, &out).min(text.len());
        if sec <= pri { (na, nb) } else { (nb, na) }
    }
}

pub(crate) fn comment_replacement(block: &str) -> (String, isize, isize) {
    let lines: Vec<&str> = block.split('\n').collect();
    let all_commented = !block.trim().is_empty() && lines.iter().filter(|l| !l.trim().is_empty()).all(|l| {
        let t = l.trim_start_matches([' ', '\t']);
        t.starts_with("--")
    });
    let mut out = String::with_capacity(block.len() + lines.len() * 3);
    let mut first_delta: isize = 0;
    let mut total_delta: isize = 0;
    for (idx, l) in lines.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let trimmed = l.trim_start_matches([' ', '\t']);
        let lead = l.len() - trimmed.len();
        if trimmed.is_empty() && lines.len() > 1 {
            out.push_str(l);
            continue;
        }
        if all_commented {
            out.push_str(&l[..lead]);
            if let Some(rest) = trimmed.strip_prefix("-- ") {
                out.push_str(rest);
                if idx == 0 { first_delta = -3; }
                total_delta -= 3;
            } else if let Some(rest) = trimmed.strip_prefix("--") {
                out.push_str(rest);
                if idx == 0 { first_delta = -2; }
                total_delta -= 2;
            } else {
                out.push_str(trimmed);
            }
        } else {
            out.push_str(&l[..lead]);
            out.push_str("-- ");
            out.push_str(trimmed);
            if idx == 0 { first_delta = 3; }
            total_delta += 3;
        }
    }
    (out, first_delta, total_delta)
}

/// Move selected lines up (`up = true`) or down (`up = false`).
pub fn move_lines(text: &mut String, sec: usize, pri: usize, up: bool) -> (usize, usize, bool) {
    let (a, b) = (sec.min(pri), sec.max(pri));
    let ls = line_start(text, a);
    let eff_b = if b > a && b > 0 && text.as_bytes().get(b - 1) == Some(&b'\n') { b - 1 } else { b };
    let le = line_end(text, eff_b);
    if up {
        if ls == 0 {
            return (sec, pri, false);
        }
        let prev_ls = line_start(text, ls - 1);
        let prev_line = text[prev_ls..ls - 1].to_string();
        let cur_block = text[ls..le].to_string();
        let replacement = format!("{cur_block}\n{prev_line}");
        let shift = prev_line.len() + 1;
        text.replace_range(prev_ls..le, &replacement);
        (sec.saturating_sub(shift), pri.saturating_sub(shift), true)
    } else {
        if le >= text.len() {
            return (sec, pri, false);
        }
        let next_ls = le + 1;
        let next_le = line_end(text, next_ls);
        let next_line = text[next_ls..next_le].to_string();
        let cur_block = text[ls..le].to_string();
        let replacement = format!("{next_line}\n{cur_block}");
        let shift = next_line.len() + 1;
        text.replace_range(ls..next_le, &replacement);
        ((sec + shift).min(text.len()), (pri + shift).min(text.len()), true)
    }
}

/// Duplicate selected lines downwards (`down = true`) or upwards.
pub fn duplicate_lines(text: &mut String, sec: usize, pri: usize, down: bool) -> (usize, usize) {
    let (a, b) = (sec.min(pri), sec.max(pri));
    let ls = line_start(text, a);
    let eff_b = if b > a && b > 0 && text.as_bytes().get(b - 1) == Some(&b'\n') { b - 1 } else { b };
    let le = line_end(text, eff_b);
    let block = text[ls..le].to_string();
    let shift = block.len() + 1;
    let insert = format!("\n{block}");
    text.insert_str(le, &insert);
    if down {
        (sec + shift, pri + shift)
    } else {
        (sec, pri)
    }
}

/// Indent (`outdent = false`) or outdent (`outdent = true`) all lines in `sec..pri`.
pub fn indent_lines(text: &mut String, sec: usize, pri: usize, unit: &str, width: usize, outdent: bool) -> (usize, usize, bool) {
    let (a, b) = (sec.min(pri), sec.max(pri));
    let ls = line_start(text, a);
    let eff_b = if b > a && b > 0 && text.as_bytes().get(b - 1) == Some(&b'\n') { b - 1 } else { b };
    let le = line_end(text, eff_b);
    let block = text[ls..le].to_string();
    let lines: Vec<&str> = block.split('\n').collect();
    let mut out = String::with_capacity(block.len() + lines.len() * unit.len());
    let mut first_delta: isize = 0;
    let mut total_delta: isize = 0;
    let mut changed = false;
    for (idx, l) in lines.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if outdent {
            if let Some(rest) = l.strip_prefix('\t') {
                out.push_str(rest);
                if idx == 0 { first_delta = -1; }
                total_delta -= 1;
                changed = true;
            } else {
                let sp = l.bytes().take(width).take_while(|&b| b == b' ').count();
                if sp > 0 {
                    out.push_str(&l[sp..]);
                    if idx == 0 { first_delta = -(sp as isize); }
                    total_delta -= sp as isize;
                    changed = true;
                } else {
                    out.push_str(l);
                }
            }
        } else {
            out.push_str(unit);
            out.push_str(l);
            if idx == 0 { first_delta = unit.len() as isize; }
            total_delta += unit.len() as isize;
            changed = true;
        }
    }
    if !changed {
        return (sec, pri, false);
    }
    text.replace_range(ls..le, &out);
    if sec == pri {
        let np = ((pri as isize + first_delta).max(ls as isize) as usize).min(text.len());
        (np, np, true)
    } else {
        let na = ((a as isize + first_delta).max(ls as isize) as usize).min(text.len());
        let nb = selection_end(b, total_delta, na, ls, &out).min(text.len());
        if sec <= pri { (na, nb, true) } else { (nb, na, true) }
    }
}

/// Matches an `egui::Event::Key` modifier+key against a `KeyboardShortcut`.
fn shortcut_matches_event(ks: &egui::KeyboardShortcut, key: Key, m: egui::Modifiers) -> bool {
    if ks.logical_key != key {
        return false;
    }
    let want_cmd = ks.modifiers.command || ks.modifiers.ctrl;
    let have_cmd = m.command || m.ctrl;
    want_cmd == have_cmd && ks.modifiers.alt == m.alt && ks.modifiers.shift == m.shift
}

/// Handles editor shortcuts ahead of `indent` and `egui::TextEdit`, matching
/// against `bindings` from `ShortcutBindings::script_editor_bindings()`.
pub fn handle_shortcuts(
    ctx: &egui::Context,
    id: egui::Id,
    text: &mut String,
    file_indent: FileIndent,
    bindings: &[(egui::KeyboardShortcut, &'static str)],
) -> ShortcutOutcome {
    let mut out = ShortcutOutcome::default();
    let Some(mut state) = egui::TextEdit::load_state(ctx, id) else {
        return out;
    };
    let Some(range) = state.cursor.char_range() else {
        return out;
    };
    let mut primary = byte_of(text, range.primary.index.0);
    let mut secondary = byte_of(text, range.secondary.index.0);
    let mut cursor_dirty = false;

    ctx.input_mut(|i| {
        let mut keep = Vec::with_capacity(i.events.len());
        for ev in std::mem::take(&mut i.events) {
            if let Event::Key {
                key,
                pressed: true,
                modifiers: m,
                ..
            } = &ev
            {
                // Multi-line selection Tab indents all selected lines (non-rebindable Tab behavior).
                if *key == Key::Tab
                    && !m.ctrl
                    && !m.alt
                    && !m.command
                    && !m.shift
                    && secondary != primary
                    && text[secondary.min(primary)..secondary.max(primary)].contains('\n')
                {
                    let snap = text.clone();
                    let unit = file_indent.unit();
                    let (ns, np, ch) =
                        indent_lines(text, secondary, primary, &unit, file_indent.width, false);
                    if ch {
                        push_undo(&mut state, &snap, secondary, primary);
                        secondary = ns;
                        primary = np;
                        out.text_changed = true;
                        cursor_dirty = true;
                    }
                    continue;
                }

                if let Some(&(_, action)) = bindings
                    .iter()
                    .find(|(ks, _)| shortcut_matches_event(ks, *key, *m))
                {
                    match action {
                        "script.find" => out.open_find = true,
                        "script.find_in_all" => out.open_global_find = true,
                        "script.replace" => out.open_replace = true,
                        "script.goto_line" => out.open_goto_line = true,
                        "script.close_tab" => out.close_tab = true,
                        "script.next_tab" => out.next_tab = true,
                        "script.goto_definition" => out.goto_definition = true,
                        "script.toggle_comment" => {
                            let snap = text.clone();
                            push_undo(&mut state, &snap, secondary, primary);
                            let (ns, np) = toggle_comment(text, secondary, primary);
                            secondary = ns;
                            primary = np;
                            out.text_changed = true;
                            cursor_dirty = true;
                        }
                        "script.move_line_up" | "script.move_line_down" => {
                            let up = action == "script.move_line_up";
                            let snap = text.clone();
                            let (ns, np, moved) = move_lines(text, secondary, primary, up);
                            if moved {
                                push_undo(&mut state, &snap, secondary, primary);
                                secondary = ns;
                                primary = np;
                                out.text_changed = true;
                                cursor_dirty = true;
                            }
                        }
                        "script.duplicate_line_up" | "script.duplicate_line_down" => {
                            let down = action == "script.duplicate_line_down";
                            let snap = text.clone();
                            push_undo(&mut state, &snap, secondary, primary);
                            let (ns, np) = duplicate_lines(text, secondary, primary, down);
                            secondary = ns;
                            primary = np;
                            out.text_changed = true;
                            cursor_dirty = true;
                        }
                        "script.outdent" => {
                            let snap = text.clone();
                            let unit = file_indent.unit();
                            let (ns, np, ch) = indent_lines(
                                text,
                                secondary,
                                primary,
                                &unit,
                                file_indent.width,
                                true,
                            );
                            if ch {
                                push_undo(&mut state, &snap, secondary, primary);
                                secondary = ns;
                                primary = np;
                                out.text_changed = true;
                                cursor_dirty = true;
                            }
                        }
                        "script.format_document" => {
                            out.format_document = true;
                        }
                        "script.select_next_occurrence" => {
                            let b = text.as_bytes();
                            if secondary == primary {
                                let mut s = primary.min(b.len());
                                let mut e = s;
                                while s > 0 && is_word_byte(b[s - 1]) {
                                    s -= 1;
                                }
                                while e < b.len() && is_word_byte(b[e]) {
                                    e += 1;
                                }
                                if e > s {
                                    secondary = s;
                                    primary = e;
                                    cursor_dirty = true;
                                }
                            } else {
                                let (a, e) = (secondary.min(primary), secondary.max(primary));
                                let needle = &text[a..e];
                                if !needle.is_empty() {
                                    let found = text[e..]
                                        .find(needle)
                                        .map(|off| e + off)
                                        .or_else(|| text[..a].find(needle));
                                    if let Some(pos) = found {
                                        secondary = pos;
                                        primary = pos + needle.len();
                                        cursor_dirty = true;
                                    }
                                }
                            }
                        }
                        _ => {
                            keep.push(ev);
                            continue;
                        }
                    }
                    continue;
                }
            }
            keep.push(ev);
        }
        i.events = keep;
    });

    if cursor_dirty {
        let new_range = if primary == secondary {
            CCursorRange::one(CCursor::new(char_of(text, primary)))
        } else {
            CCursorRange::two(
                CCursor::new(char_of(text, secondary)),
                CCursor::new(char_of(text, primary)),
            )
        };
        state.cursor.set_char_range(Some(new_range));
        state.store(ctx, id);
    }

    out
}

// ------------------------------------------------------------------ Find & Replace

#[derive(Debug, Default, Clone)]
pub struct FindState {
    pub open: bool,
    pub show_replace: bool,
    pub query: String,
    pub replace_with: String,
    pub match_case: bool,
    pub whole_word: bool,
    pub use_regex: bool,
    pub current: usize,
    pub focus_query: bool,
}

#[derive(Debug, Default, Clone)]
pub struct GotoLineState {
    pub open: bool,
    pub input: String,
    pub focus: bool,
}

#[derive(Debug, Clone)]
pub struct GlobalFindHit {
    pub script_ref: Ref,
    pub script_path: String,
    pub line: usize,
    pub col: usize,
    pub preview: String,
}

#[derive(Debug, Default, Clone)]
pub struct GlobalFindState {
    pub open: bool,
    pub query: String,
    pub match_case: bool,
    pub whole_word: bool,
    pub focus: bool,
    pub hits: Vec<GlobalFindHit>,
    /// (hit index, path header) for the virtualized results list.
    pub rows: Vec<(usize, bool)>,
    pub last_query_key: String,
}

fn is_word_boundary(src: &str, start: usize, end: usize) -> bool {
    let before_ok = start == 0 || !is_word_byte(src.as_bytes()[start - 1]);
    let after_ok = end >= src.len() || !is_word_byte(src.as_bytes()[end]);
    before_ok && after_ok
}

/// Lightweight zero-dependency regex matcher (supports `.`, `*`, `+`, `?`,
/// `^`, `$`, `[abc]`, `\d`, `\w`, `\s`, and escaped literals) for per-line
/// Find & Replace without extra crate dependencies.
fn simple_regex_find_line(line: &str, pat: &str, case_sensitive: bool) -> Vec<Range<usize>> {
    #[derive(Clone)]
    enum Atom {
        Any,
        Lit(char),
        Digit,
        Word,
        Space,
        Class(Vec<char>, bool),
    }
    impl Atom {
        fn matches(&self, c: char, cs: bool) -> bool {
            let eq = |a: char, b: char| if cs { a == b } else { a.eq_ignore_ascii_case(&b) };
            match self {
                Atom::Any => true,
                Atom::Lit(x) => eq(*x, c),
                Atom::Digit => c.is_ascii_digit(),
                Atom::Word => c.is_ascii_alphanumeric() || c == '_',
                Atom::Space => c.is_whitespace(),
                Atom::Class(chars, neg) => {
                    let hit = chars.iter().any(|&x| eq(x, c));
                    if *neg { !hit } else { hit }
                }
            }
        }
    }
    #[derive(Clone)]
    enum Quant { One, ZeroOrMore, OneOrMore, Optional }
    let mut anchored_start = false;
    let mut anchored_end = false;
    let mut p = pat;
    if let Some(rest) = p.strip_prefix('^') {
        anchored_start = true;
        p = rest;
    }
    if let Some(rest) = p.strip_suffix('$') {
        if !rest.ends_with('\\') {
            anchored_end = true;
            p = rest;
        }
    }
    let pcs: Vec<char> = p.chars().collect();
    let mut seq: Vec<(Atom, Quant)> = Vec::new();
    let mut i = 0;
    while i < pcs.len() {
        let atom = match pcs[i] {
            '\\' if i + 1 < pcs.len() => {
                i += 1;
                match pcs[i] {
                    'd' => Atom::Digit,
                    'w' => Atom::Word,
                    's' => Atom::Space,
                    c => Atom::Lit(c),
                }
            }
            '.' => Atom::Any,
            '[' => {
                i += 1;
                let neg = pcs.get(i) == Some(&'^');
                if neg { i += 1; }
                let mut set = Vec::new();
                while i < pcs.len() && pcs[i] != ']' {
                    if i + 2 < pcs.len() && pcs[i + 1] == '-' && pcs[i + 2] != ']' {
                        let (a, b) = (pcs[i] as u32, pcs[i + 2] as u32);
                        for cp in a..=b {
                            if let Some(ch) = char::from_u32(cp) {
                                set.push(ch);
                            }
                        }
                        i += 3;
                    } else {
                        set.push(pcs[i]);
                        i += 1;
                    }
                }
                Atom::Class(set, neg)
            }
            c => Atom::Lit(c),
        };
        i += 1;
        let quant = match pcs.get(i) {
            Some('*') => { i += 1; Quant::ZeroOrMore }
            Some('+') => { i += 1; Quant::OneOrMore }
            Some('?') => { i += 1; Quant::Optional }
            _ => Quant::One,
        };
        seq.push((atom, quant));
    }
    if seq.is_empty() {
        return Vec::new();
    }

    let chars: Vec<(usize, char)> = line.char_indices().collect();
    fn match_at(
        chars: &[(usize, char)],
        ci: usize,
        seq: &[(Atom, Quant)],
        si: usize,
        cs: bool,
        anchored_end: bool,
        budget: &mut usize,
    ) -> Option<usize> {
        if *budget == 0 {
            return None;
        }
        *budget -= 1;
        if si == seq.len() {
            return if !anchored_end || ci == chars.len() { Some(ci) } else { None };
        }
        let (atom, quant) = &seq[si];
        match quant {
            Quant::One => {
                if ci < chars.len() && atom.matches(chars[ci].1, cs) {
                    match_at(chars, ci + 1, seq, si + 1, cs, anchored_end, budget)
                } else {
                    None
                }
            }
            Quant::Optional => {
                if ci < chars.len() && atom.matches(chars[ci].1, cs) {
                    if let Some(end) = match_at(chars, ci + 1, seq, si + 1, cs, anchored_end, budget) {
                        return Some(end);
                    }
                }
                match_at(chars, ci, seq, si + 1, cs, anchored_end, budget)
            }
            Quant::ZeroOrMore | Quant::OneOrMore => {
                let min = if matches!(quant, Quant::OneOrMore) { 1 } else { 0 };
                let mut max_ci = ci;
                while max_ci < chars.len() && atom.matches(chars[max_ci].1, cs) {
                    max_ci += 1;
                }
                for try_ci in (ci + min..=max_ci).rev() {
                    if let Some(end) = match_at(chars, try_ci, seq, si + 1, cs, anchored_end, budget) {
                        return Some(end);
                    }
                }
                None
            }
        }
    }

    let mut out = Vec::new();
    let mut start_ci = 0;
    let limit = if anchored_start { 1 } else { chars.len() };
    while start_ci < limit {
        let mut budget = 2048;
        if let Some(end_ci) = match_at(&chars, start_ci, &seq, 0, case_sensitive, anchored_end, &mut budget) {
            if end_ci > start_ci {
                let a = chars[start_ci].0;
                let z = chars.get(end_ci).map_or(line.len(), |(b, _)| *b);
                out.push(a..z);
                start_ci = end_ci;
                continue;
            }
        }
        start_ci += 1;
    }
    out
}

/// Finds all byte ranges matching `find` in `src`.
pub fn find_matches(src: &str, find: &FindState) -> Vec<Range<usize>> {
    if find.query.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if find.use_regex {
        let mut offset = 0usize;
        for line in src.split('\n') {
            for r in simple_regex_find_line(line, &find.query, find.match_case) {
                let a = offset + r.start;
                let z = offset + r.end;
                if !find.whole_word || is_word_boundary(src, a, z) {
                    out.push(a..z);
                }
            }
            offset += line.len() + 1;
        }
        return out;
    }

    if find.match_case {
        let mut pos = 0;
        while let Some(off) = src[pos..].find(&find.query) {
            let a = pos + off;
            let z = a + find.query.len();
            if !find.whole_word || is_word_boundary(src, a, z) {
                out.push(a..z);
            }
            pos = z.max(a + 1);
        }
    } else {
        let hay = src.to_lowercase();
        let needle = find.query.to_lowercase();
        if hay.len() == src.len() {
            let mut pos = 0;
            while let Some(off) = hay[pos..].find(&needle) {
                let a = pos + off;
                let z = a + needle.len();
                if src.is_char_boundary(a) && src.is_char_boundary(z) {
                    if !find.whole_word || is_word_boundary(src, a, z) {
                        out.push(a..z);
                    }
                }
                pos = z.max(a + 1);
            }
        }
    }
    out
}

/// Searches every `Script` / `LocalScript` / `ModuleScript` in `dom` (preferring
/// open editor buffer text when present).
pub fn search_all_scripts(
    dom: &WeakDom,
    open_texts: &HashMap<Ref, String>,
    query: &str,
    match_case: bool,
    whole_word: bool,
    limit: usize,
) -> Vec<GlobalFindHit> {
    if limit == 0 || query.is_empty() {
        return Vec::new();
    }
    let find = FindState {
        query: query.to_string(),
        match_case,
        whole_word,
        ..Default::default()
    };
    let root = dom.root_ref();
    let full_name = |r: Ref| -> String {
        let mut parts = Vec::new();
        let mut cur = r;
        while let Some(i) = dom.get_by_ref(cur) {
            if cur == root { break; }
            parts.push(i.name.clone());
            cur = i.parent();
        }
        parts.reverse();
        parts.join(".")
    };

    let mut hits = Vec::new();
    for inst in dom.descendants() {
        if !matches!(inst.class.as_str(), "Script" | "LocalScript" | "ModuleScript") {
            continue;
        }
        let r = inst.referent();
        let owned;
        let text: &str = if let Some(t) = open_texts.get(&r) {
            t.as_str()
        } else if let Some(Variant::String(s)) = inst.properties.get(&rbx_dom_weak::ustr("Source")) {
            owned = s.as_str();
            owned
        } else {
            continue;
        };
        let matches = find_matches(text, &find);
        if matches.is_empty() {
            continue;
        }
        let path = full_name(r);
        let mut line_starts = vec![0usize];
        for (idx, b) in text.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(idx + 1);
            }
        }
        for m in matches {
            if hits.len() >= limit {
                return hits;
            }
            let li = match line_starts.binary_search(&m.start) {
                Ok(i) => i,
                Err(i) => i.saturating_sub(1),
            };
            let ls = line_starts[li];
            let le = line_starts
                .get(li + 1)
                .map_or(text.len(), |n| n.saturating_sub(1));
            let preview = text[ls..le].trim().chars().take(110).collect();
            hits.push(GlobalFindHit {
                script_ref: r,
                script_path: path.clone(),
                line: li + 1,
                col: m.start - ls + 1,
                preview,
            });
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_spaces_vs_tabs_indent() {
        let def = indent::Cfg::default();
        let sp4 = "local function f()\n    local a = 1\n    if a then\n        print(a)\n    end\nend\n";
        assert_eq!(detect_file_indent(sp4, &def), FileIndent { spaces: true, width: 4 });
        let sp2 = "local function f()\n  local a = 1\n  if a then\n    print(a)\n  end\nend\n";
        assert_eq!(detect_file_indent(sp2, &def), FileIndent { spaces: true, width: 2 });
        let tabs = "local function f()\n\tlocal a = 1\nend\n";
        assert_eq!(detect_file_indent(tabs, &def), FileIndent { spaces: false, width: 4 });
    }

    #[test]
    fn toggle_comment_move_and_duplicate_lines() {
        let mut s = "local a = 1\nlocal b = 2\nlocal c = 3".to_string();
        let (sec, pri) = toggle_comment(&mut s, 0, 0);
        assert_eq!(s, "-- local a = 1\nlocal b = 2\nlocal c = 3");
        let _ = toggle_comment(&mut s, sec, pri);
        assert_eq!(s, "local a = 1\nlocal b = 2\nlocal c = 3");

        let (sec, pri, moved) = move_lines(&mut s, 0, 0, false);
        assert!(moved);
        assert_eq!(s, "local b = 2\nlocal a = 1\nlocal c = 3");
        let _ = duplicate_lines(&mut s, sec, pri, true);
        assert_eq!(s, "local b = 2\nlocal a = 1\nlocal a = 1\nlocal c = 3");
    }

    #[test]
    fn selection_end_stays_on_its_line_when_the_line_gets_shorter() {
        // From the first line to just inside the second one's indent or `--`.
        let mut t = "\tlocal café\n    x".to_string();
        let end = t.len() - 3;
        let (a, b, changed) = indent_lines(&mut t, 0, end, "\t", 4, true);
        assert_eq!((t.as_str(), changed), ("local café\nx", true));
        assert_eq!((a, char_of(&t, b)), (0, 11));

        let mut t = "-- é\n-- x".to_string();
        let end = t.len() - 3;
        let (a, b) = toggle_comment(&mut t, end, 0);
        assert_eq!(t, "é\nx");
        assert_eq!((char_of(&t, a), b), (2, 0));
    }

    #[test]
    fn auto_close_block_detects_unmatched_openers_only() {
        let open = "local function foo()\n";
        assert_eq!(auto_close_block_keyword(open, open.len() - 1), Some("end"));
        let closed = "local function foo()\nend";
        assert_eq!(auto_close_block_keyword(closed, "local function foo()".len()), None);
        let rep = "repeat\n";
        assert_eq!(auto_close_block_keyword(rep, "repeat".len()), Some("until "));
    }

    #[test]
    fn global_find_honors_limits_above_and_below_old_cap() {
        use rbx_dom_weak::InstanceBuilder;
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let script = dom.insert(dom.root_ref(), InstanceBuilder::new("Script"));
        let texts = HashMap::from([(script, "needle\n".repeat(350))]);
        for n in [0, 2, 320, 500] {
            assert_eq!(search_all_scripts(&dom, &texts, "needle", false, false, n).len(), n.min(350));
        }
    }

    #[test]
    fn find_matches_plain_whole_word_and_regex() {
        let src = "local rain = 1\nStartRain()\nrain = rain + 1";
        let mut f = FindState { query: "rain".into(), match_case: false, whole_word: false, ..Default::default() };
        assert_eq!(find_matches(src, &f).len(), 4);
        f.whole_word = true;
        assert_eq!(find_matches(src, &f).len(), 3);
        f.use_regex = true;
        f.whole_word = false;
        f.query = r"Start\w+\(\)".into();
        assert_eq!(find_matches(src, &f).len(), 1);
    }
}
