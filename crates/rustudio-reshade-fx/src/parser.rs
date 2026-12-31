//! Parses ReShade FX, checks it and has [`Codegen`] write the shaders.
//!
//! Derived from ReShade (effect_parser_exp.cpp, effect_parser_stmt.cpp),
//! Copyright (C) 2014 Patrick Mours, BSD-3-Clause: see LICENSE-RESHADE.
//! The nesting limits and the counting of loop steps are rustudio's.

use std::collections::HashMap;
use std::rc::Rc;

use crate::codegen::{Codegen, Function, Id};
use crate::compile::Options;
use crate::diagnostics::{Location, Log};
use crate::lexer::{tok_name, Lexer, Tok, Token};
use crate::module::*;
use crate::symbols::{Param, Resolved, Scope, Symbol, SymbolKind, Symbols, BROKEN};
use crate::types::{q, Expr, UNSIZED};

/// Brackets, operators and lists inside each other at most (two for each
/// pair of brackets).
const MAX_EXPRESSION_DEPTH: u32 = 512;
/// Statements and namespaces inside each other at most (naga takes about
/// twice as many brackets).
const MAX_STATEMENT_DEPTH: u32 = 56;

pub(crate) struct Parser<'a> {
    lexer: Lexer,
    token: Token,
    next: Token,
    cg: Codegen,
    symbols: Symbols,
    log: &'a mut Log,
    options: &'a Options,
    expression_depth: u32,
    statement_depth: u32,
    breakable: u32,
    loops: u32,
    /// The last local with a constant start: `int i = 0`.
    start: Option<(Id, f64)>,
    /// The last comparison of a variable with a constant.
    compare: Option<Simple>,
    /// The last change of a variable by a constant.
    step: Option<Simple>,
}

/// A simple expression on a variable: where it starts and ends.
#[derive(Clone, Copy)]
struct Simple {
    id: Id,
    op: Tok,
    value: f64,
    at: Location,
    end: usize,
}

/// What parsing goes back to.
struct Saved {
    lexer: Lexer,
    next: Token,
}

pub(crate) fn parse(text: Vec<u8>, options: &Options, log: &mut Log) -> Option<Effect> {
    let text: Rc<[u8]> = text.into();
    let mut cg = Codegen::new();
    cg.atomics = atomic_names(&text, log);
    let mut lexer = Lexer::for_parser(text);
    let next = lexer.lex(log);
    let mut p = Parser {
        lexer,
        token: next.clone(),
        next,
        cg,
        symbols: Symbols::new(),
        log,
        options,
        expression_depth: 0,
        statement_depth: 0,
        breakable: 0,
        loops: 0,
        start: None,
        compare: None,
        step: None,
    };
    let mut ok = true;
    let mut last = true;
    while !p.peek(Tok::Eof) {
        if !p.parse_top(&mut last) {
            ok = false;
            break;
        }
        ok &= last;
    }
    let places = std::mem::take(&mut p.cg.pass_places);
    let (effect, problems) = p.cg.finish();
    for (t, pass, message) in problems {
        let at = places.get(&(t, pass)).copied().unwrap_or_default();
        p.log.error(at, message);
    }
    (ok && p.log.errors == 0).then_some(effect)
}

/// The variables `atomicAdd(x, ..)` and the like are used on.
fn atomic_names(text: &Rc<[u8]>, log: &mut Log) -> std::collections::HashSet<String> {
    let mut names = std::collections::HashSet::new();
    if !text.windows(6).any(|w| w == b"atomic") {
        return names;
    }
    let mut lexer = Lexer::for_parser(text.clone());
    loop {
        let t = lexer.lex(log);
        match t.id {
            Tok::Eof => return names,
            Tok::Ident if t.text.starts_with("atomic") => {}
            _ => continue,
        }
        if lexer.lex(log).id != Tok::Ch(b'(') {
            continue;
        }
        let mut name = String::new();
        loop {
            let t = lexer.lex(log);
            match t.id {
                Tok::Ident => name = t.text,
                Tok::ColonColon => {}
                _ => break,
            }
        }
        names.insert(name);
    }
}

fn upper(mut s: String) -> String {
    s.make_ascii_uppercase();
    s
}

/// TEXCOORD is TEXCOORD0, and SV_POSITION0 is SV_POSITION.
fn semantic(s: String) -> (String, bool) {
    let mut s = upper(s);
    let system = s.starts_with("SV_");
    let digits = s.len() - s.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    if !system && digits == 0 {
        s.push('0');
    } else if system && digits == 1 && s.ends_with('0') {
        s.pop();
    }
    (s, system)
}

const BOOL: Type = Type::new(Base::Bool, 1, 1);
const INT: Type = Type::new(Base::Int, 1, 1);
const UINT: Type = Type::new(Base::Uint, 1, 1);

impl Parser<'_> {
    // --------------------------------------------------------------- tokens

    fn error(&mut self, at: Location, message: impl Into<String>) {
        self.log.error(at, message);
    }

    fn warning(&mut self, at: Location, message: impl Into<String>) {
        self.log.warning(at, message);
    }

    fn save(&self) -> Saved {
        Saved { lexer: self.lexer.clone(), next: self.next.clone() }
    }

    fn restore(&mut self, s: Saved) {
        self.lexer = s.lexer;
        self.next = s.next;
    }

    /// Reports `message` and reads nothing more.
    fn stop(&mut self, message: &str) {
        self.log.error(self.next.at, message);
        self.next = Token::eof(self.next.at);
        self.lexer = Lexer::for_parser(Rc::from(&[][..]));
    }

    fn peek(&self, id: Tok) -> bool {
        self.next.id == id
    }

    fn peek_ch(&self, c: u8) -> bool {
        self.peek(Tok::Ch(c))
    }

    fn consume(&mut self) {
        let next = self.lexer.lex(self.log);
        self.token = std::mem::replace(&mut self.next, next);
    }

    fn skip_past(&mut self, c: u8) {
        while !self.accept_ch(c) && !self.peek(Tok::Eof) {
            self.consume();
        }
    }

    fn accept(&mut self, id: Tok) -> bool {
        let yes = self.peek(id);
        if yes {
            self.consume();
        }
        yes
    }

    fn accept_ch(&mut self, c: u8) -> bool {
        self.accept(Tok::Ch(c))
    }

    fn expect(&mut self, id: Tok) -> bool {
        if self.accept(id) {
            return true;
        }
        let message = format!("syntax error: unexpected '{}', expected '{}'", tok_name(self.next.id), tok_name(id));
        self.error(self.next.at, message);
        false
    }

    fn expect_ch(&mut self, c: u8) -> bool {
        self.expect(Tok::Ch(c))
    }

    fn unexpected(&mut self, expected: &str) {
        let what = if expected.is_empty() { String::new() } else { format!(", expected {expected}") };
        let message = format!("syntax error: unexpected '{}'{what}", tok_name(self.next.id));
        self.error(self.next.at, message);
    }

    fn take_text(&mut self) -> String {
        std::mem::take(&mut self.token.text)
    }

    /// One level further into an expression; false at the limit.
    fn deeper(&mut self) -> bool {
        self.expression_depth += 1;
        if self.expression_depth > MAX_EXPRESSION_DEPTH {
            self.expression_depth -= 1;
            self.stop("expressions are nested too deeply");
            return false;
        }
        true
    }

    /// The name of a symbol with what it means, if anything.
    fn parse_name(&mut self) -> Option<(String, Option<crate::symbols::Scoped>)> {
        // (a leading :: starts at the global namespace)
        let global = self.accept(Tok::ColonColon);
        if global && !self.expect(Tok::Ident) {
            return None;
        }
        if !global && !self.accept(Tok::Ident) {
            self.unexpected("");
            return None;
        }
        let mut name = self.take_text();
        while self.accept(Tok::ColonColon) {
            if !self.expect(Tok::Ident) {
                return None;
            }
            name += "::";
            name += &self.take_text();
        }
        let symbol = if global {
            self.symbols.find(&name, &Scope::global(), true)
        } else {
            self.symbols.find(&name, &self.symbols.scope, false)
        };
        Some((name, symbol))
    }

    // ---------------------------------------------------------------- types

    fn accept_type(&mut self, t: &mut Type) -> bool {
        let quals = t.quals;
        *t = Type { quals, ..Type::VOID };
        if self.peek(Tok::Ident) || self.peek(Tok::ColonColon) {
            let saved = self.save();
            if let Some((_, Some(s))) = self.parse_name() {
                if s.symbol.kind == SymbolKind::Struct {
                    (t.base, t.def) = (Base::Struct, s.symbol.ty.def);
                    return true;
                }
            }
            self.restore(saved);
            return false;
        }
        let set = |t: &mut Type, base, rows, cols| (t.base, t.rows, t.cols) = (base, rows, cols);
        match self.next.id {
            Tok::Vector | Tok::Matrix => {
                let is_matrix = self.peek(Tok::Matrix);
                self.consume();
                set(t, Base::Float, 4, if is_matrix { 4 } else { 1 });
                return !self.accept_ch(b'<') || self.parse_sized(t, is_matrix);
            }
            Tok::Sampler(_) | Tok::Storage(_) => {
                let id = self.next.id;
                self.consume();
                let mut elem = Elem::Float;
                (t.rows, t.cols) = (4, 1);
                if self.accept_ch(b'<') {
                    if !self.parse_element(t) {
                        return false;
                    }
                    if !t.is_numeric() || t.is_matrix() {
                        self.error(self.token.at, "the element type must fit in four 32-bit quantities");
                        return false;
                    }
                    elem = t.elem().unwrap_or(Elem::Float);
                    if !self.expect_ch(b'>') {
                        return false;
                    }
                }
                t.base = match id {
                    Tok::Sampler(d) => Base::Sampler(d, elem),
                    Tok::Storage(d) => Base::Storage(d, elem),
                    _ => Base::Void,
                };
                return true;
            }
            Tok::Void => {}
            Tok::Num(base, rows, cols) => set(t, base, rows, cols),
            Tok::StringType => t.base = Base::String,
            Tok::Texture(d) => t.base = Base::Texture(d),
            _ => return false,
        }
        self.consume();
        self.check_matrix(t);
        true
    }

    fn check_matrix(&mut self, t: &mut Type) {
        if t.is_matrix() && !t.is_floating() {
            let message = "integer and boolean matrix types are not supported, using floating-point matrix type instead";
            self.warning(self.token.at, message);
            t.base = Base::Float;
        }
    }

    /// The type between `<` and `>`: a plain one like `float` or `int4`.
    fn parse_element(&mut self, t: &mut Type) -> bool {
        let Tok::Num(base, rows, cols) = self.next.id else {
            self.unexpected("an element type");
            return false;
        };
        self.consume();
        (t.base, t.rows, t.cols) = (base, rows, cols);
        true
    }

    /// The rest of `vector<float, 3>` or `matrix<float, 3, 4>`.
    fn parse_sized(&mut self, t: &mut Type, is_matrix: bool) -> bool {
        if !self.parse_element(t) {
            return false;
        }
        if !t.is_scalar() {
            self.error(self.token.at, "the element type must be a scalar type");
            return false;
        }
        for dimension in 0..if is_matrix { 2 } else { 1 } {
            if !self.expect_ch(b',') || !self.expect(Tok::Int) {
                return false;
            }
            let n = self.token.bits;
            if !(1..=4).contains(&n) {
                self.error(self.token.at, "dimensions must be between 1 and 4");
                return false;
            }
            if dimension == 0 {
                t.rows = n as u8;
            } else {
                t.cols = n as u8;
            }
        }
        self.check_matrix(t);
        self.expect_ch(b'>')
    }

    fn parse_qualifiers(&mut self, t: &mut Type) {
        loop {
            let bit = match self.next.id {
                Tok::Extern => q::EXTERN,
                Tok::Static => q::STATIC,
                Tok::Uniform => q::UNIFORM,
                Tok::Volatile => q::VOLATILE,
                Tok::Precise => q::PRECISE,
                Tok::Groupshared => q::GROUPSHARED,
                Tok::In => q::IN,
                Tok::Out => q::OUT,
                Tok::Inout => q::INOUT,
                Tok::Const => q::CONST,
                Tok::Linear => q::LINEAR,
                Tok::Noperspective => q::NOPERSPECTIVE,
                Tok::Centroid => q::CENTROID,
                Tok::Nointerpolation => q::NOINTERPOLATION,
                _ => return,
            };
            self.consume();
            if t.has(bit) {
                self.warning(self.token.at, "duplicate usages specified");
            }
            t.quals |= bit;
        }
    }

    fn parse_type(&mut self, t: &mut Type) -> bool {
        t.quals = 0;
        self.parse_qualifiers(t);
        if !self.accept_type(t) {
            return false;
        }
        if t.is_integral() && t.quals & (q::CENTROID | q::NOPERSPECTIVE) != 0 {
            self.error(self.token.at, "signature specifies invalid interpolation mode for integer component type");
            return false;
        }
        if t.has(q::CENTROID) && !t.has(q::NOPERSPECTIVE) {
            t.quals |= q::LINEAR;
        }
        true
    }

    fn parse_array_length(&mut self, t: &mut Type) -> bool {
        t.array = 0;
        if self.accept_ch(b'[') {
            if self.accept_ch(b']') {
                t.array = UNSIZED;
            } else {
                let mut e = Expr::default();
                if !self.parse_expression(&mut e) || !self.expect_ch(b']') {
                    return false;
                }
                if !e.is_constant || !e.ty.is_scalar() || !e.ty.is_integral() {
                    self.error(e.at, "array dimensions must be literal scalar expressions");
                    return false;
                }
                t.array = e.constant.v[0];
                if !(1..=65_536).contains(&t.array) {
                    self.error(e.at, "array dimension must be between 1 and 65536");
                    return false;
                }
            }
        }
        if self.peek_ch(b'[') {
            self.error(self.next.at, "arrays cannot be multi-dimensional");
            return false;
        }
        true
    }

    // ---------------------------------------------------------- expressions

    fn parse_expression(&mut self, e: &mut Expr) -> bool {
        loop {
            if !self.parse_assignment(e) {
                return false;
            }
            // (of "a, b, c" the last one counts)
            if !self.accept_ch(b',') {
                return true;
            }
            *e = Expr::default();
        }
    }

    fn need_numeric(&mut self, e: &Expr) -> bool {
        let ok = e.ty.is_numeric() && !e.ty.is_array();
        if !ok {
            self.error(e.at, "scalar, vector, or matrix expected");
        }
        ok
    }

    fn need_integral(&mut self, e: &Expr) -> bool {
        let ok = e.ty.is_integral() && e.ty.is_numeric() && !e.ty.is_array();
        if !ok {
            self.error(e.at, "int or unsigned int type required");
        }
        ok
    }

    /// The checks before `++`, `--` and compound assignments.
    fn need_assignable(&mut self, e: &Expr, at: Location) -> bool {
        if e.ty.has(q::CONST) || !e.is_lvalue {
            self.error(at, "l-value specifies const object");
            return false;
        }
        true
    }

    fn warn_truncation(&mut self, e: &Expr, to: &Type) {
        if e.ty.components() > to.components() {
            self.warning(e.at, "implicit truncation of vector type");
        }
    }

    /// Notes `x += c` and the like on a plain variable.
    fn note_step(&mut self, e: &Expr, op: Tok, by: f64, at: Location) {
        let plain = e.is_lvalue && e.chain.is_empty() && e.ty.is_scalar();
        let end = self.next.offset;
        self.step = plain.then_some(Simple { id: e.base, op, value: by, at, end });
    }

    /// Loads a variable now, so that what follows can't change the value.
    fn settle(&mut self, e: &mut Expr) {
        if e.is_lvalue && !e.ty.is_object() {
            let id = self.cg.load(e, true);
            e.set_rvalue(e.at, id, e.ty);
        }
    }

    fn increment(&mut self, e: &Expr, op: Tok, at: Location, postfix: bool) -> Option<Id> {
        if !self.need_assignable(e, at) {
            return None;
        }
        if e.ty.is_boolean() {
            self.error(e.at, "operator cannot be used with a bool lvalue");
            return None;
        }
        let one = self.cg.number(&e.ty, 1);
        let value = self.cg.load(e, true);
        let result = self.cg.binary(op, &e.ty, value, one);
        self.cg.store(e, result);
        let by = if op == Tok::PlusPlus { 1.0 } else { -1.0 };
        self.note_step(e, op, by, if postfix { e.at } else { at });
        Some(value)
    }

    fn parse_unary(&mut self, e: &mut Expr) -> bool {
        if !self.deeper() {
            return false;
        }
        let ok = self.parse_unary_inner(e);
        self.expression_depth -= 1;
        ok
    }

    fn parse_unary_inner(&mut self, e: &mut Expr) -> bool {
        let at = self.next.at;
        let precise = e.ty.has(q::PRECISE);
        match self.next.id {
            op @ (Tok::Ch(b'!' | b'+' | b'-' | b'~') | Tok::PlusPlus | Tok::MinusMinus) => {
                self.consume();
                if !self.parse_unary(e) || !self.need_numeric(e) {
                    return false;
                }
                match op {
                    Tok::PlusPlus | Tok::MinusMinus => {
                        if self.increment(e, op, at, false).is_none() {
                            return false;
                        }
                    }
                    Tok::Ch(b'+') => {}
                    _ => {
                        if op == Tok::Ch(b'~') && !e.ty.is_integral() {
                            self.error(e.at, "int or unsigned int type required");
                            return false;
                        }
                        if op == Tok::Ch(b'!') {
                            if e.ty.is_matrix() {
                                self.error(e.at, "operator cannot be used with a matrix");
                                return false;
                            }
                            e.cast(Type::new(Base::Bool, e.ty.rows, e.ty.cols));
                        }
                        if !e.fold_unary(op) {
                            let value = self.cg.load(e, false);
                            let result = self.cg.unary(op, &e.ty, value);
                            e.set_rvalue(at, result, e.ty);
                        }
                    }
                }
            }
            Tok::Ch(b'(') => {
                self.consume();
                let saved = self.save();
                let mut to = Type::VOID;
                if self.accept_type(&mut to) {
                    if !self.peek_ch(b'(') {
                        // A cast: (float3)x.
                        if !self.expect_ch(b')') || !self.parse_unary(e) {
                            return false;
                        }
                        return e.ty == to || self.cast_checked(e, to, at);
                    }
                    // (a constructor call in brackets)
                    self.restore(saved);
                }
                if !self.parse_expression(e) || !self.expect_ch(b')') {
                    return false;
                }
            }
            Tok::True | Tok::False => {
                self.consume();
                e.set_scalar(at, Base::Bool, u32::from(self.token.id == Tok::True));
            }
            Tok::Int | Tok::Uint | Tok::Float => {
                self.consume();
                let base = match self.token.id {
                    Tok::Int => Base::Int,
                    Tok::Uint => Base::Uint,
                    _ => Base::Float,
                };
                e.set_scalar(at, base, self.token.bits);
            }
            Tok::Str => {
                let mut text = String::new();
                while self.accept(Tok::Str) {
                    text += &self.take_text();
                }
                let c = Constant { text, ..Constant::default() };
                e.set_constant(at, c, Type { base: Base::String, ..Type::VOID });
            }
            _ => {
                let mut to = Type::VOID;
                let ok = if self.accept_type(&mut to) {
                    self.parse_constructor(e, to, at, precise)
                } else {
                    self.parse_identifier(e, at, precise)
                };
                if !ok {
                    return false;
                }
            }
        }
        if !self.parse_postfix(e) {
            return false;
        }
        if !e.is_lvalue && precise {
            e.ty.quals |= q::PRECISE;
        }
        true
    }

    fn cast_checked(&mut self, e: &mut Expr, to: Type, at: Location) -> bool {
        if Type::rank(&e.ty, &to) == 0 {
            self.error(at, format!("cannot convert from '{}' to '{}'", e.ty.describe(), to.describe()));
            return false;
        }
        e.cast(to);
        true
    }

    /// A list of expressions up to `)`; each value is taken when it is its
    /// turn.
    fn parse_arguments(&mut self, precise: bool, values: &mut Vec<Expr>, places: &mut Vec<Expr>) -> bool {
        let mut loaded = false;
        while !self.peek_ch(b')') {
            if !values.is_empty() && !self.expect_ch(b',') {
                return false;
            }
            let mut e = Expr::with_precise(precise);
            if !self.parse_assignment(&mut e) {
                return false;
            }
            places.push(e.clone());
            if loaded || !self.peek_ch(b')') {
                loaded |= e.is_lvalue;
                self.settle(&mut e);
            }
            values.push(e);
        }
        self.expect_ch(b')')
    }

    fn parse_constructor(&mut self, e: &mut Expr, to: Type, at: Location, precise: bool) -> bool {
        if !self.expect_ch(b'(') {
            return false;
        }
        if !to.is_numeric() {
            self.error(at, "constructors only defined for numeric base types");
            return false;
        }
        let (mut args, mut places) = (Vec::new(), Vec::new());
        if !self.parse_arguments(precise, &mut args, &mut places) {
            return false;
        }
        for a in &args {
            if !a.ty.is_numeric() || a.ty.is_array() {
                self.error(a.at, "cannot convert non-numeric types");
                return false;
            }
        }
        if args.iter().map(|a| a.ty.components()).sum::<usize>() != to.components() || args.is_empty() {
            self.error(at, "incorrect number of arguments to numeric-type constructor");
            return false;
        }
        if args.iter().all(|a| a.is_constant) {
            let mut c = Constant::default();
            let mut i = 0;
            for a in &mut args {
                a.cast_base(to.base);
                let n = a.ty.components();
                c.v[i..i + n].copy_from_slice(&a.constant.v[..n]);
                i += n;
            }
            e.set_constant(at, c, to);
            return true;
        }
        if args.len() == 1 && !(args[0].ty.is_matrix() && to.is_vector()) {
            // One argument: the same as a cast.
            *e = args.remove(0);
            e.cast(to);
            return true;
        }
        let mut parts = Vec::new();
        for mut a in args {
            if a.ty.is_scalar() {
                a.cast_base(to.base);
                parts.push(self.cg.load(&a, false));
                continue;
            }
            // (its components one by one, from a value loaded once)
            let id = self.cg.load(&a, false);
            a.set_rvalue(a.at, id, a.ty);
            for i in 0..a.ty.components() as i8 {
                let mut one = a.clone();
                let cols = a.ty.cols as i8;
                one.swizzle([if a.ty.is_matrix() { i / cols * 4 + i % cols } else { i }, -1, -1, -1], 1);
                one.cast_base(to.base);
                parts.push(self.cg.load(&one, false));
            }
        }
        let id = self.cg.construct(&to, &parts);
        e.set_rvalue(at, id, to);
        true
    }

    fn parse_identifier(&mut self, e: &mut Expr, at: Location, precise: bool) -> bool {
        let Some((name, symbol)) = self.parse_name() else { return false };
        if self.accept_ch(b'(') {
            if symbol.as_ref().is_some_and(|s| s.symbol.kind != SymbolKind::Function) {
                self.error(at, format!("'{name}': identifier represents a variable, not a function"));
                return false;
            }
            return self.parse_call(e, &name, symbol.map(|s| s.scope), at, precise);
        }
        let Some(s) = symbol else {
            self.error(at, format!("undeclared identifier '{name}'"));
            return false;
        };
        match s.symbol.kind {
            SymbolKind::Variable => {
                e.set_lvalue(at, s.symbol.id, s.symbol.ty);
                if s.scope.level == s.scope.namespace {
                    self.cg.use_sampler(s.symbol.id);
                    self.cg.use_storage(s.symbol.id);
                }
            }
            SymbolKind::Constant => e.set_constant(at, s.symbol.constant, s.symbol.ty),
            _ => {
                self.error(at, format!("'{name}': identifier represents a function, not a variable"));
                return false;
            }
        }
        true
    }

    fn parse_call(&mut self, e: &mut Expr, name: &str, scope: Option<Scope>, at: Location, precise: bool) -> bool {
        let (mut values, mut args) = (Vec::new(), Vec::new());
        if !self.parse_arguments(precise, &mut values, &mut args) {
            return false;
        }
        let Some(current) = self.cg.current_function() else {
            self.error(at, "invalid function call outside of a function");
            return false;
        };
        let declared = scope.is_some();
        let scope = scope.unwrap_or_else(Scope::global);
        let (types, function, intrinsic, ret): (Vec<Type>, _, _, _) =
            match self.symbols.resolve(name, &args, &scope, &self.cg.params) {
                Resolved::Function(s) => {
                    let index = s.ty.def as usize;
                    let ret = self.cg.functions[index].ret();
                    (self.cg.params[index].iter().map(Param::ty).collect(), Some(index), None, ret)
                }
                Resolved::Intrinsic(i) => (i.params.clone(), None, Some(i), i.ret),
                Resolved::Ambiguous => {
                    self.error(at, format!("ambiguous function call to '{name}'"));
                    return false;
                }
                Resolved::None if declared => {
                    self.error(at, format!("no matching function overload for '{name}'"));
                    return false;
                }
                Resolved::None => {
                    self.error(at, format!("undeclared identifier or no matching intrinsic overload for '{name}'"));
                    return false;
                }
            };
        if function == Some(current) {
            self.error(at, format!("'{name}': recursive functions not allowed"));
            return false;
        }
        let mut params: Vec<Expr> = Vec::new();
        // Which are written back to their argument after the call.
        let mut copied_out = vec![false; types.len()];
        for (i, (arg, ty)) in args.iter().zip(&types).enumerate() {
            let out = ty.has(q::OUT);
            if out && (!arg.is_lvalue || (arg.ty.has(q::CONST) && !arg.ty.is_object())) {
                self.error(arg.at, "out parameters require l-value arguments");
                return false;
            }
            self.warn_truncation(arg, ty);
            let mut p = Expr::default();
            if ty.is_object() || ty.has(q::GROUPSHARED) {
                if arg.ty != *ty {
                    self.error(at, format!("no matching intrinsic overload for '{name}'"));
                    return false;
                }
                let id = if ty.has(q::GROUPSHARED) { self.cg.access(arg) } else { arg.base };
                p.set_rvalue(arg.at, id, *ty);
                params.push(p);
                continue;
            }
            let mut value = values[i].clone();
            value.cast(*ty);
            if function.is_none() && !out {
                let id = self.cg.load(&value, false);
                p.set_rvalue(arg.at, id, *ty);
                // (whether it is a constant, for the code to look at)
                (p.constant, p.is_constant) = (value.constant, value.is_constant);
            } else if out {
                let init = ty.has(q::IN).then_some(&value);
                let id = self.cg.define_variable(&Type { quals: 0, ..*ty }, "out", false, init);
                p.set_lvalue(arg.at, id, *ty);
                copied_out[i] = true;
            } else {
                let id = self.cg.load(&value, false);
                p.set_rvalue(arg.at, id, *ty);
            }
            params.push(p);
        }
        if let Some(f) = function {
            for i in args.len()..types.len() {
                let default = self.cg.params[f][i].default.clone().unwrap_or_default();
                let id = self.cg.constant(&types[i], &default);
                let mut p = Expr::default();
                p.set_rvalue(at, id, types[i]);
                params.push(p);
            }
        }
        let id = match (function, intrinsic) {
            (Some(f), _) => self.cg.call(f, &params),
            (_, Some(i)) => self.cg.intrinsic(i.code, &i.ret, &params),
            _ => 0,
        };
        if !self.check_supported(at) {
            return false;
        }
        e.set_rvalue(at, id, ret);
        for (i, arg) in args.iter().enumerate() {
            if copied_out[i] {
                let mut value = params[i].clone();
                value.cast(arg.ty);
                let id = self.cg.load(&value, false);
                self.cg.store(arg, id);
            }
        }
        true
    }

    fn check_supported(&mut self, at: Location) -> bool {
        match self.cg.unsupported.take() {
            Some(what) => {
                self.error(at, format!("not supported: {what}"));
                false
            }
            None => true,
        }
    }

    fn parse_postfix(&mut self, e: &mut Expr) -> bool {
        loop {
            let at = self.next.at;
            match self.next.id {
                op @ (Tok::PlusPlus | Tok::MinusMinus) => {
                    self.consume();
                    if !self.need_numeric(e) {
                        return false;
                    }
                    let Some(value) = self.increment(e, op, e.at, true) else { return false };
                    e.set_rvalue(at, value, e.ty);
                }
                Tok::Ch(b'.') => {
                    self.consume();
                    if !self.expect(Tok::Ident) {
                        return false;
                    }
                    let at = self.token.at;
                    let name = self.take_text();
                    if self.peek_ch(b'(') {
                        self.error(at, "objects do not have methods");
                        return false;
                    }
                    if !self.parse_subscript(e, &name, at) {
                        return false;
                    }
                }
                Tok::Ch(b'[') => {
                    self.consume();
                    if !e.ty.is_array() && !e.ty.is_vector() && !e.ty.is_matrix() {
                        let message = "array, matrix, vector, or indexable object type expected in index expression";
                        self.error(self.token.at, message);
                        return false;
                    }
                    let mut index = Expr::default();
                    if !self.parse_expression(&mut index) || !self.expect_ch(b']') {
                        return false;
                    }
                    if !index.ty.is_scalar() || !index.ty.is_integral() {
                        self.error(index.at, "invalid type for index - index must be an integer scalar");
                        return false;
                    }
                    if index.ty.is_boolean() {
                        index.cast_base(Base::Int);
                    }
                    if index.is_constant {
                        let i = index.constant.v[0];
                        let n = if e.ty.is_array() { e.ty.array } else { u32::from(e.ty.rows) };
                        if i >= n {
                            self.error(index.at, "array index out of bounds");
                            return false;
                        }
                        e.constant_index(i);
                    } else {
                        if e.is_constant {
                            // (only variables can be indexed at run time)
                            let id = self.cg.define_variable(&e.ty, "table", false, Some(e));
                            e.set_lvalue(e.at, id, e.ty);
                        }
                        let id = self.cg.load(&index, false);
                        e.dynamic_index(id);
                    }
                }
                _ => return true,
            }
        }
    }

    fn parse_subscript(&mut self, e: &mut Expr, name: &str, at: Location) -> bool {
        let bad = |why: &str| format!("invalid subscript '{name}'{why}");
        let bytes = name.as_bytes();
        let mut s = [-1i8; 4];
        if e.ty.is_array() {
            self.error(at, bad(""));
        } else if e.ty.is_struct() {
            let members = self.cg.structs.get(e.ty.def as usize).map_or(&[][..], |s| &s.members);
            if let Some(i) = members.iter().position(|m| m.name == name) {
                let ty = members[i].ty();
                e.member(i as u32, ty);
                return true;
            }
            self.error(at, bad(""));
        } else if e.ty.is_matrix() {
            // _m00_m11 counts from 0, _11_22 from 1.
            let zero_based = bytes.get(1) == Some(&b'm');
            let size = if zero_based { 4 } else { 3 };
            if bytes.len() < size || bytes.len() % size != 0 {
                self.error(at, bad(""));
                return false;
            }
            let first = if zero_based { b'0' } else { b'1' };
            for (i, part) in bytes.chunks(size).enumerate() {
                let (row, col) = (part[size - 2].wrapping_sub(first), part[size - 1].wrapping_sub(first));
                if part[0] != b'_' || (zero_based && part[1] != b'm') || row > 3 || col > 3 {
                    self.error(at, bad(""));
                    return false;
                }
                if row >= e.ty.rows || col >= e.ty.cols || i > 3 {
                    self.error(at, bad(", swizzle out of range"));
                    return false;
                }
                s[i] = (row * 4 + col) as i8;
            }
            e.swizzle(s, bytes.len() / size);
            return true;
        } else if e.ty.is_numeric() {
            if bytes.len() > 4 {
                self.error(at, bad(", swizzle too long"));
                return false;
            }
            const SETS: [&[u8; 4]; 3] = [b"xyzw", b"rgba", b"stpq"];
            let Some(set) = SETS.iter().find(|set| set.contains(&bytes[0])) else {
                self.error(at, bad(""));
                return false;
            };
            for (i, c) in bytes.iter().enumerate() {
                let Some(k) = set.iter().position(|x| x == c) else {
                    self.error(at, bad(""));
                    return false;
                };
                if k >= usize::from(e.ty.rows) {
                    self.error(at, bad(", swizzle out of range"));
                    return false;
                }
                s[i] = k as i8;
            }
            if e.ty.is_vector() {
                e.swizzle(s, bytes.len());
            } else if bytes.len() > 1 {
                // (x.xxx of a scalar is a vector)
                e.cast(Type { rows: bytes.len() as u8, ..e.ty });
            }
            return true;
        } else {
            self.error(at, bad(""));
        }
        false
    }

    fn precedence(&self) -> u32 {
        match self.next.id {
            Tok::Ch(b'?') => 1,
            Tok::PipePipe => 2,
            Tok::AndAnd => 3,
            Tok::Ch(b'|') => 4,
            Tok::Ch(b'^') => 5,
            Tok::Ch(b'&') => 6,
            Tok::EqEq | Tok::NotEq => 7,
            Tok::Ch(b'<' | b'>') | Tok::LessEq | Tok::GreaterEq => 8,
            Tok::Shl | Tok::Shr => 9,
            Tok::Ch(b'+' | b'-') => 10,
            Tok::Ch(b'*' | b'/' | b'%') => 11,
            _ => 0,
        }
    }

    fn parse_operators(&mut self, l: &mut Expr, least: u32) -> bool {
        let precise = l.ty.has(q::PRECISE);
        if !self.parse_unary(l) {
            return false;
        }
        loop {
            let precedence = self.precedence();
            if precedence <= least {
                return true;
            }
            self.consume();
            let op = self.token.id;
            if op == Tok::Ch(b'?') {
                if !self.parse_conditional(l) {
                    return false;
                }
                continue;
            }
            let mut r = Expr::with_precise(precise);
            if !self.parse_operators(&mut r, precedence) {
                return false;
            }
            let mut ty = Type::merge(&l.ty, &r.ty);
            let mut compares = false;
            match op {
                Tok::EqEq | Tok::NotEq => {
                    compares = true;
                    if !l.ty.is_numeric() || l.ty.is_array() || !r.ty.is_numeric() || r.ty.is_array() {
                        self.error(r.at, "type mismatch");
                        return false;
                    }
                }
                Tok::Ch(b'&' | b'|' | b'^') | Tok::Shl | Tok::Shr => {
                    // (a shift is of the left side's kind)
                    if matches!(op, Tok::Shl | Tok::Shr) {
                        ty.base = l.ty.base;
                    }
                    if ty.is_boolean() {
                        ty.base = Base::Int;
                    }
                    if !self.need_integral(l) || !self.need_integral(&r) {
                        return false;
                    }
                }
                _ => {
                    match op {
                        Tok::AndAnd | Tok::PipePipe => ty.base = Base::Bool,
                        Tok::Ch(b'<' | b'>') | Tok::LessEq | Tok::GreaterEq => compares = true,
                        _ if ty.is_boolean() => ty.base = Base::Int,
                        _ => {}
                    }
                    if !self.need_numeric(l) || !self.need_numeric(&r) {
                        return false;
                    }
                }
            }
            if ty.is_matrix() && (!ty.is_floating() || compares) {
                self.error(l.at, "operator cannot be used with a matrix");
                return false;
            }
            self.compare = None;
            if compares && l.is_lvalue && l.chain.is_empty() && l.ty.is_scalar() && r.is_constant && r.ty.is_scalar() {
                let end = self.next.offset;
                self.compare = Some(Simple { id: l.base, op, value: number(&r), at: l.at, end });
            }
            self.warn_truncation(l, &ty);
            self.warn_truncation(&r, &ty);
            l.cast(ty);
            r.cast(ty);
            if r.is_constant && l.fold(op, &r.constant) {
                continue;
            }
            let a = self.cg.load(l, false);
            let b = self.cg.load(&r, false);
            let id = self.cg.binary(op, &ty, a, b);
            if compares {
                ty = Type::new(Base::Bool, ty.rows, ty.cols);
            }
            l.set_rvalue(l.at, id, ty);
        }
    }

    /// The rest of `c ? a : b` after the question mark; both are computed.
    fn parse_conditional(&mut self, c: &mut Expr) -> bool {
        if !c.ty.is_scalar() && !c.ty.is_vector() {
            self.error(c.at, "boolean or vector expression expected");
            return false;
        }
        self.settle(c);
        let precise = c.ty.has(q::PRECISE);
        let mut yes = Expr::with_precise(precise);
        if !self.parse_expression(&mut yes) {
            return false;
        }
        self.settle(&mut yes);
        let mut no = Expr::with_precise(precise);
        if !self.expect_ch(b':') || !self.parse_assignment(&mut no) {
            return false;
        }
        let bad = |t: &Type| !t.is_numeric() || t.is_array();
        if bad(&yes.ty)
            || bad(&no.ty)
            || (yes.ty.is_vector() && no.ty.is_matrix())
            || (yes.ty.is_matrix() && no.ty.is_vector())
        {
            self.error(c.at, "type mismatch between conditional values");
            return false;
        }
        let mut ty = Type::merge(&yes.ty, &no.ty);
        if c.ty.is_vector() {
            if ty.is_matrix() || ty.rows > c.ty.rows {
                self.error(c.at, "dimension of conditional does not match value");
                return false;
            }
            (ty.rows, ty.cols) = (c.ty.rows, 1);
            for e in [&yes, &no] {
                if !e.ty.is_scalar() && e.ty.components() < ty.components() {
                    let message =
                        format!("cannot implicitly convert from '{}' to '{}'", e.ty.describe(), ty.describe());
                    self.error(e.at, message);
                    return false;
                }
            }
        }
        self.warn_truncation(&yes, &ty);
        self.warn_truncation(&no, &ty);
        c.cast(Type::new(Base::Bool, if ty.is_matrix() { 1 } else { ty.rows }, 1));
        yes.cast(ty);
        no.cast(ty);
        let condition = self.cg.load(c, false);
        let (a, b) = (self.cg.load(&yes, false), self.cg.load(&no, false));
        let id = self.cg.ternary(&ty, condition, a, b);
        c.set_rvalue(c.at, id, ty);
        true
    }

    fn parse_assignment(&mut self, l: &mut Expr) -> bool {
        if !self.deeper() {
            return false;
        }
        let ok = self.parse_assignment_inner(l);
        self.expression_depth -= 1;
        ok
    }

    fn parse_assignment_inner(&mut self, l: &mut Expr) -> bool {
        if !self.parse_operators(l, 0) {
            return false;
        }
        let op = self.next.id;
        match op {
            Tok::Ch(b'=')
            | Tok::PercentEq
            | Tok::AndEq
            | Tok::StarEq
            | Tok::PlusEq
            | Tok::MinusEq
            | Tok::SlashEq
            | Tok::ShlEq
            | Tok::ShrEq
            | Tok::CaretEq
            | Tok::PipeEq => self.consume(),
            _ => return true,
        }
        let mut r = Expr::with_precise(l.ty.has(q::PRECISE));
        if !self.parse_initializer(&mut r, l.ty) {
            return false;
        }
        self.step = None;
        if op != Tok::Ch(b'=') {
            let by = (r.is_constant && r.ty.is_scalar()).then(|| number(&r));
            let mut ty = Type::merge(&l.ty, &r.ty);
            let bits = matches!(op, Tok::AndEq | Tok::PipeEq | Tok::CaretEq | Tok::ShlEq | Tok::ShrEq);
            if matches!(op, Tok::ShlEq | Tok::ShrEq) {
                ty.base = l.ty.base;
            }
            if ty.is_boolean() {
                ty.base = Base::Int;
            }
            let ok = if bits {
                self.need_integral(l) && self.need_integral(&r)
            } else {
                self.need_numeric(l) && self.need_numeric(&r)
            };
            if !ok {
                return false;
            }
            if l.ty.is_boolean() {
                self.error(l.at, "operator cannot be used with a bool lvalue");
                return false;
            }
            self.warn_truncation(l, &ty);
            self.warn_truncation(&r, &ty);
            let mut value = l.clone();
            value.cast(ty);
            r.cast(ty);
            let a = self.cg.load(&value, false);
            let b = self.cg.load(&r, false);
            let id = self.cg.binary(op, &ty, a, b);
            r.set_rvalue(l.at, id, ty);
            if let Some(by) = by {
                match op {
                    Tok::PlusEq => self.note_step(l, op, by, l.at),
                    Tok::MinusEq => self.note_step(l, op, -by, l.at),
                    _ => {}
                }
            }
        }
        if !self.need_assignable(l, l.at) {
            return false;
        }
        // (a shorter vector fills the rest with its last component)
        if Type::rank(&r.ty, &l.ty) == 0 && Type::rank(&l.ty, &r.ty) == 0 {
            let message = format!("cannot convert from '{}' to '{}'", r.ty.describe(), l.ty.describe());
            self.error(r.at, message);
            return false;
        }
        self.warn_truncation(&r, &l.ty);
        r.cast(l.ty);
        let id = self.cg.load(&r, false);
        self.cg.store(l, id);
        true
    }

    fn parse_initializer(&mut self, e: &mut Expr, target: Type) -> bool {
        if !self.peek_ch(b'{') {
            return self.parse_assignment(e);
        }
        if !self.deeper() {
            return false;
        }
        let ok = self.parse_initializer_list(e, target);
        self.expression_depth -= 1;
        ok
    }

    fn parse_initializer_list(&mut self, e: &mut Expr, mut target: Type) -> bool {
        self.consume();
        let at = self.token.at;
        let members: Vec<Type> = if target.is_struct() && !target.is_array() {
            self.cg.structs.get(target.def as usize).map_or(Vec::new(), |s| s.members.iter().map(Param::ty).collect())
        } else {
            Vec::new()
        };
        let count = if target.is_array() {
            target.array as usize
        } else if target.is_struct() {
            members.len()
        } else if target.is_numeric() {
            target.components()
        } else {
            0
        };
        target.quals = 0;
        if self.accept_ch(b'}') {
            if target.array == UNSIZED {
                self.error(at, "implicit array missing initial value");
                return false;
            }
            if count == 0 {
                self.error(at, "initializer does not match type");
                return false;
            }
            e.set_constant(at, Constant::default(), target);
            return true;
        }
        let precise = e.ty.has(q::PRECISE);
        let mut items: Vec<Expr> = Vec::new();
        let mut loaded = false;
        while !self.peek_ch(b'}') {
            if !items.is_empty() && !self.expect_ch(b',') {
                self.skip_past(b'}');
                return false;
            }
            if self.peek_ch(b'}') {
                break;
            }
            // (65536 is as long as an array gets)
            if items.len() >= count.min(65_536) {
                self.error(at, "initializer does not match type");
                self.skip_past(b'}');
                return false;
            }
            let mut ty = target;
            if target.is_array() {
                ty.array = 0;
            } else if target.is_struct() {
                ty = members[items.len()];
            } else {
                (ty.rows, ty.cols) = (1, 1);
            }
            let mut item = Expr::with_precise(precise);
            if !self.parse_initializer(&mut item, ty) {
                self.skip_past(b'}');
                return false;
            }
            let same = item.ty.components() == ty.components() || (item.ty.is_scalar() && target.array != UNSIZED);
            if Type::rank(&item.ty, &ty) == 0 || !same {
                self.error(item.at, "initializer does not match type");
                self.skip_past(b'}');
                return false;
            }
            if loaded || !self.peek_ch(b'}') {
                loaded |= item.is_lvalue;
                self.settle(&mut item);
            }
            item.cast(ty);
            items.push(item);
        }
        if !self.expect_ch(b'}') {
            return false;
        }
        if target.is_scalar() {
            *e = items.remove(0);
            return true;
        }
        if target.array == UNSIZED {
            target.array = items.len() as u32;
        } else if items.len() != count {
            self.error(at, "initializer does not match type");
            return false;
        }
        if items.iter().all(|i| i.is_constant) {
            let mut c = Constant::default();
            if target.is_array() || target.is_struct() {
                c.items = items.into_iter().map(|i| i.constant).collect();
            } else {
                for (v, i) in c.v.iter_mut().zip(&items) {
                    *v = i.constant.v[0];
                }
            }
            e.set_constant(at, c, target);
        } else {
            let ids: Vec<Id> = items.iter().map(|i| self.cg.load(i, false)).collect();
            let id = self.cg.construct(&target, &ids);
            e.set_rvalue(at, id, target);
        }
        true
    }

    // ----------------------------------------------------------- statements

    /// One top level statement. False: parsing can't go on.
    fn parse_top(&mut self, ok: &mut bool) -> bool {
        if self.options.cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            self.stop("cancelled");
            return false;
        }
        if self.accept(Tok::Pragma) {
            *ok = true;
            return self.expect_ch(b'(') && self.expect(Tok::Str) && self.expect_ch(b')');
        }
        if self.accept(Tok::Namespace) {
            if !self.expect(Tok::Ident) {
                return false;
            }
            let name = self.take_text();
            if !self.expect_ch(b'{') {
                return false;
            }
            if self.statement_depth >= MAX_STATEMENT_DEPTH {
                self.stop("namespaces are nested too deeply");
                return false;
            }
            self.statement_depth += 1;
            self.symbols.enter_namespace(&name);
            let (mut all, mut last) = (true, true);
            while !self.peek_ch(b'}') && !self.peek(Tok::Eof) {
                if !self.parse_top(&mut last) {
                    return false;
                }
                all &= last;
            }
            self.symbols.leave_namespace();
            self.statement_depth -= 1;
            *ok = self.expect_ch(b'}') && all;
            return true;
        }
        if self.accept(Tok::Struct) {
            *ok = self.parse_struct() && self.expect_ch(b';');
            return true;
        }
        if self.accept(Tok::Technique) {
            *ok = self.parse_technique();
            return true;
        }
        let mut stage = None;
        let mut threads = [0; 3];
        while self.accept_ch(b'[') {
            if !self.expect(Tok::Ident) {
                return false;
            }
            match self.take_text().as_str() {
                "shader" => {
                    if !self.expect_ch(b'(') || !self.expect(Tok::Str) {
                        return false;
                    }
                    stage = match self.token.text.as_str() {
                        "vertex" => Some(Stage::Vertex),
                        "pixel" => Some(Stage::Pixel),
                        "compute" => Some(Stage::Compute),
                        _ => None,
                    };
                    if !self.expect_ch(b')') {
                        return false;
                    }
                }
                "numthreads" => {
                    if !self.expect_ch(b'(') || !self.parse_threads(&mut threads, true) || !self.expect_ch(b')') {
                        return false;
                    }
                }
                name => {
                    let message = format!("unknown attribute '{name}'");
                    self.warning(self.token.at, message);
                }
            }
            if !self.expect_ch(b']') {
                return false;
            }
        }
        let mut ty = Type::VOID;
        if self.parse_type(&mut ty) {
            *ok = self.expect(Tok::Ident);
            if !*ok {
                return true;
            }
            if self.peek_ch(b'(') {
                let name = self.take_text();
                if !self.parse_function(ty, &name, stage, threads) {
                    // (so that later uses don't add to the errors)
                    let symbol = Symbol {
                        kind: SymbolKind::Function,
                        id: BROKEN,
                        ty: Type { base: Base::Function, ..Type::VOID },
                        constant: Constant::default(),
                    };
                    self.symbols.insert(&name, symbol, true, &self.cg.params);
                    *ok = false;
                }
                return true;
            }
            loop {
                let name = self.take_text();
                if !self.parse_variable(ty, &name, true) {
                    let symbol =
                        Symbol { kind: SymbolKind::Variable, id: BROKEN, ty, constant: Constant::default() };
                    self.symbols.insert(&name, symbol, true, &self.cg.params);
                    self.skip_past(b';');
                    *ok = false;
                    return true;
                }
                if self.peek_ch(b';') {
                    break;
                }
                if !(self.expect_ch(b',') && self.expect(Tok::Ident)) {
                    return false;
                }
            }
            *ok = self.expect_ch(b';');
        } else if self.accept_ch(b';') {
            *ok = true;
        } else {
            self.consume();
            // (one message for a run of them)
            if *ok {
                let message = format!("syntax error: unexpected '{}'", tok_name(self.token.id));
                self.error(self.token.at, message);
            }
            *ok = false;
        }
        true
    }

    /// `8, 8, 1` as constants, the third one optional in a pass.
    fn parse_threads(&mut self, threads: &mut [i32; 3], all: bool) -> bool {
        threads[2] = 1;
        for (i, n) in threads.iter_mut().enumerate() {
            if i > 0 && !self.peek_ch(b',') && i == 2 && !all {
                return true;
            }
            if i > 0 && !self.expect_ch(b',') {
                return false;
            }
            let mut e = Expr::default();
            if !self.parse_operators(&mut e, 8) {
                return false;
            }
            if !e.is_constant || !e.ty.is_scalar() {
                self.error(e.at, "value must be a literal expression");
                return false;
            }
            e.cast(INT);
            *n = e.constant.i(0);
        }
        true
    }

    fn parse_statement(&mut self, scoped: bool) -> bool {
        if self.statement_depth >= MAX_STATEMENT_DEPTH {
            self.stop("statements are nested too deeply");
            return false;
        }
        self.statement_depth += 1;
        let ok = self.parse_statement_inner(scoped);
        self.statement_depth -= 1;
        ok
    }

    /// A condition in brackets, as a bool, and the block that computed it.
    fn parse_condition(&mut self, message: &str) -> Option<Id> {
        let mut c = Expr::default();
        if !self.expect_ch(b'(') || !self.parse_expression(&mut c) || !self.expect_ch(b')') {
            return None;
        }
        self.finish_condition(c, message, BOOL)
    }

    fn finish_condition(&mut self, mut c: Expr, message: &str, ty: Type) -> Option<Id> {
        if !c.ty.is_scalar() {
            self.error(c.at, message);
            return None;
        }
        c.cast(ty);
        Some(self.cg.load(&c, false))
    }

    fn parse_statement_inner(&mut self, scoped: bool) -> bool {
        if !self.cg.is_in_block() {
            self.error(self.next.at, "unreachable code");
            return false;
        }
        while self.accept_ch(b'[') {
            if !self.expect(Tok::Ident) {
                return false;
            }
            let name = self.take_text();
            // (hints for how to compile loops and branches)
            if !matches!(name.as_str(), "unroll" | "loop" | "fastopt" | "flatten" | "branch" | "forcecase" | "call") {
                self.warning(self.token.at, format!("unknown attribute '{name}'"));
            }
            if !self.expect_ch(b']') {
                return false;
            }
        }
        if self.peek_ch(b'{') {
            return self.parse_block(scoped);
        }
        if self.accept_ch(b';') {
            return true;
        }
        let at = self.next.at;
        match self.next.id {
            Tok::If => {
                self.consume();
                return self.parse_if();
            }
            Tok::Switch => {
                self.consume();
                return self.parse_switch(at);
            }
            Tok::For => {
                self.consume();
                self.symbols.enter();
                let ok = self.parse_for();
                self.symbols.leave();
                return ok;
            }
            Tok::While => {
                self.consume();
                self.symbols.enter();
                let ok = self.parse_while();
                self.symbols.leave();
                return ok;
            }
            Tok::Do => {
                self.consume();
                return self.parse_do();
            }
            Tok::Break | Tok::Continue => {
                self.consume();
                let is_break = self.token.id == Tok::Break;
                if (if is_break { self.breakable } else { self.loops }) == 0 {
                    let message =
                        if is_break { "break must be inside loop" } else { "continue must be inside loop" };
                    self.error(at, message);
                    return false;
                }
                self.cg.leave_with(if is_break { "break;" } else { "continue;" });
                return self.expect_ch(b';');
            }
            Tok::Return => {
                self.consume();
                return self.parse_return(at);
            }
            Tok::Discard => {
                self.consume();
                self.cg.leave_and_discard();
                return self.expect_ch(b';');
            }
            _ => {}
        }
        let mut ty = Type::VOID;
        if self.parse_type(&mut ty) {
            loop {
                if !self.expect(Tok::Ident) {
                    self.skip_past(b';');
                    return false;
                }
                let name = self.take_text();
                if !self.parse_variable(ty, &name, false) {
                    self.skip_past(b';');
                    return false;
                }
                if self.peek_ch(b';') {
                    break;
                }
                if !self.expect_ch(b',') {
                    self.skip_past(b';');
                    return false;
                }
            }
            return self.expect_ch(b';');
        }
        let mut e = Expr::default();
        if self.parse_expression(&mut e) {
            return self.expect_ch(b';');
        }
        // (on to the next statement, for its errors)
        self.skip_past(b';');
        false
    }

    fn parse_return(&mut self, at: Location) -> bool {
        let Some(f) = self.cg.current_function() else { return false };
        let ret = self.cg.functions[f].ret();
        if self.peek_ch(b';') {
            if ret.base != Base::Void {
                let message = format!("'{}': function must return a value", self.cg.functions[f].name);
                self.error(at, message);
                self.accept_ch(b';');
                return false;
            }
            self.cg.leave_and_return(None);
            return self.expect_ch(b';');
        }
        let mut e = Expr::default();
        if !self.parse_expression(&mut e) {
            self.skip_past(b';');
            return false;
        }
        if ret.base == Base::Void {
            let message = format!("'{}': void functions cannot return a value", self.cg.functions[f].name);
            self.error(at, message);
            self.accept_ch(b';');
            return false;
        }
        if e.ty.is_array() || Type::rank(&e.ty, &ret) == 0 {
            let message = format!("cannot implicitly convert from '{}' to '{}'", e.ty.describe(), ret.describe());
            self.error(at, message);
            self.accept_ch(b';');
            return false;
        }
        self.warn_truncation(&e, &ret);
        e.cast(ret);
        let id = self.cg.load(&e, false);
        self.cg.leave_and_return(Some(id));
        self.expect_ch(b';')
    }

    fn parse_if(&mut self) -> bool {
        let (yes, no, merge) = (self.cg.create_block(), self.cg.create_block(), self.cg.create_block());
        let Some(condition) = self.parse_condition("if statement conditional expressions must evaluate to a scalar")
        else {
            return false;
        };
        let before = self.cg.leave_block();
        self.cg.enter_block(yes);
        if !self.parse_statement(true) {
            return false;
        }
        let yes = self.cg.leave_block();
        self.cg.enter_block(no);
        if self.accept(Tok::Else) && !self.parse_statement(true) {
            return false;
        }
        let no = self.cg.leave_block();
        self.cg.enter_block(merge);
        self.cg.emit_if(condition, before, yes, no);
        true
    }

    fn parse_switch(&mut self, at: Location) -> bool {
        let merge = self.cg.create_block();
        let mut selector = Expr::default();
        if !self.expect_ch(b'(') || !self.parse_expression(&mut selector) || !self.expect_ch(b')') {
            return false;
        }
        let message = "switch statement expression must evaluate to a scalar";
        let Some(selector) = self.finish_condition(selector, message, INT) else { return false };
        let before = self.cg.leave_block();
        if !self.expect_ch(b'{') {
            return false;
        }
        if !matches!(self.next.id, Tok::Case | Tok::Default | Tok::Ch(b'}')) {
            self.unexpected("");
            self.skip_past(b'}');
            return false;
        }
        self.breakable += 1;
        let cases = self.parse_cases();
        self.breakable -= 1;
        let Some(cases) = cases else {
            self.skip_past(b'}');
            return false;
        };
        if cases.is_empty() {
            self.warning(at, "switch statement contains no 'case' or 'default' labels");
        }
        self.cg.enter_block(merge);
        self.cg.emit_switch(selector, before, cases);
        self.expect_ch(b'}')
    }

    fn parse_cases(&mut self) -> Option<Vec<(Vec<Option<u32>>, Id)>> {
        let mut cases: Vec<(Vec<Option<u32>>, Id)> = Vec::new();
        while !self.peek_ch(b'}') {
            if self.peek(Tok::Eof) {
                self.unexpected("'}'");
                return None;
            }
            let mut values = Vec::new();
            while self.accept(Tok::Case) || self.accept(Tok::Default) {
                let at = self.token.at;
                let mut value = None;
                if self.token.id == Tok::Case {
                    let mut e = Expr::default();
                    if !self.parse_expression(&mut e) {
                        return None;
                    }
                    if !e.ty.is_scalar() || !e.ty.is_integral() || !e.is_constant {
                        self.error(e.at, "invalid type for case expression - value must be an integer scalar");
                        return None;
                    }
                    value = Some(e.constant.v[0]);
                }
                if values.contains(&value) || cases.iter().any(|c| c.0.contains(&value)) {
                    let message = match value {
                        Some(v) => format!("duplicate case {}", v as i32),
                        None => "duplicate default in switch statement".into(),
                    };
                    self.error(at, message);
                }
                values.push(value);
                if !self.expect_ch(b':') {
                    return None;
                }
            }
            let block = self.cg.create_block();
            self.cg.enter_block(block);
            let mut empty = true;
            while !matches!(self.next.id, Tok::Case | Tok::Default | Tok::Ch(b'}') | Tok::Eof) {
                empty = false;
                if !self.parse_statement(true) {
                    return None;
                }
            }
            if self.cg.is_in_block() && !empty {
                self.error(self.token.at, "non-empty case statements must have break or return");
            }
            // (labels with nothing after them at the end just leave)
            let block = self.cg.leave_block();
            cases.push((values, block));
        }
        Some(cases)
    }

    fn parse_for(&mut self) -> bool {
        if !self.expect_ch(b'(') {
            return false;
        }
        self.start = None;
        let mut ty = Type::VOID;
        let mut declared = 0;
        if self.parse_type(&mut ty) {
            loop {
                if !self.expect(Tok::Ident) {
                    return false;
                }
                let name = self.take_text();
                if !self.parse_variable(ty, &name, false) {
                    return false;
                }
                declared += 1;
                if self.peek_ch(b';') {
                    break;
                }
                if !self.expect_ch(b',') {
                    return false;
                }
            }
        } else if !self.peek_ch(b';') {
            let mut e = Expr::default();
            if !self.parse_expression(&mut e) {
                return false;
            }
        }
        if !self.expect_ch(b';') {
            return false;
        }
        let start = self.start.filter(|_| declared == 1);
        let outer = std::mem::take(&mut self.cg.weight);
        let merge = self.cg.create_block();
        let before = self.cg.leave_block();

        let test = self.cg.create_block();
        self.cg.enter_block(test);
        self.compare = None;
        let (test_at, mut condition) = (self.next.at, None);
        if !self.peek_ch(b';') {
            let mut c = Expr::default();
            if !self.parse_expression(&mut c) {
                return false;
            }
            condition = self.finish_condition(c, "scalar value expected", BOOL);
            if condition.is_none() {
                return false;
            }
        }
        let compare = self.compare.filter(|c| c.at == test_at && c.end == self.next.offset);
        let test = self.cg.leave_block();
        if !self.expect_ch(b';') {
            return false;
        }

        let step = self.cg.create_block();
        self.cg.enter_block(step);
        self.step = None;
        let step_at = self.next.at;
        if !self.peek_ch(b')') {
            let mut e = Expr::default();
            if !self.parse_expression(&mut e) {
                return false;
            }
        }
        let change = self.step.filter(|c| c.at == step_at && c.end == self.next.offset);
        let step = self.cg.leave_block();
        if !self.expect_ch(b')') {
            return false;
        }

        let counter = start.map(|s| s.0).unwrap_or(0);
        let stores = self.cg.stores.get(&counter).copied();
        let Some(body) = self.parse_loop_body(false) else { return false };
        let steps = match (start, compare, change) {
            (Some((id, from)), Some(c), Some(by))
                if c.id == id && by.id == id && self.cg.stores.get(&id).copied() == stores =>
            {
                loop_steps(&ty, from, c.op, c.value, by.value)
            }
            _ => None,
        };
        self.cg.enter_block(merge);
        let weight = std::mem::replace(&mut self.cg.weight, outer);
        self.cg.emit_loop(before, Some((condition, test)), None, body, step, steps, weight);
        true
    }

    fn parse_loop_body(&mut self, scoped: bool) -> Option<Id> {
        let body = self.cg.create_block();
        self.cg.enter_block(body);
        self.breakable += 1;
        self.loops += 1;
        let ok = self.parse_statement(scoped);
        self.breakable -= 1;
        self.loops -= 1;
        ok.then(|| self.cg.leave_block())
    }

    fn parse_while(&mut self) -> bool {
        let outer = std::mem::take(&mut self.cg.weight);
        let merge = self.cg.create_block();
        let before = self.cg.leave_block();
        let test = self.cg.create_block();
        self.cg.enter_block(test);
        let Some(condition) = self.parse_condition("scalar value expected") else { return false };
        let test = self.cg.leave_block();
        let Some(body) = self.parse_loop_body(false) else { return false };
        self.cg.enter_block(merge);
        let weight = std::mem::replace(&mut self.cg.weight, outer);
        self.cg.emit_loop(before, Some((Some(condition), test)), None, body, 0, None, weight);
        true
    }

    fn parse_do(&mut self) -> bool {
        let outer = std::mem::take(&mut self.cg.weight);
        let merge = self.cg.create_block();
        let before = self.cg.leave_block();
        let Some(body) = self.parse_loop_body(true) else { return false };
        let step = self.cg.create_block();
        self.cg.enter_block(step);
        if !self.expect(Tok::While) {
            return false;
        }
        let Some(condition) = self.parse_condition("scalar value expected") else { return false };
        let step = self.cg.leave_block();
        if !self.expect_ch(b';') {
            return false;
        }
        self.cg.enter_block(merge);
        let weight = std::mem::replace(&mut self.cg.weight, outer);
        self.cg.emit_loop(before, None, Some(condition), body, step, None, weight);
        true
    }

    fn parse_block(&mut self, scoped: bool) -> bool {
        if !self.expect_ch(b'{') {
            return false;
        }
        if scoped {
            self.symbols.enter();
        }
        let mut ok = true;
        while ok && !self.peek_ch(b'}') && !self.peek(Tok::Eof) {
            ok = self.parse_statement(true);
        }
        if scoped {
            self.symbols.leave();
        }
        if ok {
            return self.expect_ch(b'}');
        }
        // Past the rest of this block.
        let mut level = 0u32;
        while !self.peek(Tok::Eof) {
            self.consume();
            match self.token.id {
                Tok::Ch(b'{') => level += 1,
                Tok::Ch(b'}') if level == 0 => break,
                Tok::Ch(b'}') => level -= 1,
                _ => {}
            }
        }
        false
    }

    // --------------------------------------------------------- declarations

    fn parse_annotations(&mut self, list: &mut Vec<Annotation>) -> bool {
        if !self.accept_ch(b'<') {
            return true;
        }
        let mut ok = true;
        while !self.peek_ch(b'>') {
            let mut ty = Type::VOID;
            if self.accept_type(&mut ty) {
                self.warning(self.token.at, "type prefixes for annotations are deprecated and ignored");
            }
            if !self.expect(Tok::Ident) {
                self.skip_past(b'>');
                return false;
            }
            let name = self.take_text();
            let mut e = Expr::default();
            if !self.expect_ch(b'=') || !self.parse_initializer(&mut e, ty) || !self.expect_ch(b';') {
                self.skip_past(b'>');
                return false;
            }
            if !e.is_constant {
                self.error(e.at, "value must be a literal expression");
                ok = false;
                continue;
            }
            list.push(Annotation { name, ty: e.ty, value: e.constant });
        }
        self.expect_ch(b'>') && ok
    }

    /// Checks what a struct member or parameter is declared as.
    fn check_declared(&mut self, p: &Param, what: &str, forbidden: &[(u32, &str)]) -> bool {
        let ty = p.ty();
        let name = &p.name;
        let mut problems = Vec::new();
        if matches!(ty.base, Base::Void | Base::String) {
            problems.push(format!("'{name}': {what} cannot be {}", ty.base.name()));
        }
        for (bit, word) in forbidden {
            if ty.quals & bit != 0 {
                problems.push(format!("'{name}': {what} cannot be declared '{word}'"));
            }
        }
        for message in &problems {
            self.error(p.at, message.clone());
        }
        problems.is_empty()
    }

    /// `: SEMANTIC` after a member or parameter.
    fn parse_semantic(&mut self, p: &mut Param) -> bool {
        if !self.accept_ch(b':') {
            return true;
        }
        if !self.expect(Tok::Ident) {
            return false;
        }
        let (name, system) = semantic(self.take_text());
        p.semantic = name;
        let mut ty = p.ty();
        if !system && ty.is_integral() && !ty.has(q::NOINTERPOLATION) {
            ty.quals |= q::NOINTERPOLATION;
            p.ty = Some(ty);
            let message = format!("'{}': integers have the 'nointerpolation' qualifier by default", p.name);
            self.warning(p.at, message);
        }
        true
    }

    fn unique_name(&self, kind: char, name: &str) -> String {
        format!("{kind}{}{name}", self.symbols.scope.name.replace(':', "_"))
    }

    fn parse_struct(&mut self) -> bool {
        let mut at = self.token.at;
        let mut name = format!("_anonymous_struct_{}_{}", at.line, at.column);
        if self.accept(Tok::Ident) {
            name = self.take_text();
            at = self.token.at;
        }
        if !self.expect_ch(b'{') {
            return false;
        }
        let mut ok = true;
        let mut members: Vec<Param> = Vec::new();
        while !self.peek_ch(b'}') {
            if !self.parse_members(&mut members, &mut ok) {
                self.skip_past(b'}');
                self.accept_ch(b';');
                return false;
            }
        }
        if members.is_empty() {
            self.warning(at, "struct has no members");
        }
        for (i, m) in members.iter().enumerate() {
            if members[..i].iter().any(|o| o.name == m.name) {
                let message = format!("redefinition of '{}'", m.name);
                self.log.error(m.at, message);
                ok = false;
            }
        }
        if !ok {
            members.clear();
        }
        let (id, def) = self.cg.define_struct(&name, members);
        let ty = Type { base: Base::Struct, def, ..Type::VOID };
        let symbol = Symbol { kind: SymbolKind::Struct, id, ty, constant: Constant::default() };
        if !self.symbols.insert(&name, symbol, true, &self.cg.params) {
            self.error(at, format!("redefinition of '{name}'"));
            ok = false;
        }
        self.expect_ch(b'}') && ok
    }

    /// One line of a struct: a type and the names of it.
    fn parse_members(&mut self, members: &mut Vec<Param>, ok: &mut bool) -> bool {
        let mut ty = Type::VOID;
        if !self.parse_type(&mut ty) {
            self.unexpected("struct member type");
            return false;
        }
        loop {
            if !self.expect(Tok::Ident) {
                return false;
            }
            let at = self.token.at;
            let mut m = Param { ty: Some(ty), name: self.take_text(), at, ..Param::default() };
            let forbidden = [
                (q::INOUT, "in' or 'out"),
                (q::CONST, "const"),
                (q::EXTERN, "extern"),
                (q::STATIC, "static"),
                (q::UNIFORM, "uniform"),
                (q::GROUPSHARED, "groupshared"),
            ];
            *ok &= self.check_declared(&m, "struct members", &forbidden);
            if ty.is_struct() {
                self.error(at, format!("'{}': nested struct members are not supported", m.name));
                *ok = false;
            }
            if ty.is_object() {
                self.error(at, format!("'{}': struct members cannot be objects", m.name));
                *ok = false;
            }
            let mut sized = ty;
            if !self.parse_array_length(&mut sized) {
                return false;
            }
            if sized.array == UNSIZED {
                self.error(at, format!("'{}': array dimensions of struct members must be explicit", m.name));
                *ok = false;
            }
            m.ty = Some(sized);
            if !self.parse_semantic(&mut m) {
                return false;
            }
            members.push(m);
            if self.accept_ch(b';') {
                return true;
            }
            if !self.expect_ch(b',') {
                return false;
            }
        }
    }

    fn parse_function(&mut self, ty: Type, name: &str, stage: Option<Stage>, threads: [i32; 3]) -> bool {
        let at = self.token.at;
        if !self.expect_ch(b'(') {
            return false;
        }
        if ty.base == Base::String || ty.is_object() {
            self.error(at, format!("'{name}': function return type cannot be {}", ty.base.name()));
            return false;
        }
        if ty.quals != 0 {
            self.error(at, format!("'{name}': function return type cannot have any qualifiers"));
            return false;
        }
        let unique_name = self.unique_name('F', name);
        self.symbols.enter();
        let ok = self.parse_function_rest(ty, name, unique_name, stage, threads, at);
        self.symbols.leave();
        ok
    }

    fn parse_function_rest(
        &mut self,
        ty: Type,
        name: &str,
        unique_name: String,
        stage: Option<Stage>,
        threads: [i32; 3],
        at: Location,
    ) -> bool {
        let mut ok = true;
        let mut params: Vec<Param> = Vec::new();
        while !self.peek_ch(b')') {
            if (!params.is_empty() && !self.expect_ch(b',')) || !self.parse_parameter(&mut params, name, &mut ok) {
                self.skip_past(b')');
                return false;
            }
        }
        self.consume();
        let mut ret_semantic = String::new();
        if self.accept_ch(b':') {
            if !self.expect(Tok::Ident) {
                return false;
            }
            if ty.base == Base::Void {
                self.error(self.token.at, format!("'{name}': void function cannot have a semantic"));
                return false;
            }
            ret_semantic = upper(self.take_text());
        }
        if self.accept_ch(b';') {
            self.error(at, format!("'{name}': function is missing an implementation"));
            return false;
        }
        if !ok {
            return false;
        }
        let mut f = Function::new(name, unique_name, ty);
        (f.ret_semantic, f.stage, f.threads) = (ret_semantic, stage, threads);
        let (id, index) = self.cg.define_function(f, params);
        ok &= self.check_supported(at);
        let symbol = Symbol {
            kind: SymbolKind::Function,
            id,
            ty: Type { base: Base::Function, def: index as u32, ..Type::VOID },
            constant: Constant::default(),
        };
        if !self.symbols.insert(name, symbol, true, &self.cg.params) {
            self.error(at, format!("redefinition of '{name}'"));
            ok = false;
        }
        for p in self.cg.params[index].clone() {
            let symbol =
                Symbol { kind: SymbolKind::Variable, id: p.id, ty: p.ty(), constant: Constant::default() };
            if !self.symbols.insert(&p.name, symbol, false, &self.cg.params) {
                self.error(p.at, format!("redefinition of '{}'", p.name));
                ok = false;
            }
        }
        self.cg.enter_function(index);
        let block = self.cg.create_block();
        self.cg.enter_block(block);
        ok &= self.parse_block(false);
        if self.cg.is_in_block() {
            self.cg.leave_and_return(None);
        }
        self.cg.leave_function();
        (self.breakable, self.loops) = (0, 0);
        ok
    }

    fn parse_parameter(&mut self, params: &mut Vec<Param>, function: &str, ok: &mut bool) -> bool {
        let mut ty = Type::VOID;
        if !self.parse_type(&mut ty) {
            self.unexpected("parameter type");
            return false;
        }
        if !self.expect(Tok::Ident) {
            return false;
        }
        let at = self.token.at;
        let mut p = Param { ty: Some(ty), name: self.take_text(), at, ..Param::default() };
        let forbidden =
            [(q::EXTERN, "extern"), (q::STATIC, "static"), (q::UNIFORM, "uniform"), (q::GROUPSHARED, "groupshared")];
        *ok &= self.check_declared(&p, "function parameters", &forbidden);
        if ty.has(q::OUT) && ty.has(q::CONST) {
            self.error(at, format!("'{}': output parameters cannot be declared 'const'", p.name));
            *ok = false;
        } else if !ty.has(q::OUT) {
            ty.quals |= q::IN;
        }
        if !self.parse_array_length(&mut ty) {
            return false;
        }
        if ty.array == UNSIZED {
            self.error(at, format!("'{}': array dimensions of function parameters must be explicit", p.name));
            *ok = false;
            ty.array = 0;
        }
        p.ty = Some(ty);
        if !self.parse_semantic(&mut p) {
            return false;
        }
        if self.accept_ch(b'=') {
            let mut e = Expr::default();
            if !self.parse_operators(&mut e, 0) {
                return false;
            }
            if !e.is_constant || Type::rank(&e.ty, &ty) == 0 {
                self.error(e.at, format!("'{}': value must be a literal expression", p.name));
                *ok = false;
            } else {
                e.cast(ty);
                p.default = Some(e.constant);
            }
        } else if params.last().is_some_and(|l| l.default.is_some()) {
            self.error(at, format!("'{function}': missing default value for parameter '{}'", p.name));
            *ok = false;
        }
        params.push(p);
        true
    }

    fn check_variable(&mut self, ty: &mut Type, name: &str, global: bool, at: Location) -> bool {
        let problem = if matches!(ty.base, Base::Void | Base::String) {
            Some(format!("variables cannot be {}", ty.base.name()))
        } else if ty.quals & q::INOUT != 0 {
            Some("variables cannot be declared 'in' or 'out'".into())
        } else if global && ty.has(q::STATIC) && ty.has(q::UNIFORM) {
            Some("uniform global variables cannot be declared 'static'".into())
        } else if global && ty.has(q::STATIC) && ty.has(q::VOLATILE) {
            Some("global variables cannot be declared 'volatile'".into())
        } else if !global && ty.has(q::EXTERN) {
            Some("local variables cannot be declared 'extern'".into())
        } else if !global && ty.has(q::UNIFORM) {
            Some("local variables cannot be declared 'uniform'".into())
        } else if !global && ty.has(q::GROUPSHARED) {
            Some("local variables cannot be declared 'groupshared'".into())
        } else if !global && ty.is_object() {
            Some("local variables cannot be texture, sampler or storage objects".into())
        } else if global && ty.quals & (q::STATIC | q::GROUPSHARED) == 0 {
            if !ty.has(q::UNIFORM) && !ty.is_object() {
                let message = format!("'{name}': global variables are considered 'uniform' by default");
                self.warning(at, message);
            }
            ty.quals |= q::EXTERN | q::UNIFORM;
            ty.has(q::CONST).then(|| "variables which are 'uniform' cannot be declared 'const'".into())
        } else {
            None
        };
        if !global {
            ty.quals &= !q::STATIC;
        }
        match problem {
            Some(p) => {
                self.error(at, format!("'{name}': {p}"));
                false
            }
            None => true,
        }
    }

    fn parse_variable(&mut self, mut ty: Type, name: &str, global: bool) -> bool {
        let at = self.token.at;
        if !self.check_variable(&mut ty, name, global, at) || !self.parse_array_length(&mut ty) {
            return false;
        }
        if ty.is_object() && ty.is_array() {
            self.error(at, format!("'{name}': arrays of objects are not supported"));
            return false;
        }
        let mut ok = true;
        let mut init = Expr::default();
        let mut annotations = Vec::new();
        let mut object = Object::new(&ty);
        if self.accept_ch(b':') {
            if !self.expect(Tok::Ident) {
                return false;
            }
            if !global {
                self.error(self.token.at, format!("'{name}': local variables cannot have semantics"));
                return false;
            }
            object.texture.semantic = upper(self.take_text());
        } else {
            if global && !self.parse_annotations(&mut annotations) {
                ok = false;
            }
            if self.accept_ch(b'=') {
                init = Expr::with_precise(ty.has(q::PRECISE));
                if !self.parse_initializer(&mut init, ty) {
                    return false;
                }
                let problem = if ty.has(q::GROUPSHARED) {
                    Some(format!("'{name}': variables declared 'groupshared' cannot have an initializer"))
                } else if global && !init.is_constant {
                    Some(format!("'{name}': initial value must be a literal expression"))
                } else if Type::rank(&init.ty, &ty) == 0 {
                    let (from, to) = (init.ty.describe(), ty.describe());
                    Some(format!("cannot implicitly convert from '{from}' to '{to}'"))
                } else {
                    None
                };
                if let Some(p) = problem {
                    self.error(init.at, p);
                    return false;
                }
                if init.ty.is_array() {
                    ty.array = init.ty.array;
                }
                self.warn_truncation(&init, &ty);
                init.cast(ty);
            } else if ty.is_numeric() || ty.is_struct() {
                if ty.has(q::CONST) {
                    self.error(at, format!("'{name}': missing initial value"));
                    return false;
                }
                init.set_constant(at, Constant::default(), ty);
            } else if global && self.accept_ch(b'{') {
                if ty.has(q::CONST) {
                    self.error(at, format!("'{name}': this variable type cannot be declared 'const'"));
                    return false;
                }
                while !self.peek_ch(b'}') {
                    if !self.parse_property(&ty, &mut object, &mut ok) {
                        self.skip_past(b'}');
                        return false;
                    }
                }
                if !self.expect_ch(b'}') {
                    return false;
                }
            }
        }
        if ty.array == UNSIZED {
            self.error(at, format!("'{name}': implicit array missing initial value"));
            return false;
        }
        // (large tables stay variables, to be indexed at run time)
        if ty.is_numeric() && ty.has(q::CONST) && init.is_constant && ty.array < 100 {
            let symbol = Symbol { kind: SymbolKind::Constant, id: 0, ty, constant: init.constant };
            return self.define(name, symbol, global, at) && ok;
        }
        let unique_name = self.unique_name('V', name);
        let id = if ty.is_object() {
            self.define_object(ty, name, unique_name, object, annotations, at)
        } else if ty.has(q::UNIFORM) {
            if ty.is_struct() {
                self.error(at, format!("'{name}': uniform structs are not supported"));
                return false;
            }
            let uniform = Uniform {
                name: name.to_owned(),
                unique_name,
                ty,
                offset: 0,
                size: 0,
                annotations,
                initial: init.constant,
            };
            let id = self.cg.define_uniform(uniform);
            if id.is_none() {
                self.error(at, "the uniforms of an effect take up to 64 KiB");
            }
            id
        } else {
            let id = self.cg.define_variable(&ty, name, global, Some(&init));
            if !global && init.is_constant && ty.is_scalar() {
                self.start = Some((id, number(&init)));
            }
            self.check_supported(at).then_some(id)
        };
        let Some(id) = id else { return false };
        let symbol = Symbol { kind: SymbolKind::Variable, id, ty, constant: Constant::default() };
        self.define(name, symbol, global, at) && ok
    }

    fn define(&mut self, name: &str, symbol: Symbol, global: bool, at: Location) -> bool {
        let ok = self.symbols.insert(name, symbol, global, &self.cg.params);
        if !ok {
            self.error(at, format!("redefinition of '{name}'"));
        }
        ok
    }

    /// A property's or pass state's value: one of `names` or an expression.
    fn parse_named_value(&mut self, e: &mut Expr, names: &[(&str, u32)]) -> bool {
        if self.peek(Tok::Ident) {
            let saved = self.save();
            self.consume();
            let name = upper(self.take_text());
            if let Some((_, v)) = names.iter().find(|n| n.0 == name) {
                e.set_scalar(self.token.at, Base::Uint, *v);
                return true;
            }
            self.restore(saved);
        }
        self.parse_operators(e, 0)
    }

    fn parse_property(&mut self, ty: &Type, o: &mut Object, ok: &mut bool) -> bool {
        const NAMES: &[(&str, u32)] = &[
            ("NONE", 0), ("POINT", 0), ("LINEAR", 1), ("ANISOTROPIC", 0x55),
            ("WRAP", 1), ("REPEAT", 1), ("MIRROR", 2), ("CLAMP", 3), ("BORDER", 4),
            ("R8", 61), ("R16", 56), ("R16F", 54), ("R32I", 43), ("R32U", 42), ("R32F", 41),
            ("RG8", 49), ("R8G8", 49), ("RG16", 35), ("R16G16", 35), ("RG16F", 34), ("R16G16F", 34),
            ("RG32F", 16), ("R32G32F", 16), ("RGBA8", 28), ("R8G8B8A8", 28),
            ("RGBA16", 11), ("R16G16B16A16", 11), ("RGBA16F", 10), ("R16G16B16A16F", 10),
            ("RGBA32I", 4), ("R32G32B32A32I", 4), ("RGBA32U", 3), ("R32G32B32A32U", 3),
            ("RGBA32F", 2), ("R32G32B32A32F", 2), ("RGB10A2", 24), ("R10G10B10A2", 24),
            ("RG11B10F", 26), ("R11G11B10F", 26),
        ];
        if !self.expect(Tok::Ident) {
            return false;
        }
        let at = self.token.at;
        let name = self.take_text();
        if !self.expect_ch(b'=') {
            return false;
        }
        let mut e = Expr::default();
        if !self.parse_named_value(&mut e, NAMES) {
            return false;
        }
        if name == "Texture" {
            if e.base == BROKEN {
                return false;
            }
            if !e.ty.is_texture() {
                self.error(e.at, "type mismatch, expected texture name");
                return false;
            }
            if let Some(t) = self.cg.texture_mut(e.base) {
                t.storage_access |= ty.is_storage();
                o.texture = t.clone();
                o.source = t.unique_name.clone();
            }
            return self.expect_ch(b';');
        }
        if !e.is_constant || !e.ty.is_scalar() {
            self.error(e.at, "value must be a literal scalar expression");
            return false;
        }
        e.cast(INT);
        let v = e.constant.i(0);
        if v < 0 {
            self.warning(e.at, format!("negative value specified for property '{name}'"));
        }
        let dims = ty.dim().map_or(0, Dim::n);
        let size = v.max(1) as u32;
        if ty.is_texture() {
            match name.as_str() {
                "Width" => o.texture.width = size,
                "Height" if dims >= 2 => o.texture.height = size,
                "Depth" if dims >= 3 => o.texture.depth = size,
                "MipLevels" => o.texture.levels = size,
                "Format" => match format_code(v) {
                    Some(f) => o.texture.format = f,
                    None => {
                        self.error(e.at, "unknown texture format");
                        *ok = false;
                    }
                },
                _ => o.unknown = true,
            }
        } else if ty.is_sampler() {
            let s = &mut o.state;
            let address = match v {
                1 => Address::Wrap,
                2 => Address::Mirror,
                4 => Address::Border,
                _ => Address::Clamp,
            };
            match name.as_str() {
                "SRGBTexture" | "SRGBReadEnable" => o.srgb = v != 0,
                "AddressU" => s.address[0] = address,
                "AddressV" => s.address[1] = address,
                "AddressW" => s.address[2] = address,
                "MinFilter" => (s.min_linear, s.anisotropic) = (v & 3 != 0, s.anisotropic || v & 0x40 != 0),
                "MagFilter" => (s.mag_linear, s.anisotropic) = (v & 3 != 0, s.anisotropic || v & 0x40 != 0),
                "MipFilter" => (s.mip_linear, s.anisotropic) = (v & 3 != 0, s.anisotropic || v & 0x40 != 0),
                "MinLOD" | "MaxMipLevel" => s.min_lod = v as f32,
                "MaxLOD" => s.max_lod = v as f32,
                "MipLODBias" | "MipMapLodBias" => o.lod_bias = v as f32,
                _ => o.unknown = true,
            }
        } else {
            match name.as_str() {
                "MipLOD" | "MipLevel" => o.level = v.max(0) as u32,
                _ => o.unknown = true,
            }
        }
        if std::mem::take(&mut o.unknown) {
            self.error(at, format!("unrecognized property '{name}'"));
            *ok = false;
        }
        self.expect_ch(b';')
    }

    fn define_object(
        &mut self,
        ty: Type,
        name: &str,
        unique_name: String,
        mut o: Object,
        annotations: Vec<Annotation>,
        at: Location,
    ) -> Option<Id> {
        if ty.is_texture() {
            let t = &mut o.texture;
            (t.name, t.unique_name, t.annotations) = (name.to_owned(), unique_name, annotations);
            t.dim = ty.dim();
            // (as many levels as halve down to one texel)
            let largest = t.width.max(t.height).max(t.depth).max(1);
            t.levels = t.levels.min(32 - largest.leading_zeros());
            return Some(self.cg.define_texture(o.texture));
        }
        let kind = ty.base.name();
        if o.source.is_empty() {
            self.error(at, format!("'{name}': missing 'Texture' property"));
            return None;
        }
        if ty.dim() != o.texture.dim {
            self.error(at, format!("'{name}': type mismatch between texture and {kind} type"));
            return None;
        }
        if o.srgb && (o.texture.format != Format::Rgba8 && o.texture.semantic.is_empty()) {
            let message = "texture does not support sRGB sampling (only textures with RGBA8 format do)";
            self.error(at, format!("'{name}': {message}"));
            return None;
        }
        let single = (ty.rows, ty.cols) == (1, 1);
        let four = (ty.rows, ty.cols) == (4, 1);
        let fits = match o.texture.format {
            Format::R32I => ty.is_integral() && ty.is_signed() && single,
            Format::R32U => ty.is_unsigned() && single,
            Format::Rgba32I => ty.is_integral() && ty.is_signed() && four,
            Format::Rgba32U => ty.is_unsigned() && four,
            _ => ty.is_floating(),
        };
        if o.texture.semantic.is_empty() && !fits {
            self.error(at, format!("'{name}': type mismatch between texture format and {kind} element type"));
            return None;
        }
        let dim = ty.dim()?;
        if ty.is_sampler() {
            let s = Sampler {
                name: name.to_owned(),
                unique_name,
                texture: o.source,
                srgb: o.srgb,
                ty,
                view: 0,
                state: 0,
                lod_bias: o.lod_bias,
            };
            return Some(self.cg.define_sampler(s, o.state));
        }
        Some(self.cg.define_storage(Storage {
            name: name.to_owned(),
            texture: o.source,
            level: o.level.min(o.texture.levels.max(1) - 1),
            dim,
            format: o.texture.format,
            reads: false,
        }))
    }

    // ----------------------------------------------------------- techniques

    fn parse_technique(&mut self) -> bool {
        if !self.expect(Tok::Ident) {
            return false;
        }
        let name = self.take_text();
        let mut annotations = Vec::new();
        let mut ok = self.parse_annotations(&mut annotations);
        if !self.expect_ch(b'{') {
            return false;
        }
        let mut passes = Vec::new();
        while !self.peek_ch(b'}') {
            let place = self.next.at;
            match self.parse_pass() {
                Some(p) => {
                    self.cg.pass_places.insert((self.cg.effect.techniques.len(), passes.len()), place);
                    passes.push(p);
                }
                None => {
                    ok = false;
                    // (on to the next pass, if there is one)
                    if !self.peek(Tok::Pass) && !self.peek_ch(b'}') {
                        self.skip_past(b'}');
                        return false;
                    }
                }
            }
        }
        self.cg.effect.techniques.push(Technique { name, annotations, passes });
        self.expect_ch(b'}') && ok
    }

    fn parse_pass(&mut self) -> Option<Pass> {
        if !self.expect(Tok::Pass) {
            return None;
        }
        let at = self.token.at;
        let blend = Blend {
            enabled: false,
            color: (BlendFactor::One, BlendOp::Add, BlendFactor::Zero),
            alpha: (BlendFactor::One, BlendOp::Add, BlendFactor::Zero),
            write_mask: 0xF,
        };
        let mut state = PassState {
            pass: Pass {
                name: String::new(),
                targets: Default::default(),
                vertex: String::new(),
                pixel: String::new(),
                compute: String::new(),
                generate_mipmaps: true,
                clear: false,
                blend: [blend; 8],
                srgb_write: false,
                stencil: None,
                topology: Topology::TriangleList,
                vertices: 3,
                size: [0, 0, 1],
            },
            stencil: Stencil {
                read_mask: 0xFF,
                write_mask: 0xFF,
                reference: 0,
                compare: Compare::Always,
                pass: StencilOp::Keep,
                fail: StencilOp::Keep,
                depth_fail: StencilOp::Keep,
            },
            stencil_enabled: false,
            targets_take_srgb: true,
            shaders: HashMap::new(),
        };
        if self.accept(Tok::Ident) {
            state.pass.name = self.take_text();
        }
        if !self.expect_ch(b'{') {
            return None;
        }
        let mut ok = true;
        while !self.peek_ch(b'}') {
            if !self.parse_pass_state(&mut state, &mut ok) {
                self.skip_past(b'}');
                return None;
            }
        }
        if ok {
            ok = self.check_pass(&mut state, at);
        }
        (self.expect_ch(b'}') && ok).then_some(state.pass)
    }

    /// One `Name = value;` of a pass. False: the rest can't be read.
    fn parse_pass_state(&mut self, s: &mut PassState, ok: &mut bool) -> bool {
        if !self.expect(Tok::Ident) {
            return false;
        }
        let at = self.token.at;
        let name = self.take_text();
        if !self.expect_ch(b'=') {
            return false;
        }
        let target = name.strip_prefix("RenderTarget").and_then(|r| match r.as_bytes() {
            [] => Some(0),
            [n @ b'0'..=b'7'] => Some(usize::from(n - b'0')),
            _ => None,
        });
        let stage = match name.as_str() {
            "VertexShader" => Some(Stage::Vertex),
            "PixelShader" => Some(Stage::Pixel),
            "ComputeShader" => Some(Stage::Compute),
            _ => None,
        };
        if stage.is_none() && target.is_none() {
            return self.parse_pass_value(s, &name, at, ok) && self.expect_ch(b';');
        }
        let Some((identifier, symbol)) = self.parse_name() else { return false };
        let at = self.token.at;
        let mut threads = [0; 3];
        if self.accept_ch(b'<') && !(self.parse_threads(&mut threads, false) && self.expect_ch(b'>')) {
            return false;
        }
        match (symbol, stage) {
            (Some(x), _) if x.symbol.id == BROKEN => *ok = false,
            (None, _) => {
                let what = if stage.is_some() { "function" } else { "texture" };
                self.error(at, format!("undeclared identifier '{identifier}', expected {what} name"));
                *ok = false;
            }
            (Some(x), Some(stage)) => *ok &= self.set_shader(s, stage, &identifier, &x.symbol, threads, at),
            (Some(x), None) => *ok &= self.set_target(s, target.unwrap_or(0), &x.symbol, at),
        }
        self.expect_ch(b';')
    }

    fn set_shader(
        &mut self,
        s: &mut PassState,
        stage: Stage,
        name: &str,
        symbol: &Symbol,
        mut threads: [i32; 3],
        at: Location,
    ) -> bool {
        if symbol.kind != SymbolKind::Function {
            self.error(at, "type mismatch, expected function name");
            return false;
        }
        let index = symbol.ty.def as usize;
        let unique_name = self.cg.functions[index].unique_name.clone();
        if self.cg.functions.iter().filter(|f| f.unique_name == unique_name).count() > 1 {
            self.error(at, format!("ambiguous function '{name}'"));
            return false;
        }
        let f = &self.cg.functions[index];
        if f.stage.is_some_and(|s| s != stage) {
            self.error(at, "type mismatch, expected a shader function of this kind");
            return false;
        }
        let mut entry = format!("E{}", &unique_name[1..]);
        if stage == Stage::Compute {
            if threads[0] == 0 {
                threads = f.threads;
            }
            threads = threads.map(|n| n.max(1));
            entry += &format!("_{}_{}_{}", threads[0], threads[1], threads[2]);
        }
        // Everything that goes in or out has to say what it is.
        let mut missing = Vec::new();
        if stage != Stage::Compute {
            let ret = f.ret();
            if f.ret_semantic.is_empty() && ret.base != Base::Void && !ret.is_struct() {
                missing.push(format!("'{name}': function return value is missing semantics"));
            }
            for p in &self.cg.params[index] {
                if p.semantic.is_empty() && !p.ty().is_struct() {
                    missing.push(format!("'{name}': parameter '{}' is missing semantics", p.name));
                }
            }
        }
        for m in &missing {
            self.error(at, m.clone());
        }
        if !missing.is_empty() {
            return false;
        }
        self.cg.define_entry(index, stage, threads, &entry);
        match stage {
            Stage::Vertex => s.pass.vertex = entry,
            Stage::Pixel => s.pass.pixel = entry,
            Stage::Compute => s.pass.compute = entry,
        }
        s.shaders.insert(stage, index);
        true
    }

    fn set_target(&mut self, s: &mut PassState, slot: usize, symbol: &Symbol, at: Location) -> bool {
        if !symbol.ty.is_texture() || symbol.kind != SymbolKind::Variable {
            self.error(at, "type mismatch, expected texture name");
            return false;
        }
        if symbol.ty.dim() != Some(Dim::D2) {
            self.error(at, "only a texture2D can be a render target");
            return false;
        }
        let Some(t) = self.cg.texture_mut(symbol.id) else { return false };
        if !t.semantic.is_empty() {
            self.error(at, "cannot use texture with semantic as render target");
            return false;
        }
        t.render_target = true;
        let size = [t.width, t.height];
        s.targets_take_srgb &= t.format == Format::Rgba8;
        s.pass.targets[slot] = t.unique_name.clone();
        let have = [s.pass.size[0], s.pass.size[1]];
        s.pass.size = [size[0], size[1], 1];
        if have != [0, 0] && have != size {
            let message = format!(
                "cannot use multiple render targets with different texture dimensions (is {}x{}, but expected {}x{})",
                size[0], size[1], have[0], have[1]
            );
            self.error(at, message);
            return false;
        }
        true
    }

    fn parse_pass_value(&mut self, s: &mut PassState, name: &str, at: Location, ok: &mut bool) -> bool {
        const NAMES: &[(&str, u32)] = &[
            ("NONE", 0), ("ZERO", 0), ("ONE", 1),
            ("ADD", 1), ("SUBTRACT", 2), ("REVSUBTRACT", 3), ("MIN", 4), ("MAX", 5),
            ("SRCCOLOR", 2), ("INVSRCCOLOR", 3), ("DESTCOLOR", 4), ("INVDESTCOLOR", 5),
            ("SRCALPHA", 6), ("INVSRCALPHA", 7), ("DESTALPHA", 8), ("INVDESTALPHA", 9),
            ("KEEP", 1), ("REPLACE", 2), ("INCRSAT", 3), ("DECRSAT", 4), ("INVERT", 5), ("INCR", 6), ("DECR", 7),
            ("NEVER", 0), ("LESS", 1), ("EQUAL", 2), ("LEQUAL", 3), ("LESSEQUAL", 3), ("GREATER", 4),
            ("NEQUAL", 5), ("NOTEQUAL", 5), ("GEQUAL", 6), ("GREATEREQUAL", 6), ("ALWAYS", 7),
            ("POINTS", 1), ("POINTLIST", 1), ("LINES", 2), ("LINELIST", 2), ("LINESTRIP", 3),
            ("TRIANGLES", 4), ("TRIANGLELIST", 4), ("TRIANGLESTRIP", 5),
        ];
        let mut e = Expr::default();
        if !self.parse_named_value(&mut e, NAMES) {
            return false;
        }
        if !e.is_constant || !e.ty.is_scalar() {
            self.error(e.at, "pass state value must be a literal scalar expression");
            *ok = false;
            return true;
        }
        e.cast(UINT);
        let v = e.constant.v[0];
        // SrcBlend2 is about target 2, SrcBlend about all of them.
        let (stem, slots) = match name.as_bytes().last() {
            Some(n @ b'0'..=b'7') => {
                let i = usize::from(n - b'0');
                (&name[..name.len() - 1], i..i + 1)
            }
            _ => (name, 0..8),
        };
        let blend = &mut s.pass.blend[slots];
        let mut each = |f: &dyn Fn(&mut Blend)| blend.iter_mut().for_each(f);
        match stem {
            "BlendEnable" => each(&|b| b.enabled = v != 0),
            "SrcBlend" => each(&|b| b.color.0 = blend_factor(v)),
            "DestBlend" => each(&|b| b.color.2 = blend_factor(v)),
            "BlendOp" => each(&|b| b.color.1 = blend_op(v)),
            "SrcBlendAlpha" => each(&|b| b.alpha.0 = blend_factor(v)),
            "DestBlendAlpha" => each(&|b| b.alpha.2 = blend_factor(v)),
            "BlendOpAlpha" => each(&|b| b.alpha.1 = blend_op(v)),
            "ColorWriteMask" | "RenderTargetWriteMask" => each(&|b| b.write_mask = v as u8 & 0xF),
            _ => match name {
                "GenerateMipmaps" | "GenerateMipMaps" => s.pass.generate_mipmaps = v != 0,
                "ClearRenderTargets" => s.pass.clear = v != 0,
                "SRGBWriteEnable" => s.pass.srgb_write = v != 0,
                "StencilEnable" => s.stencil_enabled = v != 0,
                "StencilReadMask" | "StencilMask" => s.stencil.read_mask = v as u8,
                "StencilWriteMask" => s.stencil.write_mask = v as u8,
                "StencilRef" => s.stencil.reference = v as u8,
                "StencilFunc" => s.stencil.compare = compare(v),
                "StencilPass" | "StencilPassOp" => s.stencil.pass = stencil_op(v),
                "StencilFail" | "StencilFailOp" => s.stencil.fail = stencil_op(v),
                "StencilZFail" | "StencilDepthFail" | "StencilDepthFailOp" => s.stencil.depth_fail = stencil_op(v),
                "PrimitiveType" | "PrimitiveTopology" => {
                    s.pass.topology = match v {
                        1 => Topology::PointList,
                        2 => Topology::LineList,
                        3 => Topology::LineStrip,
                        5 => Topology::TriangleStrip,
                        _ => Topology::TriangleList,
                    }
                }
                "VertexCount" => s.pass.vertices = v,
                "DispatchSizeX" => s.pass.size[0] = v,
                "DispatchSizeY" => s.pass.size[1] = v,
                "DispatchSizeZ" => s.pass.size[2] = v,
                _ => {
                    self.error(at, format!("unrecognized pass state '{name}'"));
                    *ok = false;
                }
            },
        }
        true
    }

    fn check_pass(&mut self, s: &mut PassState, at: Location) -> bool {
        let pass = &mut s.pass;
        pass.stencil = s.stencil_enabled.then_some(s.stencil);
        if !pass.compute.is_empty() {
            if pass.size[0] == 0 || pass.size[1] == 0 {
                self.error(at, "pass is missing 'DispatchSizeX' or 'DispatchSizeY' property");
                return false;
            }
            if !pass.vertex.is_empty() || !pass.pixel.is_empty() {
                self.warning(at, "a pass with a 'ComputeShader' does not use its vertex and pixel shaders");
                (pass.vertex, pass.pixel) = Default::default();
            }
            return true;
        }
        if pass.vertex.is_empty() {
            self.error(at, "pass is missing 'VertexShader' property");
            return false;
        }
        let uses_storage =
            [Stage::Vertex, Stage::Pixel].iter().filter_map(|x| s.shaders.get(x)).any(|f| self.cg.has_storage(*f));
        if uses_storage {
            self.error(at, "storage objects can only be used in compute shaders");
            return false;
        }
        if pass.srgb_write && !s.targets_take_srgb {
            let message = "one or more render target(s) do not support sRGB writes (only textures with RGBA8 format do)";
            self.error(at, message);
            return false;
        }
        for f in [Stage::Vertex, Stage::Pixel].iter().filter_map(|x| s.shaders.get(x)) {
            for t in self.cg.sampled_textures(*f) {
                if s.pass.targets.contains(&t.0) {
                    // (as ReShade does: read as black)
                    let message =
                        format!("'{}': cannot sample from texture that is also used as render target in the same pass", t.1);
                    self.warning(at, message);
                }
            }
        }
        true
    }
}

/// What a texture, sampler or storage is declared with.
struct Object {
    texture: Texture,
    /// The texture a sampler or storage names.
    source: String,
    srgb: bool,
    state: SamplerState,
    lod_bias: f32,
    level: u32,
    unknown: bool,
}

impl Object {
    fn new(ty: &Type) -> Object {
        // (integers can't be filtered)
        let linear = !ty.is_integral();
        Object {
            texture: Texture { width: 1, height: 1, depth: 1, levels: 1, dim: ty.dim(), ..Texture::default() },
            source: String::new(),
            srgb: false,
            state: SamplerState {
                min_linear: linear,
                mag_linear: linear,
                mip_linear: linear,
                anisotropic: false,
                address: [Address::Clamp; 3],
                min_lod: 0.0,
                max_lod: 1000.0,
            },
            lod_bias: 0.0,
            level: 0,
            unknown: false,
        }
    }
}

struct PassState {
    pass: Pass,
    stencil: Stencil,
    stencil_enabled: bool,
    targets_take_srgb: bool,
    shaders: HashMap<Stage, usize>,
}

fn format_code(v: i32) -> Option<Format> {
    Some(match v {
        61 => Format::R8,
        56 => Format::R16,
        54 => Format::R16F,
        41 => Format::R32F,
        42 => Format::R32U,
        43 => Format::R32I,
        49 => Format::Rg8,
        35 => Format::Rg16,
        34 => Format::Rg16F,
        16 => Format::Rg32F,
        28 => Format::Rgba8,
        11 => Format::Rgba16,
        10 => Format::Rgba16F,
        2 => Format::Rgba32F,
        3 => Format::Rgba32U,
        4 => Format::Rgba32I,
        24 => Format::Rgb10A2,
        26 => Format::Rg11B10F,
        _ => return None,
    })
}

fn blend_factor(v: u32) -> BlendFactor {
    match v {
        0 => BlendFactor::Zero,
        2 => BlendFactor::SrcColor,
        3 => BlendFactor::InvSrcColor,
        4 => BlendFactor::DstColor,
        5 => BlendFactor::InvDstColor,
        6 => BlendFactor::SrcAlpha,
        7 => BlendFactor::InvSrcAlpha,
        8 => BlendFactor::DstAlpha,
        9 => BlendFactor::InvDstAlpha,
        _ => BlendFactor::One,
    }
}

fn blend_op(v: u32) -> BlendOp {
    match v {
        2 => BlendOp::Subtract,
        3 => BlendOp::ReverseSubtract,
        4 => BlendOp::Min,
        5 => BlendOp::Max,
        _ => BlendOp::Add,
    }
}

fn stencil_op(v: u32) -> StencilOp {
    match v {
        0 => StencilOp::Zero,
        2 => StencilOp::Replace,
        3 => StencilOp::IncrementClamp,
        4 => StencilOp::DecrementClamp,
        5 => StencilOp::Invert,
        6 => StencilOp::IncrementWrap,
        7 => StencilOp::DecrementWrap,
        _ => StencilOp::Keep,
    }
}

fn compare(v: u32) -> Compare {
    match v {
        0 => Compare::Never,
        1 => Compare::Less,
        2 => Compare::Equal,
        3 => Compare::LessEqual,
        4 => Compare::Greater,
        5 => Compare::NotEqual,
        6 => Compare::GreaterEqual,
        _ => Compare::Always,
    }
}

/// A scalar constant's value.
fn number(e: &Expr) -> f64 {
    if e.ty.is_floating() {
        e.constant.f(0).into()
    } else if e.ty.is_unsigned() {
        e.constant.v[0].into()
    } else {
        e.constant.i(0).into()
    }
}

/// How often `for (T i = from; i op to; i += by)` runs; None when it might
/// not end.
fn loop_steps(ty: &Type, from: f64, op: Tok, to: f64, by: f64) -> Option<u64> {
    let up = match op {
        Tok::Ch(b'<') | Tok::LessEq => true,
        Tok::Ch(b'>') | Tok::GreaterEq => false,
        _ => return None,
    };
    // (a step too small for a float to feel never gets there)
    let least = if ty.is_floating() { from.abs().max(to.abs()) * 1e-6 } else { 0.5 };
    if (by > 0.0) != up || by.abs() <= least || !(to - from).is_finite() {
        return None;
    }
    // (rounded up, and one more for `<=` and rounding)
    let n = ((to - from) / by).max(0.0).floor() + 2.0;
    let last = from + n * by;
    let range = match ty.elem()? {
        Elem::Uint => 0.0..=f64::from(u32::MAX),
        Elem::Int => f64::from(i32::MIN)..=f64::from(i32::MAX),
        Elem::Float => f64::from(f32::MIN)..=f64::from(f32::MAX),
    };
    range.contains(&last).then_some(n as u64)
}
