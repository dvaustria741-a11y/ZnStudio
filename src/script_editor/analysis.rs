//! Luau + live Roblox DataModel static analysis, hover docs, signature help,
//! and go-to-definition for the Script Editor.
//!
//! Combines Luau's recovering syntax parser (`runtime::check_diagnostics`) with
//! a fast lexical scope + Roblox reflection + live `WeakDom` pass so pasted or
//! edited scripts immediately catch missing DataModel paths, unknown globals,
//! unused locals, invalid Enum/API members, unreachable code, and deprecated
//! calls.

use std::collections::HashSet;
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
    Function { params: Vec<String> },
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
            VarType::Function { params } => format!("({}) -> ()", params.join(", ")),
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

const LUAU_ROBLOX_GLOBALS: &[&str] = &[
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
        "require" => (&["module: ModuleScript | number"], "any"),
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
fn parse_fn_params(toks: &[STok], src: &str, mut k: usize) -> (Vec<String>, Vec<STok>, usize) {
    let mut params = Vec::new();
    let mut param_toks = Vec::new();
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
                params.push(ps.to_string());
                param_toks.push(pt.clone());
            }
            k += 1;
        }
    }
    (params, param_toks, k)
}

// ------------------------------------------------------------------ main analyzer

pub fn analyze_script(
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
    let mut defined_globals: HashSet<String> = HashSet::new();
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
                    params: match b.ty {
                        VarType::Function { params } => Some(params),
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

    let resolve_root_type = |word: &str, scopes: &[Vec<LocalBinding>]| -> (VarType, Option<GotoTarget>) {
        if let Some((si, bi)) = lookup_local(scopes, word) {
            let b = &scopes[si][bi];
            return (
                b.ty.clone(),
                Some(GotoTarget::Local { line: b.line, col: b.col }),
            );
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

    // Infer the type of a simple RHS expression starting at `idx` (handles
    // `game:GetService("X")`, `Instance.new("X")`, `script.Parent`, `x.Y`,
    // `x:FindFirstChildOfClass("X")`, `x:WaitForChild("Y")`, `x:Clone()`, etc.).
    let infer_expr = |start: usize, scopes: &[Vec<LocalBinding>]| -> VarType {
        let Some(first) = toks.get(start) else { return VarType::Unknown };
        let w = &src[first.range.clone()];
        if w == "function" {
            let mut params = Vec::new();
            if toks.get(start + 1).is_some_and(|t| &src[t.range.clone()] == "(") {
                let mut k = start + 2;
                while let Some(pt) = toks.get(k) {
                    let ps = &src[pt.range.clone()];
                    if ps == ")" {
                        break;
                    }
                    if is_ident(pt, src) {
                        params.push(ps.to_string());
                    }
                    k += 1;
                }
            }
            return VarType::Function { params };
        }
        if !is_ident(first, src) {
            return VarType::Unknown;
        }
        let (mut cur, _) = resolve_root_type(w, scopes);
        let mut j = start + 1;
        while let Some(op) = toks.get(j) {
            let ops = &src[op.range.clone()];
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
                // Skip balanced parens
                let mut depth = 0i32;
                while let Some(pt) = toks.get(j) {
                    match &src[pt.range.clone()] {
                        "(" => depth += 1,
                        ")" => {
                            depth -= 1;
                            j += 1;
                            if depth <= 0 {
                                break;
                            }
                            continue;
                        }
                        _ => {}
                    }
                    j += 1;
                }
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
                VarType::EnumRoot if ops == "." => VarType::EnumType(mname.to_string()),
                _ => VarType::Unknown,
            };
        }
        cur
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

        // Type cast `:: ...` (note: tokenizer emits adjacent `:` `:` tokens)
        let is_double_colon = w == "::"
            || (w == ":"
                && toks
                    .get(i + 1)
                    .is_some_and(|nt| &src[nt.range.clone()] == ":" && nt.range.start == tok.range.end));
        if is_double_colon {
            in_type_annotation = true;
            type_brace_depth = 0;
            i += if w == "::" { 1 } else { 2 };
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
                type_names.insert(src[toks[name_idx].range.clone()].to_string());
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
                let decl_kw = if is_const { "const" } else { "local" };
                // `local function foo(a, b)` / `const function foo<T>(a: T, b)`
                if toks.get(i + 1).is_some_and(|t| &src[t.range.clone()] == "function") {
                    if let Some(fn_tok) = toks.get(i + 2).filter(|t| is_ident(t, src)) {
                        let fn_name = src[fn_tok.range.clone()].to_string();
                        let (params, param_toks, k) = parse_fn_params(&toks, src, i + 3);
                        let ty = VarType::Function { params: params.clone() };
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
                                used: false,
                                is_param: false,
                                is_const,
                                scope_depth: depth,
                            });
                        }
                        block_stack.push((BlockKind::Block, false));
                        let mut fn_scope = Vec::new();
                        for pt in param_toks {
                            let pn = src[pt.range.clone()].to_string();
                            hovers.push((
                                pt.range.clone(),
                                HoverInfo {
                                    title: format!("parameter {pn}: any"),
                                    detail: None,
                                    goto: Some(GotoTarget::Local { line: pt.line, col: pt.col }),
                                },
                            ));
                            fn_scope.push(LocalBinding {
                                name: pn,
                                line: pt.line,
                                col: pt.col,
                                span: pt.range,
                                ty: VarType::Unknown,
                                used: false,
                                is_param: true,
                                is_const: false,
                                scope_depth: depth + 1,
                            });
                        }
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
                let mut decls: Vec<STok> = Vec::new();
                let mut k = i + 1;
                while let Some(dt) = toks.get(k) {
                    if !is_ident(dt, src) {
                        break;
                    }
                    decls.push(dt.clone());
                    k += 1;
                    // Optional `: Type`
                    if toks.get(k).is_some_and(|t| &src[t.range.clone()] == ":") {
                        k = skip_type_annotation_until(&toks, src, k + 1, &[",", "=", ";", "then", "do"]);
                    }
                    if toks.get(k).is_some_and(|t| &src[t.range.clone()] == ",") {
                        k += 1;
                    } else {
                        break;
                    }
                }
                let has_eq = is_single_eq(&toks, src, k);
                let first_ty = if has_eq && decls.len() == 1 {
                    infer_expr(k + 1, &scopes)
                } else {
                    VarType::Unknown
                };
                let depth = scopes.len();
                for (di, dt) in decls.into_iter().enumerate() {
                    let dname = src[dt.range.clone()].to_string();
                    let ty = if di == 0 { first_ty.clone() } else { VarType::Unknown };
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
                        used: false,
                        is_param: false,
                        is_const,
                        scope_depth: depth,
                    };
                    if is_cond_binding {
                        pending_block_vars.push(binding);
                    } else if let Some(frame) = scopes.last_mut() {
                        frame.push(binding);
                    }
                }
                i = if has_eq { k + 1 } else { k };
                continue;
            }
            (Tok::Keyword, "function") => {
                // Non-local `function foo(a, b)`, `function T:m(a)`, or anonymous `function(a, b)`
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
                let (params, param_toks, k) = parse_fn_params(&toks, src, name_end);
                // Plain global `function foo(...)` — register `foo` so calls don't warn.
                if name_end == i + 2 {
                    if let Some(fn_tok) = toks.get(i + 1).filter(|t| is_ident(t, src)) {
                        let fn_name = src[fn_tok.range.clone()].to_string();
                        defined_globals.insert(fn_name.clone());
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
                            type_label: format!("({}) -> ()", params.join(", ")),
                            params: Some(params),
                            scope_start: 0,
                            scope_end: src.len(),
                        });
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
                for pt in param_toks {
                    let pn = src[pt.range.clone()].to_string();
                    fn_scope.push(LocalBinding {
                        name: pn,
                        line: pt.line,
                        col: pt.col,
                        span: pt.range,
                        ty: VarType::Unknown,
                        used: false,
                        is_param: true,
                        is_const: false,
                        scope_depth: depth,
                    });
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
                    vars.push(vt.clone());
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
                for vt in vars {
                    let vn = src[vt.range.clone()].to_string();
                    pending_block_vars.push(LocalBinding {
                        name: vn,
                        line: vt.line,
                        col: vt.col,
                        span: vt.range,
                        ty: VarType::Unknown,
                        used: false,
                        is_param: true,
                        is_const: false,
                        scope_depth: depth,
                    });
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
                && !defined_globals.contains(w)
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
                    defined_globals.insert(w.to_string());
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
            let (mut cur, _) = resolve_root_type(w, &scopes);
            let mut j = i + 1;
            while let Some(op) = toks.get(j) {
                let ops = &src[op.range.clone()];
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
            ret: None,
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
}
