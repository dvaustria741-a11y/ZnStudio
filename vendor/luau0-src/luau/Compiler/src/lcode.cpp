// This file is part of the Luau programming language and is licensed under MIT License; see LICENSE.txt for details
#include "luacode.h"

#include "Luau/BytecodeBuilder.h"
#include "Luau/Compiler.h"
#include "Luau/Parser.h"

#include <memory>
#include <stdlib.h>
#include <string.h>

char* luau_compile(const char* source, size_t size, lua_CompileOptions* options, size_t* outsize)
{
    LUAU_ASSERT(outsize);

    Luau::CompileOptions opts;

    if (options)
    {
        static_assert(sizeof(lua_CompileOptions) == sizeof(Luau::CompileOptions), "C and C++ interface must match");
        memcpy(static_cast<void*>(&opts), options, sizeof(opts));
    }

    std::string result = compile(std::string(source, size), opts);

    char* copy = static_cast<char*>(malloc(result.size()));
    if (!copy)
        return nullptr;

    memcpy(copy, result.data(), result.size());
    *outsize = result.size();
    return copy;
}

void luau_set_compile_constant_nil(lua_CompileConstant* constant)
{
    Luau::setCompileConstantNil(constant);
}

void luau_set_compile_constant_boolean(lua_CompileConstant* constant, int b)
{
    Luau::setCompileConstantBoolean(constant, b != 0);
}

void luau_set_compile_constant_number(lua_CompileConstant* constant, double n)
{
    Luau::setCompileConstantNumber(constant, n);
}

void luau_set_compile_constant_integer64(lua_CompileConstant* constant, int64_t l)
{
    Luau::setCompileConstantInteger64(constant, l);
}

void luau_set_compile_constant_vector(lua_CompileConstant* constant, float x, float y, float z, float w)
{
    Luau::setCompileConstantVector(constant, x, y, z, w);
}

void luau_set_compile_constant_vectord(lua_CompileConstant* constant, double x, double y, double z, double w)
{
    Luau::setCompileConstantVectord(constant, x, y, z, w);
}

void luau_set_compile_constant_string(lua_CompileConstant* constant, const char* s, size_t l)
{
    Luau::setCompileConstantString(constant, s, l);
}

void luau_parse_errors(const char* source, size_t size, lua_ParseErrorCallback cb, void* userdata)
{
    if (!cb || !source)
        return;

    Luau::Allocator allocator;
    Luau::AstNameTable names(allocator);
    Luau::ParseOptions opts;
    Luau::ParseResult result = Luau::Parser::parse(source, size, names, allocator, opts);

    for (const Luau::ParseError& err : result.errors)
    {
        const Luau::Location& loc = err.getLocation();
        lua_ParseErrorItem item;
        item.beginLine = loc.begin.line + 1;
        item.beginColumn = loc.begin.column + 1;
        item.endLine = loc.end.line + 1;
        item.endColumn = loc.end.column + 1;
        item.message = err.what();
        cb(userdata, &item);
    }
}

// rustudio: holds a finalized BytecodeBuilder for CodeGen instruction annotation callbacks.
struct DumpAnnotator
{
    std::unique_ptr<Luau::BytecodeBuilder> builder;
    std::string scratch;
};

// rustudio: copy a std::string into a malloc buffer for C callers.
static char* dupBuffer(const std::string& s, size_t* outSize)
{
    *outSize = s.size();
    if (s.empty())
        return nullptr;
    char* copy = static_cast<char*>(malloc(s.size()));
    if (!copy)
    {
        *outSize = 0;
        return nullptr;
    }
    memcpy(copy, s.data(), s.size());
    return copy;
}

void luau_compile_dump(
    const char* source,
    size_t size,
    lua_CompileOptions* options,
    uint32_t dumpFlags,
    lua_BytecodeDumpResult* out
)
{
    if (!out)
        return;
    memset(out, 0, sizeof(*out));

    Luau::CompileOptions opts;
    if (options)
    {
        static_assert(sizeof(lua_CompileOptions) == sizeof(Luau::CompileOptions), "C and C++ interface must match");
        memcpy(static_cast<void*>(&opts), options, sizeof(opts));
    }

    std::string src(source ? source : "", source ? size : 0);

    Luau::Allocator allocator;
    Luau::AstNameTable names(allocator);
    Luau::ParseOptions parseOpts;
    Luau::ParseResult result = Luau::Parser::parse(src.c_str(), src.size(), names, allocator, parseOpts);

    if (!result.errors.empty())
    {
        const Luau::ParseError& err = result.errors.front();
        out->ok = 0;
        out->errorLine = err.getLocation().begin.line + 1;
        out->error = dupBuffer(err.what(), &out->errorSize);
        return;
    }

    try
    {
        auto bcb = std::make_unique<Luau::BytecodeBuilder>();
        bcb->setDumpFlags(dumpFlags);
        if ((dumpFlags & (Luau::BytecodeBuilder::Dump_Source | Luau::BytecodeBuilder::Dump_Remarks)) != 0)
            bcb->setDumpSource(src);

        Luau::compileOrThrow(*bcb, result, names, opts);

        std::string dump = bcb->dumpEverything();
        out->dump = dupBuffer(dump, &out->dumpSize);

        if ((dumpFlags & Luau::BytecodeBuilder::Dump_Remarks) != 0)
        {
            std::string remarks = bcb->dumpSourceRemarks();
            out->remarks = dupBuffer(remarks, &out->remarksSize);
        }

        const std::string& bc = bcb->getBytecode();
        out->bytecode = reinterpret_cast<uint8_t*>(dupBuffer(bc, &out->bytecodeSize));
        out->functionCount = bcb->getFunctionCount();
        out->instructionCount = bcb->getTotalInstructionCount();
        if ((dumpFlags & Luau::BytecodeBuilder::Dump_Code) != 0)
        {
            auto* ann = new DumpAnnotator();
            ann->builder = std::move(bcb);
            out->annotator = ann;
        }
        out->ok = 1;
    }
    catch (const Luau::CompileError& e)
    {
        out->ok = 0;
        out->errorLine = e.getLocation().begin.line + 1;
        out->error = dupBuffer(e.what(), &out->errorSize);
    }
    catch (const std::exception& e)
    {
        out->ok = 0;
        out->errorLine = 1;
        out->error = dupBuffer(e.what(), &out->errorSize);
    }
}

const char* luau_dump_annotate(void* annotator, int fid, int instpos, size_t* outlen)
{
    if (outlen)
        *outlen = 0;
    if (!annotator || fid < 0 || instpos < 0)
        return nullptr;

    auto* ann = static_cast<DumpAnnotator*>(annotator);
    if (!ann->builder || static_cast<uint32_t>(fid) >= ann->builder->getFunctionCount())
        return nullptr;

    std::string raw;
    ann->builder->annotateInstruction(raw, static_cast<uint32_t>(fid), static_cast<uint32_t>(instpos));
    if (raw.empty())
        return nullptr;

    ann->scratch.clear();
    size_t pos = 0;
    while (pos < raw.size())
    {
        size_t nl = raw.find('\n', pos);
        size_t end = (nl == std::string::npos) ? raw.size() : nl;
        if (end > pos)
        {
            ann->scratch.append("; ");
            for (size_t i = pos; i < end; ++i)
            {
                if (raw[i] == '\t')
                    ann->scratch.append("  ");
                else
                    ann->scratch.push_back(raw[i]);
            }
            ann->scratch.push_back('\n');
        }
        if (nl == std::string::npos)
            break;
        pos = nl + 1;
    }
    if (outlen)
        *outlen = ann->scratch.size();
    return ann->scratch.empty() ? nullptr : ann->scratch.data();
}

void luau_free_dump(lua_BytecodeDumpResult* res)
{
    if (!res)
        return;
    free(res->dump);
    free(res->remarks);
    free(res->bytecode);
    free(res->error);
    delete static_cast<DumpAnnotator*>(res->annotator);
    memset(res, 0, sizeof(*res));
}
