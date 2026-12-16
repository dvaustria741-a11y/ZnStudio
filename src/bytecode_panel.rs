//! Dockable Luau Bytecode inspector (`Tab::Bytecode`, Window > Script > Bytecode).
//!
//! Compiles the active (or pinned/selected) Script live using Roblox Studio's
//! Luau compiler configuration (`rustudio_engine::bytecode_dump`) and displays:
//! - Syntax-highlighted Luau bytecode disassembly (O0/O1/O2, G0/G1/G2, T0/T1,
//!   source interleaving, line numbers, compiler remarks, constants, locals, types)
//! - Source Remarks view (annotated Luau source with `-- remark:` comments)
//! - Native CodeGen IR and x86_64/ARM64 assembly views annotated with Luau
//!   source & bytecode instructions (desktop)
//! - Raw compiled bytecode Hex dump
//! - Live cursor-line highlighting + auto-scroll, click-to-jump back to Script
//!   Editor, opcode hover tooltips, collapsible functions, right-click copy menu,
//!   and O0 baseline optimization delta

use std::collections::HashSet;

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, CornerRadius, FontId, RichText, Sense, Stroke, Vec2};
use rbx_dom_weak::types::{Ref, Variant};
use rustudio_core::time::{Duration, Instant};
use rustudio_engine::bytecode_dump::{
    self, BytecodeCompileError, BytecodeDumpOptions, NativeTarget,
};
use rustudio_engine::{theme, ti};

use crate::app::Editor;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BytecodeViewMode {
    #[default]
    Bytecode,
    Remarks,
    Ir,
    Asm,
    Hex,
}

impl BytecodeViewMode {
    fn label(self) -> &'static str {
        match self {
            BytecodeViewMode::Bytecode => "Bytecode",
            BytecodeViewMode::Remarks => "Remarks",
            BytecodeViewMode::Ir => "IR",
            BytecodeViewMode::Asm => "ASM",
            BytecodeViewMode::Hex => "Hex",
        }
    }

    fn available() -> &'static [BytecodeViewMode] {
        if bytecode_dump::native_disasm_supported() {
            &[
                BytecodeViewMode::Bytecode,
                BytecodeViewMode::Remarks,
                BytecodeViewMode::Ir,
                BytecodeViewMode::Asm,
                BytecodeViewMode::Hex,
            ]
        } else {
            &[
                BytecodeViewMode::Bytecode,
                BytecodeViewMode::Remarks,
                BytecodeViewMode::Hex,
            ]
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineKind {
    FuncHeader(usize),
    Source(usize),
    /// Embedded `; 7: MUL R5 R1 R2` bytecode annotation inside IR / ASM output.
    BytecodeAnnotation,
    Instruction,
    Remark,
    Meta,
    Hex,
    Plain,
}

#[derive(Debug, Clone)]
struct ParsedLine {
    kind: LineKind,
    fn_idx: Option<usize>,
    source_line: Option<usize>,
    /// Leading Luau VM or IR opcode for hover documentation tooltips.
    opcode: Option<String>,
    text: String,
}

#[derive(Debug, Clone)]
struct FunctionEntry {
    index: usize,
    label: String,
    insn_count: usize,
}

#[derive(Debug, Clone)]
struct CachedCompile {
    lines: Vec<ParsedLine>,
    functions: Vec<FunctionEntry>,
    raw_text: String,
    bytecode_size: usize,
    function_count: u32,
    instruction_count: usize,
    /// `(o0_insns, o0_bytes)` baseline when `opt_level > 0` for optimization delta.
    baseline_o0: Option<(usize, usize)>,
    compile_us: u64,
    note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CacheKey {
    script: Ref,
    source_hash: [u8; 32],
    source_len: usize,
    opts: BytecodeDumpOptions,
    view_mode: BytecodeViewMode,
    native_target: NativeTarget,
}

/// Persistent UI state for the Bytecode dock panel.
pub struct BytecodePanelState {
    /// When set, inspect this script even as other scripts are focused.
    pub pinned: Option<Ref>,
    /// Last inspected script so focusing the Bytecode dock never clears the view.
    pub last_script: Option<Ref>,
    pub view_mode: BytecodeViewMode,
    pub opts: BytecodeDumpOptions,
    pub native_target: NativeTarget,
    pub filter: String,
    /// `None` = all functions; `Some(i)` = show only function `i`.
    pub selected_fn: Option<usize>,
    /// Highlight bytecode rows matching the active script editor's cursor line.
    pub follow_cursor: bool,
    /// Auto-scroll to matching rows when the active script editor's cursor line moves.
    pub auto_scroll_cursor: bool,
    /// Function indices currently folded by clicking their header.
    collapsed_fns: HashSet<usize>,
    /// Last `(script, cursor_line, view_mode)` that triggered an auto-scroll.
    last_cursor_synced: Option<(Ref, usize, BytecodeViewMode)>,
    cache_key: Option<CacheKey>,
    cached: Option<Result<CachedCompile, BytecodeCompileError>>,
    copied_at: Option<Instant>,
}

impl Default for BytecodePanelState {
    fn default() -> Self {
        Self {
            pinned: None,
            last_script: None,
            view_mode: BytecodeViewMode::Bytecode,
            opts: BytecodeDumpOptions::default(),
            native_target: NativeTarget::Host,
            filter: String::new(),
            selected_fn: None,
            follow_cursor: true,
            auto_scroll_cursor: true,
            collapsed_fns: HashSet::new(),
            last_cursor_synced: None,
            cache_key: None,
            cached: None,
            copied_at: None,
        }
    }
}

impl BytecodePanelState {
    /// Pins and targets a specific script (e.g. from Explorer > View Bytecode).
    pub fn inspect_script(&mut self, script: Ref, pin: bool) {
        self.last_script = Some(script);
        self.pinned = if pin { Some(script) } else { None };
        self.selected_fn = None;
        self.collapsed_fns.clear();
        self.last_cursor_synced = None;
    }

    /// Clears cached compilation output (e.g. when opening a new place).
    pub fn clear(&mut self) {
        self.pinned = None;
        self.last_script = None;
        self.selected_fn = None;
        self.collapsed_fns.clear();
        self.last_cursor_synced = None;
        self.cache_key = None;
        self.cached = None;
    }
}

fn is_script_class(class: &str) -> bool {
    matches!(class, "Script" | "LocalScript" | "ModuleScript")
}

fn is_script_in_dom(doc: &rustudio_core::doc::Document, r: Ref) -> bool {
    doc.dom
        .get_by_ref(r)
        .is_some_and(|inst| is_script_class(inst.class.as_str()))
}

fn is_luau_opcode(tok: &str) -> bool {
    if tok.len() < 3 || tok.len() > 24 {
        return false;
    }
    let mut has_upper = false;
    for b in tok.bytes() {
        if b.is_ascii_uppercase() {
            has_upper = true;
        } else if !(b.is_ascii_digit() || b == b'_') {
            return false;
        }
    }
    has_upper && !matches!(tok, "REMARK")
}

/// Concise 1-line documentation for Luau VM opcodes and CodeGen IR instructions.
fn opcode_doc(op: &str) -> Option<&'static str> {
    Some(match op {
        // Loads & moves
        "NOP" => "No operation.",
        "BREAK" => "Debugger breakpoint trap.",
        "LOADNIL" => "Load nil into register R(A).",
        "LOADB" => "Load boolean B into R(A), optionally skipping C instructions.",
        "LOADN" => "Load 16-bit signed integer literal D as a number into R(A).",
        "LOADK" => "Load constant K(D) into register R(A).",
        "LOADKX" => "Load constant from AUX word into R(A) (extended constant index).",
        "MOVE" => "Copy register R(B) into register R(A).",
        // Globals, imports, upvalues
        "GETGLOBAL" => "Read global variable named by constant K(AUX) into R(A).",
        "SETGLOBAL" => "Write R(A) to global variable named by constant K(AUX).",
        "GETIMPORT" => "Load pre-resolved global import chain (e.g. math.sin, Vector3.new) into R(A).",
        "GETUPVAL" => "Read captured upvalue U(B) into R(A).",
        "SETUPVAL" => "Write R(A) to captured upvalue U(B).",
        "CLOSEUPVALS" => "Close open upvalues at or above stack register R(A).",
        // Table indexing
        "GETTABLE" => "Table lookup: R(A) = R(B)[R(C)].",
        "SETTABLE" => "Table assign: R(B)[R(C)] = R(A).",
        "GETTABLEKS" => "String-key field lookup with inline cache: R(A) = R(B)[K(AUX)].",
        "SETTABLEKS" => "String-key field assign with inline cache: R(B)[K(AUX)] = R(A).",
        "GETTABLEN" => "Small integer-index lookup: R(A) = R(B)[C + 1].",
        "SETTABLEN" => "Small integer-index assign: R(B)[C + 1] = R(A).",
        "NEWTABLE" => "Allocate a new table in R(A) with hash size 2^(B-1) and array size AUX.",
        "DUPTABLE" => "Clone template table shape K(D) into R(A) (pre-shaped hash keys).",
        "SETLIST" => "Bulk-populate array elements in table R(A) from R(B..B+C-2) starting at AUX.",
        // Closures & calls
        "NEWCLOSURE" => "Create a new closure in R(A) from child prototype P(D) (captures upvalues).",
        "DUPCLOSURE" => "Reuse or clone closure prototype K(D) into R(A) (avoids allocation when possible).",
        "CAPTURE" => "Attach a value/ref/upvalue capture to the preceding NEWCLOSURE/DUPCLOSURE.",
        "NAMECALL" => "Prepare method call on R(B) with method name K(AUX) into R(A) and R(A+1).",
        "CALL" => "Invoke function R(A) with B-1 arguments and store C-1 results.",
        "RETURN" => "Return B-1 values starting at R(A) to the caller.",
        "GETVARARGS" => "Copy B-1 variadic arguments (...) into R(A..).",
        "PREPVARARGS" => "Adjust stack frame for variadic function with A fixed parameters.",
        // Fastcalls
        "FASTCALL" => "Inline builtin call (ID A); falls back to standard CALL at offset C if unsafe.",
        "FASTCALL1" => "1-argument builtin fastcall (ID A, arg R(B)); falls back at offset C.",
        "FASTCALL2" => "2-argument builtin fastcall (ID A, args R(B), R(AUX)); falls back at offset C.",
        "FASTCALL2K" => "2-argument builtin fastcall (ID A, arg R(B), const K(AUX)); falls back at offset C.",
        "FASTCALL3" => "3-argument builtin fastcall (ID A, args R(B), AUX); falls back at offset C.",
        // Arithmetic & unary
        "ADD" => "Add registers: R(A) = R(B) + R(C).",
        "SUB" => "Subtract registers: R(A) = R(B) - R(C).",
        "MUL" => "Multiply registers: R(A) = R(B) * R(C).",
        "DIV" => "Divide registers: R(A) = R(B) / R(C).",
        "IDIV" => "Floor-divide registers: R(A) = R(B) // R(C).",
        "MOD" => "Modulo registers: R(A) = R(B) % R(C).",
        "POW" => "Power registers: R(A) = R(B) ^ R(C).",
        "ADDK" => "Add constant: R(A) = R(B) + K(C).",
        "SUBK" => "Subtract constant: R(A) = R(B) - K(C).",
        "MULK" => "Multiply by constant: R(A) = R(B) * K(C).",
        "DIVK" => "Divide by constant: R(A) = R(B) / K(C).",
        "IDIVK" => "Floor-divide by constant: R(A) = R(B) // K(C).",
        "MODK" => "Modulo by constant: R(A) = R(B) % K(C).",
        "POWK" => "Power by constant: R(A) = R(B) ^ K(C).",
        "SUBRK" => "Subtract register from constant: R(A) = K(B) - R(C).",
        "DIVRK" => "Divide constant by register: R(A) = K(B) / R(C).",
        "AND" => "Short-circuit logical AND: R(A) = R(B) and R(C).",
        "OR" => "Short-circuit logical OR: R(A) = R(B) or R(C).",
        "ANDK" => "Logical AND with constant: R(A) = R(B) and K(C).",
        "ORK" => "Logical OR with constant: R(A) = R(B) or K(C).",
        "CONCAT" => "Concatenate registers R(B..C) into string R(A).",
        "NOT" => "Logical negation: R(A) = not R(B).",
        "MINUS" => "Unary negation: R(A) = -R(B).",
        "LENGTH" => "Length operator: R(A) = #R(B).",
        // Control flow & loops
        "JUMP" => "Unconditional forward/backward jump to label.",
        "JUMPBACK" => "Backward loop jump (also checks interrupt/GC safepoint).",
        "JUMPX" => "Extended 24-bit unconditional jump.",
        "JUMPIF" => "Jump to target if R(A) is truthy.",
        "JUMPIFNOT" => "Jump to target if R(A) is falsy (nil or false).",
        "JUMPIFEQ" => "Jump to target if R(A) == R(AUX).",
        "JUMPIFNOTEQ" => "Jump to target if R(A) ~= R(AUX).",
        "JUMPIFLE" => "Jump to target if R(A) <= R(AUX).",
        "JUMPIFNOTLE" => "Jump to target if not (R(A) <= R(AUX)).",
        "JUMPIFLT" => "Jump to target if R(A) < R(AUX).",
        "JUMPIFNOTLT" => "Jump to target if not (R(A) < R(AUX)).",
        "JUMPXEQKNIL" => "Jump if R(A) is (or isn't) nil.",
        "JUMPXEQKB" => "Jump if R(A) equals (or doesn't equal) boolean literal.",
        "JUMPXEQKN" => "Jump if R(A) equals (or doesn't equal) number constant.",
        "JUMPXEQKS" => "Jump if R(A) equals (or doesn't equal) string constant.",
        "FORNPREP" => "Prepare numeric for-loop (skip body if initial bound fails).",
        "FORNLOOP" => "Advance numeric for-loop index and jump back while within limit.",
        "FORGPREP" => "Prepare generic for-in loop (specializes pairs/ipairs/table iteration).",
        "FORGPREP_NEXT" => "Fast-path preparation for pairs() / next() table iteration.",
        "FORGPREP_INEXT" => "Fast-path preparation for ipairs() array iteration.",
        "FORGLOOP" => "Advance generic for-in loop iterator and jump back if more items remain.",
        "COVERAGE" => "Increment code coverage counter for this instruction.",
        // Luau CodeGen IR ops
        "CHECK_TAG" => "IR guard: verify VM register tag matches expected type, else exit to VM.",
        "CHECK_TRUTHY" => "IR guard: verify value is truthy/falsy, else exit to VM.",
        "CHECK_READONLY" => "IR guard: verify table is writable before mutation.",
        "CHECK_SAFE_ENV" => "IR guard: verify environment globals haven't been shadowed/modified.",
        "CHECK_GC" => "IR safepoint: trigger incremental GC step if threshold reached.",
        "LOAD_DOUBLE" => "IR load: unbox 64-bit IEEE-754 float from VM register.",
        "LOAD_TVALUE" => "IR load: read tagged 16-byte Luau TValue from VM register.",
        "LOAD_TAG" => "IR load: read type tag of a VM register.",
        "LOAD_POINTER" => "IR load: read GC object pointer from VM register.",
        "STORE_DOUBLE" => "IR store: write unboxed double value to VM register.",
        "STORE_TAG" => "IR store: set type tag on a VM register.",
        "STORE_TVALUE" => "IR store: write full tagged TValue to VM register.",
        "STORE_VECTOR" => "IR store: write 3-component float vector to VM register.",
        "ADD_NUM" => "IR unboxed double addition.",
        "SUB_NUM" => "IR unboxed double subtraction.",
        "MUL_NUM" => "IR unboxed double multiplication.",
        "DIV_NUM" => "IR unboxed double division.",
        "ADD_VEC" => "IR SIMD vector addition.",
        "SUB_VEC" => "IR SIMD vector subtraction.",
        "MUL_VEC" => "IR SIMD vector multiplication.",
        "DIV_VEC" => "IR SIMD vector division.",
        "JUMP_CMP_NUM" => "IR unboxed floating-point comparison branch.",
        "JUMP_IF_TRUTHY" => "IR conditional branch on truthiness.",
        "JUMP_IF_FALSY" => "IR conditional branch on falsiness.",
        "INTERRUPT" => "IR interrupt / timeout check on loop back-edge.",
        _ if op.starts_with("FALLBACK_") => {
            "IR fallback: delegate operation to the Luau VM runtime helper."
        }
        _ => return None,
    })
}

fn parse_bytecode_lines(text: &str) -> (Vec<ParsedLine>, Vec<FunctionEntry>) {
    let mut lines = Vec::new();
    let mut functions: Vec<FunctionEntry> = Vec::new();
    let mut cur_fn: Option<usize> = None;
    let mut cur_source_line: Option<usize> = None;

    for raw in text.lines() {
        if let Some(rest) = raw.strip_prefix("Function ") {
            if let Some((num_str, tail)) = rest.split_once(' ') {
                if let Ok(idx) = num_str.parse::<usize>() {
                    let name = tail
                        .trim()
                        .trim_end_matches(':')
                        .trim_start_matches('(')
                        .trim_end_matches(')');
                    let label = if name.is_empty() || name == "??" {
                        format!("Fn {idx} (anonymous)")
                    } else {
                        format!("Fn {idx}: {name}")
                    };
                    functions.push(FunctionEntry {
                        index: idx,
                        label,
                        insn_count: 0,
                    });
                    cur_fn = Some(idx);
                    cur_source_line = None;
                    lines.push(ParsedLine {
                        kind: LineKind::FuncHeader(idx),
                        fn_idx: Some(idx),
                        source_line: None,
                        opcode: None,
                        text: raw.to_string(),
                    });
                    continue;
                }
            }
        }

        if raw.starts_with("REMARK ") {
            lines.push(ParsedLine {
                kind: LineKind::Remark,
                fn_idx: cur_fn,
                source_line: cur_source_line,
                opcode: None,
                text: raw.to_string(),
            });
            continue;
        }

        // Source lines emitted by Dump_Source use `%5d: <source>` (padded with leading spaces for < 10000).
        if raw.starts_with(' ') {
            let trimmed = raw.trim_start();
            if let Some((num_str, src_body)) = trimmed.split_once(": ") {
                if !num_str.is_empty() && num_str.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(ln) = num_str.parse::<usize>() {
                        cur_source_line = Some(ln);
                        let clean = src_body.replace('\t', "  ");
                        lines.push(ParsedLine {
                            kind: LineKind::Source(ln),
                            fn_idx: cur_fn,
                            source_line: Some(ln),
                            opcode: None,
                            text: format!("{ln:>4}: {clean}"),
                        });
                        continue;
                    }
                }
            }
        }

        // Lines starting with `<digits>: ` can be either Dump_Lines instructions or >=10000 Dump_Source lines.
        if let Some((prefix, after)) = raw.split_once(": ") {
            if !prefix.is_empty() && prefix.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(ln) = prefix.parse::<usize>() {
                    let op_check = strip_label_prefix(after);
                    let first_tok = op_check.split_whitespace().next().unwrap_or("");
                    if is_luau_opcode(first_tok) {
                        if let Some(f) = functions.last_mut() {
                            f.insn_count += 1;
                        }
                        lines.push(ParsedLine {
                            kind: LineKind::Instruction,
                            fn_idx: cur_fn,
                            source_line: Some(ln),
                            opcode: Some(first_tok.to_string()),
                            text: raw.to_string(),
                        });
                        continue;
                    } else {
                        cur_source_line = Some(ln);
                        let clean = after.replace('\t', "  ");
                        lines.push(ParsedLine {
                            kind: LineKind::Source(ln),
                            fn_idx: cur_fn,
                            source_line: Some(ln),
                            opcode: None,
                            text: format!("{ln:>4}: {clean}"),
                        });
                        continue;
                    }
                }
            }
        }

        // Constants / Locals / Types / Feedback slots metadata
        if raw.starts_with("local ")
            || raw.starts_with("slot ")
            || is_prefixed_slot(raw, 'K')
            || is_prefixed_slot(raw, 'R')
            || is_prefixed_slot(raw, 'U')
        {
            lines.push(ParsedLine {
                kind: LineKind::Meta,
                fn_idx: cur_fn,
                source_line: cur_source_line,
                opcode: None,
                text: raw.to_string(),
            });
            continue;
        }

        // Instruction without Dump_Lines prefix
        let op_check = strip_label_prefix(raw);
        let first_tok = op_check.split_whitespace().next().unwrap_or("");
        if is_luau_opcode(first_tok) {
            if let Some(f) = functions.last_mut() {
                f.insn_count += 1;
            }
            lines.push(ParsedLine {
                kind: LineKind::Instruction,
                fn_idx: cur_fn,
                source_line: cur_source_line,
                opcode: Some(first_tok.to_string()),
                text: raw.to_string(),
            });
            continue;
        }

        lines.push(ParsedLine {
            kind: LineKind::Plain,
            fn_idx: cur_fn,
            source_line: cur_source_line,
            opcode: None,
            text: raw.to_string(),
        });
    }

    (lines, functions)
}

fn is_prefixed_slot(s: &str, ch: char) -> bool {
    let Some(rest) = s.strip_prefix(ch) else {
        return false;
    };
    let Some((num, _)) = rest.split_once(": ") else {
        return false;
    };
    !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit())
}

fn strip_label_prefix(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix('L') {
        if let Some((num, tail)) = rest.split_once(": ") {
            if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) {
                return tail;
            }
        }
    }
    s
}

fn parse_remarks_lines(text: &str) -> Vec<ParsedLine> {
    let mut lines = Vec::new();
    let mut src_line = 0usize;
    for raw in text.lines() {
        let trimmed = raw.trim_start();
        if trimmed.starts_with("-- remark:") {
            lines.push(ParsedLine {
                kind: LineKind::Remark,
                fn_idx: None,
                source_line: Some(src_line + 1),
                opcode: None,
                text: raw.replace('\t', "  "),
            });
        } else {
            src_line += 1;
            lines.push(ParsedLine {
                kind: LineKind::Source(src_line),
                fn_idx: None,
                source_line: Some(src_line),
                opcode: None,
                text: format!("{src_line:4} │ {}", raw.replace('\t', "  ")),
            });
        }
    }
    lines
}

fn extract_ir_opcode(trimmed: &str) -> Option<String> {
    let rhs = trimmed
        .split_once(" = ")
        .map(|(_, r)| r)
        .unwrap_or(trimmed);
    let tok = rhs.split_whitespace().next()?;
    if is_luau_opcode(tok) {
        Some(tok.to_string())
    } else {
        None
    }
}

fn parse_native_lines(text: &str, is_ir: bool) -> (Vec<ParsedLine>, Vec<FunctionEntry>) {
    let mut lines = Vec::new();
    let mut functions = Vec::new();
    let mut cur_fn: Option<usize> = None;
    let mut cur_source_line: Option<usize> = None;

    for raw in text.lines() {
        if let Some(rest) = raw.strip_prefix("; function ") {
            let idx = functions.len();
            let clean = rest.trim();
            functions.push(FunctionEntry {
                index: idx,
                label: format!("Fn {idx}: {clean}"),
                insn_count: 0,
            });
            cur_fn = Some(idx);
            cur_source_line = None;
            lines.push(ParsedLine {
                kind: LineKind::FuncHeader(idx),
                fn_idx: Some(idx),
                source_line: None,
                opcode: None,
                text: raw.to_string(),
            });
            continue;
        }

        // Annotated source & bytecode lines emitted by `luau_dump_annotate`:
        // - `;    7:   local damped = ...` (leading space after `; `) -> Source line
        // - `; 7: MUL R5 R1 R2` -> BytecodeAnnotation
        if let Some(comment_body) = raw.strip_prefix("; ") {
            if comment_body.starts_with(' ') {
                let t = comment_body.trim_start();
                if let Some((num_str, src_body)) = t.split_once(": ") {
                    if !num_str.is_empty() && num_str.bytes().all(|b| b.is_ascii_digit()) {
                        if let Ok(ln) = num_str.parse::<usize>() {
                            cur_source_line = Some(ln);
                            lines.push(ParsedLine {
                                kind: LineKind::Source(ln),
                                fn_idx: cur_fn,
                                source_line: Some(ln),
                                opcode: None,
                                text: format!("{ln:>4}: {}", src_body.replace('\t', "  ")),
                            });
                            continue;
                        }
                    }
                }
            }
            if let Some((num_str, after)) = comment_body.split_once(": ") {
                if !num_str.is_empty() && num_str.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(ln) = num_str.parse::<usize>() {
                        let op_check = strip_label_prefix(after);
                        let first_tok = op_check.split_whitespace().next().unwrap_or("");
                        if is_luau_opcode(first_tok) {
                            cur_source_line = Some(ln);
                            lines.push(ParsedLine {
                                kind: LineKind::BytecodeAnnotation,
                                fn_idx: cur_fn,
                                source_line: Some(ln),
                                opcode: Some(first_tok.to_string()),
                                text: comment_body.to_string(),
                            });
                            continue;
                        } else {
                            cur_source_line = Some(ln);
                            lines.push(ParsedLine {
                                kind: LineKind::Source(ln),
                                fn_idx: cur_fn,
                                source_line: Some(ln),
                                opcode: None,
                                text: format!("{ln:>4}: {}", after.replace('\t', "  ")),
                            });
                            continue;
                        }
                    }
                }
            }
        }

        let trimmed = raw.trim_start();
        if trimmed.starts_with(';') || trimmed.starts_with('#') || trimmed.starts_with("bb_") {
            lines.push(ParsedLine {
                kind: LineKind::Meta,
                fn_idx: cur_fn,
                source_line: cur_source_line,
                opcode: None,
                text: raw.to_string(),
            });
        } else if !trimmed.is_empty() {
            let is_label = trimmed.ends_with(':');
            if !is_label {
                if let Some(f) = functions.last_mut() {
                    f.insn_count += 1;
                }
            }
            let op = if is_ir && !is_label {
                extract_ir_opcode(trimmed)
            } else {
                None
            };
            lines.push(ParsedLine {
                kind: LineKind::Instruction,
                fn_idx: cur_fn,
                source_line: cur_source_line,
                opcode: op,
                text: raw.to_string(),
            });
        } else {
            lines.push(ParsedLine {
                kind: LineKind::Plain,
                fn_idx: cur_fn,
                source_line: None,
                opcode: None,
                text: String::new(),
            });
        }
    }
    (lines, functions)
}

fn parse_hex_lines(text: &str) -> Vec<ParsedLine> {
    text.lines()
        .map(|raw| ParsedLine {
            kind: LineKind::Hex,
            fn_idx: None,
            source_line: None,
            opcode: None,
            text: raw.to_string(),
        })
        .collect()
}

struct Palette {
    text: Color32,
    dim: Color32,
    fn_header: Color32,
    op_default: Color32,
    op_control: Color32,
    op_call: Color32,
    op_simd: Color32,
    reg: Color32,
    konst: Color32,
    upval: Color32,
    label: Color32,
    bracket: Color32,
    remark: Color32,
    source: Color32,
    meta: Color32,
    source_bg: Color32,
    bc_ann_bg: Color32,
    header_bg: Color32,
    cursor_bg: Color32,
    remark_bg: Color32,
}

fn syntax_palette() -> Palette {
    if theme::is_dark() {
        Palette {
            text: Color32::from_rgb(212, 216, 224),
            dim: Color32::from_rgb(122, 128, 140),
            fn_header: Color32::from_rgb(130, 196, 255),
            op_default: Color32::from_rgb(112, 178, 255),
            op_control: Color32::from_rgb(235, 134, 186),
            op_call: Color32::from_rgb(118, 214, 146),
            op_simd: Color32::from_rgb(98, 210, 196),
            reg: Color32::from_rgb(118, 218, 232),
            konst: Color32::from_rgb(198, 152, 255),
            upval: Color32::from_rgb(245, 178, 102),
            label: Color32::from_rgb(245, 206, 98),
            bracket: Color32::from_rgb(168, 214, 134),
            remark: Color32::from_rgb(245, 196, 96),
            source: Color32::from_rgb(156, 162, 174),
            meta: Color32::from_rgb(148, 158, 176),
            source_bg: Color32::from_rgba_unmultiplied(255, 255, 255, 10),
            bc_ann_bg: Color32::from_rgba_unmultiplied(112, 178, 255, 14),
            header_bg: Color32::from_rgba_unmultiplied(90, 155, 255, 24),
            cursor_bg: Color32::from_rgba_unmultiplied(64, 132, 255, 42),
            remark_bg: Color32::from_rgba_unmultiplied(245, 185, 70, 22),
        }
    } else {
        Palette {
            text: Color32::from_rgb(36, 40, 48),
            dim: Color32::from_rgb(120, 126, 138),
            fn_header: Color32::from_rgb(24, 96, 192),
            op_default: Color32::from_rgb(24, 96, 192),
            op_control: Color32::from_rgb(176, 36, 114),
            op_call: Color32::from_rgb(26, 128, 62),
            op_simd: Color32::from_rgb(14, 128, 116),
            reg: Color32::from_rgb(0, 118, 136),
            konst: Color32::from_rgb(118, 56, 188),
            upval: Color32::from_rgb(176, 96, 12),
            label: Color32::from_rgb(162, 108, 0),
            bracket: Color32::from_rgb(42, 120, 48),
            remark: Color32::from_rgb(152, 92, 0),
            source: Color32::from_rgb(92, 98, 110),
            meta: Color32::from_rgb(88, 96, 112),
            source_bg: Color32::from_rgba_unmultiplied(0, 0, 0, 10),
            bc_ann_bg: Color32::from_rgba_unmultiplied(24, 96, 192, 14),
            header_bg: Color32::from_rgba_unmultiplied(36, 108, 220, 22),
            cursor_bg: Color32::from_rgba_unmultiplied(36, 108, 220, 34),
            remark_bg: Color32::from_rgba_unmultiplied(210, 140, 20, 22),
        }
    }
}

fn opcode_color(op: &str, pal: &Palette) -> Color32 {
    if op.starts_with("JUMP")
        || op.starts_with("FOR")
        || matches!(op, "RETURN" | "BREAK" | "NOP" | "INTERRUPT")
    {
        pal.op_control
    } else if op.starts_with("FASTCALL")
        || op.starts_with("FALLBACK_")
        || matches!(op, "CALL" | "NAMECALL")
    {
        pal.op_call
    } else if op.ends_with("_VEC") {
        pal.op_simd
    } else {
        pal.op_default
    }
}

fn is_asm_register(tok: &str) -> bool {
    // x86_64 general purpose
    if matches!(
        tok,
        "rax" | "rbx" | "rcx" | "rdx" | "rsi" | "rdi" | "rbp" | "rsp" | "rip"
            | "eax" | "ebx" | "ecx" | "edx" | "esi" | "edi" | "ebp" | "esp"
            | "ax" | "bx" | "cx" | "dx" | "si" | "di" | "bp" | "sp"
            | "al" | "bl" | "cl" | "dl" | "sil" | "dil" | "bpl" | "spl"
            | "ah" | "bh" | "ch" | "dh"
            | "lr" | "fp" | "xzr" | "wzr"
    ) {
        return true;
    }
    // x86_64 r8..r15 (+ d/w/b suffix)
    if let Some(rest) = tok.strip_prefix('r') {
        let num = rest.trim_end_matches(['d', 'w', 'b']);
        if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(n) = num.parse::<u32>() {
                if (8..=15).contains(&n) {
                    return true;
                }
            }
        }
    }
    // x86_64 xmm/ymm/zmm0..31
    for p in ["xmm", "ymm", "zmm"] {
        if let Some(rest) = tok.strip_prefix(p) {
            if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                return true;
            }
        }
    }
    // ARM64 x0..x30, w0..w30, v0..v31, d0..d31, s0..s31, q0..q31
    if tok.len() >= 2 && tok.len() <= 3 {
        let first = tok.as_bytes()[0];
        if matches!(first, b'x' | b'w' | b'v' | b'd' | b's' | b'q')
            && tok[1..].bytes().all(|b| b.is_ascii_digit())
        {
            if let Ok(n) = tok[1..].parse::<u32>() {
                if n <= 31 {
                    return true;
                }
            }
        }
    }
    false
}

fn is_asm_number(tok: &str) -> bool {
    if tok.is_empty() {
        return false;
    }
    if let Some(hex) = tok.strip_prefix("0x").or_else(|| tok.strip_prefix("#0x")) {
        return !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    if let Some(hex) = tok.strip_suffix('h') {
        return !hex.is_empty()
            && hex.as_bytes()[0].is_ascii_digit()
            && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    let s = tok.trim_start_matches(['#', '-']);
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_asm_size_keyword(tok: &str) -> bool {
    matches!(tok, "byte" | "word" | "dword" | "qword" | "xmmword" | "ymmword" | "ptr")
}

fn push_seg(job: &mut LayoutJob, text: &str, font: &FontId, color: Color32) {
    if !text.is_empty() {
        job.append(
            text,
            0.0,
            TextFormat {
                font_id: font.clone(),
                color,
                ..Default::default()
            },
        );
    }
}

fn layout_bytecode_instruction(
    raw: &str,
    font: &FontId,
    bold_font: &FontId,
    pal: &Palette,
    prefix_tag: Option<&str>,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    if let Some(tag) = prefix_tag {
        push_seg(&mut job, tag, font, pal.dim);
    }
    let mut rest = raw;

    // Optional `<line>: ` prefix
    if let Some((num, tail)) = rest.split_once(": ") {
        if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) {
            push_seg(&mut job, &format!("{num:>4}: "), font, pal.dim);
            rest = tail;
        }
    }

    // Optional `L<n>: ` jump label
    if let Some(after_l) = rest.strip_prefix('L') {
        if let Some((num, tail)) = after_l.split_once(": ") {
            if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) {
                push_seg(&mut job, &format!("L{num}: "), bold_font, pal.label);
                rest = tail;
            }
        }
    }

    // Split off trailing `[...]` constant/import comment if present
    let (body, bracket_part) = if let Some(idx) = rest.find('[') {
        (&rest[..idx], Some(&rest[idx..]))
    } else {
        (rest, None)
    };

    // Tokenize body preserving spaces
    let bytes = body.as_bytes();
    let mut i = 0usize;
    let mut first_word = true;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            push_seg(&mut job, &body[start..i], font, pal.text);
            continue;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let tok = &body[start..i];
        if first_word && is_luau_opcode(tok) {
            push_seg(&mut job, tok, bold_font, opcode_color(tok, pal));
        } else if tok.len() >= 2
            && tok.starts_with('R')
            && tok[1..].bytes().all(|b| b.is_ascii_digit())
        {
            push_seg(&mut job, tok, font, pal.reg);
        } else if tok.len() >= 2
            && tok.starts_with('K')
            && tok[1..].bytes().all(|b| b.is_ascii_digit())
        {
            push_seg(&mut job, tok, font, pal.konst);
        } else if tok.len() >= 2
            && tok.starts_with('U')
            && tok[1..].bytes().all(|b| b.is_ascii_digit())
        {
            push_seg(&mut job, tok, font, pal.upval);
        } else if tok.len() >= 2
            && tok.starts_with('L')
            && tok[1..].bytes().all(|b| b.is_ascii_digit())
        {
            push_seg(&mut job, tok, font, pal.label);
        } else {
            push_seg(&mut job, tok, font, pal.text);
        }
        first_word = false;
    }

    if let Some(b) = bracket_part {
        push_seg(&mut job, b, font, pal.bracket);
    }

    job
}

fn append_asm_operands(job: &mut LayoutJob, operands: &str, font: &FontId, pal: &Palette) {
    let bytes = operands.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'#') {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'.'))
            {
                i += 1;
            }
            let tok = &operands[start..i];
            if tok.starts_with(".L") || tok.starts_with(".start") || tok.starts_with(".exit") {
                push_seg(job, tok, font, pal.label);
            } else if is_asm_size_keyword(tok) {
                push_seg(job, tok, font, pal.dim);
            } else if is_asm_register(tok) {
                push_seg(job, tok, font, pal.reg);
            } else if is_asm_number(tok) {
                push_seg(job, tok, font, pal.konst);
            } else {
                push_seg(job, tok, font, pal.text);
            }
        } else {
            let start = i;
            i += 1;
            while i < bytes.len()
                && !(bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'.' | b'#'))
            {
                i += 1;
            }
            let punct = &operands[start..i];
            let col = if punct.contains('[') || punct.contains(']') || punct.contains(',') {
                pal.dim
            } else {
                pal.text
            };
            push_seg(job, punct, font, col);
        }
    }
}

fn append_ir_args(job: &mut LayoutJob, args: &str, font: &FontId, pal: &Palette) {
    let bytes = args.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'%') {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let tok = &args[start..i];
            if tok.starts_with('%')
                || (tok.len() >= 2
                    && tok.starts_with('R')
                    && tok[1..].bytes().all(|c| c.is_ascii_digit()))
            {
                push_seg(job, tok, font, pal.reg);
            } else if tok.starts_with("bb_") || tok.starts_with("exit") {
                push_seg(job, tok, font, pal.label);
            } else if tok.len() >= 2
                && tok.starts_with('K')
                && tok[1..].bytes().all(|c| c.is_ascii_digit())
            {
                push_seg(job, tok, font, pal.konst);
            } else if tok.starts_with('t')
                && matches!(
                    tok,
                    "tnil" | "tboolean" | "tnumber" | "tstring" | "ttable" | "tfunction"
                        | "tuserdata" | "tvector" | "tbuffer" | "tthread"
                )
            {
                push_seg(job, tok, font, pal.bracket);
            } else if tok.bytes().all(|c| c.is_ascii_digit()) {
                push_seg(job, tok, font, pal.konst);
            } else {
                push_seg(job, tok, font, pal.text);
            }
        } else {
            let start = i;
            i += 1;
            while i < bytes.len()
                && !(bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'%'))
            {
                i += 1;
            }
            push_seg(job, &args[start..i], font, pal.dim);
        }
    }
}

fn layout_line(
    line: &ParsedLine,
    view: BytecodeViewMode,
    font: &FontId,
    bold_font: &FontId,
    pal: &Palette,
    collapsed: bool,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    match line.kind {
        LineKind::FuncHeader(_) => {
            let chevron = if collapsed { "▸ " } else { "▾ " };
            push_seg(&mut job, chevron, bold_font, pal.dim);
            push_seg(&mut job, &line.text, bold_font, pal.fn_header);
        }
        LineKind::Source(_) => {
            push_seg(&mut job, &line.text, font, pal.source);
        }
        LineKind::BytecodeAnnotation => {
            return layout_bytecode_instruction(&line.text, font, bold_font, pal, Some("↳ "));
        }
        LineKind::Remark => {
            push_seg(&mut job, &line.text, font, pal.remark);
        }
        LineKind::Meta => {
            let trimmed = line.text.trim_start();
            if trimmed.starts_with("bb_") || trimmed.starts_with(".L") {
                push_seg(&mut job, &line.text, bold_font, pal.label);
            } else {
                push_seg(&mut job, &line.text, font, pal.meta);
            }
        }
        LineKind::Hex => {
            // `000000  06 03 ...  |..hi|`
            if line.text.len() > 8 {
                push_seg(&mut job, &line.text[..8], font, pal.dim);
                if let Some(pipe) = line.text[8..].find('|') {
                    let split = 8 + pipe;
                    push_seg(&mut job, &line.text[8..split], font, pal.text);
                    push_seg(&mut job, &line.text[split..], font, pal.bracket);
                } else {
                    push_seg(&mut job, &line.text[8..], font, pal.text);
                }
            } else {
                push_seg(&mut job, &line.text, font, pal.text);
            }
        }
        LineKind::Instruction => {
            if view == BytecodeViewMode::Bytecode {
                return layout_bytecode_instruction(&line.text, font, bold_font, pal, None);
            }
            let trimmed_start = line.text.len() - line.text.trim_start().len();
            if trimmed_start > 0 {
                push_seg(&mut job, &line.text[..trimmed_start], font, pal.text);
            }
            let rest = &line.text[trimmed_start..];
            let (code, comment) = match rest.find(';') {
                Some(semi) => (&rest[..semi], Some(&rest[semi..])),
                None => (rest, None),
            };
            if code.ends_with(':') {
                push_seg(&mut job, code, bold_font, pal.label);
            } else if view == BytecodeViewMode::Ir {
                if let Some((lhs, rhs)) = code.split_once(" = ") {
                    push_seg(&mut job, lhs, font, pal.reg);
                    push_seg(&mut job, " = ", font, pal.dim);
                    let mut parts = rhs.splitn(2, ' ');
                    if let Some(op) = parts.next() {
                        push_seg(&mut job, op, bold_font, opcode_color(op, pal));
                    }
                    if let Some(args) = parts.next() {
                        push_seg(&mut job, " ", font, pal.text);
                        append_ir_args(&mut job, args, font, pal);
                    }
                } else {
                    let mut parts = code.splitn(2, ' ');
                    if let Some(op) = parts.next() {
                        push_seg(&mut job, op, bold_font, opcode_color(op, pal));
                    }
                    if let Some(args) = parts.next() {
                        push_seg(&mut job, " ", font, pal.text);
                        append_ir_args(&mut job, args, font, pal);
                    }
                }
            } else {
                // Native ASM: `<mnemonic> <operands>`
                let mut parts = code.splitn(2, ' ');
                if let Some(mnem) = parts.next() {
                    let col = if mnem.starts_with('j')
                        || mnem.starts_with("b.")
                        || matches!(
                            mnem,
                            "ret" | "b" | "bl" | "blr" | "cbz" | "cbnz" | "tbz" | "tbnz"
                        ) {
                        pal.op_control
                    } else if matches!(mnem, "call") {
                        pal.op_call
                    } else if mnem.starts_with('v')
                        || mnem.starts_with("fmul")
                        || mnem.starts_with("fadd")
                        || mnem.starts_with("fsub")
                        || mnem.starts_with("fdiv")
                    {
                        pal.op_simd
                    } else {
                        pal.op_default
                    };
                    push_seg(&mut job, mnem, bold_font, col);
                }
                if let Some(operands) = parts.next() {
                    push_seg(&mut job, " ", font, pal.text);
                    append_asm_operands(&mut job, operands, font, pal);
                }
            }
            if let Some(c) = comment {
                push_seg(&mut job, c, font, pal.dim);
            }
        }
        LineKind::Plain => {
            push_seg(&mut job, &line.text, font, pal.text);
        }
    }
    job
}

fn mono_px() -> f32 {
    crate::studio_settings::font_px("Studio", "Output Font").clamp(10.0, 20.0)
}

fn pill_button(ui: &mut egui::Ui, text: &str, active: bool) -> egui::Response {
    let bg = if active {
        theme::accent()
    } else {
        theme::panel_alt()
    };
    let fg = if active {
        theme::text_on(bg)
    } else {
        theme::text()
    };
    let btn = egui::Button::new(RichText::new(text).size(11.5).color(fg))
        .fill(bg)
        .stroke(Stroke::new(
            1.0,
            if active {
                theme::accent()
            } else {
                theme::divider()
            },
        ))
        .corner_radius(CornerRadius::same(3))
        .min_size(Vec2::new(0.0, 20.0));
    ui.add(btn)
}

fn icon_btn(ui: &mut egui::Ui, icon: &str, active: bool, tip: &str) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(22.0, 20.0), Sense::click());
    if active {
        ui.painter()
            .rect_filled(r, CornerRadius::same(3), theme::active_tab());
    } else if resp.hovered() {
        ui.painter()
            .rect_filled(r, CornerRadius::same(3), theme::hover_bg());
    }
    let col = if active {
        theme::select()
    } else {
        theme::text()
    };
    ti::paint(ui.painter(), r.shrink(3.5), icon, col);
    resp.on_hover_text(tip)
}

fn format_o0_delta(insns: usize, baseline: Option<(usize, usize)>) -> Option<(String, bool)> {
    let (o0_insns, _) = baseline?;
    if o0_insns == 0 || o0_insns == insns {
        return None;
    }
    let diff = insns as isize - o0_insns as isize;
    let pct = ((diff as f64 / o0_insns as f64) * 100.0).round() as isize;
    let label = if diff < 0 {
        format!("({diff} vs O0, {pct}%)")
    } else {
        format!("(+{diff} vs O0, +{pct}%)")
    };
    Some((label, diff < 0))
}

impl Editor {
    fn resolve_bytecode_target(&mut self) -> Option<Ref> {
        if let Some(p) = self.bytecode_panel.pinned {
            if is_script_in_dom(&self.game.doc, p) {
                self.bytecode_panel.last_script = Some(p);
                return Some(p);
            }
            self.bytecode_panel.pinned = None;
        }
        if let Some(active) = crate::plugin_host::script_docs::active() {
            if is_script_in_dom(&self.game.doc, active) {
                self.bytecode_panel.last_script = Some(active);
                return Some(active);
            }
        }
        if self.game.doc.selection.len() == 1 {
            let sel = self.game.doc.selection[0];
            if is_script_in_dom(&self.game.doc, sel) {
                self.bytecode_panel.last_script = Some(sel);
                return Some(sel);
            }
        }
        if let Some(last) = self.bytecode_panel.last_script {
            if is_script_in_dom(&self.game.doc, last) {
                return Some(last);
            }
            self.bytecode_panel.last_script = None;
        }
        if let Some(&r) = self
            .scripts
            .bufs
            .keys()
            .find(|&&r| is_script_in_dom(&self.game.doc, r))
        {
            self.bytecode_panel.last_script = Some(r);
            return Some(r);
        }
        None
    }

    fn collect_place_scripts(&self) -> Vec<(Ref, String, String, bool)> {
        let mut out = Vec::new();
        let root = self.game.doc.dom.root_ref();
        let mut stack = vec![root];
        while let Some(r) = stack.pop() {
            if let Some(inst) = self.game.doc.dom.get_by_ref(r) {
                if is_script_class(inst.class.as_str()) {
                    let is_open = self.scripts.bufs.contains_key(&r);
                    out.push((r, inst.name.clone(), self.full_name(r), is_open));
                }
                for &c in inst.children().iter().rev() {
                    stack.push(c);
                }
            }
        }
        out.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| a.2.cmp(&b.2)));
        out
    }

    fn ensure_bytecode_compiled(&mut self, script: Ref, source: &str, name: &str) {
        let hash = *blake3::hash(source.as_bytes()).as_bytes();
        let key = CacheKey {
            script,
            source_hash: hash,
            source_len: source.len(),
            opts: self.bytecode_panel.opts,
            view_mode: self.bytecode_panel.view_mode,
            native_target: self.bytecode_panel.native_target,
        };
        if self.bytecode_panel.cache_key.as_ref() == Some(&key)
            && self.bytecode_panel.cached.is_some()
        {
            return;
        }

        if let Some(prev) = &self.bytecode_panel.cache_key {
            if prev.script != script || prev.view_mode != self.bytecode_panel.view_mode {
                self.bytecode_panel.selected_fn = None;
                self.bytecode_panel.collapsed_fns.clear();
                self.bytecode_panel.last_cursor_synced = None;
            }
        }

        // Compute O0 baseline when opt_level > 0 so the footer can show optimization savings.
        let baseline_o0 = if self.bytecode_panel.opts.opt_level > 0 {
            let o0_opts = BytecodeDumpOptions {
                opt_level: 0,
                debug_level: self.bytecode_panel.opts.debug_level,
                type_info_level: self.bytecode_panel.opts.type_info_level,
                dump_code: false,
                dump_lines: false,
                dump_source: false,
                dump_locals: false,
                dump_remarks: false,
                dump_types: false,
                dump_constants: false,
            };
            bytecode_dump::compile_dump(source, &o0_opts)
                .ok()
                .map(|o| (o.instruction_count, o.bytecode.len()))
        } else {
            None
        };

        let compiled = match self.bytecode_panel.view_mode {
            BytecodeViewMode::Bytecode => {
                bytecode_dump::compile_dump(source, &self.bytecode_panel.opts).map(|out| {
                    let (lines, functions) = parse_bytecode_lines(&out.dump);
                    CachedCompile {
                        lines,
                        functions,
                        raw_text: out.dump,
                        bytecode_size: out.bytecode.len(),
                        function_count: out.function_count,
                        instruction_count: out.instruction_count,
                        baseline_o0,
                        compile_us: out.compile_us,
                        note: None,
                    }
                })
            }
            BytecodeViewMode::Remarks => {
                let mut opts = self.bytecode_panel.opts;
                opts.dump_source = true;
                opts.dump_remarks = true;
                bytecode_dump::compile_dump(source, &opts).map(|out| {
                    let has_remarks = out.remarks.contains("-- remark:");
                    let lines = parse_remarks_lines(&out.remarks);
                    CachedCompile {
                        lines,
                        functions: Vec::new(),
                        raw_text: out.remarks,
                        bytecode_size: out.bytecode.len(),
                        function_count: out.function_count,
                        instruction_count: out.instruction_count,
                        baseline_o0,
                        compile_us: out.compile_us,
                        note: (!has_remarks && opts.opt_level < 2).then(|| {
                            "Switch to O2 to see compiler inlining & optimization remarks."
                                .to_string()
                        }),
                    }
                })
            }
            BytecodeViewMode::Hex => {
                bytecode_dump::compile_dump(source, &self.bytecode_panel.opts).map(|out| {
                    let hex = bytecode_dump::format_hex_dump(&out.bytecode);
                    let lines = parse_hex_lines(&hex);
                    CachedCompile {
                        lines,
                        functions: Vec::new(),
                        raw_text: hex,
                        bytecode_size: out.bytecode.len(),
                        function_count: out.function_count,
                        instruction_count: out.instruction_count,
                        baseline_o0,
                        compile_us: out.compile_us,
                        note: None,
                    }
                })
            }
            BytecodeViewMode::Ir | BytecodeViewMode::Asm => {
                let include_ir = self.bytecode_panel.view_mode == BytecodeViewMode::Ir;
                let include_asm = self.bytecode_panel.view_mode == BytecodeViewMode::Asm;
                bytecode_dump::compile_native_disasm_annotated(
                    source,
                    &self.bytecode_panel.opts,
                    name,
                    self.bytecode_panel.native_target,
                    include_ir,
                    include_asm,
                    self.bytecode_panel.opts.dump_types || include_ir,
                )
                .map(|(out, native_res)| match native_res {
                    Ok(text) => {
                        let (lines, functions) = parse_native_lines(&text, include_ir);
                        let note = text.is_empty().then(|| {
                            "No functions were lowered to native code for this script.".to_string()
                        });
                        CachedCompile {
                            lines,
                            functions,
                            raw_text: text,
                            bytecode_size: out.bytecode.len(),
                            function_count: out.function_count,
                            instruction_count: out.instruction_count,
                            baseline_o0,
                            compile_us: out.compile_us,
                            note,
                        }
                    }
                    Err(err) => CachedCompile {
                        lines: Vec::new(),
                        functions: Vec::new(),
                        raw_text: String::new(),
                        bytecode_size: out.bytecode.len(),
                        function_count: out.function_count,
                        instruction_count: out.instruction_count,
                        baseline_o0,
                        compile_us: out.compile_us,
                        note: Some(err),
                    },
                })
            }
        };

        self.bytecode_panel.cache_key = Some(key);
        self.bytecode_panel.cached = Some(compiled);
    }

    /// Dockable Luau Bytecode inspector panel (`Tab::Bytecode`).
    pub fn bytecode_panel_ui(&mut self, ui: &mut egui::Ui) {
        let target = self.resolve_bytecode_target();
        let mut open_script_req: Option<(Ref, Option<usize>)> = None;

        // ── Header Row 1: Script selector, pin, open, copy, options ─────
        egui::Frame::new()
            .fill(theme::panel_dark())
            .inner_margin(egui::Margin::symmetric(6, 4))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;

                    let (cur_name, cur_class, cur_path) = target
                        .and_then(|r| {
                            self.game.doc.dom.get_by_ref(r).map(|inst| {
                                (
                                    inst.name.clone(),
                                    inst.class.as_str().to_string(),
                                    self.full_name(r),
                                )
                            })
                        })
                        .unwrap_or_else(|| {
                            ("No Script".to_string(), "Script".to_string(), String::new())
                        });

                    let icon_rect = ui.allocate_space(Vec2::splat(16.0)).1;
                    crate::icons::paint_class_icon(ui.painter(), icon_rect, &cur_class);

                    let scripts_menu_resp = egui::ComboBox::from_id_salt("bytecode_script_picker")
                        .selected_text(RichText::new(&cur_name).strong().size(12.5))
                        .width((ui.available_width() - 118.0).clamp(80.0, 230.0))
                        .show_ui(ui, |ui| {
                            let all_scripts = self.collect_place_scripts();
                            if all_scripts.is_empty() {
                                ui.label(
                                    RichText::new("No scripts in place")
                                        .color(theme::text_dim())
                                        .italics(),
                                );
                            } else {
                                for (r, name, path, is_open) in all_scripts {
                                    let label = if is_open {
                                        format!("{name}  •  {path}")
                                    } else {
                                        path
                                    };
                                    let sel = target == Some(r);
                                    if ui.selectable_label(sel, label).clicked() {
                                        self.bytecode_panel.inspect_script(r, true);
                                    }
                                }
                            }
                        });
                    if !cur_path.is_empty() {
                        scripts_menu_resp.response.on_hover_text(&cur_path);
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;

                        // Options gear popup (matches Output panel gear icon)
                        let opts_id = ui.make_persistent_id("bytecode_opts_menu");
                        let opts_open = egui::Popup::is_id_open(ui.ctx(), opts_id);
                        let opts_resp =
                            icon_btn(ui, "settings", opts_open, "Compiler & display options");
                        if opts_resp.clicked() {
                            egui::Popup::toggle_id(ui.ctx(), opts_id);
                        }
                        egui::Popup::menu(&opts_resp)
                            .id(opts_id)
                            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                            .show(|ui| {
                                ui.set_min_width(184.0);
                                ui.label(RichText::new("Debug Info").strong().small());
                                ui.horizontal(|ui| {
                                    for (lvl, name) in
                                        [(0, "G0 None"), (1, "G1 Lines"), (2, "G2 Full")]
                                    {
                                        if ui
                                            .selectable_label(
                                                self.bytecode_panel.opts.debug_level == lvl,
                                                name,
                                            )
                                            .clicked()
                                        {
                                            self.bytecode_panel.opts.debug_level = lvl;
                                        }
                                    }
                                });
                                ui.separator();
                                ui.label(RichText::new("Type Info").strong().small());
                                ui.horizontal(|ui| {
                                    for (lvl, name) in [(0, "T0 Native"), (1, "T1 All")] {
                                        if ui
                                            .selectable_label(
                                                self.bytecode_panel.opts.type_info_level == lvl,
                                                name,
                                            )
                                            .clicked()
                                        {
                                            self.bytecode_panel.opts.type_info_level = lvl;
                                        }
                                    }
                                });
                                ui.separator();
                                ui.label(RichText::new("Bytecode Sections").strong().small());
                                ui.checkbox(
                                    &mut self.bytecode_panel.opts.dump_source,
                                    "Interleave Source",
                                );
                                ui.checkbox(
                                    &mut self.bytecode_panel.opts.dump_lines,
                                    "Line Numbers",
                                );
                                ui.checkbox(
                                    &mut self.bytecode_panel.opts.dump_remarks,
                                    "Compiler Remarks",
                                );
                                ui.checkbox(
                                    &mut self.bytecode_panel.opts.dump_constants,
                                    "Constants Table",
                                );
                                ui.checkbox(
                                    &mut self.bytecode_panel.opts.dump_locals,
                                    "Local Live Ranges",
                                );
                                ui.checkbox(
                                    &mut self.bytecode_panel.opts.dump_types,
                                    "Type Annotations",
                                );
                                ui.separator();
                                ui.label(RichText::new("Native CodeGen Target").strong().small());
                                ui.horizontal_wrapped(|ui| {
                                    for t in NativeTarget::ALL {
                                        if ui
                                            .selectable_label(
                                                self.bytecode_panel.native_target == t,
                                                t.label(),
                                            )
                                            .clicked()
                                        {
                                            self.bytecode_panel.native_target = t;
                                        }
                                    }
                                });
                                ui.separator();
                                ui.checkbox(
                                    &mut self.bytecode_panel.follow_cursor,
                                    "Highlight Editor Cursor Line",
                                );
                                ui.checkbox(
                                    &mut self.bytecode_panel.auto_scroll_cursor,
                                    "Auto-Scroll to Cursor Line",
                                );
                            });

                        // Copy output button
                        let recently_copied = self
                            .bytecode_panel
                            .copied_at
                            .is_some_and(|t| t.elapsed() < Duration::from_secs(2));
                        let copy_tip = if recently_copied {
                            "Copied to clipboard"
                        } else {
                            "Copy output to clipboard"
                        };
                        let copy_icon = if recently_copied { "check" } else { "copy" };
                        if icon_btn(ui, copy_icon, recently_copied, copy_tip).clicked() {
                            if let Some(Ok(c)) = &self.bytecode_panel.cached {
                                ui.ctx().copy_text(c.raw_text.clone());
                                self.bytecode_panel.copied_at = Some(Instant::now());
                            }
                        }

                        // Jump / Open script button
                        if let Some(r) = target {
                            if icon_btn(ui, "file-code", false, "Open script in editor").clicked() {
                                open_script_req = Some((r, None));
                            }
                        }

                        // Pin / follow-active toggle
                        let is_pinned = self.bytecode_panel.pinned.is_some();
                        let pin_icon = if is_pinned { "pinned" } else { "pin" };
                        let pin_tip = if is_pinned {
                            "Pinned to this script (click to follow active script)"
                        } else {
                            "Following active script (click to pin)"
                        };
                        if icon_btn(ui, pin_icon, is_pinned, pin_tip).clicked() {
                            if is_pinned {
                                self.bytecode_panel.pinned = None;
                            } else {
                                self.bytecode_panel.pinned = target;
                            }
                        }
                    });
                });

                ui.add_space(3.0);

                // ── Header Row 2: View modes + O0/O1/O2 ─────────────────
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(3.0, 3.0);

                    for &mode in BytecodeViewMode::available() {
                        if pill_button(ui, mode.label(), self.bytecode_panel.view_mode == mode)
                            .clicked()
                        {
                            self.bytecode_panel.view_mode = mode;
                            self.bytecode_panel.selected_fn = None;
                            self.bytecode_panel.collapsed_fns.clear();
                            self.bytecode_panel.last_cursor_synced = None;
                        }
                    }

                    ui.separator();

                    for lvl in 0..=2u8 {
                        let lbl = match lvl {
                            0 => "O0",
                            1 => "O1",
                            _ => "O2",
                        };
                        let tip = match lvl {
                            0 => "Optimization 0: No optimization",
                            1 => "Optimization 1: Baseline (Studio edit default)",
                            _ => "Optimization 2: Full optimization + inlining (live default)",
                        };
                        if pill_button(ui, lbl, self.bytecode_panel.opts.opt_level == lvl)
                            .on_hover_text(tip)
                            .clicked()
                        {
                            self.bytecode_panel.opts.opt_level = lvl;
                        }
                    }
                });
            });

        // Empty state when no script is available
        let Some(script_ref) = target else {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(24.0);
                    ui.label(
                        RichText::new("No script selected")
                            .color(theme::text())
                            .strong()
                            .size(13.5),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Open a Script tab or select a Script in Explorer to inspect its Luau bytecode.",
                        )
                        .color(theme::text_dim())
                        .size(12.0),
                    );
                });
            });
            return;
        };

        // Read live buffer if open in Script Editor, otherwise DOM Source property.
        let (source, cursor_line) = if let Some(buf) = self.scripts.bufs.get(&script_ref) {
            (buf.text.clone(), Some(buf.last_cursor.0))
        } else {
            let s = match self.game.doc.prop(script_ref, "Source") {
                Some(Variant::String(s)) => s,
                _ => String::new(),
            };
            (s, None)
        };
        let script_name = self
            .game
            .doc
            .dom
            .get_by_ref(script_ref)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "Script".to_string());

        self.ensure_bytecode_compiled(script_ref, &source, &script_name);

        // ── Header Row 3: Function selector + Filter ────────────────────
        let fn_list: Vec<(usize, String, usize)> = match &self.bytecode_panel.cached {
            Some(Ok(c)) => c
                .functions
                .iter()
                .map(|f| (f.index, f.label.clone(), f.insn_count))
                .collect(),
            _ => Vec::new(),
        };

        if matches!(self.bytecode_panel.cached, Some(Ok(_))) {
            egui::Frame::new()
                .fill(theme::panel())
                .inner_margin(egui::Margin::symmetric(6, 3))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if fn_list.len() > 1 {
                            let cur_label = match self.bytecode_panel.selected_fn {
                                None => format!("All Functions ({})", fn_list.len()),
                                Some(idx) => fn_list
                                    .iter()
                                    .find(|(i, _, _)| *i == idx)
                                    .map(|(_, l, _)| l.clone())
                                    .unwrap_or_else(|| format!("Fn {idx}")),
                            };
                            egui::ComboBox::from_id_salt("bytecode_fn_picker")
                                .selected_text(RichText::new(cur_label).size(11.5))
                                .width(150.0)
                                .show_ui(ui, |ui| {
                                    if ui
                                        .selectable_label(
                                            self.bytecode_panel.selected_fn.is_none(),
                                            format!("All Functions ({})", fn_list.len()),
                                        )
                                        .clicked()
                                    {
                                        self.bytecode_panel.selected_fn = None;
                                    }
                                    for (idx, label, insns) in &fn_list {
                                        let text = format!("{label}  ({insns})");
                                        if ui
                                            .selectable_label(
                                                self.bytecode_panel.selected_fn == Some(*idx),
                                                text,
                                            )
                                            .clicked()
                                        {
                                            self.bytecode_panel.selected_fn = Some(*idx);
                                            self.bytecode_panel.collapsed_fns.remove(idx);
                                        }
                                    }
                                });
                        }

                        let filter_w = (ui.available_width() - 22.0).max(80.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.bytecode_panel.filter)
                                .hint_text("Filter opcodes, regs, symbols…")
                                .desired_width(filter_w)
                                .font(FontId::proportional(11.5)),
                        );
                        if !self.bytecode_panel.filter.is_empty()
                            && ui.small_button("×").on_hover_text("Clear filter").clicked()
                        {
                            self.bytecode_panel.filter.clear();
                        }
                    });
                });
        }

        // Thin divider
        let sep_rect = ui.allocate_space(Vec2::new(ui.available_width(), 1.0)).1;
        ui.painter().rect_filled(sep_rect, 0.0, theme::divider());

        // ── Main Content Area + Status Footer ───────────────────────────
        let footer_h = 22.0;
        let body_h = (ui.available_height() - footer_h).max(40.0);

        let mut footer_prefix = String::new();
        let mut footer_delta: Option<(String, bool)> = None;
        let mut footer_suffix = String::new();
        let mut jump_line_clicked: Option<usize> = None;
        let mut toggle_collapse_fn: Option<usize> = None;
        let mut collapse_all_req: Option<bool> = None;
        let mut copy_text_req: Option<String> = None;
        let mut synced_cursor_key: Option<(Ref, usize, BytecodeViewMode)> = None;

        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), body_h),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| match &self.bytecode_panel.cached {
                Some(Err(err)) => {
                    egui::Frame::new()
                        .fill(theme::panel())
                        .inner_margin(egui::Margin::same(12))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Compile Error")
                                        .color(theme::error())
                                        .strong()
                                        .size(13.0),
                                );
                                if ui
                                    .link(
                                        RichText::new(format!("Line {}", err.line))
                                            .color(theme::select())
                                            .size(12.0),
                                    )
                                    .on_hover_text("Jump to error in script editor")
                                    .clicked()
                                {
                                    jump_line_clicked = Some(err.line);
                                }
                            });
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(&err.message)
                                    .font(FontId::monospace(mono_px()))
                                    .color(theme::text()),
                            );
                        });
                    footer_prefix = format!("Compile error at line {}", err.line);
                }
                Some(Ok(compiled)) => {
                    if let Some(note) = &compiled.note {
                        egui::Frame::new()
                            .fill(theme::panel_dark())
                            .inner_margin(egui::Margin::symmetric(8, 4))
                            .show(ui, |ui| {
                                ui.label(RichText::new(note).color(theme::warn()).size(11.5));
                            });
                    }

                    let px = mono_px();
                    let row_h = (px * 1.38).round().max(15.0);
                    let font = FontId::monospace(px);
                    let bold_font = FontId::new(px, egui::FontFamily::Name("mono-bold".into()));
                    let pal = syntax_palette();
                    let query = self.bytecode_panel.filter.trim().to_ascii_lowercase();
                    let sel_fn = self.bytecode_panel.selected_fn;
                    let view_mode = self.bytecode_panel.view_mode;
                    let collapsed_fns = &self.bytecode_panel.collapsed_fns;
                    let highlight_line = self
                        .bytecode_panel
                        .follow_cursor
                        .then_some(cursor_line)
                        .flatten();

                    let visible: Vec<usize> = compiled
                        .lines
                        .iter()
                        .enumerate()
                        .filter(|(_, line)| {
                            if let Some(f) = sel_fn {
                                if line.fn_idx != Some(f) {
                                    return false;
                                }
                            }
                            if let Some(f) = line.fn_idx {
                                if !matches!(line.kind, LineKind::FuncHeader(_))
                                    && collapsed_fns.contains(&f)
                                {
                                    return false;
                                }
                            }
                            if !query.is_empty()
                                && !line.text.to_ascii_lowercase().contains(&query)
                            {
                                return false;
                            }
                            true
                        })
                        .map(|(i, _)| i)
                        .collect();

                    // Auto-scroll to matching cursor line only when cursor moves.
                    let mut target_scroll_y: Option<f32> = None;
                    if self.bytecode_panel.auto_scroll_cursor {
                        if let Some(ln) = cursor_line {
                            let cur_key = (script_ref, ln, view_mode);
                            if self.bytecode_panel.last_cursor_synced != Some(cur_key) {
                                synced_cursor_key = Some(cur_key);
                                if let Some(vis_pos) = visible.iter().position(|&idx| {
                                    compiled.lines[idx].source_line == Some(ln)
                                        && !matches!(
                                            compiled.lines[idx].kind,
                                            LineKind::FuncHeader(_)
                                        )
                                }) {
                                    let lead = (body_h * 0.22).max(row_h * 2.0);
                                    target_scroll_y = Some((vis_pos as f32 * row_h - lead).max(0.0));
                                }
                            }
                        }
                    }

                    let total_rows = visible.len();
                    let time_str = if compiled.compile_us >= 1000 {
                        format!("{:.2} ms", compiled.compile_us as f64 / 1000.0)
                    } else {
                        format!("{} µs", compiled.compile_us)
                    };
                    let opts = self.bytecode_panel.opts;
                    let target_tag =
                        if matches!(view_mode, BytecodeViewMode::Ir | BytecodeViewMode::Asm) {
                            format!(" · {}", self.bytecode_panel.native_target.label())
                        } else {
                            String::new()
                        };
                    footer_prefix = format!(
                        "{} B · {} fn · {} insns",
                        compiled.bytecode_size,
                        compiled.function_count,
                        compiled.instruction_count,
                    );
                    footer_delta =
                        format_o0_delta(compiled.instruction_count, compiled.baseline_o0);
                    footer_suffix = if total_rows != compiled.lines.len() {
                        format!(
                            "· O{} G{}{} · {} · {}/{} lines",
                            opts.opt_level,
                            opts.debug_level,
                            target_tag,
                            time_str,
                            total_rows,
                            compiled.lines.len(),
                        )
                    } else {
                        format!(
                            "· O{} G{}{} · {}",
                            opts.opt_level, opts.debug_level, target_tag, time_str,
                        )
                    };

                    if total_rows == 0 {
                        ui.add_space(16.0);
                        ui.centered_and_justified(|ui| {
                            ui.label(
                                RichText::new(if !query.is_empty() {
                                    "No matching lines."
                                } else {
                                    "(empty output)"
                                })
                                .color(theme::text_dim()),
                            );
                        });
                    } else {
                        let mut scroll = egui::ScrollArea::both()
                            .id_salt(("bytecode_scroll", script_ref, view_mode))
                            .auto_shrink([false, false]);
                        if let Some(y) = target_scroll_y {
                            scroll = scroll.vertical_scroll_offset(y);
                        }
                        scroll.show_rows(ui, row_h, total_rows, |ui, range| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            let min_w = ui.available_width();
                            let multi_fn = compiled.functions.len() > 1;
                            for vis_idx in range {
                                let line = &compiled.lines[visible[vis_idx]];
                                let is_header = matches!(line.kind, LineKind::FuncHeader(_));
                                let fn_collapsed = match line.kind {
                                    LineKind::FuncHeader(f) => collapsed_fns.contains(&f),
                                    _ => false,
                                };
                                let is_cursor_match = highlight_line.is_some()
                                    && line.source_line == highlight_line
                                    && !is_header;

                                let job = layout_line(
                                    line,
                                    view_mode,
                                    &font,
                                    &bold_font,
                                    &pal,
                                    fn_collapsed,
                                );
                                let galley = ui.painter().layout_job(job);
                                let badge_extra = if is_header { 96.0 } else { 16.0 };
                                let w = (galley.size().x + badge_extra).max(min_w);
                                let interactive = is_header || line.source_line.is_some();
                                let sense = if interactive {
                                    Sense::click()
                                } else {
                                    Sense::click()
                                };
                                let (rect, resp) =
                                    ui.allocate_exact_size(Vec2::new(w, row_h), sense);

                                let bg = if is_cursor_match {
                                    Some(pal.cursor_bg)
                                } else if resp.hovered() && interactive {
                                    Some(theme::hover_bg())
                                } else {
                                    match line.kind {
                                        LineKind::FuncHeader(_) => Some(pal.header_bg),
                                        LineKind::Source(_) => Some(pal.source_bg),
                                        LineKind::BytecodeAnnotation => Some(pal.bc_ann_bg),
                                        LineKind::Remark => Some(pal.remark_bg),
                                        _ => None,
                                    }
                                };
                                if let Some(fill) = bg {
                                    ui.painter().rect_filled(rect, 0.0, fill);
                                }
                                if is_cursor_match {
                                    let bar = egui::Rect::from_min_size(
                                        rect.min,
                                        Vec2::new(2.5, rect.height()),
                                    );
                                    ui.painter().rect_filled(bar, 0.0, theme::select());
                                }
                                let text_pos = egui::pos2(
                                    rect.min.x + 8.0,
                                    rect.center().y - galley.size().y * 0.5,
                                );
                                ui.painter().galley(text_pos, galley, pal.text);

                                // Right-aligned instruction count badge on function headers.
                                if let LineKind::FuncHeader(fn_i) = line.kind {
                                    if let Some(fe) =
                                        compiled.functions.iter().find(|f| f.index == fn_i)
                                    {
                                        let badge = if fn_collapsed {
                                            format!("{} insns (folded)", fe.insn_count)
                                        } else {
                                            format!("{} insns", fe.insn_count)
                                        };
                                        let badge_x = rect.min.x + min_w - 8.0;
                                        ui.painter().text(
                                            egui::pos2(badge_x, rect.center().y),
                                            egui::Align2::RIGHT_CENTER,
                                            badge,
                                            FontId::proportional(11.0),
                                            pal.dim,
                                        );
                                    }
                                }

                                // Left-click: collapse function header OR jump to source line.
                                if resp.clicked() {
                                    if let LineKind::FuncHeader(fn_i) = line.kind {
                                        toggle_collapse_fn = Some(fn_i);
                                    } else if let Some(ln) = line.source_line {
                                        jump_line_clicked = Some(ln);
                                    }
                                }

                                // Hover tooltip: opcode docs + jump hint.
                                if resp.hovered() {
                                    let op_doc = line.opcode.as_deref().and_then(|op| {
                                        opcode_doc(op).map(|doc| (op, doc))
                                    });
                                    if let Some((op, doc)) = op_doc {
                                        resp.clone().on_hover_ui(|ui| {
                                            ui.set_max_width(340.0);
                                            ui.horizontal_wrapped(|ui| {
                                                ui.label(
                                                    RichText::new(op)
                                                        .font(FontId::monospace(12.0))
                                                        .color(opcode_color(op, &pal))
                                                        .strong(),
                                                );
                                                ui.label(RichText::new("—").color(theme::text_dim()));
                                                ui.label(RichText::new(doc).size(12.0));
                                            });
                                            if let Some(ln) = line.source_line {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "Click to jump to line {ln}"
                                                    ))
                                                    .color(theme::text_dim())
                                                    .small(),
                                                );
                                            }
                                        });
                                    } else if let LineKind::FuncHeader(_) = line.kind {
                                        let tip = if fn_collapsed {
                                            "Click to expand function"
                                        } else {
                                            "Click to collapse function"
                                        };
                                        resp.clone().on_hover_text(tip);
                                    }
                                }

                                // Right-click context menu: Copy Line / Copy Function / Copy All / Jump / Fold.
                                resp.context_menu(|ui| {
                                    if ui.button("Copy Line").clicked() {
                                        copy_text_req = Some(line.text.clone());
                                        ui.close();
                                    }
                                    if let Some(fn_i) = line.fn_idx {
                                        if ui.button("Copy Function").clicked() {
                                            let fn_text: String = compiled
                                                .lines
                                                .iter()
                                                .filter(|l| l.fn_idx == Some(fn_i))
                                                .map(|l| l.text.as_str())
                                                .collect::<Vec<_>>()
                                                .join("\n");
                                            copy_text_req = Some(fn_text);
                                            ui.close();
                                        }
                                    }
                                    if ui.button("Copy All").clicked() {
                                        copy_text_req = Some(compiled.raw_text.clone());
                                        ui.close();
                                    }
                                    if let Some(ln) = line.source_line {
                                        ui.separator();
                                        if ui.button(format!("Jump to Line {ln}")).clicked() {
                                            jump_line_clicked = Some(ln);
                                            ui.close();
                                        }
                                    }
                                    if multi_fn {
                                        ui.separator();
                                        if ui.button("Collapse All Functions").clicked() {
                                            collapse_all_req = Some(true);
                                            ui.close();
                                        }
                                        if ui.button("Expand All Functions").clicked() {
                                            collapse_all_req = Some(false);
                                            ui.close();
                                        }
                                    }
                                });
                            }
                        });
                    }
                }
                None => {}
            },
        );

        // ── Status Footer ───────────────────────────────────────────────
        let foot_sep = ui.allocate_space(Vec2::new(ui.available_width(), 1.0)).1;
        ui.painter().rect_filled(foot_sep, 0.0, theme::divider());
        egui::Frame::new()
            .fill(theme::panel_dark())
            .inner_margin(egui::Margin::symmetric(8, 2))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.label(
                        RichText::new(&footer_prefix)
                            .color(theme::text_dim())
                            .size(11.0),
                    );
                    if let Some((delta_str, improved)) = &footer_delta {
                        let col = if *improved {
                            theme::success()
                        } else {
                            theme::warn()
                        };
                        ui.label(RichText::new(delta_str).color(col).size(11.0));
                    }
                    if !footer_suffix.is_empty() {
                        ui.label(
                            RichText::new(&footer_suffix)
                                .color(theme::text_dim())
                                .size(11.0),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let pin_lbl = if self.bytecode_panel.pinned.is_some() {
                            "Pinned"
                        } else {
                            "Auto"
                        };
                        ui.label(RichText::new(pin_lbl).color(theme::text_dim()).size(11.0));
                    });
                });
            });

        // Apply deferred mutations
        if let Some(k) = synced_cursor_key {
            self.bytecode_panel.last_cursor_synced = Some(k);
        }
        if let Some(fn_i) = toggle_collapse_fn {
            if !self.bytecode_panel.collapsed_fns.remove(&fn_i) {
                self.bytecode_panel.collapsed_fns.insert(fn_i);
            }
        }
        if let Some(collapse) = collapse_all_req {
            if collapse {
                if let Some(Ok(c)) = &self.bytecode_panel.cached {
                    for f in &c.functions {
                        self.bytecode_panel.collapsed_fns.insert(f.index);
                    }
                }
            } else {
                self.bytecode_panel.collapsed_fns.clear();
            }
        }
        if let Some(text) = copy_text_req {
            ui.ctx().copy_text(text);
            self.bytecode_panel.copied_at = Some(Instant::now());
        }
        if let Some(ln) = jump_line_clicked {
            self.open_script.push(script_ref);
            self.scripts.goto.insert(script_ref, ln);
        } else if let Some((r, ln)) = open_script_req {
            self.open_script.push(r);
            if let Some(l) = ln {
                self.scripts.goto.insert(r, l);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_functions_source_remarks_and_instructions() {
        let sample = "\
Function 0 (foo):
    1: local function foo(x)
    2:     return x + 1
REMARK inlining
2: L0: ADDK R0 R0 K0 [1]
2: RETURN R0 2

Function 1 (main):
    4: return foo(5)
4: LOADN R0 6
4: RETURN R0 2
";
        let (lines, fns) = parse_bytecode_lines(sample);
        assert_eq!(fns.len(), 2);
        assert_eq!(fns[0].label, "Fn 0: foo");
        assert_eq!(fns[0].insn_count, 2);
        assert_eq!(fns[1].label, "Fn 1: main");
        assert_eq!(fns[1].insn_count, 2);
        assert!(lines
            .iter()
            .any(|l| matches!(l.kind, LineKind::Source(2)) && l.source_line == Some(2)));
        assert!(lines
            .iter()
            .any(|l| matches!(l.kind, LineKind::Remark) && l.source_line == Some(2)));
        assert!(lines.iter().any(|l| {
            matches!(l.kind, LineKind::Instruction)
                && l.source_line == Some(2)
                && l.opcode.as_deref() == Some("ADDK")
        }));
    }

    #[test]
    fn parses_annotated_native_asm_with_source_lines() {
        let sample = "\
; function stepVelocity($arg0, $arg1, $arg2) line 6
.L11:
;    7:   local damped = vel * (1 - drag * dt)
; 7: MUL R5 R1 R2
  vmulsd xmm0,xmm0,xmm1
";
        let (lines, fns) = parse_native_lines(sample, false);
        assert_eq!(fns.len(), 1);
        assert_eq!(fns[0].insn_count, 1);
        assert!(lines
            .iter()
            .any(|l| matches!(l.kind, LineKind::Source(7)) && l.source_line == Some(7)));
        assert!(lines.iter().any(|l| {
            matches!(l.kind, LineKind::BytecodeAnnotation)
                && l.source_line == Some(7)
                && l.opcode.as_deref() == Some("MUL")
        }));
        assert!(lines
            .iter()
            .any(|l| matches!(l.kind, LineKind::Instruction) && l.source_line == Some(7)));
    }

    #[test]
    fn opcode_docs_and_o0_delta() {
        assert!(opcode_doc("FORNPREP").is_some());
        assert!(opcode_doc("SUBRK").is_some());
        assert!(opcode_doc("CHECK_TAG").is_some());
        assert!(opcode_doc("FALLBACK_ADD").is_some());
        assert_eq!(
            format_o0_delta(55, Some((75, 800))),
            Some(("(-20 vs O0, -27%)".to_string(), true))
        );
    }

    #[test]
    fn tab_bytecode_places_and_round_trips() {
        let mut dock = crate::app::default_dock();
        let panels = crate::panels::Panels::default();
        crate::panels::place(&mut dock, crate::app::Tab::Bytecode, &panels.homes);
        assert!(dock.find_tab(&crate::app::Tab::Bytecode).is_some());

        let saved = crate::layout_store::SavedTab::from_tab(&crate::app::Tab::Bytecode)
            .expect("Bytecode tab serializes");
        assert_eq!(saved.to_tab(), Some(crate::app::Tab::Bytecode));
    }
}
