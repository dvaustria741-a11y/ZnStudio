//! From an effect file to an [`Effect`].

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::diagnostics::{Diagnostic, Log, Severity};
use crate::library::{FileId, Library};
use crate::module::Effect;
use crate::{parser, preprocessor};

/// How much work an effect may cause before it is refused.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Bytes of an effect with everything it includes.
    pub expanded_bytes: u64,
    pub include_depth: usize,
    /// Macros and includes being expanded inside each other.
    pub macro_depth: usize,
    pub macro_expansions: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { expanded_bytes: 16 << 20, include_depth: 64, macro_depth: 512, macro_expansions: 1_000_000 }
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    /// The size of the picture: `BUFFER_WIDTH` and `BUFFER_HEIGHT`.
    pub width: u32,
    pub height: u32,
    /// Preprocessor definitions; the first of a name counts.
    pub definitions: Vec<(String, String)>,
    /// PCI ids of the graphics card.
    pub vendor: u32,
    pub device: u32,
    pub limits: Limits,
    /// Set to have a compilation end early.
    pub cancelled: Arc<AtomicBool>,
}

impl Options {
    pub fn new(width: u32, height: u32) -> Self {
        Options {
            width,
            height,
            definitions: Vec::new(),
            vendor: 0,
            device: 0,
            limits: Limits::default(),
            cancelled: Arc::default(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Compiled {
    /// None when there are errors.
    pub effect: Option<Effect>,
    pub diagnostics: Vec<Diagnostic>,
    /// The files it is made of, itself first.
    pub files: Vec<FileId>,
    /// Preprocessor definitions the effect has a default for, with the
    /// values used: what a user can change.
    pub definitions: Vec<(String, String)>,
}

impl Compiled {
    pub fn errors(&self) -> impl Iterator<Item = &Diagnostic> {
        self.diagnostics.iter().filter(|d| d.severity == Severity::Error)
    }
}

/// The ReShade version effects are told they run on.
const RESHADE_VERSION: u32 = 6_07_00;
/// `__RENDERER__`: Vulkan, whose conventions the shaders are written for.
const RENDERER: u32 = 0x20000;

/// Compiles an effect. Takes as much stack as it needs on a thread of its
/// own; a bug that panics is an error for this effect alone.
pub fn compile(library: &Library, file: FileId, options: &Options) -> Compiled {
    let result = std::thread::scope(|scope| {
        let thread = std::thread::Builder::new()
            .name("reshade-fx".into())
            // (nesting is limited to what fits, in debug builds too)
            .stack_size(64 << 20)
            .spawn_scoped(scope, || run(library, file, options));
        match thread {
            Ok(t) => t.join().map_err(|_| "internal error: the compiler failed".to_owned()),
            Err(e) => Err(format!("can't start a thread: {e}")),
        }
    });
    result.unwrap_or_else(|message| Compiled {
        diagnostics: vec![Diagnostic {
            severity: Severity::Error,
            file: library.path(file).to_owned(),
            line: 1,
            column: 1,
            message,
        }],
        files: vec![file],
        ..Compiled::default()
    })
}

fn run(library: &Library, file: FileId, options: &Options) -> Compiled {
    let mut log = Log::default();
    let mut definitions: Vec<(String, String)> = [
        ("__RESHADE__", RESHADE_VERSION.to_string()),
        ("__RESHADE_PERMUTATION__", "0".into()),
        ("__RESHADE_PERFORMANCE_MODE__", "0".into()),
        ("__VENDOR__", options.vendor.to_string()),
        ("__DEVICE__", options.device.to_string()),
        ("__RENDERER__", RENDERER.to_string()),
        ("__APPLICATION__", "0".into()),
        ("BUFFER_WIDTH", options.width.to_string()),
        ("BUFFER_HEIGHT", options.height.to_string()),
        ("BUFFER_RCP_WIDTH", "(1.0 / BUFFER_WIDTH)".into()),
        ("BUFFER_RCP_HEIGHT", "(1.0 / BUFFER_HEIGHT)".into()),
        // sRGB, RGBA8
        ("BUFFER_COLOR_SPACE", "1".into()),
        ("BUFFER_COLOR_FORMAT", "28".into()),
        ("BUFFER_COLOR_BIT_DEPTH", "8".into()),
    ]
    .map(|(n, v)| (n.to_owned(), v))
    .to_vec();
    let own = definitions.len();
    let is_name = |n: &str| {
        !n.is_empty() && !n.as_bytes()[0].is_ascii_digit() && n.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    };
    definitions.extend(options.definitions.iter().filter(|d| is_name(&d.0)).cloned());
    let source = preprocessor::preprocess(library, file, &definitions, options, &mut log);
    // (parsed even with errors so far, to show the others too)
    let effect = parser::parse(source.text, options, &mut log);
    let hidden = |name: &str| name.starts_with('_') || definitions[..own].iter().any(|d| d.0 == name);
    Compiled {
        effect,
        diagnostics: log.messages,
        files: source.files,
        definitions: source.definitions.into_iter().filter(|d| !hidden(&d.0)).collect(),
    }
}
