//! Studio's script editor auto-indent (Studio Settings > Script Editor >
//! Auto Indent Rule / Tab Width / Indent Using Spaces / Format On Type /
//! Auto Clean Empty Line).
//!
//! Enum.AutoIndentRule (api_docs en-us.json):
//! - Off: "Disables automatic indentation." (Enter starts at column 0)
//! - Absolute (Studio's default): "Indents new lines according to the
//!   script's block structure." One indent unit per open block line.
//! - Relative: "...according to the script's block structure and the
//!   indentation of the reference line." The previous non-blank line's
//!   indentation, one unit more after a line that opens a block.
//!
//! Openers: `function`, `do`, `then`, `repeat`, `(`, `{`, `[` (Luau's
//! `if a then b else c` expressions don't open one). Closers: `end`,
//! `until`, `)`, `}`, `]`, and `else`/`elseif` sit at their `if`'s level.
//! Several openers on one line (`foo(function()`) indent once.
//!
//! Everything here works on byte offsets; the editor converts egui's char
//! cursors at the edges.

use egui::text::{CCursor, CCursorRange};
use egui::{Event, Key};

use super::{tokenize, Tok};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    Off,
    Absolute,
    Relative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cfg {
    pub rule: Rule,
    /// Indent Using Spaces (Studio default: tabs).
    pub spaces: bool,
    /// Tab Width (Studio default 4).
    pub width: usize,
    /// Format On Type: typing a closer at a line's start re-indents it.
    pub format_on_type: bool,
    /// Auto Clean Empty Line: Enter on a whitespace-only line empties it.
    pub clean_empty: bool,
    /// Auto-insert `end` / `until ` on Enter after an unmatched block opener.
    pub auto_close_blocks: bool,
}

impl Default for Cfg {
    /// Studio's defaults (studio_settings_schema.rs).
    fn default() -> Self {
        Cfg {
            rule: Rule::Absolute,
            spaces: false,
            width: 4,
            format_on_type: true,
            clean_empty: true,
            auto_close_blocks: false,
        }
    }
}

impl Cfg {
    pub fn from_settings() -> Self {
        use crate::studio_settings::{flag, get, num, Val};
        let d = Cfg::default();
        let rule = match get("Studio", "Auto Indent Rule") {
            Some(Val::Enum(0)) => Rule::Off,
            Some(Val::Enum(2)) => Rule::Relative,
            _ => Rule::Absolute,
        };
        Cfg {
            rule,
            spaces: flag("Studio", "Indent Using Spaces", d.spaces),
            width: num("Studio", "Tab Width", d.width as f64).clamp(1.0, 16.0) as usize,
            format_on_type: flag("Studio", "Format On Type", d.format_on_type),
            clean_empty: flag("Studio", "Auto Clean Empty Line", d.clean_empty),
            auto_close_blocks: rule != Rule::Off,
        }
    }

    fn unit(&self) -> String {
        if self.spaces { " ".repeat(self.width) } else { "\t".to_string() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Block,
    /// `if` used as an expression: no `end`, its `else` finishes it.
    IfExpr,
    Paren,
    Brace,
    Bracket,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Frame {
    kind: Kind,
    /// Byte offset of the start of the opener's line.
    line: usize,
}

fn line_start(src: &str, at: usize) -> usize {
    src[..at].rfind('\n').map_or(0, |p| p + 1)
}

fn line_end(src: &str, at: usize) -> usize {
    src[at..].find('\n').map_or(src.len(), |p| at + p)
}

fn is_ws(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// Leading spaces/tabs of the line starting at `ls`.
fn leading_ws(src: &str, ls: usize) -> &str {
    let line = &src[ls..line_end(src, ls)];
    &line[..line.len() - line.trim_start_matches(is_ws).len()]
}

fn blank(s: &str) -> bool {
    s.chars().all(|c| is_ws(c) || c == '\r')
}

/// Width of `s` in columns, tabs to the next stop.
fn columns(s: &str, width: usize) -> usize {
    s.chars().fold(0, |col, c| if c == '\t' { (col / width + 1) * width } else { col + 1 })
}

/// Tokens that aren't whitespace or comments, as (byte range, kind).
fn significant(src: &str) -> impl Iterator<Item = (std::ops::Range<usize>, Tok)> + '_ {
    tokenize(src)
        .into_iter()
        .filter(move |(r, t)| *t != Tok::Comment && !(*t == Tok::Plain && src[r.clone()].trim().is_empty()))
}

fn opener(kind: Kind, closer: &str) -> bool {
    matches!((kind, closer), (Kind::Paren, ")") | (Kind::Brace, "}") | (Kind::Bracket, "]"))
}

/// Pops what `word` closes; returns the outermost frame it closed.
fn close(stack: &mut Vec<Frame>, word: &str) -> Option<Frame> {
    let at = match word {
        "end" | "until" => stack.iter().rposition(|f| f.kind == Kind::Block)?,
        ")" | "}" | "]" => stack.iter().rposition(|f| opener(f.kind, word))?,
        _ => return None,
    };
    let f = stack[at];
    stack.truncate(at);
    Some(f)
}

/// The blocks and brackets still open at byte `end`.
fn scan(src: &str, end: usize) -> Vec<Frame> {
    let src = &src[..end];
    let mut stack: Vec<Frame> = Vec::new();
    let mut prev: Option<(Tok, &str)> = None;
    for (r, tok) in significant(src) {
        let w = &src[r.clone()];
        let ls = line_start(src, r.start);
        let push = |stack: &mut Vec<Frame>, kind| stack.push(Frame { kind, line: ls });
        let top = stack.last().map(|f| f.kind);
        match (tok, w) {
            (Tok::Keyword, "function" | "do" | "repeat") => push(&mut stack, Kind::Block),
            (Tok::Keyword, "if") => {
                // `x = if a then b else c`: an expression, never `end`ed.
                let expr = match prev {
                    Some((Tok::Op, p)) => !matches!(p, ")" | "]" | "}" | ";"),
                    Some((Tok::Keyword, p)) => matches!(p, "return" | "and" | "or" | "not" | "in" | "until" | "while" | "if" | "elseif")
                        || (matches!(p, "then" | "else") && top == Some(Kind::IfExpr)),
                    _ => false,
                };
                if expr {
                    push(&mut stack, Kind::IfExpr);
                }
            }
            (Tok::Keyword, "then") => {
                if top != Some(Kind::IfExpr) {
                    push(&mut stack, Kind::Block);
                }
            }
            // An if statement's `else`/`elseif ... then` take over its block
            // (one level, opened on their own line).
            (Tok::Keyword, "else") => match top {
                Some(Kind::IfExpr) => {
                    stack.pop();
                }
                Some(Kind::Block) => {
                    stack.pop();
                    push(&mut stack, Kind::Block);
                }
                _ => {}
            },
            (Tok::Keyword, "elseif") => {
                if top == Some(Kind::Block) {
                    stack.pop();
                }
            }
            (Tok::Keyword, "end" | "until") | (Tok::Op, ")" | "}" | "]") => {
                close(&mut stack, w);
            }
            (Tok::Op, "(") => push(&mut stack, Kind::Paren),
            (Tok::Op, "{") => push(&mut stack, Kind::Brace),
            (Tok::Op, "[") => push(&mut stack, Kind::Bracket),
            _ => {}
        }
        prev = Some((tok, w));
    }
    stack
}

/// Applies the closers a line starts with (`end`, `end)`, `}`, `else`...)
/// to `stack`; returns the outermost frame they close.
fn leading_closers(stack: &mut Vec<Frame>, line: &str) -> Option<Frame> {
    let mut first: Option<Frame> = None;
    for (i, (r, tok)) in significant(line).enumerate() {
        let w = &line[r];
        let closed = match (tok, w) {
            (Tok::Keyword, "end" | "until") | (Tok::Op, ")" | "}" | "]") => close(stack, w),
            // `else`/`elseif` line up with their `if`: out one level.
            (Tok::Keyword, "else" | "elseif") if i == 0 => {
                if matches!(stack.last(), Some(f) if matches!(f.kind, Kind::Block | Kind::IfExpr)) { stack.pop() } else { None }
            }
            _ => break,
        };
        match closed {
            Some(f) => first = Some(f),
            None => break,
        }
    }
    first
}

/// Open blocks, counting lines that opened several once.
fn levels(stack: &[Frame]) -> usize {
    let mut n = 0;
    let mut last = None;
    for f in stack {
        if last != Some(f.line) {
            n += 1;
            last = Some(f.line);
        }
    }
    n
}

/// The previous non-blank line's start before the line at `ls`.
fn reference_line(src: &str, ls: usize) -> Option<usize> {
    let mut end = ls.checked_sub(1)?;
    loop {
        let s = line_start(src, end);
        if !blank(&src[s..end]) {
            return Some(s);
        }
        end = s.checked_sub(1)?;
    }
}

/// The indentation the line starting at `ls` should have; None for Off.
fn indent_for_line(src: &str, ls: usize, cfg: &Cfg) -> Option<String> {
    let content = ls + leading_ws(src, ls).len();
    let mut stack = scan(src, ls);
    let closed = leading_closers(&mut stack, &src[content..line_end(src, ls)]);
    match cfg.rule {
        Rule::Off => None,
        Rule::Absolute => Some(cfg.unit().repeat(levels(&stack))),
        Rule::Relative => {
            if let Some(f) = closed {
                return Some(leading_ws(src, f.line).to_string());
            }
            let Some(r) = reference_line(src, ls) else { return Some(String::new()) };
            let mut ws = leading_ws(src, r).to_string();
            if stack.last().is_some_and(|f| f.line == r) {
                ws.push_str(&cfg.unit());
            }
            Some(ws)
        }
    }
}

/// Returns the missing block-header keyword (`"do"` or `"then"`) if `line`
/// starts an incomplete `for` / `while` / `if` / `elseif` statement with
/// balanced delimiters and no closing opener keyword yet.
fn missing_block_header_keyword(line: &str) -> Option<&'static str> {
    let mut first_kw: Option<&str> = None;
    let mut last_tok: Option<(Tok, &str, usize)> = None;
    let mut tok_count = 0usize;
    let mut depth = 0i32;
    let mut has_do = false;
    let mut has_then = false;
    for (r, tok) in significant(line) {
        let w = &line[r.clone()];
        if tok_count == 0 {
            if tok == Tok::Keyword && matches!(w, "for" | "while" | "if" | "elseif") {
                first_kw = Some(w);
            } else {
                return None;
            }
        }
        tok_count += 1;
        last_tok = Some((tok, w, r.end));
        match (tok, w) {
            (Tok::Op, "(" | "{" | "[") => depth += 1,
            (Tok::Op, ")" | "}" | "]") => depth -= 1,
            (Tok::Keyword, "do") if depth == 0 => has_do = true,
            (Tok::Keyword, "then") if depth == 0 => has_then = true,
            _ => {}
        }
    }
    if depth != 0 || tok_count < 2 {
        return None;
    }
    if let Some((tok, w, end)) = last_tok {
        if line[end..].contains("--") {
            return None;
        }
        if (tok == Tok::Keyword && matches!(w, "and" | "or" | "not" | "in"))
            || (tok == Tok::Op
                && matches!(
                    w,
                    "+" | "-"
                        | "*"
                        | "/"
                        | "%"
                        | "^"
                        | ".."
                        | "=="
                        | "~="
                        | "<"
                        | ">"
                        | "<="
                        | ">="
                        | ","
                        | "="
                ))
        {
            return None;
        }
    }
    match first_kw? {
        "for" | "while" if !has_do => Some("do"),
        "if" | "elseif" if !has_then => Some("then"),
        _ => None,
    }
}

/// Enter: replaces `a..b` with a line break and the new line's indentation.
/// Returns the cursor (byte) after it.
pub fn enter(text: &mut String, a: usize, b: usize, cfg: &Cfg) -> usize {
    let (a, b) = (a.min(b), a.max(b));
    text.replace_range(a..b, "");
    let mut at = a;
    let ls = line_start(text, at);
    let le = line_end(text, at);
    // A CRLF script keeps CRLF; a cursor between `\r` and `\n` breaks before the `\r`.
    let crlf = le > ls && text.as_bytes()[le - 1] == b'\r';
    if crlf && at == le {
        at -= 1;
    }
    let nl = if crlf { "\r\n" } else { "\n" };
    // What moves down loses its leading blanks (the new indent replaces them).
    let rest_ws = text[at..le].len() - text[at..le].trim_start_matches(is_ws).len();
    text.replace_range(at..at + rest_ws, "");
    let mut le = le - rest_ws;
    // Complete unfinished `for ...` / `while ...` / `if ...` / `elseif ...`
    // headers with ` do` / ` then` when pressing Enter at the end of the line.
    if cfg.auto_close_blocks && text[at..le].trim().is_empty() {
        if let Some(kw) = missing_block_header_keyword(&text[ls..at]) {
            let needs_space = !text[ls..at].ends_with(|c: char| is_ws(c));
            let suffix = if needs_space {
                format!(" {kw}")
            } else {
                kw.to_string()
            };
            text.insert_str(at, &suffix);
            at += suffix.len();
            le += suffix.len();
        }
    }
    // `{|}` / `function()|end`: the closer goes one line further down.
    let rest = &text[at..le];
    let lead_frame = {
        let mut stack = scan(text, at);
        leading_closers(&mut stack, rest)
    };
    let split = lead_frame.is_some_and(|f| f.line == ls);
    let auto_closer = if cfg.auto_close_blocks
        && (split
            || rest.trim().is_empty()
            || rest.chars().all(|c| matches!(c, ')' | ']' | '}' | ',' | ' ' | '\t')))
    {
        super::edit_ops::auto_close_block_keyword(text, at)
    } else {
        None
    };
    let mut probe = String::with_capacity(text.len() + 2);
    probe.push_str(&text[..at]);
    probe.push_str(nl);
    let new_ls = probe.len();
    if !split && auto_closer.is_none() {
        probe.push_str(&text[at..]);
    } else {
        probe.push_str(&text[le..]);
    }
    let indent = indent_for_line(&probe, new_ls, cfg).unwrap_or_default();
    let mut insert = format!("{nl}{indent}");
    let cursor_in_insert = insert.len();
    if split {
        // `Connect(function()|)`: the split moves the `)` down, but the
        // function block still needs its `end` before it. Decide that
        // first so the outer indent is probed for the `end)` line.
        let mut probe2 = String::with_capacity(text.len() + 2 * nl.len() + indent.len());
        probe2.push_str(&text[..at]);
        probe2.push_str(nl);
        probe2.push_str(&indent);
        probe2.push_str(nl);
        let ls2 = probe2.len();
        if let Some(kw) = auto_closer {
            probe2.push_str(kw);
        }
        probe2.push_str(&text[at..]);
        // The split line lines up with the line that opened the outermost
        // frame it closes (`end)` under `Connect(`, at the statement's own
        // indent); counting leftover same-line frames would indent it once
        // per opener still open on that line.
        let outer = if cfg.rule == Rule::Off {
            String::new()
        } else {
            let content = ls2 + leading_ws(&probe2, ls2).len();
            let mut st = scan(&probe2, ls2);
            match leading_closers(&mut st, &probe2[content..line_end(&probe2, ls2)]) {
                Some(f) => leading_ws(&probe2, f.line).to_string(),
                None => indent_for_line(&probe2, ls2, cfg).unwrap_or_default(),
            }
        };
        insert.push_str(nl);
        insert.push_str(&outer);
        if let Some(kw) = auto_closer {
            insert.push_str(kw);
        }
    } else if let Some(closer) = auto_closer {
        let outer = lead_frame.map_or_else(
            || leading_ws(text, ls).to_string(),
            |f| leading_ws(text, f.line).to_string(),
        );
        insert.push_str(nl);
        insert.push_str(&outer);
        insert.push_str(closer);
    }
    text.insert_str(at, &insert);
    let mut cursor = at + cursor_in_insert;
    // Auto Clean Empty Line: the line left behind keeps no stray indent.
    if cfg.clean_empty && cfg.rule != Rule::Off && blank(&text[ls..at]) && at > ls {
        let n = text[ls..at].trim_end_matches('\r').len();
        text.replace_range(ls..ls + n, "");
        cursor -= n;
    }
    cursor
}

/// After typing at `cursor` (byte): when the line's first word just
/// became (or just stopped being) a closer, re-indent the line. Returns
/// the new cursor.
pub fn after_typing(text: &mut String, cursor: usize, typed: &str, cfg: &Cfg) -> usize {
    if !cfg.format_on_type || cfg.rule == Rule::Off {
        return cursor;
    }
    let ls = line_start(text, cursor);
    let le = line_end(text, cursor);
    let ws = leading_ws(text, ls).len();
    if ls + ws > cursor || !blank(&text[cursor..le]) {
        return cursor;
    }
    let word = &text[ls + ws..cursor];
    let is_closer = |w: &str| {
        !w.is_empty()
            && significant(w).all(|(r, t)| matches!((t, &w[r]), (Tok::Keyword, "end" | "until" | "else" | "elseif") | (Tok::Op, ")" | "}" | "]")))
    };
    // (`else` on its way to `elseif` stays put)
    let was = word.strip_suffix(typed).is_some_and(is_closer) && !"elseif".starts_with(word);
    if !is_closer(word) && !was {
        return cursor;
    }
    let Some(target) = indent_for_line(text, ls, cfg) else { return cursor };
    let current = &text[ls..ls + ws];
    // A closer only moves a line out; an identifier that began like one
    // (`endTime`) goes back to where Enter put it.
    let apply = if is_closer(word) { columns(&target, cfg.width) < columns(current, cfg.width) } else { target != current };
    if !apply {
        return cursor;
    }
    text.replace_range(ls..ls + ws, &target);
    cursor + target.len() - ws
}

fn byte_of(text: &str, ch: usize) -> usize {
    text.char_indices().nth(ch).map_or(text.len(), |(i, _)| i)
}

fn char_of(text: &str, byte: usize) -> usize {
    text[..byte].chars().count()
}

/// Whether an event could edit the text or move the cursor.
fn edits(ev: &Event) -> bool {
    match ev {
        // Printable key presses precede Event::Text; only the latter edits the buffer.
        Event::Key { key, modifiers: m, .. }
            if !m.ctrl && !m.command && !m.alt && !m.mac_cmd
                && (key.symbol_or_name().len() == 1 || *key == Key::Quote) => false,
        Event::Key { pressed: true, .. }
        | Event::Text(_)
        | Event::Paste(_)
        | Event::Cut
        | Event::Copy
        | Event::Touch { .. } => true,
        // Mouse release does not move the cursor or mutate text; letting it
        // trip `done` causes an Enter pressed in the same frame as click-up
        // to fall through to egui without auto-indent.
        Event::PointerButton { pressed: true, .. } => true,
        // Linux/Wayland IME sends lifecycle and empty Preedit/Commit events
        // that do not edit text; only non-empty composition/commit or
        // surrounding-text deletion mutates the buffer.
        Event::Ime(egui::ImeEvent::Preedit { text, .. }) => !text.is_empty(),
        Event::Ime(egui::ImeEvent::Commit(s)) => !s.is_empty(),
        Event::Ime(egui::ImeEvent::DeleteSurrounding { .. }) => true,
        Event::Ime(_) => false,
        _ => false,
    }
}

/// Runs this frame's typing, Enter and (Indent Using Spaces) Tab presses
/// for the focused TextEdit `id` on `text` ahead of egui, in order, up to
/// the first event egui must handle itself (Backspace, arrows, paste, a
/// click...), which keeps the rest of the frame's events. Each Enter
/// becomes one edit: the break and its indentation together. Returns
/// whether `text` changed.
#[cfg(test)]
pub fn handle_keys(ctx: &egui::Context, id: egui::Id, text: &mut String, cfg: &Cfg) -> bool {
    handle_keys_with_pairs(ctx, id, text, cfg, &super::pairs::Cfg::disabled())
}

/// Like [`handle_keys`], also integrating auto-closing brackets/quotes,
/// selection wrapping, overtype skipping, and pair-aware backspace from
/// [`super::pairs`] in strict event order, recording undo points for
/// structural edits so `Ctrl+Z` restores cleanly.
pub fn handle_keys_with_pairs(
    ctx: &egui::Context,
    id: egui::Id,
    text: &mut String,
    cfg: &Cfg,
    pairs_cfg: &super::pairs::Cfg,
) -> bool {
    if cfg.rule == Rule::Off && !cfg.spaces && !pairs_cfg.any_enabled() {
        return false;
    }
    // UIKit can select the preceding character and send Backspace together.
    // TextEdit applies native commands before key events. If we consume the
    // key here, it deletes at the old caret and the queued range then selects
    // the *next* character. Leave that entire batch to the widget.
    use egui::widgets::text_edit::{RustudioNativeTextCommand, RUSTUDIO_NATIVE_TEXT_CMDS_KEY};
    let pending_native_edit = ctx.data(|data| {
        data.get_temp::<Vec<RustudioNativeTextCommand>>(egui::Id::new(RUSTUDIO_NATIVE_TEXT_CMDS_KEY))
            .is_some_and(|commands| commands.iter().any(|cmd| match cmd {
                RustudioNativeTextCommand::SetSelection { widget_id_raw, .. }
                | RustudioNativeTextCommand::ReplaceRange { widget_id_raw, .. } => {
                    *widget_id_raw == 0 || *widget_id_raw == id.value()
                }
            }))
    });
    if pending_native_edit {
        return false;
    }
    let Some(mut state) = egui::TextEdit::load_state(ctx, id) else { return false };
    let Some(range) = state.cursor.char_range() else { return false };
    let mut primary = byte_of(text, range.primary.index.0);
    let mut secondary = byte_of(text, range.secondary.index.0);
    let mut changed = false;
    let mut cursor_dirty = false;

    let push_undo = |state: &mut egui::text_edit::TextEditState, snap: &str, sec: usize, pri: usize| {
        let r = if pri == sec {
            CCursorRange::one(CCursor::new(char_of(snap, pri)))
        } else {
            CCursorRange::two(CCursor::new(char_of(snap, sec)), CCursor::new(char_of(snap, pri)))
        };
        let mut undoer = state.undoer();
        undoer.add_undo(&(r, snap.to_owned()));
        state.set_undoer(undoer);
    };

    ctx.input_mut(|i| {
        let mut keep = Vec::with_capacity(i.events.len());
        let mut done = false;
        for ev in std::mem::take(&mut i.events) {
            if done || !edits(&ev) {
                keep.push(ev);
                continue;
            }
            match &ev {
                Event::Key { key: Key::Enter, modifiers: m, .. }
                    if cfg.rule != Rule::Off && !m.ctrl && !m.command && !m.alt && !m.mac_cmd =>
                {
                    push_undo(&mut state, text, secondary, primary);
                    primary = enter(text, secondary, primary, cfg);
                    secondary = primary;
                    changed = true;
                    cursor_dirty = true;
                }
                Event::Key { key: Key::Backspace, modifiers: m, .. }
                    if !m.ctrl && !m.command && !m.alt && !m.mac_cmd =>
                {
                    let snap = text.clone();
                    let (snap_sec, snap_pri) = (secondary, primary);
                    if pairs_cfg.auto_delete {
                        if let Some(res) = super::pairs::on_backspace(text, secondary, primary, pairs_cfg) {
                            if res.modified {
                                push_undo(&mut state, &snap, snap_sec, snap_pri);
                                changed = true;
                            }
                            primary = res.primary;
                            secondary = res.secondary;
                            cursor_dirty = true;
                            continue;
                        }
                    }
                    // Handle plain Backspace inline so Backspace + Enter in the
                    // same frame never drops Enter's auto-indentation.
                    if secondary != primary {
                        let (a, b) = (secondary.min(primary), secondary.max(primary));
                        push_undo(&mut state, &snap, snap_sec, snap_pri);
                        text.replace_range(a..b, "");
                        primary = a;
                        secondary = a;
                        changed = true;
                        cursor_dirty = true;
                    } else if primary > 0 {
                        let prev = text[..primary]
                            .char_indices()
                            .next_back()
                            .map_or(0, |(idx, _)| idx);
                        push_undo(&mut state, &snap, snap_sec, snap_pri);
                        text.replace_range(prev..primary, "");
                        primary = prev;
                        secondary = prev;
                        changed = true;
                        cursor_dirty = true;
                    }
                }
                Event::Key { key: Key::ArrowLeft, modifiers: m, .. } if m.is_none() => {
                    primary = if secondary != primary {
                        secondary.min(primary)
                    } else if primary > 0 {
                        text[..primary].char_indices().next_back().map_or(0, |(idx, _)| idx)
                    } else {
                        0
                    };
                    secondary = primary;
                    cursor_dirty = true;
                }
                Event::Key { key: Key::ArrowRight, modifiers: m, .. } if m.is_none() => {
                    primary = if secondary != primary {
                        secondary.max(primary)
                    } else if primary < text.len() {
                        primary + text[primary..].chars().next().map_or(0, char::len_utf8)
                    } else {
                        text.len()
                    };
                    secondary = primary;
                    cursor_dirty = true;
                }
                Event::Key { key: Key::Home, modifiers: m, .. } if m.is_none() => {
                    primary = line_start(text, primary);
                    secondary = primary;
                    cursor_dirty = true;
                }
                Event::Key { key: Key::End, modifiers: m, .. } if m.is_none() => {
                    let le = line_end(text, primary);
                    primary = if le > line_start(text, primary) && text.as_bytes()[le - 1] == b'\r' {
                        le - 1
                    } else {
                        le
                    };
                    secondary = primary;
                    cursor_dirty = true;
                }
                // egui ignores these too (Enter is the key event).
                Event::Text(t) if t == "\n" || t == "\r" => keep.push(ev),
                Event::Text(t) if !t.is_empty() => {
                    if pairs_cfg.any_enabled() {
                        let snap = text.clone();
                        let (snap_sec, snap_pri) = (secondary, primary);
                        if let Some(res) = super::pairs::on_text(text, secondary, primary, t, pairs_cfg) {
                            if res.modified {
                                push_undo(&mut state, &snap, snap_sec, snap_pri);
                                changed = true;
                            }
                            primary = res.primary;
                            secondary = res.secondary;
                            cursor_dirty = true;
                            continue;
                        }
                    }
                    if cfg.rule != Rule::Off {
                        let snap = text.clone();
                        let (snap_sec, snap_pri) = (secondary, primary);
                        push_undo(&mut state, &snap, snap_sec, snap_pri);
                        let (a, b) = (secondary.min(primary), secondary.max(primary));
                        text.replace_range(a..b, t);
                        primary = after_typing(text, a + t.len(), t, cfg);
                        secondary = primary;
                        changed = true;
                        cursor_dirty = true;
                    } else {
                        done = true;
                        keep.push(ev);
                        continue;
                    }
                }
                Event::Key { key: Key::Tab, modifiers: m, .. } if cfg.spaces && m.is_none() && primary == secondary => {
                    push_undo(&mut state, text, secondary, primary);
                    let ls = line_start(text, primary);
                    let col = columns(&text[ls..primary], cfg.width);
                    let pad = " ".repeat(cfg.width - col % cfg.width);
                    text.insert_str(primary, &pad);
                    primary += pad.len();
                    secondary = primary;
                    changed = true;
                    cursor_dirty = true;
                }
                _ => {
                    done = true;
                    keep.push(ev);
                    continue;
                }
            }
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
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABS: Cfg = Cfg { rule: Rule::Absolute, spaces: false, width: 4, format_on_type: true, clean_empty: true, auto_close_blocks: false };
    const REL: Cfg = Cfg { rule: Rule::Relative, ..ABS };
    const OFF: Cfg = Cfg { rule: Rule::Off, ..ABS };
    const SPACES: Cfg = Cfg { spaces: true, ..ABS };

    /// Presses Enter at the `|` in `src`; returns the text with `|` at the cursor.
    fn press_enter(src: &str, cfg: &Cfg) -> String {
        let at = src.find('|').unwrap();
        let mut t = src.replacen('|', "", 1);
        let c = enter(&mut t, at, at, cfg);
        t.insert(c, '|');
        t
    }

    fn type_text(src: &str, typed: &str, cfg: &Cfg) -> String {
        let at = src.find('|').unwrap();
        let mut t = src.replacen('|', "", 1);
        t.insert_str(at, typed);
        let c = after_typing(&mut t, at + typed.len(), typed, cfg);
        t.insert(c, '|');
        t
    }

    #[test]
    fn keeps_the_current_lines_indent() {
        assert_eq!(press_enter("function f()\n\tprint(1)|", &ABS), "function f()\n\tprint(1)\n\t|");
        assert_eq!(press_enter("function f()\n\tprint(1)|", &REL), "function f()\n\tprint(1)\n\t|");
        // The user's report: inside a function, Enter went to column 0.
        assert_eq!(press_enter("local function f()\n\tlocal a = 1|\nend", &ABS), "local function f()\n\tlocal a = 1\n\t|\nend");
        // Relative keeps whatever the reference line has (4 spaces here).
        assert_eq!(press_enter("function f()\n    print(1)|", &REL), "function f()\n    print(1)\n    |");
        assert_eq!(press_enter("    x = 1|", &REL), "    x = 1\n    |");
        // Absolute indents by structure, with the configured unit.
        assert_eq!(press_enter("function f()\n    print(1)|", &SPACES), "function f()\n    print(1)\n    |");
        assert_eq!(press_enter("x = 1|", &ABS), "x = 1\n|");
        assert_eq!(press_enter("|", &ABS), "\n|");
    }

    #[test]
    fn indents_after_openers() {
        for (line, exp) in [
            ("function f()|", "function f()\n\t|"),
            ("local f = function(a, b)|", "local f = function(a, b)\n\t|"),
            ("if x then|", "if x then\n\t|"),
            ("for i = 1, 10 do|", "for i = 1, 10 do\n\t|"),
            ("while true do|", "while true do\n\t|"),
            ("do|", "do\n\t|"),
            ("repeat|", "repeat\n\t|"),
            ("local t = {|", "local t = {\n\t|"),
            ("print(|", "print(\n\t|"),
            ("foo(function()|", "foo(function()\n\t|"),
            ("if a then -- comment|", "if a then -- comment\n\t|"),
        ] {
            assert_eq!(press_enter(line, &ABS), exp, "{line}");
            assert_eq!(press_enter(line, &REL), exp, "{line} relative");
        }
        assert_eq!(press_enter("if a then\n\tx()\nelse|", &ABS), "if a then\n\tx()\nelse\n\t|");
        assert_eq!(press_enter("if a then\n\tx()\nelseif b then|", &ABS), "if a then\n\tx()\nelseif b then\n\t|");
        assert_eq!(press_enter("if a then\n\tx()\nelseif b then|", &REL), "if a then\n\tx()\nelseif b then\n\t|");
        assert_eq!(press_enter("function f()\n\tif a then|", &ABS), "function f()\n\tif a then\n\t\t|");
        assert_eq!(press_enter("function f()\n\tif a then|", &SPACES), "function f()\n\tif a then\n        |");
        assert_eq!(press_enter("function f()\n    if a then|", &Cfg { rule: Rule::Relative, spaces: true, ..ABS }), "function f()\n    if a then\n        |");
    }

    #[test]
    fn closed_blocks_and_expressions_dont_indent() {
        for line in [
            "local f = function() end|",
            "local t = {1, 2}|",
            "print(\"then do function(\")|",
            "local s = [[ function ]]|",
            "-- if a then|",
            "local x = if a then 1 else 2|",
            "return if a then b elseif c then d else e|",
        ] {
            assert_eq!(press_enter(line, &ABS), format!("{}\n|", &line[..line.len() - 1]), "{line}");
        }
        assert_eq!(press_enter("function f()\n\tx()\nend|", &ABS), "function f()\n\tx()\nend\n|");
        assert_eq!(press_enter("function f()\n\tx()\n\tend|", &REL), "function f()\n\tx()\n\tend\n\t|");
        assert_eq!(press_enter("foo(function()\n\tx()\nend)|", &ABS), "foo(function()\n\tx()\nend)\n|");
        assert_eq!(press_enter("repeat\n\tx()\nuntil done|", &ABS), "repeat\n\tx()\nuntil done\n|");
    }

    #[test]
    fn ios_backspace_preserves_the_code_after_the_caret() {
        use egui::widgets::text_edit::{RustudioNativeTextCommand, RUSTUDIO_NATIVE_TEXT_CMDS_KEY};

        let ctx = egui::Context::default();
        let id = egui::Id::new("ios_script");
        let mut text = "local module = {}\n-- 😀\nyo hi\nreturn module".to_owned();
        let prefix = "local module = {}\n-- 😀\n";
        let caret = prefix.chars().count() + 5;
        let frame = |text: &mut String, native, events| {
            ctx.data_mut(|data| data.insert_temp(egui::Id::new(RUSTUDIO_NATIVE_TEXT_CMDS_KEY), vec![native]));
            let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                handle_keys(ui.ctx(), id, text, &ABS);
                ui.add(egui::TextEdit::multiline(text).id(id).code_editor().lock_focus(true));
            });
            out.textures_delta.clear();
            egui::TextEdit::load_state(&ctx, id).unwrap().cursor.char_range().unwrap().as_sorted_char_range()
        };
        let select = |start_char, end_char| RustudioNativeTextCommand::SetSelection {
            widget_id_raw: id.value(), start_char, end_char,
        };
        ctx.memory_mut(|m| m.request_focus(id));
        frame(&mut text, select(caret, caret), vec![]);
        // UIKit selects the preceding character and sends deleteBackward in one frame.
        for end in (caret - 4..=caret).rev() {
            let range = frame(&mut text, select(end - 1, end), vec![Event::Key {
                key: Key::Backspace, physical_key: Some(Key::Backspace), pressed: true,
                repeat: false, modifiers: egui::Modifiers::NONE,
            }]);
            assert_eq!(range.start.0..range.end.0, end - 1..end - 1);
            assert!(text.ends_with("\nreturn module"));
        }
        assert_eq!(text, format!("{prefix}\nreturn module"));
        let start = prefix.chars().count();
        let range = frame(&mut text, RustudioNativeTextCommand::ReplaceRange {
            widget_id_raw: id.value(), start_char: start, end_char: start, text: "local".into(),
        }, vec![Event::Text(" ".into())]);
        assert_eq!(text, format!("{prefix}local \nreturn module"));
        assert_eq!(range.start.0..range.end.0, start + 6..start + 6);
    }

    #[test]
    fn mid_line_selection_and_split() {
        // The rest of the line moves down to the new indent.
        assert_eq!(press_enter("function f()\n\tlocal a = 1|   local b = 2\nend", &ABS), "function f()\n\tlocal a = 1\n\t|local b = 2\nend");
        // A selection is replaced by the break.
        let mut t = "if a then\n\tfoo()\nend".to_string();
        let (a, b) = (t.find("foo").unwrap(), t.find("()").unwrap() + 2);
        let c = enter(&mut t, b, a, &ABS);
        assert_eq!((t.as_str(), c), ("if a then\n\n\t\nend", "if a then\n\n\t".len()));
        // Between an opener and its closer: the closer goes a line down.
        assert_eq!(press_enter("local t = {|}", &ABS), "local t = {\n\t|\n}");
        assert_eq!(press_enter("\tfoo(|)", &REL), "\tfoo(\n\t\t|\n\t)");
        assert_eq!(press_enter("function f()|end", &ABS), "function f()\n\t|\nend");
        // A closer that doesn't close what this line opened just lines up.
        assert_eq!(press_enter("function f()\n\tx()|end", &ABS), "function f()\n\tx()\n|end");
    }

    #[test]
    fn crlf_and_clean_empty_line() {
        assert_eq!(press_enter("function f()|\r\nend", &ABS), "function f()\r\n\t|\r\nend");
        assert_eq!(press_enter("function f()\r|\nend", &ABS), "function f()\r\n\t|\r\nend");
        // Enter on an indent-only line leaves it empty.
        assert_eq!(press_enter("function f()\n\t|\nend", &ABS), "function f()\n\n\t|\nend");
        assert_eq!(press_enter("function f()\n\t|", &Cfg { clean_empty: false, ..ABS }), "function f()\n\t\n\t|");
        assert_eq!(press_enter("if a then\r\n\t|\r\nend", &ABS), "if a then\r\n\r\n\t|\r\nend");
        // Relative looks past blank lines for its reference.
        assert_eq!(press_enter("if a then\n\tx()\n\n|", &REL), "if a then\n\tx()\n\n\n\t|");
    }

    #[test]
    fn off_rule_is_column_zero() {
        assert_eq!(press_enter("function f()\n\tx()|", &OFF), "function f()\n\tx()\n|");
        assert_eq!(type_text("function f()\n\t|", "end", &OFF), "function f()\n\tend|");
    }

    #[test]
    fn typing_a_closer_dedents() {
        assert_eq!(type_text("function f()\n\tx()\n\ten|", "d", &ABS), "function f()\n\tx()\nend|");
        assert_eq!(type_text("if a then\n\tx()\n\tels|", "e", &ABS), "if a then\n\tx()\nelse|");
        assert_eq!(type_text("if a then\n\tx()\nelse|", "i", &ABS), "if a then\n\tx()\nelsei|");
        assert_eq!(type_text("if a then\n\tx()\nelsei|", "f", &ABS), "if a then\n\tx()\nelseif|");
        assert_eq!(type_text("repeat\n\tx()\n\tunti|", "l", &ABS), "repeat\n\tx()\nuntil|");
        assert_eq!(type_text("local t = {\n\t1,\n\t|", "}", &ABS), "local t = {\n\t1,\n}|");
        assert_eq!(type_text("foo(function()\n\tx()\n\tend|", ")", &ABS), "foo(function()\n\tx()\nend)|");
        // Relative lines up with the opener's own indentation.
        assert_eq!(type_text("  if a then\n      x()\n      en|", "d", &REL), "  if a then\n      x()\n  end|");
        // Never moves a line in, and only at the line's first word.
        assert_eq!(type_text("function f()\nen|", "d", &ABS), "function f()\nend|");
        assert_eq!(type_text("function f()\n\tx = a.en|", "d", &ABS), "function f()\n\tx = a.end|");
        // `endTime`: back to the block's indent once it isn't `end`.
        assert_eq!(type_text("function f()\n\tx()\nend|", "T", &ABS), "function f()\n\tx()\n\tendT|");
        assert_eq!(type_text("function f()\n\tx()\n\ten|", "d", &Cfg { format_on_type: false, ..ABS }), "function f()\n\tx()\n\tend|");
    }

    /// Drives a real egui TextEdit: Enter, typing and Tab reach it through
    /// `handle_keys` the way the script tab calls it.
    #[test]
    fn through_egui_text_edit() {
        fn run(cfg: &Cfg, start: &str, events: Vec<Event>) -> String {
            let ctx = egui::Context::default();
            let id = egui::Id::new("script_text_test");
            let mut text = start.replacen('|', "", 1);
            let at = start.find('|').unwrap();
            let frame = |ctx: &egui::Context, text: &mut String, events: Vec<Event>| {
                let input = egui::RawInput { events, ..Default::default() };
                let mut out = ctx.run_ui(input, |ui| {
                    handle_keys(ui.ctx(), id, text, cfg);
                    ui.add(egui::TextEdit::multiline(text).id(id).code_editor().lock_focus(true));
                });
                // No renderer here: the font atlas upload is dropped on purpose.
                out.textures_delta.clear();
            };
            frame(&ctx, &mut text, vec![]);
            ctx.memory_mut(|m| m.request_focus(id));
            let mut st = egui::TextEdit::load_state(&ctx, id).unwrap();
            st.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(char_of(&text, at)))));
            st.store(&ctx, id);
            frame(&ctx, &mut text, vec![]);
            frame(&ctx, &mut text, events);
            let c = egui::TextEdit::load_state(&ctx, id).unwrap().cursor.char_range().unwrap().primary.index;
            let b = byte_of(&text, c.0);
            text.insert(b, '|');
            text
        }
        let key = |k: Key, m: egui::Modifiers| Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: m };
        let enter = key(Key::Enter, egui::Modifiers::NONE);
        let src = "local function f()\n\tlocal a = 1|\nend";
        assert_eq!(run(&ABS, src, vec![enter.clone()]), "local function f()\n\tlocal a = 1\n\t|\nend");
        // Typing, Enter and more typing in one frame stay in order.
        assert_eq!(
            run(&ABS, src, vec![Event::Text("2".into()), enter.clone(), Event::Text("x".into())]),
            "local function f()\n\tlocal a = 12\n\tx|\nend"
        );
        // Shift+Enter is a line break too.
        assert_eq!(run(&ABS, "if a then|", vec![key(Key::Enter, egui::Modifiers::SHIFT)]), "if a then\n\t|");
        // Enter, Enter, `end`: the blank line is cleaned and `end` dedents.
        assert_eq!(
            run(&ABS, "if a then|", vec![enter.clone(), enter.clone(), Event::Text("e".into()), Event::Text("n".into()), Event::Text("d".into())]),
            "if a then\n\nend|"
        );
        // Backspace + Enter in one frame stays ordered and keeps auto-indent.
        assert_eq!(run(&ABS, "if a then|", vec![key(Key::Backspace, egui::Modifiers::NONE), enter.clone()]), "if a the\n|");
        assert_eq!(
            run(&ABS, src, vec![key(Key::Backspace, egui::Modifiers::NONE), enter.clone()]),
            "local function f()\n\tlocal a = \n\t|\nend"
        );
        // End + Enter, mouse-up + Enter, and Linux IME lifecycle events + Enter
        // all keep auto-indent instead of falling through to egui's raw newline.
        assert_eq!(
            run(&ABS, "local function f()\n\t|local a = 1\nend", vec![key(Key::End, egui::Modifiers::NONE), enter.clone()]),
            "local function f()\n\tlocal a = 1\n\t|\nend"
        );
        assert_eq!(
            run(
                &ABS,
                src,
                vec![
                    Event::PointerButton {
                        pos: egui::Pos2::ZERO,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                    Event::Ime(egui::ImeEvent::Preedit {
                        text: String::new(),
                        active_range_chars: None,
                    }),
                    Event::Ime(egui::ImeEvent::Commit(String::new())),
                    enter.clone(),
                ]
            ),
            "local function f()\n\tlocal a = 1\n\t|\nend"
        );
        // Off: egui's own plain line break.
        assert_eq!(run(&OFF, src, vec![enter.clone()]), "local function f()\n\tlocal a = 1\n|\nend");
        // Indent Using Spaces: Tab to the next stop.
        assert_eq!(run(&SPACES, "ab|", vec![key(Key::Tab, egui::Modifiers::NONE)]), "ab  |");
        assert_eq!(run(&ABS, "ab|", vec![key(Key::Tab, egui::Modifiers::NONE)]), "ab\t|");
    }

    #[test]
    fn enter_completes_missing_block_header_keywords() {
        let auto = Cfg { auto_close_blocks: true, ..ABS };
        assert_eq!(
            press_enter("for _, v in pairs(workspace:GetChildren())|", &auto),
            "for _, v in pairs(workspace:GetChildren()) do\n\t|\nend"
        );
        assert_eq!(
            press_enter("while true|", &auto),
            "while true do\n\t|\nend"
        );
        assert_eq!(
            press_enter("if x == 1|", &auto),
            "if x == 1 then\n\t|\nend"
        );
        assert_eq!(
            press_enter("if a then\n\tx()\nelseif b|\nend", &auto),
            "if a then\n\tx()\nelseif b then\n\t|\nend"
        );
        // Nested `if` statements earlier/later in the file must not break block balance.
        assert_eq!(
            press_enter(
                "function f()\n\tfor i, g in pairs(workspace:GetChildren())|\n\tif a then\n\t\tif b then\n\t\t\tx()\n\t\tend\n\tend\nend",
                &auto
            ),
            "function f()\n\tfor i, g in pairs(workspace:GetChildren()) do\n\t\t|\n\tend\n\tif a then\n\t\tif b then\n\t\t\tx()\n\t\tend\n\tend\nend"
        );
        // Multiline condition ending with `and` or trailing comment does not auto-append `then`.
        assert_eq!(press_enter("if a and|", &auto), "if a and\n|");
        assert_eq!(press_enter("if a -- note|", &auto), "if a -- note\n|");
    }

    #[test]
    fn enter_inserts_end_before_existing_closing_paren() {
        let auto = Cfg { auto_close_blocks: true, ..ABS };
        // The reported case: bracket auto-close already put the `)` after
        // the cursor; Enter must add `end` before it, not just split it down.
        assert_eq!(
            press_enter("foo:Connect(function()|)", &auto),
            "foo:Connect(function()\n\t|\nend)"
        );
        // An `end` already after the cursor is moved down, not duplicated.
        assert_eq!(
            press_enter("foo:Connect(function()|end)", &auto),
            "foo:Connect(function()\n\t|\nend)"
        );
        // The call opened on an earlier line: `end` aligns with its line.
        assert_eq!(
            press_enter("foo:Connect(\n\tfunction()|)", &auto),
            "foo:Connect(\n\tfunction()\n\t\t|\nend)"
        );
        // Braces get no spurious `end`.
        assert_eq!(press_enter("local t = {|}", &auto), "local t = {\n\t|\n}");
        // With auto-close off, the `)` splits down alone (now at the
        // statement's indent like the `end)` line above).
        assert_eq!(
            press_enter("foo:Connect(function()|)", &ABS),
            "foo:Connect(function()\n\t|\n)"
        );
    }
}
