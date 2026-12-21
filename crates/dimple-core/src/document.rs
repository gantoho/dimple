//! The editing document (ARCHITECTURE 5.4): annotation primitives in z order
//! plus the session's reversible command history.
//!
//! The document never stores image snapshots: undo/redo records the concrete
//! command (`Add`/`Delete`/`Replace`) and replays it backwards or forwards,
//! so history stays cheap and consistent with the primitive list. The frozen
//! base itself lives with the capture session (ARCHITECTURE 5.3); this module
//! owns only what editing changes.

use crate::annotation::Annotation;

/// Upper bound on retained undo steps. Each step stores only vector/primitive
/// data, never a bitmap, but unbounded sessions could still keep thousands of
/// cloned strokes/text strings alive. Dropping the oldest step keeps replay
/// order valid and bounds the stack.
pub const MAX_UNDO_STEPS: usize = 512;

/// One reversible document command. Indices refer to the item list at the
/// moment the command is applied; LIFO undo/redo keeps them valid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocumentEdit {
    Add {
        index: usize,
        annotation: Annotation,
    },
    Delete {
        index: usize,
        annotation: Annotation,
    },
    Replace {
        index: usize,
        before: Annotation,
        after: Annotation,
    },
}

impl DocumentEdit {
    fn apply(&self, items: &mut Vec<Annotation>, forward: bool) -> bool {
        match self {
            DocumentEdit::Add { index, annotation } => {
                if forward {
                    if *index > items.len() {
                        return false;
                    }
                    items.insert(*index, annotation.clone());
                } else {
                    if items.get(*index) != Some(annotation) {
                        return false;
                    }
                    items.remove(*index);
                }
            }
            DocumentEdit::Delete { index, annotation } => {
                if forward {
                    if items.get(*index) != Some(annotation) {
                        return false;
                    }
                    items.remove(*index);
                } else {
                    if *index > items.len() {
                        return false;
                    }
                    items.insert(*index, annotation.clone());
                }
            }
            DocumentEdit::Replace {
                index,
                before,
                after,
            } => {
                let (expected, replacement) = if forward {
                    (before, after)
                } else {
                    (after, before)
                };
                if items.get(*index) != Some(expected) {
                    return false;
                }
                items[*index] = replacement.clone();
            }
        }
        true
    }
}

/// A session's editing document: z-ordered primitives and their undo/redo
/// history. History is never persisted; it dies with the session.
#[derive(Clone, Debug, Default)]
pub struct Document {
    /// Committed primitives in z order (last drawn on top).
    pub items: Vec<Annotation>,
    undo: Vec<DocumentEdit>,
    redo: Vec<DocumentEdit>,
    /// Monotonic version of content-affecting edits (not selection
    /// translation). Renderers use it to refresh derived caches such as
    /// baked mosaic colors without rescanning the document on every paint.
    revision: u64,
}

impl Document {
    fn record_undo(&mut self, edit: DocumentEdit) {
        self.undo.push(edit);
        if self.undo.len() > MAX_UNDO_STEPS {
            self.undo.remove(0);
        }
    }

    /// Commits a new primitive as one undoable command.
    pub fn commit(&mut self, annotation: Annotation) {
        let index = self.items.len();
        self.items.push(annotation.clone());
        self.record_undo(DocumentEdit::Add { index, annotation });
        self.redo.clear();
        self.revision = self.revision.wrapping_add(1);
    }

    /// Removes the primitive at `index` as one undoable command; returns the
    /// removed primitive.
    pub fn remove(&mut self, index: usize) -> Option<Annotation> {
        if index >= self.items.len() {
            return None;
        }
        let annotation = self.items.remove(index);
        self.record_undo(DocumentEdit::Delete {
            index,
            annotation: annotation.clone(),
        });
        self.redo.clear();
        self.revision = self.revision.wrapping_add(1);
        Some(annotation)
    }

    /// Replaces the primitive at `index` as one undoable command.
    pub fn replace(&mut self, index: usize, after: Annotation) -> Option<Annotation> {
        let before = self.items.get(index)?.clone();
        if before == after {
            return Some(before);
        }
        self.items[index] = after.clone();
        self.record_undo(DocumentEdit::Replace {
            index,
            before,
            after,
        });
        self.redo.clear();
        self.revision = self.revision.wrapping_add(1);
        Some(self.items[index].clone())
    }

    /// Records a replacement that is already applied to `items` (live style
    /// or geometry editing) as one undoable command.
    pub fn record_replace(&mut self, index: usize, before: Annotation, after: Annotation) {
        if before == after {
            return;
        }
        self.record_undo(DocumentEdit::Replace {
            index,
            before,
            after,
        });
        self.redo.clear();
        self.revision = self.revision.wrapping_add(1);
    }

    /// Undoes the last command; `false` when there is nothing to undo or the
    /// recorded command no longer matches the items (the command is kept, not
    /// dropped, so a later consistent state can still replay it).
    pub fn undo(&mut self) -> bool {
        let Some(edit) = self.undo.pop() else {
            return false;
        };
        if !edit.apply(&mut self.items, false) {
            self.undo.push(edit);
            return false;
        }
        self.redo.push(edit);
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Redoes the last undone command; `false` when there is nothing to redo
    /// or the recorded command no longer matches the items.
    pub fn redo(&mut self) -> bool {
        let Some(edit) = self.redo.pop() else {
            return false;
        };
        if !edit.apply(&mut self.items, true) {
            self.redo.push(edit);
            return false;
        }
        self.undo.push(edit);
        self.revision = self.revision.wrapping_add(1);
        true
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Re-anchors every primitive and the history to new selection-local
    /// coordinates when the selection origin moves (ARCHITECTURE 5.3).
    pub fn translate(&mut self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        for item in &mut self.items {
            item.translate(dx, dy);
        }
        for edit in self.undo.iter_mut().chain(self.redo.iter_mut()) {
            match edit {
                DocumentEdit::Add { annotation, .. } | DocumentEdit::Delete { annotation, .. } => {
                    annotation.translate(dx, dy)
                }
                DocumentEdit::Replace { before, after, .. } => {
                    before.translate(dx, dy);
                    after.translate(dx, dy);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotation::{Annotation, AnnotationShape, AnnotationStyle};
    use crate::geometry::RectI;

    fn rect_annotation(left: i32) -> Annotation {
        Annotation::rectangle(
            RectI::new(left, 10, left + 20, 30),
            AnnotationStyle::default(),
        )
    }

    #[test]
    fn commit_remove_and_replace_round_trip_through_undo_redo() {
        let mut document = Document::default();
        let first = rect_annotation(0);
        let second = rect_annotation(40);
        document.commit(first.clone());
        document.commit(second.clone());
        assert_eq!(document.items, vec![first.clone(), second.clone()]);

        let replaced = rect_annotation(40);
        let updated = rect_annotation(60);
        document.replace(1, updated.clone());
        assert_eq!(document.items[1], updated);

        document.remove(0);
        assert_eq!(document.items, vec![updated.clone()]);

        assert!(document.undo());
        assert_eq!(document.items, vec![first.clone(), updated.clone()]);
        assert!(document.undo());
        assert_eq!(document.items, vec![first.clone(), replaced]);
        assert!(document.undo());
        assert_eq!(document.items, vec![first.clone()]);
        assert!(document.undo());
        assert!(!document.can_undo());
        assert!(document.items.is_empty());

        assert!(document.redo());
        assert!(document.redo());
        assert!(document.redo());
        assert!(document.redo());
        // Full replay re-executes the delete, so only the replaced primitive
        // remains.
        assert_eq!(document.items, vec![updated]);
        assert!(!document.can_redo());
    }

    #[test]
    fn stale_edits_are_reported_and_not_lost() {
        let mut document = Document::default();
        let annotation = rect_annotation(0);
        document.commit(annotation.clone());
        // Corrupt the list behind the history's back: the recorded command no
        // longer matches and must be restored instead of dropped.
        document.items.clear();
        assert!(!document.undo());
        assert!(document.can_undo());
    }

    #[test]
    fn record_replace_keeps_live_edits_undoable() {
        let mut document = Document::default();
        let before = rect_annotation(0);
        let after = rect_annotation(20);
        document.commit(before.clone());
        // The caller already applied `after` to the list.
        document.items[0] = after.clone();
        document.record_replace(0, before.clone(), after.clone());
        assert!(document.undo());
        assert_eq!(document.items[0], before);
        assert!(document.redo());
        assert_eq!(document.items[0], after);
        // A no-op replacement is not recorded.
        document.record_replace(0, after.clone(), after.clone());
        assert!(!document.can_redo());
    }

    #[test]
    fn translate_reanchors_items_and_history() {
        let mut document = Document::default();
        let first = rect_annotation(0);
        document.commit(first.clone());
        let before = rect_annotation(40);
        let after = rect_annotation(60);
        document.commit(before.clone());
        document.replace(1, after.clone());
        document.translate(100, 200);

        let mut expected_after = after;
        expected_after.translate(100, 200);
        assert_eq!(document.items[1], expected_after);

        // Undo restores the pre-replacement primitive, translated too.
        assert!(document.undo());
        let mut expected_before = before;
        expected_before.translate(100, 200);
        assert_eq!(document.items[1], expected_before);
        assert!(document.undo());
        let mut expected_first = first;
        expected_first.translate(100, 200);
        assert_eq!(document.items[0], expected_first);
        assert!(document.redo());
        assert_eq!(document.items[1], expected_before);
    }

    #[test]
    fn revision_tracks_content_edits_but_not_selection_translation() {
        let mut document = Document::default();
        let initial = document.revision();
        document.commit(rect_annotation(0));
        let after_commit = document.revision();
        assert_ne!(after_commit, initial);

        document.translate(20, 30);
        assert_eq!(document.revision(), after_commit);

        document.replace(0, rect_annotation(40));
        let after_replace = document.revision();
        assert_ne!(after_replace, after_commit);
        assert!(document.undo());
        let after_undo = document.revision();
        assert_ne!(after_undo, after_replace);
        assert!(document.redo());
        assert_ne!(document.revision(), after_undo);
    }

    #[test]
    fn undo_history_is_bounded_without_corrupting_replay() {
        let mut document = Document::default();
        let total = MAX_UNDO_STEPS + 5;
        for index in 0..total {
            document.commit(rect_annotation(index as i32));
        }
        let mut undone = 0;
        while document.undo() {
            undone += 1;
        }
        assert_eq!(undone, MAX_UNDO_STEPS);
        assert_eq!(document.items.len(), 5);
        assert!(document.redo());
        assert_eq!(
            document.items.last().map(|item| item.bounds()),
            Some(Some(RectI::new(5, 10, 25, 30)))
        );
    }

    #[test]
    fn item_shapes_stay_intact_through_history() {
        let mut document = Document::default();
        let annotation = Annotation::text(
            crate::geometry::PointI::new(4, 8),
            "hello".to_owned(),
            18,
            crate::annotation::TextExtent::new(60, 24),
            AnnotationStyle::default(),
        );
        document.commit(annotation.clone());
        document.remove(0);
        assert!(document.undo());
        assert_eq!(document.items, vec![annotation.clone()]);
        assert!(matches!(
            document.items[0].shape,
            AnnotationShape::Text { .. }
        ));
    }
}
