//! Names in scope, and which overload a call means.
//!
//! Derived from ReShade (effect_symbol_table.cpp),
//! Copyright (C) 2014 Patrick Mours, BSD-3-Clause: see LICENSE-RESHADE.

use std::collections::HashMap;
use std::sync::LazyLock;

use crate::diagnostics::Location;
use crate::types::{q, Base, Constant, Dim, Elem, Expr, Type};

/// A symbol whose definition had an error: later uses stay quiet.
pub(crate) const BROKEN: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SymbolKind {
    Variable,
    Constant,
    Function,
    Struct,
}

#[derive(Clone, Debug)]
pub(crate) struct Symbol {
    pub kind: SymbolKind,
    pub id: u32,
    pub ty: Type,
    pub constant: Constant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Scope {
    pub name: String,
    pub level: u32,
    pub namespace: u32,
}

impl Scope {
    pub fn global() -> Self {
        Scope { name: "::".into(), level: 0, namespace: 0 }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Scoped {
    pub symbol: Symbol,
    pub scope: Scope,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Param {
    pub ty: Option<Type>,
    pub id: u32,
    pub name: String,
    pub semantic: String,
    pub at: Location,
    pub default: Option<Constant>,
}

impl Param {
    pub fn ty(&self) -> Type {
        self.ty.unwrap_or(Type::VOID)
    }
}

pub(crate) struct Intrinsic {
    /// Which implementation (`tex2D.1`).
    pub code: &'static str,
    pub ret: Type,
    pub params: Vec<Type>,
}

static INTRINSICS: LazyLock<HashMap<&'static str, Vec<Intrinsic>>> = LazyLock::new(|| {
    let mut map: HashMap<_, Vec<_>> = HashMap::new();
    for line in include_str!("intrinsics.txt").lines().filter(|l| !l.starts_with('#')) {
        let mut words = line.split(' ');
        if let (Some(name), Some(code), Some(ret)) = (words.next(), words.next(), words.next()) {
            let params = words.map(table_type).collect();
            map.entry(name).or_default().push(Intrinsic { code, ret: table_type(ret), params });
        }
    }
    map
});

/// A type as intrinsics.txt writes it: `float3x2`, `out_int2`,
/// `inout_storage2d_uint`, `sampler2d_float4`.
fn table_type(word: &str) -> Type {
    let (quals, word) = match word.split_once('_') {
        Some(("out", rest)) => (q::OUT, rest),
        Some(("inout", rest)) => (q::INOUT, rest),
        _ => (0, word),
    };
    let (object, word) = match word.split_once('_') {
        Some((object, rest)) => (object, rest),
        None => ("", word),
    };
    let digits = word.find(|c: char| c.is_ascii_digit()).unwrap_or(word.len());
    let size = &word.as_bytes()[digits..];
    let dim = |i: usize| size.get(i).map_or(1, |c| c - b'0');
    let (rows, cols) = (dim(0), dim(2));
    let (base, elem) = match &word[..digits] {
        "bool" => (Base::Bool, Elem::Int),
        "int" => (Base::Int, Elem::Int),
        "uint" => (Base::Uint, Elem::Uint),
        "float" => (Base::Float, Elem::Float),
        _ => return Type::VOID,
    };
    let texture = |s: &str| match s {
        "1d" => Dim::D1,
        "3d" => Dim::D3,
        _ => Dim::D2,
    };
    let mut ty = Type::new(base, rows, cols);
    ty.quals = quals;
    if let Some(d) = object.strip_prefix("sampler") {
        ty.base = Base::Sampler(texture(d), elem);
    } else if let Some(d) = object.strip_prefix("storage") {
        ty.base = Base::Storage(texture(d), elem);
    } else if quals == q::INOUT {
        // (atomics on shared variables)
        ty.quals |= q::GROUPSHARED;
    }
    ty
}

pub(crate) enum Resolved {
    Function(Symbol),
    Intrinsic(&'static Intrinsic),
    Ambiguous,
    None,
}

pub(crate) struct Symbols {
    pub scope: Scope,
    names: HashMap<String, Vec<Scoped>>,
    /// Local names in the order they were made, with their level.
    locals: Vec<(u32, String)>,
}

impl Symbols {
    pub fn new() -> Self {
        Symbols { scope: Scope::global(), names: HashMap::new(), locals: Vec::new() }
    }

    pub fn enter(&mut self) {
        self.scope.level += 1;
    }

    pub fn enter_namespace(&mut self, name: &str) {
        self.scope.name += name;
        self.scope.name += "::";
        self.scope.level += 1;
        self.scope.namespace += 1;
    }

    pub fn leave(&mut self) {
        while self.locals.last().is_some_and(|(level, _)| *level >= self.scope.level) {
            let (level, name) = self.locals.pop().unwrap();
            if let Some(list) = self.names.get_mut(&name) {
                if let Some(i) =
                    list.iter().rposition(|s| s.scope.level == level && s.scope.level > s.scope.namespace)
                {
                    list.remove(i);
                }
            }
        }
        self.scope.level = self.scope.level.saturating_sub(1);
    }

    pub fn leave_namespace(&mut self) {
        let name = &self.scope.name[..self.scope.name.len() - 2];
        let end = name.rfind("::").map_or(0, |i| i + 2);
        self.scope.name.truncate(end);
        self.scope.level = self.scope.level.saturating_sub(1);
        self.scope.namespace = self.scope.namespace.saturating_sub(1);
    }

    /// False when the name is taken.
    pub fn insert(&mut self, name: &str, symbol: Symbol, global: bool, params: &[Vec<Param>]) -> bool {
        if let Some(list) = self.names.get(name) {
            let is_function = symbol.kind == SymbolKind::Function;
            // (a function is defined with its own scope entered already)
            let level = if is_function { self.scope.namespace } else { self.scope.level };
            for s in list.iter().rev().filter(|s| s.scope.level == level && s.scope.name == self.scope.name) {
                // (some effects define constants again)
                if s.symbol.kind == SymbolKind::Constant {
                    continue;
                }
                if s.symbol.kind != SymbolKind::Function || !is_function {
                    return false;
                }
                let of = |d: u32| params.get(d as usize);
                if let (Some(a), Some(b)) = (of(s.symbol.ty.def), of(symbol.ty.def)) {
                    if a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.ty() == b.ty()) {
                        return false;
                    }
                }
            }
        }
        if !global {
            let scoped = Scoped { symbol, scope: self.scope.clone() };
            self.locals.push((self.scope.level, name.to_owned()));
            insert_sorted(self.names.entry(name.to_owned()).or_default(), scoped);
            return true;
        }
        // A global symbol can be named from every enclosing namespace.
        let full = self.scope.name.clone();
        let mut level = 0;
        let mut pos = 0;
        while let Some(next) = full[pos..].find("::") {
            pos += next + 2;
            let scope = Scope { name: full[..pos].to_owned(), level, namespace: level };
            let key = format!("{}{name}", &full[pos..]);
            insert_sorted(self.names.entry(key).or_default(), Scoped { symbol: symbol.clone(), scope });
            level += 1;
        }
        true
    }

    fn visible(s: &Scoped, from: &Scope) -> bool {
        s.scope.level <= from.level
            && s.scope.namespace <= from.namespace
            && (s.scope.namespace != from.namespace || s.scope.name == from.name)
    }

    pub fn find(&self, name: &str, from: &Scope, exclusive: bool) -> Option<Scoped> {
        let mut function = None;
        for s in self.names.get(name)?.iter().rev() {
            if !Self::visible(s, from) || (exclusive && s.scope.level < from.level) {
                continue;
            }
            // A variable goes before a function of the same name.
            if s.symbol.kind != SymbolKind::Function {
                return Some(s.clone());
            }
            function.get_or_insert(s);
        }
        function.cloned()
    }

    pub fn resolve(&self, name: &str, args: &[Expr], from: &Scope, params: &[Vec<Param>]) -> Resolved {
        let mut best: Option<(&Scoped, Vec<Type>, u32)> = None;
        let mut count = 0;
        let list = self.names.get(name).map_or(&[][..], Vec::as_slice);
        for s in list.iter().rev() {
            if s.symbol.kind != SymbolKind::Function || !Self::visible(s, from) {
                continue;
            }
            let Some(have) = params.get(s.symbol.ty.def as usize) else { continue };
            if args.len() > have.len() || (args.len() < have.len() && have[args.len()].default.is_none()) {
                continue;
            }
            // Functions of a closer namespace hide those further out.
            let namespace = if from.name.starts_with(&s.scope.name) { s.scope.namespace } else { 0 };
            if best.as_ref().is_some_and(|b| namespace < b.2) {
                continue;
            }
            let types: Vec<Type> = have.iter().map(Param::ty).collect();
            let rival = best.as_ref().filter(|b| b.2 == namespace).map(|b| b.1.as_slice());
            let mut order = compare(args, &types, rival, false);
            if args.is_empty() && order == 0 {
                let no_params = |t: &[Type]| i32::from(t.is_empty());
                order = rival.map_or(0, no_params) - no_params(&types);
            }
            if order < 0 {
                best = Some((s, types, namespace));
                count = 1;
            } else if order == 0 {
                count += 1;
            }
        }
        if let (1, Some((s, ..))) = (count, &best) {
            return Resolved::Function(s.symbol.clone());
        }
        if count > 1 {
            return Resolved::Ambiguous;
        }
        let mut best: Option<&'static Intrinsic> = None;
        for i in INTRINSICS.get(name).map_or(&[][..], Vec::as_slice) {
            if i.params.len() != args.len() {
                continue;
            }
            let order = compare(args, &i.params, best.map(|b| b.params.as_slice()), true);
            if order < 0 {
                best = Some(i);
                count = 1;
            } else if order == 0 {
                count += 1;
            }
        }
        match (count, best) {
            (1, Some(i)) => Resolved::Intrinsic(i),
            (0, _) | (_, None) => Resolved::None,
            _ => Resolved::Ambiguous,
        }
    }
}

/// Keeps a name's symbols in order of their namespace level.
fn insert_sorted(list: &mut Vec<Scoped>, s: Scoped) {
    let at = list.partition_point(|x| x.scope.namespace <= s.scope.namespace);
    list.insert(at, s);
}

/// Negative when `a` fits the arguments better than `b`, 0 when equally.
fn compare(args: &[Expr], a: &[Type], b: Option<&[Type]>, intrinsic: bool) -> i32 {
    // An intrinsic whose parameters share a type gets its arguments
    // converted to a common one first, as operators do: min(1, 0.5).
    let shared = intrinsic
        && args.iter().zip(a).all(|(e, p)| e.ty.is_numeric() && p.is_numeric() && p.base == a[0].base);
    let common = args.iter().map(|e| e.ty.base).max().filter(|_| shared);
    let ranks = |params: &[Type]| -> Option<Vec<u32>> {
        let mut ranks = Vec::with_capacity(args.len());
        for (e, p) in args.iter().zip(params) {
            let ty = Type { base: common.unwrap_or(e.ty.base), ..e.ty };
            ranks.push(Some(Type::rank(&ty, p)).filter(|r| *r != 0)?);
        }
        ranks.sort_unstable();
        Some(ranks)
    };
    let Some(b) = b else { return if ranks(a).is_some() { -1 } else { 1 } };
    match (ranks(a), ranks(b)) {
        // (the worst conversions are compared first)
        (Some(a), Some(b)) => match a.cmp(&b) {
            std::cmp::Ordering::Greater => -1,
            std::cmp::Ordering::Less => 1,
            std::cmp::Ordering::Equal => 0,
        },
        (Some(_), None) => -1,
        (None, Some(_)) => 1,
        (None, None) => 0,
    }
}
