//! Luau bytecode, optimization remarks, and native CodeGen (IR / ASM)
//! inspection for rustudio's Bytecode dock.
//!
//! Uses Roblox Studio's compiler configuration (`Vector3.new`, `Vector3`,
//! Roblox mutable globals) via `luau_compile_dump` in vendored `luau0-src`,
//! and on desktop builds `luau_codegen_get_assembly` for IR / native assembly.

use std::ffi::{c_void, CString};
use std::os::raw::{c_char, c_int};
use std::ptr;

use rustudio_core::time::Instant;

pub const DUMP_CODE: u32 = 1 << 0;
pub const DUMP_LINES: u32 = 1 << 1;
pub const DUMP_SOURCE: u32 = 1 << 2;
pub const DUMP_LOCALS: u32 = 1 << 3;
pub const DUMP_REMARKS: u32 = 1 << 4;
pub const DUMP_TYPES: u32 = 1 << 5;
pub const DUMP_CONSTANTS: u32 = 1 << 6;

#[repr(C)]
struct LuauBytecodeDumpResult {
    ok: c_int,
    dump: *mut c_char,
    dump_size: usize,
    remarks: *mut c_char,
    remarks_size: usize,
    bytecode: *mut u8,
    bytecode_size: usize,
    error: *mut c_char,
    error_size: usize,
    error_line: u32,
    function_count: u32,
    instruction_count: usize,
    annotator: *mut c_void,
}

#[allow(improper_ctypes)]
unsafe extern "C" {
    fn luau_compile_dump(
        source: *const c_char,
        size: usize,
        options: *mut mlua::ffi::lua_CompileOptions,
        dump_flags: u32,
        out: *mut LuauBytecodeDumpResult,
    );
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn luau_dump_annotate(
        annotator: *mut c_void,
        fid: c_int,
        instpos: c_int,
        outlen: *mut usize,
    ) -> *const c_char;
    fn luau_free_dump(res: *mut LuauBytecodeDumpResult);
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
type CodegenAnnotatorFn =
    unsafe extern "C" fn(*mut c_void, c_int, c_int, *mut usize) -> *const c_char;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(improper_ctypes)]
unsafe extern "C" {
    fn luau_codegen_get_assembly(
        state: *mut mlua::ffi::lua_State,
        idx: c_int,
        target: c_int,
        include_ir: c_int,
        include_asm: c_int,
        include_ir_types: c_int,
        annotator: Option<CodegenAnnotatorFn>,
        annotator_ctx: *mut c_void,
        outsize: *mut usize,
    ) -> *mut c_char;
    fn luau_codegen_free(ptr: *mut c_char);
}

/// Compiler & dump options exposed by the Bytecode dock toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BytecodeDumpOptions {
    /// 0 = none, 1 = baseline (Studio edit), 2 = aggressive (inlining / live).
    pub opt_level: u8,
    /// 0 = none, 1 = lines + names, 2 = full locals + upvalues.
    pub debug_level: u8,
    /// 0 = native modules only, 1 = all modules.
    pub type_info_level: u8,
    pub dump_code: bool,
    pub dump_lines: bool,
    pub dump_source: bool,
    pub dump_locals: bool,
    pub dump_remarks: bool,
    pub dump_types: bool,
    pub dump_constants: bool,
}

impl Default for BytecodeDumpOptions {
    fn default() -> Self {
        Self {
            opt_level: 2,
            debug_level: 1,
            type_info_level: 1,
            dump_code: true,
            dump_lines: true,
            dump_source: true,
            dump_locals: false,
            dump_remarks: true,
            dump_types: false,
            dump_constants: false,
        }
    }
}

impl BytecodeDumpOptions {
    pub fn dump_flags(&self) -> u32 {
        let mut f = 0u32;
        if self.dump_code {
            f |= DUMP_CODE;
        }
        if self.dump_lines {
            f |= DUMP_LINES;
        }
        if self.dump_source {
            f |= DUMP_SOURCE;
        }
        if self.dump_locals {
            f |= DUMP_LOCALS;
        }
        if self.dump_remarks {
            f |= DUMP_REMARKS;
        }
        if self.dump_types {
            f |= DUMP_TYPES;
        }
        if self.dump_constants {
            f |= DUMP_CONSTANTS;
        }
        f
    }
}

/// Target architecture for Luau native CodeGen disassembly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum NativeTarget {
    #[default]
    Host,
    X64SystemV,
    X64Windows,
    Arm64,
}

impl NativeTarget {
    pub const ALL: [NativeTarget; 4] = [
        NativeTarget::Host,
        NativeTarget::X64SystemV,
        NativeTarget::X64Windows,
        NativeTarget::Arm64,
    ];

    pub fn label(self) -> &'static str {
        match self {
            NativeTarget::Host => "Host",
            NativeTarget::X64SystemV => "x86_64 SysV",
            NativeTarget::X64Windows => "x86_64 Win64",
            NativeTarget::Arm64 => "ARM64",
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn ffi_code(self) -> c_int {
        match self {
            NativeTarget::Host => 0,
            NativeTarget::Arm64 => 1,
            NativeTarget::X64Windows => 3,
            NativeTarget::X64SystemV => 4,
        }
    }
}

/// Successful compilation + dump output.
#[derive(Debug, Clone)]
pub struct BytecodeDumpOutput {
    pub dump: String,
    pub remarks: String,
    pub bytecode: Vec<u8>,
    pub function_count: u32,
    pub instruction_count: usize,
    pub compile_us: u64,
}

/// Parse or compile error reported by Luau.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BytecodeCompileError {
    pub line: usize,
    pub message: String,
}

fn copy_utf8(ptr: *const c_char, len: usize) -> String {
    if ptr.is_null() || len == 0 {
        return String::new();
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) };
    String::from_utf8_lossy(bytes).into_owned()
}

/// Compiles `source` with Roblox Studio's Luau compiler configuration and
/// returns the disassembled bytecode, optimization remarks, raw bytecode, and
/// compilation statistics.
pub fn compile_dump(
    source: &str,
    opts: &BytecodeDumpOptions,
) -> Result<BytecodeDumpOutput, BytecodeCompileError> {
    crate::runtime::luau_flags();

    let vec_lib = c"Vector3";
    let vec_ctor = c"new";
    let vec_type = c"Vector3";
    // Same Roblox mutable globals list as `bytecode_cache::compiler()`.
    let mutable_globals: [*const c_char; 9] = [
        c"Game".as_ptr(),
        c"Workspace".as_ptr(),
        c"_G".as_ptr(),
        c"game".as_ptr(),
        c"plugin".as_ptr(),
        c"script".as_ptr(),
        c"shared".as_ptr(),
        c"workspace".as_ptr(),
        ptr::null(),
    ];

    let mut c_opts = mlua::ffi::lua_CompileOptions::default();
    c_opts.optimizationLevel = opts.opt_level.min(2) as c_int;
    c_opts.debugLevel = opts.debug_level.min(2) as c_int;
    c_opts.typeInfoLevel = opts.type_info_level.min(1) as c_int;
    c_opts.vectorLib = vec_lib.as_ptr();
    c_opts.vectorCtor = vec_ctor.as_ptr();
    c_opts.vectorType = vec_type.as_ptr();
    c_opts.mutableGlobals = mutable_globals.as_ptr();

    // Always request Dump_Remarks so the Remarks view stays populated even if
    // the user hides inline remarks in the Bytecode view.
    let flags = opts.dump_flags();
    let t0 = Instant::now();

    let mut raw = LuauBytecodeDumpResult {
        ok: 0,
        dump: ptr::null_mut(),
        dump_size: 0,
        remarks: ptr::null_mut(),
        remarks_size: 0,
        bytecode: ptr::null_mut(),
        bytecode_size: 0,
        error: ptr::null_mut(),
        error_size: 0,
        error_line: 0,
        function_count: 0,
        instruction_count: 0,
        annotator: ptr::null_mut(),
    };

    unsafe {
        luau_compile_dump(
            source.as_ptr() as *const c_char,
            source.len(),
            &mut c_opts,
            flags,
            &mut raw,
        );
    }

    let compile_us = t0.elapsed().as_micros() as u64;

    let res = if raw.ok != 0 {
        let dump = copy_utf8(raw.dump, raw.dump_size);
        let remarks = copy_utf8(raw.remarks, raw.remarks_size);
        let bytecode = if raw.bytecode.is_null() || raw.bytecode_size == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(raw.bytecode, raw.bytecode_size) }.to_vec()
        };
        Ok(BytecodeDumpOutput {
            dump,
            remarks,
            bytecode,
            function_count: raw.function_count,
            instruction_count: raw.instruction_count,
            compile_us,
        })
    } else {
        let message = copy_utf8(raw.error, raw.error_size);
        Err(BytecodeCompileError {
            line: (raw.error_line as usize).max(1),
            message: if message.is_empty() {
                "Compilation failed".to_string()
            } else {
                message
            },
        })
    };

    unsafe {
        luau_free_dump(&mut raw);
    }

    // If Dump_Remarks wasn't set in `flags` (user toggled off inline remarks),
    // still allow callers to request source remarks separately via compile_remarks().
    res
}

/// Compiles `source` specifically for the Source Remarks view (always enables
/// `DUMP_REMARKS` + `DUMP_SOURCE` without modifying the user's Bytecode flags).
pub fn compile_source_remarks(
    source: &str,
    opt_level: u8,
    debug_level: u8,
    type_info_level: u8,
) -> Result<String, BytecodeCompileError> {
    let opts = BytecodeDumpOptions {
        opt_level,
        debug_level,
        type_info_level,
        dump_code: false,
        dump_lines: false,
        dump_source: true,
        dump_locals: false,
        dump_remarks: true,
        dump_types: false,
        dump_constants: false,
    };
    compile_dump(source, &opts).map(|o| o.remarks)
}

/// Whether native CodeGen (IR / ASM) disassembly is supported on this platform.
pub const fn native_disasm_supported() -> bool {
    !cfg!(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))
}

/// Generates Luau CodeGen IR and/or native assembly text from compiled bytecode.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
fn compile_native_disasm_inner(
    bytecode: &[u8],
    chunk_name: &str,
    target: NativeTarget,
    include_ir: bool,
    include_asm: bool,
    include_ir_types: bool,
    annotator_ctx: *mut c_void,
) -> Result<String, String> {
    if bytecode.is_empty() {
        return Ok(String::new());
    }
    crate::runtime::luau_flags();
    let lua = mlua::Lua::new();
    let cname = CString::new(format!("={}", chunk_name.replace('\0', "")))
        .unwrap_or_else(|_| CString::new("=script").unwrap());

    let mut out: Result<String, String> = Ok(String::new());
    let ann_fn: Option<CodegenAnnotatorFn> = if annotator_ctx.is_null() {
        None
    } else {
        Some(luau_dump_annotate)
    };
    unsafe {
        lua.exec_raw::<()>((), |state| {
            let status = mlua::ffi::luau_load(
                state,
                cname.as_ptr(),
                bytecode.as_ptr() as *const c_char,
                bytecode.len(),
                0,
            );
            if status != 0 {
                let mut len = 0usize;
                let msg = mlua::ffi::lua_tolstring(state, -1, &mut len);
                let s = copy_utf8(msg, len);
                mlua::ffi::lua_pop(state, 1);
                out = Err(if s.is_empty() {
                    "Failed to load bytecode for native disassembly".to_string()
                } else {
                    s
                });
                return;
            }

            let mut outsize = 0usize;
            let ptr = luau_codegen_get_assembly(
                state,
                -1,
                target.ffi_code(),
                c_int::from(include_ir),
                c_int::from(include_asm),
                c_int::from(include_ir_types),
                ann_fn,
                annotator_ctx,
                &mut outsize,
            );
            mlua::ffi::lua_pop(state, 1);

            if ptr.is_null() {
                out = Ok(String::new());
                return;
            }
            let text = copy_utf8(ptr, outsize);
            luau_codegen_free(ptr);
            out = Ok(text);
        })
    }
    .map_err(|e| e.to_string())?;
    out
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub fn compile_native_disasm(
    bytecode: &[u8],
    chunk_name: &str,
    target: NativeTarget,
    include_ir: bool,
    include_asm: bool,
    include_ir_types: bool,
) -> Result<String, String> {
    compile_native_disasm_inner(
        bytecode,
        chunk_name,
        target,
        include_ir,
        include_asm,
        include_ir_types,
        ptr::null_mut(),
    )
}

/// Compiles `source` and produces Luau CodeGen IR and/or native assembly annotated
/// with the originating Luau source lines and bytecode instructions.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub fn compile_native_disasm_annotated(
    source: &str,
    opts: &BytecodeDumpOptions,
    chunk_name: &str,
    target: NativeTarget,
    include_ir: bool,
    include_asm: bool,
    include_ir_types: bool,
) -> Result<(BytecodeDumpOutput, Result<String, String>), BytecodeCompileError> {
    crate::runtime::luau_flags();

    let vec_lib = c"Vector3";
    let vec_ctor = c"new";
    let vec_type = c"Vector3";
    let mutable_globals: [*const c_char; 9] = [
        c"Game".as_ptr(),
        c"Workspace".as_ptr(),
        c"_G".as_ptr(),
        c"game".as_ptr(),
        c"plugin".as_ptr(),
        c"script".as_ptr(),
        c"shared".as_ptr(),
        c"workspace".as_ptr(),
        ptr::null(),
    ];

    let mut c_opts = mlua::ffi::lua_CompileOptions::default();
    c_opts.optimizationLevel = opts.opt_level.min(2) as c_int;
    c_opts.debugLevel = opts.debug_level.min(2) as c_int;
    c_opts.typeInfoLevel = opts.type_info_level.min(1) as c_int;
    c_opts.vectorLib = vec_lib.as_ptr();
    c_opts.vectorCtor = vec_ctor.as_ptr();
    c_opts.vectorType = vec_type.as_ptr();
    c_opts.mutableGlobals = mutable_globals.as_ptr();

    let mut flags = DUMP_CODE | DUMP_LINES;
    if opts.dump_source {
        flags |= DUMP_SOURCE;
    }

    let t0 = Instant::now();
    let mut raw = LuauBytecodeDumpResult {
        ok: 0,
        dump: ptr::null_mut(),
        dump_size: 0,
        remarks: ptr::null_mut(),
        remarks_size: 0,
        bytecode: ptr::null_mut(),
        bytecode_size: 0,
        error: ptr::null_mut(),
        error_size: 0,
        error_line: 0,
        function_count: 0,
        instruction_count: 0,
        annotator: ptr::null_mut(),
    };

    unsafe {
        luau_compile_dump(
            source.as_ptr() as *const c_char,
            source.len(),
            &mut c_opts,
            flags,
            &mut raw,
        );
    }

    if raw.ok == 0 {
        let message = copy_utf8(raw.error, raw.error_size);
        let line = (raw.error_line as usize).max(1);
        unsafe { luau_free_dump(&mut raw) };
        return Err(BytecodeCompileError {
            line,
            message: if message.is_empty() {
                "Compilation failed".to_string()
            } else {
                message
            },
        });
    }

    let bytecode = if raw.bytecode.is_null() || raw.bytecode_size == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(raw.bytecode, raw.bytecode_size) }.to_vec()
    };

    let native_res = compile_native_disasm_inner(
        &bytecode,
        chunk_name,
        target,
        include_ir,
        include_asm,
        include_ir_types,
        raw.annotator,
    );

    let compile_us = t0.elapsed().as_micros() as u64;
    let dump_out = BytecodeDumpOutput {
        dump: copy_utf8(raw.dump, raw.dump_size),
        remarks: String::new(),
        bytecode,
        function_count: raw.function_count,
        instruction_count: raw.instruction_count,
        compile_us,
    };

    unsafe { luau_free_dump(&mut raw) };
    Ok((dump_out, native_res))
}

#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub fn compile_native_disasm(
    _bytecode: &[u8],
    _chunk_name: &str,
    _target: NativeTarget,
    _include_ir: bool,
    _include_asm: bool,
    _include_ir_types: bool,
) -> Result<String, String> {
    Err("Native CodeGen disassembly is unavailable on this platform.".to_string())
}

#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub fn compile_native_disasm_annotated(
    source: &str,
    opts: &BytecodeDumpOptions,
    _chunk_name: &str,
    _target: NativeTarget,
    _include_ir: bool,
    _include_asm: bool,
    _include_ir_types: bool,
) -> Result<(BytecodeDumpOutput, Result<String, String>), BytecodeCompileError> {
    let out = compile_dump(source, opts)?;
    Ok((
        out,
        Err("Native CodeGen disassembly is unavailable on this platform.".to_string()),
    ))
}

/// Formats raw Luau bytecode bytes as a classic 16-byte-per-row hex + ASCII dump.
pub fn format_hex_dump(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(bytes.len() * 4);
    for (row, chunk) in bytes.chunks(16).enumerate() {
        let offset = row * 16;
        out.push_str(&format!("{offset:06x}  "));
        for i in 0..16 {
            if i == 8 {
                out.push(' ');
            }
            if let Some(b) = chunk.get(i) {
                out.push_str(&format!("{b:02x} "));
            } else {
                out.push_str("   ");
            }
        }
        out.push_str(" |");
        for &b in chunk {
            let ch = if (0x20..=0x7e).contains(&b) { b as char } else { '.' };
            out.push(ch);
        }
        out.push_str("|\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_and_dumps_luau_bytecode() {
        let src = "local function add(a: number, b: number): number\n    return a + b\nend\nreturn add(2, 3)\n";
        let out = compile_dump(src, &BytecodeDumpOptions::default()).expect("compile ok");
        assert!(out.function_count >= 1);
        assert!(out.instruction_count > 0);
        assert!(!out.bytecode.is_empty());
        assert!(out.dump.contains("Function "), "dump:\n{}", out.dump);
        assert!(out.dump.contains("RETURN"), "dump:\n{}", out.dump);
    }

    #[test]
    fn optimization_level_changes_output() {
        let src = "local function sq(x) return x * x end\nreturn sq(7)\n";
        let o0 = compile_dump(src, &BytecodeDumpOptions { opt_level: 0, ..Default::default() })
            .expect("o0");
        let o2 = compile_dump(src, &BytecodeDumpOptions { opt_level: 2, ..Default::default() })
            .expect("o2");
        assert_ne!(o0.dump, o2.dump);
        assert!(
            o2.remarks.contains("-- remark:") || o2.dump.contains("REMARK"),
            "expected optimization remark at O2, got:\n{}\n{}",
            o2.dump,
            o2.remarks
        );
    }

    #[test]
    fn folds_roblox_vector3_constructor() {
        let src = "local v = Vector3.new(1, 2, 3)\nreturn v\n";
        let out = compile_dump(src, &BytecodeDumpOptions { opt_level: 2, ..Default::default() })
            .expect("vector3");
        // With Roblox's Vector3.new vector ctor configured, constant Vector3 folds to LOADK vector constant.
        assert!(
            out.dump.contains("LOADK") && out.dump.contains("1, 2, 3"),
            "expected folded Vector3 constant in dump:\n{}",
            out.dump
        );
    }

    #[test]
    fn reports_syntax_error_with_line() {
        let src = "local x = 1\nlocal y = )\n";
        let err = compile_dump(src, &BytecodeDumpOptions::default()).unwrap_err();
        assert_eq!(err.line, 2);
        assert!(!err.message.is_empty());
    }

    #[test]
    fn formats_hex_dump() {
        let hex = format_hex_dump(&[0x06, 0x03, b'h', b'i']);
        assert!(hex.starts_with("000000  06 03 68 69 "));
        assert!(hex.contains("|..hi|"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn generates_native_ir_and_asm() {
        let src = "--!native\nlocal function dot(ax: number, ay: number, bx: number, by: number): number\n    return ax * bx + ay * by\nend\nreturn dot(1, 2, 3, 4)\n";
        let out = compile_dump(src, &BytecodeDumpOptions::default()).expect("compile");
        let ir = compile_native_disasm(&out.bytecode, "dot", NativeTarget::Host, true, false, true)
            .expect("ir");
        assert!(ir.contains("bb_"), "expected IR basic blocks:\n{ir}");
        let asm = compile_native_disasm(&out.bytecode, "dot", NativeTarget::X64SystemV, false, true, false)
            .expect("asm");
        assert!(!asm.is_empty(), "expected non-empty x64 asm");

        let (_, ann_asm) = compile_native_disasm_annotated(
            src,
            &BytecodeDumpOptions::default(),
            "dot",
            NativeTarget::X64SystemV,
            false,
            true,
            false,
        )
        .expect("annotated compile");
        let ann_asm = ann_asm.expect("annotated asm");
        assert!(
            ann_asm.contains("; 3:") && ann_asm.contains("MUL"),
            "expected bytecode/source annotation inside asm:\n{ann_asm}"
        );
    }
}
