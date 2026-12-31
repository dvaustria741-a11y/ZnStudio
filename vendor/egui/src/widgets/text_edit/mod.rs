mod builder;
mod output;
mod state;
mod text_buffer;

/// Temporary widget ID whose insertion caret is drawn by a native text responder.
pub const RUSTUDIO_NATIVE_CARET_OWNER_KEY: &str = "rustudio_native_caret_owner";

pub use {
    crate::text_selection::TextCursorState,
    builder::{
        RUSTUDIO_FOCUSED_TEXT_SNAPSHOT_KEY, RUSTUDIO_NATIVE_TEXT_CMDS_KEY,
        RustudioFocusedTextRow, RustudioFocusedTextSnapshot, RustudioNativeTextCommand, TextEdit,
        build_rustudio_text_snapshot_from_galley,
    },
    output::TextEditOutput,
    state::TextEditState,
    text_buffer::TextBuffer,
};
