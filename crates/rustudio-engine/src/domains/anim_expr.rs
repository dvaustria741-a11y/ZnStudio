//! Safe, bounded expression parser and evaluator for Animation Graph value nodes
//! and state machine transition conditions. Never executes arbitrary code.

use std::collections::HashMap;
use mlua::{Table, Value};

const MAX_EXPR_BYTES: usize = 512;
const MAX_TOKENS: usize = 128;
const MAX_DEPTH: usize = 32;
const MAX_FLOAT: f64 = 3.40282346e38;

const RESERVED_IDENTIFIERS: &[&str] = &[
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "if", "in",
    "local", "nil", "not", "or", "repeat", "return", "then", "true", "until", "while", "math",
    "Vector2", "Vector3", "Color3", "CFrame",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ExprType {
    Number,
    Bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ExprVal {
    Number(f64),
    Bool(bool),
}

impl ExprVal {
    pub(super) fn from_lua(value: &Value) -> Option<Self> {
        match value {
            Value::Integer(i) => Some(Self::Number(*i as f64)),
            Value::Number(n) if n.is_finite() => Some(Self::Number(*n)),
            Value::Boolean(b) => Some(Self::Bool(*b)),
            _ => None,
        }
    }

    pub(super) fn ty(self) -> ExprType {
        match self {
            Self::Number(_) => ExprType::Number,
            Self::Bool(_) => ExprType::Bool,
        }
    }
}

#[derive(Default)]
pub(super) struct ParamTable {
    indices: HashMap<String, usize>,
    types: Vec<ExprType>,
    values: Vec<ExprVal>,
}

impl ParamTable {
    pub(super) fn from_defaults(defaults: &Table) -> Self {
        let mut table = Self::default();
        for pair in defaults.pairs::<String, Value>() {
            let Ok((name, value)) = pair else { continue };
            let Some(val) = ExprVal::from_lua(&value) else { continue };
            let idx = table.values.len();
            table.indices.insert(name, idx);
            table.types.push(val.ty());
            table.values.push(val);
        }
        table
    }

    pub(super) fn slot(&self, name: &str) -> Option<(usize, ExprType)> {
        let &idx = self.indices.get(name)?;
        Some((idx, self.types[idx]))
    }

    pub(super) fn get(&self, slot: usize) -> Option<ExprVal> {
        self.values.get(slot).copied()
    }

    pub(super) fn set(&mut self, name: &str, value: &Value) -> bool {
        let Some(&idx) = self.indices.get(name) else { return false };
        let Some(val) = ExprVal::from_lua(value) else { return false };
        if val.ty() != self.types[idx] {
            return false;
        }
        let changed = self.values[idx] != val;
        self.values[idx] = val;
        changed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MathFn {
    Min,
    Max,
    Clamp,
    Abs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnaryOp {
    Neg,
    Not,
}

#[derive(Clone, Debug)]
enum ExprNode {
    Number(f64),
    Bool(bool),
    Param(usize),
    Unary(UnaryOp, Box<ExprNode>),
    Binary(BinOp, Box<ExprNode>, Box<ExprNode>),
    Call(MathFn, Vec<ExprNode>),
}

#[derive(Clone, Debug)]
pub(super) struct CompiledExpr {
    node: ExprNode,
    ty: ExprType,
}

impl CompiledExpr {
    pub(super) fn parse(src: &str, schema: &ParamTable, expected: ExprType) -> Option<Self> {
        if src.len() > MAX_EXPR_BYTES {
            return None;
        }
        let tokens = tokenize(src)?;
        if tokens.is_empty() {
            return None;
        }
        let mut parser = Parser { tokens, pos: 0, schema };
        let (node, ty) = parser.parse_or(0)?;
        if parser.pos != parser.tokens.len() || ty != expected {
            return None;
        }
        Some(Self { node, ty })
    }

    pub(super) fn ty(&self) -> ExprType {
        self.ty
    }

    pub(super) fn eval(&self, params: &ParamTable) -> Option<ExprVal> {
        eval_node(&self.node, params)
    }

    pub(super) fn eval_number(&self, params: &ParamTable) -> Option<f64> {
        match self.eval(params)? {
            ExprVal::Number(n) if n.is_finite() && n.abs() <= MAX_FLOAT => Some(n),
            _ => None,
        }
    }

    pub(super) fn eval_bool(&self, params: &ParamTable) -> Option<bool> {
        match self.eval(params)? {
            ExprVal::Bool(b) => Some(b),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Number(f64),
    Ident(String),
    True,
    False,
    And,
    Or,
    Not,
    Plus,
    Minus,
    Star,
    Slash,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    LParen,
    RParen,
    Comma,
    Dot,
}

fn tokenize(src: &str) -> Option<Vec<Token>> {
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if out.len() >= MAX_TOKENS {
            return None;
        }
        match b {
            b'+' => {
                out.push(Token::Plus);
                i += 1;
            }
            b'-' => {
                out.push(Token::Minus);
                i += 1;
            }
            b'*' => {
                out.push(Token::Star);
                i += 1;
            }
            b'/' => {
                out.push(Token::Slash);
                i += 1;
            }
            b'(' => {
                out.push(Token::LParen);
                i += 1;
            }
            b')' => {
                out.push(Token::RParen);
                i += 1;
            }
            b',' => {
                out.push(Token::Comma);
                i += 1;
            }
            b'.' if !(i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit()) => {
                out.push(Token::Dot);
                i += 1;
            }
            b'=' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    out.push(Token::EqEq);
                    i += 2;
                } else {
                    return None;
                }
            }
            b'~' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    out.push(Token::NotEq);
                    i += 2;
                } else {
                    return None;
                }
            }
            b'!' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    out.push(Token::NotEq);
                    i += 2;
                } else {
                    out.push(Token::Not);
                    i += 1;
                }
            }
            b'<' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    out.push(Token::Le);
                    i += 2;
                } else {
                    out.push(Token::Lt);
                    i += 1;
                }
            }
            b'>' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    out.push(Token::Ge);
                    i += 2;
                } else {
                    out.push(Token::Gt);
                    i += 1;
                }
            }
            b'&' => {
                if bytes.get(i + 1) == Some(&b'&') {
                    out.push(Token::And);
                    i += 2;
                } else {
                    return None;
                }
            }
            b'|' => {
                if bytes.get(i + 1) == Some(&b'|') {
                    out.push(Token::Or);
                    i += 2;
                } else {
                    return None;
                }
            }
            b'0'..=b'9' | b'.' => {
                let start = i;
                let mut seen_dot = false;
                while i < bytes.len() {
                    match bytes[i] {
                        b'0'..=b'9' => i += 1,
                        b'.' if !seen_dot => {
                            seen_dot = true;
                            i += 1;
                        }
                        _ => break,
                    }
                }
                // Reject trailing identifier characters such as `0x1` or `1e0`.
                if bytes
                    .get(i)
                    .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_' || *c == b'.')
                {
                    return None;
                }
                let slice = &src[start..i];
                if slice == "." || slice.ends_with('.') {
                    return None;
                }
                let n: f64 = slice.parse().ok()?;
                if !n.is_finite() || n.abs() > MAX_FLOAT {
                    return None;
                }
                out.push(Token::Number(n));
            }
            b'A'..=b'Z' | b'a'..=b'z' | b'_' => {
                let start = i;
                i += 1;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_')
                {
                    i += 1;
                }
                let ident = &src[start..i];
                match ident {
                    "true" => out.push(Token::True),
                    "false" => out.push(Token::False),
                    "and" => out.push(Token::And),
                    "or" => out.push(Token::Or),
                    "not" => out.push(Token::Not),
                    _ => out.push(Token::Ident(ident.to_owned())),
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

struct Parser<'a> {
    tokens: Vec<Token>,
    pos: usize,
    schema: &'a ParamTable,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        let tok = self.tokens.get(self.pos)?.clone();
        self.pos += 1;
        Some(tok)
    }

    fn parse_or(&mut self, depth: usize) -> Option<(ExprNode, ExprType)> {
        if depth > MAX_DEPTH {
            return None;
        }
        let (mut lhs, mut ty) = self.parse_and(depth + 1)?;
        while matches!(self.peek(), Some(Token::Or)) {
            self.pos += 1;
            let (rhs, rty) = self.parse_and(depth + 1)?;
            if ty != ExprType::Bool || rty != ExprType::Bool {
                return None;
            }
            lhs = ExprNode::Binary(BinOp::Or, Box::new(lhs), Box::new(rhs));
            ty = ExprType::Bool;
        }
        Some((lhs, ty))
    }

    fn parse_and(&mut self, depth: usize) -> Option<(ExprNode, ExprType)> {
        if depth > MAX_DEPTH {
            return None;
        }
        let (mut lhs, mut ty) = self.parse_cmp(depth + 1)?;
        while matches!(self.peek(), Some(Token::And)) {
            self.pos += 1;
            let (rhs, rty) = self.parse_cmp(depth + 1)?;
            if ty != ExprType::Bool || rty != ExprType::Bool {
                return None;
            }
            lhs = ExprNode::Binary(BinOp::And, Box::new(lhs), Box::new(rhs));
            ty = ExprType::Bool;
        }
        Some((lhs, ty))
    }

    fn parse_cmp(&mut self, depth: usize) -> Option<(ExprNode, ExprType)> {
        if depth > MAX_DEPTH {
            return None;
        }
        let (lhs, lty) = self.parse_add(depth + 1)?;
        let op = match self.peek() {
            Some(Token::EqEq) => BinOp::Eq,
            Some(Token::NotEq) => BinOp::Ne,
            Some(Token::Lt) => BinOp::Lt,
            Some(Token::Le) => BinOp::Le,
            Some(Token::Gt) => BinOp::Gt,
            Some(Token::Ge) => BinOp::Ge,
            _ => return Some((lhs, lty)),
        };
        self.pos += 1;
        let (rhs, rty) = self.parse_add(depth + 1)?;
        match op {
            BinOp::Eq | BinOp::Ne => {
                if lty != rty {
                    return None;
                }
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                if lty != ExprType::Number || rty != ExprType::Number {
                    return None;
                }
            }
            _ => unreachable!(),
        }
        Some((ExprNode::Binary(op, Box::new(lhs), Box::new(rhs)), ExprType::Bool))
    }

    fn parse_add(&mut self, depth: usize) -> Option<(ExprNode, ExprType)> {
        if depth > MAX_DEPTH {
            return None;
        }
        let (mut lhs, mut ty) = self.parse_mul(depth + 1)?;
        loop {
            let op = match self.peek() {
                Some(Token::Plus) => BinOp::Add,
                Some(Token::Minus) => BinOp::Sub,
                _ => break,
            };
            self.pos += 1;
            let (rhs, rty) = self.parse_mul(depth + 1)?;
            if ty != ExprType::Number || rty != ExprType::Number {
                return None;
            }
            lhs = ExprNode::Binary(op, Box::new(lhs), Box::new(rhs));
            ty = ExprType::Number;
        }
        Some((lhs, ty))
    }

    fn parse_mul(&mut self, depth: usize) -> Option<(ExprNode, ExprType)> {
        if depth > MAX_DEPTH {
            return None;
        }
        let (mut lhs, mut ty) = self.parse_unary(depth + 1)?;
        loop {
            let op = match self.peek() {
                Some(Token::Star) => BinOp::Mul,
                Some(Token::Slash) => BinOp::Div,
                _ => break,
            };
            self.pos += 1;
            let (rhs, rty) = self.parse_unary(depth + 1)?;
            if ty != ExprType::Number || rty != ExprType::Number {
                return None;
            }
            lhs = ExprNode::Binary(op, Box::new(lhs), Box::new(rhs));
            ty = ExprType::Number;
        }
        Some((lhs, ty))
    }

    fn parse_unary(&mut self, depth: usize) -> Option<(ExprNode, ExprType)> {
        if depth > MAX_DEPTH {
            return None;
        }
        match self.peek() {
            Some(Token::Minus) => {
                self.pos += 1;
                let (inner, ty) = self.parse_unary(depth + 1)?;
                if ty != ExprType::Number {
                    return None;
                }
                Some((ExprNode::Unary(UnaryOp::Neg, Box::new(inner)), ExprType::Number))
            }
            Some(Token::Not) => {
                self.pos += 1;
                let (inner, ty) = self.parse_unary(depth + 1)?;
                if ty != ExprType::Bool {
                    return None;
                }
                Some((ExprNode::Unary(UnaryOp::Not, Box::new(inner)), ExprType::Bool))
            }
            _ => self.parse_primary(depth + 1),
        }
    }

    fn parse_primary(&mut self, depth: usize) -> Option<(ExprNode, ExprType)> {
        if depth > MAX_DEPTH {
            return None;
        }
        match self.next()? {
            Token::Number(n) => Some((ExprNode::Number(n), ExprType::Number)),
            Token::True => Some((ExprNode::Bool(true), ExprType::Bool)),
            Token::False => Some((ExprNode::Bool(false), ExprType::Bool)),
            Token::LParen => {
                let expr = self.parse_or(depth + 1)?;
                if !matches!(self.next(), Some(Token::RParen)) {
                    return None;
                }
                Some(expr)
            }
            Token::Ident(name) => {
                // Support both `math.clamp(...)` and `clamp(...)`.
                if name == "math" && matches!(self.peek(), Some(Token::Dot)) {
                    self.pos += 1;
                    let Token::Ident(fn_name) = self.next()? else { return None };
                    let func = parse_math_fn(&fn_name)?;
                    return self.parse_call(func, depth + 1);
                }
                if matches!(self.peek(), Some(Token::LParen)) {
                    let func = parse_math_fn(&name)?;
                    return self.parse_call(func, depth + 1);
                }
                if RESERVED_IDENTIFIERS.contains(&name.as_str()) {
                    return None;
                }
                let (slot, ty) = self.schema.slot(&name)?;
                Some((ExprNode::Param(slot), ty))
            }
            _ => None,
        }
    }

    fn parse_call(&mut self, func: MathFn, depth: usize) -> Option<(ExprNode, ExprType)> {
        if !matches!(self.next(), Some(Token::LParen)) {
            return None;
        }
        let mut args = Vec::new();
        if !matches!(self.peek(), Some(Token::RParen)) {
            loop {
                let (arg, ty) = self.parse_or(depth + 1)?;
                if ty != ExprType::Number {
                    return None;
                }
                args.push(arg);
                match self.peek() {
                    Some(Token::Comma) => {
                        self.pos += 1;
                    }
                    Some(Token::RParen) => break,
                    _ => return None,
                }
            }
        }
        if !matches!(self.next(), Some(Token::RParen)) {
            return None;
        }
        let valid_arity = match func {
            MathFn::Abs => args.len() == 1,
            MathFn::Min | MathFn::Max => args.len() >= 2,
            MathFn::Clamp => args.len() == 3,
        };
        if !valid_arity {
            return None;
        }
        Some((ExprNode::Call(func, args), ExprType::Number))
    }
}

fn parse_math_fn(name: &str) -> Option<MathFn> {
    match name {
        "min" => Some(MathFn::Min),
        "max" => Some(MathFn::Max),
        "clamp" => Some(MathFn::Clamp),
        "abs" => Some(MathFn::Abs),
        _ => None,
    }
}

fn eval_node(node: &ExprNode, params: &ParamTable) -> Option<ExprVal> {
    match node {
        ExprNode::Number(n) => Some(ExprVal::Number(*n)),
        ExprNode::Bool(b) => Some(ExprVal::Bool(*b)),
        ExprNode::Param(slot) => params.get(*slot),
        ExprNode::Unary(UnaryOp::Neg, inner) => match eval_node(inner, params)? {
            ExprVal::Number(n) => {
                let r = -n;
                r.is_finite().then_some(ExprVal::Number(r))
            }
            _ => None,
        },
        ExprNode::Unary(UnaryOp::Not, inner) => match eval_node(inner, params)? {
            ExprVal::Bool(b) => Some(ExprVal::Bool(!b)),
            _ => None,
        },
        ExprNode::Binary(BinOp::And, lhs, rhs) => match eval_node(lhs, params)? {
            ExprVal::Bool(false) => Some(ExprVal::Bool(false)),
            ExprVal::Bool(true) => eval_node(rhs, params),
            _ => None,
        },
        ExprNode::Binary(BinOp::Or, lhs, rhs) => match eval_node(lhs, params)? {
            ExprVal::Bool(true) => Some(ExprVal::Bool(true)),
            ExprVal::Bool(false) => eval_node(rhs, params),
            _ => None,
        },
        ExprNode::Binary(op, lhs, rhs) => {
            let l = eval_node(lhs, params)?;
            let r = eval_node(rhs, params)?;
            match (op, l, r) {
                (BinOp::Add, ExprVal::Number(a), ExprVal::Number(b)) => finite_num(a + b),
                (BinOp::Sub, ExprVal::Number(a), ExprVal::Number(b)) => finite_num(a - b),
                (BinOp::Mul, ExprVal::Number(a), ExprVal::Number(b)) => finite_num(a * b),
                (BinOp::Div, ExprVal::Number(a), ExprVal::Number(b)) => {
                    if b == 0.0 {
                        None
                    } else {
                        finite_num(a / b)
                    }
                }
                (BinOp::Eq, ExprVal::Number(a), ExprVal::Number(b)) => Some(ExprVal::Bool(a == b)),
                (BinOp::Ne, ExprVal::Number(a), ExprVal::Number(b)) => Some(ExprVal::Bool(a != b)),
                (BinOp::Eq, ExprVal::Bool(a), ExprVal::Bool(b)) => Some(ExprVal::Bool(a == b)),
                (BinOp::Ne, ExprVal::Bool(a), ExprVal::Bool(b)) => Some(ExprVal::Bool(a != b)),
                (BinOp::Lt, ExprVal::Number(a), ExprVal::Number(b)) => Some(ExprVal::Bool(a < b)),
                (BinOp::Le, ExprVal::Number(a), ExprVal::Number(b)) => Some(ExprVal::Bool(a <= b)),
                (BinOp::Gt, ExprVal::Number(a), ExprVal::Number(b)) => Some(ExprVal::Bool(a > b)),
                (BinOp::Ge, ExprVal::Number(a), ExprVal::Number(b)) => Some(ExprVal::Bool(a >= b)),
                _ => None,
            }
        }
        ExprNode::Call(func, args) => {
            let mut vals = Vec::with_capacity(args.len());
            for arg in args {
                match eval_node(arg, params)? {
                    ExprVal::Number(n) if n.is_finite() => vals.push(n),
                    _ => return None,
                }
            }
            match func {
                MathFn::Abs => finite_num(vals[0].abs()),
                MathFn::Min => finite_num(vals.into_iter().reduce(f64::min)?),
                MathFn::Max => finite_num(vals.into_iter().reduce(f64::max)?),
                MathFn::Clamp => {
                    let (x, lo, hi) = (vals[0], vals[1], vals[2]);
                    if lo > hi {
                        return None;
                    }
                    finite_num(x.clamp(lo, hi))
                }
            }
        }
    }
}

fn finite_num(n: f64) -> Option<ExprVal> {
    n.is_finite().then_some(ExprVal::Number(n))
}
