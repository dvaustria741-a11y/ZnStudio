//! Splits ReShade FX source into tokens, for the preprocessor (whitespace
//! and directives kept) and for the parser (both dropped).
//!
//! Derived from ReShade (effect_lexer.cpp, effect_token.hpp),
//! Copyright (C) 2014 Patrick Mours, BSD-3-Clause: see LICENSE-RESHADE.

use std::rc::Rc;

use crate::diagnostics::{Location, Log};
use crate::types::{Base, Dim};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tok {
    Unknown,
    Eof,
    Eol,
    Space,
    /// A single-character operator or bracket.
    Ch(u8),
    NotEq,
    PercentEq,
    AndAnd,
    AndEq,
    StarEq,
    PlusPlus,
    PlusEq,
    MinusMinus,
    MinusEq,
    Arrow,
    Ellipsis,
    SlashEq,
    ColonColon,
    ShlEq,
    Shl,
    LessEq,
    EqEq,
    ShrEq,
    Shr,
    GreaterEq,
    CaretEq,
    PipeEq,
    PipePipe,
    Reserved,
    Ident,
    True,
    False,
    Int,
    Uint,
    Float,
    Str,
    Pragma,
    Namespace,
    Struct,
    Technique,
    Pass,
    For,
    While,
    Do,
    If,
    Else,
    Switch,
    Case,
    Default,
    Break,
    Continue,
    Return,
    Discard,
    Extern,
    Static,
    Uniform,
    Volatile,
    Precise,
    Groupshared,
    In,
    Out,
    Inout,
    Const,
    Linear,
    Noperspective,
    Centroid,
    Nointerpolation,
    Void,
    /// `float3`, `int2x2`, ...: base, rows, columns.
    Num(Base, u8, u8),
    Vector,
    Matrix,
    StringType,
    Texture(Dim),
    Sampler(Dim),
    Storage(Dim),
    HashDef,
    HashUndef,
    HashIf,
    HashIfdef,
    HashIfndef,
    HashElse,
    HashElif,
    HashEndif,
    HashError,
    HashWarning,
    HashPragma,
    HashInclude,
    HashUnknown,
}

#[derive(Clone, Debug)]
pub(crate) struct Token {
    pub id: Tok,
    pub at: Location,
    pub offset: usize,
    pub length: usize,
    /// An integer literal's value, or a float literal's bits.
    pub bits: u32,
    pub text: String,
}

impl Token {
    pub fn eof(at: Location) -> Self {
        Token { id: Tok::Eof, at, offset: 0, length: 0, bits: 0, text: String::new() }
    }
}

/// How a token kind is written in an error message.
pub(crate) fn tok_name(id: Tok) -> String {
    let s = match id {
        Tok::Unknown => "unknown",
        Tok::Eof => "end of file",
        Tok::Eol => "new line",
        Tok::Space => "space",
        Tok::Ch(c) => return char::from(c).to_string(),
        Tok::NotEq => "!=",
        Tok::PercentEq => "%=",
        Tok::AndAnd => "&&",
        Tok::AndEq => "&=",
        Tok::StarEq => "*=",
        Tok::PlusPlus => "++",
        Tok::PlusEq => "+=",
        Tok::MinusMinus => "--",
        Tok::MinusEq => "-=",
        Tok::Arrow => "->",
        Tok::Ellipsis => "...",
        Tok::SlashEq => "/=",
        Tok::ColonColon => "::",
        Tok::ShlEq => "<<=",
        Tok::Shl => "<<",
        Tok::LessEq => "<=",
        Tok::EqEq => "==",
        Tok::ShrEq => ">>=",
        Tok::Shr => ">>",
        Tok::GreaterEq => ">=",
        Tok::CaretEq => "^=",
        Tok::PipeEq => "|=",
        Tok::PipePipe => "||",
        Tok::Reserved => "reserved word",
        Tok::Ident => "identifier",
        Tok::True => "true",
        Tok::False => "false",
        Tok::Int | Tok::Uint => "integral literal",
        Tok::Float => "floating-point literal",
        Tok::Str => "string literal",
        Tok::Pragma => "_Pragma",
        Tok::Namespace => "namespace",
        Tok::Struct => "struct",
        Tok::Technique => "technique",
        Tok::Pass => "pass",
        Tok::For => "for",
        Tok::While => "while",
        Tok::Do => "do",
        Tok::If => "if",
        Tok::Else => "else",
        Tok::Switch => "switch",
        Tok::Case => "case",
        Tok::Default => "default",
        Tok::Break => "break",
        Tok::Continue => "continue",
        Tok::Return => "return",
        Tok::Discard => "discard",
        Tok::Extern => "extern",
        Tok::Static => "static",
        Tok::Uniform => "uniform",
        Tok::Volatile => "volatile",
        Tok::Precise => "precise",
        Tok::Groupshared => "groupshared",
        Tok::In => "in",
        Tok::Out => "out",
        Tok::Inout => "inout",
        Tok::Const => "const",
        Tok::Linear => "linear",
        Tok::Noperspective => "noperspective",
        Tok::Centroid => "centroid",
        Tok::Nointerpolation => "nointerpolation",
        Tok::Void => "void",
        Tok::Num(base, rows, cols) => {
            let mut s = base.name().to_owned();
            if rows > 1 {
                s += &rows.to_string();
            }
            if cols > 1 {
                s += &format!("x{cols}");
            }
            return s;
        }
        Tok::Vector => "vector",
        Tok::Matrix => "matrix",
        Tok::StringType => "string",
        Tok::Texture(d) => return format!("texture{}D", d.n()),
        Tok::Sampler(d) => return format!("sampler{}D", d.n()),
        Tok::Storage(d) => return format!("storage{}D", d.n()),
        Tok::HashDef => "#define",
        Tok::HashUndef => "#undef",
        Tok::HashIf => "#if",
        Tok::HashIfdef => "#ifdef",
        Tok::HashIfndef => "#ifndef",
        Tok::HashElse => "#else",
        Tok::HashElif => "#elif",
        Tok::HashEndif => "#endif",
        Tok::HashError => "#error",
        Tok::HashWarning => "#warning",
        Tok::HashPragma => "#pragma",
        Tok::HashInclude => "#include",
        Tok::HashUnknown => "#",
    };
    s.to_owned()
}

/// `int4`, `float3x3`, `dword2`, `bool2x1` (= `bool2`), ...
fn numeric_type(word: &str) -> Option<Tok> {
    const BASES: [(&str, Base); 8] = [
        ("bool", Base::Bool),
        ("dword", Base::Uint),
        ("int", Base::Int),
        ("min16int", Base::Min16Int),
        ("uint", Base::Uint),
        ("min16uint", Base::Min16Uint),
        ("float", Base::Float),
        ("min16float", Base::Min16Float),
    ];
    let (name, base) = BASES.iter().find(|(n, _)| {
        word.strip_prefix(n).is_some_and(|r| r.is_empty() || r.as_bytes()[0].is_ascii_digit())
    })?;
    let dim = |c: u8, least: u8| (b'0' + least..=b'4').contains(&c).then(|| c - b'0');
    match word[name.len()..].as_bytes() {
        [] => Some(Tok::Num(*base, 1, 1)),
        [r] => Some(Tok::Num(*base, dim(*r, 2)?, 1)),
        // (`float2x1` is another name of `float2`; the min16 types lack it)
        [r, b'x', c] => {
            let least = if name.starts_with("min16") { 2 } else { 1 };
            Some(Tok::Num(*base, dim(*r, 2)?, dim(*c, least)?))
        }
        _ => None,
    }
}

fn is_reserved(word: &str) -> bool {
    const WORDS: &[&str] = &[
        "asm", "asm_fragment", "auto", "cast", "catch", "char", "class", "column_major", "compile",
        "const_cast", "delete", "double", "dynamic_cast", "enum", "explicit", "external", "foreach",
        "friend", "globallycoherent", "goto", "half", "half2", "half2x1", "half2x2", "half2x3",
        "half2x4", "half3", "half3x1", "half3x2", "half3x3", "half3x4", "half4", "half4x1", "half4x2",
        "half4x3", "half4x4", "inline", "interface", "long", "mutable", "new", "noinline", "operator",
        "packed", "packoffset", "private", "protected", "public", "register", "reinterpret_cast",
        "restrict", "row_major", "sample", "sampler1DArray", "sampler2DArray", "sampler2DMS",
        "sampler2DMSArray", "sampler_state", "samplerCube", "samplerCubeArray", "samplerCUBE",
        "samplerRect", "samplerRECT", "SamplerState", "shared", "short", "signed", "sizeof", "snorm",
        "static_cast", "template", "Texture1D", "Texture1DArray", "Texture2D", "Texture2DArray",
        "Texture2DMS", "Texture2DMSArray", "Texture3D", "textureCUBE", "TextureCube",
        "TextureCubeArray", "textureRECT", "this", "try", "typedef", "union", "unorm", "unsigned",
        "using", "virtual",
    ];
    WORDS.contains(&word)
}

fn keyword(word: &str) -> Tok {
    match word {
        "_Pragma" => Tok::Pragma,
        "break" => Tok::Break,
        "case" => Tok::Case,
        "centroid" => Tok::Centroid,
        "const" => Tok::Const,
        "continue" => Tok::Continue,
        "default" => Tok::Default,
        "discard" => Tok::Discard,
        "do" => Tok::Do,
        "else" => Tok::Else,
        "extern" => Tok::Extern,
        "false" | "FALSE" => Tok::False,
        "for" => Tok::For,
        "groupshared" => Tok::Groupshared,
        "if" => Tok::If,
        "in" => Tok::In,
        "inout" => Tok::Inout,
        "linear" => Tok::Linear,
        "matrix" => Tok::Matrix,
        "namespace" => Tok::Namespace,
        "nointerpolation" => Tok::Nointerpolation,
        "noperspective" => Tok::Noperspective,
        "out" => Tok::Out,
        "pass" => Tok::Pass,
        "precise" => Tok::Precise,
        "return" => Tok::Return,
        "sampler" | "sampler2D" => Tok::Sampler(Dim::D2),
        "sampler1D" => Tok::Sampler(Dim::D1),
        "sampler3D" => Tok::Sampler(Dim::D3),
        "static" => Tok::Static,
        "storage" | "storage2D" => Tok::Storage(Dim::D2),
        "storage1D" => Tok::Storage(Dim::D1),
        "storage3D" => Tok::Storage(Dim::D3),
        "string" => Tok::StringType,
        "struct" => Tok::Struct,
        "switch" => Tok::Switch,
        "technique" => Tok::Technique,
        "texture" | "texture2D" => Tok::Texture(Dim::D2),
        "texture1D" => Tok::Texture(Dim::D1),
        "texture3D" => Tok::Texture(Dim::D3),
        "true" | "TRUE" => Tok::True,
        "uniform" => Tok::Uniform,
        "vector" => Tok::Vector,
        "void" => Tok::Void,
        "volatile" => Tok::Volatile,
        "while" => Tok::While,
        _ => match numeric_type(word) {
            Some(t) => t,
            None if is_reserved(word) => Tok::Reserved,
            None => Tok::Ident,
        },
    }
}

fn directive(word: &str) -> Option<Tok> {
    Some(match word {
        "define" => Tok::HashDef,
        "undef" => Tok::HashUndef,
        "if" => Tok::HashIf,
        "ifdef" => Tok::HashIfdef,
        "ifndef" => Tok::HashIfndef,
        "else" => Tok::HashElse,
        "elif" => Tok::HashElif,
        "endif" => Tok::HashEndif,
        "error" => Tok::HashError,
        "warning" => Tok::HashWarning,
        "pragma" => Tok::HashPragma,
        "include" => Tok::HashInclude,
        _ => return None,
    })
}

fn is_space(c: u8) -> bool {
    matches!(c, b'\t' | 0x0b | 0x0c | b'\r' | b' ')
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Marks a `#line` file name that is an index into [`Log::files`], as the
/// preprocessor writes it.
pub(crate) const FILE_MARK: char = '\u{1}';

#[derive(Clone)]
pub(crate) struct Lexer {
    input: Rc<[u8]>,
    pos: usize,
    at: Location,
    /// Reading for the parser: no whitespace or directives, keywords are
    /// told apart from identifiers and string escapes are resolved.
    parsing: bool,
}

impl Lexer {
    pub fn for_preprocessor(input: Rc<[u8]>, at: Location) -> Self {
        Lexer { input, pos: 0, at, parsing: false }
    }

    pub fn for_parser(input: Rc<[u8]>) -> Self {
        Lexer { input, pos: 0, at: Location { file: 0, line: 1, column: 1 }, parsing: true }
    }

    pub fn raw(&self, offset: usize, length: usize) -> &[u8] {
        let end = (offset + length).min(self.input.len());
        &self.input[offset.min(end)..end]
    }

    fn c(&self, ahead: usize) -> u8 {
        self.input.get(self.pos + ahead).copied().unwrap_or(0)
    }

    fn skip(&mut self, n: usize) {
        self.pos = (self.pos + n).min(self.input.len());
        self.at.column = self.at.column.saturating_add(n as u32);
    }

    /// Length of a backslash and the line end after it, else 0.
    fn line_splice(&self) -> usize {
        match (self.c(0), self.c(1), self.c(2)) {
            (b'\\', b'\n', _) => 2,
            (b'\\', b'\r', b'\n') => 3,
            _ => 0,
        }
    }

    fn skip_space(&mut self) {
        while self.pos < self.input.len() {
            let splice = self.line_splice();
            if splice > 0 {
                self.skip(splice);
                self.at.line = self.at.line.saturating_add(1);
                self.at.column = 1;
            } else if is_space(self.c(0)) {
                self.skip(1);
            } else {
                break;
            }
        }
    }

    fn skip_to_next_line(&mut self) {
        while self.pos < self.input.len() && self.c(0) != b'\n' {
            self.skip(1);
        }
    }

    pub fn lex(&mut self, log: &mut Log) -> Token {
        let mut line_begin = self.at.column <= 1;
        loop {
            let mut t = Token {
                id: Tok::Unknown,
                at: self.at,
                offset: self.pos,
                length: 1,
                bits: 0,
                text: String::new(),
            };
            let c = self.c(0);
            let space = |lexer: &Self, mut t: Token| {
                t.id = Tok::Space;
                t.length = lexer.pos - t.offset;
                t
            };
            match c {
                0 => {
                    t.id = Tok::Eof;
                    t.length = 0;
                    return t;
                }
                _ if is_space(c) => {
                    self.skip_space();
                    // (dropped before a directive, so that it is seen as one)
                    if self.parsing || (line_begin && self.c(0) == b'#') || self.c(0) == b'\n' {
                        continue;
                    }
                    return space(self, t);
                }
                b'\n' => {
                    self.pos += 1;
                    self.at.line = self.at.line.saturating_add(1);
                    self.at.column = 1;
                    line_begin = true;
                    if self.parsing {
                        continue;
                    }
                    t.id = Tok::Eol;
                    return t;
                }
                b'0'..=b'9' => self.number(&mut t),
                _ if is_ident(c) => self.identifier(&mut t),
                b'"' => self.string(&mut t),
                b'#' if line_begin => {
                    if !self.directive(&mut t, log) || self.parsing {
                        self.skip_to_next_line();
                        continue;
                    }
                }
                b'.' if self.c(1).is_ascii_digit() => self.number(&mut t),
                b'/' if self.c(1) == b'/' => {
                    self.skip_to_next_line();
                    continue;
                }
                b'/' if self.c(1) == b'*' => {
                    // (past the opening first: "/*/" is not a whole comment)
                    self.skip(2);
                    while self.pos < self.input.len() {
                        if self.c(0) == b'\n' {
                            self.pos += 1;
                            self.at.line = self.at.line.saturating_add(1);
                            self.at.column = 1;
                        } else if self.c(0) == b'*' && self.c(1) == b'/' {
                            self.skip(2);
                            break;
                        } else {
                            self.skip(1);
                        }
                    }
                    // A comment separates tokens as a space does.
                    if self.parsing || line_begin || self.c(0) == b'\n' {
                        continue;
                    }
                    return space(self, t);
                }
                b'\\' if self.line_splice() > 0 => {
                    self.skip_space();
                    if self.parsing {
                        continue;
                    }
                    return space(self, t);
                }
                _ => (t.id, t.length) = self.operator(),
            }
            self.skip(t.length);
            return t;
        }
    }

    fn operator(&self) -> (Tok, usize) {
        let (c, n, m) = (self.c(0), self.c(1), self.c(2));
        match (c, n) {
            (b'!', b'=') => (Tok::NotEq, 2),
            (b'%', b'=') => (Tok::PercentEq, 2),
            (b'&', b'&') => (Tok::AndAnd, 2),
            (b'&', b'=') => (Tok::AndEq, 2),
            (b'*', b'=') => (Tok::StarEq, 2),
            (b'+', b'+') => (Tok::PlusPlus, 2),
            (b'+', b'=') => (Tok::PlusEq, 2),
            (b'-', b'-') => (Tok::MinusMinus, 2),
            (b'-', b'=') => (Tok::MinusEq, 2),
            (b'-', b'>') => (Tok::Arrow, 2),
            (b'.', b'.') if m == b'.' => (Tok::Ellipsis, 3),
            (b'/', b'=') => (Tok::SlashEq, 2),
            (b':', b':') => (Tok::ColonColon, 2),
            (b'<', b'<') if m == b'=' => (Tok::ShlEq, 3),
            (b'<', b'<') => (Tok::Shl, 2),
            (b'<', b'=') => (Tok::LessEq, 2),
            (b'=', b'=') => (Tok::EqEq, 2),
            (b'>', b'>') if m == b'=' => (Tok::ShrEq, 3),
            (b'>', b'>') => (Tok::Shr, 2),
            (b'>', b'=') => (Tok::GreaterEq, 2),
            (b'^', b'=') => (Tok::CaretEq, 2),
            (b'|', b'=') => (Tok::PipeEq, 2),
            (b'|', b'|') => (Tok::PipePipe, 2),
            (
                b'!' | b'#' | b'$' | b'%' | b'&' | b'(' | b')' | b'*' | b'+' | b',' | b'-' | b'.'
                | b'/' | b':' | b';' | b'<' | b'=' | b'>' | b'?' | b'@' | b'[' | b'\\' | b']'
                | b'^' | b'{' | b'|' | b'}' | b'~',
                _,
            ) => (Tok::Ch(c), 1),
            _ => (Tok::Unknown, 1),
        }
    }

    fn identifier(&self, t: &mut Token) {
        let rest = &self.input[self.pos..];
        let n = rest.iter().take_while(|&&c| is_ident(c)).count();
        t.offset = self.pos;
        t.length = n;
        t.text = String::from_utf8_lossy(&rest[..n]).into_owned();
        t.id = if self.parsing { keyword(&t.text) } else { Tok::Ident };
    }

    /// False for a `#line`, which is taken in here.
    fn directive(&mut self, t: &mut Token, log: &mut Log) -> bool {
        self.skip(1);
        self.skip_space();
        self.identifier(t);
        if let Some(id) = directive(&t.text) {
            t.id = id;
            return true;
        }
        if t.text == "line" {
            self.skip(t.length);
            self.skip_space();
            self.number(t);
            self.skip(t.length);
            // (the line with the #line does not count)
            self.at.line = t.bits.saturating_sub(1);
            self.skip_space();
            if self.c(0) == b'"' {
                let mut name = Token::eof(self.at);
                self.string(&mut name);
                self.at.file = match name.text.strip_prefix(FILE_MARK).and_then(|n| n.parse().ok()) {
                    Some(i) => i,
                    None => log.file(&name.text),
                };
            }
            return false;
        }
        t.id = Tok::HashUnknown;
        true
    }

    fn string(&mut self, t: &mut Token) {
        let get = |i: usize| self.input.get(i).copied().unwrap_or(0);
        let len = self.input.len();
        let begin = self.pos;
        let mut end = begin + 1;
        let mut lines = 0;
        let mut out = Vec::new();
        loop {
            let mut c = get(end);
            if c == b'"' {
                break;
            }
            if c == b'\n' || end >= len {
                // (unterminated: the preprocessor reports it)
                end -= 1;
                if end > begin && get(end) == b'\r' {
                    end -= 1;
                }
                break;
            }
            if c == b'\r' {
                end += 1;
                continue;
            }
            if c == b'\\' {
                let n = if get(end + 1) == b'\r' { 2 } else { 1 };
                if get(end + n) == b'\n' {
                    // The literal goes on in the next line.
                    end += n + 1;
                    lines += 1;
                    continue;
                }
                if !self.parsing {
                    out.push(c);
                    if end + 1 < len {
                        end += 1;
                        out.push(get(end));
                    }
                    end += 1;
                    continue;
                }
                end += 1;
                c = get(end);
                match c {
                    b'0'..=b'7' => {
                        let mut n = 0u32;
                        let mut k = 0;
                        while k < 3 && matches!(get(end + k), b'0'..=b'7') {
                            n = (n << 3) | u32::from(get(end + k) - b'0');
                            k += 1;
                        }
                        end += k - 1;
                        c = n as u8;
                    }
                    b'a' => c = 7,
                    b'b' => c = 8,
                    b'f' => c = 12,
                    b'n' => c = b'\n',
                    b'r' => c = b'\r',
                    b't' => c = b'\t',
                    b'v' => c = 11,
                    b'x' => {
                        let mut n = 0u32;
                        let mut k = 1;
                        while let Some(d) = char::from(get(end + k)).to_digit(16) {
                            n = (n << 4) | d;
                            k += 1;
                        }
                        if k > 1 {
                            end += k - 1;
                            c = n as u8;
                        }
                    }
                    _ => {}
                }
            }
            out.push(c);
            end += 1;
        }
        self.at.line = self.at.line.saturating_add(lines);
        t.id = Tok::Str;
        t.length = end + 1 - begin;
        t.text = String::from_utf8_lossy(&out).into_owned();
    }

    fn number(&self, t: &mut Token) {
        let get = |i: usize| self.input.get(i).copied().unwrap_or(0);
        let begin = self.pos;
        let hex = get(begin) == b'0' && matches!(get(begin + 1), b'x' | b'X');
        let mut end = begin;
        let mut value = 0u64;
        let mut is_float = false;
        if hex {
            end += 2;
            while let Some(d) = char::from(get(end)).to_digit(16) {
                value = value.wrapping_mul(16).wrapping_add(u64::from(d));
                end += 1;
            }
        } else {
            loop {
                match get(end) {
                    c @ b'0'..=b'9' => {
                        value = value.wrapping_mul(10).wrapping_add(u64::from(c - b'0'));
                    }
                    b'.' if !is_float => is_float = true,
                    _ => break,
                }
                end += 1;
            }
            if matches!(get(end), b'e' | b'E') {
                let mut k = end + 1;
                if matches!(get(k), b'+' | b'-') {
                    k += 1;
                }
                if get(k).is_ascii_digit() {
                    while get(k).is_ascii_digit() {
                        k += 1;
                    }
                    end = k;
                    is_float = true;
                }
            }
        }
        let digits = end;
        if !hex && matches!(get(end), b'h' | b'H' | b'f' | b'F') {
            end += 1;
            is_float = true;
        }
        if is_float {
            t.id = Tok::Float;
            let text = std::str::from_utf8(&self.input[begin..digits]).unwrap_or("0");
            t.bits = text.parse::<f32>().unwrap_or(0.0).to_bits();
        } else {
            t.id = Tok::Int;
            // A leading zero makes it octal.
            if !hex && get(begin) == b'0' {
                value = 0;
                end = begin;
                while matches!(get(end), b'0'..=b'7') {
                    value = value.wrapping_mul(8).wrapping_add(u64::from(get(end) - b'0'));
                    end += 1;
                }
            }
            if matches!(get(end), b'u' | b'U') {
                end += 1;
                t.id = Tok::Uint;
            }
            t.bits = value as u32;
        }
        t.length = end - begin;
    }
}
