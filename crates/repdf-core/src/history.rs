//! Deterministic Command-Pattern undo/redo stack and dirty-state tracking.

use crate::coords::AffineMatrix;
use crate::document::ImageCrop;
use crate::metadata::MetadataMutation;
use std::sync::Arc;

/// Trait implemented by undoable document commands.
pub trait Command: Send + Sync {
    /// Human-readable label shown in tooltips or menus.
    fn label(&self) -> &str;
}

/// Concrete undoable document mutation emitted by UI interactions.
///
/// The UI pushes commands onto [`HistoryStack`] and dispatches their forward
/// (`apply`) or reverse (`undo`) worker operations on `Ctrl+Y` / `Ctrl+Z`.
#[derive(Debug, Clone)]
pub enum DocumentCommand {
    /// Move, resize, rotate, or nudge an existing page object via matrix replacement.
    TransformObject {
        label: String,
        page_index: usize,
        object_index: usize,
        old_matrix: AffineMatrix,
        new_matrix: AffineMatrix,
    },
    /// Batch transform for multi-object drag or arrow-key nudge.
    TransformMultiple {
        label: String,
        page_index: usize,
        items: Vec<(usize, AffineMatrix, AffineMatrix)>,
    },
    /// Adjust object fill/stroke or image opacity (`0.0..=1.0`).
    SetOpacity {
        page_index: usize,
        object_index: usize,
        old_opacity: f32,
        new_opacity: f32,
    },
    /// Change z-order within a page (`Bring Forward` / `Send Backward`).
    ReorderObject {
        page_index: usize,
        from_index: usize,
        to_index: usize,
    },
    /// Delete an object (retaining its detached PDFium handle in the worker graveyard).
    DeleteObject {
        page_index: usize,
        object_index: usize,
        graveyard_id: u64,
    },
    /// Insert a new image/logo object (undo deletes it into the graveyard; redo restores).
    InsertImage {
        page_index: usize,
        object_index: usize,
        graveyard_id: u64,
        name: String,
    },
    /// Replace an existing image object's pixels in place (preserving position and bounds).
    ReplaceImage {
        page_index: usize,
        object_index: usize,
        old_graveyard_id: u64,
        new_bytes: Arc<[u8]>,
        new_name: String,
    },
    /// Non-destructively crop and adjust opacity of an image object.
    AdjustImage {
        page_index: usize,
        object_index: usize,
        old_crop: ImageCrop,
        new_crop: ImageCrop,
        old_opacity: f32,
        new_opacity: f32,
        old_matrix: AffineMatrix,
        new_matrix: AffineMatrix,
    },
    /// Duplicate an existing object (undo deletes duplicate; redo restores).
    DuplicateObject {
        page_index: usize,
        new_object_index: usize,
        graveyard_id: u64,
    },
    /// Structural page organizer mutation (reorder, rotate, delete, duplicate, blank, crop, merge).
    ReplaceDocumentBytes {
        label: String,
        before_bytes: Arc<[u8]>,
        after_bytes: Arc<[u8]>,
    },
    /// Document metadata mutation (`/Info`, custom keys, XMP stream, or total strip).
    UpdateMetadata {
        label: String,
        old_mutation: Option<MetadataMutation>,
        new_mutation: MetadataMutation,
    },
    /// Replace a clustered text block with edited text/style (lossless graveyard swap).
    ReplaceTextBlock {
        label: String,
        page_index: usize,
        graveyard_id: u64,
    },
    /// Add a brand-new text box onto a page (lossless graveyard swap).
    InsertTextBlock {
        page_index: usize,
        graveyard_id: u64,
    },
}

impl Command for DocumentCommand {
    fn label(&self) -> &str {
        match self {
            Self::TransformObject { label, .. }
            | Self::TransformMultiple { label, .. }
            | Self::ReplaceDocumentBytes { label, .. }
            | Self::UpdateMetadata { label, .. }
            | Self::ReplaceTextBlock { label, .. } => label,
            Self::InsertTextBlock { .. } => "Add Text",
            Self::SetOpacity { .. } => "Opacity",
            Self::ReorderObject {
                from_index,
                to_index,
                ..
            } => {
                if to_index > from_index {
                    "Bring Forward"
                } else {
                    "Send Backward"
                }
            }
            Self::DeleteObject { .. } => "Delete Object",
            Self::InsertImage { .. } => "Insert Image",
            Self::ReplaceImage { .. } => "Replace Image",
            Self::AdjustImage { .. } => "Crop / Opacity",
            Self::DuplicateObject { .. } => "Duplicate Object",
        }
    }
}

/// Bounded undo/redo history stack with exact save-point dirty tracking.
pub struct HistoryStack<C: Command> {
    commands: Vec<C>,
    /// Index of the next command to be pushed (equals number of applied commands).
    cursor: usize,
    /// `cursor` value at the last successful save (if still reachable).
    saved_cursor: Option<usize>,
    max_depth: usize,
}

impl<C: Command> HistoryStack<C> {
    /// Creates an empty history stack capped at `max_depth` entries.
    pub fn new(max_depth: usize) -> Self {
        Self {
            commands: Vec::new(),
            cursor: 0,
            saved_cursor: Some(0),
            max_depth: max_depth.max(1),
        }
    }

    /// Pushes a newly executed command, discarding any redo tail.
    pub fn push(&mut self, command: C) {
        if self.cursor < self.commands.len() {
            self.commands.truncate(self.cursor);
            if self.saved_cursor.is_some_and(|saved| saved > self.cursor) {
                self.saved_cursor = None;
            }
        }
        self.commands.push(command);
        self.cursor += 1;

        if self.commands.len() > self.max_depth {
            let overflow = self.commands.len() - self.max_depth;
            self.commands.drain(0..overflow);
            self.cursor = self.cursor.saturating_sub(overflow);
            self.saved_cursor = self.saved_cursor.and_then(|s| s.checked_sub(overflow));
        }
    }

    /// Steps back one command, returning a reference to the command to undo.
    pub fn undo(&mut self) -> Option<&C> {
        if self.cursor == 0 {
            return None;
        }
        self.cursor -= 1;
        self.commands.get(self.cursor)
    }

    /// Steps forward one command, returning a reference to the command to re-apply.
    pub fn redo(&mut self) -> Option<&C> {
        if self.cursor >= self.commands.len() {
            return None;
        }
        let cmd = self.commands.get(self.cursor);
        self.cursor += 1;
        cmd
    }

    pub fn can_undo(&self) -> bool {
        self.cursor > 0
    }

    pub fn can_redo(&self) -> bool {
        self.cursor < self.commands.len()
    }

    pub fn undo_label(&self) -> Option<&str> {
        if self.cursor == 0 {
            None
        } else {
            self.commands.get(self.cursor - 1).map(Command::label)
        }
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.commands.get(self.cursor).map(Command::label)
    }

    /// Marks the current state as cleanly saved on disk.
    pub fn mark_saved(&mut self) {
        self.saved_cursor = Some(self.cursor);
    }

    /// Returns `true` when unsaved changes exist relative to the last save point.
    pub fn is_dirty(&self) -> bool {
        self.saved_cursor != Some(self.cursor)
    }

    /// Clears all history and resets dirty tracking to clean.
    pub fn clear(&mut self) {
        self.commands.clear();
        self.cursor = 0;
        self.saved_cursor = Some(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct TestCmd(&'static str);

    impl Command for TestCmd {
        fn label(&self) -> &str {
            self.0
        }
    }

    #[test]
    fn undo_redo_tracks_dirty_state_and_truncates_redo_tail() {
        let mut stack = HistoryStack::new(10);
        assert!(!stack.is_dirty());
        assert!(!stack.can_undo());

        stack.push(TestCmd("Move"));
        assert!(stack.is_dirty());
        assert_eq!(stack.undo_label(), Some("Move"));

        stack.push(TestCmd("Resize"));
        stack.mark_saved();
        assert!(!stack.is_dirty());

        assert_eq!(stack.undo().map(Command::label), Some("Resize"));
        assert!(stack.is_dirty());
        assert_eq!(stack.redo_label(), Some("Resize"));

        assert_eq!(stack.redo().map(Command::label), Some("Resize"));
        assert!(!stack.is_dirty(), "redoing back to save point clears dirty flag");

        stack.undo();
        stack.push(TestCmd("Rotate"));
        assert!(!stack.can_redo());
        assert!(stack.is_dirty());
        assert_eq!(stack.undo().map(Command::label), Some("Rotate"));
        assert!(stack.is_dirty(), "original save point was discarded on branch");
    }

    #[test]
    fn enforces_max_depth_and_shifts_saved_cursor() {
        let mut stack = HistoryStack::new(2);
        stack.push(TestCmd("A"));
        stack.mark_saved();
        stack.push(TestCmd("B"));
        stack.push(TestCmd("C"));

        assert!(stack.is_dirty());
        assert_eq!(stack.undo().map(Command::label), Some("C"));
        assert_eq!(stack.undo().map(Command::label), Some("B"));
        assert!(stack.undo().is_none());
    }
}
