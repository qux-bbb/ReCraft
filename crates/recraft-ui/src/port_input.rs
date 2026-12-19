// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Editing state behind the MCP window's numeric port field.
//!
//! The field is hand-drawn (there is no gpui text-widget state behind it), so
//! this module keeps what a normal single-line text field needs: a caret, a
//! selection anchor, an uncommitted IME preview, and undo/redo history. The
//! committed text is ASCII digits, so its character offsets double as byte
//! offsets; only the composition preview may contain other characters.

use std::ops::Range;

/// The most digits a port may hold, matching the saved setting.
pub const MAX_DIGITS: usize = 5;

const UNDO_LIMIT: usize = 64;

/// What the port setting accepts from arbitrary text: digits only, at most
/// [`MAX_DIGITS`], with values above `u16::MAX` clamped to `65535`.
pub fn sanitize_port_text(text: &str) -> String {
    let digits: String = text
        .chars()
        .filter(|ch| ch.is_ascii_digit())
        .take(MAX_DIGITS)
        .collect();
    let clamped = matches!(digits.parse::<u32>(), Ok(value) if value > u32::from(u16::MAX));
    if clamped {
        u16::MAX.to_string()
    } else {
        digits
    }
}

/// A caret and its selection anchor, as character offsets into the committed
/// (digit-only) text. `anchor == caret` means a collapsed caret.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub anchor: usize,
    pub caret: usize,
}

impl Selection {
    pub fn collapsed(caret: usize) -> Self {
        Self {
            anchor: caret,
            caret,
        }
    }

    pub fn clamped(self, len: usize) -> Self {
        Self {
            anchor: self.anchor.min(len),
            caret: self.caret.min(len),
        }
    }

    /// The selected range, or `None` for a collapsed caret.
    pub fn range(self) -> Option<Range<usize>> {
        (self.anchor != self.caret)
            .then(|| self.anchor.min(self.caret)..self.anchor.max(self.caret))
    }
}

/// One painted span of the port field, in visual order. `caret` marks the span
/// whose right edge carries the text caret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub text: String,
    pub selected: bool,
    pub caret: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    text: String,
    selection: Selection,
}

/// The editing state of the MCP port field.
#[derive(Clone, Debug)]
pub struct PortInput {
    text: String,
    selection: Selection,
    marked: Option<String>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    dragging: bool,
}

impl PortInput {
    pub fn new(text: &str) -> Self {
        let text = sanitize_port_text(text);
        let selection = Selection::collapsed(text.len());
        Self {
            text,
            selection,
            marked: None,
            undo: Vec::new(),
            redo: Vec::new(),
            dragging: false,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn selection(&self) -> Selection {
        self.selection.clamped(self.text.len())
    }

    pub fn marked(&self) -> Option<&str> {
        self.marked.as_deref()
    }

    /// Adopt an external change to the committed text (a project switch, the
    /// standard-port toggle, or a test clearing the state). An unchanged
    /// text keeps the caret and history, merely clamping them to the text.
    pub fn sync(&mut self, text: &str) {
        if self.text != text {
            self.text.clear();
            self.text.push_str(text);
            self.selection = Selection::collapsed(self.text.len());
            self.marked = None;
            self.undo.clear();
            self.redo.clear();
            self.dragging = false;
        }
        let len = self.text.len();
        self.selection = self.selection.clamped(len);
    }

    /// Drop an uncommitted composition preview, leaving the committed digits.
    pub fn unmark(&mut self) -> bool {
        self.marked.take().is_some()
    }

    /// The text an IME sees: committed digits with the composition preview at
    /// the caret.
    pub fn view_text(&self) -> String {
        let caret = self.selection.caret.min(self.text.len());
        match self.marked.as_deref() {
            Some(marked) if !marked.is_empty() => {
                format!("{}{}{}", &self.text[..caret], marked, &self.text[caret..])
            }
            _ => self.text.clone(),
        }
    }

    /// The caret's byte offset inside [`Self::view_text`]: after the preview
    /// while composing, otherwise directly after the committed prefix.
    pub fn caret_in_view(&self) -> usize {
        let caret = self.selection.caret.min(self.text.len());
        match self.marked.as_deref() {
            Some(marked) if !marked.is_empty() => caret + marked.len(),
            _ => caret,
        }
    }

    /// The painted spans: unselected/selected digits, the IME preview at the
    /// caret, and a caret bar while the field is editable.
    pub fn pieces(&self, editable: bool) -> Vec<Piece> {
        if !editable {
            return vec![Piece {
                text: self.text.clone(),
                selected: false,
                caret: false,
            }];
        }
        let len = self.text.len();
        let selection = self.selection.clamped(len);
        let mut out = Vec::new();
        let mut push = |text: &str, selected: bool, caret: bool| {
            if text.is_empty() && !caret {
                return;
            }
            out.push(Piece {
                text: text.to_owned(),
                selected,
                caret,
            });
        };

        if let Some(marked) = self.marked.as_deref().filter(|marked| !marked.is_empty()) {
            let caret = selection.caret;
            let mut left = self.text[..caret].to_owned();
            left.push_str(marked);
            push(&left, false, true);
            push(&self.text[caret..], false, false);
            return out;
        }

        if let Some(range) = selection.range() {
            let caret = selection.caret;
            if caret == range.start {
                push(&self.text[..range.start], false, true);
                push(&self.text[range.clone()], true, false);
                push(&self.text[range.end..], false, false);
            } else {
                push(&self.text[..range.start], false, false);
                push(&self.text[range.clone()], true, true);
                push(&self.text[range.end..], false, false);
            }
        } else {
            let caret = selection.caret;
            push(&self.text[..caret], false, true);
            push(&self.text[caret..], false, false);
        }
        out
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            text: self.text.clone(),
            selection: self.selection,
        }
    }

    fn push_undo(&mut self) {
        if self.undo.len() == UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.undo.push(self.snapshot());
        self.redo.clear();
    }

    /// Replace the committed text and caret; record undo only when the text
    /// actually changed. Returns whether anything (including selection) moved.
    fn set_text(&mut self, text: String, selection: Selection) -> bool {
        let selection = selection.clamped(text.len());
        if text == self.text && selection == self.selection {
            return false;
        }
        if text != self.text {
            self.push_undo();
            self.text = text;
        }
        self.selection = selection;
        true
    }

    fn set_selection(&mut self, selection: Selection) -> bool {
        let selection = selection.clamped(self.text.len());
        if selection == self.selection {
            return false;
        }
        self.selection = selection;
        true
    }

    /// Commit a candidate made by insertion/deletion. The candidate already
    /// fits the digit limit; the only remaining normalization is the u16 cap.
    fn commit_candidate(&mut self, candidate: String, caret: usize) -> bool {
        let accepted = sanitize_port_text(&candidate);
        let caret = if accepted == candidate {
            caret.min(accepted.len())
        } else {
            accepted.len()
        };
        self.set_text(accepted, Selection::collapsed(caret))
    }

    /// Insert digits at the caret (replacing any selection), filtering other
    /// characters and stopping at the five-digit limit. Returns whether the
    /// state changed.
    pub fn insert(&mut self, incoming: &str) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let digits: String = incoming.chars().filter(|ch| ch.is_ascii_digit()).collect();
        if digits.is_empty() {
            return false;
        }
        let len = self.text.len();
        let selection = self.selection.clamped(len);
        let (start, end) = selection
            .range()
            .map(|range| (range.start, range.end))
            .unwrap_or((selection.caret, selection.caret));
        let kept = len - (end - start);
        let room = MAX_DIGITS.saturating_sub(kept);
        let inserted: String = digits.chars().take(room).collect();
        if inserted.is_empty() {
            return false;
        }
        let candidate = format!("{}{}{}", &self.text[..start], inserted, &self.text[end..]);
        let caret = start + inserted.len();
        self.commit_candidate(candidate, caret)
    }

    pub fn selected_text(&self) -> Option<String> {
        let selection = self.selection.clamped(self.text.len());
        selection.range().map(|range| self.text[range].to_owned())
    }

    pub fn select_all(&mut self) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let len = self.text.len();
        self.dragging = false;
        self.set_selection(Selection {
            anchor: 0,
            caret: len,
        })
    }

    pub fn move_left(&mut self, extend: bool, word: bool) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let selection = self.selection.clamped(self.text.len());
        if !extend && let Some(range) = selection.range() {
            self.dragging = false;
            return self.set_selection(Selection::collapsed(range.start));
        }
        let target = if word {
            0
        } else {
            selection.caret.saturating_sub(1)
        };
        self.move_caret_to(target, extend)
    }

    pub fn move_right(&mut self, extend: bool, word: bool) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let len = self.text.len();
        let selection = self.selection.clamped(len);
        if !extend && let Some(range) = selection.range() {
            self.dragging = false;
            return self.set_selection(Selection::collapsed(range.end));
        }
        let target = if word {
            len
        } else {
            (selection.caret + 1).min(len)
        };
        self.move_caret_to(target, extend)
    }

    pub fn move_home(&mut self, extend: bool) -> bool {
        if self.marked.is_some() {
            return false;
        }
        self.move_caret_to(0, extend)
    }

    pub fn move_end(&mut self, extend: bool) -> bool {
        if self.marked.is_some() {
            return false;
        }
        self.move_caret_to(self.text.len(), extend)
    }

    fn move_caret_to(&mut self, target: usize, extend: bool) -> bool {
        let len = self.text.len();
        let target = target.min(len);
        let selection = self.selection.clamped(len);
        let next = if extend {
            Selection {
                anchor: selection.anchor,
                caret: target,
            }
        } else {
            Selection::collapsed(target)
        };
        self.dragging = false;
        self.set_selection(next)
    }

    pub fn backspace(&mut self, word: bool) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let len = self.text.len();
        let selection = self.selection.clamped(len);
        if let Some(range) = selection.range() {
            let candidate = format!("{}{}", &self.text[..range.start], &self.text[range.end..]);
            return self.commit_candidate(candidate, range.start);
        }
        let caret = selection.caret;
        if caret == 0 {
            return false;
        }
        let start = if word { 0 } else { caret - 1 };
        let candidate = format!("{}{}", &self.text[..start], &self.text[caret..]);
        self.commit_candidate(candidate, start)
    }

    pub fn delete(&mut self, word: bool) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let len = self.text.len();
        let selection = self.selection.clamped(len);
        if let Some(range) = selection.range() {
            let candidate = format!("{}{}", &self.text[..range.start], &self.text[range.end..]);
            return self.commit_candidate(candidate, range.start);
        }
        let caret = selection.caret;
        if caret >= len {
            return false;
        }
        let end = if word { len } else { caret + 1 };
        let candidate = format!("{}{}", &self.text[..caret], &self.text[end..]);
        self.commit_candidate(candidate, caret)
    }

    pub fn cut(&mut self) -> Option<String> {
        let text = self.selected_text()?;
        if self.backspace(false) {
            Some(text)
        } else {
            None
        }
    }

    pub fn undo(&mut self) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let Some(previous) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.snapshot());
        self.text = previous.text;
        self.selection = previous.selection.clamped(self.text.len());
        self.dragging = false;
        true
    }

    pub fn redo(&mut self) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.snapshot());
        self.text = next.text;
        self.selection = next.selection.clamped(self.text.len());
        self.dragging = false;
        true
    }

    /// Mouse press in the field: place the caret (keeping the anchor for a
    /// shift-click) or, on a double click, select all digits.
    pub fn place_caret(&mut self, index: usize, extend: bool, dragging: bool) -> bool {
        let len = self.text.len();
        let index = index.min(len);
        let selection = self.selection.clamped(len);
        let next = if extend {
            Selection {
                anchor: selection.anchor,
                caret: index,
            }
        } else {
            Selection::collapsed(index)
        };
        let dropped_preview = self.marked.take().is_some();
        self.dragging = dragging;
        self.set_selection(next) || dropped_preview
    }

    /// Drag extension while the pointer button is held.
    pub fn drag_to(&mut self, index: usize) -> bool {
        if !self.dragging || self.marked.is_some() {
            return false;
        }
        let len = self.text.len();
        let selection = self.selection.clamped(len);
        self.set_selection(Selection {
            anchor: selection.anchor,
            caret: index.min(len),
        })
    }

    pub fn end_drag(&mut self) {
        self.dragging = false;
    }

    /// The byte range of the current selection (or composition) in
    /// [`Self::view_text`] when an input method does not pass one.
    fn active_view_range(&self) -> Range<usize> {
        if let Some(marked) = self.marked.as_deref() {
            let caret = self.selection.caret.min(self.text.len());
            return caret..caret + marked.len();
        }
        let selection = self.selection.clamped(self.text.len());
        selection
            .range()
            .unwrap_or(selection.caret..selection.caret)
    }

    /// Apply one platform/IME text replacement. `range` is in UTF-16 units
    /// over [`Self::view_text`]; `None` replaces the selection, the current
    /// composition, or inserts at the collapsed caret. With `composing`, the
    /// newly inserted text becomes the preview at the caret and digits outside
    /// it stay committed; otherwise everything is committed and the preview
    /// is cleared.
    pub fn replace_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        composing: bool,
    ) -> bool {
        let view = self.view_text();
        let replaced = match range {
            Some(range) => {
                let view_utf16 = view.encode_utf16().count();
                let a = utf16_to_byte(&view, range.start.min(view_utf16));
                let b = utf16_to_byte(&view, range.end.min(view_utf16));
                if a <= b { a..b } else { b..a }
            }
            None => self.active_view_range(),
        };
        let (start, end) = (replaced.start, replaced.end);
        let start = start.min(view.len());
        let end = end.max(start).min(view.len());

        if composing {
            let remaining = format!("{}{}", &view[..start], &view[end..]);
            let digits: String = remaining
                .chars()
                .filter(|ch| ch.is_ascii_digit())
                .take(MAX_DIGITS)
                .collect();
            let clamped = matches!(digits.parse::<u32>(), Ok(value) if value > u32::from(u16::MAX));
            let accepted = if clamped {
                u16::MAX.to_string()
            } else {
                digits
            };
            let before_digits = view[..start]
                .chars()
                .filter(|ch| ch.is_ascii_digit())
                .count();
            let caret = if clamped {
                accepted.len()
            } else {
                before_digits.min(accepted.len())
            };
            let new_marked = (!new_text.is_empty()).then(|| new_text.to_owned());
            let mut changed = false;
            if accepted != self.text {
                self.push_undo();
                self.text = accepted;
                changed = true;
            }
            let next_selection = Selection::collapsed(caret);
            if next_selection != self.selection {
                self.selection = next_selection;
                changed = true;
            }
            if self.marked != new_marked {
                self.marked = new_marked;
                changed = true;
            }
            self.dragging = false;
            return changed;
        }

        let new_view = format!("{}{}{}", &view[..start], new_text, &view[end..]);
        let inserted_end = start + new_text.len();
        let before_digits = new_view[..inserted_end]
            .chars()
            .filter(|ch| ch.is_ascii_digit())
            .count();
        let digits: String = new_view
            .chars()
            .filter(|ch| ch.is_ascii_digit())
            .take(MAX_DIGITS)
            .collect();
        let clamped = matches!(digits.parse::<u32>(), Ok(value) if value > u32::from(u16::MAX));
        let accepted = if clamped {
            u16::MAX.to_string()
        } else {
            digits
        };
        let caret = if clamped {
            accepted.len()
        } else {
            before_digits.min(accepted.len())
        };
        let mut changed = false;
        if accepted != self.text {
            self.push_undo();
            self.text = accepted;
            changed = true;
        }
        let next_selection = Selection::collapsed(caret);
        if next_selection != self.selection {
            self.selection = next_selection;
            changed = true;
        }
        if self.marked.take().is_some() {
            changed = true;
        }
        self.dragging = false;
        changed
    }
}

/// Map a UTF-16 offset to a byte offset in `text`, clamping to its end and
/// snapping offsets inside a surrogate pair to the character boundary.
fn utf16_to_byte(text: &str, target: usize) -> usize {
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        if units >= target {
            return index;
        }
        units += ch.len_utf16();
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caret(input: &PortInput) -> (usize, usize) {
        let selection = input.selection();
        (selection.anchor, selection.caret)
    }

    #[test]
    fn arrows_move_the_caret_and_insert_in_the_middle() {
        let mut input = PortInput::new("1234");
        assert_eq!(caret(&input), (4, 4));
        assert!(input.move_left(false, false));
        assert_eq!(caret(&input), (3, 3));
        assert!(input.insert("9"));
        assert_eq!(input.text(), "12394");
        assert_eq!(caret(&input), (4, 4));
        assert!(input.move_home(false));
        assert_eq!(caret(&input), (0, 0));
        assert!(input.move_right(false, false));
        assert_eq!(caret(&input), (1, 1));
        assert!(input.move_end(false));
        assert_eq!(caret(&input), (5, 5));
        assert!(!input.move_right(false, false), "End is the last boundary");

        // Ctrl+Left / Ctrl+Right jump the whole digits-only field.
        assert!(input.move_left(false, true));
        assert_eq!(caret(&input), (0, 0));
        assert!(input.move_right(false, true));
        assert_eq!(caret(&input), (5, 5));

        let mut short = PortInput::new("123");
        assert!(short.move_home(false));
        assert!(short.insert("9"));
        assert_eq!(short.text(), "9123");
        assert_eq!(caret(&short), (1, 1));
    }

    #[test]
    fn shift_and_select_all_replace_the_selected_digits() {
        let mut input = PortInput::new("1234");
        assert!(input.move_home(false));
        assert!(input.move_right(true, false));
        assert_eq!(caret(&input), (0, 1));
        assert_eq!(input.selected_text().as_deref(), Some("1"));
        assert!(input.insert("9"));
        assert_eq!(input.text(), "9234");
        assert_eq!(caret(&input), (1, 1));

        assert!(input.select_all());
        assert_eq!(caret(&input), (0, 4));
        assert!(input.insert("50"));
        assert_eq!(input.text(), "50");
        assert_eq!(caret(&input), (2, 2));

        // A selection moved to its left edge carries the caret before it.
        let mut input = PortInput::new("1234");
        assert!(input.move_left(true, false));
        assert_eq!(caret(&input), (4, 3));
        assert_eq!(
            input.pieces(true),
            vec![
                Piece {
                    text: "123".into(),
                    selected: false,
                    caret: true,
                },
                Piece {
                    text: "4".into(),
                    selected: true,
                    caret: false,
                },
            ]
        );
        // Left without Shift collapses to the start of the selection.
        assert!(input.move_left(false, false));
        assert_eq!(caret(&input), (3, 3));
    }

    #[test]
    fn backspace_and_delete_work_at_the_caret_and_on_a_selection() {
        let mut input = PortInput::new("1234");
        assert!(input.move_left(false, false));
        assert!(input.backspace(false));
        assert_eq!(input.text(), "124");
        assert_eq!(caret(&input), (2, 2));
        assert!(input.delete(false));
        assert_eq!(input.text(), "12");
        assert_eq!(caret(&input), (2, 2));
        assert!(!input.delete(false), "Delete at the end changes nothing");
        assert!(input.move_home(false));
        assert!(
            !input.backspace(false),
            "Backspace at the start changes nothing"
        );

        let mut word = PortInput::new("1234");
        assert!(word.move_home(false));
        assert!(word.move_right(false, false));
        assert!(word.move_right(false, false));
        assert!(word.backspace(true));
        assert_eq!(word.text(), "34");
        assert_eq!(caret(&word), (0, 0));
        assert!(word.delete(true));
        assert_eq!(word.text(), "");
        assert_eq!(caret(&word), (0, 0));

        let mut selected = PortInput::new("1234");
        assert!(selected.select_all());
        assert!(selected.backspace(false));
        assert_eq!(selected.text(), "");
        assert!(selected.undo());
        assert_eq!(selected.text(), "1234");
        assert_eq!(selected.selected_text().as_deref(), Some("1234"));
    }

    #[test]
    fn paste_and_typing_keep_digits_only_the_five_digit_limit_and_the_u16_cap() {
        let mut input = PortInput::new("12");
        assert!(input.insert("a9b0000"));
        assert_eq!(input.text(), "12900");
        assert_eq!(caret(&input), (5, 5));
        assert!(!input.insert("7"), "a full field ignores extra digits");
        assert_eq!(input.text(), "12900");

        assert!(input.select_all());
        assert!(!input.insert("中国"), "no digits means no edit");
        assert_eq!(input.text(), "12900");
        assert_eq!(caret(&input), (0, 5));
        assert!(input.insert("65536"));
        assert_eq!(input.text(), "65535");
        assert_eq!(caret(&input), (5, 5));

        let mut zeros = PortInput::new("");
        assert!(zeros.insert("00000"));
        assert_eq!(zeros.text(), "00000");
        let mut capped = PortInput::new("9999");
        assert!(capped.insert("9"));
        assert_eq!(capped.text(), "65535");
        assert_eq!(caret(&capped), (5, 5));
    }

    #[test]
    fn undo_and_redo_restore_text_and_caret() {
        let mut input = PortInput::new("1234");
        assert!(input.move_left(false, false));
        assert!(input.insert("9"));
        assert_eq!(input.text(), "12394");
        assert!(input.undo());
        assert_eq!(input.text(), "1234");
        assert_eq!(caret(&input), (3, 3));
        assert!(input.redo());
        assert_eq!(input.text(), "12394");
        assert_eq!(caret(&input), (4, 4));

        assert!(input.undo());
        assert!(input.move_home(false));
        assert!(input.move_right(false, false));
        assert!(input.insert("8"));
        assert_eq!(input.text(), "18234");
        assert!(!input.redo(), "a new edit clears the redo stack");
    }

    #[test]
    fn mouse_clicks_and_drags_place_and_extend_the_selection() {
        let mut input = PortInput::new("1234");
        assert!(input.place_caret(1, false, true));
        assert_eq!(caret(&input), (1, 1));
        assert!(input.drag_to(3));
        assert_eq!(caret(&input), (1, 3));
        assert_eq!(input.selected_text().as_deref(), Some("23"));
        input.end_drag();
        assert!(
            !input.drag_to(2),
            "moving after the button is up does nothing"
        );
        assert_eq!(caret(&input), (1, 3));

        assert!(input.place_caret(2, false, false));
        assert!(input.place_caret(4, true, true));
        assert_eq!(caret(&input), (2, 4));
        assert!(input.drag_to(0));
        assert_eq!(caret(&input), (2, 0));
        assert_eq!(input.selected_text().as_deref(), Some("12"));
    }

    #[test]
    fn cut_copies_the_selection_then_deletes_it() {
        let mut input = PortInput::new("1234");
        assert!(input.select_all());
        assert_eq!(input.cut().as_deref(), Some("1234"));
        assert_eq!(input.text(), "");
        assert!(input.undo());
        assert_eq!(input.text(), "1234");
        assert_eq!(input.selected_text().as_deref(), Some("1234"));
        assert_eq!(input.cut().as_deref(), Some("1234"));
        assert_eq!(input.cut(), None);
    }

    #[test]
    fn pieces_put_the_caret_where_it_is_and_the_ime_preview_at_the_caret() {
        let mut input = PortInput::new("1234");
        assert!(input.place_caret(1, false, false));
        assert_eq!(
            input.pieces(true),
            vec![
                Piece {
                    text: "1".into(),
                    selected: false,
                    caret: true,
                },
                Piece {
                    text: "234".into(),
                    selected: false,
                    caret: false,
                },
            ]
        );
        assert_eq!(
            input.pieces(false),
            vec![Piece {
                text: "1234".into(),
                selected: false,
                caret: false,
            }]
        );

        assert!(input.replace_range(None, "ni", true));
        assert_eq!(input.text(), "1234");
        assert_eq!(input.marked(), Some("ni"));
        assert_eq!(input.view_text(), "1ni234");
        assert_eq!(input.caret_in_view(), 3);
        assert_eq!(
            input.pieces(true),
            vec![
                Piece {
                    text: "1ni".into(),
                    selected: false,
                    caret: true,
                },
                Piece {
                    text: "234".into(),
                    selected: false,
                    caret: false,
                },
            ]
        );

        assert!(input.replace_range(None, "9", false));
        assert_eq!(input.text(), "19234");
        assert_eq!(caret(&input), (2, 2));
        assert_eq!(input.marked(), None);
    }

    #[test]
    fn composition_over_a_selection_replaces_it_and_can_be_undone() {
        let mut input = PortInput::new("1234");
        assert!(input.select_all());
        assert!(input.replace_range(None, "zhong", true));
        assert_eq!(input.text(), "");
        assert_eq!(caret(&input), (0, 0));
        assert_eq!(input.marked(), Some("zhong"));
        assert_eq!(input.view_text(), "zhong");
        assert!(input.replace_range(None, "12", false));
        assert_eq!(input.text(), "12");
        assert_eq!(caret(&input), (2, 2));
        assert_eq!(input.marked(), None);

        assert!(input.undo());
        assert_eq!(input.text(), "");
        assert!(input.undo());
        assert_eq!(input.text(), "1234");
        assert_eq!(input.selected_text().as_deref(), Some("1234"));
    }

    #[test]
    fn sync_resets_only_when_the_external_text_changed() {
        let mut input = PortInput::new("1234");
        assert!(input.place_caret(1, false, false));
        input.sync("1234");
        assert_eq!(caret(&input), (1, 1));
        input.sync("4321");
        assert_eq!(input.text(), "4321");
        assert_eq!(caret(&input), (4, 4));
        assert!(!input.undo(), "an external replacement clears undo history");
    }
}
