//! Auto-closing brackets and quotes, selection wrapping, overtype skipping,
//! and pair-aware backspace for the Luau script editor.
//!
//! Honors Studio Settings > Script Editor > General:
//! - `Auto Closing Brackets` (default `true`)
//! - `Auto Closing Quotes` (default `true`)
//! - `Auto Delete Closing Brackets and Quotes` (default `true`)
//! - `Skip Closing Brackets and Quotes` (default `true`)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cfg {
    pub close_brackets: bool,
    pub close_quotes: bool,
    pub auto_delete: bool,
    pub skip_closing: bool,
}

impl Default for Cfg {
    /// Studio's defaults (`studio_settings_schema.rs`).
    fn default() -> Self {
        Self {
            close_brackets: true,
            close_quotes: true,
            auto_delete: true,
            skip_closing: true,
        }
    }
}

impl Cfg {
    pub fn from_settings() -> Self {
        use crate::studio_settings::flag;
        let d = Self::default();
        Self {
            close_brackets: flag("Studio", "Auto Closing Brackets", d.close_brackets),
            close_quotes: flag("Studio", "Auto Closing Quotes", d.close_quotes),
            auto_delete: flag("Studio", "Auto Delete Closing Brackets and Quotes", d.auto_delete),
            skip_closing: flag("Studio", "Skip Closing Brackets and Quotes", d.skip_closing),
        }
    }

    #[cfg(test)]
    pub fn disabled() -> Self {
        Self {
            close_brackets: false,
            close_quotes: false,
            auto_delete: false,
            skip_closing: false,
        }
    }

    pub fn any_enabled(&self) -> bool {
        self.close_brackets || self.close_quotes || self.auto_delete || self.skip_closing
    }
}

/// Lexical context at a byte offset in Luau source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorContext {
    Code,
    Comment,
    /// Inside a string literal (`Some('"')`, `Some('\'')`, `Some('`')`, or
    /// `None` for long-bracket strings `[[...]]`).
    String { quote: Option<char> },
}

/// Result of a pair edit or overtype skip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditResult {
    pub primary: usize,
    pub secondary: usize,
    /// `true` when `text` was mutated; `false` for a cursor-only overtype skip.
    pub modified: bool,
}

/// Parses a Luau long-bracket opener (`[[`, `[=[`, ...) at `at`.
/// Returns `(body_start, close_len, closed_end)` where `closed_end` is `Some`
/// if the matching closing bracket was found.
fn scan_long_bracket(src: &str, at: usize) -> Option<(usize, Option<usize>)> {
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
    let body_start = j + 1;
    let close = format!("]{}]", "=".repeat(level));
    let closed_end = src[body_start..].find(&close).map(|p| body_start + p + close.len());
    Some((body_start, closed_end))
}

/// Returns whether byte offset `at` sits in code, a comment, or a string literal.
pub fn cursor_context(src: &str, at: usize) -> CursorContext {
    let b = src.as_bytes();
    let at = at.min(b.len());
    let mut i = 0usize;
    let mut interp_depths: Vec<usize> = Vec::new();

    // Scans a backtick string segment starting at `seg_start` (either right after
    // the opening `` ` `` with `inclusive_start = false` where `start` is the
    // backtick, or right after a closing interpolation `}` with
    // `inclusive_start = true`). Returns `Ok(next_i)` to keep scanning or
    // `Err(ctx)` if `at` falls inside this string segment.
    let scan_backtick = |start: usize,
                         mut cur: usize,
                         inclusive_start: bool,
                         interp_depths: &mut Vec<usize>|
     -> Result<usize, CursorContext> {
        while cur < b.len() && b[cur] != b'`' && b[cur] != b'\n' {
            if b[cur] == b'\\' && cur + 1 < b.len() && b[cur + 1] != b'\n' {
                cur += 2;
            } else if b[cur] == b'{' {
                let in_seg = if inclusive_start {
                    at >= start && at <= cur
                } else {
                    at > start && at <= cur
                };
                if in_seg {
                    return Err(CursorContext::String { quote: Some('`') });
                }
                interp_depths.push(0);
                return Ok(cur + 1);
            } else {
                cur += 1;
            }
        }
        let closed = cur < b.len() && b[cur] == b'`';
        let end = if closed { cur + 1 } else { cur.min(b.len()) };
        let in_seg = match (inclusive_start, closed) {
            (false, true) => at > start && at < end,
            (false, false) => at > start && at <= end,
            (true, true) => at >= start && at < end,
            (true, false) => at >= start && at <= end,
        };
        if in_seg {
            return Err(CursorContext::String { quote: Some('`') });
        }
        Ok(end)
    };

    while i < b.len() && i <= at {
        let c = b[i];
        if c == b'-' && b.get(i + 1) == Some(&b'-') {
            if let Some((body_start, closed_end)) = scan_long_bracket(src, i + 2) {
                match closed_end {
                    Some(end) => {
                        if at >= body_start && at < end {
                            return CursorContext::Comment;
                        }
                        i = end;
                    }
                    None => {
                        if at >= body_start {
                            return CursorContext::Comment;
                        }
                        return CursorContext::Code;
                    }
                }
            } else {
                let end = src[i..].find('\n').map(|p| i + p).unwrap_or(b.len());
                if at >= i + 2 && at <= end {
                    return CursorContext::Comment;
                }
                i = (end + 1).min(b.len());
            }
        } else if c == b'`' {
            match scan_backtick(i, i + 1, false, &mut interp_depths) {
                Ok(next) => i = next,
                Err(ctx) => return ctx,
            }
        } else if c == b'"' || c == b'\'' {
            let start = i;
            i += 1;
            while i < b.len() && b[i] != c && b[i] != b'\n' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            let closed = i < b.len() && b[i] == c;
            let end = if closed { i + 1 } else { i.min(b.len()) };
            if closed {
                if at > start && at < end {
                    return CursorContext::String { quote: Some(c as char) };
                }
            } else if at > start && at <= end {
                return CursorContext::String { quote: Some(c as char) };
            }
            i = end;
        } else if c == b'{' {
            if let Some(d) = interp_depths.last_mut() {
                *d += 1;
            }
            i += 1;
        } else if c == b'}' {
            i += 1;
            if let Some(d) = interp_depths.last_mut() {
                if *d > 0 {
                    *d -= 1;
                } else {
                    interp_depths.pop();
                    if i <= at {
                        match scan_backtick(i, i, true, &mut interp_depths) {
                            Ok(next) => i = next,
                            Err(ctx) => return ctx,
                        }
                    }
                }
            }
        } else if c == b'[' {
            if let Some((body_start, closed_end)) = scan_long_bracket(src, i) {
                match closed_end {
                    Some(end) => {
                        if at >= body_start && at < end {
                            return CursorContext::String { quote: None };
                        }
                        i = end;
                    }
                    None => {
                        if at >= body_start {
                            return CursorContext::String { quote: None };
                        }
                        return CursorContext::Code;
                    }
                }
            } else {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    CursorContext::Code
}

/// True when `at` is preceded by an odd number of backslashes.
fn is_escaped(src: &str, at: usize) -> bool {
    let b = src.as_bytes();
    let mut count = 0usize;
    let mut i = at;
    while i > 0 && b[i - 1] == b'\\' {
        count += 1;
        i -= 1;
    }
    count % 2 == 1
}

fn matching_closer(open: char, cfg: &Cfg) -> Option<char> {
    match open {
        '(' if cfg.close_brackets => Some(')'),
        '[' if cfg.close_brackets => Some(']'),
        '{' if cfg.close_brackets => Some('}'),
        '"' | '\'' | '`' if cfg.close_quotes => Some(open),
        _ => None,
    }
}

fn is_empty_pair(prev: char, next: char) -> bool {
    matches!(
        (prev, next),
        ('(', ')') | ('[', ']') | ('{', '}') | ('"', '"') | ('\'', '\'') | ('`', '`')
    )
}

fn next_allows_autoclose(next: Option<char>) -> bool {
    match next {
        None => true,
        Some(c) => c.is_whitespace() || matches!(c, ')' | ']' | '}' | ',' | ';' | ':'),
    }
}

/// Handles typed text for auto-closing brackets/quotes, selection wrapping,
/// and overtype skipping of closing delimiters.
///
/// Returns `Some(EditResult)` when `pairs` handled the input (so the caller
/// should NOT insert `typed` normally), or `None` to fall through to normal
/// insertion.
pub fn on_text(
    text: &mut String,
    secondary: usize,
    primary: usize,
    typed: &str,
    cfg: &Cfg,
) -> Option<EditResult> {
    if typed.len() != 1 {
        return None;
    }
    let ch = typed.as_bytes()[0] as char;
    let (a, b) = (secondary.min(primary), secondary.max(primary));

    // 1. Non-empty selection: wrap with matching pair.
    if a < b {
        let close = matching_closer(ch, cfg)?;
        let inner = text[a..b].to_string();
        let mut wrapped = String::with_capacity(inner.len() + 2);
        wrapped.push(ch);
        wrapped.push_str(&inner);
        wrapped.push(close);
        text.replace_range(a..b, &wrapped);
        let (new_primary, new_secondary) = if primary >= secondary {
            (b + 1, a + 1)
        } else {
            (a + 1, b + 1)
        };
        return Some(EditResult {
            primary: new_primary,
            secondary: new_secondary,
            modified: true,
        });
    }

    // 2. Collapsed caret.
    let at = a;
    let ctx = cursor_context(text, at);
    let next = text[at..].chars().next();
    let prev = text[..at].chars().next_back();

    // 2a. Overtype skip for closing brackets & quotes.
    if cfg.skip_closing && !is_escaped(text, at) && next == Some(ch) {
        let skip = match ch {
            ')' | ']' | '}' => ctx == CursorContext::Code,
            '"' | '\'' | '`' => matches!(ctx, CursorContext::String { quote: Some(q) } if q == ch),
            _ => false,
        };
        if skip {
            return Some(EditResult {
                primary: at + 1,
                secondary: at + 1,
                modified: false,
            });
        }
    }

    // 2b. Auto-close opener.
    let close = matching_closer(ch, cfg)?;
    let interpolation = ch == '{' && matches!(ctx, CursorContext::String { quote: Some('`') });
    if (ctx != CursorContext::Code && !interpolation) || is_escaped(text, at) {
        return None;
    }
    if !next_allows_autoclose(next) && !(interpolation && next == Some('`')) {
        return None;
    }
    if ch == close {
        if let Some(p) = prev {
            if p.is_alphanumeric() || p == '_' || p == ch {
                return None;
            }
        }
    }

    let pair = [ch as u8, close as u8];
    let s = std::str::from_utf8(&pair).unwrap();
    text.insert_str(at, s);
    Some(EditResult {
        primary: at + 1,
        secondary: at + 1,
        modified: true,
    })
}

/// Handles Backspace immediately between an empty pair (`()`, `[]`, `{}`,
/// `""`, `''`), deleting both characters.
pub fn on_backspace(
    text: &mut String,
    secondary: usize,
    primary: usize,
    cfg: &Cfg,
) -> Option<EditResult> {
    if !cfg.auto_delete || primary != secondary {
        return None;
    }
    let at = primary;
    if at == 0 || at >= text.len() {
        return None;
    }
    let prev = text[..at].chars().next_back()?;
    let next = text[at..].chars().next()?;
    if !is_empty_pair(prev, next) {
        return None;
    }
    let prev_start = at - prev.len_utf8();
    if is_escaped(text, prev_start) {
        return None;
    }
    let next_end = at + next.len_utf8();
    text.replace_range(prev_start..next_end, "");
    Some(EditResult {
        primary: prev_start,
        secondary: prev_start,
        modified: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: Cfg = Cfg {
        close_brackets: true,
        close_quotes: true,
        auto_delete: true,
        skip_closing: true,
    };

    /// Simulates typing `typed` at `|` in `src`. If `pairs` declines, falls
    /// back to plain insertion so tests read naturally.
    fn type_at(src: &str, typed: &str, cfg: &Cfg) -> String {
        let at = src.find('|').unwrap();
        let mut t = src.replacen('|', "", 1);
        let cur = match on_text(&mut t, at, at, typed, cfg) {
            Some(r) => r.primary,
            None => {
                t.insert_str(at, typed);
                at + typed.len()
            }
        };
        t.insert(cur, '|');
        t
    }

    /// Simulates pressing Backspace at `|` in `src`.
    fn backspace_at(src: &str, cfg: &Cfg) -> String {
        let at = src.find('|').unwrap();
        let mut t = src.replacen('|', "", 1);
        let cur = match on_backspace(&mut t, at, at, cfg) {
            Some(r) => r.primary,
            None => {
                if at > 0 {
                    let prev = t[..at].chars().next_back().unwrap();
                    let s = at - prev.len_utf8();
                    t.replace_range(s..at, "");
                    s
                } else {
                    0
                }
            }
        };
        t.insert(cur, '|');
        t
    }

    #[test]
    fn auto_closes_all_brackets_and_quotes() {
        assert_eq!(type_at("print|", "(", &ALL), "print(|)");
        assert_eq!(type_at("local t = |", "{", &ALL), "local t = {|}");
        assert_eq!(type_at("arr|", "[", &ALL), "arr[|]");
        assert_eq!(type_at("local s = |", "\"", &ALL), "local s = \"|\"");
        assert_eq!(type_at("local s = |", "'", &ALL), "local s = '|'");
        assert_eq!(type_at("print(|)", "`", &ALL), "print(`|`)");
        assert_eq!(type_at("`hi |`", "{", &ALL), "`hi {|}`");
        assert_eq!(type_at("`hi|`", "`", &ALL), "`hi`|");
        // Inside existing parens / brackets / before punctuation.
        assert_eq!(type_at("print(|)", "\"", &ALL), "print(\"|\")");
        assert_eq!(type_at("t[|]", "'", &ALL), "t['|']");
        assert_eq!(type_at("foo(|, 2)", "(", &ALL), "foo((|), 2)");
        assert_eq!(type_at("{|}", "{", &ALL), "{{|}}");
        // Luau long bracket [[ ]].
        assert_eq!(type_at("[|]", "[", &ALL), "[[|]]");
    }

    #[test]
    fn avoids_spurious_autoclose_in_comments_strings_and_identifiers() {
        // Inside line & block comments.
        assert_eq!(type_at("-- don|", "'", &ALL), "-- don'|");
        assert_eq!(type_at("-- hello |", "(", &ALL), "-- hello (|");
        assert_eq!(type_at("--[[ note | ]]", "\"", &ALL), "--[[ note \"| ]]");
        // Inside strings.
        assert_eq!(type_at("local s = \"it|\"", "'", &ALL), "local s = \"it'|\"");
        assert_eq!(type_at("local s = \"hi |\"", "(", &ALL), "local s = \"hi (|\"");
        assert_eq!(type_at("local s = [[hi |]]", "(", &ALL), "local s = [[hi (|]]");
        // Mid-identifier / before alphanumeric.
        assert_eq!(type_at("local x = |foo", "(", &ALL), "local x = (|foo");
        assert_eq!(type_at("local x = |foo", "\"", &ALL), "local x = \"|foo");
        assert_eq!(type_at("fo|o", "(", &ALL), "fo(|o");
        // Quote immediately after identifier or quote.
        assert_eq!(type_at("foo|", "'", &ALL), "foo'|");
        assert_eq!(type_at("\"\"|", "\"", &ALL), "\"\"\"|");
        // Escaped quote inside string.
        assert_eq!(type_at("local s = \"\\|\"", "\"", &ALL), "local s = \"\\\"|\"");
    }

    #[test]
    fn wraps_non_empty_selection() {
        let mut t = "local s = hello".to_string();
        let a = t.find("hello").unwrap();
        let b = a + "hello".len();
        let res = on_text(&mut t, a, b, "\"", &ALL).unwrap();
        assert_eq!(t, "local s = \"hello\"");
        assert_eq!((res.secondary, res.primary, res.modified), (a + 1, b + 1, true));

        // Wrap again with parens!
        let res2 = on_text(&mut t, res.secondary, res.primary, "(", &ALL).unwrap();
        assert_eq!(t, "local s = \"(hello)\"");
        assert_eq!((res2.secondary, res2.primary), (a + 2, b + 2));

        // Reverse selection (primary < secondary) preserves direction.
        let mut t2 = "abc".to_string();
        let res3 = on_text(&mut t2, 3, 0, "[", &ALL).unwrap();
        assert_eq!(t2, "[abc]");
        assert_eq!((res3.secondary, res3.primary), (4, 1));
    }

    #[test]
    fn overtype_skips_closing_delimiters() {
        // Brackets in code.
        let mut t = "print()".to_string();
        let res = on_text(&mut t, 6, 6, ")", &ALL).unwrap();
        assert_eq!(t, "print()");
        assert_eq!((res.primary, res.modified), (7, false));

        assert_eq!(type_at("arr[1|]", "]", &ALL), "arr[1]|");
        assert_eq!(type_at("local t = {1|}", "}", &ALL), "local t = {1}|");
        assert_eq!(type_at("foo(bar(|))", ")", &ALL), "foo(bar()|)");

        // Quotes inside matching string.
        assert_eq!(type_at("local s = \"|\"", "\"", &ALL), "local s = \"\"|");
        assert_eq!(type_at("local s = \"hi|\"", "\"", &ALL), "local s = \"hi\"|");
        assert_eq!(type_at("local s = 'hi|'", "'", &ALL), "local s = 'hi'|");

        // Does NOT skip an opening quote in code.
        assert_eq!(type_at("local s = |\"hi\"", "\"", &ALL), "local s = \"|\"hi\"");

        // Does NOT skip an escaped quote inside a string.
        assert_eq!(type_at("local s = \"\\|\"", "\"", &ALL), "local s = \"\\\"|\"");

        // Disabled skip setting inserts normally.
        let no_skip = Cfg { skip_closing: false, ..ALL };
        assert_eq!(type_at("print(|)", ")", &no_skip), "print()|)");
        assert_eq!(type_at("local s = \"hi|\"", "\"", &no_skip), "local s = \"hi\"|\"");
    }

    #[test]
    fn pair_backspace_deletes_empty_pairs() {
        assert_eq!(backspace_at("print(|)", &ALL), "print|");
        assert_eq!(backspace_at("arr[|]", &ALL), "arr|");
        assert_eq!(backspace_at("local t = {|}", &ALL), "local t = |");
        assert_eq!(backspace_at("local s = \"|\"", &ALL), "local s = |");
        assert_eq!(backspace_at("local s = '|'", &ALL), "local s = |");
        assert_eq!(backspace_at("`|`", &ALL), "|");

        // Non-empty pair only deletes one char.
        assert_eq!(backspace_at("print(a|)", &ALL), "print(|)");
        assert_eq!(backspace_at("local s = \"a|\"", &ALL), "local s = \"|\"");

        // Escaped quote before closing quote does not delete closing quote.
        assert_eq!(backspace_at("local s = \"\\\"|\"", &ALL), "local s = \"\\|\"");

        // Disabled auto_delete deletes only one char.
        let no_del = Cfg { auto_delete: false, ..ALL };
        assert_eq!(backspace_at("print(|)", &no_del), "print|)");
        assert_eq!(backspace_at("local s = \"|\"", &no_del), "local s = |\"");
    }

    #[test]
    fn respects_individual_settings() {
        let no_brackets = Cfg { close_brackets: false, ..ALL };
        assert_eq!(type_at("print|", "(", &no_brackets), "print(|");
        assert_eq!(type_at("local s = |", "\"", &no_brackets), "local s = \"|\"");

        let no_quotes = Cfg { close_quotes: false, ..ALL };
        assert_eq!(type_at("print|", "(", &no_quotes), "print(|)");
        assert_eq!(type_at("local s = |", "\"", &no_quotes), "local s = \"|");
        assert_eq!(type_at("print(|)", "`", &no_quotes), "print(`|)");
    }

    #[test]
    fn cursor_context_edge_cases() {
        assert_eq!(cursor_context("local a = 1", 5), CursorContext::Code);
        assert_eq!(cursor_context("-- hi", 5), CursorContext::Comment);
        assert_eq!(cursor_context("-- hi\nlocal x", 6), CursorContext::Code);
        assert_eq!(cursor_context("--[[ hi ]] x", 6), CursorContext::Comment);
        assert_eq!(cursor_context("--[[ hi ]] x", 10), CursorContext::Code);
        assert_eq!(
            cursor_context("local s = \"abc\"", 12),
            CursorContext::String { quote: Some('"') }
        );
        assert_eq!(
            cursor_context("local s = \"abc\"", 14),
            CursorContext::String { quote: Some('"') }
        );
        assert_eq!(cursor_context("local s = \"abc\"", 15), CursorContext::Code);
        assert_eq!(
            cursor_context("local s = \"abc", 14),
            CursorContext::String { quote: Some('"') }
        );
        assert_eq!(
            cursor_context("local s = [[abc]]", 13),
            CursorContext::String { quote: None }
        );
        assert_eq!(cursor_context("local s = [[abc]]", 17), CursorContext::Code);
    }

    #[test]
    fn through_egui_text_edit_with_indent_and_undo() {
        use super::super::indent;
        use egui::text::{CCursor, CCursorRange};
        use egui::{Event, Key};

        let key = |k: Key, m: egui::Modifiers| Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: m,
        };
        let run_seq = |indent_cfg: &indent::Cfg, pairs_cfg: &Cfg, start: &str, frames: Vec<Vec<Event>>| -> String {
            let ctx = egui::Context::default();
            let id = egui::Id::new("pairs_egui_test");
            let mut text = start.replacen('|', "", 1);
            let at = start.find('|').unwrap();
            let step = |text: &mut String, events: Vec<Event>| {
                let input = egui::RawInput { events, ..Default::default() };
                let mut out = ctx.run_ui(input, |ui| {
                    indent::handle_keys_with_pairs(ui.ctx(), id, text, indent_cfg, pairs_cfg);
                    ui.add(egui::TextEdit::multiline(text).id(id).code_editor().lock_focus(true));
                });
                out.textures_delta.clear();
            };
            step(&mut text, vec![]);
            ctx.memory_mut(|m| m.request_focus(id));
            let mut st = egui::TextEdit::load_state(&ctx, id).unwrap();
            let char_idx = text[..at].chars().count();
            st.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(char_idx))));
            st.store(&ctx, id);
            step(&mut text, vec![]);
            for evs in frames {
                step(&mut text, evs);
            }
            let c = egui::TextEdit::load_state(&ctx, id)
                .unwrap()
                .cursor
                .char_range()
                .unwrap()
                .primary
                .index
                .0;
            let b = text.char_indices().nth(c).map_or(text.len(), |(i, _)| i);
            text.insert(b, '|');
            text
        };

        let ind = indent::Cfg::default();
        let ind_off = indent::Cfg { rule: indent::Rule::Off, ..ind };

        // Type `print("hi")` with auto-close and overtype skip in one flow.
        let res = run_seq(
            &ind,
            &ALL,
            "print|",
            vec![vec![
                Event::Text("(".into()),
                Event::Text("\"".into()),
                Event::Text("hi".into()),
                Event::Text("\"".into()),
                Event::Text(")".into()),
            ]],
        );
        assert_eq!(res, "print(\"hi\")|");

        // `{` followed by Enter splits cleanly with indent.
        let split = run_seq(
            &ind,
            &ALL,
            "local t = |",
            vec![vec![Event::Text("{".into()), key(Key::Enter, egui::Modifiers::NONE)]],
        );
        assert_eq!(split, "local t = {\n\t|\n}");

        // Pair backspace deletes empty `()` cleanly.
        let bs = run_seq(
            &ind,
            &ALL,
            "print|",
            vec![
                vec![Event::Text("(".into())],
                vec![key(Key::Backspace, egui::Modifiers::NONE)],
            ],
        );
        assert_eq!(bs, "print|");

        // Ctrl+Z undoes pair auto-close cleanly back to `print`.
        let undone = run_seq(
            &ind,
            &ALL,
            "print|",
            vec![
                vec![Event::Text("(".into())],
                vec![key(Key::Z, egui::Modifiers::COMMAND)],
            ],
        );
        assert_eq!(undone, "print|");

        // Pairs still work when Auto Indent Rule is Off.
        let off = run_seq(&ind_off, &ALL, "print|", vec![vec![Event::Text("(".into())]]);
        assert_eq!(off, "print(|)");
    }
}
