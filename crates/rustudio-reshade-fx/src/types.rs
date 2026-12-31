//! Value types, constants and expressions: conversions between types and
//! folding of constant expressions.
//!
//! Derived from ReShade (effect_expression.cpp, effect_expression.hpp and
//! type::rank in effect_symbol_table.cpp), Copyright (C) 2014 Patrick Mours,
//! BSD-3-Clause: see LICENSE-RESHADE.

use crate::diagnostics::Location;
use crate::lexer::Tok;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Dim {
    D1,
    D2,
    D3,
}

impl Dim {
    pub fn n(self) -> u32 {
        self as u32 + 1
    }
}

/// What a sampler or storage object's texels are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Elem {
    Int,
    Uint,
    Float,
}

/// (in the order implicit conversions prefer: the greater one wins)
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Base {
    Void,
    Bool,
    Min16Int,
    Int,
    Min16Uint,
    Uint,
    Min16Float,
    Float,
    String,
    Struct,
    Texture(Dim),
    Sampler(Dim, Elem),
    Storage(Dim, Elem),
    Function,
}

impl Base {
    pub fn name(self) -> &'static str {
        match self {
            Base::Void => "void",
            Base::Bool => "bool",
            Base::Min16Int => "min16int",
            Base::Int => "int",
            Base::Min16Uint => "min16uint",
            Base::Uint => "uint",
            Base::Min16Float => "min16float",
            Base::Float => "float",
            Base::String => "string",
            Base::Struct => "struct",
            Base::Texture(_) => "texture",
            Base::Sampler(..) => "sampler",
            Base::Storage(..) => "storage",
            Base::Function => "function",
        }
    }
}

/// Type qualifiers.
pub(crate) mod q {
    pub const EXTERN: u32 = 1 << 0;
    pub const STATIC: u32 = 1 << 1;
    pub const UNIFORM: u32 = 1 << 2;
    pub const VOLATILE: u32 = 1 << 3;
    pub const PRECISE: u32 = 1 << 4;
    pub const IN: u32 = 1 << 5;
    pub const OUT: u32 = 1 << 6;
    pub const INOUT: u32 = IN | OUT;
    pub const CONST: u32 = 1 << 8;
    pub const LINEAR: u32 = 1 << 10;
    pub const NOPERSPECTIVE: u32 = 1 << 11;
    pub const CENTROID: u32 = 1 << 12;
    pub const NOINTERPOLATION: u32 = 1 << 13;
    pub const GROUPSHARED: u32 = 1 << 14;
    pub const INTERPOLATION: u32 = LINEAR | NOPERSPECTIVE | CENTROID | NOINTERPOLATION;
    pub const GLOBAL: u32 = EXTERN | STATIC | UNIFORM | GROUPSHARED;
}

/// The array length of `x[]`.
pub(crate) const UNSIZED: u32 = u32::MAX;
/// `Type::def` when there is no definition.
pub(crate) const NO_DEF: u32 = u32::MAX;

#[derive(Clone, Copy, Debug)]
pub struct Type {
    pub base: Base,
    pub rows: u8,
    pub cols: u8,
    pub(crate) quals: u32,
    /// Elements of an array, 0 when it isn't one.
    pub array: u32,
    /// The struct or function this names (an index).
    pub(crate) def: u32,
}

impl PartialEq for Type {
    fn eq(&self, o: &Self) -> bool {
        (self.base, self.rows, self.cols, self.array, self.def) == (o.base, o.rows, o.cols, o.array, o.def)
    }
}

impl Type {
    pub(crate) const VOID: Type = Type { base: Base::Void, rows: 0, cols: 0, quals: 0, array: 0, def: NO_DEF };

    pub(crate) const fn new(base: Base, rows: u8, cols: u8) -> Type {
        Type { base, rows, cols, quals: 0, array: 0, def: NO_DEF }
    }

    pub(crate) fn has(&self, quals: u32) -> bool {
        self.quals & quals == quals
    }
    pub fn is_numeric(&self) -> bool {
        self.base >= Base::Bool && self.base <= Base::Float
    }
    pub fn is_boolean(&self) -> bool {
        self.base == Base::Bool
    }
    pub(crate) fn elem(&self) -> Option<Elem> {
        match self.base {
            Base::Bool | Base::Min16Int | Base::Int => Some(Elem::Int),
            Base::Min16Uint | Base::Uint => Some(Elem::Uint),
            Base::Min16Float | Base::Float => Some(Elem::Float),
            Base::Sampler(_, e) | Base::Storage(_, e) => Some(e),
            _ => None,
        }
    }
    pub fn is_integral(&self) -> bool {
        matches!(self.elem(), Some(Elem::Int | Elem::Uint))
    }
    pub fn is_floating(&self) -> bool {
        self.elem() == Some(Elem::Float)
    }
    pub(crate) fn is_signed(&self) -> bool {
        matches!(self.elem(), Some(Elem::Int | Elem::Float)) && !self.is_boolean()
    }
    pub fn is_unsigned(&self) -> bool {
        self.elem() == Some(Elem::Uint)
    }
    pub(crate) fn is_struct(&self) -> bool {
        self.base == Base::Struct
    }
    pub(crate) fn is_texture(&self) -> bool {
        matches!(self.base, Base::Texture(_))
    }
    pub(crate) fn is_sampler(&self) -> bool {
        matches!(self.base, Base::Sampler(..))
    }
    pub(crate) fn is_storage(&self) -> bool {
        matches!(self.base, Base::Storage(..))
    }
    pub(crate) fn is_object(&self) -> bool {
        self.is_texture() || self.is_sampler() || self.is_storage()
    }
    pub fn is_array(&self) -> bool {
        self.array != 0
    }
    pub(crate) fn is_bounded_array(&self) -> bool {
        self.is_array() && self.array != UNSIZED
    }
    pub(crate) fn is_scalar(&self) -> bool {
        self.is_numeric() && !self.is_matrix() && !self.is_vector() && !self.is_array()
    }
    pub(crate) fn is_vector(&self) -> bool {
        self.is_numeric() && self.rows > 1 && self.cols == 1
    }
    pub fn is_matrix(&self) -> bool {
        self.is_numeric() && self.rows >= 1 && self.cols > 1
    }
    pub fn components(&self) -> usize {
        usize::from(self.rows) * usize::from(self.cols)
    }
    pub(crate) fn dim(&self) -> Option<Dim> {
        match self.base {
            Base::Texture(d) | Base::Sampler(d, _) | Base::Storage(d, _) => Some(d),
            _ => None,
        }
    }

    pub(crate) fn describe(&self) -> String {
        let mut s = match self.base {
            Base::Texture(d) => format!("texture{}D", d.n()),
            Base::Sampler(d, e) | Base::Storage(d, e) => {
                let elem = match e {
                    Elem::Int => "int",
                    Elem::Uint => "uint",
                    Elem::Float => "float",
                };
                format!("{}{}D<{elem}{}>", self.base.name(), d.n(), self.rows)
            }
            b => b.name().to_owned(),
        };
        if self.is_numeric() {
            if self.rows > 1 || self.cols > 1 {
                s += &self.rows.to_string();
            }
            if self.cols > 1 {
                s += &format!("x{}", self.cols);
            }
        }
        if self.array == UNSIZED {
            s += "[]";
        } else if self.array != 0 {
            s += &format!("[{}]", self.array);
        }
        s
    }

    /// The type an operation on both is done in.
    pub(crate) fn merge(l: &Type, r: &Type) -> Type {
        let base = l.base.max(r.base);
        let mut t = Type { base, rows: 0, cols: 0, quals: (l.quals | r.quals) & q::PRECISE, array: l.array, def: l.def };
        if t.is_numeric() {
            if (l.rows, l.cols) == (1, 1) || (r.rows, r.cols) == (1, 1) {
                (t.rows, t.cols) = (l.rows.max(r.rows), l.cols.max(r.cols));
            } else {
                (t.rows, t.cols) = (l.rows.min(r.rows), l.cols.min(r.cols));
            }
        }
        t
    }

    /// How well `src` converts to `dst` (0: not at all).
    pub(crate) fn rank(src: &Type, dst: &Type) -> u32 {
        const SAME: u32 = 7 << 4;
        if src.is_array() != dst.is_array()
            || (src.array != dst.array && src.is_bounded_array() && dst.is_bounded_array())
        {
            return 0;
        }
        if src.is_array() && (src.base, src.rows, src.cols) != (dst.base, dst.rows, dst.cols) {
            return 0;
        }
        if src.is_struct() || dst.is_struct() {
            return if src.base == dst.base && src.def == dst.def { SAME } else { 0 };
        }
        if !src.is_numeric() || !dst.is_numeric() {
            return if (src.base, src.rows, src.cols) == (dst.base, dst.rows, dst.cols) { SAME } else { 0 };
        }
        if src.is_matrix() && (!dst.is_matrix() || (src.rows, src.cols) != (dst.rows, dst.cols)) {
            return 0;
        }
        // Floats convert to each other first, then integers (and bool) to
        // each other, then integers to floats; floats to integers last.
        const RANKS: [[u32; 7]; 7] = [
            [7, 4, 4, 4, 4, 4, 4], // bool
            [5, 7, 6, 3, 3, 4, 4], // min16int
            [4, 5, 7, 3, 6, 2, 2], // int
            [4, 3, 5, 7, 6, 2, 2], // min16uint
            [4, 3, 6, 5, 7, 2, 2], // uint
            [1, 1, 1, 1, 1, 7, 6], // min16float
            [1, 1, 1, 1, 1, 6, 7], // float
        ];
        let index = |b: Base| match b {
            Base::Bool => 0,
            Base::Min16Int => 1,
            Base::Int => 2,
            Base::Min16Uint => 3,
            Base::Uint => 4,
            Base::Min16Float => 5,
            _ => 6,
        };
        let rank = RANKS[index(src.base)][index(dst.base)] << 4;
        // (ReShade's order of these: an array of vectors is a vector here)
        if src.is_scalar() && dst.is_vector() {
            return rank - 8;
        }
        if (src.is_vector() && dst.is_scalar())
            || (src.is_vector() == dst.is_vector() && src.rows > dst.rows && src.cols >= dst.cols)
        {
            return rank >> 4;
        }
        if src.is_vector() != dst.is_vector()
            || src.is_matrix() != dst.is_matrix()
            || src.components() != dst.components()
        {
            return 0;
        }
        rank
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Constant {
    /// Up to 16 components, floats as their bits.
    pub v: [u32; 16],
    pub text: String,
    /// The elements of an array or members of a struct (none: all zero).
    pub items: Vec<Constant>,
}

impl Constant {
    pub fn f(&self, i: usize) -> f32 {
        f32::from_bits(self.v[i])
    }
    pub(crate) fn i(&self, i: usize) -> i32 {
        self.v[i] as i32
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpKind {
    Cast,
    Member,
    DynamicIndex,
    ConstantIndex,
    Swizzle,
    MatrixSwizzle,
}

/// One step from a variable or value to a part of it or another type.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Op {
    pub kind: OpKind,
    pub from: Type,
    pub to: Type,
    /// The member or element; for a dynamic index the id of its value.
    pub index: u32,
    pub swizzle: [i8; 4],
}

#[derive(Clone, Debug)]
pub(crate) struct Expr {
    /// Id of the variable or value.
    pub base: u32,
    pub ty: Type,
    pub constant: Constant,
    pub is_lvalue: bool,
    pub is_constant: bool,
    pub at: Location,
    pub chain: Vec<Op>,
}

impl Default for Expr {
    fn default() -> Self {
        Expr {
            base: 0,
            ty: Type::VOID,
            constant: Constant::default(),
            is_lvalue: false,
            is_constant: false,
            at: Location::default(),
            chain: Vec::new(),
        }
    }
}

impl Expr {
    /// An expression that passes `precise` on to what is parsed into it.
    pub fn with_precise(precise: bool) -> Self {
        let mut e = Expr::default();
        if precise {
            e.ty.quals = q::PRECISE;
        }
        e
    }

    pub fn set_lvalue(&mut self, at: Location, base: u32, ty: Type) {
        *self = Expr { base, ty, at, is_lvalue: true, ..Expr::default() };
        // (uniforms can't be assigned to)
        if ty.has(q::UNIFORM) {
            self.ty.quals |= q::CONST;
        }
        self.ty.quals &= !q::GLOBAL;
    }

    pub fn set_rvalue(&mut self, at: Location, base: u32, ty: Type) {
        *self = Expr { base, ty, at, ..Expr::default() };
        self.ty.quals = (ty.quals | q::CONST) & !q::GLOBAL;
    }

    pub fn set_constant(&mut self, at: Location, constant: Constant, ty: Type) {
        *self = Expr { constant, ty, at, is_constant: true, ..Expr::default() };
        self.ty.quals |= q::CONST;
    }

    pub fn set_scalar(&mut self, at: Location, base: Base, bits: u32) {
        let mut c = Constant::default();
        c.v[0] = bits;
        self.set_constant(at, c, Type::new(base, 1, 1));
    }

    pub fn cast(&mut self, to: Type) {
        // Between scalars and vectors a swizzle does the size.
        if self.ty.cols == 1 && to.cols == 1 && self.ty.rows != to.rows && !self.ty.is_array() && self.ty.is_numeric() {
            let have = self.ty.rows.max(1) as i8;
            let mut s = [-1i8; 4];
            for (i, c) in s.iter_mut().enumerate().take(usize::from(to.rows.min(4))) {
                *c = (i as i8).min(have - 1);
            }
            self.swizzle(s, usize::from(to.rows.min(4)));
        }
        if self.ty == to {
            return;
        }
        if self.is_constant {
            let from = self.ty;
            for item in &mut self.constant.items {
                cast_constant(item, &from, &to);
            }
            cast_constant(&mut self.constant, &from, &to);
        } else {
            self.chain.push(Op { kind: OpKind::Cast, from: self.ty, to, index: 0, swizzle: [-1; 4] });
        }
        self.ty = to;
        self.ty.quals |= q::CONST;
    }

    pub fn cast_base(&mut self, base: Base) {
        if self.ty.base != base {
            self.cast(Type { base, ..self.ty });
        }
    }

    pub fn member(&mut self, index: u32, ty: Type) {
        if self.is_constant {
            // (a constant struct with no items is all zero)
            let c = self.constant.items.get(index as usize).cloned().unwrap_or_default();
            self.constant = c;
            self.ty = Type { quals: ty.quals | q::CONST, ..ty };
            return;
        }
        self.chain.push(Op { kind: OpKind::Member, from: self.ty, to: ty, index, swizzle: [-1; 4] });
        self.ty = ty;
    }

    fn indexed(mut ty: Type) -> Type {
        if ty.is_array() {
            ty.array = 0;
        } else if ty.is_matrix() {
            (ty.rows, ty.cols) = (ty.cols, 1);
        } else {
            ty.rows = 1;
        }
        ty
    }

    pub fn dynamic_index(&mut self, index: u32) {
        let to = Self::indexed(self.ty);
        self.chain.push(Op { kind: OpKind::DynamicIndex, from: self.ty, to, index, swizzle: [-1; 4] });
        self.ty = to;
    }

    /// (the caller checked the bounds)
    pub fn constant_index(&mut self, index: u32) {
        if matches!(self.chain.last(), Some(o) if matches!(o.kind, OpKind::Swizzle | OpKind::MatrixSwizzle)) {
            self.swizzle([index as i8, -1, -1, -1], 1);
            return;
        }
        let from = self.ty;
        self.ty = Self::indexed(from);
        if !self.is_constant {
            self.chain.push(Op { kind: OpKind::ConstantIndex, from, to: self.ty, index, swizzle: [-1; 4] });
        } else if from.is_array() {
            self.constant = self.constant.items.get(index as usize).cloned().unwrap_or_default();
        } else {
            let n = if from.is_matrix() { usize::from(from.cols) } else { 1 };
            let old = self.constant.v;
            self.constant.v = [0; 16];
            self.constant.v[..n].copy_from_slice(&old[index as usize * n..][..n]);
        }
    }

    /// Components picked from a vector, or from a matrix as row * 4 + column.
    pub fn swizzle(&mut self, mut s: [i8; 4], length: usize) {
        let mut from = self.ty;
        (self.ty.rows, self.ty.cols) = (length as u8, 1);
        // (a component named twice can't be assigned to)
        if (0..length).any(|i| s[..i].contains(&s[i])) {
            self.ty.quals |= q::CONST;
        }
        if let Some(last) = self.chain.last() {
            if matches!(last.kind, OpKind::Swizzle | OpKind::MatrixSwizzle) {
                for c in &mut s[..length] {
                    *c = last.swizzle[*c as usize];
                }
                from = last.from;
                self.chain.pop();
            }
        }
        if self.is_constant {
            let old = self.constant.v;
            self.constant.v = [0; 16];
            for i in 0..length {
                let c = s[i] as usize;
                self.constant.v[i] = old[if from.is_matrix() { c / 4 * usize::from(from.cols) + c % 4 } else { c }];
            }
            return;
        }
        let kind = if length == 1 && from.is_vector() {
            OpKind::ConstantIndex
        } else if from.is_matrix() {
            OpKind::MatrixSwizzle
        } else if length > 1 || !from.is_scalar() {
            OpKind::Swizzle
        } else {
            return;
        };
        self.chain.push(Op { kind, from, to: self.ty, index: s[0].max(0) as u32, swizzle: s });
    }

    /// Applies a prefix operator to a constant; false when it isn't one.
    pub fn fold_unary(&mut self, op: Tok) -> bool {
        if !self.is_constant {
            return false;
        }
        let float = self.ty.is_floating();
        for v in &mut self.constant.v[..self.ty.components()] {
            *v = match op {
                Tok::Ch(b'!') => u32::from(*v == 0),
                Tok::Ch(b'-') if float => (-f32::from_bits(*v)).to_bits(),
                Tok::Ch(b'-') => v.wrapping_neg(),
                Tok::Ch(b'~') => !*v,
                _ => *v,
            };
        }
        true
    }

    /// Folds `self op r`; false when it isn't constant or has no value
    /// (an integer division by zero).
    pub fn fold(&mut self, op: Tok, r: &Constant) -> bool {
        if !self.is_constant {
            return false;
        }
        let n = self.ty.components();
        let elem = self.ty.elem().unwrap_or(Elem::Int);
        let mut out = self.constant.v;
        let mut compares = false;
        for i in 0..n {
            let (a, b) = (self.constant.v[i], r.v[i]);
            let (fa, fb) = (f32::from_bits(a), f32::from_bits(b));
            let (ia, ib) = (a as i32, b as i32);
            let order = match elem {
                Elem::Float => fa.partial_cmp(&fb),
                Elem::Int => Some(ia.cmp(&ib)),
                Elem::Uint => Some(a.cmp(&b)),
            };
            let mut cmp = |yes: bool| {
                compares = true;
                u32::from(yes)
            };
            use std::cmp::Ordering::{Equal, Greater, Less};
            out[i] = match (op, elem) {
                (Tok::Ch(b'*'), Elem::Float) => (fa * fb).to_bits(),
                (Tok::Ch(b'*'), _) => a.wrapping_mul(b),
                (Tok::Ch(b'+'), Elem::Float) => (fa + fb).to_bits(),
                (Tok::Ch(b'+'), _) => a.wrapping_add(b),
                (Tok::Ch(b'-'), Elem::Float) => (fa - fb).to_bits(),
                (Tok::Ch(b'-'), _) => a.wrapping_sub(b),
                (Tok::Ch(b'/'), Elem::Float) => (fa / fb).to_bits(),
                (Tok::Ch(b'%'), Elem::Float) => (fa % fb).to_bits(),
                (Tok::Ch(b'/' | b'%'), _) if b == 0 => return false,
                (Tok::Ch(b'/'), Elem::Int) => ia.wrapping_div(ib) as u32,
                (Tok::Ch(b'/'), _) => a / b,
                (Tok::Ch(b'%'), Elem::Int) => ia.wrapping_rem(ib) as u32,
                (Tok::Ch(b'%'), _) => a % b,
                (Tok::Ch(b'&') | Tok::AndAnd, _) => a & b,
                (Tok::Ch(b'|') | Tok::PipePipe, _) => a | b,
                (Tok::Ch(b'^'), _) => a ^ b,
                (Tok::Ch(b'<'), _) => cmp(order == Some(Less)),
                (Tok::LessEq, _) => cmp(matches!(order, Some(Less | Equal))),
                (Tok::Ch(b'>'), _) => cmp(order == Some(Greater)),
                (Tok::GreaterEq, _) => cmp(matches!(order, Some(Greater | Equal))),
                (Tok::EqEq, _) => cmp(order == Some(Equal)),
                (Tok::NotEq, _) => cmp(order != Some(Equal)),
                (Tok::Shl, _) => a.wrapping_shl(b),
                (Tok::Shr, Elem::Int) => ia.wrapping_shr(b) as u32,
                (Tok::Shr, _) => a.wrapping_shr(b),
                _ => a,
            };
        }
        self.constant.v = out;
        if compares {
            self.ty.base = Base::Bool;
        }
        true
    }
}

fn cast_constant(c: &mut Constant, from: &Type, to: &Type) {
    let n = to.components().min(16);
    if from.is_scalar() && !to.is_scalar() {
        let first = c.v[0];
        c.v[..n].fill(first);
    }
    let from_float = from.is_floating();
    if to.is_boolean() {
        for v in &mut c.v[..n] {
            *v = u32::from(if from_float { f32::from_bits(*v) != 0.0 } else { *v != 0 });
        }
        return;
    }
    if from_float == to.is_floating() {
        return;
    }
    for v in &mut c.v[..n] {
        *v = match (to.is_floating(), if to.is_floating() { from.is_signed() } else { to.is_signed() }) {
            (true, true) => (*v as i32 as f32).to_bits(),
            (true, false) => (*v as f32).to_bits(),
            (false, true) => f32::from_bits(*v) as i32 as u32,
            (false, false) => f32::from_bits(*v) as u32,
        };
    }
}
