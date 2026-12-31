//! Inline AI code suggestions (Roblox Studio Code Assist) for the script editor.
//!
//! Calls Roblox's real Code Assist endpoint (`POST https://apis.roblox.com/assistant/code-completion`)
//! with Studio's exact JSON schema, token-budget slicing, context classification,
//! related/required script metadata, SignalR `CodeAssistNotification` streaming,
//! typing-through completion cache, inline ghost-text rendering, and action tooltip.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use egui::text::{CCursor, CCursorRange};
use egui::{Color32, Event, FontId, Key, Modifiers, Pos2, Rect, Sense, Stroke, Vec2};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::WeakDom;
use rustudio_account::code_assist::{
    CodeAssistHttpOutcome, CodeAssistSequenceBuffer, CodeAssistStatus, CodeAssistStreamPacket,
    CodeCompletionRequest, DEFAULT_LEADING_TOKENS, DEFAULT_RELATED_LEADING_TOKENS,
    DEFAULT_RELATED_TRAILING_TOKENS, DEFAULT_REQUIRED_FILES, DEFAULT_REQUIRED_TOKENS,
    DEFAULT_TRAILING_TOKENS, slice_leading_tokens, slice_trailing_tokens,
};
use rustudio_core::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use rustudio_engine::theme;

use super::edit_ops;

/// Debounce and rate-limit constants matching Roblox Studio's live configuration.
const DEBOUNCE_INPUT_MS: u64 = 299;
const DEBOUNCE_COMMENT_MS: u64 = 299;
const DEBOUNCE_WITH_AC_MS: u64 = 300;
const DEBOUNCE_ONTYPING_OTHER_MS: u64 = 300;
const RATE_LIMIT_MS: u64 = 300;
const MAX_RELATED_SCRIPTS: usize = 5;
const MAX_RELATED_SCRIPT_BYTES: usize = 65_536;

static NEXT_REQ_SEQ: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cfg {
    pub enabled: bool,
    pub auto_trigger: bool,
}

impl Default for Cfg {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_trigger: true,
        }
    }
}

impl Cfg {
    pub fn from_settings() -> Self {
        use crate::studio_settings::flag;
        Self {
            enabled: !rustudio_core::rustudio_settings::hide_ai_features()
                && flag("Studio", "EnableCodeAssist", true),
            auto_trigger: flag("Studio", "Automatically trigger AI Code Completion", true),
        }
    }
}

// ---------------------------------------------------------------------------
// Context classification (`meta.lang_context_type`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LangContextType {
    Invalid,
    Assignment,
    FunctionExpr,
    Comment,
    AfterComment,
    Other,
    IfElseStatement,
    ForStatement,
    WhileStatement,
    RepeatStatement,
}

impl LangContextType {
    /// Exact wire string sent in `meta["lang_context_type"]` by Roblox Studio.
    pub fn as_wire_str(self) -> &'static str {
        match self {
            Self::Invalid => "Invalid",
            Self::Assignment => "Assigment", // Exact Roblox wire spelling
            Self::FunctionExpr => "FunctionExpr",
            Self::Comment => "Comment",
            Self::AfterComment => "AfterComment",
            Self::Other => "Other",
            Self::IfElseStatement => "IfElseStatement",
            Self::ForStatement => "ForStatement",
            Self::WhileStatement => "WhileStatement",
            Self::RepeatStatement => "RepeatStatement",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerReason {
    Manual,
    OnType,
    OnCommit,
    OnTab,
    WithAutocomplete,
}

impl TriggerReason {
    pub fn is_manual(self) -> bool {
        matches!(self, Self::Manual)
    }

    pub fn debounce_ms(self, ctx_type: LangContextType) -> u64 {
        match self {
            Self::Manual | Self::OnCommit => 0,
            Self::WithAutocomplete => DEBOUNCE_WITH_AC_MS,
            Self::OnType if ctx_type == LangContextType::Other => DEBOUNCE_ONTYPING_OTHER_MS,
            Self::OnType | Self::OnTab => {
                if ctx_type == LangContextType::Comment {
                    DEBOUNCE_COMMENT_MS
                } else {
                    DEBOUNCE_INPUT_MS
                }
            }
        }
    }
}

/// Returns `true` when there is non-whitespace text after `cursor_byte` on the current line.
pub fn is_inline_request(source: &str, cursor_byte: usize) -> bool {
    let cur = clamp_char_boundary(source, cursor_byte);
    let line_end = source[cur..]
        .find('\n')
        .map_or(source.len(), |rel| cur + rel);
    source[cur..line_end]
        .chars()
        .any(|c| !matches!(c, ' ' | '\t' | '\r' | '\n' | '\x0b' | '\x0c'))
}

/// Classifies the Luau cursor context into Studio's `lang_context_type` values.
pub fn classify_lang_context(source: &str, cursor_byte: usize) -> LangContextType {
    let cur = clamp_char_boundary(source, cursor_byte);
    let line_start = source[..cur].rfind('\n').map_or(0, |i| i + 1);
    let line_end = source[cur..]
        .find('\n')
        .map_or(source.len(), |rel| cur + rel);
    let before_on_line = &source[line_start..cur];
    let after_on_line = &source[cur..line_end];
    let at_eol = after_on_line.trim_end_matches('\r').is_empty();

    if at_eol {
        if line_has_comment_before_cursor(before_on_line) {
            return LangContextType::Comment;
        }
        if before_on_line.trim().is_empty() && line_start > 0 {
            let prev_end = line_start - 1;
            let prev_start = source[..prev_end].rfind('\n').map_or(0, |i| i + 1);
            let prev_line = source[prev_start..prev_end].trim();
            if prev_line.starts_with("--") {
                return LangContextType::AfterComment;
            }
        }
    }

    let trimmed_before = before_on_line.trim_end();
    if is_assignment_tail(trimmed_before) {
        return LangContextType::Assignment;
    }

    if is_in_function_header(before_on_line) {
        return LangContextType::FunctionExpr;
    }

    if before_on_line.trim().is_empty() && after_on_line.trim().is_empty() {
        if let Some(ctrl) = enclosing_control_structure(&source[..line_start]) {
            return ctrl;
        }
    }

    LangContextType::Other
}

fn line_has_comment_before_cursor(before: &str) -> bool {
    let bytes = before.as_bytes();
    let mut i = 0;
    let mut in_quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            in_quote = Some(b);
        } else if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            return true;
        }
        i += 1;
    }
    false
}

fn is_assignment_tail(trimmed: &str) -> bool {
    if !trimmed.ends_with('=') {
        return false;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && matches!(bytes[bytes.len() - 2], b'=' | b'~' | b'<' | b'>') {
        return false;
    }
    true
}

fn is_in_function_header(before_on_line: &str) -> bool {
    let Some(pos) = before_on_line.rfind("function") else {
        return false;
    };
    let tail = &before_on_line[pos + "function".len()..];
    if !tail.starts_with(|c: char| c.is_ascii_whitespace() || c == '(') {
        return false;
    }
    let open = tail.bytes().filter(|&b| b == b'(').count();
    let close = tail.bytes().filter(|&b| b == b')').count();
    open > close
}

fn enclosing_control_structure(before_line: &str) -> Option<LangContextType> {
    let mut depth: i32 = 0;
    let mut repeat_depth: i32 = 0;
    for raw_line in before_line.lines().rev() {
        let code = strip_line_comment(raw_line).trim();
        if code.is_empty() {
            continue;
        }
        let words: Vec<&str> = code
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|w| !w.is_empty())
            .collect();
        if words.is_empty() {
            continue;
        }
        // Scan tokens on this line in reverse to balance nested blocks accurately.
        for &w in words.iter().rev() {
            match w {
                "end" => depth += 1,
                "until" => repeat_depth += 1,
                "repeat" => {
                    if repeat_depth > 0 {
                        repeat_depth -= 1;
                    } else if depth == 0 {
                        return Some(LangContextType::RepeatStatement);
                    }
                }
                "function" => {
                    if depth > 0 {
                        depth -= 1;
                    } else {
                        return Some(LangContextType::FunctionExpr);
                    }
                }
                "if" => {
                    if depth > 0 {
                        depth -= 1;
                    } else {
                        return Some(LangContextType::IfElseStatement);
                    }
                }
                "for" => {
                    if depth > 0 {
                        depth -= 1;
                    } else {
                        return Some(LangContextType::ForStatement);
                    }
                }
                "while" => {
                    if depth > 0 {
                        depth -= 1;
                    } else {
                        return Some(LangContextType::WhileStatement);
                    }
                }
                "elseif" | "else" => {
                    if depth == 0 {
                        return Some(LangContextType::IfElseStatement);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn strip_line_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            in_quote = Some(b);
        } else if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            return &line[..i];
        }
        i += 1;
    }
    line
}

// ---------------------------------------------------------------------------
// Request builder (matching Studio's exact JSON payload & metadata)
// ---------------------------------------------------------------------------

pub struct RelatedTabSnapshot<'a> {
    pub script_ref: Ref,
    pub text: &'a str,
    pub cursor_byte: usize,
    pub last_edited: Instant,
}

/// Generates a UUIDv4-formatted request ID matching Studio's `request_id` format.
pub fn generate_request_id() -> String {
    let seq = NEXT_REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(seq as u128);
    let hi = ((nanos as u64) ^ (seq.wrapping_mul(0x9E37_79B9_7F4A_7C15))) as u64;
    let lo = (((nanos >> 64) as u64) ^ seq.wrapping_mul(0xBF58_476D_1CE4_E5B9) ^ 0xA5A5_5A5A) as u64;
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        (hi >> 32) as u32,
        ((hi >> 16) & 0xFFFF) as u16,
        (hi & 0x0FFF) as u16,
        (0x8000 | ((lo >> 48) & 0x3FFF)) as u16,
        lo & 0xFFFF_FFFF_FFFF
    )
}

pub fn instance_full_name(dom: &WeakDom, r: Ref) -> String {
    let mut parts = Vec::new();
    let mut cur = r;
    let root = dom.root_ref();
    let mut guard = 0;
    while cur != root && guard < 64 {
        let Some(inst) = dom.get_by_ref(cur) else {
            break;
        };
        parts.push(inst.name.clone());
        cur = inst.parent();
        guard += 1;
    }
    parts.reverse();
    parts.join(".")
}

fn script_run_context_str(inst: &rbx_dom_weak::Instance) -> &'static str {
    match inst.properties.get(&rbx_dom_weak::ustr("RunContext")) {
        Some(Variant::Enum(e)) => match e.to_u32() {
            1 => "Server",
            2 => "Client",
            3 => "Plugin",
            _ => "Legacy",
        },
        _ => "Legacy",
    }
}

/// Builds a Roblox Studio Code Assist request with exact JSON fields and metadata.
pub fn build_request(
    dom: &WeakDom,
    script_ref: Ref,
    source: &str,
    cursor_byte: usize,
    ctx_type: LangContextType,
    related_tabs: &[RelatedTabSnapshot<'_>],
    live_sources: &HashMap<Ref, String>,
) -> CodeCompletionRequest {
    let (name, full_name, class_name, parent_class_name, run_context) =
        if let Some(inst) = dom.get_by_ref(script_ref) {
            let parent_cls = dom
                .get_by_ref(inst.parent())
                .filter(|p| p.referent() != dom.root_ref())
                .map(|p| p.class.to_string())
                .unwrap_or_default();
            let rc = if inst.class.as_str() == "Script" {
                Some(script_run_context_str(inst))
            } else {
                None
            };
            (
                inst.name.clone(),
                instance_full_name(dom, script_ref),
                inst.class.to_string(),
                parent_cls,
                rc,
            )
        } else {
            (
                "Script".to_string(),
                "Script".to_string(),
                "Script".to_string(),
                String::new(),
                Some("Legacy"),
            )
        };

    let leading_source =
        slice_leading_tokens(source, cursor_byte, DEFAULT_LEADING_TOKENS).to_string();
    let trailing_source =
        slice_trailing_tokens(source, cursor_byte, DEFAULT_TRAILING_TOKENS).to_string();

    let mut meta = BTreeMap::new();
    meta.insert("parentClassName".to_string(), parent_class_name);
    if let Some(rc) = run_context {
        meta.insert("runContext".to_string(), rc.to_string());
    }
    meta.insert(
        "inline_request".to_string(),
        if is_inline_request(source, cursor_byte) {
            "true"
        } else {
            "false"
        }
        .to_string(),
    );
    meta.insert("streaming_mode".to_string(), "true".to_string());
    meta.insert(
        "lang_context_type".to_string(),
        ctx_type.as_wire_str().to_string(),
    );
    meta.insert("ac_compatible_mode".to_string(), "true".to_string());

    // Related open scripts (matching Studio's `RelatedScript_*_<uri>_*_*` meta keys).
    let mut others: Vec<&RelatedTabSnapshot<'_>> = related_tabs
        .iter()
        .filter(|t| t.script_ref != script_ref && t.text.len() <= MAX_RELATED_SCRIPT_BYTES)
        .collect();
    others.sort_by(|a, b| b.last_edited.cmp(&a.last_edited));
    for tab in others.into_iter().take(MAX_RELATED_SCRIPTS) {
        let Some(inst) = dom.get_by_ref(tab.script_ref) else {
            continue;
        };
        let fnm = instance_full_name(dom, tab.script_ref);
        let prefix = format!("RelatedScript_*_{fnm}");
        meta.insert(format!("{prefix}_*_name"), inst.name.clone());
        meta.insert(format!("{prefix}_*_full_name"), fnm);
        meta.insert(format!("{prefix}_*_class_name"), inst.class.to_string());
        meta.insert(
            format!("{prefix}_*_leading_source"),
            slice_leading_tokens(tab.text, tab.cursor_byte, DEFAULT_RELATED_LEADING_TOKENS)
                .to_string(),
        );
        meta.insert(
            format!("{prefix}_*_trailing_source"),
            slice_trailing_tokens(tab.text, tab.cursor_byte, DEFAULT_RELATED_TRAILING_TOKENS)
                .to_string(),
        );
    }

    // Required ModuleScripts (`RequiredScript_*_<uri>_*_*`, up to 10 files / 1200 tokens each).
    for req_ref in find_required_modules(dom, script_ref, source)
        .into_iter()
        .take(DEFAULT_REQUIRED_FILES)
    {
        let Some(inst) = dom.get_by_ref(req_ref) else {
            continue;
        };
        let mod_src = live_sources
            .get(&req_ref)
            .map(String::as_str)
            .or_else(|| match inst.properties.get(&rbx_dom_weak::ustr("Source")) {
                Some(Variant::String(s)) => Some(s.as_str()),
                _ => None,
            })
            .unwrap_or("");
        if mod_src.is_empty() {
            continue;
        }
        let fnm = instance_full_name(dom, req_ref);
        let prefix = format!("RequiredScript_*_{fnm}");
        meta.insert(format!("{prefix}_*_name"), inst.name.clone());
        meta.insert(format!("{prefix}_*_full_name"), fnm);
        meta.insert(format!("{prefix}_*_class_name"), inst.class.to_string());
        meta.insert(
            format!("{prefix}_*_source"),
            slice_trailing_tokens(mod_src, 0, DEFAULT_REQUIRED_TOKENS).to_string(),
        );
    }

    CodeCompletionRequest {
        request_id: generate_request_id(),
        name,
        full_name,
        class_name,
        leading_source,
        trailing_source,
        meta,
    }
}

/// Statically resolves `require(...)` calls in `source` to `ModuleScript` referents in `dom`.
fn find_required_modules(dom: &WeakDom, script_ref: Ref, source: &str) -> Vec<Ref> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    seen.insert(script_ref);

    let mut search_from = 0;
    while let Some(rel) = source[search_from..].find("require") {
        let start = search_from + rel;
        search_from = start + "require".len();
        // Ensure word boundary before `require`.
        if start > 0 {
            let prev = source.as_bytes()[start - 1];
            if prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'.' || prev == b':' {
                continue;
            }
        }
        let rest = source[search_from..].trim_start();
        let target = if let Some(inner) = rest.strip_prefix('(') {
            let Some(end_paren) = find_matching_paren(inner) else {
                continue;
            };
            let expr = inner[..end_paren].trim();
            resolve_module_expr(dom, script_ref, expr)
        } else if rest.starts_with('"') || rest.starts_with('\'') {
            let quote = rest.as_bytes()[0];
            let mut end = None;
            let bytes = rest.as_bytes();
            let mut i = 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    end = Some(i);
                    break;
                }
                i += 1;
            }
            let Some(end) = end else {
                continue;
            };
            super::autocomplete::resolve_string_require_ref(dom, script_ref, &rest[1..end])
        } else {
            continue;
        };
        if let Some(target) = target {
            if seen.insert(target) {
                if let Some(inst) = dom.get_by_ref(target) {
                    if inst.class.as_str() == "ModuleScript"
                        && !matches!(inst.name.as_str(), ".config" | ".config.luau" | ".luaurc")
                    {
                        out.push(target);
                        if out.len() >= DEFAULT_REQUIRED_FILES {
                            break;
                        }
                    }
                }
            }
        }
    }
    out
}

fn find_matching_paren(s: &str) -> Option<usize> {
    let mut depth = 1i32;
    let mut in_quote: Option<u8> = None;
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            in_quote = Some(b);
        } else if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn resolve_module_expr(dom: &WeakDom, script_ref: Ref, expr: &str) -> Option<Ref> {
    let mut cur = expr.trim();
    if let Some(path) = unquote_first_arg(cur) {
        return super::autocomplete::resolve_string_require_ref(dom, script_ref, path);
    }
    let mut current_ref = if cur.starts_with("script") {
        cur = &cur["script".len()..];
        script_ref
    } else if cur.starts_with("game") {
        cur = &cur["game".len()..];
        dom.root_ref()
    } else if cur.starts_with("workspace") {
        cur = &cur["workspace".len()..];
        find_child_by_class_or_name(dom, dom.root_ref(), "Workspace")?
    } else {
        return None;
    };

    loop {
        cur = cur.trim_start();
        if cur.is_empty() {
            return Some(current_ref);
        }
        if let Some(rest) = cur.strip_prefix('.') {
            let ident_len = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            if ident_len == 0 {
                return None;
            }
            let name = &rest[..ident_len];
            cur = &rest[ident_len..];
            if name == "Parent" {
                let inst = dom.get_by_ref(current_ref)?;
                current_ref = inst.parent();
            } else {
                current_ref = find_child_by_class_or_name(dom, current_ref, name)?;
            }
        } else if let Some(rest) = cur.strip_prefix(':') {
            let method_len = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            let method = &rest[..method_len];
            let after_method = rest[method_len..].trim_start();
            let after_open = after_method.strip_prefix('(')?;
            let close = find_matching_paren(after_open)?;
            let arg = after_open[..close].trim();
            cur = &after_open[close + 1..];
            let name = unquote_first_arg(arg)?;
            match method {
                "GetService" | "WaitForChild" | "FindFirstChild" => {
                    current_ref = find_child_by_class_or_name(dom, current_ref, name)?;
                }
                _ => return None,
            }
        } else {
            return None;
        }
    }
}

fn unquote_first_arg(arg: &str) -> Option<&str> {
    let first = arg.split(',').next()?.trim();
    if first.len() >= 2
        && ((first.starts_with('"') && first.ends_with('"'))
            || (first.starts_with('\'') && first.ends_with('\'')))
    {
        Some(&first[1..first.len() - 1])
    } else {
        None
    }
}

fn find_child_by_class_or_name(dom: &WeakDom, parent: Ref, target: &str) -> Option<Ref> {
    let p = dom.get_by_ref(parent)?;
    // Prefer exact name match first, then class match (for GetService).
    for &c in p.children() {
        if let Some(inst) = dom.get_by_ref(c) {
            if inst.name == target {
                return Some(c);
            }
        }
    }
    for &c in p.children() {
        if let Some(inst) = dom.get_by_ref(c) {
            if inst.class.as_str() == target {
                return Some(c);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Typing-through completion cache (prefix/suffix skip tracking)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct CompletionCache {
    pub request_id: String,
    pub full_text: String,
    pub prefix_skip: usize,
    pub suffix_skip: usize,
    /// Byte offset in the document where `effective()` should be rendered/inserted.
    pub anchor_byte: usize,
    /// Additional chunks streamed via `CodeAssistNotification` (`SequenceNumber > 0`)
    /// held ready to show immediately after the user accepts the current suggestion.
    pub streaming_tail: String,
}

impl CompletionCache {
    pub fn new(request_id: String, text: String, anchor_byte: usize) -> Self {
        Self {
            request_id,
            full_text: text,
            prefix_skip: 0,
            suffix_skip: 0,
            anchor_byte,
            streaming_tail: String::new(),
        }
    }

    pub fn effective(&self) -> &str {
        let len = self.full_text.len();
        let start = self.prefix_skip.min(len);
        let end = len.saturating_sub(self.suffix_skip).max(start);
        if self.full_text.is_char_boundary(start) && self.full_text.is_char_boundary(end) {
            &self.full_text[start..end]
        } else {
            ""
        }
    }

    /// Updates cache when `inserted` text is typed at `insert_at_byte`.
    /// Returns `true` if the cache remains valid (user typed a prefix or auto-closed a suffix).
    pub fn update_by_inserting(&mut self, insert_at_byte: usize, inserted: &str) -> bool {
        if inserted.is_empty() {
            return true;
        }
        if insert_at_byte != self.anchor_byte {
            return false;
        }
        let eff = self.effective();
        if eff.len() < inserted.len() {
            return false;
        }
        if eff.starts_with(inserted) {
            self.prefix_skip += inserted.len();
            self.anchor_byte += inserted.len();
            true
        } else if eff.ends_with(inserted) {
            self.suffix_skip += inserted.len();
            true
        } else {
            false
        }
    }

    /// Updates cache when `removed` text is deleted ending at `self.anchor_byte` (backspace).
    pub fn update_by_removing(&mut self, remove_start_byte: usize, removed: &str) -> bool {
        if removed.is_empty() {
            return true;
        }
        if remove_start_byte + removed.len() == self.anchor_byte
            && self.prefix_skip >= removed.len()
        {
            let prev_start = self.prefix_skip - removed.len();
            if self.full_text.is_char_boundary(prev_start)
                && &self.full_text[prev_start..self.prefix_skip] == removed
            {
                self.prefix_skip = prev_start;
                self.anchor_byte = remove_start_byte;
                return true;
            }
        }
        false
    }
}

/// Computes a simple single-span `(byte_start, removed, inserted)` edit between `before` and `after`.
pub fn single_span_diff<'a>(before: &'a str, after: &'a str) -> Option<(usize, &'a str, &'a str)> {
    if before == after {
        return None;
    }
    let prefix = before
        .bytes()
        .zip(after.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let mut start = prefix;
    while start > 0 && (!before.is_char_boundary(start) || !after.is_char_boundary(start)) {
        start -= 1;
    }
    let rem_b = &before[start..];
    let rem_a = &after[start..];
    let suffix = rem_b
        .bytes()
        .rev()
        .zip(rem_a.bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let mut b_end = before.len() - suffix;
    let mut a_end = after.len() - suffix;
    while b_end < before.len() && !before.is_char_boundary(b_end) {
        b_end += 1;
        a_end += 1;
    }
    if b_end < start || a_end < start {
        return None;
    }
    Some((start, &before[start..b_end], &after[start..a_end]))
}

// ---------------------------------------------------------------------------
// Per-script-buffer Code Assist state
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct PendingDebounce {
    pub fire_at: Instant,
    pub reason: TriggerReason,
    pub ctx_type: LangContextType,
    pub cursor_byte: usize,
    pub text_len: usize,
}

#[derive(Clone, Debug)]
pub struct InFlightRequest {
    pub request_id: String,
    pub anchor_byte: usize,
    pub started_at: Instant,
    pub manual: bool,
    pub got_stream_first: bool,
    pub text_snapshot_len: usize,
}

#[derive(Default)]
pub struct BufferState {
    pub cache: Option<CompletionCache>,
    pub debounce: Option<PendingDebounce>,
    pub in_flight: Option<InFlightRequest>,
    pub last_status_msg: Option<(String, Instant)>,
    pub tooltip_rect: Option<Rect>,
    pub last_text: Option<String>,
    pub last_cursor_byte: Option<usize>,
}

impl BufferState {
    pub fn has_ghost_text(&self) -> bool {
        self.cache
            .as_ref()
            .is_some_and(|c| !c.effective().is_empty())
    }

    pub fn effective_ghost(&self) -> Option<&str> {
        self.cache
            .as_ref()
            .map(CompletionCache::effective)
            .filter(|s| !s.is_empty())
    }

    pub fn clear_all(&mut self) {
        self.cache = None;
        self.debounce = None;
        self.in_flight = None;
        self.tooltip_rect = None;
    }

    pub fn clear_ghost_only(&mut self) {
        self.cache = None;
        self.tooltip_rect = None;
    }

    pub fn needs_repaint(&self) -> bool {
        self.debounce.is_some() || self.in_flight.is_some()
    }
}

// ---------------------------------------------------------------------------
// Background worker (shared across all open script tabs on `ScriptTabs`)
// ---------------------------------------------------------------------------

enum WorkerCmd {
    Request {
        script_ref: Ref,
        req: CodeCompletionRequest,
    },
    Shutdown,
}

enum WorkerEvt {
    StreamConnected(bool),
    StreamPacket {
        packet: CodeAssistStreamPacket,
    },
    HttpDone {
        script_ref: Ref,
        request_id: String,
        outcome: Result<CodeAssistHttpOutcome, String>,
    },
}

struct WorkerHandle {
    account_id: u64,
    tx: Sender<WorkerCmd>,
    rx: Receiver<WorkerEvt>,
}

#[derive(Default)]
pub struct CodeAssistManager {
    worker: Option<WorkerHandle>,
    pub stream_connected: bool,
    last_sent_at: Option<Instant>,
    /// Tracks which script_ref owns each active request_id so SignalR packets route accurately.
    request_owners: HashMap<String, Ref>,
}

impl CodeAssistManager {
    /// Ensures the background worker matches the current signed-in account and settings.
    pub fn ensure_worker(
        &mut self,
        account_id: Option<u64>,
        shared_client: Option<rustudio_core::assets::SharedClient>,
        enabled: bool,
        ctx: &egui::Context,
    ) {
        if !enabled {
            self.stop_worker();
            return;
        }
        match (account_id, self.worker.as_ref().map(|w| w.account_id)) {
            (None, Some(_)) => self.stop_worker(),
            (Some(id), Some(cur)) if cur != id => {
                self.stop_worker();
                self.start_worker(id, shared_client, ctx.clone());
            }
            (Some(id), None) => {
                self.start_worker(id, shared_client, ctx.clone());
            }
            _ => {}
        }
    }

    pub fn stop_worker(&mut self) {
        if let Some(w) = self.worker.take() {
            let _ = w.tx.send(WorkerCmd::Shutdown);
        }
        self.stream_connected = false;
        self.request_owners.clear();
    }

    fn start_worker(
        &mut self,
        account_id: u64,
        shared_client: Option<rustudio_core::assets::SharedClient>,
        ctx: egui::Context,
    ) {
        let Some(shared) = shared_client else {
            return;
        };
        let Ok(client) = crate::account::client_snapshot(&shared) else {
            return;
        };
        let session = client.session;
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (evt_tx, evt_rx) = mpsc::channel::<WorkerEvt>();
        self.worker = Some(WorkerHandle {
            account_id,
            tx: cmd_tx,
            rx: evt_rx,
        });
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = std::thread::Builder::new()
                .name("rustudio-code-assist".into())
                .spawn(move || run_native_worker(session, cmd_rx, evt_tx, ctx));
        }
        #[cfg(target_arch = "wasm32")]
        {
            wasm_bindgen_futures::spawn_local(run_web_worker(session, cmd_rx, evt_tx, ctx));
        }
    }

    pub fn is_signed_in(&self) -> bool {
        self.worker.is_some()
    }

    /// Sends a request if the 300ms rate limit allows (manual requests bypass cooldown).
    pub fn send_request(
        &mut self,
        script_ref: Ref,
        req: CodeCompletionRequest,
        manual: bool,
    ) -> bool {
        let Some(w) = &self.worker else {
            return false;
        };
        if !manual {
            if let Some(prev) = self.last_sent_at {
                if prev.elapsed() < Duration::from_millis(RATE_LIMIT_MS) {
                    return false;
                }
            }
        }
        self.last_sent_at = Some(Instant::now());
        // Bound the request owner map so it never grows unbounded.
        if self.request_owners.len() > 64 {
            self.request_owners.clear();
        }
        self.request_owners
            .insert(req.request_id.clone(), script_ref);
        w.tx.send(WorkerCmd::Request { script_ref, req }).is_ok()
    }

    /// Like [`Self::poll_events`], for a manager that serves a single text
    /// field with no script behind it (the Command Bar).
    pub fn poll_single(&mut self, text: &str, state: &mut BufferState) -> Vec<String> {
        let mut logs = Vec::new();
        let Some(w) = &self.worker else {
            return logs;
        };
        while let Ok(ev) = w.rx.try_recv() {
            match ev {
                WorkerEvt::StreamConnected(ok) => self.stream_connected = ok,
                WorkerEvt::StreamPacket { packet } => {
                    if self.request_owners.contains_key(&packet.request_id) {
                        apply_stream_packet(state, text, packet);
                    }
                }
                WorkerEvt::HttpDone { request_id, outcome, .. } => {
                    if let Some(msg) = apply_http_outcome(state, text, &request_id, outcome) {
                        logs.push(msg);
                    }
                }
            }
        }
        logs
    }

    /// Drains worker events and updates matching script buffers. Returns any user-facing output error messages.
    pub fn poll_events(&mut self, bufs: &mut HashMap<Ref, super::ScriptBuf>) -> Vec<String> {
        let mut logs = Vec::new();
        let Some(w) = &self.worker else {
            return logs;
        };
        let mut drained = Vec::new();
        while let Ok(ev) = w.rx.try_recv() {
            drained.push(ev);
        }
        for ev in drained {
            match ev {
                WorkerEvt::StreamConnected(ok) => {
                    self.stream_connected = ok;
                }
                WorkerEvt::StreamPacket { packet } => {
                    let Some(&script_ref) = self.request_owners.get(&packet.request_id) else {
                        continue;
                    };
                    let Some(buf) = bufs.get_mut(&script_ref) else {
                        continue;
                    };
                    apply_stream_packet(&mut buf.code_assist, &buf.text, packet);
                }
                WorkerEvt::HttpDone {
                    script_ref,
                    request_id,
                    outcome,
                } => {
                    if let Some(buf) = bufs.get_mut(&script_ref) {
                        if let Some(msg) =
                            apply_http_outcome(&mut buf.code_assist, &buf.text, &request_id, outcome)
                        {
                            logs.push(msg);
                        }
                    }
                }
            }
        }
        logs
    }
}

fn apply_stream_packet(state: &mut BufferState, current_text: &str, pkt: CodeAssistStreamPacket) {
    let Some(inflight) = state.in_flight.as_mut() else {
        // Also allow appending streaming tail into an already-displayed cache for the same request_id!
        if let Some(cache) = state.cache.as_mut() {
            if cache.request_id == pkt.request_id && !pkt.is_final && !pkt.text.is_empty() {
                cache.streaming_tail.push_str(&pkt.text);
            }
        }
        return;
    };
    if inflight.request_id != pkt.request_id {
        return;
    }
    if current_text.len() != inflight.text_snapshot_len {
        return;
    }
    if pkt.is_final {
        return;
    }
    if pkt.is_first {
        if !pkt.text.is_empty() {
            inflight.got_stream_first = true;
            state.cache = Some(CompletionCache::new(
                pkt.request_id,
                pkt.text,
                inflight.anchor_byte,
            ));
        }
    } else if !pkt.text.is_empty() {
        if let Some(cache) = state.cache.as_mut() {
            if cache.request_id == pkt.request_id {
                cache.streaming_tail.push_str(&pkt.text);
            }
        }
    }
}

fn apply_http_outcome(
    state: &mut BufferState,
    current_text: &str,
    request_id: &str,
    outcome: Result<CodeAssistHttpOutcome, String>,
) -> Option<String> {
    let inflight = state.in_flight.as_ref()?;
    if inflight.request_id != request_id {
        return None;
    }
    let inflight = state.in_flight.take().unwrap();
    if current_text.len() != inflight.text_snapshot_len {
        return None;
    }

    match outcome {
        Ok(http) => match http.status {
            CodeAssistStatus::Ok => {
                let text = http
                    .result
                    .as_ref()
                    .and_then(|r| r.first_text())
                    .unwrap_or("");
                if text.is_empty() {
                    if !inflight.got_stream_first && inflight.manual {
                        state.last_status_msg = Some(("No suggestion available".into(), Instant::now()));
                    }
                    return None;
                }
                if inflight.got_stream_first {
                    // SignalR already showed chunk 0. If SignalR dropped chunk 1+, backfill
                    // `streaming_tail` from the complete HTTP response so Tab continuation works!
                    if let Some(cache) = state.cache.as_mut() {
                        if cache.request_id == request_id && cache.streaming_tail.is_empty() {
                            if let Some(rest) = text.strip_prefix(&cache.full_text) {
                                if !rest.is_empty() {
                                    cache.streaming_tail = rest.to_string();
                                }
                            }
                        }
                    }
                } else {
                    state.cache = Some(CompletionCache::new(
                        request_id.to_string(),
                        text.to_string(),
                        inflight.anchor_byte,
                    ));
                }
                None
            }
            CodeAssistStatus::NoContent => {
                if inflight.manual {
                    state.last_status_msg = Some((
                        "Code Assist needs more context for a suggestion".into(),
                        Instant::now(),
                    ));
                }
                None
            }
            CodeAssistStatus::Filtered => {
                if inflight.manual {
                    state.last_status_msg = Some(("Suggestion filtered".into(), Instant::now()));
                    return Some("Code Assist: suggestion filtered by Roblox safety filter.".into());
                }
                None
            }
            CodeAssistStatus::UsageExceeded => {
                if inflight.manual {
                    state.last_status_msg = Some(("Usage limit reached".into(), Instant::now()));
                    return Some("Code Assist: usage limit reached (HTTP 402).".into());
                }
                None
            }
            CodeAssistStatus::TooManyRequests => {
                if inflight.manual {
                    state.last_status_msg = Some(("Too many requests".into(), Instant::now()));
                    return Some("Code Assist: too many requests (HTTP 429).".into());
                }
                None
            }
            CodeAssistStatus::HttpError(code) => {
                if inflight.manual {
                    state.last_status_msg = Some((format!("HTTP {code}"), Instant::now()));
                    return Some(format!("Code Assist request failed (HTTP {code})."));
                }
                None
            }
        },
        Err(err) => {
            if inflight.manual {
                state.last_status_msg = Some(("Request failed".into(), Instant::now()));
                return Some(format!("Code Assist error: {err}"));
            }
            None
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_native_worker(
    session: rustudio_account::Session,
    cmd_rx: Receiver<WorkerCmd>,
    evt_tx: Sender<WorkerEvt>,
    ctx: egui::Context,
) {
    use rustudio_account::assistant::RealtimeConnection;

    let session = Arc::new(session);
    let mut rt: Option<RealtimeConnection> = None;
    let mut last_connect_attempt: Option<Instant> = None;
    let mut last_keepalive = Instant::now();
    let mut seq_buffers: HashMap<String, CodeAssistSequenceBuffer> = HashMap::new();

    let send_evt = |evt: WorkerEvt| {
        let _ = evt_tx.send(evt);
        ctx.request_repaint();
    };

    // Connect SignalR lazily once the first request is issued, or right away?
    // Connect right away when a script editor is open so chunk 0 streaming works on the first keystroke!
    loop {
        if rt.is_none() {
            let should_try = last_connect_attempt
                .map(|t| t.elapsed() >= Duration::from_secs(10))
                .unwrap_or(true);
            if should_try {
                last_connect_attempt = Some(Instant::now());
                match RealtimeConnection::connect(&session) {
                    Ok(mut conn) => {
                        conn.set_read_timeout(Some(Duration::from_millis(50)));
                        rt = Some(conn);
                        last_keepalive = Instant::now();
                    }
                    Err(_) => {
                        send_evt(WorkerEvt::StreamConnected(false));
                    }
                }
            }
        }

        // Drain commands from UI thread.
        loop {
            match cmd_rx.try_recv() {
                Ok(WorkerCmd::Shutdown) => {
                    if let Some(mut c) = rt {
                        c.close();
                    }
                    return;
                }
                Ok(WorkerCmd::Request { script_ref, req }) => {
                    if seq_buffers.len() > 32 {
                        seq_buffers.clear();
                    }
                    seq_buffers.insert(req.request_id.clone(), CodeAssistSequenceBuffer::new());
                    let sess = Arc::clone(&session);
                    let tx = evt_tx.clone();
                    let c = ctx.clone();
                    let req_id = req.request_id.clone();
                    let _ = std::thread::Builder::new()
                        .name("rustudio-ca-http".into())
                        .spawn(move || {
                            let res = rustudio_account::code_assist::send_code_completion(&sess, &req)
                                .map_err(|e| e.0);
                            let _ = tx.send(WorkerEvt::HttpDone {
                                script_ref,
                                request_id: req_id,
                                outcome: res,
                            });
                            c.request_repaint();
                        });
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if let Some(mut c) = rt {
                        c.close();
                    }
                    return;
                }
            }
        }

        // Poll SignalR for `CodeAssistNotification` chunks.
        if let Some(conn) = rt.as_mut() {
            let was_sub = conn.is_subscribed();
            match conn.poll_code_assist_events() {
                Ok(events) => {
                    if !was_sub && conn.is_subscribed() {
                        send_evt(WorkerEvt::StreamConnected(true));
                    }
                    for ev in events {
                        let req_id = ev.request_id.clone();
                        if let Some(buf) = seq_buffers.get_mut(&req_id) {
                            for pkt in buf.push(ev) {
                                let is_final = pkt.is_final;
                                send_evt(WorkerEvt::StreamPacket { packet: pkt });
                                if is_final {
                                    seq_buffers.remove(&req_id);
                                    break;
                                }
                            }
                        }
                    }
                    if last_keepalive.elapsed() >= Duration::from_secs(15) {
                        last_keepalive = Instant::now();
                        if conn.keepalive().is_err() {
                            rt = None;
                            send_evt(WorkerEvt::StreamConnected(false));
                        }
                    }
                }
                Err(_) => {
                    rt = None;
                    send_evt(WorkerEvt::StreamConnected(false));
                }
            }
        } else {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[cfg(target_arch = "wasm32")]
async fn run_web_worker(
    session: rustudio_account::Session,
    cmd_rx: Receiver<WorkerCmd>,
    evt_tx: Sender<WorkerEvt>,
    ctx: egui::Context,
) {
    let session = std::rc::Rc::new(session);
    loop {
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                WorkerCmd::Shutdown => return,
                WorkerCmd::Request { script_ref, req } => {
                    let sess = std::rc::Rc::clone(&session);
                    let tx = evt_tx.clone();
                    let c = ctx.clone();
                    let req_id = req.request_id.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        let res = rustudio_account::code_assist::send_code_completion_async(&sess, &req)
                            .await
                            .map_err(|e| e.0);
                        let _ = tx.send(WorkerEvt::HttpDone {
                            script_ref,
                            request_id: req_id,
                            outcome: res,
                        });
                        c.request_repaint();
                    });
                }
            }
        }
        rustudio_account::web::web_http::sleep_ms(50).await;
    }
}

// ---------------------------------------------------------------------------
// Keyboard handling (`Alt+\` invoke, `Tab` accept, `Esc` dismiss)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAction {
    None,
    ManualInvoke,
    Accepted,
    Dismissed,
}

/// Handles Code Assist keyboard shortcuts BEFORE `TextEdit` processes events.
/// Call AFTER `autocomplete::handle_keys` so standard autocomplete takes Tab priority
/// when open, matching Roblox Studio's behavior.
pub fn handle_keys(
    ctx: &egui::Context,
    editor_id: egui::Id,
    text: &mut String,
    state: &mut BufferState,
    cfg: &Cfg,
    autocomplete_open: bool,
    snippet_active: bool,
) -> KeyAction {
    if !cfg.enabled {
        state.clear_all();
        return KeyAction::None;
    }

    // `Alt+\` manual invoke shortcut (matching Roblox Studio).
    let invoke_pressed = ctx.input_mut(|i| {
        let mut hit = false;
        i.events.retain(|ev| {
            if !hit {
                if let Event::Key {
                    key: Key::Backslash,
                    pressed: true,
                    modifiers,
                    ..
                } = ev
                {
                    if modifiers.alt && !modifiers.ctrl && !modifiers.command {
                        hit = true;
                        return false;
                    }
                }
            }
            true
        });
        if hit {
            // Also strip any stray Text("\\") generated by Alt+\ on some X11/Wayland layouts.
            i.events.retain(|ev| !matches!(ev, Event::Text(s) if s == "\\"));
        }
        hit
    });
    if invoke_pressed {
        return KeyAction::ManualInvoke;
    }

    // `Tab` to accept ghost text (only when autocomplete popup is closed & no snippet tabstop active).
    if !autocomplete_open && !snippet_active && state.has_ghost_text() {
        let tab_pressed = ctx.input_mut(|i| {
            let mut hit = false;
            i.events.retain(|ev| {
                if !hit {
                    if let Event::Key {
                        key: Key::Tab,
                        pressed: true,
                        modifiers:
                            Modifiers {
                                shift: false,
                                ctrl: false,
                                alt: false,
                                command: false,
                                ..
                            },
                        ..
                    } = ev
                    {
                        hit = true;
                        return false;
                    }
                }
                true
            });
            hit
        });
        if tab_pressed && commit_ghost_text(ctx, editor_id, text, state) {
            return KeyAction::Accepted;
        }
    }

    // `Escape` to dismiss ghost text / cancel in-flight request (when autocomplete is not open).
    if !autocomplete_open && (state.has_ghost_text() || state.in_flight.is_some()) {
        let esc_pressed = ctx.input_mut(|i| {
            let mut hit = false;
            i.events.retain(|ev| {
                if !hit {
                    if let Event::Key {
                        key: Key::Escape,
                        pressed: true,
                        ..
                    } = ev
                    {
                        hit = true;
                        return false;
                    }
                }
                true
            });
            hit
        });
        if esc_pressed {
            state.clear_all();
            return KeyAction::Dismissed;
        }
    }

    KeyAction::None
}

/// Inserts the active ghost text at the cursor, updates undo stack & cursor position,
/// and immediately promotes any buffered `streaming_tail` for zero-latency continuation!
pub fn commit_ghost_text(
    ctx: &egui::Context,
    editor_id: egui::Id,
    text: &mut String,
    state: &mut BufferState,
) -> bool {
    let Some(cache) = state.cache.take() else {
        return false;
    };
    let ins = cache.effective().to_string();
    if ins.is_empty() {
        return false;
    }

    let mut st = egui::TextEdit::load_state(ctx, editor_id).unwrap_or_default();
    let cursor_byte = st
        .cursor
        .char_range()
        .map(|cr| char_to_byte(text, cr.primary.index.0))
        .unwrap_or_else(|| cache.anchor_byte.min(text.len()));
    let insert_at = clamp_char_boundary(text, cursor_byte);

    let snapshot = text.clone();
    edit_ops::push_undo(&mut st, &snapshot, insert_at, insert_at);

    text.insert_str(insert_at, &ins);
    let new_byte = insert_at + ins.len();
    let new_char = text[..new_byte].chars().count();
    st.cursor
        .set_char_range(Some(CCursorRange::one(CCursor::new(new_char))));
    st.store(ctx, editor_id);
    ctx.memory_mut(|m| m.request_focus(editor_id));
    state.tooltip_rect = None;
    state.last_text = Some(text.clone());
    state.last_cursor_byte = Some(new_byte);

    // Promote buffered SignalR streaming continuation (`SequenceNumber > 0`) immediately!
    if !cache.streaming_tail.is_empty() {
        state.cache = Some(CompletionCache::new(
            cache.request_id,
            cache.streaming_tail,
            new_byte,
        ));
    }

    ctx.request_repaint();
    true
}

// ---------------------------------------------------------------------------
// Ghost text + pending indicator + floating action tooltip rendering
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TooltipAction {
    None,
    Accept,
    Dismiss,
}

/// Paints inline AI ghost text (single-line or multi-line) and optional pending animation,
/// plus the floating Studio-style `[Tab] Accept / [Esc] Dismiss` action tooltip.
#[allow(clippy::too_many_arguments)]
pub fn paint_ghost_and_tooltip(
    ctx: &egui::Context,
    painter: &egui::Painter,
    clip_rect: Rect,
    editor_id: egui::Id,
    text: &str,
    cursor_byte: usize,
    caret_rect: Rect,
    galley_pos: Pos2,
    row_h: f32,
    font: &FontId,
    editor_bg: Color32,
    ghost_color: Color32,
    autocomplete_open: bool,
    state: &mut BufferState,
) -> TooltipAction {
    let clipped = painter.with_clip_rect(clip_rect);

    // Subtle pending animation dots when manually invoked (or waiting > 350ms).
    if !state.has_ghost_text() {
        state.tooltip_rect = None;
        if let Some(inflight) = &state.in_flight {
            let elapsed = inflight.started_at.elapsed().as_secs_f32();
            if inflight.manual || elapsed > 0.35 {
                let phase = ((elapsed * 3.0) as usize) % 3;
                let dots = match phase {
                    0 => " •",
                    1 => " ••",
                    _ => " •••",
                };
                clipped.text(
                    caret_rect.left_top(),
                    egui::Align2::LEFT_TOP,
                    dots,
                    font.clone(),
                    ghost_color.gamma_multiply(0.75),
                );
                ctx.request_repaint_after(Duration::from_millis(120));
            }
        }
        return TooltipAction::None;
    }

    let Some(ghost) = state.effective_ghost() else {
        state.tooltip_rect = None;
        return TooltipAction::None;
    };

    let ghost_fg = ghost_color.gamma_multiply(0.88);
    let inline = is_inline_request(text, cursor_byte);

    let mut lines_iter = ghost.split('\n');
    let first_line = lines_iter.next().unwrap_or("");
    let rest_lines: Vec<&str> = lines_iter.collect();

    // 1. First line rendered directly at the caret.
    if !first_line.is_empty() {
        let first_galley = ctx.fonts_mut(|f| {
            f.layout_no_wrap(first_line.to_string(), font.clone(), ghost_fg)
        });
        let first_rect = Rect::from_min_size(caret_rect.left_top(), first_galley.size());
        if inline {
            // Mid-line completion: draw a crisp subtle backdrop so it never garbles trailing text.
            let pill = first_rect.expand2(Vec2::new(3.0, 0.5));
            clipped.rect_filled(pill, 3.0, lift_color(editor_bg, 10));
            clipped.rect_stroke(
                pill,
                3.0,
                Stroke::new(0.8, theme::divider()),
                egui::StrokeKind::Inside,
            );
        }
        clipped.galley(caret_rect.left_top(), first_galley, ghost_fg);
    }

    // 2. Subsequent lines of a multi-line suggestion rendered in a clean preview block
    // directly beneath the cursor line, aligned with the editor's left code margin (`galley_pos.x`).
    let mut preview_bottom = caret_rect.bottom();
    if !rest_lines.is_empty() {
        let max_preview_lines = 14usize;
        let truncated = rest_lines.len() > max_preview_lines;
        let shown: Vec<&str> = rest_lines.iter().take(max_preview_lines).copied().collect();
        let mut block_text = shown.join("\n");
        if truncated {
            block_text.push_str(&format!(
                "\n... (+{} more lines)",
                rest_lines.len() - max_preview_lines
            ));
        }

        let block_galley = ctx.fonts_mut(|f| {
            let mut job = egui::text::LayoutJob::default();
            job.append(
                &block_text,
                0.0,
                egui::TextFormat {
                    font_id: font.clone(),
                    color: ghost_fg,
                    italics: true,
                    ..Default::default()
                },
            );
            f.layout_job(job)
        });

        let block_top = caret_rect.top() + row_h;
        let block_origin = Pos2::new(galley_pos.x, block_top);
        let box_w = block_galley
            .size()
            .x
            .max(120.0)
            .min((clip_rect.right() - block_origin.x - 8.0).max(80.0));
        let box_h = block_galley.size().y;
        let card_rect = Rect::from_min_size(block_origin, Vec2::new(box_w + 12.0, box_h + 6.0));
        let card_rect_vis = card_rect.intersect(clip_rect);
        if card_rect_vis.height() > 2.0 {
            let card_bg = lift_color(editor_bg, 8);
            clipped.rect_filled(card_rect, 4.0, card_bg.gamma_multiply(0.97));
            clipped.rect_stroke(
                card_rect,
                4.0,
                Stroke::new(1.0, theme::divider()),
                egui::StrokeKind::Inside,
            );
            // Left accent stripe so multi-line AI preview stands out crisply from real code.
            let stripe = Rect::from_min_max(
                card_rect.min,
                Pos2::new(card_rect.min.x + 2.5, card_rect.max.y),
            );
            clipped.rect_filled(stripe, 1.5, theme::select().gamma_multiply(0.75));
            clipped.galley(Pos2::new(block_origin.x + 6.0, block_origin.y + 3.0), block_galley, ghost_fg);
            preview_bottom = card_rect.bottom();
        }
    }

    // 3. Floating Studio-style action tooltip (`[Tab] Accept  ·  [Esc] Dismiss`).
    // Hidden while the standard autocomplete popup is visible so the two overlays never collide.
    if autocomplete_open {
        state.tooltip_rect = None;
        return TooltipAction::None;
    }

    let mut action = TooltipAction::None;
    let tooltip_y = if caret_rect.top() - 28.0 >= clip_rect.top() + 4.0 {
        caret_rect.top() - 26.0
    } else {
        (preview_bottom + 4.0).min(clip_rect.bottom() - 24.0)
    };
    let tooltip_x = caret_rect
        .left()
        .clamp(clip_rect.left() + 4.0, (clip_rect.right() - 170.0).max(clip_rect.left() + 4.0));

    let area_resp = egui::Area::new(egui::Id::new(("code_assist_tooltip", editor_id)))
        .order(egui::Order::Foreground)
        .fixed_pos(Pos2::new(tooltip_x, tooltip_y))
        .interactable(true)
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(theme::panel_dark().gamma_multiply(0.96))
                .stroke(Stroke::new(1.0, theme::divider()))
                .corner_radius(4.0)
                .inner_margin(egui::Margin::symmetric(6, 2))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if tooltip_key_button(ui, "Tab", "Accept") {
                            action = TooltipAction::Accept;
                        }
                        ui.label(
                            egui::RichText::new("·")
                                .size(10.5)
                                .color(theme::text_dim()),
                        );
                        if tooltip_key_button(ui, "Esc", "Dismiss") {
                            action = TooltipAction::Dismiss;
                        }
                    });
                });
        });
    state.tooltip_rect = Some(area_resp.response.rect);
    action
}

fn tooltip_key_button(ui: &mut egui::Ui, key_label: &str, verb: &str) -> bool {
    let key_font = FontId::monospace(10.0);
    let verb_font = FontId::proportional(10.5);
    let kw = ui.fonts_mut(|f| {
        f.layout_no_wrap(key_label.into(), key_font.clone(), theme::text())
            .size()
            .x
    });
    let vw = ui.fonts_mut(|f| {
        f.layout_no_wrap(verb.into(), verb_font.clone(), theme::text_dim())
            .size()
            .x
    });
    let total_w = kw + 10.0 + 4.0 + vw + 4.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(total_w, 17.0), Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, 3.0, theme::select().gamma_multiply(0.22));
    }
    let badge = Rect::from_min_size(
        Pos2::new(rect.min.x + 1.0, rect.min.y + 1.0),
        Vec2::new(kw + 8.0, rect.height() - 2.0),
    );
    ui.painter()
        .rect_filled(badge, 2.5, theme::panel().gamma_multiply(0.95));
    ui.painter().rect_stroke(
        badge,
        2.5,
        Stroke::new(0.7, theme::divider()),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        badge.center(),
        egui::Align2::CENTER_CENTER,
        key_label,
        key_font,
        theme::text(),
    );
    ui.painter().text(
        Pos2::new(badge.right() + 4.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        verb,
        verb_font,
        if resp.hovered() {
            theme::text()
        } else {
            theme::text_dim()
        },
    );
    resp.clicked()
}

fn lift_color(c: Color32, delta: u8) -> Color32 {
    let is_light = (c.r() as u16 + c.g() as u16 + c.b() as u16) > 384;
    if is_light {
        Color32::from_rgba_unmultiplied(
            c.r().saturating_sub(delta),
            c.g().saturating_sub(delta),
            c.b().saturating_sub(delta),
            c.a(),
        )
    } else {
        Color32::from_rgba_unmultiplied(
            c.r().saturating_add(delta),
            c.g().saturating_add(delta),
            c.b().saturating_add(delta),
            c.a(),
        )
    }
}

fn clamp_char_boundary(s: &str, byte: usize) -> usize {
    let mut b = byte.min(s.len());
    while b > 0 && !s.is_char_boundary(b) {
        b -= 1;
    }
    b
}

fn char_to_byte(s: &str, ch: usize) -> usize {
    s.char_indices().nth(ch).map_or(s.len(), |(idx, _)| idx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_classification_matches_studio_wire_names() {
        assert_eq!(
            classify_lang_context("-- hello world", 14).as_wire_str(),
            "Comment"
        );
        assert_eq!(
            classify_lang_context("-- greet player\n", 16).as_wire_str(),
            "AfterComment"
        );
        assert_eq!(
            classify_lang_context("local x =", 9).as_wire_str(),
            "Assigment"
        );
        assert_eq!(
            classify_lang_context("local function foo(", 19).as_wire_str(),
            "FunctionExpr"
        );
        assert_eq!(
            classify_lang_context("if true then\n\t", 14).as_wire_str(),
            "IfElseStatement"
        );
        assert_eq!(
            classify_lang_context("for i = 1, 10 do\n\t", 18).as_wire_str(),
            "ForStatement"
        );
        assert_eq!(
            classify_lang_context("while running do\n\t", 18).as_wire_str(),
            "WhileStatement"
        );
        assert_eq!(
            classify_lang_context("repeat\n\t", 8).as_wire_str(),
            "RepeatStatement"
        );
    }

    #[test]
    fn inline_request_detects_trailing_non_whitespace() {
        assert!(!is_inline_request("local x = 1\n", 11));
        assert!(!is_inline_request("local x = 1   \n", 11));
        assert!(is_inline_request("local x = foo()", 10));
    }

    #[test]
    fn completion_cache_handles_typing_through_and_backspace() {
        let mut c = CompletionCache::new("r1".into(), "print(\"hello\")".into(), 10);
        assert_eq!(c.effective(), "print(\"hello\")");
        assert!(c.update_by_inserting(10, "p"));
        assert_eq!(c.effective(), "rint(\"hello\")");
        assert_eq!(c.anchor_byte, 11);
        assert!(c.update_by_inserting(11, "rint"));
        assert_eq!(c.effective(), "(\"hello\")");
        assert_eq!(c.anchor_byte, 15);
        // Backspace restores previously typed suffix of prefix_skip
        assert!(c.update_by_removing(14, "t"));
        assert_eq!(c.effective(), "t(\"hello\")");
        assert_eq!(c.anchor_byte, 14);
        // Auto-closing paren matching suffix_skip
        assert!(c.update_by_inserting(14, ")"));
        assert_eq!(c.effective(), "t(\"hello\"");
        // Mismatch invalidates cache
        assert!(!c.update_by_inserting(14, "z"));
    }

    #[test]
    fn single_span_diff_extracts_insertion_and_deletion() {
        assert_eq!(single_span_diff("local x", "local xy"), Some((7, "", "y")));
        assert_eq!(single_span_diff("local xy", "local x"), Some((7, "y", "")));
        assert_eq!(
            single_span_diff("print()", "print(1)"),
            Some((6, "", "1"))
        );
    }

    #[test]
    fn build_request_populates_exact_studio_metadata_and_cross_script_context() {
        use rbx_dom_weak::InstanceBuilder;
        use rbx_dom_weak::types::Enum;

        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let sss = dom.insert(root, InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService"));
        let rs = dom.insert(root, InstanceBuilder::new("ReplicatedStorage").with_name("ReplicatedStorage"));

        let util_src = "local MathUtil = {}\nfunction MathUtil.add(a, b)\n\treturn a + b\nend\nreturn MathUtil\n";
        let util_ref = dom.insert(
            rs,
            InstanceBuilder::new("ModuleScript")
                .with_name("MathUtil")
                .with_property("Source", Variant::String(util_src.into())),
        );
        let other_src = "local other = true\n";
        let other_ref = dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("OtherScript")
                .with_property("Source", Variant::String(other_src.into())),
        );
        let main_src = "local MathUtil = require(game:GetService(\"ReplicatedStorage\").MathUtil)\n-- compute sum\n";
        let main_ref = dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("Main")
                .with_property("RunContext", Variant::Enum(Enum::from_u32(1)))
                .with_property("Source", Variant::String(main_src.into())),
        );

        let related = [RelatedTabSnapshot {
            script_ref: other_ref,
            text: other_src,
            cursor_byte: other_src.len(),
            last_edited: Instant::now(),
        }];
        let mut live = HashMap::new();
        live.insert(util_ref, util_src.to_string());

        let ctx_type = classify_lang_context(main_src, main_src.len());
        assert_eq!(ctx_type, LangContextType::AfterComment);

        let req = build_request(&dom, main_ref, main_src, main_src.len(), ctx_type, &related, &live);
        assert_eq!(req.name, "Main");
        assert_eq!(req.full_name, "ServerScriptService.Main");
        assert_eq!(req.class_name, "Script");
        assert_eq!(req.leading_source, main_src);
        assert_eq!(req.trailing_source, "");
        assert_eq!(req.meta.get("parentClassName").map(String::as_str), Some("ServerScriptService"));
        assert_eq!(req.meta.get("runContext").map(String::as_str), Some("Server"));
        assert_eq!(req.meta.get("inline_request").map(String::as_str), Some("false"));
        assert_eq!(req.meta.get("streaming_mode").map(String::as_str), Some("true"));
        assert_eq!(req.meta.get("lang_context_type").map(String::as_str), Some("AfterComment"));
        assert_eq!(req.meta.get("ac_compatible_mode").map(String::as_str), Some("true"));
        assert_eq!(
            req.meta.get("RelatedScript_*_ServerScriptService.OtherScript_*_name").map(String::as_str),
            Some("OtherScript")
        );
        assert_eq!(
            req.meta.get("RelatedScript_*_ServerScriptService.OtherScript_*_leading_source").map(String::as_str),
            Some(other_src)
        );
        assert_eq!(
            req.meta.get("RequiredScript_*_ReplicatedStorage.MathUtil_*_name").map(String::as_str),
            Some("MathUtil")
        );
        assert_eq!(
            req.meta.get("RequiredScript_*_ReplicatedStorage.MathUtil_*_source").map(String::as_str),
            Some(util_src)
        );
    }

    #[test]
    fn find_required_modules_resolves_string_require_aliases() {
        use rbx_dom_weak::InstanceBuilder;

        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let rs = dom.insert(root, InstanceBuilder::new("ReplicatedStorage").with_name("ReplicatedStorage"));
        let pkgs = dom.insert(rs, InstanceBuilder::new("Folder").with_name("Packages"));
        let trove = dom.insert(
            pkgs,
            InstanceBuilder::new("ModuleScript")
                .with_name("Trove")
                .with_property("Source", Variant::String("return {}".into())),
        );
        let sss = dom.insert(root, InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService"));
        dom.insert(
            sss,
            InstanceBuilder::new("ModuleScript")
                .with_name(".config")
                .with_property(
                    "Source",
                    Variant::String("return { luau = { aliases = { pkgs = '@game/ReplicatedStorage/Packages' } } }".into()),
                ),
        );
        let sib = dom.insert(
            sss,
            InstanceBuilder::new("ModuleScript")
                .with_name("Sibling")
                .with_property("Source", Variant::String("return {}".into())),
        );
        let main = dom.insert(sss, InstanceBuilder::new("Script").with_name("Main"));
        let child = dom.insert(
            main,
            InstanceBuilder::new("ModuleScript")
                .with_name("Child")
                .with_property("Source", Variant::String("return {}".into())),
        );

        let src = "\
            local T = require('@game/ReplicatedStorage/Packages/Trove')\n\
            local C = require('@self/Child')\n\
            local S = require './Sibling'\n\
            local P = require('@pkgs/Trove')\n\
            local Cfg = require('./.config')\n";
        let found = find_required_modules(&dom, main, src);
        assert!(found.contains(&trove), "{found:?}");
        assert!(found.contains(&child), "{found:?}");
        assert!(found.contains(&sib), "{found:?}");
        assert_eq!(found.len(), 3, "{found:?}");
    }
}
