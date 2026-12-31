// The Rust worker owns one frontend. Nothing from an arena crosses a request
// boundary. The callback copies borrowed strings before returning.
#include "Luau/Autocomplete.h"
#include "Luau/BuiltinDefinitions.h"
#include "Luau/ConstraintSolver.h"
#include "Luau/Error.h"
#include "Luau/TypePack.h"
#include "Luau/FileResolver.h"
#include "Luau/Frontend.h"
#include "Luau/ToString.h"

#include <cstdint>
#include <string_view>

namespace
{
using namespace Luau;

struct Text
{
    const char* data;
    size_t size;

    std::string str() const { return (data && size) ? std::string(data, size) : std::string(); }
};

Text text(std::string_view s)
{
    return {s.data(), s.size()};
}

struct Definition
{
    Text name, owner, type;
    enum Kind : uint32_t { Class, Property, Method, Global, Alias } kind;
};

struct Item
{
    Text name, detail;
    uint32_t line, column, endLine, endColumn;
    enum Kind : uint32_t { Error, UnknownGlobal, Local, Field, Property, Function, Method, ClassMember, NoCheck } kind;
};

using Emit = void (*)(void*, Item);

struct Document : FileResolver
{
    std::string source;
    std::optional<SourceCode> readSource(const ModuleName& name) override
    {
        if (name == "editor")
            return SourceCode{source, SourceCode::Script};
        return std::nullopt;
    }
};

// Luau calls these hooks only for the actual registered function. A local
// table named Instance or an unrelated IsA method keeps ordinary Luau rules.
using Classes = std::unordered_map<std::string, TypeId>;

struct ClassLookup final : MagicFunction
{
    const Classes& classes;
    enum Operation { Construct, Service, IsA } op;

    ClassLookup(const Classes& classes, Operation op) : classes(classes), op(op) {}

    std::optional<WithPredicate<TypePackId>> handleOldSolver(
        TypeChecker&, const ScopePtr&, const AstExprCall&, WithPredicate<TypePackId>) override
    {
        return std::nullopt;
    }

    TypeId lookup(const AstExprCall& call) const
    {
        size_t arg = op != Construct && !call.self ? 1 : 0;
        if (call.args.size <= arg)
            return nullptr;
        auto literal = call.args.data[arg]->as<AstExprConstantString>();
        if (!literal)
            return nullptr;
        auto found = classes.find(std::string(literal->value.data, literal->value.size));
        return found == classes.end() ? nullptr : found->second;
    }

    bool infer(const MagicFunctionCallContext& context) override
    {
        if (op == IsA)
            return false;
        TypeId ty = lookup(*context.callSite);
        if (!ty)
            return false;
        asMutable(context.result)->ty.emplace<BoundTypePack>(context.solver->arena->addTypePack({ty}));
        return true;
    }

    void refine(const MagicRefinementContext& context) override
    {
        if (op != IsA || context.discriminantTypes.empty() || !context.discriminantTypes.front())
            return;
        TypeId receiver = *context.discriminantTypes.front();
        if (TypeId ty = lookup(*context.callSite); ty && get<BlockedType>(receiver))
            asMutable(receiver)->ty.emplace<BoundType>(ty);
    }
};

struct Editor
{
    Classes classes;
    Document document;
    NullConfigResolver config;
    Frontend frontend{SolverMode::New, &document, &config};

    Editor(const Definition* defs, size_t count, double budget)
    {
        frontend.options.retainFullTypeGraphs = true;
        frontend.options.moduleTimeLimitSec = budget;
        auto& globals = frontend.globals;
        registerBuiltinGlobals(frontend, globals);
        auto& arena = globals.globalTypes;
        auto& types = globals.globalScope->exportedTypeBindings;
        auto builtin = frontend.builtinTypes;
        // Two passes allow parent classes and properties to refer forward.
        for (size_t i = 0; i < count; ++i)
        {
            const Definition& d = defs[i];
            if (d.kind == Definition::Class)
            {
                std::string name = d.name.str();
                TypeId ty = arena.addType(ExternType{name, {}, builtin->externType, std::nullopt, {}, nullptr, "Roblox", {}});
                if (auto [it, inserted] = classes.emplace(name, ty); inserted)
                    types[name] = TypeFun{{}, ty};
            }
        }
        auto resolve = [&](std::string name) -> TypeId {
            if (auto it = classes.find(name); it != classes.end())
                return it->second;
            if (name == "string") return builtin->stringType;
            if (name == "bool" || name == "boolean") return builtin->booleanType;
            if (name == "float" || name == "double" || name == "int" || name == "int64" || name == "number")
                return builtin->numberType;
            return builtin->anyType;
        };
        for (size_t i = 0; i < count; ++i)
        {
            const Definition& d = defs[i];
            std::string name = d.name.str();
            TypeId ty = resolve(d.type.str());
            if (d.kind == Definition::Class)
            {
                auto it = classes.find(name);
                if (it == classes.end())
                    continue;
                auto* cls = getMutable<ExternType>(it->second);
                if (ty != builtin->anyType)
                    cls->parent = ty;
                // Children can be reached by name. Rustudio validates these
                // against the live tree, which the type checker cannot see.
                cls->indexer = TableIndexer{builtin->stringType, builtin->anyType};
            }
            else if (d.kind == Definition::Global)
            {
                if (name == "Instance")
                {
                    TypeId ctor = arena.addType(FunctionType{builtin->anyTypePack, builtin->anyTypePack});
                    attachMagicFunction(ctor, std::make_shared<ClassLookup>(classes, ClassLookup::Construct));
                    TableType library{TableState::Sealed, TypeLevel{}};
                    library.props["new"] = makeProperty(ctor);
                    library.indexer = TableIndexer{builtin->stringType, builtin->anyType};
                    ty = arena.addType(std::move(library));
                    persist(ty);
                }
                if (!tryGetGlobalBinding(globals, name))
                    addGlobalBinding(globals, name, ty, "Roblox");
            }
            else if (d.kind == Definition::Alias)
                types.emplace(name, TypeFun{{}, ty});
            else
            {
                auto it = classes.find(d.owner.str());
                if (it == classes.end())
                    continue;
                TypeId owner = it->second;
                if (d.kind == Definition::Method)
                {
                    // Keep API overloads permissive. Rustudio supplies the
                    // parameter list and documentation from the API dump.
                    auto args = arena.addTypePack({owner}, builtin->anyTypePack);
                    auto results = ty == builtin->anyType ? builtin->anyTypePack : arena.addTypePack({ty});
                    ty = arena.addType(FunctionType{args, results, std::nullopt, true});
                    if (name == "GetService" && d.owner.str() == "ServiceProvider")
                        attachMagicFunction(ty, std::make_shared<ClassLookup>(classes, ClassLookup::Service));
                    if (name == "IsA" && d.owner.str() == "Object")
                        attachMagicFunction(ty, std::make_shared<ClassLookup>(classes, ClassLookup::IsA));
                }
                getMutable<ExternType>(owner)->props[name] = makeProperty(ty);
            }
        }
        for (const auto& [name, ty] : classes)
            persist(ty);
        freeze(arena);
    }

    bool query(std::string source, const Position* cursor, void* out, Emit emit)
    {
        if (source != document.source || !frontend.getSourceModule("editor"))
        {
            frontend.clear();
            document.source = std::move(source);
            frontend.check("editor");
        }
        ModulePtr module = frontend.moduleResolver.getModule("editor");
        if (!module || module->timeout || module->cancelled)
        {
            frontend.clear();
            document.source.clear();
            return false;
        }
        ToStringOptions options;
        options.hideTableKind = true;
        options.functionTypeArguments = true;
        if (cursor)
        {
            auto suggestions = autocomplete(frontend, "editor", *cursor, {});
            for (auto& [name, entry] : suggestions.entryMap)
            {
                if (entry.kind != AutocompleteEntryKind::Property)
                    continue;
                if (entry.containingExternType)
                {
                    emit(out, {text(name), text((*entry.containingExternType)->name), 0, 0, 0, 0, Item::ClassMember});
                    continue;
                }
                if (entry.wrongIndexType || !entry.type)
                    continue;
                TypeId ty = follow(*entry.type);
                Item::Kind kind = Item::Property;
                if (auto fn = get<FunctionType>(ty))
                    kind = fn->hasSelf || entry.replaceDotWithColon ? Item::Method : Item::Function;
                emit(out, {text(name), text(toString(ty, options)), 0, 0, 0, 0, kind});
            }
            return true;
        }
        auto send = [&](Item::Kind kind, Location loc, std::string_view detail) {
            emit(out, {{}, text(detail), loc.begin.line, loc.begin.column, loc.end.line, loc.end.column, kind});
        };
        if (module->mode == Mode::NoCheck)
        {
            send(Item::NoCheck, {}, {});
            return true;
        }
        for (const auto& error : module->errors)
        {
            // The recovering parser and Rustudio's place resolver own these.
            if (get<SyntaxError>(error) || get<UnknownRequire>(error))
                continue;
            const auto* unknown = get<UnknownSymbol>(error);
            bool global = unknown && unknown->context == UnknownSymbol::Binding;
            send(global ? Item::UnknownGlobal : Item::Error, error.location, toString(error));
        }
        std::unordered_map<TypeId, std::string> labels;
        auto hover = [&](Item::Kind kind, Location loc, TypeId ty) {
            ty = follow(ty);
            if (get<AnyType>(ty) || get<UnknownType>(ty) || get<ErrorType>(ty))
                return;
            auto [it, inserted] = labels.try_emplace(ty);
            if (inserted)
                it->second = toString(ty, options);
            send(kind, loc, it->second);
        };
        for (const auto& [loc, scope] : module->scopes)
            for (const auto& [sym, binding] : scope->bindings)
                if (sym.local)
                    hover(Item::Local, sym.local->location, binding.typeId);
        for (const auto& [expr, ty] : module->astTypes)
        {
            if (expr->is<AstExprLocal>())
                hover(Item::Local, expr->location, ty);
            else if (auto field = expr->as<AstExprIndexName>())
                hover(Item::Field, field->indexLocation, ty);
        }
        return true;
    }
};
} // namespace

extern "C" void* rustudio_analysis_create(const Definition* defs, size_t count, double budget) noexcept
{
    try { return new Editor(defs, count, budget); }
    catch (...) { return nullptr; }
}

extern "C" void rustudio_analysis_destroy(void* editor) noexcept
{
    delete static_cast<Editor*>(editor);
}

extern "C" bool rustudio_analysis_query(void* editor, Text source, bool complete, uint32_t line, uint32_t column, void* out, Emit emit) noexcept
{
    if (!editor || !emit)
        return false;
    try
    {
        Luau::Position pos{line, column};
        return static_cast<Editor*>(editor)->query(source.str(), complete ? &pos : nullptr, out, emit);
    }
    catch (...) { return false; }
}
