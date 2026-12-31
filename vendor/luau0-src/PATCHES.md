# luau0-src, rustudio patches

`luau/` is Luau (MIT, `LICENSE`). rustudio's changes are marked
`rustudio:` in the source.

## lua_hostcall (2026-11-09)

`luau/VM/include/lua.h`, `luau/VM/src/ldo.cpp`: a new
`lua_hostcall(L, delta)` adds `delta` (+1 to enter, −1 to leave) to the
thread's C-call depth.

Why: rustudio's fast paths for engine methods (`src/cmeta.rs`) run their
own code directly inside a C function that has a continuation. Luau
would count a Lua call made from there as yieldable, so a script `pcall`
inside it could yield and schedule a re-entry the host isn't ready for.
Marking that stretch as a host call makes Lua called from it never
yieldable, as from an ordinary C function.

## luau_load reports errors raised while loading (2026-12-02)

`luau/VM/src/lvmload.cpp`: an error raised inside the loader other than
out-of-memory (malformed bytecode, e.g. a constant table keyed by a nil
constant: "table index is nil") makes `luau_load` fail with
`"<chunk>: <message>"`, the stack as it was plus that message.

Why: upstream asserts only OOM can happen there and, in a release build,
returns success with the error string where the closure should be.
mlua's native-code compile then read the string as a closure and
segfaulted in `Luau::CodeGen::compileInternal`; without native code the
"function" was a string. Seen with a game's LocalScript whose
bytecode had been through a lossy UTF-8 conversion.

## luau_load checks the bytecode's structure (2026-12-05)

`luau/VM/src/lvmload.cpp`: every read is bounds-checked, and every count,
string id, proto id, constant index, opcode and instruction length is
checked before it sizes an allocation or indexes a table. So is the type
info layout native code generation relies on. A chunk that fails a check
doesn't load: `luau_load` fails with `"<chunk>: malformed bytecode
(<what>)"` (the error path of the patch above).

Why: upstream trusts bytecode. A game's compiled LocalScript stored in a
place file through a lossy UTF-8 conversion (every invalid byte widened
to EF BF BD) had the loader index its string table out of range: Play
died with SIGSEGV in `loadsafe` (2026-12-05, gdb). Only the structure is
checked; like upstream, instruction operands (registers, jump targets,
constant indices) are still trusted when the code runs.

## MSVC builds unwind C++ exceptions (2026-12-05)

`src/lib.rs`: an MSVC-style compiler (cl.exe, clang-cl) gets `/EHs`.

Why: Luau's errors are C++ exceptions, and the VM frees temporaries in
destructors as an error unwinds (`lvmload.cpp` `TempBuffer`). cc passes
no `/EH` flag, and cl.exe without one catches the exception but runs no
destructors in the frames it leaves. A malformed chunk failing to load
while it held a constant table's `nilKeys` buffer leaked it, and
`lua_close` failed `close_state`'s `g->freepages[i] == NULL` assert:
the engine tests died on Windows with STATUS_BREAKPOINT in
`damaged_bytecode_fails_the_load` (reproduced with cl.exe 19.52 under
wine). `/EHs` without `c` also lets an `extern "C"` function (the whole
`lua_*` API) throw, the same unwinding GCC and Clang give elsewhere.

## luau_compile_dump and luau_codegen_get_assembly (2026-12-04)

`luau/Compiler/include/luacode.h`, `luau/Compiler/src/lcode.cpp`: `luau_compile_dump` /
`luau_free_dump` expose `Luau::BytecodeBuilder`'s built-in disassembler (`dumpEverything`,
`dumpSourceRemarks`), raw bytecode, and function/instruction counts for rustudio's
Bytecode dock panel.

`luau/CodeGen/include/luacodegen.h`, `luau/CodeGen/src/lcodegen.cpp`:
`luau_codegen_get_assembly` / `luau_codegen_free` expose `Luau::CodeGen::getAssembly`
to inspect native IR and x86_64/ARM64 assembly in the Bytecode dock panel.

## setfenv(0) sets the thread's Roblox-visible environment (2026-12-13)

`luau/VM/src/lbaselib.cpp` `luaB_setfenv`: `setfenv(0, t)` records `t` as
the running thread's entry in registry `rs_thread_envs`, the table
`threadenv` reads for `getfenv(0)` and the engine copies to the threads a
thread makes (task.spawn / defer / delay, coroutine.create / wrap:
`crates/rustudio-engine/src/globals_parity.rs` `inherit_thread_env`). It
no longer replaces the thread's globals.

Why: in Roblox, `setfenv(0, T)` makes `getfenv(0)` answer `T` in that
thread and in the threads it makes (REE thread_globals "A after
setfenv(0, T): getfenv(0) T", "A's child of a setfenv(0) thread: T").
rustudio's threads keep the host globals as their `LUA_GLOBALSINDEX`
(engine code reads them through it), so the script-visible environment
lives in `rs_thread_envs` instead.

## Earlier patches

Also marked `rustudio:`: `lua_setcfunctionname` (a C closure's debug
name), `lua_getinfoscript` (lua_getinfo as scripts see it: engine
`=rustudio.*` closures read as C functions), `lua_rsthreadenv` (reading the
running thread's Roblox-visible `getfenv(0)` without clearing `safeenv`,
honoring registry `rs_thread_envs` for signal connector inheritance), and
`getfenv` never handing a script the host's own globals table (`lbaselib.cpp`).
