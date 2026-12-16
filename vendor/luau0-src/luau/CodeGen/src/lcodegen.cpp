// This file is part of the Luau programming language and is licensed under MIT License; see LICENSE.txt for details
#include "luacodegen.h"

#include "Luau/CodeGen.h"

#include "lapi.h"

#include <stdlib.h>
#include <string.h>

int luau_codegen_supported()
{
    return Luau::CodeGen::isSupported();
}

void luau_codegen_create(lua_State* L)
{
    Luau::CodeGen::create(L);
}

void luau_codegen_compile(lua_State* L, int idx)
{
    Luau::CodeGen::CompilationOptions options;
    Luau::CodeGen::compile(L, idx, options);
}

// rustudio: see luacodegen.h
void luau_codegen_compile_native(lua_State* L, int idx)
{
    Luau::CodeGen::CompilationOptions options;
    options.flags = Luau::CodeGen::CodeGen_OnlyNativeModules;
    Luau::CodeGen::compile(L, idx, options);
}

// rustudio: bridge C annotator callback into Luau::CodeGen::AssemblyOptions::annotator
struct CodegenAnnotatorBridge
{
    lua_CodegenAnnotatorFn fn;
    void* ctx;
};

static void codegenAnnotateBridge(void* context, std::string& result, int fid, int instpos)
{
    auto* bridge = static_cast<CodegenAnnotatorBridge*>(context);
    if (!bridge || !bridge->fn)
        return;
    size_t len = 0;
    const char* text = bridge->fn(bridge->ctx, fid, instpos, &len);
    if (text && len > 0)
        result.append(text, len);
}

// rustudio: see luacodegen.h
char* luau_codegen_get_assembly(
    lua_State* L,
    int idx,
    int target,
    int include_ir,
    int include_asm,
    int include_ir_types,
    lua_CodegenAnnotatorFn annotator,
    void* annotator_ctx,
    size_t* outsize
)
{
    if (outsize)
        *outsize = 0;
    if (!L || !lua_isLfunction(L, idx))
        return nullptr;

    Luau::CodeGen::AssemblyOptions opts;
    switch (target)
    {
    case 1:
        opts.target = Luau::CodeGen::AssemblyOptions::A64;
        break;
    case 2:
        opts.target = Luau::CodeGen::AssemblyOptions::A64_NoFeatures;
        break;
    case 3:
        opts.target = Luau::CodeGen::AssemblyOptions::X64_Windows;
        break;
    case 4:
        opts.target = Luau::CodeGen::AssemblyOptions::X64_SystemV;
        break;
    default:
        opts.target = Luau::CodeGen::AssemblyOptions::Host;
        break;
    }
    opts.compilationOptions.flags = Luau::CodeGen::CodeGen_ColdFunctions;
    opts.includeIr = include_ir != 0;
    opts.includeAssembly = include_asm != 0;
    opts.includeIrTypes = include_ir_types != 0;
    opts.includeIrPrefix = include_asm != 0 ? Luau::CodeGen::IncludeIrPrefix::Yes : Luau::CodeGen::IncludeIrPrefix::No;
    opts.includeUseInfo = Luau::CodeGen::IncludeUseInfo::Yes;
    opts.includeCfgInfo = Luau::CodeGen::IncludeCfgInfo::Yes;
    opts.includeRegFlowInfo = Luau::CodeGen::IncludeRegFlowInfo::No;

    CodegenAnnotatorBridge bridge{annotator, annotator_ctx};
    if (annotator)
    {
        opts.annotator = &codegenAnnotateBridge;
        opts.annotatorContext = &bridge;
    }

    try
    {
        std::string text = Luau::CodeGen::getAssembly(L, idx, opts);
        if (text.empty())
            return nullptr;
        char* copy = static_cast<char*>(malloc(text.size()));
        if (!copy)
            return nullptr;
        memcpy(copy, text.data(), text.size());
        if (outsize)
            *outsize = text.size();
        return copy;
    }
    catch (...)
    {
        return nullptr;
    }
}

void luau_codegen_free(char* ptr)
{
    free(ptr);
}
