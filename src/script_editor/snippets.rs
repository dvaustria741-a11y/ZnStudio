//! Declarative snippet expansion and byte-range tabstop navigation (`$1, $2, ..., $0`)
//! for the Script Editor.

use egui::text::{CCursor, CCursorRange};
use egui::{Event, Key};

/// One tabstop placeholder in an active snippet session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetTabstop {
    /// Tabstop order (`1, 2, ...`, with `0` as the final exit cursor position).
    pub index: u32,
    pub start: usize,
    pub end: usize,
}

/// Active tabstop navigation state stored on `ScriptBuf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetSession {
    pub stops: Vec<SnippetTabstop>,
    pub current: usize,
    pub region_start: usize,
    pub region_end: usize,
}

impl SnippetSession {
    /// Returns the byte range `(start, end)` of the currently active tabstop.
    pub fn current_range(&self) -> Option<(usize, usize)> {
        self.stops.get(self.current).map(|s| (s.start, s.end))
    }

    /// Advances to the next tabstop. Returns `(range, finished)` where `finished`
    /// is true once we reach the final stop (`$0` or end of list).
    pub fn advance(&mut self) -> Option<((usize, usize), bool)> {
        if self.current + 1 >= self.stops.len() {
            return None;
        }
        self.current += 1;
        let stop = &self.stops[self.current];
        let finished = stop.index == 0 || self.current + 1 >= self.stops.len();
        Some(((stop.start, stop.end), finished))
    }

    /// Moves back to the previous tabstop, if any.
    pub fn retreat(&mut self) -> Option<(usize, usize)> {
        if self.current == 0 {
            return None;
        }
        self.current -= 1;
        let stop = &self.stops[self.current];
        Some((stop.start, stop.end))
    }

    /// Updates tabstop byte offsets after a user text edit from `before` to `after`.
    /// Returns `false` if the edit fell outside the snippet region (ending the session).
    pub fn sync_with_text_edit(&mut self, before: &str, after: &str) -> bool {
        if before == after {
            return true;
        }
        let b = before.as_bytes();
        let a = after.as_bytes();
        let mut pre = 0usize;
        while pre < b.len() && pre < a.len() && b[pre] == a[pre] {
            pre += 1;
        }
        // Snap prefix back to a UTF-8 char boundary.
        while pre > 0 && (!before.is_char_boundary(pre) || !after.is_char_boundary(pre)) {
            pre -= 1;
        }
        let mut suf = 0usize;
        while suf + pre < b.len()
            && suf + pre < a.len()
            && b[b.len() - 1 - suf] == a[a.len() - 1 - suf]
        {
            suf += 1;
        }
        while suf > 0
            && (!before.is_char_boundary(b.len() - suf) || !after.is_char_boundary(a.len() - suf))
        {
            suf -= 1;
        }

        let edit_start = pre;
        let old_end = b.len() - suf;
        let new_end = a.len() - suf;
        let delta = new_end as isize - old_end as isize;

        if edit_start < self.region_start || old_end > self.region_end {
            return false;
        }
        self.region_end = (self.region_end as isize + delta).max(self.region_start as isize) as usize;

        for stop in &mut self.stops {
            if old_end <= stop.start {
                stop.start = (stop.start as isize + delta).max(0) as usize;
                stop.end = (stop.end as isize + delta).max(stop.start as isize) as usize;
            } else if edit_start >= stop.end {
                // Edit strictly after this stop.
            } else {
                // Edit overlaps or is inside this stop.
                if edit_start < stop.start {
                    stop.start = edit_start;
                }
                stop.end = (stop.end as isize + delta).max(stop.start as isize) as usize;
            }
            stop.start = stop.start.min(after.len());
            stop.end = stop.end.min(after.len()).max(stop.start);
        }
        true
    }
}

/// Expands a VS Code snippet body (`$1`, `${1:placeholder}`, `$0`, `\t`, escapes)
/// preserving `base_indent` on newlines and converting `\t` to `indent_unit`.
///
/// Returns `(expanded_text, initial_selection_byte_range, optional_session)`.
pub fn expand_snippet(
    body: &str,
    base_indent: &str,
    indent_unit: &str,
    insert_offset: usize,
) -> (String, (usize, usize), Option<SnippetSession>) {
    let bytes = body.as_bytes();
    let mut out = String::with_capacity(body.len() + 32);
    let mut stops: Vec<SnippetTabstop> = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if matches!(next, b'$' | b'}' | b'\\') {
                out.push(next as char);
                i += 2;
                continue;
            }
        }
        if c == b'\n' {
            out.push('\n');
            out.push_str(base_indent);
            i += 1;
            continue;
        }
        if c == b'\t' {
            out.push_str(indent_unit);
            i += 1;
            continue;
        }
        if c == b'$' {
            // `${N:placeholder}` or `${N}`
            if bytes.get(i + 1) == Some(&b'{') {
                let mut j = i + 2;
                let num_start = j;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j > num_start {
                    if let Ok(index) = body[num_start..j].parse::<u32>() {
                        if bytes.get(j) == Some(&b'}') {
                            let pos = insert_offset + out.len();
                            stops.push(SnippetTabstop {
                                index,
                                start: pos,
                                end: pos,
                            });
                            i = j + 1;
                            continue;
                        }
                        if bytes.get(j) == Some(&b':') {
                            let mut k = j + 1;
                            let mut placeholder = String::new();
                            let mut closed = false;
                            while k < bytes.len() {
                                if bytes[k] == b'\\' && k + 1 < bytes.len() {
                                    let nxt = bytes[k + 1];
                                    if matches!(nxt, b'}' | b'$' | b'\\') {
                                        placeholder.push(nxt as char);
                                        k += 2;
                                        continue;
                                    }
                                }
                                if bytes[k] == b'}' {
                                    closed = true;
                                    k += 1;
                                    break;
                                }
                                let ch = body[k..].chars().next().unwrap();
                                placeholder.push(ch);
                                k += ch.len_utf8();
                            }
                            if closed {
                                let start = insert_offset + out.len();
                                out.push_str(&placeholder);
                                let end = insert_offset + out.len();
                                stops.push(SnippetTabstop { index, start, end });
                                i = k;
                                continue;
                            }
                        }
                    }
                }
            }
            // `$N`
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 {
                if let Ok(index) = body[i + 1..j].parse::<u32>() {
                    let pos = insert_offset + out.len();
                    stops.push(SnippetTabstop {
                        index,
                        start: pos,
                        end: pos,
                    });
                    i = j;
                    continue;
                }
            }
        }

        let ch = body[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    let region_start = insert_offset;
    let region_end = insert_offset + out.len();

    if stops.is_empty() {
        return (out, (region_end, region_end), None);
    }

    // Order tabstops: 1, 2, ..., N, with 0 ($0) always last.
    stops.sort_by_key(|s| (if s.index == 0 { u32::MAX } else { s.index }, s.start));
    if !stops.iter().any(|s| s.index == 0) {
        stops.push(SnippetTabstop {
            index: 0,
            start: region_end,
            end: region_end,
        });
    }

    let first = (stops[0].start, stops[0].end);
    // If the only stop is `$0`, place cursor there without entering tabstop mode.
    if stops.len() == 1 && stops[0].index == 0 {
        return (out, first, None);
    }

    let session = SnippetSession {
        stops,
        current: 0,
        region_start,
        region_end,
    };
    (out, first, Some(session))
}

fn char_of(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].chars().count()
}

fn set_selection(
    ctx: &egui::Context,
    editor_id: egui::Id,
    text: &str,
    range: (usize, usize),
) {
    let Some(mut st) = egui::TextEdit::load_state(ctx, editor_id) else {
        return;
    };
    let a = char_of(text, range.0);
    let b = char_of(text, range.1);
    let cr = if a == b {
        CCursorRange::one(CCursor::new(a))
    } else {
        CCursorRange::two(CCursor::new(a), CCursor::new(b))
    };
    st.cursor.set_char_range(Some(cr));
    st.store(ctx, editor_id);
}

/// Step 1.5 key handler: when a snippet tabstop session is active, consumes
/// `Tab` (next placeholder), `Shift+Tab` (previous placeholder), and `Esc`
/// (exit snippet mode) ahead of `edit_ops` and `indent::handle_keys_with_pairs`.
pub fn handle_keys(
    ctx: &egui::Context,
    editor_id: egui::Id,
    text: &str,
    session: &mut Option<SnippetSession>,
) -> bool {
    let Some(sess) = session.as_mut() else {
        return false;
    };

    enum Action {
        None,
        Next,
        Prev,
        Exit,
    }
    let mut act = Action::None;

    ctx.input_mut(|i| {
        let mut keep = Vec::with_capacity(i.events.len());
        for ev in std::mem::take(&mut i.events) {
            match &ev {
                Event::Key {
                    key: Key::Tab,
                    pressed: true,
                    modifiers: m,
                    ..
                } if !m.ctrl && !m.alt && !m.command => {
                    act = if m.shift { Action::Prev } else { Action::Next };
                    continue;
                }
                Event::Key {
                    key: Key::Escape,
                    pressed: true,
                    ..
                } => {
                    act = Action::Exit;
                    continue;
                }
                _ => keep.push(ev),
            }
        }
        i.events = keep;
    });

    match act {
        Action::None => false,
        Action::Exit => {
            *session = None;
            true
        }
        Action::Prev => {
            if let Some(range) = sess.retreat() {
                set_selection(ctx, editor_id, text, range);
            }
            true
        }
        Action::Next => {
            if let Some((range, finished)) = sess.advance() {
                set_selection(ctx, editor_id, text, range);
                if finished {
                    *session = None;
                }
            } else {
                *session = None;
            }
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_snippet_with_indentation_and_ordered_tabstops() {
        let body = "local function ${1:name}(${2:args})\n\t$0\nend";
        let (expanded, first, sess) = expand_snippet(body, "    ", "    ", 10);
        assert_eq!(
            expanded,
            "local function name(args)\n        \n    end"
        );
        let mut sess = sess.expect("should create tabstop session");
        assert_eq!(sess.stops.len(), 3);
        // Stop 0: ${1:name}
        assert_eq!(first, (10 + 15, 10 + 19));
        assert_eq!(&expanded[first.0 - 10..first.1 - 10], "name");

        // Advance to ${2:args}
        let (r2, finished) = sess.advance().unwrap();
        assert!(!finished);
        assert_eq!(&expanded[r2.0 - 10..r2.1 - 10], "args");

        // Retreat back to ${1:name}
        let r1 = sess.retreat().unwrap();
        assert_eq!(r1, first);

        // Advance twice to $0 -> finished == true
        let _ = sess.advance().unwrap();
        let (r0, finished) = sess.advance().unwrap();
        assert!(finished);
        assert_eq!(r0.0, r0.1);
    }

    #[test]
    fn syncs_tabstop_offsets_when_typing_inside_placeholder() {
        let prefix = "-- top\n";
        let body = "local ${1:x} = ${2:10}$0";
        let (expanded, first, sess) = expand_snippet(body, "", "\t", prefix.len());
        let mut sess = sess.unwrap();
        let full = format!("{prefix}{expanded}");
        assert_eq!(expanded, "local x = 10");
        assert_eq!(&full[first.0..first.1], "x");

        // User replaces "x" with "playerCount" (+10 bytes)
        let after = format!("{prefix}local playerCount = 10");
        assert!(sess.sync_with_text_edit(&full, &after));
        let cur = sess.current_range().unwrap();
        assert_eq!(&after[cur.0..cur.1], "playerCount");
        let (r2, finished) = sess.advance().unwrap();
        assert!(!finished);
        assert_eq!(&after[r2.0..r2.1], "10");

        // Editing before the snippet region ends the session.
        let outside = format!("-- edited\nlocal playerCount = 10");
        assert!(!sess.sync_with_text_edit(&after, &outside));
    }
}
