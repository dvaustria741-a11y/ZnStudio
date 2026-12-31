//! ReShade FX compiler: reads `.fx` effect files and gives WGSL plus
//! everything a renderer needs to run them (techniques, passes, textures,
//! samplers, uniforms and their UI annotations). No GPU code here.
//!
//! `lexer`, `preprocessor`, `types`, `symbols`, `parser`, `module`,
//! `codegen` and `intrinsics.txt` are derived from ReShade's compiler,
//! © 2014 Patrick Mours, BSD-3-Clause ([`RESHADE_LICENSE`]); no code of
//! ReShade itself is built or linked. The rest is rustudio's own.
//!
//! Effect files are untrusted: every input ends in a result or an error
//! with a file and line, within [`Limits`], and files are only ever read
//! from the folders the [`Library`] was built from.

mod codegen;
mod compile;
mod diagnostics;
mod library;
mod lexer;
mod module;
mod parser;
mod preprocessor;
mod preset;
mod symbols;
mod types;

pub use compile::{compile, Compiled, Limits, Options};
pub use diagnostics::{Diagnostic, Severity};
pub use library::{FileId, Library, LibraryLimits};
pub use module::*;
pub use preset::Preset;

/// The licence of the ported ReShade code, to show with the program.
pub const RESHADE_LICENSE: &str = include_str!("../LICENSE-RESHADE");
