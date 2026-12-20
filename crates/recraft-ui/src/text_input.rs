// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Editing state behind the hand-drawn text fields (AI settings, the system-prompt
//! editor and the AI sidebar's multiline chat prompt).
//!
//! There is no gpui text-widget state behind these fields, so this module keeps what a
//! normal editor needs: a caret and selection in byte offsets that always sit on character
//! boundaries, an uncommitted IME preview, and undo/redo history. Offsets on the wire
//! ([`TextInput::replace_range`]) are UTF-16 units, like the platform text services use.
//!
//! [`TextInput::single_line`] folds pasted newlines and tabs into spaces; [`TextInput::multiline`]
//! keeps newlines so the system-prompt editor behaves like a small text area.

use std::ops::Range;

const UNDO_LIMIT: usize = 64;

/// A caret and its selection anchor, as byte offsets into the committed text.
/// `anchor == caret` means a collapsed caret.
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

    pub fn range(self) -> Option<Range<usize>> {
        (self.anchor != self.caret)
            .then(|| self.anchor.min(self.caret)..self.anchor.max(self.caret))
    }

    fn clamped(self, text: &str) -> Self {
        Self {
            anchor: floor_char_boundary(text, self.anchor),
            caret: floor_char_boundary(text, self.caret),
        }
    }
}

/// One painted span of a row, in visual order. `caret` marks the span whose right
/// edge carries the text caret.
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

/// The editable text of one field.
#[derive(Clone, Debug)]
pub struct TextInput {
    text: String,
    selection: Selection,
    marked: Option<String>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    dragging: bool,
    multiline: bool,
}

impl TextInput {
    /// A field that never holds a newline: pasted line breaks become spaces.
    pub fn single_line(text: &str) -> Self {
        Self::new(normalize_single_line(text), false)
    }

    /// A small text area whose committed text may contain `\n`; CRLF is normalised.
    pub fn multiline(text: &str) -> Self {
        Self::new(normalize_multiline(text), true)
    }

    fn new(text: String, multiline: bool) -> Self {
        let selection = Selection::collapsed(text.len());
        Self {
            text,
            selection,
            marked: None,
            undo: Vec::new(),
            redo: Vec::new(),
            dragging: false,
            multiline,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_multiline(&self) -> bool {
        self.multiline
    }

    pub fn selection(&self) -> Selection {
        self.selection.clamped(&self.text)
    }

    pub fn marked(&self) -> Option<&str> {
        self.marked.as_deref()
    }

    /// Adopt an external change to the committed text. An unchanged text keeps the
    /// caret and history, merely clamping them to the text.
    pub fn sync(&mut self, text: &str) {
        let text = if self.multiline {
            normalize_multiline(text)
        } else {
            normalize_single_line(text)
        };
        if self.text != text {
            self.text = text;
            self.selection = Selection::collapsed(self.text.len());
            self.marked = None;
            self.undo.clear();
            self.redo.clear();
            self.dragging = false;
        }
        self.selection = self.selection.clamped(&self.text);
    }

    /// Drop an uncommitted composition preview, leaving the committed text.
    pub fn unmark(&mut self) -> bool {
        self.marked.take().is_some()
    }

    /// The text an IME sees: committed text with the composition preview at the caret.
    pub fn view_text(&self) -> String {
        let caret = floor_char_boundary(&self.text, self.selection.caret);
        match self.marked.as_deref() {
            Some(marked) if !marked.is_empty() => {
                format!("{}{}{}", &self.text[..caret], marked, &self.text[caret..])
            }
            _ => self.text.clone(),
        }
    }

    /// The caret's byte offset inside [`Self::view_text`]: after the preview while
    /// composing, otherwise directly after the committed prefix.
    pub fn caret_in_view(&self) -> usize {
        let caret = floor_char_boundary(&self.text, self.selection.caret);
        match self.marked.as_deref() {
            Some(marked) if !marked.is_empty() => caret + marked.len(),
            _ => caret,
        }
    }

    /// Logical rows (split on `\n`) of painted spans. Soft wrapping is the renderer's
    /// business: the editor model and vertical movement work on logical lines.
    pub fn rows(&self, editable: bool) -> Vec<Vec<Piece>> {
        if !editable {
            return self
                .view_text()
                .split('\n')
                .map(|line| {
                    vec![Piece {
                        text: line.to_owned(),
                        selected: false,
                        caret: false,
                    }]
                })
                .collect();
        }
        let view = self.view_text();
        let composing = self
            .marked
            .as_deref()
            .is_some_and(|marked| !marked.is_empty());
        // While composing, the whole preview sits after the caret: no selection highlight
        // is drawn and the caret bar follows the preview.
        let (range, caret) = if composing {
            (None, self.caret_in_view().min(view.len()))
        } else {
            let selection = self.selection.clamped(&self.text);
            (selection.range(), selection.caret.min(view.len()))
        };
        let mut rows = Vec::new();
        let mut start = 0;
        loop {
            let end = view[start..]
                .find('\n')
                .map(|offset| start + offset)
                .unwrap_or(view.len());
            rows.push(line_pieces(&view, start, end, range.clone(), caret));
            if end == view.len() {
                break;
            }
            start = end + 1;
        }
        rows
    }

    /// Visual rows after soft-wrapping at `max_width` pixels, measuring each
    /// character with `advance`. It follows the real glyph widths, so wide CJK
    /// fallback glyphs wrap at the same place the editor paints them. No newlines
    /// are inserted into the committed text.
    pub fn rows_wrapped_by(
        &self,
        editable: bool,
        max_width: f32,
        mut advance: impl FnMut(char) -> f32,
    ) -> Vec<Vec<Piece>> {
        wrap_rows_by(self.rows(editable), max_width.max(1.0), &mut advance)
    }

    fn push_undo(&mut self) {
        if self.undo.len() == UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.undo.push(Snapshot {
            text: self.text.clone(),
            selection: self.selection,
        });
        self.redo.clear();
    }

    fn set_selection(&mut self, selection: Selection) -> bool {
        let selection = selection.clamped(&self.text);
        if selection == self.selection {
            return false;
        }
        self.selection = selection;
        true
    }

    /// Replace the committed text and the caret, recording undo when the text changed.
    fn set_text(&mut self, text: String, caret: usize) -> bool {
        let caret = floor_char_boundary(&text, caret);
        let selection = Selection::collapsed(caret);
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

    fn normalized(&self, incoming: &str) -> String {
        if self.multiline {
            normalize_multiline(incoming)
        } else {
            normalize_single_line(incoming)
        }
    }

    /// Insert plain text at the caret (replacing a selection). Used for paste, Enter in
    /// the prompt editor and the tests. Returns whether the state changed.
    pub fn insert(&mut self, incoming: &str) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let accepted = self.normalized(incoming);
        if accepted.is_empty() {
            return false;
        }
        let selection = self.selection.clamped(&self.text);
        let (start, end) = selection
            .range()
            .map(|range| (range.start, range.end))
            .unwrap_or((selection.caret, selection.caret));
        let mut next = String::with_capacity(self.text.len() + accepted.len());
        next.push_str(&self.text[..start]);
        next.push_str(&accepted);
        next.push_str(&self.text[end..]);
        let caret = start + accepted.len();
        self.dragging = false;
        self.set_text(next, caret)
    }

    pub fn selected_text(&self) -> Option<String> {
        let selection = self.selection.clamped(&self.text);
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

    fn move_caret_to(&mut self, target: usize, extend: bool) -> bool {
        let target = floor_char_boundary(&self.text, target);
        let selection = self.selection.clamped(&self.text);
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

    pub fn move_left(&mut self, extend: bool, word: bool) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let selection = self.selection.clamped(&self.text);
        if !extend && let Some(range) = selection.range() {
            self.dragging = false;
            return self.set_selection(Selection::collapsed(range.start));
        }
        let target = if word {
            previous_word_start(&self.text, selection.caret)
        } else {
            previous_boundary(&self.text, selection.caret)
        };
        self.move_caret_to(target, extend)
    }

    pub fn move_right(&mut self, extend: bool, word: bool) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let selection = self.selection.clamped(&self.text);
        if !extend && let Some(range) = selection.range() {
            self.dragging = false;
            return self.set_selection(Selection::collapsed(range.end));
        }
        let target = if word {
            next_word_end(&self.text, selection.caret)
        } else {
            next_boundary(&self.text, selection.caret)
        };
        self.move_caret_to(target, extend)
    }

    pub fn move_home(&mut self, extend: bool) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let caret = self.selection.clamped(&self.text).caret;
        let target = if self.multiline {
            self.text[..caret]
                .rfind('\n')
                .map(|index| index + 1)
                .unwrap_or(0)
        } else {
            0
        };
        self.move_caret_to(target, extend)
    }

    pub fn move_end(&mut self, extend: bool) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let caret = self.selection.clamped(&self.text).caret;
        let target = if self.multiline {
            self.text[caret..]
                .find('\n')
                .map(|offset| caret + offset)
                .unwrap_or(self.text.len())
        } else {
            self.text.len()
        };
        self.move_caret_to(target, extend)
    }

    /// Move to the previous/next logical line keeping the column (character count).
    /// Only the multi-line editor uses this; a single-line field ignores Up/Down.
    pub fn move_vertical(&mut self, up: bool, extend: bool) -> bool {
        if !self.multiline || self.marked.is_some() {
            return false;
        }
        let caret = self.selection.clamped(&self.text).caret;
        let mut starts = vec![0usize];
        for (index, ch) in self.text.char_indices() {
            if ch == '\n' {
                starts.push(index + 1);
            }
        }
        let Some(current) = starts.iter().rposition(|start| *start <= caret) else {
            return false;
        };
        let next = if up {
            if current == 0 {
                return self.move_caret_to(0, extend);
            }
            current - 1
        } else {
            if current + 1 >= starts.len() {
                return self.move_caret_to(self.text.len(), extend);
            }
            current + 1
        };
        let line_start = starts[current];
        let column = self.text[line_start..caret].chars().count();
        let target_start = starts[next];
        let target_end = starts
            .get(next + 1)
            .map(|start| start - 1)
            .unwrap_or(self.text.len());
        let mut target = target_end;
        for (seen, (offset, _)) in self.text[target_start..target_end]
            .char_indices()
            .enumerate()
        {
            if seen == column {
                target = target_start + offset;
                break;
            }
        }
        self.move_caret_to(target, extend)
    }

    /// Remove the selected range, or the character before/after the caret. Returns
    /// whether the text or the caret changed.
    pub fn backspace(&mut self, word: bool) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let selection = self.selection.clamped(&self.text);
        if let Some(range) = selection.range() {
            return self.remove_range(range);
        }
        let caret = selection.caret;
        if caret == 0 {
            return false;
        }
        let start = if word {
            previous_word_start(&self.text, caret)
        } else {
            previous_boundary(&self.text, caret)
        };
        self.remove_range(start..caret)
    }

    pub fn delete(&mut self, word: bool) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let selection = self.selection.clamped(&self.text);
        if let Some(range) = selection.range() {
            return self.remove_range(range);
        }
        let caret = selection.caret;
        if caret >= self.text.len() {
            return false;
        }
        let end = if word {
            next_word_end(&self.text, caret)
        } else {
            next_boundary(&self.text, caret)
        };
        self.remove_range(caret..end)
    }

    fn remove_range(&mut self, range: Range<usize>) -> bool {
        let mut next = String::with_capacity(self.text.len());
        next.push_str(&self.text[..range.start]);
        next.push_str(&self.text[range.end..]);
        self.dragging = false;
        self.set_text(next, range.start)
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
        self.redo.push(Snapshot {
            text: self.text.clone(),
            selection: self.selection,
        });
        self.text = previous.text;
        self.selection = previous.selection.clamped(&self.text);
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
        self.undo.push(Snapshot {
            text: self.text.clone(),
            selection: self.selection,
        });
        self.text = next.text;
        self.selection = next.selection.clamped(&self.text);
        self.dragging = false;
        true
    }

    /// Mouse press in the field: place the caret (keeping the anchor for a shift
    /// click) or, on a double click, select everything.
    pub fn place_caret(&mut self, index: usize, extend: bool, dragging: bool) -> bool {
        let index = floor_char_boundary(&self.text, index);
        let selection = self.selection.clamped(&self.text);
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
        let index = floor_char_boundary(&self.text, index);
        let selection = self.selection.clamped(&self.text);
        self.set_selection(Selection {
            anchor: selection.anchor,
            caret: index,
        })
    }

    pub fn end_drag(&mut self) {
        self.dragging = false;
    }

    /// The byte range of the current selection (or composition) in [`Self::view_text`]
    /// when an input method does not pass one.
    fn active_view_range(&self) -> Range<usize> {
        if let Some(marked) = self.marked.as_deref() {
            let caret = floor_char_boundary(&self.text, self.selection.caret);
            return caret..caret + marked.len();
        }
        let selection = self.selection.clamped(&self.text);
        selection
            .range()
            .unwrap_or(selection.caret..selection.caret)
    }

    /// Apply one platform/IME text replacement. `range` is in UTF-16 units over
    /// [`Self::view_text`]; `None` replaces the selection, the current composition, or
    /// inserts at the collapsed caret. With `composing`, the newly inserted text
    /// becomes the preview at the caret and the committed text stays put; otherwise
    /// everything is committed and the preview is cleared.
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
        let start = replaced.start.min(view.len());
        let end = replaced.end.max(start).min(view.len());
        let inserted = self.normalized(new_text);
        if composing {
            // Start from the view without the replaced range (the view holds only
            // committed text around the preview) and commit that, keeping the new
            // preview separate at the caret.
            let mut remaining = String::with_capacity(view.len());
            remaining.push_str(&view[..start]);
            remaining.push_str(&view[end..]);
            let accepted = self.normalized(&remaining);
            let caret = floor_char_boundary(&accepted, start.min(accepted.len()));
            let new_marked = (!inserted.is_empty()).then_some(inserted);
            let mut changed = false;
            if accepted != self.text {
                self.push_undo();
                self.text = accepted;
                changed = true;
            }
            let next = Selection::collapsed(caret).clamped(&self.text);
            if next != self.selection {
                self.selection = next;
                changed = true;
            }
            if self.marked != new_marked {
                self.marked = new_marked;
                changed = true;
            }
            self.dragging = false;
            return changed;
        }

        let mut candidate = String::with_capacity(view.len() + inserted.len());
        candidate.push_str(&view[..start]);
        candidate.push_str(&inserted);
        candidate.push_str(&view[end..]);
        let candidate = self.normalized(&candidate);
        let caret = floor_char_boundary(&candidate, start + inserted.len());
        let mut changed = false;
        if candidate != self.text {
            self.push_undo();
            self.text = candidate;
            changed = true;
        }
        let next = Selection::collapsed(caret).clamped(&self.text);
        if next != self.selection {
            self.selection = next;
            changed = true;
        }
        if self.marked.take().is_some() {
            changed = true;
        }
        self.dragging = false;
        changed
    }
}

fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn previous_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    if index == 0 {
        return 0;
    }
    index -= 1;
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn next_boundary(text: &str, index: usize) -> usize {
    let len = text.len();
    let mut index = index.min(len);
    if index >= len {
        return len;
    }
    index += 1;
    while index < len && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

fn previous_word_start(text: &str, caret: usize) -> usize {
    let mut index = caret.min(text.len());
    // Skip the non-word run before the caret first (whitespace, punctuation, URLs' `://`).
    while index > 0 {
        let start = previous_boundary(text, index);
        let ch = text[start..index].chars().next_back().unwrap_or(' ');
        if is_word(ch) {
            break;
        }
        index = start;
    }
    while index > 0 {
        let start = previous_boundary(text, index);
        let ch = text[start..index].chars().next_back().unwrap_or(' ');
        if !is_word(ch) {
            break;
        }
        index = start;
    }
    index
}

fn next_word_end(text: &str, caret: usize) -> usize {
    let len = text.len();
    let mut index = caret.min(len);
    while index < len {
        let end = next_boundary(text, index);
        let ch = text[index..end].chars().next().unwrap_or(' ');
        if is_word(ch) {
            break;
        }
        index = end;
    }
    while index < len {
        let end = next_boundary(text, index);
        let ch = text[index..end].chars().next().unwrap_or(' ');
        if !is_word(ch) {
            break;
        }
        index = end;
    }
    index
}

/// Floor a byte index to a character boundary of `text`, clamped to its length.
fn floor_char_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// Map a UTF-16 offset to a byte offset in `text`, clamping to its end and snapping
/// offsets inside a surrogate pair to the character boundary.
fn utf16_to_byte(text: &str, target: usize) -> usize {
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        if units >= target {
            return index;
        }
        units += ch.len_utf16();
        if units > target {
            return index;
        }
    }
    text.len()
}

fn normalize_single_line(text: &str) -> String {
    text.chars()
        .filter(|ch| *ch != '\0')
        .map(|ch| match ch {
            '\r' | '\n' | '\t' => ' ',
            other => other,
        })
        .collect()
}

fn normalize_multiline(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    text.chars().filter(|ch| *ch != '\0').collect()
}

/// Split one logical line `[start..end]` of `view` into selected/unselected pieces and
/// place the caret on the piece whose right edge is `caret` (an empty caret piece at the
/// line start when the caret sits there, which also covers an empty line).
fn line_pieces(
    view: &str,
    start: usize,
    end: usize,
    range: Option<Range<usize>>,
    caret: usize,
) -> Vec<Piece> {
    let mut bounds = vec![start, end];
    if let Some(range) = range.clone() {
        if range.start >= start && range.start <= end {
            bounds.push(range.start);
        }
        if range.end >= start && range.end <= end {
            bounds.push(range.end);
        }
    }
    if caret >= start && caret <= end {
        bounds.push(caret);
    }
    bounds.sort_unstable();
    bounds.dedup();
    let mut out = Vec::new();
    if caret == start {
        out.push(Piece {
            text: String::new(),
            selected: false,
            caret: true,
        });
    }
    for pair in bounds.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a >= b {
            continue;
        }
        let selected = range
            .as_ref()
            .is_some_and(|range| a >= range.start && b <= range.end);
        out.push(Piece {
            text: view[a..b].to_owned(),
            selected,
            caret: caret == b,
        });
    }
    if out.is_empty() {
        out.push(Piece {
            text: String::new(),
            selected: false,
            caret: false,
        });
    }
    out
}

fn wrap_rows_by(
    rows: Vec<Vec<Piece>>,
    max_width: f32,
    advance: &mut dyn FnMut(char) -> f32,
) -> Vec<Vec<Piece>> {
    let mut out: Vec<Vec<Piece>> = Vec::new();
    for row in rows {
        let mut current: Vec<Piece> = Vec::new();
        let mut width = 0.0f32;
        for piece in row {
            if piece.text.is_empty() {
                current.push(piece);
                continue;
            }
            let mut part = String::new();
            for ch in piece.text.chars() {
                let w = advance(ch).max(0.0);
                if (!current.is_empty() || !part.is_empty()) && width + w > max_width {
                    if !part.is_empty() {
                        current.push(Piece {
                            text: std::mem::take(&mut part),
                            selected: piece.selected,
                            caret: false,
                        });
                    }
                    out.push(std::mem::take(&mut current));
                    width = 0.0;
                }
                part.push(ch);
                width += w;
            }
            current.push(Piece {
                text: part,
                selected: piece.selected,
                caret: piece.caret,
            });
        }
        if !current.is_empty() {
            out.push(current);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_typing_moves_and_deletes_at_the_caret() {
        let mut input = TextInput::single_line("ac");
        input.place_caret(1, false, false);
        assert!(input.insert("b"));
        assert_eq!(input.text(), "abc");
        assert_eq!(input.selection(), Selection::collapsed(2));
        assert!(input.backspace(false));
        assert_eq!(input.text(), "ac");
        assert_eq!(input.selection(), Selection::collapsed(1));
        assert!(input.delete(false));
        assert_eq!(input.text(), "a");
        assert!(!input.delete(false));
    }

    #[test]
    fn selection_replace_shift_selection_and_select_all_work() {
        let mut input = TextInput::single_line("hello");
        input.select_all();
        assert_eq!(input.selected_text().as_deref(), Some("hello"));
        assert!(input.insert("hi"));
        assert_eq!(input.text(), "hi");
        input.sync("hello world");
        input.place_caret(0, false, false);
        for _ in 0..20 {
            input.move_right(true, false);
        }
        let selection = input.selection();
        assert!(selection.anchor < selection.caret);
        assert_eq!(input.selected_text().as_deref(), Some("hello world"));
        assert!(input.backspace(false));
        assert_eq!(input.text(), "");
    }

    #[test]
    fn cutting_copying_and_undo_redo_keep_the_text_consistent() {
        let mut input = TextInput::single_line("abc");
        input.select_all();
        assert_eq!(input.cut().as_deref(), Some("abc"));
        assert_eq!(input.text(), "");
        assert!(input.undo());
        assert_eq!(input.text(), "abc");
        assert!(input.redo());
        assert_eq!(input.text(), "");
        assert!(input.insert("xy"));
        assert!(input.undo());
        assert_eq!(input.text(), "");
    }

    #[test]
    fn single_line_fields_fold_pasted_newlines_and_tabs_into_spaces() {
        let mut input = TextInput::single_line("ab");
        input.select_all();
        assert!(input.insert("https://x\r\ny\tz"));
        assert_eq!(input.text(), "https://x  y z");
        assert!(!input.text().contains('\n'));
    }

    #[test]
    fn unicode_carets_never_split_a_character() {
        let mut input = TextInput::single_line("a你😀b");
        // Caret starts at the end (byte 9); move left across b, then the emoji to
        // the boundary before it (byte 4).
        assert!(input.move_left(false, false));
        assert_eq!(input.selection(), Selection::collapsed(8)); // before 'b'
        assert!(input.move_left(false, false));
        assert_eq!(input.selection(), Selection::collapsed(4)); // before '😀'
        assert!(input.backspace(false));
        assert_eq!(input.text(), "a😀b");
        assert!(input.insert("你"));
        assert_eq!(input.text(), "a你😀b");
        assert_eq!(input.text().len(), 9, "你 is three bytes and 😀 four");
        assert_eq!(input.selection(), Selection::collapsed(4));
        // A platform UTF-16 range may split a surrogate pair; it snaps to character
        // boundaries, here removing the whole emoji.
        assert!(input.replace_range(Some(3..4), "x", false));
        assert_eq!(input.text(), "a你xb");
        assert_eq!(input.selection(), Selection::collapsed(5));
    }

    #[test]
    fn composition_keeps_the_committed_text_and_places_the_preview_at_the_caret() {
        let mut input = TextInput::single_line("ab");
        assert!(input.replace_range(Some(2..2), "zhong", true));
        assert_eq!(input.text(), "ab");
        assert_eq!(input.marked(), Some("zhong"));
        assert_eq!(input.view_text(), "abzhong");
        assert_eq!(input.caret_in_view(), 7);
        assert!(input.replace_range(Some(2..7), "中文", false));
        assert_eq!(input.text(), "ab中文");
        assert_eq!(input.marked(), None);
        assert_eq!(input.selection(), Selection::collapsed(8));
    }

    #[test]
    fn multiline_home_end_and_vertical_movement_follow_logical_lines() {
        let mut input = TextInput::multiline("abc\nde\nf");
        assert!(input.move_vertical(true, false));
        // From the end of the last line to the end of the previous line (column clamp).
        assert_eq!(input.selection(), Selection::collapsed(5));
        assert!(input.move_home(false));
        assert_eq!(input.selection(), Selection::collapsed(4));
        assert!(input.move_end(false));
        assert_eq!(input.selection(), Selection::collapsed(6));
        assert!(input.move_vertical(true, false));
        assert_eq!(input.selection(), Selection::collapsed(2));
        assert!(input.move_vertical(false, false));
        assert_eq!(input.selection(), Selection::collapsed(6));
        // Enter splits the line at the caret; Backspace joins it again, and Delete
        // removes the line break at the caret.
        assert!(input.insert("\n"));
        assert_eq!(input.text(), "abc\nde\n\nf");
        assert_eq!(input.selection(), Selection::collapsed(7));
        assert!(input.insert("x"));
        assert_eq!(input.text(), "abc\nde\nx\nf");
        assert!(input.move_home(false));
        assert_eq!(input.selection(), Selection::collapsed(7));
        assert!(input.backspace(false));
        assert_eq!(input.text(), "abc\ndex\nf");
        assert!(input.insert("\n"));
        assert_eq!(input.text(), "abc\nde\nx\nf");
        // Delete at the end of "de" joins the next line.
        input.place_caret(6, false, false);
        assert!(input.delete(false));
        assert_eq!(input.text(), "abc\ndex\nf");
    }

    #[test]
    fn word_movement_skips_punctuation_and_stops_at_word_edges() {
        let mut input = TextInput::single_line("https://api.example.com/v1");
        input.place_caret(0, false, false);
        assert!(input.move_right(false, true));
        assert_eq!(input.selection().caret, 5); // https
        assert!(input.move_right(false, true));
        assert_eq!(input.selection().caret, 11); // api
        assert!(input.move_right(false, true));
        assert_eq!(input.selection().caret, 19); // example
        assert!(input.move_left(false, true));
        assert_eq!(input.selection().caret, 12);
    }

    #[test]
    fn painted_rows_mark_selected_spans_and_a_caret_on_the_right_edge() {
        let mut input = TextInput::single_line("abc");
        input.place_caret(1, false, false);
        let rows = input.rows(true);
        assert_eq!(rows.len(), 1);
        let line = &rows[0];
        assert_eq!(line[0].text, "a");
        assert!(line[0].caret);
        assert_eq!(line[1].text, "bc");
        assert!(!line[1].caret);

        let mut input = TextInput::multiline("ab\n\ncd");
        input.sync("ab\n\ncd");
        input.place_caret(3, false, false);
        let rows = input.rows(true);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1].len(), 1, "an empty line still has a caret span");
        assert!(rows[1][0].caret);
        input.select_all();
        let rows = input.rows(true);
        let selected: String = rows
            .iter()
            .flatten()
            .filter(|piece| piece.selected)
            .map(|piece| piece.text.as_str())
            .collect();
        assert_eq!(selected, "abcd");
    }

    #[test]
    fn a_long_line_wraps_without_changing_the_text_and_keeps_its_caret() {
        // One logical line, wrapped every 4 characters.
        let input = TextInput::multiline("abcdefghij");
        let rows = input.rows_wrapped_by(true, 20.0, |_| 5.0);
        let texts: Vec<String> = rows
            .iter()
            .map(|row| row.iter().map(|piece| piece.text.as_str()).collect())
            .collect();
        assert_eq!(texts, ["abcd", "efgh", "ij"]);
        assert!(rows[2].last().is_some_and(|piece| piece.caret));
        assert_eq!(input.text(), "abcdefghij", "wrapping inserts no newlines");

        // The caret at the end of the second visual chunk stays at that chunk's end.
        let mut input = TextInput::multiline("abcdefghij");
        input.place_caret(8, false, false);
        let rows = input.rows_wrapped_by(true, 20.0, |_| 5.0);
        assert!(rows[1].last().is_some_and(|piece| piece.caret));
        assert!(rows[2].last().is_some_and(|piece| !piece.caret));

        // Wrap boundaries split selected spans without losing the selection flag.
        let mut input = TextInput::multiline("abcdefgh");
        input.place_caret(0, false, false);
        for _ in 0..8 {
            input.move_right(true, false);
        }
        let rows = input.rows_wrapped_by(true, 15.0, |_| 5.0);
        let selected: String = rows
            .iter()
            .flatten()
            .filter(|piece| piece.selected)
            .map(|piece| piece.text.as_str())
            .collect();
        assert_eq!(selected, "abcdefgh");
        assert_eq!(rows.len(), 3);
    }

    /// Pixel wrapping follows real advances: wide CJK glyphs take twice the
    /// room of ASCII here, and each visual row starts a fresh width budget.
    #[test]
    fn pixel_wrapping_uses_glyph_widths_and_preserves_selection() {
        let mut input = TextInput::multiline("你的AB你的");
        input.select_all();
        let rows = input.rows_wrapped_by(true, 25.0, |ch| if ch.is_ascii() { 5.0 } else { 10.0 });
        let texts: Vec<String> = rows
            .iter()
            .map(|row| row.iter().map(|piece| piece.text.as_str()).collect())
            .collect();
        // 你(10) 的(10) fits 20; A(5) would be 25 -> actually fits exactly; B(5) overflows.
        assert_eq!(texts, ["你的A", "B你的"]);
        assert!(
            rows.iter().flatten().all(|piece| piece.selected),
            "wrapping must keep the selection on every split piece"
        );
        assert_eq!(input.text(), "你的AB你的", "wrapping never edits the text");
    }

    #[test]
    fn pixel_wrapping_keeps_a_single_oversized_glyph_on_its_own_row() {
        let input = TextInput::multiline("A你B");
        let rows = input.rows_wrapped_by(true, 8.0, |ch| if ch.is_ascii() { 5.0 } else { 20.0 });
        let texts: Vec<String> = rows
            .iter()
            .map(|row| row.iter().map(|piece| piece.text.as_str()).collect())
            .collect();
        assert_eq!(texts, ["A", "你", "B"]);
    }
}
