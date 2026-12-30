// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Pseudo-C pane (ADR-017 C3): line-number gutter, syntax colouring, row cursor,
//! `/` for the trailing comment, `V` for a stack-variable rename, `N` for
//! renaming any displayed variable and matching-bracket highlighting.
//!
//! The pane owns its cursor so the same widget can later host stack-variable
//! renames (C5). Commands go through the shell like every other edit.
//!
//! The listing follows IDA's pseudocode window: the gutter shows **line
//! numbers**, not addresses (the address of a row is on the gutter's tooltip),
//! and the C text is painted per token by [`crate::syntax`].

use gpui_kit::base::ElementExt as _;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::*;
use gpui_kit::{
    Bounds, ClipboardItem, Context, EntityInputHandler, Focusable, HighlightStyle, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, SharedString, StyledText, TestSupportExt,
    TextAlign, UTF16Selection, UniformListScrollHandle, Window, div, rgb, uniform_list,
};

use recraft_common::Address;
use std::cell::Cell;
use std::collections::{BTreeMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

use crate::disasm::{XrefRow, XrefView};
use crate::metrics::px;
use crate::syntax;

pub const ROW_H: f32 = 19.0;

/// Space the gutter reserves left of the line number for the fold toggle.
const FOLD_W: f32 = 12.0;

/// Advance of one 12 px Consolas cell. Indent guides line up with the
/// indentation columns; the glyphs themselves are laid out by `StyledText`.
const CODE_CHAR_W: f32 = 6.6;

/// Horizontal offset of a guide on indentation column `column` inside the
/// code cell. Like Winc's editor (and VS Code), guides mark their block's
/// header indentation: the function-body guide sits at column 0, the for-body
/// guide at column 4, and so on, one indent step left of the block contents.
fn indent_guide_left(column: usize) -> f32 {
    10.0 + column as f32 * CODE_CHAR_W
}

/// The single row IDA leaves behind when the local declarations are collapsed.
const COLLAPSED_ZH: &str = "    // [局部变量声明已折叠，按 + 展开]";
const COLLAPSED_EN: &str = "    // [COLLAPSED LOCAL DECLARATIONS. PRESS + TO EXPAND]";

/// Width reserved for one gutter digit. The font is 12 px Consolas (~6.6 px per
/// character); the margin keeps a five-digit count inside the gutter when the
/// system falls back to a wider monospace face. The number is right-aligned, so
/// a little slack only widens the empty space left of it.
const DIGIT_W: f32 = 8.0;

/// What `X` resolved under the pseudocode caret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum XrefTarget {
    /// The caret sits on whitespace, punctuation, a keyword, a type or a register
    /// (or a string literal the decompiler did not record): keep the old behaviour
    /// and list the statement address's own references.
    Statement,
    /// Keyboard-only row cursor found nothing the pane itself knows: let the
    /// workspace resolve the row's first known symbol, else use its address.
    Row,
    /// An IDA-style auto name or a printed `0x…` address.
    Symbol { name: String, addr: Address },
    /// A quoted string literal: references to its data address.
    Literal(Address),
    /// A plain identifier the session resolves by name (a renamed function,
    /// global or import).
    Name(String),
    /// A local variable or parameter of the function on screen: its references
    /// are the uses inside this function, not address cross-references.
    Local(String),
    /// An identifier neither the pane nor the session knows.
    Unknown(String),
}

/// One row of a local variable's cross-reference list: a row of the decompiled
/// function that mentions the variable and IDA's use letter (`r`, `w`, `o`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalXrefRow {
    pub addr: u64,
    /// Index into the view's raw (comment-merged) rows: following the use lands
    /// on exactly this line even when several declaration rows share an address.
    pub row: usize,
    pub kind: char,
    pub kind_name: &'static str,
    pub text: String,
}

/// Edits the pane raises; the workspace executes them against the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Trailing pseudo-C comment (`CommentKind::Pseudo`); empty text deletes it.
    Trailing(Address, String),
    /// Rename the stack variable at `offset` in the function owning `Address`.
    VarName(Address, i64, String),
    /// Rename the variable currently shown as `from` in the function owning `Address`
    /// (`N`). The workspace resolves the displayed name to a stack slot or a
    /// recovered-local alias before executing the command.
    RenameVariable {
        addr: Address,
        from: String,
        to: String,
    },
    /// IDA's Tab from the pseudocode view: go back to the listing.
    FocusListing,
    /// `X`: list the references to the item under the caret. `anchor` is the
    /// row's statement address, so the window measures Up/Down from the
    /// statement the user was reading.
    XrefsTo { target: XrefTarget, anchor: Address },
    /// `Ctrl+J`: list the references the cursor row's instruction makes.
    XrefsFrom(Address),
    /// Follow a row of the decompiler's cross-reference window: stay in the
    /// decompile view where the target has a pseudo-C row, else fall back to
    /// the listing for data.
    XrefFollow(Address),
    /// Follow a local variable's use row to its exact pseudocode row.
    FollowXrefRow { addr: Address, row: usize },
    /// Double-click: follow `addr` in the listing.
    Follow(Address),
}

gpui_kit::actions!(recraft_pseudo, [ToggleListing]);

/// One decompiled row: the address it maps back to, its text, and the coloured
/// slices of it. The spans are found once when the body is installed, not on
/// every frame.
pub struct Row {
    pub addr: u64,
    /// `SharedString` so a frame clones a refcount, not the text.
    pub text: SharedString,
    spans: Vec<syntax::Span>,
    /// Byte offset where the user's pseudo comment starts (at its `//`), when the
    /// row carries one. Code actions parse only [`Row::code`], so a name, quoted
    /// literal or `var_XX` inside a comment is never a jump or rename target.
    comment_from: Option<usize>,
}

impl Row {
    pub fn new(addr: u64, text: impl Into<SharedString>) -> Self {
        Self::with_comment(addr, text, None)
    }

    fn with_comment(addr: u64, text: impl Into<SharedString>, comment_from: Option<usize>) -> Self {
        let text: SharedString = text.into();
        let spans = syntax::spans(&text);
        Self {
            addr,
            text,
            spans,
            comment_from,
        }
    }

    /// The decompiled code before the user's trailing comment. Without a user
    /// comment this is the whole row, including any comment the decompiler wrote.
    fn code(&self) -> &str {
        match self.comment_from {
            // The separator inserted before the `//` marker belongs to the
            // presentation, not to the decompiler's code text.
            Some(from) => self.text[..from].trim_end(),
            None => &self.text,
        }
    }

    /// What [`StyledText`] paints for this row: every token's byte range and its
    /// class colour. Kept separate from `render` so the colouring can be asserted
    /// without a window.
    fn highlights(&self) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
        self.spans
            .iter()
            .map(|span| {
                (
                    span.start..span.end,
                    HighlightStyle {
                        color: Some(rgb(span.kind.color()).into()),
                        ..Default::default()
                    },
                )
            })
            .collect()
    }

    /// End of the decompiler's code on this row (before a user comment).
    fn code_end(&self) -> usize {
        self.comment_from.unwrap_or(self.text.len())
    }

    /// Whether `range` sits inside a string literal or a comment.
    fn in_literal_or_comment(&self, range: &Range<usize>) -> bool {
        self.spans.iter().any(|span| {
            matches!(span.kind, syntax::Kind::String | syntax::Kind::Comment)
                && span.start < range.end
                && range.start < span.end
        })
    }

    /// Whole-word occurrences of `name` in this row's code, excluding text
    /// literals, comments and member accesses.
    fn variable_occurrences(&self, name: &str) -> Vec<Range<usize>> {
        let code = &self.text[..self.code_end()];
        identifier_ranges(code)
            .into_iter()
            .filter(|range| {
                &code[range.clone()] == name
                    && !preceded_by_member_access(code, range.start)
                    && !self.in_literal_or_comment(range)
            })
            .collect()
    }

    /// Byte offset of the first assignment operator in this row's code.
    ///
    /// Comparisons (`==`, `!=`, `<=`, `>=`) are not stores; a compound
    /// assignment (`+=`, `|=`, …) still ends in a storing `=`.
    fn assignment_position(&self) -> Option<usize> {
        let bytes = self.text.as_bytes();
        for index in 0..self.code_end() {
            if bytes[index] != b'=' {
                continue;
            }
            if self.in_literal_or_comment(&(index..index + 1)) {
                continue;
            }
            if bytes.get(index + 1) == Some(&b'=') {
                continue;
            }
            let previous = index.checked_sub(1).and_then(|at| bytes.get(at)).copied();
            if matches!(previous, Some(b'=' | b'!' | b'<' | b'>')) {
                continue;
            }
            return Some(index);
        }
        None
    }

    /// Type letter of this row's first mention of local `name`, as IDA's xrefs
    /// dialog shows it: `w` when the row stores into it, `o` when it takes its
    /// address, `r` when it reads it.
    fn use_letter(&self, name: &str) -> char {
        let Some(range) = self.variable_occurrences(name).into_iter().next() else {
            return 'r';
        };
        let before = self.text[..range.start].trim_end();
        if before.ends_with('&') {
            return 'o';
        }
        let after = self.text[range.end..].trim_start();
        if after.starts_with("++")
            || after.starts_with("--")
            || before.ends_with("++")
            || before.ends_with("--")
        {
            return 'w';
        }
        match self.assignment_position() {
            Some(operator) if range.start < operator => 'w',
            _ => 'r',
        }
    }

    /// The variable name under `byte`, if that token is a selectable variable:
    /// a known local/parameter, or a plain (uncoloured) identifier. Keywords,
    /// types, registers and symbol names are not selected.
    fn selectable_variable_at(&self, byte: usize, locals: &HashSet<String>) -> Option<String> {
        let code = &self.text[..self.code_end()];
        let range = identifier_ranges(code)
            .into_iter()
            .find(|range| range.start <= byte && byte < range.end)?;
        self.selectable_variable_in(range, locals)
    }

    /// Whether the identifier at `range` is a renameable variable: a known local
    /// or parameter, or a plain uncoloured identifier (never a keyword, type,
    /// register, symbol, member access, comment or literal).
    fn selectable_variable_in(
        &self,
        range: Range<usize>,
        locals: &HashSet<String>,
    ) -> Option<String> {
        let code = &self.text[..self.code_end()];
        if preceded_by_member_access(code, range.start) || self.in_literal_or_comment(&range) {
            return None;
        }
        let name = &code[range.clone()];
        if locals.contains(name) {
            return Some(name.to_owned());
        }
        let coloured = self
            .spans
            .iter()
            .any(|span| span.start < range.end && range.start < span.end);
        (!coloured).then(|| name.to_owned())
    }

    /// Variable token under a caret byte, including the token ending right at
    /// the caret (the caret drawn after the variable's last glyph).
    fn rename_variable_at(&self, byte: usize, locals: &HashSet<String>) -> Option<String> {
        let code = &self.text[..self.code_end()];
        let ranges = identifier_ranges(code);
        let range = ranges
            .iter()
            .find(|range| range.start <= byte && byte < range.end)
            .cloned()
            .or_else(|| ranges.into_iter().find(|range| range.end == byte))?;
        self.selectable_variable_in(range, locals)
    }

    /// First renameable variable on the row, for keyboard-only `N` (the pane's
    /// cursor is a row until the user clicks or drags inside the text).
    fn first_selectable_variable(&self, locals: &HashSet<String>) -> Option<String> {
        let code = &self.text[..self.code_end()];
        identifier_ranges(code)
            .into_iter()
            .find_map(|range| self.selectable_variable_in(range, locals))
    }

    /// Token colours plus, while `selected` is set, a background on every
    /// occurrence of that variable. Syntax spans and selection ranges may touch
    /// (e.g. an uppercased renamed local is painted as a symbol), so split both
    /// at every boundary into non-overlapping styled runs.
    #[cfg(test)]
    fn highlights_with_selection(
        &self,
        selected: Option<&str>,
        wash: gpui_kit::Hsla,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        self.highlights_with_marks(selected, wash, None, wash, &[], wash)
    }

    /// Token colours plus the background washes the pane can paint: the
    /// occurrences of a clicked variable, the matching bracket pair and the
    /// user's character selection. The selection wins where they overlap,
    /// because it is the text `Ctrl+C` copies, then the bracket pair, then the
    /// variable occurrences. All boundaries are split into non-overlapping runs.
    fn highlights_with_marks(
        &self,
        selected: Option<&str>,
        wash: gpui_kit::Hsla,
        text_selection: Option<Range<usize>>,
        text_wash: gpui_kit::Hsla,
        brackets: &[Range<usize>],
        bracket_wash: gpui_kit::Hsla,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let occurrences = selected
            .map(|name| self.variable_occurrences(name))
            .unwrap_or_default();
        let text_selection = text_selection.and_then(|range| {
            let start = clamp_boundary(&self.text, range.start);
            let end = clamp_boundary(&self.text, range.end);
            (start < end).then_some(start..end)
        });
        let brackets: Vec<Range<usize>> = brackets
            .iter()
            .filter_map(|range| {
                let start = clamp_boundary(&self.text, range.start);
                let end = clamp_boundary(&self.text, range.end);
                (start < end).then_some(start..end)
            })
            .collect();
        if occurrences.is_empty() && text_selection.is_none() && brackets.is_empty() {
            return self.highlights();
        }
        let mut boundaries: Vec<usize> = self
            .spans
            .iter()
            .flat_map(|span| [span.start, span.end])
            .chain(
                occurrences
                    .iter()
                    .flat_map(|range| [range.start, range.end]),
            )
            .collect();
        for range in &brackets {
            boundaries.push(range.start);
            boundaries.push(range.end);
        }
        if let Some(range) = &text_selection {
            boundaries.push(range.start);
            boundaries.push(range.end);
        }
        boundaries.sort_unstable();
        boundaries.dedup();
        let mut highlights = Vec::new();
        for pair in boundaries.windows(2) {
            let (start, end) = (pair[0], pair[1]);
            if start == end {
                continue;
            }
            let color = self
                .spans
                .iter()
                .find(|span| span.start <= start && end <= span.end)
                .map(|span| rgb(span.kind.color()).into());
            let variable_background = occurrences
                .iter()
                .any(|range| range.start <= start && end <= range.end)
                .then_some(wash);
            let selection_background = text_selection
                .as_ref()
                .is_some_and(|range| range.start <= start && end <= range.end)
                .then_some(text_wash);
            let bracket_background = brackets
                .iter()
                .any(|range| range.start <= start && end <= range.end)
                .then_some(bracket_wash);
            let background = selection_background
                .or(bracket_background)
                .or(variable_background);
            if color.is_some() || background.is_some() {
                highlights.push((
                    start..end,
                    HighlightStyle {
                        color,
                        background_color: background,
                        ..Default::default()
                    },
                ));
            }
        }
        highlights
    }
}

/// A caret position in the pseudocode body: the displayed row and a UTF-8 byte
/// offset into that row's text. Display rows include the folded placeholder, so
/// the selection is cleared whenever folding or a new body changes that table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct TextPos {
    row: usize,
    byte: usize,
}

/// The user's character selection: `anchor` is where the drag or Shift-click
/// started, `head` is the moving end. An empty selection (anchor == head) is a
/// caret; `Ctrl+C` then copies the cursor row like the listing does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TextSelection {
    anchor: TextPos,
    head: TextPos,
}

impl TextSelection {
    /// Start and end in reading order, independent of drag direction.
    fn ordered(self) -> (TextPos, TextPos) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }
}

/// Clamp a byte offset to a character boundary of `text`.
fn clamp_boundary(text: &str, byte: usize) -> usize {
    let mut byte = byte.min(text.len());
    while byte > 0 && !text.is_char_boundary(byte) {
        byte -= 1;
    }
    byte
}

/// Whether `ch` is one of the three bracket pairs the pseudo-C view matches.
fn is_bracket(ch: char) -> bool {
    matches!(ch, '(' | ')' | '[' | ']' | '{' | '}')
}

fn is_open_bracket(ch: char) -> bool {
    matches!(ch, '(' | '[' | '{')
}

fn brackets_pair(open: char, close: char) -> bool {
    matches!((open, close), ('(', ')') | ('[', ']') | ('{', '}'))
}

/// The bracket character starting at `byte`, only when it is real code rather
/// than part of a comment or quoted literal.
fn bracket_at(row: &Row, byte: usize) -> Option<char> {
    let ch = row.text.get(byte..)?.chars().next()?;
    if !is_bracket(ch) || row.in_literal_or_comment(&(byte..byte + ch.len_utf8())) {
        return None;
    }
    Some(ch)
}

/// Background wash for the matching bracket pair, kept distinct from the
/// variable-selection accent wash and the text-selection colour.
fn bracket_wash() -> gpui_kit::Hsla {
    let mut wash: gpui_kit::Hsla = rgb(crate::theme::success()).into();
    wash.a = 0.34;
    wash
}

/// The bracket cells of `pair` that fall on displayed row `ix`.
fn bracket_ranges_on_row(
    pair: Option<(TextPos, TextPos)>,
    ix: usize,
    text: &str,
) -> Vec<Range<usize>> {
    let Some((open, close)) = pair else {
        return Vec::new();
    };
    [open, close]
        .into_iter()
        .filter(|position| position.row == ix)
        .filter_map(|position| {
            let byte = clamp_boundary(text, position.byte);
            let ch = text[byte..].chars().next()?;
            is_bracket(ch).then_some(byte..byte + ch.len_utf8())
        })
        .collect()
}

/// The part of one displayed row covered by the character selection, if any.
fn selection_range_on_row(
    selection: Option<TextSelection>,
    row: usize,
    text: &str,
) -> Option<Range<usize>> {
    let (start, end) = selection?.ordered();
    if start == end || row < start.row || row > end.row {
        return None;
    }
    let from = if row == start.row {
        clamp_boundary(text, start.byte)
    } else {
        0
    };
    let to = if row == end.row {
        clamp_boundary(text, end.byte)
    } else {
        text.len()
    };
    (from < to).then_some(from..to)
}

/// Keep a pointer inside the text's vertical band. The row centers the glyphs,
/// so a drag near the top or bottom edge of the 19 px row can sit outside the
/// glyph box; the horizontal position should still pick the right character.
fn clamp_to_text_bounds(
    layout: &gpui_kit::TextLayout,
    position: gpui_kit::Point<Pixels>,
) -> gpui_kit::Point<Pixels> {
    let bounds = layout.bounds();
    gpui_kit::point(
        position.x,
        position.y.clamp(bounds.top(), bounds.bottom() - px(1.0)),
    )
}

/// Byte index of the glyph under the pointer. This is what variable lookup
/// wants: clicking any part of `v2` must identify the whole token.
fn glyph_byte_at(
    layout: &gpui_kit::TextLayout,
    text: &str,
    position: gpui_kit::Point<Pixels>,
) -> usize {
    let position = clamp_to_text_bounds(layout, position);
    match layout.index_for_position(position) {
        Ok(index) | Err(index) => clamp_boundary(text, index),
    }
}

/// Byte offset of the caret nearest the pointer, snapping to the nearer glyph
/// edge. Text selection uses this so dragging to the middle of a character
/// includes it when moving right, just like a text editor.
fn caret_byte_at(
    layout: &gpui_kit::TextLayout,
    text: &str,
    position: gpui_kit::Point<Pixels>,
) -> usize {
    let position = clamp_to_text_bounds(layout, position);
    let raw = glyph_byte_at(layout, text, position);
    if raw >= text.len() {
        return text.len();
    }
    let Some(ch) = text[raw..].chars().next() else {
        return text.len();
    };
    let next = raw + ch.len_utf8();
    let (Some(start), Some(end)) = (
        layout.position_for_index(raw),
        layout.position_for_index(next),
    ) else {
        return raw;
    };
    if position.x > (start.x + end.x) / 2.0 {
        next
    } else {
        raw
    }
}

/// Word under the pointer for a double click: a whole identifier when there is
/// one, otherwise the single character (the previous one at end of row).
fn word_range_at(text: &str, byte: usize) -> Range<usize> {
    let byte = clamp_boundary(text, byte);
    if let Some(range) = identifier_ranges(text)
        .into_iter()
        .find(|range| range.start <= byte && byte < range.end)
    {
        return range;
    }
    if byte < text.len() {
        let end = byte + text[byte..].chars().next().map_or(0, char::len_utf8);
        byte..end
    } else if byte > 0 {
        let start = text[..byte]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index);
        start..byte
    } else {
        0..0
    }
}

/// One displayed row: a decompiled row, the line that stands in for the
/// collapsed local-variable declarations, or the one-line summary of a
/// collapsed statement/block. The payload of [`Slot::Collapsed`] indexes
/// [`PseudoView::blocks`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Row(usize),
    Folded,
    Collapsed(usize),
}

/// The source line number an editor shows for this visible row. Folding only
/// removes rows; it never renumbers the remaining code.
fn slot_line_number(
    slot: Slot,
    display_index: usize,
    blocks: &[FoldBlock],
    declaration_line: Option<usize>,
) -> usize {
    match slot {
        Slot::Row(raw) => raw + 1,
        Slot::Collapsed(block) => blocks
            .get(block)
            .map_or(display_index + 1, |block| block.header + 1),
        Slot::Folded => declaration_line.unwrap_or(display_index) + 1,
    }
}

/// Stable identity of a foldable block. Decompiler output is replaced as a
/// whole when the function is refreshed (rename, comment, language switch), so
/// byte offsets would drift with the text. The decompiler row number and the
/// function key survive those refreshes; `ordinal` keeps two blocks that start
/// on one decompiler row apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct FoldKey {
    function: u64,
    raw_row: usize,
    ordinal: usize,
}

/// What kind of compound statement a brace-delimited fold block is. The kind
/// chooses the context-menu wording; every variant folds the same way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockKind {
    Function,
    If,
    Else,
    Loop,
    Switch,
    Do,
    Block,
}

/// A foldable brace-delimited block. Collapsing it hides rows `header + 1` up
/// to and including `end` and leaves a one-line summary at `header`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FoldBlock {
    key: FoldKey,
    /// Raw (merged-comment) row that carries the block's opening brace.
    header: usize,
    /// Leading spaces of the header, i.e. the block's indentation level.
    header_indent: usize,
    /// Byte offset of that `{` in the header row.
    open_byte: usize,
    /// Last row hidden by the fold, inclusive.
    end: usize,
    kind: BlockKind,
}

/// Which fold a gutter box, key press or context-menu entry acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FoldTarget {
    Declarations,
    Block(usize),
}

/// IDA's context-menu wording for a collapsed/expanded block. A function body
/// and a plain brace block read differently from a control-flow statement.
fn block_fold_label(kind: BlockKind, collapsed: bool, lang: crate::i18n::Lang) -> &'static str {
    use crate::i18n::pick;
    match (kind, collapsed) {
        (BlockKind::Function, false) => pick(lang, "折叠函数体", "Collapse function body"),
        (BlockKind::Function, true) => pick(lang, "展开函数体", "Expand function body"),
        (BlockKind::Block, false) => pick(lang, "折叠代码块", "Collapse block"),
        (BlockKind::Block, true) => pick(lang, "展开代码块", "Expand block"),
        (_, false) => pick(lang, "折叠语句", "Collapse statement"),
        (_, true) => pick(lang, "展开语句", "Expand statement"),
    }
}

fn starts_with_keyword(text: &str, keyword: &str) -> bool {
    text.strip_prefix(keyword).is_some_and(|rest| {
        !rest
            .chars()
            .next()
            .is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
    })
}

fn leading_word(text: &str) -> &str {
    let text = text.trim_start();
    let end = text
        .char_indices()
        .find(|(_, ch)| !(ch.is_alphanumeric() || *ch == '_'))
        .map_or(text.len(), |(index, _)| index);
    &text[..end]
}

/// Classify a statement header from the code before its opening brace. An
/// `else`/`else if` header starts with the `}` that closes the previous branch.
fn block_kind(header: &str) -> BlockKind {
    let trimmed = header.trim();
    let after_close = trimmed
        .strip_prefix('}')
        .map_or(trimmed, |rest| rest.trim_start());
    match leading_word(after_close) {
        "if" => BlockKind::If,
        "else" => BlockKind::Else,
        "for" | "while" => BlockKind::Loop,
        "switch" => BlockKind::Switch,
        "do" => BlockKind::Do,
        _ if trimmed.ends_with(')') && !trimmed.starts_with('}') => BlockKind::Function,
        _ => BlockKind::Block,
    }
}

/// A matched pair of braces in code (never in comments or string/character
/// literals).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BracePair {
    open_row: usize,
    open_byte: usize,
    close_row: usize,
    close_byte: usize,
}

fn brace_pairs(rows: &[Row]) -> Vec<BracePair> {
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut pairs = Vec::new();
    for (row_ix, row) in rows.iter().enumerate() {
        for (byte, ch) in row.text.char_indices() {
            if ch != '{' && ch != '}' {
                continue;
            }
            if row.in_literal_or_comment(&(byte..byte + 1)) {
                continue;
            }
            if ch == '{' {
                stack.push((row_ix, byte));
            } else if let Some((open_row, open_byte)) = stack.pop() {
                pairs.push(BracePair {
                    open_row,
                    open_byte,
                    close_row: row_ix,
                    close_byte: byte,
                });
            }
        }
    }
    pairs
}

/// Every foldable compound statement in `rows`.
///
/// A decompiler block header ends with its `{` (a trailing pseudo comment is
/// allowed) and its closing `}` starts the close row. That excludes braces in
/// initialisers or one-line constructs. An `if` fold covers the whole
/// if/else-if/else chain; an `else` header starts its own inner fold, so
/// collapsing an `else` branch leaves the then-branch visible.
fn fold_blocks(rows: &[Row], owners: &[Option<usize>], function_key: u64) -> Vec<FoldBlock> {
    let mut pairs: Vec<BracePair> = brace_pairs(rows)
        .into_iter()
        .filter(|pair| {
            if pair.open_row >= pair.close_row {
                return false;
            }
            let open_row = &rows[pair.open_row];
            let open_code = &open_row.text[..open_row.code_end()];
            if !open_code
                .get(pair.open_byte + 1..)
                .is_some_and(|tail| tail.trim().is_empty())
            {
                return false;
            }
            let close_row = &rows[pair.close_row];
            let close_code = &close_row.text[..close_row.code_end()];
            close_code
                .get(..pair.close_byte)
                .is_some_and(|head| head.trim().is_empty())
        })
        .collect();
    pairs.sort_by_key(|pair| pair.open_row);
    let mut open_at = BTreeMap::new();
    for (index, pair) in pairs.iter().enumerate() {
        open_at.insert(pair.open_row, index);
    }

    let mut blocks = Vec::new();
    let mut ordinals: BTreeMap<usize, usize> = BTreeMap::new();
    for pair in &pairs {
        let mut end = pair.close_row;
        let mut close_byte = pair.close_byte;
        // `} else {` and `} else if (...) {` both close the previous branch and
        // open the next one on the row that ends the previous fold's brace pair.
        for _ in 0..=pairs.len() {
            let close_row = &rows[end];
            let code = &close_row.text[..close_row.code_end()];
            let Some(after) = code.get(close_byte + 1..) else {
                break;
            };
            if !starts_with_keyword(after.trim_start(), "else") {
                break;
            }
            let Some(&next_index) = open_at.get(&end) else {
                break;
            };
            let next = pairs[next_index];
            end = next.close_row;
            close_byte = next.close_byte;
        }
        let header = pair.open_row;
        let raw_row = owners.get(header).copied().flatten().unwrap_or(header);
        let ordinal = ordinals.entry(raw_row).or_insert(0);
        let kind = block_kind(&rows[header].text[..pair.open_byte]);
        let header_indent = rows[header]
            .text
            .chars()
            .take_while(|ch| *ch == ' ')
            .count();
        blocks.push(FoldBlock {
            key: FoldKey {
                function: function_key,
                raw_row,
                ordinal: *ordinal,
            },
            header,
            header_indent,
            open_byte: pair.open_byte,
            end,
            kind,
        });
        *ordinal += 1;
    }
    blocks.sort_by_key(|block| block.header);
    blocks
}

/// Indent-guide columns (in character cells) for a row inside `blocks`.
///
/// Every enclosing block contributes a guide at its header's indentation, the
/// way Winc's editor does: a function body gets a guide at column 0, a `for`
/// body one at column 4, and so on, each one indent step left of the contents.
/// Only rows indented deeper than that header carry it, so a closing brace, a
/// header, or a `} else {` row at the same level does not get a guide drawn
/// through its first glyph. Comment continuation rows are aligned far to the
/// right but can only inherit the guides of their enclosing blocks.
fn indent_guide_columns(blocks: &[FoldBlock], row: usize, own_indent: usize) -> Vec<usize> {
    let mut columns: Vec<usize> = blocks
        .iter()
        .filter(|block| block.header < row && row <= block.end)
        .map(|block| block.header_indent)
        .filter(|column| *column < own_indent)
        .collect();
    columns.sort_unstable();
    columns.dedup();
    columns
}

/// One row after the user's pseudo comments have been laid into the body.
#[derive(Debug, PartialEq, Eq)]
struct MergedRow {
    addr: u64,
    text: String,
    /// Byte offset of the inserted `//`, `None` for an uncommented source row.
    comment_from: Option<usize>,
    /// The raw decompiler row this display row belongs to. Orphan comments have
    /// no raw row: they are shown at the end, outside the declarations fold.
    owner: Option<usize>,
}

/// Append each stored pseudo comment to the first decompiler row with its
/// address, like IDA's trailing comment column. Extra comment lines follow on
/// their own rows aligned under the first marker; comments whose address no
/// longer appears in the output become comment-only rows at the end.
fn merge_pseudo_comments(
    rows: &[(u64, String)],
    comments: &BTreeMap<u64, String>,
) -> Vec<MergedRow> {
    let mut remaining = comments.clone();
    remaining.retain(|_, text| !text.is_empty());
    let mut out = Vec::with_capacity(rows.len() + remaining.len());
    for (owner, (addr, raw)) in rows.iter().enumerate() {
        let Some(text) = remaining.remove(addr) else {
            out.push(MergedRow {
                addr: *addr,
                text: raw.clone(),
                comment_from: None,
                owner: Some(owner),
            });
            continue;
        };
        let mut parts = text.lines();
        let first = parts.next().unwrap_or_default();
        let mut line = raw.clone();
        let from = line.len() + 2;
        line.push_str("  // ");
        line.push_str(first);
        out.push(MergedRow {
            addr: *addr,
            text: line,
            comment_from: Some(from),
            owner: Some(owner),
        });
        for extra in parts {
            let mut line = " ".repeat(raw.chars().count() + 2);
            let from = line.len();
            line.push_str("// ");
            line.push_str(extra);
            out.push(MergedRow {
                addr: *addr,
                text: line,
                comment_from: Some(from),
                owner: Some(owner),
            });
        }
    }
    // BTreeMap iteration keeps orphan comments ordered by address.
    for (addr, text) in remaining {
        for line in text.lines() {
            let mut row = String::from("// ");
            row.push_str(line);
            out.push(MergedRow {
                addr,
                text: row,
                comment_from: Some(0),
                owner: None,
            });
        }
    }
    out
}

fn is_identifier(token: &str) -> bool {
    let mut chars = token.chars();
    chars
        .next()
        .is_some_and(|ch| ch.is_alphabetic() || ch == '_')
        && chars.all(|ch| ch.is_alphanumeric() || ch == '_')
}

/// Whole identifier tokens (letters, digits and `_`, not starting with a digit)
/// with their byte ranges. Accepts non-ASCII names too, matching
/// [`is_identifier`], since a variable can be renamed through the UI's IME input.
fn identifier_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start: Option<usize> = None;
    for (index, ch) in text.char_indices() {
        if ch.is_alphanumeric() || ch == '_' {
            if start.is_none() {
                start = Some(index);
            }
        } else if let Some(begin) = start.take() {
            let first = text[begin..].chars().next().unwrap_or(' ');
            if first.is_alphabetic() || first == '_' {
                ranges.push(begin..index);
            }
        }
    }
    if let Some(begin) = start {
        let first = text[begin..].chars().next().unwrap_or(' ');
        if first.is_alphabetic() || first == '_' {
            ranges.push(begin..text.len());
        }
    }
    ranges
}

/// Whether the token at `start` is a struct/class member access (`x.f` / `x->f`).
fn preceded_by_member_access(text: &str, start: usize) -> bool {
    let before = text[..start].trim_end();
    before.ends_with('.') || before.ends_with("->")
}

/// Characters that can spell a symbol name in pseudo-C. `$`, `@` and `?` cover
/// IDA-style names and MSVC decorations; Unicode letters cover user renames.
fn is_xref_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '$' | '@' | '?')
}

/// Symbol-like tokens of a row's code (`v1`, `sub_140001000`, `0x140036648`),
/// skipping string literals and comments.
fn xref_token_ranges(row: &Row) -> Vec<Range<usize>> {
    let code_end = row.code_end();
    let code = &row.text[..code_end];
    let mut ranges = Vec::new();
    let mut start = None;
    for (index, ch) in code.char_indices() {
        if is_xref_char(ch) {
            if start.is_none() {
                start = Some(index);
            }
        } else if let Some(begin) = start.take() {
            ranges.push(begin..index);
        }
    }
    if let Some(begin) = start {
        ranges.push(begin..code.len());
    }
    ranges.retain(|range| !row.in_literal_or_comment(range));
    ranges
}

/// Whether `range` is a C keyword, a printed type or a register: none of them
/// has cross-references, so `X` there keeps the statement-address fallback.
fn row_is_keyword_type_or_register(row: &Row, range: &Range<usize>) -> bool {
    row.spans.iter().any(|span| {
        matches!(
            span.kind,
            syntax::Kind::Keyword | syntax::Kind::Type | syntax::Kind::Register
        ) && span.start < range.end
            && range.start < span.end
    })
}

/// Inner text of the double-quoted string literal whose span contains the caret
/// boundary `byte` (the caret right after the closing quote still counts).
fn string_literal_at(row: &Row, byte: usize) -> Option<&str> {
    row.spans.iter().find_map(|span| {
        if span.kind != syntax::Kind::String {
            return None;
        }
        let quoted = row.text.get(span.start..span.end)?;
        if quoted.len() < 2 || !quoted.starts_with('"') || !quoted.ends_with('"') {
            return None;
        }
        (byte > span.start && byte <= span.end).then_some(&quoted[1..quoted.len() - 1])
    })
}

/// Address encoded in an IDA-style auto name, whatever item the prefix names:
/// `sub_140001000`, `loc_1400010b9`, `qword_140036648`, `off_140034670`, …
pub(crate) fn labelled_address(symbol: &str) -> Option<Address> {
    const PREFIXES: [&str; 17] = [
        "sub", "loc", "locret", "unk", "byte", "word", "dword", "qword", "xmmword", "ymmword",
        "zmmword", "flt", "dbl", "off", "stru", "asc", "ord",
    ];
    let (prefix, hex) = symbol.split_once('_')?;
    if !PREFIXES.contains(&prefix) {
        return None;
    }
    if hex.is_empty() || !hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(hex, 16).ok().map(Address::new)
}

/// Address a numeric literal of the pseudo-C listing spells: `0x140036648`.
/// Only that spelling counts — a bare decimal is a constant, never an address.
pub(crate) fn pseudo_address_literal(text: &str) -> Option<Address> {
    let hex = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))?
        .replace('_', "");
    if hex.is_empty() || hex.len() > 16 || !hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(&hex, 16).ok().map(Address::new)
}

/// Names declared in the rows of the function's declaration block.
fn declaration_name(text: &str) -> Option<String> {
    let code = text.split("//").next().unwrap_or(text).trim();
    let declarator = code.split(';').next().unwrap_or(code);
    let declarator = declarator.split('=').next().unwrap_or(declarator);
    let declarator = declarator.split('[').next().unwrap_or(declarator);
    identifier_ranges(declarator)
        .last()
        .map(|range| declarator[range.clone()].to_owned())
}

/// Names of the parameters of a one-line decompiler signature (`… name(…){`).
fn signature_param_names(text: &str) -> Vec<String> {
    let code = text.split("//").next().unwrap_or(text).trim();
    if !code.ends_with('{') {
        return Vec::new();
    }
    let Some(open) = code.find('(') else {
        return Vec::new();
    };
    let Some(close) = code.rfind(')') else {
        return Vec::new();
    };
    if close <= open + 1 {
        return Vec::new();
    }
    let mut names = Vec::new();
    for part in code[open + 1..close].split(',') {
        let identifiers = identifier_ranges(part);
        // `int64 arg1` / `char **argv`: the last identifier is the name. A lone
        // `void` (or an unnamed type) has fewer than two tokens and is skipped.
        if identifiers.len() >= 2
            && let Some(last) = identifiers.last()
        {
            names.push(part[last.clone()].to_owned());
        }
    }
    names
}

/// Local names of a function: parameters from the signature plus the names
/// declared in its local declaration block. Renamed variables are covered
/// because the decompiler output already carries their new names.
fn local_variable_names(
    rows: &[(u64, String)],
    declarations: Option<Range<usize>>,
) -> HashSet<String> {
    let mut names = HashSet::new();
    match declarations {
        Some(range) => {
            for (index, (_, text)) in rows.iter().enumerate() {
                if index < range.start {
                    names.extend(signature_param_names(text));
                } else if index < range.end
                    && let Some(name) = declaration_name(text)
                {
                    names.insert(name);
                }
            }
        }
        None => {
            for (_, text) in rows {
                let params = signature_param_names(text);
                if !params.is_empty() {
                    names.extend(params);
                    break;
                }
            }
        }
    }
    names
}

/// Whether `text` is one line of the declaration block the decompiler emits
/// after the function signature: `uint32 v4; // rax` or `uint8 var_30[0x28];`.
///
/// The first body statement must never be mistaken for a declaration, so a
/// statement keyword in type position (`return sub_…;`, `goto loc_…;`) rejects
/// the line, as do initialisers and calls. Anything this does not recognise
/// stops the block: the fold then covers the declarations before it, nothing
/// of the body, which is safe even if the decompiler grows a new local form.
fn is_declaration(text: &str) -> bool {
    let line = text.trim();
    if line.is_empty() || line.starts_with("//") || line.starts_with("/*") {
        return false;
    }
    let code = match line.split_once("//") {
        Some((code, _)) => code.trim_end(),
        None => line,
    };
    let Some(inner) = code.strip_suffix(';') else {
        return false;
    };
    if inner.contains('=') || inner.contains('(') {
        return false;
    }
    let mut parts = inner.split_whitespace();
    let (Some(ty), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let keyword = matches!(
        ty,
        "return"
            | "goto"
            | "case"
            | "default"
            | "if"
            | "else"
            | "while"
            | "for"
            | "do"
            | "switch"
            | "break"
            | "continue"
            | "sizeof"
    );
    if keyword || !is_identifier(ty) {
        return false;
    }
    match name.split_once('[') {
        Some((base, rest)) => {
            is_identifier(base)
                && rest.strip_suffix(']').is_some_and(|size| {
                    !size.is_empty()
                        && size.chars().all(|ch| {
                            ch.is_ascii_alphanumeric()
                                || matches!(ch, '_' | 'x' | 'X' | '+' | '-' | '*' | '/')
                        })
                })
        }
        None => is_identifier(name),
    }
}

/// The local-variable declaration block of `rows`: its function (the signature
/// row's address) and the raw row range it covers.
///
/// The decompiler writes the block contiguously after the signature (`) {`),
/// which is also how `recraft_decompile` finds it to insert the declarations.
fn local_declarations(rows: &[(u64, String)]) -> Option<(u64, Range<usize>)> {
    if let Some(signature) = rows.iter().position(|(_, text)| {
        let trimmed = text.trim_start();
        !trimmed.starts_with("//") && text.trim_end().ends_with(") {")
    }) {
        let start = signature + 1;
        let end = start
            + rows[start..]
                .iter()
                .take_while(|(_, text)| is_declaration(text))
                .count();
        return (end > start).then(|| (rows[signature].0, start..end));
    }
    // Kuna prints the signature on its own line and the opening brace on the
    // next: `int4 main(...)`, `{`, then a declaration block. Locate that brace
    // first so an `if (cond)` followed by `{` in the body is never mistaken for
    // the function signature.
    let body_brace = rows.iter().position(|(_, text)| text.contains('{'))?;
    let signature = rows[..body_brace].iter().rposition(|(_, text)| {
        let code = text.split("//").next().unwrap_or(text).trim();
        !code.is_empty() && code.ends_with(')')
    })?;
    let start = body_brace + 1;
    let end = start
        + rows[start..]
            .iter()
            .take_while(|(_, text)| is_kuna_declaration(text))
            .count();
    (end > start).then(|| (rows[signature].0, start..end))
}

/// Kuna's declaration rows (`char *p; // rax`, `uint1 s [256]; // stack - 0x108`)
/// are more varied than the built-in printer's `type name;` rows. Recognise them
/// from the terminating semicolon and reject statements, calls and initialisers.
fn is_kuna_declaration(text: &str) -> bool {
    let line = text.trim();
    if line.is_empty() || line.starts_with("//") || line.starts_with("/*") {
        return false;
    }
    let code = line.split("//").next().unwrap_or(line).trim();
    let Some(inner) = code.strip_suffix(';') else {
        return false;
    };
    if inner.contains('=') || inner.contains('(') {
        return false;
    }
    let mut parts = inner.split_whitespace();
    let Some(ty) = parts.next() else {
        return false;
    };
    let keyword = matches!(
        ty,
        "return"
            | "goto"
            | "case"
            | "default"
            | "if"
            | "else"
            | "while"
            | "for"
            | "do"
            | "switch"
            | "break"
            | "continue"
            | "sizeof"
    );
    if keyword || !is_identifier(ty.trim_end_matches('*')) {
        return false;
    }
    parts.next().is_some_and(|rest| {
        rest.chars()
            .next()
            .is_some_and(|ch| ch == '*' || ch == '_' || ch.is_alphabetic())
    })
}

pub struct PseudoView {
    /// Every row the decompiler returned, including folded declarations.
    rows: std::sync::Arc<Vec<Row>>,
    /// The raw decompiler row each displayed row belongs to. Rows inserted for
    /// comment continuation lines keep their statement's owner; orphan
    /// comments have none.
    owners: std::sync::Arc<Vec<Option<usize>>>,
    /// The stored pseudo comments of the current function, by row address.
    /// The rows already carry them as text; this copy is what re-editing
    /// pre-fills instead of the `// …` presentation.
    comments: BTreeMap<u64, String>,
    /// The rows on screen, in order. When the declarations are collapsed this
    /// holds one [`Slot::Folded`] where the block used to be.
    display: std::sync::Arc<Vec<Slot>>,
    /// Raw row range of the current function's local declarations.
    declarations: Option<Range<usize>>,
    /// Every foldable brace-delimited block of the current body, sorted by
    /// header row. Declarations are folded separately.
    blocks: Vec<FoldBlock>,
    /// Index into [`Self::blocks`] for each raw row that opens a block.
    block_by_header: Vec<Option<usize>>,
    /// One-line `keyword ...` summary for each block, parallel to `blocks`.
    summaries: std::sync::Arc<Vec<Row>>,
    /// Blocks the user has folded. The keys use decompiler row numbers so a
    /// rename or comment refresh keeps the fold state, like the declarations'
    /// per-function set above.
    collapsed_blocks: HashSet<FoldKey>,
    /// The current function's key: its signature address. Collapsed state is kept
    /// per function, like IDA's per-database fold state, so visiting another
    /// function and coming back leaves the declarations as the user left them.
    function: Option<u64>,
    collapsed: std::collections::HashSet<u64>,
    /// The placeholder row in both UI languages, indexed by `Lang::code_u8`.
    folded: std::sync::Arc<Vec<Row>>,
    /// Quoted C literals of the current body, with the data address each one names
    /// (`"Unknown exception"` → `.rdata`). `X` and double-click resolve a row's
    /// literal through this table instead of guessing from the instruction address.
    literals: Vec<(String, Address)>,
    title: String,
    pub cursor: usize,
    focus: gpui_kit::FocusHandle,
    /// Keeps the row cursor on screen while the arrow keys walk the body.
    scroll: UniformListScrollHandle,
    /// Open quick-input bar: `(address, text)`.
    prompt: Option<PromptState>,
    /// Uncommitted IME composition at the caret of the prompt's text field.
    ime_marked: Option<String>,
    /// The variable whose occurrences are highlighted; set by clicking its name.
    selected_var: Option<String>,
    /// The cross-reference window opened from this view's `X` / `Ctrl+J`
    /// (IDA's `xrefs to …` popup over the pseudocode).
    xref: Option<XrefView>,
    /// Character selection in the code area. Rows are display indices, so it is
    /// dropped whenever folding or a new body rebuilds that table.
    text_selection: Option<TextSelection>,
    /// True from a left-button press inside the code until the button is released.
    text_dragging: bool,
    /// Parameters and declared locals of the current function.
    locals: HashSet<String>,
    pending: Vec<Command>,
    /// Shared language cell (0 = zh, 1 = en): the title fallback and the prompt
    /// labels follow a switch on the next frame.
    lang_cell: std::sync::Arc<std::sync::atomic::AtomicU8>,
    /// Live keyboard-shortcut bindings shared with the settings window.
    shortcuts: crate::shortcuts::SharedShortcuts,
}

impl PseudoView {
    /// Move keyboard focus into the pseudocode, the way clicking a row does (see
    /// `DisasmView::focus_view`).
    pub fn focus_view(&self, window: &mut gpui_kit::Window, cx: &mut gpui_kit::App) {
        window.focus(&self.focus, cx);
    }

    pub fn new(
        lang_cell: std::sync::Arc<std::sync::atomic::AtomicU8>,
        shortcuts: crate::shortcuts::SharedShortcuts,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            rows: std::sync::Arc::new(Vec::new()),
            owners: std::sync::Arc::new(Vec::new()),
            comments: BTreeMap::new(),
            display: std::sync::Arc::new(Vec::new()),
            declarations: None,
            blocks: Vec::new(),
            block_by_header: Vec::new(),
            summaries: std::sync::Arc::new(Vec::new()),
            collapsed_blocks: HashSet::new(),
            function: None,
            collapsed: std::collections::HashSet::new(),
            folded: std::sync::Arc::new(Vec::new()),
            literals: Vec::new(),
            title: String::new(),
            cursor: 0,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            prompt: None,
            ime_marked: None,
            selected_var: None,
            xref: None,
            text_selection: None,
            text_dragging: false,
            locals: HashSet::new(),
            pending: Vec::new(),
            lang_cell,
            shortcuts,
        }
    }

    fn action_for(
        &self,
        keystroke: &gpui_kit::Keystroke,
    ) -> Option<crate::shortcuts::ShortcutAction> {
        crate::shortcuts::read(&self.shortcuts)
            .action_for(keystroke, crate::shortcuts::scope::PSEUDO)
    }

    fn shortcuts_match(
        &self,
        action: crate::shortcuts::ShortcutAction,
        keystroke: &gpui_kit::Keystroke,
    ) -> bool {
        crate::shortcuts::read(&self.shortcuts).matches(action, keystroke)
    }

    fn run_shortcut(&mut self, action: crate::shortcuts::ShortcutAction, cx: &mut Context<Self>) {
        use crate::shortcuts::ShortcutAction as A;
        match action {
            A::ToggleDecompile => self.pending.push(Command::FocusListing),
            A::XrefsTo => {
                if let Some((addr, _)) = self.cursor_code() {
                    let target = self.xref_target();
                    self.pending.push(Command::XrefsTo {
                        target,
                        anchor: addr,
                    });
                }
            }
            A::XrefsFrom => {
                if let Some((addr, _)) = self.cursor_row() {
                    self.pending.push(Command::XrefsFrom(addr));
                }
            }
            A::Rename => {
                if let Some(from) = self.rename_target() {
                    self.open_rename_prompt(from);
                }
            }
            A::Copy => {
                let text = self.copy_text();
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            A::PseudoComment => {
                let prefill = self
                    .cursor_row()
                    .and_then(|(addr, _)| self.comments.get(&addr.0).cloned())
                    .unwrap_or_default();
                self.open_prompt(PromptKind::Comment, prefill);
            }
            A::PseudoVar => {
                if let Some((_, text)) = self.cursor_code()
                    && let (Some(offset), Some(token)) = (var_offset(&text), var_token(&text))
                {
                    self.open_prompt(PromptKind::Var(offset), token);
                }
            }
            A::PseudoCollapse => {
                if let Some(block) = self.block_to_collapse_at_cursor() {
                    self.set_block_collapsed(block, true, cx);
                } else {
                    self.set_local_declarations_collapsed(true, cx);
                }
            }
            A::PseudoExpand => {
                if let Some(Slot::Collapsed(block)) = self.display.get(self.cursor).copied() {
                    self.set_block_collapsed(block, false, cx);
                } else {
                    self.set_local_declarations_collapsed(false, cx);
                }
            }
            A::PseudoSelectAll => self.select_all_text(),
            _ => return,
        }
        cx.notify();
    }

    /// New pseudo-C body (after a jump or an edit).
    pub fn replace(
        &mut self,
        rows: std::sync::Arc<Vec<(u64, String)>>,
        comments: BTreeMap<u64, String>,
        literals: Vec<(String, Address)>,
        title: String,
        cx: &mut Context<Self>,
    ) {
        let declarations = local_declarations(&rows);
        let locals =
            local_variable_names(&rows, declarations.as_ref().map(|(_, range)| range.clone()));
        let declaration_addr = declarations
            .as_ref()
            .and_then(|(_, range)| rows.get(range.start).map(|(addr, _)| *addr))
            .unwrap_or_default();
        let merged = merge_pseudo_comments(&rows, &comments);
        self.rows = std::sync::Arc::new(
            merged
                .iter()
                .map(|row| Row::with_comment(row.addr, row.text.clone(), row.comment_from))
                .collect(),
        );
        self.owners = std::sync::Arc::new(merged.iter().map(|row| row.owner).collect());
        self.comments = comments;
        self.locals = locals;
        self.selected_var = None;
        self.xref = None;
        self.text_selection = None;
        self.text_dragging = false;
        self.declarations = declarations.as_ref().map(|(_, range)| range.clone());
        // A function with locals is keyed by its signature address; one
        // without declarations still needs a stable key for its block folds.
        self.function = declarations
            .as_ref()
            .map(|(function, _)| *function)
            .or_else(|| rows.first().map(|(address, _)| *address));
        self.blocks = self.function.map_or_else(Vec::new, |function| {
            fold_blocks(&self.rows, &self.owners, function)
        });
        self.block_by_header = vec![None; self.rows.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            self.block_by_header[block.header] = Some(index);
        }
        self.folded = std::sync::Arc::new(match &self.declarations {
            Some(_) => vec![
                Row::new(declaration_addr, COLLAPSED_ZH),
                Row::new(declaration_addr, COLLAPSED_EN),
            ],
            None => Vec::new(),
        });
        self.literals = literals;
        self.title = title;
        self.rebuild_display();
        self.cursor = self.cursor.min(self.display.len().saturating_sub(1));
        self.scroll_to_cursor();
        cx.notify();
    }

    /// Use the variable names supplied by the decompiler backend instead of
    /// parsing the rendered C. Kuna's declaration syntax is not the built-in
    /// printer's, so its `N`/`X` local set comes from the Kuna symbol table.
    pub fn set_explicit_locals(
        &mut self,
        locals: std::collections::HashSet<String>,
        cx: &mut Context<Self>,
    ) {
        self.locals = locals;
        cx.notify();
    }

    /// Stored pseudo comments for pre-filling the comment prompt. Kuna's body
    /// already embeds its comments in the rendered text, so this map is for the
    /// editor only and is not merged into the rows.
    pub fn set_comment_lookup(&mut self, comments: BTreeMap<u64, String>) {
        self.comments = comments;
    }

    /// Whether the current function's declarations are folded away.
    fn is_collapsed(&self) -> bool {
        self.declarations.is_some()
            && self
                .function
                .is_some_and(|function| self.collapsed.contains(&function))
    }

    /// Rebuild the visible-row table from the raw rows and the fold state.
    fn rebuild_display(&mut self) {
        // Collapsed statements are one line: keyword/condition + " ...". The
        // trailing pseudo comment stays attached, just like on an expanded row.
        let mut summaries = Vec::with_capacity(self.blocks.len());
        for block in &self.blocks {
            let row = &self.rows[block.header];
            let before = row.text[..block.open_byte].trim_end();
            let mut text = String::with_capacity(row.text.len() + 4);
            text.push_str(before);
            text.push_str(" ...");
            let comment_from = row.comment_from.map(|from| {
                let at = text.len() + 2;
                text.push_str("  ");
                text.push_str(&row.text[from..]);
                at
            });
            summaries.push(Row::with_comment(row.addr, text, comment_from));
        }
        self.summaries = std::sync::Arc::new(summaries);

        let mut hidden = vec![false; self.rows.len()];
        let mut collapsed_headers = vec![None; self.rows.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            if !self.collapsed_blocks.contains(&block.key) {
                continue;
            }
            if let Some(header) = collapsed_headers.get_mut(block.header) {
                *header = Some(index);
            }
            for flag in hidden
                .iter_mut()
                .take(block.end.saturating_add(1))
                .skip(block.header.saturating_add(1))
            {
                *flag = true;
            }
        }
        let display = self.compose_display(&hidden, &collapsed_headers);
        self.display = std::sync::Arc::new(display);
    }

    /// Lay the declaration placeholder and the collapsed statement summaries
    /// into the visible rows. Declaration rows stay hidden even when an
    /// enclosing function fold has already hidden the placeholder itself.
    fn compose_display(&self, hidden: &[bool], collapsed_headers: &[Option<usize>]) -> Vec<Slot> {
        let mut display = Vec::with_capacity(self.rows.len());
        let declarations_collapsed = self.is_collapsed();
        let placeholder_hidden = self
            .declaration_placeholder_row()
            .is_some_and(|row| hidden.get(row).copied().unwrap_or(false));
        let mut placeholder = false;
        for index in 0..self.rows.len() {
            let owner = self.owners.get(index).copied().flatten();
            if declarations_collapsed
                && owner.is_some_and(|raw| {
                    self.declarations
                        .as_ref()
                        .is_some_and(|range| range.contains(&raw))
                })
            {
                continue;
            }
            if hidden.get(index).copied().unwrap_or(false) {
                continue;
            }
            if declarations_collapsed
                && !placeholder
                && !placeholder_hidden
                && owner.is_none_or(|raw| {
                    self.declarations
                        .as_ref()
                        .is_some_and(|range| raw >= range.end)
                })
            {
                display.push(Slot::Folded);
                placeholder = true;
            }
            if let Some(block) = collapsed_headers.get(index).copied().flatten() {
                display.push(Slot::Collapsed(block));
            } else {
                display.push(Slot::Row(index));
            }
        }
        if declarations_collapsed && !placeholder && !placeholder_hidden {
            display.push(Slot::Folded);
        }
        display
    }

    /// Merged row index where the declarations placeholder stands. Continuation
    /// rows of comments above the declarations shift this away from the raw
    /// decompiler range start.
    fn declaration_placeholder_row(&self) -> Option<usize> {
        let range = self.declarations.as_ref()?;
        self.owners
            .iter()
            .position(|owner| owner.is_some_and(|raw| range.contains(&raw)))
    }

    /// Where the cursor should sit after folding rebuilt the visible rows.
    /// Keep the same source row when it is still visible; if it was folded
    /// away, land on the summary that now hides it (or the declarations
    /// placeholder). Expanding from a summary returns to its first row.
    fn resolve_previous_slot(&self, previous: Slot) -> Option<usize> {
        match previous {
            Slot::Row(raw) => {
                if let Some(position) = self
                    .display
                    .iter()
                    .position(|slot| matches!(slot, Slot::Row(index) if *index == raw))
                {
                    return Some(position);
                }
                if let Some(position) = self.display.iter().position(|slot| match slot {
                    Slot::Collapsed(block) => self
                        .blocks
                        .get(*block)
                        .is_some_and(|block| block.header <= raw && raw <= block.end),
                    _ => false,
                }) {
                    return Some(position);
                }
                if self.is_collapsed()
                    && self
                        .owners
                        .get(raw)
                        .copied()
                        .flatten()
                        .is_some_and(|owner| {
                            self.declarations
                                .as_ref()
                                .is_some_and(|range| range.contains(&owner))
                        })
                {
                    return self.display.iter().position(|slot| *slot == Slot::Folded);
                }
                None
            }
            Slot::Folded => {
                if let Some(position) = self.display.iter().position(|slot| *slot == Slot::Folded) {
                    return Some(position);
                }
                let raw = self.declaration_placeholder_row()?;
                self.display.iter().position(|slot| match slot {
                    Slot::Row(index) => *index == raw,
                    Slot::Collapsed(block) => self
                        .blocks
                        .get(*block)
                        .is_some_and(|block| block.header <= raw && raw <= block.end),
                    Slot::Folded => false,
                })
            }
            Slot::Collapsed(block) => {
                let header = self.blocks.get(block)?.header;
                if let Some(position) = self
                    .display
                    .iter()
                    .position(|slot| matches!(slot, Slot::Collapsed(index) if *index == block))
                {
                    return Some(position);
                }
                if let Some(position) = self
                    .display
                    .iter()
                    .position(|slot| matches!(slot, Slot::Row(index) if *index == header))
                {
                    return Some(position);
                }
                self.display.iter().position(|slot| match slot {
                    Slot::Collapsed(outer) => self
                        .blocks
                        .get(*outer)
                        .is_some_and(|block| block.header <= header && header <= block.end),
                    _ => false,
                })
            }
        }
    }

    fn restore_cursor(&mut self, previous: Option<Slot>) {
        if let Some(position) = previous.and_then(|slot| self.resolve_previous_slot(slot)) {
            self.cursor = position;
        }
        self.cursor = self.cursor.min(self.display.len().saturating_sub(1));
        self.scroll_to_cursor();
    }

    fn is_block_collapsed(&self, block: usize) -> bool {
        self.blocks
            .get(block)
            .is_some_and(|block| self.collapsed_blocks.contains(&block.key))
    }

    /// Collapse or expand a brace-delimited block. The fold is remembered by
    /// its stable key, and the cursor follows the same source row as the
    /// declarations fold does.
    fn set_block_collapsed(&mut self, block: usize, collapsed: bool, cx: &mut Context<Self>) {
        let Some(key) = self.blocks.get(block).map(|block| block.key) else {
            return;
        };
        if self.collapsed_blocks.contains(&key) == collapsed {
            return;
        }
        let previous = self.display.get(self.cursor).copied();
        self.text_selection = None;
        self.text_dragging = false;
        if collapsed {
            self.collapsed_blocks.insert(key);
        } else {
            self.collapsed_blocks.remove(&key);
        }
        self.rebuild_display();
        self.restore_cursor(previous);
        cx.notify();
    }

    fn toggle_fold(&mut self, target: FoldTarget, cx: &mut Context<Self>) {
        match target {
            FoldTarget::Declarations => {
                let collapsed = self.is_collapsed();
                self.set_local_declarations_collapsed(!collapsed, cx);
            }
            FoldTarget::Block(block) => {
                let collapsed = self.is_block_collapsed(block);
                self.set_block_collapsed(block, !collapsed, cx);
            }
        }
    }

    /// Screenshot hook: fold the first statement block after the function
    /// signature so a captured frame shows the collapsed presentation without
    /// injecting a key press. Declarations are not a block and are left alone.
    pub fn collapse_first_statement_for_screenshot(&mut self, cx: &mut Context<Self>) {
        if let Some(block) = self
            .blocks
            .iter()
            .position(|block| block.kind != BlockKind::Function)
        {
            self.set_block_collapsed(block, true, cx);
        }
    }

    fn block_at_header(&self, raw: usize) -> Option<usize> {
        self.block_by_header.get(raw).copied().flatten()
    }

    /// The innermost block whose brace pair contains `raw`. `raw` may be the
    /// closing row. The outermost function block is skipped for keyboard `-`,
    /// so plain function-level statements keep the declarations shortcut.
    fn enclosing_block(&self, raw: usize, include_function: bool) -> Option<usize> {
        self.blocks
            .iter()
            .enumerate()
            .filter(|(_, block)| block.header < raw && raw <= block.end)
            .filter(|(_, block)| include_function || block.kind != BlockKind::Function)
            .max_by_key(|(_, block)| block.header)
            .map(|(index, _)| index)
    }

    /// Statement `-` should fold: the block starting on the cursor row, or the
    /// innermost block containing the cursor row.
    fn block_to_collapse_at_cursor(&self) -> Option<usize> {
        match *self.display.get(self.cursor)? {
            Slot::Row(raw) => self
                .block_at_header(raw)
                .or_else(|| self.enclosing_block(raw, false)),
            Slot::Folded | Slot::Collapsed(_) => None,
        }
    }

    /// The block whose context-menu fold action applies at the cursor.
    fn block_for_menu(&self) -> Option<usize> {
        match *self.display.get(self.cursor)? {
            Slot::Collapsed(block) => Some(block),
            Slot::Folded => None,
            Slot::Row(raw) => self
                .block_at_header(raw)
                .or_else(|| self.enclosing_block(raw, true)),
        }
    }

    /// Collapse or expand the current function's local declarations, the way
    /// IDA's Collapse/Uncollapse declarations replaces them with one comment.
    ///
    /// The cursor stays on the statement it was naming: a body row keeps its
    /// text and address as the rows above it disappear or come back, and a
    /// cursor inside the declarations lands on (or starts from) the single
    /// placeholder row. The fold state is remembered per function.
    pub fn set_local_declarations_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        let (Some(_), Some(function)) = (self.declarations.clone(), self.function) else {
            return;
        };
        if self.is_collapsed() == collapsed {
            return;
        }
        let current = self.display.get(self.cursor).copied();
        self.text_selection = None;
        self.text_dragging = false;
        if collapsed {
            self.collapsed.insert(function);
        } else {
            self.collapsed.remove(&function);
        }
        self.rebuild_display();
        self.restore_cursor(current);
        cx.notify();
    }

    pub fn take_commands(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.pending)
    }

    /// Queue a command as if a key or double click raised it (workspace tests
    /// cannot reach the private queue, and the real key path is covered above).
    #[cfg(test)]
    pub fn push_for_test(&mut self, command: Command) {
        self.pending.push(command);
    }

    /// Every row text currently on screen, in display order. Workspace tests
    /// use this to check what the pane actually shows after a write-back.
    #[cfg(test)]
    pub fn display_texts_for_test(&self) -> Vec<String> {
        (0..self.display.len())
            .filter_map(|ix| self.shown_row(ix))
            .map(|row| row.text.to_string())
            .collect()
    }

    pub fn cursor_row(&self) -> Option<(Address, String)> {
        let row = self.shown_row(self.cursor)?;
        Some((Address(row.addr), row.text.to_string()))
    }

    /// The row painted at display index `ix`: a decompiled row, the placeholder
    /// that stands in for the folded declarations, or a folded block's summary.
    fn shown_row(&self, ix: usize) -> Option<&Row> {
        match *self.display.get(ix)? {
            Slot::Row(raw) => self.rows.get(raw),
            Slot::Folded => self
                .folded
                .get(crate::i18n::lang_of(&self.lang_cell).code_u8() as usize),
            Slot::Collapsed(block) => self.summaries.get(block),
        }
    }

    /// Display index of the fold toggle: the first declaration row while
    /// expanded, or the placeholder while collapsed. Comment rows above the
    /// declarations mean raw and display indices are not interchangeable.
    fn fold_index(&self) -> Option<usize> {
        if self.is_collapsed() {
            return self.display.iter().position(|slot| *slot == Slot::Folded);
        }
        let start = self.declarations.as_ref()?.start;
        self.display.iter().position(|slot| match *slot {
            Slot::Row(index) => self.owners.get(index).copied().flatten() == Some(start),
            Slot::Folded | Slot::Collapsed(_) => false,
        })
    }

    /// Address and code text of the cursor row, excluding any user comment
    /// appended to it. Key actions that interpret C text use this view.
    fn cursor_code(&self) -> Option<(Address, String)> {
        let row = self.shown_row(self.cursor)?;
        Some((Address(row.addr), row.code().to_owned()))
    }

    /// Data address of the first actual string-literal span on `row`, if this
    /// body recorded it. Text inside comments and character literals is not a
    /// string target.
    fn row_literal_address(&self, row: &Row) -> Option<Address> {
        row.spans
            .iter()
            .filter(|span| span.kind == syntax::Kind::String)
            .find_map(|span| {
                let quoted = row.text.get(span.start..span.end)?;
                if quoted.len() < 2 || !quoted.starts_with('"') || !quoted.ends_with('"') {
                    return None;
                }
                self.literals
                    .iter()
                    .find(|(known, _)| *known == quoted)
                    .map(|(_, addr)| *addr)
            })
    }

    /// Signature address of the function on screen (the key folded state uses).
    pub fn function_start(&self) -> Option<Address> {
        self.function.map(Address::new)
    }

    /// Show the cross-reference window IDA opens with `X` / `Ctrl+J` over
    /// the pseudocode. The cursor starts on the reference the caret was on.
    pub fn show_xrefs(&mut self, title: String, rows: Vec<XrefRow>) {
        let cursor = rows.iter().position(|row| row.current).unwrap_or_default();
        self.xref = Some(XrefView {
            title,
            rows,
            cursor,
        });
    }

    pub fn close_xref(&mut self) {
        self.xref = None;
    }

    #[cfg(test)]
    pub fn has_xrefs(&self) -> bool {
        self.xref.is_some()
    }

    #[cfg(test)]
    pub fn xref_rows_for_test(&self) -> Option<&[XrefRow]> {
        self.xref.as_ref().map(|xref| xref.rows.as_slice())
    }

    /// Rows of this decompiled function that mention local `name`, in reading
    /// order, each with IDA's use letter (`define`, `write`, `offset`, `read`).
    pub fn local_xrefs(&self, name: &str) -> Vec<LocalXrefRow> {
        let mut uses = Vec::new();
        for (index, row) in self.rows.iter().enumerate() {
            if row.variable_occurrences(name).is_empty() {
                continue;
            }
            let code = row.code();
            let (kind, kind_name) =
                if is_declaration(code) && declaration_name(code).as_deref() == Some(name) {
                    ('w', "define")
                } else {
                    match row.use_letter(name) {
                        'w' => ('w', "write"),
                        'o' => ('o', "offset"),
                        _ => ('r', "read"),
                    }
                };
            uses.push(LocalXrefRow {
                addr: row.addr,
                row: index,
                kind,
                kind_name,
                text: code.trim().to_owned(),
            });
        }
        uses
    }

    /// Make the statement covering `addr` the cursor row, expanding whichever
    /// folded block or declaration block hides it. Returns `false` when no row
    /// of this body is at or before `addr`.
    pub fn select_address(&mut self, addr: Address, cx: &mut Context<Self>) -> bool {
        let raw = self
            .rows
            .iter()
            .position(|row| row.addr == addr.0)
            .or_else(|| self.rows.iter().rposition(|row| row.addr <= addr.0));
        let Some(raw) = raw else {
            return false;
        };
        self.reveal_raw_row(raw, cx)
    }

    /// Move the cursor to the raw row `raw` when it still starts at `addr`,
    /// expanding folds that hide it. Local-variable xref rows use this exact
    /// row identity because declaration rows share the function's address.
    pub fn select_row(&mut self, raw: usize, addr: Address, cx: &mut Context<Self>) -> bool {
        if self.rows.get(raw).is_none_or(|row| row.addr != addr.0) {
            return false;
        }
        self.reveal_raw_row(raw, cx)
    }

    fn reveal_raw_row(&mut self, raw: usize, cx: &mut Context<Self>) -> bool {
        let mut folded = false;
        if self.is_collapsed()
            && self
                .declarations
                .as_ref()
                .is_some_and(|range| range.contains(&raw))
            && let Some(function) = self.function
            && self.collapsed.remove(&function)
        {
            folded = true;
        }
        let hidden_by: Vec<FoldKey> = self
            .blocks
            .iter()
            .filter(|block| {
                block.header < raw && raw <= block.end && self.collapsed_blocks.contains(&block.key)
            })
            .map(|block| block.key)
            .collect();
        for key in hidden_by {
            self.collapsed_blocks.remove(&key);
            folded = true;
        }
        if folded {
            self.rebuild_display();
        }
        let Some(ix) = self
            .display
            .iter()
            .position(|slot| matches!(slot, Slot::Row(index) if *index == raw))
            .or_else(|| {
                self.display.iter().position(|slot| {
                    matches!(slot, Slot::Collapsed(block) if self
                        .blocks
                        .get(*block)
                        .is_some_and(|block| block.header == raw))
                })
            })
        else {
            return false;
        };
        self.cursor = ix;
        self.selected_var = None;
        self.text_selection = None;
        self.text_dragging = false;
        self.scroll_to_cursor();
        cx.notify();
        true
    }

    /// What `X` should look up: the symbol under the text caret, or — for the
    /// keyboard-only row cursor — the first literal/local/auto-name/address on
    /// the row (plain names are left to the workspace's name table).
    fn xref_target(&self) -> XrefTarget {
        let Some(Slot::Row(_)) = self.display.get(self.cursor).copied() else {
            return XrefTarget::Statement;
        };
        let Some(row) = self.rows_for_xref() else {
            return XrefTarget::Statement;
        };
        let caret = self
            .text_selection
            .and_then(|selection| {
                (selection.head.row == self.cursor).then_some(selection.head.byte)
            })
            .or_else(|| {
                self.selected_var.as_ref().and_then(|name| {
                    row.variable_occurrences(name)
                        .first()
                        .map(|range| range.start)
                })
            });
        if let Some(byte) = caret {
            return self.xref_at_byte(row, byte);
        }
        // The row cursor has no column; keep the old "literal on this row"
        // priority, then the first local or address-like name in reading order.
        if let Some(addr) = self.row_literal_address(row) {
            return XrefTarget::Literal(addr);
        }
        for range in xref_token_ranges(row) {
            if row_is_keyword_type_or_register(row, &range) {
                continue;
            }
            let name = &row.text[range.clone()];
            if !preceded_by_member_access(&row.text, range.start) && self.locals.contains(name) {
                return XrefTarget::Local(name.to_owned());
            }
            if let Some(addr) = labelled_address(name) {
                return XrefTarget::Symbol {
                    name: name.to_owned(),
                    addr,
                };
            }
            if let Some(addr) = pseudo_address_literal(name) {
                return XrefTarget::Symbol {
                    name: name.to_owned(),
                    addr,
                };
            }
        }
        XrefTarget::Row
    }

    fn rows_for_xref(&self) -> Option<&Row> {
        match *self.display.get(self.cursor)? {
            Slot::Row(raw) => self.rows.get(raw),
            Slot::Folded | Slot::Collapsed(_) => None,
        }
    }

    /// Resolve the symbol at the caret boundary `byte` of `row`.
    fn xref_at_byte(&self, row: &Row, byte: usize) -> XrefTarget {
        let byte = clamp_boundary(&row.text, byte);
        if let Some(literal) = string_literal_at(row, byte) {
            let quoted = format!("\"{literal}\"");
            return self
                .literals
                .iter()
                .find(|(known, _)| *known == quoted)
                .map_or(XrefTarget::Statement, |(_, addr)| {
                    XrefTarget::Literal(*addr)
                });
        }
        let ranges = xref_token_ranges(row);
        let range = ranges
            .iter()
            .find(|range| range.start <= byte && byte < range.end)
            .cloned()
            .or_else(|| ranges.into_iter().find(|range| range.end == byte));
        let Some(range) = range else {
            return XrefTarget::Statement;
        };
        if row_is_keyword_type_or_register(row, &range) {
            return XrefTarget::Statement;
        }
        let name = &row.text[range.clone()];
        if preceded_by_member_access(&row.text, range.start) {
            return XrefTarget::Unknown(name.to_owned());
        }
        if self.locals.contains(name) {
            return XrefTarget::Local(name.to_owned());
        }
        if let Some(addr) = labelled_address(name) {
            return XrefTarget::Symbol {
                name: name.to_owned(),
                addr,
            };
        }
        if let Some(addr) = pseudo_address_literal(name) {
            return XrefTarget::Symbol {
                name: name.to_owned(),
                addr,
            };
        }
        XrefTarget::Name(name.to_owned())
    }

    /// Keep the current row inside the viewport; the list only scrolls when the
    /// row is out of view.
    fn scroll_to_cursor(&self) {
        self.scroll
            .scroll_to_item(self.cursor, gpui_kit::ScrollStrategy::Nearest);
    }

    /// Move the row cursor, clamped to the body, and bring it into view.
    fn move_cursor(&mut self, to: usize) {
        self.cursor = to.min(self.display.len().saturating_sub(1));
        self.scroll_to_cursor();
    }

    fn open_prompt(&mut self, kind: PromptKind, prefill: String) {
        if let Some((addr, _)) = self.cursor_row() {
            self.ime_marked = None;
            self.text_selection = None;
            self.text_dragging = false;
            let select_all = kind.is_rename() && !prefill.is_empty();
            self.prompt = Some(PromptState {
                addr,
                kind,
                text: prefill,
                from: None,
                select_all,
            });
        }
    }

    /// Open `N`'s rename bar for the displayed variable `from`, keeping the cursor
    /// row's address so the workspace can find the owning function.
    fn open_rename_prompt(&mut self, from: String) {
        if let Some((addr, _)) = self.cursor_row() {
            self.ime_marked = None;
            self.clear_text_selection();
            self.selected_var = Some(from.clone());
            self.prompt = Some(PromptState {
                addr,
                kind: PromptKind::RenameVar,
                text: from.clone(),
                select_all: !from.is_empty(),
                from: Some(from),
            });
        }
    }

    /// The variable `N` should rename: the clicked/selected variable first, then
    /// the identifier at an explicit text caret, and finally the first variable on
    /// the cursor row when the user navigated with the keyboard only.
    fn rename_target(&self) -> Option<String> {
        if let Some(name) = self.selected_var.as_deref().filter(|name| !name.is_empty()) {
            return Some(name.to_owned());
        }
        let row = self.shown_row(self.cursor)?;
        if let Some(selection) = self.text_selection {
            let (start, end) = selection.ordered();
            if start == end && start.row == self.cursor {
                return row.rename_variable_at(start.byte, &self.locals);
            }
            return None;
        }
        row.first_selectable_variable(&self.locals)
    }

    /// The matching bracket pair when the collapsed text caret sits on a
    /// bracket (or directly after it). Brackets in comments, string literals and
    /// character literals are ignored, and a match may span several rows.
    fn bracket_match(&self) -> Option<(TextPos, TextPos)> {
        let selection = self.text_selection?;
        let (start, end) = selection.ordered();
        if start != end || start.row != self.cursor {
            return None;
        }
        let row = self.shown_row(start.row)?;
        let byte = clamp_boundary(&row.text, start.byte);
        let candidate = bracket_at(row, byte).map(|ch| (byte, ch)).or_else(|| {
            let previous = row.text[..byte]
                .char_indices()
                .next_back()
                .map(|(index, _)| index)?;
            bracket_at(row, previous).map(|ch| (previous, ch))
        });
        let (byte, ch) = candidate?;
        let origin = TextPos {
            row: start.row,
            byte,
        };
        if is_open_bracket(ch) {
            let close = self.scan_brackets(origin, ch, true)?;
            Some((origin, close))
        } else {
            let open = self.scan_brackets(origin, ch, false)?;
            Some((open, origin))
        }
    }

    /// Walk rows in `forward` (opening bracket) or reverse (closing bracket)
    /// order with a nesting stack, so mixed `()[]{}` pairs only match when they
    /// properly nest.
    fn scan_brackets(&self, origin: TextPos, ch: char, forward: bool) -> Option<TextPos> {
        let mut stack = vec![ch];
        let row_range: Box<dyn Iterator<Item = usize>> = if forward {
            Box::new(origin.row..self.display.len())
        } else {
            Box::new((0..=origin.row).rev())
        };
        for row_ix in row_range {
            let Some(row) = self.shown_row(row_ix) else {
                continue;
            };
            let chars: Vec<(usize, char)> = row.text.char_indices().collect();
            let chars: Box<dyn Iterator<Item = (usize, char)>> = if forward {
                Box::new(chars.into_iter())
            } else {
                Box::new(chars.into_iter().rev())
            };
            for (index, ch) in chars {
                if row_ix == origin.row
                    && ((forward && index <= origin.byte) || (!forward && index >= origin.byte))
                {
                    continue;
                }
                if !is_bracket(ch) {
                    continue;
                }
                if row.in_literal_or_comment(&(index..index + ch.len_utf8())) {
                    continue;
                }
                if forward == is_open_bracket(ch) {
                    stack.push(ch);
                    continue;
                }
                let opener = stack.pop()?;
                let pair = if forward {
                    brackets_pair(opener, ch)
                } else {
                    brackets_pair(ch, opener)
                };
                if !pair {
                    return None;
                }
                if stack.is_empty() {
                    return Some(TextPos {
                        row: row_ix,
                        byte: index,
                    });
                }
            }
        }
        None
    }

    /// Drop the character selection and any in-progress drag.
    fn clear_text_selection(&mut self) {
        self.text_selection = None;
        self.text_dragging = false;
    }

    /// The selected pseudocode text, or `None` when the selection is empty.
    /// Gutter line numbers are not part of the text and never copied.
    fn selected_text(&self) -> Option<String> {
        let (start, end) = self.text_selection?.ordered();
        if start == end {
            return None;
        }
        let mut out = String::new();
        for ix in start.row..=end.row {
            // Every row in the range contributes a line, even when it is empty:
            // joining with '\n' must not collapse blank lines.
            if ix > start.row {
                out.push('\n');
            }
            let Some(row) = self.shown_row(ix) else {
                continue;
            };
            if let Some(range) = selection_range_on_row(self.text_selection, ix, &row.text) {
                out.push_str(&row.text[range]);
            }
        }
        (!out.is_empty()).then_some(out)
    }

    /// What `Ctrl+C` puts on the clipboard: the character selection when there
    /// is one, otherwise the cursor row (the same fallback as the listing).
    fn copy_text(&self) -> String {
        self.selected_text()
            .or_else(|| self.cursor_row().map(|(_, text)| text))
            .unwrap_or_default()
    }

    /// `Ctrl+A`: select every displayed code row, from the start of the first
    /// row to the end of the last one. The gutter stays out of the selection.
    fn select_all_text(&mut self) {
        let Some(last) = self.display.len().checked_sub(1) else {
            self.clear_text_selection();
            return;
        };
        let end = self.shown_row(last).map(|row| row.text.len()).unwrap_or(0);
        self.selected_var = None;
        self.text_selection = Some(TextSelection {
            anchor: TextPos { row: 0, byte: 0 },
            head: TextPos {
                row: last,
                byte: end,
            },
        });
        self.text_dragging = false;
    }
}

impl Render for PseudoView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.prompt.is_none() {
            self.ime_marked = None;
        }
        let lang = crate::i18n::lang_of(&self.lang_cell);
        let rows = self.rows.clone();
        let display = self.display.clone();
        let folded = self.folded.clone();
        let summaries = self.summaries.clone();
        let blocks = self.blocks.clone();
        let block_by_header = self.block_by_header.clone();
        let declaration_line = self.declaration_placeholder_row();
        let count = display.len();
        let cursor = self.cursor;
        // The fold toggle sits on the first declaration row when expanded and on
        // the placeholder when collapsed; either may have moved down from the raw
        // row index because comment rows precede it.
        let fold_ix = self.fold_index();
        // Fixed gutter width for the whole body: the numbers stay put while the
        // code clips at the pane edge, and two digits keep small functions from
        // producing a gutter narrower than their neighbours. The fold box keeps
        // its own column in every row so the numbers stay aligned. The width is
        // based on the full body, so folding never changes the gutter width.
        let digits = rows.len().max(1).to_string().len().max(2);
        let gutter_w = digits as f32 * DIGIT_W + FOLD_W;
        let focus = self.focus.clone();
        let entity = cx.entity();
        let lang_ix = lang.code_u8() as usize;
        let selected = self.selected_var.clone();
        let text_selection = self.text_selection;
        let brackets = self.bracket_match();
        let locals = Rc::new(self.locals.clone());
        let mut wash: gpui_kit::Hsla = rgb(crate::theme::accent()).into();
        wash.a = 0.26;
        let text_wash: gpui_kit::Hsla = rgb(crate::theme::listing().sel_bg).into();
        let bracket_wash = bracket_wash();
        let list = uniform_list("pseudo-lines", count, move |range, _window, _cx| {
            let mut out = Vec::with_capacity(range.len());
            for ix in range {
                let slot = display[ix];
                let row = match slot {
                    Slot::Row(raw) => &rows[raw],
                    Slot::Folded => &folded[lang_ix],
                    Slot::Collapsed(block) => &summaries[block],
                };
                // Editor line numbers belong to the source row, not the folded
                // view: hiding a block leaves the numbers on either side
                // unchanged instead of renumbering the rest of the function.
                let line_number = slot_line_number(slot, ix, &blocks, declaration_line);
                let number = format!("{line_number:>width$}", width = digits);
                let bracket_ranges = bracket_ranges_on_row(brackets, ix, &row.text);
                let mut highlights = row.highlights_with_marks(
                    selected.as_deref(),
                    wash,
                    selection_range_on_row(text_selection, ix, &row.text),
                    text_wash,
                    &bracket_ranges,
                    bracket_wash,
                );
                if let Slot::Collapsed(block) = slot {
                    // Dim the ellipsis so the summary reads as folded code, not
                    // as a literal `...` expression written by the decompiler.
                    let header = &rows[blocks[block].header];
                    let prefix = header.text[..blocks[block].open_byte].trim_end();
                    let start = prefix.len() + 1;
                    if row.text.get(start..start + 3) == Some("...") {
                        highlights.push((
                            start..start + 3,
                            HighlightStyle {
                                color: Some(rgb(crate::theme::muted()).into()),
                                ..Default::default()
                            },
                        ));
                        highlights.sort_by_key(|(range, _)| range.start);
                    }
                }
                let text = StyledText::new(row.text.clone()).with_highlights(highlights);
                // `StyledText` fills its layout during prepaint; cloning the
                // handle here lets the row's pointer handlers hit-test the exact
                // glyphs that were painted (including fallback fonts and CJK).
                let layout = text.layout().clone();
                let row_text = row.text.clone();
                let addr = row.addr;
                // Guides come from the block structure, so a comment aligned far
                // to the right cannot invent guides of its own.
                let guide_source_row = match slot {
                    Slot::Row(raw) => raw,
                    Slot::Collapsed(block) => blocks[block].header,
                    Slot::Folded => declaration_line.unwrap_or(usize::MAX),
                };
                let own_indent = row.text.chars().take_while(|ch| *ch == ' ').count();
                let guide_columns = indent_guide_columns(&blocks, guide_source_row, own_indent);
                let this = entity.clone();
                let move_this = entity.clone();
                let up_entity = entity.clone();
                let row_focus = focus.clone();
                let right_entity = entity.clone();
                let right_focus = focus.clone();
                let code_bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
                let pointer_bounds = code_bounds.clone();
                let row_locals = locals.clone();
                let pointer_layout = layout.clone();
                let pointer_text = row_text.clone();
                let mut line = div()
                    .id(("pseudo-row", ix))
                    .test_support()
                    .h(px(ROW_H))
                    .w(px(0.0))
                    .min_w_full()
                    .px_2()
                    .flex()
                    .items_center()
                    .text_size(px(12.0))
                    .font_family("Consolas")
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                        // Clicking a row puts the cursor there, the way IDA's
                        // listing does, and keeps the pane's key handlers bound.
                        window.focus(&row_focus, cx);
                        this.update(cx, |this, cx| {
                            this.move_cursor(ix);
                            let in_code = pointer_bounds
                                .get()
                                .is_some_and(|bounds| bounds.contains(&event.position));
                            if event.modifiers.shift {
                                // Shift+click extends from the existing anchor,
                                // exactly like a drag that ends at this glyph.
                                if in_code {
                                    let caret =
                                        caret_byte_at(&layout, row_text.as_ref(), event.position);
                                    let pos = TextPos {
                                        row: ix,
                                        byte: caret,
                                    };
                                    let anchor = this
                                        .text_selection
                                        .map_or(pos, |selection| selection.anchor);
                                    this.text_selection = Some(TextSelection { anchor, head: pos });
                                    this.selected_var = None;
                                    this.text_dragging = true;
                                } else {
                                    this.clear_text_selection();
                                }
                            } else {
                                // Select the variable token under the pointer (if
                                // any); every same-name occurrence in the function
                                // lights up. A drag clears this again once it moves.
                                let selected = if in_code {
                                    let byte =
                                        glyph_byte_at(&layout, row_text.as_ref(), event.position);
                                    this.shown_row(ix).and_then(|row| {
                                        row.selectable_variable_at(byte, &row_locals)
                                    })
                                } else {
                                    None
                                };
                                if this.selected_var != selected {
                                    this.selected_var = selected;
                                }
                                if in_code {
                                    if event.click_count >= 2 {
                                        let byte = glyph_byte_at(
                                            &layout,
                                            row_text.as_ref(),
                                            event.position,
                                        );
                                        let word = word_range_at(row_text.as_ref(), byte);
                                        this.text_selection = Some(TextSelection {
                                            anchor: TextPos {
                                                row: ix,
                                                byte: word.start,
                                            },
                                            head: TextPos {
                                                row: ix,
                                                byte: word.end,
                                            },
                                        });
                                    } else {
                                        let caret = caret_byte_at(
                                            &layout,
                                            row_text.as_ref(),
                                            event.position,
                                        );
                                        let pos = TextPos {
                                            row: ix,
                                            byte: caret,
                                        };
                                        this.text_selection = Some(TextSelection {
                                            anchor: pos,
                                            head: pos,
                                        });
                                    }
                                    this.text_dragging = true;
                                } else {
                                    this.clear_text_selection();
                                }
                            }
                            // A double click follows the item, like the listing:
                            // a string literal opens its data, anything else the
                            // row's own address.
                            if event.click_count >= 2 {
                                let target = this.shown_row(ix).map(|row| {
                                    this.row_literal_address(row).unwrap_or(Address(row.addr))
                                });
                                if let Some(target) = target {
                                    this.pending.push(Command::Follow(target));
                                }
                            }
                            cx.notify();
                        });
                    })
                    // Editors move the caret to the row under a right click; the
                    // deferred context-menu builder reads the cursor state this
                    // updates, so Copy/Rename/Fold act on the row the user picked.
                    .on_mouse_down(MouseButton::Right, move |_event, window, cx| {
                        window.focus(&right_focus, cx);
                        right_entity.update(cx, |this, cx| {
                            this.move_cursor(ix);
                            cx.notify();
                        });
                    })
                    .on_mouse_move(move |event: &MouseMoveEvent, _window, cx| {
                        move_this.update(cx, |this, cx| {
                            if event.pressed_button != Some(MouseButton::Left) {
                                // A release outside the pane never reaches a
                                // row's mouse-up handler; the next unpressed
                                // move over a row clears the stale drag.
                                this.text_dragging = false;
                                return;
                            }
                            if !this.text_dragging {
                                return;
                            }
                            let Some(selection) = this.text_selection else {
                                return;
                            };
                            let byte = caret_byte_at(
                                &pointer_layout,
                                pointer_text.as_ref(),
                                event.position,
                            );
                            let head = TextPos { row: ix, byte };
                            if selection.head == head {
                                return;
                            }
                            this.text_selection = Some(TextSelection {
                                anchor: selection.anchor,
                                head,
                            });
                            this.selected_var = None;
                            cx.notify();
                        });
                    })
                    .on_mouse_up(MouseButton::Left, move |_event, _window, cx| {
                        up_entity.update(cx, |this, _| {
                            this.text_dragging = false;
                        });
                    });
                if ix == cursor {
                    line = line.bg(rgb(crate::theme::listing().cursor_bg));
                } else {
                    line = line.hover(|style| style.bg(rgb(crate::theme::listing().alt)));
                }
                // Every foldable statement carries a box in the gutter, like an
                // editor's folding gutter; declarations keep their existing box.
                let fold_toggle: Option<(bool, FoldTarget)> = match slot {
                    Slot::Folded => Some((true, FoldTarget::Declarations)),
                    Slot::Collapsed(block) => Some((true, FoldTarget::Block(block))),
                    Slot::Row(raw) => {
                        if fold_ix == Some(ix) {
                            Some((false, FoldTarget::Declarations))
                        } else if let Some(Some(block)) = block_by_header.get(raw) {
                            Some((false, FoldTarget::Block(*block)))
                        } else {
                            None
                        }
                    }
                };
                let fold_control: gpui_kit::AnyElement =
                    if let Some((collapsed, target)) = fold_toggle {
                        let fold_focus = focus.clone();
                        let fold_entity = entity.clone();
                        div()
                            .id(("pseudo-fold", ix))
                            .test_support()
                            .w(px(FOLD_W - 3.0))
                            .h(px(11.0))
                            .mr(px(3.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(2.0))
                            .border_1()
                            .border_color(rgb(crate::theme::muted()))
                            .text_size(px(9.0))
                            .line_height(px(9.0))
                            .text_color(rgb(crate::theme::muted()))
                            .cursor_pointer()
                            .hover(|style| {
                                style
                                    .border_color(rgb(crate::theme::accent()))
                                    .text_color(rgb(crate::theme::accent()))
                                    .bg(rgb(crate::theme::surface_2()))
                            })
                            .child(if collapsed { "+" } else { "-" })
                            .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
                                // A fold box toggles; it must not also move the row
                                // cursor or reach the pane's focus handler.
                                cx.stop_propagation();
                                window.focus(&fold_focus, cx);
                                fold_entity.update(cx, |this, cx| {
                                    this.toggle_fold(target, cx);
                                });
                            })
                            .into_any_element()
                    } else {
                        div().w(px(FOLD_W)).flex_none().into_any_element()
                    };
                out.push(
                    line.child(
                        // The address the row maps back to stays available on the
                        // gutter's tooltip without spending a second column.
                        div()
                            .id(("pseudo-gutter", ix))
                            .test_support()
                            .w(px(gutter_w))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_end()
                            .text_color(if ix == cursor {
                                rgb(crate::theme::accent())
                            } else {
                                rgb(crate::theme::listing().line_number)
                            })
                            .tooltip(move |window, cx| {
                                Tooltip::new(format!("{addr:016X}")).build(window, cx)
                            })
                            .child(fold_control)
                            .child(
                                div()
                                    .w(px(digits as f32 * DIGIT_W))
                                    .text_align(TextAlign::Right)
                                    .child(number),
                            ),
                    )
                    .child({
                        let bounds_sink = code_bounds.clone();
                        div()
                            .id(("pseudo-code", ix))
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .relative()
                            .pl(px(10.0))
                            .text_color(rgb(crate::theme::text()))
                            .on_prepaint(move |bounds, _, _| {
                                bounds_sink.set(Some(bounds));
                            })
                            .children(guide_columns.into_iter().map(|column| {
                                div()
                                    .absolute()
                                    .left(px(indent_guide_left(column)))
                                    .top_0()
                                    .bottom_0()
                                    .w(px(1.0))
                                    .bg(rgb(crate::theme::guide()))
                                    .into_any_element()
                            }))
                            .child(text)
                    }),
                );
            }
            out
        })
        .track_scroll(&self.scroll);

        let body = div()
            .id("pseudo-body")
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(crate::theme::surface_0()))
            .track_focus(&self.focus)
            // Tab inside the pseudocode returns to the listing, the other half of the
            // listing's Tab binding (ADR-017 D5).
            .key_context("recraft-pseudo")
            .on_action(cx.listener(|this, _: &ToggleListing, _window, cx| {
                crate::shell::keylog("pseudo-action ToggleListing");
                // Tab is bound statically so focus traversal does not steal it;
                // the configured action for Tab is resolved live.
                let tab = gpui_kit::Keystroke::parse("tab").expect("tab is a valid keystroke");
                if let Some(action) = this.action_for(&tab) {
                    this.run_shortcut(action, cx);
                }
            }))
            .on_mouse_down(gpui_kit::MouseButton::Left, {
                let focus = self.focus.clone();
                move |_event, window, cx| window.focus(&focus, cx)
            })
            .on_key_down(
                cx.listener(|this, event: &gpui_kit::KeyDownEvent, _window, cx| {
                    if event.keystroke.key == "tab" {
                        crate::shell::keylog("pseudo-keydown tab");
                    }
                    if let Some(mut prompt) = this.prompt.take() {
                        let command =
                            event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
                        match event.keystroke.key.as_str() {
                            "escape" => this.ime_marked = None,
                            "enter" => {
                                this.ime_marked = None;
                                if prompt.kind == PromptKind::Comment && !command {
                                    // IDA's multiline text dialog: Enter starts a new
                                    // line and Ctrl+Enter accepts the comment.
                                    prompt.text.push('\n');
                                    this.prompt = Some(prompt);
                                } else {
                                    match prompt.kind {
                                        PromptKind::Comment => this
                                            .pending
                                            .push(Command::Trailing(prompt.addr, prompt.text)),
                                        PromptKind::Var(offset) => {
                                            this.pending.push(Command::VarName(
                                                prompt.addr,
                                                offset,
                                                prompt.text.trim().to_owned(),
                                            ))
                                        }
                                        PromptKind::RenameVar => {
                                            this.pending.push(Command::RenameVariable {
                                                addr: prompt.addr,
                                                from: prompt
                                                    .from
                                                    .unwrap_or_else(|| prompt.text.clone()),
                                                to: prompt.text.trim().to_owned(),
                                            })
                                        }
                                    }
                                }
                            }
                            "a" if command && prompt.kind.is_rename() => {
                                // IDA's rename dialog: Ctrl+A selects the whole name.
                                this.ime_marked = None;
                                prompt.select_all = !prompt.text.is_empty();
                                this.prompt = Some(prompt);
                            }
                            "backspace" => {
                                if prompt.select_all {
                                    prompt.text.clear();
                                    prompt.select_all = false;
                                    this.ime_marked = None;
                                } else {
                                    prompt.text.pop();
                                }
                                this.prompt = Some(prompt);
                            }
                            "delete" if prompt.select_all => {
                                prompt.text.clear();
                                prompt.select_all = false;
                                this.ime_marked = None;
                                this.prompt = Some(prompt);
                            }
                            // An editor caret is only modelled at the end of the
                            // name; moving right/End after a full selection
                            // collapses it there so the next character appends.
                            "right" | "end" if prompt.select_all && prompt.kind.is_rename() => {
                                this.ime_marked = None;
                                prompt.select_all = false;
                                this.prompt = Some(prompt);
                            }
                            // Printable text arrives through the IME/input handler.
                            _ => this.prompt = Some(prompt),
                        }
                        cx.notify();
                        return;
                    }
                    // The cross-reference window owns the keys while it is open.
                    if this.xref.is_some() {
                        let key = event.keystroke.key.as_str();
                        match key {
                            "escape" => {
                                this.xref = None;
                                cx.notify();
                                return;
                            }
                            "down" | "up" | "home" | "end" => {
                                if let Some(xref) = this.xref.as_mut() {
                                    let last = xref.rows.len().saturating_sub(1);
                                    xref.cursor = match key {
                                        "down" => (xref.cursor + 1).min(last),
                                        "up" => xref.cursor.saturating_sub(1),
                                        "home" => 0,
                                        _ => last,
                                    };
                                }
                                cx.notify();
                                return;
                            }
                            "enter" => {
                                let follow = this
                                    .xref
                                    .as_ref()
                                    .and_then(|xref| xref.current())
                                    .map(|row| (Address(row.addr), row.pseudo_row));
                                if let Some((addr, pseudo_row)) = follow {
                                    this.xref = None;
                                    this.pending.push(match pseudo_row {
                                        Some(row) => Command::FollowXrefRow { addr, row },
                                        None => Command::XrefFollow(addr),
                                    });
                                }
                                cx.notify();
                                return;
                            }
                            // IDA copies the selected row with the configured copy key.
                            _ if this.shortcuts_match(
                                crate::shortcuts::ShortcutAction::Copy,
                                &event.keystroke,
                            ) =>
                            {
                                let lang = crate::i18n::lang_of(&this.lang_cell);
                                let text = this
                                    .xref
                                    .as_ref()
                                    .and_then(|xref| xref.current())
                                    .map(|row| crate::disasm::xref_row_text(row, lang));
                                if let Some(text) = text {
                                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                                }
                                cx.notify();
                                return;
                            }
                            _ => return,
                        }
                    }
                    let rows = this.display.len().saturating_sub(1);
                    if let Some(action) = this.action_for(&event.keystroke) {
                        this.run_shortcut(action, cx);
                        return;
                    }
                    match event.keystroke.key.as_str() {
                        "escape"
                            if this.selected_var.is_some() || this.text_selection.is_some() =>
                        {
                            this.selected_var = None;
                            this.clear_text_selection();
                        }
                        "down" => {
                            this.selected_var = None;
                            this.clear_text_selection();
                            this.move_cursor(this.cursor + 1);
                        }
                        "up" => {
                            this.selected_var = None;
                            this.clear_text_selection();
                            this.move_cursor(this.cursor.saturating_sub(1));
                        }
                        "pagedown" => {
                            this.selected_var = None;
                            this.clear_text_selection();
                            this.move_cursor(this.cursor + 20);
                        }
                        "pageup" => {
                            this.selected_var = None;
                            this.clear_text_selection();
                            this.move_cursor(this.cursor.saturating_sub(20));
                        }
                        "home" => {
                            this.selected_var = None;
                            this.clear_text_selection();
                            this.move_cursor(0);
                        }
                        "end" => {
                            this.selected_var = None;
                            this.clear_text_selection();
                            this.move_cursor(rows);
                        }
                        _ => return,
                    }
                    cx.notify();
                }),
            )
            .child(
                div()
                    .h(px(20.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .bg(rgb(crate::theme::surface_1()))
                    .border_b_1()
                    .border_color(rgb(crate::theme::border()))
                    .text_size(px(11.0))
                    .text_color(rgb(crate::theme::muted()))
                    .child(if self.title.is_empty() {
                        crate::i18n::pick_owned(lang, "伪代码".to_owned(), "Pseudo-code".to_owned())
                    } else {
                        self.title.clone()
                    }),
            );

        // IDA's `/` prompt is a modal dialog centred over the window, the same
        // `Please enter text` dialog the disassembly comment uses. Rename (`N` /
        // `V`) follows the listing's top-anchored quick-input card, so `G` and
        // rename look and sit the same way across the two code views.
        let mut prompt_layer = None;
        if let Some(prompt) = &self.prompt {
            let label = match prompt.kind {
                PromptKind::Comment => crate::i18n::pick_owned(
                    lang,
                    format!("行尾注释 {:016X}", prompt.addr.0),
                    format!("Trailing comment {:016X}", prompt.addr.0),
                ),
                PromptKind::Var(offset) => crate::i18n::pick_owned(
                    lang,
                    format!("重命名栈变量 var_{offset:X}"),
                    format!("Rename stack slot var_{offset:X}"),
                ),
                PromptKind::RenameVar => {
                    let from = prompt.from.as_deref().unwrap_or(&prompt.text);
                    crate::i18n::pick_owned(
                        lang,
                        format!("重命名变量 {from}"),
                        format!("Rename variable {from}"),
                    )
                }
            };
            let text = &prompt.text;
            let preview = self.ime_marked.as_deref().unwrap_or("");
            if prompt.kind == PromptKind::Comment {
                // IDA's "Please enter text" is a multiline editor: Enter starts a
                // new line, Ctrl+Enter accepts, and the dialog grows with the text.
                let lines = crate::ime::editor_lines(text, self.ime_marked.as_deref(), "|");
                prompt_layer = Some(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        // The dialog is modal: clicks and wheel stay out of the
                        // pseudocode lines painted underneath.
                        .occlude()
                        .child(
                            div()
                                .id("pseudo-prompt-dialog")
                                .test_support()
                                .w(px(560.0))
                                .px_3()
                                .py_2()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .bg(rgb(crate::theme::surface_2()))
                                .border_1()
                                .border_color(rgb(crate::theme::accent()))
                                .rounded_md()
                                .text_size(px(12.5))
                                .font_family("Consolas")
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_color(rgb(crate::theme::muted()))
                                                .child(label),
                                        )
                                        .child(
                                            div()
                                                .text_color(rgb(crate::theme::muted()))
                                                .child(crate::i18n::pick(
                                                    lang,
                                                    "Enter 换行 · Ctrl+Enter 写回 · Esc 取消",
                                                    "Enter new line · Ctrl+Enter writes back · Esc cancels",
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .relative()
                                        .flex()
                                        .flex_col()
                                        .text_color(rgb(crate::theme::text()))
                                        .children(lines.into_iter().map(|line| {
                                            div().h(px(18.0)).whitespace_nowrap().child(line)
                                        }))
                                        .child(crate::ime::input_overlay(
                                            vec![self.focus.clone()],
                                            cx.entity(),
                                        )),
                                ),
                        )
                        .into_any_element(),
                );
            } else {
                let mut field_text = StyledText::new(format!("{text}{preview}▌"));
                if prompt.select_all && prompt.kind.is_rename() && !text.is_empty() {
                    field_text = field_text.with_highlights(vec![(
                        0..text.len(),
                        HighlightStyle {
                            background_color: Some(rgb(crate::theme::listing().sel_bg).into()),
                            ..Default::default()
                        },
                    )]);
                }
                let dialog =
                    div()
                        .id("pseudo-prompt-dialog")
                        .test_support()
                        .w(px(560.0))
                        .min_h(px(34.0))
                        .py_1()
                        .px_3()
                        .flex()
                        .items_center()
                        .gap_2()
                        .bg(rgb(crate::theme::surface_2()))
                        .border_1()
                        .border_color(rgb(crate::theme::accent()))
                        .rounded_md()
                        .text_size(px(12.5))
                        .font_family("Consolas")
                        .child(div().text_color(rgb(crate::theme::muted())).child(label))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .relative()
                                .whitespace_nowrap()
                                .text_color(rgb(crate::theme::text()))
                                .child(field_text)
                                .child(crate::ime::input_overlay(
                                    vec![self.focus.clone()],
                                    cx.entity(),
                                )),
                        )
                        .child(div().text_color(rgb(crate::theme::muted())).child(
                            crate::i18n::pick(
                                lang,
                                "Enter 确认 · Esc 取消",
                                "Enter confirms · Esc cancels",
                            ),
                        ));
                prompt_layer = Some(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(px(40.0))
                        .flex()
                        .justify_center()
                        .child(dialog)
                        .into_any_element(),
                );
            }
        }

        let mut body = body.child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(list.size_full()),
        );
        if let Some(layer) = prompt_layer {
            body = body.child(layer);
        }
        // Cross-reference window (IDA's `xrefs to …` / `xrefs from …`) sits
        // over the pseudocode so `X` never switches away from this view.
        if let Some(xref) = self.xref.as_ref() {
            body = body.child(pseudo_xref_panel(xref, lang, &self.shortcuts, cx));
        }
        // IDA's pseudocode context menu: copy the selection (or the cursor row
        // when nothing is selected), rename, and the fold entries. The menu is
        // built after the right-click moved the cursor, so the entries act on
        // the row the user picked, not the row that was current before it.
        let menu_entity = cx.entity();
        let copy_label = crate::i18n::pick(lang, "复制", "Copy");
        body.context_menu(move |menu, _window, cx| {
            let (rename_target, declarations_collapsed, block_menu) = {
                let view = menu_entity.read(cx);
                (
                    view.rename_target(),
                    view.declarations.as_ref().map(|_| view.is_collapsed()),
                    view.block_for_menu().map(|block| {
                        (
                            block,
                            view.is_block_collapsed(block),
                            view.blocks[block].kind,
                        )
                    }),
                )
            };
            let copy_entity = menu_entity.clone();
            let menu = menu.item(PopupMenuItem::new(copy_label).on_click(
                move |_event, _window, cx| {
                    let text = copy_entity.read(cx).copy_text();
                    if !text.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                },
            ));
            let menu = if let Some(target) = rename_target.as_ref() {
                let target = target.clone();
                let rename_entity = menu_entity.clone();
                menu.item(
                    PopupMenuItem::new(crate::i18n::pick(
                        lang,
                        "重命名变量…  N",
                        "Rename variable…  N",
                    ))
                    .on_click(move |_event, _window, cx| {
                        rename_entity.update(cx, |this, cx| {
                            this.open_rename_prompt(target.clone());
                            cx.notify();
                        });
                    }),
                )
            } else {
                menu
            };
            let menu = if let Some(collapsed) = declarations_collapsed {
                let menu_label = if collapsed {
                    crate::i18n::pick(lang, "展开局部变量声明", "Expand local declarations")
                } else {
                    crate::i18n::pick(lang, "折叠局部变量声明", "Collapse local declarations")
                };
                let fold_entity = menu_entity.clone();
                menu.item(
                    PopupMenuItem::new(menu_label).on_click(move |_event, _window, cx| {
                        fold_entity.update(cx, |this, cx| {
                            this.set_local_declarations_collapsed(!collapsed, cx);
                        });
                    }),
                )
            } else {
                menu
            };
            if let Some((block, collapsed, kind)) = block_menu {
                let menu_label = block_fold_label(kind, collapsed, lang);
                let fold_entity = menu_entity.clone();
                menu.item(
                    PopupMenuItem::new(menu_label).on_click(move |_event, _window, cx| {
                        fold_entity.update(cx, |this, cx| {
                            this.set_block_collapsed(block, !collapsed, cx);
                        });
                    }),
                )
            } else {
                menu
            }
        })
        .into_any_element()
    }
}

/// Render the cross-reference window as an overlay on the pseudocode.
///
/// This is the same window the listing draws for its own `X`, but it belongs
/// to the decompile view: keys navigate the list and Enter/double-click follow
/// a row without ever leaving the decompile tab.
fn pseudo_xref_panel(
    xref: &XrefView,
    lang: crate::i18n::Lang,
    shortcuts: &crate::shortcuts::SharedShortcuts,
    cx: &mut Context<PseudoView>,
) -> gpui_kit::AnyElement {
    let listing = crate::theme::listing();
    let gutter_w = 14.0;
    let dir_w = 46.0;
    let type_w = 28.0;
    let addr_w = 180.0;
    let mut panel = div()
        .id("pseudo-xref-panel")
        .test_support()
        // The window is a floating box, so it has to take the mouse itself:
        // clicks select rows, double clicks follow, and the box background
        // never reaches the pseudocode rows underneath.
        .block_mouse_except_scroll()
        .absolute()
        .right_2()
        .top_2()
        .w(px(640.0))
        .max_h(px(460.0))
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(rgb(crate::theme::surface_2()))
        .border_1()
        .border_color(rgb(crate::theme::border_strong()))
        .rounded_md()
        .text_size(px(12.0))
        .font_family("Consolas")
        .child(
            div()
                .h(px(24.0))
                .px_2()
                .flex()
                .items_center()
                .border_b_1()
                .border_color(rgb(crate::theme::border()))
                .text_color(rgb(crate::theme::accent()))
                .child(div().flex_1().min_w_0().child(xref.title.clone()))
                .child(
                    div()
                        .id(("xref-close", 0usize))
                        .test_support()
                        .w(px(18.0))
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .text_size(px(13.0))
                        .text_color(rgb(crate::theme::muted()))
                        .cursor_pointer()
                        .hover(|style| {
                            style
                                .bg(rgb(crate::theme::surface_1()))
                                .text_color(rgb(crate::theme::text()))
                        })
                        .child("×")
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.xref = None;
                            cx.notify();
                        })),
                ),
        )
        .child(
            div()
                .h(px(18.0))
                .px_2()
                .flex()
                .items_center()
                .bg(rgb(crate::theme::surface_1()))
                .border_b_1()
                .border_color(rgb(crate::theme::border()))
                .text_size(px(10.5))
                .text_color(rgb(crate::theme::muted()))
                .child(div().w(px(gutter_w)))
                .child(
                    div()
                        .w(px(dir_w))
                        .child(crate::i18n::pick(lang, "方向", "Direction")),
                )
                .child(
                    div()
                        .w(px(type_w))
                        .pl(px(4.0))
                        .child(crate::i18n::pick(lang, "类型", "Type")),
                )
                .child(
                    div()
                        .w(px(addr_w))
                        .pl(px(6.0))
                        .child(crate::i18n::pick(lang, "地址", "Address")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .pl(px(6.0))
                        .child(crate::i18n::pick(lang, "文本", "Text")),
                ),
        );
    if xref.rows.is_empty() {
        panel = panel.child(
            div()
                .p_2()
                .text_color(rgb(crate::theme::muted()))
                .child(crate::i18n::pick(lang, "没有引用", "No cross references")),
        );
    }
    for (slot, row) in xref.rows.iter().enumerate() {
        let addr = row.addr;
        let kind_name = row.kind_name;
        let direction = if row.current {
            crate::i18n::pick(lang, "当前", "current")
        } else if row.up {
            crate::i18n::pick(lang, "向上", "Up")
        } else {
            crate::i18n::pick(lang, "向下", "Down")
        };
        let selected = slot == xref.cursor;
        let bg = if selected {
            rgb(crate::theme::selection())
        } else {
            rgb(crate::theme::surface_2())
        };
        panel = panel.child(
            div()
                .id(("xref-row", slot))
                .test_support()
                .h(px(18.0))
                .px_2()
                .flex()
                .items_center()
                .bg(bg)
                .whitespace_nowrap()
                .text_color(rgb(crate::theme::text()))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(crate::theme::surface_1())))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                        if event.click_count >= 2 {
                            let pseudo_row = this
                                .xref
                                .as_ref()
                                .and_then(|xref| xref.rows.get(slot))
                                .and_then(|row| row.pseudo_row);
                            this.xref = None;
                            this.pending.push(match pseudo_row {
                                Some(row) => Command::FollowXrefRow {
                                    addr: Address(addr),
                                    row,
                                },
                                None => Command::XrefFollow(Address(addr)),
                            });
                        } else if let Some(xref) = this.xref.as_mut() {
                            xref.cursor = slot;
                        }
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .w(px(gutter_w))
                        .flex_none()
                        .text_color(rgb(crate::theme::accent()))
                        .child(if row.current { "▶" } else { "" }),
                )
                .child(
                    div()
                        .id(("xref-dir", slot))
                        .test_support()
                        .w(px(dir_w))
                        .flex_none()
                        .text_color(rgb(crate::theme::muted()))
                        .child(direction),
                )
                .child(
                    div()
                        .id(("xref-kind", slot))
                        .test_support()
                        .w(px(type_w))
                        .pl(px(4.0))
                        .flex_none()
                        .text_color(rgb(crate::theme::text()))
                        .tooltip(move |window, cx| Tooltip::new(kind_name).build(window, cx))
                        .child(row.kind.to_string()),
                )
                .child(
                    div()
                        .id(("xref-addr", slot))
                        .test_support()
                        .w(px(addr_w))
                        .pl(px(6.0))
                        .flex_none()
                        .overflow_hidden()
                        .text_color(rgb(listing.addr))
                        .child(row.label.clone()),
                )
                .child(
                    div()
                        .id(("xref-text", slot))
                        .test_support()
                        .flex_1()
                        .min_w_0()
                        .pl(px(6.0))
                        .overflow_hidden()
                        .child(row.text.clone()),
                ),
        );
    }
    let position = if xref.rows.is_empty() {
        0
    } else {
        xref.cursor + 1
    };
    panel
        .child(
            div()
                .h(px(20.0))
                .px_2()
                .border_t_1()
                .border_color(rgb(crate::theme::border()))
                .text_size(px(11.0))
                .text_color(rgb(crate::theme::muted()))
                .child(crate::i18n::pick_owned(
                    lang,
                    format!(
                        "行 {position} / {} · ↑↓ 选择 · Enter/双击 跟随 · {} 复制 · Esc 关闭",
                        xref.rows.len(),
                        crate::shortcuts::read(shortcuts)
                            .binding_label(crate::shortcuts::ShortcutAction::Copy)
                    ),
                    format!(
                        "Line {position} of {} · ↑↓ select · Enter/double-click follow · {} copy · Esc close",
                        xref.rows.len(),
                        crate::shortcuts::read(shortcuts)
                            .binding_label(crate::shortcuts::ShortcutAction::Copy)
                    ),
                )),
        )
        .into_any_element()
}

impl Focusable for PseudoView {
    fn focus_handle(&self, _cx: &gpui_kit::App) -> gpui_kit::FocusHandle {
        self.focus.clone()
    }
}

impl PseudoView {
    fn ime_base(&self) -> Option<String> {
        self.prompt.as_ref().map(|prompt| prompt.text.clone())
    }

    fn ime_replace(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        composing: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.prompt.as_ref() else {
            return;
        };
        let had_selection = prompt.select_all && prompt.kind.is_rename();
        if had_selection && composing && text.is_empty() {
            // Cancelling an IME composition while the old name is selected
            // leaves that selection intact.
            return;
        }
        let mut base = prompt.text.clone();
        let mut effective = range;
        if had_selection {
            if composing {
                // Typing through an IME replaces the selected name: start the
                // composition preview on an empty committed buffer.
                base.clear();
                self.ime_marked = None;
                effective = None;
            } else {
                let full = 0..crate::ime::utf16_len(&base, self.ime_marked.as_deref());
                if effective.is_none() || effective == Some(0..full.end) {
                    effective = Some(full);
                }
            }
        }
        let new_base = crate::ime::apply(&base, &mut self.ime_marked, effective, text, composing);
        if let Some(prompt) = self.prompt.as_mut() {
            prompt.text = new_base;
            if had_selection {
                prompt.select_all = false;
            }
        }
        cx.notify();
    }

    fn ime_text(&self) -> Option<String> {
        let base = self.ime_base()?;
        Some(crate::ime::combined(&base, self.ime_marked.as_deref()))
    }
}

impl EntityInputHandler for PseudoView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.ime_text()?;
        crate::ime::text_for_range(&text, range, adjusted_range)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let text = self.ime_text()?;
        if self
            .prompt
            .as_ref()
            .is_some_and(|prompt| prompt.select_all && prompt.kind.is_rename())
        {
            let end = text.encode_utf16().count();
            return Some(UTF16Selection {
                range: 0..end,
                reversed: false,
            });
        }
        Some(crate::ime::selection_at_end(&text, None))
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let base = self.ime_base()?;
        crate::ime::marked_range(&base, self.ime_marked.as_deref())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.ime_marked.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_replace(range, text, false, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_replace(range, new_text, true, cx);
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(element_bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui_kit::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.ime_text()?.encode_utf16().count())
    }

    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.prompt.is_some()
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.ime_text()?.encode_utf16().count())
    }
}
/// What the quick-input bar is editing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptKind {
    /// Trailing pseudo-C comment.
    Comment,
    /// Stack variable at `offset` (from a `var_XX` token in the row).
    Var(i64),
    /// `N`: rename the variable displayed as `PromptState::from`.
    RenameVar,
}

impl PromptKind {
    /// Rename prompts edit an existing name, so they start with the whole name
    /// selected and support Ctrl+A, the way IDA's rename dialogs do.
    fn is_rename(self) -> bool {
        matches!(self, PromptKind::Var(_) | PromptKind::RenameVar)
    }
}

#[derive(Clone, Debug)]
pub struct PromptState {
    pub addr: Address,
    pub kind: PromptKind,
    pub text: String,
    /// Displayed variable name for [`PromptKind::RenameVar`].
    pub from: Option<String>,
    /// Whether the whole committed text is selected. Rename prompts open with
    /// this set so typing replaces the old name; `Ctrl+A` selects it again.
    pub select_all: bool,
}

/// Offset of the first `var_XX` token in `text` (hex, like the listing prints it).
pub fn var_offset(text: &str) -> Option<i64> {
    let start = text.find("var_")? + 4;
    let digits: String = text[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_hexdigit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    i64::from_str_radix(&digits, 16).ok()
}

/// Inner text of the first C string literal in `text`, without its quotes.
///
/// Escaped quotes (`\"`) stay part of the literal, so the slice still matches the
/// quoted text the decompiler recorded for that string.
#[cfg(test)]
pub fn first_string_literal(text: &str) -> Option<&str> {
    let mut open: Option<usize> = None;
    let mut escaped = false;
    for (byte, ch) in text.char_indices() {
        let Some(start) = open else {
            if ch == '"' {
                open = Some(byte + 1);
            }
            continue;
        };
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(&text[start..byte]);
        }
    }
    None
}

/// The `var_XX` token starting at the first match, if any.
pub fn var_token(text: &str) -> Option<String> {
    let start = text.find("var_")?;
    let digits: String = text[start + 4..]
        .chars()
        .take_while(|ch| ch.is_ascii_hexdigit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    Some(format!("var_{digits}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::base::Root;
    use gpui_kit::test::TestQueryExt;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        Bounds, Entity, TestAppContext, WindowBounds, WindowHandle, WindowOptions, size,
    };

    fn open(cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<PseudoView>) {
        cx.update(|cx| {
            let bounds = Bounds {
                origin: Default::default(),
                size: size(px(900.0), px(600.0)),
            };
            let (window, content) = gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |_window, cx| {
                    cx.new(|cx| {
                        let mut view = PseudoView::new(
                            std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0)),
                            crate::shortcuts::shared(Default::default()),
                            cx,
                        );
                        view.replace(
                            std::sync::Arc::new(vec![
                                (0x140001000, "int main(int argc)".to_owned()),
                                (0x140001004, "  var_30 = 0;".to_owned()),
                                (
                                    0x140001008,
                                    "  return arg1->field_8 ? arg1->field_8 : \"Unknown exception\";"
                                        .to_owned(),
                                ),
                            ]),
                            BTreeMap::new(),
                            vec![("\"Unknown exception\"".to_owned(), Address(0x140002000))],
                            "sub_140001000".to_owned(),
                            cx,
                        );
                        view
                    })
                },
            )
            .expect("open test window");
            (window.downcast::<Root>().expect("Root"), content)
        })
    }

    /// IDA's multiline text dialog: Enter starts a new line for comments and
    /// Ctrl+Enter accepts. The dialog grows to show the new line.
    #[gpui_kit::test]
    fn slash_opens_the_comment_dialog_and_enter_inserts_a_line_break(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("/", cx);
        })
        .unwrap();
        let opened = cx.update(|cx| view.read(cx).prompt.is_some());
        assert!(opened, "the comment bar should be open");
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.prompt = Some(PromptState {
                    addr: Address(0x140001008),
                    kind: PromptKind::Comment,
                    text: "loop counter".to_owned(),
                    from: None,
                    select_all: false,
                });
                cx.notify();
            })
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let before = window.find("pseudo-prompt-dialog").bounds();
            window.press("enter", cx);
            window.render_frame(cx);
            let dialog = window.find("pseudo-prompt-dialog").bounds();
            assert!(
                dialog.size.height > before.size.height,
                "the dialog grows to show the new line: {dialog:?}"
            );
            window.input("second line", cx);
            window.press("ctrl-enter", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::Trailing(
                Address(0x140001008),
                "loop counter\nsecond line".to_owned()
            )]
        );
    }

    /// IDA's `/` dialog is centred over the window and blocks the code behind
    /// it, the same way as the comment prompt in the disassembly window.
    #[gpui_kit::test]
    fn trailing_comment_prompt_is_centred_and_modal_like_ida(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("/", cx);
            window.render_frame(cx);
            assert_eq!(
                view.read(cx).prompt.as_ref().map(|prompt| prompt.kind),
                Some(PromptKind::Comment)
            );

            let dialog = window.find("pseudo-prompt-dialog").bounds();
            let centre = window.bounds().center();
            let dx = dialog.center().x.as_f32() - centre.x.as_f32();
            let dy = dialog.center().y.as_f32() - centre.y.as_f32();
            assert!(
                dx.abs() < 0.01 && dy.abs() < 0.01,
                "the comment dialog must sit at the centre of the view: {dialog:?} vs {centre:?}"
            );

            // Clicks behind the modal must not move the pseudocode cursor.
            window.click(("pseudo-row", 2usize), cx);
            assert_eq!(
                view.read(cx).cursor,
                0,
                "a click behind the dialog must not move the pseudocode cursor"
            );

            window.press("escape", cx);
            window.render_frame(cx);
            window.click(("pseudo-row", 2usize), cx);
            assert_eq!(view.read(cx).cursor, 2, "the rows are clickable again");
        })
        .unwrap();
    }

    #[test]
    fn var_tokens_parse_as_hex_offsets() {
        assert_eq!(super::var_offset("  var_30 = 0;"), Some(0x30));
        assert_eq!(super::var_offset("v5 = &var_6C;"), Some(0x6C));
        assert_eq!(super::var_offset("no locals here"), None);
        assert_eq!(super::var_token("x = var_10;"), Some("var_10".to_owned()));
    }

    #[gpui_kit::test]
    fn v_opens_the_stack_variable_bar_and_enter_emits_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 1));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("v", cx);
        })
        .unwrap();
        let opened = cx.update(|cx| view.read(cx).prompt.clone());
        let prompt = opened.expect("the variable bar should be open");
        assert_eq!(prompt.kind, PromptKind::Var(0x30));
        assert_eq!(prompt.text, "var_30");
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                if let Some(prompt) = view.prompt.as_mut() {
                    prompt.text = "count".to_owned();
                }
                cx.notify();
            })
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("enter", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::VarName(
                Address(0x140001004),
                0x30,
                "count".to_owned()
            )]
        );
    }

    #[test]
    fn variable_lookup_prefers_the_token_under_the_caret_and_accepts_the_end_boundary() {
        let row = Row::new(0x140001004, "    v2 = (uint32)v1;");
        let locals: HashSet<String> = ["v2".to_owned(), "v1".to_owned()].into_iter().collect();
        assert_eq!(row.rename_variable_at(4, &locals).as_deref(), Some("v2"));
        assert_eq!(
            row.rename_variable_at(6, &locals).as_deref(),
            Some("v2"),
            "the caret after the last glyph still names the token"
        );
        assert_eq!(row.rename_variable_at(17, &locals).as_deref(), Some("v1"));
        assert_eq!(row.rename_variable_at(19, &locals).as_deref(), Some("v1"));
        assert_eq!(
            row.rename_variable_at(10, &locals),
            None,
            "uint32 is a type"
        );
        assert_eq!(
            row.first_selectable_variable(&locals).as_deref(),
            Some("v2")
        );
        let annotated = Row::with_comment(0x140001004, "    v2 = 1;  // v1", Some(13));
        assert_eq!(annotated.rename_variable_at(16, &locals), None);
        let member = Row::new(0x140001004, "    v2 = arg1->field;");
        assert_eq!(
            member.first_selectable_variable(&locals).as_deref(),
            Some("v2")
        );
    }

    #[gpui_kit::test]
    fn n_renames_the_cursor_row_variable_and_enter_emits_the_command(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 5));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("n", cx);
        })
        .unwrap();
        let prompt = cx
            .update(|cx| view.read(cx).prompt.clone())
            .expect("N opens the rename bar");
        assert_eq!(prompt.kind, PromptKind::RenameVar);
        assert_eq!(prompt.from.as_deref(), Some("v2"));
        assert_eq!(
            prompt.text, "v2",
            "the bar is prefilled with the current name"
        );
        assert_eq!(prompt.addr, Address(0x140001004));
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                if let Some(prompt) = view.prompt.as_mut() {
                    prompt.text = "total".to_owned();
                }
                cx.notify();
            });
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("enter", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::RenameVariable {
                addr: Address(0x140001004),
                from: "v2".to_owned(),
                to: "total".to_owned(),
            }]
        );
    }

    /// Rename prompts open with the old name selected so typing replaces it;
    /// `Ctrl+A` selects it again, and Backspace deletes the whole selection.
    #[gpui_kit::test]
    fn rename_prompt_selects_all_by_default_and_ctrl_a_reselects(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 5));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("n", cx);
            window.render_frame(cx);
            let prompt = view.read(cx).prompt.clone().expect("rename card");
            assert_eq!(prompt.text, "v2");
            assert!(prompt.select_all, "the old name starts selected");

            // Typing straight over the selection replaces the whole old name.
            window.input("total", cx);
            let prompt = view.read(cx).prompt.clone().expect("rename card");
            assert_eq!(prompt.text, "total");
            assert!(!prompt.select_all);

            window.press("ctrl-a", cx);
            assert!(
                view.read(cx).prompt.as_ref().unwrap().select_all,
                "Ctrl+A selects the whole name again"
            );
            window.input("next", cx);
            assert_eq!(
                view.read(cx)
                    .prompt
                    .as_ref()
                    .map(|prompt| prompt.text.clone()),
                Some("next".to_owned())
            );
            assert!(!view.read(cx).prompt.as_ref().unwrap().select_all);

            // Backspace with a full selection clears the name, not just one glyph.
            window.press("ctrl-a", cx);
            window.press("backspace", cx);
            let prompt = view.read(cx).prompt.clone().expect("rename card");
            assert_eq!(prompt.text, "");
            assert!(!prompt.select_all);
            window.input("final", cx);
            window.press("enter", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::RenameVariable {
                addr: Address(0x140001004),
                from: "v2".to_owned(),
                to: "final".to_owned(),
            }]
        );
    }

    /// Starting an IME composition over the default selection replaces the old
    /// name instead of appending the preedit after it.
    #[gpui_kit::test]
    fn ime_composition_replaces_the_selected_old_name(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 5));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("n", cx);
            window.render_frame(cx);
            let bounds = Bounds {
                origin: Default::default(),
                size: size(px(600.0), px(24.0)),
            };
            let mut input = gpui_kit::test::TestInput::new(
                gpui_kit::ElementInputHandler::new(bounds, view.clone()),
                window,
            );
            input.compose_text(None, "zhu", None, cx);
            assert_eq!(view.read(cx).ime_marked.as_deref(), Some("zhu"));
            assert_eq!(
                view.read(cx)
                    .prompt
                    .as_ref()
                    .map(|prompt| prompt.text.clone()),
                Some(String::new()),
                "the selected name is replaced by the composition preview"
            );
            assert!(!view.read(cx).prompt.as_ref().unwrap().select_all);
            input.commit_text("中文", cx);
            assert_eq!(view.read(cx).ime_marked, None);
            assert_eq!(
                view.read(cx)
                    .prompt
                    .as_ref()
                    .map(|prompt| prompt.text.clone()),
                Some("中文".to_owned())
            );
            window.input("名", cx);
            assert_eq!(
                view.read(cx)
                    .prompt
                    .as_ref()
                    .map(|prompt| prompt.text.clone()),
                Some("中文名".to_owned())
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn n_uses_the_clicked_variable_and_ignores_a_clicked_keyword(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        let column_offset =
            |column: f32| gpui_kit::point(px(10.0) + px(12.0) * 0.6 * (column + 0.5), px(8.0));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            // Row 5: `    v2 = (uint32)v1;` — click `v1`.
            window.click_at(("pseudo-code", 5usize), column_offset(18.0), cx);
            assert_eq!(view.read(cx).selected_var.as_deref(), Some("v1"));
            window.press("n", cx);
            let prompt = view.read(cx).prompt.clone().expect("N opens rename on v1");
            assert_eq!(prompt.from.as_deref(), Some("v1"));
            assert_eq!(prompt.text, "v1");
            window.press("escape", cx);
            assert!(view.read(cx).prompt.is_none());

            // A keyword is not a variable; N must not silently fall back to some
            // other token on the row after the user deliberately clicked here.
            window.click_at(("pseudo-code", 5usize), column_offset(12.0), cx);
            assert_eq!(view.read(cx).selected_var, None);
            window.press("n", cx);
            assert!(
                view.read(cx).prompt.is_none(),
                "N on a type keyword does nothing"
            );
        })
        .unwrap();
    }

    /// `N` / `V` use the same top-anchored quick-input card as the listing's
    /// `G` prompt, floating over the code instead of pushing the rows down.
    #[gpui_kit::test]
    fn rename_prompt_is_a_top_anchored_card_like_the_goto_prompt(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 5));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            let row_before = window.find(("pseudo-row", 0usize)).bounds();
            window.press("n", cx);
            window.render_frame(cx);
            let card = window.find("pseudo-prompt-dialog").bounds();
            let root = window.bounds();
            assert_eq!(card.size.width, px(560.0));
            assert!(
                card.size.height >= px(34.0),
                "the card keeps the quick-input minimum height: {card:?}"
            );
            assert_eq!(
                card.origin.y.as_f32(),
                root.origin.y.as_f32() + 40.0,
                "the rename card sits at the listing's G/N prompt anchor"
            );
            assert!(
                (card.center().x.as_f32() - root.center().x.as_f32()).abs() < 0.01,
                "the card is horizontally centred: {card:?} vs {root:?}"
            );
            let row_after = window.find(("pseudo-row", 0usize)).bounds();
            assert_eq!(
                row_after.origin.y, row_before.origin.y,
                "the floating card must not push the pseudocode rows down"
            );
            assert!(
                row_after.origin.y.as_f32() < card.origin.y.as_f32(),
                "rows start above the top-anchored card: row {row_after:?}, card {card:?}"
            );
            window.press("escape", cx);
            assert!(view.read(cx).prompt.is_none());

            // `V`'s stack-slot rename uses the same presentation.
            window.render_frame(cx);
            window.click(("pseudo-row", 3usize), cx);
            window.press("v", cx);
            window.render_frame(cx);
            let slot_card = window.find("pseudo-prompt-dialog").bounds();
            assert_eq!(slot_card, card);
            assert_eq!(
                view.read(cx).prompt.as_ref().map(|prompt| prompt.kind),
                Some(PromptKind::Var(0x30))
            );
        })
        .unwrap();
    }

    fn bracket_rows() -> Vec<(u64, String)> {
        vec![
            (0x140001000, "int main(int argc) {".to_owned()),
            (0x140001004, "    if ((v1[2] + 1) > 0) {".to_owned()),
            (0x140001008, "        puts(\"})]\"); // )".to_owned()),
            (0x14000100c, "        v2 = (v1 + (3));".to_owned()),
            (0x140001010, "    }".to_owned()),
            (0x140001014, "}".to_owned()),
        ]
    }

    fn caret_at(view: &mut Entity<PseudoView>, cx: &mut TestAppContext, row: usize, byte: usize) {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.cursor = row;
                let pos = TextPos { row, byte };
                view.text_selection = Some(TextSelection {
                    anchor: pos,
                    head: pos,
                });
                view.selected_var = None;
                cx.notify();
            });
        });
    }

    #[gpui_kit::test]
    fn matching_brackets_span_rows_and_ignore_comments_and_literals(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let rows = bracket_rows();
        let (handle, view) = open_rows(cx, rows.clone());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
        })
        .unwrap();
        let row1 = &rows[1].1;
        let first_paren = row1.find('(').unwrap();
        let second_paren = row1[first_paren + 1..].find('(').unwrap() + first_paren + 1;
        let outer_close = row1.rfind(')').unwrap();
        let inner_close = row1.find(')').unwrap();
        let open_bracket = row1.find('[').unwrap();
        let close_bracket = row1.find(']').unwrap();
        let open_brace = row1.rfind('{').unwrap();
        let close_brace = rows[4].1.rfind('}').unwrap();

        // Nested parentheses: the outer opener matches the outer closer and the
        // inner opener matches the inner closer, not just any `)`.
        caret_at(&mut view.clone(), cx, 1, first_paren);
        let pair = cx.update(|cx| view.read(cx).bracket_match());
        assert_eq!(
            pair,
            Some((
                TextPos {
                    row: 1,
                    byte: first_paren
                },
                TextPos {
                    row: 1,
                    byte: outer_close
                }
            ))
        );
        let browse =
            |view: &mut Entity<PseudoView>, cx: &mut TestAppContext, row: usize, byte: usize| {
                cx.update(|cx| {
                    view.update(cx, |view, cx| {
                        view.cursor = row;
                        let pos = TextPos { row, byte };
                        view.text_selection = Some(TextSelection {
                            anchor: pos,
                            head: pos,
                        });
                        view.selected_var = None;
                        cx.notify();
                    });
                });
                cx.update(|cx| view.read(cx).bracket_match())
            };
        assert_eq!(
            browse(&mut view.clone(), cx, 1, second_paren),
            Some((
                TextPos {
                    row: 1,
                    byte: second_paren
                },
                TextPos {
                    row: 1,
                    byte: inner_close
                }
            ))
        );
        assert_eq!(
            browse(&mut view.clone(), cx, 1, open_bracket),
            Some((
                TextPos {
                    row: 1,
                    byte: open_bracket
                },
                TextPos {
                    row: 1,
                    byte: close_bracket
                }
            ))
        );
        // A `{` and its `}` on different rows match in both directions.
        assert_eq!(
            browse(&mut view.clone(), cx, 1, open_brace),
            Some((
                TextPos {
                    row: 1,
                    byte: open_brace
                },
                TextPos {
                    row: 4,
                    byte: close_brace
                }
            ))
        );
        assert_eq!(
            browse(&mut view.clone(), cx, 4, close_brace + 1),
            Some((
                TextPos {
                    row: 1,
                    byte: open_brace
                },
                TextPos {
                    row: 4,
                    byte: close_brace
                }
            )),
            "the caret just after a closing brace still matches it"
        );

        // The `}` inside `"})]"` and the `)` after `//` are not code brackets.
        let row2 = &rows[2].1;
        let literal_brace = row2.find('}').unwrap();
        let comment_paren = row2.rfind(')').unwrap();
        assert_eq!(browse(&mut view.clone(), cx, 2, literal_brace), None);
        assert_eq!(browse(&mut view.clone(), cx, 2, comment_paren), None);

        // A dragged (non-collapsed) selection has no matching-bracket highlight.
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.cursor = 1;
                view.text_selection = Some(TextSelection {
                    anchor: TextPos { row: 1, byte: 4 },
                    head: TextPos {
                        row: 1,
                        byte: first_paren + 1,
                    },
                });
                cx.notify();
            });
        });
        assert_eq!(
            cx.update(|cx| view.read(cx).bracket_match()),
            None,
            "dragging selects text instead of highlighting one bracket pair"
        );
    }

    #[gpui_kit::test]
    fn bracket_highlight_is_painted_on_both_brackets_and_keeps_syntax_colours(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, bracket_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        let open_brace = bracket_rows()[1].1.rfind('{').unwrap() as f32;
        let offset =
            |column: f32| gpui_kit::point(px(10.0) + px(12.0) * 0.6 * (column + 0.5), px(8.0));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.click_at(("pseudo-code", 1usize), offset(open_brace), cx);
            assert_eq!(view.read(cx).cursor, 1);
            let pair = view.read(cx).bracket_match().expect("clicked `{` matches");
            assert_eq!(pair.0.row, 1);
            assert_eq!(pair.0.byte, open_brace as usize);
            assert_eq!(pair.1.row, 4);
            assert_eq!(pair.1.byte, bracket_rows()[4].1.rfind('}').unwrap());
            assert_eq!(
                bracket_ranges_on_row(Some(pair), 1, &bracket_rows()[1].1),
                vec![open_brace as usize..open_brace as usize + 1]
            );
            assert_eq!(
                bracket_ranges_on_row(Some(pair), 4, &bracket_rows()[4].1),
                vec![4..5]
            );
            assert!(bracket_ranges_on_row(Some(pair), 2, &bracket_rows()[2].1).is_empty());
            window.press("down", cx);
            assert_eq!(
                view.read(cx).bracket_match(),
                None,
                "moving the row cursor clears the text caret and bracket pair"
            );
        })
        .unwrap();

        let bracket = bracket_wash();
        let variable = selection_wash();
        let row = Row::new(0x140001008, "    v5 = (v5 + 1);");
        let open = row.text.find('(').unwrap();
        let close = row.text.rfind(')').unwrap();
        let ranges = [open..open + 1, close..close + 1];
        let highlights =
            row.highlights_with_marks(Some("v5"), variable, None, variable, &ranges, bracket);
        for range in &ranges {
            let style = highlights
                .iter()
                .find(|(candidate, _)| candidate == range)
                .map(|(_, style)| style)
                .expect("the bracket cell is highlighted");
            assert_eq!(style.background_color, Some(bracket));
        }
        let variable_styles: Vec<_> = highlights
            .iter()
            .filter(|(range, _)| &row.text[range.clone()] == "v5")
            .collect();
        assert_eq!(variable_styles.len(), 2);
        assert!(
            variable_styles
                .iter()
                .all(|(_, style)| style.background_color == Some(variable)),
            "variable occurrences keep their own wash"
        );
        // The text selection outranks the bracket wash when they overlap.
        let selected = Some(open..open + 1);
        let selected_wash: gpui_kit::Hsla = rgb(crate::theme::listing().sel_bg).into();
        let highlights = row.highlights_with_marks(
            Some("v5"),
            variable,
            selected,
            selected_wash,
            &ranges,
            bracket,
        );
        let style = highlights
            .iter()
            .find(|(range, _)| *range == (open..open + 1))
            .map(|(_, style)| style)
            .unwrap();
        assert_eq!(style.background_color, Some(selected_wash));
    }

    #[gpui_kit::test]
    fn mismatched_or_unmatched_brackets_do_not_highlight(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(
            cx,
            vec![
                (0x140001000, "void f(void) {".to_owned()),
                (0x140001004, "    (a[1)] ;".to_owned()),
                (0x140001008, "    if (x {".to_owned()),
                (0x14000100c, "    ch = '}';".to_owned()),
                (0x140001010, "    /* ( */ x = 1;".to_owned()),
            ],
        );
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
        })
        .unwrap();
        let rows = view.read_with(cx, |view, _| {
            (0..view.display.len())
                .filter_map(|ix| view.shown_row(ix).map(|row| row.text.to_string()))
                .collect::<Vec<_>>()
        });
        let set = |cx: &mut TestAppContext, row: usize, byte: usize| {
            cx.update(|cx| {
                view.update(cx, |view, cx| {
                    view.cursor = row;
                    let pos = TextPos { row, byte };
                    view.text_selection = Some(TextSelection {
                        anchor: pos,
                        head: pos,
                    });
                    cx.notify();
                });
            });
            cx.update(|cx| view.read(cx).bracket_match())
        };
        let mismatched = rows[1].find('(').unwrap();
        assert_eq!(set(cx, 1, mismatched), None, "( ... ] is not a pair");
        let unmatched = rows[2].find('(').unwrap();
        assert_eq!(set(cx, 2, unmatched), None, "no closer on any later row");
        let brace_in_char = rows[3].find('}').unwrap();
        assert_eq!(set(cx, 3, brace_in_char), None, "character literal");
        let paren_in_block_comment = rows[4].find('(').unwrap();
        assert_eq!(set(cx, 4, paren_in_block_comment), None, "block comment");
    }

    #[gpui_kit::test]
    fn rows_draw_a_line_number_gutter_without_an_address_column(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, _view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let bounds = |id: (&'static str, usize)| window.find(id).bounds();
            let row = bounds(("pseudo-row", 0));
            let gutter = bounds(("pseudo-gutter", 0));
            let code = bounds(("pseudo-code", 0));
            let other = bounds(("pseudo-gutter", 1));
            assert!(
                gutter.origin.x < code.origin.x,
                "the line number must sit left of the code: {gutter:?} vs {code:?}"
            );
            assert!(
                gutter.origin.x + gutter.size.width <= code.origin.x,
                "the gutter must not run into the code: {gutter:?} vs {code:?}"
            );
            // The old layout spent 140 px on an address column; with line numbers
            // the code starts right after a two-digit gutter.
            assert!(
                code.origin.x <= px(40.0),
                "the code must start at the gutter, not after an address column: {code:?}"
            );
            assert_eq!(
                gutter.size.width, other.size.width,
                "both rows must reserve the same gutter width"
            );
            assert_eq!(other.origin.x, gutter.origin.x);
            assert!(
                row.size.width > code.origin.x,
                "the row must span the pane, got {row:?}"
            );
            // The gutter carries the row address as a tooltip; hovering it must
            // keep hit-testing intact and the next frame must still paint.
            window.hover(("pseudo-gutter", 0usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn clicking_a_row_moves_the_cursor(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("pseudo-row", 1usize), cx);
            assert_eq!(view.read(cx).cursor, 1);
            window.press("up", cx);
            assert_eq!(view.read(cx).cursor, 0, "arrows walk from the clicked row");
        })
        .unwrap();
        // Stepping past the end clamps to the last row instead of panicking.
        cx.update(|cx| view.update(cx, |view, _| view.move_cursor(999)));
        assert_eq!(cx.update(|cx| view.read(cx).cursor), 2);
    }

    #[gpui_kit::test]
    fn x_on_a_string_literal_raises_xrefs_to_its_data(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("down", cx);
            window.press("down", cx);
            window.press("x", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::XrefsTo {
                target: XrefTarget::Literal(Address(0x140002000)),
                anchor: Address(0x140001008),
            }]
        );
    }

    #[gpui_kit::test]
    fn x_on_a_row_without_a_literal_asks_about_the_row(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("x", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::XrefsTo {
                target: XrefTarget::Row,
                anchor: Address(0x140001000),
            }]
        );
    }

    /// IDA's `X` asks about the name under the caret, not the first name on the
    /// row: in `v2 = (uint32)v1;` the two locals are distinct targets.
    #[gpui_kit::test]
    fn x_reflects_the_identifier_under_the_caret(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let rows = declarative_rows();
        let texts: Vec<String> = rows.iter().map(|(_, text)| text.clone()).collect();
        let (handle, mut view) = open_rows_with(cx, rows, BTreeMap::new(), Vec::new());
        let target = |view: &mut Entity<PseudoView>,
                      cx: &mut TestAppContext,
                      row: usize,
                      needle: &str,
                      extra: usize| {
            let byte = texts[row].find(needle).expect("needle in row") + extra;
            caret_at(view, cx, row, byte);
            cx.update(|cx| view.update(cx, |view, _| view.xref_target()))
        };
        // Row 5 is `    v2 = (uint32)v1;`.
        assert_eq!(
            target(&mut view, cx, 5, "v2", 0),
            XrefTarget::Local("v2".to_owned())
        );
        assert_eq!(
            target(&mut view, cx, 5, "v1", 0),
            XrefTarget::Local("v1".to_owned())
        );
        assert_eq!(
            target(&mut view, cx, 5, "uint32", 1),
            XrefTarget::Statement,
            "a type name has no cross-references"
        );
        assert_eq!(target(&mut view, cx, 5, "=", 0), XrefTarget::Statement);
        assert_eq!(target(&mut view, cx, 6, "return", 0), XrefTarget::Statement);
        assert_eq!(
            target(&mut view, cx, 0, "sub_140001000", 0),
            XrefTarget::Symbol {
                name: "sub_140001000".to_owned(),
                addr: Address(0x140001000),
            }
        );
        assert_eq!(
            target(&mut view, cx, 0, "arg1", 1),
            XrefTarget::Local("arg1".to_owned()),
            "signature parameters are locals"
        );
        // The caret directly after a name still belongs to that name.
        let end = texts[5].find("v2").expect("v2") + "v2".len();
        caret_at(&mut view, cx, 5, end);
        assert_eq!(
            cx.update(|cx| view.update(cx, |view, _| view.xref_target())),
            XrefTarget::Local("v2".to_owned())
        );
        let _ = handle;
    }

    /// The real pointer gesture: click `v1` in `v2 = (uint32)v1;`, then `X`
    /// asks about `v1` even though `v2` appears first on the row.
    #[gpui_kit::test]
    fn clicking_a_local_then_x_queries_that_local(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        let column_offset =
            |column: f32| gpui_kit::point(px(10.0) + px(12.0) * 0.6 * (column + 0.5), px(8.0));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.click_at(("pseudo-code", 5usize), column_offset(18.0), cx);
            assert_eq!(view.read(cx).selected_var.as_deref(), Some("v1"));
            window.press("x", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::XrefsTo {
                target: XrefTarget::Local("v1".to_owned()),
                anchor: Address(0x140001004),
            }]
        );
    }

    fn overlay_xref_rows() -> Vec<XrefRow> {
        vec![
            XrefRow {
                addr: 0x140001000,
                pseudo_row: None,
                up: true,
                kind: 'p',
                kind_name: "call",
                label: "sub_140001000".to_owned(),
                text: "call sub_1400012dc".to_owned(),
                current: false,
            },
            XrefRow {
                addr: 0x140001004,
                pseudo_row: Some(5),
                up: false,
                kind: 'w',
                kind_name: "write",
                label: "sub_140001004".to_owned(),
                text: "v2 = (uint32)v1;".to_owned(),
                current: true,
            },
        ]
    }

    /// The decompile view hosts IDA's xref window itself: the same four
    /// columns, and while it is open keys move its cursor (not the pseudocode),
    /// `Ctrl+C` copies the selected row and `Enter` follows it.
    #[gpui_kit::test]
    fn xref_window_over_pseudocode_owns_keys_and_follows_its_row(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update(|cx| {
            view.update(cx, |view, _| {
                view.show_xrefs("交叉引用 v1".to_owned(), overlay_xref_rows())
            })
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            let dir = window.find(("xref-dir", 0usize)).bounds();
            let kind = window.find(("xref-kind", 0usize)).bounds();
            let addr = window.find(("xref-addr", 0usize)).bounds();
            let text = window.find(("xref-text", 0usize)).bounds();
            assert!(dir.origin.x < kind.origin.x, "{dir:?} vs {kind:?}");
            assert!(
                kind.origin.x + kind.size.width <= addr.origin.x,
                "{kind:?} vs {addr:?}"
            );
            assert!(
                addr.origin.x + addr.size.width <= text.origin.x,
                "{addr:?} vs {text:?}"
            );
            window.press("up", cx);
            assert_eq!(
                view.read(cx).cursor,
                0,
                "the pseudocode row cursor stays put"
            );
            assert_eq!(view.read(cx).xref.as_ref().map(|xref| xref.cursor), Some(0));
            window.press("down", cx);
            assert_eq!(view.read(cx).cursor, 0);
            assert_eq!(view.read(cx).xref.as_ref().map(|xref| xref.cursor), Some(1));
            window.press("ctrl-c", cx);
            window.press("enter", cx);
        })
        .unwrap();
        let copied = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        assert!(
            copied.starts_with("当前\tw\tsub_140001004\t") && copied.contains("v2 = (uint32)v1;"),
            "clipboard was {copied:?}"
        );
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::FollowXrefRow {
                addr: Address(0x140001004),
                row: 5,
            }]
        );
        assert!(!cx.update(|cx| view.read(cx).has_xrefs()));

        // A code-reference row (no local row index) follows its address; Esc
        // closes the window without emitting anything.
        cx.update(|cx| {
            view.update(cx, |view, _| {
                let mut rows = overlay_xref_rows();
                rows[1].pseudo_row = None;
                view.show_xrefs("交叉引用 sub_1400012dc".to_owned(), rows);
            })
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.press("escape", cx);
            assert!(!view.read(cx).has_xrefs());
        })
        .unwrap();
        assert!(
            cx.update(|cx| view.update(cx, |view, _| view.take_commands()))
                .is_empty()
        );
        cx.update(|cx| {
            view.update(cx, |view, _| {
                let mut rows = overlay_xref_rows();
                rows[1].pseudo_row = None;
                view.show_xrefs("交叉引用 sub_1400012dc".to_owned(), rows);
            })
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.press("enter", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::XrefFollow(Address(0x140001004))]);
    }

    /// Clicking selects a row of the pseudocode's xref window and a double
    /// click follows it, just like the listing's overlay.
    #[gpui_kit::test]
    fn xref_window_over_pseudocode_click_selects_and_double_click_follows(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update(|cx| {
            view.update(cx, |view, _| {
                view.show_xrefs("交叉引用 v1".to_owned(), overlay_xref_rows())
            })
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.click(("xref-row", 0usize), cx);
            assert_eq!(view.read(cx).xref.as_ref().map(|xref| xref.cursor), Some(0));
            assert_eq!(
                view.read(cx).cursor,
                0,
                "the click does not select a pseudocode row"
            );
            window.double_click(("xref-row", 1usize), cx);
            assert!(!view.read(cx).has_xrefs());
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::FollowXrefRow {
                addr: Address(0x140001004),
                row: 5,
            }]
        );
    }

    /// Globals and printed addresses resolve to their addresses, string
    /// literals to their data, struct fields report as unknown, and comments
    /// or keywords keep the statement-address fallback.
    #[gpui_kit::test]
    fn x_resolves_globals_addresses_literals_and_unknown_fields(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let rows = vec![
            (
                0x140001000u64,
                "int64 sub_140001000(void* arg1) {".to_owned(),
            ),
            (0x140001000, "    uint64 v1;  // rax".to_owned()),
            (0x140001004, "    v1 = qword_1400342d0;".to_owned()),
            (0x140001008, "    v1 += *(u64*)(0x140036648);".to_owned()),
            (0x14000100c, "    v1 = arg1->field_8;".to_owned()),
            (
                0x140001010,
                "    return arg1->field_8 ? arg1->field_8 : \"Unknown exception\";".to_owned(),
            ),
            (
                0x140001014,
                "    // \"Unknown exception\" in a comment".to_owned(),
            ),
            (0x140001018, "    return 0;".to_owned()),
        ];
        let texts: Vec<String> = rows.iter().map(|(_, text)| text.clone()).collect();
        let literals = vec![("\"Unknown exception\"".to_owned(), Address(0x140002000))];
        let (handle, mut view) = open_rows_with(cx, rows, BTreeMap::new(), literals);
        let target = |view: &mut Entity<PseudoView>,
                      cx: &mut TestAppContext,
                      row: usize,
                      needle: &str,
                      extra: usize| {
            let byte = texts[row].find(needle).expect("needle in row") + extra;
            caret_at(view, cx, row, byte);
            cx.update(|cx| view.update(cx, |view, _| view.xref_target()))
        };
        assert_eq!(
            target(&mut view, cx, 2, "qword_1400342d0", 0),
            XrefTarget::Symbol {
                name: "qword_1400342d0".to_owned(),
                addr: Address(0x1400342d0),
            }
        );
        assert_eq!(
            target(&mut view, cx, 3, "0x140036648", 0),
            XrefTarget::Symbol {
                name: "0x140036648".to_owned(),
                addr: Address(0x140036648),
            }
        );
        assert_eq!(
            target(&mut view, cx, 4, "field_8", 0),
            XrefTarget::Unknown("field_8".to_owned()),
            "struct fields are not symbols to look up"
        );
        assert_eq!(
            target(&mut view, cx, 4, "arg1", 0),
            XrefTarget::Local("arg1".to_owned())
        );
        assert_eq!(
            target(&mut view, cx, 5, "Unknown exception", 0),
            XrefTarget::Literal(Address(0x140002000))
        );
        assert_eq!(
            target(&mut view, cx, 5, "arg1", 0),
            XrefTarget::Local("arg1".to_owned())
        );
        assert_eq!(
            target(&mut view, cx, 6, "Unknown exception", 0),
            XrefTarget::Statement,
            "the quoted text inside a comment is not a literal target"
        );
        assert_eq!(target(&mut view, cx, 7, "return", 0), XrefTarget::Statement);

        // Keyboard-only row cursor: literal first (as before), then the first
        // local/auto name/address; a comment or constant row falls back to the
        // workspace's row heuristic.
        let keyboard = |view: &Entity<PseudoView>, cx: &mut TestAppContext, row: usize| {
            cx.update(|cx| {
                view.update(cx, |view, _| {
                    view.cursor = row;
                    view.text_selection = None;
                    view.selected_var = None;
                })
            });
            cx.update(|cx| view.update(cx, |view, _| view.xref_target()))
        };
        assert_eq!(keyboard(&view, cx, 2), XrefTarget::Local("v1".to_owned()));
        assert_eq!(
            keyboard(&view, cx, 5),
            XrefTarget::Literal(Address(0x140002000))
        );
        assert_eq!(keyboard(&view, cx, 6), XrefTarget::Row);
        assert_eq!(keyboard(&view, cx, 7), XrefTarget::Row);
        let _ = handle;
    }

    /// A local variable's xref list is the decompiled function's own uses:
    /// declaration = define, store = write, `&v` = offset, other mentions = read.
    /// Literals, comments and member accesses are not uses.
    #[gpui_kit::test]
    fn local_xrefs_mark_definition_writes_reads_and_address_taking(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let rows = vec![
            (
                0x140001000u64,
                "int64 sub_140001000(void* arg1) {".to_owned(),
            ),
            (0x140001000, "    uint64 v1;  // rax".to_owned()),
            (0x140001004, "    v1 = 0;".to_owned()),
            (0x140001008, "    v1 += arg1;".to_owned()),
            (0x14000100c, "    f(&v1);".to_owned()),
            (0x140001010, "    if (v1 == 0) {".to_owned()),
            (0x140001014, "        puts(\"v1 = 0\");".to_owned()),
            (0x140001018, "    }".to_owned()),
            (0x14000101c, "    return v1;".to_owned()),
            (0x140001020, "}".to_owned()),
        ];
        let (_handle, view) = open_rows_with(cx, rows, BTreeMap::new(), Vec::new());
        let uses = cx.update(|cx| view.read(cx).local_xrefs("v1"));
        let shape: Vec<(u64, char, &str)> = uses
            .iter()
            .map(|used| (used.addr, used.kind, used.kind_name))
            .collect();
        assert_eq!(
            shape,
            vec![
                (0x140001000, 'w', "define"),
                (0x140001004, 'w', "write"),
                (0x140001008, 'w', "write"),
                (0x14000100c, 'o', "offset"),
                (0x140001010, 'r', "read"),
                (0x14000101c, 'r', "read"),
            ]
        );
        assert_eq!(uses[0].text, "uint64 v1;  // rax");
        assert_eq!(uses[0].row, 1, "the declaration row, not the signature");
        assert!(uses.iter().all(|used| !used.text.contains("puts(\"v1")));
        assert!(cx.update(|cx| view.read(cx).local_xrefs("nope")).is_empty());

        // The use-letter helper on its own: comparisons are reads, the first
        // store on a line decides its letter, literals/comments never count.
        let row = |text: &str| Row::new(0x1000, text.to_owned());
        assert_eq!(row("    v1++;").use_letter("v1"), 'w');
        assert_eq!(row("    if (v1 == 0) {").use_letter("v1"), 'r');
        assert_eq!(row("    *p = v1;").use_letter("v1"), 'r');
        assert_eq!(row("    s = \"v1 = 0\";").use_letter("v1"), 'r');
        assert!(
            row("    s = \"v1 = 0\";")
                .variable_occurrences("v1")
                .is_empty()
        );
        assert!(row("    // v1 = 0;").variable_occurrences("v1").is_empty());
        assert!(row("    v1x = 0;").variable_occurrences("v1").is_empty());
    }

    /// Following a statement address covers the folded statement, and expands
    /// a collapsed block when the target lies inside it. The exact-row entry
    /// point picks a declaration row among rows sharing the function address.
    #[gpui_kit::test]
    fn select_address_covers_a_statement_and_expands_a_folded_block(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let rows = branching_rows();
        let texts: Vec<String> = rows.iter().map(|(_, text)| text.clone()).collect();
        let (handle, view) = open_rows_with(cx, rows, BTreeMap::new(), Vec::new());
        let inner = "            arg1 = arg1 - 1;";
        let raw = texts.iter().position(|text| text == inner).expect("row");
        let addr = Address(0x140001000 + raw as u64 * 4);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.cursor = 1;
                view.set_block_collapsed(0, true, cx);
                assert!(
                    view.display.len() < view.rows.len(),
                    "the function body is folded"
                );
            })
        });
        let selected = cx.update(|cx| view.update(cx, |view, cx| view.select_address(addr, cx)));
        assert!(selected, "the folded row is revealed");
        cx.update(|cx| {
            let view = view.read(cx);
            assert_eq!(view.cursor_row(), Some((addr, inner.to_owned())));
            assert!(!view.collapsed_blocks.contains(&view.blocks[0].key));
            assert_eq!(view.text_selection, None);
        });
        // An address inside the statement selects the statement that covers it.
        let selected = cx
            .update(|cx| view.update(cx, |view, cx| view.select_address(Address(addr.0 + 2), cx)));
        assert!(selected);
        assert_eq!(
            cx.update(|cx| view.read(cx).cursor_row().map(|(addr, _)| addr)),
            Some(addr)
        );
        // Exact-row selection reaches a later declaration that shares the
        // function start, which an address lookup would resolve to row 0.
        let (decl_handle, decl_view) =
            open_rows_with(cx, declarative_rows(), BTreeMap::new(), Vec::new());
        let selected = cx.update(|cx| {
            decl_view.update(cx, |view, cx| view.select_row(2, Address(0x140001000), cx))
        });
        assert!(selected);
        let text = cx.update(|cx| decl_view.read(cx).cursor_row().map(|(_, text)| text));
        assert!(
            text.as_deref()
                .is_some_and(|text| text.contains("uint32 v2;"))
        );
        let _ = (handle, decl_handle);
    }

    #[gpui_kit::test]
    fn ctrl_j_raises_xrefs_from_the_row(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("down", cx);
            window.press("down", cx);
            window.press("ctrl-j", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::XrefsFrom(Address(0x140001008))]);
    }

    #[gpui_kit::test]
    fn double_clicking_a_string_follows_its_data(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.double_click(("pseudo-row", 2usize), cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::Follow(Address(0x140002000))]);
    }

    #[test]
    fn first_string_literal_keeps_escaped_quotes() {
        assert_eq!(
            super::first_string_literal("  return \"ReCraft analysis corpus\";"),
            Some("ReCraft analysis corpus")
        );
        assert_eq!(
            super::first_string_literal("  puts(\"a\\\"b\");"),
            Some("a\\\"b")
        );
        assert_eq!(super::first_string_literal("  var_30 = 0;"), None);
        assert_eq!(super::first_string_literal("  \"open"), None);
    }

    #[test]
    fn every_row_carries_the_spans_and_colours_of_its_own_text() {
        let row = Row::new(0x140001008, "  v5 = 0x20; // note".to_owned());
        let kinds: Vec<_> = row.spans.iter().map(|span| span.kind).collect();
        assert_eq!(kinds, vec![syntax::Kind::Number, syntax::Kind::Comment]);
        for span in &row.spans {
            assert!(!span.text(&row.text).is_empty());
        }
        // The paint path gets exactly those ranges, in the class colours.
        let highlights = row.highlights();
        assert_eq!(highlights.len(), 2);
        assert_eq!(highlights[0].0, 7..11);
        assert_eq!(
            highlights[0].1.color,
            Some(rgb(syntax::Kind::Number.color()).into())
        );
        assert_eq!(highlights[1].0, 13..20);
        assert_eq!(
            highlights[1].1.color,
            Some(rgb(syntax::Kind::Comment.color()).into())
        );
        // An empty row has nothing to colour and must not be a special case.
        assert!(Row::new(0, String::new()).spans.is_empty());
        assert!(Row::new(0, String::new()).highlights().is_empty());
    }

    #[test]
    fn text_selection_paints_a_wash_and_keeps_syntax_colours() {
        let row = Row::new(0x140001008, "  v5 = 0x20; // note".to_owned());
        let variable_wash = selection_wash();
        let text_wash: gpui_kit::Hsla = rgb(crate::theme::listing().sel_bg).into();
        let highlights = row.highlights_with_marks(
            Some("v5"),
            variable_wash,
            Some(2..11),
            text_wash,
            &[],
            variable_wash,
        );
        let selected: Vec<_> = highlights
            .iter()
            .filter(|(_, style)| style.background_color == Some(text_wash))
            .map(|(range, _)| range.clone())
            .collect();
        assert_eq!(selected, vec![2..4, 4..7, 7..11]);
        let number = highlights
            .iter()
            .find(|(range, _)| *range == (7..11))
            .expect("the numeric literal keeps its syntax run");
        assert_eq!(
            number.1.color,
            Some(rgb(syntax::Kind::Number.color()).into())
        );
        assert_eq!(number.1.background_color, Some(text_wash));
        // Text outside the selection keeps its comment colour and no wash.
        let comment = highlights
            .iter()
            .find(|(range, _)| *range == (13..20))
            .expect("the trailing comment is still coloured");
        assert_eq!(comment.1.background_color, None);
    }

    /// A realistic L2 body: signature, register and stack locals (including the
    /// aggregate array form), then four body rows.
    fn declarative_rows() -> Vec<(u64, String)> {
        vec![
            (0x140001000, "int64 sub_140001000(void* arg1) {".to_owned()),
            (
                0x140001000,
                "    uint64 v1;                                    // rbx".to_owned(),
            ),
            (
                0x140001000,
                "    uint32 v2;                                    // rax".to_owned(),
            ),
            (
                0x140001000,
                "    uint8 var_30[0x28];                           // [rsp+30h]".to_owned(),
            ),
            (0x140001000, "    v1 = 0;".to_owned()),
            (0x140001004, "    v2 = (uint32)v1;".to_owned()),
            (0x140001008, "    return v2;".to_owned()),
            (0x14000100c, "}".to_owned()),
        ]
    }

    /// A nested body for the statement-folding tests: an if/else-if/else chain,
    /// a while loop, a do-while, a switch with a case block, and braces inside
    /// a string and a comment that must never become fold regions.
    fn branching_rows() -> Vec<(u64, String)> {
        [
            "// braces in comments { are not code",
            "int64 sub_140001000(void *arg1) {",
            "    if (arg1 != 0) {",
            "        puts(\"}{\");",
            "        while (arg1 != 0) {",
            "            arg1 = arg1 - 1;",
            "        }",
            "    } else if (arg1 == 0) {",
            "        do {",
            "            arg1 = 1;",
            "        } while (arg1 == 0);",
            "    } else {",
            "        switch (arg1) {",
            "            case 0: {",
            "                arg1 = 2;",
            "                break;",
            "            }",
            "        }",
            "    }",
            "    return 0;",
            "}",
        ]
        .into_iter()
        .enumerate()
        .map(|(index, text)| (0x140001000 + index as u64 * 4, text.to_owned()))
        .collect()
    }

    #[test]
    fn fold_blocks_cover_control_flow_and_skip_braces_in_strings_and_comments() {
        let rows: Vec<Row> = branching_rows()
            .iter()
            .map(|(address, text)| Row::new(*address, text.clone()))
            .collect();
        let owners: Vec<Option<usize>> = (0..rows.len()).map(Some).collect();
        let blocks = fold_blocks(&rows, &owners, 0x140001000);
        let shape: Vec<(usize, BlockKind, usize)> = blocks
            .iter()
            .map(|block| (block.header, block.kind, block.end))
            .collect();
        assert_eq!(
            shape,
            vec![
                (1, BlockKind::Function, 20),
                (2, BlockKind::If, 18),
                (4, BlockKind::Loop, 6),
                (7, BlockKind::Else, 18),
                (8, BlockKind::Do, 10),
                (11, BlockKind::Else, 18),
                (12, BlockKind::Switch, 17),
                (13, BlockKind::Block, 16),
            ],
            "if/else chains, loops, switch/case and the function body all fold"
        );
        assert!(
            blocks.iter().all(|block| block.key.raw_row == block.header),
            "the keys use decompiler row numbers, not display positions"
        );
        assert!(
            blocks.iter().all(|block| {
                !rows[block.header].text.contains("puts")
                    && !rows[block.header].text.contains("braces in comments")
            }),
            "braces in literals and comments never start a fold"
        );
    }

    #[test]
    fn indent_guides_follow_enclosing_blocks_and_not_comment_alignment() {
        let rows: Vec<Row> = branching_rows()
            .iter()
            .map(|(address, text)| Row::new(*address, text.clone()))
            .collect();
        let owners: Vec<Option<usize>> = (0..rows.len()).map(Some).collect();
        let blocks = fold_blocks(&rows, &owners, 0x140001000);
        // A body row marks each enclosing block at that block's header column:
        // function body (0) and if body (4).
        assert_eq!(indent_guide_columns(&blocks, 3, 8), vec![0, 4]);
        // Inside the while body: function (0), if (4), while (8).
        assert_eq!(indent_guide_columns(&blocks, 5, 12), vec![0, 4, 8]);
        // The closing brace of while is at the while header's column, so that
        // block's guide stops before it; the enclosing blocks remain.
        assert_eq!(indent_guide_columns(&blocks, 6, 8), vec![0, 4]);
        // `} else {` sits at the if header's column, so only the function guide.
        assert_eq!(indent_guide_columns(&blocks, 11, 4), vec![0]);
        // A switch case body carries all four enclosing header columns.
        assert_eq!(indent_guide_columns(&blocks, 14, 16), vec![0, 4, 8, 12]);
        // A comment continuation aligned far to the right does not add guides.
        assert_eq!(indent_guide_columns(&blocks, 3, 60), vec![0, 4]);
    }

    #[test]
    fn indent_guides_sit_on_their_block_header_column_like_winc() {
        // A guide at column 0 sits at the code cell's left edge, one full
        // four-space indent left of a function body's contents at column 4.
        assert!((indent_guide_left(0) - 10.0).abs() < 1e-4);
        assert!((indent_guide_left(4) - (10.0 + 4.0 * CODE_CHAR_W)).abs() < 1e-4);
        assert!((indent_guide_left(4) - indent_guide_left(0) - 4.0 * CODE_CHAR_W).abs() < 1e-4);
        assert!((indent_guide_left(8) - indent_guide_left(4) - 4.0 * CODE_CHAR_W).abs() < 1e-4);
    }

    fn open_rows(
        cx: &mut TestAppContext,
        rows: Vec<(u64, String)>,
    ) -> (WindowHandle<Root>, Entity<PseudoView>) {
        open_rows_with(cx, rows, BTreeMap::new(), Vec::new())
    }

    fn open_rows_with(
        cx: &mut TestAppContext,
        rows: Vec<(u64, String)>,
        comments: BTreeMap<u64, String>,
        literals: Vec<(String, Address)>,
    ) -> (WindowHandle<Root>, Entity<PseudoView>) {
        cx.update(|cx| {
            let bounds = Bounds {
                origin: Default::default(),
                size: size(px(900.0), px(600.0)),
            };
            let (window, content) = gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |_window, cx| {
                    cx.new(|cx| {
                        let mut view = PseudoView::new(
                            std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0)),
                            crate::shortcuts::shared(Default::default()),
                            cx,
                        );
                        view.replace(
                            std::sync::Arc::new(rows),
                            comments,
                            literals,
                            "sub_140001000".to_owned(),
                            cx,
                        );
                        view
                    })
                },
            )
            .expect("open test window");
            (window.downcast::<Root>().expect("Root"), content)
        })
    }

    #[test]
    fn declarations_are_the_block_after_the_signature() {
        let rows = declarative_rows();
        assert_eq!(
            local_declarations(&rows),
            Some((0x140001000, 1..4)),
            "the three declarations sit right below the signature"
        );
        // Without a signature, or when the body comes first, there is no block:
        // `return 0;` must not be mistaken for a declaration of a type `return`.
        assert!(local_declarations(&[(0, "int main()".to_owned())]).is_none());
        assert!(
            local_declarations(&[
                (0, "int main() {".to_owned()),
                (4, "    return 0;".to_owned()),
                (8, "    uint32 v1;".to_owned()),
            ])
            .is_none()
        );
        // A function with no locals has nothing to fold.
        assert!(
            local_declarations(&[
                (0, "int main() {".to_owned()),
                (4, "    return 0;".to_owned()),
                (8, "}".to_owned()),
            ])
            .is_none()
        );
    }

    #[test]
    fn declaration_lines_exclude_body_statements_and_calls() {
        for text in [
            "    return sub_140001000;",
            "    return 0;",
            "    goto loc_140001000;",
            "    break;",
            "    continue;",
            "    __security_init_cookie();",
            "    qword_140035368 = sub_1400052e0;",
            "    var_30 = 0;",
            "    if (v1 != 0) {",
            "    } else {",
            "    // uint32 v1;",
            "    /* uint32 v1; */",
            "",
        ] {
            assert!(!is_declaration(text), "{text:?} is not a declaration");
        }
        for text in [
            "    __m128 v1;                                    // xmm0",
            "    uint8 var_30[0x28];                           // [rsp+30h]",
            "    int64 v5;",
        ] {
            assert!(is_declaration(text), "{text:?} is a declaration");
        }
    }

    #[test]
    fn kuna_signature_and_declarations_are_recognized() {
        let rows = vec![
            (0x1000, "int4 add_leaf(int4 a0,int4 a1)".to_owned()),
            (0x1000, "{".to_owned()),
            (0x1000, "  int4 total; // ebx".to_owned()),
            (0x1000, "  char *p; // rax".to_owned()),
            (0x1000, "  uint1 s [256]; // stack - 0x108".to_owned()),
            (0x1000, String::new()),
            (0x1010, "  total = a0 + a1;".to_owned()),
            (0x1011, "  return total;".to_owned()),
            (0x1012, "}".to_owned()),
        ];
        assert_eq!(
            local_declarations(&rows),
            Some((0x1000, 2..5)),
            "Kuna's declaration block sits between the opening brace and the blank line"
        );
        assert!(is_kuna_declaration("  char *p; // rax"));
        assert!(is_kuna_declaration("  uint1 s [256]; // stack - 0x108"));
        assert!(!is_kuna_declaration("  total = a0 + a1;"));
        assert!(!is_kuna_declaration("  return total;"));
        assert!(!is_kuna_declaration("  if (p)"));

        // A function without declarations has no fold block; statements that
        // happen to be followed by `{` must not be mistaken for a signature.
        let body_only = vec![
            (0x1000, "int4 f(int4 a0)".to_owned()),
            (0x1000, "{".to_owned()),
            (0x1010, "  if (a0)".to_owned()),
            (0x1010, "  {".to_owned()),
            (0x1010, "    a0 = 1;".to_owned()),
            (0x1012, "  }".to_owned()),
            (0x1013, "}".to_owned()),
        ];
        assert!(local_declarations(&body_only).is_none());
    }

    #[gpui_kit::test]
    fn explicit_locals_make_kuna_parameters_rename_targets(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_handle, view) = open(cx);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.replace(
                    std::sync::Arc::new(vec![
                        (0x1000, "int4 add_leaf(int4 a0,int4 a1)".to_owned()),
                        (0x1000, "{".to_owned()),
                        (0x1000, "  int4 total; // ebx".to_owned()),
                        (0x1000, String::new()),
                        (0x1000, "  total = a0 + a1;".to_owned()),
                        (0x1000, "  return total;".to_owned()),
                        (0x1000, "}".to_owned()),
                    ]),
                    BTreeMap::new(),
                    Vec::new(),
                    "add_leaf [Kuna]".to_owned(),
                    cx,
                );
                assert!(
                    view.locals.contains("total"),
                    "Kuna declarations are recognised from the rendered block"
                );
                view.set_explicit_locals(
                    ["a0".to_owned(), "a1".to_owned()].into_iter().collect(),
                    cx,
                );
                assert!(
                    view.locals.contains("a0")
                        && view.locals.contains("a1")
                        && !view.locals.contains("total"),
                    "the backend's symbol table replaces the text-parsed locals"
                );
            });
        });
    }

    #[test]
    fn stored_pseudo_comments_trail_their_rows_and_orphans_come_last() {
        let rows = vec![
            (0x1000, "int main(void) {".to_owned()),
            (0x1000, "    v1 = 1;".to_owned()),
            (0x1004, "    return v1;".to_owned()),
        ];
        let comments = BTreeMap::from([
            (0x1000, "setup".to_owned()),
            (0x1004, "done\nsecond line".to_owned()),
            (0x1020, "orphan\nnote".to_owned()),
            (0x1030, String::new()),
        ]);
        let merged = merge_pseudo_comments(&rows, &comments);
        let texts: Vec<&str> = merged.iter().map(|row| row.text.as_str()).collect();
        let second_indent = " ".repeat("    return v1;".chars().count() + 2);
        assert_eq!(
            texts,
            vec![
                "int main(void) {  // setup",
                "    v1 = 1;",
                "    return v1;  // done",
                &format!("{second_indent}// second line"),
                "// orphan",
                "// note",
            ]
        );
        assert_eq!(
            merged.iter().map(|row| row.owner).collect::<Vec<_>>(),
            vec![Some(0), Some(1), Some(2), Some(2), None, None],
            "continuation rows belong to their statement; orphans belong to none"
        );
        assert_eq!(
            merged.first().and_then(|row| row.comment_from),
            Some("int main(void) {".len() + 2),
            "the marker offset identifies where user comment text begins"
        );
        assert_eq!(
            merged.last().map(|row| row.addr),
            Some(0x1020),
            "orphans keep their address and the empty comment produces no row"
        );
        assert_eq!(
            texts
                .iter()
                .filter(|text| text.contains("// setup"))
                .count(),
            1,
            "a comment on an address shared by several rows is shown once"
        );
        // A row without a user comment has no marker boundary.
        assert_eq!(merged[1].comment_from, None);
    }

    #[gpui_kit::test]
    fn comments_shift_display_rows_but_folding_keeps_the_cursor_on_its_row(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let rows = declarative_rows();
        let header_cont = format!("{}// continued", " ".repeat(rows[0].1.chars().count() + 2));
        let comments = BTreeMap::from([
            (0x140001000, "header\ncontinued".to_owned()),
            (0x140001008, "return it\nmore".to_owned()),
            (0x140001020, "orphan".to_owned()),
        ]);
        let (_handle, view) = open_rows_with(cx, rows, comments, Vec::new());
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                let texts = view.display_texts_for_test();
                assert_eq!(
                    texts.len(),
                    11,
                    "two continuations and one orphan were added"
                );
                assert!(texts[0].ends_with("// header"));
                assert_eq!(texts[1], header_cont);
                assert!(texts[7].ends_with("// return it"));
                assert!(texts[8].ends_with("// more"));
                assert_eq!(texts[10], "// orphan");
                assert_eq!(
                    view.fold_index(),
                    Some(2),
                    "the toggle follows the first declaration's display row"
                );
                assert_eq!(view.rows[7].code(), "    return v2;");
            });
        });

        // The cursor sits on the return statement's annotated row.
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 7));
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.set_local_declarations_collapsed(true, cx);
            })
        });
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert!(view.is_collapsed());
                assert_eq!(view.display.len(), 9);
                assert_eq!(view.display[2], Slot::Folded);
                assert_eq!(
                    view.fold_index(),
                    Some(2),
                    "the collapsed toggle sits on the placeholder"
                );
                assert_eq!(view.cursor, 5, "the same statement stays under the cursor");
                assert_eq!(
                    view.cursor_row().expect("annotated return").1,
                    "    return v2;  // return it"
                );
                let texts = view.display_texts_for_test();
                assert!(
                    !texts.iter().any(|text| text.contains("uint64 v1;")),
                    "declarations are hidden with their comments"
                );
                assert!(texts.last().unwrap().contains("// orphan"));
            });
        });
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.set_local_declarations_collapsed(false, cx);
            })
        });
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert_eq!(view.cursor, 7);
                assert_eq!(view.display.len(), 11);
                assert!(view.display.contains(&Slot::Row(8)));
            })
        });

        // A cursor inside the declarations lands on the placeholder and expands
        // back to the first declaration, not to a raw-row index.
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 3));
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.set_local_declarations_collapsed(true, cx);
            })
        });
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert_eq!(view.cursor, 2);
                assert_eq!(view.display[view.cursor], Slot::Folded);
            })
        });
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.set_local_declarations_collapsed(false, cx);
            })
        });
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert_eq!(view.cursor, 2);
                assert!(
                    view.cursor_row()
                        .expect("first declaration")
                        .1
                        .contains("uint64 v1;")
                );
            })
        });

        // Continuation rows keep their place with their owner when rows above
        // them fold, and orphan rows shift back to the end when expanded.
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 1));
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.set_local_declarations_collapsed(true, cx);
            })
        });
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert_eq!(view.cursor, 1);
                assert_eq!(
                    view.cursor_row().expect("header continuation").1,
                    header_cont
                );
            })
        });
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.set_local_declarations_collapsed(false, cx);
            })
        });
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 10));
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.set_local_declarations_collapsed(true, cx);
            })
        });
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert_eq!(view.cursor, 8);
                assert_eq!(view.cursor_row().expect("orphan comment").1, "// orphan");
            })
        });
    }

    #[gpui_kit::test]
    fn slash_prefills_the_stored_comment_and_ctrl_enter_replaces_or_deletes_it(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let addr = Address(0x140001008);
        let rows = declarative_rows();
        let mut comments = BTreeMap::from([(addr.0, "original note".to_owned())]);
        let (handle, view) = open_rows_with(cx, rows.clone(), comments.clone(), Vec::new());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 6));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("/", cx);
        })
        .unwrap();
        let prompt = cx
            .update(|cx| view.read(cx).prompt.clone())
            .expect("comment bar");
        assert_eq!(prompt.addr, addr);
        assert_eq!(prompt.kind, PromptKind::Comment);
        assert_eq!(
            prompt.text, "original note",
            "re-editing shows the stored text, not the // presentation"
        );
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.prompt.as_mut().unwrap().text = "edited".to_owned();
                cx.notify();
            })
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("ctrl-enter", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::Trailing(addr, "edited".to_owned())]);

        // The workspace pushes the freshly read comment back after the edit.
        comments.insert(addr.0, "edited".to_owned());
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.replace(
                    std::sync::Arc::new(rows.clone()),
                    comments.clone(),
                    Vec::new(),
                    "sub_140001000".to_owned(),
                    cx,
                );
            })
        });
        cx.update(|cx| {
            assert_eq!(
                view.read_with(cx, |view, _| view.display_texts_for_test()[6].clone()),
                "    return v2;  // edited"
            );
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.press("/", cx);
        })
        .unwrap();
        assert_eq!(
            cx.update(|cx| view
                .read(cx)
                .prompt
                .as_ref()
                .map(|prompt| prompt.text.clone())),
            Some("edited".to_owned())
        );
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.prompt.as_mut().unwrap().text.clear();
                cx.notify();
            })
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("ctrl-enter", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::Trailing(addr, String::new())]);

        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.replace(
                    std::sync::Arc::new(rows),
                    BTreeMap::new(),
                    Vec::new(),
                    "sub_140001000".to_owned(),
                    cx,
                );
                assert_eq!(
                    view.display_texts_for_test()[6],
                    "    return v2;",
                    "deleting removes the appended comment"
                );
                assert!(view.comments.is_empty());
            })
        });
    }

    #[gpui_kit::test]
    fn literals_and_variables_inside_a_comment_are_not_code_targets(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let body = Address(0x1010);
        let orphan = Address(0x1020);
        let rows = vec![
            (0x1000, "    v1 = 0;".to_owned()),
            (body.0, "    return v2;".to_owned()),
        ];
        let comments = BTreeMap::from([
            (body.0, "see \"Unknown exception\" and var_30".to_owned()),
            (orphan.0, "orphan \"Unknown exception\" var_40".to_owned()),
        ]);
        let literals = vec![("\"Unknown exception\"".to_owned(), Address(0x2000))];
        let (handle, view) = open_rows_with(cx, rows, comments, literals);
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 1));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("x", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::XrefsTo {
                target: XrefTarget::Row,
                anchor: body,
            }],
            "the quoted text inside the comment is not a literal target"
        );
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("v", cx);
        })
        .unwrap();
        assert!(
            cx.update(|cx| view.read(cx).prompt.is_none()),
            "var_30 inside the comment must not open a stack-variable rename"
        );

        cx.update(|cx| view.update(cx, |view, _| view.cursor = 2));
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("x", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::XrefsTo {
                target: XrefTarget::Row,
                anchor: orphan,
            }],
            "a comment-only row falls back to its own address"
        );
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.double_click(("pseudo-row", 2usize), cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::Follow(orphan)],
            "double-clicking an orphan comment follows its address, not the quoted text"
        );
    }

    #[gpui_kit::test]
    fn minus_collapses_declarations_and_plus_expands_them(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        // Cursor on the first body statement below the three declarations.
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 4));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("-", cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert!(view.is_collapsed());
                assert_eq!(view.declarations, Some(1..4));
                assert_eq!(view.display.len(), 6, "three declarations become one row");
                assert_eq!(view.display[1], Slot::Folded);
                assert_eq!(view.display[2], Slot::Row(4));
                assert_eq!(view.cursor, 2, "the cursor keeps naming the body statement");
                let (addr, text) = view.cursor_row().expect("body row");
                assert_eq!(addr, Address(0x140001000));
                assert_eq!(text, "    v1 = 0;");
                assert_eq!(
                    view.shown_row(1).expect("placeholder").text.as_ref(),
                    COLLAPSED_ZH
                );
            });
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.press("+", cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert!(!view.is_collapsed());
                assert_eq!(view.display.len(), 8);
                assert_eq!(view.cursor, 4, "expanding puts the cursor back on v1 = 0;");
                let (_, text) = view.cursor_row().expect("body row");
                assert_eq!(text, "    v1 = 0;");
            });
        });
    }

    #[gpui_kit::test]
    fn a_cursor_inside_the_declarations_lands_on_and_expands_from_the_placeholder(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        // Cursor on the second declaration row.
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 2));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("-", cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert_eq!(
                    view.cursor, 1,
                    "the declarations become the placeholder row"
                );
                let (addr, text) = view.cursor_row().expect("placeholder");
                assert_eq!(addr, Address(0x140001000));
                assert_eq!(text, COLLAPSED_ZH);
            });
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.press("+", cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert_eq!(view.cursor, 1);
                assert_eq!(
                    view.cursor_row().expect("first declaration").1,
                    "    uint64 v1;                                    // rbx"
                );
            });
        });
    }

    #[gpui_kit::test]
    fn the_fold_state_is_remembered_per_function_and_keeps_the_language(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_handle, view) = open_rows(cx, declarative_rows());
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.set_local_declarations_collapsed(true, cx);
                view.lang_cell.store(
                    crate::i18n::Lang::En.code_u8(),
                    std::sync::atomic::Ordering::Relaxed,
                );
            });
        });
        // The same function is pushed again after an edit or language switch: the
        // rows are rebuilt, the fold stays, and the placeholder follows the UI language.
        let rows = declarative_rows();
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.replace(
                    std::sync::Arc::new(rows.clone()),
                    BTreeMap::new(),
                    Vec::new(),
                    "sub_140001000".to_owned(),
                    cx,
                );
                assert!(view.is_collapsed());
                assert_eq!(view.display.len(), 6);
                assert_eq!(
                    view.shown_row(1).expect("placeholder").text.as_ref(),
                    COLLAPSED_EN
                );
            });
        });
        // Visiting another function starts expanded; coming back restores the fold.
        let mut other = declarative_rows();
        for (addr, _) in other.iter_mut() {
            *addr += 0x1000;
        }
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.replace(
                    std::sync::Arc::new(other),
                    BTreeMap::new(),
                    Vec::new(),
                    "sub_140002000".to_owned(),
                    cx,
                );
                assert!(!view.is_collapsed());
                assert_eq!(view.display.len(), 8);
                view.replace(
                    std::sync::Arc::new(rows),
                    BTreeMap::new(),
                    Vec::new(),
                    "sub_140001000".to_owned(),
                    cx,
                );
                assert!(view.is_collapsed());
                assert_eq!(view.display.len(), 6);
            });
        });
    }

    #[gpui_kit::test]
    fn clicking_the_fold_box_toggles_without_moving_the_row_cursor(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 4));
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("pseudo-fold", 1usize), cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert!(view.is_collapsed());
                assert_eq!(
                    view.cursor, 2,
                    "the body row stays current, not the fold row"
                );
                assert_eq!(view.cursor_row().expect("body row").1, "    v1 = 0;");
            });
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("pseudo-fold", 1usize), cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert!(!view.is_collapsed());
                assert_eq!(view.cursor, 4);
            });
        });
    }

    #[gpui_kit::test]
    fn the_context_menu_collapses_and_expands_the_declarations(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.right_click(("pseudo-code", 4usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let item = window.find_by_label("折叠局部变量声明");
            let id = item.path().last().cloned().expect("popup item path");
            window.within("pseudo-body").click(id, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| assert!(view.read(cx).is_collapsed()));
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.right_click(("pseudo-code", 1usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let item = window.find_by_label("展开局部变量声明");
            let id = item.path().last().cloned().expect("popup item path");
            window.within("pseudo-body").click(id, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| assert!(!view.read(cx).is_collapsed()));
    }

    #[gpui_kit::test]
    fn statement_fold_collapses_the_whole_if_chain_to_keyword_and_ellipsis(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, branching_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        // Cursor inside the then-branch, not on its header: `-` picks the
        // innermost statement that encloses the cursor.
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 3));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("-", cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                let block = view
                    .blocks
                    .iter()
                    .position(|block| block.header == 2)
                    .expect("the if statement is foldable");
                assert!(view.is_block_collapsed(block));
                assert_eq!(view.cursor, 2, "the cursor lands on the folded if");
                assert_eq!(
                    view.cursor_row().expect("summary row").1,
                    "    if (arg1 != 0) ..."
                );
                assert_eq!(
                    view.display_texts_for_test(),
                    vec![
                        "// braces in comments { are not code",
                        "int64 sub_140001000(void *arg1) {",
                        "    if (arg1 != 0) ...",
                        "    return 0;",
                        "}",
                    ],
                    "the whole if/else-if/else chain folds into one line"
                );
                let line_numbers: Vec<usize> = (0..view.display.len())
                    .map(|index| {
                        slot_line_number(
                            view.display[index],
                            index,
                            &view.blocks,
                            view.declaration_placeholder_row(),
                        )
                    })
                    .collect();
                assert_eq!(
                    line_numbers,
                    vec![1, 2, 3, 20, 21],
                    "folding hides rows without renumbering the remaining code"
                );
            });
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("+", cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert_eq!(view.display.len(), 21);
                assert_eq!(view.cursor, 2);
                assert_eq!(
                    view.cursor_row().expect("expanded if").1,
                    "    if (arg1 != 0) {"
                );
            });
        });
    }

    #[gpui_kit::test]
    fn minus_folds_the_innermost_loop_branch_or_case_under_the_cursor(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, branching_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
        })
        .unwrap();

        // Inside the do-while body: the do statement folds, not the outer if.
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 9));
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.press("-", cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                let block = view
                    .blocks
                    .iter()
                    .position(|block| block.header == 8)
                    .expect("the do statement is foldable");
                assert!(view.is_block_collapsed(block));
                assert_eq!(view.display.len(), 19);
                assert_eq!(view.cursor, 8);
                assert_eq!(view.cursor_row().expect("do summary").1, "        do ...");
                let texts = view.display_texts_for_test();
                assert!(!texts.iter().any(|text| text.contains("} while")));
            });
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("+", cx);
        })
        .unwrap();

        // The final `} else {` starts its own fold: collapsing it hides the
        // switch branch while leaving the earlier branches readable.
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 11));
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.press("-", cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                let block = view
                    .blocks
                    .iter()
                    .position(|block| block.header == 11)
                    .expect("the else branch is foldable");
                assert!(view.is_block_collapsed(block));
                assert_eq!(view.display.len(), 14);
                assert_eq!(view.cursor, 11);
                assert_eq!(view.cursor_row().expect("else summary").1, "    } else ...");
                let texts = view.display_texts_for_test();
                assert!(texts.iter().any(|text| text.contains("puts")));
                assert!(!texts.iter().any(|text| text.contains("switch")));
            });
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("+", cx);
        })
        .unwrap();

        // Cursor in the switch's case body: the case block is the innermost
        // fold, so the switch header and other cases stay visible.
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 14));
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.press("-", cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                let block = view
                    .blocks
                    .iter()
                    .position(|block| block.header == 13)
                    .expect("the case block is foldable");
                assert!(view.is_block_collapsed(block));
                assert_eq!(view.display.len(), 18);
                assert_eq!(
                    view.cursor_row().expect("case summary").1,
                    "            case 0: ..."
                );
            });
        });
    }

    #[gpui_kit::test]
    fn fold_boxes_and_the_context_menu_toggle_statements(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, branching_rows());
        // Put the cursor on the return statement, outside the if chain.
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 19));
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("pseudo-fold", 2usize), cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                let block = view
                    .blocks
                    .iter()
                    .position(|block| block.header == 2)
                    .unwrap();
                assert!(view.is_block_collapsed(block));
                assert_eq!(
                    view.cursor_row().expect("cursor still on return").1,
                    "    return 0;"
                );
                assert_eq!(view.cursor, 3, "the visible return row moved up");
            });
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.click(("pseudo-fold", 2usize), cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert_eq!(view.display.len(), 21);
                assert_eq!(
                    view.cursor_row().expect("cursor still on return").1,
                    "    return 0;"
                );
                assert_eq!(view.cursor, 19);
            });
        });

        // Right-click moves the cursor to the clicked row; the deferred menu
        // builder then offers the fold for that statement, not the old cursor.
        cx.update_window(handle.into(), |_, window, cx| {
            window.right_click(("pseudo-code", 3usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let item = window.find_by_label("折叠语句");
            let id = item.path().last().cloned().expect("popup item path");
            window.within("pseudo-body").click(id, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert_eq!(view.display_texts_for_test()[2], "    if (arg1 != 0) ...");
            });
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.right_click(("pseudo-code", 2usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let item = window.find_by_label("展开语句");
            let id = item.path().last().cloned().expect("popup item path");
            window.within("pseudo-body").click(id, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert_eq!(view.display.len(), 21);
                assert_eq!(
                    view.display_texts_for_test()[5],
                    "            arg1 = arg1 - 1;"
                );
            });
        });
    }

    #[gpui_kit::test]
    fn folded_statements_survive_refresh_and_are_remembered_per_function(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_handle, view) = open_rows(cx, branching_rows());
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                let block = view
                    .blocks
                    .iter()
                    .position(|block| block.header == 2)
                    .unwrap();
                view.set_block_collapsed(block, true, cx);
            });
        });
        let mut renamed = branching_rows();
        renamed[2].1 = "    if (very_long_argument_name != 0) {".to_owned();
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.replace(
                    std::sync::Arc::new(renamed.clone()),
                    BTreeMap::new(),
                    Vec::new(),
                    "sub_140001000".to_owned(),
                    cx,
                );
                let texts = view.display_texts_for_test();
                assert_eq!(texts.len(), 5);
                assert_eq!(texts[2], "    if (very_long_argument_name != 0) ...");
                assert!(
                    view.collapsed_blocks.contains(&view.blocks[1].key),
                    "the fold key is the decompiler row, not a byte offset"
                );
            });
        });
        let mut other = branching_rows();
        for (address, _) in &mut other {
            *address += 0x1000;
        }
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.replace(
                    std::sync::Arc::new(other),
                    BTreeMap::new(),
                    Vec::new(),
                    "sub_140002000".to_owned(),
                    cx,
                );
                assert_eq!(view.display.len(), 21);
                assert!(
                    view.display.iter().all(|slot| matches!(slot, Slot::Row(_))),
                    "a different function starts fully expanded"
                );
                view.replace(
                    std::sync::Arc::new(renamed),
                    BTreeMap::new(),
                    Vec::new(),
                    "sub_140001000".to_owned(),
                    cx,
                );
                assert_eq!(view.display.len(), 5);
                assert_eq!(
                    view.display_texts_for_test()[2],
                    "    if (very_long_argument_name != 0) ..."
                );
            });
        });
    }

    /// Pseudo-C prompt: pinyin preedit stays separate from the committed comment,
    /// and Chinese text reaches the field through the IME handler.
    #[gpui_kit::test]
    fn ime_input_reaches_the_pseudo_comment_prompt(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 6));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("/", cx);
            let bounds = Bounds {
                origin: Default::default(),
                size: size(px(600.0), px(24.0)),
            };
            let mut input = gpui_kit::test::TestInput::new(
                gpui_kit::ElementInputHandler::new(bounds, view.clone()),
                window,
            );
            input.compose_text(None, "zhu", None, cx);
            assert_eq!(view.read(cx).ime_marked.as_deref(), Some("zhu"));
            assert_eq!(
                view.read(cx).prompt.as_ref().map(|p| p.text.clone()),
                Some(String::new()),
                "preedit is not committed comment text"
            );
            input.commit_text("中文", cx);
            assert_eq!(view.read(cx).ime_marked, None);
            window.input("注释", cx);
            assert_eq!(
                view.read(cx).prompt.as_ref().map(|p| p.text.clone()),
                Some("中文注释".to_owned())
            );
            window.press("ctrl-enter", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::Trailing(
                Address(0x140001008),
                "中文注释".to_owned()
            )]
        );
    }

    fn selection_wash() -> gpui_kit::Hsla {
        let mut wash: gpui_kit::Hsla = rgb(crate::theme::accent()).into();
        wash.a = 0.26;
        wash
    }

    #[test]
    fn locals_cover_parameters_and_declared_variables_only() {
        let rows = declarative_rows();
        let declarations = local_declarations(&rows).map(|(_, range)| range);
        let names = local_variable_names(&rows, declarations);
        for expected in ["arg1", "v1", "v2", "var_30"] {
            assert!(names.contains(expected), "missing {expected}: {names:?}");
        }
        for col in ["uint64", "uint32", "void", "sub_140001000", "rax", "rbx"] {
            assert!(!names.contains(col), "{col} is not a local: {names:?}");
        }
    }

    fn chinese_rows() -> Vec<(u64, String)> {
        vec![
            (0x140001000, "int64 sub_140001000(void* 参数) {".to_owned()),
            (
                0x140001000,
                "    uint64 计数;                                    // rbx".to_owned(),
            ),
            (
                0x140001000,
                "    uint32 索引;                                    // rax".to_owned(),
            ),
            (
                0x140001000,
                "    uint8 缓冲区[0x28];                           // [rsp+30h]".to_owned(),
            ),
            (0x140001000, "    计数 = 0;".to_owned()),
            (0x140001004, "    索引 = (uint32)计数;".to_owned()),
            (0x140001008, "    return 索引;".to_owned()),
            (0x14000100c, "}".to_owned()),
        ]
    }

    #[test]
    fn unicode_variable_declarations_and_uses_parse_like_ascii_ones() {
        let rows = chinese_rows();
        let (_, range) = local_declarations(&rows).expect("Chinese declarations still parse");
        assert_eq!(range, 1..4);
        let names = local_variable_names(&rows, Some(range));
        for expected in ["参数", "计数", "索引", "缓冲区"] {
            assert!(names.contains(expected), "missing {expected}: {names:?}");
        }
        assert!(is_declaration("    uint64 计数;"));
        assert!(is_declaration("    uint8 缓冲区[0x28];"));
        assert!(!is_declaration("    计数 = 0;"));
        let row = Row::new(0x140001004, "    索引 = (uint32)计数;");
        assert_eq!(row.variable_occurrences("计数").len(), 1);
        assert_eq!(
            &row.text[row.variable_occurrences("计数")[0].clone()],
            "计数"
        );
        let locals: HashSet<String> = names;
        assert_eq!(row.rename_variable_at(4, &locals).as_deref(), Some("索引"));
    }

    #[gpui_kit::test]
    fn chinese_variables_stay_foldable_and_renamable(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, chinese_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.set_local_declarations_collapsed(true, cx);
            })
        });
        assert!(cx.update(|cx| view.read(cx).is_collapsed()));
        assert!(
            cx.update(|cx| view.read(cx).display_texts_for_test())
                .iter()
                .any(|text| text.contains("局部变量声明已折叠")),
            "the folded placeholder replaces Chinese declarations too"
        );
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.set_local_declarations_collapsed(false, cx);
                view.cursor = 4;
            })
        });
        assert!(!cx.update(|cx| view.read(cx).is_collapsed()));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("n", cx);
            window.render_frame(cx);
            let prompt = view.read(cx).prompt.clone().expect("rename card on 计数");
            assert_eq!(prompt.kind, PromptKind::RenameVar);
            assert_eq!(prompt.from.as_deref(), Some("计数"));
            assert_eq!(prompt.text, "计数");
            assert!(prompt.select_all);
            window.input("总数", cx);
            assert_eq!(
                view.read(cx)
                    .prompt
                    .as_ref()
                    .map(|prompt| prompt.text.clone()),
                Some("总数".to_owned())
            );
            window.press("enter", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::RenameVariable {
                addr: Address(0x140001000),
                from: "计数".to_owned(),
                to: "总数".to_owned(),
            }]
        );
    }

    #[test]
    fn variable_highlights_skip_comments_literals_member_access_and_longer_names() {
        let row = Row::new(0x140001000, "    v2 = \"v2\" + v22 + v2; // v2 /* v2 */");
        let occurrences = row.variable_occurrences("v2");
        assert_eq!(
            occurrences
                .iter()
                .map(|range| &row.text[range.clone()])
                .collect::<Vec<_>>(),
            vec!["v2", "v2"]
        );
        let highlights = row.highlights_with_selection(Some("v2"), selection_wash());
        let washed = highlights
            .iter()
            .filter(|(_, style)| style.background_color.is_some())
            .map(|(range, _)| &row.text[range.clone()])
            .collect::<Vec<_>>();
        assert_eq!(washed, vec!["v2", "v2"]);
        // Syntax colours survive around the wash.
        assert!(highlights.iter().any(|(range, style)| {
            style.color.is_some() && &row.text[range.clone()] == "\"v2\""
        }));

        let member = Row::new(0x140001000, "    arg1->field_8 = field_8;");
        let hits = member.variable_occurrences("field_8");
        assert_eq!(hits.len(), 1, "only the standalone field_8 is a variable");
        assert_eq!(&member.text[hits[0].clone()], "field_8");

        // User comments are excluded by `comment_from`, even without syntax spans.
        let annotated = Row::with_comment(0x140001000, "    v2 = 1;  // v2", Some(13));
        assert_eq!(annotated.variable_occurrences("v2").len(), 1);
    }

    #[gpui_kit::test]
    fn clicking_a_variable_highlights_same_name_and_clears_on_elsewhere_or_keyboard(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        let column_offset =
            |column: f32| gpui_kit::point(px(10.0) + px(12.0) * 0.6 * (column + 0.5), px(8.0));
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            // Row 5: `    v2 = (uint32)v1;` — click the `v2` token at column 4.
            window.click_at(("pseudo-code", 5usize), column_offset(4.0), cx);
            assert_eq!(view.read(cx).selected_var.as_deref(), Some("v2"));
            let selected_rows: Vec<usize> = view
                .read(cx)
                .rows
                .iter()
                .enumerate()
                .filter(|(_, row)| !row.variable_occurrences("v2").is_empty())
                .map(|(index, _)| index)
                .collect();
            assert_eq!(selected_rows, vec![2, 5, 6]);
            let wash = selection_wash();
            let highlighted: Vec<(usize, String)> = view
                .read(cx)
                .rows
                .iter()
                .enumerate()
                .flat_map(|(index, row)| {
                    row.highlights_with_selection(Some("v2"), wash)
                        .into_iter()
                        .filter(|(_, style)| style.background_color.is_some())
                        .map(move |(range, _)| (index, row.text[range].to_string()))
                })
                .collect();
            assert_eq!(highlighted.len(), 3);
            assert!(highlighted.iter().all(|(_, text)| text == "v2"));
            assert!(highlighted.iter().any(|(index, _)| *index == 6));

            // Clicking a keyword (`uint32`) is not a variable: selection clears.
            window.click_at(("pseudo-code", 5usize), column_offset(12.0), cx);
            assert_eq!(view.read(cx).selected_var, None);

            // Clicking `v1` on the same row selects it instead.
            window.click_at(("pseudo-code", 5usize), column_offset(18.0), cx);
            assert_eq!(view.read(cx).selected_var.as_deref(), Some("v1"));
            let v1_rows: Vec<usize> = view
                .read(cx)
                .rows
                .iter()
                .enumerate()
                .filter(|(_, row)| !row.variable_occurrences("v1").is_empty())
                .map(|(index, _)| index)
                .collect();
            assert_eq!(v1_rows, vec![1, 4, 5]);

            // Keyboard navigation clears the explicit selection.
            window.press("down", cx);
            assert_eq!(view.read(cx).selected_var, None);
        })
        .unwrap();

        // A new function (replace) starts without a stale selection.
        cx.update(|cx| {
            view.update(cx, |view, _| {
                view.selected_var = Some("v2".to_owned());
            });
        });
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.replace(
                    std::sync::Arc::new(declarative_rows()),
                    BTreeMap::new(),
                    Vec::new(),
                    "sub_140001000".to_owned(),
                    cx,
                );
            });
        });
        assert_eq!(cx.update(|cx| view.read(cx).selected_var.clone()), None);
    }

    fn code_bounds(window: &mut gpui_kit::Window, ix: usize) -> Bounds<Pixels> {
        window.find(("pseudo-code", ix)).bounds()
    }

    /// Horizontal position inside a row's code box at `column` characters
    /// (the rendered 12 px monospace glyphs advance 7.2 px; the code box has
    /// 10 px left padding).
    fn code_x(bounds: Bounds<Pixels>, column: f32) -> Pixels {
        bounds.origin.x + px(10.0 + column * 7.2)
    }

    fn clipboard_text(cx: &mut gpui_kit::App) -> String {
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default()
            .replace("\r\n", "\n")
    }

    #[gpui_kit::test]
    fn dragging_selects_text_and_ctrl_c_copies_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let bounds = code_bounds(window, 1);
            let y = bounds.center().y;
            window.drag(
                gpui_kit::point(code_x(bounds, 2.4), y),
                gpui_kit::point(code_x(bounds, 8.4), y),
                cx,
            );
            assert_eq!(
                view.read(cx).selected_text().as_deref(),
                Some("var_30"),
                "dragging across the token selects exactly its glyphs"
            );
            window.press("ctrl-c", cx);
            assert_eq!(clipboard_text(cx), "var_30");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn dragging_across_rows_selects_and_copies_the_whole_range(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let first = code_bounds(window, 0);
            let second = code_bounds(window, 1);
            window.drag(
                gpui_kit::point(first.origin.x + px(1.0), first.center().y),
                gpui_kit::point(second.right() - px(1.0), second.center().y),
                cx,
            );
            let expected = "int main(int argc)\n  var_30 = 0;";
            assert_eq!(
                view.read(cx).selected_text().as_deref(),
                Some(expected),
                "a drag that crosses a row boundary keeps both rows"
            );
            window.press("ctrl-c", cx);
            assert_eq!(clipboard_text(cx), expected);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn ctrl_a_selects_all_code_rows_and_ctrl_c_copies_them(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("ctrl-a", cx);
            let expected = concat!(
                "int main(int argc)\n",
                "  var_30 = 0;\n",
                "  return arg1->field_8 ? arg1->field_8 : \"Unknown exception\";"
            );
            assert_eq!(view.read(cx).selected_text().as_deref(), Some(expected));
            window.press("ctrl-c", cx);
            assert_eq!(clipboard_text(cx), expected);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn ctrl_c_without_a_text_selection_copies_the_cursor_row(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.click(("pseudo-row", 2usize), cx);
            assert_eq!(view.read(cx).cursor, 2);
            assert_eq!(view.read(cx).selected_text(), None);
            window.press("ctrl-c", cx);
            assert_eq!(
                clipboard_text(cx),
                "  return arg1->field_8 ? arg1->field_8 : \"Unknown exception\";"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn shift_click_extends_the_text_selection(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let bounds = code_bounds(window, 1);
            let offset =
                |column: f32| gpui_kit::point(px(10.0 + column * 7.2), bounds.size.height / 2.0);
            window.click_at(("pseudo-code", 1usize), offset(2.4), cx);
            assert_eq!(view.read(cx).selected_text(), None);
            let shift = gpui_kit::Modifiers {
                shift: true,
                ..Default::default()
            };
            window.click_with_options(
                ("pseudo-code", 1usize),
                gpui_kit::test::ClickOptions::new()
                    .with_offset(offset(8.4))
                    .with_modifiers(shift),
                cx,
            );
            assert_eq!(view.read(cx).selected_text().as_deref(), Some("var_30"));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn folding_or_replacing_the_body_clears_the_text_selection(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        let selection = || TextSelection {
            anchor: TextPos { row: 0, byte: 0 },
            head: TextPos { row: 0, byte: 4 },
        };
        cx.update(|cx| {
            view.update(cx, |view, _| view.text_selection = Some(selection()));
        });
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("-", cx);
        })
        .unwrap();
        assert_eq!(cx.update(|cx| view.read(cx).text_selection), None);
        cx.update(|cx| {
            view.update(cx, |view, _| view.text_selection = Some(selection()));
        });
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.replace(
                    std::sync::Arc::new(declarative_rows()),
                    BTreeMap::new(),
                    Vec::new(),
                    "sub_140001000".to_owned(),
                    cx,
                );
            });
        });
        assert_eq!(cx.update(|cx| view.read(cx).text_selection), None);
    }

    #[gpui_kit::test]
    fn copying_a_selection_across_an_empty_row_keeps_the_blank_line(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_handle, view) = open_rows(
            cx,
            vec![
                (0x140001000, "a".to_owned()),
                (0x140001001, String::new()),
                (0x140001002, "b".to_owned()),
            ],
        );
        cx.update(|cx| {
            view.update(cx, |view, _| {
                view.text_selection = Some(TextSelection {
                    anchor: TextPos { row: 0, byte: 0 },
                    head: TextPos { row: 2, byte: 1 },
                });
            });
        });
        assert_eq!(
            cx.update(|cx| view.read(cx).selected_text()),
            Some("a\n\nb".to_owned())
        );
    }

    #[gpui_kit::test]
    fn context_menu_copies_the_text_selection(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, _view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let bounds = code_bounds(window, 1);
            let y = bounds.center().y;
            window.drag(
                gpui_kit::point(code_x(bounds, 2.4), y),
                gpui_kit::point(code_x(bounds, 8.4), y),
                cx,
            );
            window.right_click(("pseudo-code", 1usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let item = window.find_by_label("复制");
            let id = item.path().last().cloned().expect("popup item path");
            window.within("pseudo-body").click(id, cx);
            window.render_frame(cx);
        })
        .unwrap();
        let copied = cx.update(clipboard_text);
        assert_eq!(copied, "var_30");
    }

    /// Pseudocode uses the same shared binding table; remapping a shared
    /// command and a pseudo-only command must both take effect live.
    #[gpui_kit::test]
    fn custom_pseudo_bindings_replace_the_defaults(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 5));
        cx.update(|cx| {
            let shared = view.read(cx).shortcuts.clone();
            let mut shortcuts = crate::shortcuts::write(&shared);
            shortcuts
                .set(
                    crate::shortcuts::ShortcutAction::Rename,
                    crate::shortcuts::KeyChord::parse("f4").expect("f4"),
                )
                .unwrap();
            shortcuts
                .set(
                    crate::shortcuts::ShortcutAction::PseudoComment,
                    crate::shortcuts::KeyChord::parse("f13").expect("f13"),
                )
                .unwrap();
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("n", cx);
            assert!(
                view.read(cx).prompt.is_none(),
                "the old N binding must no longer rename"
            );
            window.press("f4", cx);
            assert!(matches!(
                view.read(cx).prompt.as_ref().map(|prompt| prompt.kind),
                Some(PromptKind::RenameVar)
            ));
            window.press("escape", cx);
            window.press("/", cx);
            assert!(
                view.read(cx).prompt.is_none(),
                "the old / binding must no longer open the comment prompt"
            );
            window.press("f13", cx);
            assert!(matches!(
                view.read(cx).prompt.as_ref().map(|prompt| prompt.kind),
                Some(PromptKind::Comment)
            ));
        })
        .unwrap();
    }
}
