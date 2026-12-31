//! The C-style preprocessor: includes, macros and conditionals.
//!
//! Derived from ReShade (effect_preprocessor.cpp),
//! Copyright (C) 2014 Patrick Mours, BSD-3-Clause: see LICENSE-RESHADE.
//! The limits and the lookup of includes in a [`Library`] are rustudio's.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::Ordering;

use crate::compile::{Limits, Options};
use crate::diagnostics::{Location, Log};
use crate::lexer::{Lexer, Tok, Token, FILE_MARK};
use crate::library::{FileId, Library};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Piece {
    Text(Vec<u8>),
    /// A parameter, its argument expanded.
    Argument(usize),
    /// A parameter next to `##`: its argument as written.
    Concat(usize),
    /// `#parameter`.
    Stringize(usize),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Macro {
    pieces: Vec<Piece>,
    parameters: Vec<String>,
    predefined: bool,
    variadic: bool,
    function_like: bool,
}

/// The macros whose expansion a text comes from: not expanded in it again.
struct Hidden {
    name: String,
    outer: Option<Rc<Hidden>>,
}

struct Level {
    /// Set for files: the name in the log and the file.
    file: Option<(u32, FileId)>,
    lexer: Lexer,
    next: Token,
    hidden: Option<Rc<Hidden>>,
}

struct IfLevel {
    value: bool,
    skipping: bool,
    is_else: bool,
    at: Location,
    input: usize,
}

/// Ends an argument while it is expanded on its own.
const ARGUMENT_END: u8 = 0xFD;
/// Macros expanded for one token of the source at most.
const MAX_RECURSION: u32 = 256;
/// Operands or operators in an `#if` expression at most.
const MAX_EXPRESSION: usize = 128;

pub(crate) struct Preprocessed {
    pub text: Vec<u8>,
    /// Files read, the effect itself first.
    pub files: Vec<FileId>,
    /// Definitions the effect asks about and a user can change: name and value.
    pub definitions: Vec<(String, String)>,
}

pub(crate) struct Preprocessor<'a> {
    library: &'a Library,
    limits: &'a Limits,
    options: &'a Options,
    log: &'a mut Log,
    out: Vec<u8>,
    out_at: Location,
    file: FileId,
    stack: Vec<Level>,
    next: usize,
    current: usize,
    token: Token,
    raw: Vec<u8>,
    recursion: u32,
    ifs: Vec<IfLevel>,
    macros: HashMap<String, Macro>,
    used: BTreeSet<String>,
    contents: HashMap<FileId, Rc<[u8]>>,
    once: HashSet<FileId>,
    files: Vec<FileId>,
    expansions: u64,
    pushed: u64,
    /// A limit was reached: everything stops.
    stopped: bool,
}

pub(crate) fn preprocess(
    library: &Library,
    file: FileId,
    definitions: &[(String, String)],
    options: &Options,
    log: &mut Log,
) -> Preprocessed {
    let mut p = Preprocessor {
        library,
        limits: &options.limits,
        options,
        log,
        out: Vec::new(),
        out_at: Location { file: u32::MAX, line: 0, column: 0 },
        file,
        stack: Vec::new(),
        next: 0,
        current: 0,
        token: Token::eof(Location::default()),
        raw: Vec::new(),
        recursion: 0,
        ifs: Vec::new(),
        macros: HashMap::new(),
        used: BTreeSet::new(),
        contents: HashMap::new(),
        once: HashSet::new(),
        files: Vec::new(),
        expansions: 0,
        pushed: 0,
        stopped: false,
    };
    // (the first definition of a name counts)
    for (name, value) in definitions {
        p.macros.entry(name.clone()).or_insert_with(|| Macro {
            pieces: vec![Piece::Text(value.clone().into_bytes())],
            predefined: true,
            ..Macro::default()
        });
    }
    match p.contents(file) {
        Ok(text) => {
            let name = p.log.file(library.path(file));
            p.push(text, Some((name, file)));
            p.run();
        }
        Err(e) => {
            let at = Location { file: p.log.file(library.path(file)), line: 1, column: 1 };
            p.log.error(at, format!("can't read the file: {e}"));
        }
    }
    let used = std::mem::take(&mut p.used);
    let values: BTreeMap<_, _> = used
        .into_iter()
        .filter_map(|name| {
            let m = p.macros.get(&name).filter(|m| !m.function_like)?;
            let text = m.pieces.iter().map(|p| match p {
                Piece::Text(t) => String::from_utf8_lossy(t).into_owned(),
                _ => String::new(),
            });
            let value: String = text.collect();
            Some((name, value))
        })
        .collect();
    Preprocessed { text: p.out, files: p.files, definitions: values.into_iter().collect() }
}

impl Preprocessor<'_> {
    fn contents(&mut self, file: FileId) -> Result<Rc<[u8]>, String> {
        if self.once.contains(&file) {
            return Ok(Rc::from(&b"\n"[..]));
        }
        if let Some(c) = self.contents.get(&file) {
            return Ok(c.clone());
        }
        let mut bytes = self.library.read(file)?.to_vec();
        if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            bytes.drain(..3);
        }
        bytes.push(b'\n');
        let text: Rc<[u8]> = bytes.into();
        self.contents.insert(file, text.clone());
        self.files.push(file);
        Ok(text)
    }

    fn error(&mut self, at: Location, message: impl Into<String>) {
        self.log.error(at, message);
    }

    fn stop(&mut self, at: Location, message: &str) {
        if !self.stopped {
            self.stopped = true;
            self.log.error(at, message);
        }
        self.stack.clear();
        self.ifs.clear();
        self.next = 0;
        self.current = 0;
    }

    fn push(&mut self, text: Rc<[u8]>, file: Option<(u32, FileId)>) {
        if self.stopped {
            return;
        }
        let at = match file {
            Some((name, _)) => Location { file: name, line: 1, column: 1 },
            None => self.token.at,
        };
        self.pushed += text.len() as u64;
        let files = self.stack.iter().filter(|l| l.file.is_some()).count();
        if self.stack.len() >= self.limits.macro_depth || (file.is_some() && files >= self.limits.include_depth) {
            return self.stop(at, "includes or macros are nested too deeply");
        }
        if self.pushed > self.limits.expanded_bytes * 4 {
            return self.stop(at, "macros expand to too much text");
        }
        let mut next = Token::eof(at);
        next.id = Tok::Unknown;
        let hidden = self.stack.last().and_then(|l| l.hidden.clone());
        self.stack.push(Level { file, lexer: Lexer::for_preprocessor(text, at), next, hidden });
        self.next = self.stack.len() - 1;
        self.consume();
    }

    fn peek(&self, id: Tok) -> bool {
        self.stack.get(self.next).map_or(id == Tok::Eof, |l| l.next.id == id)
    }

    fn at_line_end(&self) -> bool {
        self.peek(Tok::Eol) || self.peek(Tok::Eof)
    }

    fn consume(&mut self) {
        self.current = self.next;
        if self.stack.is_empty() {
            return;
        }
        self.stack.truncate(self.current + 1);
        let input = &mut self.stack[self.current];
        if let Some((name, file)) = input.file.filter(|f| f.0 != self.out_at.file) {
            let line = input.next.at.line;
            self.out.extend(format!("#line {line} \"{FILE_MARK}{name}\"\n").into_bytes());
            // (counted up again at the end of the line)
            self.out_at = Location { file: name, line: line.wrapping_sub(1), column: 1 };
            self.file = file;
        }
        self.token = std::mem::replace(&mut input.next, Token::eof(Location::default()));
        self.raw.clear();
        self.raw.extend_from_slice(input.lexer.raw(self.token.offset, self.token.length));
        // (a comment stands for a space)
        if self.token.id == Tok::Space && self.raw.first() == Some(&b'/') {
            self.raw = vec![b' '];
        }
        input.next = input.lexer.lex(self.log);
        if self.token.id == Tok::Str && (self.raw.len() < 2 || self.raw.last() != Some(&b'"')) {
            self.error(self.token.at, "unterminated string literal");
        }
        while self.peek(Tok::Eof) {
            while self.ifs.last().is_some_and(|l| l.input >= self.next) {
                let level = self.ifs.pop().unwrap();
                self.error(level.at, "unterminated #if");
            }
            if self.next == 0 {
                self.stack.pop();
                return;
            }
            self.next -= 1;
        }
    }

    fn consume_until_line_end(&mut self) {
        while !self.accept(Tok::Eol) && !self.peek(Tok::Eof) {
            self.consume();
        }
    }

    fn accept(&mut self, id: Tok) -> bool {
        if self.peek(Tok::Space) {
            let token = self.token.clone();
            let mut raw = self.raw.clone();
            while self.peek(Tok::Space) {
                self.consume();
                raw.extend_from_slice(&self.raw);
            }
            // (the space stays with the token before it)
            if id != Tok::Space && !self.peek(id) {
                self.token = token;
                self.raw = raw;
                return false;
            }
            if id == Tok::Space {
                return true;
            }
        }
        self.accept_here(id)
    }

    /// `accept` without skipping spaces.
    fn accept_here(&mut self, id: Tok) -> bool {
        let yes = self.peek(id);
        if yes {
            self.consume();
        }
        yes
    }

    fn expect(&mut self, id: Tok) -> bool {
        if self.accept(id) {
            return true;
        }
        let Some(level) = self.stack.get(self.next) else {
            return matches!(id, Tok::Eol | Tok::Eof);
        };
        let at = Location { file: self.out_at.file, ..level.next.at };
        if level.next.id == Tok::Eol {
            self.error(at, "syntax error: unexpected new line");
        } else {
            let text = String::from_utf8_lossy(level.lexer.raw(level.next.offset, level.next.length)).into_owned();
            self.error(at, format!("syntax error: unexpected token '{text}'"));
        }
        false
    }

    fn run(&mut self) {
        let mut line: Vec<u8> = Vec::new();
        let mut line_start = 0;
        while !self.peek(Tok::Eof) {
            self.consume();
            self.recursion = 0;
            if self.out.len() as u64 + line.len() as u64 > self.limits.expanded_bytes {
                return self.stop(self.token.at, "the effect is too large with its includes");
            }
            if self.options.cancelled.load(Ordering::Relaxed) {
                return self.stop(self.token.at, "cancelled");
            }
            let skip = self.ifs.last().is_some_and(|l| l.skipping);
            let conditional = matches!(
                self.token.id,
                Tok::HashIf | Tok::HashIfdef | Tok::HashIfndef | Tok::HashElse | Tok::HashElif | Tok::HashEndif
            );
            if skip && !conditional {
                continue;
            }
            // (a line may end on a later one than it starts on)
            if line.is_empty() {
                line_start = self.token.at.line;
            }
            let ok = match self.token.id {
                Tok::HashIf => self.parse_if(),
                Tok::HashIfdef => self.parse_ifdef(true),
                Tok::HashIfndef => self.parse_ifdef(false),
                Tok::HashElse => self.parse_else(),
                Tok::HashElif => self.parse_elif(),
                Tok::HashEndif => self.parse_endif(),
                Tok::HashDef => self.parse_define(),
                Tok::HashUndef => self.parse_undef(),
                Tok::HashError | Tok::HashWarning => self.parse_message(),
                Tok::HashPragma => self.parse_pragma(),
                Tok::HashInclude => {
                    self.parse_include();
                    continue;
                }
                Tok::HashUnknown => {
                    if self.token.length != 0 {
                        let message = format!("unrecognized preprocessing directive '{}'", self.token.text);
                        self.error(self.token.at, message);
                    }
                    true
                }
                Tok::Eol => {
                    if line.is_empty() {
                        continue;
                    }
                    self.out_at.line = self.out_at.line.wrapping_add(1);
                    if line_start != self.out_at.line {
                        self.out.extend(format!("#line {line_start}\n").into_bytes());
                        self.out_at.line = line_start;
                    }
                    line.push(b'\n');
                    self.out.append(&mut line);
                    continue;
                }
                id => {
                    if id != Tok::Ident || !self.expand_identifier() {
                        line.extend_from_slice(&self.raw);
                    }
                    continue;
                }
            };
            // A directive ends with its line.
            if !skip && (!ok || !self.expect(Tok::Eol)) {
                self.consume_until_line_end();
            }
        }
        self.out.append(&mut line);
        self.out.push(b'\n');
    }

    fn parse_define(&mut self) -> bool {
        if !self.expect(Tok::Ident) {
            return false;
        }
        let at = self.token.at;
        let name = std::mem::take(&mut self.token.text);
        if name == "defined" {
            self.log.warning(at, "macro name 'defined' is reserved");
            return true;
        }
        let mut m = Macro::default();
        // Parameters only when the bracket directly follows the name.
        if self.accept_here(Tok::Ch(b'(')) {
            m.function_like = true;
            while self.accept(Tok::Ident) {
                m.parameters.push(std::mem::take(&mut self.token.text));
                if !self.accept(Tok::Ch(b',')) {
                    break;
                }
            }
            m.variadic = self.accept(Tok::Ellipsis);
            if !self.expect(Tok::Ch(b')')) {
                return false;
            }
        }
        let ok = self.parse_replacement(&mut m);
        match self.macros.get(&name) {
            Some(old) if *old != m => self.error(at, format!("redefinition of '{name}'")),
            Some(_) => {}
            None => {
                self.macros.insert(name, m);
            }
        }
        ok
    }

    fn parse_replacement(&mut self, m: &mut Macro) -> bool {
        fn trim_space(pieces: &mut Vec<Piece>) {
            if let Some(Piece::Text(t)) = pieces.last_mut() {
                if t.last() == Some(&b' ') {
                    t.pop();
                    if t.is_empty() {
                        pieces.pop();
                    }
                }
            }
        }
        fn add(pieces: &mut Vec<Piece>, text: &[u8]) {
            match pieces.last_mut() {
                Some(Piece::Text(t)) => t.extend_from_slice(text),
                _ => pieces.push(Piece::Text(text.to_vec())),
            }
        }
        let find = |m: &Macro, name: &str| {
            let at = m.parameters.iter().position(|p| p == name);
            at.or_else(|| (m.variadic && name == "__VA_ARGS__").then_some(m.parameters.len()))
        };
        self.accept(Tok::Space);
        let mut concat = false;
        while !self.at_line_end() {
            self.consume();
            match self.token.id {
                Tok::Ch(b'#') => {
                    if self.accept_here(Tok::Ch(b'#')) {
                        if m.pieces.is_empty() {
                            self.error(self.token.at, "## cannot appear at start of macro expansion");
                            return false;
                        }
                        if self.peek(Tok::Eol) {
                            self.error(self.token.at, "## cannot appear at end of macro expansion");
                            return false;
                        }
                        trim_space(&mut m.pieces);
                        self.accept(Tok::Space);
                        if let Some(Piece::Argument(i)) = m.pieces.last() {
                            let i = *i;
                            m.pieces.pop();
                            m.pieces.push(Piece::Concat(i));
                        }
                        concat = true;
                        continue;
                    }
                    if m.function_like {
                        if !self.expect(Tok::Ident) {
                            return false;
                        }
                        let Some(i) = find(m, &self.token.text) else {
                            self.error(self.token.at, "# must be followed by parameter name");
                            return false;
                        };
                        m.pieces.push(Piece::Stringize(i));
                        concat = false;
                        continue;
                    }
                }
                Tok::Space => {
                    if !matches!(m.pieces.last(), Some(Piece::Text(t)) if t.last() == Some(&b' ')) {
                        add(&mut m.pieces, b" ");
                    }
                    continue;
                }
                // (so that -NUM with NUM -1 isn't --1)
                Tok::Ch(b'-') if m.pieces.is_empty() => add(&mut m.pieces, b" "),
                Tok::Ident => {
                    if let Some(i) = find(m, &self.token.text) {
                        m.pieces.push(if concat { Piece::Concat(i) } else { Piece::Argument(i) });
                        concat = false;
                        continue;
                    }
                }
                _ => {}
            }
            add(&mut m.pieces, &self.raw);
            concat = false;
        }
        trim_space(&mut m.pieces);
        true
    }

    fn parse_undef(&mut self) -> bool {
        if !self.expect(Tok::Ident) {
            return false;
        }
        if self.token.text == "defined" {
            self.log.warning(self.token.at, "macro name 'defined' is reserved");
        } else {
            self.macros.remove(&self.token.text);
        }
        true
    }

    fn parse_if(&mut self) -> bool {
        let (at, input) = (self.token.at, self.current);
        let skipping = self.ifs.last().is_some_and(|l| l.skipping);
        let mut value = false;
        if !skipping {
            value = self.evaluate();
            while !self.at_line_end() {
                self.consume();
            }
        }
        self.ifs.push(IfLevel { value, skipping: !value, is_else: false, at, input });
        true
    }

    fn parse_ifdef(&mut self, wanted: bool) -> bool {
        let (at, input) = (self.token.at, self.current);
        let skipping = self.ifs.last().is_some_and(|l| l.skipping);
        let mut value = false;
        if !skipping {
            if !self.expect(Tok::Ident) {
                return false;
            }
            let name = std::mem::take(&mut self.token.text);
            value = self.is_defined(&name) == wanted;
            // What is asked for before the effect defines it is an option.
            if self.macros.get(&name).is_none_or(|m| m.predefined) {
                self.used.insert(name);
            }
        }
        self.ifs.push(IfLevel { value, skipping: !value, is_else: false, at, input });
        true
    }

    fn parse_elif(&mut self) -> bool {
        let (at, input) = (self.token.at, self.current);
        let n = self.ifs.len();
        match self.ifs.last_mut() {
            None => {
                self.error(at, "missing #if for #elif");
                return false;
            }
            Some(l) if l.is_else => {
                self.error(at, "#elif is not allowed after #else");
                return false;
            }
            Some(l) => (l.at, l.input) = (at, input),
        }
        let parent_skipping = n > 1 && self.ifs[n - 2].skipping;
        let result = !parent_skipping && self.evaluate();
        if !parent_skipping {
            while !self.at_line_end() {
                self.consume();
            }
        }
        if let Some(l) = self.ifs.last_mut() {
            l.skipping = parent_skipping || l.value || !result;
            l.value = !parent_skipping && (l.value || result);
        }
        true
    }

    fn parse_else(&mut self) -> bool {
        let (at, input) = (self.token.at, self.current);
        let n = self.ifs.len();
        let parent_skipping = n > 1 && self.ifs[n - 2].skipping;
        match self.ifs.last_mut() {
            None => {
                self.error(at, "missing #if for #else");
                return false;
            }
            Some(l) if l.is_else => {
                self.error(at, "#else is not allowed after #else");
                return false;
            }
            Some(l) => {
                let skipping = parent_skipping || l.value;
                *l = IfLevel { value: !parent_skipping, skipping, is_else: true, at, input };
            }
        }
        true
    }

    fn parse_endif(&mut self) -> bool {
        if self.ifs.pop().is_none() {
            self.error(self.token.at, "missing #if for #endif");
            return false;
        }
        true
    }

    fn parse_message(&mut self) -> bool {
        let (at, id) = (self.token.at, self.token.id);
        if !self.expect(Tok::Str) {
            return false;
        }
        let text = std::mem::take(&mut self.token.text);
        if id == Tok::HashError {
            self.error(at, text);
        } else {
            self.log.warning(at, text);
        }
        true
    }

    fn parse_pragma(&mut self) -> bool {
        if !self.expect(Tok::Ident) {
            return false;
        }
        let mut pragma = std::mem::take(&mut self.token.text).into_bytes();
        while !self.at_line_end() {
            self.consume();
            if self.token.id == Tok::Ident && self.expand_identifier() {
                continue;
            }
            if self.token.id != Tok::Space {
                pragma.extend_from_slice(&self.raw);
            } else if pragma.last() != Some(&b' ') {
                pragma.push(b' ');
            }
        }
        if pragma.last() == Some(&b' ') {
            pragma.pop();
        }
        // (the others are for ReShade itself)
        if pragma == b"once" {
            self.once.insert(self.file);
        }
        true
    }

    fn parse_include(&mut self) {
        let at = self.token.at;
        while self.accept(Tok::Ident) {
            if !self.expand_identifier() {
                self.error(self.token.at, "syntax error: unexpected identifier in #include");
                return self.consume_until_line_end();
            }
        }
        if !self.expect(Tok::Str) {
            return self.consume_until_line_end();
        }
        let name = std::mem::take(&mut self.token.text);
        let Some(file) = self.library.resolve(self.file, &name) else {
            self.error(at, format!("could not open included file '{name}'"));
            return self.consume_until_line_end();
        };
        if self.stack.iter().any(|l| l.file.is_some_and(|f| f.1 == file)) {
            self.error(self.token.at, "recursive #include");
            return self.consume_until_line_end();
        }
        let text = match self.contents(file) {
            Ok(t) => t,
            Err(e) => {
                self.error(at, format!("could not open included file '{name}': {e}"));
                return self.consume_until_line_end();
            }
        };
        // (past the end of the line, so that the count goes on after it)
        if !self.expect(Tok::Eol) {
            self.consume_until_line_end();
        }
        if !self.stack.is_empty() {
            self.stack.truncate(self.next + 1);
        }
        let log_name = self.log.file(self.library.path(file));
        self.push(text, Some((log_name, file)));
    }

    fn evaluate(&mut self) -> bool {
        #[derive(Clone, Copy)]
        enum Item {
            Value(i32),
            Op(Tok, bool),
        }
        /// (`true`: the prefix operator)
        fn precedence(op: Tok, prefix: bool) -> u32 {
            match op {
                _ if prefix => 12,
                Tok::PipePipe => 2,
                Tok::AndAnd => 3,
                Tok::Ch(b'|') => 4,
                Tok::Ch(b'^') => 5,
                Tok::Ch(b'&') => 6,
                Tok::NotEq | Tok::EqEq => 7,
                Tok::Ch(b'<' | b'>') | Tok::LessEq | Tok::GreaterEq => 8,
                Tok::Shl | Tok::Shr => 9,
                Tok::Ch(b'+' | b'-') => 10,
                _ => 11,
            }
        }
        let mut rpn: Vec<Item> = Vec::new();
        let mut stack: Vec<Option<(Tok, bool)>> = Vec::new();
        let mut previous = self.token.id;
        while !self.at_line_end() {
            if stack.len() >= MAX_EXPRESSION || rpn.len() >= MAX_EXPRESSION {
                self.error(self.token.at, "expression evaluator ran out of stack space");
                return false;
            }
            self.consume();
            let after_value =
                matches!(previous, Tok::Int | Tok::Uint | Tok::Ident) || previous == Tok::Ch(b')');
            match self.token.id {
                Tok::Space => continue,
                Tok::Ch(b'(') => stack.push(None),
                Tok::Ch(b')') => loop {
                    match stack.pop() {
                        Some(None) => break,
                        Some(Some((op, prefix))) => rpn.push(Item::Op(op, prefix)),
                        None => {
                            self.error(self.token.at, "unmatched ')'");
                            return false;
                        }
                    }
                },
                Tok::Ident => {
                    if self.expand_identifier() {
                        continue;
                    }
                    let word = self.token.text.clone();
                    if word == "exists" || word == "defined" {
                        let Some(value) = self.evaluate_query(word == "exists") else { return false };
                        rpn.push(Item::Value(i32::from(value)));
                        previous = Tok::Int;
                        continue;
                    }
                    // (a name that means nothing is zero)
                    rpn.push(Item::Value(0));
                }
                Tok::Int | Tok::Uint => rpn.push(Item::Value(self.token.bits as i32)),
                op => {
                    let prefix = matches!(op, Tok::Ch(b'!' | b'~'))
                        || (matches!(op, Tok::Ch(b'+' | b'-')) && !after_value);
                    let known = prefix
                        || matches!(
                            op,
                            Tok::PipePipe | Tok::AndAnd | Tok::NotEq | Tok::EqEq | Tok::LessEq | Tok::GreaterEq
                                | Tok::Shl | Tok::Shr
                                | Tok::Ch(b'|' | b'^' | b'&' | b'<' | b'>' | b'+' | b'-' | b'*' | b'/' | b'%')
                        );
                    if !known {
                        self.error(self.token.at, "invalid expression");
                        return false;
                    }
                    let mine = precedence(op, prefix);
                    while let Some(Some((top, p))) = stack.last().copied() {
                        let theirs = precedence(top, p);
                        if if prefix { mine >= theirs } else { mine > theirs } {
                            break;
                        }
                        stack.pop();
                        rpn.push(Item::Op(top, p));
                    }
                    stack.push(Some((op, prefix)));
                }
            }
            previous = self.token.id;
        }
        while let Some(op) = stack.pop() {
            let Some((op, prefix)) = op else {
                self.error(self.token.at, "unmatched '('");
                return false;
            };
            rpn.push(Item::Op(op, prefix));
        }
        let mut values: Vec<i32> = Vec::new();
        for item in rpn {
            let result = match item {
                Item::Value(v) => Some(v),
                Item::Op(op, true) => values.pop().map(|v| match op {
                    Tok::Ch(b'!') => i32::from(v == 0),
                    Tok::Ch(b'~') => !v,
                    Tok::Ch(b'-') => v.wrapping_neg(),
                    _ => v,
                }),
                Item::Op(op, false) => match (values.pop(), values.pop()) {
                    (Some(0), Some(_)) if matches!(op, Tok::Ch(b'/' | b'%')) => {
                        self.error(self.token.at, "division by zero");
                        return false;
                    }
                    (Some(b), Some(a)) => Some(match op {
                        Tok::PipePipe => i32::from(a != 0 || b != 0),
                        Tok::AndAnd => i32::from(a != 0 && b != 0),
                        Tok::Ch(b'|') => a | b,
                        Tok::Ch(b'^') => a ^ b,
                        Tok::Ch(b'&') => a & b,
                        Tok::NotEq => i32::from(a != b),
                        Tok::EqEq => i32::from(a == b),
                        Tok::Ch(b'<') => i32::from(a < b),
                        Tok::Ch(b'>') => i32::from(a > b),
                        Tok::LessEq => i32::from(a <= b),
                        Tok::GreaterEq => i32::from(a >= b),
                        Tok::Shl => a.wrapping_shl(b as u32),
                        Tok::Shr => a.wrapping_shr(b as u32),
                        Tok::Ch(b'+') => a.wrapping_add(b),
                        Tok::Ch(b'-') => a.wrapping_sub(b),
                        Tok::Ch(b'*') => a.wrapping_mul(b),
                        Tok::Ch(b'/') => a.wrapping_div(b),
                        _ => a.wrapping_rem(b),
                    }),
                    _ => None,
                },
            };
            match result {
                Some(v) => values.push(v),
                None => {
                    self.error(self.token.at, "invalid expression");
                    return false;
                }
            }
        }
        if values.len() != 1 {
            self.error(self.token.at, "invalid expression");
            return false;
        }
        values[0] != 0
    }

    /// `exists "file"` and `defined NAME`, with or without brackets.
    fn evaluate_query(&mut self, exists: bool) -> Option<bool> {
        let brackets = self.accept(Tok::Ch(b'('));
        let value = if exists {
            while self.accept(Tok::Ident) {
                if !self.expand_identifier() {
                    self.error(self.token.at, "syntax error: unexpected identifier after 'exists'");
                    return None;
                }
            }
            if !self.expect(Tok::Str) {
                return None;
            }
            self.library.resolve(self.file, &self.token.text).is_some()
        } else {
            if !self.expect(Tok::Ident) {
                return None;
            }
            self.is_defined(&self.token.text)
        };
        (!brackets || self.expect(Tok::Ch(b')'))).then_some(value)
    }

    fn is_defined(&self, name: &str) -> bool {
        self.macros.contains_key(name)
            || matches!(
                name,
                "__LINE__" | "__FILE__" | "__FILE_STEM__" | "__FILE_STEM_HASH__" | "__FILE_NAME__" | "__FILE_NAME_HASH__"
            )
    }

    /// Replaces the current identifier if it names a macro.
    fn expand_identifier(&mut self) -> bool {
        let name = std::mem::take(&mut self.token.text);
        let done = self.expand_name(&name);
        if !done {
            self.token.text = name;
        }
        done
    }

    fn expand_name(&mut self, name: &str) -> bool {
        if name.starts_with("__") {
            let path = self.log.name(self.token.at.file).to_owned();
            let file_name = path.rsplit('/').next().unwrap_or_default();
            let stem = file_name.rsplit_once('.').map_or(file_name, |(s, _)| s);
            let text = match name {
                "__LINE__" => Some(self.token.at.line.to_string()),
                "__FILE__" => Some(quoted(&path)),
                "__FILE_STEM__" => Some(quoted(stem)),
                "__FILE_STEM_HASH__" => Some(hash(stem).to_string()),
                "__FILE_NAME__" => Some(quoted(file_name)),
                "__FILE_NAME_HASH__" => Some(hash(file_name).to_string()),
                _ => None,
            };
            if let Some(text) = text {
                self.push(Rc::from(text.into_bytes()), None);
                return true;
            }
        }
        if !self.macros.contains_key(name) {
            return false;
        }
        let mut hidden = self.stack.get(self.current).and_then(|l| l.hidden.as_deref());
        while let Some(h) = hidden {
            if h.name == name {
                return false;
            }
            hidden = h.outer.as_deref();
        }
        let at = self.token.at;
        self.recursion += 1;
        if self.recursion > MAX_RECURSION {
            self.error(at, "macro recursion too high");
            return false;
        }
        self.expansions += 1;
        if self.expansions > self.limits.macro_expansions {
            self.stop(at, "too many macro expansions");
            return true;
        }
        let m = self.macros[name].clone();
        let mut arguments = Vec::new();
        if m.function_like {
            if !self.accept(Tok::Ch(b'(')) {
                return false;
            }
            match self.parse_arguments(&m, at) {
                Some(a) => arguments = a,
                None => return false,
            }
        }
        self.expand(name, &m, &arguments);
        true
    }

    fn parse_arguments(&mut self, m: &Macro, at: Location) -> Option<Vec<Vec<u8>>> {
        let mut arguments: Vec<Vec<u8>> = Vec::new();
        loop {
            self.accept(Tok::Space);
            if self.accept(Tok::Ch(b')')) {
                if !m.parameters.is_empty() {
                    arguments.push(Vec::new());
                }
                return Some(arguments);
            }
            let mut depth = 0i32;
            let mut argument = Vec::new();
            loop {
                if self.peek(Tok::Eof) {
                    self.error(at, "unexpected end of file in macro expansion");
                    return None;
                }
                self.consume();
                let rest = m.variadic && arguments.len() == m.parameters.len();
                match self.token.id {
                    Tok::Ch(b',') if depth == 0 && !rest => break,
                    Tok::Ch(b'(') => depth += 1,
                    Tok::Ch(b')') => {
                        depth -= 1;
                        if depth < 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                if !matches!(self.token.id, Tok::Space | Tok::Eol) {
                    argument.extend_from_slice(&self.raw);
                } else if argument.last().is_some_and(|c| *c != b' ') {
                    argument.push(b' ');
                }
            }
            if argument.last() == Some(&b' ') {
                argument.pop();
            }
            arguments.push(argument);
            if depth < 0 {
                return Some(arguments);
            }
        }
    }

    fn expand(&mut self, name: &str, m: &Macro, arguments: &[Vec<u8>]) {
        if m.pieces.is_empty() {
            return;
        }
        if arguments.len() < m.parameters.len() {
            let message = format!("not enough arguments for function-like macro invocation '{name}'");
            return self.log.warning(self.token.at, message);
        }
        if arguments.len() > m.parameters.len() && !m.variadic {
            let message = format!("too many arguments for function-like macro invocation '{name}'");
            return self.log.warning(self.token.at, message);
        }
        let mut text: Vec<u8> = Vec::new();
        for piece in &m.pieces {
            if self.stopped {
                return;
            }
            let (Piece::Argument(i) | Piece::Concat(i) | Piece::Stringize(i)) = piece else {
                if let Piece::Text(t) = piece {
                    text.extend_from_slice(t);
                }
                continue;
            };
            let argument = arguments.get(*i);
            match piece {
                Piece::Argument(_) => {
                    let Some(a) = argument else { continue };
                    let mut a = a.clone();
                    a.push(ARGUMENT_END);
                    self.push(Rc::from(a), None);
                    let level = self.stack.len().saturating_sub(1);
                    // (the end mark may be inside an unterminated string)
                    while !self.stopped && self.next >= level && !self.stack.is_empty() {
                        self.consume();
                        if self.token.id == Tok::Unknown && self.raw.first() == Some(&ARGUMENT_END) {
                            break;
                        }
                        if self.token.id == Tok::Ident && self.expand_identifier() {
                            continue;
                        }
                        text.extend_from_slice(&self.raw);
                        if text.len() as u64 > self.limits.expanded_bytes {
                            return self.stop(self.token.at, "macros expand to too much text");
                        }
                    }
                }
                Piece::Concat(_) => match argument {
                    Some(a) => text.extend_from_slice(a),
                    // (", ## __VA_ARGS__" without any drops the comma)
                    None if text.last() == Some(&b',') => {
                        text.pop();
                    }
                    None => {}
                },
                _ => {
                    let a = argument.map_or(&[][..], Vec::as_slice);
                    text.push(b'"');
                    for c in a {
                        if matches!(c, b'"' | b'\\') {
                            text.push(b'\\');
                        }
                        text.push(*c);
                    }
                    text.push(b'"');
                }
            }
        }
        self.push(Rc::from(text), None);
        // Not expanded again inside its own replacement.
        if let Some(level) = self.stack.get_mut(self.current).filter(|_| !self.stopped) {
            level.hidden = Some(Rc::new(Hidden { name: name.to_owned(), outer: level.hidden.take() }));
        }
    }
}

fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Any stable 32-bit hash will do.
fn hash(s: &str) -> u32 {
    s.bytes().fold(0x811c_9dc5, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
}
