// This file is part of the Luau programming language and is licensed under MIT License; see LICENSE.txt for details
// This code is based on Lua 5.x implementation licensed under MIT License; see lua_LICENSE.txt for details
#include "lclass.h"
#include "lvm.h"

#include "lstate.h"
#include "ltable.h"
#include "lfunc.h"
#include "lobject.h"
#include "lstring.h"
#include "lvector.h"

#include "lgc.h"
#include "lmem.h"
#include "lbytecode.h"
#include "lapi.h"

#include <string.h>

LUAU_FASTFLAGVARIABLE(LuauCostModel)
LUAU_FASTFLAGVARIABLE(LuauLoadRemapOptionalUserdata)

template<typename T>
struct TempBuffer
{
    lua_State* L;
    T* data;
    size_t count;

    TempBuffer()
        : L(NULL)
        , data(NULL)
        , count(0)
    {
    }

    TempBuffer(const TempBuffer&) = delete;
    TempBuffer(TempBuffer&&) = delete;

    TempBuffer& operator=(const TempBuffer&) = delete;
    TempBuffer& operator=(TempBuffer&&) = delete;

    ~TempBuffer() noexcept
    {
        if (data)
            luaM_freearray(L, data, count, T, 0);
    }

    void allocate(lua_State* L, size_t count)
    {
        LUAU_ASSERT(this->L == nullptr);
        this->L = L;
        this->data = luaM_newarray(L, count, T, 0);
        this->count = count;
    }

    T& operator[](size_t index)
    {
        LUAU_ASSERT(index < count);
        return data[index];
    }
};

struct ScopedSetGCThreshold
{
public:
    ScopedSetGCThreshold(global_State* global, size_t newThreshold) noexcept
        : global{global}
    {
        originalThreshold = global->GCthreshold;
        global->GCthreshold = newThreshold;
    }

    ScopedSetGCThreshold(const ScopedSetGCThreshold&) = delete;
    ScopedSetGCThreshold(ScopedSetGCThreshold&&) = delete;

    ScopedSetGCThreshold& operator=(const ScopedSetGCThreshold&) = delete;
    ScopedSetGCThreshold& operator=(ScopedSetGCThreshold&&) = delete;

    ~ScopedSetGCThreshold() noexcept
    {
        global->GCthreshold = originalThreshold;
    }

private:
    global_State* global = nullptr;
    size_t originalThreshold = 0;
};

void luaV_getimport(lua_State* L, LuaTable* env, TValue* k, StkId res, uint32_t id, bool propagatenil)
{
    int count = id >> 30;
    LUAU_ASSERT(count > 0);

    int id0 = int(id >> 20) & 1023;
    int id1 = int(id >> 10) & 1023;
    int id2 = int(id) & 1023;

    // after the first call to luaV_gettable, res may be invalid, and env may (sometimes) be garbage collected
    // we take care to not use env again and to restore res before every consecutive use
    ptrdiff_t resp = savestack(L, res);

    // global lookup for id0
    TValue g;
    sethvalue(L, &g, env);
    luaV_gettable(L, &g, &k[id0], res);

    // table lookup for id1
    if (count < 2)
        return;

    res = restorestack(L, resp);
    if (!propagatenil || !ttisnil(res))
        luaV_gettable(L, res, &k[id1], res);

    // table lookup for id2
    if (count < 3)
        return;

    res = restorestack(L, resp);
    if (!propagatenil || !ttisnil(res))
        luaV_gettable(L, res, &k[id2], res);
}

// rustudio: bytecode is read with bounds checks. Upstream trusts it, so a
// malformed chunk (a game's bytecode stored in a place file through a lossy
// UTF-8 conversion, every invalid byte widened to EF BF BD) read past its
// buffer and indexed its string and proto tables out of range: a SIGSEGV
// in loadsafe. A read past the end returns zero and leaves `offset` past
// `size` (`readFailed`), which loadsafe checks before anything it read is
// used as a size, an index or a pointer, and fails the load.
template<typename T>
static T read(const char* data, size_t size, size_t& offset)
{
    T result = {};
    if (offset <= size && sizeof(T) <= size - offset)
    {
        memcpy(&result, data + offset, sizeof(T));
        offset += sizeof(T);
    }
    else
    {
        offset = SIZE_MAX;
    }

    return result;
}

static bool readFailed(size_t size, size_t offset)
{
    return offset > size;
}

// Whether `count` bytes remain at `offset` (and every read so far was in bounds).
static bool fits(size_t size, size_t offset, size_t count)
{
    return offset <= size && count <= size - offset;
}

static unsigned int readVarInt(const char* data, size_t size, size_t& offset)
{
    unsigned int result = 0;
    unsigned int shift = 0;

    uint8_t byte;

    do
    {
        byte = read<uint8_t>(data, size, offset);
        if (shift < 32)
            result |= (byte & 127) << shift;
        shift += 7;
    } while (byte & 128);

    return result;
}

static uint64_t readVarInt64(const char* data, size_t size, size_t& offset)
{
    uint64_t result = 0;
    unsigned int shift = 0;

    uint8_t byte;

    do
    {
        byte = read<uint8_t>(data, size, offset);
        if (shift < 64)
            result |= ((uint64_t)(byte & 127)) << shift;
        shift += 7;
    } while (byte & 128);

    return result;
}

// rustudio: an id past the string table fails the read (NULL, `offset` past `size`).
static TString* readString(TempBuffer<TString*>& strings, const char* data, size_t size, size_t& offset)
{
    unsigned int id = readVarInt(data, size, offset);

    if (id > strings.count)
    {
        offset = SIZE_MAX;
        return NULL;
    }

    return id == 0 ? NULL : strings[id - 1];
}

// rustudio: fails the load of a malformed chunk; luau_load reports it as
// "<chunk>: malformed bytecode (<what>)".
static l_noret malformed(lua_State* L, const char* what)
{
    luaO_pushfstring(L, "malformed bytecode (%s)", what);
    luaD_throw(L, LUA_ERRRUN);
}

static void check(lua_State* L, bool ok, const char* what)
{
    if (!ok)
        malformed(L, what);
}

// rustudio: imports resolve against the chunk's own environment `env` (the
// one luau_load was given) and only when that environment is safe. Upstream
// uses the loading thread's globals, which is the same table when the host
// loads each script on a thread whose globals are its environment (Roblox);
// mlua loads every chunk on the main thread with an explicit environment,
// so upstream resolved nothing for scripts (the host globals aren't flagged
// safe) and every `CFrame.new` / `math.sin` was looked up through the
// environment's __index chain at run time (~350 instructions each).
static void resolveImportSafe(lua_State* L, LuaTable* env, TValue* k, uint32_t id)
{
    struct ResolveImport
    {
        LuaTable* env;
        TValue* k;
        uint32_t id;

        static void run(lua_State* L, void* ud)
        {
            ResolveImport* self = static_cast<ResolveImport*>(ud);

            // note: we call getimport with nil propagation which means that accesses to table chains like A.B.C will resolve in nil
            // this is technically not necessary but it reduces the number of exceptions when loading scripts that rely on getfenv/setfenv for global
            // injection
            // allocate a stack slot so that we can do table lookups
            luaD_checkstack(L, 1);
            setnilvalue(L->top);
            L->top++;

            luaV_getimport(L, self->env, self->k, L->top - 1, self->id, /* propagatenil= */ true);
        }
    };

    ResolveImport ri = {env, k, id};
    if (env->safeenv)
    {
        // luaD_pcall will make sure that if any C/Lua calls during import resolution fail, the thread state is restored back
        int oldTop = lua_gettop(L);
        int status = luaD_pcall(L, &ResolveImport::run, &ri, savestack(L, L->top), 0);
        LUAU_ASSERT(oldTop + 1 == lua_gettop(L)); // if an error occurred, luaD_pcall saves it on stack

        if (status != 0)
        {
            // replace error object with nil
            setnilvalue(L->top - 1);
        }
    }
    else
    {
        setnilvalue(L->top);
        L->top++;
    }
}

static uint8_t remapUserdataType(uint8_t type, uint8_t* userdataRemapping, uint32_t count)
{
    LUAU_ASSERT(FFlag::LuauLoadRemapOptionalUserdata);
    uint8_t tag = type & ~LBC_TYPE_OPTIONAL_BIT;
    uint8_t optional = type & LBC_TYPE_OPTIONAL_BIT;
    uint32_t index = uint32_t(tag - LBC_TYPE_TAGGED_USERDATA_BASE);

    if (index < count)
        return userdataRemapping[index] | optional;

    return type;
}

// rustudio: also checks the layout native code generation relies on
// (CodeGen BytecodeAnalysis.cpp loadBytecodeTypeInfo): argument types
// 2 + numparams bytes long, a type for every upvalue, the locals' entries
// inside the buffer and nothing after them. False: malformed. A `count` of 0
// remaps nothing (type info version 2: the check alone).
static bool remapUserdataTypes(char* data, size_t size, int numparams, int nups, uint8_t* userdataRemapping, uint32_t count)
{
    size_t offset = 0;

    uint32_t typeSize = readVarInt(data, size, offset);
    uint32_t upvalCount = readVarInt(data, size, offset);
    uint32_t localCount = readVarInt(data, size, offset);

    if (typeSize != 0 && (typeSize != uint32_t(2 + numparams) || !fits(size, offset, typeSize) || uint8_t(data[offset + 1]) != numparams))
        return false;
    if (upvalCount != 0 && (upvalCount != uint32_t(nups) || !fits(size, offset, size_t(typeSize) + upvalCount)))
        return false;

    if (typeSize != 0)
    {
        uint8_t* types = (uint8_t*)data + offset;

        // Skip two bytes of function type introduction
        for (uint32_t i = 2; i < typeSize; i++)
        {
            if (FFlag::LuauLoadRemapOptionalUserdata)
            {
                types[i] = remapUserdataType(types[i], userdataRemapping, count);
            }
            else
            {
                uint32_t index = uint32_t(types[i] - LBC_TYPE_TAGGED_USERDATA_BASE);

                if (index < count)
                    types[i] = userdataRemapping[index];
            }
        }

        offset += typeSize;
    }

    if (upvalCount != 0)
    {
        uint8_t* types = (uint8_t*)data + offset;

        for (uint32_t i = 0; i < upvalCount; i++)
        {
            if (FFlag::LuauLoadRemapOptionalUserdata)
            {
                types[i] = remapUserdataType(types[i], userdataRemapping, count);
            }
            else
            {
                uint32_t index = uint32_t(types[i] - LBC_TYPE_TAGGED_USERDATA_BASE);

                if (index < count)
                    types[i] = userdataRemapping[index];
            }
        }

        offset += upvalCount;
    }

    if (localCount != 0)
    {
        for (uint32_t i = 0; i < localCount; i++)
        {
            if (!fits(size, offset, 2))
                return false;

            if (FFlag::LuauLoadRemapOptionalUserdata)
            {
                data[offset] = char(remapUserdataType(uint8_t(data[offset]), userdataRemapping, count));
            }
            else
            {
                uint32_t index = uint32_t(data[offset] - LBC_TYPE_TAGGED_USERDATA_BASE);

                if (index < count)
                    data[offset] = userdataRemapping[index];
            }

            offset += 2;
            readVarInt(data, size, offset);
            readVarInt(data, size, offset);
        }
    }

    return offset == size;
}

static int loadsafe(
    lua_State* L,
    TempBuffer<TString*>& strings,
    TempBuffer<Proto*>& protos,
    const char* chunkname,
    const char* data,
    size_t size,
    int env
)
{
    size_t offset = 0;

    uint8_t version = read<uint8_t>(data, size, offset);
    check(L, !readFailed(size, offset), "empty");

    // 0 means the rest of the bytecode is the error message
    if (version == 0)
    {
        char chunkbuf[LUA_IDSIZE];
        const char* chunkid = luaO_chunkid(chunkbuf, sizeof(chunkbuf), chunkname, strlen(chunkname));
        lua_pushfstring(L, "%s%.*s", chunkid, int(size - offset), data + offset);
        return 1;
    }

    if ((version < LBC_VERSION_MIN || version > LBC_VERSION_MAX) && version != LBC_VERSION_CLASSES)
    {
        char chunkbuf[LUA_IDSIZE];
        const char* chunkid = luaO_chunkid(chunkbuf, sizeof(chunkbuf), chunkname, strlen(chunkname));
        lua_pushfstring(L, "%s: bytecode version mismatch (expected [%d..%d], got %d)", chunkid, LBC_VERSION_MIN, LBC_VERSION_MAX, version);
        return 1;
    }

    uint8_t typesversion = 0;

    if (version >= 4)
    {
        typesversion = read<uint8_t>(data, size, offset);

        if (typesversion < LBC_TYPE_VERSION_MIN || typesversion > LBC_TYPE_VERSION_MAX)
        {
            char chunkbuf[LUA_IDSIZE];
            const char* chunkid = luaO_chunkid(chunkbuf, sizeof(chunkbuf), chunkname, strlen(chunkname));
            lua_pushfstring(
                L, "%s: bytecode type version mismatch (expected [%d..%d], got %d)", chunkid, LBC_TYPE_VERSION_MIN, LBC_TYPE_VERSION_MAX, typesversion
            );
            return 1;
        }
    }

    // env is 0 for current environment and a stack index otherwise
    LuaTable* envt = (env == 0) ? L->gt : hvalue(luaA_toobject(L, env));

    TString* source = luaS_new(L, chunkname);

    // string table
    unsigned int stringCount = readVarInt(data, size, offset);
    // rustudio: (every count is checked against the bytes left, each entry
    // taking at least one, before it sizes an allocation)
    check(L, fits(size, offset, stringCount), "string table");
    strings.allocate(L, stringCount);

    for (unsigned int i = 0; i < stringCount; ++i)
    {
        unsigned int length = readVarInt(data, size, offset);
        check(L, fits(size, offset, length), "string table");

        strings[i] = luaS_newlstr(L, data + offset, length);
        offset += length;
    }

    // userdata type remapping table
    // for unknown userdata types, the entry will remap to common 'userdata' type
    const uint32_t userdataTypeLimit = LBC_TYPE_TAGGED_USERDATA_END - LBC_TYPE_TAGGED_USERDATA_BASE;
    uint8_t userdataRemapping[userdataTypeLimit];

    if (typesversion == 3)
    {
        memset(userdataRemapping, LBC_TYPE_USERDATA, userdataTypeLimit);

        uint8_t index = read<uint8_t>(data, size, offset);

        while (index != 0)
        {
            TString* name = readString(strings, data, size, offset);
            check(L, name != NULL && !readFailed(size, offset), "userdata type name");

            if (uint32_t(index - 1) < userdataTypeLimit)
            {
                if (auto cb = L->global->ecb.gettypemapping)
                    userdataRemapping[index - 1] = cb(L, getstr(name), name->len);
            }

            index = read<uint8_t>(data, size, offset);
        }
    }

    // proto table
    unsigned int protoCount = readVarInt(data, size, offset);
    check(L, fits(size, offset, protoCount), "proto table");
    protos.allocate(L, protoCount);

    for (unsigned int i = 0; i < protoCount; ++i)
    {
        uint32_t protoSize = 0;
        if (version >= 12)
        {
            protoSize = readVarInt(data, size, offset);
            check(L, fits(size, offset, protoSize), "proto size");
        }
        size_t protoStartOffset = offset;
        Proto* p = luaF_newproto(L);
        p->source = source;
        p->bytecodeid = int(i);
        p->funid = L->global->lastprotoid == 0 ? 0 : L->global->lastprotoid++;

        p->maxstacksize = read<uint8_t>(data, size, offset);
        p->numparams = read<uint8_t>(data, size, offset);
        p->nups = read<uint8_t>(data, size, offset);
        p->is_vararg = read<uint8_t>(data, size, offset);

        if (version >= 4)
        {
            p->flags = read<uint8_t>(data, size, offset);

            if (typesversion == 1)
            {
                uint32_t typesize = readVarInt(data, size, offset);
                check(L, fits(size, offset, typesize), "type info");

                if (typesize)
                {
                    uint8_t* types = (uint8_t*)data + offset;

                    // rustudio: the layout native code generation relies on (remapUserdataTypes)
                    check(L, typesize == unsigned(2 + p->numparams) && types[1] == p->numparams, "type info");
                    LUAU_ASSERT(types[0] == LBC_TYPE_FUNCTION);

                    // transform v1 into v2 format
                    int headersize = typesize > 127 ? 4 : 3;

                    p->typeinfo = luaM_newarray(L, headersize + typesize, uint8_t, p->memcat);
                    p->sizetypeinfo = headersize + typesize;

                    if (headersize == 4)
                    {
                        p->typeinfo[0] = (typesize & 127) | (1 << 7);
                        p->typeinfo[1] = typesize >> 7;
                        p->typeinfo[2] = 0;
                        p->typeinfo[3] = 0;
                    }
                    else
                    {
                        p->typeinfo[0] = uint8_t(typesize);
                        p->typeinfo[1] = 0;
                        p->typeinfo[2] = 0;
                    }

                    memcpy(p->typeinfo + headersize, types, typesize);
                }

                offset += typesize;
            }
            else if (typesversion == 2 || typesversion == 3)
            {
                uint32_t typesize = readVarInt(data, size, offset);
                check(L, fits(size, offset, typesize), "type info");

                if (typesize)
                {
                    uint8_t* types = (uint8_t*)data + offset;

                    p->typeinfo = luaM_newarray(L, typesize, uint8_t, p->memcat);
                    p->sizetypeinfo = typesize;
                    memcpy(p->typeinfo, types, typesize);
                    offset += typesize;

                    bool remap = typesversion == 3;
                    check(L,
                        remapUserdataTypes(
                            (char*)(uint8_t*)p->typeinfo, p->sizetypeinfo, p->numparams, p->nups, userdataRemapping, remap ? userdataTypeLimit : 0
                        ),
                        "type info");
                }
            }
        }

        const unsigned int ncode = readVarInt(data, size, offset);
        check(L, fits(size, offset, size_t(ncode) * sizeof(Instruction)), "code");
        const int sizecode = int(ncode);
        p->code = luaM_newarray(L, sizecode, Instruction, p->memcat);
        p->sizecode = sizecode;

        for (int j = 0; j < p->sizecode; ++j)
            p->code[j] = read<uint32_t>(data, size, offset);

        p->codeentry = p->code;

        const unsigned int nk = readVarInt(data, size, offset);
        check(L, fits(size, offset, nk), "constants");
        const int sizek = int(nk);
        p->k = luaM_newarray(L, sizek, TValue, p->memcat);
        p->sizek = sizek;

        // Initialize the constants to nil to ensure they have a valid state
        // in the event that some operation in the following loop fails with
        // an exception.
        for (int j = 0; j < p->sizek; ++j)
        {
            setnilvalue(&p->k[j]);
        }

        for (int j = 0; j < p->sizek; ++j)
        {
            switch (read<uint8_t>(data, size, offset))
            {
            case LBC_CONSTANT_NIL:
                // All constants have already been pre-initialized to nil
                break;

            case LBC_CONSTANT_BOOLEAN:
            {
                uint8_t v = read<uint8_t>(data, size, offset);
                setbvalue(&p->k[j], v);
                break;
            }

            case LBC_CONSTANT_NUMBER:
            {
                double v = read<double>(data, size, offset);
                setnvalue(&p->k[j], v);
                break;
            }

            case LBC_CONSTANT_VECTOR:
            {
                float x = read<float>(data, size, offset);
                float y = read<float>(data, size, offset);
                float z = read<float>(data, size, offset);
                float w = read<float>(data, size, offset);
                (void)w;
                setvvalue(L, &p->k[j], x, y, z, w);
                break;
            }

            case LBC_CONSTANT_VECTORD:
            {
                double x = read<double>(data, size, offset);
                double y = read<double>(data, size, offset);
                double z = read<double>(data, size, offset);
                double w = read<double>(data, size, offset);
                (void)w;
                setvvalue(L, &p->k[j], x, y, z, w);
                break;
            }

            case LBC_CONSTANT_STRING:
            {
                TString* v = readString(strings, data, size, offset);
                check(L, v != NULL && !readFailed(size, offset), "string constant");
                setsvalue(L, &p->k[j], v);
                break;
            }

            case LBC_CONSTANT_IMPORT:
            {
                uint32_t iid = read<uint32_t>(data, size, offset);
                int count = iid >> 30;
                check(L,
                    count >= 1 && (iid >> 20 & 1023) < nk && (count < 2 || (iid >> 10 & 1023) < nk) && (count < 3 || (iid & 1023) < nk),
                    "import");
                resolveImportSafe(L, envt, p->k, iid);
                setobj(L, &p->k[j], L->top - 1);
                L->top--;
                break;
            }

            case LBC_CONSTANT_TABLE:
            {
                unsigned int keys = readVarInt(data, size, offset);
                check(L, fits(size, offset, keys), "table constant");
                LuaTable* h = luaH_new(L, 0, keys);
                for (unsigned int i = 0; i < keys; ++i)
                {
                    unsigned int key = readVarInt(data, size, offset);
                    check(L, key < nk, "table constant");
                    TValue* val = luaH_set(L, h, &p->k[key]);
                    setnvalue(val, 0.0);
                }
                sethvalue(L, &p->k[j], h);
                break;
            }

            case LBC_CONSTANT_TABLE_WITH_CONSTANTS:
            {
                uint32_t keys = readVarInt(data, size, offset);
                check(L, fits(size, offset, keys), "table constant");
                LuaTable* h = luaH_new(L, 0, keys);

                TempBuffer<int32_t> nilKeys;
                nilKeys.allocate(L, keys);
                size_t nilKeysSize = 0;

                for (uint32_t i = 0; i < keys; ++i)
                {
                    int32_t key = readVarInt(data, size, offset);
                    check(L, uint32_t(key) < nk, "table constant");
                    TValue* val = luaH_set(L, h, &p->k[key]);
                    int32_t constantIdx = read<int32_t>(data, size, offset);
                    check(L, constantIdx < int64_t(nk), "table constant");
                    if (constantIdx >= 0)
                    {
                        TValue* constant = &p->k[constantIdx];
                        if (ttisnil(constant))
                        {
                            nilKeys[nilKeysSize++] = key;
                        }
                        else
                        {
                            setobj2t(L, val, constant);
                            luaC_barriert(L, h, constant);
                            continue;
                        }
                    }
                    setnvalue(val, 0.0);
                }

                for (size_t idx = 0; idx < nilKeysSize; idx++)
                {
                    int32_t key = nilKeys[idx];
                    TValue* val = luaH_set(L, h, &p->k[key]);
                    setnilvalue(val);
                }

                sethvalue(L, &p->k[j], h);
                break;
            }

            case LBC_CONSTANT_CLOSURE:
            {
                uint32_t fid = readVarInt(data, size, offset);
                check(L, fid < i, "closure constant");
                Closure* cl = luaF_newLclosure(L, protos[fid]->nups, envt, protos[fid]);
                cl->preload = (cl->nupvalues > 0);
                setclvalue(L, &p->k[j], cl);
                break;
            }

            case LBC_CONSTANT_CLASS_SHAPE:
            {
                uint32_t cnid = readVarInt(data, size, offset);
                check(L, cnid < nk && ttisstring(&p->k[cnid]), "class shape");
                TValue* classname = &p->k[cnid];
                uint8_t numPrivateFields = read<uint8_t>(data, size, offset);
                uint8_t numPrivateMethods = read<uint8_t>(data, size, offset);
                uint32_t numProperties = readVarInt(data, size, offset);
                uint32_t numMethods = readVarInt(data, size, offset);
                // rustudio: every member name read below is a string
                // constant (checked before anything is allocated for it)
                check(L, numPrivateFields <= numProperties && numPrivateMethods <= numMethods, "class shape");
                uint32_t named = (numProperties - numPrivateFields) + (numMethods - numPrivateMethods);
                check(L, fits(size, offset, named), "class shape");
                size_t membersOffset = offset;
                for (uint32_t m = 0; m < named; ++m)
                {
                    uint32_t mid = readVarInt(data, size, offset);
                    check(L, mid < nk && ttisstring(&p->k[mid]), "class shape");
                }
                offset = membersOffset;
                uint32_t numMembers = numMethods + numProperties;
                uint32_t membersWithoutPrivateMethods = numMembers - static_cast<uint32_t>(numPrivateMethods);
                TString** offsetToMember = luaM_newarray(L, membersWithoutPrivateMethods, TString*, L->activememcat);
                memset(offsetToMember, 0, membersWithoutPrivateMethods * sizeof(TString*));
                LuaTable* membersToOffset = luaH_new(L, 0, membersWithoutPrivateMethods - static_cast<uint32_t>(numPrivateFields));

                uint32_t idx = 0;
                // Set public field names
                for (; idx < numProperties - static_cast<uint32_t>(numPrivateFields); idx++)
                {
                    uint32_t mid = readVarInt(data, size, offset);
                    TValue* memberName = &p->k[mid];
                    LUAU_ASSERT(ttisstring(memberName));
                    offsetToMember[idx] = tsvalue(memberName);
                    TValue* val = luaH_setstr(L, membersToOffset, tsvalue(memberName));
                    setnvalue(val, idx);
                }

                // Set public method names
                for (idx = numProperties; idx < membersWithoutPrivateMethods; idx++)
                {
                    uint32_t mid = readVarInt(data, size, offset);
                    TValue* memberName = &p->k[mid];
                    LUAU_ASSERT(ttisstring(memberName));
                    offsetToMember[idx] = tsvalue(memberName);
                    TValue* val = luaH_setstr(L, membersToOffset, tsvalue(memberName));
                    setnvalue(val, idx);
                }

                membersToOffset->readonly = true;

                LuauClass* lco = luaR_newclass(
                    L, tsvalue(classname), membersToOffset, offsetToMember, numProperties, numMethods, numPrivateFields, numPrivateMethods, envt
                );
                setclassvalue(L, &p->k[j], lco);
                break;
            }

            case LBC_CONSTANT_INTEGER:
            {
                bool isNegative = read<uint8_t>(data, size, offset);
                uint64_t magnitude = readVarInt64(data, size, offset);
                setlvalue(&p->k[j], isNegative ? (int64_t)(~magnitude + 1) : (int64_t)magnitude);
                break;
            }

            default:
                malformed(L, "constant kind");
            }
        }

        // rustudio: every instruction is a known opcode whose operands lie in
        // the code, and the constant a field access names is a string. (Only
        // the structure is checked: like upstream, the instructions' operands
        // are trusted to be in range when they run.)
        for (Instruction* instruction = p->code; instruction < p->code + p->sizecode;)
        {
            int targetOp = -1;
            uint8_t op = LUAU_INSN_OP(*instruction);
            check(L, op < LOP__COUNT, "opcode");
            check(L, Luau::getOpLength(LuauOpcode(op)) <= p->code + p->sizecode - instruction, "code");

            switch (op)
            {
            case LOP_GETTABLEKS:
                targetOp = LOP_GETUDATAKS;
                break;

            case LOP_SETTABLEKS:
                targetOp = LOP_SETUDATAKS;
                break;

            case LOP_NAMECALL:
                targetOp = LOP_NAMECALLUDATA;
                break;
            }

            if (targetOp != -1)
            {
                check(L, instruction[1] < nk, "field name");

                // We take over the upper 16 bits of AUX - so no constants with big indices.
                if (instruction[1] < 0x10000)
                {
                    TValue* k = &p->k[instruction[1]];
                    check(L, ttisstring(k), "field name");
                    TString* s = tsvalue(k);

                    luaS_updateatom(L, s);

                    if (s->atom >= 0)
                        *instruction = (*instruction & 0xffffff00) | targetOp;
                }
            }

            instruction += Luau::getOpLength(LuauOpcode(op));
        }

        const unsigned int nchildren = readVarInt(data, size, offset);
        check(L, fits(size, offset, nchildren), "child protos");
        const int sizep = int(nchildren);
        p->p = luaM_newarray(L, sizep, Proto*, p->memcat);
        p->sizep = sizep;

        for (int j = 0; j < p->sizep; ++j)
        {
            uint32_t fid = readVarInt(data, size, offset);
            check(L, fid < i, "child protos");
            p->p[j] = protos[fid];
        }

        p->linedefined = readVarInt(data, size, offset);
        p->debugname = readString(strings, data, size, offset);

        uint8_t lineinfo = read<uint8_t>(data, size, offset);

        if (lineinfo)
        {
            p->linegaplog2 = read<uint8_t>(data, size, offset);
            check(L, p->linegaplog2 < 32, "line info");

            int intervals = ((p->sizecode - 1) >> p->linegaplog2) + 1;
            int absoffset = (p->sizecode + 3) & ~3;

            const int sizelineinfo = absoffset + intervals * sizeof(int);
            p->lineinfo = luaM_newarray(L, sizelineinfo, uint8_t, p->memcat);
            p->sizelineinfo = sizelineinfo;

            p->abslineinfo = (int*)(p->lineinfo + absoffset);

            uint8_t lastoffset = 0;
            for (int j = 0; j < p->sizecode; ++j)
            {
                lastoffset += read<uint8_t>(data, size, offset);
                p->lineinfo[j] = lastoffset;
            }

            int lastline = 0;
            for (int j = 0; j < intervals; ++j)
            {
                lastline += read<int32_t>(data, size, offset);
                p->abslineinfo[j] = lastline;
            }
        }

        uint8_t debuginfo = read<uint8_t>(data, size, offset);

        if (debuginfo)
        {
            const unsigned int nlocvars = readVarInt(data, size, offset);
            check(L, fits(size, offset, nlocvars), "debug info");
            const int sizelocvars = int(nlocvars);
            p->locvars = luaM_newarray(L, sizelocvars, LocVar, p->memcat);
            p->sizelocvars = sizelocvars;

            for (int j = 0; j < p->sizelocvars; ++j)
            {
                p->locvars[j].varname = readString(strings, data, size, offset);
                p->locvars[j].startpc = readVarInt(data, size, offset);
                p->locvars[j].endpc = readVarInt(data, size, offset);
                p->locvars[j].reg = read<uint8_t>(data, size, offset);
            }

            const int sizeupvalues = readVarInt(data, size, offset);
            check(L, sizeupvalues == p->nups, "debug info");

            p->upvalues = luaM_newarray(L, sizeupvalues, TString*, p->memcat);
            p->sizeupvalues = sizeupvalues;

            for (int j = 0; j < p->sizeupvalues; ++j)
            {
                p->upvalues[j] = readString(strings, data, size, offset);
            }
        }

        if (version >= 11)
        {
            p->feedbackvecsize = readVarInt(data, size, offset);
            check(L, fits(size, offset, p->feedbackvecsize), "feedback");

            if (p->feedbackvecsize > 0)
            {
                p->feedbackvec = luaM_newarray(L, p->feedbackvecsize, FeedbackVectorSlot, p->memcat);
            }
            for (uint32_t j = 0; j < p->feedbackvecsize; j++)
            {
                uint8_t slottype = read<uint8_t>(data, size, offset);

                FeedbackVectorSlot& slot = p->feedbackvec[j];
                slot.kind = static_cast<FeedbackVectorSlotKind>(slottype);

                if (slottype == LFT_CALLTARGET)
                {
                    slot.call_target.pc = readVarInt(data, size, offset);
                    check(L, slot.call_target.pc < uint32_t(p->sizecode), "feedback");
                    slot.call_target.proto = 0;
                    slot.call_target.hits = 0;
                }
                else if (slottype == LFT_CONSTRUCT)
                {
                    slot.construct.shape = readVarInt(data, size, offset);
                    check(L, slot.construct.shape < nk, "feedback");
                    slot.construct.classid = 0;
                    slot.construct.match = LCM_MISMATCH;
                }
                else
                {
                    malformed(L, "feedback slot kind");
                }
            }
        }

        if (version >= 12)
        {
            if ((p->flags & LPF_INLINABLE) != 0)
                p->cost = readVarInt64(data, size, offset);
        }

        // rustudio: a proto that read past its end or past the chunk's is malformed.
        check(L, !readFailed(size, offset), "truncated");
        if (version >= 12)
        {
            check(L, offset - protoStartOffset <= protoSize, "proto size");
            // Potentially skipping unknown data at the end of Proto.
            offset = protoStartOffset + protoSize;
        }

        protos[i] = p;
    }

    // "main" proto is pushed to Lua stack
    uint32_t mainid = readVarInt(data, size, offset);
    check(L, mainid < protoCount && !readFailed(size, offset), "main proto");
    Proto* main = protos[mainid];

    luaC_threadbarrier(L);

    Closure* cl = luaF_newLclosure(L, 0, envt, main);
    setclvalue(L, L->top, cl);
    incr_top(L);

    return 0;
}

int luau_load(lua_State* L, const char* chunkname, const char* data, size_t size, int env)
{
    // we will allocate a fair amount of memory so check GC before we do
    luaC_checkGC(L);

    // pause GC for the duration of deserialization - some objects we're creating aren't rooted
    const ScopedSetGCThreshold pauseGC{L->global, SIZE_MAX};

    struct LoadContext
    {
        TempBuffer<TString*> strings;
        TempBuffer<Proto*> protos;
        const char* chunkname;
        const char* data;
        size_t size;
        int env;

        int result;

        static void run(lua_State* L, void* ud)
        {
            LoadContext* ctx = (LoadContext*)ud;

            ctx->result = loadsafe(L, ctx->strings, ctx->protos, ctx->chunkname, ctx->data, ctx->size, ctx->env);
        }
    } ctx = {
        {},
        {},
        chunkname,
        data,
        size,
        env,
    };

    ptrdiff_t oldtop = savestack(L, L->top);
    int status = luaD_rawrunprotected(L, &LoadContext::run, &ctx);

    if (status == LUA_ERRMEM)
    {
        lua_pushstring(L, LUA_MEMERRMSG); // out-of-memory error message doesn't require an allocation
        return 1;
    }

    // rustudio: any other error raised while loading (malformed bytecode:
    // a constant table keyed by a nil constant raises "table index is nil")
    // fails the load with that message. Upstream asserts it can't happen
    // and, in a release build, returned success with the message where the
    // closure should be, which native code generation then read as one.
    if (status != LUA_OK)
    {
        StkId base = restorestack(L, oldtop);
        const char* what = L->top > base && ttisstring(L->top - 1) ? svalue(L->top - 1) : "malformed bytecode";
        char chunkbuf[LUA_IDSIZE];
        const char* name = chunkname ? chunkname : "?";
        const char* chunkid = luaO_chunkid(chunkbuf, sizeof(chunkbuf), name, strlen(name));
        lua_pushfstring(L, "%s: %s", chunkid, what);
        setobj2s(L, base, L->top - 1);
        L->top = base + 1;
        return 1;
    }

    return ctx.result;
}
