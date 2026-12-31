//! Luau + live Roblox DataModel static analysis, hover docs, signature help,
//! and go-to-definition for the Script Editor.
//!
//! Combines Luau's recovering syntax parser and native Luau Analysis with
//! a fast lexical scope + Roblox reflection + live `WeakDom` pass so pasted or
//! edited scripts immediately catch missing DataModel paths, unknown globals,
//! unused locals, invalid Enum/API members, unreachable code, and deprecated
//! calls.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use rbx_dom_weak::types::Ref;
use rbx_dom_weak::WeakDom;
use rustudio_core::api::{self, Api};
use rustudio_engine::runtime::{self, DiagSeverity, ScriptDiag};

use super::{tokenize, Tok};

// ------------------------------------------------------------------ public types

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GotoTarget {
    /// Jump to a declaration inside the current script (1-based line, 1-based col).
    Local { line: usize, col: usize },
    /// Open another Script / ModuleScript instance in a tab.
    Script(Ref),
    /// Select a DataModel instance in Explorer.
    Instance(Ref),
}

#[derive(Debug, Clone)]
pub struct DeclSymbol {
    pub name: String,
    pub line: usize,
    pub col: usize,
    pub span: Range<usize>,
    pub type_label: String,
    pub params: Option<Vec<String>>,
    pub return_type: Option<String>,
    pub scope_start: usize,
    pub scope_end: usize,
}

#[derive(Debug, Clone)]
pub struct HoverInfo {
    pub title: String,
    pub detail: Option<String>,
    pub goto: Option<GotoTarget>,
}

#[derive(Debug, Clone)]
pub struct SignatureHelp {
    pub callee: String,
    pub params: Vec<String>,
    pub active_param: usize,
    pub ret: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct AnalysisResult {
    pub diags: Vec<ScriptDiag>,
    pub symbols: Vec<DeclSymbol>,
    /// Resolved hover & go-to entries indexed by byte range.
    pub hovers: Vec<(Range<usize>, HoverInfo)>,
}

impl AnalysisResult {
    pub fn hover_at(&self, byte_idx: usize) -> Option<&HoverInfo> {
        self.hovers
            .iter()
            .find(|(r, _)| byte_idx >= r.start && byte_idx <= r.end)
            .map(|(_, h)| h)
    }

    pub fn goto_at(&self, byte_idx: usize) -> Option<GotoTarget> {
        self.hover_at(byte_idx).and_then(|h| h.goto.clone())
    }
}

// ------------------------------------------------------------------ value types

#[derive(Debug, Clone)]
enum VarType {
    Unknown,
    Instance { class: String, dom_ref: Option<Ref> },
    EnumRoot,
    EnumType(String),
    Library(&'static str),
    Datatype(&'static str),
    // Value types are distinct from constructor globals like Vector3.new.
    Annotated(String),
    Array(Box<VarType>),
    Record { name: String, fields: std::sync::Arc<HashMap<String, VarType>> },
    Function { params: Vec<String>, ret: Option<Box<VarType>> },
}

impl VarType {
    fn label(&self) -> String {
        match self {
            VarType::Unknown => "any".to_string(),
            VarType::Instance { class, .. } => class.clone(),
            VarType::EnumRoot => "Enums".to_string(),
            VarType::EnumType(e) => format!("Enum.{e}"),
            VarType::Library(l) => format!("library {l}"),
            VarType::Datatype(d) => (*d).to_string(),
            VarType::Annotated(name) => name.clone(),
            VarType::Record { name, .. } => name.clone(),
            VarType::Array(element) => format!("{{{}}}", element.label()),
            VarType::Function { params, ret } => {
                let result = ret.as_ref().map_or_else(|| "()".into(), |ty| ty.label());
                format!("({}) -> {result}", params.join(", "))
            }
        }
    }
}

#[derive(Debug, Clone)]
struct LocalBinding {
    name: String,
    line: usize,
    col: usize,
    span: Range<usize>,
    ty: VarType,
    used: bool,
    is_param: bool,
    is_const: bool,
    #[allow(dead_code)]
    scope_depth: usize,
}

// ------------------------------------------------------------------ built-in tables

pub(super) const LUAU_ROBLOX_GLOBALS: &[&str] = &[
    // Luau standard functions & libraries
    "assert", "collectgarbage", "coroutine", "debug", "error", "gcinfo",
    "getfenv", "getmetatable", "ipairs", "loadstring", "math", "newproxy",
    "next", "os", "pairs", "pcall", "print", "rawequal", "rawget", "rawlen",
    "rawset", "require", "select", "setfenv", "setmetatable", "string",
    "table", "tonumber", "tostring", "type", "typeof", "unpack", "utf8",
    "xpcall", "bit32", "buffer", "vector", "_G", "_VERSION",
    // Roblox globals & environment
    "game", "Game", "workspace", "Workspace", "script", "shared", "plugin",
    "Enum", "warn", "task", "tick", "time", "elapsedTime", "wait", "spawn",
    "delay", "ypcall", "settings", "UserSettings", "version", "Version",
    "stats", "Stats", "DebuggerManager", "LoadLibrary", "printidentity",
    "typeof", "utf8",
    // Roblox datatypes
    "Axes", "BrickColor", "CatalogSearchParams", "CFrame", "Color3",
    "ColorSequence", "ColorSequenceKeypoint", "Content", "DateTime",
    "DockWidgetPluginGuiInfo", "Faces", "FloatCurveKey", "Font", "Instance",
    "NumberRange", "NumberSequence", "NumberSequenceKeypoint", "OverlapParams",
    "Path2DControlPoint", "PathWaypoint", "PhysicalProperties", "Random",
    "Ray", "RaycastParams", "Rect", "Region3", "Region3int16",
    "RotationCurveKey", "Secret", "SecurityCapabilities", "SharedTable",
    "TweenInfo", "UDim", "UDim2", "Vector2", "Vector2int16", "Vector3",
    "Vector3int16",
];

fn library_members(lib: &str) -> Option<&'static [&'static str]> {
    Some(match lib {
        "math" => &[
            "abs", "acos", "asin", "atan", "atan2", "ceil", "clamp", "cos",
            "cosh", "deg", "exp", "floor", "fmod", "frexp", "huge", "isfinite",
            "isinf", "isnan", "ldexp", "lerp", "log", "log10", "map", "max",
            "min", "modf", "noise", "pi", "pow", "rad", "random", "randomseed",
            "round", "sign", "sin", "sinh", "sqrt", "tan", "tanh",
        ],
        "string" => &[
            "byte", "char", "find", "format", "gmatch", "gsub", "len",
            "lower", "match", "pack", "packsize", "rep", "reverse", "split",
            "sub", "unpack", "upper",
        ],
        "table" => &[
            "clear", "clone", "concat", "create", "find", "foreach",
            "foreachi", "freeze", "getn", "insert", "isfrozen", "maxn",
            "move", "pack", "remove", "sort", "unpack",
        ],
        "task" => &["cancel", "defer", "delay", "desynchronize", "spawn", "synchronize", "wait"],
        "coroutine" => &["close", "create", "finally", "isyieldable", "resume", "running", "status", "wrap", "yield"],
        "bit32" => &[
            "arshift", "band", "bnot", "bor", "btest", "byteswap", "bxor",
            "countlz", "countrz", "extract", "lrotate", "lshift", "replace",
            "rrotate", "rshift",
        ],
        "buffer" => &[
            "copy", "create", "fill", "fromstring", "len", "readbits",
            "readf32", "readf64", "readi8", "readi16", "readi32",
            "readinteger", "readstring", "readu8", "readu16", "readu32",
            "tostring", "writebits", "writef32", "writef64", "writei8",
            "writei16", "writei32", "writeinteger", "writestring", "writeu8",
            "writeu16", "writeu32",
        ],
        "vector" => &[
            "abs", "angle", "ceil", "clamp", "create", "cross", "dot", "floor",
            "lerp", "magnitude", "max", "min", "normalize", "one", "sign",
            "zero",
        ],
        "os" => &["clock", "date", "difftime", "time"],
        "utf8" => &["char", "charpattern", "codepoint", "codes", "graphemes", "len", "nfcnormalize", "nfdnormalize", "offset"],
        "debug" => &["dumpheap", "getmemorycategory", "info", "loadmodule", "profilebegin", "profileend", "resetmemorycategory", "setmemorycategory", "traceback"],
        _ => return None,
    })
}

fn datatype_members(dt: &str) -> Option<&'static [&'static str]> {
    Some(match dt {
        "Instance" => &["new", "fromExisting"],
        "Vector3" => &["new", "zero", "one", "xAxis", "yAxis", "zAxis", "FromAxis", "FromNormalId", "fromAxis", "fromNormalId"],
        "Vector2" => &["new", "zero", "one", "xAxis", "yAxis"],
        "CFrame" => &[
            "new", "identity", "Angles", "fromEulerAngles", "fromEulerAnglesXYZ",
            "fromEulerAnglesYXZ", "fromOrientation", "fromAxisAngle", "fromMatrix",
            "fromRotationBetweenVectors", "FromAxisAngle", "FromEulerAngles",
            "FromEulerAnglesXYZ", "FromEulerAnglesYXZ", "FromMatrix",
            "FromOrientation", "lookAt", "lookAlong",
        ],
        "UDim2" => &["new", "fromScale", "fromOffset"],
        "UDim" => &["new"],
        "Color3" => &["new", "fromRGB", "fromHSV", "fromHex", "toHSV"],
        "BrickColor" => &[
            "new", "palette", "random", "Random", "White", "Gray", "DarkGray",
            "Black", "Red", "Yellow", "Green", "Blue",
        ],
        "TweenInfo" => &["new"],
        "NumberRange" => &["new"],
        "NumberSequence" => &["new"],
        "NumberSequenceKeypoint" => &["new"],
        "ColorSequence" => &["new"],
        "ColorSequenceKeypoint" => &["new"],
        "Rect" => &["new"],
        "Ray" => &["new"],
        "RaycastParams" => &["new"],
        "OverlapParams" => &["new"],
        "Region3" => &["new"],
        "Region3int16" => &["new"],
        "Vector2int16" => &["new"],
        "Vector3int16" => &["new"],
        "PhysicalProperties" => &["new"],
        "DateTime" => &["now", "fromUnixTimestamp", "fromUnixTimestampMillis", "fromIsoDate", "fromUniversalTime", "fromLocalTime"],
        "Font" => &["new", "fromEnum", "fromId", "fromName"],
        "Random" => &["new"],
        "Axes" => &["new"],
        "Faces" => &["new"],
        "PathWaypoint" => &["new"],
        "Path2DControlPoint" => &["new"],
        "CatalogSearchParams" => &["new"],
        "DockWidgetPluginGuiInfo" => &["new"],
        "FloatCurveKey" => &["new"],
        "RotationCurveKey" => &["new"],
        "Content" => &["none", "fromUri", "fromAssetId", "fromObject"],
        "SecurityCapabilities" => &["new", "fromCurrent"],
        "SharedTable" => &["new", "clone", "cloneAndFreeze", "clear", "increment", "isFrozen", "size", "update"],
        _ => return None,
    })
}

/// Curated function signatures for signature help & hover docs.
fn builtin_signature(name: &str) -> Option<(&'static [&'static str], &'static str)> {
    Some(match name {
        "Instance.new" => (&["className: string", "parent: Instance?"], "Instance"),
        "Instance.fromExisting" => (&["instance: Instance"], "Instance"),
        "UDim2.new" => (&["xScale: number", "xOffset: number", "yScale: number", "yOffset: number"], "UDim2"),
        "UDim2.fromScale" => (&["xScale: number", "yScale: number"], "UDim2"),
        "UDim2.fromOffset" => (&["xOffset: number", "yOffset: number"], "UDim2"),
        "UDim.new" => (&["scale: number", "offset: number"], "UDim"),
        "Vector3.new" => (&["x: number?", "y: number?", "z: number?"], "Vector3"),
        "Vector2.new" => (&["x: number?", "y: number?"], "Vector2"),
        "CFrame.new" => (&["x: number", "y: number", "z: number"], "CFrame"),
        "CFrame.Angles" => (&["rx: number", "ry: number", "rz: number"], "CFrame"),
        "CFrame.lookAt" => (&["at: Vector3", "lookAt: Vector3", "up: Vector3?"], "CFrame"),
        "Color3.new" => (&["r: number?", "g: number?", "b: number?"], "Color3"),
        "Color3.fromRGB" => (&["r: number", "g: number", "b: number"], "Color3"),
        "Color3.fromHSV" => (&["h: number", "s: number", "v: number"], "Color3"),
        "Color3.fromHex" => (&["hex: string"], "Color3"),
        "TweenInfo.new" => (
            &[
                "time: number?",
                "easingStyle: Enum.EasingStyle?",
                "easingDirection: Enum.EasingDirection?",
                "repeatCount: number?",
                "reverses: boolean?",
                "delayTime: number?",
            ],
            "TweenInfo",
        ),
        "task.wait" => (&["duration: number?"], "number"),
        "task.spawn" => (&["f: (...any) -> ...any", "...: any"], "thread"),
        "task.defer" => (&["f: (...any) -> ...any", "...: any"], "thread"),
        "task.delay" => (&["duration: number", "f: (...any) -> ...any", "...: any"], "thread"),
        "task.cancel" => (&["thread: thread"], "()"),
        "string.format" => (&["formatString: string", "...: any"], "string"),
        "string.sub" => (&["s: string", "i: number", "j: number?"], "string"),
        "string.find" => (&["s: string", "pattern: string", "init: number?", "plain: boolean?"], "(number?, number?)"),
        "string.gsub" => (&["s: string", "pattern: string", "repl: string | table | function", "n: number?"], "(string, number)"),
        "string.rep" => (&["s: string", "n: number"], "string"),
        "string.split" => (&["s: string", "separator: string?"], "{string}"),
        "table.insert" => (&["t: {T}", "pos_or_value: number | T", "value: T?"], "()"),
        "table.remove" => (&["t: {T}", "pos: number?"], "T?"),
        "table.find" => (&["t: {T}", "value: T", "init: number?"], "number?"),
        "table.clone" => (&["t: T"], "T"),
        "table.concat" => (&["t: {string}", "sep: string?", "i: number?", "j: number?"], "string"),
        "table.pack" => (&["...: any"], "{ [number]: any, n: number }"),
        "table.unpack" => (&["t: {T}", "i: number?", "j: number?"], "...T"),
        "table.sort" => (&["t: {T}", "comp: ((T, T) -> boolean)?"], "()"),
        "math.clamp" => (&["x: number", "min: number", "max: number"], "number"),
        "math.lerp" => (&["a: number", "b: number", "t: number"], "number"),
        "math.random" => (&["m: number?", "n: number?"], "number"),
        "math.isnan" => (&["x: number"], "boolean"),
        "math.isinf" => (&["x: number"], "boolean"),
        "math.isfinite" => (&["x: number"], "boolean"),
        "vector.create" => (&["x: number", "y: number", "z: number?"], "vector"),
        "vector.magnitude" => (&["v: vector"], "number"),
        "vector.normalize" => (&["v: vector"], "vector"),
        "vector.dot" => (&["a: vector", "b: vector"], "number"),
        "vector.cross" => (&["a: vector", "b: vector"], "vector"),
        "vector.lerp" => (&["a: vector", "b: vector", "t: number"], "vector"),
        "debug.info" => (&["levelOrFn: number | function", "options: string"], "...any"),
        "debug.traceback" => (&["message: string?", "level: number?"], "string"),
        "pcall" => (&["f: (...any) -> ...any", "...: any"], "(boolean, ...any)"),
        "xpcall" => (&["f: (...any) -> ...any", "err: (any) -> any", "...: any"], "(boolean, ...any)"),
        "require" => (&["module: ModuleScript | string | number"], "any"),
        "print" => (&["...: any"], "()"),
        "warn" => (&["...: any"], "()"),
        "error" => (&["message: any", "level: number?"], "never"),
        "assert" => (&["value: T", "message: string?"], "T"),
        "pairs" => (&["t: {[K]: V}"], "iterator"),
        "ipairs" => (&["t: {V}"], "iterator"),
        "type" => (&["value: any"], "string"),
        "typeof" => (&["value: any"], "string"),
        "tonumber" => (&["value: any", "base: number?"], "number?"),
        "tostring" => (&["value: any"], "string"),
        // Common Roblox methods
        "GetService" => (&["className: string"], "Instance"),
        "WaitForChild" => (&["childName: string", "timeOut: number?"], "Instance?"),
        "FindFirstChild" => (&["name: string", "recursive: boolean?"], "Instance?"),
        "FindFirstChildOfClass" => (&["className: string"], "Instance?"),
        "FindFirstChildWhichIsA" => (&["className: string", "recursive: boolean?"], "Instance?"),
        "GetAttribute" => (&["attribute: string"], "any"),
        "SetAttribute" => (&["attribute: string", "value: any"], "()"),
        "IsA" => (&["className: string"], "boolean"),
        "Clone" => (&[], "Instance"),
        "Destroy" => (&[], "()"),
        "Connect" => (&["func: (...any) -> ()"], "RBXScriptConnection"),
        "Once" => (&["func: (...any) -> ()"], "RBXScriptConnection"),
        "Wait" => (&[], "...any"),
        "Create" => (&["instance: Instance", "tweenInfo: TweenInfo", "propertyTable: {[string]: any}"], "Tween"),
        "SendMessage" => (&["topic: string", "...: any"], "()"),
        _ => return None,
    })
}

// ------------------------------------------------------------------ reflection helpers

fn api_find_member<'a>(api: &'a Api, class: &'a str, member: &str) -> Option<(&'a str, &'a api::Member)> {
    let mut cur = Some(class);
    while let Some(cname) = cur {
        let c = api.classes.get(cname)?;
        if let Some(m) = c.members.get(member) {
            return Some((cname, m));
        }
        cur = c.superclass.as_deref();
    }
    None
}

fn dom_find_child(dom: &WeakDom, parent: Ref, name: &str) -> Option<(Ref, String)> {
    let inst = dom.get_by_ref(parent)?;
    for &c in inst.children() {
        if let Some(ci) = dom.get_by_ref(c) {
            if ci.name == name {
                return Some((c, ci.class.to_string()));
            }
        }
    }
    None
}

fn dom_find_service(dom: &WeakDom, service_class: &str) -> Option<Ref> {
    for &c in dom.root().children() {
        if let Some(ci) = dom.get_by_ref(c) {
            if ci.class.as_str() == service_class || ci.name == service_class {
                return Some(c);
            }
        }
    }
    None
}

// ------------------------------------------------------------------ token helpers

#[derive(Debug, Clone)]
struct STok {
    range: Range<usize>,
    kind: Tok,
    line: usize,
    col: usize,
}

fn sig_tokens(src: &str) -> Vec<STok> {
    let mut starts = vec![0usize];
    for (i, b) in src.bytes().enumerate() {
        if b == b'\n' {
            starts.push(i + 1);
        }
    }
    let pos_of = |byte: usize| -> (usize, usize) {
        let idx = match starts.binary_search(&byte) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        (idx + 1, byte.saturating_sub(starts[idx]) + 1)
    };
    let mut out = Vec::new();
    for (r, k) in tokenize(src) {
        if k == Tok::Comment {
            continue;
        }
        let s = &src[r.clone()];
        if k == Tok::Plain && s.trim().is_empty() {
            continue;
        }
        let (line, col) = pos_of(r.start);
        out.push(STok { range: r, kind: k, line, col });
    }
    out
}

fn is_ident(tok: &STok, src: &str) -> bool {
    if !matches!(tok.kind, Tok::Plain | Tok::Global) {
        return false;
    }
    let s = &src[tok.range.clone()];
    let mut cs = s.chars();
    let Some(first) = cs.next() else { return false };
    (first.is_ascii_alphabetic() || first == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn unquote_string(s: &str) -> Option<&str> {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        Some(&s[1..s.len() - 1])
    } else {
        None
    }
}

fn is_type_keyword(word: &str) -> bool {
    matches!(
        word,
        "any" | "boolean" | "number" | "string" | "nil" | "never" | "unknown" | "thread" | "buffer" | "vector" | "typeof"
    )
}

fn is_arrow_gt(toks: &[STok], src: &str, idx: usize) -> bool {
    idx > 0
        && &src[toks[idx].range.clone()] == ">"
        && &src[toks[idx - 1].range.clone()] == "-"
        && toks[idx - 1].range.end == toks[idx].range.start
}

fn is_arrow_dash(toks: &[STok], src: &str, idx: usize) -> bool {
    &src[toks[idx].range.clone()] == "-"
        && toks.get(idx + 1).is_some_and(|nt| {
            &src[nt.range.clone()] == ">" && toks[idx].range.end == nt.range.start
        })
}

/// True when `toks[idx]` is a standalone `=` (not part of `==`, `~=`, `<=`, `>=`).
fn is_single_eq(toks: &[STok], src: &str, idx: usize) -> bool {
    let Some(t) = toks.get(idx) else { return false };
    if &src[t.range.clone()] != "=" {
        return false;
    }
    let prev_adj = idx > 0
        && toks[idx - 1].range.end == t.range.start
        && matches!(&src[toks[idx - 1].range.clone()], "=" | "~" | "<" | ">" | "+" | "-" | "*" | "/" | "%" | "^" | ".");
    let next_adj = toks
        .get(idx + 1)
        .is_some_and(|nt| nt.range.start == t.range.end && &src[nt.range.clone()] == "=");
    !prev_adj && !next_adj
}

/// Skips an optional Luau generic parameter list `<T, U...>` starting at `k`.
fn skip_generic_params(toks: &[STok], src: &str, mut k: usize) -> usize {
    if !toks.get(k).is_some_and(|t| &src[t.range.clone()] == "<") {
        return k;
    }
    let mut depth = 0i32;
    while let Some(t) = toks.get(k) {
        let s = &src[t.range.clone()];
        if s == "<" {
            depth += 1;
        } else if s == ">" && !is_arrow_gt(toks, src, k) {
            depth -= 1;
            k += 1;
            if depth <= 0 {
                break;
            }
            continue;
        }
        k += 1;
    }
    k
}

/// Skip a call or index including any assertions inside its arguments.
fn skip_balanced(toks: &[STok], src: &str, mut i: usize, open: &str, close: &str) -> usize {
    let mut depth = 0;
    while let Some(t) = toks.get(i) {
        i += 1;
        let text = &src[t.range.clone()];
        if text == open {
            depth += 1;
        } else if text == close {
            depth -= 1;
            if depth == 0 {
                break;
            }
        }
    }
    i
}

/// Skips a Luau type annotation starting right after `:` until one of `stop_words`
/// at bracket depth 0 (or a non-continuing newline).
fn skip_type_annotation_until(toks: &[STok], src: &str, mut k: usize, stop_words: &[&str]) -> usize {
    let mut td = 0i32;
    while let Some(tt) = toks.get(k) {
        let ts = &src[tt.range.clone()];
        match ts {
            "(" | "{" | "<" => td += 1,
            ")" | "}" => {
                if td > 0 {
                    td -= 1;
                } else {
                    break;
                }
            }
            ">" if !is_arrow_gt(toks, src, k) => {
                if td > 0 {
                    td -= 1;
                } else {
                    break;
                }
            }
            _ if td == 0 && stop_words.contains(&ts) => break,
            _ => {
                if td == 0
                    && k > 0
                    && toks[k].line > toks[k - 1].line
                    && !matches!(ts, "|" | "&" | "?" | ".")
                    && !is_arrow_dash(toks, src, k)
                    && !matches!(&src[toks[k - 1].range.clone()], "|" | "&" | ":" | "::")
                    && !is_arrow_gt(toks, src, k - 1)
                {
                    break;
                }
            }
        }
        k += 1;
    }
    k
}

/// Parses a function parameter list `(a: T, b: U)` starting at `k` (after optional `<T>`).
fn parse_fn_params(toks: &[STok], src: &str, mut k: usize) -> (Vec<usize>, usize) {
    let mut params = Vec::new();
    k = skip_generic_params(toks, src, k);
    if toks.get(k).is_some_and(|t| &src[t.range.clone()] == "(") {
        k += 1;
        let mut colon_skip = false;
        let mut pd = 0i32;
        while let Some(pt) = toks.get(k) {
            let ps = &src[pt.range.clone()];
            if ps == ")" && pd == 0 {
                k += 1;
                break;
            }
            if ps == "(" || ps == "{" || ps == "<" {
                pd += 1;
            } else if ps == ")" || ps == "}" || (ps == ">" && !is_arrow_gt(toks, src, k)) {
                pd = (pd - 1).max(0);
            } else if ps == "," && pd == 0 {
                colon_skip = false;
            } else if ps == ":" && pd == 0 {
                colon_skip = true;
            } else if !colon_skip && pd == 0 && is_ident(pt, src) {
                params.push(k);
            }
            k += 1;
        }
    }
    (params, k)
}

/// Resolve the simple annotation forms used by the editor without guessing
/// a particular member of a union or the result of a generic type function.
struct Annotations<'a> {
    src: &'a str,
    toks: &'a [STok],
    api: Option<&'a Api>,
    aliases: HashMap<&'a str, VarType>,
}

impl<'a> Annotations<'a> {
    fn text(&self, at: usize) -> Option<&str> {
        self.toks.get(at).map(|t| &self.src[t.range.clone()])
    }

    fn resolve(&self, at: usize) -> Option<VarType> {
        let array = self.text(at) == Some("{") && self.text(at + 2) == Some("}");
        let name = self.text(at + usize::from(array))?;
        let mut after = at + if array { 3 } else { 1 };
        if self.text(after) == Some("?") {
            after += 1;
        }
        if matches!(self.text(after), Some("." | "|" | "&" | "<" | "(")) {
            return None;
        }
        let ty = if let Some(alias) = self.aliases.get(name) {
            alias.clone()
        } else if self.api.is_some_and(|db| db.classes.contains_key(name)) {
            VarType::Instance { class: name.into(), dom_ref: None }
        } else if is_type_keyword(name) || datatype_members(name).is_some() {
            VarType::Annotated(name.into())
        } else {
            return None;
        };
        Some(if array { VarType::Array(Box::new(ty)) } else { ty })
    }

    fn define_alias(&mut self, name: &'a str, start: usize) {
        if let Some(ty) = self.resolve(start) {
            self.aliases.insert(name, ty);
        } else if self.text(start) == Some("{") {
            let mut fields = HashMap::new();
            let mut i = start + 1;
            while self.text(i + 1) == Some(":") && is_ident(&self.toks[i], self.src) {
                let field = self.src[self.toks[i].range.clone()].to_string();
                fields.insert(field, self.resolve(i + 2).unwrap_or(VarType::Unknown));
                i = skip_type_annotation_until(self.toks, self.src, i + 2, &[",", ";"]);
                if matches!(self.text(i), Some("," | ";")) {
                    i += 1;
                }
            }
            if !fields.is_empty()
                && self.text(i) == Some("}")
                && !matches!(self.text(i + 1), Some("|" | "&"))
            {
                self.aliases.insert(name, VarType::Record { name: name.into(), fields: fields.into() });
            }
        }
    }

    fn apply(&self, at: usize, inferred: VarType) -> VarType {
        match (self.resolve(at), inferred) {
            (Some(VarType::Instance { class, .. }), VarType::Instance { dom_ref, .. }) => {
                VarType::Instance { class, dom_ref }
            }
            (Some(ty), _) => ty,
            (None, ty) => ty,
        }
    }

    fn after_colon(&self, at: usize) -> Option<VarType> {
        if self.text(at) == Some(":") { self.resolve(at + 1) } else { None }
    }

    fn signature(&self, params: &[usize], after: usize) -> (Vec<String>, Option<Box<VarType>>) {
        let names = params.iter().map(|&at| {
            let name = &self.src[self.toks[at].range.clone()];
            match self.after_colon(at + 1) {
                Some(ty) => format!("{name}: {}", ty.label()),
                None => name.to_string(),
            }
        }).collect();
        (names, self.after_colon(after).map(Box::new))
    }

    fn bind_binding(
        &self,
        at: usize,
        depth: usize,
        kind: &str,
        is_param: bool,
        hovers: &mut Vec<(Range<usize>, HoverInfo)>,
    ) -> LocalBinding {
        let pt = &self.toks[at];
        let name = self.src[pt.range.clone()].to_string();
        let ty = self.after_colon(at + 1).unwrap_or(VarType::Unknown);
        hovers.push((pt.range.clone(), HoverInfo {
            title: format!("{kind} {name}: {}", ty.label()),
            detail: None,
            goto: Some(GotoTarget::Local { line: pt.line, col: pt.col }),
        }));
        LocalBinding {
            name, ty, line: pt.line, col: pt.col, span: pt.range.clone(),
            used: false, is_param, is_const: false, scope_depth: depth,
        }
    }

    fn bind_param(
        &self,
        at: usize,
        depth: usize,
        hovers: &mut Vec<(Range<usize>, HoverInfo)>,
    ) -> LocalBinding {
        self.bind_binding(at, depth, "parameter", true, hovers)
    }
}

// ------------------------------------------------------------------ main analyzer

pub fn analyze_script(
    src: &str,
    name: &str,
    dom: Option<&WeakDom>,
    script_ref: Option<Ref>,
) -> AnalysisResult {
    #[cfg(not(target_arch = "wasm32"))]
    let pending = super::luau::Worker::default().start(src, None, None);
    #[allow(unused_mut)]
    let mut result = analyze_local(src, name, dom, script_ref);
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(items) = pending.and_then(super::luau::Pending::wait) {
        result.merge_luau(src, items);
    }
    result
}

#[cfg(not(target_arch = "wasm32"))]
impl AnalysisResult {
    pub(super) fn merge_luau(&mut self, src: &str, items: Vec<rustudio_luau_analysis::Item>) {
        use rustudio_luau_analysis::Kind;
        let lines: Vec<_> = std::iter::once(0).chain(src.match_indices('\n').map(|(i, _)| i + 1)).collect();
        let offset = |(line, col): (usize, usize)| lines.get(line)?.checked_add(col);
        let mut hovers: HashMap<_, _> = self.hovers.iter().enumerate().map(|(i, (r, _))| (r.clone(), i)).collect();
        let symbols: HashMap<_, _> = self.symbols.iter().enumerate().map(|(i, s)| (s.span.clone(), i)).collect();
        let mut globals = HashSet::new();
        let mut errors = Vec::new();
        // A broken declaration (notably `local model::Model`) can be parsed
        // as an uninitialized local. Keep our recovery hint until it parses.
        let recovering = self.diags.iter().any(|d| d.severity == DiagSeverity::Error);
        let mut nocheck = false;
        for item in items {
            match item.kind {
                Kind::NoCheck => nocheck = true,
                Kind::UnknownGlobal => {
                    globals.insert((item.start.0 + 1, item.start.1 + 1));
                }
                Kind::Error if !recovering => {
                    errors.push(ScriptDiag {
                        severity: DiagSeverity::Error,
                        line: item.start.0 + 1,
                        col: item.start.1 + 1,
                        end_line: item.end.0 + 1,
                        end_col: item.end.1 + 1,
                        message: item.detail,
                    });
                }
                Kind::Local | Kind::Field => {
                    if recovering && item.detail == "nil" {
                        continue;
                    }
                    let (Some(start), Some(end)) = (offset(item.start), offset(item.end)) else { continue };
                    let range = start..end;
                    let Some(name) = src.get(range.clone()).filter(|s| !s.is_empty()) else { continue };
                    if let Some(&i) = symbols.get(&range) {
                        self.symbols[i].type_label.clone_from(&item.detail);
                    }
                    if let Some(&i) = hovers.get(&range) {
                        // Preserve API documentation, navigation and live instance information.
                        let hover = &mut self.hovers[i].1;
                        if item.kind == Kind::Local {
                            if let Some((prefix, _)) = hover.title.split_once(": ").filter(|(p, _)| !p.contains('(')) {
                                hover.title = format!("{prefix}: {}", item.detail);
                            } else if hover.title.contains("function ") {
                                hover.detail = Some(item.detail);
                            }
                        } else if let Some(prefix) = hover
                            .title
                            .strip_suffix(": property")
                            .or_else(|| hover.title.strip_suffix(": any"))
                        {
                            hover.title = format!("{prefix}: {}", item.detail);
                        }
                    } else {
                        let prefix = if item.kind == Kind::Local { "local " } else { "" };
                        hovers.insert(range.clone(), self.hovers.len());
                        self.hovers.push((range, HoverInfo {
                            title: format!("{prefix}{name}: {}", item.detail),
                            detail: None,
                            goto: None,
                        }));
                    }
                }
                _ => {}
            }
        }
        // Local scanning also visits type syntax. Only Luau can distinguish
        // a free global from a generic parameter or a refined binding.
        self.diags.retain(|d| !d.message.starts_with("Unknown global '")
            || (!nocheck && globals.contains(&(d.line, d.col))));
        self.diags.extend(errors);
        self.diags.sort_by_key(|d| (d.line, d.col, matches!(d.severity, DiagSeverity::Warning)));
        self.diags.dedup_by(|a, b| a.line == b.line && a.col == b.col && a.message == b.message);
    }
}

pub(super) fn analyze_local(
    src: &str,
    name: &str,
    dom: Option<&WeakDom>,
    script_ref: Option<Ref>,
) -> AnalysisResult {
    let mut diags = runtime::check_diagnostics(src, name);
    let api = api::get();
    let toks = sig_tokens(src);
    let globals_set: HashSet<&str> = LUAU_ROBLOX_GLOBALS.iter().copied().collect();

    let mut scopes: Vec<Vec<LocalBinding>> = vec![Vec::new()];
    let mut defined_globals: HashMap<String, VarType> = HashMap::new();
    let mut all_symbols: Vec<DeclSymbol> = Vec::new();
    let mut hovers: Vec<(Range<usize>, HoverInfo)> = Vec::new();
    let mut type_names: HashSet<String> = HashSet::new();

    // Track block depth & unreachable state per block.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum BlockKind {
        Chunk,
        Block,
        If,
        Table,
        Paren,
    }
    let mut block_stack: Vec<(BlockKind, bool)> = vec![(BlockKind::Chunk, false)];
    // Tracks active `if` constructs: `true` = expression-if (`if a then b else c`),
    // `false` = statement-if (`if a then ... end`).
    let mut if_stack: Vec<bool> = Vec::new();
    let mut prev_was_expr_else = false;
    let mut pending_block_vars: Vec<LocalBinding> = Vec::new();

    let pop_scope = |scopes: &mut Vec<Vec<LocalBinding>>,
                         all_symbols: &mut Vec<DeclSymbol>,
                         diags: &mut Vec<ScriptDiag>,
                         scope_end: usize| {
        if let Some(frame) = scopes.pop() {
            for b in frame {
                if !b.used && !b.name.starts_with('_') && !b.is_param {
                    diags.push(ScriptDiag {
                        severity: DiagSeverity::Warning,
                        line: b.line,
                        col: b.col,
                        end_line: b.line,
                        end_col: b.col + b.name.len(),
                        message: format!("Unused local variable '{}'", b.name),
                    });
                }
                all_symbols.push(DeclSymbol {
                    name: b.name,
                    line: b.line,
                    col: b.col,
                    span: b.span,
                    type_label: b.ty.label(),
                    return_type: match &b.ty {
                        VarType::Function { ret: Some(ty), .. } => Some(ty.label()),
                        _ => None,
                    },
                    params: match b.ty {
                        VarType::Function { params, .. } => Some(params),
                        _ => None,
                    },
                    scope_start: 0,
                    scope_end,
                });
            }
        }
    };

    let lookup_local = |scopes: &[Vec<LocalBinding>], name: &str| -> Option<(usize, usize)> {
        for (si, frame) in scopes.iter().enumerate().rev() {
            for (bi, b) in frame.iter().enumerate().rev() {
                if b.name == name {
                    return Some((si, bi));
                }
            }
        }
        None
    };

    let resolve_root_type = |word: &str, scopes: &[Vec<LocalBinding>],
                             globals: &HashMap<String, VarType>| -> (VarType, Option<GotoTarget>) {
        if let Some((si, bi)) = lookup_local(scopes, word) {
            let b = &scopes[si][bi];
            return (
                b.ty.clone(),
                Some(GotoTarget::Local { line: b.line, col: b.col }),
            );
        }
        if let Some(ty) = globals.get(word) {
            return (ty.clone(), None);
        }
        match word {
            "game" | "Game" => (
                VarType::Instance {
                    class: "DataModel".into(),
                    dom_ref: dom.map(|d| d.root_ref()),
                },
                None,
            ),
            "workspace" | "Workspace" => (
                VarType::Instance {
                    class: "Workspace".into(),
                    dom_ref: dom.and_then(|d| dom_find_service(d, "Workspace")),
                },
                dom.and_then(|d| dom_find_service(d, "Workspace")).map(GotoTarget::Instance),
            ),
            "script" => {
                let cls = dom
                    .and_then(|d| script_ref.and_then(|r| d.get_by_ref(r)))
                    .map(|i| i.class.to_string())
                    .unwrap_or_else(|| "Script".into());
                (
                    VarType::Instance { class: cls, dom_ref: script_ref },
                    script_ref.map(GotoTarget::Instance),
                )
            }
            "Enum" => (VarType::EnumRoot, None),
            w if library_members(w).is_some() => {
                // Map to static &'static str
                let lib = match w {
                    "math" => "math",
                    "string" => "string",
                    "table" => "table",
                    "task" => "task",
                    "coroutine" => "coroutine",
                    "bit32" => "bit32",
                    "buffer" => "buffer",
                    "vector" => "vector",
                    "os" => "os",
                    "utf8" => "utf8",
                    "debug" => "debug",
                    _ => "",
                };
                (VarType::Library(lib), None)
            }
            w if datatype_members(w).is_some() => {
                let dt = LUAU_ROBLOX_GLOBALS
                    .iter()
                    .copied()
                    .find(|&g| g == w)
                    .unwrap_or("Instance");
                (VarType::Datatype(dt), None)
            }
            _ => (VarType::Unknown, None),
        }
    };

    let mut annotations = Annotations { src, toks: &toks, api, aliases: HashMap::new() };

    // Infer the type of a simple RHS expression starting at `idx` (handles
    // `game:GetService("X")`, `Instance.new("X")`, `script.Parent`, `x.Y`,
    // `x:FindFirstChildOfClass("X")`, `x:WaitForChild("Y")`, `x:Clone()`, etc.).
    let infer_expr = |mut start: usize, scopes: &[Vec<LocalBinding>], annotations: &Annotations,
                      globals: &HashMap<String, VarType>| -> (VarType, usize) {
        let mut groups = 0;
        while toks.get(start).is_some_and(|t| &src[t.range.clone()] == "(") {
            groups += 1;
            start += 1;
        }
        let Some(first) = toks.get(start) else { return (VarType::Unknown, start) };
        let w = &src[first.range.clone()];
        if w == "function" {
            let (indices, after) = parse_fn_params(&toks, src, start + 1);
            let (params, ret) = annotations.signature(&indices, after);
            return (VarType::Function { params, ret }, after);
        }
        let mut cur = resolve_root_type(w, scopes, globals).0;
        let mut j = if w == "{" {
            skip_balanced(&toks, src, start, "{", "}")
        } else {
            start + 1
        };
        while let Some(op) = toks.get(j) {
            let ops = &src[op.range.clone()];
            if ops == "::" {
                cur = annotations.apply(j + 1, cur);
                j = skip_type_annotation_until(
                    &toks,
                    src,
                    j + 1,
                    &[
                        ",", ";", "=", "[", "]", ":", "::", "then", "do", "else", "elseif", "end",
                        "until", "in", "and", "or", "not", "local", "const", "return", "if",
                        "for", "while", "repeat", "function", "break", "continue", "export",
                        "+", "*", "/", "%", "^", "~",
                    ],
                );
                continue;
            }
            if ops == ")" && groups > 0 {
                groups -= 1;
                j += 1;
                continue;
            }
            if matches!(ops, "(" | "[") {
                let close = if ops == "(" { ")" } else { "]" };
                let index_is_valid = toks.get(j + 1).is_some_and(|t| t.kind != Tok::Str);
                j = skip_balanced(&toks, src, j, ops, close);
                cur = match (ops, cur) {
                    ("(", VarType::Function { ret: Some(ret), .. }) => *ret,
                    ("[", VarType::Array(element)) if index_is_valid => *element,
                    _ => VarType::Unknown,
                };
                continue;
            }
            if ops != "." && ops != ":" {
                break;
            }
            let Some(mem) = toks.get(j + 1) else { break };
            if !is_ident(mem, src) {
                break;
            }
            let mname = &src[mem.range.clone()];
            j += 2;
            // Handle call `(...)`
            let arg_str = if toks.get(j).is_some_and(|t| &src[t.range.clone()] == "(") {
                let s_arg = toks
                    .get(j + 1)
                    .filter(|t| t.kind == Tok::Str)
                    .and_then(|t| unquote_string(&src[t.range.clone()]));
                j = skip_balanced(&toks, src, j, "(", ")");
                Some(s_arg)
            } else {
                None
            };

            cur = match cur {
                VarType::Datatype("Instance") if ops == "." && mname == "new" => {
                    if let Some(Some(cls)) = arg_str {
                        VarType::Instance { class: cls.to_string(), dom_ref: None }
                    } else {
                        VarType::Instance { class: "Instance".into(), dom_ref: None }
                    }
                }
                VarType::Instance { class, dom_ref } => {
                    if ops == ":" {
                        match mname {
                            "GetService" | "FindService" => {
                                if let Some(Some(svc)) = arg_str {
                                    VarType::Instance {
                                        class: svc.to_string(),
                                        dom_ref: dom.and_then(|d| dom_find_service(d, svc)),
                                    }
                                } else {
                                    VarType::Unknown
                                }
                            }
                            "FindFirstChildOfClass" | "FindFirstChildWhichIsA" => {
                                if let Some(Some(cls)) = arg_str {
                                    let child_ref = dom.and_then(|d| {
                                        dom_ref.and_then(|pr| {
                                            d.get_by_ref(pr)?.children().iter().copied().find(|&c| {
                                                d.get_by_ref(c).is_some_and(|ci| ci.class.as_str() == cls)
                                            })
                                        })
                                    });
                                    VarType::Instance { class: cls.to_string(), dom_ref: child_ref }
                                } else {
                                    VarType::Unknown
                                }
                            }
                            "WaitForChild" | "FindFirstChild" => {
                                if let (Some(Some(cname)), Some(d), Some(pr)) = (arg_str, dom, dom_ref) {
                                    if let Some((cr, ccls)) = dom_find_child(d, pr, cname) {
                                        VarType::Instance { class: ccls, dom_ref: Some(cr) }
                                    } else {
                                        VarType::Instance { class: "Instance".into(), dom_ref: None }
                                    }
                                } else {
                                    VarType::Instance { class: "Instance".into(), dom_ref: None }
                                }
                            }
                            "Clone" => VarType::Instance { class, dom_ref },
                            _ => VarType::Unknown,
                        }
                    } else if mname == "Parent" {
                        if let (Some(d), Some(pr)) = (dom, dom_ref) {
                            if let Some(inst) = d.get_by_ref(pr) {
                                let parent_ref = inst.parent();
                                if let Some(pinst) = d.get_by_ref(parent_ref) {
                                    VarType::Instance {
                                        class: pinst.class.to_string(),
                                        dom_ref: Some(parent_ref),
                                    }
                                } else {
                                    VarType::Instance { class: "Instance".into(), dom_ref: None }
                                }
                            } else {
                                VarType::Unknown
                            }
                        } else {
                            VarType::Instance { class: "Instance".into(), dom_ref: None }
                        }
                    } else if let Some(vc) = api.and_then(|a| a.prop_value_class(&class, mname)) {
                        let child_ref = if let (Some(d), Some(pr)) = (dom, dom_ref) {
                            dom_find_child(d, pr, mname).map(|(r, _)| r)
                        } else {
                            None
                        };
                        VarType::Instance { class: vc.to_string(), dom_ref: child_ref }
                    } else if let (Some(d), Some(pr)) = (dom, dom_ref) {
                        if let Some((cr, ccls)) = dom_find_child(d, pr, mname) {
                            VarType::Instance { class: ccls, dom_ref: Some(cr) }
                        } else {
                            VarType::Unknown
                        }
                    } else {
                        VarType::Unknown
                    }
                }
                VarType::Record { fields, .. } if ops == "." => {
                    fields.get(mname).cloned().unwrap_or(VarType::Unknown)
                }
                VarType::EnumRoot if ops == "." => VarType::EnumType(mname.to_string()),
                _ => VarType::Unknown,
            };
        }
        (cur, j)
    };

    // Walk token stream!
    let mut i = 0usize;
    let n = toks.len();
    let mut in_type_annotation = false;
    let mut type_brace_depth = 0i32;

    while i < n {
        let tok = &toks[i];
        let w = &src[tok.range.clone()];

        // Skip Luau type annotations (`:: T`, `: T` after parameter/local/return).
        if in_type_annotation {
            let arrow_gt = is_arrow_gt(&toks, src, i);
            let arrow_dash = is_arrow_dash(&toks, src, i);
            let is_concat_dots = w == "."
                && toks.get(i + 1).is_some_and(|nt| {
                    &src[nt.range.clone()] == "." && tok.range.end == nt.range.start
                })
                && !toks.get(i + 2).is_some_and(|nt| {
                    &src[nt.range.clone()] == "." && toks[i + 1].range.end == nt.range.start
                })
                && !(i > 0
                    && &src[toks[i - 1].range.clone()] == "."
                    && toks[i - 1].range.end == tok.range.start);
            match w {
                "{" | "(" | "<" => type_brace_depth += 1,
                "}" | ")" => {
                    if type_brace_depth > 0 {
                        type_brace_depth -= 1;
                        i += 1;
                        continue;
                    } else {
                        in_type_annotation = false;
                    }
                }
                "]" => {
                    if type_brace_depth == 0 {
                        in_type_annotation = false;
                    }
                }
                ">" if !arrow_gt => {
                    if type_brace_depth > 0 {
                        type_brace_depth -= 1;
                        i += 1;
                        continue;
                    } else {
                        in_type_annotation = false;
                    }
                }
                "=" | "," | ";" | "do" | "then" | "in" | "end" | "else" | "elseif" | "until"
                | "local" | "const" | "return" | "if" | "for" | "while" | "repeat" | "function"
                | "break" | "continue" | "export" | "and" | "or" | "not"
                | "+" | "*" | "/" | "%" | "^" | "~" => {
                    if type_brace_depth == 0 {
                        in_type_annotation = false;
                    }
                }
                "-" if !arrow_dash => {
                    if type_brace_depth == 0 {
                        in_type_annotation = false;
                    }
                }
                "." if is_concat_dots => {
                    if type_brace_depth == 0 {
                        in_type_annotation = false;
                    }
                }
                _ => {
                    // End type annotation on newline when not inside braces/parens
                    // and not continuing with `|` / `&` / `->` / `?` / `.`.
                    if type_brace_depth == 0
                        && i > 0
                        && tok.line > toks[i - 1].line
                        && !matches!(w, "|" | "&" | "?" | ".")
                        && !arrow_dash
                        && !matches!(&src[toks[i - 1].range.clone()], "|" | "&" | ":" | "::")
                        && !is_arrow_gt(&toks, src, i - 1)
                    {
                        in_type_annotation = false;
                    } else {
                        i += 1;
                        continue;
                    }
                }
            }
            if in_type_annotation {
                i += 1;
                continue;
            }
        }

        let was_expr_else = std::mem::take(&mut prev_was_expr_else);

        // Check unreachable code after `break`/`continue` in the same block.
        if let Some((BlockKind::Block | BlockKind::If | BlockKind::Chunk, true)) = block_stack.last() {
            if !matches!(w, "end" | "else" | "elseif" | "until" | ";" | ")" | "}" | "]") {
                // Report once per unreachable block.
                if let Some(top) = block_stack.last_mut() {
                    top.1 = false;
                }
                diags.push(ScriptDiag {
                    severity: DiagSeverity::Warning,
                    line: tok.line,
                    col: tok.col,
                    end_line: tok.line,
                    end_col: tok.col + w.len(),
                    message: "Unreachable code after return/break/continue".into(),
                });
            }
        }

        // Luau attributes: `@native`, `@checked`, `@deprecated`, `@[native, ...]`
        if w == "@" {
            if toks.get(i + 1).is_some_and(|t| &src[t.range.clone()] == "[") {
                let mut k = i + 2;
                let mut bd = 1i32;
                while let Some(at) = toks.get(k) {
                    match &src[at.range.clone()] {
                        "[" => bd += 1,
                        "]" => {
                            bd -= 1;
                            k += 1;
                            if bd <= 0 {
                                break;
                            }
                            continue;
                        }
                        _ => {}
                    }
                    k += 1;
                }
                i = k;
                continue;
            } else if toks.get(i + 1).is_some_and(|t| is_ident(t, src)) {
                i += 2;
                continue;
            }
        }

        if w == "::" {
            in_type_annotation = true;
            type_brace_depth = 0;
            i += 1;
            continue;
        }

        // Skip member names after `.` or `:` even if they happen to be contextual
        // keywords (`t.continue`, `t.type`, `t.const`, `t.export`).
        let after_member = i > 0
            && matches!(&src[toks[i - 1].range.clone()], "." | ":");
        if after_member {
            i += 1;
            continue;
        }

        // `type Foo = ...` / `export type Foo = ...` / `[export] type function Foo(...)`
        let is_export_type = w == "export"
            && toks.get(i + 1).is_some_and(|t| &src[t.range.clone()] == "type");
        if w == "type" || is_export_type {
            let type_idx = if is_export_type { i + 1 } else { i };
            if toks.get(type_idx + 1).is_some_and(|t| &src[t.range.clone()] == "function") {
                // `type function Name(a, b) ... end` — advance to `function` so the
                // function handler opens its block/scope cleanly.
                if let Some(fn_tok) = toks.get(type_idx + 2).filter(|t| is_ident(t, src)) {
                    type_names.insert(src[fn_tok.range.clone()].to_string());
                }
                i = type_idx + 1;
                continue;
            }
            if toks.get(type_idx + 1).is_some_and(|t| is_ident(t, src))
                && toks
                    .get(type_idx + 2)
                    .is_some_and(|t| matches!(&src[t.range.clone()], "=" | "<"))
            {
                let name_idx = type_idx + 1;
                let name = &src[toks[name_idx].range.clone()];
                type_names.insert(name.to_string());
                if annotations.text(name_idx + 1) == Some("=") {
                    annotations.define_alias(name, name_idx + 2);
                }
                let mut k = name_idx + 1;
                let mut bd = 0i32;
                while k < n {
                    let kw = &src[toks[k].range.clone()];
                    let arrow_gt = is_arrow_gt(&toks, src, k);
                    if bd == 0 && kw == ";" {
                        k += 1;
                        break;
                    }
                    match kw {
                        "{" | "(" | "<" => bd += 1,
                        "}" | ")" => bd = (bd - 1).max(0),
                        ">" if !arrow_gt => bd = (bd - 1).max(0),
                        _ => {}
                    }
                    if bd == 0
                        && k > name_idx + 1
                        && toks[k].line > toks[k - 1].line
                        && !matches!(kw, "|" | "&")
                        && !is_arrow_dash(&toks, src, k)
                        && !matches!(&src[toks[k - 1].range.clone()], "|" | "&" | "=")
                        && !is_arrow_gt(&toks, src, k - 1)
                    {
                        break;
                    }
                    k += 1;
                }
                i = k;
                continue;
            }
        }

        // `export local ...` / `export const ...` / `export function ...`
        if w == "export"
            && toks.get(i + 1).is_some_and(|t| {
                matches!(&src[t.range.clone()], "local" | "const" | "function" | "@")
            })
        {
            i += 1;
            continue;
        }

        // Track block structure for lexical scopes.
        match (tok.kind, w) {
            (Tok::Op, "{") => {
                block_stack.push((BlockKind::Table, false));
                i += 1;
                continue;
            }
            (Tok::Op, "}") => {
                if matches!(block_stack.last(), Some((BlockKind::Table, _))) {
                    block_stack.pop();
                }
                i += 1;
                continue;
            }
            (Tok::Op, "(") => {
                block_stack.push((BlockKind::Paren, false));
                i += 1;
                continue;
            }
            (Tok::Op, ")") => {
                if matches!(block_stack.last(), Some((BlockKind::Paren, _))) {
                    block_stack.pop();
                }
                i += 1;
                continue;
            }
            (Tok::Keyword, "if") => {
                let prev_w = i.checked_sub(1).map(|p| &src[toks[p].range.clone()]);
                let is_expr_if = was_expr_else
                    || matches!(
                        prev_w,
                        Some(
                            "=" | "return" | "and" | "or" | "not" | "(" | "[" | "," | "{"
                                | "+" | "-" | "*" | "/" | "%" | "^" | "#" | "<" | ">" | "~"
                                | "." | ".."
                        )
                    )
                    || (prev_w == Some("then") && if_stack.last() == Some(&true));
                if_stack.push(is_expr_if);
                i += 1;
                continue;
            }
            (Tok::Keyword, "then") => {
                if if_stack.last() == Some(&true) {
                    // Luau `if cond then a else b` expression — does not open a block/scope.
                    i += 1;
                    continue;
                }
                block_stack.push((BlockKind::If, false));
                let mut new_scope = Vec::new();
                if !pending_block_vars.is_empty() {
                    let depth = scopes.len() + 1;
                    for mut b in pending_block_vars.drain(..) {
                        b.scope_depth = depth;
                        new_scope.push(b);
                    }
                }
                scopes.push(new_scope);
                i += 1;
                continue;
            }
            (Tok::Keyword, "do" | "repeat") => {
                block_stack.push((BlockKind::Block, false));
                let mut new_scope = Vec::new();
                if w == "do" && !pending_block_vars.is_empty() {
                    let depth = scopes.len() + 1;
                    for mut b in pending_block_vars.drain(..) {
                        b.scope_depth = depth;
                        new_scope.push(b);
                    }
                }
                scopes.push(new_scope);
                i += 1;
                continue;
            }
            (Tok::Keyword, "else") => {
                if if_stack.last() == Some(&true) {
                    if_stack.pop();
                    prev_was_expr_else = true;
                    i += 1;
                    continue;
                }
                if scopes.len() > 1 {
                    pop_scope(&mut scopes, &mut all_symbols, &mut diags, tok.range.start);
                }
                if let Some(top) = block_stack.last_mut() {
                    top.1 = false;
                }
                scopes.push(Vec::new());
                i += 1;
                continue;
            }
            (Tok::Keyword, "elseif") => {
                if if_stack.last() == Some(&true) {
                    // Expression `elseif` stays inside the same expression-if.
                    i += 1;
                    continue;
                }
                if scopes.len() > 1 {
                    pop_scope(&mut scopes, &mut all_symbols, &mut diags, tok.range.start);
                }
                if matches!(block_stack.last(), Some((BlockKind::If | BlockKind::Block, _))) {
                    block_stack.pop();
                }
                i += 1;
                continue;
            }
            (Tok::Keyword, "end" | "until") => {
                if scopes.len() > 1 {
                    pop_scope(&mut scopes, &mut all_symbols, &mut diags, tok.range.end);
                }
                if let Some((kind, _)) = block_stack.last().copied() {
                    if matches!(kind, BlockKind::Block | BlockKind::If) {
                        block_stack.pop();
                        if kind == BlockKind::If && if_stack.last() == Some(&false) {
                            if_stack.pop();
                        }
                    }
                }
                i += 1;
                continue;
            }
            (Tok::Keyword, "return" | "break" | "continue") => {
                // Mark unreachable only once the statement's expression ends (skip return expr).
                if w != "return" {
                    if let Some(top) = block_stack.last_mut() {
                        if matches!(top.0, BlockKind::Block | BlockKind::If | BlockKind::Chunk) {
                            top.1 = true;
                        }
                    }
                }
                i += 1;
                continue;
            }
            (Tok::Keyword, "local" | "const") => {
                let is_const = w == "const";
                let is_exported = i > 0 && &src[toks[i - 1].range.clone()] == "export";
                let decl_kw = if is_exported {
                    if is_const { "export const" } else { "export local" }
                } else if is_const {
                    "const"
                } else {
                    "local"
                };
                // `local function foo(a, b)` / `const function foo<T>(a: T, b)`
                if toks.get(i + 1).is_some_and(|t| &src[t.range.clone()] == "function") {
                    if let Some(fn_tok) = toks.get(i + 2).filter(|t| is_ident(t, src)) {
                        let fn_name = src[fn_tok.range.clone()].to_string();
                        let (param_toks, k) = parse_fn_params(&toks, src, i + 3);
                        let (params, ret) = annotations.signature(&param_toks, k);
                        let ty = VarType::Function { params: params.clone(), ret };
                        let depth = scopes.len();
                        hovers.push((
                            fn_tok.range.clone(),
                            HoverInfo {
                                title: format!("{decl_kw} function {fn_name}({})", params.join(", ")),
                                detail: None,
                                goto: Some(GotoTarget::Local { line: fn_tok.line, col: fn_tok.col }),
                            },
                        ));
                        if let Some(frame) = scopes.last_mut() {
                            frame.push(LocalBinding {
                                name: fn_name,
                                line: fn_tok.line,
                                col: fn_tok.col,
                                span: fn_tok.range.clone(),
                                ty,
                                used: is_exported,
                                is_param: false,
                                is_const,
                                scope_depth: depth,
                            });
                        }
                        block_stack.push((BlockKind::Block, false));
                        let fn_scope = param_toks.into_iter()
                            .map(|at| annotations.bind_param(at, depth + 1, &mut hovers))
                            .collect();
                        scopes.push(fn_scope);
                        i = k;
                        // Skip optional return type `: T`
                        if toks.get(i).is_some_and(|t| &src[t.range.clone()] == ":") {
                            in_type_annotation = true;
                            type_brace_depth = 0;
                            i += 1;
                        }
                        continue;
                    }
                }

                // `local a, b = expr` / `const a, b = expr` / `if const x = expr then`
                let is_cond_binding = i > 0
                    && matches!(&src[toks[i - 1].range.clone()], "if" | "elseif" | "while");
                let mut decls = Vec::new();
                let mut k = i + 1;
                while let Some(dt) = toks.get(k) {
                    if !is_ident(dt, src) {
                        break;
                    }
                    k += 1;
                    let mut annotation = None;
                    if toks.get(k).is_some_and(|t| matches!(&src[t.range.clone()], ":" | "::")) {
                        let sep = &toks[k];
                        if &src[sep.range.clone()] == "::" {
                            if let Some(error) = diags.iter_mut().find(|d| {
                                d.severity == DiagSeverity::Error && d.line == sep.line && d.col == sep.col
                            }) {
                                error.message = "Use a single ':' to declare a variable's type. Use '::' after a value to assert its type.".into();
                            }
                        }
                        annotation = Some(k + 1);
                        k = skip_type_annotation_until(&toks, src, k + 1, &[",", "=", ";", "then", "do"]);
                    }
                    decls.push((dt.clone(), annotation));
                    if toks.get(k).is_some_and(|t| &src[t.range.clone()] == ",") {
                        k += 1;
                    } else {
                        break;
                    }
                }
                let has_eq = is_single_eq(&toks, src, k);
                // Evaluate initializers in the enclosing scope before declaring any names.
                let mut rhs = has_eq.then_some(k + 1);
                let mut bindings = Vec::with_capacity(decls.len());
                let depth = scopes.len();
                for (dt, annotation) in decls {
                    let dname = src[dt.range.clone()].to_string();
                    let mut ty = VarType::Unknown;
                    if let Some(start) = rhs {
                        let (inferred, end) = infer_expr(start, &scopes, &annotations, &defined_globals);
                        ty = inferred;
                        rhs = (annotations.text(end) == Some(",")).then_some(end + 1);
                    }
                    if let Some(at) = annotation {
                        ty = annotations.apply(at, ty);
                    }
                    hovers.push((
                        dt.range.clone(),
                        HoverInfo {
                            title: format!("{decl_kw} {dname}: {}", ty.label()),
                            detail: None,
                            goto: Some(GotoTarget::Local { line: dt.line, col: dt.col }),
                        },
                    ));
                    let binding = LocalBinding {
                        name: dname,
                        line: dt.line,
                        col: dt.col,
                        span: dt.range,
                        ty,
                        used: is_exported,
                        is_param: false,
                        is_const,
                        scope_depth: depth,
                    };
                    bindings.push(binding);
                }
                if is_cond_binding {
                    pending_block_vars.extend(bindings);
                } else if let Some(frame) = scopes.last_mut() {
                    frame.extend(bindings);
                }
                i = if has_eq { k + 1 } else { k };
                continue;
            }
            (Tok::Keyword, "function") => {
                // Non-local `function foo(a, b)`, `export function foo(a, b)`, `function T:m(a)`, or anonymous `function(a, b)`
                let is_exported = i > 0 && &src[toks[i - 1].range.clone()] == "export";
                let mut k = i + 1;
                while let Some(t) = toks.get(k) {
                    let s = &src[t.range.clone()];
                    if is_ident(t, src) || s == "." || s == ":" {
                        k += 1;
                    } else {
                        break;
                    }
                }
                let name_end = k;
                let (param_toks, k) = parse_fn_params(&toks, src, name_end);
                // Plain `function foo(...)` or `export function foo(...)`.
                if name_end == i + 2 {
                    if let Some(fn_tok) = toks.get(i + 1).filter(|t| is_ident(t, src)) {
                        let fn_name = src[fn_tok.range.clone()].to_string();
                        let (params, ret) = annotations.signature(&param_toks, k);
                        let ty = VarType::Function { params: params.clone(), ret: ret.clone() };
                        if is_exported {
                            let depth = scopes.len();
                            hovers.push((
                                fn_tok.range.clone(),
                                HoverInfo {
                                    title: format!("export function {fn_name}({})", params.join(", ")),
                                    detail: None,
                                    goto: Some(GotoTarget::Local { line: fn_tok.line, col: fn_tok.col }),
                                },
                            ));
                            if let Some(frame) = scopes.last_mut() {
                                frame.push(LocalBinding {
                                    name: fn_name,
                                    line: fn_tok.line,
                                    col: fn_tok.col,
                                    span: fn_tok.range.clone(),
                                    ty,
                                    used: true,
                                    is_param: false,
                                    is_const: true,
                                    scope_depth: depth,
                                });
                            }
                        } else {
                            let type_label = ty.label();
                            defined_globals.insert(fn_name.clone(), ty);
                            hovers.push((
                                fn_tok.range.clone(),
                                HoverInfo {
                                    title: format!("function {fn_name}({})", params.join(", ")),
                                    detail: None,
                                    goto: Some(GotoTarget::Local { line: fn_tok.line, col: fn_tok.col }),
                                },
                            ));
                            all_symbols.push(DeclSymbol {
                                name: fn_name,
                                line: fn_tok.line,
                                col: fn_tok.col,
                                span: fn_tok.range.clone(),
                                type_label,
                                return_type: ret.map(|t| t.label()),
                                params: Some(params),
                                scope_start: 0,
                                scope_end: src.len(),
                            });
                        }
                    }
                }
                block_stack.push((BlockKind::Block, false));
                let depth = scopes.len() + 1;
                let mut fn_scope = Vec::new();
                // Method syntax `function T:m(...)` implicitly binds `self`.
                if toks.get(i + 1..name_end).is_some_and(|sl| sl.iter().any(|t| &src[t.range.clone()] == ":")) {
                    fn_scope.push(LocalBinding {
                        name: "self".into(),
                        line: tok.line,
                        col: tok.col,
                        span: tok.range.clone(),
                        ty: VarType::Unknown,
                        used: true,
                        is_param: true,
                        is_const: false,
                        scope_depth: depth,
                    });
                }
                for at in param_toks {
                    fn_scope.push(annotations.bind_param(at, depth, &mut hovers));
                }
                scopes.push(fn_scope);
                i = k;
                if toks.get(i).is_some_and(|t| &src[t.range.clone()] == ":") {
                    in_type_annotation = true;
                    type_brace_depth = 0;
                    i += 1;
                }
                continue;
            }
            (Tok::Keyword, "for") => {
                // `for i = 1, 10 do` or `for k: K, v: V in pairs(t) do`
                let mut vars = Vec::new();
                let mut k = i + 1;
                while let Some(vt) = toks.get(k) {
                    if !is_ident(vt, src) {
                        break;
                    }
                    vars.push(k);
                    k += 1;
                    if toks.get(k).is_some_and(|t| &src[t.range.clone()] == ":") {
                        k = skip_type_annotation_until(&toks, src, k + 1, &[",", "=", "in", "do"]);
                    }
                    if toks.get(k).is_some_and(|t| &src[t.range.clone()] == ",") {
                        k += 1;
                    } else {
                        break;
                    }
                }
                // Queue loop variables so `do` opens their loop-scoped frame.
                let depth = scopes.len() + 1;
                for at in vars {
                    pending_block_vars.push(annotations.bind_binding(at, depth, "local", false, &mut hovers));
                }
                i = k;
                continue;
            }
            _ => {}
        }

        // Identifier reference & member chain validation!
        if is_ident(tok, src) {
            // Skip table constructor keys (`{ Cover = 0.85 }`)
            let in_table = matches!(block_stack.last(), Some((BlockKind::Table, _)));
            let is_table_key = in_table && is_single_eq(&toks, src, i + 1);
            if is_table_key {
                i += 1;
                continue;
            }

            // Mark local as used, or flag undefined global!
            if let Some((si, bi)) = lookup_local(&scopes, w) {
                scopes[si][bi].used = true;
                let b = &scopes[si][bi];
                let kw = if b.is_const { "const" } else { "local" };
                hovers.push((
                    tok.range.clone(),
                    HoverInfo {
                        title: format!("{kw} {}: {}", b.name, b.ty.label()),
                        detail: Some(format!("Defined at line {}", b.line)),
                        goto: Some(GotoTarget::Local { line: b.line, col: b.col }),
                    },
                ));
            } else if !globals_set.contains(w)
                && !defined_globals.contains_key(w)
                && !type_names.contains(w)
                && !is_type_keyword(w)
            {
                // Only flag as undefined global if it isn't being assigned as a new global (`foo = 1` or `a, b = 1, 2`).
                let is_assign = if is_single_eq(&toks, src, i + 1) {
                    true
                } else if toks.get(i + 1).is_some_and(|t| &src[t.range.clone()] == ",") {
                    let mut m = i + 2;
                    let mut found_eq = false;
                    while let Some(mt) = toks.get(m) {
                        if mt.line != tok.line || !is_ident(mt, src) {
                            break;
                        }
                        m += 1;
                        if is_single_eq(&toks, src, m) {
                            found_eq = true;
                            break;
                        }
                        if toks.get(m).is_some_and(|t| &src[t.range.clone()] == ",") {
                            m += 1;
                        } else {
                            break;
                        }
                    }
                    found_eq
                } else {
                    false
                };
                if is_assign {
                    defined_globals.insert(w.to_string(), VarType::Unknown);
                } else {
                    diags.push(ScriptDiag {
                        severity: DiagSeverity::Warning,
                        line: tok.line,
                        col: tok.col,
                        end_line: tok.line,
                        end_col: tok.col + w.len(),
                        message: format!("Unknown global '{w}'"),
                    });
                }
            } else if let Some((params, ret)) = builtin_signature(w) {
                hovers.push((
                    tok.range.clone(),
                    HoverInfo {
                        title: format!("{w}({}) -> {ret}", params.join(", ")),
                        detail: Some("Luau / Roblox global".into()),
                        goto: None,
                    },
                ));
            }

            // Walk member chain `root.A.B:C(...)` and validate against Reflection + live DOM!
            let (mut cur, _) = resolve_root_type(w, &scopes, &defined_globals);
            let mut j = i + 1;
            while let Some(op) = toks.get(j) {
                let ops = &src[op.range.clone()];
                match (ops, &cur) {
                    ("[", VarType::Array(element)) if toks.get(j + 1).is_some_and(|t| t.kind != Tok::Str) => {
                        j = skip_balanced(&toks, src, j, "[", "]");
                        cur = *element.clone();
                        continue;
                    }
                    ("(", VarType::Function { ret: Some(ret), .. }) => {
                        j = skip_balanced(&toks, src, j, "(", ")");
                        cur = *ret.clone();
                        continue;
                    }
                    _ => {}
                }
                if ops != "." && ops != ":" {
                    break;
                }
                let Some(mem) = toks.get(j + 1) else { break };
                if !is_ident(mem, src) {
                    break;
                }
                let mname = &src[mem.range.clone()];
                let next_is_call = toks.get(j + 2).is_some_and(|t| {
                    matches!(&src[t.range.clone()], "(" | "{") || t.kind == Tok::Str
                });
                let str_arg = if toks.get(j + 2).is_some_and(|t| &src[t.range.clone()] == "(") {
                    toks.get(j + 3)
                        .filter(|t| t.kind == Tok::Str)
                        .and_then(|t| unquote_string(&src[t.range.clone()]))
                } else {
                    None
                };

                let next_cur = match &cur {
                    VarType::Record { name, fields } if ops == "." => {
                        let Some(field) = fields.get(mname) else { break };
                        hovers.push((mem.range.clone(), HoverInfo {
                            title: format!("{name}.{mname}: {}", field.label()),
                            detail: None,
                            goto: None,
                        }));
                        field.clone()
                    }
                    VarType::Instance { class, dom_ref } => {
                        if ops == ":" {
                            if let Some((owner_cls, m)) = api.and_then(|a| api_find_member(a, class, mname)) {
                                if m.deprecated {
                                    diags.push(ScriptDiag {
                                        severity: DiagSeverity::Warning,
                                        line: mem.line,
                                        col: mem.col,
                                        end_line: mem.line,
                                        end_col: mem.col + mname.len(),
                                        message: format!("'{class}:{mname}' is deprecated"),
                                    });
                                }
                                let sig = builtin_signature(mname)
                                    .map(|(ps, ret)| format!("{owner_cls}:{mname}({}) -> {ret}", ps.join(", ")))
                                    .unwrap_or_else(|| format!("{owner_cls}:{mname}()"));
                                hovers.push((
                                    mem.range.clone(),
                                    HoverInfo {
                                        title: sig,
                                        detail: Some(format!("{} on {owner_cls}", m.kind.label())),
                                        goto: None,
                                    },
                                ));
                            } else if api.is_some() && class != "Instance" {
                                diags.push(ScriptDiag {
                                    severity: DiagSeverity::Warning,
                                    line: mem.line,
                                    col: mem.col,
                                    end_line: mem.line,
                                    end_col: mem.col + mname.len(),
                                    message: format!("Method '{mname}' not found on '{class}'"),
                                });
                            }
                            match mname {
                                "GetService" | "FindService" => str_arg
                                    .map(|svc| VarType::Instance {
                                        class: svc.to_string(),
                                        dom_ref: dom.and_then(|d| dom_find_service(d, svc)),
                                    })
                                    .unwrap_or(VarType::Unknown),
                                "WaitForChild" | "FindFirstChild" => {
                                    if let (Some(cname), Some(d), Some(pr)) = (str_arg, dom, *dom_ref) {
                                        if let Some((cr, ccls)) = dom_find_child(d, pr, cname) {
                                            VarType::Instance { class: ccls, dom_ref: Some(cr) }
                                        } else {
                                            VarType::Instance { class: "Instance".into(), dom_ref: None }
                                        }
                                    } else {
                                        VarType::Instance { class: "Instance".into(), dom_ref: None }
                                    }
                                }
                                "FindFirstChildOfClass" | "FindFirstChildWhichIsA" => str_arg
                                    .map(|cls| VarType::Instance { class: cls.to_string(), dom_ref: None })
                                    .unwrap_or(VarType::Unknown),
                                "Clone" => cur.clone(),
                                _ => VarType::Unknown,
                            }
                        } else {
                            // Dot access `base.Member`
                            if mname == "Parent" {
                                let parent_ref = dom.and_then(|d| dom_ref.and_then(|r| d.get_by_ref(r).map(|i| i.parent())));
                                let parent_cls = dom
                                    .and_then(|d| parent_ref.and_then(|p| d.get_by_ref(p)))
                                    .map(|i| i.class.to_string())
                                    .unwrap_or_else(|| "Instance".into());
                                hovers.push((
                                    mem.range.clone(),
                                    HoverInfo {
                                        title: format!("{class}.Parent: {parent_cls}"),
                                        detail: Some("property on Instance".into()),
                                        goto: parent_ref.map(GotoTarget::Instance),
                                    },
                                ));
                                VarType::Instance { class: parent_cls, dom_ref: parent_ref }
                            } else if let Some((owner_cls, m)) = api.and_then(|a| api_find_member(a, class, mname)) {
                                if m.deprecated {
                                    diags.push(ScriptDiag {
                                        severity: DiagSeverity::Warning,
                                        line: mem.line,
                                        col: mem.col,
                                        end_line: mem.line,
                                        end_col: mem.col + mname.len(),
                                        message: format!("'{class}.{mname}' is deprecated"),
                                    });
                                }
                                let vc_str = m.value_class.as_deref().unwrap_or(m.kind.label());
                                let child_ref = dom.and_then(|d| dom_ref.and_then(|pr| dom_find_child(d, pr, mname).map(|(r, _)| r)));
                                hovers.push((
                                    mem.range.clone(),
                                    HoverInfo {
                                        title: format!("{owner_cls}.{mname}: {vc_str}"),
                                        detail: Some(format!("{} on {owner_cls}", m.kind.label())),
                                        goto: child_ref.map(GotoTarget::Instance),
                                    },
                                ));
                                if let Some(vc) = &m.value_class {
                                    VarType::Instance { class: vc.clone(), dom_ref: child_ref }
                                } else {
                                    VarType::Unknown
                                }
                            } else if let (Some(d), Some(pr)) = (dom, *dom_ref) {
                                if let Some((cr, ccls)) = dom_find_child(d, pr, mname) {
                                    let is_script = matches!(ccls.as_str(), "Script" | "LocalScript" | "ModuleScript");
                                    hovers.push((
                                        mem.range.clone(),
                                        HoverInfo {
                                            title: format!("{mname}: {ccls}"),
                                            detail: Some(format!("Child of {class}")),
                                            goto: Some(if is_script {
                                                GotoTarget::Script(cr)
                                            } else {
                                                GotoTarget::Instance(cr)
                                            }),
                                        },
                                    ));
                                    VarType::Instance { class: ccls, dom_ref: Some(cr) }
                                } else {
                                    let parent_name = d.get_by_ref(pr).map(|p| p.name.as_str()).unwrap_or(class);
                                    diags.push(ScriptDiag {
                                        severity: DiagSeverity::Warning,
                                        line: mem.line,
                                        col: mem.col,
                                        end_line: mem.line,
                                        end_col: mem.col + mname.len(),
                                        message: format!("Key '{mname}' not found in '{parent_name}' ({class})"),
                                    });
                                    VarType::Unknown
                                }
                            } else {
                                VarType::Unknown
                            }
                        }
                    }
                    VarType::EnumRoot if ops == "." => {
                        if let Some(a) = api {
                            if !a.enums.contains_key(mname) {
                                diags.push(ScriptDiag {
                                    severity: DiagSeverity::Warning,
                                    line: mem.line,
                                    col: mem.col,
                                    end_line: mem.line,
                                    end_col: mem.col + mname.len(),
                                    message: format!("Unknown Enum '{mname}'"),
                                });
                            } else {
                                hovers.push((
                                    mem.range.clone(),
                                    HoverInfo {
                                        title: format!("Enum.{mname}"),
                                        detail: Some("Roblox Enum".into()),
                                        goto: None,
                                    },
                                ));
                            }
                        }
                        VarType::EnumType(mname.to_string())
                    }
                    VarType::EnumType(en) if ops == "." => {
                        if let Some(items) = api.and_then(|a| a.enums.get(en)) {
                            if let Some((_, val)) = items.iter().find(|(n, _)| n == mname) {
                                hovers.push((
                                    mem.range.clone(),
                                    HoverInfo {
                                        title: format!("Enum.{en}.{mname} = {val}"),
                                        detail: Some("EnumItem".into()),
                                        goto: None,
                                    },
                                ));
                            } else {
                                diags.push(ScriptDiag {
                                    severity: DiagSeverity::Warning,
                                    line: mem.line,
                                    col: mem.col,
                                    end_line: mem.line,
                                    end_col: mem.col + mname.len(),
                                    message: format!("Unknown Enum.{en} item '{mname}'"),
                                });
                            }
                        }
                        VarType::Unknown
                    }
                    VarType::Library(lib) if ops == "." => {
                        if let Some(members) = library_members(lib) {
                            if !members.contains(&mname) {
                                diags.push(ScriptDiag {
                                    severity: DiagSeverity::Warning,
                                    line: mem.line,
                                    col: mem.col,
                                    end_line: mem.line,
                                    end_col: mem.col + mname.len(),
                                    message: format!("Unknown member '{lib}.{mname}'"),
                                });
                            } else {
                                let full = format!("{lib}.{mname}");
                                let title = builtin_signature(&full)
                                    .map(|(ps, ret)| format!("{full}({}) -> {ret}", ps.join(", ")))
                                    .unwrap_or(full);
                                hovers.push((
                                    mem.range.clone(),
                                    HoverInfo {
                                        title,
                                        detail: Some(format!("Luau {lib} library")),
                                        goto: None,
                                    },
                                ));
                            }
                        }
                        VarType::Unknown
                    }
                    VarType::Datatype(dt) if ops == "." => {
                        if let Some(members) = datatype_members(dt) {
                            if !members.contains(&mname) {
                                diags.push(ScriptDiag {
                                    severity: DiagSeverity::Warning,
                                    line: mem.line,
                                    col: mem.col,
                                    end_line: mem.line,
                                    end_col: mem.col + mname.len(),
                                    message: format!("Unknown constructor/member '{dt}.{mname}'"),
                                });
                            } else {
                                let full = format!("{dt}.{mname}");
                                let title = builtin_signature(&full)
                                    .map(|(ps, ret)| format!("{full}({}) -> {ret}", ps.join(", ")))
                                    .unwrap_or(full);
                                hovers.push((
                                    mem.range.clone(),
                                    HoverInfo {
                                        title,
                                        detail: Some(format!("Roblox {dt}")),
                                        goto: None,
                                    },
                                ));
                            }
                        }
                        if *dt == "Instance" && mname == "new" {
                            if let Some(cls) = str_arg {
                                VarType::Instance { class: cls.to_string(), dom_ref: None }
                            } else {
                                VarType::Unknown
                            }
                        } else {
                            VarType::Unknown
                        }
                    }
                    _ => VarType::Unknown,
                };

                cur = next_cur;
                j += 2;
                if next_is_call && toks.get(j).is_some_and(|t| &src[t.range.clone()] == "(") {
                    // Don't skip the arguments themselves — break out so identifiers
                    // inside the call arguments get analyzed too!
                    break;
                }
            }
            i += 1;
            continue;
        }

        i += 1;
    }

    // Flush remaining top-level scope for unused locals & symbol table.
    while !scopes.is_empty() {
        pop_scope(&mut scopes, &mut all_symbols, &mut diags, src.len());
    }

    diags.sort_by_key(|d| (d.line, d.col, matches!(d.severity, DiagSeverity::Warning)));
    diags.dedup_by(|a, b| a.line == b.line && a.col == b.col && a.message == b.message);

    AnalysisResult { diags, symbols: all_symbols, hovers }
}

// ------------------------------------------------------------------ signature help

/// Computes active call signature help when the caret is inside `foo(a, |`.
///
/// Matches Roblox Studio's signature-help boundary rule: walk outward from the
/// caret to find the innermost enclosing call, stopping if we cross a statement
/// block (`function() ... end` body, `if`/`for`/`while`/`do`, `repeat ... until`)
/// or a function's parameter list `(`.
pub fn signature_help_at(
    src: &str,
    cursor_byte: usize,
    analysis: &AnalysisResult,
) -> Option<SignatureHelp> {
    let mut end = cursor_byte.min(src.len());
    while end > 0 && !src.is_char_boundary(end) {
        end -= 1;
    }
    let before = &src[..end];
    let raw_toks = tokenize(before);

    // Suppress signature help when the caret is inside an active comment.
    if let Some((last_r, Tok::Comment)) = raw_toks.last() {
        if last_r.end == end && is_unclosed_comment(&before[last_r.clone()]) {
            return None;
        }
    }

    let toks: Vec<(Range<usize>, Tok)> = raw_toks
        .into_iter()
        .filter(|(r, k)| *k != Tok::Comment && !before[r.clone()].trim().is_empty())
        .collect();

    enum Frame {
        Call {
            callee_range: Range<usize>,
            active_param: usize,
        },
        Paren,
        Brace,
        Bracket,
        Function {
            in_params_or_body: bool,
            saved_if_expr: usize,
        },
        Block,
        Repeat,
    }

    fn pop_delim(stack: &mut Vec<Frame>, matches_open: impl Fn(&Frame) -> bool) {
        for i in (0..stack.len()).rev() {
            if matches_open(&stack[i]) {
                stack.truncate(i);
                return;
            }
            if matches!(
                stack[i],
                Frame::Function { .. } | Frame::Block | Frame::Repeat
            ) {
                return;
            }
        }
    }

    let mut stack: Vec<Frame> = Vec::new();
    let mut if_expr_else_needed: usize = 0;
    let mut prev_branch_was_expr_if = false;

    for (idx, (r, k)) in toks.iter().enumerate() {
        let text = &before[r.clone()];
        let prev_text = idx.checked_sub(1).map(|p| &before[toks[p].0.clone()]);
        let after_member_op = matches!(prev_text, Some("." | ":"));

        let cur_branch_was_expr_if = prev_branch_was_expr_if;
        prev_branch_was_expr_if = false;

        if !after_member_op && *k == Tok::Keyword {
            match text {
                "function" => {
                    stack.push(Frame::Function {
                        in_params_or_body: false,
                        saved_if_expr: if_expr_else_needed,
                    });
                    if_expr_else_needed = 0;
                    continue;
                }
                "do" => {
                    if_expr_else_needed = 0;
                    stack.push(Frame::Block);
                    continue;
                }
                "repeat" => {
                    if_expr_else_needed = 0;
                    stack.push(Frame::Repeat);
                    continue;
                }
                "if" => {
                    let inside_expr_delim = matches!(
                        stack.last(),
                        Some(Frame::Call { .. } | Frame::Paren | Frame::Brace | Frame::Bracket)
                    );
                    let preceded_by_expr_ctx =
                        cur_branch_was_expr_if || prev_text.is_some_and(is_expr_preceding_tok);
                    if inside_expr_delim || preceded_by_expr_ctx {
                        if_expr_else_needed += 1;
                    } else {
                        if_expr_else_needed = 0;
                        stack.push(Frame::Block);
                    }
                    continue;
                }
                "then" | "elseif" => {
                    if if_expr_else_needed > 0 {
                        prev_branch_was_expr_if = true;
                    }
                    continue;
                }
                "else" => {
                    if if_expr_else_needed > 0 {
                        if_expr_else_needed -= 1;
                        prev_branch_was_expr_if = true;
                    }
                    continue;
                }
                "end" => {
                    if let Some(pos) = stack
                        .iter()
                        .rposition(|f| matches!(f, Frame::Function { .. } | Frame::Block))
                    {
                        if let Frame::Function { saved_if_expr, .. } = stack[pos] {
                            if_expr_else_needed = saved_if_expr;
                        } else {
                            if_expr_else_needed = 0;
                        }
                        stack.truncate(pos);
                    }
                    continue;
                }
                "until" => {
                    if let Some(pos) = stack.iter().rposition(|f| matches!(f, Frame::Repeat)) {
                        if_expr_else_needed = 0;
                        stack.truncate(pos);
                    }
                    continue;
                }
                "local" | "const" | "for" | "while" | "return" => {
                    if matches!(
                        stack.last(),
                        None | Some(
                            Frame::Block
                                | Frame::Repeat
                                | Frame::Function {
                                    in_params_or_body: true,
                                    ..
                                }
                        )
                    ) {
                        if_expr_else_needed = 0;
                    }
                    continue;
                }
                _ => continue,
            }
        }

        match text {
            "(" => {
                if let Some(Frame::Function {
                    in_params_or_body, ..
                }) = stack.last_mut()
                {
                    if !*in_params_or_body {
                        *in_params_or_body = true;
                        stack.push(Frame::Paren);
                        continue;
                    }
                }
                if let Some(callee_range) = extract_callee_range(&toks, before, idx) {
                    stack.push(Frame::Call {
                        callee_range,
                        active_param: 0,
                    });
                } else {
                    stack.push(Frame::Paren);
                }
            }
            ")" => {
                pop_delim(&mut stack, |f| matches!(f, Frame::Call { .. } | Frame::Paren));
            }
            "{" => {
                stack.push(Frame::Brace);
            }
            "}" => {
                pop_delim(&mut stack, |f| matches!(f, Frame::Brace));
            }
            "[" => {
                stack.push(Frame::Bracket);
            }
            "]" => {
                pop_delim(&mut stack, |f| matches!(f, Frame::Bracket));
            }
            "," => {
                if let Some(Frame::Call { active_param, .. }) = stack.last_mut() {
                    *active_param += 1;
                }
            }
            ";" => {
                if matches!(
                    stack.last(),
                    None | Some(
                        Frame::Block
                            | Frame::Repeat
                            | Frame::Function {
                                in_params_or_body: true,
                                ..
                            }
                    )
                ) {
                    if_expr_else_needed = 0;
                }
            }
            _ => {}
        }
    }

    let mut active_call = None;
    for frame in stack.iter().rev() {
        match frame {
            Frame::Call {
                callee_range,
                active_param,
            } => {
                active_call = Some((callee_range.clone(), *active_param));
                break;
            }
            Frame::Block | Frame::Repeat => return None,
            Frame::Function {
                in_params_or_body: true,
                ..
            } => return None,
            Frame::Function {
                in_params_or_body: false,
                ..
            }
            | Frame::Paren
            | Frame::Brace
            | Frame::Bracket => {}
        }
    }

    let (callee_range, active_param) = active_call?;
    let callee = before[callee_range].trim();
    if callee.is_empty() {
        return None;
    }

    // 1. Exact builtin or method name
    if let Some((ps, ret)) = builtin_signature(callee) {
        return Some(SignatureHelp {
            callee: callee.to_string(),
            params: ps.iter().map(|s| (*s).to_string()).collect(),
            active_param,
            ret: Some(ret.to_string()),
        });
    }
    if let Some(method) = callee.rsplit_once(':').or_else(|| callee.rsplit_once('.')).map(|(_, m)| m) {
        if let Some((ps, ret)) = builtin_signature(method) {
            return Some(SignatureHelp {
                callee: callee.to_string(),
                params: ps.iter().map(|s| (*s).to_string()).collect(),
                active_param,
                ret: Some(ret.to_string()),
            });
        }
    }
    // 2. Local function in current script
    let bare = callee.rsplit(['.', ':']).next().unwrap_or(callee);
    if let Some(sym) = analysis.symbols.iter().find(|s| s.name == bare && s.params.is_some()) {
        return Some(SignatureHelp {
            callee: sym.name.clone(),
            params: sym.params.clone().unwrap_or_default(),
            active_param,
            ret: sym.return_type.clone(),
        });
    }
    None
}

fn is_unclosed_comment(comment: &str) -> bool {
    let b = comment.as_bytes();
    if b.len() >= 4 && b[0] == b'-' && b[1] == b'-' && b[2] == b'[' {
        let mut j = 3;
        let mut level = 0;
        while b.get(j) == Some(&b'=') {
            level += 1;
            j += 1;
        }
        if b.get(j) == Some(&b'[') {
            let close = format!("]{}]", "=".repeat(level));
            return !comment[j + 1..].ends_with(&close);
        }
    }
    true
}

fn is_expr_preceding_tok(s: &str) -> bool {
    matches!(
        s,
        "=" | ","
            | "("
            | "{"
            | "["
            | "+"
            | "-"
            | "*"
            | "/"
            | "%"
            | "^"
            | "<"
            | ">"
            | "#"
            | "~"
            | ":"
            | "."
            | "return"
            | "and"
            | "or"
            | "not"
    )
}

fn is_callee_ident(src: &str, tok: &(Range<usize>, Tok)) -> bool {
    let text = &src[tok.0.clone()];
    if !text
        .as_bytes()
        .first()
        .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
    {
        return false;
    }
    if matches!(tok.1, Tok::Keyword) && !matches!(text, "type" | "typeof") {
        return false;
    }
    !matches!(
        text,
        "if" | "elseif"
            | "else"
            | "then"
            | "do"
            | "end"
            | "for"
            | "while"
            | "repeat"
            | "until"
            | "function"
            | "local"
            | "return"
            | "and"
            | "or"
            | "not"
            | "in"
            | "true"
            | "false"
            | "nil"
            | "break"
    )
}

fn extract_callee_range(
    toks: &[(Range<usize>, Tok)],
    src: &str,
    open_idx: usize,
) -> Option<Range<usize>> {
    if open_idx == 0 {
        return None;
    }
    let last = open_idx - 1;
    if !is_callee_ident(src, &toks[last]) {
        return None;
    }
    let end = toks[last].0.end;
    let mut start_idx = last;
    while start_idx >= 2 {
        let op = &src[toks[start_idx - 1].0.clone()];
        if matches!(op, "." | ":") && is_callee_ident(src, &toks[start_idx - 2]) {
            start_idx -= 2;
        } else {
            break;
        }
    }
    Some(toks[start_idx].0.start..end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn luau_checks_strict_annotations_and_respects_nocheck() {
        let src = "--!strict\nlocal n: number = 'wrong'\nprint(n)";
        let result = analyze_script(src, "Test", None, None);
        let error = result.diags.iter().find(|d| d.severity == DiagSeverity::Error).unwrap();
        assert_eq!(error.line, 2);
        assert!(error.message.contains("number") && error.message.contains("string"), "{error:?}");
        let unchecked = src.replace("--!strict", "--!nocheck");
        assert!(analyze_script(&unchecked, "Test", None, None).diags.is_empty());
        let invalid = analyze_script("--!nocheck\nlocal model::Model", "Test", None, None);
        assert!(invalid.diags.iter().any(|d| d.message.contains("single ':'")));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn luau_refines_references_and_instantiates_generics() {
        let src = concat!(
            "--!strict\n",
            "local function id<T>(v: T): T return v end\n",
            "local function read(x: string | number)\n",
            "    if type(x) == 'string' then print('🐝', x) end\n",
            "end\n",
            "local box = id({ score = 1 })\n",
            "read(box.score)"
        );
        let result = analyze_script(src, "Test", None, None);
        assert!(result.diags.is_empty(), "{:?}", result.diags);
        let hover = |i| result.hover_at(i).unwrap().title.as_str();
        assert!(hover(src.find("x) end").unwrap()).ends_with("x: string"));
        assert!(hover(src.rfind("score").unwrap()).ends_with("score: number"));
        assert!(hover(src.rfind("box").unwrap()).contains("score: number"));
        assert!(matches!(result.goto_at(src.rfind("box").unwrap()), Some(GotoTarget::Local { line: 6, .. })));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn luau_specializes_instance_construction_services_and_isa() {
        let src = concat!(
            "--!strict\n",
            "local function id<T>(v: T): T return v end\n",
            "local obj = id(Instance.new('Model'))\n",
            "local svc = id(game:GetService('Players'))\n",
            "local function inspect(child: Instance)\n",
            "    if child:IsA('Model') then print(child.PrimaryPart) end\n",
            "end\n",
            "inspect(obj)\nprint(svc)",
        );
        let result = analyze_script(src, "Test", None, None);
        assert!(result.diags.is_empty(), "{:?}", result.diags);
        for (word, ty) in [("obj", "Model"), ("svc", "Players"), ("child", "Model")] {
            let hover = result.hover_at(src.rfind(word).unwrap()).unwrap();
            assert!(hover.title.ends_with(ty), "{word}: {hover:?}");
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn luau_checks_roblox_inheritance_and_api_property_types() {
        let src = concat!(
            "--!strict\n",
            "local function read(part: BasePart): string return part.Name end\n",
            "local function display(p: Part) print(read(p)) end\n",
            "display(Instance.new('Part'))",
        );
        let result = analyze_script(src, "Test", None, None);
        assert!(result.diags.is_empty(), "{:?}", result.diags);
        let property = result.hover_at(src.find("Name").unwrap()).unwrap();
        assert!(property.title.ends_with("Name: string"), "{property:?}");
        let invalid = src.replace("): string", "): number");
        let result = analyze_script(&invalid, "Test", None, None);
        assert!(result.diags.iter().any(|d| d.line == 2 && d.message.contains("number")), "{:?}", result.diags);
    }

    #[test]
    fn catches_missing_datamodel_children_unused_locals_and_unknown_globals() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let ws = dom.insert(root, InstanceBuilder::new("Workspace").with_name("Workspace"));
        let _terrain = dom.insert(ws, InstanceBuilder::new("Terrain").with_name("Terrain"));
        let rs = dom.insert(root, InstanceBuilder::new("ReplicatedStorage").with_name("ReplicatedStorage"));
        let _ = rs;
        let sg = dom.insert(root, InstanceBuilder::new("StarterGui").with_name("StarterGui"));
        let scr = dom.insert(sg, InstanceBuilder::new("Script").with_name("Script"));

        let src = r#"
local ReplicatedStorage = game:GetService("ReplicatedStorage")
local Players = game:GetService("Players")
local Player = Players.LocalPlayer
local Weather = require(ReplicatedStorage.Modules.Weather)
local function StartRain(Settings)
    workspace.Terrain.Clouds.Cover = 0.85
    workspace.DefaultAmbience:Stop()
    unknownGlobalCall()
end
StartRain(Weather)
script.Main:Destroy()
"#;
        let res = analyze_script(src, "StarterGui.Script", Some(&dom), Some(scr));
        let msgs: Vec<&str> = res.diags.iter().map(|d| d.message.as_str()).collect();
        assert!(msgs.iter().any(|m| m.contains("Modules") && m.contains("ReplicatedStorage")), "{msgs:?}");
        assert!(msgs.iter().any(|m| m.contains("Clouds")), "{msgs:?}");
        assert!(msgs.iter().any(|m| m.contains("DefaultAmbience")), "{msgs:?}");
        assert!(msgs.iter().any(|m| m.contains("Main")), "{msgs:?}");
        assert!(msgs.iter().any(|m| m.contains("Unused local variable 'Player'")), "{msgs:?}");
        assert!(msgs.iter().any(|m| m.contains("Unknown global 'unknownGlobalCall'")), "{msgs:?}");

        let typed = analyze_script(
            concat!(
                "type Row = {\n",
                "    subName: string,\n",
                "    stepGet: () -> number,\n",
                "    stepDelta: (number) -> (),\n",
                "    subRows: {string},\n",
                "}\n",
                "local Threads = {} :: {Actor}\n",
                "print(Threads)\n",
            ),
            "StarterGui.Typed",
            Some(&dom),
            Some(scr),
        );
        assert!(typed.diags.is_empty(), "expected no false warnings on type cast or arrow type: {:?}", typed.diags);
    }

    #[test]
    fn model_annotations_and_assertions_reach_hover_and_member_lookup() {
        for decl in [
            "local model: Model",
            "local model = workspace:WaitForChild(\"Car\") :: Model",
            "local model = (script.Parent::Model)",
            "local model = script:FindFirstChild(\"Car\")::Model",
            "local model = assert(script.Parent) :: Model",
        ] {
            let src = format!("{decl}\nprint(model.PrimaryPart)");
            let res = analyze_script(&src, "Test", None, None);
            assert!(res.diags.is_empty(), "{decl}: {:?}", res.diags);
            for at in [src.find("model").unwrap(), src.rfind("model").unwrap()] {
                assert_eq!(res.hover_at(at).unwrap().title, "local model: Model", "{decl}");
            }
            assert!(res.hover_at(src.find("PrimaryPart").unwrap()).unwrap().title.starts_with("Model."));
        }
    }

    #[test]
    fn double_colon_binding_keeps_a_helpful_syntax_error() {
        let src = "local model::Model\nprint(model.PrimaryPart)";
        let res = analyze_script(src, "Test", None, None);
        assert!(res.diags.iter().any(|d| d.severity == DiagSeverity::Error
            && d.message.contains("single ':'")), "{:?}", res.diags);
        assert_eq!(res.hover_at(src.rfind("model").unwrap()).unwrap().title, "local model: Model");
    }

    #[test]
    fn typed_model_hover_through_bindings_and_containers() {
        let cases = [
            "local function park(car: Model)\n print(car.PrimaryPart)\nend\npark(Instance.new('Model'))",
            "local park = function(car: Model)\n print(car.PrimaryPart)\nend\npark(Instance.new('Model'))",
            "for _, car: Model in {} do\n print(car.PrimaryPart)\nend",
            "local function get(): Model\n return Instance.new('Model')\nend\nlocal car = get()\nprint(car.PrimaryPart)",
            "type Car = Model\nlocal car: Car\nprint(car.PrimaryPart)",
            "type Garage = { car: Model }\nlocal g: Garage\nprint(g.car.PrimaryPart)",
            "local get = function(): Model\n return Instance.new('Model')\nend\nlocal car = get()\nprint(car.PrimaryPart)",
            "local cars: {Model} = {}\nlocal car = cars[1]\nprint(car.PrimaryPart)",
            "local _, car = Vector3.new(1, 2, 3), script.Parent :: Model\nprint(car.PrimaryPart)",
        ];
        let mut missing = Vec::new();
        for src in cases {
            let res = analyze_script(src, "Test", None, None);
            let hover = res.hover_at(src.find("car.PrimaryPart").unwrap());
            if !hover.is_some_and(|h| h.title.ends_with("car: Model"))
                || res.hover_at(src.find("PrimaryPart").unwrap()).is_none() || !res.diags.is_empty()
            {
                missing.push((src, hover.cloned(), res.diags));
            }
        }
        assert!(missing.is_empty(), "{missing:#?}");
    }

    #[test]
    fn annotated_signature_and_indexed_return_retain_types() {
        let src = "local function list(owner: Player): {Model}\n return {}\nend\nprint(list(nil)[1].PrimaryPart)";
        let res = analyze_script(src, "Test", None, None);
        assert!(res.diags.is_empty(), "{:?}", res.diags);
        let sig = signature_help_at(src, src.find("nil").unwrap(), &res).unwrap();
        assert_eq!(sig.params, ["owner: Player"]);
        assert_eq!(sig.ret.as_deref(), Some("{Model}"));
        assert!(res.hover_at(src.find("PrimaryPart").unwrap()).unwrap().title.starts_with("Model."));
    }

    #[test]
    fn signature_help_tracks_active_parameter() {
        let src = "local x = UDim2.new(0.5, 10, ";
        let res = analyze_script(src, "S", None, None);
        let sig = signature_help_at(src, src.len(), &res).expect("signature");
        assert_eq!(sig.callee, "UDim2.new");
        assert_eq!(sig.active_param, 2);
        assert_eq!(sig.params.len(), 4);
    }

    #[test]
    fn signature_help_stops_inside_anonymous_function_and_blocks() {
        let src = r#"
function BanditHandler.watchBandit(bandit)
    local humanoid = bandit:FindFirstChildOfClass("Humanoid")
    if humanoid then
        humanoid.Died:Connect(function()
            BanditHandler.onBanditDeath(bandit)
            if true then
                print("nested")
            end
            for i = 1, 3 do
                print(i)
            end

            local attrName = "Respawnable"
        end)
    end
end
"#;
        let res = analyze_script(src, "Bandit", None, None);

        // Right after `Connect(`: show Connect signature help.
        let after_connect_paren = src.find(":Connect(").unwrap() + ":Connect(".len();
        let sig = signature_help_at(src, after_connect_paren, &res).expect("Connect sig");
        assert_eq!(sig.callee, "humanoid.Died:Connect");
        assert_eq!(sig.active_param, 0);

        // Before `(` of `function`: still show Connect signature help.
        let before_fn_paren = src.find("function()").unwrap() + "function".len();
        let sig = signature_help_at(src, before_fn_paren, &res).expect("Connect sig before fn(");
        assert_eq!(sig.callee, "humanoid.Died:Connect");

        // Inside `function(|)`: suppress Connect signature help.
        let inside_fn_paren = src.find("function()").unwrap() + "function(".len();
        assert!(
            signature_help_at(src, inside_fn_paren, &res).is_none(),
            "should suppress outer call inside function parameter list"
        );

        // Inside callback body on blank line / before `local attrName`: suppress.
        let body_pos = src.find("local attrName").unwrap();
        assert!(
            signature_help_at(src, body_pos, &res).is_none(),
            "should suppress Connect signature help inside callback body"
        );

        // Inside an inner call inside the callback body: show the inner call's signature help.
        let inner_print = src.find("print(\"nested\")").unwrap() + "print(".len();
        let sig = signature_help_at(src, inner_print, &res).expect("inner print sig");
        assert_eq!(sig.callee, "print");

        // Inside a named function declaration parameter list: do not show signature help.
        let fn_decl_param = src.find("watchBandit(bandit)").unwrap() + "watchBandit(".len();
        assert!(
            signature_help_at(src, fn_decl_param, &res).is_none(),
            "should not show signature help inside function definition params"
        );
    }

    #[test]
    fn signature_help_resumes_after_callback_and_handles_strings_tables_and_if_exprs() {
        let src = r#"
local function run(cb, delaySec) end
run(function()
    if true then
        return 1
    end
end, )
local v = math.clamp(if true then 1 else 2, )
local p = print("a, b, (c", { x = 1, y = 2 }, )
-- print(
"#;
        let res = analyze_script(src, "EdgeCases", None, None);

        // Second argument after a completed anonymous function callback.
        let after_cb_comma = src.find("end, )").unwrap() + "end, ".len();
        let sig = signature_help_at(src, after_cb_comma, &res).expect("run sig after callback");
        assert_eq!(sig.callee, "run");
        assert_eq!(sig.active_param, 1);

        // After a Luau if-expression argument.
        let after_if_expr = src.find("else 2, )").unwrap() + "else 2, ".len();
        let sig = signature_help_at(src, after_if_expr, &res).expect("clamp sig after if-expr");
        assert_eq!(sig.callee, "math.clamp");
        assert_eq!(sig.active_param, 1);

        // Commas inside strings and table constructors don't inflate active_param.
        let after_tbl = src.find("y = 2 }, )").unwrap() + "y = 2 }, ".len();
        let sig = signature_help_at(src, after_tbl, &res).expect("print sig after string+table");
        assert_eq!(sig.callee, "print");
        assert_eq!(sig.active_param, 2);

        // Inside a comment: no signature help.
        let in_comment = src.find("-- print(").unwrap() + "-- print(".len();
        assert!(signature_help_at(src, in_comment, &res).is_none());
    }

    #[test]
    fn supports_modern_luau_const_interpolated_strings_if_exprs_and_attributes() {
        let src = r#"
const DEBUG = false
const TAG = ("TagPrefix"):rep(4e3)
const sthread, _source, _line, _name, _paramcount, _variadic, _self = ...

if not sthread then
    const self2: (...any) -> ...any = debug.info(1, `f\0{TAG}`)
    task.spawn(self2, coroutine.running(), table.pack(debug.info(self2, `slna\0{TAG}`)), debug.info(1, `slna\0{TAG}`))
    return
end

if DEBUG and not game:GetService("RunService"):IsStudio() then
    game:GetService("LogService").MessageOut:Once(function(msg)
        game:GetService("ReplicatedStorage")["Server Output"].Value = msg
    end)
end

const LUAI_MAXCCALLS = 200
const LUAI_FMAXCCALLS = LUAI_MAXCCALLS + 0.999999999999997
print(LUAI_FMAXCCALLS)

@native
const function id<T>(x: T): T
    return x
end

local function wrap(fn: ((number) -> number), x: number): number
    const picked = if x > 0 then fn(x) elseif x == 0 then 0 else -fn(x)
    const offset = picked :: number + x
    return id(offset)
end

local v = vector.create(1, 2, 3)
print(wrap(function(n) return n end, vector.magnitude(v)), math.isnan(0), debug.getmemorycategory())

local t = { continue = true, const = 42, type = "ok" }
if t.continue then
    print(t.const, t.type)
end

function globalHelper(a: number)
    return a + 1
end
print(globalHelper(1))
"#;
        let res = analyze_script(src, "ModernLuau", None, None);
        assert!(
            res.diags.is_empty(),
            "expected zero diagnostics on valid modern Luau, got: {:?}",
            res.diags
        );

        // Hover on `TAG` inside backtick interpolation should resolve to the `const TAG` decl.
        let tag_use = src.find("{TAG}").unwrap() + 1;
        let hover = res.hover_at(tag_use).expect("hover on TAG inside interpolation");
        assert!(hover.title.starts_with("const TAG:"), "got {:?}", hover.title);
    }

    #[test]
    fn const_as_variable_name_still_works() {
        let src = r#"
local const = 10
if const > 5 then
    local y = const + 1
    print(y)
end
"#;
        let res = analyze_script(src, "ConstIdent", None, None);
        assert!(res.diags.is_empty(), "got: {:?}", res.diags);
    }

    #[test]
    fn export_values_do_not_warn_unused_and_have_hovers() {
        struct FlagGuard(bool);
        impl Drop for FlagGuard {
            fn drop(&mut self) {
                let _ = mlua::Lua::set_fflag("LuauExportValueSyntax", self.0);
            }
        }
        rustudio_engine::runtime::luau_flags();
        let prev = rustudio_core::beta::enabled(&rustudio_core::beta::LUAU_EXPORT_CYCLIC);
        let _ = mlua::Lua::set_fflag("LuauExportValueSyntax", true);
        let _guard = FlagGuard(prev);

        let src = r#"
export const VERSION = 1
export local speed = 16
export function greet(name: string): string
    return "hi " .. name
end
"#;
        let res = analyze_script(src, "ExportMod", None, None);
        assert!(res.diags.is_empty(), "expected zero diagnostics for export module, got: {:?}", res.diags);

        let ver_pos = src.find("VERSION").unwrap();
        assert!(res.hover_at(ver_pos).unwrap().title.starts_with("export const VERSION:"));
        let spd_pos = src.find("speed").unwrap();
        assert!(res.hover_at(spd_pos).unwrap().title.starts_with("export local speed:"));
        let fn_pos = src.find("greet").unwrap();
        assert_eq!(res.hover_at(fn_pos).unwrap().title, "export function greet(name: string)");
    }
}
