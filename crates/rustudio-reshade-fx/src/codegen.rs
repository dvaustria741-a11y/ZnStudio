//! Writes the WGSL of an effect while the parser reads it.
//!
//! The parser speaks in ids: of variables, and of values, each a `let` of
//! its own, so the order of loads and calls is the order written here.
//! Statements go into blocks that control flow puts together at its end
//! (as ReShade's GLSL writer does, whose semantics these are).
//!
//! Derived in part from ReShade (effect_codegen_glsl.cpp and the
//! implementations in effect_symbol_table_intrinsics.inl),
//! Copyright (C) 2014 Patrick Mours, BSD-3-Clause: see LICENSE-RESHADE.
//!
//! What WGSL has no word for is spelled out: writes to several components,
//! matrices with one row (vectors here), 1D textures (2D ones, one texel
//! high), samplers in calls (texture, sampler and bias).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write;

use crate::diagnostics::Location;
use crate::lexer::Tok;
use crate::module::{EntryPoint, Effect, Format, Sampler, SamplerState, Stage, Storage, Texture, Uniform, View};
use crate::symbols::Param;
use crate::types::{q, Base, Constant, Dim, Elem, Expr, Op, OpKind, Type};

pub(crate) type Id = u32;

#[derive(Clone, Debug)]
enum Val {
    None,
    /// `literal`: WGSL would compute with it at compile time.
    Value { text: String, literal: bool },
    /// A variable by its name (or `(*pointer)`).
    Var { place: String, atomic: bool },
    Uniform(usize),
    Texture(usize),
    Sampler { texture: String, sampler: String, bias: String },
    Storage(usize),
}

pub(crate) struct Struct {
    wgsl: String,
    pub members: Vec<Param>,
}

#[derive(Default)]
pub(crate) struct Function {
    pub name: String,
    pub unique_name: String,
    pub ret: Option<Type>,
    pub ret_semantic: String,
    pub stage: Option<Stage>,
    pub threads: [i32; 3],
    /// Its name in the shader.
    wgsl: String,
    header: String,
    body: String,
    /// Samplers and storages it names itself.
    samplers: BTreeSet<usize>,
    storages: BTreeSet<usize>,
    calls: BTreeSet<usize>,
    /// About how many loop steps and calls one call of it takes.
    weight: u64,
}

impl Function {
    pub fn new(name: &str, unique_name: String, ret: Type) -> Self {
        Function { name: name.to_owned(), unique_name, ret: Some(ret), ..Function::default() }
    }

    pub fn ret(&self) -> Type {
        self.ret.unwrap_or(Type::VOID)
    }
}

struct Entry {
    stage: Stage,
    function: usize,
    text: String,
    /// Semantics of varyings read or written, with their WGSL types.
    varyings: BTreeMap<String, String>,
}

/// Loop steps a shader may take per pixel in loops not known to end.
const MAX_ITERATIONS: u64 = 65_536;
/// Loop steps and calls a shader may be written to take.
const MAX_WEIGHT: u64 = 1 << 22;
/// Uniform blocks are bound whole: WebGPU's guaranteed size.
const MAX_UNIFORM_BYTES: u32 = 65_536;

const XYZW: [char; 4] = ['x', 'y', 'z', 'w'];

#[derive(Default)]
pub(crate) struct Codegen {
    pub effect: Effect,
    pub functions: Vec<Function>,
    /// The parameters of each of `functions`.
    pub params: Vec<Vec<Param>>,
    pub structs: Vec<Struct>,
    /// Groupshared variables used in atomics (WGSL has a type for them).
    pub atomics: HashSet<String>,
    /// What a construct can't be written for, for the parser to report.
    pub unsupported: Option<String>,
    vals: Vec<Val>,
    sampler_index: HashMap<Id, usize>,
    blocks: HashMap<Id, String>,
    /// Code outside a function: the parser rejects what needs any.
    scratch: String,
    block: Id,
    last_block: Id,
    function: Option<usize>,
    /// Assignments to each variable, to tell a loop's counter.
    pub stores: HashMap<Id, u32>,
    pub weight: u64,
    globals: String,
    struct_text: String,
    constants: HashMap<String, Id>,
    constant_ids: HashSet<Id>,
    /// Helper functions by name: for pixel shaders and for the others.
    helpers: BTreeMap<String, (String, String)>,
    locations: HashMap<String, u32>,
    entries: Vec<Entry>,
    /// Where each pass is written, by technique and pass.
    pub pass_places: HashMap<(usize, usize), Location>,
}

fn scalar_name(base: Base) -> &'static str {
    match base {
        Base::Bool => "bool",
        Base::Min16Int | Base::Int => "i32",
        Base::Min16Uint | Base::Uint => "u32",
        _ => "f32",
    }
}

fn elem_name(e: Elem) -> &'static str {
    match e {
        Elem::Int => "i32",
        Elem::Uint => "u32",
        Elem::Float => "f32",
    }
}

/// `f32` or `vec3<f32>`.
fn vec_name(scalar: &str, n: usize) -> String {
    if n <= 1 {
        scalar.to_owned()
    } else {
        format!("vec{n}<{scalar}>")
    }
}

/// A real matrix, not a vector in disguise (one row).
fn is_mat(t: &Type) -> bool {
    t.is_matrix() && t.rows > 1
}

fn swizzle(from: usize, n: usize) -> String {
    XYZW[from..from + n].iter().collect()
}

fn texture_type(dim: Dim, elem: Elem) -> String {
    format!("texture_{}d<{}>", if dim == Dim::D3 { 3 } else { 2 }, elem_name(elem))
}

fn format_name(f: Format) -> &'static str {
    match f {
        Format::R8 => "r8unorm",
        Format::R16 => "r16unorm",
        Format::R16F => "r16float",
        Format::R32F => "r32float",
        Format::R32U => "r32uint",
        Format::R32I => "r32sint",
        Format::Rg8 => "rg8unorm",
        Format::Rg16 => "rg16unorm",
        Format::Rg16F => "rg16float",
        Format::Rg32F => "rg32float",
        Format::Rgba8 => "rgba8unorm",
        Format::Rgba16 => "rgba16unorm",
        Format::Rgba16F => "rgba16float",
        Format::Rgba32F => "rgba32float",
        Format::Rgba32U => "rgba32uint",
        Format::Rgba32I => "rgba32sint",
        Format::Rgb10A2 => "rgb10a2unorm",
        Format::Rg11B10F => "rg11b10ufloat",
    }
}

fn literal(base: Base, bits: u32, in_function: bool) -> String {
    match base {
        Base::Bool => (bits != 0).to_string(),
        Base::Min16Int | Base::Int => match bits as i32 {
            i32::MIN => "i32(-2147483648)".into(),
            v if v < 0 => format!("({v}i)"),
            v => format!("{v}i"),
        },
        Base::Min16Uint | Base::Uint => format!("{bits}u"),
        _ => {
            let v = f32::from_bits(bits);
            if v.is_finite() {
                return if v.is_sign_negative() { format!("({v:?}f)") } else { format!("{v:?}f") };
            }
            // (a literal, or an expression of literals, has to be finite)
            if in_function {
                return format!("_f32({bits}u)");
            }
            let v = if v.is_nan() { 0.0 } else { v.clamp(f32::MIN, f32::MAX) };
            format!("({v:?}f)")
        }
    }
}

impl Codegen {
    pub fn new() -> Self {
        Codegen { vals: vec![Val::None], ..Codegen::default() }
    }

    fn id(&mut self, v: Val) -> Id {
        self.vals.push(v);
        self.vals.len() as Id - 1
    }

    fn val(&self, id: Id) -> &Val {
        self.vals.get(id as usize).unwrap_or(&Val::None)
    }

    fn code(&mut self) -> &mut String {
        if self.block == 0 {
            self.scratch.clear();
            return &mut self.scratch;
        }
        self.blocks.entry(self.block).or_default()
    }

    fn line(&mut self, s: &str) {
        let code = self.code();
        code.push_str(s);
        code.push('\n');
    }

    /// Computes `text` here, once: the name of the result.
    fn bind(&mut self, text: &str) -> String {
        let name = format!("_{}", self.id(Val::None));
        self.line(&format!("let {name} = {text};"));
        name
    }

    fn value(&mut self, text: String) -> Id {
        let id = self.id(Val::None);
        let name = format!("_{id}");
        self.line(&format!("let {name} = {text};"));
        self.vals[id as usize] = Val::Value { text: name, literal: false };
        id
    }

    fn is_literal(&self, id: Id) -> bool {
        matches!(self.val(id), Val::Value { literal: true, .. })
    }

    fn text(&self, id: Id) -> String {
        match self.val(id) {
            Val::Value { text, .. } => text.clone(),
            Val::Var { place, .. } => place.clone(),
            _ => "0".into(),
        }
    }

    /// The value at run time: nothing WGSL would compute (and refuse, for
    /// a result like log(0)) when it compiles.
    fn runtime(&mut self, id: Id) -> String {
        let text = self.text(id);
        if self.is_literal(id) {
            self.bind(&text)
        } else {
            text
        }
    }

    pub fn type_name(&self, t: &Type) -> String {
        let one = if t.is_struct() {
            self.structs.get(t.def as usize).map_or(String::new(), |s| s.wgsl.clone())
        } else if is_mat(t) {
            format!("mat{}x{}<f32>", t.rows, t.cols)
        } else {
            vec_name(scalar_name(t.base), t.components())
        };
        if t.is_array() {
            format!("array<{one}, {}>", t.array)
        } else {
            one
        }
    }

    // ------------------------------------------------------------ constants

    fn constant_text(&self, t: &Type, c: &Constant, in_function: bool) -> String {
        let name = self.type_name(t);
        if t.is_array() || t.is_struct() {
            if c.items.is_empty() {
                return format!("{name}()");
            }
            let one = Type { array: 0, ..*t };
            let items = c.items.iter().enumerate().map(|(i, item)| {
                let member = || self.structs.get(t.def as usize).and_then(|s| s.members.get(i)).map(Param::ty);
                let ty = if t.is_array() { one } else { member().unwrap_or(Type::VOID) };
                self.constant_text(&ty, item, in_function)
            });
            return format!("{name}({})", items.collect::<Vec<_>>().join(", "));
        }
        let n = t.components();
        let v = &c.v[..n.clamp(1, 16)];
        let one = |bits: &u32| literal(t.base, *bits, in_function);
        if n <= 1 {
            return one(&v[0]);
        }
        if !is_mat(t) && v.iter().all(|b| *b == v[0]) {
            return format!("{name}({})", one(&v[0]));
        }
        format!("{name}({})", v.iter().map(one).collect::<Vec<_>>().join(", "))
    }

    pub fn constant(&mut self, t: &Type, c: &Constant) -> Id {
        if !t.is_array() && !t.is_struct() {
            let text = self.constant_text(t, c, true);
            return self.id(Val::Value { text, literal: true });
        }
        // Arrays go into a variable, once: they are indexed at run time.
        let text = self.constant_text(t, c, false);
        if let Some(id) = self.constants.get(&text) {
            return *id;
        }
        let id = self.id(Val::None);
        let _ = writeln!(self.globals, "var<private> c{id}: {} = {text};", self.type_name(t));
        self.vals[id as usize] = Val::Var { place: format!("c{id}"), atomic: false };
        self.constants.insert(text, id);
        self.constant_ids.insert(id);
        id
    }

    /// The constant one (or any small number) in a type.
    pub fn number(&mut self, t: &Type, n: u32) -> Id {
        let mut c = Constant::default();
        let bits = if t.is_floating() { (n as f32).to_bits() } else { n };
        c.v[..t.components().min(16)].fill(bits);
        self.constant(t, &c)
    }

    // --------------------------------------------------------- declarations

    pub fn define_struct(&mut self, name: &str, members: Vec<Param>) -> (Id, u32) {
        let id = self.id(Val::None);
        let wgsl = format!("S{id}_{name}");
        let _ = writeln!(self.struct_text, "struct {wgsl} {{");
        for m in &members {
            let _ = writeln!(self.struct_text, "m_{}: {},", m.name, self.type_name(&m.ty()));
        }
        // (WGSL has no empty structs)
        if members.is_empty() {
            self.struct_text.push_str("d: f32,\n");
        }
        self.struct_text.push_str("}\n");
        self.structs.push(Struct { wgsl, members });
        (id, self.structs.len() as u32 - 1)
    }

    pub fn define_texture(&mut self, t: Texture) -> Id {
        self.effect.textures.push(t);
        self.id(Val::Texture(self.effect.textures.len() - 1))
    }

    pub fn texture_mut(&mut self, id: Id) -> Option<&mut Texture> {
        match self.val(id) {
            Val::Texture(i) => {
                let i = *i;
                self.effect.textures.get_mut(i)
            }
            _ => None,
        }
    }

    pub fn define_sampler(&mut self, mut s: Sampler, state: SamplerState) -> Id {
        let (Some(dim), Some(elem)) = (s.ty.dim(), s.ty.elem()) else { return 0 };
        let view = View { texture: s.texture.clone(), srgb: s.srgb, elem, dim };
        let views = &mut self.effect.views;
        s.view = views.iter().position(|v| *v == view).unwrap_or_else(|| {
            views.push(view);
            views.len() - 1
        });
        let states = &mut self.effect.states;
        s.state = states.iter().position(|v| *v == state).unwrap_or_else(|| {
            states.push(state);
            states.len() - 1
        });
        let val = Val::Sampler {
            texture: format!("t{}", s.view),
            sampler: format!("s{}", s.state),
            bias: if s.lod_bias == 0.0 { String::new() } else { literal(Base::Float, s.lod_bias.to_bits(), false) },
        };
        self.effect.samplers.push(s);
        let id = self.id(val);
        self.sampler_index.insert(id, self.effect.samplers.len() - 1);
        id
    }

    pub fn define_storage(&mut self, s: Storage) -> Id {
        self.effect.storages.push(s);
        self.id(Val::Storage(self.effect.storages.len() - 1))
    }

    /// Lays a uniform out as std140 does. False when there is no room.
    pub fn define_uniform(&mut self, mut u: Uniform) -> Option<Id> {
        let t = u.ty;
        let n = t.components() as u32;
        let mut align = if n == 3 { 16 } else { n * 4 };
        u.size = n * 4;
        if is_mat(&t) {
            align = 16;
            u.size = u32::from(t.rows) * 16;
        }
        if t.is_array() {
            align = 16;
            u.size = u.size.next_multiple_of(16).checked_mul(t.array)?;
        }
        u.offset = self.effect.uniform_size.next_multiple_of(align.max(4));
        let end = u.offset.checked_add(u.size).filter(|e| *e <= MAX_UNIFORM_BYTES)?;
        self.effect.uniform_size = end;
        self.effect.uniforms.push(u);
        Some(self.id(Val::Uniform(self.effect.uniforms.len() - 1)))
    }

    /// `init`: a constant for a global; for a local any value.
    pub fn define_variable(&mut self, t: &Type, name: &str, global: bool, init: Option<&Expr>) -> Id {
        if global {
            let id = self.id(Val::None);
            let place = format!("g{id}_{name}");
            let shared = t.has(q::GROUPSHARED);
            let atomic = shared && t.is_integral() && self.atomics.contains(name);
            let mut ty = self.type_name(t);
            if atomic {
                ty = format!("atomic<{}>", scalar_name(t.base));
                if t.is_array() {
                    ty = format!("array<{ty}, {}>", t.array);
                }
                if t.components() != 1 {
                    self.unsupported = Some("atomics on vectors".into());
                }
            }
            if shared {
                let _ = writeln!(self.globals, "var<workgroup> {place}: {ty};");
            } else {
                let zero = Constant::default();
                let value = self.constant_text(t, init.map_or(&zero, |e| &e.constant), false);
                let _ = writeln!(self.globals, "var<private> {place}: {ty} = {value};");
            }
            self.vals[id as usize] = Val::Var { place, atomic };
            return id;
        }
        let value = init.map(|e| self.load(e, false));
        if let Some(v) = value.filter(|v| t.has(q::CONST) && self.constant_ids.contains(v)) {
            return v;
        }
        let id = self.id(Val::None);
        let place = format!("l{id}_{name}");
        let ty = self.type_name(t);
        let text = match value {
            Some(v) => format!("var {place}: {ty} = {};", self.text(v)),
            None => format!("var {place}: {ty};"),
        };
        self.line(&text);
        self.vals[id as usize] = Val::Var { place, atomic: false };
        id
    }

    /// Registers a function; gives its index. Parameters get their ids.
    pub fn define_function(&mut self, mut f: Function, mut params: Vec<Param>) -> (Id, usize) {
        let id = self.id(Val::None);
        f.wgsl = format!("f{id}_{}", f.name);
        let mut head = Vec::new();
        let mut prologue = String::new();
        for p in &mut params {
            let t = p.ty();
            p.id = self.id(Val::None);
            let (id, name) = (p.id, &p.name);
            let val = if let Base::Sampler(dim, elem) = t.base {
                head.push(format!("t{id}_{name}: {}, s{id}_{name}: sampler, b{id}: f32", texture_type(dim, elem)));
                Val::Sampler {
                    texture: format!("t{id}_{name}"),
                    sampler: format!("s{id}_{name}"),
                    bias: format!("b{id}"),
                }
            } else if t.is_object() {
                self.unsupported = Some(format!("'{name}': a {} as a function parameter", t.base.name()));
                Val::None
            } else if t.has(q::OUT) {
                head.push(format!("p{id}_{name}: ptr<function, {}>", self.type_name(&t)));
                Val::Var { place: format!("(*p{id}_{name})"), atomic: false }
            } else {
                // (WGSL parameters can't be assigned to)
                let ty = self.type_name(&t);
                head.push(format!("a{id}: {ty}"));
                let _ = writeln!(prologue, "var l{id}_{name}: {ty} = a{id};");
                Val::Var { place: format!("l{id}_{name}"), atomic: false }
            };
            self.vals[id as usize] = val;
        }
        let ret = f.ret();
        let arrow = if ret.base == Base::Void { String::new() } else { format!(" -> {}", self.type_name(&ret)) };
        f.header = format!("fn {}({}){arrow} {{\n{prologue}", f.wgsl, head.join(", "));
        self.functions.push(f);
        self.params.push(params);
        (id, self.functions.len() - 1)
    }

    pub fn enter_function(&mut self, index: usize) {
        self.function = Some(index);
        self.weight = 0;
    }

    pub fn leave_function(&mut self) {
        let body = self.blocks.remove(&self.last_block).unwrap_or_default();
        if let Some(f) = self.function.take().and_then(|i| self.functions.get_mut(i)) {
            f.body = body;
            f.weight = self.weight;
        }
        self.blocks.clear();
        self.block = 0;
    }

    pub fn current_function(&self) -> Option<usize> {
        self.function
    }

    pub fn use_sampler(&mut self, id: Id) {
        if let (Some(f), Some(&index)) = (self.function, self.sampler_index.get(&id)) {
            self.functions[f].samplers.insert(index);
        }
    }

    /// Whether a sampler gives the same at any level of detail.
    fn has_one_look(&self, id: Id) -> bool {
        let Some(sampler) = self.sampler_index.get(&id).map(|i| &self.effect.samplers[*i]) else { return false };
        let state = &self.effect.states[sampler.state];
        let levels = self.effect.texture(&sampler.texture).map_or(0, |t| t.levels);
        levels == 1 && state.min_linear == state.mag_linear && !state.anisotropic
    }

    pub fn use_storage(&mut self, id: Id) {
        if let (Some(f), Val::Storage(i)) = (self.function, self.val(id)) {
            let i = *i;
            self.functions[f].storages.insert(i);
        }
    }

    /// Whether a function (or one it calls) uses a storage object.
    pub fn has_storage(&self, function: usize) -> bool {
        let mut used = BTreeSet::new();
        self.reach(function, &mut used);
        used.iter().any(|f| !self.functions[*f].storages.is_empty())
    }

    /// The textures a function reads: unique name and name.
    pub fn sampled_textures(&self, function: usize) -> Vec<(String, String)> {
        let mut used = BTreeSet::new();
        self.reach(function, &mut used);
        let samplers: BTreeSet<usize> = used.iter().flat_map(|f| &self.functions[*f].samplers).copied().collect();
        let name = |t: &str| self.effect.texture(t).map_or(String::new(), |t| t.name.clone());
        samplers.iter().map(|s| &self.effect.samplers[*s].texture).map(|t| (t.clone(), name(t))).collect()
    }

    // ----------------------------------------------------------- load, store

    /// `place` followed by the steps of `chain` that lead to a part of it;
    /// how many those were.
    fn walk(&self, mut place: String, chain: &[Op]) -> (String, usize) {
        for (i, op) in chain.iter().enumerate() {
            if !self.step(&mut place, op) {
                return (place, i);
            }
        }
        (place, chain.len())
    }

    fn step(&self, place: &mut String, op: &Op) -> bool {
        let one_row = op.from.is_matrix() && op.from.rows == 1 && !op.from.is_array();
        match op.kind {
            OpKind::Member => {
                let member = self.structs.get(op.from.def as usize).and_then(|s| s.members.get(op.index as usize));
                let _ = write!(place, ".m_{}", member.map_or("", |m| &m.name));
            }
            // (its row is the vector itself)
            OpKind::DynamicIndex | OpKind::ConstantIndex if one_row => {}
            OpKind::DynamicIndex => {
                let _ = write!(place, "[{}]", self.text(op.index));
            }
            OpKind::ConstantIndex if op.from.is_vector() && !op.from.is_array() => {
                let _ = write!(place, ".{}", XYZW[op.index as usize & 3]);
            }
            OpKind::ConstantIndex => {
                let _ = write!(place, "[{}]", op.index);
            }
            _ => return false,
        }
        true
    }

    /// The value of an expression; `fresh`: as it is now, whatever changes
    /// later.
    pub fn load(&mut self, e: &Expr, fresh: bool) -> Id {
        if e.is_constant {
            return self.constant(&e.ty, &e.constant);
        }
        let (mut text, done) = match self.val(e.base) {
            Val::Uniform(i) if e.is_lvalue => self.uniform_text(*i, &e.chain),
            Val::Var { place, atomic } if e.is_lvalue => {
                let atomic = *atomic;
                let (place, n) = self.walk(place.clone(), &e.chain);
                (if atomic { format!("atomicLoad(&{place})") } else { place }, n)
            }
            Val::Value { .. } | Val::Var { .. } if !e.chain.is_empty() || fresh => (self.text(e.base), 0),
            _ => return e.base,
        };
        for op in &e.chain[done..] {
            text = self.apply(text, op);
        }
        self.value(text)
    }

    /// One step on a value.
    fn apply(&mut self, mut text: String, op: &Op) -> String {
        match op.kind {
            OpKind::Cast => self.cast(&text, &op.from, &op.to),
            OpKind::Swizzle if op.from.components() == 1 => {
                format!("{}({text})", vec_name(scalar_name(op.from.base), op.to.components()))
            }
            OpKind::Swizzle => {
                text.push('.');
                text.extend(op.swizzle.iter().filter(|c| **c >= 0).map(|c| XYZW[*c as usize & 3]));
                text
            }
            OpKind::MatrixSwizzle => {
                let one = |m: &str, c: i8| {
                    let (row, col) = (c / 4, XYZW[c as usize % 4]);
                    if op.from.rows == 1 { format!("{m}.{col}") } else { format!("{m}[{row}].{col}") }
                };
                if op.swizzle[1] < 0 {
                    return one(&text, op.swizzle[0]);
                }
                let m = self.bind(&text);
                let parts: Vec<_> = op.swizzle.iter().filter(|c| **c >= 0).map(|c| one(&m, *c)).collect();
                format!("{}({})", self.type_name(&op.to), parts.join(", "))
            }
            OpKind::DynamicIndex if op.from.is_array() || is_mat(&op.from) => {
                // (only variables can be indexed at run time)
                let name = format!("_{}", self.id(Val::None));
                self.line(&format!("var {name} = {text};"));
                format!("{name}[{}]", self.text(op.index))
            }
            _ => {
                self.step(&mut text, op);
                text
            }
        }
    }

    fn cast(&mut self, text: &str, from: &Type, to: &Type) -> String {
        if from == to {
            return text.to_owned();
        }
        let name = self.type_name(to);
        if is_mat(to) {
            let (rows, cols) = (usize::from(to.rows), usize::from(to.cols));
            if is_mat(from) {
                if (from.rows, from.cols) == (to.rows, to.cols) {
                    return text.to_owned();
                }
                let m = self.bind(text);
                let columns: Vec<_> = (0..rows).map(|r| format!("{m}[{r}].{}", swizzle(0, cols))).collect();
                return format!("{name}({})", columns.join(", "));
            }
            let v = self.bind(&format!("{}({text})", vec_name("f32", from.components())));
            let parts: Vec<_> = if from.components() == 1 {
                vec![v; rows * cols]
            } else {
                (0..rows).map(|r| format!("{v}.{}", swizzle(r * cols, cols))).collect()
            };
            return format!("{name}({})", parts.join(", "));
        }
        if is_mat(from) || !from.is_numeric() || !to.is_numeric() {
            return text.to_owned();
        }
        let (have, want) = (from.components(), to.components());
        let (source, target) = (scalar_name(from.base), scalar_name(to.base));
        let mut text = text.to_owned();
        if have > want {
            let _ = write!(text, ".{}", swizzle(0, want));
        }
        if source != target {
            text = format!("{}({text})", vec_name(target, have.min(want)));
        }
        if have < want {
            text = format!("{name}({text})");
        }
        text
    }

    /// A uniform, or the element its first index names; steps used up.
    fn uniform_text(&self, index: usize, chain: &[Op]) -> (String, usize) {
        let u = &self.effect.uniforms[index];
        let slot = u.offset / 16;
        if !u.ty.is_array() {
            return (self.uniform_element(&format!("{slot}u"), u.offset as usize / 4 % 4, &u.ty), 0);
        }
        let element = Type { array: 0, ..u.ty };
        let stride = if is_mat(&element) { u32::from(element.rows) } else { 1 };
        match chain.first() {
            Some(op) if op.kind == OpKind::ConstantIndex => {
                (self.uniform_element(&format!("{}u", slot + op.index * stride), 0, &element), 1)
            }
            Some(op) if op.kind == OpKind::DynamicIndex => {
                let at = format!("{slot}u + u32({}) * {stride}u", self.text(op.index));
                (self.uniform_element(&at, 0, &element), 1)
            }
            _ => {
                let all = (0..u.ty.array).map(|i| self.uniform_element(&format!("{}u", slot + i * stride), 0, &element));
                (format!("{}({})", self.type_name(&u.ty), all.collect::<Vec<_>>().join(", ")), 0)
            }
        }
    }

    fn uniform_element(&self, slot: &str, component: usize, t: &Type) -> String {
        if is_mat(t) {
            let row = |r| format!("bitcast<{}>(_u[{slot} + {r}u].{})", vec_name("f32", t.cols.into()), swizzle(0, t.cols.into()));
            let rows: Vec<_> = (0..t.rows).map(row).collect();
            return format!("{}({})", self.type_name(t), rows.join(", "));
        }
        let n = t.components();
        let raw = format!("_u[{slot}].{}", swizzle(component, n));
        match scalar_name(t.base) {
            "u32" => raw,
            "bool" => format!("({raw} != {}(0u))", vec_name("u32", n)),
            s => format!("bitcast<{}>({raw})", vec_name(s, n)),
        }
    }

    pub fn store(&mut self, e: &Expr, value: Id) {
        *self.stores.entry(e.base).or_default() += 1;
        let Val::Var { place, atomic } = self.val(e.base).clone() else { return };
        let (place, done) = self.walk(place, &e.chain);
        let text = self.text(value);
        if atomic {
            return self.line(&format!("atomicStore(&{place}, {text});"));
        }
        let Some(op) = e.chain.get(done) else {
            return self.line(&format!("{place} = {text};"));
        };
        let target = |c: i8| {
            let col = XYZW[c as usize % 4];
            if op.kind == OpKind::MatrixSwizzle && op.from.rows > 1 {
                format!("{place}[{}].{col}", c / 4)
            } else if op.from.components() == 1 {
                place.clone()
            } else {
                format!("{place}.{col}")
            }
        };
        let parts: Vec<i8> = op.swizzle.iter().copied().filter(|c| *c >= 0).collect();
        if let Some(index) = e.chain.get(done + 1) {
            // v.yx[i] = value: the one component the index picks.
            let index = self.text(index.index);
            let lines: Vec<_> = parts.iter().enumerate().map(|(i, c)| (target(*c), i)).collect();
            for (to, i) in lines {
                self.line(&format!("if (u32({index}) == {i}u) {{ {to} = {text}; }}"));
            }
            return;
        }
        if let [c] = parts[..] {
            return self.line(&format!("{} = {text};", target(c)));
        }
        let lines: Vec<_> = parts.iter().enumerate().map(|(i, c)| (target(*c), i)).collect();
        let v = self.bind(&text);
        for (to, i) in lines {
            self.line(&format!("{to} = {v}.{};", XYZW[i]));
        }
    }

    /// A part of a variable, for an intrinsic to work on in place.
    pub fn access(&mut self, e: &Expr) -> Id {
        *self.stores.entry(e.base).or_default() += 1;
        match self.val(e.base).clone() {
            Val::Var { place, atomic } => {
                let (place, _) = self.walk(place, &e.chain);
                self.id(Val::Var { place, atomic })
            }
            _ => e.base,
        }
    }

    // ------------------------------------------------------------ operators

    pub fn unary(&mut self, op: Tok, t: &Type, v: Id) -> Id {
        let name = self.type_name(t);
        let v = self.text(v);
        self.value(match op {
            Tok::Ch(b'-') if t.is_unsigned() => format!("{name}(0u) - {v}"),
            Tok::Ch(b'-') => format!("-({v})"),
            Tok::Ch(b'~') if t.is_boolean() => format!("{name}(true)"),
            Tok::Ch(b'~') => format!("~({v})"),
            _ => format!("!({v})"),
        })
    }

    /// `ty`: of the operands, both the same.
    pub fn binary(&mut self, op: Tok, ty: &Type, l: Id, r: Id) -> Id {
        let (a, b) = (if self.is_literal(r) { self.runtime(l) } else { self.text(l) }, self.text(r));
        let sign = match op {
            Tok::Ch(b'+') | Tok::PlusPlus | Tok::PlusEq => "+",
            Tok::Ch(b'-') | Tok::MinusMinus | Tok::MinusEq => "-",
            Tok::Ch(b'*') | Tok::StarEq => "*",
            Tok::Ch(b'/') | Tok::SlashEq => "/",
            Tok::Ch(b'%') | Tok::PercentEq => "%",
            Tok::Ch(b'^') | Tok::CaretEq => "^",
            Tok::Ch(b'|') | Tok::PipeEq | Tok::PipePipe => "|",
            Tok::Ch(b'&') | Tok::AndEq | Tok::AndAnd => "&",
            Tok::Shl | Tok::ShlEq => "<<",
            Tok::Shr | Tok::ShrEq => ">>",
            Tok::Ch(b'<') => "<",
            Tok::LessEq => "<=",
            Tok::Ch(b'>') => ">",
            Tok::GreaterEq => ">=",
            Tok::EqEq => "==",
            _ => "!=",
        };
        let n = ty.components();
        if is_mat(ty) && matches!(sign, "*" | "/" | "%") {
            // (component by component, not a matrix product)
            let (a, b) = (self.bind(&a), self.bind(&b));
            let rows: Vec<_> = (0..ty.rows).map(|r| format!("{a}[{r}] {sign} {b}[{r}]")).collect();
            return self.value(format!("{}({})", self.type_name(ty), rows.join(", ")));
        }
        if matches!(sign, "<<" | ">>") {
            // Only the low five bits count, as in HLSL.
            let u = vec_name("u32", n);
            return self.value(format!("{a} {sign} ({u}({b}) & {u}(31u))"));
        }
        if ty.is_boolean() && matches!(sign, "<" | "<=" | ">" | ">=") {
            let u = vec_name("u32", n);
            return self.value(format!("{u}({a}) {sign} {u}({b})"));
        }
        self.value(format!("{a} {sign} {b}"))
    }

    pub fn ternary(&mut self, t: &Type, condition: Id, yes: Id, no: Id) -> Id {
        let (c, yes, no) = (self.text(condition), self.text(yes), self.text(no));
        if is_mat(t) {
            let (yes, no) = (self.bind(&yes), self.bind(&no));
            let rows: Vec<_> = (0..t.rows).map(|r| format!("select({no}[{r}], {yes}[{r}], {c})")).collect();
            return self.value(format!("{}({})", self.type_name(t), rows.join(", ")));
        }
        self.value(format!("select({no}, {yes}, {c})"))
    }

    pub fn construct(&mut self, t: &Type, args: &[Id]) -> Id {
        let args: Vec<_> = args.iter().map(|a| self.text(*a)).collect();
        self.value(format!("{}({})", self.type_name(t), args.join(", ")))
    }

    pub fn call(&mut self, index: usize, args: &[Expr]) -> Id {
        let mut list = Vec::new();
        for (a, p) in args.iter().zip(&self.params[index]) {
            let t = p.ty();
            list.push(match self.val(a.base) {
                Val::Sampler { texture, sampler, bias } => {
                    let bias = if bias.is_empty() { "0.0f" } else { bias };
                    format!("{texture}, {sampler}, {bias}")
                }
                Val::Var { place, .. } if t.has(q::OUT) => match place.strip_prefix("(*") {
                    Some(pointer) => pointer.trim_end_matches(')').to_owned(),
                    None => format!("&{place}"),
                },
                _ => self.text(a.base),
            });
        }
        let callee = &self.functions[index];
        self.weight = self.weight.saturating_add(callee.weight.saturating_add(1));
        let call = format!("{}({})", callee.wgsl, list.join(", "));
        let is_void = callee.ret().base == Base::Void;
        if let Some(f) = self.function {
            self.functions[f].calls.insert(index);
        }
        if is_void {
            self.line(&format!("{call};"));
            return self.id(Val::None);
        }
        self.value(call)
    }

    // ----------------------------------------------------------- intrinsics

    /// Makes sure a helper function exists; gives its name.
    fn helper(&mut self, name: &str, head: &str, pixel: &str, other: &str) -> String {
        if !self.helpers.contains_key(name) {
            let text = |body: &str| format!("fn {name}{head} {{ {body} }}\n");
            self.helpers.insert(name.to_owned(), (text(pixel), text(other)));
        }
        name.to_owned()
    }

    pub fn intrinsic(&mut self, code: &str, ret: &Type, args: &[Expr]) -> Id {
        if code.starts_with("tex") {
            return self.texture_intrinsic(code, ret, args);
        }
        if code.starts_with("atomic") {
            return self.atomic_intrinsic(code, args);
        }
        let mut a: Vec<String> = args.iter().map(|e| self.text(e.base)).collect();
        if args.iter().all(|e| self.is_literal(e.base)) {
            if let Some(first) = args.first() {
                a[0] = self.runtime(first.base);
            }
        }
        let n = args.first().map_or(1, |e| e.ty.components());
        let t = self.type_name(ret);
        let u = vec_name("u32", n);
        let (name, _) = code.split_once('.').unwrap_or((code, ""));
        let same = |f: &str| format!("{f}({})", a.join(", "));
        let each = |f: &dyn Fn(String) -> String| {
            if n == 1 {
                return f(a[0].clone());
            }
            let parts: Vec<_> = (0..n).map(|i| f(format!("{}.{}", a[0], XYZW[i]))).collect();
            format!("{t}({})", parts.join(", "))
        };
        let text = match name {
            "abs" | "asin" | "acos" | "atan" | "atan2" | "sin" | "sinh" | "cos" | "cosh" | "tan" | "tanh" | "ceil"
            | "floor" | "saturate" | "exp" | "exp2" | "log" | "log2" | "sign" | "sqrt" | "step" | "smoothstep"
            | "trunc" | "round" | "min" | "max" | "degrees" | "radians" | "cross" | "length" | "distance"
            | "normalize" | "transpose" | "determinant" | "reflect" | "refract" => same(name),
            "all" | "any" if n == 1 => a[0].clone(),
            "all" | "any" => same(name),
            "sincos" => {
                self.line(&format!("{} = sin({});", a[1], a[0]));
                self.line(&format!("{} = cos({});", a[2], a[0]));
                return self.id(Val::None);
            }
            "asint" | "asuint" | "asfloat" => format!("bitcast<{t}>({})", a[0]),
            "f16tof32" => each(&|x| format!("unpack2x16float({x}).x")),
            "f32tof16" => each(&|x| format!("pack2x16float(vec2<f32>({x}, 0.0f))")),
            "firstbitlow" => same("firstTrailingBit"),
            "firstbithigh" => same("firstLeadingBit"),
            "countbits" => same("countOneBits"),
            "reversebits" => same("reverseBits"),
            // (also with the limits the wrong way round)
            "clamp" => format!("min(max({}, {}), {})", a[0], a[1], a[2]),
            "mad" => format!("{} * {} + {}", a[0], a[1], a[2]),
            "rcp" => format!("{t}(1.0f) / {}", a[0]),
            "pow" => match power(&args[1]) {
                Some(p) => {
                    let base = self.bind(&a[0]);
                    let product = self.power_text(&base, p.unsigned_abs());
                    if p < 0 { format!("{t}(1.0f) / {product}") } else { product }
                }
                None => same("pow"),
            },
            "log10" => format!("log2({}) * {t}(0.30102999566f)", a[0]),
            "rsqrt" => same("inverseSqrt"),
            "lerp" => same("mix"),
            "frac" => same("fract"),
            "ldexp" => format!("{} * exp2({t}({}))", a[0], a[1]),
            "modf" => {
                self.line(&format!("{} = trunc({});", a[1], a[0]));
                format!("{} - trunc({})", a[0], a[0])
            }
            "frexp" => {
                let r = self.bind(&format!("frexp({})", a[0]));
                self.line(&format!("{} = {r}.exp;", a[1]));
                format!("{r}.fract")
            }
            "ddx" | "ddx_coarse" | "ddx_fine" | "ddy" | "ddy_coarse" | "ddy_fine" | "fwidth" => {
                let f = match name {
                    "ddx" => "dpdx",
                    "ddx_coarse" => "dpdxCoarse",
                    "ddx_fine" => "dpdxFine",
                    "ddy" => "dpdy",
                    "ddy_coarse" => "dpdyCoarse",
                    "ddy_fine" => "dpdyFine",
                    _ => "fwidth",
                };
                let h = self.helper(
                    &format!("_{f}{n}"),
                    &format!("(v: {t}) -> {t}"),
                    &format!("return {f}(v);"),
                    &format!("return {t}();"),
                );
                format!("{h}({})", a[0])
            }
            "dot" if n == 1 => format!("{} * {}", a[0], a[1]),
            "dot" => same("dot"),
            "faceforward" if n == 1 => format!("select(-({0}), {0}, {1} * {2} < 0.0f)", a[0], a[1], a[2]),
            "faceforward" => same("faceForward"),
            // Rows are columns here, so products go the other way round.
            "mul" if matches!(code, "mul.4" | "mul.5" | "mul.6") => format!("{} * {}", a[1], a[0]),
            "mul" => format!("{} * {}", a[0], a[1]),
            "isnan" => format!("(bitcast<{u}>({}) & {u}(0x7fffffffu)) > {u}(0x7f800000u)", a[0]),
            "isinf" => format!("(bitcast<{u}>({}) & {u}(0x7fffffffu)) == {u}(0x7f800000u)", a[0]),
            "isfinite" => format!("(bitcast<{u}>({}) & {u}(0x7f800000u)) != {u}(0x7f800000u)", a[0]),
            "barrier" | "groupMemoryBarrier" | "memoryBarrier" => {
                if name != "memoryBarrier" {
                    self.line("workgroupBarrier();");
                }
                if name != "groupMemoryBarrier" {
                    self.line("storageBarrier();");
                }
                return self.id(Val::None);
            }
            _ => {
                self.unsupported = Some(format!("the '{name}' intrinsic"));
                return self.id(Val::None);
            }
        };
        self.value(text)
    }

    /// `base` to a whole power, by squaring.
    fn power_text(&mut self, base: &str, mut p: u32) -> String {
        let mut square = base.to_owned();
        let mut result: Option<String> = None;
        while p > 0 {
            if p & 1 == 1 {
                result = Some(match result {
                    Some(r) => self.bind(&format!("{r} * {square}")),
                    None => square.clone(),
                });
            }
            if p > 1 {
                square = self.bind(&format!("{square} * {square}"));
            }
            p >>= 1;
        }
        result.unwrap_or(square)
    }

    fn atomic_intrinsic(&mut self, code: &str, args: &[Expr]) -> Id {
        let Val::Var { place, atomic: true } = self.val(args[0].base).clone() else {
            let what = if code.ends_with(".0") || (code.ends_with(".1") && args.len() < 3) {
                "atomics on anything but groupshared variables"
            } else {
                "atomics on storage textures"
            };
            self.unsupported = Some(what.into());
            return self.id(Val::None);
        };
        let rest: Vec<_> = args[1..].iter().map(|e| self.text(e.base)).collect();
        let name = code.split('.').next().unwrap_or_default();
        self.value(match name {
            "atomicCompareExchange" => {
                format!("atomicCompareExchangeWeak(&{place}, {}).old_value", rest.join(", "))
            }
            _ => format!("{name}(&{place}, {})", rest.join(", ")),
        })
    }

    fn texture_intrinsic(&mut self, code: &str, ret: &Type, args: &[Expr]) -> Id {
        let object = &args[0];
        let (dim, elem) = match object.ty.base {
            Base::Sampler(d, e) | Base::Storage(d, e) => (d, e),
            _ => (Dim::D2, Elem::Float),
        };
        let a: Vec<String> = args.iter().map(|e| self.text(e.base)).collect();
        let (name, variant) = code.split_once('.').unwrap_or((code, ""));
        let kind = name.get(5..).unwrap_or_default();
        // Coordinates of a 1D texture get a second one.
        let flat = dim == Dim::D1;
        let texel = |v: &str| if flat { format!("vec2<i32>({v}, 0i)") } else { v.to_owned() };
        let part = if ret.components() == 1 { ".x" } else { "" };
        let texels = vec_name(elem_name(elem), 4);

        if let Val::Storage(index) = *self.val(object.base) {
            let place = format!("st{index}");
            match kind {
                "fetch" => {
                    self.effect.storages[index].reads = true;
                    return self.value(format!("textureLoad({place}, {}){part}", texel(&a[1])));
                }
                "store" => {
                    let value = if args[2].ty.components() == 1 { format!("{texels}({})", a[2]) } else { a[2].clone() };
                    self.line(&format!("textureStore({place}, {}, {value});", texel(&a[1])));
                    return self.id(Val::None);
                }
                _ => {
                    let x = if flat { ".x" } else { "" };
                    return self.value(format!("{}(textureDimensions({place}){x})", self.type_name(ret)));
                }
            }
        }
        let Val::Sampler { texture: t, sampler: s, bias } = self.val(object.base).clone() else {
            return self.id(Val::None);
        };
        let place = if flat { ("vec2<f32>(", ", 0.5f)") } else { ("", "") };
        let slope = if flat { ("vec2<f32>(", ", 0.0f)") } else { ("", "") };
        let coords = match dim {
            Dim::D3 => "xyz",
            Dim::D2 => "xy",
            Dim::D1 => "x",
        };
        let size = if dim == Dim::D3 { 3 } else { 2 };
        let (uv_type, ts) = (vec_name("f32", size), texture_type(dim, elem));

        match kind {
            "fetch" => {
                let lod = if variant == "1" { a[2].as_str() } else { "0i" };
                return self.value(format!("textureLoad({t}, {}, {lod}){part}", texel(&a[1])));
            }
            "size" => {
                let lod = if variant == "1" { a[1].as_str() } else { "0i" };
                let x = if flat { ".x" } else { "" };
                return self.value(format!("{}(textureDimensions({t}, {lod}){x})", self.type_name(ret)));
            }
            _ => {}
        }
        // Where to read, and at which level (tex2Dlod has both in one).
        let lod = kind == "lod";
        let position = if lod { self.runtime(args[1].base) } else { a[1].clone() };
        let (mut uv, level) = if lod {
            (format!("{}{position}.{coords}{}", place.0, place.1), format!("{position}.w"))
        } else {
            (format!("{}{position}{}", place.0, place.1), String::new())
        };
        let mut constant_offset = String::new();
        let offset_at = match (kind, variant) {
            ("" | "lod", "1") => Some(2),
            ("grad", "1") => Some(4),
            (k, "1") if k.starts_with("gather") => Some(2),
            _ => None,
        };
        if let Some(i) = offset_at {
            let o = &args[i];
            let n = o.ty.components();
            let small = |v: &u32| (-8..8).contains(&(*v as i32));
            if o.is_constant && elem == Elem::Float && o.constant.v[..n].iter().all(small) {
                let v: Vec<_> = (0..size).map(|k| if k < n { o.constant.i(k) } else { 0 }).collect();
                let v: Vec<_> = v.iter().map(|v| literal(Base::Int, *v as u32, false)).collect();
                constant_offset = format!(", vec{size}<i32>({})", v.join(", "));
            } else {
                // (WGSL takes constants only: moved by whole texels instead)
                let by = match (n, size) {
                    (1, _) => format!("vec2<f32>(f32({}), 0.0f)", a[i]),
                    (2, 3) => format!("vec3<f32>(vec2<f32>({}), 0.0f)", a[i]),
                    _ => format!("{uv_type}({})", a[i]),
                };
                uv = format!("{uv} + {by} / {uv_type}(textureDimensions({t}, 0i))");
            }
        }
        if elem != Elem::Float {
            // Integers can't be filtered: the texel the place is in.
            let head = format!("(t: {ts}, uv: {uv_type}, l: f32) -> {texels}");
            let body = format!(
                "let l0 = i32(l); let d = vec{size}<i32>(textureDimensions(t, l0)); \
                 return textureLoad(t, clamp(vec{size}<i32>(floor(uv * {uv_type}(d))), vec{size}<i32>(0i), d - vec{size}<i32>(1i)), l0);"
            );
            let h = self.helper(&format!("_texel{size}{}", elem_name(elem)), &head, &body, &body);
            let level = if lod { level } else { "0.0f".into() };
            return self.value(format!("{h}({t}, {uv}, {level}){part}"));
        }
        if let Some(channel) = kind.strip_prefix("gather") {
            let channel = match channel {
                "R" => 0,
                "G" => 1,
                "B" => 2,
                "A" => 3,
                // Older effects give the channel as a last argument.
                _ => {
                    let last = &args[args.len() - 1];
                    if !last.is_constant || last.constant.v[0] > 3 {
                        self.unsupported = Some("gathering a channel that isn't a constant".into());
                    }
                    last.constant.v[0].min(3)
                }
            };
            if variant == "2" {
                // Four offsets: from each gather the texel at its corner.
                let mut parts = Vec::new();
                for o in &a[2..6] {
                    let at = format!("{uv} + vec2<f32>({o}) / vec2<f32>(textureDimensions({t}, 0i))");
                    parts.push(self.bind(&format!("textureGather({channel}, {t}, {s}, {at})")) + ".w");
                }
                return self.value(format!("vec4<f32>({})", parts.join(", ")));
            }
            return self.value(format!("textureGather({channel}, {t}, {s}, {uv}{constant_offset})"));
        }
        let text = match kind {
            "lod" => format!("textureSampleLevel({t}, {s}, {uv}, {level}{constant_offset})"),
            "grad" => {
                let g = |i: usize| format!("{}{}{}", slope.0, a[i], slope.1);
                format!("textureSampleGrad({t}, {s}, {uv}, {}, {}{constant_offset})", g(2), g(3))
            }
            // One level, read the same way near and far: the slope of the
            // coordinates changes nothing. Microsoft's older HLSL compiler
            // refuses slopes in loops it can't unroll.
            _ if self.has_one_look(object.base) => format!("textureSampleLevel({t}, {s}, {uv}, 0.0f{constant_offset})"),
            _ => {
                // The level comes from the neighbouring pixels; there are
                // none but in pixel shaders.
                let tag: String = constant_offset.chars().filter(|c| c.is_ascii_digit() || *c == '-').collect();
                let tag = tag.replace('-', "m");
                let off = &constant_offset;
                if bias.is_empty() {
                    let h = self.helper(
                        &format!("_tex{size}o{tag}"),
                        &format!("(t: {ts}, s: sampler, uv: {uv_type}) -> vec4<f32>"),
                        &format!("return textureSample(t, s, uv{off});"),
                        &format!("return textureSampleLevel(t, s, uv, 0.0f{off});"),
                    );
                    format!("{h}({t}, {s}, {uv})")
                } else {
                    let h = self.helper(
                        &format!("_tex{size}b{tag}"),
                        &format!("(t: {ts}, s: sampler, uv: {uv_type}, b: f32) -> vec4<f32>"),
                        &format!("return textureSampleBias(t, s, uv, b{off});"),
                        &format!("return textureSampleLevel(t, s, uv, b{off});"),
                    );
                    format!("{h}({t}, {s}, {uv}, {bias})")
                }
            }
        };
        self.value(format!("{text}{part}"))
    }

    // --------------------------------------------------------- control flow

    pub fn is_in_block(&self) -> bool {
        self.block != 0
    }

    pub fn create_block(&mut self) -> Id {
        self.id(Val::None)
    }

    pub fn enter_block(&mut self, id: Id) {
        self.block = id;
    }

    /// Ends the current block (or the last one, if it ended already).
    pub fn leave_block(&mut self) -> Id {
        if self.block != 0 {
            self.last_block = self.block;
            self.block = 0;
        }
        self.last_block
    }

    pub fn leave_with(&mut self, jump: &str) -> Id {
        if self.block != 0 {
            self.line(jump);
        }
        self.leave_block()
    }

    pub fn leave_and_return(&mut self, value: Option<Id>) {
        let ret = self.function.map_or(Type::VOID, |f| self.functions[f].ret());
        let text = match value {
            Some(v) => format!("return {};", self.text(v)),
            None if ret.base == Base::Void => "return;".into(),
            // (every path of a WGSL function has to return)
            None => format!("return {}();", self.type_name(&ret)),
        };
        self.leave_with(&text);
    }

    pub fn leave_and_discard(&mut self) {
        self.line("discard;");
        self.leave_and_return(None);
    }

    fn take(&mut self, block: Id) -> String {
        self.blocks.remove(&block).unwrap_or_default()
    }

    pub fn emit_if(&mut self, condition: Id, before: Id, yes: Id, no: Id) {
        let (before, yes, no) = (self.take(before), self.take(yes), self.take(no));
        let condition = self.text(condition);
        let code = self.code();
        code.push_str(&before);
        let _ = write!(code, "if ({condition}) {{\n{yes}}}");
        if !no.is_empty() {
            let _ = write!(code, " else {{\n{no}}}");
        }
        code.push('\n');
    }

    /// `test`: the condition with the block that computes it, before each
    /// step; `until`: the condition the step itself ends with (do-while).
    /// `steps`: how many it takes, when that is known.
    #[allow(clippy::too_many_arguments)]
    pub fn emit_loop(
        &mut self,
        before: Id,
        test: Option<(Option<Id>, Id)>,
        until: Option<Id>,
        body: Id,
        step: Id,
        steps: Option<u64>,
        weight: u64,
    ) {
        let (before, body, step) = (self.take(before), self.take(body), self.take(step));
        let weight = weight.max(1);
        let total = steps.map(|n| n.saturating_mul(weight)).filter(|n| *n <= MAX_ITERATIONS);
        self.weight = self.weight.saturating_add(total.unwrap_or(weight));
        let mut text = before;
        text.push_str("loop {\n");
        if total.is_none() {
            let by = weight.min(MAX_ITERATIONS);
            let _ = writeln!(text, "if (_iterations > {MAX_ITERATIONS}u) {{ break; }}\n_iterations += {by}u;");
        }
        if let Some((condition, block)) = test {
            text.push_str(&self.take(block));
            if let Some(c) = condition {
                let _ = writeln!(text, "if (!({})) {{ break; }}", self.text(c));
            }
        }
        text.push_str(&body);
        let until = until.map(|c| format!("break if !({});\n", self.text(c))).unwrap_or_default();
        if !step.is_empty() || !until.is_empty() {
            let _ = writeln!(text, "continuing {{\n{step}{until}}}");
        }
        text.push_str("}\n");
        self.code().push_str(&text);
    }

    /// `cases`: values (None: default) that share a block.
    pub fn emit_switch(&mut self, selector: Id, before: Id, cases: Vec<(Vec<Option<u32>>, Id)>) {
        let mut text = self.take(before);
        let _ = writeln!(text, "switch ({}) {{", self.text(selector));
        let mut has_default = false;
        for (values, block) in cases {
            let list: Vec<_> = values
                .iter()
                .map(|v| v.map_or("default".to_owned(), |v| literal(Base::Int, v, false)))
                .collect();
            has_default |= values.contains(&None);
            let body = self.take(block);
            if list == ["default"] {
                let _ = writeln!(text, "default: {{\n{body}}}");
            } else {
                let _ = writeln!(text, "case {}: {{\n{body}}}", list.join(", "));
            }
        }
        if !has_default {
            text.push_str("default: {}\n");
        }
        text.push_str("}\n");
        self.code().push_str(&text);
    }

    // --------------------------------------------------------- entry points

    /// Makes the shader stage function that calls `function`.
    pub fn define_entry(&mut self, function: usize, stage: Stage, threads: [i32; 3], name: &str) {
        if self.effect.entry_points.iter().any(|e| e.name == name) {
            return;
        }
        let mut io = Io { stage, inputs: Vec::new(), outputs: BTreeMap::new(), varyings: BTreeMap::new(), targets: 0 };
        let mut before = String::new();
        let mut after = String::new();
        let mut call = Vec::new();
        let params = self.params[function].clone();
        for (i, p) in params.iter().enumerate() {
            let t = p.ty();
            let var = format!("p{i}");
            let _ = writeln!(before, "var {var}: {};", self.type_name(&t));
            if t.has(q::IN) {
                self.varyings(&mut io, &mut before, &var, &t, &p.semantic, true);
            }
            if t.has(q::OUT) {
                call.push(format!("&{var}"));
                self.varyings(&mut io, &mut after, &var, &t, &p.semantic, false);
            } else {
                call.push(var);
            }
        }
        let f = &self.functions[function];
        let (ret, ret_semantic) = (f.ret(), f.ret_semantic.clone());
        let call = format!("{}({})", f.wgsl, call.join(", "));
        if ret.base == Base::Void {
            let _ = writeln!(before, "{call};");
        } else {
            let _ = writeln!(before, "let r = {call};");
            self.varyings(&mut io, &mut after, "r", &ret, &ret_semantic, false);
        }
        // (a vertex shader has to give a position)
        if stage == Stage::Vertex && !io.outputs.contains_key("position") {
            io.outputs.insert("position".into(), "@builtin(position) position: vec4<f32>".into());
        }
        let attribute = match stage {
            Stage::Vertex => "@vertex".to_owned(),
            Stage::Pixel => "@fragment".to_owned(),
            Stage::Compute => {
                let [x, y, z] = threads.map(|n| n.max(1));
                format!("@compute @workgroup_size({x}, {y}, {z})")
            }
        };
        let inputs = io.inputs.join(", ");
        let mut text = String::new();
        if io.outputs.is_empty() {
            let _ = writeln!(text, "{attribute} fn {name}({inputs}) {{\n{before}{after}}}");
        } else {
            let fields: Vec<_> = io.outputs.values().cloned().collect();
            let _ = writeln!(text, "struct O_{name} {{ {} }}", fields.join(", "));
            let _ = writeln!(
                text,
                "{attribute} fn {name}({inputs}) -> O_{name} {{\n{before}var o: O_{name};\n{after}return o;\n}}"
            );
        }
        self.entries.push(Entry { stage, function, text, varyings: io.varyings });
        let point = EntryPoint {
            name: name.to_owned(),
            stage,
            views: Vec::new(),
            states: Vec::new(),
            storages: Vec::new(),
            outputs: io.targets,
        };
        self.effect.entry_points.push(point);
    }

    /// Copies a parameter or return value from or to the stage's inputs and
    /// outputs: each member, array element and matrix row by itself.
    fn varyings(&mut self, io: &mut Io, code: &mut String, value: &str, t: &Type, semantic: &str, input: bool) {
        if t.is_struct() {
            let members: Vec<_> =
                self.structs.get(t.def as usize).map_or(Vec::new(), |s| s.members.clone());
            for i in 0..t.array.max(1) {
                for m in &members {
                    let element = if t.is_array() { format!("[{i}]") } else { String::new() };
                    let mut ty = m.ty();
                    ty.quals |= t.quals & q::INTERPOLATION;
                    self.varyings(io, code, &format!("{value}{element}.m_{}", m.name), &ty, &m.semantic, input);
                }
            }
            return;
        }
        let digits = semantic.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        let (stem, index) = (&semantic[..digits], semantic[digits..].parse::<u32>().unwrap_or(0));
        let builtin = match (io.stage, input, stem) {
            (Stage::Pixel, true, "SV_POSITION" | "VPOS") => Some(("position", Base::Float, 4)),
            (Stage::Vertex, false, "SV_POSITION" | "POSITION") => Some(("position", Base::Float, 4)),
            (Stage::Vertex, true, "SV_VERTEXID" | "VERTEXID") => Some(("vertex_index", Base::Uint, 1)),
            (Stage::Vertex, true, "SV_INSTANCEID") => Some(("instance_index", Base::Uint, 1)),
            (Stage::Pixel, true, "SV_ISFRONTFACE") => Some(("front_facing", Base::Bool, 1)),
            (Stage::Compute, true, "SV_GROUPID") => Some(("workgroup_id", Base::Uint, 3)),
            (Stage::Compute, true, "SV_GROUPINDEX") => Some(("local_invocation_index", Base::Uint, 1)),
            (Stage::Compute, true, "SV_GROUPTHREADID") => Some(("local_invocation_id", Base::Uint, 3)),
            (Stage::Compute, true, "SV_DISPATCHTHREADID") => Some(("global_invocation_id", Base::Uint, 3)),
            // Nothing is drawn with a depth buffer or as sized points.
            (_, false, "SV_DEPTH" | "SV_POINTSIZE") => return,
            _ => None,
        };
        if let Some((name, base, n)) = builtin {
            let mut from = Type::new(base, n, 1);
            let ty = self.type_name(&from);
            if input {
                let declared = format!("@builtin({name}) {name}: {ty}");
                if !io.inputs.contains(&declared) {
                    io.inputs.push(declared);
                }
                let mut text = name.to_owned();
                let t = Type { array: 0, ..*t };
                if t.components() < from.components() {
                    let _ = write!(text, ".{}", swizzle(0, t.components()));
                    from.rows = t.rows;
                }
                let _ = writeln!(code, "{value} = {};", convert(&text, &from, &t, &self.type_name(&t)));
            } else {
                io.outputs.insert(name.into(), format!("@builtin({name}) {name}: {ty}"));
                let _ = writeln!(code, "o.{name} = {};", widen(value, t, "f32"));
            }
            return;
        }
        if semantic.is_empty() || io.stage == Stage::Compute {
            return;
        }
        let is_target = io.stage == Stage::Pixel && !input;
        if is_target && !matches!(stem, "SV_TARGET" | "COLOR") {
            return;
        }
        let rows = if is_mat(t) { u32::from(t.rows) } else { 1 };
        for e in 0..t.array.max(1) {
            for r in 0..rows {
                let register = index.saturating_add(e * rows + r);
                let mut part = value.to_owned();
                if t.is_array() {
                    let _ = write!(part, "[{e}]");
                }
                let mut ty = Type { array: 0, ..*t };
                if is_mat(t) {
                    let _ = write!(part, "[{r}]");
                    (ty.rows, ty.cols) = (t.cols, 1);
                }
                if is_target {
                    if register > 7 {
                        continue;
                    }
                    io.targets |= 1 << register;
                    let scalar = if ty.is_boolean() { "f32" } else { scalar_name(ty.base) };
                    let field = format!("c{register}");
                    io.outputs.insert(field.clone(), format!("@location({register}) {field}: vec4<{scalar}>"));
                    let _ = writeln!(code, "o.{field} = {};", widen(&part, &ty, scalar));
                    continue;
                }
                // (WGSL has no varyings of type bool)
                let carried = if ty.is_boolean() { Type { base: Base::Float, ..ty } } else { ty };
                let name = format!("{stem}{register}");
                let next = self.locations.len() as u32;
                let location = *self.locations.entry(name.clone()).or_insert(next);
                let interpolation = if carried.is_integral() || ty.has(q::NOINTERPOLATION) {
                    "@interpolate(flat) "
                } else if ty.has(q::CENTROID) {
                    "@interpolate(perspective, centroid) "
                } else if ty.has(q::NOPERSPECTIVE) {
                    "@interpolate(linear) "
                } else {
                    ""
                };
                let wgsl = self.type_name(&carried);
                let field = format!("v{location}");
                let declared = format!("@location({location}) {interpolation}{field}: {wgsl}");
                io.varyings.insert(name, format!("{interpolation}{wgsl}"));
                if input {
                    if !io.inputs.iter().any(|i| i.starts_with(&format!("@location({location}) "))) {
                        io.inputs.push(declared);
                    }
                    let _ = writeln!(code, "{part} = {};", convert(&field, &carried, &ty, &self.type_name(&ty)));
                } else {
                    io.outputs.insert(field.clone(), declared);
                    let _ = writeln!(code, "o.{field} = {};", convert(&part, &ty, &carried, &wgsl));
                }
            }
        }
    }

    // ------------------------------------------------------------- finishing

    /// Every function `from` leads to, itself included, callees first.
    fn reach(&self, from: usize, seen: &mut BTreeSet<usize>) {
        // (a function only calls ones defined before it)
        let mut todo = vec![from];
        while let Some(f) = todo.pop() {
            if seen.insert(f) {
                todo.extend(&self.functions[f].calls);
            }
        }
    }

    /// Puts the modules together. Errors go with the pass they concern:
    /// (technique, pass, message).
    pub fn finish(mut self) -> (Effect, Vec<(usize, usize, String)>) {
        let mut problems = Vec::new();
        for i in 0..self.entries.len() {
            let mut used = BTreeSet::new();
            self.reach(self.entries[i].function, &mut used);
            let (mut views, mut states) = (BTreeSet::new(), BTreeSet::new());
            let mut storages = BTreeSet::new();
            for f in used {
                for s in &self.functions[f].samplers {
                    views.insert(self.effect.samplers[*s].view);
                    states.insert(self.effect.samplers[*s].state);
                }
                storages.extend(&self.functions[f].storages);
            }
            let point = &mut self.effect.entry_points[i];
            point.views = views.into_iter().collect();
            point.states = states.into_iter().collect();
            point.storages = storages.into_iter().collect();
        }
        for (t, technique) in self.effect.techniques.iter().enumerate() {
            for (p, pass) in technique.passes.iter().enumerate() {
                let find = |name: &str| {
                    let i = self.effect.entry_points.iter().position(|e| e.name == name && !name.is_empty())?;
                    self.entries.get(i)
                };
                for e in [&pass.vertex, &pass.pixel, &pass.compute].into_iter().filter_map(|n| find(n)) {
                    if self.functions[e.function].weight > MAX_WEIGHT {
                        let name = &self.functions[e.function].name;
                        problems.push((t, p, format!("'{name}' takes too many steps for each pixel")));
                    }
                }
                if let (Some(v), Some(x)) = (find(&pass.vertex), find(&pass.pixel)) {
                    for (semantic, ty) in &x.varyings {
                        if v.varyings.get(semantic) != Some(ty) {
                            let message = match v.varyings.get(semantic) {
                                None => format!("the pixel shader reads {semantic}, which the vertex shader does not write"),
                                Some(_) => format!("the vertex and pixel shaders declare {semantic} differently"),
                            };
                            problems.push((t, p, message));
                        }
                    }
                }
            }
        }
        self.effect.uniform_size = self.effect.uniform_size.next_multiple_of(16);
        self.effect.vertex_wgsl = self.module(Stage::Vertex);
        self.effect.pixel_wgsl = self.module(Stage::Pixel);
        self.effect.compute_wgsl = self.module(Stage::Compute);
        (self.effect, problems)
    }

    fn module(&self, stage: Stage) -> String {
        let mut used = BTreeSet::new();
        for e in self.entries.iter().filter(|e| e.stage == stage) {
            self.reach(e.function, &mut used);
        }
        if used.is_empty() {
            return String::new();
        }
        // (HLSL samples with implicit levels anywhere; browsers check)
        let mut out = String::from("diagnostic(off, derivative_uniformity);\n");
        if self.effect.uniform_size > 0 {
            let _ = writeln!(
                out,
                "@group(0) @binding(0) var<uniform> _u: array<vec4<u32>, {}>;",
                self.effect.uniform_size.div_ceil(16)
            );
        }
        let samplers: BTreeSet<_> = used.iter().flat_map(|f| &self.functions[*f].samplers).collect();
        let views: BTreeSet<_> = samplers.iter().map(|s| self.effect.samplers[**s].view).collect();
        let states: BTreeSet<_> = samplers.iter().map(|s| self.effect.samplers[**s].state).collect();
        for v in views {
            let view = &self.effect.views[v];
            let _ = writeln!(out, "@group(1) @binding({v}) var t{v}: {};", texture_type(view.dim, view.elem));
        }
        for s in states {
            let _ = writeln!(out, "@group(2) @binding({s}) var s{s}: sampler;");
        }
        for s in used.iter().flat_map(|f| &self.functions[*f].storages).collect::<BTreeSet<_>>() {
            let storage = &self.effect.storages[*s];
            let _ = writeln!(
                out,
                "@group(3) @binding({s}) var st{s}: texture_storage_{}d<{}, {}>;",
                if storage.dim == Dim::D3 { 3 } else { 2 },
                format_name(storage.format),
                if storage.reads { "read_write" } else { "write" }
            );
        }
        out.push_str("var<private> _iterations: u32;\n");
        out.push_str("fn _f32(bits: u32) -> f32 { return bitcast<f32>(bits); }\n");
        out.push_str(&self.struct_text);
        for line in self.globals.lines() {
            // (shared memory exists in compute shaders only)
            if stage == Stage::Compute || !line.starts_with("var<workgroup>") {
                out.push_str(line);
                out.push('\n');
            }
        }
        for (pixel, other) in self.helpers.values() {
            out.push_str(if stage == Stage::Pixel { pixel } else { other });
        }
        for f in used {
            let f = &self.functions[f];
            let _ = write!(out, "{}{}}}\n", f.header, f.body);
        }
        for e in self.entries.iter().filter(|e| e.stage == stage) {
            out.push_str(&e.text);
        }
        out
    }
}

struct Io {
    stage: Stage,
    inputs: Vec<String>,
    outputs: BTreeMap<String, String>,
    varyings: BTreeMap<String, String>,
    targets: u8,
}

/// Between types of the same size.
fn convert(text: &str, from: &Type, to: &Type, name: &str) -> String {
    if scalar_name(from.base) == scalar_name(to.base) && from.components() == to.components() {
        text.to_owned()
    } else {
        format!("{name}({text})")
    }
}

/// Four components, as a render target takes: missing ones are 0, alpha 1.
fn widen(text: &str, t: &Type, scalar: &str) -> String {
    let one = if scalar == "f32" { "1.0f" } else if scalar == "u32" { "1u" } else { "1i" };
    let zero = if scalar == "f32" { "0.0f" } else if scalar == "u32" { "0u" } else { "0i" };
    let n = t.components();
    let v = if scalar_name(t.base) == scalar { text.to_owned() } else { format!("{}({text})", vec_name(scalar, n)) };
    match n {
        1 => format!("vec4<{scalar}>({v}, {zero}, {zero}, {one})"),
        2 => format!("vec4<{scalar}>({v}, {zero}, {one})"),
        3 => format!("vec4<{scalar}>({v}, {one})"),
        _ => v,
    }
}

/// The exponent of a power written out as a product: `pow(x, 2)` has a
/// value for negative x too. As far as the HLSL compiler goes.
fn power(e: &Expr) -> Option<i32> {
    let n = e.ty.components();
    let first = e.constant.f(0);
    if !e.is_constant || !(-512.0..=512.0).contains(&first) || first != first.trunc() || first == 0.0 {
        return None;
    }
    if (0..n).any(|i| e.constant.f(i) != first) {
        return None;
    }
    let p = first as i32;
    let bits = p.unsigned_abs();
    let products = 31 - bits.leading_zeros() + bits.count_ones() - 1;
    (products <= if p < 0 { 5 } else { 9 }).then_some(p)
}

