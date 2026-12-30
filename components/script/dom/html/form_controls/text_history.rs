/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Bounded per-control edits. Positions refer to the rope immediately before
//! and after a replacement, so no full-document snapshot is needed per key.

use std::collections::VecDeque;

use servo_base::{Rope, RopeIndex};

use servo_base::text::Utf16CodeUnits;

use super::text_input::SelectionDirection;

#[derive(Clone, Copy, PartialEq, MallocSizeOf)]
pub(super) struct SavedSelection {
    pub(super) start: Utf16CodeUnits,
    pub(super) end: Utf16CodeUnits,
    pub(super) direction: SelectionDirection,
}

const MAX_EDITS: usize = 100;
const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;

#[derive(MallocSizeOf)]
pub(super) struct TextEdit {
    pub(super) start: RopeIndex,
    pub(super) old_end: RopeIndex,
    pub(super) new_end: RopeIndex,
    pub(super) removed: String,
    pub(super) inserted: String,
    pub(super) before: SavedSelection,
    pub(super) after: SavedSelection,
}

impl TextEdit {
    fn bytes(&self) -> usize {
        self.inserted.len() + self.removed.len()
    }
}

#[derive(Default, MallocSizeOf)]
pub(super) struct EditHistory {
    // A script assignment detaches previous edits from the current text.
    // Preserve undo/redo availability but discard their text and positions.
    edits: VecDeque<Option<TextEdit>>,
    cursor: usize,
    bytes: usize,
    grouping: bool,
}

impl EditHistory {
    pub(super) fn available(&self, redo: bool) -> bool {
        if redo {
            self.cursor < self.edits.len()
        } else {
            self.cursor > 0
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.edits.is_empty()
    }

    pub(super) fn finish_group(&mut self) {
        self.grouping = false;
    }

    pub(super) fn invalidate_content(&mut self) {
        for entry in &mut self.edits {
            *entry = None;
        }
        self.bytes = 0;
        self.finish_group();
    }

    pub(super) fn record(&mut self, edit: TextEdit, composing: bool) {
        for old in self.edits.drain(self.cursor..).flatten() {
            self.bytes -= old.bytes();
        }
        // Consecutive deletions expand the original selection. Backspace
        // extends its left edge; forward delete consumes the following text.
        if self.grouping
            && edit.inserted.is_empty()
            && !composing
            && let Some(Some(last)) = self.edits.back_mut()
            && last.inserted.is_empty()
            && !last.removed.is_empty()
            && (last.start == edit.old_end || last.start == edit.start)
        {
            self.bytes += edit.bytes();
            if last.start == edit.old_end {
                last.start = edit.start;
                last.before.start = edit.before.start;
                last.before.direction = SelectionDirection::Backward;
                last.removed.insert_str(0, &edit.removed);
            } else {
                last.before.end += edit.before.end - edit.before.start;
                last.before.direction = SelectionDirection::Forward;
                last.removed.push_str(&edit.removed);
            }
            last.after = edit.after;
            last.new_end = edit.new_end;
        } else if self.grouping
            && let Some(Some(last)) = self.edits.back_mut()
            && ((composing && last.start == edit.start && last.new_end == edit.old_end)
                || (!composing
                    && edit.removed.is_empty()
                    && !last.inserted.is_empty()
                    && last.after == edit.before
                    && last.new_end == edit.start))
        {
            self.bytes -= last.bytes();
            if composing {
                last.inserted = edit.inserted;
            } else {
                last.inserted.push_str(&edit.inserted);
            }
            last.after = edit.after;
            last.new_end = edit.new_end;
            self.bytes += last.bytes();
        } else {
            self.bytes += edit.bytes();
            self.edits.push_back(Some(edit));
        }
        while self.edits.len() > MAX_EDITS || self.bytes > MAX_TEXT_BYTES {
            if let Some(Some(old)) = self.edits.pop_front() {
                self.bytes -= old.bytes();
            }
        }
        self.cursor = self.edits.len();
        self.grouping = true;
    }

    pub(super) fn apply(
        &mut self,
        rope: &mut Rope,
        redo: bool,
        writable: bool,
    ) -> Option<SavedSelection> {
        self.finish_group();
        let index = if redo {
            self.cursor += 1;
            self.cursor - 1
        } else {
            self.cursor -= 1;
            self.cursor
        };
        let edit = self.edits[index].as_ref()?;
        let (end, text, selection) = if redo {
            let end = if edit.inserted.is_empty() {
                rope.utf8_offset_to_rope_index(rope.utf16_offset_to_utf8_offset(edit.before.end))
            } else {
                edit.old_end
            };
            (end, &edit.inserted, edit.after)
        } else {
            (edit.new_end, &edit.removed, edit.before)
        };
        if writable {
            rope.replace_range(edit.start..end, text.clone());
        } else {
            // The command moves the undo cursor even when text cannot change.
            // Remaining positions are no longer valid against this value.
            self.invalidate_content();
        }
        Some(selection)
    }
}
