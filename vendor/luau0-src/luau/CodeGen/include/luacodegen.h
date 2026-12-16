// This file is part of the Luau programming language and is licensed under MIT License; see LICENSE.txt for details
#pragma once

#include <stddef.h>

// Can be used to reconfigure visibility/exports for public APIs
#ifndef LUACODEGEN_API
#define LUACODEGEN_API extern
#endif

typedef struct lua_State lua_State;

// returns 1 if Luau code generator is supported, 0 otherwise
LUACODEGEN_API int luau_codegen_supported(void);

// create an instance of Luau code generator. you must check that this feature is supported using luau_codegen_supported().
LUACODEGEN_API void luau_codegen_create(lua_State* L);

// build target function and all inner functions
LUACODEGEN_API void luau_codegen_compile(lua_State* L, int idx);

// rustudio: build target function and its inner functions only when its
// module is marked --!native or the function @native, as Roblox does
// (CodeGen_OnlyNativeModules); a no-op for any other chunk
LUACODEGEN_API void luau_codegen_compile_native(lua_State* L, int idx);

// rustudio: optional C callback to annotate each bytecode instruction inside IR / native assembly.
typedef const char* (*lua_CodegenAnnotatorFn)(void* context, int fid, int instpos, size_t* outlen);

// rustudio: generate Luau CodeGen IR and/or native assembly text for the Lua
// function at `idx` (including inner functions). Free with `luau_codegen_free`.
LUACODEGEN_API char* luau_codegen_get_assembly(
    lua_State* L,
    int idx,
    int target,
    int include_ir,
    int include_asm,
    int include_ir_types,
    lua_CodegenAnnotatorFn annotator,
    void* annotator_ctx,
    size_t* outsize
);
LUACODEGEN_API void luau_codegen_free(char* ptr);
