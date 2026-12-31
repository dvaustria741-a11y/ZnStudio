use std::sync::Arc;

use epaint::text::cursor::CCursor;

use crate::mutex::Mutex;

use crate::{
    Context, Id, Vec2,
    text_selection::{CCursorRange, TextCursorState},
};

/// Undo history for [`crate::TextEdit`].
///
/// Compares snapshots by text content only so cursor/selection navigation never
/// creates phantom cursor-only undo points or clears the redo stack.
#[derive(Clone, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
pub struct TextEditUndoer {
    inner: crate::util::undoer::Undoer<(CCursorRange, String)>,
    #[cfg_attr(feature = "serde", serde(skip))]
    grouped: bool,
}

impl TextEditUndoer {
    /// Create a new [`TextEditUndoer`] with the given [`crate::util::undoer::Settings`].
    pub fn with_settings(settings: crate::util::undoer::Settings) -> Self {
        Self {
            inner: crate::util::undoer::Undoer::with_settings(settings),
            grouped: false,
        }
    }

    /// Do we have an undo point whose text differs from `current_state`?
    pub fn has_undo(&self, current_state: &(CCursorRange, String)) -> bool {
        self.inner.has_undo_by(current_state.1.as_str(), |s, text| s.1 == text)
    }

    /// Do we have a redo point available for `current_state`?
    pub fn has_redo(&self, current_state: &(CCursorRange, String)) -> bool {
        self.inner.has_redo_by(current_state.1.as_str(), |s, text| s.1 == text)
    }

    /// Return `true` if the text state is currently changing.
    pub fn is_in_flux(&self) -> bool {
        self.inner.is_in_flux()
    }

    pub fn undo(
        &mut self,
        current_state: &(CCursorRange, String),
    ) -> Option<&(CCursorRange, String)> {
        self.inner.undo_by(current_state, |a, b| a.1 == b.1)
    }

    pub fn redo(
        &mut self,
        current_state: &(CCursorRange, String),
    ) -> Option<&(CCursorRange, String)> {
        self.inner.redo_by(current_state, |a, b| a.1 == b.1)
    }

    /// Add an undo point if, and only if, the text has changed since the latest undo point.
    pub fn add_undo(&mut self, current_state: &(CCursorRange, String)) {
        if self.grouped {
            return;
        }
        if let Some(last) = self.inner.latest_undo_mut()
            && last.1 == current_state.1
        {
            last.0 = current_state.0;
        }
        self.inner.add_undo_by(current_state, |a, b| a.1 == b.1);
    }

    /// Feed the current state; creates an undo point once the text stabilizes.
    pub fn feed_state(&mut self, current_time: f64, current_state: &(CCursorRange, String)) {
        self.feed_text_state(current_time, current_state.0, current_state.1.as_str());
    }

    /// Clear all undo and redo history.
    pub fn clear(&mut self) {
        self.inner.clear();
    }

    /// Zero-allocation variant of [`Self::feed_state`] when text has not changed.
    pub(crate) fn feed_text_state(
        &mut self,
        current_time: f64,
        cursor_range: CCursorRange,
        text: &str,
    ) {
        if self.grouped {
            return;
        }
        self.inner.feed_state_with(
            current_time,
            text,
            |s, cur| s.1 == cur,
            |cur| (cursor_range, cur.to_owned()),
        );
    }

    /// Update the stored cursor on the latest undo entry when its text matches `text`
    /// right before a user edit, so undoing that edit returns the caret to the edit site.
    pub(crate) fn update_latest_cursor(&mut self, cursor_range: CCursorRange, text: &str) {
        if self.grouped {
            return;
        }
        if let Some(last) = self.inner.latest_undo_mut()
            && last.1 == text
        {
            last.0 = cursor_range;
        }
    }
}

/// The text edit state stored between frames.
///
/// Attention: You also need to `store` the updated state.
/// ```
/// # egui::__run_test_ui(|ui| {
/// # let mut text = String::new();
/// use egui::text::{CCursor, CCursorRange};
///
/// let mut output = egui::TextEdit::singleline(&mut text).show(ui);
///
/// // Create a new selection range
/// let min = CCursor::new(0);
/// let max = CCursor::new(0);
/// let new_range = CCursorRange::two(min, max);
///
/// // Update the state
/// output.state.cursor.set_char_range(Some(new_range));
/// // Store the updated state
/// output.state.store(ui.ctx(), output.response.id);
/// # });
/// ```
#[derive(Clone, Default)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct TextEditState {
    /// Controls the text selection.
    pub cursor: TextCursorState,

    /// The purpose of the cursor.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) cursor_purpose: TextEditCursorPurpose,

    /// Wrapped in Arc for cheaper clones.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) undoer: Arc<Mutex<TextEditUndoer>>,

    // Text offset within the widget area.
    // Used for sensing and singleline text clipping.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) text_offset: Vec2,

    /// When did the user last press a key or click on the `TextEdit`.
    /// Used to pause the cursor animation when typing.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) last_interaction_time: f64,
}

impl TextEditState {
    pub fn load(ctx: &Context, id: Id) -> Option<Self> {
        ctx.data_mut(|d| d.get_persisted(id))
    }

    pub fn store(self, ctx: &Context, id: Id) {
        ctx.data_mut(|d| d.insert_persisted(id, self));
    }

    /// Rustudio: keep the last checkpoint through a compound edit, even across typing pauses.
    pub fn set_undo_grouped(&self, grouped: bool) {
        self.undoer.lock().grouped = grouped;
    }

    pub fn undoer(&self) -> TextEditUndoer {
        self.undoer.lock().clone()
    }

    #[expect(clippy::needless_pass_by_ref_mut)] // Intentionally hide interiority of mutability
    pub fn set_undoer(&mut self, undoer: TextEditUndoer) {
        *self.undoer.lock() = undoer;
    }

    pub fn clear_undoer(&mut self) {
        self.set_undoer(TextEditUndoer::default());
    }
}

#[derive(Clone, Default)]
pub(crate) enum TextEditCursorPurpose {
    /// The cursor is used for text selection.
    #[default]
    Selection,

    /// The cursor is used for IME composition. Its direction is irrelevant in
    /// this case.
    ImeComposition {
        /// An optional cursor/segment within the composing text itself,
        /// relative to the start of the composing region. Its direction is
        /// irrelevant.
        ///
        /// When `None`, no active range is displayed.
        active_range: Option<core::ops::Range<CCursor>>,
    },
}

impl TextEditCursorPurpose {
    pub(crate) fn is_selection(&self) -> bool {
        matches!(self, Self::Selection)
    }

    pub(crate) fn is_ime_composition(&self) -> bool {
        matches!(self, Self::ImeComposition { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_edit_undoer_ignores_cursor_only_changes() {
        let mut undoer = TextEditUndoer::default();
        let c0 = CCursorRange::one(CCursor::new(0));
        let c4 = CCursorRange::one(CCursor::new(4));
        let c9 = CCursorRange::one(CCursor::new(9));

        undoer.feed_text_state(0.0, c0, "abcd");
        assert!(!undoer.has_undo(&(c0, "abcd".to_owned())));

        // Moving cursor without editing must not start flux or add an undo point.
        undoer.feed_text_state(0.5, c4, "abcd");
        undoer.feed_text_state(3.0, c4, "abcd");
        assert!(!undoer.is_in_flux());
        assert!(!undoer.has_undo(&(c4, "abcd".to_owned())));

        // Updating cursor right before edit ensures Undo returns to the edit site.
        undoer.update_latest_cursor(c4, "abcd");
        undoer.feed_text_state(3.1, c9, "abcd12345");
        undoer.feed_text_state(5.0, c9, "abcd12345");
        assert!(undoer.has_undo(&(c9, "abcd12345".to_owned())));

        // Moving cursor after edit does not create a phantom undo point.
        undoer.feed_text_state(6.0, c0, "abcd12345");
        undoer.feed_text_state(8.0, c0, "abcd12345");

        let undone = undoer.undo(&(c0, "abcd12345".to_owned())).cloned().unwrap();
        assert_eq!(undone.1, "abcd");
        assert_eq!(undone.0, c4);
        assert!(undoer.has_redo(&undone));

        // Moving cursor after Undo does not clear redo.
        undoer.feed_text_state(9.0, c0, "abcd");
        undoer.feed_text_state(11.0, c0, "abcd");
        assert!(undoer.has_redo(&(c0, "abcd".to_owned())));

        let redone = undoer.redo(&(c0, "abcd".to_owned())).cloned().unwrap();
        assert_eq!(redone.1, "abcd12345");
        assert_eq!(redone.0, c9);

        // New edit via add_undo clears redo.
        let undone2 = undoer.undo(&redone).cloned().unwrap();
        assert!(undoer.has_redo(&undone2));
        undoer.add_undo(&(c4, "abcd!".to_owned()));
        assert!(!undoer.has_redo(&(c4, "abcd!".to_owned())));
    }
}
